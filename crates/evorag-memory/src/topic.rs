//! 話題の群 (`topic`、04 §5.7、03 §3.3。v0.6 の根)。
//!
//! 単位と区切りの埋め込みから決定論で作る派生の記録。ID は核の単位の ID から作る (時刻の順に並ばない)。失っても
//! `meta` の `memory.organize_fingerprint` が合わなくなって作り直すので、裏の処理の結果として `None` で書き、
//! ジャーナル・退避・書き出しには写さない (03 §3.3 の「v0.6 の種類の耐久性とジャーナル」)。値と本文は持たない。
//!
//! このステップ (M6.2) は形式だけを入れる。群の作り方と読み方は M6.5。

use evorag_store::key::OwnedPart;
use evorag_store::{Envelope, WriteOp};
use evorag_types::{Id, Timestamp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::derived::{Record, RecordError, delete_ops, lookup};

/// 話題の群 (04 §5.7、v0.6)。
pub const KIND_TOPIC: &str = "topic";
/// `topic` の本体の版。
pub const TOPIC_V: u32 = 1;
/// 群の規則の版 (`TOPIC_VERSION`、04 §5.7)。本体の `rules` と指紋に入れる。2 で群のしきい値を 0.90 に上げた (S-18)。
pub const TOPIC_VERSION: u32 = 2;
/// 副索引: 群に入る単位 (単位ごと)。
pub const LOOKUP_TOPIC_UNIT: &str = "unit";
/// 副索引: 群に入る区切り (区切りごと)。
pub const LOOKUP_TOPIC_SEG: &str = "seg";

/// [`derive_topic`] が作りうる副索引の項目 (関係は持たない。単位は導き直しで ID が消えうるため、03 §3.3)。
pub(crate) const TOPIC_LOOKUPS: &[&str] = &[LOOKUP_TOPIC_UNIT, LOOKUP_TOPIC_SEG];

/// 群の ID の作り方の印 (04 §5.7 の「核と ID」)。
const TOPIC_ID_TAG: &[u8] = b"evorag.topic.1";

/// `topic` の本体 (v1、04 §5.7 の「本体」)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicBody {
    /// 群に入る private でない単位の ID (ID の順)。
    pub units: Vec<Id>,
    /// 核の単位の ID (言及の数の多い順、同じなら ID の順。最大 8 件)。
    pub core: Vec<Id>,
    /// 群に入る区切りの ID (ID の順)。
    pub segments: Vec<Id>,
    /// 群がまたぐセッションの数。
    pub sessions: u32,
    /// 群の単位の並びの日付の最小と最大 (`YYYY-MM-DD`)。日付のある単位が無ければ null。
    pub from: Option<String>,
    pub to: Option<String>,
    /// 点のベクトルを作った埋め込みのモデルの model_key。
    pub embed_model: String,
    /// 群の規則の版 ([`TOPIC_VERSION`])。
    pub rules: u32,
}

/// 群の ID: SHA-256 (`"evorag.topic.1"` ‖ 0x00 ‖ 核の単位の ID を順に並べた 16 バイトずつ) の頭の 16 バイト
/// (04 §5.7)。核が変わらなければ、単位が増えても ID は変わらない。
#[must_use]
pub fn topic_id(core: &[Id]) -> Id {
    let mut h = Sha256::new();
    h.update(TOPIC_ID_TAG);
    h.update([0u8]);
    for id in core {
        h.update(id.as_bytes());
    }
    let digest = h.finalize();
    let mut id = [0u8; 16];
    id.copy_from_slice(&digest[..16]);
    Id::from_bytes(id)
}

#[derive(Deserialize)]
struct UnitsField {
    #[serde(default)]
    units: Vec<Id>,
}

#[derive(Deserialize)]
struct SegmentsField {
    #[serde(default)]
    segments: Vec<Id>,
}

/// `topic` の副索引 (03 §3.3)。項目ごとに別の型で読む (03 §4.2 の規則 11)。
pub(crate) fn derive_topic(e: &Envelope) -> Vec<WriteOp> {
    let mut ops = Vec::new();
    if let Ok(b) = e.body_as::<UnitsField>() {
        let units: std::collections::BTreeSet<Id> = b.units.into_iter().collect();
        ops.extend(
            units
                .into_iter()
                .map(|u| lookup(KIND_TOPIC, LOOKUP_TOPIC_UNIT, OwnedPart::Id(u), e.id)),
        );
    }
    if let Ok(b) = e.body_as::<SegmentsField>() {
        let segs: std::collections::BTreeSet<Id> = b.segments.into_iter().collect();
        ops.extend(
            segs.into_iter()
                .map(|s| lookup(KIND_TOPIC, LOOKUP_TOPIC_SEG, OwnedPart::Id(s), e.id)),
        );
    }
    ops
}

/// 群を書く操作 (封筒と副索引)。`id` は [`topic_id`]。`previous` は読み直した前の同じ群の記録。
///
/// # Errors
/// `previous` が同じ群の記録でないとき、本体を CBOR にできないとき。
pub fn topic_ops(
    id: Id,
    now: Timestamp,
    body: &TopicBody,
    previous: Option<&Envelope>,
) -> Result<Vec<WriteOp>, RecordError> {
    Record {
        kind: KIND_TOPIC,
        v: TOPIC_V,
        id,
        now,
        body,
        derive: derive_topic,
    }
    .ops(previous)
}

/// 群を消す操作 (封筒と副索引)。
#[must_use]
pub fn topic_delete_ops(env: &Envelope) -> Vec<WriteOp> {
    delete_ops(env, derive_topic)
}

/// 本体を読めない群 `id` を消す操作: 副索引 (`unit`・`seg`) の全範囲からその ID の項目を探して消し、封筒を消す
/// (03 §4.2 の規則 6)。
///
/// # Errors
/// 読み取りの誤り。
pub fn topic_purge_ops(
    tx: &evorag_store::ReadTxn<'_>,
    id: Id,
) -> Result<Vec<WriteOp>, crate::MemoryError> {
    let mut ops = crate::derived::stale_lookup_deletes(tx, KIND_TOPIC, TOPIC_LOOKUPS, id)?;
    ops.push(WriteOp::Delete {
        kind: KIND_TOPIC.into(),
        id,
    });
    Ok(ops)
}

// ---------------------------------------------------------------------------------------------------------------
// 群の作り方 (04 §5.7 の「話題の群の作り方」。M6.5)。I/O を持たない決定論の関数。
// ---------------------------------------------------------------------------------------------------------------

/// 1 つの群の点の上限 (04 §5.7 の「群」)。
pub const TOPIC_MAX_POINTS: usize = 64;
/// 核の単位の上限 (04 §5.7 の「核と ID」)。
pub const TOPIC_CORE_MAX: usize = 8;
/// 相互の近傍の数 (04 §5.7 の「辺」)。
pub const TOPIC_NEIGHBORS: usize = 5;
/// 群のしきい値 (開発側の表に無いモデル、04 §5.7 の「辺」。S-18 で 0.80 から 0.90 に上げた)。1/10000 に丸めた
/// 余弦で比べる。値を変えたら [`TOPIC_VERSION`] を上げる (指紋に入れて群を作り直させる)。
pub const TOPIC_THRESHOLD_DEFAULT: i32 = 9_000;

/// 群の点 (区切り 1 つ、04 §5.7 の「点」)。
#[derive(Debug, Clone, PartialEq)]
pub struct TopicPoint {
    pub segment: Id,
    pub session: Id,
    /// その区切りに根拠を持つ private でない単位 (ID の順、重ねない)。
    pub units: Vec<Id>,
    /// それらの単位の entity (`self` を除く)。
    pub entities: std::collections::BTreeSet<String>,
    /// 点のベクトル ([`point_vector`] で長さ 1 にしたもの)。
    pub vector: Vec<f32>,
}

/// 群を作るときに要る単位の値 (値と本文は持たない)。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TopicUnitInfo {
    /// 言及の数 (04 §5.8)。
    pub mentions: u32,
    /// 並びの日付 (`when` の `from` の期間の始め、`YYYY-MM-DD`。無ければ `None`、[`order_date`])。
    pub date: Option<String>,
}

/// 並びの日付 (04 §5.7 の「時系列」): `YYYY`・`YYYY-MM` は期間の始めの日にそろえる。形の合わない値は `None`。
#[must_use]
pub fn order_date(from: &str) -> Option<String> {
    let ok = |s: &str| s.chars().all(|c| c.is_ascii_digit());
    match from.len() {
        4 if ok(from) => Some(format!("{from}-01-01")),
        7 if ok(&from[..4]) && &from[4..5] == "-" && ok(&from[5..]) => Some(format!("{from}-01")),
        10 if ok(&from[..4]) && ok(&from[5..7]) && ok(&from[8..]) => Some(from.to_owned()),
        _ => None,
    }
}

/// 点のベクトル: `parts` (ID の順に並べた埋め込み) を要素の順に足して長さ 1 にする (04 §5.7 の「点」)。次元が
/// そろわない・空・長さが 0・有限でないときは `None` (その区切りは今回の点にしない)。
#[must_use]
pub fn point_vector(parts: &[&[f32]]) -> Option<Vec<f32>> {
    let dim = parts.first()?.len();
    if dim == 0 || parts.iter().any(|p| p.len() != dim) {
        return None;
    }
    let mut sum = vec![0f32; dim];
    for p in parts {
        for (s, x) in sum.iter_mut().zip(p.iter()) {
            *s += *x;
        }
    }
    let norm = sum.iter().map(|x| x * x).sum::<f32>().sqrt();
    if !norm.is_finite() || norm == 0.0 {
        return None;
    }
    sum.iter_mut().for_each(|x| *x /= norm);
    Some(sum)
}

/// 余弦を 1/10000 に丸めた整数 (04 §5.7 の「辺」: 要素の順に足した f32 の値を丸めて比べる)。どちらも長さ 1 の
/// ベクトルとして内積をとる。
#[must_use]
pub fn rounded_cos(a: &[f32], b: &[f32]) -> i32 {
    let mut dot = 0f32;
    for (x, y) in a.iter().zip(b.iter()) {
        dot += x * y;
    }
    #[expect(clippy::cast_possible_truncation, reason = "余弦は -1〜1 なので収まる")]
    let r = (f64::from(dot) * 10_000.0).round() as i32;
    r
}

fn find(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

/// 群を作る (04 §5.7 の「話題の群の作り方」)。`points` の順は問わない (区切りの ID の順に並べ直す)。`threshold` は
/// 1/10000 に丸めた余弦のしきい値。`units` に無い単位は言及の数 0・日付なしとして扱う。返す群は ID の順。
#[must_use]
pub fn build_topics(
    points: &[TopicPoint],
    units: &std::collections::BTreeMap<Id, TopicUnitInfo>,
    threshold: i32,
    embed_model: &str,
) -> Vec<(Id, TopicBody)> {
    use std::collections::{BTreeMap, BTreeSet};
    let mut pts: Vec<&TopicPoint> = points.iter().collect();
    pts.sort_by_key(|p| p.segment);
    pts.dedup_by_key(|p| p.segment);
    let n = pts.len();
    // 近い 5 点 (同点は区切りの ID の順) と余弦。
    let mut cos = vec![0i32; n * n];
    for i in 0..n {
        for j in (i + 1)..n {
            let c = rounded_cos(&pts[i].vector, &pts[j].vector);
            cos[i * n + j] = c;
            cos[j * n + i] = c;
        }
    }
    let near: Vec<BTreeSet<usize>> = (0..n)
        .map(|i| {
            let mut others: Vec<usize> = (0..n).filter(|j| *j != i).collect();
            others.sort_by(|a, b| cos[i * n + b].cmp(&cos[i * n + a]).then(a.cmp(b)));
            others.into_iter().take(TOPIC_NEIGHBORS).collect()
        })
        .collect();
    let mut parent: Vec<usize> = (0..n).collect();
    let union = |parent: &mut Vec<usize>, a: usize, b: usize| {
        let (ra, rb) = (find(parent, a), find(parent, b));
        if ra != rb {
            parent[ra.max(rb)] = ra.min(rb);
        }
    };
    for i in 0..n {
        for j in (i + 1)..n {
            let similar =
                cos[i * n + j] >= threshold && near[i].contains(&j) && near[j].contains(&i);
            let shared = !similar && !pts[i].entities.is_disjoint(&pts[j].entities);
            if similar || shared {
                union(&mut parent, i, j);
            }
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..n {
        let r = find(&mut parent, i);
        groups.entry(r).or_default().push(i);
    }
    let mut out: BTreeMap<Id, TopicBody> = BTreeMap::new();
    for (_, mut members) in groups {
        if members.len() > TOPIC_MAX_POINTS {
            // 点のベクトルの平均に最も近い 64 点 (同点は区切りの ID の順)。
            let dim = pts[members[0]].vector.len();
            let mut mean = vec![0f32; dim];
            for &m in &members {
                for (s, x) in mean.iter_mut().zip(pts[m].vector.iter()) {
                    *s += *x;
                }
            }
            let mean = point_vector(&[&mean]).unwrap_or(mean);
            members.sort_by(|a, b| {
                rounded_cos(&pts[*b].vector, &mean)
                    .cmp(&rounded_cos(&pts[*a].vector, &mean))
                    .then(a.cmp(b))
            });
            members.truncate(TOPIC_MAX_POINTS);
            members.sort_unstable();
        }
        let sessions: BTreeSet<Id> = members.iter().map(|m| pts[*m].session).collect();
        if sessions.len() < 2 {
            continue;
        }
        let unit_ids: BTreeSet<Id> = members
            .iter()
            .flat_map(|m| pts[*m].units.iter().copied())
            .collect();
        if unit_ids.is_empty() {
            continue;
        }
        let info = |u: &Id| units.get(u).cloned().unwrap_or_default();
        let mut by_mentions: Vec<Id> = unit_ids.iter().copied().collect();
        by_mentions.sort_by(|a, b| info(b).mentions.cmp(&info(a).mentions).then(a.cmp(b)));
        let core: Vec<Id> = by_mentions.into_iter().take(TOPIC_CORE_MAX).collect();
        let id = topic_id(&core);
        if out.contains_key(&id) {
            continue;
        }
        let dates: Vec<String> = unit_ids.iter().filter_map(|u| info(u).date).collect();
        out.insert(
            id,
            TopicBody {
                units: unit_ids.into_iter().collect(),
                core,
                segments: members.iter().map(|m| pts[*m].segment).collect(),
                sessions: u32::try_from(sessions.len()).unwrap_or(u32::MAX),
                from: dates.iter().min().cloned(),
                to: dates.iter().max().cloned(),
                embed_model: embed_model.to_owned(),
                rules: TOPIC_VERSION,
            },
        );
    }
    out.into_iter().collect()
}

#[cfg(test)]
mod build_tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    fn id(n: u8) -> Id {
        Id::from_bytes([n; 16])
    }

    fn point(seg: u8, session: u8, units: &[u8], entities: &[&str], v: &[f32]) -> TopicPoint {
        TopicPoint {
            segment: id(seg),
            session: id(session),
            units: units.iter().map(|u| id(*u)).collect(),
            entities: entities
                .iter()
                .map(|e| (*e).to_owned())
                .collect::<BTreeSet<_>>(),
            vector: point_vector(&[v]).expect("vector"),
        }
    }

    /// 近い点は 2 つのセッションにまたがれば群になり、1 つのセッションだけの集まりは群にしない。
    ///
    /// verifies: AC-FR-321-2 (1 つのセッションだけの集まりは群にしない), 04 §5.7 (話題の群の作り方の「辺」「群」)
    #[test]
    fn close_points_across_sessions_make_a_topic() {
        let points = vec![
            point(1, 1, &[11], &[], &[1.0, 0.0, 0.0]),
            point(2, 2, &[12], &[], &[0.99, 0.1, 0.0]),
            point(3, 3, &[13], &[], &[0.0, 0.0, 1.0]),
            point(4, 3, &[14], &[], &[0.0, 0.1, 0.99]),
        ];
        let topics = build_topics(&points, &BTreeMap::new(), TOPIC_THRESHOLD_DEFAULT, "emb");
        assert_eq!(topics.len(), 1, "{topics:?}");
        let (tid, t) = &topics[0];
        assert_eq!(t.segments, [id(1), id(2)]);
        assert_eq!(t.sessions, 2);
        assert_eq!(t.units, [id(11), id(12)]);
        assert_eq!(*tid, topic_id(&t.core));
        assert_eq!(t.rules, TOPIC_VERSION);
        assert_eq!(t.embed_model, "emb");
    }

    /// 同じ entity (`self` を除く) を持つ点は、余弦に関わらずつながる。核は言及の数の多い順で、ID は核で決まる。
    ///
    /// verifies: 04 §5.7 (辺の entity、核と ID)
    #[test]
    fn a_shared_entity_links_points_and_the_core_follows_mentions() {
        let points = vec![
            point(1, 1, &[21, 22], &["汐見坂"], &[1.0, 0.0]),
            point(2, 2, &[23], &["汐見坂"], &[0.0, 1.0]),
        ];
        let mut units = BTreeMap::new();
        units.insert(
            id(23),
            TopicUnitInfo {
                mentions: 5,
                date: Some("2026-03-01".into()),
            },
        );
        units.insert(
            id(21),
            TopicUnitInfo {
                mentions: 1,
                date: Some("2026-01-10".into()),
            },
        );
        let topics = build_topics(&points, &units, TOPIC_THRESHOLD_DEFAULT, "emb");
        assert_eq!(topics.len(), 1);
        let t = &topics[0].1;
        assert_eq!(t.core, [id(23), id(21), id(22)]);
        assert_eq!(t.from.as_deref(), Some("2026-01-10"));
        assert_eq!(t.to.as_deref(), Some("2026-03-01"));
        // 核が 8 件に満ちた後は、言及の少ない単位が増えても ID は同じ。
        let full: Vec<u8> = (30..38).collect();
        let mut base = vec![
            point(1, 1, &full, &["汐見坂"], &[1.0, 0.0]),
            point(2, 2, &[23], &["汐見坂"], &[0.0, 1.0]),
        ];
        for u in &full {
            units.insert(
                id(*u),
                TopicUnitInfo {
                    mentions: 2,
                    date: None,
                },
            );
        }
        let before = build_topics(&base, &units, TOPIC_THRESHOLD_DEFAULT, "emb");
        base.push(point(3, 3, &[40], &["汐見坂"], &[0.5, 0.5]));
        let after = build_topics(&base, &units, TOPIC_THRESHOLD_DEFAULT, "emb");
        assert_eq!(after[0].0, before[0].0);
        assert_eq!(after[0].1.units.len(), 10);
    }

    /// 相互の近傍でない近い点はつながらない (鎖のように伸びるのを防ぐ)。入力の順に依らず同じ結果になる。
    ///
    /// verifies: 04 §5.7 (辺の相互の近傍、決定論)
    #[test]
    fn edges_need_mutual_neighbours_and_the_order_does_not_matter() {
        // 点 1 の近い 5 点に入るが、点 7 から見ると近い 5 点の外にある。
        let mut points = vec![point(1, 1, &[1], &[], &[1.0, 0.0])];
        for k in 2..=7u8 {
            let a = 0.95 + f32::from(k) * 0.005;
            points.push(point(k, 2, &[k + 10], &[], &[a, (1.0 - a * a).sqrt()]));
        }
        let a = build_topics(&points, &BTreeMap::new(), TOPIC_THRESHOLD_DEFAULT, "e");
        let mut rev = points.clone();
        rev.reverse();
        let b = build_topics(&rev, &BTreeMap::new(), TOPIC_THRESHOLD_DEFAULT, "e");
        assert_eq!(a, b);
        assert_eq!(rounded_cos(&[1.0, 0.0], &[0.6, 0.8]), 6_000);
    }

    /// 同じ点と単位から、点を渡す順 (区切りの到着の順) をどう乱しても、同じ群が同じ ID で導かれる。群が 1 つだけ
    /// でない形 (余弦でつながる組・entity でつながる組・群にならない点) で確かめる。
    ///
    /// verifies: AC-FR-321-1, 04 §5.7 (話題の群の作り方の決定論、核と ID)
    #[test]
    fn the_same_points_in_any_order_give_the_same_topics_and_ids() {
        let points = vec![
            point(1, 1, &[11, 12], &[], &[1.0, 0.0, 0.0]),
            point(2, 2, &[13], &[], &[0.99, 0.1, 0.0]),
            point(3, 3, &[21], &["汐見坂"], &[0.0, 1.0, 0.0]),
            point(4, 4, &[22], &["汐見坂"], &[0.0, 0.0, 1.0]),
            point(5, 5, &[31], &[], &[0.0, 0.7, 0.7]),
            point(6, 6, &[32], &[], &[0.0, 0.71, 0.69]),
            // どの点とも近くなく、entity も無い (群にならない)。
            point(7, 7, &[41], &[], &[0.6, -0.8, 0.0]),
        ];
        let mut units = BTreeMap::new();
        for (u, mentions, date) in [
            (12u8, 4u32, Some("2026-02-01")),
            (11, 4, None),
            (13, 1, Some("2026-01-15")),
            (22, 2, Some("2026-05-05")),
        ] {
            units.insert(
                id(u),
                TopicUnitInfo {
                    mentions,
                    date: date.map(str::to_owned),
                },
            );
        }
        let base = build_topics(&points, &units, TOPIC_THRESHOLD_DEFAULT, "emb");
        assert_eq!(base.len(), 3, "{base:?}");
        for (tid, t) in &base {
            assert_eq!(*tid, topic_id(&t.core));
        }
        // 逆順・回した順と、決まった種の xorshift で混ぜた順。
        let mut orders: Vec<Vec<TopicPoint>> = Vec::new();
        let mut rev = points.clone();
        rev.reverse();
        orders.push(rev);
        for k in 1..points.len() {
            let mut r = points.clone();
            r.rotate_left(k);
            orders.push(r);
        }
        for seed in 1..=20u64 {
            let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
            let mut p = points.clone();
            for i in (1..p.len()).rev() {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let j = usize::try_from(x % (i as u64 + 1)).expect("small");
                p.swap(i, j);
            }
            orders.push(p);
        }
        for p in orders {
            assert_eq!(
                build_topics(&p, &units, TOPIC_THRESHOLD_DEFAULT, "emb"),
                base,
                "order {:?}",
                p.iter().map(|x| x.segment).collect::<Vec<_>>()
            );
        }
    }

    /// 64 点を超える群は、平均に近い 64 点に絞る。
    ///
    /// verifies: 04 §5.7 (群の点の上限)
    #[test]
    fn a_topic_keeps_at_most_64_points() {
        let points: Vec<TopicPoint> = (0..70u8)
            .map(|k| {
                point(
                    k + 1,
                    k % 3,
                    &[k + 100],
                    &["鳴瀬台"],
                    &[1.0, f32::from(k) / 100.0],
                )
            })
            .collect();
        let topics = build_topics(&points, &BTreeMap::new(), TOPIC_THRESHOLD_DEFAULT, "e");
        assert_eq!(topics.len(), 1);
        assert_eq!(topics[0].1.segments.len(), TOPIC_MAX_POINTS);
    }

    /// 並びの日付は期間の始め。点のベクトルは足して長さ 1 にする。
    ///
    /// verifies: 04 §5.7 (時系列の並びの日付、点)
    #[test]
    fn order_dates_and_point_vectors() {
        assert_eq!(order_date("2026").as_deref(), Some("2026-01-01"));
        assert_eq!(order_date("2026-04").as_deref(), Some("2026-04-01"));
        assert_eq!(order_date("2026-04-09").as_deref(), Some("2026-04-09"));
        assert_eq!(order_date("today"), None);
        let v = point_vector(&[&[3.0, 0.0], &[0.0, 4.0]]).expect("v");
        assert!((v[0] - 0.6).abs() < 1e-6 && (v[1] - 0.8).abs() < 1e-6);
        assert!(point_vector(&[&[1.0, 0.0], &[1.0]]).is_none());
        assert!(point_vector(&[]).is_none());
    }
}

// ---------------------------------------------------------------------------------------------------------------
// 忘れる・private・削除の波及 (04 §7.2 の「v0.6 の置き場所の当て方」、§5.7。M6.5)
// ---------------------------------------------------------------------------------------------------------------

/// `units` のどれかを `units` に持つか、`segments` のどれかを `segments` に持つ群を消す操作と、
/// `memory.organize_fingerprint` を消す操作 (次の短い待機で作り直させる)。消す群が無ければ空。
///
/// # Errors
/// 副索引か記録を読めないとき。
pub fn topic_deletes_for(
    tx: &evorag_store::ReadTxn<'_>,
    units: &std::collections::BTreeSet<Id>,
    segments: &std::collections::BTreeSet<Id>,
) -> Result<Vec<WriteOp>, crate::MemoryError> {
    use evorag_store::key::Part;
    use evorag_store::relations::LookupRange;
    let mut topics = std::collections::BTreeSet::new();
    for (field, ids) in [(LOOKUP_TOPIC_UNIT, units), (LOOKUP_TOPIC_SEG, segments)] {
        for id in ids {
            for e in tx.lookup(
                KIND_TOPIC,
                field,
                &LookupRange::Eq(Part::Id(*id)),
                false,
                None,
            )? {
                topics.insert(e.id);
            }
        }
    }
    let mut ops = Vec::new();
    for t in topics {
        match tx.get(KIND_TOPIC, t)? {
            Some(evorag_store::Read::Ok(e)) => ops.extend(topic_delete_ops(&e)),
            Some(_) => ops.extend(topic_purge_ops(tx, t)?),
            None => {}
        }
    }
    if !ops.is_empty() {
        ops.push(WriteOp::SetDerivedMeta(
            evorag_store::meta_values::DerivedMeta::OrganizeFingerprint(None),
        ));
    }
    Ok(ops)
}

/// `ops` が消す見出しの台帳の群を消す操作 (04 §5.7 の「見出しの台帳と忘れる」の作りの細目 (M6.5))。見出しの台帳を
/// 忘れるで消したら、その群も同じ依頼で消して整理の指紋を消す (群の ID の見出しの鍵を、消した ID として索引から
/// すぐに除くため。群は次の短い待機で作り直し、見出しは次の長い待機で呼び直す)。`ops` がすでに消す群は足さない。
///
/// # Errors
/// 読み取りの誤り。
pub fn topic_deletes_for_titles(
    tx: &evorag_store::ReadTxn<'_>,
    ops: &[WriteOp],
) -> Result<Vec<WriteOp>, crate::MemoryError> {
    let mut deleted_topics = std::collections::BTreeSet::new();
    let mut ledgers = Vec::new();
    for op in ops {
        if let WriteOp::Delete { kind, id } = op {
            if kind == KIND_TOPIC {
                deleted_topics.insert(*id);
            } else if kind == crate::KIND_PROPOSAL {
                ledgers.push(*id);
            }
        }
    }
    let mut topics = std::collections::BTreeSet::new();
    for id in ledgers {
        if let Some(evorag_store::Read::Ok(e)) = tx.get(crate::KIND_PROPOSAL, id)?
            && let Ok(b) = e.body_as::<crate::TopicTitleBody>()
            && b.call == crate::ledger::CALL_TOPIC_TITLE
            && let Some(t) = b.topic
            && !deleted_topics.contains(&t)
        {
            topics.insert(t);
        }
    }
    let mut out = Vec::new();
    for t in topics {
        if let Some(evorag_store::Read::Ok(e)) = tx.get(KIND_TOPIC, t)? {
            out.extend(topic_delete_ops(&e));
        }
    }
    if !out.is_empty() {
        out.push(WriteOp::SetDerivedMeta(
            evorag_store::meta_values::DerivedMeta::OrganizeFingerprint(None),
        ));
    }
    Ok(out)
}

#[derive(Deserialize)]
struct TitleLineUnit {
    unit: Id,
}

#[derive(Deserialize)]
struct TitleLineUnits {
    #[serde(default)]
    lines: Vec<TitleLineUnit>,
}

#[derive(Deserialize)]
struct TitleUnitsBody {
    #[serde(default)]
    inputs: Option<TitleLineUnits>,
}

/// 見出しの台帳 (副索引 `topic` を持つ `proposal`) のうち、`inputs` の `lines` の単位のどれかが `units` にあるものを
/// 消す操作 (04 §5.7 の「見出しの台帳とセッションの削除」。単位は削除の前の単位の根拠で決める)。`lines` に今の DB に
/// 無い単位を持つ見出しの台帳と、本体を読めない見出しの台帳も消す (出典を確かめられない言い換えを、DB と退避に
/// 残さないため。作りの細目 (M6.5))。
///
/// # Errors
/// 副索引か記録を読めないとき。
pub fn title_ledger_deletes_for(
    tx: &evorag_store::ReadTxn<'_>,
    units: &std::collections::BTreeSet<Id>,
) -> Result<Vec<WriteOp>, crate::MemoryError> {
    use evorag_store::relations::LookupRange;
    let mut ledgers = std::collections::BTreeSet::new();
    for e in tx.lookup(
        crate::ledger::KIND_PROPOSAL,
        crate::ledger::LOOKUP_LEDGER_TOPIC,
        &LookupRange::Between {
            from: None,
            to: None,
        },
        false,
        None,
    )? {
        ledgers.insert(e.id);
    }
    let mut ops = Vec::new();
    for l in ledgers {
        if let Some(evorag_store::Read::Ok(e)) = tx.get(crate::ledger::KIND_PROPOSAL, l)? {
            // 行の単位が消した単位か、もう無い単位 (導き直しで ID が変わった・消えた。言い換えの出典を確かめられ
            // ない) なら消す。
            let hit = match e.body_as::<TitleUnitsBody>() {
                Ok(b) => match b.inputs {
                    Some(i) => {
                        let mut hit = false;
                        for x in &i.lines {
                            if units.contains(&x.unit)
                                || tx.get(crate::unit::KIND_UNIT, x.unit)?.is_none()
                            {
                                hit = true;
                                break;
                            }
                        }
                        hit
                    }
                    None => false,
                },
                Err(_) => true,
            };
            if hit {
                ops.extend(crate::write::ledger_embedding_deletes(tx, l)?);
                ops.extend(crate::write::delete_segment_or_ledger(&e));
            }
        }
    }
    Ok(ops)
}
