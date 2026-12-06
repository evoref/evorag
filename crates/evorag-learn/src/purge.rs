//! 学習の置き場所への忘れる・削除の波及のうち、段 3 の候補 (`learned`) の分 (13 §12、04 §5.10 の「忘れる・private・
//! 削除」)。呼び手 (`evorag-core` の忘れる・起動の当て直し・セッションの削除の書き込み) が同じトランザクションに入れる。
//!
//! 作りの細目 (M6.8、13 §12 に書いた): M6.7 の `learning_forget_deletes(LearningPurge{turns, forgets, vanished})` の
//! 判定 (支えがすべて消える候補を消す) に、段 3 の候補の判定 ([`learned_purge`]。支えの一部でも当たれば消す) を足す。
//! `evorag-memory` は `evorag-learn` に依らない (層、02 §4.2) ので、2 つを合わせた口は [`forget_deletes`] に置き、
//! 呼び手はこれを使う。
//!
//! - 支えた根拠の一部でも当たる候補は消す (残りの根拠での数え直しは、次の短い待機の導き直しで行う。数え直すまでは
//!   採れない)。
//! - **印を解いた忘れる** (`unblock`) は、M6.7 と同じく解く前の根拠にだけ当てる (04 §7.2・§7.5 の `applies_at`)。
//!   根拠のターンを持つ候補 (entity の別名) は、支えの最も新しいターンが `unblock` の指示より前のときだけ当てる。
//!   根拠のターンを持たない候補 (辞書の写し。支えは単位の鍵) には、印を解いた忘れるの値の鍵を当てない (解いた後に
//!   言い直した値の単位で作り直した候補を、起動のたびの当て直しで消さないため)。解く前の根拠だけの単位は、当て直しで
//!   消えるので「消える単位の鍵」(`vanished`) で当たる。
//! - 却下の写し (`rejected`) は語を持たず、同じ候補を繰り返さない印なので残す。採用の記録 (`adoption`) の対応付けは
//!   書き換えず、導出の時点で使わない (`evorag_memory::LearnedMaps::usable`)。
//! - 消すのは `learned_delete_ops` (封筒と副索引) で、M6.7 の判定がすでに消す候補は重ねない。

use std::collections::BTreeSet;

use evorag_memory::{
    KIND_LEARNED, LEARNED_CANDIDATE, LearnedBody, LearningPurge, MemoryError, ValueKey,
    learned_delete_ops, learning_forget_deletes,
};
use evorag_store::{Read, ReadTxn, WriteOp};
use evorag_types::Id;

use crate::{STAGE_DICTIONARY, STAGE_ENTITY_ALIAS};

/// 値の鍵 `vk` (16 進) が、根拠のターン `at` の記録に当たる忘れるの `vks` にあるか。印を解いた忘れるは、`at` が
/// `unblock` の指示より前のときだけ当てる (`at` の無い記録には当てない。モジュールの説明)。
fn hit(p: &LearningPurge<'_>, vk: &str, at: Option<Id>) -> bool {
    let Some(v) = ValueKey::from_hex(vk) else {
        return false;
    };
    p.forgets.iter().any(|f| {
        f.vks.contains(&v)
            && match (f.unblocked, at) {
                (None, _) => true,
                (Some(u), Some(t)) => t < u,
                (Some(_), None) => false,
            }
    })
}

/// 段 3 の候補 (`candidate`) のうち、忘れるの `vks`・消えたターン・消える単位の鍵のどれかに支えの一部でも当たる
/// ものの ID (ID の順)。
#[must_use]
pub fn learned_purge<'a>(
    learned: impl IntoIterator<Item = (Id, &'a LearnedBody)>,
    p: &LearningPurge<'_>,
) -> Vec<Id> {
    let mut out: Vec<Id> = learned
        .into_iter()
        .filter(|(_, b)| {
            (b.stage == STAGE_DICTIONARY || b.stage == STAGE_ENTITY_ALIAS)
                && b.state == LEARNED_CANDIDATE
        })
        .filter(|(_, b)| {
            let s = &b.support;
            let at = s.src.iter().map(|t| t.turn).max();
            s.src.iter().any(|t| p.turns.contains(&t.turn))
                || b.payload.src_vks.iter().any(|v| hit(p, v, at))
                || s.units
                    .iter()
                    .any(|u| hit(p, &u.vk, at) || p.vanished.contains(u))
        })
        .map(|(id, _)| id)
        .collect();
    out.sort();
    out
}

/// 忘れる・起動の当て直しで消す学習の記録の操作: M6.7 の判定 (`learning_forget_deletes`) に、段 3 の候補の判定
/// ([`stage3_deletes`]) を足したもの。読めない記録は消さない (M6.7 と同じ)。
///
/// # Errors
/// 読み取りに失敗したとき。
pub fn forget_deletes(
    tx: &ReadTxn<'_>,
    p: &LearningPurge<'_>,
) -> Result<Vec<WriteOp>, MemoryError> {
    let mut ops = learning_forget_deletes(tx, p)?;
    let more = stage3_deletes(tx, p, &ops)?;
    ops.extend(more);
    Ok(ops)
}

/// 段 3 の候補のうち [`learned_purge`] に当たるものを消す操作 (封筒と副索引)。`already` の操作がすでに消す記録は
/// 重ねない (セッションの削除は、M6.7 の判定を入れた `delete_session_keyed` の操作を渡す)。
///
/// # Errors
/// 読み取りに失敗したとき。
pub fn stage3_deletes(
    tx: &ReadTxn<'_>,
    p: &LearningPurge<'_>,
    already: &[WriteOp],
) -> Result<Vec<WriteOp>, MemoryError> {
    let done: BTreeSet<Id> = already
        .iter()
        .filter_map(|op| match op {
            WriteOp::Delete { kind, id } if kind == KIND_LEARNED => Some(*id),
            _ => None,
        })
        .collect();
    let mut all = Vec::new();
    tx.for_each(KIND_LEARNED, |x| {
        if let Read::Ok(e) = x
            && !done.contains(&e.id)
            && let Ok(b) = e.body_as::<LearnedBody>()
        {
            all.push((e, b));
        }
        true
    })?;
    let hits: BTreeSet<Id> = learned_purge(all.iter().map(|(e, b)| (e.id, b)), p)
        .into_iter()
        .collect();
    Ok(all
        .iter()
        .filter(|(e, _)| hits.contains(&e.id))
        .flat_map(|(e, _)| learned_delete_ops(e))
        .collect())
}

#[cfg(test)]
mod tests {
    use evorag_memory::{
        LEARNED_REJECTED, LearnedPayload, LearnedSupport, PurgeForget, SrcRev, UnitKeyRef, UnitKeys,
    };

    use super::*;
    use crate::STAGE_RECALL;

    fn hex(n: u8) -> String {
        format!("{n:02x}").repeat(32)
    }

    fn body(stage: &str, state: &str, vks: &[u8], turns: &[u8]) -> LearnedBody {
        LearnedBody {
            stage: stage.into(),
            scope: "root".into(),
            payload: LearnedPayload {
                src_vks: vks.iter().map(|n| hex(*n)).collect(),
                ..LearnedPayload::default()
            },
            support: LearnedSupport {
                src: turns
                    .iter()
                    .map(|n| SrcRev {
                        turn: Id::from_bytes([*n; 16]),
                        rev: 0,
                    })
                    .collect(),
                units: vec![UnitKeyRef {
                    entity: "self".into(),
                    aspect: "m".into(),
                    vk: hex(0x51),
                }],
                count: 1,
            },
            eval: None,
            state: state.into(),
            rules: 1,
        }
    }

    fn id(n: u8) -> Id {
        Id::from_bytes([n; 16])
    }

    fn vks(n: &[u8]) -> BTreeSet<ValueKey> {
        n.iter()
            .filter_map(|n| ValueKey::from_hex(&hex(*n)))
            .collect()
    }

    /// verifies: 13 §12 (忘れた値・消えたターンに支えられた段 3 の候補を消す。却下の印と段 1 は対象外)
    #[test]
    fn candidates_backed_by_forgotten_values_or_gone_turns_are_purged() {
        let b1 = body(STAGE_DICTIONARY, LEARNED_CANDIDATE, &[1], &[]);
        let b2 = body(STAGE_ENTITY_ALIAS, LEARNED_CANDIDATE, &[], &[7]);
        let b3 = body(STAGE_DICTIONARY, LEARNED_REJECTED, &[1], &[]);
        let b4 = body(STAGE_RECALL, LEARNED_CANDIDATE, &[1], &[]);
        let b5 = body(STAGE_DICTIONARY, LEARNED_CANDIDATE, &[9], &[]);
        let all = [
            (id(1), &b1),
            (id(2), &b2),
            (id(3), &b3),
            (id(4), &b4),
            (id(5), &b5),
        ];
        let forgotten = vks(&[1]);
        let forgets = [PurgeForget {
            vks: &forgotten,
            unblocked: None,
        }];
        let turns = BTreeSet::from([id(7)]);
        let none = UnitKeys::default();
        let p = LearningPurge {
            turns: &turns,
            forgets: &forgets,
            vanished: &none,
        };
        assert_eq!(learned_purge(all, &p), vec![id(1), id(2)]);
        // 単位の鍵の値の鍵でも当たる。
        let unit = vks(&[0x51]);
        let forgets = [PurgeForget {
            vks: &unit,
            unblocked: None,
        }];
        let empty = BTreeSet::new();
        let p = LearningPurge {
            turns: &empty,
            forgets: &forgets,
            vanished: &none,
        };
        assert_eq!(learned_purge([(id(5), &b5)], &p), vec![id(5)]);
    }

    /// verifies: 13 §12 (印を解いた忘れるは、解く前の根拠の候補にだけ当てる。根拠のターンの無い写しには当てない)
    #[test]
    fn unblocked_forgets_reach_only_earlier_support() {
        let early = body(STAGE_ENTITY_ALIAS, LEARNED_CANDIDATE, &[1], &[3]);
        let late = body(STAGE_ENTITY_ALIAS, LEARNED_CANDIDATE, &[1], &[9]);
        let dict = body(STAGE_DICTIONARY, LEARNED_CANDIDATE, &[1], &[]);
        let forgotten = vks(&[1]);
        let forgets = [PurgeForget {
            vks: &forgotten,
            unblocked: Some(id(5)),
        }];
        let empty = BTreeSet::new();
        let none = UnitKeys::default();
        let p = LearningPurge {
            turns: &empty,
            forgets: &forgets,
            vanished: &none,
        };
        assert_eq!(
            learned_purge([(id(1), &early), (id(2), &late), (id(3), &dict)], &p),
            vec![id(1)]
        );
    }
}
