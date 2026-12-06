//! v0.5 の根の単位への照会 (07 §3 の `/memory`・`/memory history`・`/memory forgotten`、04 §7.1・§7.5)。
//!
//! 一覧は記録した単位から作る (導き直しを待たずに出すため)。導出が今の入力で済んでいない間は注記
//! ([`UnitsNote::Deriving`]) を付ける。操作 (忘れるなど) は、ロックの下で今の入力から導き直した結果で照合し、
//! 一覧と食い違えば「一覧が更新されました」で新しい一覧を返す (04 §7.1 の「番号」)。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use evorag_memory::govern::{ForgetOptions, ForgetWarning};

use evorag_memory::derive::DerivedUnit;
use evorag_memory::govern::{
    adopt_body, find_unit, pin_body, pins_on, private_body, private_info, privates_on,
    release_body, unit_groups_ranked, unit_history,
};
use evorag_memory::{
    DirectiveBody, DirectiveOp, KIND_DIRECTIVE, KIND_PROPOSAL, KIND_SEGMENT, KIND_SESSION,
    KIND_TURN, KIND_UNIT, LOOKUP_LEDGER_SEGMENT, SessionBody, TurnBody, UnitBody,
};
use evorag_store::key::Part;
use evorag_store::reset::ImportSource;
use evorag_store::{LookupRange, Read, ReadTxn, WriteOp, WriteRequest, meta};
use evorag_types::api::{
    Event, ForgetOptions as ApiForgetOptions, ForgetPlanHash, ForgetSample, ForgottenAspect,
    ForgottenRef, ForgottenUnit, OldRootInside, OldRootNotice, OldRootState, OldRootStatus,
    PrivateCause, PrivateScope as ApiScope, UnitForgetPreview, UnitForgetWarning, UnitGroupKey,
    UnitHistory, UnitList, UnitOp, UnitRef, UnitRow, UnitRowRef, UnitStatus, UnitSubject,
    UnitsNote,
};
use evorag_types::{Id, Message, MessageKey};

use crate::Inner;

/// 照会の種類。
pub(crate) enum Query {
    Units,
    History(UnitGroupKey),
    Forgotten,
    /// 話題の群を開く (`/memory topic`、v0.6)。
    Topic(Id),
    /// 時系列 (`/memory timeline`、v0.6)。
    Timeline(evorag_types::api::TimelineScope),
}

/// 照会に答える (裏のスレッドで記録を読む)。
pub(crate) fn show(inner: &Arc<Inner>, q: Query) {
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
        Query::Topic(id) => Event::TopicInfo {
            topic: crate::organize::topic_view(inner, &r, id),
            list: current_list(inner, &r),
        },
        Query::Timeline(scope) => Event::TimelineInfo {
            timeline: crate::organize::timeline_view(inner, &r, &scope),
            list: current_list(inner, &r),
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
        unit_groups_ranked(
            &units,
            &set,
            evorag_memory::b3::Dictionary::bundled(),
            &key,
            inner.switches.priority,
        )
    };
    // 優先度を切っていて固定した行があれば、固定が効かないことを示す (07 §4.2 の「機能ごとのスイッチの約束」)。
    let pinned = groups
        .iter()
        .flat_map(|g| &g.rows)
        .any(|r| matches!(r, UnitRow::Value { pinned: true, .. }));
    if !inner.switches.priority && pinned {
        notes.push(UnitsNote::PriorityOff);
    }
    Some(UnitList {
        groups,
        notes,
        pending_segments: pending_segments(r),
        old_root: old_root(r),
        unmatched_imported_privates: unmatched_imported_privates(inner, r),
        outline: crate::organize::outline(inner, r),
    })
}

/// どの単位にも当たらなかった取り込みの private の数 (04 §7.5 の「取り込んだ指示の位置」。`doctor` と同じ数え方)。
/// 取り込んだ根でない・導出の前・鍵が使えない・指示を読めないときは 0 (鍵と導き直しの途中は、一覧の頭の注記が示す)。
fn unmatched_imported_privates(inner: &Inner, r: &ReadTxn<'_>) -> usize {
    match crate::ledgers::derive::imported_privates(r, inner.language, inner.facts_key.key()) {
        Ok(crate::ledgers::derive::ImportedPrivates::Unmatched(n)) => n,
        _ => 0,
    }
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
        // 古い根と退避の置き場所は、処分の前の確かめ (`old_root.rs`) が見る。
        unreadable_backups: Vec::new(),
        reasons: Vec::new(),
        seen: None,
        backup_dir: None,
        outside_backups: Vec::new(),
        inside: OldRootInside::default(),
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
                    UnitSubject::User
                } else {
                    UnitSubject::Named(e.to_owned())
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
    /// `/memory pin` (v0.6、04 §5.8)。
    Pin(UnitRef),
    /// `/memory pin off` (v0.6)。
    PinOff(UnitRef),
}

impl OpRequest {
    fn op(&self) -> UnitOp {
        match self {
            Self::Private { .. } => UnitOp::Private,
            Self::PrivateOff { .. } => UnitOp::PrivateOff,
            Self::Accept(_) => UnitOp::Accept,
            Self::Revert(_) => UnitOp::Revert,
            Self::Unblock(_) => UnitOp::Unblock,
            Self::Pin(_) => UnitOp::Pin,
            Self::PinOff(_) => UnitOp::PinOff,
        }
    }
}

/// 照合の結果。
enum Planned {
    /// 足す指示の書き込み。
    Write(Vec<WriteOp>),
    /// 指した行が変わった (同じ読み取りで作った新しい一覧を返す)。
    Outdated(Option<Box<UnitList>>),
    /// 忘れた単位の一覧で指した行が変わった。
    OutdatedForgotten,
    /// 操作の前提が合わない (private でない行への `/private off` など)。
    NotAllowed,
    /// 何もしない (すでに固定した行への `/memory pin` など、07 §3)。知らせの文言を持つ。
    Nothing(MessageKey),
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
            rejected(inner, MessageKey::FactsOutdated, list.map(|l| *l));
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
        Ok(Planned::Nothing(key)) => {
            drop((facts, index));
            rejected(inner, key, None);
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
    // 印を解くは、今の単位を変えない (次の導き直しから、その値を覚えられるだけ)。固定と固定の解除は private の
    // 印を変えないので、プロファイルを差し替えず、検索の鍵もふるい直さない (固定は差し替えの時機にだけ効く、
    // 04 §5.4 の「作り直す時機」)。ほかは、次のターンの前にプロファイルを作り直させ、先読みした枠を捨てる
    // (04 §5.4・05 §4.5)。
    let slow_next_turn = !matches!(op, UnitOp::Unblock | UnitOp::Pin | UnitOp::PinOff);
    if slow_next_turn {
        crate::profile::invalidate(inner);
    }
    crate::ledgers::derive::touch(inner);
    crate::ledgers::keys::touch(inner);
    crate::ledgers::unit_keys::touch(inner);
    // 指示を足したらすぐ導き直す (04 §7.5 の「指示を作る細目」)。
    catch_up(inner).await;
    if slow_next_turn {
        // 検索の鍵 (区切りの鍵と単位の鍵) も、導き直した単位の private の印で、操作の中でふるい直す (04 §7.1 の表の
        // 「プロファイルと検索の鍵から外し」、§7.5。`/private off` の後の次のターンで戻す、AC-FR-317-3)。裏の処理の
        // 手順を待つと、その前に送るターンの検索が、private にした値の鍵に当たる。
        crate::ledgers::keys::sync(inner).await;
        crate::ledgers::unit_keys::sync(inner).await;
        // 単位の索引も、導き直した単位で操作の中で作り直す (05 §2.5 の「忘れる・削除の後」)。
        crate::ledgers::unit_index::sync(inner).await;
    }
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
        return Ok(Planned::Outdated(current_list(inner, &r).map(Box::new)));
    }
    let (units, set, key) = materials(inner, &r).ok_or("the units could not be read")?;
    let outdated = || Ok(Planned::Outdated(current_list(inner, &r).map(Box::new)));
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
                    let groups = unit_groups_ranked(
                        &units,
                        &set,
                        evorag_memory::b3::Dictionary::bundled(),
                        &key,
                        inner.switches.priority,
                    );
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
            if !(target.has_history() && target.state == Some(UnitStatus::Superseded)) {
                return Ok(Planned::NotAllowed);
            }
            vec![adopt_body(&key, u, DirectiveOp::Revert)]
        }
        OpRequest::Pin(target) => {
            let Some(u) = find_unit(&units, target) else {
                return outdated();
            };
            // 当てられるのは値の行 (今の値・`Contested` の値・自由記述の属性・出来事・予定、07 §3)。
            if !target.forgettable() {
                return Ok(Planned::NotAllowed);
            }
            if u.body.pinned {
                return Ok(Planned::Nothing(MessageKey::UiFactsPinAlready));
            }
            vec![pin_body(&key, u)]
        }
        OpRequest::PinOff(target) => {
            let Some(u) = find_unit(&units, target) else {
                return outdated();
            };
            if !target.forgettable() {
                return Ok(Planned::NotAllowed);
            }
            // その行に効いているすべての `pin` を解く (04 §7.5 の `pin_off`)。
            let ids = pins_on(&set, &key, u);
            if !u.body.pinned || ids.is_empty() {
                return Ok(Planned::Nothing(MessageKey::UiFactsPinNotPinned));
            }
            ids.into_iter()
                .map(|id| release_body(DirectiveOp::PinOff, id))
                .collect()
        }
        OpRequest::Unblock(_) => unreachable!("handled above"),
    };
    // private になる・外れる単位を持つ話題の群を消して作り直させる (04 §7.2 の「v0.6 の置き場所の当て方」)。読むとき
    // にも、群の単位が今 private でないことを確かめる (04 §5.7 の「読むとき」)。
    // 後継まで効く範囲と、指示を解くときは、同じ (entity, 属性) の単位すべてを対象にする (広い側。印の付く・外れる
    // 単位を漏らさないため)。
    let same_group = |entity: &str, aspect: &str| -> std::collections::BTreeSet<Id> {
        units
            .iter()
            .filter(|u| u.body.entity == entity && u.body.aspect == aspect)
            .map(|u| u.id)
            .collect()
    };
    let touched: std::collections::BTreeSet<Id> = match req {
        OpRequest::Private {
            target,
            scope: ApiScope::ValueOnly,
        } => std::iter::once(target.unit).collect(),
        OpRequest::Private { target, .. }
        | OpRequest::PrivateOff {
            target: UnitRowRef::Value(target),
            ..
        } => {
            let mut t: std::collections::BTreeSet<Id> = std::iter::once(target.unit).collect();
            if let Some(u) = find_unit(&units, target) {
                t.extend(same_group(&u.body.entity, &u.body.aspect));
            }
            t
        }
        OpRequest::PrivateOff {
            target: UnitRowRef::RuleOnly(group),
            ..
        } => units
            .iter()
            .filter(|u| {
                evorag_memory::govern::unit_ref(u).entity == group.subject
                    && u.body.aspect == group.attribute
            })
            .map(|u| u.id)
            .collect(),
        _ => std::collections::BTreeSet::new(),
    };
    let organize =
        evorag_memory::topic_deletes_for(&r, &touched, &std::collections::BTreeSet::new())
            .map_err(|e| e.to_string())?;
    // 指示の entity に、使っている entity の別名で写した前の呼び名を `aliases` として持たせる (04 §7.5、13 §6.5 の
    // 作りの細目 (M6.8)。別名の採用を戻して写さなくなっても、この指示が前の呼び名の単位に当たり続けるため)。
    let mut bodies = bodies;
    if bodies.iter().any(|b| b.entity.is_some()) {
        let renamed =
            crate::ledgers::derive::renamed_now(inner).ok_or("the units could not be derived")?;
        for b in &mut bodies {
            b.aliases = crate::ledgers::derive::aliases_of(&renamed, b.entity.as_deref());
        }
    }
    let mut planned = directives(inner, bodies)?;
    if let Planned::Write(ops) = &mut planned {
        ops.extend(organize);
    }
    Ok(planned)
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

fn forget_rejected(
    inner: &Inner,
    key: MessageKey,
    preview: Option<UnitForgetPreview>,
    list: Option<UnitList>,
) {
    crate::emit(
        inner,
        Event::UnitForgetRejected {
            error: Message::new(key),
            preview: preview.map(Box::new),
            list,
        },
    );
}

/// 見本と実行に共通の、依頼を受け付けるかの確かめ。受け付けなければ断りを知らせて `None`。
fn forget_options(inner: &Inner, options: ApiForgetOptions) -> Option<ForgetOptions> {
    if inner.facts_key.key().is_none() {
        forget_rejected(inner, MessageKey::FactsDisabled, None, None);
        return None;
    }
    // 「ほかのターンの一致もまとめて伏せる」(`others`) は v0.6 から計画に入れた (04 §7.1 の「v0.6 で入れるもの」)。
    Some(ForgetOptions {
        redact: options.redact,
        history: options.history,
        echo: options.echo,
        others: options.others,
    })
}

fn warning(w: ForgetWarning) -> UnitForgetWarning {
    match w {
        ForgetWarning::Unreadable(t) => UnitForgetWarning::UnreadableTurn(t),
        ForgetWarning::StaleAnchor(t) => UnitForgetWarning::StaleAnchor(t),
        ForgetWarning::Mismatch(t) => UnitForgetWarning::ValueMismatch(t),
        ForgetWarning::NoTrace(t) => UnitForgetWarning::NoTrace(t),
    }
}

fn role(r: evorag_memory::TurnRole) -> evorag_types::api::Role {
    match r {
        evorag_memory::TurnRole::User => evorag_types::api::Role::User,
        evorag_memory::TurnRole::Assistant => evorag_types::api::Role::Assistant,
        _ => evorag_types::api::Role::System,
    }
}

/// 計画から見本を作る。
pub(crate) fn preview_of(
    inner: &Inner,
    target: &UnitRef,
    options: ApiForgetOptions,
    ready: &crate::ledgers::forget::Ready,
    old_root: OldRootState,
) -> UnitForgetPreview {
    let plan = &ready.plan;
    // 見本の行 (04 §7.1 の「見本の行」): 伏せ字か `[非表示]` にする範囲ごとに 1 行。伏せ字のターンは伏せ字の印で、
    // 伏せ字にしないターンは `[非表示]` の印で、まとめた範囲を置き換える。
    let mut ranges: BTreeMap<Id, Vec<std::ops::Range<usize>>> = BTreeMap::new();
    for t in &plan.turns {
        ranges
            .entry(t.id)
            .or_default()
            .extend(t.ranges.iter().cloned());
    }
    for h in &plan.directive.hidden {
        ranges
            .entry(h.turn)
            .or_default()
            .push(h.start as usize..h.end as usize);
    }
    let marker = if plan.directive.redact {
        evorag_memory::redaction_marker(inner.language.as_str())
    } else {
        evorag_memory::hidden_marker(inner.language.as_str())
    };
    let mut samples: Vec<ForgetSample> = Vec::new();
    let mut others: Vec<ForgetSample> = Vec::new();
    let mut other_turns: std::collections::BTreeSet<Id> = std::collections::BTreeSet::new();
    for (turn, rs) in &ranges {
        let Some((r, before)) = ready.before_texts.get(turn) else {
            continue;
        };
        let theirs = plan.others.get(turn);
        for line in evorag_memory::govern::sample_lines(before, rs, marker) {
            // 範囲がすべて `others` で足した範囲の中にあれば「ほかのターン」の行 (根拠の文の外の範囲を含む)。
            let other = theirs.is_some_and(|os| {
                os.iter()
                    .any(|o| o.start <= line.range.start && line.range.end <= o.end)
            });
            let sample = ForgetSample {
                turn: *turn,
                role: role(*r),
                before: line.before,
                after: line.after,
                other,
            };
            if other {
                other_turns.insert(*turn);
                others.push(sample);
            } else {
                samples.push(sample);
            }
        }
    }
    // ほかのターンの範囲は、件数と、最初の 5 行だけを示す (残りは件数)。
    const OTHER_LINES: usize = 5;
    let counts = evorag_types::api::ForgetOthers {
        turns: other_turns.len(),
        matches: others.len(),
        more: others.len().saturating_sub(OTHER_LINES),
        unplaced: plan.others_unplaced.len(),
    };
    samples.extend(others.into_iter().take(OTHER_LINES));
    UnitForgetPreview {
        target: target.clone(),
        options,
        samples,
        forgotten: ready
            .forgotten
            .iter()
            .map(crate::ledgers::forget::label)
            .collect(),
        history_values: ready.facts.history_values,
        affected: ready
            .affected
            .iter()
            .map(crate::ledgers::forget::label)
            .collect(),
        rising: ready
            .rising
            .iter()
            .map(crate::ledgers::forget::label)
            .collect(),
        others: counts,
        unredacted_sources: plan.unredacted.clone(),
        skipped_unreadable: ready.facts.skipped_unreadable,
        old_root: match old_root {
            OldRootState::Kept(n) => Some(n),
            _ => None,
        },
        plan: Ok(ForgetPlanHash::new(ready.hash.clone())),
    }
}

/// 中止の見本 (計画は無い)。
fn aborted_preview(
    target: &UnitRef,
    options: ApiForgetOptions,
    warnings: &[ForgetWarning],
    facts: &crate::ledgers::forget::Facts,
    old_root: OldRootState,
) -> UnitForgetPreview {
    UnitForgetPreview {
        target: target.clone(),
        options,
        samples: Vec::new(),
        forgotten: vec![crate::ledgers::forget::label(&facts.unit)],
        history_values: facts.history_values,
        affected: Vec::new(),
        rising: Vec::new(),
        others: evorag_types::api::ForgetOthers::default(),
        unredacted_sources: Vec::new(),
        skipped_unreadable: facts.skipped_unreadable,
        old_root: match old_root {
            OldRootState::Kept(n) => Some(n),
            _ => None,
        },
        plan: Err(warnings.iter().copied().map(warning).collect()),
    }
}

/// 忘れるの見本を求める (`/forget` の確認の画面、04 §7.1)。記録は変えない。最後の求めにだけ答える。
pub(crate) fn preview(inner: &Arc<Inner>, target: UnitRef, options: ApiForgetOptions) {
    let Some(opts) = forget_options(inner, options) else {
        return;
    };
    let seq = inner.forget_preview_seq.fetch_add(1, Ordering::SeqCst) + 1;
    let latest = move |inner: &Inner| inner.forget_preview_seq.load(Ordering::SeqCst) == seq;
    let worker = inner.clone();
    let task = tokio::spawn(async move {
        // 計画は、今の入力で導いた結果で立てる。見本を出す前に、記録した単位も今の入力にそろえる。
        catch_up(&worker).await;
        if !latest(&worker) {
            return;
        }
        let w = worker.clone();
        let t = target.clone();
        let made = tokio::task::spawn_blocking(move || {
            let outcome = crate::ledgers::forget::plan(&w, &t, opts)?;
            let r = w.store.read().map_err(|e| e.to_string())?;
            let root = old_root(&r);
            let list = current_list(&w, &r);
            Ok::<_, String>(match outcome {
                crate::ledgers::forget::Outcome::Missing => Err((MessageKey::FactsOutdated, list)),
                crate::ledgers::forget::Outcome::NotAValue => {
                    Err((MessageKey::FactsNotAllowed, None))
                }
                crate::ledgers::forget::Outcome::Aborted { warnings, facts } => {
                    Ok(aborted_preview(&t, options, &warnings, &facts, root))
                }
                crate::ledgers::forget::Outcome::Ready(ready) => {
                    Ok(preview_of(&w, &t, options, &ready, root))
                }
            })
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);
        if !latest(&worker) {
            return;
        }
        match made {
            Ok(Ok(preview)) => crate::emit(&worker, Event::UnitForgetPreviewInfo { preview }),
            Ok(Err((key, list))) => forget_rejected(&worker, key, None, list),
            Err(detail) => crate::emit(
                &worker,
                Event::UnitForgetRejected {
                    error: Message::new(MessageKey::FactsNotSaved).arg("detail", detail),
                    preview: None,
                    list: None,
                },
            ),
        }
    });
    inner
        .background
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(task);
}

/// 単位を忘れる (`/forget`、04 §7.1〜§7.3)。結果は `UnitForgotten` か `UnitForgetRejected` で知らせる。
///
/// 命令の待ち行列の中で (task を出す前に) 忘れるの途中の印を立てる。印が立っている間は、発話と先読みを受け付け
/// ない (04 §7.1 の「受け付けないとき」、05 §4.5)。
pub(crate) fn forget(
    inner: &Arc<Inner>,
    target: UnitRef,
    options: ApiForgetOptions,
    plan: ForgetPlanHash,
) {
    let Some(opts) = forget_options(inner, options) else {
        return;
    };
    // 古い根が残っている間は断る (古い根には忘れる値が残るため、04 §7.1 の「古い根の処分を先に求める」)。
    let kept = inner
        .store
        .read()
        .is_ok_and(|r| matches!(old_root(&r), OldRootState::Kept(_)));
    if kept {
        forget_rejected(inner, MessageKey::ForgetOldRootKept, None, None);
        return;
    }
    let guard = crate::forget_ops::Forgetting::start(inner);
    let worker = inner.clone();
    let task = tokio::spawn(async move {
        let done = execute_forget(&worker, &target, options, opts, plan.as_str()).await;
        // 結果を知らせる前に印を下ろす (知らせを受けた画面がすぐに送った発話を断らないため)。
        drop(guard);
        match done {
            Forgot::Done {
                turns,
                journal_pending,
            } => {
                let shown = crate::current_session(&worker)
                    .map(|s| (s, crate::forget_ops::reread(&worker, s, &turns)));
                if let Some((session, views)) = shown
                    && !views.is_empty()
                {
                    crate::emit(
                        &worker,
                        Event::TurnsRedacted {
                            session,
                            turns: views,
                        },
                    );
                }
                let list = worker
                    .store
                    .read()
                    .ok()
                    .and_then(|r| current_list(&worker, &r));
                crate::emit(
                    &worker,
                    Event::UnitForgotten {
                        list,
                        redacted: turns.len(),
                        journal_pending,
                        broken: crate::forget_ops::broken_entries(&worker).len(),
                        slow_next_turn: true,
                    },
                );
                crate::forgets::emit_state(&worker);
                // 飛んでいる先読みを止め、止まったことを確かめてから、スロットのキャッシュの消去を求める (05 §4.5)。
                if let Some(h) = worker.pre.bump() {
                    let _ = h.await;
                }
                crate::forget_ops::erase_slots(&worker).await;
            }
            Forgot::Rejected { key, preview, list } => {
                forget_rejected(&worker, key, preview.map(|p| *p), list.map(|l| *l))
            }
            Forgot::Failed(detail) => crate::emit(
                &worker,
                Event::UnitForgetRejected {
                    error: Message::new(MessageKey::FactsNotSaved).arg("detail", detail),
                    preview: None,
                    list: None,
                },
            ),
        }
    });
    inner
        .background
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(task);
}

/// 忘れるの結果。
enum Forgot {
    Done {
        /// 伏せ字にした・`[非表示]` の範囲を足したターン。
        turns: Vec<Id>,
        journal_pending: bool,
    },
    Rejected {
        key: MessageKey,
        preview: Option<Box<UnitForgetPreview>>,
        list: Option<Box<UnitList>>,
    },
    Failed(String),
}

/// 忘れるの前に、飛んでいる裏の LLM の要求が止まるのを待つ上限 (04 §7.2 の順。要求は接続を閉じて止めるので、
/// ふつうはすぐ。09 §4 の停止の 1 秒に余裕を足す)。
const REQUESTS_STOP: std::time::Duration = std::time::Duration::from_secs(3);

/// 書く依頼の操作・索引から除く ID・伏せたターン。
type Writing = (Vec<WriteOp>, Vec<Id>, Vec<Id>);

async fn execute_forget(
    inner: &Arc<Inner>,
    target: &UnitRef,
    options: ApiForgetOptions,
    opts: ForgetOptions,
    expect: &str,
) -> Forgot {
    if crate::is_running(inner) {
        return Forgot::Rejected {
            key: MessageKey::ForgetBusy,
            preview: None,
            list: None,
        };
    }
    // 利用者の操作として世代を進め、裏の導出と台帳の手順に段の間で手放させる (04 §4)。記録した単位を今の入力に
    // そろえてから、ロックを取る。止めた区切りの呼び出しの台帳は、忘れるの途中の印が下りるまで書かない (04 §7.2 の
    // 「止めた区切りの呼び出しの台帳」)。点 `forget_touched` は、試験がここで止めて、止めた呼び出しの保存を先に
    // 走らせるためのもの。
    inner.activity.touch();
    inner.points.mark("forget_touched");
    catch_up(inner).await;
    // 鍵の順は index_lock → facts_lock。書き手のコミットと索引から除くのを終えるまで放さない (04 §7.2)。
    let index = inner.index_lock.clone().lock_owned().await;
    let facts = inner.facts_lock.clone().lock_owned().await;
    // ロックを待つ間に生成が始まっていたら受け付けない。
    if crate::is_running(inner) {
        return Forgot::Rejected {
            key: MessageKey::ForgetBusy,
            preview: None,
            list: None,
        };
    }
    // 飛んでいる先読みと裏の LLM の要求を止め、止まったことを確かめてから、先読みの世代の番号を上げる (04 §7.2 の順。
    // 書いた後に捨てるキャッシュに、書く前の結果を足させず、書いた後に古い世代の枠を使わせない)。裏の要求は、上で
    // 世代を進めたことで止めさせてある。
    for t in inner.pre.stop() {
        let _ = t.await;
    }
    inner.points.mark("prefetch_stopped");
    // ロックを待つ間に始まった裏の手順も止めさせる。
    inner.activity.touch();
    if !inner.activity.requests_stopped(REQUESTS_STOP).await {
        tracing::warn!("background requests did not stop in time before a forget");
    }
    inner.points.mark("background_stopped");
    if let Some(h) = inner.pre.bump() {
        let _ = h.await;
    }
    let worker = inner.clone();
    let t = target.clone();
    let expect = expect.to_owned();
    let planned =
        tokio::task::spawn_blocking(move || -> Result<Result<Writing, Forgot>, String> {
            let outcome = crate::ledgers::forget::plan(&worker, &t, opts)?;
            let r = worker.store.read().map_err(|e| e.to_string())?;
            let root = old_root(&r);
            let ready = match outcome {
                crate::ledgers::forget::Outcome::Missing => {
                    return Ok(Err(Forgot::Rejected {
                        key: MessageKey::FactsOutdated,
                        preview: None,
                        list: current_list(&worker, &r).map(Box::new),
                    }));
                }
                crate::ledgers::forget::Outcome::NotAValue => {
                    return Ok(Err(Forgot::Rejected {
                        key: MessageKey::FactsNotAllowed,
                        preview: None,
                        list: None,
                    }));
                }
                crate::ledgers::forget::Outcome::Aborted { warnings, facts } => {
                    return Ok(Err(Forgot::Rejected {
                        key: MessageKey::ForgetAborted,
                        preview: Some(Box::new(aborted_preview(
                            &t, options, &warnings, &facts, root,
                        ))),
                        list: None,
                    }));
                }
                crate::ledgers::forget::Outcome::Ready(ready) => ready,
            };
            // 見本の後に会話が増えた・裏の処理で単位が変わった: 実行せずに新しい見本を出す (利用者が見ていない範囲を
            // 伏せないため)。
            if ready.hash != expect {
                return Ok(Err(Forgot::Rejected {
                    key: MessageKey::ForgetOutdated,
                    preview: Some(Box::new(preview_of(&worker, &t, options, &ready, root))),
                    list: None,
                }));
            }
            let (ops, gone) = ready.write_ops(&worker, &r)?;
            let mut turns: Vec<Id> = ready.plan.turns.iter().map(|x| x.id).collect();
            turns.extend(ready.plan.directive.hidden.iter().map(|h| h.turn));
            turns.sort_unstable();
            turns.dedup();
            Ok(Ok((ops, gone, turns)))
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|p| p);
    let (ops, gone, turns) = match planned {
        Ok(Ok(x)) => x,
        Ok(Err(rejected)) => return rejected,
        Err(detail) => return Forgot::Failed(detail),
    };
    inner.points.mark("forget_before_write");
    let outcome = match crate::write_outcome(inner, WriteRequest::conversation(ops)).await {
        Ok(o) => o,
        Err(e) => return Forgot::Failed(e),
    };
    inner.points.mark("commit");
    let journal_pending =
        crate::forgets::after_unit_forget(inner, &outcome, gone.into_iter().collect()).await;
    drop((facts, index));
    // 導出の指紋は消してあるので、すぐ導き直して書く (単位は同じ依頼で書いてある)。
    catch_up(inner).await;
    // 伏せ字にしたターンのチャンクを、今の改訂の番号で作り直す (前の番号のチャンクは同じ依頼で消してある。09 §3.5.2
    // の「検索の鍵と語彙・ベクトルの索引」の行)。本文の変わらないターン (`[非表示]` の範囲だけ) は何もしない。
    crate::index_turns(inner, None, turns.clone());
    Forgot::Done {
        turns,
        journal_pending,
    }
}
