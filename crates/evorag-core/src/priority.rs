//! 優先度を core で求める (04 §5.8、05 §3.8 の 4、v0.6)。
//!
//! - 単位の優先度の言及の数のために、根拠のターンの長い一度の入力の範囲 (`obs.long_inputs`) を読む。
//! - 詰める順: 採った往復を値の組に分け、組の中だけを往復の優先度で並べ直す (関係の判定・帯・候補は変えない)。
//!
//! 記録は持たない (成分はどれも単位・指示・正本から読むときに求める)。

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::ops::Range;

use evorag_memory::priority::{UnitPriority, in_long_input, unit_priority};
use evorag_memory::{
    FEEDBACK_ATTACH, FEEDBACK_IRRELEVANT, KIND_RECALL_FEEDBACK, KIND_TURN, KIND_UNIT,
    LOOKUP_UNIT_SRC, RecallFeedbackBody, TurnBody, UnitBody,
};
use evorag_store::key::Part;
use evorag_store::{LookupRange, Read, ReadTxn};
use evorag_types::Id;

/// 組の幅の割合 `r` の既定 (05 §3.8 の 4。開発側の表に値が無いとき)。
pub(crate) const GROUP_RATIO: f64 = 0.25;

/// 明示の対の問いが「近い」とみなす Jaccard 係数の下限 (05 §3.8 の 4)。
pub(crate) const PAIR_JACCARD: f64 = 0.5;

/// 根拠のターンの長い一度の入力の範囲を、読んだターンごとに覚えて答える。
pub(crate) struct LongInputs<'r, 't> {
    r: &'r ReadTxn<'t>,
    cache: RefCell<HashMap<Id, Vec<Range<u32>>>>,
}

impl<'r, 't> LongInputs<'r, 't> {
    pub(crate) fn new(r: &'r ReadTxn<'t>) -> Self {
        Self {
            r,
            cache: RefCell::new(HashMap::new()),
        }
    }

    /// 根拠 `a` の値の範囲が、そのターンの長い一度の入力の範囲に掛かるか。読めないターンは掛からないとみなす
    /// (優先度は判定に効かないので、読めないことで単位を下げない)。範囲は今の改訂の位置で比べる (伏せ字で写し
    /// 直した範囲。根拠の改訂の番号が違っても同じ位置で比べる、作りの細目)。
    pub(crate) fn is_long(&self, a: &evorag_memory::Anchor) -> bool {
        let mut cache = self.cache.borrow_mut();
        let ranges = cache
            .entry(a.turn)
            .or_insert_with(|| match self.r.get(KIND_TURN, a.turn) {
                Ok(Some(Read::Ok(e))) => e
                    .body_as::<TurnBody>()
                    .ok()
                    .and_then(|b| b.obs)
                    .map(|o| o.long_inputs.iter().map(|r| r.start..r.end).collect())
                    .unwrap_or_default(),
                _ => Vec::new(),
            });
        in_long_input(a, ranges)
    }

    /// 単位 `id` の優先度。`use_pinned` が偽なら固定の印を見ない (`memory.priority = false`)。
    pub(crate) fn rank(&self, id: Id, body: &UnitBody, use_pinned: bool) -> UnitPriority {
        unit_priority(id, body, use_pinned, |a| self.is_long(a))
    }
}

/// 往復の優先度 (05 §3.8 の 4、04 §5.8 の「往復の優先度」)。辞書順で大きいほど高い。
///
/// 作りの細目 (M6.6): 明示の対の値を先に、次にその往復のターンを根拠に持つ private でない単位のうち最も高い
/// (`pinned`, 言及の数) を比べる。単位の優先度の残りの成分 (根拠の最も新しいターンと単位の ID) は、往復どうしの
/// 比べでは使わない (同点の決め手は、往復の値の高い順・新しい順にする)。単位が無ければ最低 (`None`)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ExchangePriority {
    pub pair: i32,
    pub unit: Option<(bool, u32)>,
}

/// 詰める順を決める往復 1 つ (値の高い順に渡す)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PackItem {
    /// 往復の代表のターン (新しさの決め手)。
    pub rep: Id,
    /// リランクの生の値。
    pub score: f32,
    pub priority: ExchangePriority,
}

/// 詰める順 (05 §3.8 の 4): `items` (値の高い順) を最上位から順に組に分け (組の最初の値 − `delta` 以上の続き)、
/// 組の中だけを往復の優先度の高い順 (同じなら値の高い順、同じなら新しい順) に並べ直す。組の順は変えない。
/// 返すのは並べ直した後の `items` の添え字の並び。
pub(crate) fn pack_order(items: &[PackItem], delta: f64) -> Vec<usize> {
    let mut out = Vec::with_capacity(items.len());
    let mut i = 0;
    while i < items.len() {
        let first = f64::from(items[i].score);
        let mut j = i + 1;
        while j < items.len() && f64::from(items[j].score) >= first - delta {
            j += 1;
        }
        let mut group: Vec<usize> = (i..j).collect();
        group.sort_by(|&a, &b| {
            let (x, y) = (&items[a], &items[b]);
            y.priority
                .cmp(&x.priority)
                .then(y.score.total_cmp(&x.score))
                .then(y.rep.cmp(&x.rep))
        });
        out.extend(group);
        i = j;
    }
    out
}

/// 並べ直しで前へ動いた往復の代表のターン (観測値の `packed.reordered`、05 §3.6)。並べ直した後の順。
pub(crate) fn moved_forward(items: &[PackItem], order: &[usize]) -> Vec<Id> {
    order
        .iter()
        .enumerate()
        .filter(|&(pos, &i)| pos < i)
        .map(|(_, &i)| items[i].rep)
        .collect()
}

/// 内容の単位 (05 §2.1。ひらがなだけでない単位) の集合。
pub(crate) fn content_terms(text: &str) -> BTreeSet<String> {
    evorag_retrieval::normalize::units(text)
        .into_iter()
        .filter(|u| u.content)
        .map(|u| u.term)
        .collect()
}

/// 2 つの集合の Jaccard 係数 (どちらも空なら 0)。
pub(crate) fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    let union = a.union(b).count();
    if union == 0 {
        return 0.0;
    }
    #[allow(clippy::cast_precision_loss)]
    let r = a.intersection(b).count() as f64 / union as f64;
    r
}

/// 明示の対の値 (05 §3.8 の 4、04 §5.8): 想起への操作のうち、操作の問い (応答のターンが答える発話の本文) が今の問い
/// `query` と近い (内容の単位の集合の Jaccard 係数が 0.5 以上) ものだけを、往復ごとに、添えた +1・「無関係」−1 で
/// 足す。往復は `targets` (代表のターン) にあるものだけを数える。読めない記録は数えない。
pub(crate) fn pair_values(
    r: &ReadTxn<'_>,
    query: &str,
    targets: &BTreeSet<Id>,
) -> HashMap<Id, i32> {
    let mut out: HashMap<Id, i32> = HashMap::new();
    if targets.is_empty() {
        return out;
    }
    let now = content_terms(query);
    if now.is_empty() {
        return out;
    }
    let mut asked: HashMap<Id, Option<BTreeSet<String>>> = HashMap::new();
    let _ = r.for_each(KIND_RECALL_FEEDBACK, |x| {
        let Read::Ok(e) = x else {
            return true;
        };
        let Ok(b) = e.body_as::<RecallFeedbackBody>() else {
            return true;
        };
        let sign = match b.op.as_str() {
            FEEDBACK_ATTACH => 1,
            FEEDBACK_IRRELEVANT => -1,
            _ => return true,
        };
        if !targets.contains(&b.target) {
            return true;
        }
        let terms = asked
            .entry(b.answer)
            .or_insert_with(|| question_of(r, b.answer).map(|q| content_terms(&q)));
        if terms
            .as_ref()
            .is_some_and(|t| jaccard(&now, t) >= PAIR_JACCARD)
        {
            *out.entry(b.target).or_default() += sign;
        }
        true
    });
    out
}

/// 応答のターン `answer` が答える利用者の発話の本文。
pub(crate) fn question_of(r: &ReadTxn<'_>, answer: Id) -> Option<String> {
    let Ok(Some(Read::Ok(e))) = r.get(KIND_TURN, answer) else {
        return None;
    };
    let reply_to = e.body_as::<TurnBody>().ok()?.reply_to?;
    let Ok(Some(Read::Ok(u))) = r.get(KIND_TURN, reply_to) else {
        return None;
    };
    u.body_as::<TurnBody>().ok().map(|b| b.text)
}

/// ターン `turns` を根拠に持つ private でない単位のうち、最も高い (`pinned`, 言及の数)。単位が無ければ `None`。
pub(crate) fn exchange_unit_priority(
    r: &ReadTxn<'_>,
    long: &LongInputs<'_, '_>,
    turns: &[Id],
    use_pinned: bool,
) -> Option<(bool, u32)> {
    let mut seen: BTreeSet<Id> = BTreeSet::new();
    let mut best: Option<(bool, u32)> = None;
    for t in turns {
        let Ok(found) = r.lookup(
            KIND_UNIT,
            LOOKUP_UNIT_SRC,
            &LookupRange::Eq(Part::Id(*t)),
            false,
            None,
        ) else {
            continue;
        };
        for f in found {
            if !seen.insert(f.id) {
                continue;
            }
            let Ok(Some(Read::Ok(e))) = r.get(KIND_UNIT, f.id) else {
                continue;
            };
            let Ok(body) = e.body_as::<UnitBody>() else {
                continue;
            };
            if body.private {
                continue;
            }
            let p = long.rank(f.id, &body, use_pinned);
            best = best.max(Some((p.pinned, p.mentions)));
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> Id {
        let mut b = [0u8; 16];
        b[15] = n;
        Id::from_bytes(b)
    }

    fn item(n: u8, score: f32, pair: i32, unit: Option<(bool, u32)>) -> PackItem {
        PackItem {
            rep: id(n),
            score,
            priority: ExchangePriority { pair, unit },
        }
    }

    /// verifies: 05 §3.8 の 4 (組は最初の値から δ 以内の続き。組の中だけを優先度の高い順 (同じなら値の高い順・
    /// 新しい順) に並べ直し、組の順は変えない)
    #[test]
    fn groups_keep_their_order_and_reorder_inside() {
        let items = [
            item(1, 0.90, 0, None),
            item(2, 0.88, 0, Some((false, 2))),
            item(3, 0.80, 0, Some((true, 1))),
            item(4, 0.79, 0, None),
        ];
        // δ = 0.05: 組は {1, 2} と {3, 4}。
        let order = pack_order(&items, 0.05);
        assert_eq!(order, [1, 0, 2, 3]);
        assert_eq!(moved_forward(&items, &order), [id(2)]);
        // δ = 0: 組はどれも 1 つで、並びは変わらない。
        assert_eq!(pack_order(&items, 0.0), [0, 1, 2, 3]);
        // 固定が言及の数より先、明示の対が単位より先。
        let items = [
            item(1, 0.90, 0, Some((false, 5))),
            item(2, 0.89, 0, Some((true, 1))),
            item(3, 0.88, 1, None),
            item(4, 0.87, -1, Some((true, 9))),
        ];
        assert_eq!(pack_order(&items, 1.0), [2, 1, 0, 3]);
        // 同じ優先度は値の高い順、同じ値は新しい順。
        let items = [
            item(1, 0.5, 0, None),
            item(3, 0.5, 0, None),
            item(2, 0.6, 0, None),
        ];
        assert_eq!(pack_order(&items, 1.0), [2, 1, 0]);
    }

    /// verifies: 05 §3.8 の 4 (近いは、内容の単位の集合の Jaccard 係数が 0.5 以上。決定論)
    #[test]
    fn jaccard_of_content_terms() {
        let a = content_terms("京都の宿の予約");
        assert!(!a.is_empty());
        assert!((jaccard(&a, &a) - 1.0).abs() < f64::EPSILON);
        let b = content_terms("札幌の天気");
        assert!(jaccard(&a, &b) < PAIR_JACCARD);
        assert!(jaccard(&BTreeSet::new(), &BTreeSet::new()).abs() < f64::EPSILON);
    }
}
