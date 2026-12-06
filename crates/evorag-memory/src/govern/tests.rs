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
            pinned: false,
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
        adopted: Vec::new(),
        reach: crate::derive::Reach::default(),
        renamed: std::collections::BTreeMap::new(),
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

/// 根拠がすべて位置より後の値 (除いた値より後に言った値) には `end` を足さず、位置の前後にまたがる値には足す。
///
/// verifies: AC-FR-317-1, 04 §7.4 (「`end` を足すとき」: 根拠がすべて位置より後の値)
#[test]
fn values_said_only_after_the_position_are_not_ended() {
    let before = derived(vec![
        unit(1, "residence", "港南台", UnitState::Superseded, &[10]),
        unit(2, "residence", "汐見坂", UnitState::Live, &[20]),
        unit(3, "residence", "霧笛町", UnitState::Contested, &[30]),
        unit(4, "hobby", "将棋", UnitState::Superseded, &[10, 40]),
        unit(5, "hobby", "囲碁", UnitState::Live, &[20]),
    ]);
    let after = derived(vec![
        unit(1, "residence", "港南台", UnitState::Live, &[10]),
        unit(3, "residence", "霧笛町", UnitState::Live, &[30]),
        unit(4, "hobby", "将棋", UnitState::Live, &[10, 40]),
    ]);
    let ends = plan_ends(&before, &after, &KEY, DirectiveOrigin::User);
    let ended: Vec<(&PlannedAspect, &[String], Option<Id>)> = ends
        .iter()
        .map(|e| (&e.aspect, e.vks.as_slice(), e.turn))
        .collect();
    let residence = PlannedAspect::Dict("residence".into());
    let kounandai = ValueKeys::of(&KEY, "港南台").to_hex();
    // 将棋は 40 で言い直していて、除いた根拠 (20) がすべて将棋の最も新しい根拠より前なので、値ごとの位置 (v0.6) では
    // 終えない (除いた値より後に言った値)。
    assert_eq!(
        ended,
        [(&residence, kounandai.as_slice(), Some(id(20)))],
        "霧笛町 (said only at 30) and 将棋 (said again at 40) are not ended: {ends:?}"
    );
}

/// 値ごとの位置 (v0.6、#347): 消すセッションに同じ組の別の値の根拠があっても、その間に言った値を終えない。値の位置は、
/// 除いた根拠のうち、その値の最も新しい根拠より後で最も古いターン。
///
/// verifies: AC-FR-325-1, 04 §7.4 (「値ごとの位置」)
#[test]
fn the_end_position_is_found_per_value() {
    // 港南台 (10) → 汐見坂 (20、消すセッション) → 霧笛町 (30) → 青葉台 (40、消すセッション)。
    let before = derived(vec![
        unit(1, "residence", "港南台", UnitState::Superseded, &[10]),
        unit(2, "residence", "汐見坂", UnitState::Superseded, &[20]),
        unit(3, "residence", "霧笛町", UnitState::Superseded, &[30]),
        unit(4, "residence", "青葉台", UnitState::Live, &[40]),
    ]);
    let after = derived(vec![
        unit(1, "residence", "港南台", UnitState::Superseded, &[10]),
        unit(3, "residence", "霧笛町", UnitState::Live, &[30]),
    ]);
    let ends = plan_ends(&before, &after, &KEY, DirectiveOrigin::Delete);
    // 組の全体の位置なら 40 で、霧笛町と同じく港南台も 40 で終えることになる。値ごとでは、霧笛町は 40 (霧笛町の後の
    // 除いた根拠) で終える。
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0].vks, ValueKeys::of(&KEY, "霧笛町").to_hex());
    assert_eq!(ends[0].turn, Some(id(40)));
    // 港南台が戻るときは、港南台の後で最も古い除いた根拠 (20) で終える (霧笛町 (30) を巻き込まない)。
    let after = derived(vec![
        unit(1, "residence", "港南台", UnitState::Live, &[10]),
        unit(3, "residence", "霧笛町", UnitState::Superseded, &[30]),
    ]);
    let ends = plan_ends(&before, &after, &KEY, DirectiveOrigin::Delete);
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0].vks, ValueKeys::of(&KEY, "港南台").to_hex());
    assert_eq!(ends[0].turn, Some(id(20)));
}

/// 今の結果では当たり、導き直すと当たらなくなる採る・戻すの指示があれば、その ID と除いた候補の根拠のターンの新しい
/// 方を位置にする。導き直しても当たる指示と、ほかの組の指示は位置に入れない。
///
/// verifies: AC-FR-317-1, 04 §7.4 (「`end` を足すとき」: 採る・戻すの指示の ID)
#[test]
fn an_adoption_that_stops_hitting_sets_the_position() {
    let before_units = vec![
        unit(1, "residence", "港南台", UnitState::Superseded, &[10]),
        unit(2, "residence", "汐見坂", UnitState::Live, &[20]),
        unit(3, "residence", "霧笛町", UnitState::Contested, &[30]),
    ];
    let after_units = vec![
        unit(1, "residence", "港南台", UnitState::Live, &[10]),
        unit(3, "residence", "霧笛町", UnitState::Contested, &[30]),
    ];
    let adopted = |directive: u64, unit: u64| crate::derive::Adopted {
        directive: id(directive),
        unit: id(unit),
    };
    let position = |before_adopted: Vec<crate::derive::Adopted>,
                    after_adopted: Vec<crate::derive::Adopted>| {
        let mut before = derived(before_units.clone());
        before.adopted = before_adopted;
        let mut after = derived(after_units.clone());
        after.adopted = after_adopted;
        let ends = plan_ends(&before, &after, &KEY, DirectiveOrigin::User);
        assert_eq!(ends.len(), 1, "{ends:?}");
        assert_eq!(ends[0].vks, ValueKeys::of(&KEY, "港南台").to_hex());
        ends[0].turn
    };
    // 採るの指示 (35、霧笛町 (30) より新しい) が汐見坂を今の値にしていた: その ID で終える。
    assert_eq!(position(vec![adopted(35, 2)], Vec::new()), Some(id(35)));
    // 2 つあれば最も新しいもの。
    assert_eq!(
        position(vec![adopted(33, 2), adopted(36, 2)], Vec::new()),
        Some(id(36))
    );
    // 除いた根拠のターン (20) より古い指示は、ターンが新しい方。
    assert_eq!(position(vec![adopted(15, 2)], Vec::new()), Some(id(20)));
    // 導き直しても当たる指示は入れない。
    assert_eq!(
        position(vec![adopted(35, 2)], vec![adopted(35, 3)]),
        Some(id(20))
    );
    // ほかの組の単位を今の値にした指示は入れない。
    let mut other = derived(before_units.clone());
    other
        .units
        .push(unit(9, "hobby", "将棋", UnitState::Live, &[5]));
    other.units.sort_by_key(|u| u.id);
    other.adopted = vec![adopted(50, 9)];
    let mut after = derived(after_units.clone());
    after
        .units
        .push(unit(9, "hobby", "将棋", UnitState::Live, &[5]));
    after.units.sort_by_key(|u| u.id);
    let ends = plan_ends(&other, &after, &KEY, DirectiveOrigin::User);
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0].turn, Some(id(20)));
}

/// 繰り返しの入力 (港南台 (10) を汐見坂 (20) が置き換えていた組から汐見坂を除く)。
fn settle_before() -> Derived {
    derived(vec![
        unit(1, "residence", "港南台", UnitState::Superseded, &[10]),
        unit(2, "residence", "汐見坂", UnitState::Live, &[20]),
    ])
}

fn settle_input<'a>(before: &'a Derived, directives: &'a [(Id, DirectiveBody)]) -> Settle<'a> {
    Settle {
        before,
        key: &KEY,
        origin: DirectiveOrigin::User,
        privates: false,
        directives,
    }
}

/// `end` を足して導き直し、返るものが無くなれば止める。位置は最初の比べで決めたもの。
///
/// verifies: AC-FR-317-1, 04 §7.4 (「`end` を足すとき」: 繰り返し)
#[test]
fn ends_are_added_until_nothing_comes_back() {
    let before = settle_before();
    let mut calls = 0;
    let settled = settle_ends(settle_input(&before, &[]), |ends, _| {
        calls += 1;
        if ends.is_empty() {
            derived(vec![unit(1, "residence", "港南台", UnitState::Live, &[10])])
        } else {
            derived(vec![unit(
                1,
                "residence",
                "港南台",
                UnitState::Superseded,
                &[10],
            )])
        }
    })
    .expect("settles");
    assert_eq!(calls, 2);
    assert_eq!(settled.fallback, 0);
    assert_eq!(settled.ends.len(), 1, "{:?}", settled.ends);
    assert_eq!(settled.ends[0].turn, Some(id(20)));
    assert_eq!(
        settled.after.units[0].body.state,
        Some(UnitState::Superseded)
    );
}

/// 同じ組・同じ値・同じ位置の `end` が指示の集合 (この操作で足したものを含む) にあれば足し直さない (`end` の後で
/// 言い直されて `Live` に戻った値)。受け皿も使わない。
///
/// verifies: AC-FR-317-1, 04 §7.4 (「`end` を足すとき」: 同じ `end` を足し直さない)
#[test]
fn the_same_end_is_not_added_again() {
    let before = settle_before();
    // `end` を足しても Live のまま (偽の導出が `end` を効かせない): 足した `end` は 1 つで止まる。v0.6 の値ごとの位置
    // では、`end` の後で言い直された値 (根拠が位置より後にもある値) にはそもそも足さないので、ここでは足し直さない
    // 規則だけを確かめる。
    let again = || derived(vec![unit(1, "residence", "港南台", UnitState::Live, &[10])]);
    let mut calls = 0;
    let settled = settle_ends(settle_input(&before, &[]), |_, _| {
        calls += 1;
        again()
    })
    .expect("settles");
    assert_eq!(calls, 2);
    assert_eq!(settled.ends.len(), 1, "{:?}", settled.ends);
    assert_eq!(settled.fallback, 0);
    // 前の操作で同じ `end` を書いていれば、1 つも足さない。
    let existing = vec![(id(90), settled.ends[0].body())];
    let settled = settle_ends(settle_input(&before, &existing), |_, _| again()).expect("settles");
    assert!(settled.ends.is_empty(), "{:?}", settled.ends);
    // 位置の違う `end` は別の `end` (足す)。
    let mut elsewhere = existing[0].1.clone();
    elsewhere.turn = Some(id(15));
    let settled = settle_ends(settle_input(&before, &[(id(90), elsewhere)]), |_, _| {
        again()
    })
    .expect("settles");
    assert_eq!(settled.ends.len(), 1, "{:?}", settled.ends);
}

/// 導き直すたびに別の値が `Live` になる (`end` を効かせない) 偽の導出: 上限 (`world` の単位の数 + 1 回) で止まらず、
/// 残った値を位置なしで終える受け皿に回す。受け皿の `end` が効けば収まり、受け皿でも収まらなければ誤り。
///
/// verifies: AC-FR-317-1, 04 §7.4 (「`end` を足すとき」: 上限・受け皿・断る)
#[test]
fn an_unsettled_derivation_falls_back_and_then_fails() {
    let before = settle_before();
    // n 回目の導き直しの結果: 値 `v<n>` が Live (`end` を無視し、毎回違う値が戻る)。
    let nth = |n: u64| {
        derived(vec![unit(
            100 + n,
            "residence",
            &format!("v{n}"),
            UnitState::Live,
            &[10],
        )])
    };
    // 受け皿の `end` (位置なし) が効く導出。
    let mut n = 0;
    let settled = settle_ends(settle_input(&before, &[]), |ends, _| {
        if ends.iter().any(|e| e.turn.is_none()) {
            return derived(Vec::new());
        }
        n += 1;
        nth(n)
    })
    .expect("the fallback settles it");
    // 1 回目の導き直しの `world` の単位は 1 つなので、上限は 2 回。
    assert_eq!(n, 3, "the first derivation and two rounds");
    assert_eq!(settled.fallback, 1);
    let last = settled.ends.last().expect("the fallback end");
    assert_eq!(last.turn, None, "the fallback has no position");
    assert_eq!(last.vks, ValueKeys::of(&KEY, "v3").to_hex());
    assert_eq!(settled.ends.len(), 3, "{:?}", settled.ends);
    // 受け皿でも収まらない導出は誤り (呼び手は何も書かずに断る)。
    let mut n = 0;
    let failed = settle_ends(settle_input(&before, &[]), |_, _| {
        n += 1;
        nth(n)
    });
    assert_eq!(failed.err(), Some(Unsettled));
}

/// 削除では「この値だけ」の private も同じ繰り返しで足す。
///
/// verifies: AC-FR-309-4, 04 §7.1 (セッションの削除), 04 §7.5
#[test]
fn deletes_settle_privates_in_the_same_rounds() {
    let mut kept = unit(1, "dietary", "落花生", UnitState::Live, &[10, 20]);
    kept.body.private = true;
    let before = derived(vec![kept.clone()]);
    let mut lost = kept;
    lost.body.private = false;
    lost.body.anchors.truncate(1);
    let settled = settle_ends(
        Settle {
            privates: true,
            origin: DirectiveOrigin::Delete,
            ..settle_input(&before, &[])
        },
        |_, privates| {
            let mut u = lost.clone();
            u.body.private = !privates.is_empty();
            derived(vec![u])
        },
    );
    let settled = settled.expect("settles");
    assert!(settled.ends.is_empty());
    assert_eq!(settled.privates.len(), 1, "{:?}", settled.privates);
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
        others: BTreeMap::new(),
        others_unplaced: Vec::new(),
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
    let h = plan_hash(&base, &[], &[], std::slice::from_ref(&end));
    assert_eq!(h, plan_hash(&base, &[], &[], std::slice::from_ref(&end)));
    assert_ne!(
        h,
        plan_hash(&plan_with(3..10), &[], &[], std::slice::from_ref(&end)),
        "ranges"
    );
    assert_ne!(
        h,
        plan_hash(&base, &[id(2)], &[], std::slice::from_ref(&end)),
        "affected"
    );
    assert_ne!(h, plan_hash(&base, &[], &[], &[]), "ends");
    assert_ne!(
        h,
        plan_hash(&base, &[], &[id(3)], std::slice::from_ref(&end)),
        "rising rows (v0.6)"
    );
    let mut other_id = base.clone();
    other_id.directive.cause = Some(id(99));
    assert_eq!(
        h,
        plan_hash(&other_id, &[], &[], std::slice::from_ref(&end)),
        "ids are not covered"
    );
    let mut keep = base;
    keep.directive.redact = true;
    assert_ne!(
        h,
        plan_hash(&keep, &[], &[], std::slice::from_ref(&end)),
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

fn set_of(directives: Vec<(Id, DirectiveBody)>) -> crate::apply::DirectiveSet {
    crate::apply::DirectiveSet::new(directives, "[伏せ字]", |s: &str| s.to_owned())
}

fn values(g: &evorag_types::api::UnitGroup) -> Vec<String> {
    g.rows
        .iter()
        .map(|r| match r {
            evorag_types::api::UnitRow::Value { value, .. } => value.clone(),
            evorag_types::api::UnitRow::Vacant { .. } => "(vacant)".into(),
            evorag_types::api::UnitRow::RuleOnly { .. } => "(rule)".into(),
        })
        .collect()
}

/// 辞書の属性の組の行: 今の値 → `Contested` の順。今の値が無く履歴か `Contested` があれば、今の値が消えた行も振る。
/// 値が無く後継まで効く private の指示だけが残る属性にも行を振る (04 §7.1 の「番号を振る行」)。
///
/// verifies: 04 §7.1 (番号を振る行), 07 §3 (`/memory`)
#[test]
fn the_unit_list_numbers_value_vacant_and_rule_only_rows() {
    let mut contested = unit(2, "residence", "汐見坂", UnitState::Contested, &[20]);
    contested.body.against = Some(id(1));
    let units = vec![
        unit(1, "residence", "港南台", UnitState::Live, &[10]),
        contested,
        unit(3, "occupation", "会社員", UnitState::Superseded, &[30]),
    ];
    let first = unit(9, "dietary", "くるみ", UnitState::Live, &[5]);
    let rule = private_body(&KEY, &first, PrivateScope::Successors);
    let set = set_of(vec![(id(40), rule)]);
    let groups = unit_groups(&units, &set, crate::b3::Dictionary::bundled(), &KEY);
    let by_aspect = |a: &str| {
        groups
            .iter()
            .find(|g| g.aspect == evorag_types::api::UnitAspect::Dict(a.into()))
            .unwrap_or_else(|| panic!("no {a} group in {groups:?}"))
    };
    assert_eq!(values(by_aspect("residence")), ["港南台", "汐見坂"]);
    assert_eq!(
        values(by_aspect("occupation")),
        ["(vacant)"],
        "only history"
    );
    assert_eq!(by_aspect("occupation").history, 1);
    assert_eq!(
        values(by_aspect("dietary")),
        ["(rule)"],
        "a successor rule only"
    );
}

/// 自由記述の属性の単位は、過去形で終えたものも単位ごとに値の行。出来事は日付の新しい順。
#[test]
fn free_units_are_value_rows_and_episodes_come_by_date() {
    let mut ended = unit(
        1,
        "通っているジム",
        "北口ジム",
        UnitState::Superseded,
        &[10],
    );
    ended.body.free = true;
    let episode = |n: u64, value: &str, day: &str| {
        let mut u = unit(n, "event", value, UnitState::Live, &[n]);
        u.body.layer = UnitLayer::Episode;
        u.body.state = None;
        u.body.when = Some(crate::unit::UnitWhen {
            from: Some(day.into()),
            to: None,
            basis: crate::unit::WhenBasis::Stated,
        });
        u
    };
    let units = vec![
        ended,
        episode(2, "引っ越し", "2026-03-01"),
        episode(3, "旅行", "2026-05-01"),
    ];
    let groups = unit_groups(
        &units,
        &set_of(Vec::new()),
        crate::b3::Dictionary::bundled(),
        &KEY,
    );
    assert_eq!(groups.len(), 2, "{groups:?}");
    assert_eq!(
        values(&groups[0]),
        ["北口ジム"],
        "an ended free unit is a value row"
    );
    assert_eq!(
        values(&groups[1]),
        ["旅行", "引っ越し"],
        "the newest date first"
    );
}

/// private の理由は、利用者が選んだ値・後継の規則で private になった値・削除で足した指示で private の値を見分ける
/// (04 §7.5 の「private の理由の表示」)。
#[test]
fn private_reasons_tell_chosen_successor_and_kept_after_delete() {
    use evorag_types::api::PrivateCause;
    let chosen = unit(1, "dietary", "くるみ", UnitState::Live, &[10]);
    let later = unit(2, "dietary", "落花生", UnitState::Live, &[30]);
    let kept = unit(3, "residence", "港南台", UnitState::Live, &[15]);
    let mut delete = private_body(&KEY, &kept, PrivateScope::ValueOnly);
    delete.origin = DirectiveOrigin::Delete.name().to_owned();
    delete.at = None;
    let set = set_of(vec![
        (
            id(20),
            private_body(&KEY, &chosen, PrivateScope::Successors),
        ),
        (id(50), delete),
    ]);
    let info = |u| private_info(&set, &KEY, u).expect("private");
    assert_eq!(
        info(&chosen).causes,
        [PrivateCause::Chosen {
            scope: evorag_types::api::PrivateScope::Successors
        }]
    );
    assert_eq!(info(&later).causes, [PrivateCause::Successor]);
    assert_eq!(info(&kept).causes, [PrivateCause::KeptAfterDelete]);
}

/// 行の参照は、表示したときの状態の種類と時制で今もある単位だけを指す。履歴は置き換えた時刻の新しい順。
///
/// verifies: 04 §7.1 (番号: 指した行が変わっていたら実行しない), 04 §7.4 (`/memory history`)
#[test]
fn a_row_reference_finds_only_the_same_state_and_history_is_newest_first() {
    let live = unit(1, "residence", "港南台", UnitState::Live, &[10]);
    let r = unit_ref(&live);
    let mut moved = live.clone();
    moved.body.state = Some(UnitState::Superseded);
    assert!(find_unit(std::slice::from_ref(&live), &r).is_some());
    assert!(
        find_unit(std::slice::from_ref(&moved), &r).is_none(),
        "the row changed"
    );
    let mut a = unit(2, "residence", "汐見坂", UnitState::Superseded, &[20]);
    a.body.state_at = Some(100);
    let mut b = unit(3, "residence", "霧ヶ丘", UnitState::Superseded, &[30]);
    b.body.state_at = Some(200);
    let group = evorag_types::api::UnitGroupKey {
        subject: evorag_types::api::UnitSubject::User,
        attribute: "residence".into(),
    };
    let hist = unit_history(&[a, b, live], &set_of(Vec::new()), &KEY, &group);
    let vals: Vec<&str> = hist.iter().map(|h| h.value.as_str()).collect();
    assert_eq!(vals, ["霧ヶ丘", "汐見坂"]);
}

/// 見本の行 (v0.6): 範囲ごとに 1 行、前後 24 書記素、改行は空白、1 行は 120 書記素まで。伏せ字の後の行は、同じ本文の
/// ほかの範囲も印になる。
///
/// verifies: 04 §7.1 (「v0.6 で入れるもの」の見本の行)
#[test]
fn sample_lines_window_each_range() {
    let text = format!(
        "{}港南台\nに住む。{}港南台です。",
        "あ".repeat(30),
        "い".repeat(3)
    );
    let first = text.find("港南台").expect("first");
    let second = text.rfind("港南台").expect("second");
    let ranges = vec![
        first..first + "港南台".len(),
        second..second + "港南台".len(),
    ];
    let lines = sample_lines(&text, &ranges, "[伏せ字]");
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].range, ranges[0]);
    assert_eq!(
        lines[0].before,
        format!(
            "{}港南台 に住む。{}港南台です。",
            "あ".repeat(24),
            "い".repeat(3)
        )
    );
    // 後の行は、2 つ目の範囲も印になり、印の前後 24 書記素を取る。
    assert_eq!(
        lines[0].after,
        format!(
            "{}[伏せ字] に住む。{}[伏せ字]です。",
            "あ".repeat(24),
            "い".repeat(3)
        )
    );
    assert!(lines[1].after.starts_with("あ"));
    assert!(lines[1].after.ends_with("[伏せ字]です。"));
    // 範囲が長いときは前後を短くし、範囲だけで上限を超えれば範囲の頭を残す。
    let long = "う".repeat(100);
    let text = format!("{}{long}{}", "え".repeat(30), "お".repeat(30));
    let start = "え".repeat(30).len();
    let lines = sample_lines(
        &text,
        std::slice::from_ref(&(start..start + long.len())),
        "[伏せ字]",
    );
    assert_eq!(lines[0].before.chars().count(), 120);
    assert_eq!(
        lines[0].before,
        format!("{}{long}{}", "え".repeat(10), "お".repeat(10))
    );
    let huge = "か".repeat(200);
    let lines = sample_lines(&huge, std::slice::from_ref(&(0..huge.len())), "[伏せ字]");
    assert_eq!(lines[0].before.chars().count(), 120);
    assert_eq!(lines[0].after, "[伏せ字]");
}

/// 繰り上がる行 (v0.6): 後に `Live` になり、前は `Live` でなかった (か、無かった) 単位。
///
/// verifies: 04 §7.1 (「v0.6 で入れるもの」の繰り上がる行)
#[test]
fn rising_units_are_those_that_become_live() {
    let before = derived(vec![
        unit(1, "residence", "港南台", UnitState::Superseded, &[10]),
        unit(2, "residence", "汐見坂", UnitState::Live, &[20]),
        unit(3, "hobby", "将棋", UnitState::Live, &[10]),
    ]);
    let after = derived(vec![
        unit(1, "residence", "港南台", UnitState::Live, &[10]),
        unit(3, "hobby", "将棋", UnitState::Live, &[10]),
        unit(4, "hobby", "囲碁", UnitState::Live, &[30]),
    ]);
    let ids: Vec<Id> = rising_units(&before, &after).iter().map(|u| u.id).collect();
    assert_eq!(ids, [id(1), id(4)]);
}

/// `others` で探すほかのターンで、ある値の一致を確かめられない (本文が値の鍵と食い違う) とき、そのターンのほかの
/// 値の確かめた一致は返し、確かめられない一致があったことを知らせる (黙って落とさない)。
///
/// verifies: 04 §7.1 (`others`・作りの細目 (M6.7) の (2))
#[test]
fn unplaced_matches_in_other_turns_are_reported_and_the_rest_kept() {
    let text = "港北台と商会の話。";
    // 「港北台」の鍵を渡さない: 本文の「港北台」は、値の鍵と食い違う一致になる。
    let keys: std::collections::BTreeSet<crate::value_key::ValueKey> =
        super::forget::keys_of(&KEY, "商会").into();
    let (found, unplaced) = super::forget::other_matches(&KEY, &keys, text, &["港北台", "商会"]);
    let start = text.find("商会").expect("the value");
    assert_eq!(found, vec![start..start + "商会".len()]);
    assert!(unplaced);
    let (found, unplaced) = super::forget::other_matches(&KEY, &keys, text, &["商会"]);
    assert_eq!(found, vec![start..start + "商会".len()]);
    assert!(!unplaced);
}
