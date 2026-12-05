//! 優先度 (04 §5.8、v0.6) の純粋な関数。
//!
//! 記録 (`priority`) は持たず、成分 (`pinned`・言及の数・根拠の最も新しいターン) を単位から読むときに求める。
//! 優先度は関係の判定 (リランクの値としきい値) を覆さず、候補を足すことにも使わない。使うのは、詰める順
//! (05 §3.8 の 4) と、プロファイルで同じ属性の多値から入れる順 (04 §5.4 の「予算」) だけ。

use std::collections::BTreeSet;

use evorag_types::Id;

use crate::unit::{Anchor, AnchorKind, UnitBody};

/// 優先度の版 (観測値の `packed.priority_version`、05 §3.6)。成分・比べ方・詰める順の組の作り方を変えたら上げる。
pub const PRIORITY_VERSION: u32 = 1;

/// 単位の優先度を求める関数 (単位の ID と本体から)。
pub type RankFn<'a> = &'a dyn Fn(Id, &UnitBody) -> UnitPriority;

/// 単位の優先度 (04 §5.8): (`pinned` が真か, 言及の数, 根拠の最も新しいターンの ID, 単位の ID) の辞書順で、
/// 大きいほど高い。数値の重みにしない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnitPriority {
    /// 固定の印 (`pinned`)。`memory.priority = false` のときは呼び手が偽にする。
    pub pinned: bool,
    /// 言及の数 ([`mentions`])。
    pub mentions: u32,
    /// 根拠の最も新しいターン (同点の決め手)。
    pub latest: Option<Id>,
    /// 単位の ID (最後の決め手)。
    pub unit: Id,
}

/// 言及の数 (04 §5.8 の表): 根拠 (`anchors`) のうち種類 `said` で、長い一度の入力の範囲 (§5.2) でない根拠の、
/// 別のターンの数。`is_long` は根拠が長い一度の入力の範囲にあるか (呼び手が発話のターンの `obs.long_inputs` で
/// 決める)。
#[must_use]
pub fn mentions(body: &UnitBody, is_long: impl Fn(&Anchor) -> bool) -> u32 {
    let turns: BTreeSet<Id> = body
        .anchors
        .iter()
        .filter(|a| a.kind == AnchorKind::Said && !is_long(a))
        .map(|a| a.turn)
        .collect();
    u32::try_from(turns.len()).unwrap_or(u32::MAX)
}

/// 単位 `id` の優先度 (04 §5.8 の「単位の優先度」)。`use_pinned` が偽なら固定の印を見ない (`memory.priority =
/// false` で、固定は記録するが効かせない、07 §4.2)。
#[must_use]
pub fn unit_priority(
    id: Id,
    body: &UnitBody,
    use_pinned: bool,
    is_long: impl Fn(&Anchor) -> bool,
) -> UnitPriority {
    UnitPriority {
        pinned: use_pinned && body.pinned,
        mentions: mentions(body, is_long),
        latest: body.anchors.iter().map(|a| a.turn).max(),
        unit: id,
    }
}

/// 長い一度の入力の範囲 `long` (保存した本文の UTF-8 のバイト位置) に、根拠の値の範囲が 1 バイトでも掛かるか。
#[must_use]
pub fn in_long_input(anchor: &Anchor, long: &[std::ops::Range<u32>]) -> bool {
    long.iter()
        .any(|r| r.start < anchor.end && anchor.start < r.end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unit::{UnitLayer, UnitTense};

    fn id(n: u8) -> Id {
        let mut b = [0u8; 16];
        b[15] = n;
        Id::from_bytes(b)
    }

    fn anchor(turn: u8, kind: AnchorKind, start: u32) -> Anchor {
        Anchor {
            turn: id(turn),
            rev: 0,
            start,
            end: start + 3,
            s_start: 0,
            s_end: start + 3,
            kind,
            when: None,
        }
    }

    fn body(anchors: Vec<Anchor>, pinned: bool) -> UnitBody {
        UnitBody {
            layer: UnitLayer::World,
            entity: "self".into(),
            aspect: "food_dislike".into(),
            free: false,
            value: "えび".into(),
            vk: "00".into(),
            norm: 1,
            when: None,
            tense: UnitTense::Current,
            state: None,
            against: None,
            by: None,
            state_at: None,
            private: false,
            pinned,
            anchors,
        }
    }

    /// verifies: 04 §5.8 (言及の数: `said` の根拠の別のターンの数。長い一度の入力の範囲と `ended`・`corrected` は
    /// 数えない)
    #[test]
    fn mentions_count_said_turns_outside_long_inputs() {
        let b = body(
            vec![
                anchor(1, AnchorKind::Said, 0),
                anchor(1, AnchorKind::Said, 10),
                anchor(2, AnchorKind::Said, 0),
                anchor(3, AnchorKind::Ended, 0),
                anchor(4, AnchorKind::Said, 500),
            ],
            false,
        );
        assert_eq!(mentions(&b, |_| false), 3);
        let long = [std::ops::Range {
            start: 450,
            end: 600,
        }];
        assert_eq!(mentions(&b, |a| in_long_input(a, &long)), 2);
    }

    /// verifies: 04 §5.8 (単位の優先度は (`pinned`, 言及の数, 根拠の最も新しいターン, 単位の ID) の辞書順。
    /// `memory.priority = false` では固定を見ない)
    #[test]
    fn unit_priority_orders_pinned_then_mentions_then_recency() {
        let once_new = body(vec![anchor(9, AnchorKind::Said, 0)], false);
        let twice_old = body(
            vec![
                anchor(1, AnchorKind::Said, 0),
                anchor(2, AnchorKind::Said, 0),
            ],
            false,
        );
        let pinned_once = body(vec![anchor(3, AnchorKind::Said, 0)], true);
        let p = |n, b: &UnitBody, on| unit_priority(id(n), b, on, |_| false);
        assert!(p(1, &twice_old, true) > p(2, &once_new, true));
        assert!(p(3, &pinned_once, true) > p(1, &twice_old, true));
        assert!(p(3, &pinned_once, false) < p(1, &twice_old, false));
        assert!(p(2, &once_new, true) > p(4, &pinned_once, false));
    }
}
