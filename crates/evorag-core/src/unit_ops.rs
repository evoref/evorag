//! v0.5 の根の単位への照会 (07 §3 の `/memory`・`/memory history`・`/memory forgotten`、04 §7.1・§7.5)。
//!
//! 一覧は記録した単位から作る (導き直しを待たずに出すため)。導出が今の入力で済んでいない間は注記
//! ([`UnitsNote::Deriving`]) を付ける。操作 (忘れるなど) は、ロックの下で今の入力から導き直した結果で照合し、
//! 一覧と食い違えば「一覧が更新されました」で新しい一覧を返す (04 §7.1 の「番号」)。旧エンジンの根
//! ([`crate::RootFormat::V04Bench`]) では断る (事実の照会は `fact_ops.rs`)。

use std::collections::BTreeSet;
use std::sync::Arc;

use evorag_memory::derive::DerivedUnit;
use evorag_memory::govern::{
    adopt_body, find_unit, private_body, private_info, privates_on, release_body, unit_groups,
    unit_history,
};
use evorag_memory::{
    DirectiveBody, DirectiveOp, KIND_DIRECTIVE, KIND_PROPOSAL, KIND_SEGMENT, KIND_SESSION,
    KIND_TURN, KIND_UNIT, LOOKUP_LEDGER_SEGMENT, SessionBody, TurnBody, UnitBody,
};
use evorag_store::key::Part;
use evorag_store::reset::ImportSource;
use evorag_store::{LookupRange, Read, ReadTxn, WriteOp, meta};
use evorag_types::api::{
    Event, FactGroupKey, FactStatus, FactSubject, ForgottenAspect, ForgottenRef, ForgottenUnit,
    OldRootNotice, OldRootState, OldRootStatus, PrivateCause, PrivateScope as ApiScope,
    UnitHistory, UnitList, UnitOp, UnitRef, UnitRow, UnitRowRef, UnitsNote,
};
use evorag_types::{Id, Message, MessageKey};

use crate::Inner;

/// 照会の種類。
pub(crate) enum Query {
    Units,
    History(FactGroupKey),
    Forgotten,
}

/// 照会に答える (裏のスレッドで記録を読む)。
pub(crate) fn show(inner: &Arc<Inner>, q: Query) {
    if crate::old_engine(inner) {
        crate::emit(
            inner,
            Event::UnitOpRejected {
                error: Message::new(MessageKey::FactsDevelopmentBuild),
                list: None,
            },
        );
        return;
    }
    let worker = inner.clone();
    tokio::spawn(async move {
        let w = worker.clone();
        let ev = tokio::task::spawn_blocking(move || answer(&w, q))
            .await
            .ok()
            .flatten();
        let ev = ev.unwrap_or_else(|| Event::UnitOpRejected {
            error: Message::new(MessageKey::FactsDisabled),
            list: None,
        });
        crate::emit(&worker, ev);
    });
}

fn answer(inner: &Inner, q: Query) -> Option<Event> {
    let r = inner.store.read().ok()?;
    Some(match q {
        Query::Units => Event::UnitsInfo {
            list: current_list(inner, &r)?,
        },
        Query::History(group) => {
            let (units, set, key) = materials(inner, &r)?;
            let multi = evorag_memory::b3::Dictionary::bundled()
                .get(&group.attribute)
                .is_some_and(|a| a.attribute().cardinality == evorag_memory::Cardinality::Multi);
            Event::UnitHistoryInfo {
                history: UnitHistory {
                    items: unit_history(&units, &set, &key, &group),
                    group,
                    multi,
                },
            }
        }
        Query::Forgotten => Event::ForgottenUnitsInfo {
            items: forgotten(&r)?,
        },
    })
}

/// 一覧の材料: 記録した単位 (ID の順)・指示の集合・忘れるの鍵。鍵が使えなければ `None`。
fn materials(
    inner: &Inner,
    r: &ReadTxn<'_>,
) -> Option<(
    Vec<DerivedUnit>,
    evorag_memory::DirectiveSet,
    evorag_memory::ForgetKey,
)> {
    let key = inner.facts_key.key()?.clone();
    let set = crate::ledgers::directive_set(r, inner.language)?;
    let mut units = Vec::new();
    r.for_each(KIND_UNIT, |x| {
        if let Read::Ok(e) = x
            && let Ok(body) = e.body_as::<UnitBody>()
        {
            units.push(DerivedUnit {
                id: e.id,
                body,
                private_by: None,
            });
        }
        true
    })
    .ok()?;
    units.sort_by_key(|u| u.id);
    Some((units, set, key))
}

/// 今の単位の一覧 (`/memory`)。
pub(crate) fn current_list(inner: &Inner, r: &ReadTxn<'_>) -> Option<UnitList> {
    let mut notes = Vec::new();
    if !inner.sleep.enabled {
        notes.push(UnitsNote::SleepTimeOff);
    }
    if crate::ledgers::stats(inner).halted.is_some() {
        notes.push(UnitsNote::StoppedByProbe);
    }
    let groups = if inner.facts_key.key().is_none() {
        notes.push(UnitsNote::KeyUnavailable);
        Vec::new()
    } else {
        let (units, set, key) = materials(inner, r)?;
        if !crate::ledgers::derive::units_current(inner, r) {
            notes.push(UnitsNote::Deriving);
        }
        unit_groups(&units, &set, evorag_memory::b3::Dictionary::bundled(), &key)
    };
    Some(UnitList {
        groups,
        notes,
        pending_segments: pending_segments(r),
        old_root: old_root(r),
    })
}

/// 台帳を持たない区切りの数 (裏の処理で単位が増えうる)。
fn pending_segments(r: &ReadTxn<'_>) -> usize {
    let mut segments: Vec<Id> = Vec::new();
    let _ = r.for_each(KIND_SEGMENT, |x| {
        if let Read::Ok(e) = x {
            segments.push(e.id);
        }
        true
    });
    segments
        .into_iter()
        .filter(|s| {
            r.lookup(
                KIND_PROPOSAL,
                LOOKUP_LEDGER_SEGMENT,
                &LookupRange::Eq(Part::Id(*s)),
                false,
                Some(1),
            )
            .map_or(true, |v| v.is_empty())
        })
        .count()
}

/// 取り込んだ古い根の状態 (`meta` の `import.source`・`import.old_root`・`import.report`、03 §3.1.1)。処分できるかの
/// 確かめ (要約の比べ) は、処分のときに行う。
pub(crate) fn old_root(r: &ReadTxn<'_>) -> OldRootState {
    let Some(source) = r
        .meta(meta::IMPORT_SOURCE)
        .ok()
        .flatten()
        .and_then(|s| ImportSource::parse(&s))
    else {
        return OldRootState::NotImported;
    };
    let state = r.meta(meta::IMPORT_OLD_ROOT).ok().flatten();
    if state.as_deref() != Some(meta::IMPORT_OLD_ROOT_KEPT) {
        return OldRootState::Disposed;
    }
    let excluded_turns = r
        .meta(meta::IMPORT_REPORT)
        .ok()
        .flatten()
        .map_or(0, |s| excluded_turns(&s));
    OldRootState::Kept(OldRootNotice {
        path: source.path.display().to_string(),
        excluded_turns,
        status: OldRootStatus::Disposable,
    })
}

/// `import.report` の、取り込みで除いたターンの数。
fn excluded_turns(report: &str) -> usize {
    serde_json::from_str::<serde_json::Value>(report)
        .ok()
        .and_then(|v| {
            v.get("excluded")?.as_array().map(|a| {
                a.iter()
                    .filter(|e| e.get("kind").and_then(|k| k.as_str()) == Some("turn"))
                    .count()
            })
        })
        .unwrap_or(0)
}

/// 忘れた単位の一覧 (`/memory forgotten`、04 §7.5 の「忘れた単位の一覧」。値は持たない)。印を解いた指示は除く。
fn forgotten(r: &ReadTxn<'_>) -> Option<Vec<ForgottenUnit>> {
    let mut forgets: Vec<(Id, DirectiveBody)> = Vec::new();
    let mut unblocked: BTreeSet<Id> = BTreeSet::new();
    r.for_each(KIND_DIRECTIVE, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<DirectiveBody>()
        {
            match b.op() {
                DirectiveOp::Forget => forgets.push((e.id, b)),
                DirectiveOp::Unblock => {
                    if let Some(t) = b.target
                        && e.id > t
                    {
                        unblocked.insert(t);
                    }
                }
                _ => {}
            }
        }
        true
    })
    .ok()?;
    let mut out = Vec::new();
    for (id, b) in forgets
        .into_iter()
        .filter(|(id, _)| !unblocked.contains(id))
    {
        let mut sessions: Vec<String> = Vec::new();
        let mut deleted_turns = 0usize;
        for t in &b.turns {
            let session = match r.get(KIND_TURN, *t) {
                Ok(Some(Read::Ok(e))) => e.body_as::<TurnBody>().ok().map(|tb| tb.session),
                _ => None,
            };
            let Some(s) = session else {
                deleted_turns += 1;
                continue;
            };
            if let Ok(Some(Read::Ok(e))) = r.get(KIND_SESSION, s)
                && let Ok(sb) = e.body_as::<SessionBody>()
                && !sessions.contains(&sb.title)
            {
                sessions.push(sb.title);
            }
        }
        out.push(ForgottenUnit {
            target: ForgottenRef { directive: id },
            entity: b.entity.as_deref().map(|e| {
                if e == "self" {
                    FactSubject::User
                } else {
                    FactSubject::Named(e.to_owned())
                }
            }),
            aspect: match (&b.aspect, &b.aspect_mac) {
                (Some(a), _) => Some(ForgottenAspect::Dict(a.clone())),
                (None, Some(_)) => Some(ForgottenAspect::Free),
                (None, None) => None,
            },
            at: id.timestamp(),
            redacted: b.redact,
            sessions,
            deleted_turns,
        });
    }
    out.sort_by_key(|f| std::cmp::Reverse(f.target.directive));
    Some(out)
}

/// 単位への操作の依頼 (07 §3 の `/private`・`/private off`・`/memory accept`・`/memory revert`・`/memory unblock`)。
pub(crate) enum OpRequest {
    Private {
        target: UnitRef,
        scope: ApiScope,
    },
    PrivateOff {
        target: UnitRowRef,
        directives: Vec<Id>,
    },
    Accept(UnitRef),
    Revert(UnitRef),
    Unblock(ForgottenRef),
}

impl OpRequest {
    fn op(&self) -> UnitOp {
        match self {
            Self::Private { .. } => UnitOp::Private,
            Self::PrivateOff { .. } => UnitOp::PrivateOff,
            Self::Accept(_) => UnitOp::Accept,
            Self::Revert(_) => UnitOp::Revert,
            Self::Unblock(_) => UnitOp::Unblock,
        }
    }
}

/// 照合の結果。
enum Planned {
    /// 足す指示の書き込み。
    Write(Vec<WriteOp>),
    /// 指した行が変わった (同じ読み取りで作った新しい一覧を返す)。
    Outdated(Option<UnitList>),
    /// 忘れた単位の一覧で指した行が変わった。
    OutdatedForgotten,
    /// 操作の前提が合わない (private でない行への `/private off` など)。
    NotAllowed,
}

fn rejected(inner: &Inner, key: MessageKey, list: Option<UnitList>) {
    crate::emit(
        inner,
        Event::UnitOpRejected {
            error: Message::new(key),
            list,
        },
    );
}

/// 単位への操作をする (04 §7.5)。結果は `UnitsUpdated` か `UnitOpRejected` で知らせる。
///
/// 操作は落とされない task で行い、命令の待ち行列を鍵の待ちで止めない。終了の処理は、この task を `background`
/// で待つ (書いてから知らせるまでを途中で止めない)。
pub(crate) fn run(inner: &Arc<Inner>, req: OpRequest) {
    if crate::old_engine(inner) {
        rejected(inner, MessageKey::FactsDevelopmentBuild, None);
        return;
    }
    if inner.facts_key.key().is_none() {
        rejected(inner, MessageKey::FactsDisabled, None);
        return;
    }
    let worker = inner.clone();
    let task = tokio::spawn(async move { execute(&worker, req).await });
    inner
        .background
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(task);
}

/// 導出が今の入力で済んでいるか。
fn derived(inner: &Inner) -> bool {
    inner
        .store
        .read()
        .is_ok_and(|r| crate::ledgers::derive::units_current(inner, &r))
}

/// 導出を今の入力にそろえる (裏の処理を切っていても、操作の中で導く、04 §7.5 の「指示を作る細目」)。数回で
/// そろわなければ偽 (台帳の書き込みが続いているなど)。
async fn catch_up(inner: &Arc<Inner>) -> bool {
    for _ in 0..3 {
        if derived(inner) {
            return true;
        }
        let _ = crate::ledgers::derive::run(inner, inner.activity.generation()).await;
    }
    derived(inner)
}

async fn execute(inner: &Arc<Inner>, req: OpRequest) {
    let op = req.op();
    // 照合は、今の入力で導いた単位で行う (04 §7.1 の「番号」)。
    catch_up(inner).await;
    // 鍵の順は index_lock → facts_lock (セッションの削除・忘れると同じ)。読んでから書き終えるまで持つ。
    let index = inner.index_lock.clone().lock_owned().await;
    let facts = inner.facts_lock.clone().lock_owned().await;
    let worker = inner.clone();
    let planned = tokio::task::spawn_blocking(move || plan(&worker, &req))
        .await
        .map_err(|e| e.to_string())
        .and_then(|p| p);
    let ops = match planned {
        Ok(Planned::Write(ops)) => ops,
        Ok(Planned::Outdated(list)) => {
            drop((facts, index));
            rejected(inner, MessageKey::FactsOutdated, list);
            return;
        }
        Ok(Planned::OutdatedForgotten) => {
            drop((facts, index));
            rejected(inner, MessageKey::FactsOutdated, None);
            show(inner, Query::Forgotten);
            return;
        }
        Ok(Planned::NotAllowed) => {
            drop((facts, index));
            rejected(inner, MessageKey::FactsNotAllowed, None);
            return;
        }
        Err(detail) => {
            drop((facts, index));
            crate::emit(
                inner,
                Event::UnitOpRejected {
                    error: Message::new(MessageKey::FactsNotSaved).arg("detail", detail),
                    list: None,
                },
            );
            return;
        }
    };
    let written = crate::write(inner, ops).await;
    drop((facts, index));
    if let Err(detail) = written {
        crate::emit(
            inner,
            Event::UnitOpRejected {
                error: Message::new(MessageKey::FactsNotSaved).arg("detail", detail),
                list: None,
            },
        );
        return;
    }
    // 印を解くは、今の単位を変えない (次の導き直しから、その値を覚えられるだけ)。ほかは、次のターンの前に
    // プロファイルを作り直させ、先読みした枠を捨てる (04 §5.4・05 §4.5)。
    let slow_next_turn = op != UnitOp::Unblock;
    if slow_next_turn {
        crate::profile::invalidate(inner);
    }
    crate::ledgers::derive::touch(inner);
    crate::ledgers::keys::touch(inner);
    crate::ledgers::unit_keys::touch(inner);
    // 指示を足したらすぐ導き直す (04 §7.5 の「指示を作る細目」)。
    catch_up(inner).await;
    let list = inner
        .store
        .read()
        .ok()
        .and_then(|r| current_list(inner, &r));
    match list {
        Some(list) => crate::emit(
            inner,
            Event::UnitsUpdated {
                op,
                list,
                slow_next_turn,
            },
        ),
        None => rejected(inner, MessageKey::FactsDisabled, None),
    }
    if op == UnitOp::Unblock {
        show(inner, Query::Forgotten);
    }
}

/// 依頼を照合して、足す指示を決める (ロックの下で)。
fn plan(inner: &Inner, req: &OpRequest) -> Result<Planned, String> {
    let r = inner.store.read().map_err(|e| e.to_string())?;
    if let OpRequest::Unblock(target) = req {
        let listed = forgotten(&r).ok_or("the directives could not be read")?;
        if !listed.iter().any(|f| f.target == *target) {
            return Ok(Planned::OutdatedForgotten);
        }
        return directives(
            inner,
            vec![release_body(DirectiveOp::Unblock, target.directive)],
        );
    }
    // 導出が今の入力で済んでいなければ、行を照合できない (一覧を出し直させる)。
    if !crate::ledgers::derive::units_current(inner, &r) {
        return Ok(Planned::Outdated(current_list(inner, &r)));
    }
    let (units, set, key) = materials(inner, &r).ok_or("the units could not be read")?;
    let outdated = || Ok(Planned::Outdated(current_list(inner, &r)));
    let bodies = match req {
        OpRequest::Private { target, scope } => {
            let Some(u) = find_unit(&units, target) else {
                return outdated();
            };
            if !target.forgettable() || !target.private_scopes().contains(scope) {
                return Ok(Planned::NotAllowed);
            }
            // すでに同じか広い範囲で利用者が選んだ private なら、足さない。
            let chosen = private_info(&set, &key, u).is_some_and(|i| {
                i.causes.iter().any(|c| {
                    matches!(c, PrivateCause::Chosen { scope: s } if s == scope || *s == ApiScope::Successors)
                })
            });
            if chosen {
                return Ok(Planned::NotAllowed);
            }
            let scope = match scope {
                ApiScope::Successors => evorag_memory::PrivateScope::Successors,
                ApiScope::ValueOnly => evorag_memory::PrivateScope::ValueOnly,
            };
            vec![private_body(&key, u, scope)]
        }
        OpRequest::PrivateOff { target, directives } => {
            let now: Vec<Id> = match target {
                UnitRowRef::Value(r) => {
                    let Some(u) = find_unit(&units, r) else {
                        return outdated();
                    };
                    privates_on(&set, &key, u)
                }
                UnitRowRef::RuleOnly(group) => {
                    let groups =
                        unit_groups(&units, &set, evorag_memory::b3::Dictionary::bundled(), &key);
                    let found = groups
                        .iter()
                        .flat_map(|g| &g.rows)
                        .find_map(|row| match row {
                            UnitRow::RuleOnly {
                                group: g,
                                directives,
                            } if g == group => Some(directives.clone()),
                            _ => None,
                        });
                    let Some(ids) = found else {
                        return outdated();
                    };
                    ids
                }
            };
            let mut asked = directives.clone();
            asked.sort();
            asked.dedup();
            if now != asked {
                return outdated();
            }
            if now.is_empty() {
                return Ok(Planned::NotAllowed);
            }
            now.into_iter()
                .map(|id| release_body(DirectiveOp::PrivateOff, id))
                .collect()
        }
        OpRequest::Accept(target) => {
            let Some(u) = find_unit(&units, target) else {
                return outdated();
            };
            if !target.acceptable() {
                return Ok(Planned::NotAllowed);
            }
            vec![adopt_body(&key, u, DirectiveOp::Accept)]
        }
        OpRequest::Revert(target) => {
            let Some(u) = find_unit(&units, target) else {
                return outdated();
            };
            if !(target.has_history() && target.state == Some(FactStatus::Superseded)) {
                return Ok(Planned::NotAllowed);
            }
            vec![adopt_body(&key, u, DirectiveOp::Revert)]
        }
        OpRequest::Unblock(_) => unreachable!("handled above"),
    };
    directives(inner, bodies)
}

/// 指示の本体を、1 つの依頼の書き込みにする。
fn directives(inner: &Inner, bodies: Vec<DirectiveBody>) -> Result<Planned, String> {
    let w = crate::writes(inner);
    let mut ops = Vec::new();
    for b in &bodies {
        let (_, o) = w.directive(b).map_err(|e| e.to_string())?;
        ops.extend(o);
    }
    Ok(Planned::Write(ops))
}
