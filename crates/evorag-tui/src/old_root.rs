//! 古い根の処分を先に求める画面 (04 §7.1 の「古い根の処分を先に求める」、07 §3 の `/forget`・`/delete`)。
//!
//! - `import-v04` で取り込んだ根で古い根が残っている間は、忘れるとセッションの削除の前に、古い根に値が残ることを
//!   示し、「古い根を消してから続ける」と「やめる」だけを選ばせる (残したまま続ける選択は出さない)。
//! - 古い根が見つからないときは、言い替えた確認をもう一度求め、確かめてから `missing_ok` で処分を送る。一緒に消す外の
//!   退避があれば、そのパスを示し、退避の数を打たせる (03 §10.2 の「古い根が無いとき」)。
//! - 処分には、示したもののハッシュ ([`OldRootNotice::seen`]) を添える。ハッシュの無い知らせ (忘れるの見本のもの) では、
//!   先に照会する。
//! - 取り込みの後に古い根へ v0.4 で記録を足していたときは、足した様子と、それが一緒に消えること (残すなら書き出す
//!   こと) を示し、増えた行の数 (数えられなければ `discard`) を打たせてから、確かめた様子を添えて処分を送る
//!   (03 §10.2 の「足した古い根」。Enter の押しっぱなしで通らないように)。
//! - 処分が済んだら、元の操作を続ける (忘れるは見本を求め直し、削除は削除の確認を開く)。

use evorag_types::MessageKey;
use evorag_types::api::{
    Command, Event, OldRootAdded, OldRootLines, OldRootNotice, OldRootState, OldRootStatus,
};

use crate::app::{Action, App, Key, Mode};
use crate::catalog::Catalog;

/// 打てる語の長さ (`discard` と u64 の桁数が入る)。
const TYPED_MAX: usize = 20;

impl Catalog {
    /// 古い根に足した記録の様子の文言 (増えた行の数か、数えられないこと。CLI と画面で同じ)。
    #[must_use]
    pub fn old_root_added(&self, added: &OldRootAdded) -> String {
        match added.lines {
            OldRootLines::Count(n) => {
                self.with(MessageKey::ResetAddedLines, &[("lines", &n.to_string())])
            }
            OldRootLines::WentBack => self.key(MessageKey::ResetAddedUncountable),
            OldRootLines::NoDatabase => self.key(MessageKey::ResetAddedNoDatabase),
            OldRootLines::NoJournal => self.key(MessageKey::ResetAddedNoJournal),
            OldRootLines::NewerBackup => self.key(MessageKey::ResetAddedNewerBackup),
            OldRootLines::MissingRoot => self.key(MessageKey::ResetAddedMissingRoot),
        }
    }

    /// 今の根に無く、古い根にだけある会話の記録の数の文言 (無ければ空。増えた行もあれば、打つ数の内訳も。CLI と画面で同じ)。
    #[must_use]
    pub fn old_root_only_here(&self, added: &OldRootAdded) -> Vec<String> {
        if added.only_here == 0 {
            return Vec::new();
        }
        let n = added.only_here.to_string();
        let mut out = vec![self.with(MessageKey::ResetAskOldOnlyHere, &[("n", &n)])];
        if let OldRootLines::Count(lines @ 1..) = added.lines {
            out.push(self.with(
                MessageKey::ResetAskOldTotal,
                &[
                    ("lines", &lines.to_string()),
                    ("only_here", &n),
                    ("total", &added.confirm_word()),
                ],
            ));
        }
        out
    }
}

/// 処分を求める問いの状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OldRootAsk {
    pub notice: OldRootNotice,
    /// 処分を送り、結果を待っている。
    pub disposing: bool,
    /// 取り込みの後に足した記録も消すことを確かめる語を打つ段なら、打った文字 (1 回目の Enter で空から始める)。
    pub typed: Option<String>,
    /// 本文 (下端の欄を除く) の、上から飛ばす行の数。
    pub scroll: usize,
}

impl OldRootAsk {
    pub fn new(notice: OldRootNotice) -> Self {
        Self {
            notice,
            disposing: false,
            typed: None,
            scroll: 0,
        }
    }
}

/// 示すパスの数の上限。
const SHOWN_PATHS: usize = 10;

impl OldRootAsk {
    /// 重ねて確かめるときに打つ語: 足した記録のある古い根はその語、見つからない古い根の外の退避も消すときはその数。
    fn word(&self) -> Option<String> {
        match self.notice.status {
            OldRootStatus::Changed { added } => Some(added.confirm_word()),
            OldRootStatus::Missing if !self.notice.outside_backups.is_empty() => {
                Some(self.notice.outside_backups.len().to_string())
            }
            OldRootStatus::Disposable
            | OldRootStatus::Resume
            | OldRootStatus::Missing
            | OldRootStatus::Blocked => None,
        }
    }

    /// 古い根が見つからない (外の退避を消して、処分を記録するだけ)。
    fn missing(&self) -> bool {
        match self.notice.status {
            OldRootStatus::Missing => true,
            OldRootStatus::Changed { added } => added.lines == OldRootLines::MissingRoot,
            OldRootStatus::Disposable | OldRootStatus::Resume | OldRootStatus::Blocked => false,
        }
    }

    /// まだ古い根を調べていない (忘れるの見本の知らせ)。
    fn unchecked(&self) -> bool {
        self.notice.seen.is_none() && self.notice.status != OldRootStatus::Blocked
    }

    /// 語を打つ段のキー (文字と Backspace)。その段で受けたら `true` (画面のほかの操作には使わない)。全角の英数字は
    /// 半角にそろえる。端末が貼り付けと知らせたもの ([`Key::Paste`]) は受けない。1 文字ずつのキーで届く貼り付け
    /// (Windows) は見分けられないので文字は入るが、続く改行では送らない ([`App::on_keys_held`])。
    pub(crate) fn type_key(&mut self, key: &Key) -> bool {
        if self.disposing {
            return false;
        }
        let Some(typed) = &mut self.typed else {
            return false;
        };
        match key {
            Key::Char(c) => {
                let c = evorag_types::half_width(*c);
                if c.is_ascii_alphanumeric() && typed.len() < TYPED_MAX {
                    typed.push(c);
                }
            }
            Key::Backspace => {
                typed.pop();
            }
            _ => return false,
        }
        true
    }
}

/// y (大文字と全角を含む) か。
pub(crate) fn is_yes(key: &Key) -> bool {
    matches!(key, Key::Char(c) if matches!(evorag_types::half_width(*c), 'y' | 'Y'))
}

/// 処分の後に続ける操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OldRootThen {
    Forget,
    Delete,
}

impl App {
    /// 問いの本文の行 (忘れるの確認の画面の先頭と、削除の前の画面に出す。矢印で読み進める)。
    pub fn old_root_body(&self, ask: &OldRootAsk, then: OldRootThen) -> Vec<String> {
        let c = &self.catalog;
        let n = &ask.notice;
        let head = match then {
            OldRootThen::Forget => MessageKey::UiOldRootForgetHead,
            OldRootThen::Delete => MessageKey::UiOldRootDeleteHead,
        };
        let mut lines = vec![
            c.with(head, &[("path", &n.path)]),
            c.with(
                MessageKey::UiOldRootExcluded,
                &[("n", &n.excluded_turns.to_string())],
            ),
        ];
        let only_here = match n.status {
            OldRootStatus::Changed { added } if !ask.unchecked() => c.old_root_only_here(&added),
            _ => Vec::new(),
        };
        lines.push(match n.status {
            _ if ask.unchecked() => c.key(MessageKey::UiOldRootDisposable),
            OldRootStatus::Disposable => c.key(MessageKey::UiOldRootDisposable),
            OldRootStatus::Resume => c.key(MessageKey::UiOldRootResume),
            OldRootStatus::Missing => c.with(MessageKey::ResetAskOldMissing, &[("path", &n.path)]),
            // 書き出せないので、書き出しの案内は出さない (03 §10.2 の「足した古い根」)。
            OldRootStatus::Changed { added } if added.lines == OldRootLines::NoDatabase => {
                c.key(MessageKey::ResetAskOldNoDatabase)
            }
            OldRootStatus::Changed { added } if added.lines == OldRootLines::MissingRoot => {
                c.with(MessageKey::ResetAskOldMissing, &[("path", &n.path)])
            }
            // 足した行が無く、古い根にだけある会話だけ (下で足す)。
            OldRootStatus::Changed { added } if added.lines == OldRootLines::Count(0) => {
                c.key(MessageKey::UiOldRootDisposable)
            }
            OldRootStatus::Changed { added } => c.with(
                MessageKey::UiOldRootChanged,
                &[("added", &c.old_root_added(&added))],
            ),
            OldRootStatus::Blocked => {
                let reasons: Vec<String> = n.reasons.iter().map(|m| c.message(m)).collect();
                reasons.join("\n")
            }
        });
        lines.extend(only_here);
        // 中の退避は、別の根のものでも一緒に消える (03 §10.2 の「中の退避」)。
        if n.inside.others > 0 {
            lines.push(c.with(
                MessageKey::ResetAskOldInside,
                &[
                    ("count", &n.inside.count.to_string()),
                    ("others", &n.inside.others.to_string()),
                ],
            ));
        }
        if let Some(dir) = &n.backup_dir
            && !n.outside_backups.is_empty()
        {
            let count = n.outside_backups.len().to_string();
            lines.push(if ask.missing() {
                let mut paths =
                    n.outside_backups[..n.outside_backups.len().min(SHOWN_PATHS)].join(", ");
                if n.outside_backups.len() > SHOWN_PATHS {
                    paths.push_str(", ...");
                }
                c.with(
                    MessageKey::ResetAskOldOutside,
                    &[("dir", dir), ("count", &count), ("paths", &paths)],
                )
            } else {
                c.with(
                    MessageKey::ResetAskBackups,
                    &[("dir", dir), ("count", &count)],
                )
            });
        }
        if n.inside.newer > 0 {
            lines.push(c.with(
                MessageKey::ResetAskOldNewerBackups,
                &[("count", &n.inside.newer.to_string())],
            ));
        }
        if matches!(n.status, OldRootStatus::Changed { added } if added.lines == OldRootLines::MissingRoot)
        {
            lines.push(c.key(MessageKey::ResetAskOldOutsideNewer));
        }
        // 読めない退避は、処分しても消えない (03 §10.2)。
        if let Some(line) = self
            .unreadable_backups_line(MessageKey::ResetAskUnreadableBackups, &n.unreadable_backups)
        {
            lines.push(line);
        }
        lines
    }

    /// 窓の下端に固定する行: 打つ語を示す行・打つ欄・選択肢 (07 §3 の `/delete`。長いパスなどで外に切れないように)。
    pub fn old_root_footer(&self, ask: &OldRootAsk, then: OldRootThen) -> Vec<String> {
        let c = &self.catalog;
        let mut lines = Vec::new();
        if ask.disposing {
            lines.push(c.key(MessageKey::UiOldRootDisposing));
        } else if ask.notice.status == OldRootStatus::Blocked {
            lines.push(format!("  {}", c.key(MessageKey::UiOldRootChoiceRetry)));
            lines.push(format!("  {}", c.key(MessageKey::UiOldRootChoiceCancel)));
        } else if ask.unchecked() {
            lines.push(format!("  {}", c.key(MessageKey::UiOldRootChecking)));
            lines.push(format!("  {}", c.key(MessageKey::UiOldRootChoiceCancel)));
        } else if let Some(word) = ask.word() {
            // 足した記録や、見つからない古い根の退避も消すことは、語を打たせて確かめる (黙って消さないため)。
            let (choice, confirm) = if ask.missing() {
                (
                    MessageKey::UiOldRootChoiceMissing,
                    MessageKey::UiOldRootConfirmMissing,
                )
            } else {
                (
                    MessageKey::UiOldRootChoiceChanged,
                    MessageKey::UiOldRootConfirmChanged,
                )
            };
            match &ask.typed {
                None => lines.push(format!("  {}", c.with(choice, &[("word", &word)]))),
                Some(typed) => {
                    lines.push(c.with(confirm, &[("word", &word)]));
                    lines.push(format!("  > {typed}_"));
                }
            }
            lines.push(format!("  {}", c.key(MessageKey::UiOldRootChoiceCancel)));
        } else {
            let go = match then {
                OldRootThen::Forget => MessageKey::UiOldRootChoiceForget,
                OldRootThen::Delete => MessageKey::UiOldRootChoiceDelete,
            };
            lines.push(format!("  {}", c.key(go)));
            lines.push(format!("  {}", c.key(MessageKey::UiOldRootChoiceCancel)));
        }
        lines
    }

    /// 読めない退避のパスと件数の行 (無ければ `None`)。
    fn unreadable_backups_line(&self, key: MessageKey, paths: &[String]) -> Option<String> {
        (!paths.is_empty()).then(|| {
            self.catalog.with(
                key,
                &[
                    ("count", &paths.len().to_string()),
                    ("paths", &paths.join("; ")),
                ],
            )
        })
    }

    /// 削除の前の画面の文 (下端の欄を含む)。
    pub fn old_root_text(&self, ask: &OldRootAsk) -> String {
        let mut lines = self.old_root_body(ask, OldRootThen::Delete);
        lines.extend(self.old_root_footer(ask, OldRootThen::Delete));
        lines.join("\n")
    }

    /// 問いのキー。受けたら、送るもの (無ければ空) を返す。受けないキー (読み進める矢印など) は `None`。
    pub(crate) fn old_root_press(
        &mut self,
        ask: &mut OldRootAsk,
        key: &Key,
    ) -> Option<Vec<Action>> {
        if ask.type_key(key) {
            return Some(Vec::new());
        }
        let send = match key {
            Key::Enter { newline: false } => self.old_root_enter(ask),
            k if is_yes(k) => Self::old_root_yes(ask),
            _ => return None,
        };
        if matches!(send, Some(Action::Command(Command::DisposeOldRoot { .. }))) {
            ask.disposing = true;
            self.sent_with = Some(key.clone());
        }
        Some(send.into_iter().collect())
    }

    /// y: 語を打たせない古い根の処分を送る (CLI と同じ。2026-12-02 に Enter から改めた)。見つからない古い根は、言い
    /// 替えた確認を見た後なので `missing_ok` で送る。まだ調べていなければ、照会の答えを待つ (重ねて照会しない)。
    fn old_root_yes(ask: &OldRootAsk) -> Option<Action> {
        if ask.disposing || ask.notice.status == OldRootStatus::Blocked {
            return None;
        }
        let seen = ask.notice.seen.clone()?;
        if ask.word().is_some() {
            return None;
        }
        Some(Action::Command(Command::DisposeOldRoot {
            seen,
            missing_ok: ask.notice.status == OldRootStatus::Missing,
            discard_added: None,
        }))
    }

    /// Enter: 語を打たせる古い根 ([`OldRootAsk::word`]) は、1 回目で語を打つ段に進み、打った語が合うときだけ、確かめた様子を
    /// 添えて処分を送る (空では何もせず、違う語は知らせて打ち直させる)。処分できない古い根は照会し直す。ほかは何もしない。
    fn old_root_enter(&mut self, ask: &mut OldRootAsk) -> Option<Action> {
        if ask.disposing {
            return None;
        }
        if ask.notice.status == OldRootStatus::Blocked {
            return Some(Action::Command(Command::ShowOldRoot));
        }
        let word = ask.word()?;
        let seen = ask.notice.seen.clone()?;
        let typed = ask.typed.get_or_insert_default();
        if typed.is_empty() {
            return None;
        }
        if *typed != word {
            typed.clear();
            let m = self
                .catalog
                .with(MessageKey::UiOldRootTypedMismatch, &[("word", &word)]);
            self.notice(m);
            return None;
        }
        let discard_added = match ask.notice.status {
            OldRootStatus::Changed { added } => Some(added),
            _ => None,
        };
        Some(Action::Command(Command::DisposeOldRoot {
            seen,
            missing_ok: ask.missing(),
            discard_added,
        }))
    }

    /// 削除の前の画面のキー。
    pub(crate) fn on_old_root_key(&mut self, key: Key) -> Vec<Action> {
        let Mode::ConfirmDeleteOldRoot(mut ask) = self.mode.clone() else {
            return Vec::new();
        };
        if key == Key::Esc {
            self.mode = Mode::Chat;
            if ask.disposing {
                let m = self.catalog.key(MessageKey::UiOldRootContinues);
                self.notice(m);
            }
            return Vec::new();
        }
        let out = match self.old_root_press(&mut ask, &key) {
            Some(out) => out,
            None => {
                let max = self.ask_max_scroll.get();
                ask.scroll = match key {
                    Key::Up => ask.scroll.saturating_sub(1),
                    Key::Down => (ask.scroll + 1).min(max),
                    Key::PageUp => ask.scroll.saturating_sub(10),
                    Key::PageDown => (ask.scroll + 10).min(max),
                    Key::Home => 0,
                    _ => ask.scroll,
                };
                Vec::new()
            }
        };
        self.mode = Mode::ConfirmDeleteOldRoot(ask);
        out
    }

    /// 開いている古い根の問い。
    fn open_ask(&self) -> Option<&OldRootAsk> {
        match &self.mode {
            Mode::ConfirmDeleteOldRoot(ask) => Some(ask),
            Mode::ConfirmForget(f) => f.old_root.as_ref(),
            _ => None,
        }
    }

    /// 語を打つ段か (1 回の読み取りに文字と一緒に届いた Enter では送らない、[`App::on_keys_held`])。
    pub(crate) fn typing_old_root_word(&self) -> bool {
        self.open_ask().is_some_and(|a| a.typed.is_some())
    }

    /// 処分を送ったキーが、離す知らせもほかのキーも無いまま続いたら捨てる (07 §3 の「処分を送ったキー」。1 度の押し
    /// っぱなしで、処分と次の操作が続けて通らないように)。捨てたら `true`。
    pub(crate) fn drops_sent_key(&mut self, key: &Key) -> bool {
        let Some(sent) = &self.sent_with else {
            return false;
        };
        let same = sent == key || (is_yes(sent) && is_yes(key));
        if !self.confirming() {
            self.sent_with = None;
            return false;
        }
        if same {
            // 処分の間の繰り返しは黙って捨てる (問いも受けない)。
            if !self.open_ask().is_some_and(|a| a.disposing) {
                let m = self.catalog.key(MessageKey::UiKeyHeld);
                if self.notices.last() != Some(&m) {
                    self.notice(m);
                }
            }
            return true;
        }
        self.sent_with = None;
        // 削除の確認はほかのキーで閉じるので、押し直すためのキーでは閉じない。
        self.mode == Mode::ConfirmDelete && !matches!(key, Key::Esc | Key::CtrlC | Key::CtrlQ)
    }

    /// 古い根の状態が届いた (照会の答え・処分を断った答え)。`/delete` の前の照会なら、削除の確認か処分の問いを
    /// 開く。開いている問いは、新しい状態で問い直す (見つからない・変わっていた)。
    fn old_root_state(&mut self, state: &OldRootState) {
        let kept = match state {
            OldRootState::Kept(n) => Some(n.clone()),
            OldRootState::NotImported | OldRootState::Disposed => None,
        };
        if std::mem::take(&mut self.delete_check) {
            if self.session.is_some() && matches!(self.mode, Mode::Chat | Mode::Panel { .. }) {
                self.mode = match kept {
                    Some(n) => Mode::ConfirmDeleteOldRoot(OldRootAsk::new(n)),
                    None => Mode::ConfirmDelete,
                };
            }
            return;
        }
        match &mut self.mode {
            Mode::ConfirmForget(f) => {
                let had = f.old_root.is_some();
                f.old_root = kept.map(OldRootAsk::new);
                if had && f.old_root.is_none() {
                    // もう残っていない: 見本を求め直してから忘れる。
                    f.preview = None;
                    let ask = f.preview_command();
                    self.outbox.push(ask);
                }
            }
            Mode::ConfirmDeleteOldRoot(ask) => match kept {
                Some(n) => *ask = OldRootAsk::new(n),
                None => {
                    if self.session.is_some() {
                        self.mode = Mode::ConfirmDelete;
                    } else {
                        self.mode = Mode::Chat;
                    }
                }
            },
            _ => {}
        }
    }

    /// 古い根の照会・処分の結果のイベント。扱ったら `true`。
    pub(crate) fn on_old_root_event(&mut self, ev: &Event) -> bool {
        match ev {
            Event::OldRootInfo { state } => self.old_root_state(state),
            Event::OldRootRejected { error, state } => {
                let m = self.catalog.message(error);
                self.notice(m);
                self.old_root_state(state);
            }
            Event::OldRootDisposed {
                missing,
                backups,
                unreadable,
            } => {
                let key = if *missing {
                    MessageKey::UiOldRootDisposedMissing
                } else {
                    MessageKey::UiOldRootDisposed
                };
                let m = self.catalog.with(key, &[("n", &backups.to_string())]);
                self.notice(m);
                if let Some(m) =
                    self.unreadable_backups_line(MessageKey::ResetUnreadableBackups, unreadable)
                {
                    self.notice(m);
                }
                // 処分を待っていた画面なら、元の操作を続ける。
                match &mut self.mode {
                    Mode::ConfirmForget(f) if f.old_root.is_some() => {
                        f.old_root = None;
                        f.preview = None;
                        let ask = f.preview_command();
                        self.outbox.push(ask);
                        let m = self.catalog.key(MessageKey::UiOldRootThenForget);
                        self.notice(m);
                    }
                    Mode::ConfirmDeleteOldRoot(_) => {
                        self.mode = if self.session.is_some() {
                            Mode::ConfirmDelete
                        } else {
                            Mode::Chat
                        };
                    }
                    _ => {}
                }
            }
            _ => return false,
        }
        true
    }
}
