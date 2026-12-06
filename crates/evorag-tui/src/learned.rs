//! `/learned` の画面 (07 §3、13 §6.3、v0.6): 学習の候補と採用の一覧、承認と巻き戻しの確認の画面、知らせ。
//!
//! 番号は最後に表示した一覧に結び付く (`L` は確認待ち、`A` は採用済み。04 §7.1 の番号と同じ考え方)。値と本文は
//! 出さない (段 1 は数値だけ)。

use evorag_types::api::{
    Command, Event, LearnedChange, LearnedList, LearnedOp, LearnedStage, LearningStop,
};
use evorag_types::{Id, MessageKey};

use crate::app::{Action, App, Key, Mode};
use crate::slash::Slash;

/// 学習の確認の画面で、Enter で送るもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LearnedConfirm {
    /// 承認待ちの候補を採る (`canonical` は entity の別名の候補で選んだ呼び名の位置)。
    Approve { id: Id, canonical: Option<u8> },
    /// 採用を戻す (`None` は最後の採用)。
    Rollback { id: Option<Id> },
}

fn at_text(at: evorag_types::Timestamp) -> String {
    evorag_core::localtime::datetime(at.as_millis())
}

impl App {
    /// 段の名前。
    pub(crate) fn stage_label(&self, s: &LearnedStage) -> String {
        match s {
            LearnedStage::Recall => self.catalog.key(MessageKey::UiLearnedStageRecall),
            LearnedStage::Variant => self.catalog.key(MessageKey::UiLearnedStageVariant),
            LearnedStage::Dictionary => self.catalog.key(MessageKey::UiLearnedStageDictionary),
            LearnedStage::EntityAlias => self.catalog.key(MessageKey::UiLearnedStageEntityAlias),
            LearnedStage::QueryWords => self.catalog.key(MessageKey::UiLearnedStageQueryWords),
            LearnedStage::Other(n) => self
                .catalog
                .with(MessageKey::UiLearnedStageOther, &[("name", n)]),
        }
    }

    fn reason_label(&self, code: Option<&str>) -> String {
        let k = match code {
            Some("irrelevant") => MessageKey::UiLearnedReasonIrrelevant,
            Some("bad_retry") => MessageKey::UiLearnedReasonBadRetry,
            Some("tokens") => MessageKey::UiLearnedReasonTokens,
            Some("ttft") => MessageKey::UiLearnedReasonTtft,
            Some("recheck") => MessageKey::UiLearnedReasonRecheck,
            Some("governance") => MessageKey::UiLearnedReasonGovernance,
            other => {
                return self.catalog.with(
                    MessageKey::UiLearnedReasonOther,
                    &[("code", other.unwrap_or("-"))],
                );
            }
        };
        self.catalog.key(k)
    }

    fn change_lines(&self, changes: &[LearnedChange]) -> Vec<String> {
        changes
            .iter()
            .map(|c| {
                // 段 3 の語は今の単位から引く。当たらなければ「忘れたか消えた呼び名」(13 §6.2)。
                let words = matches!(c.name.as_str(), "aspect" | "entity");
                let name = match c.name.as_str() {
                    "threshold" => self.catalog.key(MessageKey::UiLearnedNameThreshold),
                    "floor" => self.catalog.key(MessageKey::UiLearnedNameFloor),
                    "aspect" => self.catalog.key(MessageKey::UiLearnedNameAspect),
                    "entity" => self.catalog.key(MessageKey::UiLearnedNameEntity),
                    other => other.to_owned(),
                };
                let missing = if words {
                    self.catalog.key(MessageKey::UiLearnedGone)
                } else {
                    "-".to_owned()
                };
                self.catalog.with(
                    MessageKey::UiLearnedChange,
                    &[
                        ("name", &name),
                        ("before", c.before.as_deref().unwrap_or(&missing)),
                        ("after", c.after.as_deref().unwrap_or(&missing)),
                    ],
                )
            })
            .collect()
    }

    fn stop_line(&self, s: &LearningStop) -> String {
        let n = |x: &u32| x.to_string();
        match s {
            LearningStop::Off => self.catalog.key(MessageKey::UiLearnedStopOff),
            LearningStop::StageOff(stage) => self.catalog.with(
                MessageKey::UiLearnedStopStageOff,
                &[("stage", &self.stage_label(stage))],
            ),
            LearningStop::NoCalibration => self.catalog.key(MessageKey::UiLearnedStopNoCalibration),
            LearningStop::Slice { have, need } => self.catalog.with(
                MessageKey::UiLearnedStopSlice,
                &[("have", &n(have)), ("need", &n(need))],
            ),
            LearningStop::Material {
                negative,
                positive,
                need_negative,
                need_positive,
            } => self.catalog.with(
                MessageKey::UiLearnedStopMaterial,
                &[
                    ("negative", &n(negative)),
                    ("need_negative", &n(need_negative)),
                    ("positive", &n(positive)),
                    ("need_positive", &n(need_positive)),
                ],
            ),
            LearningStop::DailyLimit => self.catalog.key(MessageKey::UiLearnedStopDaily),
            LearningStop::Watching { until } => self.catalog.with(
                MessageKey::UiLearnedStopWatching,
                &[("until", &at_text(*until))],
            ),
            LearningStop::Pending => self.catalog.key(MessageKey::UiLearnedStopPending),
            LearningStop::VariantInTable => {
                self.catalog.key(MessageKey::UiLearnedStopVariantInTable)
            }
            LearningStop::VariantOnlyOne => {
                self.catalog.key(MessageKey::UiLearnedStopVariantOnlyOne)
            }
            LearningStop::VariantNoCases => {
                self.catalog.key(MessageKey::UiLearnedStopVariantNoCases)
            }
        }
    }

    /// 番号 (`A1` の形) の並び。
    fn adoption_numbers(list: &LearnedList, ids: &[Id]) -> String {
        ids.iter()
            .map(|id| {
                list.adopted
                    .iter()
                    .position(|a| a.id == *id)
                    .map_or_else(|| "-".to_owned(), |i| format!("A{}", i + 1))
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// 一覧の本文 (07 §3 の `/learned` の行)。
    pub(crate) fn learned_text(&self, list: &LearnedList) -> String {
        let c = &self.catalog;
        let mut out = Vec::new();
        if !list.enabled {
            out.push(c.key(MessageKey::UiLearnedOff));
            out.push(String::new());
        }
        if !list.stops.is_empty() {
            out.push(c.key(MessageKey::UiLearnedStops));
            out.extend(
                list.stops
                    .iter()
                    .map(|s| format!("  {}", self.stop_line(s))),
            );
            out.push(String::new());
        }
        out.push(format!("■ {}", c.key(MessageKey::UiLearnedPending)));
        if list.pending.is_empty() {
            out.push(format!("  {}", c.key(MessageKey::UiLearnedNone)));
        }
        for (i, p) in list.pending.iter().enumerate() {
            out.push(c.with(
                MessageKey::UiLearnedRow,
                &[
                    ("n", &format!("L{}", i + 1)),
                    ("stage", &self.stage_label(&p.stage)),
                    ("at", &at_text(p.at)),
                ],
            ));
            out.extend(
                self.change_lines(&p.changes)
                    .into_iter()
                    .map(|l| format!("    {l}")),
            );
            let e = &p.evidence;
            let opt = |x: Option<u32>| x.map_or_else(|| "-".to_owned(), |v| v.to_string());
            out.push(format!(
                "    {}",
                c.with(
                    MessageKey::UiLearnedEvidence,
                    &[
                        ("cases", &e.cases.to_string()),
                        ("improved", &opt(e.improved)),
                        ("worsened", &opt(e.worsened)),
                        ("p", e.p.as_deref().unwrap_or("-")),
                        ("false_rate", e.false_rate.as_deref().unwrap_or("-")),
                    ],
                )
            ));
        }
        out.push(String::new());
        out.push(format!("■ {}", c.key(MessageKey::UiLearnedAdopted)));
        if list.adopted.is_empty() {
            out.push(format!("  {}", c.key(MessageKey::UiLearnedNone)));
        }
        for (i, a) in list.adopted.iter().enumerate() {
            out.push(c.with(
                MessageKey::UiLearnedRow,
                &[
                    ("n", &format!("A{}", i + 1)),
                    ("stage", &self.stage_label(&a.stage)),
                    ("at", &at_text(a.at)),
                ],
            ));
            out.extend(
                self.change_lines(&a.changes)
                    .into_iter()
                    .map(|l| format!("    {l}")),
            );
            let watch = match a.watch {
                Some(w) => c.with(
                    MessageKey::UiLearnedWatching,
                    &[
                        ("fires", &w.fires.to_string()),
                        ("need", &w.need.to_string()),
                        ("until", &at_text(w.until)),
                    ],
                ),
                None => c.key(MessageKey::UiLearnedWatched),
            };
            out.push(format!("    {watch}"));
            if !a.in_use {
                out.push(format!("    {}", c.key(MessageKey::UiLearnedNotInUse)));
            }
            if !a.downstream.is_empty() {
                out.push(format!(
                    "    {}",
                    c.with(
                        MessageKey::UiLearnedDownstream,
                        &[("list", &Self::adoption_numbers(list, &a.downstream))],
                    )
                ));
            }
        }
        out.push(String::new());
        out.push(format!("■ {}", c.key(MessageKey::UiLearnedRolledBack)));
        if list.rolled_back.is_empty() {
            out.push(format!("  {}", c.key(MessageKey::UiLearnedNone)));
        }
        for r in &list.rolled_back {
            let how = if r.auto {
                c.with(
                    MessageKey::UiLearnedAuto,
                    &[("reason", &self.reason_label(r.reason.as_deref()))],
                )
            } else {
                c.key(MessageKey::UiLearnedManual)
            };
            out.push(format!(
                "  {}  ({})  {how}",
                self.stage_label(&r.stage),
                at_text(r.at)
            ));
        }
        if !list.merges.is_empty() {
            out.push(String::new());
            out.push(format!("■ {}", c.key(MessageKey::UiLearnedMerges)));
            for (i, m) in list.merges.iter().enumerate() {
                out.push(c.with(
                    MessageKey::UiLearnedRow,
                    &[
                        ("n", &format!("M{}", i + 1)),
                        ("stage", &self.stage_label(&m.stage)),
                        ("at", &at_text(m.at)),
                    ],
                ));
                out.extend(
                    self.change_lines(&m.changes)
                        .into_iter()
                        .map(|l| format!("    {l}")),
                );
                if m.unused {
                    out.push(format!("    {}", c.key(MessageKey::UiLearnedUnused)));
                }
            }
        }
        out.push(String::new());
        out.push(c.key(MessageKey::UiLearnedHint));
        out.join("\n")
    }

    fn show_learned(&mut self, list: LearnedList) {
        let title = self.catalog.key(MessageKey::UiLearnedTitle);
        let body = self.learned_text(&list);
        self.learned = Some(list);
        self.open_panel(title, body);
    }

    /// `/learned` の命令。
    pub(crate) fn learned_command(&mut self, cmd: Slash) -> Vec<Action> {
        let c = |cmd: Command| vec![Action::Command(cmd)];
        if matches!(cmd, Slash::Learned) {
            return c(Command::ShowLearned);
        }
        if let Slash::LearnedMerge(a, b) = cmd {
            return self.learned_merge(a, b);
        }
        let Some(list) = self.learned.clone() else {
            let m = self.catalog.key(MessageKey::UiLearnedNoList);
            self.notice(m);
            return Vec::new();
        };
        let not_found = |a: &mut Self| {
            let m = a.catalog.key(MessageKey::LearnedNotFound);
            a.notice(m);
            Vec::new()
        };
        match cmd {
            Slash::LearnedApprove(n, canonical) => {
                let Some(p) = list.pending.get(n - 1) else {
                    return not_found(self);
                };
                let (fires, days) = evorag_core::LEARNING_WATCH_PERIOD;
                let mut changes = p.changes.clone();
                let mut lines = Vec::new();
                if p.stage == LearnedStage::EntityAlias {
                    // 1 つ目の呼び名を選んだら、前と後を入れ替えて示す (07 §3 の作りの細目)。
                    if canonical == Some(0) {
                        for ch in &mut changes {
                            std::mem::swap(&mut ch.before, &mut ch.after);
                        }
                    }
                    let gone = self.catalog.key(MessageKey::UiLearnedGone);
                    let first = p.changes.first();
                    lines.push(self.catalog.with(
                        MessageKey::UiLearnedCanonicalHint,
                        &[
                            (
                                "first",
                                first.and_then(|c| c.before.as_deref()).unwrap_or(&gone),
                            ),
                            (
                                "second",
                                first.and_then(|c| c.after.as_deref()).unwrap_or(&gone),
                            ),
                        ],
                    ));
                }
                let mut shown = self.change_lines(&changes);
                shown.extend(lines);
                let scope = if matches!(
                    p.stage,
                    LearnedStage::Dictionary | LearnedStage::EntityAlias
                ) {
                    self.catalog.key(MessageKey::UiLearnedScopeMemory)
                } else {
                    self.catalog.key(MessageKey::UiLearnedScopeRecall)
                };
                let body = self.catalog.with(
                    MessageKey::UiLearnedApproveConfirm,
                    &[
                        ("stage", &self.stage_label(&p.stage)),
                        ("changes", &shown.join("\n")),
                        ("scope", &scope),
                        ("fires", &fires.to_string()),
                        ("days", &days.to_string()),
                    ],
                );
                self.mode = Mode::ConfirmLearned {
                    action: LearnedConfirm::Approve {
                        id: p.id,
                        canonical,
                    },
                    title: self.catalog.key(MessageKey::UiLearnedApproveTitle),
                    body,
                };
                Vec::new()
            }
            Slash::LearnedReject(n) => match list.pending.get(n - 1) {
                Some(p) => c(Command::RejectLearned { id: p.id }),
                None => not_found(self),
            },
            Slash::LearnedRollback(n) => {
                let target = match n {
                    Some(n) => list.adopted.get(n - 1),
                    None => list.adopted.last(),
                };
                let Some(a) = target else {
                    let m = self.catalog.key(MessageKey::LearnedNothing);
                    self.notice(m);
                    return Vec::new();
                };
                let also = if a.downstream.is_empty() {
                    String::new()
                } else {
                    self.catalog.with(
                        MessageKey::UiLearnedRollbackAlso,
                        &[("list", &Self::adoption_numbers(&list, &a.downstream))],
                    ) + "\n"
                };
                let body = self.catalog.with(
                    MessageKey::UiLearnedRollbackConfirm,
                    &[
                        ("stage", &self.stage_label(&a.stage)),
                        ("at", &at_text(a.at)),
                        ("also", &also),
                    ],
                );
                self.mode = Mode::ConfirmLearned {
                    action: LearnedConfirm::Rollback { id: Some(a.id) },
                    title: self.catalog.key(MessageKey::UiLearnedRollbackTitle),
                    body,
                };
                Vec::new()
            }
            Slash::LearnedUnmerge(n) => match list.merges.get(n - 1) {
                Some(m) => c(Command::UnmergeLearned { id: m.id }),
                None => not_found(self),
            },
            _ => Vec::new(),
        }
    }

    /// `/learned merge F<n> F<m>` (13 §6.4)。`/memory` の一覧の値の行を 2 つ取り、確認なしで送る (断るかはコアが
    /// 決める)。
    fn learned_merge(&mut self, a: usize, b: usize) -> Vec<Action> {
        use evorag_types::api::UnitRow;
        let Some((_, ra)) = self.unit_row(a) else {
            return Vec::new();
        };
        let Some((_, rb)) = self.unit_row(b) else {
            return Vec::new();
        };
        match (ra, rb) {
            (UnitRow::Value { key: ka, .. }, UnitRow::Value { key: kb, .. }) => {
                vec![Action::Command(Command::MergeLearned {
                    a: Box::new(ka),
                    b: Box::new(kb),
                })]
            }
            _ => {
                let m = self.catalog.key(MessageKey::LearnedMergeUnsupported);
                self.notice(m);
                Vec::new()
            }
        }
    }

    /// 学習の確認の画面のキー (Enter・y で送る、Esc・n でやめる。`/delete` の確認と同じく、送ったキーの繰り返しは
    /// 前の段で落とす)。
    pub(crate) fn on_learned_key(&mut self, key: Key) -> Vec<Action> {
        let Mode::ConfirmLearned { action, .. } = self.mode.clone() else {
            return Vec::new();
        };
        let yes = matches!(key, Key::Enter { .. }) || crate::old_root::is_yes(&key);
        let no = matches!(key, Key::Esc | Key::Char('n' | 'N'));
        if !(yes || no) {
            return Vec::new();
        }
        self.mode = Mode::Chat;
        if !yes {
            return Vec::new();
        }
        vec![Action::Command(match action {
            LearnedConfirm::Approve { id, canonical } => Command::ApproveLearned { id, canonical },
            LearnedConfirm::Rollback { id } => Command::RollbackLearned { id },
        })]
    }

    /// 学習のイベント。扱ったら `true`。
    pub(crate) fn on_learned_event(&mut self, ev: &Event) -> bool {
        match ev {
            Event::LearnedInfo { list } => self.show_learned(list.clone()),
            Event::LearnedUpdated { op, list } => {
                let k = match op {
                    LearnedOp::Approved => MessageKey::UiLearnedApproved,
                    LearnedOp::Rejected => MessageKey::UiLearnedRejected,
                    LearnedOp::RolledBack => MessageKey::UiLearnedRolled,
                    LearnedOp::Merged => MessageKey::UiLearnedMerged,
                    LearnedOp::Unmerged => MessageKey::UiLearnedUnmerged,
                };
                let m = self.catalog.key(k);
                self.notice(m);
                self.show_learned(list.clone());
            }
            Event::LearnedRejected { error, list } => {
                let m = self.catalog.message(error);
                self.notice(m);
                if let Some(list) = list {
                    self.learned = Some(list.clone());
                }
            }
            Event::LearningPending { count } => self.learning_pending = *count,
            Event::LearningCandidate { stage } => {
                let m = self.catalog.with(
                    MessageKey::UiLearnedCandidate,
                    &[("stage", &self.stage_label(stage))],
                );
                self.notice(m);
            }
            Event::LearningRolledBack { stage, reason } => {
                let m = self.catalog.with(
                    MessageKey::UiLearnedAutoRollback,
                    &[
                        ("stage", &self.stage_label(stage)),
                        ("reason", &self.reason_label(reason.as_deref())),
                    ],
                );
                self.notice(m);
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use evorag_types::Timestamp;
    use evorag_types::api::{LearnedAdoption, LearnedCandidate, LearnedEvidence};

    use super::*;
    use crate::catalog::Catalog;

    fn app() -> App {
        App::new(Catalog::load("ja"), crate::app::Status::default())
    }

    fn id(n: u8) -> Id {
        Id::from_bytes([n; 16])
    }

    fn list() -> LearnedList {
        LearnedList {
            enabled: true,
            stops: vec![LearningStop::Slice { have: 3, need: 30 }],
            pending: vec![LearnedCandidate {
                id: id(1),
                stage: LearnedStage::Recall,
                changes: vec![LearnedChange {
                    name: "threshold".into(),
                    before: Some("0.700".into()),
                    after: Some("0.650".into()),
                }],
                evidence: LearnedEvidence {
                    cases: 30,
                    improved: Some(8),
                    worsened: Some(1),
                    p: Some("0.020".into()),
                    false_rate: Some("0.010".into()),
                },
                at: Timestamp::from_millis(0),
            }],
            adopted: vec![LearnedAdoption {
                id: id(2),
                at: Timestamp::from_millis(0),
                stage: LearnedStage::Recall,
                changes: Vec::new(),
                watch: None,
                in_use: true,
                downstream: Vec::new(),
            }],
            rolled_back: Vec::new(),
            merges: Vec::new(),
        }
    }

    /// `/learned` の窓に、段・変わるもの・根拠・止まっている理由を出し、承認は確認の画面を経て送る (07 §3)。
    #[test]
    fn the_list_is_shown_and_approval_is_confirmed() {
        let mut a = app();
        assert!(a.on_learned_event(&Event::LearnedInfo { list: list() }));
        let Mode::Panel { body, .. } = &a.mode else {
            panic!("{:?}", a.mode);
        };
        assert!(body.contains("L1") && body.contains("0.650") && body.contains("A1"));
        assert!(body.contains("30"));
        a.mode = Mode::Chat;
        assert!(a.learned_command(Slash::LearnedApprove(1, None)).is_empty());
        assert!(matches!(a.mode, Mode::ConfirmLearned { .. }));
        let sent = a.on_learned_key(Key::Enter { newline: false });
        assert_eq!(
            sent,
            vec![Action::Command(Command::ApproveLearned {
                id: id(1),
                canonical: None
            })]
        );
        // 戻すのも確認を経る。Esc でやめる。
        a.learned_command(Slash::LearnedRollback(None));
        assert!(a.on_learned_key(Key::Esc).is_empty());
        assert_eq!(a.mode, Mode::Chat);
        // 一覧に無い番号は送らない。
        assert!(a.learned_command(Slash::LearnedReject(5)).is_empty());
    }

    /// 状態の行の確認待ちの数と、自動の巻き戻しの知らせ (07 §2.1)。
    #[test]
    fn pending_counts_and_rollback_notices() {
        let mut a = app();
        a.on_learned_event(&Event::LearningPending { count: 2 });
        assert_eq!(a.learning_pending, 2);
        a.on_learned_event(&Event::LearningRolledBack {
            stage: LearnedStage::Recall,
            reason: Some("irrelevant".into()),
        });
        assert!(a.notices.last().unwrap().contains("/learned"));
    }
}
