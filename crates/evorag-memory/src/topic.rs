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
/// 群の規則の版 (`TOPIC_VERSION`、04 §5.7)。本体の `rules` と指紋に入れる。
pub const TOPIC_VERSION: u32 = 1;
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
