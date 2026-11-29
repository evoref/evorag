use std::collections::BTreeMap;

use super::*;
use crate::derive::{CacheStats, Counts};
use crate::unit::{Anchor, AnchorKind, UnitBody, UnitTense};

const KEY: ForgetKey = ForgetKey::from_bytes_const([7; 32]);

fn id(n: u64) -> Id {
    let mut b = [0u8; 16];
    b[8..].copy_from_slice(&n.to_be_bytes());
    Id::from_bytes(b)
}

fn unit(n: u64, aspect: &str, value: &str, state: UnitState, turns: &[u64]) -> DerivedUnit {
    DerivedUnit {
        id: id(n),
        body: UnitBody {
            layer: UnitLayer::World,
            entity: "self".into(),
            aspect: aspect.into(),
            free: false,
            value: value.into(),
            vk: crate::value_key::value_key(&KEY, value).to_hex(),
            norm: NORM_V1,
            when: None,
            tense: UnitTense::Current,
            state: Some(state),
            against: None,
            by: None,
            state_at: None,
            private: false,
            anchors: turns
                .iter()
                .map(|t| Anchor {
                    turn: id(*t),
                    rev: 0,
                    start: 0,
                    end: 1,
                    s_start: 0,
                    s_end: 1,
                    kind: AnchorKind::Said,
                    when: None,
                })
                .collect(),
        },
        private_by: None,
    }
}

fn derived(mut units: Vec<DerivedUnit>) -> Derived {
    units.sort_by_key(|u| u.id);
    Derived {
        units,
        counts: Counts::default(),
        cache: CacheStats::default(),
    }
}

/// 新しい値の根拠が消えて前の値が `Live` に戻るときは、前の値を、消えた根拠の最も新しいターンで終える。
///
/// verifies: 04 §7.4 (「`end` を足すとき」・終える位置)
#[test]
fn a_value_that_would_come_back_is_ended_at_the_removed_turn() {
    let before = derived(vec![
        unit(1, "residence", "港南台", UnitState::Superseded, &[10]),
        unit(2, "residence", "汐見坂", UnitState::Live, &[20]),
    ]);
    let after = derived(vec![unit(1, "residence", "港南台", UnitState::Live, &[10])]);
    let ends = plan_ends(&before, &after, &KEY, DirectiveOrigin::Delete);
    assert_eq!(ends.len(), 1, "{ends:?}");
    let e = &ends[0];
    assert_eq!(
        e.turn,
        Some(id(20)),
        "the removed turn, even though it is gone"
    );
    assert_eq!(e.aspect, PlannedAspect::Dict("residence".into()));
    assert_eq!(e.vks, ValueKeys::of(&KEY, "港南台").to_hex());
    let b = e.body();
    assert_eq!(b.op(), DirectiveOp::End);
    assert_eq!(b.origin(), DirectiveOrigin::Delete);
    assert_eq!(b.entity_raw.as_deref(), Some("self"));
}

/// 今 `Live` の値が `Live` のままなら、`end` を足さない。ほかの組の変化も巻き込まない。
#[test]
fn values_that_stay_live_or_vanish_need_no_end() {
    let before = derived(vec![
        unit(1, "residence", "港南台", UnitState::Live, &[10]),
        unit(3, "hobby", "将棋", UnitState::Live, &[30]),
    ]);
    let after = derived(vec![unit(1, "residence", "港南台", UnitState::Live, &[10])]);
    assert!(plan_ends(&before, &after, &KEY, DirectiveOrigin::User).is_empty());
}

/// `before` に無い値が `Live` で現れても終える (除いた候補のせいで今は無かった値)。根拠の分からないときは位置を持たない。
#[test]
fn a_new_live_value_without_a_removed_anchor_has_no_position() {
    let before = derived(Vec::new());
    let after = derived(vec![unit(4, "pet", "猫", UnitState::Live, &[40])]);
    let ends = plan_ends(&before, &after, &KEY, DirectiveOrigin::User);
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].turn, None, "the end's own ID becomes the position");
}

/// 出来事は状態を持たないので終えない。自由記述の属性の組は属性の鍵で書く。
#[test]
fn episodes_are_not_ended_and_free_aspects_use_the_aspect_key() {
    let mut ep = unit(5, "event", "引っ越し", UnitState::Live, &[50]);
    ep.body.layer = UnitLayer::Episode;
    ep.body.state = None;
    let mut free = unit(6, "通っているジム", "北口ジム", UnitState::Live, &[10]);
    free.body.free = true;
    let mut free_before = free.clone();
    free_before.body.state = Some(UnitState::Superseded);
    free_before
        .body
        .anchors
        .extend(unit(0, "", "", UnitState::Live, &[60]).body.anchors);
    let before = derived(vec![free_before]);
    let after = derived(vec![ep, free]);
    let ends = plan_ends(&before, &after, &KEY, DirectiveOrigin::Delete);
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(
        ends[0].aspect,
        PlannedAspect::Free(aspect_key(&KEY, "通っているジム").to_hex())
    );
    assert_eq!(ends[0].turn, Some(id(60)));
    let b = ends[0].body();
    assert_eq!(b.aspect, None);
    assert!(b.aspect_mac.is_some());
}

/// private だったのに導き直すと private でなくなる値には「この値だけ」の private を足す。消えた値と、もとから
/// private でない値には足さない。
///
/// verifies: 04 §7.1 (セッションの削除: 後継でなくなって private でなくなる値), 04 §7.5
#[test]
fn values_that_lose_their_private_mark_get_a_value_only_private() {
    let mut a = unit(1, "dietary", "くるみ", UnitState::Live, &[10]);
    a.body.private = true;
    let mut b = unit(2, "dietary", "落花生", UnitState::Live, &[10, 20]);
    b.body.private = true;
    let mut gone = unit(3, "dietary", "えび", UnitState::Live, &[20]);
    gone.body.private = true;
    let before = derived(vec![a.clone(), b.clone(), gone]);
    let mut b_after = b;
    b_after.body.private = false;
    b_after.body.anchors.truncate(1);
    let after = derived(vec![a, b_after]);
    let privates = plan_lost_privates(&before, &after, &KEY, DirectiveOrigin::Delete);
    assert_eq!(privates.len(), 1, "{privates:?}");
    assert_eq!(privates[0].vks, ValueKeys::of(&KEY, "落花生").to_hex());
    let body = privates[0].body();
    assert_eq!(body.op(), DirectiveOp::Private);
    assert_eq!(body.scope.as_deref(), Some("value_only"));
    assert_eq!(body.origin(), DirectiveOrigin::Delete);
}

fn plan_with(range: std::ops::Range<usize>) -> ForgetPlan {
    ForgetPlan {
        directive: DirectiveBody::new(DirectiveOp::Forget),
        turns: vec![RedactedTurn {
            id: id(10),
            rev_before: 0,
            rev_after: 1,
            ranges: std::iter::once(range).collect(),
            text: String::new(),
        }],
        ledgers: Vec::new(),
        forgotten: vec![id(1)],
        unredacted: Vec::new(),
    }
}

/// 計画のハッシュは、伏せ字の範囲・消える単位・影響するほかの単位・足す `end` で変わり、同じ入力なら同じ。指示の
/// ID と掃除の数は覆わない (04 §7.1 の「計画のハッシュは、実行で変わるものだけを覆う」)。
#[test]
fn the_plan_hash_covers_what_the_execution_changes() {
    let base = plan_with(3..9);
    let end = PlannedEnd {
        entity: "self".into(),
        aspect: PlannedAspect::Dict("residence".into()),
        vks: vec!["ab".repeat(32)],
        turn: Some(id(10)),
        origin: DirectiveOrigin::User,
    };
    let h = plan_hash(&base, &[], std::slice::from_ref(&end));
    assert_eq!(h, plan_hash(&base, &[], std::slice::from_ref(&end)));
    assert_ne!(
        h,
        plan_hash(&plan_with(3..10), &[], std::slice::from_ref(&end)),
        "ranges"
    );
    assert_ne!(
        h,
        plan_hash(&base, &[id(2)], std::slice::from_ref(&end)),
        "affected"
    );
    assert_ne!(h, plan_hash(&base, &[], &[]), "ends");
    let mut other_id = base.clone();
    other_id.directive.cause = Some(id(99));
    assert_eq!(
        h,
        plan_hash(&other_id, &[], std::slice::from_ref(&end)),
        "ids are not covered"
    );
    let mut keep = base;
    keep.directive.redact = true;
    assert_ne!(
        h,
        plan_hash(&keep, &[], std::slice::from_ref(&end)),
        "the mode"
    );
}

/// 置き換えの履歴の値 (`Superseded`) の行は値の行ではない (04 §7.1 の番号)。
#[test]
fn a_superseded_row_is_not_a_value_row() {
    let before = derived(vec![unit(
        1,
        "residence",
        "港南台",
        UnitState::Superseded,
        &[10],
    )]);
    let turns = BTreeMap::new();
    let resolve = |s: &str| s.to_owned();
    let world = ForgetWorld {
        key: &KEY,
        marker: "[伏せ字]",
        before: &before,
        directives: &[],
        ledgers: &[],
        turns: &turns,
        resolve: &resolve,
    };
    let planned = plan_forget(&world, &before.units[0], ForgetOptions::default(), id(99)).unwrap();
    assert!(matches!(planned, Planned::NotAValue), "{planned:?}");
}

/// 単位に効いている private の指示は、値の鍵で当たるもの・後継で当たるものをすべて探す。自由記述の属性の private は
/// 「この値だけ」にする (「後継まで」は辞書の属性だけ、04 §7.5)。
///
/// verifies: 04 §7.5 (`private_off` の相手、private の効く範囲)
#[test]
fn private_off_finds_every_private_on_the_row() {
    let first = unit(1, "dietary", "くるみ", UnitState::Live, &[10]);
    let later = unit(2, "dietary", "落花生", UnitState::Live, &[30]);
    let other = unit(3, "residence", "港南台", UnitState::Live, &[50]);
    // 後継まで効く private (指示の ID は 20: 10 より後、30 より前)。
    let p = private_body(&KEY, &first, PrivateScope::Successors);
    // 落花生だけの private。
    let q = private_body(&KEY, &later, PrivateScope::ValueOnly);
    let directives = vec![(id(20), p), (id(40), q)];
    let set = crate::apply::DirectiveSet::new(directives, "[伏せ字]", |s: &str| s.to_owned());
    assert_eq!(privates_on(&set, &KEY, &first), [id(20)]);
    assert_eq!(
        privates_on(&set, &KEY, &later),
        [id(20), id(40)],
        "successor and value"
    );
    assert!(privates_on(&set, &KEY, &other).is_empty());

    let mut free = unit(4, "通っているジム", "北口ジム", UnitState::Live, &[10]);
    free.body.free = true;
    let b = private_body(&KEY, &free, PrivateScope::Successors);
    assert_eq!(b.scope.as_deref(), Some("value_only"));
    assert!(b.aspect_mac.is_some() && b.aspect.is_none());
    let off = release_body(DirectiveOp::PrivateOff, id(20));
    assert_eq!(off.target, Some(id(20)));
}

/// 自由記述の属性の `world` の単位は、過去形で終えた (`Superseded` の) ものも値の行で、忘れるの計画を作れる
/// (04 §7.1 の番号: 自由記述の属性の単位は置き換えが無いので、単位ごとに値の行)。
#[test]
fn a_superseded_free_unit_is_still_a_value_row() {
    let mut u = unit(
        1,
        "通っているジム",
        "北口ジム",
        UnitState::Superseded,
        &[10],
    );
    u.body.free = true;
    u.body.anchors[0].end = u32::try_from("北口ジム".len()).unwrap();
    u.body.anchors[0].s_end = u32::try_from("北口ジムは先月やめました。".len()).unwrap();
    let before = derived(vec![u]);
    let text = "北口ジムは先月やめました。";
    let mut turns = BTreeMap::new();
    turns.insert(
        id(10),
        TurnView {
            id: id(10),
            reply_to: None,
            rev: 0,
            text: Some(text),
        },
    );
    let resolve = |s: &str| s.to_owned();
    let world = ForgetWorld {
        key: &KEY,
        marker: "[伏せ字]",
        before: &before,
        directives: &[],
        ledgers: &[],
        turns: &turns,
        resolve: &resolve,
    };
    let planned = plan_forget(&world, &before.units[0], ForgetOptions::default(), id(99)).unwrap();
    let Planned::Ready(plan) = planned else {
        panic!("{planned:?}")
    };
    assert_eq!(plan.forgotten, [id(1)]);
    assert_eq!(plan.turns[0].text, "[伏せ字]は先月やめました。");
}
