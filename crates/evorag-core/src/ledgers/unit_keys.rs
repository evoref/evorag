//! 単位の鍵を語彙の索引に入れる (04 §5.5、04 §4 の手順 5、v0.5 の根)。
//!
//! 記録した単位から [`evorag_memory::unit_keys::unit_keys`] で鍵を作り、単位の ID の項目として語彙の索引に入れる
//! (単位 1 つに 1 件。セッションに結び付けない値 [`crate::recall::UNIT_KEY_SESSION`] で入れる)。想起で当たったら、
//! 単位を読み直して、根拠のターンの往復を引く (`recall.rs` の `hit_turns`)。鍵の埋め込み (ベクトルの索引) は
//! まだ作らない (語彙の索引だけ。v0.4 の事実の鍵と同じ)。
//!
//! - **突き合わせ** ([`sync`]): 起動の後と、導出の手順が導き終えた後・セッションを消した後・忘れるの当て直しの後・
//!   索引の整理の job の後 ([`touch`]) に、単位から求めた鍵と、索引に入れた鍵 (単位ごとの指紋) を比べ、違う単位の
//!   項目だけを入れ替える。単位の ID は値の鍵から決まるので、同じ ID のまま値の書き方 (鍵の本文) が変わりうる。
//!   指紋は索引の置き場所の `unit-keys.json` に持つ (作り直せる派生の値、05 §2.3)。入れ替える前に、入れ替える
//!   単位を除いた指紋を書く (途中で止まったら、次の起動で入れ替え直す)。読めなければ、すべての単位を入れ替える。
//! - **フェイルクローズ**: `memory.forget_key` が使えない、記録した導出の指紋の成分が今と合わない (導出が今の入力で
//!   済んでいない。導出で付けた private の印を信じられない)、読めない単位がある、ときは、単位の鍵の項目をすべて
//!   索引から外す (区切りの鍵と同じ、04 §5.5)。導き終えたら入れ直す。
//! - 索引から除けなかったときは、除く ID を索引の整理の job に書き (04 §7.7 の 2)、次の回に指紋から入れ替え直す。
//! - **変わった分だけ読む** (v0.6、04 §5.5): 指紋のファイルに合わせ終えた `index.changed` の組を持ち、`index.changed`
//!   の並びの単位だけを読む ([`super::changed`])。読まなかった単位は、指紋と語彙の索引の項目がそのまま正しいことに
//!   頼る (鍵の本文は読まないので、埋め込みの手順が本文を要るときは、全件を読み直させる、[`want_all`])。

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use evorag_memory::b3::Dictionary;
use evorag_memory::unit_keys::{UNIT_KEYS_VERSION, UnitKey, unit_keys};
use evorag_memory::{KIND_UNIT, UnitBody};
use evorag_store::meta_values::IndexChanged;
use evorag_store::{Read, Store};
use evorag_types::Id;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::changed::{KeyReads, Mark, Scope, Side};
use crate::Inner;

/// 指紋の置き場所の名前 (索引の置き場所 `index/memory/` の中、05 §2.3)。
const STATE_FILE: &str = "unit-keys.json";
/// 指紋のファイルの形式名と版。
const STATE_FORMAT: &str = "evorag-unit-keys";
const STATE_VERSION: u32 = 1;

/// 記録を読み直す回数の上限 (読んでから索引を書き換える経路の直列化を取るまでに変更が続いたとき)。
const SYNC_TRIES: usize = 3;

/// 手順の状態 (このプロセスの間だけ)。
#[derive(Default)]
pub(crate) struct State {
    /// 単位が変わったかもしれないたびに増える。突き合わせ終えた版と違えば、もう一度突き合わせる。
    version: u64,
    clean: Option<u64>,
    /// 索引に入れた鍵の指紋 (単位の ID ごと)。起動の後に突き合わせるまでと、前の回が失敗した後は `None` (ファイル
    /// から読む)。
    indexed: Option<BTreeMap<Id, String>>,
    /// 索引に入れた鍵の本文 (`indexed` のうち、このプロセスで本文を読んだ単位。埋め込みの手順が読む)。
    texts: BTreeMap<Id, String>,
    /// `indexed` が合っている `index.changed` の組 (合わせていなければ `None`)。
    mark: Option<Mark>,
    /// 今の `indexed` をファイルに書けた。
    saved: bool,
    /// 索引を当てた回数 (読んでから当てるまでに、別の突き合わせが当てていないかを見る)。
    applied: u64,
    /// 次は全件を読む (埋め込みの手順が、本文を読んでいない単位の鍵を要る)。
    all: bool,
    /// このプロセスの間に入れ替えた単位と、除いた単位の数 ([`counts`])。
    changed_total: usize,
    removed_total: usize,
    /// 読み方の数 ([`reads`])。
    reads: KeyReads,
}

fn state(inner: &Inner) -> std::sync::MutexGuard<'_, State> {
    inner.unit_keys.lock().unwrap_or_else(|e| e.into_inner())
}

/// 単位が変わったかもしれない (導き終えた・セッションを消した・忘れるを当て直した・索引の整理の job を流した)。
pub(crate) fn touch(inner: &Inner) {
    state(inner).version += 1;
    // 単位の索引も同じ時機に確かめ直す (05 §2.5 の「作り直すか」)。
    super::unit_index::touch(inner);
}

/// 次の突き合わせで全件を読ませる (埋め込みの手順が、本文を読んでいない単位の鍵を要るとき)。
pub(crate) fn want_all(inner: &Inner) {
    let mut st = state(inner);
    if !st.all {
        st.all = true;
        st.version += 1;
    }
}

/// 要るか (起動時の突き合わせが済み、突き合わせていない変更があるとき)。鍵が使えないときも、前に
/// 入れた項目を外すために動かす。
pub(crate) fn needed(inner: &Inner) -> bool {
    if inner.index.is_none() || !inner.startup_done.load(std::sync::atomic::Ordering::SeqCst) {
        return false;
    }
    let st = state(inner);
    st.clean != Some(st.version)
}

/// 試験と `doctor` のための数: このプロセスの間に入れ替えた単位と、除いた単位の数。
pub(crate) fn counts(inner: &Inner) -> (usize, usize) {
    let st = state(inner);
    (st.changed_total, st.removed_total)
}

/// 試験のための数: このプロセスの間の読み方。
pub(crate) fn reads(inner: &Inner) -> KeyReads {
    state(inner).reads
}

/// 索引に入れた単位の鍵のうち、このプロセスで本文を読んでいない単位 (変わった分だけ読んだ回の残り)。
pub(crate) fn unread(inner: &Inner) -> Vec<Id> {
    let st = state(inner);
    st.indexed
        .as_ref()
        .map(|h| {
            h.keys()
                .filter(|id| !st.texts.contains_key(id))
                .copied()
                .collect()
        })
        .unwrap_or_default()
}

/// 索引に入れた単位 `unit` の鍵の本文 (埋め込みの手順が読む)。入れていない・本文を読んでいなければ `None`。
pub(crate) fn indexed_text(inner: &Inner, unit: Id) -> Option<String> {
    state(inner).texts.get(&unit).cloned()
}

/// 試験のため: 索引に入れた単位 `unit` の鍵の本文。変わった分だけ読んだ回で本文を読んでいない単位は、記録から
/// 求め直し、指紋が索引に入れたものと合うときだけ返す。
pub(crate) fn indexed_text_all(inner: &Inner, unit: Id) -> Option<String> {
    if let Some(t) = indexed_text(inner, unit) {
        return Some(t);
    }
    let want = state(inner).indexed.as_ref()?.get(&unit).cloned()?;
    let r = inner.store.read().ok()?;
    let Read::Ok(e) = r.get(KIND_UNIT, unit).ok()?? else {
        return None;
    };
    let body = e.body_as::<UnitBody>().ok()?;
    let k = unit_keys([(unit, &body)], Dictionary::bundled()).pop()?;
    (fingerprint(&k) == want).then_some(k.text)
}

/// 索引に入れた単位の鍵のうち、本文を読んだ単位の ID (突き合わせる前は空)。
pub(crate) fn indexed_ids(inner: &Inner) -> HashSet<Id> {
    state(inner).texts.keys().copied().collect()
}

/// 単位の項目の指紋: 作り方の版と鍵の本文の SHA-256。
fn fingerprint(key: &UnitKey) -> String {
    let mut h = Sha256::new();
    h.update(b"evorag.unit_keys.1\0");
    h.update(UNIT_KEYS_VERSION.to_be_bytes());
    h.update(key.text.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// 突き合わせの前に分かっていること (前の回の結果か、指紋のファイル)。
struct Base {
    recorded: BTreeMap<Id, String>,
    texts: BTreeMap<Id, String>,
    mark: Option<Mark>,
    saved: bool,
    applied: u64,
    all: bool,
    /// 語彙の索引にある単位の鍵の項目。
    in_lex: HashSet<Id>,
}

/// 求めた鍵。
enum Planned {
    /// 入れる鍵 (読んだ単位の分。単位の ID の順) と、読んだ範囲と、読んだ `index.changed` の組。
    Ready {
        keys: Vec<UnitKey>,
        scope: Scope,
        at: Mark,
    },
    /// 鍵が使えない・導出が今の入力で済んでいない・読めない単位がある (すべて外す)。
    Closed,
    /// 記録を読めなかった (間をおいて試し直す)。
    Failed,
}

/// 読む範囲を決める。指紋の分かっている単位のうち、読まない単位が語彙の索引に無ければ (索引を作り直した)、全件を読む。
fn scope_of(base: &Base, changed: &IndexChanged) -> Scope {
    if base.all {
        return Scope::All;
    }
    let scope = super::changed::scope(Side::Units, changed, base.mark);
    let skip = |id: &Id| matches!(&scope, Scope::Only(ids) if ids.contains(id));
    // 指紋と語彙の索引の項目が食い違えば (索引を作り直した・指紋のファイルを書き換えた)、全件を読む。
    if scope != Scope::All
        && (base
            .recorded
            .keys()
            .any(|id| !skip(id) && !base.in_lex.contains(id))
            || base
                .in_lex
                .iter()
                .any(|id| !skip(id) && !base.recorded.contains_key(id)))
    {
        return Scope::All;
    }
    scope
}

/// 記録した単位を読んで鍵を求める (I/O は読み取りだけ)。
fn plan(inner: &Inner, store: &Store, base: &Base) -> Planned {
    if inner.facts_key.key().is_none() {
        return Planned::Closed;
    }
    let Ok(r) = store.read() else {
        return Planned::Failed;
    };
    // 導出で付けた private の印を信じられない間は入れない (04 §5.5)。
    if !super::derive::units_current(inner, &r) {
        return Planned::Closed;
    }
    // 同じ読み取りの `index.changed` で読む範囲を決める (読んだ後の変更は、次の回の並びに入る)。
    let changed = IndexChanged::read(
        r.meta(evorag_store::meta::INDEX_CHANGED)
            .ok()
            .flatten()
            .as_deref(),
    );
    let at = Mark::of(&changed);
    let scope = scope_of(base, &changed);
    let mut units: Vec<(Id, UnitBody)> = Vec::new();
    let mut unreadable = 0usize;
    let mut take = |x: Read| match x {
        Read::Ok(e) => match e.body_as::<UnitBody>() {
            Ok(b) => units.push((e.id, b)),
            Err(_) => unreadable += 1,
        },
        _ => unreadable += 1,
    };
    match &scope {
        Scope::Nothing => {}
        Scope::Only(ids) => {
            for id in ids {
                match r.get(KIND_UNIT, *id) {
                    Ok(Some(x)) => take(x),
                    Ok(None) => {}
                    Err(_) => return Planned::Failed,
                }
            }
        }
        Scope::All => {
            let read = r.for_each(KIND_UNIT, |x| {
                take(x);
                true
            });
            if read.is_err() {
                return Planned::Failed;
            }
        }
    }
    if unreadable > 0 {
        // 導出の手順が読めない単位を作り直す (区切りの鍵の手順も同じ単位で導き直させる)。
        tracing::warn!(
            unreadable,
            "units could not be read; unit keys are withdrawn"
        );
        return Planned::Closed;
    }
    Planned::Ready {
        keys: unit_keys(units.iter().map(|(id, b)| (*id, b)), Dictionary::bundled()),
        scope,
        at,
    }
}

/// `doctor --deep` のため: 記録した単位の全件から求めた、索引に入れる単位の鍵の指紋 (単位の ID → 指紋。生きている
/// 突き合わせの (c) と同じ関数、03 §10.1)。読めない単位があれば `None`。導出が今の入力で済んでいるかは呼び手が
/// 確かめる。
pub(crate) fn full_fingerprints(store: &Store) -> Option<BTreeMap<Id, String>> {
    let r = store.read().ok()?;
    let mut units: Vec<(Id, UnitBody)> = Vec::new();
    let mut unreadable = 0usize;
    r.for_each(KIND_UNIT, |x| {
        match x {
            Read::Ok(e) => match e.body_as::<UnitBody>() {
                Ok(b) => units.push((e.id, b)),
                Err(_) => unreadable += 1,
            },
            _ => unreadable += 1,
        }
        true
    })
    .ok()?;
    if unreadable > 0 {
        return None;
    }
    Some(
        unit_keys(units.iter().map(|(id, b)| (*id, b)), Dictionary::bundled())
            .iter()
            .map(|k| (k.unit, fingerprint(k)))
            .collect(),
    )
}

/// 指紋のファイルの中身。
#[derive(Debug, Serialize, Deserialize)]
struct StateFile {
    format: String,
    version: u32,
    /// 単位の鍵の作り方の版 (変われば指紋も変わる)。
    unit_keys: u32,
    /// 単位の ID → 指紋。
    units: BTreeMap<Id, String>,
    /// 合わせ終えた `index.changed` の組 (v0.6。無ければ全件を読む)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    synced: Option<Mark>,
}

fn state_path(root: &Path) -> PathBuf {
    crate::embedding::memory_dir(root).join(STATE_FILE)
}

/// 指紋と組を読む。無い・読めない・形式が違うときは空 (すべての単位を入れ替える)。作り方の版が違うときは組を
/// 捨てる (全件を読む)。
fn load_recorded(root: &Path) -> (BTreeMap<Id, String>, Option<Mark>) {
    let Ok(bytes) = std::fs::read(state_path(root)) else {
        return (BTreeMap::new(), None);
    };
    match serde_json::from_slice::<StateFile>(&bytes) {
        Ok(f) if f.format == STATE_FORMAT && f.version == STATE_VERSION => {
            let mark = f.synced.filter(|_| f.unit_keys == UNIT_KEYS_VERSION);
            (f.units, mark)
        }
        _ => {
            tracing::info!("the unit key fingerprints could not be read; all are rebuilt");
            (BTreeMap::new(), None)
        }
    }
}

/// 指紋と組を書く (一時名に書いて書き切ってから入れ替える)。
fn save_recorded(
    root: &Path,
    units: &BTreeMap<Id, String>,
    synced: Option<Mark>,
) -> std::io::Result<()> {
    let path = state_path(root);
    let Some(dir) = path.parent() else {
        return Err(std::io::Error::other("no index directory"));
    };
    std::fs::create_dir_all(dir)?;
    let body = serde_json::to_vec(&StateFile {
        format: STATE_FORMAT.into(),
        version: STATE_VERSION,
        unit_keys: UNIT_KEYS_VERSION,
        units: units.clone(),
        synced,
    })
    .map_err(std::io::Error::other)?;
    let tmp = dir.join(format!("{STATE_FILE}.tmp"));
    std::fs::write(&tmp, body)?;
    evorag_store::fsutil::sync_file(&tmp)?;
    evorag_store::fsutil::rename_durable(&tmp, &path)
}

/// 指紋のファイルを消す (`evorag rebuild` が索引を作り直すとき)。無ければ何もしない。
pub(crate) fn remove_recorded(root: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(state_path(root)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// 試験と `doctor --deep` のため: 指紋のファイルの中身 (単位の ID → 指紋) と組。
pub(crate) fn recorded_file(root: &Path) -> (BTreeMap<Id, String>, Option<Mark>) {
    load_recorded(root)
}

/// 前の回の結果 (無ければ指紋のファイル) と、語彙の索引の単位の鍵の項目。
async fn base(inner: &Arc<Inner>) -> Base {
    let known = {
        let st = state(inner);
        st.indexed
            .clone()
            .map(|m| (m, st.texts.clone(), st.mark, st.saved, st.applied, st.all))
    };
    let (recorded, texts, mark, saved, applied, all) = match known {
        Some(k) => k,
        None => {
            let root = inner.store.data_root().to_path_buf();
            let (recorded, mark) = tokio::task::spawn_blocking(move || load_recorded(&root))
                .await
                .unwrap_or_default();
            let st = state(inner);
            (recorded, BTreeMap::new(), mark, true, st.applied, st.all)
        }
    };
    let in_lex = inner
        .index
        .as_ref()
        .map(|ix| ix.snapshot().ids_where(crate::recall::is_unit_key))
        .unwrap_or_default();
    Base {
        recorded,
        texts,
        mark,
        saved,
        applied,
        all,
        in_lex,
    }
}

/// 単位の鍵を索引に合わせる (起動の後と sleep-time の手順)。記録を読んで鍵を求めるのは、チャンクと索引を変える処理の
/// 鍵の外で行い、鍵を取ってから、その間に変更が無かったことを確かめて、落とされない task で当てる (変更があれば
/// 読み直す)。合わせられたら `true`。
pub(crate) async fn sync(inner: &Arc<Inner>) -> bool {
    if inner.index.is_none() {
        return true;
    }
    for _ in 0..SYNC_TRIES {
        let version = state(inner).version;
        let base = Arc::new(base(inner).await);
        let worker = inner.clone();
        let b2 = base.clone();
        let planned = tokio::task::spawn_blocking(move || plan(&worker, &worker.store, &b2))
            .await
            .unwrap_or(Planned::Failed);
        if matches!(planned, Planned::Failed) {
            return false;
        }
        // 鍵は spawn の前に取る (終了の処理が鍵を取れたら、出した保存は終わっている)。
        let lock = inner.index_lock.clone().lock_owned().await;
        {
            let st = state(inner);
            if st.version != version || st.applied != base.applied {
                continue;
            }
        }
        let worker = inner.clone();
        let done = tokio::spawn(async move {
            let _lock = lock;
            apply(&worker, planned, &base).await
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

/// 求めた鍵を索引に当てる (呼び手は `index_lock` を持つ)。
async fn apply(inner: &Arc<Inner>, planned: Planned, base: &Base) -> bool {
    let (keys, scope, at) = match planned {
        Planned::Ready { keys, scope, at } => (keys, scope, Some(at)),
        Planned::Closed => {
            tracing::info!("unit keys cannot be checked; they are withdrawn from the index");
            (Vec::new(), Scope::All, None)
        }
        Planned::Failed => return false,
    };
    {
        let mut st = state(inner);
        st.applied += 1;
        if at.is_some() {
            st.reads.count(&scope);
        }
    }
    let Some(ix) = inner.index.clone() else {
        return true;
    };
    let root = inner.store.data_root().to_path_buf();
    let recorded = &base.recorded;
    let desired: BTreeMap<Id, UnitKey> = keys.into_iter().map(|k| (k.unit, k)).collect();
    // 読んだ範囲の外は、前の回の指紋と本文をそのまま使う。
    let (mut want, mut texts) = match &scope {
        Scope::All => (BTreeMap::new(), BTreeMap::new()),
        Scope::Nothing => (recorded.clone(), base.texts.clone()),
        Scope::Only(ids) => (
            recorded
                .iter()
                .filter(|(id, _)| !ids.contains(id))
                .map(|(id, h)| (*id, h.clone()))
                .collect(),
            base.texts
                .iter()
                .filter(|(id, _)| !ids.contains(id))
                .map(|(id, t)| (*id, t.clone()))
                .collect(),
        ),
    };
    for (id, k) in &desired {
        want.insert(*id, fingerprint(k));
        texts.insert(*id, k.text.clone());
    }
    let in_lex = ix.snapshot().ids_where(crate::recall::is_unit_key);
    let in_vec: HashSet<Id> = crate::embedding::current(inner)
        .map(|(_, v)| {
            v.snapshot()
                .ids_where(|r| r.session == crate::recall::UNIT_KEY_SESSION)
        })
        .unwrap_or_default();
    // 入れ替える単位 (指紋が違う・語彙の索引に無い) と、除く単位 (今は鍵が無い)。
    let changed: BTreeSet<Id> = want
        .iter()
        .filter(|(id, h)| recorded.get(*id) != Some(*h) || !in_lex.contains(*id))
        .map(|(id, _)| *id)
        .collect();
    if changed.iter().any(|id| !desired.contains_key(id)) {
        // 読まなかった単位の項目が語彙の索引から消えていた (読んでから鍵を取るまでの間)。全件を読み直す。
        let mut st = state(inner);
        st.all = true;
        st.version += 1;
        return true;
    }
    let removed: BTreeSet<Id> = recorded
        .keys()
        .chain(&in_lex)
        .chain(&in_vec)
        .filter(|id| !want.contains_key(id))
        .copied()
        .collect();
    if scope == Scope::All && at.is_some() {
        state(inner).all = false;
    }
    if changed.is_empty() && removed.is_empty() {
        let same = base.saved && want == *recorded && base.mark == at;
        {
            let mut st = state(inner);
            st.indexed = Some(want.clone());
            st.texts = texts;
            st.mark = at;
        }
        let ok = same || persist(inner, &root, want, at).await;
        if ok {
            super::changed::synced(inner, Side::Units, at).await;
        }
        return ok;
    }
    super::changed::forget(inner, Side::Units);
    // 入れ替える前に、入れ替える単位を除いた指紋を書く (途中で止まったら、次の起動で入れ替え直す)。組は書かない
    // (次の起動で全件を読む)。
    let kept: BTreeMap<Id, String> = recorded
        .iter()
        .filter(|(id, _)| !changed.contains(id) && !removed.contains(id))
        .map(|(id, h)| (*id, h.clone()))
        .collect();
    {
        let r2 = root.clone();
        let saved = tokio::task::spawn_blocking(move || save_recorded(&r2, &kept, None)).await;
        if !matches!(saved, Ok(Ok(()))) {
            tracing::warn!("the unit key fingerprints could not be written; keys wait");
            let mut st = state(inner);
            st.indexed = None;
            st.texts.clear();
            st.mark = None;
            return false;
        }
    }
    let gone: HashSet<Id> = changed.iter().chain(&removed).copied().collect();
    let docs: Vec<_> = changed
        .iter()
        .map(|id| crate::recall::unit_doc(&desired[id]))
        .collect();
    let (n_changed, n_removed) = (changed.len(), removed.len());
    {
        let mut st = state(inner);
        st.indexed = None;
        st.texts.clear();
        st.mark = None;
        st.saved = false;
    }
    let worker = inner.clone();
    let gone2 = gone.clone();
    let removed_all =
        tokio::task::spawn_blocking(move || crate::remove_from_indexes(&worker, &gone2))
            .await
            .unwrap_or(false);
    if !removed_all {
        // 除けなかった ID は索引の整理の job で試し直す (04 §7.7 の 2)。入れ替える単位は入れ直さず、次の回に指紋から
        // 入れ替え直す。
        tracing::warn!("unit keys could not be removed from an index; a cleanup job retries");
        super::keys::queue_cleanup(inner, &gone).await;
        return false;
    }
    let added = docs.is_empty()
        || matches!(
            tokio::task::spawn_blocking(move || ix.add(docs)).await,
            Ok(Ok(()))
        );
    if !added {
        tracing::warn!("unit keys could not be written to the lexical index");
        return false;
    }
    {
        let mut st = state(inner);
        st.indexed = Some(want.clone());
        st.texts = texts;
        st.mark = at;
        st.changed_total += n_changed;
        st.removed_total += n_removed;
    }
    tracing::info!(changed = n_changed, removed = n_removed, "unit keys synced");
    // 消えた単位を指す鍵の埋め込みの記録を消す (private になった単位の埋め込みは残す。`/private off` で同じ鍵が戻る)。
    delete_orphan_embeddings(inner, &removed).await;
    let ok = persist(inner, &root, want, at).await;
    if ok {
        super::changed::synced(inner, Side::Units, at).await;
    }
    ok
}

/// 記録の無い単位を指す単位の鍵の埋め込みの記録を消す (除く単位があったときだけ走査する。単位を消す依頼は単位の関係も
/// 消すので、関係からは引かず、本体の `target` で見る。取りこぼした分は起動の突き合わせ (`orphans.rs`) が消す、03 §4.2
/// の規則 12)。private になった単位の埋め込みは残す (`/private off` で同じ鍵が戻る)。
async fn delete_orphan_embeddings(inner: &Arc<Inner>, removed: &BTreeSet<Id>) {
    if removed.is_empty() {
        return;
    }
    let store = inner.store.clone();
    let found = tokio::task::spawn_blocking(move || -> Option<Vec<Id>> {
        let r = store.read().ok()?;
        let mut out = Vec::new();
        for (id, b) in evorag_memory::embedding_bodies(&r).ok()? {
            if b.unit == evorag_memory::UNIT_UNIT_KEY
                && matches!(r.get(KIND_UNIT, b.target), Ok(None))
            {
                out.push(id);
            }
        }
        Some(out)
    })
    .await
    .ok()
    .flatten();
    let Some(ids) = found.filter(|v| !v.is_empty()) else {
        return;
    };
    let w = crate::writes(inner);
    let ops: Vec<_> = ids.iter().flat_map(|id| w.delete_embedding(*id)).collect();
    match crate::write_derived(inner, ops).await {
        Ok(_) => tracing::info!(
            removed = ids.len(),
            "unit key embeddings of removed units deleted"
        ),
        Err(e) => tracing::warn!(error = %e, "unit key embeddings could not be deleted"),
    }
}

/// 今の指紋と組を書く。
async fn persist(
    inner: &Inner,
    root: &Path,
    want: BTreeMap<Id, String>,
    synced: Option<Mark>,
) -> bool {
    let r2 = root.to_path_buf();
    let saved = tokio::task::spawn_blocking(move || save_recorded(&r2, &want, synced)).await;
    let ok = matches!(saved, Ok(Ok(())));
    if !ok {
        tracing::warn!("the unit key fingerprints could not be written");
        state(inner).mark = None;
    }
    state(inner).saved = ok;
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str) -> UnitKey {
        UnitKey {
            unit: Id::from_bytes([1; 16]),
            text: text.into(),
            turns: Vec::new(),
        }
    }

    /// 指紋は鍵の本文で決まる (同じ単位の ID のまま値の書き方が変われば、入れ替える)。
    #[test]
    fn the_fingerprint_follows_the_key_text() {
        assert_eq!(
            fingerprint(&key("residence 京都")),
            fingerprint(&key("residence 京都"))
        );
        assert_ne!(
            fingerprint(&key("residence 京都")),
            fingerprint(&key("residence 京都府"))
        );
    }
}
