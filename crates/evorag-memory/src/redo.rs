//! 台帳の呼び直しの job (`redo_ledgers`。`evorag rebuild --ledgers` が書く。04 §5.2.1 の「呼び直しの job」、03 §3.3、
//! v0.5)。
//!
//! - [`plan_calls`]: 今ある区切りと、呼び直すかの判定 (`needs_call`) と、job の `ids` から、呼ぶ区切りの順と、job から
//!   呼ばずに外す (無くなった) 区切りを決める。I/O の無い純粋な関数。
//! - [`redo_jobs`]・[`redo_remove_ops`]・[`Writes::redo_ledgers_job`]: job を読む・区切りを外す・書き直す。
//!
//! 済んだかは時刻で決めない (頼んだ時刻より後の台帳を済んだとすると、時計が戻ったときに済まない区切りが残るため)。
//! 区切りを外すのは、その区切りの台帳を今の選択で `complete` か `failed` で書いた依頼 (同じ `Immediate`) と、区切りが
//! 無くなったときだけ。job はほかの job と同じくジャーナルに書かない。

use std::collections::BTreeSet;

use evorag_store::{BodyError, BodyPatch, Envelope, Read, ReadTxn, WriteOp};
use evorag_types::{Id, Timestamp};
use serde::Deserialize;

use crate::kinds::{JOB_REDO_LEDGERS, JobBody, KIND_JOB};
use crate::read::MemoryError;
use crate::write::Writes;

/// 今ある区切り 1 つの判定 ([`plan_calls`] に、区切りの最初の往復の順 (古い順) に並べて渡す)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RedoSegment {
    pub id: Id,
    /// 呼び直すかの判定 (04 §5.2.1 の `needs_call`) が真。
    pub needs_call: bool,
    /// 区切りはあるが、今は呼ばずに置く (全部を送れなかった区切りを往復が変わるまで飛ばす、区切りを決められなかった
    /// セッションの区切り)。job からは外さない。
    pub held: bool,
}

/// 呼ぶ区切りと、job から外す区切り。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RedoPlan {
    /// 呼ぶ区切りの順: `needs_call` が真の区切り (新しい区切りを含む) を渡した順に、その後に job の区切りを渡した順
    /// (古い順) に。同じ区切りは 1 度だけ。
    pub call: Vec<Id>,
    /// job にあるのに、今ある区切りに無い区切り (セッションの削除・末尾の区切りの作り直し)。呼ばずに外す。ID の順。
    pub gone: Vec<Id>,
}

/// 呼ぶ区切りの順と、job から外す区切りを決める (04 §5.2.1 の「呼び直しの job」の呼ぶ判定と外す時機)。
///
/// `segments` は今ある区切り (最初の往復の順)、`redo` は job の `ids` (job が無ければ空)。job の区切りは、`needs_call`
/// が偽でも呼ぶ。
#[must_use]
pub fn plan_calls(segments: &[RedoSegment], redo: &BTreeSet<Id>) -> RedoPlan {
    let mut seen: BTreeSet<Id> = BTreeSet::new();
    let mut call: Vec<Id> = Vec::new();
    for s in segments.iter().filter(|s| s.needs_call && !s.held) {
        if seen.insert(s.id) {
            call.push(s.id);
        }
    }
    for s in segments.iter().filter(|s| !s.held && redo.contains(&s.id)) {
        if seen.insert(s.id) {
            call.push(s.id);
        }
    }
    let present: BTreeSet<Id> = segments.iter().map(|s| s.id).collect();
    RedoPlan {
        call,
        gone: redo.difference(&present).copied().collect(),
    }
}

/// 残っている呼び直しの job 1 つ (封筒と `ids`)。
#[derive(Debug, Clone, PartialEq)]
pub struct RedoJob {
    pub envelope: Envelope,
    pub ids: Vec<Id>,
}

/// 残っている呼び直しの job (ふつうは 1 つ。ID の順)。本体の `task` と `ids` だけを読む (知らない項目は封筒に残る)。
///
/// # Errors
/// 記録を読めないとき。
pub fn redo_jobs(tx: &ReadTxn<'_>) -> Result<Vec<RedoJob>, MemoryError> {
    #[derive(Deserialize)]
    struct Head {
        task: String,
        #[serde(default)]
        ids: Vec<Id>,
    }
    let mut out = Vec::new();
    tx.for_each(KIND_JOB, |r| {
        if let Read::Ok(e) = r
            && let Ok(h) = e.body_as::<Head>()
            && h.task == JOB_REDO_LEDGERS
        {
            out.push(RedoJob {
                envelope: e,
                ids: h.ids,
            });
        }
        true
    })?;
    Ok(out)
}

/// job の区切りの集合 (すべての呼び直しの job の `ids` を合わせたもの)。
#[must_use]
pub fn redo_ids(jobs: &[RedoJob]) -> BTreeSet<Id> {
    jobs.iter().flat_map(|j| j.ids.iter().copied()).collect()
}

/// job から区切り `remove` を外す操作 (外す区切りの無い job は変えない。`ids` が空になった job は消す)。台帳を書く
/// 依頼か、無くなった区切りを外す依頼に入れる。`ids` だけを差し替える (本体の知らない項目を残す)。
///
/// # Errors
/// 値を CBOR にできないとき。
pub fn redo_remove_ops(
    jobs: &[RedoJob],
    remove: &BTreeSet<Id>,
    now: Timestamp,
) -> Result<Vec<WriteOp>, BodyError> {
    let mut ops = Vec::new();
    for j in jobs {
        let left: Vec<Id> = j
            .ids
            .iter()
            .copied()
            .filter(|id| !remove.contains(id))
            .collect();
        if left.len() == j.ids.len() {
            continue;
        }
        if left.is_empty() {
            ops.push(WriteOp::Delete {
                kind: KIND_JOB.into(),
                id: j.envelope.id,
            });
        } else {
            ops.push(WriteOp::Patch {
                kind: KIND_JOB.into(),
                id: j.envelope.id,
                fields: BodyPatch::new().set("ids", &left)?,
                updated_at: Some(now),
            });
        }
    }
    Ok(ops)
}

impl Writes<'_> {
    /// 呼び直しの job を書く操作 (`evorag rebuild --ledgers`)。残っている呼び直しの job (`existing`) を消し、`ids` (頼んだ
    /// 時点のすべての区切り) の job を 1 つ書く (もう一度頼んだら置き換える。1 つの根に 1 つだけ)。`ids` が空なら、
    /// 消すだけ。`Immediate` の依頼で送る。
    ///
    /// # Errors
    /// 本体を CBOR にできないとき。
    pub fn redo_ledgers_job(
        &self,
        existing: &[RedoJob],
        ids: Vec<Id>,
    ) -> Result<Vec<WriteOp>, BodyError> {
        let mut ops: Vec<WriteOp> = existing
            .iter()
            .map(|j| WriteOp::Delete {
                kind: KIND_JOB.into(),
                id: j.envelope.id,
            })
            .collect();
        if !ids.is_empty() {
            let mut e = Envelope::new(self.ids.next_id(), KIND_JOB, 1, self.clock.now(), "");
            e.set_body(&JobBody {
                task: JOB_REDO_LEDGERS.into(),
                ids,
                directive: None,
            })?;
            ops.push(WriteOp::Put(e));
        }
        Ok(ops)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> Id {
        let mut b = [0u8; 16];
        b[15] = n;
        Id::from_bytes(b)
    }

    fn seg(n: u8, needs_call: bool) -> RedoSegment {
        RedoSegment {
            id: id(n),
            needs_call,
            held: false,
        }
    }

    fn set(ns: &[u8]) -> BTreeSet<Id> {
        ns.iter().map(|n| id(*n)).collect()
    }

    fn ids(ns: &[u8]) -> Vec<Id> {
        ns.iter().map(|n| id(*n)).collect()
    }

    /// job の区切りは `needs_call` が偽でも呼び、`needs_call` が真の区切り (新しい区切りを含む) をすべて呼んだ後に、
    /// 古い順に呼ぶ。両方に当たる区切りは 1 度だけ、先の順で呼ぶ。
    ///
    /// verifies: 04 §5.2.1 (呼び直しの job の呼ぶ判定と順)
    #[test]
    fn job_segments_follow_the_needed_ones_in_order() {
        let segments = [
            seg(1, false),
            seg(2, true),
            seg(3, false),
            seg(4, false),
            seg(5, true),
        ];
        let plan = plan_calls(&segments, &set(&[4, 1, 2]));
        assert_eq!(plan.call, ids(&[2, 5, 1, 4]));
        assert!(plan.gone.is_empty());
        // job が無ければ `needs_call` の区切りだけ。
        assert_eq!(plan_calls(&segments, &BTreeSet::new()).call, ids(&[2, 5]));
    }

    /// 無くなった区切りは呼ばずに外し、置いておく区切り (全部を送れなかった区切りなど) は呼ばずに残す。
    ///
    /// verifies: 04 §5.2.1 (区切りが無くなったら、呼ばずに外す)
    #[test]
    fn vanished_segments_are_dropped_and_held_ones_are_kept() {
        let mut held = seg(2, true);
        held.held = true;
        let segments = [seg(1, false), held, seg(3, false)];
        let plan = plan_calls(&segments, &set(&[9, 2, 3, 7]));
        assert_eq!(plan.call, ids(&[3]), "the held segment is not called");
        assert_eq!(
            plan.gone,
            ids(&[7, 9]),
            "only the vanished ones are dropped"
        );
    }

    /// 区切りが 1 つも無ければ、job のすべての区切りを外す。job も区切りも無ければ何もしない。
    #[test]
    fn nothing_left_drops_the_whole_job() {
        let plan = plan_calls(&[], &set(&[1, 2]));
        assert!(plan.call.is_empty());
        assert_eq!(plan.gone, ids(&[1, 2]));
        assert_eq!(plan_calls(&[], &BTreeSet::new()), RedoPlan::default());
    }

    fn job(n: u8, members: &[u8]) -> RedoJob {
        let mut e = Envelope::new(id(100 + n), KIND_JOB, 1, Timestamp::from_millis(1), "");
        e.set_body(&JobBody {
            task: JOB_REDO_LEDGERS.into(),
            ids: ids(members),
            directive: None,
        })
        .expect("a body");
        RedoJob {
            envelope: e,
            ids: ids(members),
        }
    }

    /// 外す区切りのある job は `ids` だけを差し替え、空になった job は消す。外す区切りの無い job は変えない。
    ///
    /// verifies: 04 §5.2.1 (`ids` から外す・空になった依頼で job を消す)
    #[test]
    fn removing_segments_patches_or_deletes_the_job() {
        let jobs = [job(1, &[1, 2, 3]), job(2, &[4]), job(3, &[5])];
        let ops = redo_remove_ops(&jobs, &set(&[2, 4]), Timestamp::from_millis(9)).expect("ops");
        assert_eq!(ops.len(), 2, "{ops:?}");
        match &ops[0] {
            WriteOp::Patch {
                kind,
                id: j,
                fields,
                updated_at,
            } => {
                assert_eq!((kind.as_str(), *j), (KIND_JOB, id(101)));
                assert_eq!(*updated_at, Some(Timestamp::from_millis(9)));
                let mut e = jobs[0].envelope.clone();
                e.apply_patch(fields).expect("patch");
                let b: JobBody = e.body_as().expect("a body");
                assert_eq!(b.ids, ids(&[1, 3]));
                assert_eq!(b.task, JOB_REDO_LEDGERS);
            }
            other => panic!("not a patch: {other:?}"),
        }
        assert!(matches!(
            &ops[1],
            WriteOp::Delete { kind, id: j } if kind == KIND_JOB && *j == id(102)
        ));
        assert!(
            redo_remove_ops(&jobs, &set(&[8]), Timestamp::from_millis(9))
                .expect("ops")
                .is_empty()
        );
    }
}
