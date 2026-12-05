//! 採用の記録 (`adoption`) を ID の順に当てて、今の状態を決める (13 §6.2、04 §5.10)。
//!
//! 記録は追記だけで、1 件が 1 つの出来事。巻き戻しも新しい記録で表す。今どの値を使っているか・承認待ちの候補・
//! 評価の回数 (13 §5.2)・保留の切片を使った回数 (13 §4.2) は、ここで記録から数える (正本に持つので、DB を失って
//! ジャーナルから戻しても同じになる、AC-FR-604-1)。知らない出来事 (`action`) は当てずに数える。
//!
//! 作りの細目 (M6.8、13 §6.2 に書いた):
//! - **承認待ち**: 通った評価 (`passed`) のうち、採用・却下が指しておらず、同じ段と範囲の最も新しい評価であるもの。
//! - **使っている採用**: `adopt` のうち、巻き戻し (`rollback` の `target` か `also`) が指していないもの。同じ段と
//!   範囲では最も新しいものの値を使う (段 1 は較正の値からの差を丸ごと持つので、前の採用に積まない)。
//! - **巻き戻しの範囲**: 上流の段の採用を戻すと、その後に採った下流の段の使っている採用も戻す (13 §5.4)。利用者の
//!   「まとめる」(`merge`) は採用ではないので戻さない (13 §6.4)。
//! - **候補の鍵** (M6.8 の後半、13 §6.3 に書いた): 1 つの範囲に複数の候補を持つ段 (辞書の写し・entity の別名・
//!   問いの分析の語) は、承認待ちと「置き換わった」を (段, 範囲, 候補の鍵) ごとに決める ([`candidate_key`])。段 1・段 2
//!   の候補の鍵は空 (範囲ごとに 1 件)。
//! - **評価の回数** (13 §5.2): 裏の評価が書いた評価 (`origin = auto`) だけを数える。段 3 の承認・却下で書く評価
//!   (利用者の操作、`origin = user`) は数えない。
//! - **切片を使った回数**: 評価と確かめ直しの記録の `eval.holdout` の範囲ごとに数える。却下した候補・巻き戻した
//!   採用の評価に使った切片は、使い直さない (同じ材料では作り直さない)。

use std::collections::{BTreeMap, BTreeSet};

use evorag_memory::{
    ACTION_ADOPT, ACTION_EVALUATE, ACTION_MERGE, ACTION_RECHECK, ACTION_REJECT, ACTION_ROLLBACK,
    ACTION_UNMERGE, AdoptionBody, AdoptionReason, EvalSummary, LearnedPayload, TurnRange,
};
use evorag_types::{Id, Timestamp};

use crate::slices::UsedSlice;
use crate::{STAGE_DICTIONARY, STAGE_ENTITY_ALIAS, STAGE_QUERY_WORDS, Stage};

/// 候補の鍵 (04 §5.10 の `learned` の ID の候補の鍵と同じ中身): 辞書の写しは自由記述の属性の鍵、entity の別名は 2 つの
/// 呼び名の鍵を辞書順に 0x00 で区切ったもの、問いの分析の語は語の鍵。ほかの段は空。
#[must_use]
pub fn candidate_key(stage: &str, payload: Option<&LearnedPayload>) -> String {
    let Some(p) = payload else {
        return String::new();
    };
    match stage {
        STAGE_DICTIONARY => p.aspect_mac.clone().unwrap_or_default(),
        STAGE_ENTITY_ALIAS => {
            let mut n = p.names.clone();
            n.sort();
            n.join("\0")
        }
        STAGE_QUERY_WORDS => p.term.clone().unwrap_or_default(),
        _ => String::new(),
    }
}

/// 評価した候補の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateState {
    /// 通って、承認を待っている。
    Pending,
    /// 通らなかった。
    Failed,
    /// 後の評価に置き換わった (承認されずに)。
    Superseded,
    /// 採った (採用の記録の ID)。
    Adopted(Id),
    /// 採った後に戻した (採用の記録の ID)。
    RolledBack(Id),
    /// 却下した。
    Rejected,
}

/// 使っている (か、戻した) 採用 1 つ。
#[derive(Debug, Clone, PartialEq)]
pub struct Adoption<'a> {
    pub id: Id,
    /// 承認した評価の記録。
    pub evaluation: Id,
    pub stage: Stage,
    pub scope: &'a str,
    /// 評価の中身 (評価の記録の `payload`)。
    pub payload: Option<&'a LearnedPayload>,
    /// 評価の要約 (評価の記録の `eval`)。
    pub eval: Option<&'a EvalSummary>,
}

/// 巻き戻し 1 つ。
#[derive(Debug, Clone, PartialEq)]
pub struct Rollback<'a> {
    pub id: Id,
    /// 戻した採用。
    pub target: Option<Id>,
    /// 一緒に戻した下流の採用。
    pub also: &'a [Id],
    /// 自動の巻き戻し (13 §5.5)。
    pub auto: bool,
    pub reason: Option<&'a AdoptionReason>,
    pub stage: Stage,
}

/// 採用の記録を当てた状態。
#[derive(Debug, Clone, Default)]
pub struct Ledger {
    /// ID の順。
    records: Vec<(Id, AdoptionBody)>,
    /// 戻された採用 → 戻した記録。
    rolled: BTreeMap<Id, Id>,
    /// 評価 → それを指す採用。
    adopted: BTreeMap<Id, Id>,
    /// 却下された評価。
    rejected: BTreeSet<Id>,
    /// 知らない出来事の記録の数。
    unknown: usize,
}

impl Ledger {
    /// 記録 (どの順でも) から作る。
    #[must_use]
    pub fn new(mut records: Vec<(Id, AdoptionBody)>) -> Self {
        records.sort_by_key(|(id, _)| *id);
        records.dedup_by_key(|(id, _)| *id);
        let mut out = Self {
            records: Vec::new(),
            ..Self::default()
        };
        for (id, b) in &records {
            match b.action.as_str() {
                ACTION_ADOPT => {
                    if let Some(t) = b.target {
                        out.adopted.entry(t).or_insert(*id);
                    }
                }
                ACTION_REJECT => {
                    if let Some(t) = b.target {
                        out.rejected.insert(t);
                    }
                }
                ACTION_ROLLBACK => {
                    for t in b.target.iter().chain(&b.also) {
                        out.rolled.entry(*t).or_insert(*id);
                    }
                }
                ACTION_EVALUATE | ACTION_RECHECK | ACTION_MERGE | ACTION_UNMERGE => {}
                _ => out.unknown += 1,
            }
        }
        out.records = records;
        out
    }

    /// 記録の本体。
    #[must_use]
    pub fn get(&self, id: Id) -> Option<&AdoptionBody> {
        self.records
            .binary_search_by_key(&id, |(i, _)| *i)
            .ok()
            .map(|i| &self.records[i].1)
    }

    /// 知らない出来事の記録の数 (当てずに数える)。
    #[must_use]
    pub fn unknown(&self) -> usize {
        self.unknown
    }

    /// 記録の数と最大の ID (`doctor` と導出の成分、04 §5.3)。
    #[must_use]
    pub fn stamp(&self) -> (usize, Option<Id>) {
        (self.records.len(), self.records.last().map(|(id, _)| *id))
    }

    fn evaluations(&self) -> impl Iterator<Item = (Id, &AdoptionBody)> {
        self.records
            .iter()
            .filter(|(_, b)| b.action == ACTION_EVALUATE)
            .map(|(id, b)| (*id, b))
    }

    /// 段と範囲と候補の鍵の最も新しい評価。
    fn latest_evaluation(&self, stage: &str, scope: &str, key: &str) -> Option<Id> {
        self.evaluations()
            .filter(|(_, b)| {
                b.stage == stage
                    && b.scope == scope
                    && candidate_key(&b.stage, b.payload.as_ref()) == key
            })
            .map(|(id, _)| id)
            .last()
    }

    /// 評価 `eval` の状態。評価の記録でなければ `None`。
    #[must_use]
    pub fn state(&self, eval: Id) -> Option<CandidateState> {
        let b = self.get(eval).filter(|b| b.action == ACTION_EVALUATE)?;
        if let Some(a) = self.adopted.get(&eval) {
            return Some(if self.rolled.contains_key(a) {
                CandidateState::RolledBack(*a)
            } else {
                CandidateState::Adopted(*a)
            });
        }
        if self.rejected.contains(&eval) {
            return Some(CandidateState::Rejected);
        }
        if b.eval.as_ref().and_then(|e| e.passed) != Some(true) {
            return Some(CandidateState::Failed);
        }
        let key = candidate_key(&b.stage, b.payload.as_ref());
        if self.latest_evaluation(&b.stage, &b.scope, &key) != Some(eval) {
            return Some(CandidateState::Superseded);
        }
        Some(CandidateState::Pending)
    }

    /// 承認待ちの候補 (評価の記録の ID と本体、ID の順)。
    #[must_use]
    pub fn pending(&self) -> Vec<(Id, &AdoptionBody)> {
        self.evaluations()
            .filter(|(id, _)| self.state(*id) == Some(CandidateState::Pending))
            .collect()
    }

    fn adoption(&self, id: Id) -> Option<Adoption<'_>> {
        let b = self.get(id).filter(|b| b.action == ACTION_ADOPT)?;
        let evaluation = b.target?;
        let e = self.get(evaluation);
        Some(Adoption {
            id,
            evaluation,
            stage: Stage::parse(&b.stage),
            scope: &b.scope,
            payload: e.and_then(|e| e.payload.as_ref()).or(b.payload.as_ref()),
            eval: e.and_then(|e| e.eval.as_ref()),
        })
    }

    /// すべての採用 (戻したものを含む。ID の順)。
    #[must_use]
    pub fn adoptions(&self) -> Vec<Adoption<'_>> {
        self.records
            .iter()
            .filter(|(_, b)| b.action == ACTION_ADOPT)
            .filter_map(|(id, _)| self.adoption(*id))
            .collect()
    }

    /// 採用 `id` を戻したか。
    #[must_use]
    pub fn is_rolled_back(&self, id: Id) -> bool {
        self.rolled.contains_key(&id)
    }

    /// 使っている採用 (戻していないもの。ID の順)。
    #[must_use]
    pub fn active(&self) -> Vec<Adoption<'_>> {
        self.adoptions()
            .into_iter()
            .filter(|a| !self.rolled.contains_key(&a.id))
            .collect()
    }

    /// 段と範囲の今の採用 (使っている最も新しいもの)。
    #[must_use]
    pub fn current(&self, stage: &str, scope: &str) -> Option<Adoption<'_>> {
        self.active()
            .into_iter()
            .rfind(|a| a.stage.name() == stage && a.scope == scope)
    }

    /// 最後の (使っている) 採用。`/learned rollback` で番号を省いたときに戻すもの (13 §6.3)。
    #[must_use]
    pub fn latest_active(&self) -> Option<Adoption<'_>> {
        self.active().into_iter().last()
    }

    /// 巻き戻し (ID の順)。
    #[must_use]
    pub fn rollbacks(&self) -> Vec<Rollback<'_>> {
        self.records
            .iter()
            .filter(|(_, b)| b.action == ACTION_ROLLBACK)
            .map(|(id, b)| Rollback {
                id: *id,
                target: b.target,
                also: &b.also,
                auto: b.is_auto(),
                reason: b.reason.as_ref(),
                stage: Stage::parse(&b.stage),
            })
            .collect()
    }

    /// 採用 `target` を戻すときに一緒に戻す下流の採用 (13 §5.4)。`target` が使っている採用でなければ `None`。
    #[must_use]
    pub fn rollback_plan(&self, target: Id) -> Option<Vec<Id>> {
        let t = self.adoption(target)?;
        if self.rolled.contains_key(&target) {
            return None;
        }
        Some(
            self.active()
                .into_iter()
                .filter(|a| a.id > target && t.stage.drags(&a.stage))
                .map(|a| a.id)
                .collect(),
        )
    }

    /// 時刻 `since` より後の裏の評価 (`origin = auto`) の数 (13 §5.2 の 1 日の上限。確かめ直しと、段 3 の承認・却下で
    /// 書く利用者の評価は数えない)。
    #[must_use]
    pub fn evaluations_since(&self, since: Timestamp) -> usize {
        self.evaluations()
            .filter(|(id, b)| id.timestamp() > since && b.is_auto())
            .count()
    }

    /// 段 `stage` の、評価の記録がある候補の鍵 (承認待ちを除く。採った・戻した・却下した・通らなかった候補は、同じ
    /// 材料では作り直さない、13 §5.5・§6.3)。
    #[must_use]
    pub fn settled_keys(&self, stage: &str) -> BTreeSet<String> {
        self.evaluations()
            .filter(|(id, b)| b.stage == stage && self.state(*id) != Some(CandidateState::Pending))
            .map(|(_, b)| candidate_key(&b.stage, b.payload.as_ref()))
            .collect()
    }

    /// 段 `stage` の、却下した評価 (ID の順。段 3 の却下の写し (`learned` の `rejected`) を作る)。
    #[must_use]
    pub fn rejected_of(&self, stage: &str) -> Vec<(Id, &AdoptionBody)> {
        self.evaluations()
            .filter(|(id, b)| b.stage == stage && self.rejected.contains(id))
            .collect()
    }

    /// 使っている段 `stage` の採用 (範囲・候補の鍵を問わない。ID の順)。
    #[must_use]
    pub fn active_of(&self, stage: &str) -> Vec<Adoption<'_>> {
        self.active()
            .into_iter()
            .filter(|a| a.stage.name() == stage)
            .collect()
    }

    /// 外していない利用者の「まとめる」の記録と中身 (ID の順)。
    #[must_use]
    pub fn merge_records(&self) -> Vec<(Id, &AdoptionBody)> {
        let live: BTreeSet<Id> = self.merges().into_iter().collect();
        self.records
            .iter()
            .filter(|(id, _)| live.contains(id))
            .map(|(id, b)| (*id, b))
            .collect()
    }

    /// 段と範囲で使った切片 (評価と確かめ直しの `eval.holdout` ごと)。
    #[must_use]
    pub fn used_slices(&self, stage: &str, scope: &str) -> Vec<UsedSlice> {
        let mut out: BTreeMap<(Id, Id), UsedSlice> = BTreeMap::new();
        for (id, b) in &self.records {
            if b.stage != stage
                || b.scope != scope
                || !(b.action == ACTION_EVALUATE || b.action == ACTION_RECHECK)
            {
                continue;
            }
            let Some(range) = b.eval.as_ref().and_then(|e| e.holdout) else {
                continue;
            };
            let blocked = b.action == ACTION_EVALUATE
                && matches!(
                    self.state(*id),
                    Some(CandidateState::Rejected | CandidateState::RolledBack(_))
                );
            let e = out.entry((range.from, range.to)).or_insert(UsedSlice {
                range: TurnRange {
                    from: range.from,
                    to: range.to,
                },
                uses: 0,
                blocked: false,
            });
            e.uses += 1;
            e.blocked |= blocked;
        }
        out.into_values().collect()
    }

    /// 採用 `adoption` の確かめ直しの記録 (ID の順)。
    #[must_use]
    pub fn rechecks_of(&self, adoption: Id) -> Vec<(Id, &AdoptionBody)> {
        self.records
            .iter()
            .filter(|(_, b)| b.action == ACTION_RECHECK && b.target == Some(adoption))
            .map(|(id, b)| (*id, b))
            .collect()
    }

    /// 採用 `adoption` の最後に通った確かめ直し。
    #[must_use]
    pub fn passed_recheck(&self, adoption: Id) -> Option<(Id, &AdoptionBody)> {
        self.rechecks_of(adoption)
            .into_iter()
            .rfind(|(_, b)| b.eval.as_ref().and_then(|e| e.passed) == Some(true))
    }

    /// 採用 `adoption` の見張りの始まり (採用か、最後に通った確かめ直し、13 §5.5)。
    #[must_use]
    pub fn watch_from(&self, adoption: Id) -> Id {
        self.passed_recheck(adoption)
            .map_or(adoption, |(id, _)| id.max(adoption))
    }

    /// 採用 `adoption` が基にした値の版 `name` (最後に通った確かめ直しか、承認した評価の `base_versions`)。
    #[must_use]
    pub fn base_version(&self, adoption: Id, name: &str) -> Option<u32> {
        let from_recheck = self
            .passed_recheck(adoption)
            .and_then(|(_, b)| b.eval.as_ref()?.base_versions.get(name).copied());
        from_recheck.or_else(|| {
            let a = self.adoption(adoption)?;
            a.eval?.base_versions.get(name).copied()
        })
    }

    /// 使っている上流の段の採用のうち最も新しいもの (下流の材料を、その後に限る、13 §5.4)。
    #[must_use]
    pub fn upstream_since(&self) -> Option<Id> {
        self.active()
            .into_iter()
            .filter(|a| a.stage.is_upstream())
            .map(|a| a.id)
            .max()
    }

    /// 外していない利用者の「まとめる」(`merge`) の記録 (13 §6.4。学習の巻き戻しでは消えない)。
    #[must_use]
    pub fn merges(&self) -> Vec<Id> {
        let undone: BTreeSet<Id> = self
            .records
            .iter()
            .filter(|(_, b)| b.action == ACTION_UNMERGE)
            .filter_map(|(_, b)| b.target)
            .collect();
        self.records
            .iter()
            .filter(|(id, b)| b.action == ACTION_MERGE && !undone.contains(id))
            .map(|(id, _)| *id)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use evorag_memory::ORIGIN_LEARNING_AUTO;

    use super::*;
    use crate::{STAGE_DICTIONARY, STAGE_RECALL};

    fn id(ms: i64, n: u8) -> Id {
        let mut b = [n; 16];
        b[..6].copy_from_slice(&ms.to_be_bytes()[2..]);
        Id::from_bytes(b)
    }

    fn evaluate(stage: &str, passed: bool, holdout: (u8, u8)) -> AdoptionBody {
        let mut b = AdoptionBody::new(stage, "s", ACTION_EVALUATE);
        b.origin = Some(ORIGIN_LEARNING_AUTO.to_owned());
        b.eval = Some(EvalSummary {
            passed: Some(passed),
            holdout: Some(TurnRange {
                from: Id::from_bytes([holdout.0; 16]),
                to: Id::from_bytes([holdout.1; 16]),
            }),
            ..EvalSummary::default()
        });
        b
    }

    fn pointing(stage: &str, action: &str, target: Id) -> AdoptionBody {
        let mut b = AdoptionBody::new(stage, "s", action);
        b.target = Some(target);
        b
    }

    #[test]
    fn a_passed_evaluation_waits_for_approval_until_adopted() {
        let e1 = id(1, 1);
        let l = Ledger::new(vec![(e1, evaluate(STAGE_RECALL, true, (1, 2)))]);
        assert_eq!(l.state(e1), Some(CandidateState::Pending));
        assert_eq!(l.pending().len(), 1);
        let a1 = id(2, 1);
        let l = Ledger::new(vec![
            (a1, pointing(STAGE_RECALL, ACTION_ADOPT, e1)),
            (e1, evaluate(STAGE_RECALL, true, (1, 2))),
        ]);
        assert_eq!(l.state(e1), Some(CandidateState::Adopted(a1)));
        assert!(l.pending().is_empty());
        assert_eq!(l.current(STAGE_RECALL, "s").unwrap().id, a1);
        assert_eq!(l.latest_active().unwrap().id, a1);
    }

    #[test]
    fn rejected_and_failed_evaluations_are_not_pending_and_block_their_slice() {
        let (e1, r1, e2) = (id(1, 1), id(2, 1), id(3, 1));
        let l = Ledger::new(vec![
            (e1, evaluate(STAGE_RECALL, true, (1, 2))),
            (r1, pointing(STAGE_RECALL, ACTION_REJECT, e1)),
            (e2, evaluate(STAGE_RECALL, false, (3, 4))),
        ]);
        assert_eq!(l.state(e1), Some(CandidateState::Rejected));
        assert_eq!(l.state(e2), Some(CandidateState::Failed));
        let used = l.used_slices(STAGE_RECALL, "s");
        assert_eq!(used.len(), 2);
        assert!(used[0].blocked && !used[1].blocked);
        assert_eq!(used[1].uses, 1);
    }

    /// verifies: AC-FR-605-2, AC-FR-605-3 (上流の巻き戻しで後の下流も戻り、「まとめる」は残る)
    #[test]
    fn rolling_back_upstream_drags_later_downstream_but_not_merges() {
        let (e1, a1, e2, a2, m1) = (id(1, 1), id(2, 1), id(3, 1), id(4, 1), id(5, 1));
        let mut merge = AdoptionBody::new(STAGE_DICTIONARY, "root", ACTION_MERGE);
        merge.payload = Some(LearnedPayload::default());
        let l = Ledger::new(vec![
            (e1, evaluate(STAGE_DICTIONARY, true, (1, 2))),
            (a1, pointing(STAGE_DICTIONARY, ACTION_ADOPT, e1)),
            (e2, evaluate(STAGE_RECALL, true, (3, 4))),
            (a2, pointing(STAGE_RECALL, ACTION_ADOPT, e2)),
            (m1, merge),
        ]);
        assert_eq!(l.rollback_plan(a1), Some(vec![a2]));
        assert_eq!(l.rollback_plan(a2), Some(Vec::new()));
        assert_eq!(l.upstream_since(), Some(a1));
        let mut rb = pointing(STAGE_DICTIONARY, ACTION_ROLLBACK, a1);
        rb.also = vec![a2];
        let mut recs = l.records.clone();
        recs.push((id(6, 1), rb));
        let l = Ledger::new(recs);
        assert!(l.active().is_empty());
        assert_eq!(l.state(e2), Some(CandidateState::RolledBack(a2)));
        assert_eq!(l.merges(), vec![m1]);
        assert_eq!(l.rollback_plan(a1), None);
        assert!(l.used_slices(STAGE_RECALL, "s")[0].blocked);
    }

    #[test]
    fn evaluations_are_counted_per_day_and_rechecks_are_not() {
        let day = crate::DAY_MS;
        let (e1, e2, a2, c1) = (id(10, 1), id(10 + day, 1), id(10 + day, 2), id(20 + day, 1));
        let mut recheck = pointing(STAGE_RECALL, ACTION_RECHECK, a2);
        recheck.eval = Some(EvalSummary {
            passed: Some(true),
            base_versions: BTreeMap::from([("threshold".to_owned(), 2)]),
            ..EvalSummary::default()
        });
        let mut ev = evaluate(STAGE_RECALL, true, (1, 2));
        ev.eval.as_mut().unwrap().base_versions = BTreeMap::from([("threshold".to_owned(), 1)]);
        let l = Ledger::new(vec![
            (e1, evaluate(STAGE_RECALL, false, (1, 2))),
            (e2, ev),
            (a2, pointing(STAGE_RECALL, ACTION_ADOPT, e2)),
            (c1, recheck),
        ]);
        assert_eq!(l.evaluations_since(Timestamp::from_millis(5)), 2);
        assert_eq!(l.evaluations_since(Timestamp::from_millis(day)), 1);
        assert_eq!(l.base_version(a2, "threshold"), Some(2));
        assert_eq!(l.watch_from(a2), c1);
        assert_eq!(l.used_slices(STAGE_RECALL, "s")[0].uses, 2);
    }

    /// 1 つの範囲に複数の候補を持つ段は、候補の鍵ごとに承認待ちを決める。利用者の評価は 1 日の上限に数えない。
    #[test]
    fn candidates_of_one_scope_are_kept_apart_by_their_key() {
        let dict = |mac: &str| {
            let mut b = AdoptionBody::new(STAGE_DICTIONARY, "root", ACTION_EVALUATE);
            b.payload = Some(LearnedPayload {
                aspect_mac: Some(mac.into()),
                ..LearnedPayload::default()
            });
            b.eval = Some(EvalSummary {
                passed: Some(true),
                ..EvalSummary::default()
            });
            b
        };
        let (e1, e2, e3) = (id(1, 1), id(2, 1), id(3, 1));
        let l = Ledger::new(vec![(e1, dict("m1")), (e2, dict("m2")), (e3, dict("m1"))]);
        assert_eq!(l.state(e1), Some(CandidateState::Superseded));
        assert_eq!(l.state(e2), Some(CandidateState::Pending));
        assert_eq!(l.state(e3), Some(CandidateState::Pending));
        assert_eq!(l.evaluations_since(Timestamp::from_millis(0)), 0);
        assert_eq!(
            l.settled_keys(STAGE_DICTIONARY),
            BTreeSet::from(["m1".to_owned()])
        );
    }

    #[test]
    fn unknown_actions_are_counted_and_not_applied() {
        let mut auto = pointing(STAGE_RECALL, ACTION_ROLLBACK, id(9, 9));
        auto.origin = Some(ORIGIN_LEARNING_AUTO.to_owned());
        let l = Ledger::new(vec![
            (id(1, 1), AdoptionBody::new(STAGE_RECALL, "s", "promote")),
            (id(2, 1), auto),
        ]);
        assert_eq!(l.unknown(), 1);
        assert!(l.rollbacks()[0].auto);
    }
}
