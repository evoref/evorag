//! 学習の記録の置き場所 (`case`・`learned`・`adoption`、04 §5.10、03 §3.3。v0.6 の根)。
//!
//! 中身の意味の正本は 13。どれも値の文字列と本文と利用者の言葉を持たない (ターンの ID と改訂の番号・範囲・値の鍵・
//! 属性の鍵・呼び名の鍵・数値・変種の名前だけ、13 §6.2)。
//!
//! - `case` (事例) と `learned` (学習の結果と候補) は派生。中身から ID を作り、`None` で書き、ジャーナル・退避・
//!   書き出しに写さない。
//! - `adoption` (採用の記録と、利用者の明示の辞書の操作) は正本。`Immediate` で書き、DB とジャーナルの 2 か所に持つ。
//!   追記だけで、書き換えも削除もしない。
//!
//! 列挙の値 (`stage`・`scope`・`action`・`origin`・`state`) は文字列で持つ (足すだけ。知らない値の記録も丸ごと読めなく
//! ならないように)。このステップ (M6.2) は形式だけを入れる。事例の導出・評価・採用の当て方は M6.8。

use std::collections::BTreeSet;

use evorag_store::key::OwnedPart;
use evorag_store::{BodyError, Envelope, WriteOp, WriteRequest};
use evorag_types::{Id, Timestamp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::derived::{Record, RecordError, delete_ops, link, lookup};
use crate::kinds::SrcRev;
use crate::write::Writes;

/// 学習と評価の事例 (04 §5.10、v0.6)。派生。
pub const KIND_CASE: &str = "case";
/// `case` の本体の版。
pub const CASE_V: u32 = 1;
/// 学習の結果と候補 (04 §5.10、v0.6)。派生。
pub const KIND_LEARNED: &str = "learned";
/// `learned` の本体の版。
pub const LEARNED_V: u32 = 1;
/// 学習の採用の記録 (04 §5.10、v0.6)。正本。
pub const KIND_ADOPTION: &str = "adoption";
/// `adoption` の本体の版。
pub(crate) const ADOPTION_V: u32 = 1;

/// 副索引: 出典のターン (`case`・`learned`)。
pub const LOOKUP_LEARNING_SRC: &str = "src";
/// 副索引: 学習の段 (`case`・`learned`・`adoption`)。
pub const LOOKUP_LEARNING_STAGE: &str = "stage";
/// 副索引: 効く範囲 (`learned`・`adoption`)。
pub const LOOKUP_LEARNING_SCOPE: &str = "scope";
/// 関係: 採用の記録 → 巻き戻す・指す相手の採用 (`target`・`also`)。
pub const REL_ADOPTION_CANCELS: &str = "cancels";

pub(crate) const CASE_LOOKUPS: &[&str] = &[LOOKUP_LEARNING_SRC, LOOKUP_LEARNING_STAGE];
pub(crate) const LEARNED_LOOKUPS: &[&str] = &[
    LOOKUP_LEARNING_SRC,
    LOOKUP_LEARNING_STAGE,
    LOOKUP_LEARNING_SCOPE,
];
pub(crate) const ADOPTION_RELS: &[&str] = &[REL_ADOPTION_CANCELS];
pub(crate) const ADOPTION_LOOKUPS: &[&str] = &[LOOKUP_LEARNING_STAGE, LOOKUP_LEARNING_SCOPE];

/// 採用の記録の出来事 (`action`、04 §5.10)。足すだけの文字列。知らない値は当てずに数える。
pub const ACTION_EVALUATE: &str = "evaluate";
pub const ACTION_ADOPT: &str = "adopt";
pub const ACTION_REJECT: &str = "reject";
pub const ACTION_ROLLBACK: &str = "rollback";
pub const ACTION_RECHECK: &str = "recheck";
pub const ACTION_MERGE: &str = "merge";
pub const ACTION_UNMERGE: &str = "unmerge";
/// 採用の記録を足した者 (`origin`)。無い・知らない値は [`ORIGIN_LEARNING_USER`] として読む。
pub const ORIGIN_LEARNING_USER: &str = "user";
/// 自動の巻き戻し。
pub const ORIGIN_LEARNING_AUTO: &str = "auto";
/// 候補の状態 (`state`): 採れる候補。
pub const LEARNED_CANDIDATE: &str = "candidate";
/// 候補の状態: 利用者が断った (同じ候補を繰り返さない)。
pub const LEARNED_REJECTED: &str = "rejected";

/// 単位の鍵 (entity, 属性 (辞書の属性の名前か属性の鍵), 値の鍵)。事例の目当てと候補の支えに使う。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct UnitKeyRef {
    pub entity: String,
    pub aspect: String,
    pub vk: String,
}

/// 事例の入力の候補 1 つ (往復の発話のターンと、そのときのリランクの生の値)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaseCandidate {
    pub pair: Id,
    pub score: Option<f32>,
}

/// 事例の入力 (13 §3.3): 問いのターン、そのときの観測値の候補とリランクの生の値、リランカーの model_key、観測値の
/// `versions` (名前 → 版)。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CaseInput {
    pub query: Option<Id>,
    #[serde(default)]
    pub candidates: Vec<CaseCandidate>,
    pub reranker: Option<String>,
    #[serde(default)]
    pub versions: std::collections::BTreeMap<String, u32>,
}

/// 事例の目当て: 往復の発話のターンか、単位の鍵の並び。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseTarget {
    pub pair: Option<Id>,
    #[serde(default)]
    pub units: Vec<UnitKeyRef>,
}

/// 事例のラベル (対の正・負と、その印の記録の ID)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseLabel {
    pub positive: bool,
    pub record: Id,
}

/// `case` の本体 (v1、04 §5.10 の「事例」)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaseBody {
    /// 学習の段 (13 の名前。足すだけの文字列)。
    pub stage: String,
    /// 出典のターンと改訂の番号 (問いのターンを含む)。
    pub src: Vec<SrcRev>,
    pub input: CaseInput,
    pub target: CaseTarget,
    pub label: CaseLabel,
    /// 印を付けた時刻 (UTC、ミリ秒)。
    pub at: i64,
    /// 事例の作り方の版。
    pub rules: u32,
}

/// ID の作り方の印 (04 §5.10)。
const CASE_ID_TAG: &[u8] = b"evorag.case.1";
const LEARNED_ID_TAG: &[u8] = b"evorag.learned.1";

fn head16(h: Sha256) -> Id {
    let digest = h.finalize();
    let mut id = [0u8; 16];
    id.copy_from_slice(&digest[..16]);
    Id::from_bytes(id)
}

/// 事例の ID: SHA-256 (`"evorag.case.1"` ‖ 0x00 ‖ `stage` ‖ 0x00 ‖ 出典のターンの ID の並び ‖ 目当て) の頭の 16 バイト
/// (04 §5.10)。目当ては、往復なら 0x01 ‖ その ID、単位の鍵なら 0x02 の後に鍵ごとに entity ‖ 0x00 ‖ 属性 ‖ 0x00 ‖
/// 値の鍵 ‖ 0x00 (M6.2 で決めた)。
#[must_use]
pub fn case_id(stage: &str, src: &[SrcRev], target: &CaseTarget) -> Id {
    let mut h = Sha256::new();
    h.update(CASE_ID_TAG);
    h.update([0u8]);
    h.update(stage.as_bytes());
    h.update([0u8]);
    for s in src {
        h.update(s.turn.as_bytes());
    }
    if let Some(pair) = target.pair {
        h.update([1u8]);
        h.update(pair.as_bytes());
    } else {
        h.update([2u8]);
        for u in &target.units {
            for part in [&u.entity, &u.aspect, &u.vk] {
                h.update(part.as_bytes());
                h.update([0u8]);
            }
        }
    }
    head16(h)
}

/// 名前と数値の組 (`numbers`・`base` の要素、04 §5.10)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NamedNumber {
    pub name: String,
    pub value: f64,
}

/// 名前の順に並べた数値の並び (04 §5.10 の「中身の書き方」の数値)。同じ名前は後のものを採る。
#[must_use]
pub fn named_numbers(items: impl IntoIterator<Item = (String, f64)>) -> Vec<NamedNumber> {
    let map: std::collections::BTreeMap<String, f64> = items.into_iter().collect();
    map.into_iter()
        .map(|(name, value)| NamedNumber { name, value })
        .collect()
}

/// ターンの ID の範囲 (`{from, to}`。材料と保留の切片、04 §5.10 の「評価の要約」)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnRange {
    pub from: Id,
    pub to: Id,
}

/// 候補の中身 (`payload`、04 §5.10 の「中身の書き方」)。最上位を平らにし、使わない項目は null か空の並びにする。値の
/// 文字列を持たない。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LearnedPayload {
    /// 数値 (段 1・列挙のしきい値など。名前の順、[`named_numbers`])。
    #[serde(default)]
    pub numbers: Vec<NamedNumber>,
    /// 変種の名前と `schema` (段 2)。
    pub variant: Option<String>,
    pub schema: Option<u32>,
    /// 辞書の写し: 自由記述の属性の鍵と、写す先の辞書の属性の名前。
    pub aspect_mac: Option<String>,
    pub aspect: Option<String>,
    /// entity の別名: 2 つの呼び名の鍵と、まとめた後の呼び名の鍵。
    #[serde(default)]
    pub names: Vec<String>,
    pub canonical: Option<String>,
    /// 問いの分析の語: 語の鍵と、分析の種類。
    pub term: Option<String>,
    pub analysis: Option<String>,
    /// 対応付けの出典の単位の値の鍵の集合 (忘れるの `vks` と比べる、04 §5.10)。
    #[serde(default)]
    pub src_vks: Vec<String>,
}

/// 支えた根拠 (`support`)。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearnedSupport {
    #[serde(default)]
    pub src: Vec<SrcRev>,
    #[serde(default)]
    pub units: Vec<UnitKeyRef>,
    pub count: u32,
}

/// 評価の要約 (`eval`、04 §5.10 の「評価の要約」、13 §6.2)。値と本文は持たない。検定の種類と段ごとの細目の項目は
/// M6.8 で足す (足すだけ)。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EvalSummary {
    /// 使った事例の件数。
    pub cases: u32,
    /// 差 (改善の量)。
    pub delta: Option<f64>,
    /// 検定の p 値。
    pub p: Option<f64>,
    /// 誤った採用の率。
    pub false_rate: Option<f64>,
    /// 通ったか。
    pub passed: Option<bool>,
    /// 基にした値 (段 1 は較正の値。名前の順)。
    #[serde(default)]
    pub base: Vec<NamedNumber>,
    /// 基にした値の版 (名前 → 版)。
    #[serde(default)]
    pub base_versions: std::collections::BTreeMap<String, u32>,
    /// 材料の範囲 (ターンの ID)。
    pub material: Option<TurnRange>,
    /// 使った保留の切片の範囲 (ターンの ID)。
    pub holdout: Option<TurnRange>,
    /// その切片を使った回数 (この評価を含む)。
    #[serde(default)]
    pub holdout_uses: u32,
}

/// `learned` の本体 (v1、04 §5.10 の「学習の結果と候補」)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LearnedBody {
    pub stage: String,
    /// 効く範囲 (`rerank:<model_key>:<対象の種類>`・`chat:<model_key>`・`memory:<model_key>`・`root`)。
    pub scope: String,
    pub payload: LearnedPayload,
    pub support: LearnedSupport,
    pub eval: Option<EvalSummary>,
    /// [`LEARNED_CANDIDATE`]・[`LEARNED_REJECTED`]。
    pub state: String,
    pub rules: u32,
}

/// 学習の候補の鍵 (04 §5.10 の `learned` の ID)。段ごとに型を分け、バイト列の作り方を 1 つの関数 ([`learned_id`]) に
/// 固める。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CandidateKey<'a> {
    /// scope ごとに 1 件の段 (段 1 の数値・段 2 の変種)。鍵は空。
    One,
    /// 辞書の写し: 自由記述の属性の鍵 (16 進)。
    Aspect(&'a str),
    /// entity の別名: 2 つの呼び名の鍵 (どちらの順でも同じ鍵。辞書順に並べて 0x00 で区切る)。
    Names(&'a str, &'a str),
    /// 問いの分析の語: 語の鍵。
    Term(&'a str),
}

impl CandidateKey<'_> {
    /// ID に入れるバイト列。
    fn bytes(&self) -> Vec<u8> {
        match self {
            Self::One => Vec::new(),
            Self::Aspect(k) | Self::Term(k) => k.as_bytes().to_vec(),
            Self::Names(a, b) => {
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                let mut out = lo.as_bytes().to_vec();
                out.push(0);
                out.extend_from_slice(hi.as_bytes());
                out
            }
        }
    }
}

/// 候補の ID: SHA-256 (`"evorag.learned.1"` ‖ 0x00 ‖ `stage` ‖ 0x00 ‖ `scope` ‖ 0x00 ‖ 候補の鍵) の頭の 16 バイト
/// (04 §5.10。候補の鍵は [`CandidateKey`])。
#[must_use]
pub fn learned_id(stage: &str, scope: &str, key: &CandidateKey<'_>) -> Id {
    let mut h = Sha256::new();
    h.update(LEARNED_ID_TAG);
    h.update([0u8]);
    h.update(stage.as_bytes());
    h.update([0u8]);
    h.update(scope.as_bytes());
    h.update([0u8]);
    h.update(key.bytes());
    head16(h)
}

/// 自動の巻き戻しの理由 (`reason`)。値は持たない。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdoptionReason {
    /// 理由の符号。
    pub code: String,
    /// 悪くなった率。
    pub rate: Option<f64>,
}

/// `adoption` の本体 (v1、04 §5.10 の「採用の記録」)。追記だけ。使わない項目は null か空の並び。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdoptionBody {
    pub stage: String,
    pub scope: String,
    /// `evaluate`・`adopt`・`reject`・`rollback`・`recheck`・`merge`・`unmerge` (足すだけ)。
    pub action: String,
    /// `evaluate`・`merge` の中身。
    pub payload: Option<LearnedPayload>,
    /// 指す相手の採用の記録 (`adopt`・`reject` は評価、`rollback` は戻した採用)。
    pub target: Option<Id>,
    /// `rollback` で一緒に戻した下流の採用。
    #[serde(default)]
    pub also: Vec<Id>,
    /// `user`・`auto`。無い・知らない値は `user`。
    pub origin: Option<String>,
    pub reason: Option<AdoptionReason>,
    pub eval: Option<EvalSummary>,
    /// 評価・採用のときの想起・変種・辞書の版 (名前 → 版)。
    #[serde(default)]
    pub versions: std::collections::BTreeMap<String, u32>,
}

impl AdoptionBody {
    /// 出来事 `action` の、どの項目も空の記録 (利用者の操作)。
    #[must_use]
    pub fn new(stage: &str, scope: &str, action: &str) -> Self {
        Self {
            stage: stage.to_owned(),
            scope: scope.to_owned(),
            action: action.to_owned(),
            payload: None,
            target: None,
            also: Vec::new(),
            origin: Some(ORIGIN_LEARNING_USER.to_owned()),
            reason: None,
            eval: None,
            versions: std::collections::BTreeMap::new(),
        }
    }

    /// 足した者が自動の巻き戻しか (無い・知らない値は利用者)。
    #[must_use]
    pub fn is_auto(&self) -> bool {
        self.origin.as_deref() == Some(ORIGIN_LEARNING_AUTO)
    }
}

#[derive(Deserialize)]
struct StageField {
    stage: String,
}

#[derive(Deserialize)]
struct ScopeField {
    scope: String,
}

#[derive(Deserialize)]
struct SrcField {
    #[serde(default)]
    src: Vec<TurnOnly>,
}

#[derive(Deserialize)]
struct TurnOnly {
    turn: Id,
}

#[derive(Deserialize)]
struct SupportField {
    support: SrcField,
}

#[derive(Deserialize)]
struct TargetsField {
    #[serde(default)]
    target: Option<Id>,
    #[serde(default)]
    also: Vec<Id>,
}

fn stage_lookup(kind: &str, e: &Envelope, ops: &mut Vec<WriteOp>) {
    if let Ok(b) = e.body_as::<StageField>() {
        ops.push(lookup(
            kind,
            LOOKUP_LEARNING_STAGE,
            OwnedPart::Str(b.stage),
            e.id,
        ));
    }
}

fn scope_lookup(kind: &str, e: &Envelope, ops: &mut Vec<WriteOp>) {
    if let Ok(b) = e.body_as::<ScopeField>() {
        ops.push(lookup(
            kind,
            LOOKUP_LEARNING_SCOPE,
            OwnedPart::Str(b.scope),
            e.id,
        ));
    }
}

fn src_lookups(kind: &str, e: &Envelope, turns: Vec<TurnOnly>, ops: &mut Vec<WriteOp>) {
    let turns: BTreeSet<Id> = turns.into_iter().map(|t| t.turn).collect();
    ops.extend(
        turns
            .into_iter()
            .map(|t| lookup(kind, LOOKUP_LEARNING_SRC, OwnedPart::Id(t), e.id)),
    );
}

/// `case` の副索引 (`src`・`stage`、03 §3.3)。
pub(crate) fn derive_case(e: &Envelope) -> Vec<WriteOp> {
    let mut ops = Vec::new();
    if let Ok(b) = e.body_as::<SrcField>() {
        src_lookups(KIND_CASE, e, b.src, &mut ops);
    }
    stage_lookup(KIND_CASE, e, &mut ops);
    ops
}

/// `learned` の副索引 (`stage`・`scope`・根拠のターンごとの `src`、03 §3.3)。
pub(crate) fn derive_learned(e: &Envelope) -> Vec<WriteOp> {
    let mut ops = Vec::new();
    stage_lookup(KIND_LEARNED, e, &mut ops);
    scope_lookup(KIND_LEARNED, e, &mut ops);
    if let Ok(b) = e.body_as::<SupportField>() {
        src_lookups(KIND_LEARNED, e, b.support.src, &mut ops);
    }
    ops
}

/// `adoption` の関係と副索引 (巻き戻す・指す相手へ `cancels`、`stage`・`scope`、03 §3.3)。
pub(crate) fn derive_adoption(e: &Envelope) -> Vec<WriteOp> {
    let mut ops = Vec::new();
    stage_lookup(KIND_ADOPTION, e, &mut ops);
    scope_lookup(KIND_ADOPTION, e, &mut ops);
    if let Ok(b) = e.body_as::<TargetsField>() {
        let targets: BTreeSet<Id> = b.target.into_iter().chain(b.also).collect();
        ops.extend(
            targets
                .into_iter()
                .filter(|t| *t != e.id)
                .map(|t| link(e.id, REL_ADOPTION_CANCELS, t)),
        );
    }
    ops
}

/// 事例を書く操作 (封筒と副索引)。`id` は [`case_id`]。
///
/// # Errors
/// `previous` が同じ事例の記録でないとき、本体を CBOR にできないとき。
pub fn case_ops(
    id: Id,
    now: Timestamp,
    body: &CaseBody,
    previous: Option<&Envelope>,
) -> Result<Vec<WriteOp>, RecordError> {
    Record {
        kind: KIND_CASE,
        v: CASE_V,
        id,
        now,
        body,
        derive: derive_case,
    }
    .ops(previous)
}

/// 事例を消す操作。
#[must_use]
pub fn case_delete_ops(env: &Envelope) -> Vec<WriteOp> {
    delete_ops(env, derive_case)
}

/// 候補を書く操作 (封筒と副索引)。`id` は [`learned_id`]。
///
/// # Errors
/// `previous` が同じ候補の記録でないとき、本体を CBOR にできないとき。
pub fn learned_ops(
    id: Id,
    now: Timestamp,
    body: &LearnedBody,
    previous: Option<&Envelope>,
) -> Result<Vec<WriteOp>, RecordError> {
    Record {
        kind: KIND_LEARNED,
        v: LEARNED_V,
        id,
        now,
        body,
        derive: derive_learned,
    }
    .ops(previous)
}

/// 候補を消す操作。
#[must_use]
pub fn learned_delete_ops(env: &Envelope) -> Vec<WriteOp> {
    delete_ops(env, derive_learned)
}

impl Writes<'_> {
    /// 採用の記録を足す依頼 (正本。`Immediate` で書き、ジャーナルにも書く、03 §3.3)。追記だけなので、いつも新しい ID で
    /// 作る。
    ///
    /// # Errors
    /// 本体を CBOR にできないとき。
    pub fn adoption(&self, body: &AdoptionBody) -> Result<(Id, WriteRequest), BodyError> {
        let id = self.ids.next_id();
        let ops = Record {
            kind: KIND_ADOPTION,
            v: ADOPTION_V,
            id,
            now: self.clock.now(),
            body,
            derive: derive_adoption,
        }
        .new_ops()?;
        Ok((id, WriteRequest::conversation(ops)))
    }
}

/// 忘れる・セッションの削除で消す学習の記録 (04 §7.9 の「学習の事例・学習の結果と候補」と「entity の別名の候補」の
/// 行、§5.10。v0.6、M6.7): 対象のターン `turns` (伏せ字・`[非表示]`・忘れた単位の根拠のターン、または消すセッションの
/// ターン) か忘れる値の鍵 `vks` に当たるものを消す操作。
///
/// - 事例 (`case`): 出典のターン (`src`)・問い・入力の候補の往復・目当ての往復のどれかが `turns` にあるか、目当ての
///   単位の鍵 (`target.units` の `vk`) がどれかの `vks` に当たるもの。
/// - 候補 (`learned`): 支え (`support`) がすべて消えるもの (支えの根拠のターンがすべて `turns` にあり、支えの単位の鍵が
///   すべて `vks` に当たる。支えが空の候補は消さない)。entity の別名の候補も、支えの発話が対象なら消える。
/// - 採用の記録 (`adoption`) は値と言葉を持たないので消さない (§7.9)。
///
/// 読めない記録 (新しい版・壊れた記録) は、中を確かめられないので消さない (派生で、値の文字列を持たない、§5.10)。
///
/// # Errors
/// 読み取りに失敗したとき。
pub fn learning_forget_deletes(
    tx: &evorag_store::ReadTxn<'_>,
    turns: &BTreeSet<Id>,
    vks: &[&BTreeSet<crate::value_key::ValueKey>],
) -> Result<Vec<WriteOp>, crate::MemoryError> {
    let hit_vk = |vk: &str| {
        crate::value_key::ValueKey::from_hex(vk).is_some_and(|v| vks.iter().any(|s| s.contains(&v)))
    };
    let mut ops = Vec::new();
    tx.for_each(KIND_CASE, |x| {
        if let evorag_store::Read::Ok(e) = x
            && let Ok(b) = e.body_as::<CaseBody>()
        {
            let by_turn = b.src.iter().any(|s| turns.contains(&s.turn))
                || b.input.query.is_some_and(|q| turns.contains(&q))
                || b.input.candidates.iter().any(|c| turns.contains(&c.pair))
                || b.target.pair.is_some_and(|p| turns.contains(&p));
            if by_turn || b.target.units.iter().any(|u| hit_vk(&u.vk)) {
                ops.extend(case_delete_ops(&e));
            }
        }
        true
    })?;
    tx.for_each(KIND_LEARNED, |x| {
        if let evorag_store::Read::Ok(e) = x
            && let Ok(b) = e.body_as::<LearnedBody>()
        {
            let s = &b.support;
            let some = !s.src.is_empty() || !s.units.is_empty();
            let gone = s.src.iter().all(|t| turns.contains(&t.turn))
                && s.units.iter().all(|u| hit_vk(&u.vk));
            if some && gone {
                ops.extend(learned_delete_ops(&e));
            }
        }
        true
    })?;
    Ok(ops)
}
