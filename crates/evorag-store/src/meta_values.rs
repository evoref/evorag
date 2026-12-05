//! v0.6 の `meta` の値の形 (03 §3.1.1)。どれも JSON の文字列で持ち、知らない `v` や読めない値は「無い」として読む。

use std::collections::BTreeSet;

use evorag_types::Id;
use serde::{Deserialize, Serialize};

/// `backups.dirs` の値 (v1: `{"v":1, "dirs": [<絶対パス>]}`、03 §3.1.1・§7.1、OQ-58)。並びは足した順。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupsDirs {
    pub v: u32,
    pub dirs: Vec<String>,
}

/// [`BackupsDirs`] の版。
pub const BACKUPS_DIRS_V: u32 = 1;

impl BackupsDirs {
    /// 値を読む。知らない `v`・読めない値は `None`。
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        serde_json::from_str::<Self>(s)
            .ok()
            .filter(|b| b.v == BACKUPS_DIRS_V)
    }

    /// 書く値。
    #[must_use]
    pub fn to_value(&self) -> String {
        serde_json::to_string(&Self {
            v: BACKUPS_DIRS_V,
            dirs: self.dirs.clone(),
        })
        .unwrap_or_default()
    }

    /// `dir` が無ければ足す (足したら `true`)。
    pub fn add(&mut self, dir: &str) -> bool {
        if self.dirs.iter().any(|d| d == dir) {
            return false;
        }
        self.dirs.push(dir.to_owned());
        true
    }

    /// 2 つの一覧の和 (`self` の並びの後に、`other` にだけあるものを足す)。足したら `true`。
    pub fn merge(&mut self, other: &Self) -> bool {
        let mut changed = false;
        for d in &other.dirs {
            changed |= self.add(d);
        }
        changed
    }

    /// 読める値の和 (読めない値は飛ばす。行が 1 つ壊れても置き場所を失わないため、03 §3.1.1)。
    #[must_use]
    pub fn union<'a>(values: impl IntoIterator<Item = &'a str>) -> Self {
        let mut out = Self {
            v: BACKUPS_DIRS_V,
            dirs: Vec::new(),
        };
        for v in values {
            if let Some(b) = Self::parse(v) {
                out.merge(&b);
            }
        }
        out
    }
}

/// 書き手が 1 つの依頼の中で集める、区切りの鍵と単位の鍵に効く記録の変化 (04 §5.5 の「書く側」)。コミットのときに
/// `index.changed` に足す ([`IndexChanged::apply`])。ID だけを持ち、値と本文は持たない。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexNote {
    /// 変わった区切り (区切りの記録・台帳)。
    pub segments: BTreeSet<Id>,
    /// 変わった・消えた単位。
    pub units: BTreeSet<Id>,
    /// すべての区切りの鍵に効きうる変化 (指示・private の単位・ターンの改訂の番号・読めない台帳)。
    pub all_segments: bool,
    /// すべての単位の鍵に効きうる変化。
    pub all_units: bool,
}

impl IndexNote {
    /// 何も変わっていない。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty() && self.units.is_empty() && !self.all_segments && !self.all_units
    }
}

/// `index.changed` の値 (v1、03 §3.1.1、04 §5.5)。区切りと単位の ID を、索引に合わせてから変わった分だけ持つ。
///
/// 値が無いときは「全部変わった」として読む ([`IndexChanged::absent`])。新しい根を作るときだけ
/// [`IndexChanged::new_root`] を書く。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexChanged {
    pub v: u32,
    /// 値の系の印 (値を新しく作り直すたびに選ぶ乱数)。索引の側は (`epoch`, `gen`) の組で比べる (03 §3.1.1)。
    #[serde(default, rename = "gen")]
    pub generation: u64,
    /// 変えた依頼ごとに 1 つ上げる。
    pub epoch: u64,
    /// 索引の側が最後に合わせ終えた `epoch`。
    pub since: u64,
    pub segments: BTreeSet<Id>,
    pub units: BTreeSet<Id>,
    pub all_segments: bool,
    pub all_units: bool,
}

/// [`IndexChanged`] の版。
pub const INDEX_CHANGED_V: u32 = 1;

/// [`IndexChanged`] の片側に持つ ID の上限。超えたら、その側を「全部」にして並びを空にする (03 §3.1.1)。
pub const INDEX_CHANGED_MAX_IDS: usize = 4_096;

impl IndexChanged {
    /// 新しい根を作るときに書く値 (`all_*` を立てない。新しい `gen`)。
    #[must_use]
    pub fn new_root() -> Self {
        Self {
            v: INDEX_CHANGED_V,
            generation: fresh_gen(),
            ..Self::default()
        }
    }

    /// 両側が「全部」の、新しい系の値 (restore・repair・ジャーナルからの作り直し・`rebuild --index`、03 §3.1.1)。
    #[must_use]
    pub fn rebuilt() -> Self {
        let mut c = Self::new_root();
        c.mark_all();
        c
    }

    /// 値が無いとき・読めないときの読み方 (両側が「全部」の、新しい系の値。失った値から書き足すときも、ここから始める)。
    #[must_use]
    pub fn absent() -> Self {
        Self::rebuilt()
    }

    /// 書いてある値を読む (無い・読めない値は [`IndexChanged::absent`])。
    #[must_use]
    pub fn read(stored: Option<&str>) -> Self {
        stored.and_then(Self::parse).unwrap_or_else(Self::absent)
    }

    /// 値を読む。知らない `v`・読めない値は `None` (呼び手は「全部変わった」として扱う。失えば、索引の側の `epoch` と
    /// 合わないので全件を読む)。
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        serde_json::from_str::<Self>(s)
            .ok()
            .filter(|c| c.v == INDEX_CHANGED_V)
    }

    /// 書く値。
    #[must_use]
    pub fn to_value(&self) -> String {
        let mut c = self.clone();
        c.v = INDEX_CHANGED_V;
        serde_json::to_string(&c).unwrap_or_default()
    }

    /// 変えた区切りと単位の ID を足し、`epoch` を 1 つ上げる。片側が上限を超えたら、その側を「全部」にする。
    pub fn note(&mut self, segments: &[Id], units: &[Id]) {
        self.v = INDEX_CHANGED_V;
        self.epoch += 1;
        if !self.all_segments {
            self.segments.extend(segments.iter().copied());
            if self.segments.len() > INDEX_CHANGED_MAX_IDS {
                self.all_segments = true;
                self.segments.clear();
            }
        }
        if !self.all_units {
            self.units.extend(units.iter().copied());
            if self.units.len() > INDEX_CHANGED_MAX_IDS {
                self.all_units = true;
                self.units.clear();
            }
        }
    }

    /// 書き手が 1 つの依頼で集めた変化 ([`IndexNote`]) を足し、`epoch` を 1 つ上げる。「全部」の印のある側は、
    /// その側を「全部」にする。
    pub fn apply(&mut self, n: &IndexNote) {
        self.note(
            &n.segments.iter().copied().collect::<Vec<_>>(),
            &n.units.iter().copied().collect::<Vec<_>>(),
        );
        if n.all_segments {
            self.all_segments = true;
            self.segments.clear();
        }
        if n.all_units {
            self.all_units = true;
            self.units.clear();
        }
    }

    /// 両側を「全部」にし、`epoch` を 1 つ上げる (移行と規則 12 の「v0.6 の根」、03 §4.2・§12.1)。
    pub fn mark_all(&mut self) {
        self.v = INDEX_CHANGED_V;
        self.epoch += 1;
        self.all_segments = true;
        self.all_units = true;
        self.segments.clear();
        self.units.clear();
    }

    /// 索引の側が (`generation`, `epoch`) まで合わせ終えた (派生の書き込み)。合わせた組が今の組と同じときだけ並びを
    /// 空にし、`since` を進める (合わせている間に足された分と、別の系の値を落とさないため)。並びを空にしたら `true`。
    pub fn synced(&mut self, generation: u64, epoch: u64) -> bool {
        if epoch != self.epoch || generation != self.generation {
            return false;
        }
        self.since = epoch;
        self.segments.clear();
        self.units.clear();
        self.all_segments = false;
        self.all_units = false;
        true
    }
}

/// 値の系の印に使う 64 ビットの乱数 (OS の乱数で種を決めた `RandomState` と時刻と呼んだ回数から作る。秘密ではない)。
#[must_use]
pub fn fresh_gen() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(CALLS.fetch_add(1, Ordering::Relaxed));
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    h.write_u128(nanos);
    h.finish()
}

/// `memory.organize_fingerprint` の値 (v1: `{"v":1, "fingerprint", "topics"}`、03 §3.1.1、04 §5.7)。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrganizeFingerprint {
    pub v: u32,
    /// 群を作った入力の指紋 (64 桁の小文字の 16 進)。
    pub fingerprint: String,
    /// 書いた群の数。
    pub topics: u32,
}

/// [`OrganizeFingerprint`] の版。
pub const ORGANIZE_FINGERPRINT_V: u32 = 1;

impl OrganizeFingerprint {
    /// 指紋 `fingerprint` と書いた群の数 `topics` の値。
    #[must_use]
    pub fn new(fingerprint: &str, topics: u32) -> Self {
        Self {
            v: ORGANIZE_FINGERPRINT_V,
            fingerprint: fingerprint.to_owned(),
            topics,
        }
    }

    /// 値を読む。知らない `v`・読めない値は `None` (呼び手は群を作り直す)。
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        serde_json::from_str::<Self>(s)
            .ok()
            .filter(|f| f.v == ORGANIZE_FINGERPRINT_V)
    }

    /// 書く値。
    #[must_use]
    pub fn to_value(&self) -> String {
        let mut f = self.clone();
        f.v = ORGANIZE_FINGERPRINT_V;
        serde_json::to_string(&f).unwrap_or_default()
    }
}

/// `memory.alias_state` の値 (v1: `{"v":1, "alias", "lex"}`、03 §3.1.1、04 §5.9)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AliasState {
    pub v: u32,
    /// 別名の規則の版 (`ALIAS_VERSION`)。
    pub alias: u32,
    /// 語を取るのに使う検索の正規化の版 (05 §2.1)。
    pub lex: u32,
}

/// [`AliasState`] の版。
pub const ALIAS_STATE_V: u32 = 1;

impl AliasState {
    /// 別名の規則の版 `alias` と正規化の版 `lex` の値。
    #[must_use]
    pub fn new(alias: u32, lex: u32) -> Self {
        Self {
            v: ALIAS_STATE_V,
            alias,
            lex,
        }
    }

    /// 値を読む。知らない `v`・読めない値は `None` (呼び手は全件で作り直す)。
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        serde_json::from_str::<Self>(s)
            .ok()
            .filter(|a| a.v == ALIAS_STATE_V)
    }

    /// 書く値。
    #[must_use]
    pub fn to_value(&self) -> String {
        serde_json::to_string(&Self::new(self.alias, self.lex)).unwrap_or_default()
    }
}

/// v0.6 の派生の `meta` の値を書く・消す依頼 ([`crate::WriteTxn::set_derived_meta`])。`None` なら消す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DerivedMeta {
    /// `memory.organize_fingerprint`。
    OrganizeFingerprint(Option<OrganizeFingerprint>),
    /// `memory.alias_state`。
    AliasState(Option<AliasState>),
}

impl DerivedMeta {
    /// `meta` のキー。
    #[must_use]
    pub fn key(&self) -> &'static str {
        match self {
            Self::OrganizeFingerprint(_) => crate::meta::ORGANIZE_FINGERPRINT,
            Self::AliasState(_) => crate::meta::ALIAS_STATE,
        }
    }

    /// 書く値 (`None` なら消す)。
    #[must_use]
    pub fn value(&self) -> Option<String> {
        match self {
            Self::OrganizeFingerprint(f) => f.as_ref().map(OrganizeFingerprint::to_value),
            Self::AliasState(a) => a.as_ref().map(AliasState::to_value),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> Id {
        Id::from_bytes([n; 16])
    }

    #[test]
    fn backups_dirs_are_a_union_of_readable_values() {
        let a = r#"{"v":1,"dirs":["/a","/b"]}"#;
        let b = r#"{"v":1,"dirs":["/c","/a"]}"#;
        let u = BackupsDirs::union([a, "not json", r#"{"v":9,"dirs":["/x"]}"#, b]);
        assert_eq!(u.dirs, ["/a", "/b", "/c"]);
        assert_eq!(BackupsDirs::parse(&u.to_value()), Some(u));
    }

    #[test]
    fn index_changed_turns_a_side_into_all_past_the_limit() {
        let mut c = IndexChanged::default();
        c.note(&[id(1)], &[id(2)]);
        assert_eq!((c.epoch, c.segments.len(), c.units.len()), (1, 1, 1));
        let many: Vec<Id> = (0..=INDEX_CHANGED_MAX_IDS as u32)
            .map(|n| {
                let mut b = [0u8; 16];
                b[..4].copy_from_slice(&n.to_be_bytes());
                Id::from_bytes(b)
            })
            .collect();
        c.note(&[], &many);
        assert!(c.all_units && c.units.is_empty());
        assert!(!c.all_segments && c.segments.len() == 1);
        assert_eq!(IndexChanged::parse(&c.to_value()), Some(c.clone()));
    }

    #[test]
    fn syncing_an_old_epoch_keeps_what_was_added_meanwhile() {
        let mut c = IndexChanged::default();
        c.note(&[id(1)], &[]);
        let seen = c.epoch;
        c.note(&[id(2)], &[]);
        assert!(!c.synced(c.generation, seen));
        assert_eq!(c.segments.len(), 2);
        // 別の系の値 (DB を作り直した後) の同じ `epoch` では空にしない。
        assert!(!c.synced(c.generation ^ 1, c.epoch));
        assert!(c.synced(c.generation, c.epoch));
        assert!(c.segments.is_empty() && c.since == c.epoch);
    }

    #[test]
    fn a_note_with_an_all_side_turns_that_side_into_all() {
        let mut c = IndexChanged::default();
        let mut n = IndexNote::default();
        assert!(n.is_empty());
        n.segments.insert(id(1));
        n.units.insert(id(2));
        c.apply(&n);
        assert_eq!((c.epoch, c.segments.len(), c.units.len()), (1, 1, 1));
        n.all_segments = true;
        c.apply(&n);
        assert!(c.all_segments && c.segments.is_empty());
        assert!(!c.all_units && c.units.len() == 1);
        assert_eq!(c.epoch, 2);
    }

    #[test]
    fn a_missing_value_reads_as_all_and_new_systems_differ() {
        let absent = IndexChanged::read(None);
        assert!(absent.all_segments && absent.all_units);
        let unreadable = IndexChanged::read(Some(r#"{"v":9}"#));
        assert!(unreadable.all_segments && unreadable.all_units);
        let root = IndexChanged::new_root();
        assert!(!root.all_segments && !root.all_units && root.epoch == 0);
        let (a, b) = (IndexChanged::rebuilt(), IndexChanged::rebuilt());
        assert!(a.all_segments && a.all_units);
        assert_ne!(
            a.generation, b.generation,
            "each rebuilt value starts a new system"
        );
        // `gen` の無い値 (v1 の初めの形) も読める。
        let old = IndexChanged::parse(
            r#"{"v":1,"epoch":3,"since":1,"segments":[],"units":[],"all_segments":false,"all_units":false}"#,
        );
        assert_eq!(old.map(|c| (c.generation, c.epoch)), Some((0, 3)));
    }

    #[test]
    fn organize_fingerprint_and_alias_state_round_trip() {
        let f = OrganizeFingerprint::new(&"ab".repeat(32), 7);
        assert_eq!(
            f.to_value(),
            format!(
                r#"{{"v":1,"fingerprint":"{}","topics":7}}"#,
                "ab".repeat(32)
            )
        );
        assert_eq!(OrganizeFingerprint::parse(&f.to_value()), Some(f));
        assert_eq!(
            OrganizeFingerprint::parse(r#"{"v":2,"fingerprint":"x","topics":1}"#),
            None
        );
        let a = AliasState::new(1, 2);
        assert_eq!(a.to_value(), r#"{"v":1,"alias":1,"lex":2}"#);
        assert_eq!(AliasState::parse(&a.to_value()), Some(a));
        assert_eq!(AliasState::parse("not json"), None);
        assert_eq!(DerivedMeta::AliasState(None).value(), None);
        assert_eq!(
            DerivedMeta::AliasState(Some(a)).key(),
            crate::meta::ALIAS_STATE
        );
    }

    #[test]
    fn mark_all_sets_both_sides() {
        let mut c = IndexChanged::default();
        c.note(&[id(1)], &[id(1)]);
        c.mark_all();
        assert!(c.all_segments && c.all_units && c.segments.is_empty());
        assert_eq!(c.epoch, 2);
    }
}
