//! 段 3 の辞書の写しの候補 (13 §7.3、04 §5.10): 同じ entity・同じ値の鍵の値が、自由記述の属性 F と辞書の属性 D の
//! 両方に、別々の区切りで繰り返し出たとき、F → D の写しを候補にする。決定論で数え、LLM を使わない。
//!
//! 作りの細目 (M6.8、13 §7.3 に書いた):
//! - **数え方**: 単位ごとに、根拠 (発言の根拠) のターンが属する区切りの集合を求める。同じ (entity, 値の鍵) の単位が F と
//!   D の両方にあるとき、その F の単位と D の単位の区切りの和を (F, D) の対に足す。(F, D) の区切りの数 (和の集合の
//!   大きさ) が [`MIN_SEGMENTS`] 以上で、F 側と D 側の区切りがどちらも空でなく、F 側か D 側の区切りの片方だけで
//!   すべてを占めない (別々の区切りに出た) ときに候補にする。
//! - 1 つの F が 2 つ以上の D と対になるときは、区切りの数の最も多い D を採る。最も多い D が 2 つ以上なら、どれとも
//!   決めずに候補にしない (曖昧なので)。
//! - private の単位は数えない (13 §7.3 の守り)。忘れた単位は単位として残らないので数えに入らない。
//! - F の名前が関門 6 と 6a を通らないもの (呼び手が `allowed` で落とす)、すでに写しかまとめるがあるもの・却下か
//!   巻き戻しをしたもの (呼び手が `skip` で渡す) は候補にしない。
//! - 候補は出典の単位の値の鍵 (`src_vks`。F の単位の値の鍵) と、支えた単位の鍵 (F の単位の (entity, 属性の鍵, vk))
//!   を持つ。

use std::collections::{BTreeMap, BTreeSet};

use evorag_memory::UnitKeyRef;
use evorag_types::Id;

/// 候補にする区切りの数の下限 (13 §7.3。暫定。S-18 の合成の会話では候補が 0 件で測れず、縦断の台 (13 §11.1) で
/// 決める)。
pub const MIN_SEGMENTS: usize = 3;

/// 1 回の裏の処理 (短い待機の段 3 の手順) で、縮まないことの確かめ (13 §6.5。候補ごとに導出を最大 2 回) をする
/// 候補の数の上限 (13 §6.5 の作りの細目 (M6.8))。覚えた結果を使い回せる候補は数えない。残りは次の回に送る。
pub const SHRINK_CHECKS_PER_RUN: usize = 3;

/// 覚えた結果の無い候補 `unchecked` (ID の順) を、この回に確かめるもの (先頭の [`SHRINK_CHECKS_PER_RUN`] 件) と、次の
/// 回に送るものに分ける。
#[must_use]
pub fn split_checks(unchecked: &[Id]) -> (&[Id], &[Id]) {
    unchecked.split_at(unchecked.len().min(SHRINK_CHECKS_PER_RUN))
}

/// 数える単位 1 つ (値の文字列は持たない)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitFact {
    pub entity: String,
    /// 辞書の属性の名前 (`free` が偽) か、自由記述の属性の鍵 (`free` が真。16 進)。
    pub aspect: String,
    pub free: bool,
    /// 値の鍵 (16 進)。
    pub vk: String,
    /// private の印。
    pub private: bool,
    /// 根拠のターンが属する区切り。
    pub segments: BTreeSet<Id>,
}

/// 辞書の写しの候補 1 つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictCandidate {
    /// 自由記述の属性の鍵 (16 進)。
    pub mac: String,
    /// 写す先の辞書の属性。
    pub attribute: String,
    /// 区切りの数。
    pub segments: usize,
    /// 出典の単位の値の鍵 (F の単位の値の鍵。16 進、順に並べたもの)。
    pub src_vks: Vec<String>,
    /// 支えた F の単位の鍵。
    pub units: Vec<UnitKeyRef>,
}

/// 同じ (entity, 値の鍵) の、自由記述の属性の単位と辞書の属性の単位の番号。
type Sides = (Vec<usize>, Vec<usize>);

#[derive(Default)]
struct Pair {
    free_segments: BTreeSet<Id>,
    dict_segments: BTreeSet<Id>,
    vks: BTreeSet<String>,
    units: BTreeSet<UnitKeyRef>,
}

/// 単位 `units` から辞書の写しの候補を作る (F の鍵の順)。`skip` は候補にしない F の鍵、`allowed` は F の鍵が守り
/// (関門 6・6a) を通るか。
#[must_use]
pub fn candidates(
    units: &[UnitFact],
    skip: &BTreeSet<String>,
    allowed: impl Fn(&str) -> bool,
) -> Vec<DictCandidate> {
    // (entity, vk) → (F の単位の番号, D の単位の番号)。
    let mut by_value: BTreeMap<(&str, &str), Sides> = BTreeMap::new();
    for (i, u) in units.iter().enumerate() {
        if u.private || u.segments.is_empty() {
            continue;
        }
        let e = by_value.entry((&u.entity, &u.vk)).or_default();
        if u.free {
            e.0.push(i);
        } else {
            e.1.push(i);
        }
    }
    let mut pairs: BTreeMap<(&str, &str), Pair> = BTreeMap::new();
    for (free, dict) in by_value.values() {
        for &f in free {
            let fu = &units[f];
            if skip.contains(&fu.aspect) {
                continue;
            }
            for &d in dict {
                let du = &units[d];
                let p = pairs.entry((&fu.aspect, &du.aspect)).or_default();
                p.free_segments.extend(fu.segments.iter().copied());
                p.dict_segments.extend(du.segments.iter().copied());
                p.vks.insert(fu.vk.clone());
                p.units.insert(UnitKeyRef {
                    entity: fu.entity.clone(),
                    aspect: fu.aspect.clone(),
                    vk: fu.vk.clone(),
                });
            }
        }
    }
    // F ごとに、区切りの数の最も多い D (同点は曖昧なので採らない)。
    let mut best: BTreeMap<&str, Vec<(usize, &str, &Pair)>> = BTreeMap::new();
    for ((f, d), p) in &pairs {
        let all: BTreeSet<Id> = p.free_segments.union(&p.dict_segments).copied().collect();
        let separate = p.free_segments != all && p.dict_segments != all;
        let n = all.len();
        if n >= MIN_SEGMENTS && separate {
            best.entry(f).or_default().push((n, d, p));
        }
    }
    let mut out = Vec::new();
    for (f, mut list) in best {
        list.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
        if list.len() > 1 && list[0].0 == list[1].0 {
            continue;
        }
        if !allowed(f) {
            continue;
        }
        let (n, d, p) = list[0];
        out.push(DictCandidate {
            mac: f.to_owned(),
            attribute: d.to_owned(),
            segments: n,
            src_vks: p.vks.iter().cloned().collect(),
            units: p.units.iter().cloned().collect(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(n: u8) -> Id {
        Id::from_bytes([n; 16])
    }

    fn unit(aspect: &str, free: bool, vk: &str, segs: &[u8]) -> UnitFact {
        UnitFact {
            entity: "self".into(),
            aspect: aspect.into(),
            free,
            vk: vk.into(),
            private: false,
            segments: segs.iter().map(|n| seg(*n)).collect(),
        }
    }

    /// verifies: 13 §7.3 (同じ値が自由記述と辞書の属性に、別々の 3 区切り以上で出たら写しの候補)
    #[test]
    fn repeated_values_across_segments_make_a_candidate() {
        let units = vec![
            unit("F1", true, "v1", &[1, 2]),
            unit("pet", false, "v1", &[3]),
            unit("F2", true, "v2", &[1]),
            unit("pet", false, "v2", &[1]),
        ];
        let out = candidates(&units, &BTreeSet::new(), |_| true);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].mac, "F1");
        assert_eq!(out[0].attribute, "pet");
        assert_eq!(out[0].segments, 3);
        assert_eq!(out[0].src_vks, vec!["v1".to_owned()]);
        // 2 区切りでは足りない。
        let few = vec![unit("F1", true, "v1", &[1]), unit("pet", false, "v1", &[2])];
        assert!(candidates(&few, &BTreeSet::new(), |_| true).is_empty());
    }

    /// verifies: 13 §6.5 (1 回の裏の処理で確かめる候補は 3 件まで。残りは次の回に送る)
    #[test]
    fn shrink_checks_are_capped_per_run() {
        let ids: Vec<Id> = (1..=5).map(seg).collect();
        let (now, later) = split_checks(&ids);
        assert_eq!(now, &ids[..3]);
        assert_eq!(later, &ids[3..]);
        let (now, later) = split_checks(&ids[..2]);
        assert_eq!((now.len(), later.len()), (2, 0));
    }

    /// verifies: 13 §7.3 (private の単位・守りに当たる名前・済んだ鍵からは作らない。同点は採らない)
    #[test]
    fn private_units_guarded_names_and_ties_make_no_candidate() {
        let mut private = unit("F1", true, "v1", &[1, 2]);
        private.private = true;
        let units = vec![private, unit("pet", false, "v1", &[3])];
        assert!(candidates(&units, &BTreeSet::new(), |_| true).is_empty());
        let units = vec![
            unit("F1", true, "v1", &[1, 2]),
            unit("pet", false, "v1", &[3]),
        ];
        assert!(candidates(&units, &BTreeSet::new(), |_| false).is_empty());
        let skip = BTreeSet::from(["F1".to_owned()]);
        assert!(candidates(&units, &skip, |_| true).is_empty());
        let tie = vec![
            unit("F1", true, "v1", &[1, 2]),
            unit("pet", false, "v1", &[3]),
            unit("job", false, "v1", &[4]),
        ];
        assert!(candidates(&tie, &BTreeSet::new(), |_| true).is_empty());
    }
}
