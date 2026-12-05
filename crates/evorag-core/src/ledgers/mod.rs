//! 区切りと、区切りごとの 1 回の呼び出し (B2) の sleep-time の手順 (04 §4 の手順 2・3、v0.5 の根)。
//!
//! 1. **区切り** (手順 2、LLM を使わない): チャットのセッションごとに、記録した区切りと台帳から戻せる区切り
//!    (04 §2 の「台帳から戻す細目」) を前提に区切りを決め ([`evorag_memory::plan_segments`])、変わった区切りを書く
//!    (閉じた区切りは `Immediate`、03 §3.4)。`memory.forget_key` が使えなくても動く。
//! 2. **台帳** (手順 3): 呼び直すかの判定 ([`evorag_memory::needs_call`]) に当たる区切りを、最初の往復の順に、
//!    `memory` の役割の呼ぶ先 ([`crate::MemoryCall`]) で呼び、台帳を `Immediate` で書く (04 §5.2.1)。区切りごとに、
//!    呼ぶ前に呼ぶ先のモデルを確かめる ([`crate::MemoryCall::verify`])。
//!
//! 進み具合は状態から求めるので job を書かない (04 §4)。利用者が操作したら、流れている要求を 1 秒以内に止め
//! (ストリームを落として接続を閉じる、06 §4)、型の上で完結した要素を `partial` の台帳に残す (04 §5.2.1 の
//! 「止められたとき」)。この手順は裏の処理の future を落とさずに自分で止める ([`crate::sleep`])。
//!
//! 忘れるの指示は、`[非表示]` の範囲を印に置き換えてから渡し、指示と合わないターンは渡さない。忘れるの指示の
//! `turns`・`redactions`・`hidden` に入る発話は訂正の候補にしない (04 §6・§7.5)。private の値は伏せずに渡す
//! (04 §5.2)。台帳は書く前に、単位を書く経路のロックの下で、出典のターンの改訂の番号を確かめ、効いているすべての
//! 忘れるの指示で掃除する (04 §4)。
//!
//! - `snapshot`: 記録を読んで区切りを決め、呼ぶ区切りの入力を作る。
//! - `flow`: 区切り 1 つの呼び出しの進め方 (I/O の無い状態機械)。
//! - `call`: 止め方・要求の受け取り・区切り 1 つの呼び出し。
//! - `save`: 台帳と区切りを書く。
//! - `derive`: 全件の導出 (B4) で単位と指紋を書く (04 §5.3、手順 4)。
//! - `keys`: 使う台帳の `keys` から区切りの鍵を作り、語彙とベクトルの索引に入れる (04 §5.5、手順 5)。

pub(crate) mod backup;
mod call;
pub(crate) mod changed;
pub(crate) mod derive;
mod flow;
pub(crate) mod forget;
pub(crate) mod keys;
pub(crate) mod report;
mod save;
mod snapshot;
pub(crate) mod title_keys;
pub(crate) mod titles;
pub(crate) mod unit_index;
pub(crate) mod unit_keys;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use evorag_llm::{ChatMessage, ChatRequest, Generation, Role};
use evorag_memory::b2::{self, Request};
use evorag_memory::{Current, Selection};
use evorag_types::Id;

use crate::sleep::Ran;
use crate::{Inner, MemoryCall, MemoryRoute};
use call::{Calling, Done, Yield};

/// 手順の状態 (このプロセスの間だけ)。
#[derive(Default)]
pub(crate) struct State {
    /// 会話・指示・呼ぶ先が変わるたびに増える。突き合わせ終えた版と違えば、もう一度突き合わせる。
    version: u64,
    clean: Option<u64>,
    /// 開いている末尾の区切りが閉じる、いちばん早い時刻 (ミリ秒)。
    due_at: Option<i64>,
    /// 番号を振った文はあるのに 1 文も送れなかった開いている末尾の区切り (04 §5.2.1 の「全部を送れなかった区切り」)
    /// と、そのときの区切りの往復の数。台帳を書かないので、往復が変わるまで (か、次の起動まで) 飛ばす。閉じた区切りは
    /// v0.6 から理由 `unsendable` の `failed` の台帳を書く (書けなかったときだけ、ここに覚える)。
    unsent: HashMap<Id, usize>,
    /// 締切切れと 5xx が続いた区切りと、その回数 (台帳の `attempts`)。
    server_errors: HashMap<Id, u32>,
    /// 続けて 4xx か、締切切れ・5xx で終わった区切りの数。
    consecutive: u32,
    /// 呼び出しを止めた呼ぶ先と理由。呼ぶ先 (model_key・`build_info`・要求の付け足し) が変われば試し直す。
    halted: Option<(HaltKey, HaltReason)>,
    /// このプロセスの間の数 (前景の実行のまとめ、07 §5)。
    counters: Counters,
    /// 手順 ([`run`]) を始めた回数と終えた回数の和 (状態の行に出す数の覚えを、手順が台帳を書いたら捨てるため)。
    runs: u64,
    /// 状態の行に出すために最後に数えた、残りの区切りの数 ([`pending_segments`])。
    counted: Option<Counted>,
    /// ターンを書いた ([`touch_turns`]) ほかに、会話・指示・呼ぶ先が変わった回数 ([`touch`])。変わっていなければ、
    /// 残りの区切りの数を、ターンを書いたセッションだけで数え直せる ([`recount_turns`])。
    others: u64,
    /// 最後に全区切りで数えた後に、ターンを書いたセッション。
    dirty: BTreeSet<Id>,
}

/// 状態の行に出すために数えた、残りの区切りの数と、数えた時の版・手順の回数・時刻 (07 §2.1)。
#[derive(Debug, Clone)]
struct Counted {
    version: u64,
    runs: u64,
    /// 数えた時の [`State::others`]。
    others: u64,
    at_ms: i64,
    count: u32,
    /// 呼ぶ区切りの ID (セッションだけで数え直すときに、そのセッションの判定を差し替える)。
    ids: BTreeSet<Id>,
}

/// 区切りの呼び出しの数 (このプロセスの間。前景の実行は、始めた時との差をまとめに出す、07 §5)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Counters {
    /// B2 の要求を 1 つ以上送った区切りの数。
    pub(crate) called: u64,
    /// 書いた台帳の数 (止めて途中まで書いた `partial` を含む)。
    pub(crate) written: u64,
    /// 書いた台帳の生成トークン数の合計。
    pub(crate) output_tokens: u64,
    /// 書いた `failed` の台帳の数 (理由の符号ごと。07 §5 の「呼ぶのをやめた区切り」)。
    pub(crate) failed: BTreeMap<&'static str, u64>,
}

/// 今の数。
pub(crate) fn counters(inner: &Inner) -> Counters {
    state(inner).counters.clone()
}

/// 続けての失敗か構成の誤りで、今の呼ぶ先への区切りの呼び出しを止めているか (`evorag sleep` は 1 で終える、07 §5)。
pub(crate) fn halted(inner: &Inner) -> bool {
    let MemoryRoute::Call(c) = crate::memory_role::resolve(inner).1 else {
        return false;
    };
    halted_for(state(inner).halted.as_ref(), &Target::of(&c).halt_key())
}

fn state(inner: &Inner) -> std::sync::MutexGuard<'_, State> {
    inner.ledgers.lock().unwrap_or_else(|e| e.into_inner())
}

/// 会話・指示・呼ぶ先が変わった (ターンを書いた、セッションを消した、忘れる、点検・役割の変化)。区切りの鍵は、
/// 使う台帳か指示か呼ぶ先が変わりうるところで別に突き合わせ直す ([`keys::touch`]。ターンを足しただけでは
/// 変わらない)。
pub(crate) fn touch(inner: &Inner) {
    let mut st = state(inner);
    st.version += 1;
    st.others += 1;
}

/// セッション `session` にターンを書いた (区切りが変わったかもしれない、04 §2)。[`touch`] と同じく手順を突き合わせ
/// 直させるが、残りの区切りの数は、ターンを確定したときにこのセッションだけで数え直せる ([`recount_turns`])。
pub(crate) fn touch_turns(inner: &Inner, session: Id) {
    let mut st = state(inner);
    st.version += 1;
    st.dirty.insert(session);
}

/// 区切りの呼び出しを止めた理由 (状態の行と `doctor` の材料、04 §5.2.1 の「失敗の扱い」)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HaltReason {
    /// 続けて 3 区切りが 4xx か、締切切れ・5xx で終わった。
    Failures,
    /// 続けての失敗の最後の区切りが、思考で生成の上限を使い切った (v0.6、06 §6.1。思考の予算を増やす・思考の量を
    /// 下げる・思考しないモデルを置く案内を出す)。
    ThinkingExhausted,
    /// 構成の誤り (接続先の形・ループバック以外・ルーターのモデルの名前が無い)。
    Misconfigured,
}

/// 試験と `doctor` のための数 ([`crate::Core::ledger_stats`])。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LedgerStats {
    /// 番号を振った文はあるのに、予算に入らず 1 文も送れなかった区切りの数 (このプロセスの間。台帳を書かない、
    /// 04 §5.2.1)。
    pub nothing_sent: usize,
    /// 区切りの呼び出しを止めている理由 (止めていなければ `None`)。
    pub halted: Option<HaltReason>,
    /// このプロセスの間に、区切りの鍵の項目を入れ替えた区切りの数 (指紋が違った・語彙の索引に無かった、04 §5.5)。
    pub segment_keys_changed: usize,
    /// このプロセスの間に、区切りの鍵の項目を除いた区切りの数 (鍵が無くなった・区切りが消えた)。
    pub segment_keys_removed: usize,
    /// このプロセスの間に、単位の鍵の項目を入れ替えた単位の数 (指紋が違った・語彙の索引に無かった、04 §5.5)。
    pub unit_keys_changed: usize,
    /// このプロセスの間に、単位の鍵の項目を除いた単位の数 (鍵が無くなった・単位が消えた・確かめられない)。
    pub unit_keys_removed: usize,
    /// このプロセスの間に、全件の導出をして単位を書いた回数 (04 §5.3)。
    pub derive_runs: usize,
    /// このプロセスの間に、導出の指紋 (起動時は軽い検査の成分) が記録と合って、導き直さなかった回数。
    pub derive_skipped: usize,
    /// 最後に導いたときの単位の数 (このプロセスで導いていなければ `None`)。
    pub derived_units: Option<usize>,
    /// このプロセスの間に `import.v04_ended` の表で足した `end` の数 (04 §7.4)。
    pub import_ends: usize,
    /// このプロセスの間の、区切りの鍵の突き合わせの読み方 (全件・変わった分だけ・何も読まない、04 §5.5)。
    pub segment_key_reads: changed::KeyReads,
    /// このプロセスの間の、単位の鍵の突き合わせの読み方。
    pub unit_key_reads: changed::KeyReads,
    /// このプロセスの間に、単位の索引の世代を書いた回数と、外した回数 (05 §2.5)。
    pub unit_index_built: usize,
    pub unit_index_withdrawn: usize,
}

pub(crate) fn stats(inner: &Inner) -> LedgerStats {
    let (segment_keys_changed, segment_keys_removed) = keys::counts(inner);
    let (unit_keys_changed, unit_keys_removed) = unit_keys::counts(inner);
    let d = derive::stats(inner);
    let st = state(inner);
    LedgerStats {
        nothing_sent: st.unsent.len(),
        halted: st.halted.as_ref().map(|(_, r)| *r),
        segment_keys_changed,
        segment_keys_removed,
        unit_keys_changed,
        unit_keys_removed,
        derive_runs: d.runs,
        derive_skipped: d.skipped,
        derived_units: d.units,
        import_ends: d.import_ends,
        segment_key_reads: keys::reads(inner),
        unit_key_reads: unit_keys::reads(inner),
        unit_index_built: unit_index::counts(inner).0,
        unit_index_withdrawn: unit_index::counts(inner).1,
    }
}

/// 今の記録と呼ぶ先で呼ぶ区切りの ID: 呼び直すかの判定 (04 §5.2.1 の `needs_call`) が真の区切り (最初の往復の順) と、
/// その後に呼び直しの job (`evorag rebuild --ledgers`) の区切り (古い順)。残りの区切りの数 (`evorag sleep` のまとめ) と
/// 試験が使う。手順 2 と同じ読み取りで決め、何も書かない。呼ぶ先が無い (呼び出しを止めている) ときは空。
pub(crate) fn segments_to_call(inner: &Inner) -> Vec<Id> {
    let MemoryRoute::Call(c) = crate::memory_role::resolve(inner).1 else {
        return Vec::new();
    };
    segments_for(inner, &Target::of(&c))
}

/// 状態の行に添える残りの区切りの数 (07 §2.1、v0.5)。数え方は [`segments_to_call`] と同じ (`evorag sleep` の残りの
/// 区切りの数)。区切りの呼び出しを出さない (呼ぶ先が無い・`memory.forget_key` が使えない・続けての失敗で止めた) ときと、
/// 呼ぶ区切りが無いときは `None`。
///
/// 全区切りを読むので、呼び出し側 ([`crate::sleep::show_pending`]) は区切りの呼び出しの手順が残っているときだけ呼ぶ。
/// さらに、前に数えた後に会話・指示・呼ぶ先が変わらず ([`touch`] の版が同じ)、手順 ([`run`]) も動かず、末尾の区切りが
/// 閉じる時刻もまたいでいなければ、前に数えた数を使う (ほかの手順を 1 つ終えるたびに読み直さない)。
pub(crate) fn pending_segments(inner: &Inner) -> Option<u32> {
    let MemoryRoute::Call(c) = crate::memory_role::resolve(inner).1 else {
        return None;
    };
    inner.facts_key.key()?;
    let target = Target::of(&c);
    let now = inner.clock.now().as_millis();
    let (version, runs) = {
        let st = state(inner);
        if halted_for(st.halted.as_ref(), &target.halt_key()) {
            return None;
        }
        let fresh = |m: &Counted| {
            m.version == st.version
                && m.runs == st.runs
                && st.due_at.is_none_or(|t| t <= m.at_ms || now < t)
        };
        if let Some(m) = st.counted.as_ref().filter(|m| fresh(m)) {
            return (m.count > 0).then_some(m.count);
        }
        (st.version, st.runs)
    };
    let (others, _) = {
        let mut st = state(inner);
        // 全区切りで数えるので、ターンを書いたセッションの覚えを捨てる (数えている間に書いたものは、また入る)。
        (st.others, std::mem::take(&mut st.dirty))
    };
    let ids: BTreeSet<Id> = segments_for(inner, &target).into_iter().collect();
    let count = u32::try_from(ids.len()).unwrap_or(u32::MAX);
    state(inner).counted = Some(Counted {
        version,
        runs,
        others,
        at_ms: now,
        count,
        ids,
    });
    (count > 0).then_some(count)
}

/// ターンを確定したとき (応答を書き終えた・中断や失敗で記録した) に、残りの区切りの数を、ターンを書いたセッション
/// だけで数え直す (07 §2.1 の「会話の途中の数え直し」、v0.6)。そのセッションの閉じていない区切りとまだ書いていない
/// 区切りだけを読んで、呼ぶかの判定 (04 §5.2.1 の `needs_call`) を当て直し、前の判定と差し替える (全区切りは読まない)。
///
/// 前に全区切りで数えていない・その後に手順が動いた・ターンを書いたほかに会話・指示・呼ぶ先が変わった・区切りの
/// 呼び出しを出さないときは、数え直さずに `false` を返す (全区切りの数え直しは、今までどおり手順を終えたときにする)。
/// 数え直したら `true` (状態の行に知らせるのは呼び出し側、[`crate::sleep::show_pending`])。
pub(crate) fn recount_turns(inner: &Inner) -> bool {
    let MemoryRoute::Call(c) = crate::memory_role::resolve(inner).1 else {
        return false;
    };
    if inner.facts_key.key().is_none() {
        return false;
    }
    let target = Target::of(&c);
    let (base, sessions, version, unsent) = {
        let mut st = state(inner);
        if halted_for(st.halted.as_ref(), &target.halt_key()) || st.dirty.is_empty() {
            return false;
        }
        let Some(base) = st
            .counted
            .clone()
            .filter(|m| m.runs == st.runs && m.others == st.others)
        else {
            return false;
        };
        let sessions = std::mem::take(&mut st.dirty);
        (base, sessions, st.version, st.unsent.clone())
    };
    let now = inner.clock.now().as_millis();
    let ids = inner.store.read().ok().and_then(|r| {
        let previous = save::previous_key(&r, inner);
        let judge = snapshot::Judge::of(&target, previous, &unsent);
        let mut ids = base.ids.clone();
        for sid in sessions {
            let s = snapshot::session_calls(&r, inner.language, now, &judge, sid)?;
            ids.retain(|id| !s.judged.contains(id));
            ids.extend(s.call);
        }
        Some(ids)
    });
    let mut st = state(inner);
    let Some(ids) = ids.filter(|_| st.runs == base.runs && st.others == base.others) else {
        // 数え直せなかった・数えている間に手順が動いたか変わった: 次は全区切りで数える。
        st.counted = None;
        return false;
    };
    let count = u32::try_from(ids.len()).unwrap_or(u32::MAX);
    st.counted = Some(Counted {
        version,
        runs: base.runs,
        others: base.others,
        at_ms: now,
        count,
        ids,
    });
    true
}

/// 呼ぶ先 `target` で呼ぶ区切りの ID ([`segments_to_call`] の本体)。
fn segments_for(inner: &Inner, target: &Target) -> Vec<Id> {
    let unsent = state(inner).unsent.clone();
    let previous = inner
        .store
        .read()
        .ok()
        .and_then(|r| save::previous_key(&r, inner));
    let judge = snapshot::Judge::of(target, previous, &unsent);
    inner
        .store
        .read()
        .ok()
        .and_then(|r| {
            snapshot::read(
                &r,
                inner.language,
                inner.clock.now().as_millis(),
                Some(&judge),
            )
        })
        .map(|s| s.work.iter().map(|w| w.id).collect())
        .unwrap_or_default()
}

/// `evorag rebuild --ledgers` のため: 今ある区切りの ID (閉じていない末尾と、まだ書いていない区切りを含む。最初の往復の
/// 順、04 §5.2.1 の「呼び直しの job」)。何も書かない。読めなければ `None`。
pub(crate) fn segment_ids(store: &evorag_store::Store, now_ms: i64) -> Option<Vec<Id>> {
    snapshot::segment_ids(store, now_ms)
}

/// 区切りの呼び出しの役割 (`llm.memory` を設定したときは memory、しないときは chat) と、その役割に記録したモデルの
/// model_key (記録が無ければ空)。
pub(crate) fn call_target_of(
    r: &evorag_store::ReadTxn<'_>,
    memory_configured: bool,
) -> (&'static str, String) {
    (
        save::call_role(memory_configured),
        save::role_model_of(r, memory_configured),
    )
}

/// 要るか (状態から求める。突き合わせていない変更があるか、末尾の区切りが閉じる時刻が来たか)。v0.5 の根で、
/// 起動時の突き合わせが済んだときだけ。`memory.forget_key` が使えなくても、区切りを決める (手順 2。LLM を使わない)
/// ために動き、呼び出し (手順 3) だけを止める (04 §5.2.1 の「止めるとき」)。
pub(crate) fn needed(inner: &Inner) -> bool {
    if !inner.startup_done.load(std::sync::atomic::Ordering::SeqCst) {
        return false;
    }
    let st = state(inner);
    st.clean != Some(st.version)
        || st
            .due_at
            .is_some_and(|t| inner.clock.now().as_millis() >= t)
}

/// B2 の要求 (06 §6: 型縛り・temperature 0・固定の seed・固定のスロット・要求の付け足し)。
///
/// `reasoning` は生成の上限に足す思考の予算 (思考だけのモデル、06 §6.1。ほかは 0)。1 以上なら、要求にも思考の予算
/// (`thinking_budget_tokens`) として付ける (`extra` に同じ項目があれば、そちらを採る)。
pub(crate) fn chat_request(
    request: &Request,
    extra: &evorag_llm::RequestExtra,
    slot: Option<u32>,
    reasoning: u32,
) -> ChatRequest {
    let mut extra = extra.clone();
    extra.insert("response_format".into(), request.response_format());
    crate::probe::add_thinking_budget(&mut extra, reasoning);
    ChatRequest {
        messages: vec![
            ChatMessage::new(Role::System, request.system),
            ChatMessage::new(Role::User, request.user.clone()),
        ],
        generation: Generation {
            temperature: 0.0,
            top_p: 1.0,
            max_tokens: Some(b2::MAX_TOKENS.saturating_add(reasoning)),
            seed: Some(1),
        },
        id_slot: slot,
        model: None,
        extra,
    }
}

/// 止めを解くかを比べる呼ぶ先 (model_key・`build_info`・要求の付け足しのハッシュ。思考だけのモデルは思考の予算を
/// 含む)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HaltKey {
    model_key: String,
    build_info: String,
    extra_hash: String,
}

/// 呼ぶ先の、選び方と書き込みに要る値。
#[derive(Debug, Clone)]
pub(crate) struct Target {
    model_key: String,
    build_info: String,
    fallback: bool,
    role_model_key: Option<String>,
    /// 要求の付け足しのハッシュ (台帳の `extra_hash`。思考だけのモデルは思考の予算を含む、06 §3.3)。
    extra_hash: String,
    /// 思考だけのモデルの思考の予算 (ほかは `None`)。
    reasoning_budget: Option<u32>,
    /// 呼ぶ先のスロットの文脈の長さ (区切りを読む前に確かめた `/props` の `n_ctx`。確かめられなければ `None`、v0.6)。
    /// `request_rejected` の台帳を呼び直すかの判定に使う (04 §5.2.1 の `needs_call`)。
    n_ctx: Option<u32>,
}

impl Target {
    fn of(c: &MemoryCall) -> Self {
        Self {
            model_key: c.model_key.clone(),
            build_info: c.build_info.clone(),
            fallback: c.is_fallback(),
            role_model_key: c.role_model_key.clone(),
            extra_hash: crate::probe::extra_hash_with(
                &c.extra,
                c.reasoning_budget
                    .unwrap_or(crate::probe::DEFAULT_REASONING_BUDGET),
            ),
            reasoning_budget: c.reasoning_budget,
            n_ctx: None,
        }
    }

    /// 今の選択 (選び方の「今」の段と、置き換えて消す台帳の見分けに使う)。
    fn current(&self) -> Current<'_> {
        if self.fallback {
            Current::Fallback {
                variant: b2::VARIANT,
                intended: self.role_model_key.as_deref(),
                called: &self.model_key,
            }
        } else {
            Current::Ready(Selection {
                variant: b2::VARIANT,
                model_key: &self.model_key,
            })
        }
    }

    fn halt_key(&self) -> HaltKey {
        HaltKey {
            model_key: self.model_key.clone(),
            build_info: self.build_info.clone(),
            extra_hash: self.extra_hash.clone(),
        }
    }
}

/// 止めた呼び出しを、今の呼ぶ先でも止めたままにするか (止めた呼ぶ先と違えば止めを解く)。
fn halted_for(halted: Option<&(HaltKey, HaltReason)>, now: &HaltKey) -> bool {
    halted.is_some_and(|(k, _)| k == now)
}

/// 呼ぶ先が変わったか、繋がらなかった。設定した memory のサーバなら、接続待ちに戻して記録と照合し直し、その間は
/// chat で代行する (すぐに続ける)。chat なら、応答の経路の照合 (06 §3) に任せて待つ。
fn target_lost(inner: &Arc<Inner>, call: &MemoryCall) -> Option<bool> {
    if !call.is_fallback() && inner.memory_configured() {
        crate::memory_role::mark_unreachable(inner);
        Some(true)
    } else {
        Some(false)
    }
}

/// 手順を動かす。利用者が操作したら、流れている要求を止め、止めたところまでを書いて `None` を返す。終えたら、
/// 進んだか (区切りか台帳を 1 つでも書いたか。すぐに続けるときも真)。応答のスロットが処理中で区切りを呼ばずに
/// 終えたときは [`Ran::SlotBusy`] (進んだかを問わない。04 §4 の「応答のスロットが使用中のとき」)。
pub(crate) async fn run(inner: &Arc<Inner>, generation: u64) -> Option<Ran> {
    // 始めた時と終えた時に数える (状態の行に出す残りの区切りの数を、手順が書いた後に数え直させる)。
    state(inner).runs += 1;
    let mut busy = false;
    let result = run_inner(inner, generation, &mut busy).await;
    state(inner).runs += 1;
    result.map(|progressed| {
        if busy {
            Ran::SlotBusy
        } else {
            Ran::Finished(progressed)
        }
    })
}

/// `busy` は、応答のスロットが処理中で区切りを呼ばずに終えたら真にする。
async fn run_inner(inner: &Arc<Inner>, generation: u64, busy: &mut bool) -> Option<bool> {
    let mut stop = Yield::new(inner);
    if inner.activity.generation() != generation {
        return None;
    }
    let version = state(inner).version;
    // `memory.forget_key` が使えなければ、区切りだけを決めて呼ばない (03 §3.1.1 のフェイルクローズ)。台帳に新しい
    // 版の記録がある根 (巻き戻し) では、台帳を新しく書けない (03 §4.2 の規則 6) ので、呼んでも捨てることになり、
    // 呼び出しを繰り返すため、区切りだけを決めて呼ばない (04 §5.2.1 の「新しい版の台帳があるとき」)。
    let blocked = inner.store.creation_blocked(evorag_memory::KIND_PROPOSAL);
    if blocked {
        tracing::debug!("ledgers of a newer version are present; segment calls wait");
    }
    let call = match crate::memory_role::resolve(inner).1 {
        MemoryRoute::Call(c) if inner.facts_key.key().is_some() && !blocked => {
            let key = Target::of(&c).halt_key();
            let mut st = state(inner);
            if halted_for(st.halted.as_ref(), &key) {
                None
            } else {
                if st.halted.take().is_some() {
                    st.consecutive = 0;
                }
                Some(c)
            }
        }
        _ => None,
    };
    let mut target = call.as_ref().map(Target::of);
    // 呼ぶ先のスロットの文脈の長さを、区切りを読む前に確かめる (`request_rejected` の台帳を呼び直すかの判定、04
    // §5.2.1 の `needs_call` の (v0.6))。確かめられなければ比べない (呼ぶ前の確かめが、呼ぶ先の変わりを扱う)。
    if let (Some(c), Some(t)) = (call.as_ref(), target.as_mut()) {
        t.n_ctx = stop.run(c.verify()).await?.ok().map(|info| info.n_ctx);
    }
    let unsent = state(inner).unsent.clone();
    let store = inner.store.clone();
    let lang = inner.language;
    let now = inner.clock.now().as_millis();
    let previous = inner
        .store
        .read()
        .ok()
        .and_then(|r| save::previous_key(&r, inner));
    let target_for_read = target.clone();
    // 読んでから区切りを書き終えるまで、単位を書く経路のロックを持つ (その間にセッションを消したら、消した
    // セッションの区切りを書き戻さないため。落とされても、終了の処理がこのロックを取れたら、読み終えてストアを
    // 手放している)。
    let lock = inner.facts_lock.clone().lock_owned().await;
    let (lock, snap) = tokio::task::spawn_blocking(move || {
        let judge = target_for_read
            .as_ref()
            .map(|t| snapshot::Judge::of(t, previous, &unsent));
        let snap = store
            .read()
            .ok()
            .and_then(|r| snapshot::read(&r, lang, now, judge.as_ref()));
        (lock, snap)
    })
    .await
    .ok()?;
    let Some(snap) = snap else {
        return Some(false);
    };
    let mut progressed = !snap.writes.is_empty();
    if progressed {
        keys::touch(inner);
    }
    let wrote = save::write_segments(inner, snap.writes).await;
    // 呼び直しの job にあるのに無くなった区切りは、呼ばずに外す (04 §5.2.1 の「呼び直しの job」)。
    if wrote && !snap.gone.is_empty() && save::drop_gone(inner, &snap.redo, &snap.gone).await {
        progressed = true;
    }
    drop(lock);
    if !wrote {
        return Some(false);
    }
    state(inner).due_at = snap.due_at;
    let (Some(call), Some(target)) = (call, target) else {
        state(inner).clean = Some(version);
        return Some(progressed);
    };
    let calling = Calling {
        inner,
        call: &call,
        target: &target,
        forgets_seen: snap.forgets_seen,
    };
    // 前景の実行の進み具合 (残りの区切りの数、07 §5)。
    crate::sleep::ledger_progress(inner, snap.work.len());
    for (i, work) in snap.work.iter().enumerate() {
        // 読んだ後に会話・指示・呼ぶ先が変わったら、読み直す (読んだ時の本文を使い回さない)。
        if state(inner).version != version {
            return Some(true);
        }
        // 区切りを呼ぶ前ごとに、呼ぶ先のモデルと `build_info` が選んだ時と同じかを確かめる (06 §2.1 の細目)。
        let info = match stop.run(call.verify()).await? {
            Ok(info) if info.build_info == target.build_info => info,
            Ok(info) => {
                tracing::warn!(
                    build_info = info.build_info,
                    "the segment call target runs another build"
                );
                return target_lost(inner, &call);
            }
            Err(e) => {
                tracing::warn!(error = %e, "the segment call target changed or is not reachable");
                return target_lost(inner, &call);
            }
        };
        let reasoning = target.reasoning_budget.unwrap_or(0);
        if !usize::try_from(info.n_ctx).is_ok_and(|n| b2::fits_with(n, reasoning)) {
            tracing::warn!(
                n_ctx = info.n_ctx,
                "the slot context is too small for segment calls; they wait"
            );
            return Some(false);
        }
        match calling.segment(work, &info, &mut stop).await {
            Done::Written => {
                progressed = true;
                // 台帳が増えた・替わったので導き直し、使う台帳が替わりうるので区切りの鍵を突き合わせ直す (04 §4 の
                // 手順 4、§5.5 の「作り直し」)。
                derive::touch(inner);
                keys::touch(inner);
            }
            Done::Skipped | Done::Unsent | Done::Rejected => {}
            Done::Stopped => return None,
            // 応答のスロットが処理中: 失敗ではないので 5 分待たせず、裏の処理が数秒後に確かめ直す (04 §4 の
            // 「応答のスロットが使用中のとき」)。
            Done::Busy => {
                *busy = true;
                return Some(progressed);
            }
            // 次の機会に送り直す (すぐには送り直さず、裏の処理の「繰り返しを防ぐ」で待たせる、04 §4)。止めた
            // ときは、次の回の突き合わせで、呼ぶ先が変わるまで呼ばない。
            Done::Retry | Done::Halted => return Some(false),
            Done::Unreachable => return target_lost(inner, &call),
        }
        crate::sleep::ledger_progress(inner, snap.work.len() - i - 1);
    }
    state(inner).clean = Some(version);
    Some(progressed)
}

/// 区切りの呼び出しの役割の、今の選択のモデル (縮退の間は意図した model_key。学習の段 2 の止まっている理由を
/// 決める、13 §7.2)。
pub(crate) fn memory_model(inner: &Inner) -> String {
    keys::Choice::of(inner).intended_model().to_owned()
}

/// 効いている指示の集合 (読めない指示があれば `None`。core の単位の照会と操作が使う)。
pub(crate) fn directive_set(
    r: &evorag_store::ReadTxn<'_>,
    lang: evorag_types::PromptLanguage,
) -> Option<evorag_memory::DirectiveSet> {
    snapshot::load_directives(r, lang)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(extra: &str) -> HaltKey {
        HaltKey {
            model_key: "m".into(),
            build_info: "b".into(),
            extra_hash: extra.into(),
        }
    }

    #[test]
    fn a_halt_holds_only_for_the_same_target_and_settings() {
        let halted = (key("e1"), HaltReason::Failures);
        assert!(halted_for(Some(&halted), &key("e1")));
        assert!(
            !halted_for(Some(&halted), &key("e2")),
            "the request settings changed"
        );
        let mut other = key("e1");
        other.build_info = "b2".into();
        assert!(!halted_for(Some(&halted), &other));
        assert!(!halted_for(None, &key("e1")));
    }

    fn b2_request() -> Request {
        let pairs = [b2::Pair {
            utterance: b2::Text {
                turn: evorag_types::Id::from_bytes([0; 16]),
                rev: 0,
                text: "私は大阪に住んでいます。",
                hidden: &[],
            },
            reply: None,
        }];
        let input = b2::Input {
            language: evorag_types::PromptLanguage::Ja,
            pairs: &pairs,
            candidates: &[],
            correction_version: evorag_memory::corrections::CORRECTION_V1,
        };
        let layout = b2::Layout::new(&input).expect("a layout");
        let counts: Vec<usize> = layout.pieces().map(crate::estimate).collect();
        let plan = layout.plan(&counts, usize::MAX).expect("a plan");
        layout
            .render(&plan)
            .requests
            .into_iter()
            .next()
            .expect("a request")
    }

    /// 思考の予算が 1 以上なら要求に `thinking_budget_tokens` を付け、0 なら付けない。設定の付け足しに同じ項目が
    /// あれば、そちらを送る (06 §6.1 の「思考の予算を要求に付ける」)。
    ///
    /// verifies: AC-FR-516-5
    #[test]
    fn the_thinking_budget_is_sent_only_when_it_is_positive_and_the_settings_win() {
        let key = crate::probe::THINKING_BUDGET_KEY;
        let request = b2_request();
        let none = evorag_llm::RequestExtra::new();

        let r = chat_request(&request, &none, None, 0);
        assert!(!r.extra.contains_key(key), "a zero budget is not sent");
        assert_eq!(r.generation.max_tokens, Some(b2::MAX_TOKENS));

        let r = chat_request(&request, &none, None, 2_048);
        assert_eq!(r.extra.get(key), Some(&serde_json::json!(2_048)));
        assert_eq!(r.generation.max_tokens, Some(b2::MAX_TOKENS + 2_048));
        assert!(r.extra.contains_key("response_format"));

        let mut config = evorag_llm::RequestExtra::new();
        config.insert(key.into(), serde_json::json!(64));
        let r = chat_request(&request, &config, None, 2_048);
        assert_eq!(
            r.extra.get(key),
            Some(&serde_json::json!(64)),
            "the settings win"
        );
        // 設定が書いた値は 0 でもそのまま送る (evorag が付けるのは 1 以上のときだけ)。
        config.insert(key.into(), serde_json::json!(0));
        let r = chat_request(&request, &config, None, 0);
        assert_eq!(r.extra.get(key), Some(&serde_json::json!(0)));
    }
}
