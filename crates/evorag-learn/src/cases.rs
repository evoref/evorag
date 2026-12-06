//! 学習の事例 (`case`) の導き方 (13 §3.3、04 §5.10)。
//!
//! 段 1 の事例は、想起への操作 (帯から添えた = 正、「無関係」= 負、13 §3.1) 1 件から 1 件を作る。入力は、印を付けた
//! 応答のターンの観測値 (リランクした往復と生の値・リランカー・版)。本文は写さず、ID と数値だけを持つ。自動のラベル
//! (`used`・`cited`) は使わない (13 §3.2、S-18)。
//!
//! 作りの細目 (M6.8、13 §3.3 に書いた):
//! - `src` は問いのターンと、印を付けた応答のターンの `{turn, rev}` (この順)。目当ては印の往復 (`target.pair`)。
//! - リランクの値で判定した応答 (観測値にリランカーがあり、目当ての往復の値がある) の印だけを事例にする。縮退の
//!   構成の印は、反実仮想で計算できないので事例にしない (13 §7.1 の「使わないもの」)。
//! - 同じ応答と目当てに 2 件の印 (添えたと「無関係」) があると事例の ID が同じになるので、後の印 (ID の大きい
//!   記録) を採る。
//! - 入力の `versions` は数で書ける版だけ (観測値の `versions` の数で読める値と、しきい値の版 `threshold`)。

use std::collections::BTreeMap;

use evorag_memory::{CaseBody, CaseCandidate, CaseInput, CaseLabel, CaseTarget, SrcRev, case_id};
use evorag_types::Id;

use crate::{CASE_RULES, STAGE_RECALL};

/// 観測値の `versions` に足す、しきい値の版の名前 (事例の入力の `versions`)。
pub const VERSION_THRESHOLD: &str = "threshold";

/// 事例を 1 件作る材料 (想起への操作 1 件と、それを付けた応答の観測値)。
#[derive(Debug, Clone, PartialEq)]
pub struct FeedbackInput {
    /// 想起への操作の記録の ID (ラベルの `record`)。
    pub record: Id,
    /// 帯から添えた (正) か「無関係」(負) か。
    pub positive: bool,
    /// 印を付けた時刻 (UTC、ミリ秒)。
    pub at: i64,
    /// 問い (利用者の発話) のターン。
    pub query: SrcRev,
    /// 印を付けた応答のターン。
    pub answer: SrcRev,
    /// 目当ての往復 (を代表する発話のターン)。
    pub target: Id,
    /// 応答の観測値のリランクした往復と生の値 (値の高い順)。
    pub reranked: Vec<(Id, f32)>,
    /// 採点したリランカーの model_key。
    pub reranker: Option<String>,
    /// 使ったしきい値の版。
    pub threshold_version: Option<u32>,
    /// 観測値の `versions` (名前 → 版の文字列)。
    pub versions: BTreeMap<String, String>,
}

/// 段 1 の事例を作る。事例にしないとき (縮退の構成・目当ての値が無い) は `None`。
#[must_use]
pub fn recall_case(f: &FeedbackInput) -> Option<(Id, CaseBody)> {
    let reranker = f.reranker.clone()?;
    if !f.reranked.iter().any(|(id, _)| *id == f.target) {
        return None;
    }
    let src = vec![f.query, f.answer];
    let target = CaseTarget {
        pair: Some(f.target),
        units: Vec::new(),
    };
    let mut versions: BTreeMap<String, u32> = f
        .versions
        .iter()
        .filter_map(|(k, v)| v.parse::<u32>().ok().map(|n| (k.clone(), n)))
        .collect();
    if let Some(v) = f.threshold_version {
        versions.insert(VERSION_THRESHOLD.to_owned(), v);
    }
    let id = case_id(STAGE_RECALL, &src, &target);
    Some((
        id,
        CaseBody {
            stage: STAGE_RECALL.to_owned(),
            src,
            input: CaseInput {
                query: Some(f.query.turn),
                candidates: f
                    .reranked
                    .iter()
                    .map(|(pair, score)| CaseCandidate {
                        pair: *pair,
                        score: Some(*score),
                    })
                    .collect(),
                reranker: Some(reranker),
                versions,
            },
            target,
            label: CaseLabel {
                positive: f.positive,
                record: f.record,
            },
            at: f.at,
            rules: CASE_RULES,
        },
    ))
}

/// 材料の全体から、あるべき段 1 の事例 (ID → 本体)。同じ ID になる印は後の記録を採る。全件の導出と、増えた分だけの
/// 導出 (材料を一部に絞って呼ぶ) は、どちらもこの関数で作るので、同じ材料からは同じ事例になる (AC-FR-601-1)。
#[must_use]
pub fn wanted<'a>(inputs: impl IntoIterator<Item = &'a FeedbackInput>) -> BTreeMap<Id, CaseBody> {
    let mut out: BTreeMap<Id, CaseBody> = BTreeMap::new();
    for f in inputs {
        let Some((id, body)) = recall_case(f) else {
            continue;
        };
        match out.get(&id) {
            Some(prev) if prev.label.record > body.label.record => {}
            _ => {
                out.insert(id, body);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> Id {
        Id::from_bytes([n; 16])
    }

    fn input(record: u8, positive: bool) -> FeedbackInput {
        FeedbackInput {
            record: id(record),
            positive,
            at: 1_000,
            query: SrcRev {
                turn: id(1),
                rev: 0,
            },
            answer: SrcRev {
                turn: id(2),
                rev: 0,
            },
            target: id(9),
            reranked: vec![(id(8), 0.9), (id(9), 0.4)],
            reranker: Some("rr".into()),
            threshold_version: Some(3),
            versions: BTreeMap::from([
                ("recall".to_owned(), "4".to_owned()),
                ("fingerprint".to_owned(), "abcd".to_owned()),
            ]),
        }
    }

    #[test]
    fn a_feedback_becomes_one_case_without_text() {
        let (cid, b) = recall_case(&input(5, false)).unwrap();
        assert_eq!(cid, case_id(STAGE_RECALL, &b.src, &b.target));
        assert_eq!(b.input.query, Some(id(1)));
        assert_eq!(b.input.candidates.len(), 2);
        assert_eq!(
            b.input.versions,
            BTreeMap::from([("recall".to_owned(), 4), ("threshold".to_owned(), 3)])
        );
        assert!(!b.label.positive);
    }

    #[test]
    fn degraded_answers_make_no_case() {
        let mut f = input(5, true);
        f.reranker = None;
        assert!(recall_case(&f).is_none());
        let mut f = input(5, true);
        f.target = id(7);
        assert!(recall_case(&f).is_none());
    }

    #[test]
    fn the_later_mark_wins_on_the_same_case() {
        let a = input(5, true);
        let b = input(6, false);
        let w = wanted([&b, &a]);
        assert_eq!(w.len(), 1);
        assert!(!w.values().next().unwrap().label.positive);
    }
}
