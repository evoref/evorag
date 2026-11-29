//! v0.5 の根の単位への照会 (07 §3 の `/memory`・`/memory history`・`/memory forgotten`、04 §7.1・§7.5)。
//!
//! 一覧は記録した単位から作る (導き直しを待たずに出すため)。導出が今の入力で済んでいない間は注記
//! ([`UnitsNote::Deriving`]) を付ける。操作 (忘れるなど) は、ロックの下で今の入力から導き直した結果で照合し、
//! 一覧と食い違えば「一覧が更新されました」で新しい一覧を返す (04 §7.1 の「番号」)。旧エンジンの根
//! ([`crate::RootFormat::V04Bench`]) では断る (事実の照会は `fact_ops.rs`)。

use std::collections::BTreeSet;
use std::sync::Arc;

use evorag_memory::derive::DerivedUnit;
use evorag_memory::govern::{unit_groups, unit_history};
use evorag_memory::{
    DirectiveBody, DirectiveOp, KIND_DIRECTIVE, KIND_PROPOSAL, KIND_SEGMENT, KIND_SESSION,
    KIND_TURN, KIND_UNIT, LOOKUP_LEDGER_SEGMENT, SessionBody, TurnBody, UnitBody,
};
use evorag_store::key::Part;
use evorag_store::reset::ImportSource;
use evorag_store::{LookupRange, Read, ReadTxn, meta};
use evorag_types::api::{
    Event, FactGroupKey, FactSubject, ForgottenAspect, ForgottenRef, ForgottenUnit, OldRootNotice,
    OldRootState, OldRootStatus, UnitHistory, UnitList, UnitsNote,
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
