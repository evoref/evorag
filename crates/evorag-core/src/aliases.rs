//! 別名の鍵 (04 §5.9、05 §3.2、v0.6 の根) の足し方・外し方・当たり方と、全件の作り直し。
//!
//! 別名は正本 (ターンの本文・応答のターンの `obs`・想起への操作・信号・指示) だけの関数で、種類 `alias` に差分で
//! 書く。足すのは、きっかけの往復 (帯から添えて作り直した応答か、言い直して引けた応答) に `/bad`・`/retry`・
//! 「無関係」が付いていないときで、次の利用者の発話の確定 ([`after_utterance`]) か、長い待機の始め (sleep の手順
//! [`run_step`] の `include_pending`) に足す。
//!
//! - **外す**: その往復に `/bad`・`/retry`・「無関係」が付いたら ([`after_signal`])、その問いの別名を求め直して、
//!   足せなくなった別名を消す。別名で候補に足した往復に「無関係」が付いたら、その別名を消す ([`drop_harmful`])。
//! - **忘れる・削除**: 忘れるは同じ依頼で消す ([`forget_deletes`])。セッションの削除は `evorag-memory` の
//!   `delete_session` が副索引 `src`・`to` で消す。private は読み出しで除く ([`lookup`])。
//! - **作り直し**: `memory.alias_state` が今の規則の版と違う・無いときは、全件で求め直す ([`needed`])。
//! - `learning.alias_keys = false` のときは、足さず・外さず・使わず・作り直さない (忘れると削除の波及は当てる、07 §4.2)。
//!
//! 作りの細目 (M6.6) は 04 §5.9 に書く。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use evorag_memory::{
    ALIAS_TRIGGER_ATTACH, ALIAS_TRIGGER_REPHRASE, ALIAS_VERSION, AliasBody, AliasRules,
    FEEDBACK_ATTACH, FEEDBACK_IRRELEVANT, ForgetKey, KIND_ALIAS, KIND_RECALL_FEEDBACK, KIND_SIGNAL,
    KIND_TURN, KIND_UNIT, LOOKUP_ALIAS_TERM, RecallFeedbackBody, SignalBody, SignalKind, SrcRev,
    SubstringKeys, TurnBody, TurnRole, UnitBody, ValueKey,
};
use evorag_store::meta_values::{AliasState, DerivedMeta};
use evorag_store::{Envelope, Read, ReadTxn, WriteOp};
use evorag_types::Id;

use crate::{Inner, PromptLanguage};

/// 1 つの問いで候補に足す往復の数の上限 (05 §3.2)。
pub(crate) const MAX_CANDIDATES: usize = 20;
/// 当たったとみなす鍵の割合の下限 (04 §5.9。暫定、S-18)。
const MIN_RATIO: f64 = 0.6;
/// 当たったとみなす鍵の数の下限 (04 §5.9)。
const MIN_HITS: usize = 2;

/// 手順の状態 (このプロセスの間だけ)。
#[derive(Default)]
pub(crate) struct State {
    /// `memory.alias_state` が今の規則の版と合うか (読んでいなければ `None`)。
    current: Option<bool>,
    /// まだ確定していない (次の発話が来ていない) きっかけがあるかもしれない (長い待機の始めに足す)。
    pending: bool,
}

fn state(inner: &Inner) -> std::sync::MutexGuard<'_, State> {
    inner.aliases.lock().unwrap_or_else(|e| e.into_inner())
}

/// 今の規則の版 (`memory.alias_state`)。
fn rules() -> AliasRules {
    AliasRules {
        alias: ALIAS_VERSION,
        lex: evorag_retrieval::normalize::RULES_VERSION,
    }
}

fn enabled(inner: &Inner) -> bool {
    inner.switches.alias_keys
        && inner.store.is_v06_root()
        && inner.unit_index.is_some()
        && inner.facts_key.key().is_some()
}

/// 全件の作り直しが要るか (`memory.alias_state` が今の版と違う・無い。restore・repair の後を含む)。
pub(crate) fn needed(inner: &Inner) -> bool {
    if !enabled(inner) || !inner.startup_done.load(std::sync::atomic::Ordering::SeqCst) {
        return false;
    }
    let mut st = state(inner);
    let current = *st.current.get_or_insert_with(|| {
        inner
            .store
            .read()
            .ok()
            .and_then(|r| r.meta(evorag_store::meta::ALIAS_STATE).ok().flatten())
            .and_then(|v| AliasState::parse(&v))
            .is_some_and(|s| s == AliasState::new(ALIAS_VERSION, rules().lex))
    });
    !current
}

/// 確定していないきっかけを、長い待機の始めに足す手順が要るか。
pub(crate) fn pending(inner: &Inner) -> bool {
    enabled(inner)
        && inner.startup_done.load(std::sync::atomic::Ordering::SeqCst)
        && state(inner).pending
}

/// 確定していないきっかけができた (帯から添えた・言い直して引けた応答)。
pub(crate) fn note_pending(inner: &Inner) {
    state(inner).pending = true;
}

/// 読み出しと足すときのふるい (04 §5.9 の「足さないとき」)。
struct Screen {
    key: ForgetKey,
    set: evorag_memory::DirectiveSet,
    gate: crate::recall::UnitGate,
    /// 忘れるの対象のターン (伏せ字・`[非表示]`・忘れた単位の根拠)。
    targets: BTreeSet<Id>,
    /// private の単位の値の鍵と照合の鍵。
    private_keys: BTreeSet<ValueKey>,
}

impl Screen {
    fn load(r: &ReadTxn<'_>, lang: PromptLanguage, key: &ForgetKey) -> Option<Self> {
        let set = crate::ledgers::directive_set(r, lang)?;
        let gate = crate::recall::UnitGate::load(r, lang);
        if matches!(gate, crate::recall::UnitGate::Unreadable) {
            return None;
        }
        let mut private: Vec<UnitBody> = Vec::new();
        r.for_each(KIND_UNIT, |x| {
            if let Read::Ok(e) = x
                && let Ok(b) = e.body_as::<UnitBody>()
                && gate.private(e.id, &b)
            {
                private.push(b);
            }
            true
        })
        .ok()?;
        let private_keys = evorag_memory::segment_keys::private_unit_keys(key, &private);
        let targets = set
            .forgets()
            .iter()
            .flat_map(|f| f.targets().iter().copied())
            .collect();
        Some(Self {
            key: key.clone(),
            set,
            gate,
            targets,
            private_keys,
        })
    }

    /// きっかけの問い (ターン `turn`) の本文に、private か忘れるの値の鍵・照合の鍵に当たる語句か部分文字列があるか。
    /// 印を解いた忘れる (`unblock`) は、解く前の問いにだけ当てる (解いた後に言い直した値の問いからは別名を作る。
    /// 忘れると当て直しの [`forget_deletes`] と同じ判定、04 §7.2)。
    fn text_blocked(&self, turn: Id, text: &str) -> bool {
        let subs = SubstringKeys::of(&self.key, text);
        self.set
            .forgets()
            .iter()
            .any(|f| f.applies_at(turn) && subs.hits(f.vks()))
            || self.set.screens_key(&subs, &self.private_keys)
    }

    /// 目当ての往復 (ターンの並び) が忘れるの対象のターンを含むか、根拠に持つ単位がすべて private か (1 つ以上)。
    fn exchange_blocked(&self, r: &ReadTxn<'_>, turns: &[Id]) -> bool {
        if turns.iter().any(|t| self.targets.contains(t)) {
            return true;
        }
        let mut any = false;
        let mut all_private = true;
        for t in turns {
            let Ok(found) = r.lookup(
                KIND_UNIT,
                evorag_memory::LOOKUP_UNIT_SRC,
                &evorag_store::LookupRange::Eq(evorag_store::key::Part::Id(*t)),
                false,
                None,
            ) else {
                return true;
            };
            for x in found {
                if let Ok(Some(Read::Ok(e))) = r.get(KIND_UNIT, x.id)
                    && let Ok(b) = e.body_as::<UnitBody>()
                {
                    any = true;
                    all_private &= self.gate.private(e.id, &b);
                }
            }
        }
        any && all_private
    }
}

fn turn(r: &ReadTxn<'_>, id: Id) -> Option<(Envelope, TurnBody)> {
    match r.get(KIND_TURN, id) {
        Ok(Some(Read::Ok(e))) => {
            let b = e.body_as::<TurnBody>().ok()?;
            Some((e, b))
        }
        _ => None,
    }
}

/// 往復 (発話のターン `user`) のターン: 発話と、それに答える応答。
fn exchange_turns(r: &ReadTxn<'_>, user: Id) -> Option<Vec<(Envelope, TurnBody)>> {
    let (e, b) = turn(r, user)?;
    let turns = evorag_memory::session_turns(r, b.session).ok()?;
    let mut out = vec![(e, b)];
    out.extend(
        turns
            .into_iter()
            .filter(|t| t.body.reply_to == Some(user))
            .map(|t| (t.envelope, t.body)),
    );
    Some(out)
}

/// 応答 `answer` に `/bad`・`/retry`・「無関係」が付いているか。
fn rejected(r: &ReadTxn<'_>, answer: Id) -> bool {
    let signaled = r
        .links_to(answer, evorag_memory::REL_TARGET)
        .unwrap_or_default()
        .into_iter()
        .any(|(id, _)| match r.get(KIND_SIGNAL, id) {
            Ok(Some(Read::Ok(e))) => e
                .body_as::<SignalBody>()
                .is_ok_and(|b| matches!(b.kind, SignalKind::Bad | SignalKind::Retry)),
            _ => false,
        });
    signaled
        || evorag_memory::feedback_for_answer(r, answer)
            .unwrap_or_default()
            .iter()
            .any(|(_, b)| b.op == FEEDBACK_IRRELEVANT)
}

/// 害のあった別名 (別名の ID, 目当て): 別名で候補に足した往復に「無関係」が付いたもの (04 §5.9 の「外すとき」)。
fn harmful(r: &ReadTxn<'_>) -> BTreeSet<(Id, Id)> {
    let mut out = BTreeSet::new();
    let mut hits: HashMap<Id, Vec<Id>> = HashMap::new();
    let _ = r.for_each(KIND_RECALL_FEEDBACK, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<RecallFeedbackBody>()
            && b.op == FEEDBACK_IRRELEVANT
        {
            let ids = hits.entry(b.answer).or_insert_with(|| {
                turn(r, b.answer)
                    .and_then(|(_, t)| t.obs)
                    .map(|o| o.alias_hits)
                    .unwrap_or_default()
            });
            out.extend(ids.iter().map(|id| (*id, b.target)));
        }
        true
    });
    out
}

/// 求めた別名 1 つ。
struct Wanted {
    id: Id,
    body: AliasBody,
    /// きっかけの往復の後に、同じセッションで利用者の発話が確定しているか。
    confirmed: bool,
}

/// きっかけ (まだ語を取っていないもの)。
struct Trigger {
    trigger: &'static str,
    src: Id,
    to: Id,
    cause: Id,
}

/// きっかけ (と確定したか) と、原因の記録の ID。
type Triggers = (Vec<(Trigger, bool)>, BTreeSet<Id>);

/// 発話のターン `q` を問いとする往復から生まれるきっかけと、その原因の記録の ID (応答と想起への操作)。
fn triggers_of(r: &ReadTxn<'_>, q: Id) -> Option<Triggers> {
    let (_, qb) = turn(r, q)?;
    let turns = evorag_memory::session_turns(r, qb.session).ok()?;
    let answers: Vec<&evorag_memory::Turn> = turns
        .iter()
        .filter(|t| t.body.role == TurnRole::Assistant && t.body.reply_to == Some(q))
        .collect();
    let confirmed = |last: Id| {
        turns
            .iter()
            .any(|t| t.body.role == TurnRole::User && t.envelope.id > last)
    };
    let mut causes = BTreeSet::new();
    let mut out = Vec::new();
    for a in &answers {
        causes.insert(a.envelope.id);
        for (fe, fb) in evorag_memory::feedback_for_answer(r, a.envelope.id).unwrap_or_default() {
            if fb.op != FEEDBACK_ATTACH {
                continue;
            }
            causes.insert(fe.id);
            // 帯から添えて作り直した応答 (操作の後の応答)。無ければまだ足さない。
            let regen: Vec<Id> = answers
                .iter()
                .map(|x| x.envelope.id)
                .filter(|id| *id > fe.id)
                .collect();
            let Some(&last) = regen.iter().max() else {
                continue;
            };
            if regen.iter().any(|id| rejected(r, *id)) {
                continue;
            }
            out.push((
                Trigger {
                    trigger: ALIAS_TRIGGER_ATTACH,
                    src: q,
                    to: fb.target,
                    cause: fe.id,
                },
                confirmed(last),
            ));
        }
        let Some(prev) = a.body.obs.as_ref().and_then(|o| o.rephrase) else {
            continue;
        };
        if rejected(r, a.envelope.id) {
            continue;
        }
        let mut reps = BTreeSet::new();
        for id in &a.body.attached {
            if let Some((_, b)) = turn(r, *id) {
                reps.insert(match b.role {
                    TurnRole::User => *id,
                    _ => b.reply_to.unwrap_or(*id),
                });
            }
        }
        for to in reps {
            out.push((
                Trigger {
                    trigger: ALIAS_TRIGGER_REPHRASE,
                    src: prev,
                    to,
                    cause: a.envelope.id,
                },
                confirmed(a.envelope.id),
            ));
        }
    }
    Some((out, causes))
}

/// きっかけから別名の本体を作る。足さないとき (04 §5.9) は `None`。
fn build(
    r: &ReadTxn<'_>,
    screen: &Screen,
    harmful: &BTreeSet<(Id, Id)>,
    t: &Trigger,
) -> Option<(Id, AliasBody)> {
    let id = evorag_memory::alias_id(t.src, t.to);
    if harmful.contains(&(id, t.to)) {
        return None;
    }
    let (se, sb) = turn(r, t.src)?;
    if sb.role != TurnRole::User || screen.text_blocked(t.src, &sb.text) {
        return None;
    }
    let target = exchange_turns(r, t.to)?;
    if target[0].1.role != TurnRole::User {
        return None;
    }
    let ids: Vec<Id> = target.iter().map(|(e, _)| e.id).collect();
    if screen.targets.contains(&t.src) || screen.exchange_blocked(r, &ids) {
        return None;
    }
    let target_units: BTreeSet<String> = target
        .iter()
        .flat_map(|(_, b)| evorag_retrieval::alias::all_units(&b.text))
        .collect();
    let long: Vec<std::ops::Range<usize>> = sb
        .obs
        .as_ref()
        .map(|o| {
            o.long_inputs
                .iter()
                .map(|r| r.start as usize..r.end as usize)
                .collect()
        })
        .unwrap_or_default();
    let text = evorag_memory::b3::alias_source_text(&sb.text, &long);
    let terms = evorag_retrieval::alias::source_terms(&text, &target_units);
    if terms.len() < evorag_retrieval::alias::MIN_TERMS
        || !evorag_memory::b3::alias_terms_pass(&evorag_retrieval::alias::joined(&terms))
    {
        return None;
    }
    let keys: Vec<String> = terms
        .iter()
        .map(|t| evorag_memory::alias_term_key(&screen.key, t).to_hex())
        .collect();
    Some((
        id,
        AliasBody {
            trigger: t.trigger.to_owned(),
            src: SrcRev {
                turn: t.src,
                rev: evorag_memory::turn_rev(&se),
            },
            to: t.to,
            terms: keys,
            rules: rules(),
            cause: t.cause,
        },
    ))
}

/// 今の別名 1 つ: 読めた封筒と本体 (本体を読めなければ `None`)。封筒を読めない記録は `None`。
type Now = BTreeMap<Id, Option<(Envelope, Option<AliasBody>)>>;

/// 今の別名。
fn existing(r: &ReadTxn<'_>) -> Now {
    let mut out = BTreeMap::new();
    let _ = r.for_each(KIND_ALIAS, |x| {
        match x {
            Read::Ok(e) => {
                let b = e.body_as::<AliasBody>().ok();
                out.insert(e.id, Some((e, b)));
            }
            Read::Newer { id, .. } | Read::Corrupt { id, .. } => {
                out.insert(id, None);
            }
        }
        true
    });
    out
}

/// 別名 1 つを消す操作。本体を読めない別名は、副索引の項目を探して消す (03 §4.2 の規則 6)。読めなければ `None`。
fn delete_one(
    r: &ReadTxn<'_>,
    id: Id,
    now: Option<&(Envelope, Option<AliasBody>)>,
) -> Option<Vec<WriteOp>> {
    match now {
        Some((e, Some(_))) => Some(evorag_memory::alias_delete_ops(e)),
        _ => evorag_memory::alias_purge_ops(r, id).ok(),
    }
}

/// 求めた別名 `wanted` と今の別名 `now` (原因が `scope` のもの。`None` なら全部) の差の操作。足すのは、確定したか
/// `include_pending` か、すでにある別名だけ。
fn diff(
    inner: &Inner,
    r: &ReadTxn<'_>,
    wanted: Vec<Wanted>,
    now: &Now,
    scope: Option<&BTreeSet<Id>>,
    include_pending: bool,
) -> Option<Vec<WriteOp>> {
    let mut keep: BTreeMap<Id, AliasBody> = BTreeMap::new();
    for w in wanted {
        if keep.contains_key(&w.id) {
            continue;
        }
        if w.confirmed || include_pending || now.contains_key(&w.id) {
            keep.insert(w.id, w.body);
        }
    }
    let mut ops = Vec::new();
    for (id, x) in now {
        let cause = x.as_ref().and_then(|(_, b)| b.as_ref()).map(|b| b.cause);
        let in_scope = scope.is_none_or(|s| cause.is_none_or(|c| s.contains(&c)));
        if in_scope && !keep.contains_key(id) {
            ops.extend(delete_one(r, *id, x.as_ref())?);
        }
    }
    let at = inner.clock.now();
    for (id, body) in keep {
        let prev = now.get(&id).and_then(Option::as_ref);
        if prev.and_then(|(_, b)| b.as_ref()) == Some(&body) {
            continue;
        }
        // 前の本体を読めなければ、副索引の項目を探して消してから書く (前の `tk` を残さない)。
        if now.contains_key(&id) && prev.and_then(|(_, b)| b.as_ref()).is_none() {
            ops.extend(evorag_memory::alias_purge_ops(r, id).ok()?);
        }
        let previous = prev.filter(|(_, b)| b.is_some()).map(|(e, _)| e);
        if let Ok(o) = evorag_memory::alias_ops(id, at, &body, previous) {
            ops.extend(o);
        }
    }
    Some(ops)
}

/// 問い `q` の往復から求めた別名で、その原因の別名を合わせる操作。
fn reconcile_ops(inner: &Inner, r: &ReadTxn<'_>, q: Id) -> Option<Vec<WriteOp>> {
    let key = inner.facts_key.key()?.clone();
    let screen = Screen::load(r, inner.language, &key)?;
    let (triggers, causes) = triggers_of(r, q)?;
    let bad = harmful(r);
    let wanted = triggers
        .into_iter()
        .filter_map(|(t, confirmed)| {
            build(r, &screen, &bad, &t).map(|(id, body)| Wanted {
                id,
                body,
                confirmed,
            })
        })
        .collect();
    let now = existing(r);
    diff(inner, r, wanted, &now, Some(&causes), false)
}

/// 書き込みの経路のロックの下で、読んで (裏のスレッドで) 書く。読みと書きは落とされない task で行い、その終わりを
/// 待つ (呼び手の future が利用者の操作で落とされても、読んだ後の書き込みを宙に浮かせない。忘れる・セッションの
/// 削除は同じロックを待つので、古い読みからの書き込みと入れ違わない、04 §7.7 の 4)。書いたかを返す。
async fn write_locked(
    inner: &Arc<Inner>,
    plan: impl FnOnce(&Inner, &ReadTxn<'_>) -> Option<Vec<WriteOp>> + Send + 'static,
) -> bool {
    let worker = inner.clone();
    tokio::spawn(async move {
        // 忘れる・セッションの削除と同じ鍵の下で読んで書く (読んだ後に忘れたターンの別名を書き戻さない)。
        let _guard = worker.facts_lock.clone().lock_owned().await;
        let reader = worker.clone();
        let ops = tokio::task::spawn_blocking(move || {
            let r = reader.store.read().ok()?;
            plan(&reader, &r)
        })
        .await
        .ok()
        .flatten();
        match ops {
            Some(ops) if !ops.is_empty() => {
                // 観測の点 (試験のため): 別名の書き込みのコミットの前と後 (09 §4 の v0.6 の注入の点)。
                worker.points.mark("alias_before_write");
                match crate::write_derived(&worker, ops).await {
                    Ok(()) => {
                        worker.points.mark("alias_commit");
                        true
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "alias keys not written");
                        false
                    }
                }
            }
            _ => false,
        }
    })
    .await
    .unwrap_or(false)
}

/// 利用者の発話 `user` をセッション `session` に確定した: 直前の往復のきっかけを確かめて足す (04 §5.9 の「足す時機」)。
pub(crate) fn after_utterance(inner: &Arc<Inner>, session: Id, user: Id) {
    if !enabled(inner) {
        return;
    }
    let worker = inner.clone();
    drop(tokio::spawn(async move {
        let prev = worker
            .store
            .read()
            .ok()
            .and_then(|r| evorag_memory::session_turns(&r, session).ok())
            .and_then(|ts| {
                ts.iter()
                    .rev()
                    .find(|t| t.body.role == TurnRole::User && t.envelope.id < user)
                    .map(|t| t.envelope.id)
            });
        if let Some(q) = prev {
            write_locked(&worker, move |i, r| reconcile_ops(i, r, q)).await;
        }
    }));
}

/// 応答 `answer` に `/bad`・`/retry`・「無関係」が付いた: その問いの別名を求め直し、足せなくなったものを消す。
pub(crate) async fn after_signal(inner: &Arc<Inner>, answer: Id) {
    if !enabled(inner) {
        return;
    }
    let q = inner
        .store
        .read()
        .ok()
        .and_then(|r| turn(&r, answer))
        .and_then(|(_, b)| b.reply_to);
    if let Some(q) = q {
        write_locked(inner, move |i, r| reconcile_ops(i, r, q)).await;
    }
}

/// 応答 `answer` の候補の往復 `target` に「無関係」が付いた: その往復を候補に足した別名を消す (04 §5.9 の
/// 「外すとき」)。
pub(crate) async fn drop_harmful(inner: &Arc<Inner>, answer: Id, target: Id) {
    if !enabled(inner) {
        return;
    }
    write_locked(inner, move |_, r| {
        let hits = turn(r, answer)?.1.obs?.alias_hits;
        let mut ops = Vec::new();
        for id in hits {
            if let Ok(Some(Read::Ok(e))) = r.get(KIND_ALIAS, id)
                && e.body_as::<AliasBody>().is_ok_and(|b| b.to == target)
            {
                ops.extend(evorag_memory::alias_delete_ops(&e));
            }
        }
        Some(ops)
    })
    .await;
}

/// 全件で求め直す (04 §5.9 の「導出として作り直す」)。`include_pending` なら、確定していないきっかけも足す
/// (長い待機の始め)。書いたら `memory.alias_state` を今の版にする。
pub(crate) async fn run_step(inner: &Arc<Inner>, include_pending: bool) -> bool {
    if !enabled(inner) {
        return false;
    }
    let wrote = write_locked(inner, move |i, r| rebuild_ops(i, r, include_pending)).await;
    if wrote {
        let mut st = state(inner);
        st.current = Some(true);
        if include_pending {
            st.pending = false;
        }
    }
    false
}

fn rebuild_ops(inner: &Inner, r: &ReadTxn<'_>, include_pending: bool) -> Option<Vec<WriteOp>> {
    let key = inner.facts_key.key()?.clone();
    let screen = Screen::load(r, inner.language, &key)?;
    // きっかけを持つ問い: 帯から添えた操作の応答が答える発話と、言い直して引けた応答が答える発話。
    let mut questions = BTreeSet::new();
    r.for_each(KIND_RECALL_FEEDBACK, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<RecallFeedbackBody>()
            && b.op == FEEDBACK_ATTACH
            && let Some((_, t)) = turn(r, b.answer)
            && let Some(q) = t.reply_to
        {
            questions.insert(q);
        }
        true
    })
    .ok()?;
    r.for_each(KIND_TURN, |x| {
        if let Read::Ok(e) = x
            && let Ok(t) = e.body_as::<TurnBody>()
            && t.obs.as_ref().is_some_and(|o| o.rephrase.is_some())
            && let Some(q) = t.reply_to
        {
            questions.insert(q);
        }
        true
    })
    .ok()?;
    let bad = harmful(r);
    let mut wanted = Vec::new();
    for q in questions {
        let Some((triggers, _)) = triggers_of(r, q) else {
            continue;
        };
        for (t, confirmed) in triggers {
            if let Some((id, body)) = build(r, &screen, &bad, &t) {
                wanted.push(Wanted {
                    id,
                    body,
                    confirmed,
                });
            }
        }
    }
    let now = existing(r);
    let mut ops = diff(inner, r, wanted, &now, None, include_pending)?;
    ops.push(WriteOp::SetDerivedMeta(DerivedMeta::AliasState(Some(
        AliasState::new(ALIAS_VERSION, rules().lex),
    ))));
    Some(ops)
}

/// 忘れるで消す別名 (04 §5.9 の「忘れる・private・削除」): `src` のターンか `to` の往復のターンが `turns` (対象の
/// ターン) にある別名と、`src` のターンの本文に `vks` のどれかに当たる語句か部分文字列がある別名。切っていても
/// 当てる。
pub(crate) fn forget_deletes(
    r: &ReadTxn<'_>,
    key: &ForgetKey,
    turns: &BTreeSet<Id>,
    forgets: &[evorag_memory::PurgeForget<'_>],
) -> Vec<WriteOp> {
    // 対象の応答のターンは、その発話の往復として見る。
    let mut exchanges: BTreeSet<Id> = turns.clone();
    for t in turns {
        if let Some((_, b)) = turn(r, *t)
            && let Some(q) = b.reply_to
        {
            exchanges.insert(q);
        }
    }
    let mut texts: HashMap<Id, bool> = HashMap::new();
    let mut ops = Vec::new();
    for (id, x) in existing(r) {
        let gone = match x.as_ref().and_then(|(_, b)| b.as_ref()) {
            None => true,
            Some(b) => {
                turns.contains(&b.src.turn)
                    || exchanges.contains(&b.to)
                    || *texts.entry(b.src.turn).or_insert_with(|| {
                        // 印を解いた忘れる (`unblock`) は、解く前のきっかけの問いにだけ当てる (解いた後に言い直した
                        // 値で作った別名を、起動のたびに消さない。04 §7.2・§5.9)。
                        turn(r, b.src.turn).is_some_and(|(_, t)| {
                            let subs = SubstringKeys::of(key, &t.text);
                            forgets.iter().any(|f| {
                                f.unblocked.is_none_or(|u| b.src.turn < u) && subs.hits(f.vks)
                            })
                        })
                    })
            }
        };
        if gone {
            match delete_one(r, id, x.as_ref()) {
                Some(o) => ops.extend(o),
                // 副索引を読めなければ、封筒だけでも消す (別名を想起に使わせない)。
                None => ops.push(WriteOp::Delete {
                    kind: KIND_ALIAS.into(),
                    id,
                }),
            }
        }
    }
    ops
}

/// 別名 `id` のきっかけが今も足せるか (足すときと同じ判定。確定したかは問わない)。
fn still_valid(r: &ReadTxn<'_>, id: Id, b: &AliasBody, harmful: &BTreeSet<(Id, Id)>) -> bool {
    if harmful.contains(&(id, b.to)) {
        return false;
    }
    let answer = if b.trigger == ALIAS_TRIGGER_ATTACH {
        match r.get(KIND_RECALL_FEEDBACK, b.cause) {
            Ok(Some(Read::Ok(e))) => match e.body_as::<RecallFeedbackBody>() {
                Ok(f) => f.answer,
                Err(_) => return false,
            },
            _ => return false,
        }
    } else {
        b.cause
    };
    let Some(q) = turn(r, answer).and_then(|(_, t)| t.reply_to) else {
        return false;
    };
    triggers_of(r, q).is_some_and(|(ts, _)| {
        ts.iter()
            .any(|(t, _)| t.cause == b.cause && t.to == b.to && t.src == b.src.turn)
    })
}

/// 問いのときに当たった別名 (05 §3.2): 候補の往復 (発話のターンと順位) と、使った別名の ID。
pub(crate) struct Found {
    pub(crate) turns: Vec<(Id, u32)>,
    pub(crate) ids: Vec<Id>,
}

/// 問い `query` で別名を引く (04 §5.9 の「当たり方」)。今のセッション `session` の往復は指さない。private・忘れた
/// 記憶を指す別名は、読み直して除く。使えないときは `None`。
pub(crate) fn lookup(
    r: &ReadTxn<'_>,
    key: &ForgetKey,
    lang: PromptLanguage,
    query: &str,
    session: Id,
) -> Option<Found> {
    let terms = evorag_retrieval::alias::query_terms(query);
    let mut counts: BTreeMap<Id, usize> = BTreeMap::new();
    for t in &terms {
        let k = evorag_memory::alias_term_key(key, t).to_hex();
        let found = r
            .lookup(
                KIND_ALIAS,
                LOOKUP_ALIAS_TERM,
                &evorag_store::LookupRange::Eq(evorag_store::key::Part::Str(&k)),
                false,
                None,
            )
            .ok()?;
        for e in found {
            *counts.entry(e.id).or_default() += 1;
        }
    }
    let mut hits: Vec<(usize, Id, Id)> = Vec::new();
    for (id, n) in counts {
        if n < MIN_HITS {
            continue;
        }
        let Ok(Some(Read::Ok(e))) = r.get(KIND_ALIAS, id) else {
            continue;
        };
        let Ok(b) = e.body_as::<AliasBody>() else {
            continue;
        };
        let all = b.terms.iter().collect::<BTreeSet<_>>().len().max(1);
        #[allow(clippy::cast_precision_loss)]
        if (n as f64) / (all as f64) < MIN_RATIO {
            continue;
        }
        hits.push((n, b.to, id));
    }
    if hits.is_empty() {
        return Some(Found {
            turns: Vec::new(),
            ids: Vec::new(),
        });
    }
    let screen = Screen::load(r, lang, key)?;
    // 当たった鍵の数の多い順、同じなら新しい順。
    hits.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)));
    let mut turns: Vec<(Id, u32)> = Vec::new();
    let mut ids = Vec::new();
    let mut harm: Option<BTreeSet<(Id, Id)>> = None;
    for (_, to, id) in hits {
        if turns.len() >= MAX_CANDIDATES {
            break;
        }
        let Ok(Some(Read::Ok(e))) = r.get(KIND_ALIAS, id) else {
            continue;
        };
        let Ok(b) = e.body_as::<AliasBody>() else {
            continue;
        };
        // きっかけの問いが今もあり、改訂の番号が合うこと (04 §7.7 の 1)。
        let Some((se, sb)) = turn(r, b.src.turn) else {
            continue;
        };
        if evorag_memory::turn_rev(&se) != b.src.rev || screen.text_blocked(b.src.turn, &sb.text) {
            continue;
        }
        let Some(target) = exchange_turns(r, to) else {
            continue;
        };
        if target[0].1.session == session {
            continue;
        }
        let tids: Vec<Id> = target.iter().map(|(e, _)| e.id).collect();
        if screen.targets.contains(&b.src.turn) || screen.exchange_blocked(r, &tids) {
            continue;
        }
        // きっかけが今も足せるもの (`/bad`・`/retry`・「無関係」が後から付いていない) で、害のあった別名でないこと。
        // `learning.alias_keys` を切っている間に付いた印は別名を消さないので、読み出しで確かめる (04 §2 の
        // 「入れ直したときに合わせる」)。
        let bad = harm.get_or_insert_with(|| harmful(r));
        if !still_valid(r, id, &b, bad) {
            continue;
        }
        ids.push(id);
        if !turns.iter().any(|(t, _)| *t == to) {
            let rank = u32::try_from(turns.len() + 1).unwrap_or(u32::MAX);
            turns.push((to, rank));
        }
    }
    Some(Found { turns, ids })
}
