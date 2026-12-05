//! 学習の置き場所への忘れる・削除の波及のうち、段 3 の候補 (`learned`) の分 (13 §12、04 §5.10 の「忘れる・private・
//! 削除」)。純粋な関数で、呼び手 (`evorag-core` の忘れる・セッションの削除の書き込み) が同じトランザクションに入れる。
//!
//! 作りの細目 (M6.8、13 §12 に書いた): M6.7 の `learning_forget_deletes(LearningPurge{turns, forgets, vanished})` に
//! 差し込む口。忘れるの `vks` (値の鍵と照合の鍵の 16 進) と、消えたターン (伏せ字にした・消したセッションの
//! ターン) を受けて、消す段 3 の候補の ID を返す。支えた根拠の一部でも当たる候補は消す (残りの根拠での数え直しは、
//! 次の短い待機の導き直しで行う。数え直すまでは採れない)。却下の写し (`rejected`) は語を持たず、同じ候補を繰り返さない
//! 印なので残す。採用の記録 (`adoption`) の対応付けは書き換えず、導出の時点で使わない
//! (`evorag_memory::LearnedMaps::usable`)。

use std::collections::BTreeSet;

use evorag_memory::{LEARNED_CANDIDATE, LearnedBody};
use evorag_types::Id;

use crate::{STAGE_DICTIONARY, STAGE_ENTITY_ALIAS};

/// 忘れるの `vks` (16 進) と消えたターン `turns` に当たる段 3 の候補 (`learned`) の ID (ID の順)。
#[must_use]
pub fn learned_purge<'a>(
    learned: impl IntoIterator<Item = (Id, &'a LearnedBody)>,
    vks: &BTreeSet<String>,
    turns: &BTreeSet<Id>,
) -> Vec<Id> {
    let mut out: Vec<Id> = learned
        .into_iter()
        .filter(|(_, b)| {
            (b.stage == STAGE_DICTIONARY || b.stage == STAGE_ENTITY_ALIAS)
                && b.state == LEARNED_CANDIDATE
        })
        .filter(|(_, b)| {
            b.payload.src_vks.iter().any(|v| vks.contains(v))
                || b.support.units.iter().any(|u| vks.contains(&u.vk))
                || b.support.src.iter().any(|s| turns.contains(&s.turn))
        })
        .map(|(id, _)| id)
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use evorag_memory::{LEARNED_REJECTED, LearnedPayload, LearnedSupport, SrcRev, UnitKeyRef};

    use super::*;
    use crate::STAGE_RECALL;

    fn body(stage: &str, state: &str, vks: &[&str], turns: &[u8]) -> LearnedBody {
        LearnedBody {
            stage: stage.into(),
            scope: "root".into(),
            payload: LearnedPayload {
                src_vks: vks.iter().map(|s| (*s).to_owned()).collect(),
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
                    vk: "u1".into(),
                }],
                count: 1,
            },
            eval: None,
            state: state.into(),
            rules: 1,
        }
    }

    /// verifies: 13 §12 (忘れた値・消えたターンに支えられた段 3 の候補を消す。却下の印と段 1 は対象外)
    #[test]
    fn candidates_backed_by_forgotten_values_or_gone_turns_are_purged() {
        let id = |n: u8| Id::from_bytes([n; 16]);
        let b1 = body(STAGE_DICTIONARY, LEARNED_CANDIDATE, &["v1"], &[]);
        let b2 = body(STAGE_ENTITY_ALIAS, LEARNED_CANDIDATE, &[], &[7]);
        let b3 = body(STAGE_DICTIONARY, LEARNED_REJECTED, &["v1"], &[]);
        let b4 = body(STAGE_RECALL, LEARNED_CANDIDATE, &["v1"], &[]);
        let b5 = body(STAGE_DICTIONARY, LEARNED_CANDIDATE, &["v9"], &[]);
        let all = [
            (id(1), &b1),
            (id(2), &b2),
            (id(3), &b3),
            (id(4), &b4),
            (id(5), &b5),
        ];
        let vks = BTreeSet::from(["v1".to_owned()]);
        let turns = BTreeSet::from([id(7)]);
        assert_eq!(learned_purge(all, &vks, &turns), vec![id(1), id(2)]);
        // 単位の鍵の値の鍵でも当たる。
        let vks = BTreeSet::from(["u1".to_owned()]);
        assert_eq!(
            learned_purge([(id(5), &b5)], &vks, &BTreeSet::new()),
            vec![id(5)]
        );
    }
}
