//! 記憶の整理 (04 §5.7、07 §3、v0.6 の根)。
//!
//! - **話題の群** ([`run`]): 短い待機の手順 4a。区切りを点にし、単位の索引の埋め込みと区切りの鍵の埋め込みを
//!   足したベクトルで群を作る ([`evorag_memory::build_topics`])。入力の指紋が `meta` の
//!   `memory.organize_fingerprint` と同じなら作らない。違えば全件で作り、変わった群を書き、無くなった群を消し、
//!   指紋を書く (1 つの依頼、`None`)。群を作り残していなければ、群の無くなった見出しの台帳を消す (`Immediate`)。
//! - **時系列・目次・群の窓** ([`timeline_view`]・[`outline`]・[`topic_view`]): 単位と群から決定論で描く。群の
//!   `units` は読むたびに、単位が今あり private でないことを確かめる (04 §7.7 の 1)。
//! - **決定論のつながり** ([`links`]): 列挙の候補を広げる (05 §3.9 の 2 の 4)。記録を持たない。
//!
//! `memory.organize = false` のときは群を作らず、作った群も使わない (時系列は単位から並べるので出す)。
//! 忘れる・private・削除の波及は、操作の依頼の中で群と見出しの台帳を消す (`ledgers/forget.rs`・`unit_ops.rs`・
//! `evorag_memory::delete_session`。切っていても当てる、07 §4.2 の「機能ごとのスイッチの約束」)。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use evorag_memory::derive::DerivedUnit;
use evorag_memory::govern::{unit_date, unit_ref};
use evorag_memory::{
    AnchorKind, KIND_PROPOSAL, KIND_SEGMENT, KIND_SESSION, KIND_TOPIC, KIND_TURN, KIND_UNIT,
    LOOKUP_LEDGER_TOPIC, LedgerStatus, SegmentBody, SessionBody, SubstringKeys,
    TOPIC_THRESHOLD_DEFAULT, TOPIC_VERSION, TopicBody, TopicPoint, TopicTitleBody, TopicUnitInfo,
    TurnBody, UNIT_SEGMENT_KEY, UNIT_UNIT_INDEX, UnitBody, UnitLayer, UnitTense, order_date,
};
use evorag_store::key::Part;
use evorag_store::meta_values::{DerivedMeta, OrganizeFingerprint};
use evorag_store::relations::LookupRange;
use evorag_store::{Read, ReadTxn, WriteOp, WriteRequest};
use evorag_types::Id;
use evorag_types::api::{
    MemoryOutline, OutlineTopics, Timeline, TimelineScope, TopicEntry, TopicView, UnitLine,
    UnitStatus, UnitSubject,
};
use sha2::{Digest, Sha256};

use crate::Inner;

/// 予定の表示の上限 (07 §3 の「予定」、暫定)。
const SCHEDULE_MAX: usize = 10;
/// 最近の話題の期間 (日) と上限 (04 §5.7・07 §3、暫定)。
const RECENT_DAYS: i64 = 14;
const RECENT_MAX: usize = 5;
/// 時系列の上限 (04 §5.7、列挙と同じ)。
const TIMELINE_MAX: usize = 200;
/// 決定論のつながりの上限 (05 §3.9 の 2 の 4): 種類ごとと合わせて。
pub(crate) const LINKS_PER_KIND: usize = 10;
pub(crate) const LINKS_MAX: usize = 30;
/// 話題の群の上限 (05 §3.9 の 2 の 5): 群ごとと合わせて。
pub(crate) const TOPIC_UNITS_PER_TOPIC: usize = 30;
pub(crate) const TOPIC_UNITS_MAX: usize = 50;

/// 手順の状態 (このプロセスの間だけ)。
#[derive(Default)]
pub(crate) struct State {
    /// 単位・埋め込み・区切りの鍵が変わったかもしれないたびに増える。
    version: u64,
    clean: Option<u64>,
}

fn state(inner: &Inner) -> std::sync::MutexGuard<'_, State> {
    inner.organize.lock().unwrap_or_else(|e| e.into_inner())
}

/// 単位・埋め込み・区切りの鍵が変わったかもしれない (導出・埋め込み・鍵・単位の索引の手順の後)。
pub(crate) fn touch(inner: &Inner) {
    state(inner).version += 1;
    // 見出しの鍵も同じ時機に確かめ直す (04 §5.7 の「使い方」)。
    crate::ledgers::title_keys::touch(inner);
}

/// 短い待機の手順 4a (`Organize`) が要るか: 群の作り直しか、見出しの鍵の突き合わせ。
pub(crate) fn step_needed(inner: &Inner) -> bool {
    needed(inner) || crate::ledgers::title_keys::needed(inner)
}

/// 短い待機の手順 4a を動かす: 群を作り直し、見出しの鍵を合わせる。進んだかを返す。
pub(crate) async fn run_step(inner: &Arc<Inner>) -> bool {
    let mut progressed = false;
    if needed(inner) {
        progressed |= run(inner).await;
    }
    if crate::ledgers::title_keys::needed(inner) {
        progressed |= crate::ledgers::title_keys::sync(inner).await;
    }
    progressed
}

/// 整理を動かす根と設定か (v0.6 の根、`memory.organize`)。
pub(crate) fn enabled(inner: &Inner) -> bool {
    inner.sleep.organize && inner.store.is_v06_root()
}

/// 見出しを使うか (`memory.topic_titles`。`memory.organize = false` なら効かない)。
pub(crate) fn titles_enabled(inner: &Inner) -> bool {
    enabled(inner) && inner.sleep.topic_titles
}

/// 要るか (起動の突き合わせが済み、確かめていない変更があるとき)。
pub(crate) fn needed(inner: &Inner) -> bool {
    if !enabled(inner)
        || inner.facts_key.key().is_none()
        || !inner.startup_done.load(std::sync::atomic::Ordering::SeqCst)
    {
        return false;
    }
    let st = state(inner);
    st.clean != Some(st.version)
}

/// 読んだ結果。
enum Planned {
    /// 指紋が記録と同じ (作らない)。
    Same,
    /// 指紋は同じだが、群の無くなった見出しの台帳が残っている (前の回の後に書いた台帳など)。それだけを消す。
    Orphans(Vec<WriteOp>),
    /// 作れない (導出が済んでいない・埋め込みのモデルが無い・読めない)。変わったら試し直す。
    Wait,
    Ready {
        ops: Vec<WriteOp>,
        /// 群を作り残していない (埋め込みが足りずに点にしなかった区切りが無い)。
        complete: bool,
        /// 今の群の ID (見出しの台帳を消す判定)。
        topics: BTreeSet<Id>,
        /// 書いた・消した群の数。
        changed: usize,
    },
}

/// 言及の数 (04 §5.8): `said` の根拠のうち長い一度の入力の範囲でないものの、別のターンの数。
fn mentions(body: &UnitBody, turns: &mut TurnCache<'_>) -> u32 {
    let mut seen: BTreeSet<Id> = BTreeSet::new();
    for a in body.anchors.iter().filter(|a| a.kind == AnchorKind::Said) {
        let long = turns.long_inputs(a.turn).iter().any(|r| {
            let (s, e) = (r.start, r.end);
            a.start < e && s < a.end
        });
        if !long {
            seen.insert(a.turn);
        }
    }
    u32::try_from(seen.len()).unwrap_or(u32::MAX)
}

/// ターンを読み置く (根拠のターンのセッション・時刻・長い一度の入力の範囲)。
struct TurnCache<'r> {
    r: &'r ReadTxn<'r>,
    turns: HashMap<Id, Option<(Id, i64, Vec<evorag_memory::ByteRange>)>>,
}

impl<'r> TurnCache<'r> {
    fn new(r: &'r ReadTxn<'r>) -> Self {
        Self {
            r,
            turns: HashMap::new(),
        }
    }

    fn get(&mut self, t: Id) -> Option<&(Id, i64, Vec<evorag_memory::ByteRange>)> {
        let r = self.r;
        self.turns
            .entry(t)
            .or_insert_with(|| match r.get(KIND_TURN, t) {
                Ok(Some(Read::Ok(e))) => e.body_as::<TurnBody>().ok().map(|b| {
                    let long = b.obs.map(|o| o.long_inputs).unwrap_or_default();
                    (b.session, e.created_at.as_millis(), long)
                }),
                _ => None,
            })
            .as_ref()
    }

    fn long_inputs(&mut self, t: Id) -> Vec<evorag_memory::ByteRange> {
        self.get(t).map(|x| x.2.clone()).unwrap_or_default()
    }
}

/// 群を作る入力を読み、書く操作を作る (I/O は読み取りだけ)。
fn plan(inner: &Inner) -> Planned {
    let Some(fkey) = inner.facts_key.key().cloned() else {
        return Planned::Wait;
    };
    let Ok(r) = inner.store.read() else {
        return Planned::Wait;
    };
    if !crate::ledgers::derive::units_current(inner, &r) {
        return Planned::Wait;
    }
    let Some(derive) = crate::ledgers::derive::recorded_fingerprint(&r) else {
        return Planned::Wait;
    };
    let Some((_, model)) = crate::embedding::embedder(inner) else {
        return Planned::Wait;
    };
    // 単位 (private でないもの。記録の印に加えて、今の指示の集合でも確かめる)。
    let gate = crate::recall::UnitGate::load(&r, inner.language);
    let mut units: BTreeMap<Id, UnitBody> = BTreeMap::new();
    let read = r.for_each(KIND_UNIT, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<UnitBody>()
            && !gate.private(e.id, &b)
        {
            units.insert(e.id, b);
        }
        true
    });
    if read.is_err() {
        return Planned::Wait;
    }
    // 区切り (発話のターン → 区切り)。
    let mut segments: BTreeMap<Id, SegmentBody> = BTreeMap::new();
    let mut seg_of: HashMap<Id, Id> = HashMap::new();
    let read = r.for_each(KIND_SEGMENT, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<SegmentBody>()
        {
            for p in &b.pairs {
                seg_of.insert(*p, e.id);
            }
            segments.insert(e.id, b);
        }
        true
    });
    if read.is_err() {
        return Planned::Wait;
    }
    // 埋め込み: 単位の索引 (今の本文の値の鍵) と区切りの鍵 (台帳, 鍵の値の鍵)。記録の新しいものを使う。
    let Ok(bodies) = evorag_memory::embedding_bodies(&r) else {
        return Planned::Wait;
    };
    let mut unit_emb: HashMap<Id, (Id, String)> = HashMap::new();
    let mut key_emb: HashMap<(Id, String), Id> = HashMap::new();
    for (id, b) in bodies {
        if b.model_key != model {
            continue;
        }
        let Some(vk) = b.vk.clone() else { continue };
        if b.unit == UNIT_UNIT_INDEX {
            let newer = unit_emb.get(&b.target).is_none_or(|(old, _)| *old < id);
            if newer {
                unit_emb.insert(b.target, (id, vk));
            }
        } else if b.unit == UNIT_SEGMENT_KEY {
            let e = key_emb.entry((b.target, vk)).or_insert(id);
            *e = (*e).max(id);
        }
    }
    let unread: BTreeSet<Id> = crate::ledgers::keys::unread(inner).into_iter().collect();
    if !unread.is_empty() {
        crate::ledgers::keys::want_all(inner);
    }
    let mut turns = TurnCache::new(&r);
    let mut info: BTreeMap<Id, TopicUnitInfo> = BTreeMap::new();
    let mut by_seg: BTreeMap<Id, BTreeSet<Id>> = BTreeMap::new();
    for (id, b) in &units {
        info.insert(
            *id,
            TopicUnitInfo {
                mentions: mentions(b, &mut turns),
                date: b
                    .when
                    .as_ref()
                    .and_then(|w| w.from.as_deref())
                    .and_then(order_date),
            },
        );
        for a in &b.anchors {
            if let Some(s) = seg_of.get(&a.turn) {
                by_seg.entry(*s).or_default().insert(*id);
            }
        }
    }
    let mut used: Vec<Id> = Vec::new();
    let mut skipped = 0usize;
    let mut points: Vec<TopicPoint> = Vec::new();
    for (seg, members) in &by_seg {
        let Some(sb) = segments.get(seg) else {
            continue;
        };
        // 埋め込みの記録の ID の順に足す (区切りの鍵、単位の索引)。
        let mut parts: Vec<Id> = Vec::new();
        let mut missing = unread.contains(seg);
        if let Some(ix) = crate::ledgers::keys::indexed(inner, *seg) {
            for k in &ix.keys {
                match key_emb.get(&(ix.ledger, k.vk().to_hex())) {
                    Some(e) => parts.push(*e),
                    None => missing = true,
                }
            }
        }
        for u in members {
            let want = units
                .get(u)
                .and_then(evorag_memory::unit_index::entry_text)
                .map(|t| evorag_memory::value_key(&fkey, &t).to_hex());
            match (unit_emb.get(u), want) {
                (Some((e, vk)), Some(w)) if *vk == w => parts.push(*e),
                _ => missing = true,
            }
        }
        if missing {
            skipped += 1;
            continue;
        }
        parts.sort_unstable();
        let vecs: Vec<Vec<f32>> = parts
            .iter()
            .filter_map(|e| evorag_memory::embedding_vector(&r, *e).ok().flatten())
            .collect();
        if vecs.len() != parts.len() {
            skipped += 1;
            continue;
        }
        let refs: Vec<&[f32]> = vecs.iter().map(Vec::as_slice).collect();
        let Some(vector) = evorag_memory::point_vector(&refs) else {
            skipped += 1;
            continue;
        };
        used.extend(parts);
        points.push(TopicPoint {
            segment: *seg,
            session: sb.session,
            units: members.iter().copied().collect(),
            entities: members
                .iter()
                .filter_map(|u| units.get(u))
                .filter(|b| b.entity != "self")
                .map(|b| b.entity.clone())
                .collect(),
            vector,
        });
    }
    // 指紋 (04 §5.7 の「作り直し」の入力。作り残した区切りの数も入れる: 鍵を読み直した後に作り直すため)。
    let mut h = Sha256::new();
    h.update(b"evorag.organize.1\0");
    h.update(derive.as_bytes());
    h.update([0]);
    h.update(model.as_bytes());
    h.update([0]);
    h.update(TOPIC_VERSION.to_be_bytes());
    h.update(u64::try_from(used.len()).unwrap_or(u64::MAX).to_be_bytes());
    if let Some(max) = used.iter().max() {
        h.update(max.as_bytes());
    }
    h.update(u64::try_from(skipped).unwrap_or(u64::MAX).to_be_bytes());
    let fingerprint = hex(&h.finalize());
    let recorded = r
        .meta(evorag_store::meta::ORGANIZE_FINGERPRINT)
        .ok()
        .flatten()
        .and_then(|v| OrganizeFingerprint::parse(&v));
    if recorded.is_some_and(|f| f.fingerprint == fingerprint) {
        if skipped == 0 {
            let mut alive: BTreeSet<Id> = BTreeSet::new();
            let _ = r.for_each(KIND_TOPIC, |x| {
                if let Read::Ok(e) = x {
                    alive.insert(e.id);
                }
                true
            });
            let orphans = orphan_ops(&r, &alive);
            if !orphans.is_empty() {
                return Planned::Orphans(orphans);
            }
        }
        return Planned::Same;
    }
    let built = evorag_memory::build_topics(&points, &info, TOPIC_THRESHOLD_DEFAULT, &model);
    // 今の群と比べる。
    let mut existing: BTreeMap<Id, evorag_store::Envelope> = BTreeMap::new();
    let read = r.for_each(KIND_TOPIC, |x| {
        match x {
            Read::Ok(e) => {
                existing.insert(e.id, e);
            }
            Read::Newer { id, .. } | Read::Corrupt { id, .. } => {
                // 読めない群は消して作り直す (派生の記録、03 §4.2 の規則 6)。
                existing.insert(
                    id,
                    evorag_store::Envelope::new(id, KIND_TOPIC, 1, inner.clock.now(), ""),
                );
            }
        }
        true
    });
    if read.is_err() {
        return Planned::Wait;
    }
    let now = inner.clock.now();
    let mut ops = vec![WriteOp::SetDerivedMeta(DerivedMeta::OrganizeFingerprint(
        None,
    ))];
    let mut changed = 0usize;
    let topics: BTreeSet<Id> = built.iter().map(|(id, _)| *id).collect();
    for (id, body) in &built {
        let prev = existing.get(id);
        if prev.is_some_and(|e| e.body_as::<TopicBody>().is_ok_and(|b| b == *body)) {
            continue;
        }
        // 本体を読めない前の群は、副索引の項目を探して消してから書く (前の本体から副索引を求められないため、
        // 03 §4.2 の規則 6)。
        if prev.is_some_and(|e| e.body_as::<TopicBody>().is_err()) {
            match evorag_memory::topic_purge_ops(&r, *id) {
                Ok(o) => ops.extend(o),
                Err(_) => return Planned::Wait,
            }
        }
        match evorag_memory::topic_ops(
            *id,
            now,
            body,
            prev.filter(|e| e.body_as::<TopicBody>().is_ok()),
        ) {
            Ok(o) => {
                ops.extend(o);
                changed += 1;
            }
            Err(e) => {
                tracing::warn!(error = %e, "a topic could not be written");
                return Planned::Wait;
            }
        }
    }
    for (id, e) in &existing {
        if !topics.contains(id) {
            if e.body_as::<TopicBody>().is_ok() {
                ops.extend(evorag_memory::topic_delete_ops(e));
            } else {
                match evorag_memory::topic_purge_ops(&r, *id) {
                    Ok(o) => ops.extend(o),
                    Err(_) => return Planned::Wait,
                }
            }
            changed += 1;
        }
    }
    // 群の無くなった見出しの台帳は、群を作り残していないときに、群と指紋と同じ依頼で消す (04 §5.7 の「作り直しの
    // 時機」。間で止まっても、指紋と台帳の消しが揃う)。
    if skipped == 0 {
        ops.extend(orphan_ops(&r, &topics));
    }
    ops.push(WriteOp::SetDerivedMeta(DerivedMeta::OrganizeFingerprint(
        Some(OrganizeFingerprint::new(
            &fingerprint,
            u32::try_from(topics.len()).unwrap_or(u32::MAX),
        )),
    )));
    Planned::Ready {
        ops,
        complete: skipped == 0,
        topics,
        changed,
    }
}

fn hex(b: &[u8]) -> String {
    use std::fmt::Write;
    b.iter().fold(String::new(), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

/// 群を作り直す (短い待機の手順 4a)。進んだか (群か指紋を書いたか) を返す。
pub(crate) async fn run(inner: &Arc<Inner>) -> bool {
    let version = state(inner).version;
    let worker = inner.clone();
    let planned = tokio::task::spawn_blocking(move || plan(&worker)).await;
    let Ok(planned) = planned else {
        return false;
    };
    match planned {
        Planned::Same | Planned::Wait => {
            state(inner).clean = Some(version);
            false
        }
        Planned::Orphans(ops) => {
            if let Err(e) = crate::write_outcome(inner, WriteRequest::background_durable(ops)).await
            {
                tracing::warn!(error = %e, "title ledgers of gone topics could not be deleted");
                return false;
            }
            state(inner).clean = Some(version);
            crate::ledgers::title_keys::touch(inner);
            // 見出しの台帳を消すと導出の指紋の成分 (台帳の件数、04 §5.3) が変わるので、導き直して指紋を書き直す。
            crate::ledgers::derive::touch(inner);
            true
        }
        Planned::Ready {
            ops,
            complete,
            topics,
            changed,
        } => {
            // 見出しの台帳を消すことがあるので、台帳の書き込みと同じく `Immediate` で書く。
            // 観測の点 (試験のため): 話題の群のコミットの前と後 (09 §4 の v0.6 の注入の点)。
            inner.points.mark("topics_before_write");
            if let Err(e) = crate::write_outcome(inner, WriteRequest::background_durable(ops)).await
            {
                tracing::warn!(error = %e, "topics could not be written");
                return false;
            }
            inner.points.mark("topics_commit");
            {
                state(inner).clean = Some(version);
            }
            tracing::info!(topics = topics.len(), changed, complete, "topics rebuilt");
            crate::ledgers::titles::touch(inner);
            crate::ledgers::title_keys::touch(inner);
            // 群の無くなった見出しの台帳を同じ依頼で消すことがある (上の `Orphans` と同じ理由)。
            crate::ledgers::derive::touch(inner);
            true
        }
    }
}

/// 群 (`topics`) の無くなった見出しの台帳を消す操作 (04 §5.7 の「作り直しの時機」)。
fn orphan_ops(r: &ReadTxn<'_>, topics: &BTreeSet<Id>) -> Vec<WriteOp> {
    let mut ops = Vec::new();
    for (id, e) in title_ledgers(r) {
        let alive = e
            .body_as::<TopicTitleBody>()
            .ok()
            .and_then(|b| b.topic)
            .is_some_and(|t| topics.contains(&t));
        if !alive {
            ops.extend(evorag_memory::ledger_embedding_deletes(r, id).unwrap_or_default());
            ops.push(evorag_memory::expect_record(KIND_PROPOSAL, id));
            ops.extend(evorag_memory::delete_segment_or_ledger(&e));
        }
    }
    ops
}

/// 見出しの台帳 (副索引 `topic` を持つ `proposal`) の記録 (ID の順)。
pub(crate) fn title_ledgers(r: &ReadTxn<'_>) -> Vec<(Id, evorag_store::Envelope)> {
    let all = LookupRange::Between {
        from: None,
        to: None,
    };
    let ids: BTreeSet<Id> = r
        .lookup(KIND_PROPOSAL, LOOKUP_LEDGER_TOPIC, &all, false, None)
        .map(|v| v.into_iter().map(|e| e.id).collect())
        .unwrap_or_default();
    ids.into_iter()
        .filter_map(|id| match r.get(KIND_PROPOSAL, id) {
            Ok(Some(Read::Ok(e))) => Some((id, e)),
            _ => None,
        })
        .collect()
}

/// 群 `topic` の見出しの台帳 (ID の順)。
pub(crate) fn titles_of(r: &ReadTxn<'_>, topic: Id) -> Vec<(Id, TopicTitleBody)> {
    let ids: Vec<Id> = r
        .lookup(
            KIND_PROPOSAL,
            LOOKUP_LEDGER_TOPIC,
            &LookupRange::Eq(Part::Id(topic)),
            false,
            None,
        )
        .map(|v| v.into_iter().map(|e| e.id).collect())
        .unwrap_or_default();
    let mut out: Vec<(Id, TopicTitleBody)> = ids
        .into_iter()
        .filter_map(|id| match r.get(KIND_PROPOSAL, id) {
            Ok(Some(Read::Ok(e))) => e.body_as::<TopicTitleBody>().ok().map(|b| (id, b)),
            _ => None,
        })
        .collect();
    out.sort_by_key(|(id, _)| *id);
    out
}

/// 使う見出しの台帳 (04 §5.7 の「選び方」): `status` が `complete` の最新の台帳。
pub(crate) fn chosen_title(r: &ReadTxn<'_>, topic: Id) -> Option<(Id, TopicTitleBody)> {
    titles_of(r, topic)
        .into_iter()
        .rev()
        .find(|(_, b)| b.status() == LedgerStatus::Complete)
}

// ---------------------------------------------------------------------------------------------------------------
// 読むとき (04 §5.7 の「読むとき」・07 §3)
// ---------------------------------------------------------------------------------------------------------------

/// 表示の材料: 単位 (ID → 本体)・指示・鍵。
struct Material {
    units: BTreeMap<Id, UnitBody>,
    set: evorag_memory::DirectiveSet,
    key: evorag_memory::ForgetKey,
}

fn material(inner: &Inner, r: &ReadTxn<'_>) -> Option<Material> {
    let key = inner.facts_key.key()?.clone();
    let set = crate::ledgers::directive_set(r, inner.language)?;
    // private の印は、記録の印に加えて今の指示の集合で決める (想起・単位の一覧と同じ。指示を足してから導き直す
    // までの間も、private にした単位を出さない)。
    let gate = crate::recall::UnitGate::load(r, inner.language);
    let mut units = BTreeMap::new();
    r.for_each(KIND_UNIT, |x| {
        if let Read::Ok(e) = x
            && let Ok(mut b) = e.body_as::<UnitBody>()
        {
            b.private = gate.private(e.id, &b);
            units.insert(e.id, b);
        }
        true
    })
    .ok()?;
    Some(Material { units, set, key })
}

/// 今日 (`YYYY-MM-DD`、手元の時刻)。
fn today(inner: &Inner) -> String {
    crate::localtime::datetime(inner.clock.now().as_millis())
        .chars()
        .take(10)
        .collect()
}

/// `n` 日前 (`YYYY-MM-DD`)。
fn days_ago(inner: &Inner, n: i64) -> String {
    let ms = inner.clock.now().as_millis() - n * 86_400_000;
    crate::localtime::datetime(ms).chars().take(10).collect()
}

/// 単位の並びの日付 (04 §5.7)。
fn order_of(b: &UnitBody) -> Option<String> {
    b.when
        .as_ref()
        .and_then(|w| w.from.as_deref())
        .and_then(order_date)
}

/// 見出しを、導出の時点のふるい (04 §5.7 の「使い方」) に通す。忘れる・private の値の鍵か照合の鍵が見出しの語句か
/// 部分文字列に当たるとき、`lines` の単位が今 private のときは `None`。
fn screened_title(m: &Material, body: &TopicTitleBody) -> Option<String> {
    let title = body.output.title.clone()?;
    let subs = SubstringKeys::of(&m.key, &title);
    if m.set.forgets().iter().any(|f| subs.hits(f.vks())) {
        return None;
    }
    let privates = evorag_memory::segment_keys::private_unit_keys(&m.key, m.units.values());
    if m.set.screens_key(&subs, &privates) {
        return None;
    }
    if body
        .inputs
        .lines
        .iter()
        .any(|l| m.units.get(&l.unit).is_none_or(|u| u.private))
    {
        return None;
    }
    Some(title)
}

/// 検索の鍵に足す見出し (群の ID → 導出の時点のふるいに通した見出し、04 §5.7 の「使い方」)。見出しを使わない・
/// 材料を読めないときは空。
pub(crate) fn screened_titles(inner: &Inner, r: &ReadTxn<'_>) -> Vec<(Id, String)> {
    if !titles_enabled(inner) {
        return Vec::new();
    }
    let Some(m) = material(inner, r) else {
        return Vec::new();
    };
    live_topics(inner, r, &m)
        .into_iter()
        .filter_map(|t| t.title.map(|(s, _)| (t.id, s)))
        .collect()
}

/// 読んだ群 (単位を確かめた後)。
struct LiveTopic {
    id: Id,
    body: TopicBody,
    units: Vec<Id>,
    title: Option<(String, Vec<Id>)>,
}

fn live_topics(inner: &Inner, r: &ReadTxn<'_>, m: &Material) -> Vec<LiveTopic> {
    let mut out = Vec::new();
    let _ = r.for_each(KIND_TOPIC, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<TopicBody>()
        {
            out.push((e.id, b));
        }
        true
    });
    out.into_iter()
        .filter_map(|(id, body)| {
            let units: Vec<Id> = body
                .units
                .iter()
                .filter(|u| m.units.get(u).is_some_and(|b| !b.private))
                .copied()
                .collect();
            if units.is_empty() {
                return None;
            }
            let title = titles_enabled(inner)
                .then(|| chosen_title(r, id))
                .flatten()
                .and_then(|(_, t)| screened_title(m, &t).map(|s| (s, t.output.picks.clone())));
            Some(LiveTopic {
                id,
                body,
                units,
                title,
            })
        })
        .collect()
}

fn derived(id: Id, body: &UnitBody) -> DerivedUnit {
    DerivedUnit {
        id,
        body: body.clone(),
        private_by: None,
    }
}

fn entry(m: &Material, t: &LiveTopic) -> TopicEntry {
    let core = t
        .body
        .core
        .iter()
        .find_map(|u| m.units.get(u).filter(|b| !b.private).map(|b| (*u, b)))
        .map(|(u, b)| {
            let r = unit_ref(&derived(u, b));
            (r.entity, r.aspect)
        });
    let sessions = t.body.sessions as usize;
    TopicEntry {
        id: t.id,
        title: t.title.as_ref().map(|(s, _)| s.clone()),
        core,
        from: t.body.from.clone(),
        to: t.body.to.clone(),
        units: t.units.len(),
        sessions,
    }
}

/// 目次の順 (最後の活動の新しい順: 群の期間の終わり (`to`) の新しい順、無い群は後ろ、同じなら群の ID の順)。
fn toc_order(a: &TopicEntry, b: &TopicEntry) -> std::cmp::Ordering {
    match (&a.to, &b.to) {
        (Some(x), Some(y)) => y.cmp(x),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
    .then(a.id.cmp(&b.id))
}

/// `/memory` の頭の予定・最近の話題・目次 (07 §3)。v0.6 の根でなければ `None`。
pub(crate) fn outline(inner: &Inner, r: &ReadTxn<'_>) -> Option<MemoryOutline> {
    if !inner.store.is_v06_root() {
        return None;
    }
    let m = material(inner, r)?;
    let today = today(inner);
    let mut planned: Vec<(Option<String>, Id)> = m
        .units
        .iter()
        .filter(|(_, b)| !b.private && b.tense == UnitTense::Planned)
        .map(|(id, b)| (order_of(b), *id))
        .filter(|(d, _)| d.as_ref().is_none_or(|d| *d >= today))
        .collect();
    planned.sort_by(|a, b| match (&a.0, &b.0) {
        (Some(x), Some(y)) => x.cmp(y).then(a.1.cmp(&b.1)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.1.cmp(&b.1),
    });
    let schedule_more = planned.len().saturating_sub(SCHEDULE_MAX);
    let schedule = planned
        .into_iter()
        .take(SCHEDULE_MAX)
        .filter_map(|(_, id)| m.units.get(&id).map(|b| unit_ref(&derived(id, b))))
        .collect();
    let topics = if enabled(inner) {
        let mut topics: Vec<TopicEntry> = live_topics(inner, r, &m)
            .iter()
            .map(|t| entry(&m, t))
            .collect();
        topics.sort_by(toc_order);
        let since = days_ago(inner, RECENT_DAYS);
        let recent = topics
            .iter()
            .enumerate()
            .filter(|(_, t)| t.to.as_ref().is_some_and(|d| *d >= since))
            .map(|(i, _)| i)
            .take(RECENT_MAX)
            .collect();
        OutlineTopics::Listed { topics, recent }
    } else {
        OutlineTopics::Off
    };
    Some(MemoryOutline {
        schedule,
        schedule_more,
        topics,
    })
}

/// 単位の 1 行 (07 §3)。
fn line(
    r: &ReadTxn<'_>,
    titles: &mut HashMap<Id, Option<String>>,
    id: Id,
    b: &UnitBody,
) -> UnitLine {
    let key = unit_ref(&derived(id, b));
    let mut sessions: Vec<String> = Vec::new();
    let mut seen: BTreeSet<Id> = BTreeSet::new();
    for a in &b.anchors {
        let session = match r.get(KIND_TURN, a.turn) {
            Ok(Some(Read::Ok(e))) => e.body_as::<TurnBody>().ok().map(|t| t.session),
            _ => None,
        };
        let Some(s) = session else { continue };
        if !seen.insert(s) {
            continue;
        }
        let title = titles
            .entry(s)
            .or_insert_with(|| match r.get(KIND_SESSION, s) {
                Ok(Some(Read::Ok(e))) => e.body_as::<SessionBody>().ok().map(|x| x.title),
                _ => None,
            })
            .clone();
        if let Some(t) = title {
            sessions.push(t);
        }
    }
    UnitLine {
        ended_at: (key.state == Some(UnitStatus::Superseded))
            .then(|| b.state_at.map(evorag_types::Timestamp::from_millis))
            .flatten(),
        key,
        value: b.value.clone(),
        when: unit_date(b),
        private: b.private,
        pinned: b.pinned,
        sessions,
    }
}

/// 時系列の並び (04 §5.7): (並びの日付, 層 (`episode` → `world`), entity, 属性, 単位の ID)。
fn timeline_order(a: &(String, Id, &UnitBody), b: &(String, Id, &UnitBody)) -> std::cmp::Ordering {
    let layer = |x: &UnitBody| u8::from(x.layer == UnitLayer::World);
    a.0.cmp(&b.0)
        .then(layer(a.2).cmp(&layer(b.2)))
        .then(a.2.entity.cmp(&b.2.entity))
        .then(a.2.aspect.cmp(&b.2.aspect))
        .then(a.1.cmp(&b.1))
}

/// 利用者本人を指す打ち方 (07 §3 の entity の名前。単位の一覧の「あなた」/"you" と、`self`)。
const SELF_NAMES: &[&str] = &["self", "user", "you", "あなた", "利用者"];

/// 打った entity の名前に合う entity (正規化した一致。無ければ前方一致)。
fn match_entities(m: &Material, typed: &str) -> Vec<String> {
    let norm = evorag_memory::normalize_v1(typed.trim());
    if SELF_NAMES
        .iter()
        .any(|n| evorag_memory::normalize_v1(n) == norm)
    {
        return vec!["self".to_owned()];
    }
    let all: BTreeSet<&str> = m
        .units
        .values()
        .filter(|b| !b.private)
        .map(|b| b.entity.as_str())
        .collect();
    if all.contains(norm.as_str()) {
        return vec![norm];
    }
    if norm.is_empty() {
        return Vec::new();
    }
    all.into_iter()
        .filter(|e| *e != "self" && e.starts_with(norm.as_str()))
        .map(str::to_owned)
        .collect()
}

/// 時系列で並べる単位を選ぶ (単位の ID と本体)。
type UnitFilter = dyn Fn(Id, &UnitBody) -> bool;

/// 時系列 (`/memory timeline`、04 §5.7・07 §3)。private の単位は並べず、日付の無い単位の数にも入れない (04 §5.7 の
/// 「時系列」と §7.9 の合格条件)。
pub(crate) fn timeline_view(inner: &Inner, r: &ReadTxn<'_>, scope: &TimelineScope) -> Timeline {
    let Some(m) = material(inner, r) else {
        return Timeline::Unavailable;
    };
    let filter: Box<UnitFilter> = match scope {
        TimelineScope::All => Box::new(|_, _| true),
        TimelineScope::Entity(typed) => {
            let found = match_entities(&m, typed);
            match found.len() {
                0 => return Timeline::NoEntity,
                1 => {
                    let e = found[0].clone();
                    Box::new(move |_, b: &UnitBody| b.entity == e)
                }
                _ => {
                    return Timeline::Candidates(
                        found
                            .into_iter()
                            .map(|e| {
                                if e == "self" {
                                    UnitSubject::User
                                } else {
                                    UnitSubject::Named(e)
                                }
                            })
                            .collect(),
                    );
                }
            }
        }
        TimelineScope::Topic(t) => {
            if !enabled(inner) {
                return Timeline::OrganizeOff;
            }
            let Ok(Some(Read::Ok(e))) = r.get(KIND_TOPIC, *t) else {
                return Timeline::NoTopic;
            };
            let Ok(body) = e.body_as::<TopicBody>() else {
                return Timeline::NoTopic;
            };
            let set: BTreeSet<Id> = body.units.into_iter().collect();
            Box::new(move |id, b: &UnitBody| set.contains(&id) && !b.private)
        }
    };
    let mut dated: Vec<(String, Id, &UnitBody)> = Vec::new();
    let mut undated = 0usize;
    for (id, b) in &m.units {
        if b.private || !filter(*id, b) {
            continue;
        }
        match order_of(b) {
            Some(d) => dated.push((d, *id, b)),
            None => undated += 1,
        }
    }
    dated.sort_by(timeline_order);
    let more = dated.len().saturating_sub(TIMELINE_MAX);
    let mut titles = HashMap::new();
    let rows = dated
        .into_iter()
        .take(TIMELINE_MAX)
        .map(|(_, id, b)| line(r, &mut titles, id, b))
        .collect();
    Timeline::Rows {
        rows,
        undated,
        more,
    }
}

/// 話題の群を開く (`/memory topic`、07 §3): 見出しの LLM が選んだ代表の単位を先に、残りを日付の順に (日付の無い
/// 単位は後ろ、同じなら単位の ID の順)。整理を切っている・群が無いときは `None`。
pub(crate) fn topic_view(inner: &Inner, r: &ReadTxn<'_>, id: Id) -> Option<TopicView> {
    if !enabled(inner) {
        return None;
    }
    let m = material(inner, r)?;
    let t = live_topics(inner, r, &m).into_iter().find(|t| t.id == id)?;
    let picks: Vec<Id> = t
        .title
        .as_ref()
        .map(|(_, p)| p.iter().filter(|u| t.units.contains(u)).copied().collect())
        .unwrap_or_default();
    let mut rest: Vec<(Option<String>, Id)> = t
        .units
        .iter()
        .filter(|u| !picks.contains(u))
        .filter_map(|u| m.units.get(u).map(|b| (order_of(b), *u)))
        .collect();
    rest.sort_by(|a, b| match (&a.0, &b.0) {
        (Some(x), Some(y)) => x.cmp(y).then(a.1.cmp(&b.1)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.1.cmp(&b.1),
    });
    let mut titles = HashMap::new();
    let mut rows = |ids: &mut dyn Iterator<Item = Id>| -> Vec<UnitLine> {
        ids.filter_map(|u| m.units.get(&u).map(|b| line(r, &mut titles, u, b)))
            .collect()
    };
    let picks = rows(&mut picks.into_iter());
    let rest = rows(&mut rest.into_iter().map(|(_, u)| u));
    Some(TopicView {
        entry: entry(&m, &t),
        picks,
        rest,
    })
}

// ---------------------------------------------------------------------------------------------------------------
// 列挙の候補 (05 §3.9 の 2 の 4・5)
// ---------------------------------------------------------------------------------------------------------------

/// 単位の並びの日付の近さ (`base` の日付からの日数の差。日付が無ければ最も遠い)。
fn distance(base: Option<&str>, b: &UnitBody) -> i64 {
    let day = |s: &str| -> Option<i64> {
        let y: i64 = s.get(..4)?.parse().ok()?;
        let m: i64 = s.get(5..7)?.parse().ok()?;
        let d: i64 = s.get(8..10)?.parse().ok()?;
        Some(y * 372 + m * 31 + d)
    };
    match (base.and_then(day), order_of(b).as_deref().and_then(day)) {
        (Some(x), Some(y)) => (x - y).abs(),
        _ => i64::MAX,
    }
}

fn read_unit(r: &ReadTxn<'_>, id: Id) -> Option<UnitBody> {
    match r.get(KIND_UNIT, id) {
        Ok(Some(Read::Ok(e))) => e.body_as::<UnitBody>().ok().filter(|b| !b.private),
        _ => None,
    }
}

fn lookup_ids(r: &ReadTxn<'_>, kind: &str, field: &str, range: &LookupRange<'_>) -> Vec<Id> {
    r.lookup(kind, field, range, false, None)
        .map(|v| v.into_iter().map(|e| e.id).collect())
        .unwrap_or_default()
}

/// 決定論のつながり (04 §5.7、05 §3.9 の 2 の 4): `seeds` (1. の上位 10 件) から、同じ entity (`self` を除く)・同じ
/// 日付 (`when` の `from` が同じ日)・同じ区切り (根拠のターンが同じ区切り) の単位を副索引で引く。種類ごとに 10 件、
/// 合わせて 30 件まで (並びの日付の近い順、同じなら単位の ID の順。`seeds` と重ねない)。private の単位は入れない。
pub(crate) fn links(r: &ReadTxn<'_>, seeds: &[Id]) -> Vec<Id> {
    let seed_set: BTreeSet<Id> = seeds.iter().copied().collect();
    let bodies: Vec<(Id, UnitBody)> = seeds
        .iter()
        .filter_map(|id| read_unit(r, *id).map(|b| (*id, b)))
        .collect();
    let base = bodies.first().and_then(|(_, b)| order_of(b));
    let mut kinds: [BTreeSet<Id>; 3] = Default::default();
    for (_, b) in &bodies {
        if b.entity != "self" {
            let prefix = format!("{}\u{0}", b.entity);
            kinds[0].extend(lookup_ids(
                r,
                KIND_UNIT,
                evorag_memory::LOOKUP_UNIT_EA,
                &LookupRange::StrPrefix(&prefix),
            ));
        }
        if let Some(d) = b
            .when
            .as_ref()
            .and_then(|w| w.from.as_deref())
            .filter(|d| d.len() == 10)
        {
            kinds[1].extend(lookup_ids(
                r,
                KIND_UNIT,
                evorag_memory::LOOKUP_UNIT_DATE,
                &LookupRange::Eq(Part::Str(d)),
            ));
        }
        let mut segs: BTreeSet<Id> = BTreeSet::new();
        for a in &b.anchors {
            segs.extend(
                r.links_to(a.turn, evorag_memory::REL_SEGMENT_TURN)
                    .map(|v| v.into_iter().map(|(s, _)| s).collect::<Vec<_>>())
                    .unwrap_or_default(),
            );
        }
        for s in segs {
            if let Ok(Some(Read::Ok(e))) = r.get(KIND_SEGMENT, s)
                && let Ok(sb) = e.body_as::<SegmentBody>()
            {
                for p in &sb.pairs {
                    kinds[2].extend(lookup_ids(
                        r,
                        KIND_UNIT,
                        evorag_memory::LOOKUP_UNIT_SRC,
                        &LookupRange::Eq(Part::Id(*p)),
                    ));
                }
            }
        }
    }
    let mut out: Vec<Id> = Vec::new();
    for ids in kinds {
        let mut cands: Vec<(i64, Id)> = ids
            .into_iter()
            .filter(|id| !seed_set.contains(id) && !out.contains(id))
            .filter_map(|id| read_unit(r, id).map(|b| (distance(base.as_deref(), &b), id)))
            .collect();
        cands.sort_unstable();
        out.extend(cands.into_iter().take(LINKS_PER_KIND).map(|(_, id)| id));
    }
    out.truncate(LINKS_MAX);
    out
}

/// 話題の群 (05 §3.9 の 2 の 5): `seeds` (1. の上位 10 件) が属する群の単位 (群ごとに 30 件、合わせて 50 件まで。
/// 群は ID の順、群の中は並びの日付の近い順、同じなら単位の ID の順)。private の単位は入れない。
pub(crate) fn topic_units(r: &ReadTxn<'_>, seeds: &[Id]) -> Vec<Id> {
    let seed_set: BTreeSet<Id> = seeds.iter().copied().collect();
    let base = seeds
        .first()
        .and_then(|id| read_unit(r, *id))
        .and_then(|b| order_of(&b));
    let mut topics: BTreeSet<Id> = BTreeSet::new();
    for s in seeds {
        topics.extend(lookup_ids(
            r,
            KIND_TOPIC,
            evorag_memory::LOOKUP_TOPIC_UNIT,
            &LookupRange::Eq(Part::Id(*s)),
        ));
    }
    let mut out: Vec<Id> = Vec::new();
    for t in topics {
        let Ok(Some(Read::Ok(e))) = r.get(KIND_TOPIC, t) else {
            continue;
        };
        let Ok(body) = e.body_as::<TopicBody>() else {
            continue;
        };
        let mut cands: Vec<(i64, Id)> = body
            .units
            .into_iter()
            .filter(|id| !seed_set.contains(id) && !out.contains(id))
            .filter_map(|id| read_unit(r, id).map(|b| (distance(base.as_deref(), &b), id)))
            .collect();
        cands.sort_unstable();
        out.extend(
            cands
                .into_iter()
                .take(TOPIC_UNITS_PER_TOPIC)
                .map(|(_, id)| id),
        );
        if out.len() >= TOPIC_UNITS_MAX {
            break;
        }
    }
    out.truncate(TOPIC_UNITS_MAX);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(layer: &str, entity: &str, aspect: &str, from: Option<&str>) -> UnitBody {
        serde_json::from_value(serde_json::json!({
            "layer": layer, "entity": entity, "aspect": aspect, "free": true, "value": "v",
            "vk": "00", "norm": 1,
            "when": from.map(|f| serde_json::json!({"from": f, "to": f, "basis": "stated"})),
            "tense": "past", "state": if layer == "world" { Some("live") } else { None },
            "against": null, "by": null, "state_at": null, "private": false, "anchors": []
        }))
        .expect("a unit body")
    }

    /// 時系列の並び (並びの日付, 層, entity, 属性, 単位の ID) は全順序なので、単位を読む順 (到着の順) をどう乱しても
    /// 同じ並びになる。同じ日付は `episode` が先、次に entity・属性・ID の順。
    ///
    /// verifies: AC-FR-321-1, 04 §5.7 (時系列の並び)
    #[test]
    fn the_timeline_order_does_not_depend_on_the_arrival_order() {
        let id = |n: u8| Id::from_bytes([n; 16]);
        let bodies = [
            (id(9), unit("episode", "self", "旅", Some("2026-03"))),
            (id(1), unit("world", "self", "住まい", Some("2026-03-01"))),
            (id(5), unit("episode", "太郎", "登山", Some("2026-03-01"))),
            (id(4), unit("episode", "self", "登山", Some("2026-03-01"))),
            (id(3), unit("episode", "self", "登山", Some("2026-03-01"))),
            (id(7), unit("episode", "self", "買い物", Some("2026-03-01"))),
            (id(2), unit("episode", "self", "旅", Some("2026"))),
            (id(8), unit("episode", "花子", "料理", Some("2026-04-10"))),
        ];
        let rows = |order: &[usize]| -> Vec<Id> {
            let mut v: Vec<(String, Id, &UnitBody)> = order
                .iter()
                .map(|i| {
                    let (id, b) = &bodies[*i];
                    (order_of(b).expect("dated"), *id, b)
                })
                .collect();
            v.sort_by(timeline_order);
            v.into_iter().map(|(_, id, _)| id).collect()
        };
        let base: Vec<usize> = (0..bodies.len()).collect();
        let want = rows(&base);
        // 2026 (年だけ) は 2026-01-01、2026-03 は 2026-03-01 として並ぶ。同じ日付では episode が world より先、
        // entity は「self」が「太郎」より先、属性 (旅・登山・買い物) はバイト列の順、最後に ID の順。
        assert_eq!(
            want,
            [id(2), id(9), id(3), id(4), id(7), id(5), id(1), id(8)]
        );
        let mut x: u64 = 0x2545_f491_4f6c_dd1d;
        for _ in 0..50 {
            let mut order = base.clone();
            for i in (1..order.len()).rev() {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let j = usize::try_from(x % (i as u64 + 1)).expect("small");
                order.swap(i, j);
            }
            assert_eq!(rows(&order), want, "{order:?}");
        }
    }
}
