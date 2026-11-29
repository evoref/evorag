//! 出典の無い派生の記録の突き合わせ (03 §4.2 の規則 12、04 §7)。
//!
//! 古い版 (v0.1.2 など) は、新しい版の種類 (チャンク・ノート・埋め込み・想起への操作・訂正・事実) を知らない
//! ので、セッションを消しても、それらを消さない。起動時に、出典の無くなったものを DB と索引から消し、退避からも
//! 除く job (03 §7.3) を同じ依頼で書く。出典の無いチャンクは `sync_chunks` が先に消す (その ID を受け取る)。
//! 事実は、出典のターンの一部が無ければその出典を外し、すべて無ければ消す (04 §5.3 の「出典の無い事実の
//! 掃除」。セッションの削除と同じ書き込みの入口 `drop_turns` を通す)。

use std::collections::HashSet;
use std::sync::Arc;

use evorag_memory::{
    KIND_CHUNK, KIND_CORRECTION, KIND_NOTE, KIND_PROPOSAL, KIND_RECALL_FEEDBACK, KIND_SEGMENT,
    KIND_SESSION, KIND_TURN, LedgerRead, NoteBody, RecallFeedbackBody, SegmentBody, read_ledger,
};
use evorag_store::key::OwnedPart;
use evorag_store::{LookupRange, Read, Store, WriteOp};
use evorag_types::{Id, IdGen, Timestamp};

use crate::Inner;

#[derive(Default)]
struct Plan {
    notes: Vec<Id>,
    embeddings: Vec<Id>,
    feedback: Vec<Id>,
    corrections: Vec<Id>,
    /// 出典のセッションか往復のターンが無い区切りと、出典のターンが無い台帳 (v0.5 の根、04 §5.2.1 の「台帳を
    /// 消すとき」)。
    segments: Vec<evorag_store::Envelope>,
    ledgers: Vec<evorag_store::Envelope>,
    /// 事実の書き込み (出典を外す・消す)。何も変えなければ `None`。
    facts: Option<evorag_memory::SourcesDropped>,
    /// 根拠のターンが無い単位がある (v0.5 の根)。単位は 1 件ずつ消さず、導出の指紋を消して全件を導き直す
    /// (03 §4.2 の規則 12)。単位の副索引を読めなかったときも、導き直す側に倒す。
    units: bool,
    /// 根拠のターン (副索引 `src`) が DB に無い単位の数 (`doctor --deep` が数える、03 §10.1)。
    sourceless_units: usize,
    /// 記録の無い単位を指す副索引の項目 (項目, 値, 単位の ID)。消す。
    unit_lookups: Vec<StaleLookup>,
}

/// 記録の無い単位を指す副索引の項目 (項目, 値, 単位の ID)。
type StaleLookup = (&'static str, OwnedPart, Id);

fn ids_of(r: &evorag_store::ReadTxn<'_>, kind: &str) -> Option<HashSet<Id>> {
    let mut out = HashSet::new();
    r.for_each(kind, |x| {
        out.insert(match x {
            Read::Ok(e) => e.id,
            Read::Corrupt { id, .. } | Read::Newer { id, .. } => id,
        });
        true
    })
    .ok()?;
    Some(out)
}

fn plan(store: &Store, ids: &dyn IdGen, now: Timestamp) -> Option<Plan> {
    let r = store.read().ok()?;
    let turns = ids_of(&r, KIND_TURN)?;
    let sessions = ids_of(&r, KIND_SESSION)?;
    let chunks = ids_of(&r, KIND_CHUNK)?;
    let mut p = Plan::default();
    let mut notes = HashSet::new();
    r.for_each(KIND_NOTE, |x| {
        if let Read::Ok(e) = x
            && let Ok(n) = e.body_as::<NoteBody>()
        {
            // 出典が欠けた・改訂の番号が今と合わない (伏せ字の前の本文から作った) ノートも消す (04 §7.7 の 1・4)。
            if sessions.contains(&n.session) && evorag_memory::note_is_current(&r, &n) {
                notes.insert(e.id);
            } else {
                p.notes.push(e.id);
            }
        }
        true
    })
    .ok()?;
    r.for_each(KIND_RECALL_FEEDBACK, |x| {
        if let Read::Ok(e) = x
            && let Ok(f) = e.body_as::<RecallFeedbackBody>()
            && (!turns.contains(&f.answer) || !turns.contains(&f.target))
        {
            p.feedback.push(e.id);
        }
        true
    })
    .ok()?;
    // 訂正は、出典のターン (候補の発話と直前の応答) がすべて無くなったら消す (04 §5.3 の「出典の無い事実の掃除」)。
    r.for_each(KIND_CORRECTION, |x| {
        if let Read::Ok(e) = x
            && let Some((turn, previous)) = evorag_memory::correction_sources(&e)
            && !turns.contains(&turn)
            && previous.is_none_or(|p| !turns.contains(&p))
        {
            p.corrections.push(e.id);
        }
        true
    })
    .ok()?;
    // 区切りは、セッションか往復のターンがすべて無ければ消す。台帳は、出典のターン (`sentences`・`refs`・`corr`・
    // `through`) がすべて無ければ消す (区切りの記録を失った台帳は、区切りを戻すのに使うので残す、04 §2)。
    let (segments, ledgers) = sourceless_segments_and_ledgers(&r, &sessions, &turns)?;
    // 埋め込みは、対象 (チャンク・ノート・台帳・単位) が無いか消すものなら消す (区切りの鍵の埋め込みは台帳を、単位の
    // 鍵の埋め込みは単位を指す、04 §5.5)。v0.4 の形式の根には台帳の種類が無い。v0.5 の根で台帳を読めなければ、何も消さない (台帳の集合を空と
    // みなして、有効な埋め込みを消さないため)。
    let gone: HashSet<Id> = ledgers.iter().map(|e| e.id).collect();
    let all_ledgers = if store.is_v05_root() {
        ids_of(&r, KIND_PROPOSAL)?
    } else {
        HashSet::new()
    };
    let kept_ledgers: HashSet<Id> = all_ledgers
        .into_iter()
        .filter(|id| !gone.contains(id))
        .collect();
    // 単位の鍵の埋め込みは単位を指す (04 §5.5)。記録のある単位を指すものは残す (単位が private になっても残す)。
    let units = if store.is_v05_root() {
        ids_of(&r, evorag_memory::KIND_UNIT)?
    } else {
        HashSet::new()
    };
    for (id, b) in evorag_memory::embedding_bodies(&r).ok()? {
        if !chunks.contains(&b.target)
            && !notes.contains(&b.target)
            && !kept_ledgers.contains(&b.target)
            && !(b.unit == evorag_memory::UNIT_UNIT_KEY && units.contains(&b.target))
        {
            p.embeddings.push(id);
        }
    }
    // 単位は根拠のターン (副索引 `src`) で見る。区切りか台帳を消すときも、単位を導き直す。記録の無い単位を指す
    // 副索引の項目は消す (読めない単位を消したときの残り。残すと、出典の判定が毎回当たる)。
    if store.is_v05_root() {
        p.units = !segments.is_empty() || !ledgers.is_empty();
        match unit_lookups(&r, &turns) {
            Some((missing_turn, stale)) => {
                p.units |= !missing_turn.is_empty();
                p.sourceless_units = missing_turn.len();
                p.unit_lookups = stale;
            }
            None => p.units = true,
        }
    }
    p.segments = segments;
    p.ledgers = ledgers;
    // 事実は、出典のターンの記録が DB に無ければ、その出典を外す (03 §4.2 の規則 12 の「見つけ方」)。
    // 読めなければ、事実は次の起動で突き合わせる (ほかの派生の記録の掃除は止めない)。
    if let Ok(facts) = evorag_memory::drop_turns(&r, &|t| !turns.contains(&t), ids, now)
        && !facts.ops.is_empty()
    {
        p.facts = Some(facts);
    }
    Some(p)
}

/// 単位の副索引を見る: DB に無いターンを根拠に持つ、記録のある単位 (1 つ目) と、記録の無い単位を指す項目
/// (2 つ目)。読めなければ `None`。
fn unit_lookups(
    r: &evorag_store::ReadTxn<'_>,
    turns: &HashSet<Id>,
) -> Option<(HashSet<Id>, Vec<StaleLookup>)> {
    let units = ids_of(r, evorag_memory::KIND_UNIT)?;
    let all = LookupRange::Between {
        from: None,
        to: None,
    };
    let mut missing_turn = HashSet::new();
    let mut stale = Vec::new();
    for field in [
        evorag_memory::LOOKUP_UNIT_SRC,
        evorag_memory::LOOKUP_UNIT_EA,
        evorag_memory::LOOKUP_UNIT_VK,
        evorag_memory::LOOKUP_UNIT_DATE,
    ] {
        for e in r
            .lookup(evorag_memory::KIND_UNIT, field, &all, false, None)
            .ok()?
        {
            if !units.contains(&e.id) {
                stale.push((field, e.value, e.id));
            } else if field == evorag_memory::LOOKUP_UNIT_SRC
                && matches!(e.value, OwnedPart::Id(t) if !turns.contains(&t))
            {
                missing_turn.insert(e.id);
            }
        }
    }
    Some((missing_turn, stale))
}

/// 出典の無い派生の記録を数える (`doctor --deep` の記録の整合、03 §10.1)。起動のたびの突き合わせと同じ見つけ方
/// (`plan`) で、チャンクだけは `sync_chunks` の見つけ方 (本体の出典のターンが DB に無い) で数える。何も書かない。
/// 読めなければ `None`。
pub(crate) fn sourceless(store: &Store) -> Option<crate::deep::Sourceless> {
    let p = plan(store, &**store.ids(), store.clock().now())?;
    let r = store.read().ok()?;
    let turns = ids_of(&r, KIND_TURN)?;
    let mut chunks = 0usize;
    r.for_each(KIND_CHUNK, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<evorag_memory::ChunkBody>()
            && !turns.contains(&b.turn)
        {
            chunks += 1;
        }
        true
    })
    .ok()?;
    Some(crate::deep::Sourceless {
        chunks,
        embeddings: p.embeddings.len(),
        feedback: p.feedback.len(),
        segments: p.segments.len(),
        ledgers: p.ledgers.len(),
        units: p.sourceless_units,
    })
}

/// 出典の無い区切りと台帳。
fn sourceless_segments_and_ledgers(
    r: &evorag_store::ReadTxn<'_>,
    sessions: &HashSet<Id>,
    turns: &HashSet<Id>,
) -> Option<(Vec<evorag_store::Envelope>, Vec<evorag_store::Envelope>)> {
    let mut segments = Vec::new();
    r.for_each(KIND_SEGMENT, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<SegmentBody>()
            && (!sessions.contains(&b.session) || b.pairs.iter().all(|t| !turns.contains(t)))
        {
            segments.push(e);
        }
        true
    })
    .ok()?;
    let mut ledgers = Vec::new();
    r.for_each(KIND_PROPOSAL, |x| {
        if let Read::Ok(e) = x
            && let Some(LedgerRead::Segment(b)) = read_ledger(&e)
        {
            let sources: Vec<Id> = b
                .sources()
                .into_iter()
                .map(|s| s.turn)
                .chain(b.inputs.corr.iter().map(|c| c.turn))
                .chain(b.inputs.through.map(|t| t.turn))
                .collect();
            if !sources.is_empty() && sources.iter().all(|t| !turns.contains(t)) {
                ledgers.push(e);
            }
        }
        true
    })
    .ok()?;
    Some((segments, ledgers))
}

/// 突き合わせる。`gone_chunks` は `sync_chunks` が消したチャンク (退避からも除く)。
pub(crate) async fn reconcile(inner: &Arc<Inner>, gone_chunks: Vec<Id>) {
    let _lock = inner.index_lock.lock().await;
    // 事実を読んでから書き終えるまで、事実を書く経路のロックを持つ (04 §5.2.1。鍵の順は index_lock →
    // facts_lock)。
    let _facts = inner.facts_lock.lock().await;
    let store = inner.store.clone();
    let ids = inner.ids.clone();
    let now = inner.clock.now();
    let Ok(Some(mut p)) = tokio::task::spawn_blocking(move || plan(&store, &*ids, now)).await
    else {
        return;
    };
    if gone_chunks.is_empty()
        && p.notes.is_empty()
        && p.embeddings.is_empty()
        && p.feedback.is_empty()
        && p.corrections.is_empty()
        && p.segments.is_empty()
        && p.ledgers.is_empty()
        && p.facts.is_none()
        && !p.units
        && p.unit_lookups.is_empty()
    {
        return;
    }
    // 事実を書き換えたら (出典を外した・消した・private の写しを計算し直した)、表を作り直させる。
    let facts_changed = p.facts.is_some();
    let facts = p.facts.take().unwrap_or_default();
    let w = crate::writes(inner);
    let mut ops = Vec::new();
    for e in &p.embeddings {
        ops.extend(w.delete_embedding(*e));
    }
    for n in &p.notes {
        ops.push(WriteOp::Delete {
            kind: KIND_NOTE.into(),
            id: *n,
        });
        ops.push(WriteOp::DeleteLinksOf(*n));
    }
    for c in &p.corrections {
        ops.push(WriteOp::Delete {
            kind: KIND_CORRECTION.into(),
            id: *c,
        });
        ops.push(WriteOp::DeleteLinksOf(*c));
    }
    for e in p.segments.iter().chain(&p.ledgers) {
        ops.extend(evorag_memory::delete_segment_or_ledger(e));
    }
    if p.units {
        ops.push(WriteOp::SetDeriveFingerprint(None));
    }
    for (field, value, id) in &p.unit_lookups {
        ops.push(WriteOp::DeleteLookup {
            kind: evorag_memory::KIND_UNIT.into(),
            field: (*field).into(),
            value: value.clone(),
            id: *id,
        });
    }
    for f in &p.feedback {
        // 想起への操作はジャーナルにも書く種類なので、消したこともジャーナルに残る。
        ops.extend(w.delete_feedback(*f));
    }
    // ジャーナルに書く種類を消したら、次の起動で compact して跡を除く (03 §3.1.1。派生の記録だけの削除では
    // 立てない)。
    if !p.feedback.is_empty() {
        ops.push(WriteOp::SetCompactPending);
    }
    // 消した事実 (同じ値に合わせて消した矛盾の値も含む) は、操作の列から求める。
    let gone_facts = evorag_memory::deleted_ids(&facts.ops);
    ops.extend(facts.ops);
    let mut purge: Vec<Id> = gone_chunks.clone();
    purge.extend(
        p.notes
            .iter()
            .chain(&p.embeddings)
            .chain(&p.feedback)
            .chain(&p.corrections)
            .chain(p.segments.iter().map(|e| &e.id))
            .chain(p.ledgers.iter().map(|e| &e.id))
            .chain(&gone_facts),
    );
    let purge_ids = purge.clone();
    if !purge.is_empty() {
        let Ok((_, job)) = evorag_memory::purge_job(&w, purge) else {
            return;
        };
        ops.push(job);
    }
    tracing::info!(
        chunks = gone_chunks.len(),
        notes = p.notes.len(),
        embeddings = p.embeddings.len(),
        feedback = p.feedback.len(),
        corrections = p.corrections.len(),
        segments = p.segments.len(),
        ledgers = p.ledgers.len(),
        facts_deleted = gone_facts.len(),
        facts_trimmed = facts.dropped.trimmed,
        units_rederived = p.units,
        unit_lookups = p.unit_lookups.len(),
        "orphaned derived records removed"
    );
    if crate::write(inner, ops).await.is_err() {
        return;
    }
    // 今と前の世代のすべての索引から除く (ノートの鍵と、消した事実の検索の鍵を含む。ID は事実の ID、04 §5.5)。
    // 除けなかった分は、この後の整理の job (起動時) が続ける (04 §7.7 の 2)。
    let gone: HashSet<Id> = purge_ids.into_iter().collect();
    let worker = inner.clone();
    let _ = tokio::task::spawn_blocking(move || crate::remove_from_indexes(&worker, &gone)).await;
    if facts_changed {
        // 表を作り直し、鍵の残りを次の sleep-time の手順で合わせる (04 §5.4・§5.5)。
        crate::fact_table::invalidate(inner);
    }
}
