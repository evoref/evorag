//! v0.5 の根の単位の忘れるの計画 (04 §7.1 の「見本と計画」・「計画の細目」、§7.4 の `end`)。
//!
//! 計画は、記録した単位ではなく、今の入力で導いた結果で立てる (04 §7.4 の「比べ方の細目」)。計画を当てた入力
//! (足した忘れるの指示・伏せ字の後のターン・掃除した台帳) をメモリの上で導き直し、終える値 (`end`) が出なく
//! なるまで繰り返す (`end` を足すと導き直しの結果が変わりうるため。止め方と受け皿は 04 §7.4 の「`end` を足すとき」で、
//! 純粋な関数 [`settle_ends`] が決める)。見本は、この結果から作る。計画のハッシュ ([`plan_hash`]) は、見本と実行の
//! 間に計画が変わっていないかを確かめる。

use std::collections::{BTreeMap, HashMap};

use evorag_memory::derive::{Derived, DerivedUnit, GateCache};
use evorag_memory::govern::{
    ForgetOptions, ForgetPlan, ForgetWarning, ForgetWorld, Planned, PlannedEnd, PlannedPrivate,
    Settle, TurnView, affected_units, find_unit, plan_forget, plan_hash, rising_units, settle_ends,
    unit_ref,
};
use evorag_memory::{DirectiveBody, DirectiveOrigin, LedgerBody, Turn, TurnRole, turn_rev};
use evorag_types::Id;
use evorag_types::api::{UnitLabel, UnitRef};

use super::derive::{
    Basis, OldUnit, derive_from, long_inputs_of, read_all, revs_of, turn_inputs, unit_diff,
};
use super::keys::Choice;
use crate::Inner;

/// 計画の結果。
pub(crate) enum Outcome {
    /// 指した行の単位が、今の入力で導いた結果に無い (一覧が更新された)。
    Missing,
    /// 行が値の行でない (辞書の属性の置き換えの履歴の行など)。
    NotAValue,
    /// 中止 (理由のすべて)。
    Aborted {
        warnings: Vec<ForgetWarning>,
        facts: Box<Facts>,
    },
    Ready(Box<Ready>),
}

/// 見本に示す、計画に依らない事柄。
pub(crate) struct Facts {
    /// 指した単位。
    pub(crate) unit: DerivedUnit,
    /// まとめて忘れられる履歴の値の数。
    pub(crate) history_values: usize,
    /// 探さずに飛ばした読めないターンの数。
    pub(crate) skipped_unreadable: usize,
}

/// 実行できる計画。
pub(crate) struct Ready {
    pub(crate) facts: Facts,
    /// 忘れるの指示の ID。
    pub(crate) id: Id,
    pub(crate) plan: ForgetPlan,
    /// 足す `end` の指示 (ID と本体。きっかけは忘れるの指示)。
    pub(crate) ends: Vec<(Id, DirectiveBody)>,
    /// 忘れる単位 (導き直す前の結果から)。
    pub(crate) forgotten: Vec<DerivedUnit>,
    /// 影響するほかの単位。
    pub(crate) affected: Vec<DerivedUnit>,
    /// 繰り上がる行 (前は `Live` でなく、計画を当てて導き直した後に `Live` になる単位。v0.6、04 §7.1)。
    pub(crate) rising: Vec<DerivedUnit>,
    /// 計画を当てて導き直した結果 (実行は、これを単位として書く)。
    pub(crate) after: Derived,
    /// 伏せ字の前の本文 (ターンごと。見本の前の本文)。
    pub(crate) before_texts: HashMap<Id, (TurnRole, String)>,
    pub(crate) hash: String,
    /// 今の単位 (書く差を決める)。
    old: HashMap<Id, OldUnit>,
    /// `[非表示]` の範囲を足すターンと、読んだときの改訂の番号。
    hidden: Vec<(Id, u32)>,
}

impl Ready {
    /// 忘れるの書き込み (1 つの依頼) と、コミットの直後に索引から除く ID。単位は計画を当てて導き直した結果で
    /// 書き、導出の指紋は消す (コミットの後にすぐ導き直して書く。04 §7.2 の「core での実行」)。
    pub(crate) fn write_ops(
        &self,
        inner: &Inner,
        r: &evorag_store::ReadTxn<'_>,
    ) -> Result<(Vec<evorag_store::WriteOp>, Vec<Id>), String> {
        let writes = crate::writes(inner);
        let ledgers: Vec<(Id, &LedgerBody)> =
            self.plan.ledgers.iter().map(|l| (l.id, &l.body)).collect();
        // 索引から除く: 忘れる単位と、導き直して消える・変わる単位の鍵 (単位の ID)、掃除した台帳の区切りの鍵。
        let mut index_ids: Vec<Id> = self.plan.forgotten.clone();
        index_ids.extend(self.affected.iter().map(|u| u.id));
        index_ids.extend(self.plan.ledgers.iter().filter_map(|l| l.body.segment));
        index_ids.sort_unstable();
        index_ids.dedup();
        let key = inner
            .facts_key
            .key()
            .ok_or("the forget key is unavailable")?;
        // 話題の群: 消える単位 (忘れる単位と影響するほかの単位、導き直して無くなる単位) を持つ群を消し、整理の指紋を
        // 消す (04 §7.2 の「v0.6 の置き場所の当て方」)。見出しの台帳は `unit_forget_ops` の掃除できない台帳の走査が
        // 消し、その群も消す (04 §5.7 の作りの細目 (M6.5))。消す群の ID は、索引と退避の整理の job に入れるため、
        // `unit_forget_ops` に渡す ID に先に入れる (見出しの台帳の群は、走査の結果を見て足し、もう一度組み立てる)。
        let mut gone: std::collections::BTreeSet<Id> =
            self.plan.forgotten.iter().copied().collect();
        gone.extend(self.affected.iter().map(|u| u.id));
        let kept: std::collections::HashSet<Id> = self.after.units.iter().map(|u| u.id).collect();
        gone.extend(self.old.keys().filter(|id| !kept.contains(id)).copied());
        let mut topic_ops =
            evorag_memory::topic_deletes_for(r, &gone, &std::collections::BTreeSet::new())
                .map_err(|e| e.to_string())?;
        let topic_ids = |ops: &[evorag_store::WriteOp]| -> Vec<Id> {
            ops.iter()
                .filter_map(|op| match op {
                    evorag_store::WriteOp::Delete { kind, id }
                        if kind == evorag_memory::KIND_TOPIC =>
                    {
                        Some(*id)
                    }
                    _ => None,
                })
                .collect()
        };
        let build = |ids: &[Id]| {
            evorag_memory::unit_forget_ops(
                r,
                &evorag_memory::UnitForgetWrite {
                    writes: &writes,
                    key,
                    forget: (self.id, &self.plan.directive),
                    ends: &self.ends,
                    turns: &self.plan.turns,
                    hidden: &self.hidden,
                    ledgers: &ledgers,
                    index_ids: ids,
                    marker: evorag_memory::redaction_marker(inner.language.as_str()),
                },
            )
            .map_err(|e| e.to_string())
        };
        let mut ids = index_ids.clone();
        ids.extend(topic_ids(&topic_ops));
        let mut made = build(&ids)?;
        let mut probe = made.ops.clone();
        probe.extend(topic_ops.iter().cloned());
        let titled =
            evorag_memory::topic_deletes_for_titles(r, &probe).map_err(|e| e.to_string())?;
        let more = topic_ids(&titled);
        if !more.is_empty() {
            ids.extend(more);
            made = build(&ids)?;
            topic_ops.extend(titled);
        }
        let mut ops = made.ops;
        let (groups, _) = unit_diff(inner, &self.after.units, &self.old)?;
        ops.extend(groups.into_iter().flatten());
        ops.push(evorag_store::WriteOp::SetDeriveFingerprint(None));
        ops.extend(topic_ops);
        // 別名の鍵 (04 §5.9 の「忘れる・private・削除」): 対象のターン (伏せ字・`[非表示]`・忘れた単位の根拠) を
        // きっかけか目当てに持つ別名と、きっかけの問いに忘れる値がある別名を、同じ依頼で消す。
        let d = &self.plan.directive;
        let mut turns: std::collections::BTreeSet<Id> = d
            .turns
            .iter()
            .copied()
            .chain(d.redactions.iter().map(|x| x.turn))
            .chain(d.hidden.iter().map(|x| x.turn))
            .chain(self.plan.turns.iter().map(|t| t.id))
            .collect();
        turns.extend(
            self.forgotten
                .iter()
                .flat_map(|u| u.body.anchors.iter().map(|a| a.turn)),
        );
        let vks: std::collections::BTreeSet<evorag_memory::ValueKey> = d
            .vks
            .iter()
            .filter_map(|h| evorag_memory::ValueKey::from_hex(h))
            .collect();
        // 別名と学習の事例・候補 (04 §7.9、§5.10): 対象のターンか忘れる値の鍵に当たるもの (学習の候補は支えがすべて
        // 消えるもの。段 3 の候補は支えの一部でも当たるもの、13 §12) を、同じ依頼で消す (v0.6、M6.7・M6.8)。起動の当て直し (`forgets.rs`) と同じ判定にするため、効いている
        // すべての忘れる (この操作の分を足す。印を解いた忘れるは解く前の記録にだけ当てる) で判定する。
        let set = crate::ledgers::directive_set(r, inner.language);
        let mut all_turns = turns.clone();
        let mut forgets = vec![evorag_memory::PurgeForget {
            vks: &vks,
            unblocked: None,
        }];
        if let Some(set) = set.as_ref() {
            for f in set.forgets() {
                all_turns.extend(f.targets().iter().copied());
                forgets.push(evorag_memory::PurgeForget {
                    vks: f.vks(),
                    unblocked: f.unblocked(),
                });
            }
        }
        ops.extend(crate::aliases::forget_deletes(r, key, &all_turns, &forgets));
        let before = evorag_memory::UnitKeys::of(
            self.old.values().filter_map(|o| o.as_ref().map(|(_, b)| b)),
            Some(key),
        );
        let vanished = before.minus(&evorag_memory::UnitKeys::of(
            self.after.units.iter().map(|u| &u.body),
            Some(key),
        ));
        ops.extend(
            evorag_learn::purge::forget_deletes(
                r,
                &evorag_memory::LearningPurge {
                    turns: &all_turns,
                    forgets: &forgets,
                    vanished: &vanished,
                },
            )
            .map_err(|e| e.to_string())?,
        );
        Ok((ops, made.index_ids))
    }
}

/// 行 `target` を忘れる計画を立てる (読み取りだけ。記録は変えない)。読めなければ `Err`。
pub(crate) fn plan(
    inner: &Inner,
    target: &UnitRef,
    options: ForgetOptions,
) -> Result<Outcome, String> {
    let key = inner
        .facts_key
        .key()
        .ok_or("the forget key is unavailable")?
        .clone();
    let snap = read_all(&inner.store).ok_or("the records could not be read")?;
    let choice = Choice::of(inner);
    let basis = Basis {
        key: &key,
        lang: inner.language,
        choice: &choice,
    };
    let revs = revs_of(&snap.turns);
    let long = long_inputs_of(&snap.turns);
    let turns = turn_inputs(&snap.turns, &snap.chains, &long);
    let mut cache = GateCache::default();
    let before = derive_from(
        &basis,
        &snap.ledgers,
        &turns,
        &snap.directives,
        &revs,
        &mut cache,
    );
    let Some(unit) = find_unit(&before.units, target).cloned() else {
        return Ok(Outcome::Missing);
    };
    // 「ほかのターンの一致もまとめて伏せる」(`others`、v0.6) は、すべてのセッションの発話と応答を探す (04 §7.1)。読めない
    // ターン (封筒か本体を読めない・`v` が新しい記録) は探さずに飛ばし、その数を見本に示す。
    let (all_turns, skipped_unreadable) = if options.others {
        every_turn(inner, &snap.turns)?
    } else {
        (snap.turns.clone(), 0)
    };
    let facts = Facts {
        history_values: history_values(&before, &unit),
        skipped_unreadable,
        unit,
    };
    let views = views(&all_turns);
    let ledgers: Vec<(Id, LedgerBody)> = {
        let mut all: Vec<(Id, LedgerBody)> = snap.ledgers.values().flatten().cloned().collect();
        all.sort_by_key(|(id, _)| *id);
        all
    };
    let rules = evorag_memory::b3::Rules::bundled();
    let resolve = |s: &str| rules.resolve_entity(s);
    let marker = evorag_memory::redaction_marker(inner.language.as_str());
    let world = ForgetWorld {
        key: &key,
        marker,
        before: &before,
        directives: &snap.directives,
        ledgers: &ledgers,
        turns: &views,
        resolve: &resolve,
    };
    let id = inner.ids.next_id();
    let mut plan = match plan_forget(&world, &facts.unit, options, id).map_err(|e| e.to_string())? {
        Planned::Ready(p) => *p,
        Planned::Aborted(warnings) => {
            return Ok(Outcome::Aborted {
                warnings,
                facts: Box::new(facts),
            });
        }
        Planned::NotAValue => return Ok(Outcome::NotAValue),
    };
    // 指示の entity に、使っている entity の別名で写した前の呼び名を `aliases` として持たせる (04 §7.5、13 §6.5 の
    // 作りの細目 (M6.8))。足す `end` も同じ。
    plan.directive.aliases =
        super::derive::aliases_of(&before.renamed, plan.directive.entity.as_deref());
    // 計画を当てた入力。
    let mut directives = snap.directives.clone();
    directives.push((id, plan.directive.clone()));
    let mut by_segment = snap.ledgers.clone();
    for l in &plan.ledgers {
        for list in by_segment.values_mut() {
            for (lid, body) in list.iter_mut() {
                if *lid == l.id {
                    body.clone_from(&l.body);
                }
            }
        }
    }
    // 伏せ字にするターンの長い一度の入力の範囲は、伏せ字の後の位置に写す (書くときと同じ、04 §7.3)。
    let long_after: BTreeMap<Id, Vec<std::ops::Range<usize>>> = plan
        .turns
        .iter()
        .filter_map(|t| {
            let ranges = long.get(&t.id)?;
            Some((t.id, t.redaction()?.remap_ranges(ranges, marker)))
        })
        .collect();
    let mut turns_after = turns.clone();
    let mut revs_after = revs.clone();
    for t in &plan.turns {
        if let Some(input) = turns_after.get_mut(&t.id) {
            input.text = &t.text;
            input.rev = t.rev_after;
            if let Some(r) = long_after.get(&t.id) {
                input.long_inputs = r;
            }
        }
        revs_after.insert(t.id, t.rev_after);
    }
    // 終える値 (`end`、きっかけは忘れるの指示) を足して導き直すことを、足すものが無くなるまで繰り返す (止め方と受け皿
    // は 04 §7.4 の「`end` を足すとき」)。
    let mut ends: Vec<(Id, DirectiveBody)> = Vec::new();
    let settled = settle_ends(
        Settle {
            before: &before,
            key: &key,
            origin: DirectiveOrigin::User,
            privates: false,
            directives: &snap.directives,
        },
        |found, _| {
            for e in found {
                let mut b = e.body();
                b.cause = Some(id);
                b.aliases = super::derive::aliases_of(&before.renamed, b.entity.as_deref());
                let eid = inner.ids.next_id();
                directives.push((eid, b.clone()));
                ends.push((eid, b));
            }
            derive_from(
                &basis,
                &by_segment,
                &turns_after,
                &directives,
                &revs_after,
                &mut cache,
            )
        },
    )
    .map_err(|_| "the forget ends do not settle".to_owned())?;
    log_fallback("forget", settled.fallback);
    let after = settled.after;
    let affected: Vec<DerivedUnit> = affected_units(&before, &after, &plan.forgotten)
        .into_iter()
        .cloned()
        .collect();
    let affected_ids: Vec<Id> = affected.iter().map(|u| u.id).collect();
    let rising: Vec<DerivedUnit> = rising_units(&before, &after).into_iter().cloned().collect();
    let rising_ids: Vec<Id> = rising.iter().map(|u| u.id).collect();
    // 受け皿の `end` は位置を持たない (`None`) ので、ハッシュに新しく作る ID は入らない (見本と実行で同じ)。
    let hash = plan_hash(&plan, &affected_ids, &rising_ids, &settled.ends);
    let forgotten = plan
        .forgotten
        .iter()
        .filter_map(|f| before.units.iter().find(|u| u.id == *f).cloned())
        .collect();
    let before_texts = all_turns
        .iter()
        .filter(|t| {
            plan.turns.iter().any(|r| r.id == t.envelope.id)
                || plan
                    .directive
                    .hidden
                    .iter()
                    .any(|h| h.turn == t.envelope.id)
        })
        .map(|t| (t.envelope.id, (t.body.role, t.body.text.clone())))
        .collect();
    let mut hidden: Vec<(Id, u32)> = plan
        .directive
        .hidden
        .iter()
        .map(|h| (h.turn, h.rev))
        .collect();
    hidden.sort_unstable();
    hidden.dedup();
    Ok(Outcome::Ready(Box::new(Ready {
        facts,
        id,
        plan,
        ends,
        forgotten,
        affected,
        rising,
        after,
        before_texts,
        hash,
        old: snap.units.clone(),
        hidden,
    })))
}

/// 受け皿を使った件数をログに残す (値は書かない、04 §7.4・NFR-502)。
fn log_fallback(op: &str, count: usize) {
    if count > 0 {
        tracing::warn!(
            op,
            count,
            "ends were settled by the fallback (ended at the time of the operation)"
        );
    }
}

/// すべてのセッションの発話と応答 (`snap` で読んだターンに、ほかのセッションのものを足す) と、読めずに飛ばした
/// ターンの数 (`others`、04 §7.1)。
fn every_turn(inner: &Inner, known: &[Turn]) -> Result<(Vec<Turn>, usize), String> {
    let r = inner.store.read().map_err(|e| e.to_string())?;
    let have: std::collections::HashSet<Id> = known.iter().map(|t| t.envelope.id).collect();
    let mut out: Vec<Turn> = known.to_vec();
    let mut skipped = 0usize;
    r.for_each(evorag_memory::KIND_TURN, |x| {
        match x {
            evorag_store::Read::Ok(envelope) if !have.contains(&envelope.id) => {
                match envelope.body_as::<evorag_memory::TurnBody>() {
                    Ok(body) if matches!(body.role, TurnRole::User | TurnRole::Assistant) => {
                        out.push(Turn { envelope, body });
                    }
                    Ok(_) => {}
                    Err(_) => skipped += 1,
                }
            }
            evorag_store::Read::Ok(_) => {}
            // 新しい版の記録と壊れた記録は、ターンかどうかを確かめずに探さないので、飛ばした数に入れる (04 §7.1)。
            evorag_store::Read::Newer { .. } | evorag_store::Read::Corrupt { .. } => skipped += 1,
        }
        true
    })
    .map_err(|e| e.to_string())?;
    Ok((out, skipped))
}

/// 計画に渡すターン (台帳の根拠のターンのセッションの、読めたターン。`others` ではすべてのターン)。
fn views(turns: &[Turn]) -> BTreeMap<Id, TurnView<'_>> {
    turns
        .iter()
        .map(|t| {
            (
                t.envelope.id,
                TurnView {
                    id: t.envelope.id,
                    reply_to: (t.body.role != TurnRole::User)
                        .then_some(t.body.reply_to)
                        .flatten(),
                    rev: turn_rev(&t.envelope),
                    text: Some(t.body.text.as_str()),
                },
            )
        })
        .collect()
}

/// 同じ (entity, 辞書の属性) の置き換えの履歴の値の数 (辞書の属性の `world` だけ)。
fn history_values(before: &Derived, unit: &DerivedUnit) -> usize {
    let b = &unit.body;
    if b.free || b.layer != evorag_memory::UnitLayer::World {
        return 0;
    }
    before
        .units
        .iter()
        .filter(|u| {
            u.id != unit.id
                && u.body.layer == evorag_memory::UnitLayer::World
                && !u.body.free
                && u.body.entity == b.entity
                && u.body.aspect == b.aspect
                && u.body.state == Some(evorag_memory::UnitState::Superseded)
        })
        .count()
}

/// 単位の札 (見本に示す)。
pub(crate) fn label(u: &DerivedUnit) -> UnitLabel {
    UnitLabel {
        key: unit_ref(u),
        value: u.body.value.clone(),
    }
}

/// セッション `session` を消すときに、同じ依頼で足す指示 (04 §7.1 の「セッションの削除」、§7.4・§7.5)。消した後の
/// 入力 (そのセッションのターンと、それを出典に持つ台帳を除く) をメモリの上で導き直し、今の値が消えて前の値が戻る
/// 組の `end` (`origin` は `delete`) と、後継でなくなって private でなくなる値の「この値だけ」の private を、足すもの
/// が無くなるまで繰り返して求める ([`settle_ends`]。止め方と受け皿は 04 §7.4 の「`end` を足すとき」)。ID と本体。
/// 受け皿でも収まらなければ `Err` (削除を断る)。
pub(crate) fn delete_directives(
    inner: &Inner,
    session: Id,
) -> Result<Vec<(Id, DirectiveBody)>, String> {
    let key = inner
        .facts_key
        .key()
        .ok_or("the forget key is unavailable")?
        .clone();
    let snap = read_all(&inner.store).ok_or("the records could not be read")?;
    let gone: std::collections::BTreeSet<Id> = snap
        .turns
        .iter()
        .filter(|t| t.body.session == session)
        .map(|t| t.envelope.id)
        .collect();
    if gone.is_empty() {
        return Ok(Vec::new());
    }
    let choice = Choice::of(inner);
    let basis = Basis {
        key: &key,
        lang: inner.language,
        choice: &choice,
    };
    let revs = revs_of(&snap.turns);
    let long = long_inputs_of(&snap.turns);
    let turns = turn_inputs(&snap.turns, &snap.chains, &long);
    let mut cache = GateCache::default();
    let before = derive_from(
        &basis,
        &snap.ledgers,
        &turns,
        &snap.directives,
        &revs,
        &mut cache,
    );
    let mut turns_after = turns.clone();
    turns_after.retain(|id, _| !gone.contains(id));
    // 消すセッションの区切りの台帳 (根拠の文か入力の出典に、そのセッションのターンを持つもの) を除く。
    let mut ledgers = snap.ledgers.clone();
    ledgers.retain(|_, list| {
        !list.iter().any(|(_, b)| {
            b.sentences.iter().any(|s| gone.contains(&s.turn))
                || b.inputs.refs.iter().any(|s| gone.contains(&s.turn))
        })
    });
    let mut directives = snap.directives.clone();
    let mut out: Vec<(Id, DirectiveBody)> = Vec::new();
    let settled = settle_ends(
        Settle {
            before: &before,
            key: &key,
            origin: DirectiveOrigin::Delete,
            privates: true,
            directives: &snap.directives,
        },
        |ends, privates| {
            for b in ends
                .iter()
                .map(PlannedEnd::body)
                .chain(privates.iter().map(PlannedPrivate::body))
            {
                let id = inner.ids.next_id();
                directives.push((id, b.clone()));
                out.push((id, b));
            }
            derive_from(
                &basis,
                &ledgers,
                &turns_after,
                &directives,
                &revs,
                &mut cache,
            )
        },
    )
    .map_err(|_| "the delete ends do not settle".to_owned())?;
    log_fallback("delete", settled.fallback);
    Ok(out)
}
