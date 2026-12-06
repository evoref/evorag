use super::*;
use crate::unit::{Anchor, AnchorKind, UnitState, UnitTense, UnitWhen, WhenBasis};
use crate::value_key::NORM_V1;

fn id(n: u64) -> Id {
    let mut b = [0u8; 16];
    b[8..].copy_from_slice(&n.to_be_bytes());
    Id::from_bytes(b)
}

fn anchor(turn: u64) -> Anchor {
    Anchor {
        turn: id(turn),
        rev: 0,
        start: 0,
        end: 1,
        s_start: 0,
        s_end: 1,
        kind: AnchorKind::Said,
        when: None,
    }
}

fn body(layer: UnitLayer, aspect: &str, free: bool, value: &str, turns: &[u64]) -> UnitBody {
    UnitBody {
        layer,
        entity: "self".into(),
        aspect: aspect.into(),
        free,
        value: value.into(),
        vk: "ab".repeat(32),
        norm: NORM_V1,
        when: None,
        tense: UnitTense::Current,
        state: (layer == UnitLayer::World).then_some(UnitState::Live),
        against: None,
        by: None,
        state_at: None,
        private: false,
        pinned: false,
        anchors: turns.iter().map(|t| anchor(*t)).collect(),
    }
}

/// 本文は entity (`self` を除く)・自由記述の属性 (辞書の属性を除く)・値。改行と表の区切りは空白にする。
///
/// verifies: 05 §2.5 (項目の本文)
#[test]
fn the_text_is_the_entity_the_free_aspect_and_the_value() {
    let dict = body(UnitLayer::World, "residence", false, "京都", &[1]);
    assert_eq!(entry_text(&dict).as_deref(), Some("京都"));
    let mut free = body(
        UnitLayer::World,
        "好きな茶葉",
        true,
        "ほうじ茶|濃いめ",
        &[1],
    );
    assert_eq!(
        entry_text(&free).as_deref(),
        Some("好きな茶葉 ほうじ茶 濃いめ")
    );
    free.entity = "妻".into();
    assert_eq!(
        entry_text(&free).as_deref(),
        Some("妻 好きな茶葉 ほうじ茶 濃いめ")
    );
    let episode = body(UnitLayer::Episode, "旅行", true, "函館\n二泊", &[1]);
    assert_eq!(entry_text(&episode).as_deref(), Some("旅行 函館 二泊"));
}

/// `world` は状態を問わず入る。private の単位と、本文が空になる単位は入れない。
///
/// verifies: 05 §2.5 (入れる単位)
#[test]
fn private_and_empty_units_are_left_out() {
    let mut b = body(UnitLayer::World, "residence", false, "京都", &[1]);
    for state in [UnitState::Live, UnitState::Contested, UnitState::Superseded] {
        b.state = Some(state);
        assert!(entry_text(&b).is_some(), "{state:?}");
    }
    b.private = true;
    assert_eq!(entry_text(&b), None);
    let empty = body(UnitLayer::World, "residence", false, " | \n", &[1]);
    assert_eq!(entry_text(&empty), None);
}

/// 指すターンは根拠のターンの新しい順で、重複は 1 つにする。
///
/// verifies: 05 §3.2 (単位の索引の当たりが指すターン)
#[test]
fn anchor_turns_are_newest_first_without_repeats() {
    let b = body(UnitLayer::Episode, "旅行", true, "函館", &[3, 9, 3, 5]);
    assert_eq!(anchor_turns(&b), [id(9), id(5), id(3)]);
}

fn when(from: &str, to: &str, basis: WhenBasis) -> UnitWhen {
    UnitWhen {
        from: Some(from.into()),
        to: Some(to.into()),
        basis,
    }
}

/// 見出しの日付は `from` だけ (同じ日) なら 1 つ、違えば範囲。発話の日・解けていない日付には付けない。置き換わった値・
/// 食い違う値・予定は印を添える。前置きはプロンプトの言語で決まる。
///
/// verifies: AC-FR-424-2, 05 §3.8 (7 の窓の日付)
#[test]
fn the_heading_shows_the_stated_date_and_the_state() {
    let b = body(UnitLayer::Episode, "旅行", true, "函館", &[1]);
    let day = when("2026-03-14", "2026-03-14", WhenBasis::Stated);
    assert_eq!(
        date_heading(&b, Some(&day), None, true),
        Some(("日付: 2026-03-14".to_owned(), true))
    );
    let week = when("2026-03-09", "2026-03-15", WhenBasis::Relative);
    assert_eq!(
        date_heading(&b, Some(&week), None, false),
        Some(("date: 2026-03-09〜2026-03-15".to_owned(), true))
    );
    let month = UnitWhen {
        from: Some("2026-03".into()),
        to: None,
        basis: WhenBasis::Stated,
    };
    assert_eq!(
        date_heading(&b, Some(&month), None, true).map(|x| x.0),
        Some("日付: 2026-03".to_owned())
    );
    for basis in [WhenBasis::Utterance, WhenBasis::NoOffset] {
        let w = when("2026-03-14", "2026-03-14", basis);
        assert_eq!(date_heading(&b, Some(&w), None, true), None, "{basis:?}");
    }
    assert_eq!(date_heading(&b, None, None, true), None);

    let mut w = body(UnitLayer::World, "residence", false, "京都", &[1]);
    w.state = Some(UnitState::Superseded);
    assert_eq!(
        date_heading(&w, Some(&day), Some("2026-04-01"), true),
        Some(("日付: 2026-03-14 (2026-04-01まで)".to_owned(), true))
    );
    w.state = Some(UnitState::Contested);
    assert_eq!(
        date_heading(&w, None, None, false),
        Some(("(conflicting value)".to_owned(), false))
    );
    w.state = Some(UnitState::Live);
    w.tense = UnitTense::Planned;
    assert_eq!(
        date_heading(&w, Some(&day), None, true),
        Some(("日付: 2026-03-14 (予定)".to_owned(), true))
    );
}

/// 問いに単位の entity の名前があれば決まる (長い順に 3 つまで)。無く、主語を明示する語があれば `self`。どちらも
/// 無ければ決まらない。
///
/// verifies: 05 §3.1 (6 の entity)
#[test]
fn the_query_entity_is_a_named_entity_or_the_user() {
    let entities: std::collections::BTreeSet<String> =
        ["妹".into(), "山田さん".into(), "山田".into(), "x".into()].into();
    assert_eq!(
        query_entity("山田さんの趣味は？", &entities),
        Some(QueryEntity::Named(vec!["山田さん".into(), "山田".into()]))
    );
    assert_eq!(
        query_entity("私の趣味は何だっけ？", &entities),
        Some(QueryEntity::User)
    );
    assert_eq!(query_entity("趣味の話", &entities), None);
    // 1 文字の entity は使わない。
    assert_eq!(query_entity("妹とxの話", &entities), None);

    let mut b = body(UnitLayer::World, "hobby", false, "将棋", &[1]);
    b.entity = "山田さん".into();
    assert_eq!(query_entity_of(&b).as_deref(), Some("山田さん"));
    b.private = true;
    assert_eq!(
        query_entity_of(&b),
        None,
        "private units do not lend entities"
    );
    b.private = false;
    b.entity = "self".into();
    assert_eq!(query_entity_of(&b), None);
}

/// 問いの日付の範囲は、単位の日付と同じ規則で解く。相対の表現はずれの記録が無ければ解かない。
///
/// verifies: 05 §3.1 (6 の日付の範囲)
#[test]
fn the_query_date_range_uses_the_unit_date_rules() {
    // 2026-05-20T10:00:00Z、UTC+9。
    let at = evorag_types::Timestamp::from_millis(1_779_271_200_000);
    let spoken = Spoken {
        at,
        offset_minutes: Some(540),
    };
    assert_eq!(
        query_date_range("2026年3月14日に何をした？", spoken),
        Some(("2026-03-14".into(), "2026-03-14".into()))
    );
    assert_eq!(
        query_date_range("昨日のこと", spoken),
        Some(("2026-05-19".into(), "2026-05-19".into()))
    );
    let unknown = Spoken {
        at,
        offset_minutes: None,
    };
    assert_eq!(query_date_range("昨日のこと", unknown), None);
    assert_eq!(query_date_range("趣味の話", spoken), None);
    // 日付の読み方の足し (04 §5.1、OQ-64 の 2) も同じ規則で効く。
    for (query, from, to) in [
        ("What did I do in December?", "2026-12", "2026-12"),
        ("What was I doing about 3 months ago?", "2026-02", "2026-02"),
        ("3か月前に何をした？", "2026-02", "2026-02"),
        ("Where did I go last Friday?", "2026-05-15", "2026-05-15"),
        ("先週の金曜日はどこに行った？", "2026-05-15", "2026-05-15"),
    ] {
        assert_eq!(
            query_date_range(query, spoken),
            Some((from.into(), to.into())),
            "{query:?}"
        );
    }
    assert_eq!(
        query_date_range("May I ask what I did a week ago?", spoken),
        None
    );
    assert_eq!(query_date_range("3 months ago", unknown), None);
}
