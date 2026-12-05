//! 単位の索引を作り直して入れ替える (05 §2.5、v0.6 の根)。
//!
//! 記録した単位から [`evorag_memory::unit_index::entry_text`] で項目の本文を作り、世代ごとに全部を作り直して
//! `index/memory/unit/` の `CURRENT` を入れ替える ([`evorag_index::unit::UnitIndex`])。想起は、当たった単位を
//! 読み直して根拠の往復を引く (`recall.rs` の `unit_candidates`)。
//!
//! - **作り直すか** ([`sync`]): 単位が変わったかもしれないとき ([`touch`]。単位の鍵の手順と同じ時機) に、世代の
//!   導出の指紋を、記録した `memory.derive_fingerprint` と比べる。同じなら作り直さない (導出の指紋が同じなら単位の
//!   集合も同じ、04 §5.3)。起動の後も同じ比べ方で、合っていれば単位を読まない。
//! - **フェイルクローズ**: `memory.forget_key` が使えない、記録した導出の指紋が無いか成分が今と合わない、読めない
//!   単位がある、ときは、世代を外す (`CURRENT` と世代を消す。private になった値の語を残さないため)。導き終えたら
//!   作り直す。
//! - **忘れる・削除の後** ([`remove`]): 消した ID を含む世代を、その ID を除いた世代に書き直す (導出の指紋は前のまま
//!   なので、導き直すまで想起は使わない)。
//! - **問いの entity の集合** (05 §3.1 の 6): 作り直しと同じ読み取りで、private でない単位の entity を集めてプロセスの
//!   中に持つ ([`entities`])。世代の導出の指紋と組にし、想起は世代が使えるときだけ使う (問いのたびに単位を読まない)。
//!   忘れる・削除・外すで捨てる。
//! - 作り直しは `index_lock` の下で当てる (忘れる・削除の除き方と入れ違わないため。読んでから当てるまでに単位が
//!   変わったかもしれなければ読み直す)。

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use evorag_index::unit::{Entry, Opened, UnitIndex, Versions};
use evorag_memory::unit_index::{UNIT_INDEX_VERSION, entry_text, query_entity_of};
use evorag_memory::{KIND_UNIT, UnitBody};
use evorag_store::{Read, Store};
use evorag_types::Id;

use crate::Inner;

/// 記録を読み直す回数の上限 (読んでから当てるまでに変更が続いたとき)。
const SYNC_TRIES: usize = 3;

/// 手順の状態 (このプロセスの間だけ)。
#[derive(Default)]
pub(crate) struct State {
    /// 単位が変わったかもしれないたびに増える。
    version: u64,
    clean: Option<u64>,
    /// このプロセスの間に世代を書いた回数と、外した回数 (試験と `doctor`)。
    built: usize,
    withdrawn: usize,
    /// 問いの entity の集合と、それを集めた導出の指紋 (05 §3.1 の 6)。
    entities: Option<(String, Arc<BTreeSet<String>>)>,
}

fn state(inner: &Inner) -> std::sync::MutexGuard<'_, State> {
    inner
        .unit_index_state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// 作り方の版。
pub(crate) fn versions() -> Versions {
    Versions {
        unit_index: UNIT_INDEX_VERSION,
        rules: evorag_retrieval::normalize::RULES_VERSION,
    }
}

/// 単位の索引の置き場所 (05 §2.3)。
pub(crate) fn dir(root: &Path) -> PathBuf {
    crate::embedding::memory_dir(root).join("unit")
}

/// 単位の索引を開く (v0.6 の形式の根だけ、05 §2.5 の「作りの細目」)。開けなければ `None` (想起は単位の索引を
/// 使わない)。
pub(crate) fn open(store: &Store) -> Option<Arc<UnitIndex>> {
    if !store.is_v06_root() {
        return None;
    }
    match UnitIndex::open(&dir(store.data_root()), versions()) {
        Ok((ix, opened)) => {
            if let Opened::NeedsRebuild(why) = &opened {
                tracing::info!(reason = %why, "the unit index is made again");
            }
            Some(Arc::new(ix))
        }
        Err(e) => {
            tracing::warn!(error = %e, "the unit index could not be opened");
            None
        }
    }
}

/// 単位が変わったかもしれない。
pub(crate) fn touch(inner: &Inner) {
    state(inner).version += 1;
}

/// 要るか (起動時の突き合わせが済み、確かめていない変更があるとき)。
pub(crate) fn needed(inner: &Inner) -> bool {
    if inner.unit_index.is_none() || !inner.startup_done.load(std::sync::atomic::Ordering::SeqCst) {
        return false;
    }
    let st = state(inner);
    st.clean != Some(st.version)
}

/// 試験と `doctor` のための数: このプロセスの間に世代を書いた回数と、外した回数。
pub(crate) fn counts(inner: &Inner) -> (usize, usize) {
    let st = state(inner);
    (st.built, st.withdrawn)
}

/// 問いの entity の集合と、それを集めた導出の指紋 (05 §3.1 の 6)。想起は、世代の導出の指紋と同じときだけ使う。
pub(crate) fn entities(inner: &Inner) -> Option<(String, Arc<BTreeSet<String>>)> {
    state(inner).entities.clone()
}

/// 読んだ結果。
enum Planned {
    /// 世代の導出の指紋が今と同じ (作り直さない)。entity の集合を持っていなければ集め直したもの。
    Same(Option<(String, BTreeSet<String>)>),
    /// この導出の指紋で、この項目の世代を作る。
    Ready {
        derive: String,
        entries: Vec<Entry>,
        entities: BTreeSet<String>,
    },
    /// フェイルクローズ (世代を外す)。
    Closed,
    /// 記録を読めなかった (間をおいて試し直す)。
    Failed,
}

/// 記録した単位を読んで項目を作る (I/O は読み取りだけ)。
fn plan(inner: &Inner, store: &Store, ix: &UnitIndex) -> Planned {
    if inner.facts_key.key().is_none() {
        return Planned::Closed;
    }
    let Ok(r) = store.read() else {
        return Planned::Failed;
    };
    // 導出で付けた private の印を信じられない間は使わない (05 §2.5、04 §5.5)。
    if !super::derive::units_current(inner, &r) {
        return Planned::Closed;
    }
    let Some(derive) = super::derive::recorded_fingerprint(&r) else {
        return Planned::Closed;
    };
    let same = ix.current().is_some_and(|g| g.derive() == derive);
    if same
        && state(inner)
            .entities
            .as_ref()
            .is_some_and(|(d, _)| *d == derive)
    {
        return Planned::Same(None);
    }
    let mut entries: Vec<Entry> = Vec::new();
    let mut entities: BTreeSet<String> = BTreeSet::new();
    let mut unreadable = 0usize;
    let read = r.for_each(KIND_UNIT, |x| {
        match x {
            Read::Ok(e) => match e.body_as::<UnitBody>() {
                Ok(b) => {
                    if let Some(name) = query_entity_of(&b) {
                        entities.insert(name);
                    }
                    if same {
                        // 世代は今のまま。entity の集合だけ集める。
                    } else if let Some(text) = entry_text(&b) {
                        entries.push(Entry {
                            unit: e.id,
                            terms: evorag_retrieval::doc_input(e.id, e.id, &text).terms,
                        });
                    }
                }
                Err(_) => unreadable += 1,
            },
            _ => unreadable += 1,
        }
        true
    });
    if read.is_err() {
        return Planned::Failed;
    }
    if unreadable > 0 {
        tracing::warn!(
            unreadable,
            "units could not be read; the unit index is withdrawn"
        );
        return Planned::Closed;
    }
    if same {
        return Planned::Same(Some((derive, entities)));
    }
    entries.sort_by_key(|e| e.unit);
    Planned::Ready {
        derive,
        entries,
        entities,
    }
}

/// 単位の索引を今の単位に合わせる (起動の後と sleep-time の手順、private の操作の中)。合わせられたら `true`。
pub(crate) async fn sync(inner: &Arc<Inner>) -> bool {
    let Some(ix) = inner.unit_index.clone() else {
        return true;
    };
    for _ in 0..SYNC_TRIES {
        let version = state(inner).version;
        let worker = inner.clone();
        let ix2 = ix.clone();
        let planned = tokio::task::spawn_blocking(move || plan(&worker, &worker.store, &ix2))
            .await
            .unwrap_or(Planned::Failed);
        if matches!(planned, Planned::Failed) {
            return false;
        }
        // 鍵は spawn の前に取る (終了の処理が鍵を取れたら、出した書き込みは終わっている)。
        let lock = inner.index_lock.clone().lock_owned().await;
        if state(inner).version != version {
            continue;
        }
        let worker = inner.clone();
        let ix2 = ix.clone();
        let done = tokio::task::spawn_blocking(move || {
            let _lock = lock;
            apply(&worker, &ix2, planned)
        })
        .await
        .unwrap_or(false);
        if done {
            state(inner).clean = Some(version);
        }
        return done;
    }
    false
}

/// 読んだ結果を当てる (呼び手は `index_lock` を持つ)。
fn apply(inner: &Inner, ix: &UnitIndex, planned: Planned) -> bool {
    match planned {
        Planned::Same(found) => {
            if let Some((derive, set)) = found {
                state(inner).entities = Some((derive, Arc::new(set)));
            }
            true
        }
        Planned::Ready {
            derive,
            entries,
            entities,
        } => match ix.publish(&derive, &entries) {
            Ok(()) => {
                let mut st = state(inner);
                st.built += 1;
                st.entities = Some((derive, Arc::new(entities)));
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "the unit index could not be written");
                false
            }
        },
        Planned::Closed => {
            state(inner).entities = None;
            if ix.current().is_none() {
                return true;
            }
            match ix.withdraw() {
                Ok(()) => {
                    state(inner).withdrawn += 1;
                    true
                }
                Err(e) => {
                    tracing::warn!(error = %e, "the unit index could not be withdrawn");
                    false
                }
            }
        }
        Planned::Failed => false,
    }
}

/// 消した ID を単位の索引から除く (忘れる・削除の後、05 §2.5。呼び手は `index_lock` を持つ)。除けたら (除くものが
/// 無いときも) `true`。
pub(crate) fn remove(inner: &Inner, gone: &HashSet<Id>) -> bool {
    let Some(ix) = &inner.unit_index else {
        return true;
    };
    match ix.remove(gone) {
        Ok(changed) => {
            if changed {
                // 消した単位の entity を残さない (導き直した後の作り直しで集め直す)。
                state(inner).entities = None;
            }
            true
        }
        Err(e) => {
            state(inner).entities = None;
            tracing::warn!(error = %e, "deleted units could not be removed from the unit index");
            // 除けない世代は使わせない (外す)。
            ix.withdraw().is_ok()
        }
    }
}
