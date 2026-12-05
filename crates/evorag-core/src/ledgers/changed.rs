//! 区切りの鍵と単位の鍵を、変わった分だけ読む (04 §5.5 の「変わった分だけ読む」の「読む側」、#288)。
//!
//! 索引の置き場所の指紋のファイル (`segment-keys.json`・`unit-keys.json`) に、合わせ終えた `index.changed` の
//! (`gen`, `epoch`) の組 ([`Mark`]) を持つ。突き合わせのたびに、同じ読み取りの `index.changed` と比べて読む範囲
//! ([`Scope`]) を決める。
//!
//! - (a) 組が同じ: 何も読まない。
//! - (b) `gen` が同じで、`since` ≦ ファイルの `epoch` ≦ `epoch`、その側の `all_*` が立っていない: 並びの ID だけを読む。
//! - (c) ほか (ファイルが無い・読めない・組が無い・`gen` が違う・範囲の外・`all_*`): 全件を読む。
//!
//! 合わせ終えた組は、指紋のファイルに書き切ってから、両方の側が同じ組まで合わせたときだけ `index.changed` の並びを
//! 空にする ([`synced`])。片方だけが進んだときは、もう片方を突き合わせ直させる (並びが空なら何も読まずに済む)。

use std::collections::BTreeSet;
use std::sync::Arc;

use evorag_store::WriteOp;
use evorag_store::meta_values::IndexChanged;
use evorag_types::Id;
use serde::{Deserialize, Serialize};

use crate::Inner;

/// 合わせ終えた `index.changed` の組 (指紋のファイルに書く)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Mark {
    /// 値の系の印 (`index.changed` の `gen`)。
    #[serde(rename = "gen")]
    pub(crate) generation: u64,
    pub(crate) epoch: u64,
}

impl Mark {
    /// `index.changed` の今の組。
    pub(crate) fn of(c: &IndexChanged) -> Self {
        Self {
            generation: c.generation,
            epoch: c.epoch,
        }
    }
}

/// 区切りの鍵と単位の鍵のどちらの側か。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Segments,
    Units,
}

/// 読む範囲。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Scope {
    /// (a) 何も読まない。
    Nothing,
    /// (b) この ID だけを読む (区切りか単位の ID)。
    Only(BTreeSet<Id>),
    /// (c) 全件を読む。
    All,
}

/// 読む範囲を決める (04 §5.5 の (a)〜(c))。`mark` は指紋のファイルの組 (無い・読めない・前の回が途中で止まった
/// ときは `None`)。
pub(crate) fn scope(side: Side, changed: &IndexChanged, mark: Option<Mark>) -> Scope {
    let Some(mark) = mark else {
        return Scope::All;
    };
    if mark.generation != changed.generation {
        return Scope::All;
    }
    if mark.epoch == changed.epoch {
        return Scope::Nothing;
    }
    let (all, ids) = match side {
        Side::Segments => (changed.all_segments, &changed.segments),
        Side::Units => (changed.all_units, &changed.units),
    };
    if all || mark.epoch < changed.since || mark.epoch > changed.epoch {
        return Scope::All;
    }
    Scope::Only(ids.clone())
}

/// 両方の側が合わせ終えた組 (このプロセスの間)。
#[derive(Debug, Default)]
pub(crate) struct Marks {
    segments: Option<Mark>,
    units: Option<Mark>,
    /// このプロセスで並びを空にした組 (同じ組で書き直さない)。
    cleared: Option<Mark>,
}

/// この側の読み方の数 (試験と `doctor` のため)。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct KeyReads {
    /// 全件を読んだ回数 ((c))。
    pub full: usize,
    /// 並びの ID だけを読んだ回数 ((b))。
    pub partial: usize,
    /// 何も読まなかった回数 ((a))。
    pub none: usize,
    /// 並びの ID だけを読んだ回で読んだ ID の数の和。
    pub partial_items: usize,
}

impl KeyReads {
    /// 読んだ範囲を数える。
    pub(crate) fn count(&mut self, scope: &Scope) {
        match scope {
            Scope::Nothing => self.none += 1,
            Scope::Only(ids) => {
                self.partial += 1;
                self.partial_items += ids.len();
            }
            Scope::All => self.full += 1,
        }
    }
}

/// 試験と `doctor --deep` のため: 区切りの鍵と単位の鍵の指紋のファイルの中身 (ID → 指紋) と、合わせ終えた
/// `index.changed` の組 (`gen`, `epoch`。組の無いファイルは `None`)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyFingerprints {
    pub segments: std::collections::BTreeMap<Id, String>,
    pub segments_at: Option<(u64, u64)>,
    pub units: std::collections::BTreeMap<Id, String>,
    pub units_at: Option<(u64, u64)>,
}

/// 指紋のファイルを読む ([`KeyFingerprints`])。
pub(crate) fn fingerprints(root: &std::path::Path) -> KeyFingerprints {
    let (segments, s) = super::keys::recorded_file(root);
    let (units, u) = super::unit_keys::recorded_file(root);
    KeyFingerprints {
        segments,
        segments_at: s.map(|m| (m.generation, m.epoch)),
        units,
        units_at: u.map(|m| (m.generation, m.epoch)),
    }
}

fn marks(inner: &Inner) -> std::sync::MutexGuard<'_, Marks> {
    inner.index_marks.lock().unwrap_or_else(|e| e.into_inner())
}

/// 側 `side` が `mark` まで合わせ終えた (`None` は合わせていない: 鍵を外した・失敗した)。両方の側が同じ組なら
/// `index.changed` の並びを空にし、もう片方が違う組なら、もう片方を突き合わせ直させる。
pub(crate) async fn synced(inner: &Arc<Inner>, side: Side, mark: Option<Mark>) {
    let (both, other_behind) = {
        let mut m = marks(inner);
        let other = match side {
            Side::Segments => {
                m.segments = mark;
                m.units
            }
            Side::Units => {
                m.units = mark;
                m.segments
            }
        };
        match mark {
            Some(at) if other == Some(at) => {
                let fresh = m.cleared != Some(at);
                m.cleared = Some(at);
                (fresh, false)
            }
            Some(_) => (false, true),
            None => (false, false),
        }
    };
    if both && let Some(at) = mark {
        let op = WriteOp::IndexSynced {
            generation: at.generation,
            epoch: at.epoch,
        };
        if let Err(e) = crate::write_derived(inner, vec![op]).await {
            tracing::warn!(error = %e, "index.changed could not be cleared");
            marks(inner).cleared = None;
        }
    } else if other_behind {
        match side {
            Side::Segments => super::unit_keys::touch(inner),
            Side::Units => super::keys::touch(inner),
        }
    }
}

/// 側 `side` の組を忘れる (前の回が途中で止まった・鍵を外した)。
pub(crate) fn forget(inner: &Inner, side: Side) {
    let mut m = marks(inner);
    match side {
        Side::Segments => m.segments = None,
        Side::Units => m.units = None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> Id {
        Id::from_bytes([n; 16])
    }

    fn changed(epoch: u64, since: u64) -> IndexChanged {
        IndexChanged {
            v: 1,
            generation: 7,
            epoch,
            since,
            ..IndexChanged::default()
        }
    }

    fn at(generation: u64, epoch: u64) -> Option<Mark> {
        Some(Mark { generation, epoch })
    }

    /// 読む範囲は (`gen`, `epoch`) の組と `since` と `all_*` で決まる (04 §5.5 の (a)〜(c))。
    ///
    /// verifies: 04 §5.5 (変わった分だけ読む「読む側」の (a)〜(c))
    #[test]
    fn the_scope_follows_the_mark_and_the_range() {
        let mut c = changed(5, 3);
        c.segments.insert(id(1));
        c.units.insert(id(2));
        assert_eq!(scope(Side::Segments, &c, at(7, 5)), Scope::Nothing);
        assert_eq!(
            scope(Side::Segments, &c, at(7, 4)),
            Scope::Only([id(1)].into())
        );
        assert_eq!(
            scope(Side::Units, &c, at(7, 3)),
            Scope::Only([id(2)].into())
        );
        // 範囲の外・別の系・組が無い。
        assert_eq!(scope(Side::Units, &c, at(7, 2)), Scope::All);
        assert_eq!(scope(Side::Units, &c, at(7, 6)), Scope::All);
        assert_eq!(scope(Side::Units, &c, at(8, 5)), Scope::All);
        assert_eq!(scope(Side::Units, &c, None), Scope::All);
        // その側の「全部」だけが全件にする。
        c.all_units = true;
        assert_eq!(scope(Side::Units, &c, at(7, 4)), Scope::All);
        assert_eq!(
            scope(Side::Segments, &c, at(7, 4)),
            Scope::Only([id(1)].into())
        );
        // 値が無い (`absent`) ときは、別の系の「全部」なので全件。
        assert_eq!(
            scope(Side::Segments, &IndexChanged::absent(), at(7, 5)),
            Scope::All
        );
    }
}
