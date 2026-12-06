use super::*;
use crate::unit::{Anchor, AnchorKind, UnitTense};
use crate::value_key::NORM_V1;

fn id(n: u64) -> Id {
    let mut b = [0u8; 16];
    b[8..].copy_from_slice(&n.to_be_bytes());
    Id::from_bytes(b)
}

fn anchor(turn: u64, kind: AnchorKind) -> Anchor {
    Anchor {
        turn: id(turn),
        rev: 0,
        start: 0,
        end: 1,
        s_start: 0,
        s_end: 1,
        kind,
        when: None,
    }
}

/// 辞書の属性の `world` の `Live` の単位 (根拠はターン `turns`)。
fn body(aspect: &str, value: &str, turns: &[u64]) -> UnitBody {
    UnitBody {
        layer: UnitLayer::World,
        entity: "self".into(),
        aspect: aspect.into(),
        free: false,
        value: value.into(),
        vk: "ab".repeat(32),
        norm: NORM_V1,
        when: None,
        tense: UnitTense::Current,
        state: Some(UnitState::Live),
        against: None,
        by: None,
        state_at: None,
        private: false,
        pinned: false,
        anchors: turns.iter().map(|t| anchor(*t, AnchorKind::Said)).collect(),
    }
}

fn key(b: &UnitBody) -> Option<UnitKey> {
    unit_key(id(1), b, Dictionary::bundled())
}

/// 本文は「属性 値」で、主語は入れない。指すのは根拠のターン (種類を問わない) の新しい順で、重複は 1 つにする。
///
/// verifies: AC-FR-320-1 (本文は v0.5 と同じ), 04 §5.5 (単位の鍵の中身・指す往復)
#[test]
fn a_key_is_the_aspect_and_the_value_and_points_at_the_anchor_turns() {
    let mut b = body("residence", "京都", &[3, 7, 3]);
    b.entity = "妻".into();
    b.anchors.push(anchor(5, AnchorKind::Corrected));
    let k = key(&b).expect("a key");
    assert_eq!(k.unit, id(1));
    assert_eq!(k.text, "residence 京都");
    assert_eq!(k.turns, [id(7), id(5), id(3)]);
}

/// `Live` と `Superseded` の単位だけが鍵を持つ (v0.4 の事実の鍵と同じ範囲)。
///
/// verifies: AC-FR-320-1 (範囲は v0.5 と同じ), 04 §5.5 (単位の鍵の範囲)
#[test]
fn live_and_superseded_units_have_keys() {
    let mut b = body("residence", "京都", &[1]);
    assert!(key(&b).is_some());
    b.state = Some(UnitState::Superseded);
    assert!(key(&b).is_some(), "an old value still finds its exchange");
    b.state = Some(UnitState::Contested);
    assert_eq!(key(&b), None);
    b.state = None;
    assert_eq!(key(&b), None, "an episode carries no state");
}

/// private の単位・自由記述の属性・出来事・辞書に無い属性・表の文字を除くと空になる値からは作らない。
///
/// verifies: AC-FR-320-1, 04 §5.5 (単位の鍵の範囲: private の単位からは作らない、自由記述の属性と出来事は v0.6)
#[test]
fn private_free_episode_and_unknown_units_have_no_key() {
    let mut private = body("residence", "京都", &[1]);
    private.private = true;
    assert_eq!(key(&private), None);

    let mut free = body("favorite_tea", "ほうじ茶", &[1]);
    free.free = true;
    assert_eq!(key(&free), None);

    let mut episode = body("event", "引っ越し", &[1]);
    episode.layer = UnitLayer::Episode;
    episode.state = None;
    assert_eq!(key(&episode), None);

    let unknown = body("favorite_tea", "ほうじ茶", &[1]);
    assert_eq!(key(&unknown), None, "not in the dictionary");

    let blank = body("residence", " | \n", &[1]);
    assert_eq!(key(&blank), None);
}

/// 値の中の改行と表の区切りは空白にする (プロファイルの表と同じ整え方)。
#[test]
fn line_breaks_and_bars_in_a_value_become_spaces() {
    let k = key(&body("hobby", "将棋\nと|囲碁", &[1])).expect("a key");
    assert_eq!(k.text, "hobby 将棋 と 囲碁");
}

/// 渡す順に依らず、単位の ID の順に並ぶ。
#[test]
fn keys_come_in_unit_id_order() {
    let units = [
        (id(9), body("hobby", "将棋", &[2])),
        (id(4), body("residence", "京都", &[1])),
    ];
    let keys = unit_keys(units.iter().map(|(i, b)| (*i, b)), Dictionary::bundled());
    let ids: Vec<Id> = keys.iter().map(|k| k.unit).collect();
    assert_eq!(ids, [id(4), id(9)]);
    let reversed = unit_keys(
        units.iter().rev().map(|(i, b)| (*i, b)),
        Dictionary::bundled(),
    );
    assert_eq!(keys, reversed);
}
