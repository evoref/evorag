//! 段 3 (辞書の写し・entity の別名、13 §7.3) と利用者の明示の「まとめる」(13 §6.4) の、記録の読み書きと手順。
//!
//! - **対応付け** ([`maps`]): 使っている段 3 の採用 (`learning.dictionary` を入れているときだけ) と、外していない
//!   まとめるの記録から、導出に渡す対応付け (`evorag_memory::LearnedMaps`) を作る。採用の記録を書くまで覚える。
//! - **候補** ([`reconcile`]、短い待機): 今の単位と利用者の発話から段 3 の候補を全件で導き、`learned` と突き合わせて
//!   差分だけを書く。採る前後で指示の当たる単位が縮む候補は、承認待ちに出さない (13 §6.5)。
//! - **承認・却下** ([`approve`]・[`reject`]): 評価 (`evaluate`、利用者) と採用 (`adopt`) か却下 (`reject`) を 1 つの
//!   依頼で書く (04 §5.10)。
//! - **見張り** ([`check_watch`]): 採用の後の応答の、忘れる・`/memory revert` の率と `/bad`・`/retry` の率 (13 §5.5)。
//!
//! 作りの細目 (M6.8) は 13 §6.3〜§6.6・§7.3・§12 に書いた。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use evorag_learn::dictionary::{self, UnitFact};
use evorag_learn::ledger::{Ledger, candidate_key};
use evorag_learn::watch::{self, UpstreamSample};
use evorag_learn::{LEARN_RULES, STAGE_DICTIONARY, STAGE_ENTITY_ALIAS, Stage, WATCH_FIRES};
use evorag_memory::{
    ACTION_ADOPT, ACTION_EVALUATE, ACTION_MERGE, ACTION_REJECT, ACTION_UNMERGE, AdoptionBody,
    AspectMap, CandidateKey, DirectiveBody, DirectiveOp, EvalSummary, ForgetKey, KIND_DIRECTIVE,
    KIND_LEARNED, KIND_SEGMENT, KIND_SESSION, KIND_TURN, KIND_UNIT, LEARNED_CANDIDATE,
    LEARNED_REJECTED, LearnedBody, LearnedMaps, LearnedPayload, LearnedSupport, NameMap,
    SegmentBody, SessionBody, SrcRev, TurnBody, TurnRole, UnitBody, aspect_key, name_key,
};
use evorag_store::{Read, ReadTxn, WriteOp};
use evorag_types::api::{
    Event, LearnedCandidate, LearnedChange, LearnedEvidence, LearnedMerge, LearnedStage,
    LearnedWatch, LearningStop, UnitAspect, UnitRef, UnitSubject,
};
use evorag_types::{Id, Message, MessageKey, Timestamp};

use super::{Snapshot, Write, forget_targets, load_ledger, reject_msg, state, switch_key};
use crate::{Inner, emit};

/// 段 3 の候補と採用の効く範囲 (04 §5.10。データ根ごと)。
pub(crate) const SCOPE_ROOT: &str = "root";
/// 変わるものの名前 (自由記述の属性 → 辞書の属性)。
pub(crate) const CHANGE_ASPECT: &str = "aspect";
/// 変わるものの名前 (別名 → まとめた後の呼び名)。
pub(crate) const CHANGE_ENTITY: &str = "entity";
/// 本人の entity (04 §5.1)。
const SELF: &str = "self";

/// 段 3 の段か。
pub(super) fn is_stage3(stage: &str) -> bool {
    stage == STAGE_DICTIONARY || stage == STAGE_ENTITY_ALIAS
}

/// 段 3 の採用を使うか (`learning.enabled` と `learning.dictionary`、v0.6 の根)。
pub(crate) fn dictionary_on(inner: &Inner) -> bool {
    inner.store.is_v06_root() && inner.learning_switches.stage_on(&Stage::Dictionary)
}

// ---------------------------------------------------------------------------------------------------------------
// 対応付け (13 §6.6・§9、04 §5.10)
// ---------------------------------------------------------------------------------------------------------------

fn add_map(m: &mut LearnedMaps, stage: &str, p: &LearnedPayload) {
    match stage {
        STAGE_DICTIONARY => {
            if let (Some(mac), Some(attribute)) = (&p.aspect_mac, &p.aspect) {
                m.aspects.push(AspectMap {
                    mac: mac.clone(),
                    attribute: attribute.clone(),
                    src_vks: p.src_vks.clone(),
                });
            }
        }
        STAGE_ENTITY_ALIAS => {
            if let ([a, b], Some(canonical)) = (p.names.as_slice(), &p.canonical) {
                m.names.push(NameMap {
                    names: [a.clone(), b.clone()],
                    canonical: canonical.clone(),
                    src_vks: p.src_vks.clone(),
                });
            }
        }
        _ => {}
    }
}

/// 採用の記録から作る対応付け: 使っている段 3 の採用 (`dictionary` が真のときだけ) と、外していないまとめる。
pub(super) fn maps_of(ledger: &Ledger, dictionary: bool) -> LearnedMaps {
    let mut m = LearnedMaps::default();
    if dictionary {
        for stage in [STAGE_DICTIONARY, STAGE_ENTITY_ALIAS] {
            for a in ledger.active_of(stage) {
                if let Some(p) = a.payload {
                    add_map(&mut m, stage, p);
                }
            }
        }
    }
    for (_, b) in ledger.merge_records() {
        if let Some(p) = &b.payload {
            add_map(&mut m, &b.stage, p);
        }
    }
    m.sorted()
}

/// 読み取り `r` の採用の記録から対応付けを作る (読めない記録があれば空。`doctor --deep` も使う)。
pub(crate) fn maps_read(r: &ReadTxn<'_>, dictionary: bool) -> LearnedMaps {
    load_ledger(r)
        .map(|l| maps_of(&l, dictionary))
        .unwrap_or_default()
}

/// 導出に渡す対応付け (採用の記録を書くまで覚える)。
pub(crate) fn maps(inner: &Inner) -> Arc<LearnedMaps> {
    let generation = {
        let st = state(inner);
        if let Some(m) = &st.maps {
            return m.clone();
        }
        st.maps_generation
    };
    let Ok(r) = inner.store.read() else {
        return Arc::default();
    };
    let Some(ledger) = load_ledger(&r) else {
        return Arc::default();
    };
    let m = Arc::new(maps_of(&ledger, dictionary_on(inner)));
    let mut st = state(inner);
    if st.maps_generation == generation {
        st.maps = Some(m.clone());
    }
    m
}

/// 覚えた対応付けを捨てる (採用の記録を書いた・スイッチを読み直した)。
pub(super) fn forget_maps(inner: &Inner) {
    let mut st = state(inner);
    st.maps = None;
    st.maps_generation = st.maps_generation.wrapping_add(1);
}

// ---------------------------------------------------------------------------------------------------------------
// 単位から引く語 (13 §6.2 の「表示の語」)
// ---------------------------------------------------------------------------------------------------------------

/// 鍵 → 今の単位の語 (private でない単位から)。
#[derive(Debug, Default)]
pub(super) struct Words {
    aspects: BTreeMap<String, String>,
    names: BTreeMap<String, String>,
}

/// 単位をすべて読む。
fn read_units(r: &ReadTxn<'_>) -> Option<Vec<UnitBody>> {
    let mut out = Vec::new();
    r.for_each(KIND_UNIT, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<UnitBody>()
        {
            out.push(b);
        }
        true
    })
    .ok()?;
    Some(out)
}

pub(super) fn words(inner: &Inner, r: &ReadTxn<'_>) -> Words {
    let mut w = Words::default();
    let (Some(key), Some(units)) = (inner.facts_key.key(), read_units(r)) else {
        return w;
    };
    for u in units.iter().filter(|u| !u.private) {
        if u.free {
            w.aspects
                .entry(aspect_key(key, &u.aspect).to_hex())
                .or_insert_with(|| u.aspect.clone());
        }
        if u.entity != SELF {
            w.names
                .entry(name_key(key, &u.entity).to_hex())
                .or_insert_with(|| u.entity.clone());
        }
    }
    w
}

/// 段 3 の変わるもの (語は今の単位から引く。当たらなければ `None`)。
pub(super) fn changes(stage: &str, p: &LearnedPayload, w: &Words) -> Vec<LearnedChange> {
    match stage {
        STAGE_DICTIONARY => vec![LearnedChange {
            name: CHANGE_ASPECT.into(),
            before: p
                .aspect_mac
                .as_ref()
                .and_then(|m| w.aspects.get(m).cloned()),
            after: p.aspect.clone(),
        }],
        STAGE_ENTITY_ALIAS => {
            let canonical = p
                .canonical
                .clone()
                .or_else(|| p.names.get(1).cloned())
                .unwrap_or_default();
            let other = p.names.iter().find(|n| **n != canonical).cloned();
            vec![LearnedChange {
                name: CHANGE_ENTITY.into(),
                before: other.and_then(|k| w.names.get(&k).cloned()),
                after: w.names.get(&canonical).cloned(),
            }]
        }
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// 候補 (13 §7.3、04 §5.10)
// ---------------------------------------------------------------------------------------------------------------

/// 段 3 の `learned` をすべて読む (ID と本体と作った時刻)。
pub(super) fn load_learned(r: &ReadTxn<'_>) -> Vec<(Id, LearnedBody, Timestamp)> {
    let mut out = Vec::new();
    let _ = r.for_each(KIND_LEARNED, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<LearnedBody>()
            && is_stage3(&b.stage)
        {
            out.push((e.id, b, e.created_at));
        }
        true
    });
    out
}

/// 候補を作らない鍵 (済んだ評価・使っている採用・外していないまとめる)。
fn taken_keys(ledger: &Ledger, stage: &str) -> BTreeSet<String> {
    let mut keys = ledger.settled_keys(stage);
    keys.extend(
        ledger
            .active_of(stage)
            .into_iter()
            .map(|a| candidate_key(stage, a.payload)),
    );
    keys.extend(
        ledger
            .merge_records()
            .into_iter()
            .filter(|(_, b)| b.stage == stage)
            .map(|(_, b)| candidate_key(stage, b.payload.as_ref())),
    );
    keys
}

fn candidate_id(stage: &str, p: &LearnedPayload) -> Id {
    match stage {
        STAGE_DICTIONARY => evorag_memory::learned_id(
            stage,
            SCOPE_ROOT,
            &CandidateKey::Aspect(p.aspect_mac.as_deref().unwrap_or_default()),
        ),
        _ => {
            let a = p.names.first().map_or("", String::as_str);
            let b = p.names.get(1).map_or("", String::as_str);
            evorag_memory::learned_id(stage, SCOPE_ROOT, &CandidateKey::Names(a, b))
        }
    }
}

/// 候補の本体。
fn body(stage: &str, payload: LearnedPayload, support: LearnedSupport, st: &str) -> LearnedBody {
    LearnedBody {
        stage: stage.to_owned(),
        scope: SCOPE_ROOT.to_owned(),
        payload,
        support,
        eval: None,
        state: st.to_owned(),
        rules: LEARN_RULES,
    }
}

/// 辞書の写しの候補 (13 §7.3)。
fn dictionary_candidates(
    key: &ForgetKey,
    r: &ReadTxn<'_>,
    units: &[UnitBody],
    targets: &BTreeSet<Id>,
    taken: &BTreeSet<String>,
) -> Option<Vec<LearnedBody>> {
    // 往復 (利用者の発話のターン) → 区切り。
    let mut segment_of: BTreeMap<Id, Id> = BTreeMap::new();
    r.for_each(KIND_SEGMENT, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<SegmentBody>()
            && let Some(id) = b.id()
        {
            for p in &b.pairs {
                segment_of.insert(*p, id);
            }
        }
        true
    })
    .ok()?;
    let mut free_names: BTreeMap<String, String> = BTreeMap::new();
    let facts: Vec<UnitFact> = units
        .iter()
        .map(|u| {
            let aspect = if u.free {
                let mac = aspect_key(key, &u.aspect).to_hex();
                free_names
                    .entry(mac.clone())
                    .or_insert_with(|| u.aspect.clone());
                mac
            } else {
                u.aspect.clone()
            };
            UnitFact {
                entity: u.entity.clone(),
                aspect,
                free: u.free,
                vk: u.vk.clone(),
                private: u.private,
                segments: u
                    .anchors
                    .iter()
                    .filter(|a| !targets.contains(&a.turn))
                    .filter_map(|a| segment_of.get(&a.turn).copied())
                    .collect(),
            }
        })
        .collect();
    let found = dictionary::candidates(&facts, taken, |mac| {
        free_names
            .get(mac)
            .is_some_and(|n| evorag_memory::b3::learned_aspect_passes(n))
    });
    Some(
        found
            .into_iter()
            .map(|c| {
                body(
                    STAGE_DICTIONARY,
                    LearnedPayload {
                        aspect_mac: Some(c.mac),
                        aspect: Some(c.attribute),
                        src_vks: c.src_vks,
                        ..LearnedPayload::default()
                    },
                    LearnedSupport {
                        src: Vec::new(),
                        units: c.units,
                        count: u32::try_from(c.segments).unwrap_or(u32::MAX),
                    },
                    LEARNED_CANDIDATE,
                )
            })
            .collect(),
    )
}

/// entity の別名の候補 (04 §5.10 の「entity の別名の候補」)。
fn alias_candidates(
    key: &ForgetKey,
    r: &ReadTxn<'_>,
    units: &[UnitBody],
    targets: &BTreeSet<Id>,
    taken: &BTreeSet<String>,
) -> Option<Vec<LearnedBody>> {
    // 呼び名の鍵 → private でない単位の値の鍵 (どちらの呼び名も今の単位の entity であるときだけ候補にする)。
    let mut by_name: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for u in units.iter().filter(|u| !u.private && u.entity != SELF) {
        by_name
            .entry(name_key(key, &u.entity).to_hex())
            .or_default()
            .insert(u.vk.clone());
    }
    let mut modes: BTreeMap<Id, String> = BTreeMap::new();
    r.for_each(KIND_SESSION, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<SessionBody>()
        {
            modes.insert(e.id, b.mode);
        }
        true
    })
    .ok()?;
    let mut found: BTreeMap<String, (LearnedPayload, LearnedSupport)> = BTreeMap::new();
    r.for_each(KIND_TURN, |x| {
        if let Read::Ok(e) = x
            && !targets.contains(&e.id)
            && let Ok(t) = e.body_as::<TurnBody>()
            && t.role == TurnRole::User
            && let Some(mode) = modes.get(&t.session)
            && let Some(h) = evorag_memory::corrections::find_entity_alias(mode, &t.text)
            && let Some(a) = t
                .text
                .get(h.alias.clone())
                .and_then(evorag_memory::b3::learned_name)
            && let Some(b) = t
                .text
                .get(h.target.clone())
                .and_then(evorag_memory::b3::learned_name)
            && a != b
        {
            let (ka, kb) = (name_key(key, &a).to_hex(), name_key(key, &b).to_hex());
            let (Some(va), Some(vb)) = (by_name.get(&ka), by_name.get(&kb)) else {
                return true;
            };
            let p = LearnedPayload {
                names: vec![ka.clone(), kb.clone()],
                canonical: Some(kb.clone()),
                src_vks: va.union(vb).cloned().collect(),
                ..LearnedPayload::default()
            };
            let ck = candidate_key(STAGE_ENTITY_ALIAS, Some(&p));
            if taken.contains(&ck) {
                return true;
            }
            let entry = found
                .entry(ck)
                .or_insert_with(|| (p, LearnedSupport::default()));
            entry.1.src.push(SrcRev {
                turn: e.id,
                rev: evorag_memory::turn_rev(&e),
            });
            entry.1.count = entry.1.count.saturating_add(1);
        }
        true
    })
    .ok()?;
    Some(
        found
            .into_values()
            .map(|(p, s)| body(STAGE_ENTITY_ALIAS, p, s, LEARNED_CANDIDATE))
            .collect(),
    )
}

/// 候補 1 つの対応付け。
fn map_of(stage: &str, p: &LearnedPayload) -> LearnedMaps {
    let mut m = LearnedMaps::default();
    add_map(&mut m, stage, p);
    m
}

/// 縮むかの確かめの、前と同じ結果を使えるかの印 (今の対応付けと、記録した導出の指紋)。
fn shrink_context(inner: &Inner, r: &ReadTxn<'_>) -> String {
    format!(
        "{:?}|{:?}",
        maps(inner).digest(),
        crate::ledgers::derive::recorded_fingerprint(r)
    )
}

/// 段 3 の候補を導き直すかの印 ([`shrink_context`] と同じ。読めなければ `None`)。
pub(super) fn stamp(inner: &Inner) -> Option<String> {
    let r = inner.store.read().ok()?;
    Some(shrink_context(inner, &r))
}

/// 採ると指示の当たる単位が縮むか (13 §6.5。確かめられなければ縮むとみなす)。
fn shrinks(inner: &Inner, stage: &str, p: &LearnedPayload) -> bool {
    crate::ledgers::derive::shrinking(inner, &map_of(stage, p)).is_none_or(|v| !v.is_empty())
}

/// 頻度と型から導いた段 3 の候補 (ID → 本体。縮むかの確かめの前) と、採用の記録。読めなければ `None`。
fn found_candidates(inner: &Inner, r: &ReadTxn<'_>) -> Option<(BTreeMap<Id, LearnedBody>, Ledger)> {
    let key = inner.facts_key.key()?.clone();
    let ledger = load_ledger(r)?;
    let targets = forget_targets(inner, r)?;
    let units = read_units(r)?;
    let mut found = dictionary_candidates(
        &key,
        r,
        &units,
        &targets,
        &taken_keys(&ledger, STAGE_DICTIONARY),
    )?;
    found.extend(alias_candidates(
        &key,
        r,
        &units,
        &targets,
        &taken_keys(&ledger, STAGE_ENTITY_ALIAS),
    )?);
    let found = found
        .into_iter()
        .map(|b| (candidate_id(&b.stage, &b.payload), b))
        .collect();
    Some((found, ledger))
}

/// 覚えた、印 `context` のときの候補 `id` の縮むかの確かめの結果。
fn cached_shrink(inner: &Inner, id: &Id, context: &str) -> Option<bool> {
    state(inner)
        .shrunk
        .get(id)
        .filter(|(c, _)| c == context)
        .map(|(_, v)| *v)
}

/// 縮むかの確かめを、鍵 (`facts_lock`) の外で求めて覚える (13 §6.5 の作りの細目 (M6.8)。段 3 の見張りの関門の比べ
/// ([`gate_verdict`]) と同じ形)。覚えた結果の無い候補を ID の順に 1 回に [`dictionary::SHRINK_CHECKS_PER_RUN`] 件まで
/// 確かめる。確かめの前と後で入力の印 ([`shrink_context`]) が変わっていれば覚えない (次の回に確かめ直す)。
fn precheck_shrinks(inner: &Inner) {
    let Some((context, found)) = inner.store.read().ok().and_then(|r| {
        let (found, _) = found_candidates(inner, &r)?;
        Some((shrink_context(inner, &r), found))
    }) else {
        return;
    };
    let unchecked: Vec<Id> = found
        .keys()
        .filter(|id| cached_shrink(inner, id, &context).is_none())
        .copied()
        .collect();
    let (now, _) = dictionary::split_checks(&unchecked);
    let results: Vec<(Id, bool)> = now
        .iter()
        .filter_map(|id| {
            found
                .get(id)
                .map(|b| (*id, shrinks(inner, &b.stage, &b.payload)))
        })
        .collect();
    if results.is_empty() || stamp(inner).as_deref() != Some(context.as_str()) {
        return;
    }
    let mut st = state(inner);
    for (id, v) in results {
        st.shrunk.insert(id, (context.clone(), v));
    }
}

/// あるべき段 3 の `learned` (ID → 本体) と、縮むかの確かめを次の回に送った候補の ID。読めなければ `None`。
///
/// 鍵の下で呼ぶ。縮むかの確かめ (13 §6.5) はここでは導かず、鍵の外で求めて覚えた結果 ([`precheck_shrinks`]) が、
/// 読み直した入力の印と同じときだけ使う。覚えた結果の無い候補 (確かめを送ったか、確かめた後に入力が変わった) は、
/// この回は足さず、すでに書いた候補も消さずに残す (承認の時に鍵の下で確かめ直すので、縮む候補は採られない)。
fn wanted(inner: &Inner, r: &ReadTxn<'_>) -> Option<(BTreeMap<Id, LearnedBody>, BTreeSet<Id>)> {
    let (found, ledger) = found_candidates(inner, r)?;
    let context = shrink_context(inner, r);
    let mut out = BTreeMap::new();
    let mut deferred = BTreeSet::new();
    for (id, b) in found {
        match cached_shrink(inner, &id, &context) {
            Some(false) => {
                out.insert(id, b);
            }
            Some(true) => {}
            None => {
                deferred.insert(id);
            }
        }
    }
    // 却下の写し (同じ候補を繰り返さない印、04 §5.10)。
    for stage in [STAGE_DICTIONARY, STAGE_ENTITY_ALIAS] {
        for (_, e) in ledger.rejected_of(stage) {
            let p = e.payload.clone().unwrap_or_default();
            let id = candidate_id(stage, &p);
            out.insert(
                id,
                body(stage, p, LearnedSupport::default(), LEARNED_REJECTED),
            );
        }
    }
    Some((out, deferred))
}

/// 段 3 の `learned` を突き合わせる (短い待機。`learning.dictionary` を切っていれば何もしない)。新しい候補が
/// できたら `LearningCandidate` を知らせる。縮むかの確かめを次の回に送った候補があれば真 (進んだが、まだ要る)。
pub(super) async fn reconcile(inner: &Arc<Inner>) -> bool {
    if !dictionary_on(inner) {
        return false;
    }
    if let Some(s) = stamp(inner) {
        state(inner).stage3_stamp = Some(s);
    }
    // 縮むかの確かめは導出を 2 回するので、鍵の外で先に求める (鍵の下では、入力の印が同じかだけを見る)。
    let worker = inner.clone();
    let _ = tokio::task::spawn_blocking(move || precheck_shrinks(&worker)).await;
    let made = Arc::new(std::sync::Mutex::new(Vec::new()));
    let out = made.clone();
    let deferred_any = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let deferred_flag = deferred_any.clone();
    super::write_locked(inner, move |inner, r| {
        let (wanted, deferred) = wanted(inner, r)?;
        deferred_flag.store(!deferred.is_empty(), std::sync::atomic::Ordering::SeqCst);
        let mut existing: BTreeMap<Id, (evorag_store::Envelope, Option<LearnedBody>)> =
            BTreeMap::new();
        r.for_each(KIND_LEARNED, |x| {
            if let Read::Ok(e) = x {
                let b = e.body_as::<LearnedBody>().ok();
                if b.as_ref().is_some_and(|b| is_stage3(&b.stage)) {
                    existing.insert(e.id, (e, b));
                }
            }
            true
        })
        .ok()?;
        let now = inner.clock.now();
        let mut ops: Vec<WriteOp> = Vec::new();
        for (id, b) in &wanted {
            let prev = existing.get(id);
            if prev.is_some_and(|(_, p)| p.as_ref() == Some(b)) {
                continue;
            }
            if b.state == LEARNED_CANDIDATE
                && !prev
                    .is_some_and(|(_, p)| p.as_ref().is_some_and(|p| p.state == LEARNED_CANDIDATE))
            {
                out.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(b.stage.clone());
            }
            match evorag_memory::learned_ops(*id, now, b, prev.map(|(e, _)| e)) {
                Ok(o) => ops.extend(o),
                Err(e) => tracing::warn!(error = %e, "learning candidate not built"),
            }
        }
        for (id, (env, _)) in &existing {
            if !wanted.contains_key(id) && !deferred.contains(id) {
                ops.extend(evorag_memory::learned_delete_ops(env));
            }
        }
        Some(ops)
    })
    .await;
    let deferred = deferred_any.load(std::sync::atomic::Ordering::SeqCst);
    if deferred {
        // 確かめを送った候補があれば、次の短い待機でまた導く (13 §6.5 の作りの細目)。
        state(inner).stage3_due = true;
    }
    let made = std::mem::take(&mut *made.lock().unwrap_or_else(|e| e.into_inner()));
    let stages: BTreeSet<String> = made.into_iter().collect();
    for s in stages {
        emit(
            inner,
            Event::LearningCandidate {
                stage: super::stage_view(&Stage::parse(&s)),
            },
        );
    }
    deferred
}

// ---------------------------------------------------------------------------------------------------------------
// 見張り (13 §5.5 の段 3)
// ---------------------------------------------------------------------------------------------------------------

/// 応答のターンなら、その ID。
fn is_answer(x: &Read) -> Option<Id> {
    super::read_id(x);
    match x {
        Read::Ok(e) => e
            .body_as::<TurnBody>()
            .is_ok_and(|t| t.role == TurnRole::Assistant)
            .then_some(e.id),
        _ => None,
    }
}

/// 段 2・段 3 の見張りの標本 (応答、時刻の順): 時刻 `start` に始めた見張りの期間の標本 (`start` 以後の最初の
/// [`WATCH_FIRES`] 件で、期間の終わりより前) と、比べる前の期間の標本 (`start` より前の、期間と同じ数の最も新しい
/// もの)。`governed` は、その応答から次の応答までに忘れるか `/memory revert` の指示を書いたこと。
///
/// 全件を読まず、`start` から先へ期間の分 (と、期間の最後の応答の次の応答) と、`start` から前へ同じ数の応答と、最も
/// 古い標本より後の指示だけを ID の範囲で読む。[`watch::upstream_in_period`] と [`watch::upstream_before`] が全件の
/// 標本から選ぶものと同じ標本になる (`/bad`・`/retry` の印は、選んだ応答ごとに関係で引く)。
pub(super) fn load_upstream(r: &ReadTxn<'_>, start: Timestamp) -> Vec<UpstreamSample> {
    let until = super::watch_until(start);
    let floor = super::id_floor(start);
    // 期間の応答と、その次の応答 (期間の最後の `governed` を決めるのに要る。期間には入れない)。
    let mut later: Vec<Id> = Vec::new();
    let _ = r.for_each_since(KIND_TURN, floor, |x| {
        let Some(id) = is_answer(&x) else {
            return true;
        };
        later.push(id);
        id.timestamp() < until && later.len() <= WATCH_FIRES
    });
    let period = later
        .iter()
        .take_while(|id| id.timestamp() < until)
        .take(WATCH_FIRES)
        .count();
    if period == 0 {
        return Vec::new();
    }
    let mut answers: Vec<Id> = Vec::new();
    let _ = r.for_each_before_rev(KIND_TURN, floor, |x| {
        if let Some(id) = is_answer(&x) {
            answers.push(id);
        }
        answers.len() < period
    });
    answers.reverse();
    let used = answers.len() + period;
    answers.extend(later);
    let mut governed: Vec<Timestamp> = Vec::new();
    let _ = r.for_each_since(
        KIND_DIRECTIVE,
        super::id_floor(answers[0].timestamp()),
        |x| {
            super::read_id(&x);
            if let Read::Ok(e) = x
                && let Ok(b) = e.body_as::<DirectiveBody>()
                && matches!(b.op(), DirectiveOp::Forget | DirectiveOp::Revert)
            {
                governed.push(e.id.timestamp());
            }
            true
        },
    );
    governed.sort();
    answers[..used]
        .iter()
        .enumerate()
        .map(|(i, id)| {
            let at = id.timestamp();
            let next = answers.get(i + 1).map(|n| n.timestamp());
            let from = governed.partition_point(|g| *g < at);
            let hit = governed
                .get(from)
                .is_some_and(|g| next.is_none_or(|n| *g < n));
            UpstreamSample {
                at,
                governed: hit,
                bad_or_retry: super::marked_bad(r, *id),
            }
        })
        .collect()
}

impl Snapshot {
    /// 使っている段 3 の採用のうち最も新しいもの (スイッチを入れているときだけ)。
    pub(super) fn latest_stage3(&self) -> Option<Id> {
        if !self.switches.stage_on(&Stage::Dictionary) {
            return None;
        }
        self.ledger
            .active()
            .into_iter()
            .filter(|a| is_stage3(a.stage.name()))
            .map(|a| a.id)
            .max()
    }

    /// 段 3 の採用 `id` の見張りの進み具合と期間の標本 (見張りの間だけ)。
    pub(super) fn watch3(&self, id: Id) -> Option<(watch::Progress, Vec<UpstreamSample>)> {
        if self.latest_stage3() != Some(id) {
            return None;
        }
        let start = self.ledger.watch_from(id).timestamp();
        let period = watch::upstream_in_period(&self.upstream, start);
        let p = watch::progress(start, self.now, period.len());
        (!p.done).then_some((p, period))
    }

    /// 見張りの間の段 3 の採用。
    pub(super) fn watching3(&self) -> Option<(Id, watch::Progress)> {
        let id = self.latest_stage3()?;
        self.watch3(id).map(|(p, _)| (id, p))
    }

    /// 見張りの間の採用 (段を問わない。§5.4 の「一度に 1 つの段」)。
    pub(super) fn watching_any(&self) -> Option<watch::Progress> {
        self.watching()
            .map(|(_, p)| p)
            .or_else(|| self.watching3().map(|(_, p)| p))
    }

    /// 段 3 の見張りの標本が要るか (使っている段 3 の採用がある)。
    pub(super) fn needs_upstream(ledger: &Ledger) -> bool {
        ledger.active().iter().any(|a| is_stage3(a.stage.name()))
    }
}

pub(super) fn learned_watch(p: &watch::Progress) -> LearnedWatch {
    LearnedWatch {
        fires: u32::try_from(p.fires).unwrap_or(u32::MAX),
        need: u32::try_from(WATCH_FIRES).unwrap_or(u32::MAX),
        until: p.until,
    }
}

/// 関門で捨てた数の悪化: 見張る採用の ID・理由の符号・比。
pub(super) type GateWorse = (Id, &'static str, f64);

/// 見張りの間の段 3 の採用の、関門で捨てた数の比べ (13 §5.5 の作りの細目 (M6.8)): 見張りの期間に始まった区切り
/// (最初の往復の時刻で決める) の台帳を、今の対応付けと、見張る採用の対応付けだけを除いた対応付けで導いて比べる。
/// 比べた結果は、採用と対応付けと記録した導出の指紋と区切りが同じ間は覚えて使い回す。見張っていない・区切りが無い・
/// 導けないときは `None` (悪化としない)。
fn gate_verdict(inner: &Inner) -> Option<GateWorse> {
    let r = inner.store.read().ok()?;
    if !Snapshot::needs_upstream(&load_ledger(&r)?) {
        return None;
    }
    let s = super::snapshot(inner, &r)?;
    let (id, p) = s.watching3()?;
    let a = s.ledger.active().into_iter().find(|a| a.id == id)?;
    let watched = map_of(a.stage.name(), a.payload?);
    let start = s.ledger.watch_from(id).timestamp();
    let mut segments = BTreeSet::new();
    r.for_each(KIND_SEGMENT, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<SegmentBody>()
            && let Some(seg) = b.id()
            && let Some(first) = b.pairs.iter().min()
            && first.timestamp() >= start
            && first.timestamp() < p.until
        {
            segments.insert(seg);
        }
        true
    })
    .ok()?;
    if segments.is_empty() {
        return None;
    }
    let with = maps(inner);
    let stamp = format!(
        "{id}|{:?}|{:?}|{segments:?}",
        with.digest(),
        crate::ledgers::derive::recorded_fingerprint(&r)
    );
    drop(r);
    if let Some((c, v)) = &state(inner).gate_seen
        && *c == stamp
    {
        return *v;
    }
    let without = LearnedMaps {
        aspects: with
            .aspects
            .iter()
            .filter(|m| !watched.aspects.contains(m))
            .cloned()
            .collect(),
        names: with
            .names
            .iter()
            .filter(|m| !watched.names.contains(m))
            .cloned()
            .collect(),
    };
    let (w, wo) = crate::ledgers::derive::gate_discards(inner, &with, &without, &segments)?;
    let v = match watch::judge_gates(w, wo) {
        watch::Verdict::Worse { code, rate } => Some((id, code, rate)),
        watch::Verdict::Fine => None,
    };
    state(inner).gate_seen = Some((stamp, v));
    v
}

/// 段 3 の見張り: 期間の率が悪くなっていれば、自動で戻す (13 §5.5)。
pub(super) async fn check_watch(inner: &Arc<Inner>) {
    if !dictionary_on(inner) {
        return;
    }
    // 関門で捨てた数の比べは導出を 2 回するので、鍵の外で先に求める (鍵の下では、見張る採用が同じかだけを確かめる)。
    let worker = inner.clone();
    let gates = tokio::task::spawn_blocking(move || gate_verdict(&worker))
        .await
        .ok()
        .flatten();
    let slot = Arc::new(std::sync::Mutex::new(None));
    let out = slot.clone();
    let wrote = super::write_adoption(inner, move |s| {
        let (id, _) = s.watching3().ok_or(None)?;
        let (_, period) = s.watch3(id).ok_or(None)?;
        let start = s.ledger.watch_from(id).timestamp();
        let before = watch::upstream_before(&s.upstream, start, period.len());
        let verdict = match watch::judge_upstream(&period, &before) {
            watch::Verdict::Fine => match gates {
                Some((g, code, rate)) if g == id => watch::Verdict::Worse { code, rate },
                _ => watch::Verdict::Fine,
            },
            worse => worse,
        };
        match verdict {
            watch::Verdict::Fine => Err(None),
            watch::Verdict::Worse { code, rate } => {
                let stage = s
                    .ledger
                    .get(id)
                    .map(|b| b.stage.clone())
                    .unwrap_or_default();
                *out.lock().unwrap_or_else(|e| e.into_inner()) = Some((code, stage));
                super::auto_rollback(s, id, code, Some(rate)).ok_or(None)
            }
        }
    })
    .await;
    let verdict = wrote
        .is_ok()
        .then(|| slot.lock().unwrap_or_else(|e| e.into_inner()).take())
        .flatten();
    if let Some((code, stage)) = verdict {
        tracing::info!(
            reason = code,
            "dictionary adoption rolled back automatically"
        );
        emit(
            inner,
            Event::LearningRolledBack {
                stage: super::stage_view(&Stage::parse(&stage)),
                reason: Some(code.to_owned()),
            },
        );
    }
}

// ---------------------------------------------------------------------------------------------------------------
// 一覧 (`/learned`)
// ---------------------------------------------------------------------------------------------------------------

/// 承認待ちの段 3 の候補。
pub(super) fn pending(s: &Snapshot, w: &Words) -> Vec<LearnedCandidate> {
    s.learned3
        .iter()
        .filter(|(_, b, _)| b.state == LEARNED_CANDIDATE)
        .map(|(id, b, at)| LearnedCandidate {
            id: *id,
            stage: super::stage_view(&Stage::parse(&b.stage)),
            changes: changes(&b.stage, &b.payload, w),
            evidence: LearnedEvidence {
                cases: b.support.count,
                improved: None,
                worsened: None,
                p: None,
                false_rate: None,
            },
            at: *at,
        })
        .collect()
}

/// 承認待ちの段 3 の候補の数。
pub(super) fn pending_count(s: &Snapshot) -> usize {
    s.learned3
        .iter()
        .filter(|(_, b, _)| b.state == LEARNED_CANDIDATE)
        .count()
}

/// 利用者のまとめる (`M` の番号)。
pub(super) fn merges(s: &Snapshot, w: &Words, usable: &LearnedMaps) -> Vec<LearnedMerge> {
    s.ledger
        .merge_records()
        .into_iter()
        .map(|(id, b)| {
            let p = b.payload.clone().unwrap_or_default();
            let m = map_of(&b.stage, &p);
            let unused = !m.aspects.iter().all(|a| usable.aspects.contains(a))
                || !m.names.iter().all(|n| usable.names.contains(n));
            LearnedMerge {
                id,
                at: id.timestamp(),
                stage: super::stage_view(&Stage::parse(&b.stage)),
                changes: changes(&b.stage, &p, w),
                unused,
            }
        })
        .collect()
}

/// 段 3 の採用が導出で使われているか (スイッチを入れていて、出典の値を忘れていない)。
pub(super) fn in_use(
    s: &Snapshot,
    stage: &str,
    p: Option<&LearnedPayload>,
    usable: &LearnedMaps,
) -> bool {
    let Some(p) = p else {
        return false;
    };
    let m = map_of(stage, p);
    s.switches.stage_on(&Stage::Dictionary)
        && m.aspects.iter().all(|a| usable.aspects.contains(a))
        && m.names.iter().all(|n| usable.names.contains(n))
}

/// 段 2 の止まっている理由 (13 §7.2。同梱の変種が 2 つ以上になり、事例を足すまで動かない。v0.6 の同梱の変種は M6.9 で
/// 置き換えた `sr3` の 1 つ)。
pub(super) fn variant_stop(inner: &Inner) -> LearningStop {
    if !inner.learning_switches.stage_on(&Stage::Variant) {
        return LearningStop::StageOff(LearnedStage::Variant);
    }
    // memory のモデルの meta はコアが持たないので、model_key で表と比べる (13 §7.2 の作りの細目)。段 2 の同梱の
    // 事例は、同梱の変種が 2 つ以上になるときに足すので、今は 0 件。
    let model = crate::ledgers::memory_model(inner);
    let tables = evorag_learn::table::bundled(inner.language.as_str());
    match evorag_learn::variant::stop(
        &tables.b2_variant,
        &model,
        &evorag_learn::table::Meta::default(),
        evorag_learn::table::B2_VARIANTS,
        0,
    ) {
        Some(evorag_learn::variant::Stop::InTable) => LearningStop::VariantInTable,
        Some(evorag_learn::variant::Stop::OnlyOne) => LearningStop::VariantOnlyOne,
        Some(evorag_learn::variant::Stop::NoCases) | None => LearningStop::VariantNoCases,
    }
}

// ---------------------------------------------------------------------------------------------------------------
// 承認・却下・まとめる (13 §6.3・§6.4)
// ---------------------------------------------------------------------------------------------------------------

fn find(s: &Snapshot, id: Id) -> Option<&LearnedBody> {
    s.learned3
        .iter()
        .find(|(x, _, _)| *x == id)
        .map(|(_, b, _)| b)
}

/// 段 3 の候補か。
pub(super) fn is_candidate(s: &Snapshot, id: Id) -> bool {
    find(s, id).is_some()
}

fn evaluation(b: &LearnedBody, payload: LearnedPayload) -> AdoptionBody {
    let mut e = AdoptionBody::new(&b.stage, SCOPE_ROOT, ACTION_EVALUATE);
    e.payload = Some(payload);
    e.eval = Some(EvalSummary {
        cases: b.support.count,
        passed: Some(true),
        ..EvalSummary::default()
    });
    e.versions = BTreeMap::from([(super::VERSION_LEARN.to_owned(), LEARN_RULES)]);
    e
}

/// 段 3 の候補 `id` を採る記録 (13 §6.3。鍵の下で読み直してから決める)。
pub(super) fn approve(
    inner: &Inner,
    s: &Snapshot,
    id: Id,
    canonical: Option<u8>,
) -> Result<Write, Option<Message>> {
    let b = find(s, id).ok_or_else(|| reject_msg(MessageKey::LearnedNotFound))?;
    if !s.switches.enabled {
        return Err(reject_msg(MessageKey::LearnedOff));
    }
    let stage = Stage::parse(&b.stage);
    if !s.switches.stage_on(&stage) {
        return Err(Some(
            Message::new(MessageKey::LearnedStageOff).arg("switch", switch_key(&stage)),
        ));
    }
    let key = candidate_key(&b.stage, Some(&b.payload));
    if b.state != LEARNED_CANDIDATE || taken_keys(&s.ledger, &b.stage).contains(&key) {
        return Err(reject_msg(MessageKey::LearnedStale));
    }
    if let Some(p) = s.watching_any() {
        return Err(Some(
            Message::new(MessageKey::LearnedWatching)
                .arg("until", crate::localtime::datetime(p.until.as_millis())),
        ));
    }
    let mut payload = b.payload.clone();
    if b.stage == STAGE_ENTITY_ALIAS {
        let i = usize::from(canonical.unwrap_or(1));
        let chosen = payload
            .names
            .get(i)
            .cloned()
            .ok_or_else(|| reject_msg(MessageKey::LearnedNotFound))?;
        payload.canonical = Some(chosen);
    }
    if shrinks(inner, &b.stage, &payload) {
        return Err(reject_msg(MessageKey::LearnedShrinks));
    }
    Ok(Write::pair(
        evaluation(b, payload),
        AdoptionBody::new(&b.stage, SCOPE_ROOT, ACTION_ADOPT),
    ))
}

/// 段 3 の候補 `id` を捨てる記録。
pub(super) fn reject(s: &Snapshot, id: Id) -> Result<Write, Option<Message>> {
    let b = find(s, id).ok_or_else(|| reject_msg(MessageKey::LearnedNotFound))?;
    let key = candidate_key(&b.stage, Some(&b.payload));
    if b.state != LEARNED_CANDIDATE || taken_keys(&s.ledger, &b.stage).contains(&key) {
        return Err(reject_msg(MessageKey::LearnedStale));
    }
    Ok(Write::pair(
        evaluation(b, b.payload.clone()),
        AdoptionBody::new(&b.stage, SCOPE_ROOT, ACTION_REJECT),
    ))
}

fn entity_of(u: &UnitRef) -> &str {
    match &u.entity {
        UnitSubject::User => SELF,
        UnitSubject::Named(n) => n,
    }
}

/// 利用者のまとめるの記録 (13 §6.4)。`a`・`b` は `/memory` の値の行。
pub(super) fn merge(
    inner: &Inner,
    s: &Snapshot,
    a: &UnitRef,
    b: &UnitRef,
) -> Result<Write, Option<Message>> {
    let key = inner
        .facts_key
        .key()
        .ok_or_else(|| reject_msg(MessageKey::LearnedNotSaved))?
        .clone();
    let units = inner
        .store
        .read()
        .ok()
        .and_then(|r| read_units(&r))
        .ok_or_else(|| reject_msg(MessageKey::LearnedNotSaved))?;
    let (ea, eb) = (entity_of(a), entity_of(b));
    let (stage, payload) = if ea != eb {
        if ea == SELF || eb == SELF {
            return Err(reject_msg(MessageKey::LearnedMergeUnsupported));
        }
        let (ka, kb) = (name_key(&key, ea).to_hex(), name_key(&key, eb).to_hex());
        let vks: BTreeSet<String> = units
            .iter()
            .filter(|u| u.entity != SELF)
            .filter(|u| {
                let k = name_key(&key, &u.entity).to_hex();
                k == ka || k == kb
            })
            .map(|u| u.vk.clone())
            .collect();
        (
            STAGE_ENTITY_ALIAS,
            LearnedPayload {
                names: vec![ka, kb.clone()],
                canonical: Some(kb),
                src_vks: vks.into_iter().collect(),
                ..LearnedPayload::default()
            },
        )
    } else {
        let (free, dict) = match (&a.aspect, &b.aspect) {
            (UnitAspect::Free(f), UnitAspect::Dict(d))
            | (UnitAspect::Dict(d), UnitAspect::Free(f)) => (f, d),
            _ => return Err(reject_msg(MessageKey::LearnedMergeUnsupported)),
        };
        let mac = aspect_key(&key, free).to_hex();
        let vks: BTreeSet<String> = units
            .iter()
            .filter(|u| u.free && aspect_key(&key, &u.aspect).to_hex() == mac)
            .map(|u| u.vk.clone())
            .collect();
        (
            STAGE_DICTIONARY,
            LearnedPayload {
                aspect_mac: Some(mac),
                aspect: Some(dict.clone()),
                src_vks: vks.into_iter().collect(),
                ..LearnedPayload::default()
            },
        )
    };
    let ck = candidate_key(stage, Some(&payload));
    let exists = s
        .ledger
        .merge_records()
        .iter()
        .any(|(_, m)| m.stage == stage && candidate_key(stage, m.payload.as_ref()) == ck)
        || s.ledger
            .active_of(stage)
            .iter()
            .any(|x| candidate_key(stage, x.payload) == ck);
    if exists {
        return Err(reject_msg(MessageKey::LearnedMergeExists));
    }
    if shrinks(inner, stage, &payload) {
        return Err(reject_msg(MessageKey::LearnedShrinks));
    }
    let mut body = AdoptionBody::new(stage, SCOPE_ROOT, ACTION_MERGE);
    body.payload = Some(payload);
    Ok(Write::one(body))
}

/// まとめるを外す記録 (指示の当たる範囲の確かめはしない。巻き戻しと同じく、指示の `aliases` は縮まない、13 §6.5)。
pub(super) fn unmerge(s: &Snapshot, id: Id) -> Result<Write, Option<Message>> {
    let b = s
        .ledger
        .merge_records()
        .into_iter()
        .find(|(x, _)| *x == id)
        .map(|(_, b)| b)
        .ok_or_else(|| reject_msg(MessageKey::LearnedNotFound))?;
    let mut body = AdoptionBody::new(&b.stage, SCOPE_ROOT, ACTION_UNMERGE);
    body.target = Some(id);
    Ok(Write::one(body))
}
