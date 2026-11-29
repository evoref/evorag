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
