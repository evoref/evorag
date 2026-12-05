//! 区切りの鍵と単位の鍵に効く記録の変化を、`index.changed` に足す分として求める (03 §3.1.1、04 §5.5 の「変わった分
//! だけ読む」の「書く側」)。種類の定め ([`evorag_store::KindSpec::index_note`]) に結ぶので、書き手がどの経路で書いても
//! 同じコミットで足す (04 §5.5 の「守り」)。
//!
//! - 台帳: その区切りの ID。台帳の本体を読めなければ、すべての区切り。
//! - 区切り: 区切りの ID。
//! - 単位: 単位の ID。前か後の単位が private (か、本体を読めない) なら、private の単位の鍵の集合 (区切りの鍵の
//!   導出の時点のふるいの入力) が変わりうるので、すべての区切りも (読めない単位があれば、区切りの鍵の手順が全件を
//!   読んで、フェイルクローズで鍵を外し導き直させる)。
//! - 指示: すべての区切り (忘れるの指示と private の指示は、どの区切りの鍵のふるいにも効きうる)。
//! - ターン: 改訂の番号が変わった・読めない (台帳の使えるかの判定が変わりうる) ときだけ、すべての区切り。ターンを
//!   足しただけでは足さない (使う台帳も鍵も変わらないため)。ターンを消すのはセッションの削除だけで、同じ依頼で
//!   そのターンを根拠に持つ区切りと台帳も消す (その ID が足される) ので、ターンの削除そのものは足さない。

use evorag_store::meta_values::IndexNote;
use evorag_store::{Before, Envelope};
use evorag_types::Id;
use serde::Deserialize;

/// 台帳の区切り (区切りの呼び出しでない台帳は持たない)。
#[derive(Deserialize)]
struct SegmentField {
    #[serde(default)]
    segment: Option<Id>,
}

/// 台帳 (`proposal`)。
pub(crate) fn note_ledger(
    _id: Id,
    before: Before<'_>,
    after: Option<&Envelope>,
    note: &mut IndexNote,
) {
    fn one(e: &Envelope, note: &mut IndexNote) {
        match e.body_as::<SegmentField>() {
            Ok(b) => {
                if let Some(s) = b.segment {
                    note.segments.insert(s);
                }
            }
            Err(_) => note.all_segments = true,
        }
    }
    match before {
        Before::Ok(e) => one(e, note),
        Before::Unreadable => note.all_segments = true,
        Before::Absent => {}
    }
    if let Some(e) = after {
        one(e, note);
    }
}

/// 区切り (`segment`)。
pub(crate) fn note_segment(
    id: Id,
    _before: Before<'_>,
    _after: Option<&Envelope>,
    note: &mut IndexNote,
) {
    note.segments.insert(id);
}

/// 単位 (`unit`)。
pub(crate) fn note_unit(
    id: Id,
    before: Before<'_>,
    after: Option<&Envelope>,
    note: &mut IndexNote,
) {
    note.units.insert(id);
    let private = |e: &Envelope| e.body_as::<crate::UnitBody>().map_or(true, |b| b.private);
    let touched = match before {
        Before::Ok(e) => private(e),
        Before::Unreadable => true,
        Before::Absent => false,
    } || after.is_some_and(private);
    if touched {
        note.all_segments = true;
    }
}

/// 指示 (`directive`)。
pub(crate) fn note_directive(
    _id: Id,
    _before: Before<'_>,
    _after: Option<&Envelope>,
    note: &mut IndexNote,
) {
    note.all_segments = true;
}

/// ターン (`turn`)。
pub(crate) fn note_turn(
    _id: Id,
    before: Before<'_>,
    after: Option<&Envelope>,
    note: &mut IndexNote,
) {
    let changed = match (before, after) {
        (Before::Absent, _) | (Before::Ok(_), None) => false,
        (Before::Unreadable, _) => true,
        (Before::Ok(old), Some(new)) => {
            crate::kinds::turn_rev_checked(old) != crate::kinds::turn_rev_checked(new)
        }
    };
    if changed {
        note.all_segments = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use evorag_types::Timestamp;

    fn env(kind: &str, id: Id, body: &serde_json::Value) -> Envelope {
        let mut e = Envelope::new(id, kind, 1, Timestamp::from_millis(1), "");
        e.set_body(body).expect("a body");
        e
    }

    fn id(n: u8) -> Id {
        Id::from_bytes([n; 16])
    }

    /// 台帳は、前と後の区切りを足す。読めない前の記録はすべての区切り。
    ///
    /// verifies: 04 §5.5 (変わった分だけ読む「書く側」の台帳)
    #[test]
    fn a_ledger_notes_its_segments() {
        let mut n = IndexNote::default();
        let old = env("proposal", id(1), &serde_json::json!({"segment": id(7)}));
        let new = env("proposal", id(1), &serde_json::json!({"segment": id(8)}));
        note_ledger(id(1), Before::Ok(&old), Some(&new), &mut n);
        assert_eq!(
            n.segments.iter().copied().collect::<Vec<_>>(),
            [id(7), id(8)]
        );
        assert!(!n.all_segments && n.units.is_empty());
        let other = env(
            "proposal",
            id(2),
            &serde_json::json!({"call": "topic_title"}),
        );
        let mut n = IndexNote::default();
        note_ledger(id(2), Before::Absent, Some(&other), &mut n);
        assert!(n.is_empty(), "a ledger of no segment");
        note_ledger(id(2), Before::Unreadable, None, &mut n);
        assert!(n.all_segments);
    }

    /// 単位は ID を足し、private の単位 (前か後) ならすべての区切りも足す。
    ///
    /// verifies: 04 §5.5 (変わった分だけ読む「書く側」の単位と private の単位の鍵の集合)
    #[test]
    fn a_private_unit_notes_every_segment() {
        let body = |private: bool| {
            serde_json::to_value(crate::UnitBody {
                layer: crate::UnitLayer::World,
                entity: "self".into(),
                aspect: "hobby".into(),
                free: false,
                value: "将棋".into(),
                vk: "00".repeat(32),
                norm: 1,
                when: None,
                tense: crate::UnitTense::Current,
                state: None,
                against: None,
                by: None,
                state_at: None,
                private,
                pinned: false,
                anchors: Vec::new(),
            })
            .expect("a unit")
        };
        let open = env("unit", id(1), &body(false));
        let closed = env("unit", id(1), &body(true));
        let broken = env("unit", id(1), &serde_json::json!({"layer": 3}));
        let mut n = IndexNote::default();
        note_unit(id(1), Before::Absent, Some(&open), &mut n);
        assert_eq!(n.units.len(), 1);
        assert!(!n.all_segments);
        note_unit(id(1), Before::Ok(&open), Some(&closed), &mut n);
        assert!(n.all_segments);
        let mut n = IndexNote::default();
        note_unit(id(1), Before::Ok(&closed), None, &mut n);
        assert!(n.all_segments, "a private unit removed");
        let mut n = IndexNote::default();
        note_unit(id(1), Before::Ok(&open), Some(&broken), &mut n);
        assert!(n.all_segments, "an unreadable unit");
    }

    /// ターンは、改訂の番号が変わった・読めないときだけすべての区切りを足す。足しただけ・消しただけでは足さない。
    ///
    /// verifies: 04 §5.5 (変わった分だけ読む「書く側」のターン)
    #[test]
    fn a_turn_notes_only_a_new_revision() {
        let t0 = env("turn", id(1), &serde_json::json!({"rev": 0}));
        let t1 = env("turn", id(1), &serde_json::json!({"rev": 1}));
        let mut n = IndexNote::default();
        note_turn(id(1), Before::Absent, Some(&t0), &mut n);
        note_turn(id(1), Before::Ok(&t0), Some(&t0), &mut n);
        assert!(n.is_empty());
        note_turn(id(1), Before::Ok(&t0), Some(&t1), &mut n);
        assert!(n.all_segments);
        let mut n = IndexNote::default();
        note_turn(id(1), Before::Ok(&t0), None, &mut n);
        assert!(
            n.is_empty(),
            "the deletion of a session notes its segments and ledgers"
        );
        note_turn(id(1), Before::Unreadable, Some(&t0), &mut n);
        assert!(n.all_segments);
    }
}
