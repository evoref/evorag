//! 列挙 (05 §3.9、v0.6): 件数・合計・一覧の問いで、複数のセッションにまたがる単位を集めて並べる。
//!
//! 数える・足すのはモデルで、本体は数えない。ここは、単位を集め (2.)、前順位で絞り (3.)、リランクの値で数える単位を
//! 決め (4.)、時系列の順に並べる (5.・6.) までを受け持つ。窓を作って詰める (7.〜11.) のは `recall` の詰め方。
//!
//! - private の単位は集めない (副索引の `date` に持たない。集めた後にも読み直しと今の指示の当て方で除く)。除いた
//!   単位は、件数にも観測値にも残さない (§3.6 の `enumerate`)。
//! - 決定論のつながりと話題の群 (2. の 4・5、M6.5) は、1. の上位 10 件から求め (`organize.rs`)、整理を切っている
//!   (`memory.organize = false`) ときは足さない。往復の候補とリランクの往復の枠には足さない。

use std::collections::{HashMap, HashSet};

use evorag_memory::unit_index::QueryEntity;
use evorag_memory::{
    AnchorKind, EnumerateFrom, KIND_TURN, KIND_UNIT, LOOKUP_UNIT_DATE, LOOKUP_UNIT_EA, TurnBody,
    UnitBody, UnitState,
};
use evorag_store::key::{OwnedPart, Part};
use evorag_store::relations::LookupRange;
use evorag_store::{Read, ReadTxn};
use evorag_types::Id;

use crate::recall::UnitGate;

/// 集める単位の上限 (05 §3.9 の 2)。
pub(crate) const POOL_MAX: usize = 200;
/// 列挙の作りの版 (観測値の `versions` の `enumerate`、05 §3.9 の 13)。集め方・前順位・詰め方・表示を変えたら上げる。
/// 2: 決定論のつながりと話題の群を足した。3: 単位を件数・一覧の言い方を除いた問いでリランクする (§3.9 の 4)。
pub(crate) const ENUMERATE_VERSION: u32 = 3;
/// `self` だけが決まったときに、1. の単位から属性を取る数 (05 §3.9 の 2 の 3)。
const SELF_ASPECTS_FROM: usize = 10;
/// 決定論のつながりと話題の群を求める、1. の上位の件数 (05 §3.9 の 2 の 4・5)。
const ORGANIZE_SEEDS: usize = 10;

/// 集めた単位の由来 (観測値の `from`)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    Index,
    Date,
    Entity,
    Link,
    Topic,
}

/// 集めた単位 1 つ。
#[derive(Debug, Clone)]
pub(crate) struct Pooled {
    pub(crate) id: Id,
    pub(crate) body: UnitBody,
    /// 項目の本文 (05 §2.5)。リランクに送る。
    pub(crate) text: String,
    pub(crate) source: Source,
}

/// 集めた単位 (集めた順)。
#[derive(Debug, Default)]
pub(crate) struct Pool {
    pub(crate) units: Vec<Pooled>,
}

impl Pool {
    /// 由来ごとの数。
    pub(crate) fn from(&self) -> EnumerateFrom {
        let mut f = EnumerateFrom::default();
        for u in &self.units {
            match u.source {
                Source::Index => f.index += 1,
                Source::Date => f.date += 1,
                Source::Entity => f.entity += 1,
                Source::Link => f.link += 1,
                Source::Topic => f.topic += 1,
            }
        }
        f
    }
}

/// 問いから決まったもの (05 §3.1 の 6)。
pub(crate) struct Ask<'a> {
    /// 日付の範囲 (`YYYY`・`YYYY-MM`・`YYYY-MM-DD`)。
    pub(crate) date: Option<(&'a str, &'a str)>,
    pub(crate) entity: Option<&'a QueryEntity>,
    /// 候補の段階で単位の索引に当たった単位 (単位の索引の 2 つの並びの RRF の順)。
    pub(crate) index_hits: &'a [Id],
    /// 決定論のつながりと話題の群を足すか (`memory.organize`)。
    pub(crate) organize: bool,
}

/// 日付の文字列の期間の始まりと終わり (`YYYY` はその年、`YYYY-MM` はその月)。文字列の順で比べられる形。
fn span(d: &str) -> (String, String) {
    match d.len() {
        4 => (format!("{d}-01-01"), format!("{d}-12-31")),
        7 => (format!("{d}-01"), format!("{d}-31")),
        _ => (d.to_owned(), d.to_owned()),
    }
}

/// 日付の副索引で、`from` の期間が範囲 `(from, to)` と重なる単位 (日付の新しい順、同じなら ID の順。05 §3.9 の 2 の
/// 2 と 13)。副索引の鍵だけを読む。
fn by_date(rtx: &ReadTxn<'_>, from: &str, to: &str) -> Vec<Id> {
    let (lo, _) = span(from);
    let (_, hi) = span(to);
    let year = from.get(..4).unwrap_or(from);
    let Ok(entries) = rtx.lookup(
        KIND_UNIT,
        LOOKUP_UNIT_DATE,
        &LookupRange::Between {
            from: Some(Part::Str(year)),
            to: None,
        },
        false,
        None,
    ) else {
        return Vec::new();
    };
    let mut hit: Vec<(String, Id)> = entries
        .into_iter()
        .filter_map(|e| match e.value {
            OwnedPart::Str(d) => {
                let (a, b) = span(&d);
                (a <= hi && b >= lo).then_some((d, e.id))
            }
            _ => None,
        })
        .collect();
    hit.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    hit.into_iter().map(|(_, id)| id).collect()
}

/// `ea` の副索引で、entity の単位 (05 §3.9 の 2 の 3)。名前の entity は前方一致、`self` だけのときは 1. の `self` の
/// 単位の属性ごとの一致。
fn by_entity(rtx: &ReadTxn<'_>, entity: &QueryEntity, index_units: &[(Id, UnitBody)]) -> Vec<Id> {
    let scan = |range: &LookupRange<'_>| -> Vec<Id> {
        rtx.lookup(KIND_UNIT, LOOKUP_UNIT_EA, range, false, None)
            .map(|v| v.into_iter().map(|e| e.id).collect())
            .unwrap_or_default()
    };
    let mut out: Vec<Id> = Vec::new();
    match entity {
        QueryEntity::Named(names) => {
            for n in names {
                out.extend(scan(&LookupRange::StrPrefix(&format!("{n}\u{0}"))));
            }
        }
        QueryEntity::User => {
            let mut aspects: Vec<&str> = Vec::new();
            for (_, b) in index_units.iter().take(SELF_ASPECTS_FROM) {
                if b.entity == "self" && !aspects.contains(&b.aspect.as_str()) {
                    aspects.push(&b.aspect);
                }
            }
            for a in aspects {
                let key = evorag_memory::entity_aspect_key("self", a);
                out.extend(scan(&LookupRange::Eq(Part::Str(&key))));
            }
        }
    }
    out
}

/// 単位を読み直し、列挙の対象なら本体と項目の本文を返す (private・索引に入れない単位・読めない単位は `None`)。
fn readable(rtx: &ReadTxn<'_>, gate: &UnitGate, id: Id) -> Option<(UnitBody, String)> {
    let Ok(Some(Read::Ok(e))) = rtx.get(KIND_UNIT, id) else {
        return None;
    };
    let b = e.body_as::<UnitBody>().ok()?;
    if gate.private(id, &b) {
        return None;
    }
    let text = evorag_memory::unit_index::entry_text(&b)?;
    Some((b, text))
}

/// 単位を集める (05 §3.9 の 2。上限 200 件。この順に足し、同じ単位は 1 つにする)。
pub(crate) fn collect(rtx: &ReadTxn<'_>, gate: &UnitGate, ask: &Ask<'_>) -> Pool {
    let mut pool = Pool::default();
    let mut seen: HashSet<Id> = HashSet::new();
    let mut add = |pool: &mut Pool, id: Id, source: Source| -> bool {
        if pool.units.len() >= POOL_MAX {
            return false;
        }
        if seen.insert(id)
            && let Some((body, text)) = readable(rtx, gate, id)
        {
            pool.units.push(Pooled {
                id,
                body,
                text,
                source,
            });
        }
        true
    };
    for id in ask.index_hits {
        if !add(&mut pool, *id, Source::Index) {
            return pool;
        }
    }
    if let Some((from, to)) = ask.date {
        for id in by_date(rtx, from, to) {
            if !add(&mut pool, id, Source::Date) {
                return pool;
            }
        }
    }
    if let Some(e) = ask.entity {
        let index_units: Vec<(Id, UnitBody)> = pool
            .units
            .iter()
            .filter(|u| u.source == Source::Index)
            .map(|u| (u.id, u.body.clone()))
            .collect();
        for id in by_entity(rtx, e, &index_units) {
            if !add(&mut pool, id, Source::Entity) {
                return pool;
            }
        }
    }
    if ask.organize {
        let seeds: Vec<Id> = ask
            .index_hits
            .iter()
            .take(ORGANIZE_SEEDS)
            .copied()
            .collect();
        for id in crate::organize::links(rtx, &seeds) {
            if !add(&mut pool, id, Source::Link) {
                return pool;
            }
        }
        for id in crate::organize::topic_units(rtx, &seeds) {
            if !add(&mut pool, id, Source::Topic) {
                return pool;
            }
        }
    }
    pool
}

/// 前順位 (05 §3.9 の 3 と 13): 項目の本文のその場の語彙の並びと、単位の索引のベクトルの並び (`vec_order`。行の
/// 無い単位は入らない) の RRF で並べ、どちらにも無い単位を集めた順で後ろに足し、上位 `n` 件を返す (プールの位置)。
pub(crate) fn prerank(pool: &Pool, query: &str, vec_order: &[Id], n: usize) -> Vec<usize> {
    let entries: Vec<(Id, &str)> = pool.units.iter().map(|u| (u.id, u.text.as_str())).collect();
    let lex = evorag_retrieval::enum_calibrate::pool_lex_order(query, &entries);
    let rank = |ids: &[Id]| -> Vec<(Id, u32)> {
        ids.iter()
            .enumerate()
            .map(|(i, id)| (*id, u32::try_from(i + 1).unwrap_or(u32::MAX)))
            .collect()
    };
    let (a, b) = (rank(&lex), rank(vec_order));
    let mut order: Vec<Id> = crate::recall::rrf(&[&a, &b]);
    let ranked: HashSet<Id> = order.iter().copied().collect();
    order.extend(
        pool.units
            .iter()
            .map(|u| u.id)
            .filter(|id| !ranked.contains(id)),
    );
    let at: HashMap<Id, usize> = pool
        .units
        .iter()
        .enumerate()
        .map(|(i, u)| (u.id, i))
        .collect();
    order
        .into_iter()
        .filter_map(|id| at.get(&id).copied())
        .take(n)
        .collect()
}

/// 数える単位 1 つ (05 §3.9 の 4)。
#[derive(Debug, Clone)]
pub(crate) struct Counted {
    pub(crate) id: Id,
    pub(crate) body: UnitBody,
    pub(crate) score: f32,
    /// 窓を作る根拠 (今のセッションに無く読めるもの。05 §3.9 の 7)。無ければ窓を作らない。
    pub(crate) anchor: Option<evorag_memory::Anchor>,
    /// 根拠がすべて今のセッションの中にある (窓を作らず「この会話の中」と示す、05 §3.9 の 9)。
    pub(crate) current: bool,
    /// 並べる鍵 (`when` の `from`、無ければ根拠の最初のターンの日付)。
    order_key: String,
}

/// 窓を作る根拠を選ぶ (05 §3.9 の 7): 今のセッション `current` に無く読めるターンの根拠のうち、単位の `when` と同じ
/// `when` を持つもの、無ければ最も新しい `said` の根拠、それも無ければ最も新しい根拠。2 つ目は、根拠がすべて今の
/// セッションの中にあるか。3 つ目は、根拠の最初のターンの日付。
fn window_anchor(
    rtx: &ReadTxn<'_>,
    body: &UnitBody,
    current: Id,
) -> (Option<evorag_memory::Anchor>, bool, Option<String>) {
    let mut sessions: HashMap<Id, Option<(Id, i64)>> = HashMap::new();
    let mut session_of = |t: Id| -> Option<(Id, i64)> {
        *sessions
            .entry(t)
            .or_insert_with(|| match rtx.get(KIND_TURN, t) {
                Ok(Some(Read::Ok(e))) => e
                    .body_as::<TurnBody>()
                    .ok()
                    .map(|b| (b.session, e.created_at.as_millis())),
                _ => None,
            })
    };
    let first_date = body
        .anchors
        .iter()
        .filter_map(|a| session_of(a.turn))
        .map(|(_, at)| at)
        .min()
        .map(|ms| crate::localtime::datetime(ms).chars().take(10).collect());
    let mut others: Vec<&evorag_memory::Anchor> = Vec::new();
    let mut in_current = 0usize;
    for a in &body.anchors {
        match session_of(a.turn) {
            Some((s, _)) if s == current => in_current += 1,
            Some(_) => others.push(a),
            None => {}
        }
    }
    let only_current = others.is_empty() && in_current > 0;
    // 新しい順 (ターンの ID は作った順)。
    others.sort_by(|a, b| b.turn.cmp(&a.turn).then(a.start.cmp(&b.start)));
    let pick = others
        .iter()
        .find(|a| body.when.is_some() && a.when == body.when)
        .or_else(|| others.iter().find(|a| a.kind == AnchorKind::Said))
        .or_else(|| others.first())
        .map(|a| (*a).clone());
    (pick, only_current, first_date)
}

/// 数える単位を決め、時系列の順に並べる (05 §3.9 の 4〜6)。`scored` はリランクした単位と値。リランクした単位を
/// もう一度読み直し (無い・private を除く、05 §3.4 の添える直前のふるい分け)、値が `threshold` 以上の単位を数える。
/// 2 つ目は、読み直しで残った単位 (観測値に書いてよい単位)。
pub(crate) fn count(
    rtx: &ReadTxn<'_>,
    gate: &UnitGate,
    scored: &[(Id, f32)],
    threshold: f64,
    current: Id,
) -> (Vec<Counted>, HashSet<Id>) {
    let mut out: Vec<Counted> = Vec::new();
    let mut kept: HashSet<Id> = HashSet::new();
    for (id, score) in scored {
        let Some((body, _)) = readable(rtx, gate, *id) else {
            continue;
        };
        kept.insert(*id);
        if f64::from(*score) < threshold {
            continue;
        }
        let (anchor, only_current, first) = window_anchor(rtx, &body, current);
        let order_key = body
            .when
            .as_ref()
            .and_then(|w| w.from.clone())
            .or(first)
            .unwrap_or_default();
        out.push(Counted {
            id: *id,
            body,
            score: *score,
            anchor,
            current: only_current,
            order_key,
        });
    }
    (order(out), kept)
}

/// 列挙の結果 (05 §3.9)。観測値は `Selection` の `obs.enumerate` に書く。
#[derive(Debug, Clone, Default)]
pub(crate) struct Enumerated {
    /// 数える単位 (時系列の順)。
    pub(crate) counted: Vec<Counted>,
}

/// 時系列の順 (`when` の `from`、無ければ根拠の最初のターンの日付。同じなら単位の ID) に並べ、`Contested` の単位は、
/// `against` の単位も数える単位にあれば隣に置く (05 §3.9 の 5・6)。
fn order(mut units: Vec<Counted>) -> Vec<Counted> {
    units.sort_by(|a, b| a.order_key.cmp(&b.order_key).then(a.id.cmp(&b.id)));
    let ids: HashSet<Id> = units.iter().map(|u| u.id).collect();
    let mut placed: HashSet<Id> = HashSet::new();
    let mut out: Vec<Counted> = Vec::with_capacity(units.len());
    let by_id: HashMap<Id, Counted> = units.iter().map(|u| (u.id, u.clone())).collect();
    for u in &units {
        if !placed.insert(u.id) {
            continue;
        }
        out.push(u.clone());
        if u.body.state == Some(UnitState::Contested)
            && let Some(a) = u.body.against
            && ids.contains(&a)
            && placed.insert(a)
            && let Some(x) = by_id.get(&a)
        {
            out.push(x.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// verifies: 05 §3.9 (13 の日付の副索引: `from` の期間が範囲と重なる)
    #[test]
    fn date_spans_overlap_by_their_granularity() {
        let over = |d: &str, from: &str, to: &str| {
            let (a, b) = span(d);
            let (lo, _) = span(from);
            let (_, hi) = span(to);
            a <= hi && b >= lo
        };
        assert!(over("2026-03-14", "2026-03", "2026-03"));
        assert!(over("2026-03", "2026-03-10", "2026-03-16"));
        assert!(over("2026", "2026-03-10", "2026-03-16"));
        assert!(!over("2026-02-28", "2026-03", "2026-03"));
        assert!(!over("2026-04", "2026-03-10", "2026-03-16"));
        assert!(!over("2025", "2026-01", "2026-12"));
    }

    fn counted(n: u8, key: &str) -> Counted {
        Counted {
            id: Id::from_bytes([n; 16]),
            body: UnitBody {
                layer: evorag_memory::UnitLayer::World,
                entity: "self".into(),
                aspect: "a".into(),
                free: true,
                value: "v".into(),
                vk: String::new(),
                norm: 1,
                when: None,
                tense: evorag_memory::UnitTense::Current,
                state: Some(UnitState::Live),
                against: None,
                by: None,
                state_at: None,
                private: false,
                pinned: false,
                anchors: Vec::new(),
            },
            score: 0.0,
            anchor: None,
            current: false,
            order_key: key.into(),
        }
    }

    /// 時系列の順に並べ、食い違う単位は隣に置く。
    ///
    /// verifies: 05 §3.9 (5 の `Contested`、6 の並べ方)
    #[test]
    fn units_are_ordered_by_date_and_contested_pairs_sit_together() {
        let mut a = counted(1, "2026-03-01");
        let b = counted(2, "2026-01-01");
        let c = counted(3, "2026-02-01");
        a.body.state = Some(UnitState::Contested);
        a.body.against = Some(b.id);
        let out = order(vec![a.clone(), b.clone(), c.clone()]);
        let ids: Vec<Id> = out.iter().map(|u| u.id).collect();
        // b (1 月) → c (2 月) → a (3 月)。a の相手 b は先に置いたので動かさない。
        assert_eq!(ids, [b.id, c.id, a.id]);
        let mut c2 = c.clone();
        c2.body.state = Some(UnitState::Contested);
        c2.body.against = Some(a.id);
        let out = order(vec![a.clone(), b.clone(), c2.clone()]);
        let ids: Vec<Id> = out.iter().map(|u| u.id).collect();
        assert_eq!(ids, [b.id, c2.id, a.id]);
        // 日付の同じ単位は ID の順。
        let out = order(vec![counted(9, "x"), counted(4, "x")]);
        assert_eq!(out[0].id, Id::from_bytes([4; 16]));
    }
}
