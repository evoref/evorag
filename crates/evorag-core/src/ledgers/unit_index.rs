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
//! - **ベクトル** (05 §2.5 の「ベクトルの細目」): 作り直すときに、埋め込みの記録 (`unit` が `unit_index`) のうち、
//!   使うモデルで今の本文の値の鍵のものを写す。埋め込みの手順が記録を書いた後 ([`vectors_added`]) と、埋め込みの
//!   モデルが世代のものと違うときは、導出の指紋が同じでも作り直す。作り直すときに、世代に入らない単位 (private・
//!   無い) と、今の本文でない記録を消す。
//! - 作り直しは `index_lock` の下で当てる (忘れる・削除の除き方と入れ違わないため。読んでから当てるまでに単位が
//!   変わったかもしれなければ読み直す)。

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use evorag_index::unit::{Entry, Opened, UnitIndex, Versions};
use evorag_memory::unit_index::{UNIT_INDEX_VERSION, entry_text, query_entity_of};
use evorag_memory::{KIND_UNIT, UNIT_UNIT_INDEX, UnitBody};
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
    /// 埋め込みの手順が記録を書いた (導出の指紋が同じでも作り直す)。
    force: bool,
    /// 埋め込みの手順が扱い終えて、作り直しを待つ単位 (次に世代を書いたら空にする)。
    vec_pending: HashSet<Id>,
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
    // 話題の群も同じ時機に確かめ直す (04 §5.7 の「作り直し」)。
    crate::organize::touch(inner);
}

/// 埋め込みの手順が単位 `units` を扱い終えた (記録を書いたなら `wrote`)。作り直すまで、その単位を埋め込みの手順に
/// 渡さない。
pub(crate) fn vectors_added(inner: &Inner, units: impl IntoIterator<Item = Id>, wrote: bool) {
    let mut st = state(inner);
    st.vec_pending.extend(units);
    if wrote {
        st.force = true;
        st.version += 1;
    }
}

/// 埋め込みの手順が作り直しを待っている単位。
pub(crate) fn vec_pending(inner: &Inner) -> HashSet<Id> {
    state(inner).vec_pending.clone()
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
        embed: Option<String>,
        entries: Vec<Entry>,
        entities: BTreeSet<String>,
        /// 消す埋め込みの記録 (世代に入らない単位・今の本文でない記録)。
        stale: Vec<Id>,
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
    // 使う埋め込みのモデル: 繋がっているモデル、無ければ今の世代のもの (05 §2.5 の「ベクトルの細目」)。
    let connected = crate::embedding::embedder(inner).map(|(_, k)| k);
    let current = ix.current();
    let embed = connected.clone().or_else(|| {
        current
            .as_ref()
            .and_then(|g| g.embed_key().map(str::to_owned))
    });
    let force = state(inner).force;
    let same = current.as_ref().is_some_and(|g| {
        g.derive() == derive
            && !force
            && !matches!((connected.as_deref(), g.embed_key()), (Some(c), Some(k)) if c != k)
    });
    if same
        && state(inner)
            .entities
            .as_ref()
            .is_some_and(|(d, _)| *d == derive)
    {
        return Planned::Same(None);
    }
    let mut entries: Vec<Entry> = Vec::new();
    let mut texts: Vec<String> = Vec::new();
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
                            vector: None,
                        });
                        texts.push(text);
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
    let Some(stale) = attach_vectors(inner, &r, embed.as_deref(), &mut entries, &texts) else {
        return Planned::Failed;
    };
    entries.sort_by_key(|e| e.unit);
    Planned::Ready {
        derive,
        embed,
        entries,
        entities,
        stale,
    }
}

/// 項目 `entries` (本文は `texts`、同じ順) に、モデル `embed` の今の本文の埋め込みを添え、消す記録 (世代に入らない
/// 単位・今の本文でない記録) を返す。読めなければ `None`。
fn attach_vectors(
    inner: &Inner,
    r: &evorag_store::ReadTxn<'_>,
    embed: Option<&str>,
    entries: &mut [Entry],
    texts: &[String],
) -> Option<Vec<Id>> {
    let fkey = inner.facts_key.key()?;
    let want: std::collections::HashMap<Id, String> = entries
        .iter()
        .zip(texts)
        .map(|(e, t)| (e.unit, evorag_memory::value_key(fkey, t).to_hex()))
        .collect();
    let mut stale = Vec::new();
    // 単位 → (記録の ID、新しいもの)。
    let mut found: std::collections::HashMap<Id, Id> = std::collections::HashMap::new();
    for (id, b) in evorag_memory::embedding_bodies(r).ok()? {
        if b.unit != UNIT_UNIT_INDEX {
            continue;
        }
        match want.get(&b.target) {
            Some(vk) if b.vk.as_deref() == Some(vk.as_str()) => {
                if embed == Some(b.model_key.as_str()) {
                    let newer = found.get(&b.target).is_none_or(|kept| *kept < id);
                    if newer {
                        if let Some(old) = found.insert(b.target, id) {
                            stale.push(old);
                        }
                    } else {
                        stale.push(id);
                    }
                }
            }
            // 世代に入らない単位 (private・無い) と、今の本文でない記録。
            _ => stale.push(id),
        }
    }
    for e in entries.iter_mut() {
        if let Some(rec) = found.get(&e.unit) {
            e.vector = evorag_memory::embedding_vector(r, *rec)
                .ok()
                .flatten()
                .filter(|v| !v.is_empty() && v.iter().all(|x| x.is_finite()));
        }
    }
    stale.sort();
    Some(stale)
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
        let stale = match &planned {
            Planned::Ready { stale, .. } => stale.clone(),
            _ => Vec::new(),
        };
        let done = tokio::spawn(async move {
            let _lock = lock;
            let applied = tokio::task::spawn_blocking({
                let worker = worker.clone();
                move || apply(&worker, &ix2, planned)
            })
            .await
            .unwrap_or(false);
            if applied && !stale.is_empty() {
                // 世代に入らない単位の埋め込みの記録を消す (private の値のベクトルを残さない、05 §2.5)。
                let w = crate::writes(&worker);
                let ops: Vec<_> = stale
                    .iter()
                    .flat_map(|id| w.delete_embedding(*id))
                    .collect();
                if let Err(e) = crate::write_derived(&worker, ops).await {
                    tracing::warn!(error = %e, "unit index embeddings could not be deleted");
                }
            }
            applied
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
            embed,
            entries,
            entities,
            stale: _,
        } => match ix.publish(&derive, embed.as_deref(), &entries) {
            Ok(()) => {
                let mut st = state(inner);
                st.built += 1;
                st.entities = Some((derive, Arc::new(entities)));
                st.force = false;
                st.vec_pending.clear();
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
    crate::organize::touch(inner);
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
