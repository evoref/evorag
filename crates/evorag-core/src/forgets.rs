//! 忘れるの当て直し・退避の写し直しと、忘れるの指示と合わないターン (04 §7.2・§7.7、03 §4.2 の規則 12・
//! §6・§7.3)。
//!
//! - 起動時 ([`startup`]): 書き手を作った後、照会と命令を受け付ける前に当て直す (`Core::start` は、これを終えて
//!   から `Core` を返すので、照会と命令はその後にしか届かない)。`meta` の `forget.recheck` (前回書いた版が 0.3.0
//!   より古いデータ根を開いた、restore の後、03 §4.2 の規則 12) が立っていれば、すべての忘れるの指示の
//!   `forget_backups` の job を書き、当て直しを済ませてから印を消す。
//! - 当て直し ([`recheck`]): 索引の鍵 → 事実を書く経路のロックの順に取り、DB の層 ([`replay_forgets`]) を当てて
//!   書き、消した ID を索引から除き、ジャーナルの層 ([`journal_cuts`]) を書き直す。書き直しの入れ替えに失敗したら
//!   (Windows でほかのプロセスが開いている)、sleep-time のほかの手順の前に試し直す (`Step::Forget`)。
//! - 単位の忘れるの後 ([`after_unit_forget`]): 索引から除き、キャッシュを捨て、退避の写し直しを始める
//!   (`/forget` の実行は `ledgers/forget.rs`・`unit_ops.rs`)。
//! - 退避 ([`run_backup_jobs`]): 残っている `forget_backups` の job をまとめて 1 回の写し直しにし、すべての退避を
//!   写し終えたら job を消す。
//! - 合わないターン ([`check_turn`]): 本文が忘れるの指示と合わないターンは、想起・候補の帯・裏の LLM の呼び出し・
//!   書き出しから除き、状態の行と `doctor` に示す。

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use evorag_memory::{
    ChunkBody, CorrectionBody, EmbeddingBody, FactBody, FactDirectiveBody, ForgetEnv, ForgetKey,
    JOB_FORGET_BACKUPS, JobBody, KIND_CHUNK, KIND_CORRECTION, KIND_EMBEDDING, KIND_FACT, KIND_JOB,
    KIND_NOTE, KIND_TURN, NoteBody, OP_FORGET, TurnBody, TurnForgets, TurnRole, ValueKey,
    journal_cuts, redaction_marker, replay_forgets, turn_rev_checked,
};
use evorag_store::forget::{Redaction, TurnOutcome, apply_to_turn};
use evorag_store::recopy::{ForgetRecopy, RecopyView, TurnInCopy};
use evorag_store::{Envelope, Read, ReadTxn, WriteOp, WriteRequest, meta};
use evorag_types::Id;

use crate::Inner;

/// 忘れるの状態 (状態の行と sleep-time の手順)。
#[derive(Debug, Default)]
pub(crate) struct State {
    /// 忘れるの指示と合わないターン (04 §7.2 の DB の層)。
    mismatched: BTreeSet<Id>,
    /// ジャーナルの書き直しが済んでいない (04 §7.2、04 §7.8)。
    journal_pending: bool,
    /// sleep-time のほかの手順の前に、当て直しを確かめ直す。
    recheck: bool,
    /// 再び覚えない印の鍵が使えないので、鍵に頼る層 (印に当たる事実の取り消し、退避の写しの事実) を当てていない。
    key_missing: bool,
}

/// 忘れるの状態 (状態の行と、試験のため)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForgetStatus {
    /// 忘れるの指示と合わないターン (想起・候補の帯・裏の LLM の呼び出し・書き出しから除いている)。
    pub mismatched: Vec<Id>,
    /// ジャーナルに、伏せ字の前の行が残っている (書き直しの入れ替えに失敗した。sleep-time に試し直す)。
    pub journal_pending: bool,
    /// `memory.forget_key` が使えないので、忘れた値に当たる事実の取り消し (と退避の写しの事実) を当てていない
    /// (ほかの層は当てた、03 §3.1.1)。
    pub key_missing: bool,
}

fn state(inner: &Inner) -> std::sync::MutexGuard<'_, State> {
    inner.forget.lock().unwrap_or_else(|e| e.into_inner())
}

/// 今の状態。
pub(crate) fn status(inner: &Inner) -> ForgetStatus {
    let st = state(inner);
    ForgetStatus {
        mismatched: st.mismatched.iter().copied().collect(),
        journal_pending: st.journal_pending,
        key_missing: st.key_missing,
    }
}

/// sleep-time に当て直しを確かめ直すか。
pub(crate) fn needed(inner: &Inner) -> bool {
    state(inner).recheck
}

// ---------------------------------------------------------------------------------------------------------------
// 合わないターン
// ---------------------------------------------------------------------------------------------------------------

/// ターンの本文と、そのターンの忘れるの指示の突き合わせ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum TurnCheck {
    /// 指示がすべて当たっている (または指示が無い)。
    Current,
    /// 当て直しで伏せ字にできる (当て直しが済んでいない)。
    Pending,
    /// 合わない (本文が記録と合わない・先の指示が無い・指示の記録が正しくない・読めない)。
    Mismatched,
}

/// ターン `turn` を、そのターンの忘れるの指示 (`forgets`) と突き合わせる。`marker` は伏せ字の印。
pub(crate) fn check_turn(forgets: &TurnForgets, turn: &Envelope, marker: &str) -> TurnCheck {
    let Some(steps) = forgets.redactions(turn.id) else {
        return TurnCheck::Mismatched;
    };
    if !steps.is_empty() {
        match apply_to_turn(turn, &steps, marker) {
            TurnOutcome::Unchanged => {}
            TurnOutcome::Changed { .. } => return TurnCheck::Pending,
            TurnOutcome::NeedsEarlier | TurnOutcome::Mismatch => return TurnCheck::Mismatched,
        }
    }
    let (Some(rev), Ok(body)) = (turn_rev_checked(turn), turn.body_as::<TurnBody>()) else {
        // `[非表示]` の範囲だけのターンで本体を読めないものは、どの経路も読まないので数えない。
        return if steps.is_empty() {
            TurnCheck::Current
        } else {
            TurnCheck::Mismatched
        };
    };
    match forgets.marks(turn.id, &body.text, rev, marker) {
        Some(_) => TurnCheck::Current,
        None => TurnCheck::Mismatched,
    }
}

/// 忘れるの指示と合わない (と、当て直しが済んでいない) ターン。
fn unsettled_turns(r: &ReadTxn<'_>, marker: &str) -> Result<BTreeSet<Id>, String> {
    let forgets = TurnForgets::load(r).map_err(|e| e.to_string())?;
    let mut out = BTreeSet::new();
    for t in forgets.turns() {
        match r.get(KIND_TURN, t).map_err(|e| e.to_string())? {
            Some(Read::Ok(e)) => {
                if check_turn(&forgets, &e, marker) != TurnCheck::Current {
                    out.insert(t);
                }
            }
            Some(_) if forgets.has_redactions(t) => {
                out.insert(t);
            }
            _ => {}
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------------------------
// 起動時と sleep-time の当て直し
// ---------------------------------------------------------------------------------------------------------------

/// 起動時の当て直し (04 §7.2 の「起動の順」)。`Core::start` が、書き手を作った後、照会と命令を受け付ける前に
/// 呼ぶ。
pub(crate) async fn startup(inner: &Arc<Inner>) {
    let flagged = recreate_backup_jobs(inner).await;
    let outcome = recheck(inner).await;
    if outcome.changed {
        tracing::info!("forgets were replayed at startup");
    }
    // `forget.recheck` は、job を書き、忘れるの当て直しを `memory.forget_key` で済ませた後にだけ消す (03 §3.1.1)。
    // 鍵が使えない・当て直しを書けなかったときは残す (立っている間は書き出しを断る、03 §11)。
    if flagged && outcome.replayed_with_key {
        if let Err(e) = crate::write(inner, vec![WriteOp::ClearForgetRecheck]).await {
            tracing::warn!(error = %e, "the forget recheck flag could not be cleared");
        }
    } else if flagged {
        tracing::warn!("forgets are not fully replayed; the forget recheck flag is kept");
    }
    // sleep-time の前にも残りが無いかを確かめる (04 §7.2)。
    state(inner).recheck = true;
}

/// `meta` の `forget.recheck` が立っていれば (03 §4.2 の規則 12 の (1) と restore の後)、忘れるの指示の
/// `forget_backups` の job を書く (job の残っている指示には書き足さない。印が
/// 残って次の起動でまた呼ばれても、job を重ねないため)。印は消さない (当て直しの後に [`startup`] が消す)。
/// 印が立っていて、job を書けたときだけ真。
async fn recreate_backup_jobs(inner: &Arc<Inner>) -> bool {
    match inner.store.meta(meta::FORGET_RECHECK) {
        Ok(Some(v)) if v == meta::FORGET_RECHECK_SET => {}
        Ok(_) => return false,
        Err(e) => {
            tracing::warn!(error = %e, "the forget recheck flag could not be read");
            return false;
        }
    }
    let store = inner.store.clone();
    let ids = inner.ids.clone();
    let now = inner.clock.now();
    let planned = tokio::task::spawn_blocking(move || -> Result<Vec<WriteOp>, String> {
        let r = store.read().map_err(|e| e.to_string())?;
        let mut ops = Vec::new();
        let mut queued: BTreeSet<Id> = BTreeSet::new();
        r.for_each(KIND_JOB, |x| {
            if let Read::Ok(e) = x
                && let Ok(b) = e.body_as::<JobBody>()
                && b.task == JOB_FORGET_BACKUPS
                && let Some(d) = b.directive
            {
                queued.insert(d);
            }
            true
        })
        .map_err(|e| e.to_string())?;
        ops.extend(
            evorag_memory::forget_backups_for_all(&r, &*ids, now)
                .map_err(|e| e.to_string())?
                .into_iter()
                .filter(|op| match op {
                    WriteOp::Put(e) if e.kind == KIND_JOB => e
                        .body_as::<JobBody>()
                        .ok()
                        .and_then(|b| b.directive)
                        .is_none_or(|d| !queued.contains(&d)),
                    _ => true,
                }),
        );
        Ok(ops)
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r);
    match planned {
        Ok(ops) => match crate::write(inner, ops).await {
            Ok(()) => {
                crate::flag_cleanup(inner);
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "forget backup jobs could not be recreated");
                false
            }
        },
        Err(e) => {
            tracing::warn!(error = %e, "forget directives could not be read");
            false
        }
    }
}

/// 当て直しの結果。
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Outcome {
    /// DB の記録を変えた。
    pub(crate) changed: bool,
    /// 事実の層 (印による取り消し) まで、`memory.forget_key` で当て直しを済ませた (書くものが無かったときを含む)。
    pub(crate) replayed_with_key: bool,
}

/// 忘れるの当て直しを確かめ、残りがあれば当てる (起動時と sleep-time)。何度当てても同じ。落とされない task で
/// 行い、その終わりを待つ。
pub(crate) async fn recheck(inner: &Arc<Inner>) -> Outcome {
    // 鍵の順は index_lock → facts_lock (04 §7.2 の「ロックの順」)。
    let index = inner.index_lock.clone().lock_owned().await;
    let facts = inner.facts_lock.clone().lock_owned().await;
    let worker = inner.clone();
    tokio::spawn(async move {
        let _guards = (index, facts);
        recheck_locked(&worker).await
    })
    .await
    .unwrap_or_default()
}

async fn recheck_locked(inner: &Arc<Inner>) -> Outcome {
    let mut out = Outcome::default();
    let mut failed = false;
    let lang = inner.language.as_str();
    let marker = redaction_marker(lang);
    // 忘れるの鍵が使えなければ (03 §3.1.1)、値の鍵で当てる部分だけを飛ばして当て直す。鍵に頼らない層 (ターンの
    // 本文・消す派生の記録・ジャーナル・封筒を読めない台帳と隔離した台帳) は当てる。
    let key = inner.facts_key.key().cloned();
    let key_missing = key.is_none();
    {
        let store = inner.store.clone();
        let ids = inner.ids.clone();
        let now = inner.clock.now();
        let inner_lang = inner.language;
        let planned = tokio::task::spawn_blocking(move || {
            let r = store.read().map_err(|e| e.to_string())?;
            let env = ForgetEnv {
                key: key.as_ref(),
                marker,
                ids: &*ids,
                now,
            };
            let forgets = evorag_memory::latest_forget(&r)
                .map_err(|e| e.to_string())?
                .is_some();
            let mut replay = replay_forgets(&r, &env).map_err(|e| e.to_string())?;
            // 当て直しで消す単位・区切りを持つ群と、消す見出しの台帳の群も消す (04 §7.2 の当て直しの 4、見出しの鍵を
            // 索引からすぐに除く、04 §5.7 の作りの細目 (M6.5))。
            let mut units = std::collections::BTreeSet::new();
            let mut segments = std::collections::BTreeSet::new();
            for op in &replay.ops {
                if let WriteOp::Delete { kind, id } = op {
                    if kind == evorag_memory::KIND_UNIT {
                        units.insert(*id);
                    } else if kind == evorag_memory::KIND_SEGMENT {
                        segments.insert(*id);
                    }
                }
            }
            let mut extra = evorag_memory::topic_deletes_for(&r, &units, &segments)
                .map_err(|e| e.to_string())?;
            let mut probe = replay.ops.clone();
            probe.extend(extra.iter().cloned());
            extra.extend(
                evorag_memory::topic_deletes_for_titles(&r, &probe).map_err(|e| e.to_string())?,
            );
            // 別名の鍵: 当て直す忘れるの対象のターンと値に当たる別名を消す (04 §5.9 の「忘れる・private・削除」)。
            if let Some(k) = key.as_ref()
                && let Some(set) = crate::ledgers::directive_set(&r, inner_lang)
            {
                let turns: std::collections::BTreeSet<evorag_types::Id> = set
                    .forgets()
                    .iter()
                    .flat_map(|f| f.targets().iter().copied())
                    .collect();
                // 別名と学習の事例・候補 (04 §5.9・§7.9、§5.10。v0.6、M6.7。段 3 の候補は M6.8、13 §12): 当て直しでも、
                // 忘れるの操作と同じ判定で消す。印を解いた忘れる (`unblock`) の値の鍵は、出典 (別名はきっかけの問い) がその指示より前の記録
                // だけに当てる (解いた後に言い直した値の記録を起動のたびに消さない、04 §7.2)。消える単位の鍵は、当て
                // 直しで消す単位の鍵。
                let forgets: Vec<evorag_memory::PurgeForget<'_>> = set
                    .forgets()
                    .iter()
                    .map(|f| evorag_memory::PurgeForget {
                        vks: f.vks(),
                        unblocked: f.unblocked(),
                    })
                    .collect();
                extra.extend(crate::aliases::forget_deletes(&r, k, &turns, &forgets));
                let mut before = Vec::new();
                let mut after = Vec::new();
                r.for_each(evorag_memory::KIND_UNIT, |x| {
                    if let evorag_store::Read::Ok(e) = x
                        && let Ok(b) = e.body_as::<evorag_memory::UnitBody>()
                    {
                        if !units.contains(&e.id) {
                            after.push(b.clone());
                        }
                        before.push(b);
                    }
                    true
                })
                .map_err(|e| e.to_string())?;
                let vanished = evorag_memory::UnitKeys::of(&before, Some(k))
                    .minus(&evorag_memory::UnitKeys::of(&after, Some(k)));
                extra.extend(
                    evorag_learn::purge::forget_deletes(
                        &r,
                        &evorag_memory::LearningPurge {
                            turns: &turns,
                            forgets: &forgets,
                            vanished: &vanished,
                        },
                    )
                    .map_err(|e| e.to_string())?,
                );
            }
            if !extra.is_empty() {
                replay.deleted.extend(evorag_memory::deleted_ids(&extra));
                replay.ops.extend(extra);
            }
            Ok::<_, String>((replay, forgets))
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);
        if key_missing && planned.as_ref().is_ok_and(|(_, forgets)| *forgets) {
            tracing::warn!(
                "memory.forget_key is not usable; facts matching forgotten values are not retracted"
            );
            state(inner).key_missing = true;
        }
        let replayed = match planned.map(|(replay, _)| replay) {
            Ok(replay) if replay.changed() => {
                // 先に済ませる処理を、書く前に止める (04 §7.2 の「捨てるキャッシュ」)。
                drop(inner.pre.stop());
                // 伏せ字にするターンの `Patch` は、書き手が伏せ字の後の `put` の行を先にジャーナルに書く。
                inner.points.mark("reapply_before_write");
                match crate::write_outcome(inner, WriteRequest::conversation(replay.ops)).await {
                    Ok(o) => {
                        inner.points.mark("reapply_commit");
                        if o.quarantined > 0 {
                            purge_quarantined_ledgers(inner).await;
                        }
                        out.changed = true;
                        tracing::info!(
                            patched = replay.patched.len(),
                            deleted = replay.deleted.len(),
                            ledgers = replay.ledgers.len(),
                            "forgets replayed"
                        );
                        let gone: HashSet<Id> = replay
                            .deleted
                            .iter()
                            .chain(&replay.segment_keys)
                            .copied()
                            .collect();
                        after_change(inner, gone).await;
                        true
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "replayed forgets could not be written");
                        failed = true;
                        false
                    }
                }
            }
            Ok(_) => true,
            Err(e) => {
                tracing::warn!(error = %e, "forgets could not be replayed");
                failed = true;
                false
            }
        };
        out.replayed_with_key = replayed && !key_missing;
    }
    let journal_pending = rewrite_journal(inner).await;
    let store = inner.store.clone();
    let unsettled = tokio::task::spawn_blocking(move || {
        let r = store.read().map_err(|e| e.to_string())?;
        unsettled_turns(&r, marker)
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r);
    let before = status(inner);
    let mut st = state(inner);
    match unsettled {
        Ok(set) => {
            if !set.is_empty() {
                tracing::warn!(
                    n = set.len(),
                    "turns do not match their forget directives; they are left out of recall, background calls and export"
                );
            }
            st.mismatched = set;
        }
        Err(e) => {
            tracing::warn!(error = %e, "turns could not be checked against forget directives");
            failed = true;
        }
    }
    st.journal_pending = journal_pending;
    st.recheck = failed || journal_pending;
    drop(st);
    if status(inner) != before {
        emit_state(inner);
    }
    out
}

/// 忘れるの状態を画面に知らせる (状態の行、04 §7.2・§7.8)。
pub(crate) fn emit_state(inner: &Inner) {
    let s = status(inner);
    crate::emit(
        inner,
        evorag_types::api::Event::ForgetState {
            state: evorag_types::api::ForgetState {
                mismatched: s.mismatched.len(),
                journal_pending: s.journal_pending,
                key_missing: s.key_missing,
            },
        },
    );
}

/// 記録を消した・書き換えた後: 知らせる前に、消した ID を今と前の世代のすべての索引から除き (除けなかった分は
/// `purge_indexes` の job から試し直す)、先に済ませた処理の結果と問いの埋め込みのキャッシュを捨て (04 §7.2 の
/// 「捨てるキャッシュ」)、プロファイルと区切り・導出・鍵の手順を見直させる。呼び手は `index_lock` を持ち、書く前に先に済ませる
/// 処理を止めてある。
async fn after_change(inner: &Arc<Inner>, gone: HashSet<Id>) {
    let worker = inner.clone();
    let _ = tokio::task::spawn_blocking(move || crate::remove_from_indexes(&worker, &gone)).await;
    inner.points.mark("index_purged");
    crate::flag_cleanup(inner);
    inner.query_cache.clear();
    inner.rerank_cache.clear();
    crate::profile::invalidate(inner);
    crate::ledgers::touch(inner);
    crate::ledgers::derive::touch(inner);
    crate::ledgers::keys::touch(inner);
    crate::ledgers::unit_keys::touch(inner);
}

/// v0.5 の根の単位の忘れるのコミットの後 (04 §7.2 の表): 索引から除き、キャッシュを捨て、退避の写し直しを
/// 始める。呼ぶ側は、索引から除くまでロックを持つ。ジャーナルの書き直しが済んでいなければ真 (裏の処理で
/// やり直す)。
pub(crate) async fn after_unit_forget(
    inner: &Arc<Inner>,
    outcome: &evorag_store::WriteOutcome,
    gone: HashSet<Id>,
) -> bool {
    let journal_pending = rewrite_failed(outcome.journal_rewrite.as_ref());
    if outcome.quarantined > 0 {
        purge_quarantined_ledgers(inner).await;
    }
    after_change(inner, gone).await;
    if journal_pending {
        let mut st = state(inner);
        st.journal_pending = true;
        st.recheck = true;
    }
    schedule_backups(inner);
    journal_pending
}

/// 書き手が忘れるか当て直しの依頼の前に隔離した壊れた台帳 (隔離の記録) を消す (04 §7.2 の「掃除できない台帳」)。
/// 書けなければ、次の起動の当て直しが消す。
async fn purge_quarantined_ledgers(inner: &Arc<Inner>) {
    let store = inner.store.clone();
    let marker = redaction_marker(inner.language.as_str());
    let ops = tokio::task::spawn_blocking(move || {
        let r = store.read().map_err(|e| e.to_string())?;
        evorag_memory::quarantined_ledger_deletes(&r, marker).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r);
    match ops {
        Ok(ops) if ops.is_empty() => {}
        Ok(ops) => {
            if let Err(e) = crate::write(inner, ops).await {
                tracing::warn!(error = %e, "quarantined ledgers could not be deleted");
            }
        }
        Err(e) => tracing::warn!(error = %e, "quarantined ledgers could not be read"),
    }
}

/// ジャーナルの層 (04 §7.2): 伏せ字の後の行のあるターンの、それより前の行を除く書き直し。書き直しが済んで
/// いなければ (入れ替えに失敗した・求められない) `true`。
async fn rewrite_journal(inner: &Arc<Inner>) -> bool {
    let store = inner.store.clone();
    let cuts = tokio::task::spawn_blocking(move || {
        let r = store.read().ok()?;
        journal_cuts(&r, &|id| store.journal_rev_span(id)).ok()
    })
    .await
    .ok()
    .flatten();
    let Some(cuts) = cuts else {
        tracing::warn!("the journal rewrite for forgets could not be planned");
        return true;
    };
    if cuts.is_empty() {
        return false;
    }
    let req = WriteRequest::conversation(vec![WriteOp::RewriteJournal(cuts)]);
    match crate::write_outcome(inner, req).await {
        Ok(o) => rewrite_failed(o.journal_rewrite.as_ref()),
        Err(e) => {
            tracing::warn!(error = %e, "the journal could not be rewritten for forgets");
            true
        }
    }
}

/// ジャーナルの書き直しが失敗したか (知らせる)。
fn rewrite_failed(
    r: Option<&Result<evorag_store::RewriteReport, evorag_store::RewriteError>>,
) -> bool {
    match r {
        Some(Err(e)) => {
            tracing::warn!(
                error = %e,
                swap = e.is_swap(),
                "the journal still has lines from before a redaction; the rewrite is retried in sleep-time"
            );
            true
        }
        _ => false,
    }
}

/// 退避の写し直しを、コミットの直後に始める (03 §7.3)。写し直しの途中に足された job は、それが終わった後の次の
/// 回にまとめて写す (続けてした操作を 1 世代 1 回の写しにまとめる)。終了のときは、次の退避に移る前に止め、job
/// から次の起動で続ける。
pub(crate) fn schedule_backups(inner: &Arc<Inner>) {
    crate::flag_cleanup(inner);
    {
        let mut b = inner.forget_batch.lock().unwrap_or_else(|e| e.into_inner());
        if b.running {
            b.again = true;
            return;
        }
        b.running = true;
        b.again = false;
    }
    let worker = inner.clone();
    let task = tokio::spawn(async move {
        let stopping = |w: &Inner| w.shutting_down.load(std::sync::atomic::Ordering::SeqCst);
        loop {
            if !stopping(&worker) {
                crate::run_cleanup_jobs(&worker).await;
            }
            let mut b = worker
                .forget_batch
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if b.again && !stopping(&worker) {
                b.again = false;
                continue;
            }
            b.running = false;
            b.again = false;
            break;
        }
    });
    let mut bg = inner.background.lock().unwrap_or_else(|e| e.into_inner());
    bg.retain(|t| !t.is_finished());
    bg.push(task);
}

/// 忘れるの退避の写し直しの回 ([`schedule_backups`])。
#[derive(Debug, Default)]
pub(crate) struct Batch {
    /// 写し直しの回が動いている。
    running: bool,
    /// 動いている間に、次の回が要ることになった。
    again: bool,
}

// ---------------------------------------------------------------------------------------------------------------
// 退避の写し直し
// ---------------------------------------------------------------------------------------------------------------

/// 残っている `forget_backups` の job。
fn backup_jobs(r: &ReadTxn<'_>) -> Result<Vec<(Id, JobBody)>, String> {
    let mut out = Vec::new();
    r.for_each(KIND_JOB, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<JobBody>()
            && b.task == JOB_FORGET_BACKUPS
        {
            out.push((e.id, b));
        }
        true
    })
    .map_err(|e| e.to_string())?;
    Ok(out)
}

/// 残っている `forget_backups` の job の数。
pub(crate) fn pending_backup_jobs(r: &ReadTxn<'_>) -> usize {
    backup_jobs(r).map_or(0, |j| j.len())
}

/// 残っている `forget_backups` の job をまとめて 1 回の写し直しにし、すべての退避を写し終えたら job を消す
/// (03 §7.3)。呼び手は `cleanup_lock` を持つ。済んだら (job が無かったときも) `true`。
pub(crate) async fn run_backup_jobs(inner: &Arc<Inner>) -> bool {
    let worker = inner.clone();
    let result = tokio::task::spawn_blocking(move || recopy_backups(&worker))
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);
    let done = match result {
        Ok(done) => done,
        Err(e) => {
            tracing::warn!(error = %e, "backups could not be rewritten for forgets; the job is kept");
            return false;
        }
    };
    if !done.jobs.is_empty() {
        let ops = done
            .jobs
            .iter()
            .map(|id| WriteOp::Delete {
                kind: KIND_JOB.into(),
                id: *id,
            })
            .collect();
        if crate::write_derived(inner, ops).await.is_err() {
            return false;
        }
    }
    done.complete
}

/// 写し直しの結果。
#[derive(Debug, Default)]
struct Recopied {
    /// 済んだ (消してよい) job。
    jobs: Vec<Id>,
    /// 残す job が無い。偽なら、job を残して試し直す (鍵が使えない・指示を読めない)。
    complete: bool,
}

/// 退避を写し直し、済んだ job を返す。
fn recopy_backups(inner: &Inner) -> Result<Recopied, String> {
    let rules = {
        let r = inner.store.read().map_err(|e| e.to_string())?;
        let jobs = backup_jobs(&r)?;
        if jobs.is_empty() {
            return Ok(Recopied {
                jobs: Vec::new(),
                complete: true,
            });
        }
        // 鍵が使えなければ、鍵の要らない判定 (伏せ字・ID・出典の改訂の番号・記録した値の鍵) だけで写し、job は残す
        // (照合の鍵で当たる訂正と写しの台帳は、鍵が使えるようになってから除く、03 §3.1.1)。
        RecopyRules::load(&r, inner.facts_key.key().cloned(), inner.language, jobs)?
    };
    if !crate::enough_space(inner) {
        return Err("not enough free space to rewrite backups".into());
    }
    let marker = redaction_marker(inner.language.as_str());
    let drop = |e: &Envelope, v: &RecopyView<'_>| rules.drops(e, v);
    // v0.5 の根: 写しの台帳を、生きている DB のすべての忘れるの指示で掃除する (03 §7.3)。
    let rewrite = |e: &Envelope, _: &RecopyView<'_>| {
        if e.kind == evorag_memory::KIND_PROPOSAL {
            // 試験の観測の点: 写しの中の台帳を掃除している途中。
            inner.points.mark("backup_rewrite_scrub");
        }
        rules.ledger_scrub.as_ref().and_then(|s| s.rewrite(e))
    };
    let plan = ForgetRecopy {
        remove: rules.remove.clone(),
        turns: rules.turns.clone(),
        drop_turns: rules.drop_turns.clone(),
        marker: marker.into(),
        candidates: Vec::new(),
        scan_from: rules.scan_from,
        drop: &drop,
        rewrite: rules.ledger_scrub.is_some().then_some(&rewrite),
        drop_quarantined: if rules.v05 {
            std::iter::once(evorag_memory::KIND_PROPOSAL.to_owned()).collect()
        } else {
            BTreeSet::new()
        },
        // 書き換えの後の判定で、写しの今の台帳を見て、今の台帳の鍵に無い区切りの鍵の埋め込みを除く (前の写し直しで
        // 残ったものを含む。03 §7.3 の作りの細目 (M6.7))。
        current_kinds: if rules.ledger_scrub.is_some() {
            std::iter::once(evorag_memory::KIND_PROPOSAL.to_owned()).collect()
        } else {
            BTreeSet::new()
        },
    };
    // 試験の観測の点: 退避を 1 つ写すたびの前 (2 回目は 1 つ目を写した後)。
    let stop = || {
        inner.points.mark("backup_rewrite_next");
        inner
            .shutting_down
            .load(std::sync::atomic::Ordering::SeqCst)
    };
    let count = inner
        .store
        .forget_backups(inner.backup_dir.as_deref(), &plan, &stop)
        .map_err(|e| e.to_string())?;
    tracing::info!(
        rewritten = count.rewritten,
        skipped = count.skipped,
        jobs = rules.jobs.len(),
        kept = rules.kept.len(),
        "backups rewritten for forgets"
    );
    if rules.key.is_none() {
        tracing::warn!(
            "memory.forget_key is not usable; the forget backup jobs are kept until facts can be matched"
        );
        return Ok(Recopied {
            jobs: Vec::new(),
            complete: false,
        });
    }
    if rules.v05 && rules.ledger_scrub.is_none() {
        tracing::warn!(
            "the directives could not be read; the forget backup jobs are kept until the ledgers in backups can be scrubbed"
        );
        return Ok(Recopied {
            jobs: Vec::new(),
            complete: false,
        });
    }
    Ok(Recopied {
        complete: rules.kept.is_empty(),
        jobs: rules.jobs,
    })
}

/// v0.4 の事実 `b` (共有の退避の置き場所に残った v0.4 の退避の写しの中のもの) が、忘れるの指示の `vks` に当たるか
/// (03 §7.3)。記録した値の鍵 (`vk`) か、値から `key` で求めた照合の鍵が `vks` にあれば当たる (印は見ない。v0.5 の
/// 指示は v0.4 の印を持たないため)。`Retracted` の事実 (値を持たない) は当たらない。鍵が無く、記録した値の鍵が当たらず、
/// 値の文字列を持つ事実は、照合の鍵で当たるかを確かめられないので `None`。退避の写し直し ([`RecopyRules::drops`]) と
/// `doctor --deep` の退避の走査が同じ判定を使う。
pub(crate) fn fact_forgotten(
    b: &FactBody,
    key: Option<&ForgetKey>,
    vks: &BTreeSet<ValueKey>,
) -> Option<bool> {
    if b.value_keys(key).iter().any(|v| vks.contains(v)) {
        return Some(true);
    }
    if key.is_none() && b.holds_value() {
        return None;
    }
    Some(false)
}

/// 伏せ字にしないで忘れた指示 1 つの、写しで除くノートと訂正の材料。
#[derive(Debug)]
struct Unredacted {
    directive: Id,
    /// 指示の `turns` と `[非表示]` の範囲のターン (その指示より前の訂正を除く)。
    turns: BTreeSet<Id>,
    /// `[非表示]` の範囲を持つ往復 (利用者の発話の ID。その指示を見ずに作ったノートを除く)。
    exchanges: BTreeSet<Id>,
}

/// 退避の写しで除く記録の判定 (03 §7.3 の「写し方」)。生きている DB から読んだ材料で、写しの中の記録を見て決める。
struct RecopyRules {
    /// まとめた job のうち、写し終えたら消せる job の ID。
    jobs: Vec<Id>,
    /// 指示を読めないので残す job (写しは、読める材料の分だけ行う)。
    kept: Vec<Id>,
    /// 忘れるの鍵。無ければ、job を残す (訂正は記録した値の鍵だけで比べる)。
    key: Option<evorag_memory::ForgetKey>,
    /// v0.5 の根か (写しの台帳を掃除する)。
    v05: bool,
    /// 写しの台帳を掃除する材料 (v0.5 の根で、鍵と指示を読めたとき)。
    ledger_scrub: Option<crate::ledgers::backup::BackupScrub>,
    remove: BTreeSet<Id>,
    turns: BTreeMap<Id, Vec<Redaction>>,
    /// 指示の記録が形として正しくない伏せ字のターン (写しから記録だけを除く)。
    drop_turns: BTreeSet<Id>,
    /// この ID 以上の記録を持つ退避は飛ばさない (副索引で引けない訂正・ノートを除きうるため。値を忘れた指示の job
    /// では最小の ID にして、記録のある退避をすべて調べる)。
    scan_from: Option<Id>,
    /// すべての忘れるの指示の `vks`。
    vks: BTreeSet<ValueKey>,
    /// 伏せ字にするターンのセッション (出典の改訂の番号を持たない古いノートを除く)。
    sessions: BTreeSet<Id>,
    unredacted: Vec<Unredacted>,
    /// v0.4 の記録 (事実・訂正・ノート) を除いてよい退避の根の ID: この根の `data_root.id` と、`import.source` の
    /// 取り込み元の古い根の ID (読めたものだけ)。
    v04_owners: BTreeSet<String>,
}

impl RecopyRules {
    fn load(
        r: &ReadTxn<'_>,
        key: Option<evorag_memory::ForgetKey>,
        lang: evorag_types::PromptLanguage,
        jobs: Vec<(Id, JobBody)>,
    ) -> Result<Self, String> {
        // v0.4 の根の `fact_directive` と、v0.5 の根の `directive` の忘れるの指示 (04 §7.2、03 §7.3)。v0.5 の根では、
        // 退避の写しの中の台帳も、生きている DB のすべての忘れるの指示で掃除する (`ledgers/backup.rs`)。
        let v05 = r.is_v05_root();
        // 共有の退避の置き場所には、ほかの根の退避もある (03 §7.1)。v0.4 の記録を除くのは、この根と取り込み元の
        // 古い根の退避だけにする (無関係の根の同じ値の記録を消さない、P1)。
        let v04_owners: BTreeSet<String> = [
            r.meta(meta::DATA_ROOT_ID).map_err(|e| e.to_string())?,
            r.meta(meta::IMPORT_SOURCE)
                .map_err(|e| e.to_string())?
                .and_then(|s| evorag_store::reset::ImportSource::parse(&s))
                .map(|s| s.data_root_id),
        ]
        .into_iter()
        .flatten()
        .collect();
        let ledger_scrub = if v05 {
            key.clone()
                .and_then(|k| crate::ledgers::backup::BackupScrub::load(r, lang, k))
        } else {
            None
        };
        let mut bodies: Vec<(Id, FactDirectiveBody)> = Vec::new();
        evorag_memory::for_each_forget_body(r, |id, b| {
            if b.op == OP_FORGET {
                bodies.push((id, b));
            }
        })
        .map_err(|e| e.to_string())?;
        let forgets = TurnForgets::from_directives(bodies.clone());
        let readable: BTreeSet<Id> = bodies.iter().map(|(id, _)| *id).collect();
        // 指示を読めない job は消さずに残す (印・伏せ字の材料が足りないまま、済んだことにしない)。
        let (ok_jobs, kept): (Vec<_>, Vec<_>) = jobs
            .iter()
            .partition(|(_, j)| j.directive.is_none_or(|d| readable.contains(&d)));
        for (id, j) in &kept {
            tracing::warn!(
                job = %id,
                directive = ?j.directive,
                "the forget directive of a backup job cannot be read; the job is kept"
            );
        }
        let directives: BTreeSet<Id> = jobs.iter().filter_map(|(_, j)| j.directive).collect();
        let remove: BTreeSet<Id> = jobs.iter().flat_map(|(_, j)| j.ids.clone()).collect();
        let mut turns = BTreeMap::new();
        let mut drop_turns = BTreeSet::new();
        for (id, b) in &bodies {
            if !directives.contains(id) {
                continue;
            }
            for red in &b.redactions {
                // 生きている DB から読んだそのターンのすべての指示を、指示の ID の順に当てる。指示の記録が正しく
                // なければ、そのターンは写しから記録だけを除く (restore はジャーナルから伏せ字の後の行を足す)。
                match forgets.redactions(red.turn) {
                    Some(steps) => {
                        turns.insert(red.turn, steps);
                    }
                    None => {
                        drop_turns.insert(red.turn);
                    }
                }
            }
        }
        // 訂正・ノート・v0.4 の退避の事実は副索引で引けないので、job の指示より後の記録を持つ退避は飛ばさない。
        let scan_from = directives.iter().copied().min();
        // 訂正と v0.4 の退避の事実は照合の鍵 (04 §5.6) でも忘れた値に当たる (「7月22日」を忘れたときの「7 月 22 日」)。
        // 照合の鍵は副索引では引けないので、値を忘れた指示の job があれば、記録のある退避は飛ばさずにすべて調べる
        // (安全の側。変えるものが無ければ書き直さない)。
        let forgets_values = bodies
            .iter()
            .any(|(id, b)| directives.contains(id) && !b.vks.is_empty());
        let scan_from = if forgets_values {
            Some(Id::from_bytes([0; 16]))
        } else {
            scan_from
        };
        let read_turn = |t: Id| -> Option<TurnBody> {
            match r.get(KIND_TURN, t).ok()?? {
                Read::Ok(e) => e.body_as::<TurnBody>().ok(),
                _ => None,
            }
        };
        let sessions = turns
            .keys()
            .chain(&drop_turns)
            .filter_map(|t| read_turn(*t).map(|b| b.session))
            .collect();
        let vks: BTreeSet<ValueKey> = bodies
            .iter()
            .flat_map(|(_, b)| b.vks.iter().filter_map(|h| ValueKey::from_hex(h)))
            .collect();
        let unredacted = bodies
            .iter()
            .filter(|(_, b)| !b.redact)
            .map(|(id, b)| Unredacted {
                directive: *id,
                turns: b
                    .turns
                    .iter()
                    .copied()
                    .chain(b.hidden.iter().map(|h| h.turn))
                    .collect(),
                exchanges: b
                    .hidden
                    .iter()
                    .map(|h| match read_turn(h.turn) {
                        Some(t) if t.role != TurnRole::User => t.reply_to.unwrap_or(h.turn),
                        _ => h.turn,
                    })
                    .collect(),
            })
            .collect();
        Ok(Self {
            jobs: ok_jobs.into_iter().map(|(id, _)| *id).collect(),
            kept: kept.into_iter().map(|(id, _)| *id).collect(),
            key,
            v05,
            ledger_scrub,
            remove,
            turns,
            drop_turns,
            scan_from,
            vks,
            sessions,
            unredacted,
            v04_owners,
        })
    }

    /// 写しの記録 `e` を除くか (03 §7.3 の「写し方」)。
    fn drops(&self, e: &Envelope, view: &RecopyView<'_>) -> bool {
        let stale = |turn: Id, rev: u32| match view.turn(turn) {
            Some(TurnInCopy::Kept { rev: now }) => now != rev,
            Some(TurnInCopy::Dropped) => true,
            None => false,
        };
        match e.kind.as_str() {
            // v0.4 の記録は、この根か取り込み元の古い根の退避でだけ除く。ほかの根の退避と、`data_root.id` を読めない
            // 退避 (どの根のものか分からない) の記録は、同じ値・同じ ID でも消さない (P1。v0.5 の記録の除き方は変えない、
            // 03 §7.3)。
            KIND_FACT | KIND_CORRECTION | KIND_NOTE
                if !view
                    .root_id()
                    .is_some_and(|id| self.v04_owners.contains(id)) =>
            {
                false
            }
            // 忘れた値の事実 (共有の退避の置き場所に残った v0.4 の退避のもの、03 §7.1・§7.3)。値の鍵か、値から求めた
            // 照合の鍵が `vks` に当たれば、印を見ずに除く (鍵が無ければ記録した値の鍵だけで比べ、job を残す)。
            KIND_FACT => e
                .body_as::<FactBody>()
                .is_ok_and(|b| fact_forgotten(&b, self.key.as_ref(), &self.vks) == Some(true)),
            // 伏せ字にしたターンの訂正、忘れた値の訂正、伏せ字にしないで忘れた指示より前の対象のターンの訂正。
            KIND_CORRECTION => e.body_as::<CorrectionBody>().is_ok_and(|b| {
                self.turns.contains_key(&b.turn)
                    || self.drop_turns.contains(&b.turn)
                    || match &self.key {
                        // 値の鍵と照合の鍵の両方で比べる (当て直しの訂正の消し方と同じ、04 §7.5)。
                        Some(key) => b.value_keys(key).iter().any(|v| self.vks.contains(v)),
                        None => [b.old_vk.as_deref(), b.new_vk.as_deref()]
                            .into_iter()
                            .flatten()
                            .filter_map(ValueKey::from_hex)
                            .any(|v| self.vks.contains(&v)),
                    }
                    || self
                        .unredacted
                        .iter()
                        .any(|u| u.turns.contains(&b.turn) && e.id < u.directive)
            }),
            // 出典の改訂の番号が写しのターンと合わないチャンク。
            KIND_CHUNK => e
                .body_as::<ChunkBody>()
                .is_ok_and(|b| stale(b.turn, b.src_rev())),
            // 除いたチャンク・ノートの埋め込み (前の回の判定で除いたものを見る)。v0.6 から、写しの中で掃除した台帳の、
            // 掃除で除いた区切りの鍵の埋め込みも除く (03 §7.3 の「v0.6 の掃除の結果の渡し方」。書き換えの後の判定で、
            // 写しの中の台帳の前と後から求める)。
            KIND_EMBEDDING => e.body_as::<EmbeddingBody>().is_ok_and(|b| {
                view.is_dropped(b.target)
                    || (b.unit == evorag_memory::UNIT_SEGMENT_KEY
                        && (view.rewritten(b.target).is_some_and(|(old, new)| {
                            self.ledger_scrub
                                .as_ref()
                                .is_some_and(|s| s.stale_key_embedding(old, new, b.vk.as_deref()))
                        }) || view.current(b.target).is_some_and(|cur| {
                            self.ledger_scrub
                                .as_ref()
                                .is_some_and(|s| s.absent_key_embedding(cur, b.vk.as_deref()))
                        })))
            }),
            // 掃除できない台帳のうち、本体を生のまま走査して忘れた値に当たるもの (04 §7.2 の「掃除の補い」、v0.5 の根)。
            evorag_memory::KIND_PROPOSAL => self
                .ledger_scrub
                .as_ref()
                .is_some_and(|s| s.unscrubbable_hit(e)),
            KIND_NOTE => e.body_as::<NoteBody>().is_ok_and(|b| {
                let recorded = |t: Id| b.src_revs.iter().find(|s| s.turn == t).map(|s| s.rev);
                b.src_revs.iter().any(|s| stale(s.turn, s.rev))
                    || b.exchanges
                        .iter()
                        .any(|t| recorded(*t).is_none() && stale(*t, 0))
                    // 出典の改訂の番号を持たない古いノートは、応答の番号を確かめられないので、伏せ字にするターンの
                    // セッションのものを除く (作り直せる)。
                    || (b.src_revs.is_empty() && self.sessions.contains(&b.session))
                    || self.unredacted.iter().any(|u| {
                        b.exchanges.iter().any(|x| u.exchanges.contains(x))
                            && b.forgets_seen.is_none_or(|s| s < u.directive)
                    })
            }),
            _ => false,
        }
    }
}
