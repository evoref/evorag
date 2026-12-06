//! 区切りの鍵を語彙とベクトルの索引に入れる (04 §5.5、04 §4 の手順 5、v0.5 の根)。
//!
//! 区切りごとに、使う台帳 ([`evorag_memory::select_ledger`]) の `keys` に区切りの鍵の検査 (B3) と導出の時点のふるい
//! を当て ([`evorag_memory::segment_keys`])、残った鍵を区切りの ID の項目として索引に入れる (鍵ごとに 1 件。
//! セッションに結び付けない値 [`crate::recall::SEGMENT_KEY_SESSION`] で入れる)。鍵の埋め込みは、埋め込みの手順
//! ([`crate::embedding`]) が語彙の索引との差から作り、(台帳の ID, 鍵の値の鍵) で記録する。同じ記録があれば
//! 埋め込みの要求を出さずに使い直す (`/private off` で同じ鍵が戻るとき・使う台帳が戻ったとき)。
//!
//! - **突き合わせ** ([`sync`]): 起動の後と、区切りか台帳を書いた後・指示か呼ぶ先が変わった後・セッションを消した後・
//!   索引の整理の job の後 ([`touch`]。発話のたびには行わない) に、記録から
//!   求めた鍵と、索引に入れた鍵 (区切りごとの指紋) を比べ、違う区切りの項目だけを入れ替える (区切りの ID の項目を
//!   語彙とベクトルのすべての世代の索引から除いてから、語彙の索引に足す)。指紋は索引の置き場所の
//!   `segment-keys.json` に持ち (作り直せる派生の値、05 §2.3)、入れ替える前に、入れ替える区切りを除いた指紋を
//!   書く (途中で止まったら、次の起動で入れ替え直す)。読めなければ、すべての区切りを入れ替える。
//! - **埋め込みを消す**: 台帳の区切りの鍵の埋め込みのうち、その台帳の今の検査の結果に無い鍵 (台帳を掃除した・
//!   規則の版が変わった) と、忘れるのふるいで除いた鍵のものを消す (04 §5.5・§7.2。掃除の前と後の検査の結果の
//!   差 [`evorag_memory::segment_keys::stale_embeddings`] と同じものを、状態から求める)。private のふるいで除いた
//!   鍵の埋め込みは残す (索引の項目だけを除く)。
//! - 導出の時点のふるいの private は、指示に加えて、導出 ([`super::derive`]) で private の印を付けた単位 (後継・根拠の
//!   位置で private になったものを含む) の値の鍵と照合の鍵で当てる (記録した単位を読む。単位を読めなければ、
//!   印を確かめられないのでフェイルクローズにし、導出の指紋を消して導き直させる)。この手順は sleep-time の手順の
//!   導出の後に置き、記録した導出の指紋の成分が今と合うとき ([`super::derive::recorded_matches`]) だけ鍵を入れる
//!   (導出が済んでいない・失敗している間は、古い単位の印でふるわずに鍵をすべて外す)。
//!
//! - 索引から除けなかったときは、除く ID を索引の整理の job に書き (04 §7.7 の 2)、次の回に記録の指紋から入れ替え
//!   直す。
//!
//! `memory.forget_key` が使えないとき・指示を読めないときは、区切りの鍵の項目をすべて索引から外す (鍵の値の鍵と
//! 忘れるの範囲を確かめられないため。03 §3.1.1 のフェイルクローズ。埋め込みは残す)。
//!
//! - **変わった分だけ読む** (v0.6、04 §5.5): 指紋のファイルに、合わせ終えた `index.changed` の組と、そのときの選択
//!   (使う台帳の選び方の入力) を持ち、`index.changed` の並びの区切りだけを読む ([`super::changed`])。読むのは、その
//!   区切りの記録・台帳・台帳の根拠のターンと、指示 (少ない) だけ。private の単位の鍵の集合は、前の回のものを使う
//!   (変われば `index.changed` が「全部」になる)。選択か作り方の版が違えば全件を読む。読まなかった区切りは、指紋と
//!   語彙の索引の項目がそのまま正しいことに頼る (鍵は読まないので、埋め込みの手順が鍵を要るときは、全件を読み
//!   直させる、[`want_all`])。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use evorag_memory::b2;
use evorag_memory::b3::Rules;
use evorag_memory::corrections::CORRECTION_V1;
use evorag_memory::segment_keys::{
    CheckedKeys, KeyDrop, SEGMENT_KEYS_VERSION, Screen, SegmentKey, check_keys, private_unit_keys,
};
use evorag_memory::{
    Current, DirectiveBody, DirectiveSet, ForgetKey, KIND_DIRECTIVE, KIND_SEGMENT, KIND_TURN,
    KIND_UNIT, LedgerBody, RuleVersions, SegmentBody, SelectEnv, Selection, StoredLedger,
    UNIT_SEGMENT_KEY, UnitBody, ValueKey, select_ledger, turn_rev_checked,
};
use evorag_store::meta_values::IndexChanged;
use evorag_store::{Read, ReadTxn, Store, WriteOp};
use evorag_types::{Id, PromptLanguage};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::changed::{KeyReads, Mark, Scope, Side};
use crate::{Inner, MemoryRoute};

/// 指紋の置き場所の名前 (索引の置き場所 `index/memory/` の中、05 §2.3)。
const STATE_FILE: &str = "segment-keys.json";
/// 指紋のファイルの形式名と版。
const STATE_FORMAT: &str = "evorag-segment-keys";
const STATE_VERSION: u32 = 1;

/// 索引に入れた区切りの鍵 (区切り 1 つ分)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Indexed {
    /// 使った台帳 (鍵の埋め込みを指す)。
    pub(crate) ledger: Id,
    /// 区切りのセッション (鍵の埋め込みの記録の `session`)。
    pub(crate) session: Id,
    /// 索引に入れた鍵 (台帳の順。1 つ以上)。
    pub(crate) keys: Vec<SegmentKey>,
    /// 区切りの項目の指紋 ([`fingerprint`])。
    hash: String,
}

/// 台帳ごとの検査とふるいの結果 (指示と台帳の `keys` が変わらなければ使い直す)。
#[derive(Debug, Clone)]
struct Memo {
    raw: Vec<String>,
    stamp: Stamp,
    /// 導出で private の印を付けた単位の鍵の集合の見分け ([`private_stamp`])。
    private: [u8; 32],
    first_turn: Option<Id>,
    checked: CheckedKeys,
    /// ふるいの後に残った鍵 (索引に入れる)。
    kept: Vec<SegmentKey>,
    /// 忘れるのふるいで除いた鍵の値の鍵 (埋め込みも消す)。
    forgotten: BTreeSet<ValueKey>,
}

/// 指示の集合の見分け (件数と最大の ID。指示は足すだけなので、変われば違う値になる)。
type Stamp = (usize, Option<Id>);

/// 手順の状態 (このプロセスの間だけ)。
#[derive(Default)]
pub(crate) struct State {
    /// 会話・指示・呼ぶ先・台帳が変わるたびに増える。突き合わせ終えた版と違えば、もう一度突き合わせる。
    version: u64,
    clean: Option<u64>,
    /// 索引に入れた区切りの鍵の指紋 (区切りの ID ごと)。起動の後に突き合わせるまでと、前の回が失敗した後は `None`
    /// (ファイルから読む)。
    hashes: Option<BTreeMap<Id, String>>,
    /// 索引に入れた区切りの鍵のうち、このプロセスで鍵を読んだ区切り (埋め込みの手順が読む)。
    indexed: HashMap<Id, Indexed>,
    /// `hashes` が合っている `index.changed` の組と、そのときの選択 (合わせていなければ `None`)。
    mark: Option<(Mark, RecordedChoice)>,
    /// 今の `hashes` の指紋をファイルに書けた。
    saved: bool,
    /// 索引を当てた回数 (読んでから当てるまでに、別の突き合わせが当てていないかを見る)。
    applied: u64,
    /// 次は全件を読む (埋め込みの手順が、鍵を読んでいない区切りの鍵を要る)。
    all: bool,
    memo: HashMap<Id, Memo>,
    /// 前の回の、導出で private の印を付けた単位の鍵の集合 (並びの区切りだけを読む回で使う)。
    private: Option<Arc<BTreeSet<ValueKey>>>,
    /// このプロセスの間に入れ替えた区切りと、除いた区切りの数 ([`counts`])。
    changed_total: usize,
    removed_total: usize,
    /// 読み方の数 ([`reads`])。
    reads: KeyReads,
}

fn state(inner: &Inner) -> std::sync::MutexGuard<'_, State> {
    inner.segment_keys.lock().unwrap_or_else(|e| e.into_inner())
}

/// 会話・指示・呼ぶ先・台帳が変わった。
pub(crate) fn touch(inner: &Inner) {
    state(inner).version += 1;
}

/// 要るか (起動時の突き合わせが済み、突き合わせていない変更があるとき)。
pub(crate) fn needed(inner: &Inner) -> bool {
    if inner.index.is_none()
        || inner.facts_key.key().is_none()
        || !inner.startup_done.load(std::sync::atomic::Ordering::SeqCst)
    {
        return false;
    }
    let st = state(inner);
    st.clean != Some(st.version)
}

/// 次の突き合わせで全件を読ませる (埋め込みの手順が、鍵を読んでいない区切りの鍵を要るとき)。
pub(crate) fn want_all(inner: &Inner) {
    let mut st = state(inner);
    if !st.all {
        st.all = true;
        st.version += 1;
    }
}

/// 索引に入れた区切りのうち、このプロセスで鍵を読んでいない区切り (変わった分だけ読んだ回の残り)。
pub(crate) fn unread(inner: &Inner) -> Vec<Id> {
    let st = state(inner);
    st.hashes
        .as_ref()
        .map(|h| {
            h.keys()
                .filter(|id| !st.indexed.contains_key(id))
                .copied()
                .collect()
        })
        .unwrap_or_default()
}

/// 索引に入れた区切り `segment` の鍵 (埋め込みの手順が読む)。鍵を読んでいなければ `None`。
pub(crate) fn indexed(inner: &Inner, segment: Id) -> Option<Indexed> {
    state(inner).indexed.get(&segment).cloned()
}

/// 索引に入れた区切りのうち、鍵を読んだ区切りの ID (突き合わせる前は空)。
pub(crate) fn indexed_ids(inner: &Inner) -> HashSet<Id> {
    state(inner).indexed.keys().copied().collect()
}

/// 試験のため: 索引に入れた区切りの鍵のうち、鍵を読んだもの (区切りの ID, 鍵の文字列)。区切りの ID の順。
pub(crate) fn snapshot(inner: &Inner) -> Vec<(Id, Vec<String>)> {
    let mut out: Vec<(Id, Vec<String>)> = state(inner)
        .indexed
        .iter()
        .map(|(id, x)| (*id, x.keys.iter().map(|k| k.text().to_owned()).collect()))
        .collect();
    out.sort_by_key(|(id, _)| *id);
    out
}

/// 試験のため: 索引に入れた区切りの鍵 (区切りの ID, 鍵の文字列。区切りの ID の順)。変わった分だけ読んだ回で鍵を
/// 読んでいない区切りは、記録から全件を求め直し、指紋が索引に入れたものと合う区切りの鍵を使う (合わなければ
/// 入れない)。
pub(crate) fn snapshot_all(inner: &Inner) -> Vec<(Id, Vec<String>)> {
    let mut out = snapshot(inner);
    let unread = unread(inner);
    if unread.is_empty() {
        return out;
    }
    let Some(key) = inner.facts_key.key().cloned() else {
        return out;
    };
    let base = Base {
        recorded: BTreeMap::new(),
        mark: None,
        saved: false,
        applied: 0,
        all: true,
        private: None,
        in_lex: HashSet::new(),
    };
    let Planned::Ready(p) = plan(
        &inner.store,
        inner.language,
        &key,
        &Choice::of(inner),
        HashMap::new(),
        &base,
    ) else {
        return out;
    };
    let hashes = state(inner).hashes.clone().unwrap_or_default();
    for id in unread {
        if let Some(x) = p
            .desired
            .get(&id)
            .filter(|x| hashes.get(&id) == Some(&x.hash))
        {
            out.push((id, x.keys.iter().map(|k| k.text().to_owned()).collect()));
        }
    }
    out.sort_by_key(|(id, _)| *id);
    out
}

/// 試験のための数: このプロセスの間の読み方。
pub(crate) fn reads(inner: &Inner) -> KeyReads {
    state(inner).reads
}

/// 区切りの項目の指紋: 作り方の版・使った台帳・鍵の文字列 (台帳の順) の SHA-256。鍵の値の鍵はデータ根の鍵と鍵の
/// 文字列で決まるので入れない。
fn fingerprint(ledger: Id, keys: &[SegmentKey]) -> String {
    let mut h = Sha256::new();
    h.update(b"evorag.segment_keys.1\0");
    h.update(SEGMENT_KEYS_VERSION.to_be_bytes());
    h.update(ledger.as_bytes());
    for k in keys {
        let t = k.text().as_bytes();
        h.update(u32::try_from(t.len()).unwrap_or(u32::MAX).to_be_bytes());
        h.update(t);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// 今の選択と直前の選択 (選び方の入力。呼ぶ先が決まっていなければ、役割の記録のモデルを今の選択とする)。導出
/// ([`super::derive`]) も同じ選択で選び、指紋の成分にする。
pub(super) struct Choice {
    current: Owned,
    pub(super) build_info: String,
    pub(super) previous: Option<String>,
    /// 採った対応付け (段 3 の辞書の写しと entity の別名と、利用者のまとめる。13 §6.6・04 §5.10)。導出に渡し、
    /// 指紋の版の成分 (`learned.maps`) にする。
    pub(super) maps: Arc<evorag_memory::LearnedMaps>,
    /// 段 3 の採用を使うか (`learning.dictionary` と `learning.enabled`。切っても、利用者のまとめるは使う)。
    pub(super) dictionary: bool,
}

enum Owned {
    Ready(String),
    Fallback {
        intended: Option<String>,
        called: String,
    },
}

/// 導出に使った選択の記録 (`memory.derive_fingerprint` の JSON の `selection`、03 §3.1.1・04 §5.3)。`doctor --deep`
/// が、llama-server に繋がずに同じ選択で導き直すため (03 §10.1)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct RecordedChoice {
    current: RecordedCurrent,
    build_info: String,
    previous: Option<String>,
    /// 段 3 の採用を使わなかった (`learning.dictionary` か `learning.enabled` を切っていた) ときだけ `false`
    /// (M6.8 で足した。無ければ使った)。`doctor --deep` が同じ対応付けで導き直すため。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dictionary: Option<bool>,
}

/// 記録する今の選択 (`kind` が `ready` か `fallback`)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum RecordedCurrent {
    Ready {
        model_key: String,
    },
    Fallback {
        intended: Option<String>,
        called: String,
    },
}

impl Choice {
    pub(super) fn of(inner: &Inner) -> Self {
        match crate::memory_role::resolve(inner).1 {
            MemoryRoute::Call(c) => {
                let previous = inner
                    .store
                    .read()
                    .ok()
                    .and_then(|r| super::save::previous_key(&r, inner));
                let t = super::Target::of(&c);
                let current = if t.fallback {
                    Owned::Fallback {
                        intended: t.role_model_key,
                        called: t.model_key,
                    }
                } else {
                    Owned::Ready(t.model_key)
                };
                Self {
                    current,
                    build_info: t.build_info,
                    previous,
                    maps: crate::learning::maps(inner),
                    dictionary: crate::learning::dictionary_on(inner),
                }
            }
            _ => match inner.store.read() {
                Ok(r) => {
                    let mut c = Self::fallback(&r, inner.memory_configured());
                    c.maps = crate::learning::maps(inner);
                    c.dictionary = crate::learning::dictionary_on(inner);
                    c
                }
                Err(_) => Self {
                    current: Owned::Ready(String::new()),
                    build_info: String::new(),
                    previous: None,
                    maps: crate::learning::maps(inner),
                    dictionary: crate::learning::dictionary_on(inner),
                },
            },
        }
    }

    /// 呼ぶ先が決まっていないときの選択: 区切りの呼び出しの役割 (`llm.memory` を設定した (`memory_configured`)
    /// ときは memory、しないときは chat) の記録のモデルを今の選択とし、`build_info` は空にする。`Inner` を使わない
    /// (llama-server に繋がない `doctor --deep` も使う、03 §10.1)。
    pub(super) fn fallback(r: &ReadTxn<'_>, memory_configured: bool) -> Self {
        Self {
            current: Owned::Ready(super::save::role_model_of(r, memory_configured)),
            build_info: String::new(),
            previous: super::save::previous_of(r, memory_configured),
            maps: Arc::new(crate::learning::maps_read(r, true)),
            dictionary: true,
        }
    }

    /// 導出の記録 (`memory.derive_fingerprint` の `selection`、03 §3.1.1) に書いた選択から戻す。対応付けは空で、
    /// 呼び手が記録の `dictionary` ([`Self::dictionary`]) に合わせて採用の記録から読んで入れる。
    pub(super) fn from_recorded(r: &RecordedChoice) -> Self {
        let current = match &r.current {
            RecordedCurrent::Ready { model_key } => Owned::Ready(model_key.clone()),
            RecordedCurrent::Fallback { intended, called } => Owned::Fallback {
                intended: intended.clone(),
                called: called.clone(),
            },
        };
        let dictionary = r.dictionary.unwrap_or(true);
        Self {
            current,
            build_info: r.build_info.clone(),
            previous: r.previous.clone(),
            maps: Arc::default(),
            dictionary,
        }
    }

    /// 導出の記録に書く形。
    pub(super) fn recorded(&self) -> RecordedChoice {
        let current = match &self.current {
            Owned::Ready(model_key) => RecordedCurrent::Ready {
                model_key: model_key.clone(),
            },
            Owned::Fallback { intended, called } => RecordedCurrent::Fallback {
                intended: intended.clone(),
                called: called.clone(),
            },
        };
        RecordedChoice {
            current,
            build_info: self.build_info.clone(),
            previous: self.previous.clone(),
            dictionary: (!self.dictionary).then_some(false),
        }
    }

    /// 選んだ役割のモデル (縮退の間は意図した model_key。無ければ呼んだ model_key)。
    pub(super) fn intended_model(&self) -> &str {
        match &self.current {
            Owned::Ready(model_key) => model_key,
            Owned::Fallback { intended, called } => intended.as_deref().unwrap_or(called),
        }
    }

    /// 直前の選択 (変種は今の版のもの)。
    pub(super) fn previous_selection(&self) -> Option<Selection<'_>> {
        self.previous.as_deref().map(|model_key| Selection {
            variant: b2::VARIANT,
            model_key,
        })
    }

    pub(super) fn current(&self) -> Current<'_> {
        match &self.current {
            Owned::Ready(model_key) => Current::Ready(Selection {
                variant: b2::VARIANT,
                model_key,
            }),
            Owned::Fallback { intended, called } => Current::Fallback {
                variant: b2::VARIANT,
                intended: intended.as_deref(),
                called,
            },
        }
    }
}

/// 記録から求めた、索引に入れる区切りの鍵。
struct Plan {
    /// 読んだ区切りのうち、鍵を入れる区切り。
    desired: HashMap<Id, Indexed>,
    /// 読んだ範囲と、読んだ `index.changed` の組と、使った選択。
    scope: Scope,
    at: Mark,
    choice: RecordedChoice,
    /// 使った private の単位の鍵の集合 (読まなかった回は前の回のもの)。
    private: Option<Arc<BTreeSet<ValueKey>>>,
    /// 検査かふるいを当て直した台帳と、その今の検査を通った鍵・忘れるのふるいで除いた鍵 (その台帳の埋め込みを、
    /// 鍵の下で見直す)。
    fresh: Vec<Fresh>,
    memo: HashMap<Id, Memo>,
}

/// 検査かふるいを当て直した台帳 1 つ。
struct Fresh {
    ledger: Id,
    live: BTreeSet<ValueKey>,
    forgotten: BTreeSet<ValueKey>,
}

/// 記録を読んだ結果。
enum Planned {
    Ready(Box<Plan>),
    /// 鍵の値の鍵か忘れるの範囲か private の単位を確かめられない (`memory.forget_key` が使えない・指示を読めない・
    /// 導出が今の入力で済んでいない)。区切りの鍵の項目をすべて外す (フェイルクローズ、03 §3.1.1・04 §5.5)。
    Closed,
    /// 単位を読めない (導出の指紋を消して導き直させ、それまで [`Planned::Closed`] と同じく鍵を外す)。
    UnitsUnreadable,
    /// 記録を読めなかった (次の回に試し直す)。
    Failed,
}

/// 指示の本体。読めない指示があれば `Err(())` (読み取りそのものの失敗は `Ok(None)`)。
fn directive_bodies(r: &ReadTxn<'_>) -> Result<Option<Vec<(Id, DirectiveBody)>>, ()> {
    let mut bodies = Vec::new();
    let mut unreadable = 0usize;
    let walked = r.for_each(KIND_DIRECTIVE, |x| {
        match x {
            Read::Ok(e) => match e.body_as::<DirectiveBody>() {
                Ok(b) => bodies.push((e.id, b)),
                Err(_) => unreadable += 1,
            },
            _ => unreadable += 1,
        }
        true
    });
    if walked.is_err() {
        return Ok(None);
    }
    if unreadable > 0 {
        tracing::warn!(
            unreadable,
            "directives could not be read; segment keys are withdrawn from the index"
        );
        return Err(());
    }
    Ok(Some(bodies))
}

/// 導出で private の印を付けた単位の鍵の集合の見分け (鍵の順に並べた SHA-256)。
fn private_stamp(keys: &BTreeSet<ValueKey>) -> [u8; 32] {
    let mut h = Sha256::new();
    for k in keys {
        h.update(k.0);
    }
    h.finalize().into()
}

/// 検査とふるいの入力のうち、台帳に依らないもの。
struct Cx<'a> {
    rules: &'a Rules<'a>,
    key: &'a ForgetKey,
    directives: &'a DirectiveSet,
    stamp: Stamp,
    private_units: &'a BTreeSet<ValueKey>,
    private: [u8; 32],
}

/// 台帳 1 つに検査とふるいを当てる。前と同じ入力なら使い直す (当て直したら 2 つ目が真)。
fn memo_of(
    old: &mut HashMap<Id, Memo>,
    ledger: Id,
    body: &LedgerBody,
    first_turn: Option<Id>,
    cx: &Cx<'_>,
) -> (Memo, bool) {
    let key = cx.key;
    let raw = &body.output.keys().items;
    if let Some(m) = old.remove(&ledger)
        && m.raw == *raw
        && m.stamp == cx.stamp
        && m.private == cx.private
        && m.first_turn == first_turn
    {
        return (m, false);
    }
    let checked = check_keys(cx.rules, key, &body.output);
    let screened = checked.screen(&Screen {
        key,
        directives: cx.directives,
        private_units: cx.private_units,
        first_turn,
    });
    let by_index: BTreeMap<usize, ValueKey> = checked.entries().map(|(i, k)| (i, k.vk())).collect();
    let forgotten = screened
        .dropped()
        .iter()
        .filter(|d| matches!(d.reason, KeyDrop::Forgotten(_)))
        .filter_map(|d| by_index.get(&d.index).copied())
        .collect();
    let memo = Memo {
        raw: raw.clone(),
        stamp: cx.stamp,
        private: cx.private,
        first_turn,
        kept: screened.keys().to_vec(),
        checked,
        forgotten,
    };
    (memo, true)
}

/// 導出で private の印を付けた単位の値の鍵と照合の鍵 (記録した単位から、04 §5.5)。読めない単位があれば `None`
/// (印を確かめられない。導出が作り直すまで、区切りの鍵の項目を外す)。
fn private_units(r: &ReadTxn<'_>, key: &ForgetKey) -> Option<BTreeSet<ValueKey>> {
    let mut units: Vec<UnitBody> = Vec::new();
    let mut unreadable = 0usize;
    r.for_each(KIND_UNIT, |x| {
        match x {
            Read::Ok(e) => match e.body_as::<UnitBody>() {
                Ok(b) => {
                    if b.private {
                        units.push(b);
                    }
                }
                Err(_) => unreadable += 1,
            },
            _ => unreadable += 1,
        }
        true
    })
    .ok()?;
    if unreadable > 0 {
        tracing::warn!(
            unreadable,
            "units could not be read; segment keys are withdrawn until they are derived again"
        );
        return None;
    }
    Some(private_unit_keys(key, &units))
}

/// 突き合わせの前に分かっていること (前の回の結果か、指紋のファイル)。
struct Base {
    recorded: BTreeMap<Id, String>,
    mark: Option<(Mark, RecordedChoice)>,
    saved: bool,
    applied: u64,
    all: bool,
    private: Option<Arc<BTreeSet<ValueKey>>>,
    /// 語彙の索引にある区切りの鍵の項目。
    in_lex: HashSet<Id>,
}

/// 読む範囲を決める。選択が違う・指紋の分かっている区切りのうち読まない区切りが語彙の索引に無い (索引を作り
/// 直した) ときは、全件を読む。
fn scope_of(base: &Base, changed: &IndexChanged, choice: &RecordedChoice) -> Scope {
    if base.all {
        return Scope::All;
    }
    let mark = base
        .mark
        .as_ref()
        .filter(|(_, c)| c == choice)
        .map(|(m, _)| *m);
    let scope = super::changed::scope(Side::Segments, changed, mark);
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

/// 区切りの記録 (読めなければ `None`)。
fn segment_of(r: &ReadTxn<'_>, id: Id) -> Result<Option<SegmentBody>, ()> {
    match r.get(KIND_SEGMENT, id) {
        Ok(Some(Read::Ok(e))) => Ok(e.body_as::<SegmentBody>().ok()),
        Ok(_) => Ok(None),
        Err(_) => Err(()),
    }
}

/// 記録を読んで、索引に入れる区切りの鍵を求める (I/O は読み取りだけ。索引を書き換える経路の直列化の外で呼ぶ)。
fn plan(
    store: &Store,
    lang: PromptLanguage,
    key: &ForgetKey,
    choice: &Choice,
    mut old: HashMap<Id, Memo>,
    base: &Base,
) -> Planned {
    let Ok(r) = store.read() else {
        return Planned::Failed;
    };
    // 導出が今の入力で済んでいなければ (記録した指紋が無い・成分が今と合わない)、導出で private の印を付けた単位の
    // 値でふるえないので、鍵をすべて外す (04 §5.5。導き終えたら突き合わせ直す)。
    if !super::derive::recorded_matches(&r, choice) {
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
    let recorded_choice = choice.recorded();
    let scope = scope_of(base, &changed, &recorded_choice);
    let only = match &scope {
        Scope::All => None,
        Scope::Nothing => Some(BTreeSet::new()),
        Scope::Only(ids) => Some(ids.clone()),
    };
    if only.as_ref().is_some_and(BTreeSet::is_empty) {
        // 何も読まない (指示も単位も読まない)。
        return Planned::Ready(Box::new(Plan {
            desired: HashMap::new(),
            scope,
            at,
            choice: recorded_choice,
            private: base.private.clone(),
            fresh: Vec::new(),
            memo: old,
        }));
    }
    let bodies = match directive_bodies(&r) {
        Ok(Some(b)) => b,
        Ok(None) => return Planned::Failed,
        Err(()) => return Planned::Closed,
    };
    let stamp: Stamp = (bodies.len(), bodies.iter().map(|(id, _)| *id).max());
    let directives = DirectiveSet::new(
        bodies,
        evorag_memory::redaction_marker(lang.as_str()),
        str::to_owned,
    );
    // 区切りと台帳と、台帳の使えるかを決めるターンの改訂の番号。並びの区切りだけを読むときは、その区切りの記録と
    // 台帳と、台帳の根拠のターンだけを読む。
    let mut segments: HashMap<Id, SegmentBody> = HashMap::new();
    let mut ledgers: HashMap<Id, Vec<(Id, LedgerBody)>> = HashMap::new();
    let mut revs: HashMap<Id, u32> = HashMap::new();
    match &only {
        None => {
            let Some(all) = super::snapshot::load_ledgers(&r) else {
                return Planned::Failed;
            };
            ledgers = all;
            let walked = r.for_each(KIND_SEGMENT, |x| {
                if let Read::Ok(e) = x
                    && let Ok(b) = e.body_as::<SegmentBody>()
                {
                    segments.insert(e.id, b);
                }
                true
            });
            let walked_turns = r.for_each(KIND_TURN, |x| {
                if let Read::Ok(e) = x
                    && let Some(rev) = turn_rev_checked(&e)
                {
                    revs.insert(e.id, rev);
                }
                true
            });
            if walked.is_err() || walked_turns.is_err() {
                return Planned::Failed;
            }
        }
        Some(ids) => {
            for id in ids {
                let Ok(seg) = segment_of(&r, *id) else {
                    return Planned::Failed;
                };
                if let Some(b) = seg {
                    segments.insert(*id, b);
                }
                let Some(list) = super::snapshot::ledgers_of(&r, *id) else {
                    return Planned::Failed;
                };
                for (_, body) in &list {
                    for src in body.sources() {
                        if revs.contains_key(&src.turn) {
                            continue;
                        }
                        match r.get(KIND_TURN, src.turn) {
                            Ok(Some(Read::Ok(e))) => {
                                if let Some(rev) = turn_rev_checked(&e) {
                                    revs.insert(src.turn, rev);
                                }
                            }
                            Ok(_) => {}
                            Err(_) => return Planned::Failed,
                        }
                    }
                }
                if !list.is_empty() {
                    ledgers.insert(*id, list);
                }
            }
        }
    }
    let env = SelectEnv {
        current: choice.current(),
        build_info: &choice.build_info,
        extra_hash: None,
        reasoning_budget: None,
        n_ctx: None,
        previous: choice.previous.as_deref().map(|model_key| Selection {
            variant: b2::VARIANT,
            model_key,
        }),
        versions: RuleVersions::current(CORRECTION_V1),
        turn_rev: |id: Id| revs.get(&id).copied(),
    };
    // private の単位の鍵の集合は、並びの区切りだけを読む回では前の回のものを使う (変われば「全部」になる)。
    let private = match (&only, &base.private) {
        (Some(_), Some(p)) => p.clone(),
        _ => match private_units(&r, key) {
            Some(p) => Arc::new(p),
            None => return Planned::UnitsUnreadable,
        },
    };
    let rules = Rules::bundled();
    let cx = Cx {
        rules: &rules,
        key,
        directives: &directives,
        stamp,
        private: private_stamp(&private),
        private_units: &private,
    };
    // 読んだ台帳 (使っていない台帳を含む。その埋め込みを見直すため) に検査とふるいを当てる。入力の変わらない
    // 台帳は前の結果を使う。
    let mut memo: HashMap<Id, Memo> = HashMap::new();
    let mut fresh = Vec::new();
    for (seg, list) in &ledgers {
        let first_turn = segments.get(seg).and_then(|s| s.pairs.first().copied());
        for (id, body) in list {
            let (m, recomputed) = memo_of(&mut old, *id, body, first_turn, &cx);
            if recomputed {
                fresh.push(Fresh {
                    ledger: *id,
                    live: m.checked.vks(),
                    forgotten: m.forgotten.clone(),
                });
            }
            memo.insert(*id, m);
        }
    }
    if only.is_some() {
        // 読まなかった台帳の結果は残す。
        memo.extend(old);
    }
    let mut desired = HashMap::new();
    for (seg, body) in &segments {
        let Some(stored) = ledgers.get(seg) else {
            continue;
        };
        let stored: Vec<StoredLedger<'_>> = stored
            .iter()
            .map(|(id, body)| StoredLedger { id: *id, body })
            .collect();
        let Some(chosen) = select_ledger(*seg, &stored, &env) else {
            continue;
        };
        let id = chosen.ledger.id;
        let Some(m) = memo.get(&id).filter(|m| !m.kept.is_empty()) else {
            continue;
        };
        desired.insert(
            *seg,
            Indexed {
                ledger: id,
                session: body.session,
                hash: fingerprint(id, &m.kept),
                keys: m.kept.clone(),
            },
        );
    }
    Planned::Ready(Box::new(Plan {
        desired,
        scope,
        at,
        choice: recorded_choice,
        private: Some(private),
        fresh,
        memo,
    }))
}

/// 当て直した台帳の区切りの鍵の埋め込みのうち、今の検査の結果に無い鍵と忘れた鍵のもの (鍵の下で読む。読んでから
/// 鍵を取るまでの間に保存された埋め込みも見るため)。
fn stale_embeddings(store: &Store, fresh: &[Fresh]) -> Option<Vec<Id>> {
    let r = store.read().ok()?;
    let mut stale = Vec::new();
    for f in fresh {
        for (e, b) in evorag_memory::embeddings_of(&r, f.ledger).ok()? {
            let Some(b) = b.filter(|b| b.unit == UNIT_SEGMENT_KEY) else {
                continue;
            };
            let vk = b.vk.as_deref().and_then(ValueKey::from_hex);
            if vk.is_none_or(|v| !f.live.contains(&v) || f.forgotten.contains(&v)) {
                stale.push(e);
            }
        }
    }
    stale.sort();
    Some(stale)
}

/// 指紋のファイルの中身。
#[derive(Debug, Serialize, Deserialize)]
struct StateFile {
    format: String,
    version: u32,
    /// 区切りの鍵の作り方の版 (読む側は指紋で比べる。人が見て分かるように書く)。
    segment_keys: u32,
    /// 区切りの ID → 指紋。
    segments: BTreeMap<Id, String>,
    /// 合わせ終えた `index.changed` の組 (v0.6。無ければ全件を読む)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    synced: Option<Mark>,
    /// 合わせたときの選択 (使う台帳の選び方の入力。今と違えば全件を読む)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    choice: Option<RecordedChoice>,
}

fn state_path(root: &Path) -> PathBuf {
    crate::embedding::memory_dir(root).join(STATE_FILE)
}

/// 読んだ指紋のファイル (区切りの ID → 指紋と、合わせ終えた組と選択)。
type Recorded = (BTreeMap<Id, String>, Option<(Mark, RecordedChoice)>);

/// 指紋と組を読む。無い・読めない・形式が違うときは空 (すべての区切りを入れ替える)。作り方の版が違うときは組を
/// 捨てる (全件を読む)。
fn load_recorded(root: &Path) -> Recorded {
    let path = state_path(root);
    let Ok(bytes) = std::fs::read(&path) else {
        return (BTreeMap::new(), None);
    };
    match serde_json::from_slice::<StateFile>(&bytes) {
        Ok(f) if f.format == STATE_FORMAT && f.version == STATE_VERSION => {
            let mark = match (f.synced, f.choice) {
                (Some(m), Some(c)) if f.segment_keys == SEGMENT_KEYS_VERSION => Some((m, c)),
                _ => None,
            };
            (f.segments, mark)
        }
        _ => {
            tracing::info!("the segment key fingerprints could not be read; all are rebuilt");
            (BTreeMap::new(), None)
        }
    }
}

/// 試験と `doctor --deep` のため: 指紋のファイルの中身 (区切りの ID → 指紋) と組。
pub(crate) fn recorded_file(root: &Path) -> (BTreeMap<Id, String>, Option<Mark>) {
    let (m, mark) = load_recorded(root);
    (m, mark.map(|(m, _)| m))
}

/// `doctor --deep` のため: 指紋のファイルの中身と、合わせ終えた組と選択 (03 §10.1)。
pub(super) fn recorded_with_choice(root: &Path) -> Recorded {
    load_recorded(root)
}

/// `doctor --deep` のため: 記録の全件から求めた、索引に入れる区切りの鍵の指紋 (区切りの ID → 指紋。生きている
/// 突き合わせの (c) と同じ関数、03 §10.1)。求められない (導出が今の入力で済んでいない・読めない指示か単位がある・
/// 読めない) ときは `None`。
pub(super) fn full_fingerprints(
    store: &Store,
    lang: PromptLanguage,
    key: &ForgetKey,
    choice: &Choice,
) -> Option<BTreeMap<Id, String>> {
    let base = Base {
        recorded: BTreeMap::new(),
        mark: None,
        saved: false,
        applied: 0,
        all: true,
        private: None,
        in_lex: HashSet::new(),
    };
    match plan(store, lang, key, choice, HashMap::new(), &base) {
        Planned::Ready(p) => Some(p.desired.into_iter().map(|(id, x)| (id, x.hash)).collect()),
        Planned::Closed | Planned::UnitsUnreadable | Planned::Failed => None,
    }
}

/// 指紋と組を書く (一時名に書いて書き切ってから入れ替える)。
fn save_recorded(
    root: &Path,
    segments: &BTreeMap<Id, String>,
    synced: Option<&(Mark, RecordedChoice)>,
) -> std::io::Result<()> {
    let path = state_path(root);
    let Some(dir) = path.parent() else {
        return Err(std::io::Error::other("no index directory"));
    };
    std::fs::create_dir_all(dir)?;
    let body = serde_json::to_vec(&StateFile {
        format: STATE_FORMAT.into(),
        version: STATE_VERSION,
        segment_keys: SEGMENT_KEYS_VERSION,
        segments: segments.clone(),
        synced: synced.map(|(m, _)| *m),
        choice: synced.map(|(_, c)| c.clone()),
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

/// 記録を読み直す回数の上限 (読んでから索引を書き換える経路の直列化を取るまでに変更が続いたとき)。
const SYNC_TRIES: usize = 3;

/// 前の回の結果 (無ければ指紋のファイル) と、語彙の索引の区切りの鍵の項目。
async fn base(inner: &Arc<Inner>) -> Base {
    let known = {
        let st = state(inner);
        st.hashes.clone().map(|m| (m, st.mark.clone(), st.saved))
    };
    let (recorded, mark, saved) = match known {
        Some(k) => k,
        None => {
            let root = inner.store.data_root().to_path_buf();
            let (recorded, mark) = tokio::task::spawn_blocking(move || load_recorded(&root))
                .await
                .unwrap_or_default();
            (recorded, mark, true)
        }
    };
    let (applied, all, private) = {
        let st = state(inner);
        (st.applied, st.all, st.private.clone())
    };
    let in_lex = inner
        .index
        .as_ref()
        .map(|ix| ix.snapshot().ids_where(crate::recall::is_segment_key))
        .unwrap_or_default();
    Base {
        recorded,
        mark,
        saved,
        applied,
        all,
        private,
        in_lex,
    }
}

/// 区切りの鍵を索引に合わせる (起動の後と sleep-time の手順)。記録を読んで鍵を求めるのは、チャンクと索引を変える
/// 処理の鍵の外で行い、鍵を取ってから、その間に変更が無かったことを確かめて、落とされない task で当てる (変更が
/// あれば読み直す)。合わせられたら `true`。
pub(crate) async fn sync(inner: &Arc<Inner>) -> bool {
    if inner.index.is_none() {
        return true;
    }
    for _ in 0..SYNC_TRIES {
        let version = state(inner).version;
        let base = Arc::new(base(inner).await);
        let planned = match inner.facts_key.key().cloned() {
            None => Planned::Closed,
            Some(key) => {
                let choice = Choice::of(inner);
                let old = std::mem::take(&mut state(inner).memo);
                let store = inner.store.clone();
                let lang = inner.language;
                let b2 = base.clone();
                tokio::task::spawn_blocking(move || plan(&store, lang, &key, &choice, old, &b2))
                    .await
                    .unwrap_or(Planned::Failed)
            }
        };
        if matches!(planned, Planned::Failed) {
            return false;
        }
        let planned = if matches!(planned, Planned::UnitsUnreadable) {
            // 単位を読めない: 導出の指紋を消して導き直させ (03 §8)、それまで鍵を外す。
            super::derive::touch(inner);
            if let Err(e) =
                crate::write_derived(inner, vec![WriteOp::SetDeriveFingerprint(None)]).await
            {
                tracing::warn!(error = %e, "the derive fingerprint could not be cleared");
            }
            Planned::Closed
        } else {
            planned
        };
        // 鍵は spawn の前に取る (終了の処理が鍵を取れたら、出した保存は終わっている)。
        let lock = inner.index_lock.clone().lock_owned().await;
        {
            let mut st = state(inner);
            if st.version != version || st.applied != base.applied {
                if let Planned::Ready(p) = planned {
                    st.memo = p.memo;
                }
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
    let (desired, fresh, scope, at) = match planned {
        Planned::Ready(p) => {
            let mut st = state(inner);
            st.memo = p.memo;
            st.private = p.private;
            st.reads.count(&p.scope);
            (p.desired, p.fresh, p.scope, Some((p.at, p.choice)))
        }
        Planned::Closed => {
            tracing::warn!("segment keys cannot be checked; they are withdrawn from the index");
            let mut st = state(inner);
            st.memo.clear();
            st.private = None;
            (HashMap::new(), Vec::new(), Scope::All, None)
        }
        Planned::Failed | Planned::UnitsUnreadable => return false,
    };
    state(inner).applied += 1;
    if !fresh.is_empty() {
        let store = inner.store.clone();
        let Ok(Some(stale)) =
            tokio::task::spawn_blocking(move || stale_embeddings(&store, &fresh)).await
        else {
            return false;
        };
        if !stale.is_empty() {
            let w = crate::writes(inner);
            let ops: Vec<_> = stale
                .iter()
                .flat_map(|id| w.delete_embedding(*id))
                .collect();
            if let Err(e) = crate::write_derived(inner, ops).await {
                tracing::warn!(error = %e, "stale segment key embeddings could not be removed");
                return false;
            }
            tracing::info!(
                removed = stale.len(),
                "stale segment key embeddings removed"
            );
        }
    }
    let Some(ix) = inner.index.clone() else {
        return true;
    };
    let root = inner.store.data_root().to_path_buf();
    let recorded = &base.recorded;
    // 読んだ範囲の外は、前の回の指紋と鍵をそのまま使う。
    let (mut want, mut loaded): (BTreeMap<Id, String>, HashMap<Id, Indexed>) = match &scope {
        Scope::All => (BTreeMap::new(), HashMap::new()),
        Scope::Nothing => (recorded.clone(), state(inner).indexed.clone()),
        Scope::Only(ids) => (
            recorded
                .iter()
                .filter(|(id, _)| !ids.contains(id))
                .map(|(id, h)| (*id, h.clone()))
                .collect(),
            state(inner)
                .indexed
                .iter()
                .filter(|(id, _)| !ids.contains(id))
                .map(|(id, x)| (*id, x.clone()))
                .collect(),
        ),
    };
    for (id, x) in &desired {
        want.insert(*id, x.hash.clone());
        loaded.insert(*id, x.clone());
    }
    let in_lex = ix.snapshot().ids_where(crate::recall::is_segment_key);
    let in_vec: HashSet<Id> = crate::embedding::current(inner)
        .map(|(_, v)| {
            v.snapshot()
                .ids_where(|r| r.session == crate::recall::SEGMENT_KEY_SESSION)
        })
        .unwrap_or_default();
    // 入れ替える区切り (指紋が違う・語彙の索引に無い) と、除く区切り (今は鍵が無い)。
    let changed: BTreeSet<Id> = want
        .iter()
        .filter(|(id, h)| recorded.get(*id) != Some(*h) || !in_lex.contains(*id))
        .map(|(id, _)| *id)
        .collect();
    if changed.iter().any(|id| !desired.contains_key(id)) {
        // 読まなかった区切りの項目が語彙の索引から消えていた (読んでから鍵を取るまでの間)。全件を読み直す。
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
    let mark = at.as_ref().map(|(m, _)| *m);
    if changed.is_empty() && removed.is_empty() {
        let same = base.saved && want == *recorded && base.mark == at;
        {
            let mut st = state(inner);
            st.indexed = loaded;
            st.hashes = Some(want.clone());
            st.mark.clone_from(&at);
        }
        let ok = same || persist(inner, &root, want, at).await;
        if ok {
            super::changed::synced(inner, Side::Segments, mark).await;
        }
        return ok;
    }
    super::changed::forget(inner, Side::Segments);
    // 入れ替える前に、入れ替える区切りを除いた指紋を書く (途中で止まったら、次の起動で入れ替え直す)。組は書かない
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
            tracing::warn!("the segment key fingerprints could not be written; keys wait");
            let mut st = state(inner);
            st.hashes = None;
            st.indexed.clear();
            st.mark = None;
            return false;
        }
    }
    let gone: HashSet<Id> = changed.iter().chain(&removed).copied().collect();
    let docs: Vec<_> = changed
        .iter()
        .flat_map(|id| {
            crate::recall::segment_docs(*id, desired[id].keys.iter().map(SegmentKey::text))
        })
        .collect();
    let (n_changed, n_removed) = (changed.len(), removed.len());
    // 埋め込みの手順が新しい鍵を読むように、索引を変える前に入れ替える (鍵の下なので、その間に保存は来ない)。
    {
        let mut st = state(inner);
        st.indexed = loaded;
        st.hashes = Some(want.clone());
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
        // 除けなかった ID は索引の整理の job で試し直す (04 §7.7 の 2)。入れ替える区切りは入れ直さず、次の回に記録の
        // 指紋から入れ替え直す。
        tracing::warn!("segment keys could not be removed from an index; a cleanup job retries");
        queue_cleanup(inner, &gone).await;
        let mut st = state(inner);
        st.hashes = None;
        st.indexed.clear();
        return false;
    }
    let added = if docs.is_empty() {
        true
    } else {
        matches!(
            tokio::task::spawn_blocking(move || ix.add(docs)).await,
            Ok(Ok(()))
        )
    };
    if !added {
        tracing::warn!("segment keys could not be written to the lexical index");
        let mut st = state(inner);
        st.hashes = None;
        st.indexed.clear();
        return false;
    }
    {
        let mut st = state(inner);
        st.changed_total += n_changed;
        st.removed_total += n_removed;
        st.mark.clone_from(&at);
    }
    tracing::info!(
        changed = n_changed,
        removed = n_removed,
        "segment keys synced"
    );
    let ok = persist(inner, &root, want, at).await;
    if ok {
        super::changed::synced(inner, Side::Segments, mark).await;
    }
    ok
}

/// 索引から除けなかった ID を、索引の整理の job に書く (同じ ID の集合の job が残っていれば足さない)。
pub(super) async fn queue_cleanup(inner: &Arc<Inner>, gone: &HashSet<Id>) {
    let queued = inner
        .store
        .read()
        .ok()
        .and_then(|r| evorag_memory::pending_cleanup_jobs(&r).ok())
        .unwrap_or_default()
        .iter()
        .any(|j| !j.backups && j.ids.iter().copied().collect::<HashSet<Id>>() == *gone);
    if !queued {
        let mut ids: Vec<Id> = gone.iter().copied().collect();
        ids.sort();
        match evorag_memory::index_job(&crate::writes(inner), ids) {
            Ok((_, op)) => {
                if let Err(e) = crate::write_derived(inner, vec![op]).await {
                    tracing::warn!(error = %e, "the index cleanup job could not be written");
                }
            }
            Err(e) => tracing::warn!(error = %e, "the index cleanup job could not be made"),
        }
    }
    crate::flag_cleanup(inner);
}

/// 今の指紋と組を書く。
async fn persist(
    inner: &Inner,
    root: &Path,
    want: BTreeMap<Id, String>,
    synced: Option<(Mark, RecordedChoice)>,
) -> bool {
    let r2 = root.to_path_buf();
    let saved =
        tokio::task::spawn_blocking(move || save_recorded(&r2, &want, synced.as_ref())).await;
    let ok = matches!(saved, Ok(Ok(())));
    if !ok {
        tracing::warn!("the segment key fingerprints could not be written");
        state(inner).mark = None;
    }
    state(inner).saved = ok;
    ok
}

/// 試験と `doctor` のための数: このプロセスの間に入れ替えた区切りと、除いた区切りの数。
pub(crate) fn counts(inner: &Inner) -> (usize, usize) {
    let st = state(inner);
    (st.changed_total, st.removed_total)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 導出の記録に書く選択は、JSON を通して同じ選択に戻る (03 §3.1.1 の `selection`、03 §10.1)。
    ///
    /// verifies: 03 §3.1.1 (`memory.derive_fingerprint` の `selection`)
    #[test]
    fn the_recorded_selection_round_trips() {
        for choice in [
            Choice {
                current: Owned::Ready("m1".into()),
                build_info: "b1".into(),
                previous: Some("m0".into()),
                maps: Arc::default(),
                dictionary: false,
            },
            Choice {
                current: Owned::Fallback {
                    intended: None,
                    called: "chat".into(),
                },
                build_info: String::new(),
                previous: None,
                maps: Arc::default(),
                dictionary: true,
            },
        ] {
            let json = serde_json::to_string(&choice.recorded()).expect("json");
            let back: RecordedChoice = serde_json::from_str(&json).expect("read back");
            let again = Choice::from_recorded(&back);
            assert_eq!(again.recorded(), choice.recorded(), "{json}");
            assert_eq!(again.intended_model(), choice.intended_model());
            assert_eq!(
                format!("{:?}", again.current()),
                format!("{:?}", choice.current())
            );
        }
    }

    #[test]
    fn the_fingerprint_follows_the_ledger_and_the_key_texts() {
        let key = ForgetKey::from_bytes([7; 32]);
        let rules = Rules::bundled();
        let keys = |raw: &[&str]| -> Vec<SegmentKey> {
            evorag_memory::segment_keys::check_strings(&rules, &key, raw.iter().copied())
                .keys()
                .cloned()
                .collect()
        };
        let a = Id::from_bytes([1; 16]);
        let b = Id::from_bytes([2; 16]);
        let base = fingerprint(a, &keys(&["京都の暮らし", "将棋"]));
        assert_eq!(base, fingerprint(a, &keys(&["京都の暮らし", "将棋"])));
        assert_ne!(
            base,
            fingerprint(b, &keys(&["京都の暮らし", "将棋"])),
            "another ledger"
        );
        assert_ne!(
            base,
            fingerprint(a, &keys(&["将棋", "京都の暮らし"])),
            "the order"
        );
        assert_ne!(base, fingerprint(a, &keys(&["京都の暮らし"])), "a key less");
        // 長さを前に置くので、区切り方の違う同じ文字の並びと取り違えない。
        assert_ne!(
            fingerprint(a, &keys(&["ab", "c"])),
            fingerprint(a, &keys(&["a", "bc"]))
        );
    }
}
