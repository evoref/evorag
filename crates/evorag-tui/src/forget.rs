//! `/forget` の確認の画面 (07 §3、04 §7.1) と、忘れるの結果の知らせ。
//!
//! - 確認の画面は 1 つにし、既定のまま Enter で実行できる。見本はコアが作る。選択を変えるたびに求め直し、届く
//!   までは見本の欄に「数えています」と出す。見本は、今の選択と同じものだけを使う (遅れて届いた古い選択の見本を
//!   使わない)。
//! - 実行したときに見本が古くなっていたら、コアは新しい見本を返す。画面は、それに置き換えて、もう一度 Enter を
//!   待つ。
//! - 忘れた後は、新しい一覧に番号を結び付け直し、`broken/` にファイルがあれば消すかを尋ねる (04 §7.2)。
//! - 取り込んだ古い根が残っているときは、画面の先頭で古い根の処分を先に求める (04 §7.1、`old_root`)。

use evorag_types::MessageKey;
use evorag_types::api::{
    Command, Event, ForgetOptions, Role, UnitForgetPreview, UnitForgetWarning, UnitLabel, UnitRef,
    UnitRow,
};

use crate::app::{Action, App, Key, Mode, unit_rows};
use crate::old_root::{OldRootAsk, OldRootThen};

/// 確認の画面の選択の行 (表示の順)。「ほかのターンの値も伏せる」(`others`) は v0.6 から出す (04 §7.1 の「v0.6 で
/// 入れるもの」。既定は伏せない)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Redact,
    History,
    Echo,
    Others,
}

impl Choice {
    pub const ALL: [Choice; 4] = [
        Choice::Redact,
        Choice::History,
        Choice::Echo,
        Choice::Others,
    ];

    pub fn label(self) -> MessageKey {
        match self {
            Choice::Redact => MessageKey::UiForgetChoiceRedact,
            Choice::History => MessageKey::UiForgetChoiceHistory,
            Choice::Echo => MessageKey::UiForgetChoiceEcho,
            Choice::Others => MessageKey::UiForgetChoiceOthers,
        }
    }

    pub fn is_on(self, o: &ForgetOptions) -> bool {
        match self {
            Choice::Redact => o.redact,
            Choice::History => o.history,
            Choice::Echo => o.echo,
            Choice::Others => o.others,
        }
    }

    fn toggle(self, o: &mut ForgetOptions) {
        let v = match self {
            Choice::Redact => &mut o.redact,
            Choice::History => &mut o.history,
            Choice::Echo => &mut o.echo,
            Choice::Others => &mut o.others,
        };
        *v = !*v;
    }
}

/// `/forget` の確認の画面の状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgetConfirm {
    pub target: UnitRef,
    /// 対象の行 (entity・属性・値)。
    pub label: String,
    pub options: ForgetOptions,
    /// 今の選択の見本。届くまでは `None` (「数えています」)。
    pub preview: Option<UnitForgetPreview>,
    /// 取り込んだ古い根が残っている (実行の前に処分を求める、04 §7.1)。
    pub old_root: Option<OldRootAsk>,
    /// 選択の欄を開いている (畳んで置くのが既定)。
    pub choices_open: bool,
    /// 選択の欄で選んでいる行 ([`Choice::ALL`] の位置)。
    pub row: usize,
    /// 約束する範囲・しない範囲を開いている。
    pub promise_open: bool,
    /// 上から飛ばす行の数。
    pub scroll: usize,
    /// 実行を送り、結果を待っている。
    pub sending: bool,
}

impl ForgetConfirm {
    pub fn new(target: UnitRef, label: String) -> Self {
        Self {
            target,
            label,
            options: ForgetOptions::default(),
            preview: None,
            old_root: None,
            choices_open: false,
            row: 0,
            promise_open: false,
            scroll: 0,
            sending: false,
        }
    }

    pub(crate) fn preview_command(&self) -> Action {
        Action::Command(Command::PreviewUnitForget {
            target: self.target.clone(),
            options: self.options,
        })
    }
}

impl App {
    /// `/forget <F の番号>`: 確認の画面を開き、既定の選択の見本を求める。
    pub(crate) fn open_forget(&mut self, n: usize) -> Vec<Action> {
        // どれかのセッションで生成している間は受け付けない (04 §7.1)。ほかのセッションの生成はコアが断る。
        if self.generating() {
            let m = self.catalog.key(MessageKey::ForgetBusy);
            self.notice(m);
            return Vec::new();
        }
        // 値の行 (今の値・`Contested` の値・自由記述の属性と出来事の単位) にだけ当てる (04 §7.1)。
        match self.unit_row(n) {
            Some((g, r @ UnitRow::Value { .. })) => {
                let label = self.row_label(&g, &r);
                let UnitRow::Value { key, .. } = r else {
                    return Vec::new();
                };
                if !key.forgettable() {
                    self.not_allowed();
                    return Vec::new();
                }
                let confirm = ForgetConfirm::new(key, label);
                let ask = confirm.preview_command();
                self.mode = Mode::ConfirmForget(Box::new(confirm));
                vec![ask]
            }
            Some(_) => {
                self.not_allowed();
                Vec::new()
            }
            None => Vec::new(),
        }
    }

    /// 確認の画面のキー。
    pub(crate) fn on_forget_key(&mut self, key: Key) -> Vec<Action> {
        let Mode::ConfirmForget(mut f) = self.mode.clone() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        // 本文の行の数を超えて送らない (描画の側でも窓の高さに合わせて止める)。
        let max_scroll = self.forget_text(&f).lines().count().saturating_sub(1);
        // 古い根が残っている間は忘れずに、先に処分を求める (04 §7.1)。
        let max_scroll = if f.old_root.is_some() {
            self.ask_max_scroll.get()
        } else {
            max_scroll
        };
        if !f.sending
            && let Some(ask) = f.old_root.as_mut()
            && let Some(sent) = self.old_root_press(ask, &key)
        {
            self.mode = Mode::ConfirmForget(f);
            return sent;
        }
        match key {
            Key::Esc => {
                self.mode = Mode::Chat;
                if f.sending {
                    // 実行は取り消せない。結果は後で知らせる。
                    let m = self.catalog.key(MessageKey::UiForgetContinues);
                    self.notice(m);
                } else if f.old_root.as_ref().is_some_and(|a| a.disposing) {
                    let m = self.catalog.key(MessageKey::UiOldRootContinues);
                    self.notice(m);
                }
                return out;
            }
            Key::Tab => f.choices_open = !f.choices_open,
            Key::Char('?') => f.promise_open = !f.promise_open,
            Key::Up if f.choices_open => f.row = f.row.saturating_sub(1),
            Key::Down if f.choices_open => f.row = (f.row + 1).min(Choice::ALL.len() - 1),
            Key::Up => f.scroll = f.scroll.saturating_sub(1),
            Key::Down => f.scroll = (f.scroll + 1).min(max_scroll),
            Key::PageUp => f.scroll = f.scroll.saturating_sub(10),
            Key::PageDown => f.scroll = (f.scroll + 10).min(max_scroll),
            Key::Home => f.scroll = 0,
            Key::Char(' ') if f.choices_open && !f.sending => {
                // 選択を変えたら、見本を求め直す (04 §7.1)。
                Choice::ALL[f.row].toggle(&mut f.options);
                f.preview = None;
                out.push(f.preview_command());
            }
            Key::Enter { newline: false } if !f.sending => {
                match f.preview.as_ref().map(|p| &p.plan) {
                    None => {
                        let m = self.catalog.key(MessageKey::ForgetCounting);
                        self.notice(m);
                    }
                    Some(Err(_)) => {
                        let m = self.catalog.key(MessageKey::ForgetBlocked);
                        self.notice(m);
                    }
                    Some(Ok(hash)) => {
                        out.push(Action::Command(Command::ForgetUnit {
                            target: f.target.clone(),
                            options: f.options,
                            plan: hash.clone(),
                        }));
                        f.sending = true;
                        self.forget_pending = true;
                    }
                }
            }
            _ => {}
        }
        self.mode = Mode::ConfirmForget(f);
        out
    }

    /// `broken/` の置き場所を消すかの問い。y か n (Esc) だけを受け、ほかのキーは無視する。
    pub(crate) fn on_broken_key(&mut self, key: Key) -> Vec<Action> {
        match key {
            Key::Char('y' | 'Y') => {
                self.mode = Mode::Chat;
                vec![Action::Command(Command::DiscardBroken)]
            }
            Key::Char('n' | 'N') | Key::Esc => {
                self.mode = Mode::Chat;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// 後で尋ねることにした `broken/` の問いを開く (単位の一覧の窓を開いたとき)。
    pub(crate) fn ask_pending_broken(&mut self) {
        if let Some(n) = self.pending_broken.take() {
            self.mode = Mode::ConfirmBroken { n };
        }
    }

    /// 忘れるの見本・結果と、伏せたターンのイベント。扱ったら `true`。
    pub(crate) fn on_forget_event(&mut self, ev: &Event) -> bool {
        match ev {
            Event::UnitForgetPreviewInfo { preview } => {
                if let Mode::ConfirmForget(f) = &mut self.mode
                    && f.target == preview.target
                    && f.options == preview.options
                {
                    // 見本の知らせで古い根の問いを開く。問いを開いた後の状態 (見つからないなど) は、そのまま使う。
                    match (&preview.old_root, &f.old_root) {
                        (Some(n), None) => {
                            f.old_root = Some(OldRootAsk::new(n.clone()));
                            // 見本の知らせは古い根を調べていないので、処分を求める前に照会する。
                            if n.seen.is_none() {
                                self.outbox.push(Action::Command(Command::ShowOldRoot));
                            }
                        }
                        (None, Some(a)) if !a.disposing => f.old_root = None,
                        _ => {}
                    }
                    f.preview = Some(preview.clone());
                }
            }
            Event::UnitForgetRejected {
                error,
                preview,
                list,
            } => {
                self.forget_pending = false;
                let m = self.catalog.message(error);
                self.notice(m.clone());
                // 古い根が残っていた: 確認の画面を閉じずに古い根の状態を照会し、処分を求める (04 §7.1)。
                if error.key == MessageKey::ForgetOldRootKept
                    && let Mode::ConfirmForget(f) = &mut self.mode
                {
                    f.sending = false;
                    self.outbox.push(Action::Command(Command::ShowOldRoot));
                    return true;
                }
                // 見本が古くなっていた・伏せ字にできなくなった: 新しい見本に置き換えて、もう一度 Enter を待つ。
                if let (Some(p), Mode::ConfirmForget(f)) = (preview, &mut self.mode)
                    && f.target == p.target
                {
                    f.options = p.options;
                    f.preview = Some(p.as_ref().clone());
                    if f.old_root.is_none() {
                        f.old_root = p.old_root.clone().map(OldRootAsk::new);
                        if f.old_root.as_ref().is_some_and(|a| a.notice.seen.is_none()) {
                            self.outbox.push(Action::Command(Command::ShowOldRoot));
                        }
                    }
                    f.sending = false;
                    return true;
                }
                if matches!(self.mode, Mode::ConfirmForget(_)) {
                    self.mode = Mode::Chat;
                }
                if let Some(list) = list {
                    // 「一覧が更新されました」と出し、新しい一覧を出す (04 §7.1)。
                    self.units.history = None;
                    self.show_units(list.clone(), Some(m));
                }
            }
            Event::UnitForgotten {
                list,
                redacted,
                journal_pending,
                broken,
                slow_next_turn,
            } => {
                self.forget_pending = false;
                // 確認の画面がまだ開いているか (Esc で閉じた後なら、ほかの画面を問いで上書きしない)。
                let confirming = match &self.mode {
                    Mode::ConfirmForget(f) => Some(!f.options.redact),
                    _ => None,
                };
                if confirming.is_some() {
                    self.mode = Mode::Chat;
                }
                let done = if confirming == Some(true) {
                    self.catalog.key(MessageKey::UiForgetDoneKept)
                } else {
                    self.catalog
                        .with(MessageKey::UiForgetDone, &[("n", &redacted.to_string())])
                };
                self.notice(done.clone());
                if *slow_next_turn {
                    let slow = self.catalog.key(MessageKey::UiFactsSlowNext);
                    self.notice(slow);
                }
                if *journal_pending {
                    let m = self.catalog.key(MessageKey::CliForgetJournalPending);
                    self.notice(m);
                }
                // 番号が変わるので、新しい一覧を出し、番号をそれに結び付ける。履歴と忘れた単位の番号は使えなくする。
                self.units.history = None;
                self.units.forgotten = None;
                match list {
                    Some(list) => self.show_units(list.clone(), Some(done)),
                    None => {
                        // 一覧を読み直せなかった: 前の番号は使えなくし、開き直すよう案内する (忘れるは済んでいる)。
                        self.units.list = None;
                        let m = self.catalog.key(MessageKey::UiForgetListUnreadable);
                        self.notice(m);
                    }
                }
                if *broken > 0 {
                    if confirming.is_some() {
                        self.mode = Mode::ConfirmBroken { n: *broken };
                    } else {
                        self.pending_broken = Some(*broken);
                        let m = self.catalog.with(
                            MessageKey::UiForgetBrokenLater,
                            &[("n", &broken.to_string())],
                        );
                        self.notice(m);
                    }
                }
            }
            Event::TurnsRedacted { session, turns } => {
                if self.session.as_ref().is_some_and(|s| s.id == *session) {
                    for new in turns {
                        // 読み直したターン (本文・印・帯) に置き換える。
                        if let Some(t) = self.turns.iter_mut().find(|t| t.id == new.id) {
                            *t = new.clone();
                        }
                    }
                }
            }
            Event::ForgetState { state } => {
                self.status.forget = Some(*state);
            }
            Event::BrokenDiscarded { removed, failed } => {
                if *removed > 0 {
                    let m = self.catalog.with(
                        MessageKey::UiForgetBrokenRemoved,
                        &[("n", &removed.to_string())],
                    );
                    self.notice(m);
                }
                if *failed > 0 {
                    let m = self.catalog.with(
                        MessageKey::UiForgetBrokenFailed,
                        &[("n", &failed.to_string())],
                    );
                    self.notice(m);
                }
            }
            _ => return false,
        }
        true
    }

    /// 見本に示す単位の行: 最後に表示した一覧にあれば、その番号を添える。無ければ entity・属性・値。
    fn unit_label(&self, label: &UnitLabel) -> String {
        let numbered = self.units.list.as_ref().and_then(|list| {
            unit_rows(list)
                .into_iter()
                .enumerate()
                .find(|(_, (_, r))| matches!(r, UnitRow::Value { key: k, .. } if *k == label.key))
                .map(|(i, (g, r))| format!("F{} {}", i + 1, self.row_label(g, r)))
        });
        numbered.unwrap_or_else(|| {
            let head = self.catalog.fact_label(
                &self.subject_label(&label.key.entity),
                &self.aspect_label(&label.key.aspect),
            );
            format!("{head}: {}", label.value)
        })
    }

    /// 確認の画面の文 (07 §3。古い根の問いの下端の欄を含む)。
    pub fn forget_text(&self, f: &ForgetConfirm) -> String {
        let mut text = self.forget_body(f);
        for l in self.forget_footer(f) {
            text.push('\n');
            text.push_str(&l);
        }
        text
    }

    /// 古い根の問いの、窓の下端に固定する行 (問いが無ければ空)。
    pub fn forget_footer(&self, f: &ForgetConfirm) -> Vec<String> {
        f.old_root.as_ref().map_or_else(Vec::new, |ask| {
            self.old_root_footer(ask, OldRootThen::Forget)
        })
    }

    /// 確認の画面の本文 (下端の欄を除く。矢印で読み進める)。
    pub fn forget_body(&self, f: &ForgetConfirm) -> String {
        let c = &self.catalog;
        let mut lines = Vec::new();
        // 古い根が残っていれば、画面の先頭で処分を求める (07 §3 の `/forget` の「古い根」)。
        if let Some(ask) = &f.old_root {
            lines.extend(self.old_root_body(ask, OldRootThen::Forget));
            lines.push(String::new());
        }
        lines.push(c.with(MessageKey::UiForgetTarget, &[("label", &f.label)]));
        lines.push(String::new());
        match &f.preview {
            None => lines.push(c.key(MessageKey::UiForgetCounting)),
            Some(p) => {
                match &p.plan {
                    Err(ws) => {
                        // 当たった理由を、種類ごとに 1 つずつ並べる (同じ理由のターンが複数あっても 1 つ)。
                        let mut reasons: Vec<String> = Vec::new();
                        for w in ws {
                            let r = c.key(match w {
                                UnitForgetWarning::UnreadableTurn(_) => {
                                    MessageKey::UiForgetWarnUnreadable
                                }
                                UnitForgetWarning::StaleAnchor(_) => MessageKey::UiForgetWarnStale,
                                UnitForgetWarning::ValueMismatch(_) => {
                                    MessageKey::UiForgetWarnValue
                                }
                                UnitForgetWarning::NoTrace(_) => MessageKey::UiForgetWarnNoTrace,
                            });
                            if !reasons.contains(&r) {
                                reasons.push(r);
                            }
                        }
                        lines.push(c.with(
                            MessageKey::UiForgetWarning,
                            &[("reason", &c.join_comma(&reasons))],
                        ));
                    }
                    Ok(_) => {
                        lines.push(c.key(if p.options.redact {
                            MessageKey::UiForgetSamplesRedact
                        } else {
                            MessageKey::UiForgetSamplesHide
                        }));
                        if p.samples.is_empty() {
                            lines.push(c.key(MessageKey::UiForgetNoSamples));
                        }
                        let mut head = false;
                        for s in &p.samples {
                            // ほかのターンの行は、件数の見出しの後に並べる (最初の 5 行。残りは件数)。
                            if s.other && !head {
                                head = true;
                                lines.push(c.with(
                                    MessageKey::UiForgetOthers,
                                    &[
                                        ("turns", &p.others.turns.to_string()),
                                        ("matches", &p.others.matches.to_string()),
                                    ],
                                ));
                            }
                            let who = c.key(match s.role {
                                Role::User => MessageKey::UiYou,
                                _ => MessageKey::UiAssistant,
                            });
                            lines.push(c.with(
                                MessageKey::UiForgetSampleBefore,
                                &[("who", &who), ("text", &s.before)],
                            ));
                            lines.push(
                                c.with(MessageKey::UiForgetSampleAfter, &[("text", &s.after)]),
                            );
                        }
                        if p.others.more > 0 {
                            lines.push(c.with(
                                MessageKey::UiForgetOthersMore,
                                &[("n", &p.others.more.to_string())],
                            ));
                        }
                        // 値の位置を確かめられず、伏せないほかのターン (本文に残る、04 §7.1)。
                        if p.others.unplaced > 0 {
                            lines.push(c.with(
                                MessageKey::UiForgetOthersUnplaced,
                                &[("n", &p.others.unplaced.to_string())],
                            ));
                        }
                        if !p.options.redact {
                            lines.push(c.key(MessageKey::UiForgetKeptNote));
                        }
                    }
                }
                // 同じ entity の同値類で、値の鍵が当たる単位をまとめて忘れる (まとめる履歴を含む)。
                if p.forgotten.len() > 1 {
                    lines.push(c.with(
                        MessageKey::UiForgetForgotten,
                        &[("n", &p.forgotten.len().to_string())],
                    ));
                    for u in &p.forgotten {
                        lines.push(format!("  {}", self.unit_label(u)));
                    }
                }
                let counts = [
                    (p.history_values, MessageKey::UiForgetHistory),
                    (p.skipped_unreadable, MessageKey::UiForgetSkipped),
                    (p.unredacted_sources.len(), MessageKey::UiForgetUnredacted),
                ];
                for (n, k) in counts {
                    if n > 0 {
                        lines.push(c.with(k, &[("n", &n.to_string())]));
                    }
                }
                // 影響するほかの単位: 値が伏せ字に掛かるので、導き直すと消える (04 §7.1)。
                if !p.affected.is_empty() {
                    lines.push(c.key(MessageKey::UiForgetAffected));
                    for a in &p.affected {
                        lines.push(format!("  {}", self.unit_label(a)));
                    }
                }
                // 繰り上がる行: 忘れると今の値になる (v0.6、04 §7.1。利用者が見ずに今の値が替わらないため)。
                if !p.rising.is_empty() {
                    lines.push(c.key(MessageKey::UiForgetRising));
                    for a in &p.rising {
                        lines.push(format!("  {}", self.unit_label(a)));
                    }
                }
            }
        }
        lines.push(String::new());
        if f.choices_open {
            for (i, ch) in Choice::ALL.into_iter().enumerate() {
                let cursor = if i == f.row { "▶" } else { " " };
                let on = if ch.is_on(&f.options) { "[x]" } else { "[ ]" };
                lines.push(format!("{cursor} {on} {}", c.key(ch.label())));
            }
        } else {
            let summary: Vec<String> = Choice::ALL
                .into_iter()
                .filter(|ch| ch.is_on(&f.options))
                .map(|ch| c.key(ch.label()))
                .collect();
            let summary = if summary.is_empty() {
                "-".to_owned()
            } else {
                summary.join(&c.key(MessageKey::UiSepDot))
            };
            lines.push(c.with(MessageKey::UiForgetChoicesFolded, &[("summary", &summary)]));
        }
        lines.push(c.key(if f.promise_open {
            MessageKey::UiForgetPromise
        } else {
            MessageKey::UiForgetPromiseFolded
        }));
        lines.push(String::new());
        lines.push(c.key(if f.sending {
            MessageKey::UiForgetSending
        } else if f.old_root.is_some() {
            MessageKey::UiOldRootHint
        } else if f.choices_open {
            MessageKey::UiForgetHintOpen
        } else {
            MessageKey::UiForgetHint
        }));
        lines.join("\n")
    }
}
