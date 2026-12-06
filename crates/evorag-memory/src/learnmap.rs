//! 採った対応付け (学習の段 3 の辞書の写しと entity の別名、利用者の「まとめる」) を導出で使う形 (04 §5.2 の「属性の
//! 決め方」、04 §5.10 の「entity の別名の候補」、13 §6.4・§6.6・§12。v0.6 の M6.8)。
//!
//! 対応付けは語を持たず、鍵 (自由記述の属性の鍵・呼び名の鍵) だけで持つ (13 §6.2)。導出は、単位の側の鍵と比べて
//! 当てる。
//!
//! - 辞書の写し ([`AspectMap`]): 自由記述の属性の鍵 `mac` が当たる属性を、辞書の属性 `attribute` に解く (辞書の別名と
//!   同じ。写した後の属性の宣言で関門を当てる)。
//! - entity の別名 ([`NameMap`]): 呼び名の鍵が `names` のどちらかに当たる候補の entity を、`canonical` の鍵に当たる
//!   呼び名へ写す (`canonical` に当たる候補が無ければ写さない)。
//! - 出典の単位の値の鍵 (`src_vks`) のどれかが忘れるの `vks` に当たる対応付けは使わない ([`LearnedMaps::usable`]、
//!   13 §12)。
//!
//! 作りの細目 (M6.8、13 §6.6 に書いた): 導出の指紋と関門の結果の覚えには、使う対応付けの要約 ([`LearnedMaps::digest`])
//! を入れる。対応付けが 1 つも無いときは要約を入れない (今の指紋と同じ値になり、既存の根を導き直させない)。

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::apply::DirectiveSet;

/// 辞書の写し 1 つ (自由記述の属性の鍵 → 辞書の属性)。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AspectMap {
    /// 自由記述の属性の鍵 (64 桁の小文字の 16 進、04 §5.6)。
    pub mac: String,
    /// 写す先の辞書の属性の名前。
    pub attribute: String,
    /// 出典の単位の値の鍵 (16 進)。
    pub src_vks: Vec<String>,
}

/// entity の別名 1 つ (2 つの呼び名の鍵と、まとめた後の呼び名の鍵)。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NameMap {
    /// 2 つの呼び名の鍵 (16 進)。
    pub names: [String; 2],
    /// まとめた後の呼び名の鍵 (`names` のどちらか)。
    pub canonical: String,
    /// 出典の単位の値の鍵 (16 進)。
    pub src_vks: Vec<String>,
}

/// 導出で使う対応付けの集まり。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LearnedMaps {
    pub aspects: Vec<AspectMap>,
    pub names: Vec<NameMap>,
}

/// 要約の印。
const DIGEST_TAG: &[u8] = b"evorag.learned-maps.1\0";

impl LearnedMaps {
    /// 対応付けの無い集まり (導出に渡す既定)。
    #[must_use]
    pub fn none() -> &'static Self {
        static NONE: LearnedMaps = LearnedMaps {
            aspects: Vec::new(),
            names: Vec::new(),
        };
        &NONE
    }

    /// 対応付けが 1 つも無いか。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.aspects.is_empty() && self.names.is_empty()
    }

    /// 並べ直して重複を除いた形 (要約と比べ方を、足した順に依らせない)。
    #[must_use]
    pub fn sorted(mut self) -> Self {
        for a in &mut self.aspects {
            a.src_vks.sort();
            a.src_vks.dedup();
        }
        for n in &mut self.names {
            n.names.sort();
            n.src_vks.sort();
            n.src_vks.dedup();
        }
        self.aspects.sort();
        self.aspects.dedup();
        self.names.sort();
        self.names.dedup();
        self
    }

    /// 要約 (導出の指紋と関門の結果の覚えの成分、16 進)。対応付けが無ければ `None`。
    #[must_use]
    pub fn digest(&self) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let s = self.clone().sorted();
        let mut h = Sha256::new();
        h.update(DIGEST_TAG);
        let mut put = |b: &[u8]| {
            h.update(u32::try_from(b.len()).unwrap_or(u32::MAX).to_be_bytes());
            h.update(b);
        };
        for a in &s.aspects {
            put(b"aspect");
            put(a.mac.as_bytes());
            put(a.attribute.as_bytes());
            for v in &a.src_vks {
                put(v.as_bytes());
            }
        }
        for n in &s.names {
            put(b"name");
            put(n.names[0].as_bytes());
            put(n.names[1].as_bytes());
            put(n.canonical.as_bytes());
            for v in &n.src_vks {
                put(v.as_bytes());
            }
        }
        Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }

    /// 忘れるの `vks` に出典が当たる対応付けを除いたもの (13 §12、04 §5.10)。
    #[must_use]
    pub fn usable(&self, directives: &DirectiveSet) -> Self {
        let forgotten: BTreeSet<String> = directives
            .forgets()
            .iter()
            .flat_map(|f| f.vks().iter().map(crate::ValueKey::to_hex))
            .collect();
        self.without(&forgotten)
    }

    /// 出典の値の鍵が `forgotten` (16 進) に当たる対応付けを除いたもの。
    #[must_use]
    pub fn without(&self, forgotten: &BTreeSet<String>) -> Self {
        let keep = |vks: &[String]| !vks.iter().any(|v| forgotten.contains(v));
        Self {
            aspects: self
                .aspects
                .iter()
                .filter(|a| keep(&a.src_vks))
                .cloned()
                .collect(),
            names: self
                .names
                .iter()
                .filter(|n| keep(&n.src_vks))
                .cloned()
                .collect(),
        }
    }

    /// 自由記述の属性の鍵 → 辞書の属性 (同じ鍵が 2 つの属性を指すときは、名前の順で最初のもの)。
    #[must_use]
    pub fn aspect_table(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for a in &self.clone().sorted().aspects {
            out.entry(a.mac.clone())
                .or_insert_with(|| a.attribute.clone());
        }
        out
    }

    /// 呼び名の鍵 → まとめた後の呼び名の鍵。別名の鎖 (A → B、B → C) は最後までたどる (輪になれば、輪の中の鍵の
    /// うち辞書順で最小のものにまとめる)。
    #[must_use]
    pub fn name_table(&self) -> BTreeMap<String, String> {
        let mut direct: BTreeMap<String, String> = BTreeMap::new();
        for n in &self.clone().sorted().names {
            for k in &n.names {
                if *k != n.canonical {
                    direct
                        .entry(k.clone())
                        .or_insert_with(|| n.canonical.clone());
                }
            }
        }
        let mut out = BTreeMap::new();
        for start in direct.keys() {
            // たどった鍵の並び (輪を見つけたら、2 度目に出た鍵から後ろが輪で、その前は輪の外の鍵)。
            let mut path: Vec<String> = Vec::new();
            let mut cur = start.clone();
            while let Some(next) = direct.get(&cur) {
                if let Some(at) = path.iter().position(|k| *k == cur) {
                    // 輪: 輪の中 (輪の外から入った鍵を除く) の最小の鍵にまとめる。
                    cur = path[at..].iter().min().cloned().unwrap_or(cur);
                    break;
                }
                path.push(cur.clone());
                cur = next.clone();
            }
            if cur != *start {
                out.insert(start.clone(), cur);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aspect(mac: &str, attr: &str, vks: &[&str]) -> AspectMap {
        AspectMap {
            mac: mac.into(),
            attribute: attr.into(),
            src_vks: vks.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    fn name(a: &str, b: &str, c: &str, vks: &[&str]) -> NameMap {
        NameMap {
            names: [a.into(), b.into()],
            canonical: c.into(),
            src_vks: vks.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[test]
    fn the_digest_is_absent_without_maps_and_ignores_order() {
        assert_eq!(LearnedMaps::default().digest(), None);
        let a = LearnedMaps {
            aspects: vec![aspect("m1", "pet", &["v2", "v1"]), aspect("m2", "job", &[])],
            names: vec![name("n2", "n1", "n1", &[])],
        };
        let b = LearnedMaps {
            aspects: vec![aspect("m2", "job", &[]), aspect("m1", "pet", &["v1", "v2"])],
            names: vec![name("n1", "n2", "n1", &[])],
        };
        assert!(a.digest().is_some());
        assert_eq!(a.digest(), b.digest());
        let c = LearnedMaps {
            names: vec![name("n1", "n2", "n2", &[])],
            ..b
        };
        assert_ne!(a.digest(), c.digest());
    }

    /// verifies: 13 §12 (出典の値の鍵が忘れるの `vks` に当たる対応付けは使わない)
    #[test]
    fn maps_backed_by_forgotten_values_are_not_used() {
        let m = LearnedMaps {
            aspects: vec![aspect("m1", "pet", &["v1"]), aspect("m2", "job", &["v2"])],
            names: vec![name("n1", "n2", "n2", &["v1", "v3"])],
        };
        let gone = BTreeSet::from(["v1".to_owned()]);
        let kept = m.without(&gone);
        assert_eq!(kept.aspects.len(), 1);
        assert_eq!(kept.aspects[0].mac, "m2");
        assert!(kept.names.is_empty());
    }

    #[test]
    fn name_chains_are_followed_to_the_end() {
        let m = LearnedMaps {
            aspects: Vec::new(),
            names: vec![name("a", "b", "b", &[]), name("b", "c", "c", &[])],
        };
        let t = m.name_table();
        assert_eq!(t.get("a").map(String::as_str), Some("c"));
        assert_eq!(t.get("b").map(String::as_str), Some("c"));
        assert_eq!(t.get("c"), None);
        let looped = LearnedMaps {
            aspects: Vec::new(),
            names: vec![name("a", "b", "b", &[]), name("a", "b", "a", &[])],
        };
        // 同じ対で向きが逆の 2 つ: どちらも写す先があり、輪になる。輪は最小の鍵にまとめる。
        let t = looped.name_table();
        assert_eq!(t.get("b").map(String::as_str), Some("a"));
    }

    /// 輪の外から輪に入る鎖 (0 → a → b → c → a) は、輪の中の最小の鍵 (a) にまとめる。輪の外の鍵 (0) は、辞書順で
    /// 最小でも選ばない。
    #[test]
    fn a_chain_into_a_loop_picks_the_smallest_key_inside_the_loop() {
        let m = LearnedMaps {
            aspects: Vec::new(),
            names: vec![
                name("0", "a", "a", &[]),
                name("a", "b", "b", &[]),
                name("b", "c", "c", &[]),
                name("c", "a", "a", &[]),
            ],
        };
        let t = m.name_table();
        for k in ["0", "b", "c"] {
            assert_eq!(t.get(k).map(String::as_str), Some("a"), "{k}: {t:?}");
        }
        assert_eq!(t.get("a"), None, "{t:?}");
    }
}
