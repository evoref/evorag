//! `evorag doctor` (読むだけの点検) が示す、機能ごとのスイッチで残っている記録と学習の状態 (07 §5 の「`evorag doctor`
//! の v0.6 で足す行」の「機能のスイッチ」「学習」、13 §9・§6.3)、開発側の表の `meta` の一致 (13 §10.3、AC-FR-611-1)。
//!
//! データ根を読むだけで開いた読み取り ([`evorag_store::inspect::with_read`]) で求める。llama-server に繋がず、何も
//! 書かない。結果は記録の種類の名前と件数・段の名前・時刻だけで、値と本文を持たない (NFR-502)。
//!
//! - [`feature_records`] は、機能ごとの記録の数 (段ごとの `case`・`learned`・`adoption`、`alias`、`topic`、見出しの台帳、
//!   `pin` の指示)。読めない記録は数えない。
//! - [`learning_report`] は、確認待ちの候補の数、見張りの間の採用、最後の自動の巻き戻し。
//! - [`table_meta_matches`] は、開発側の表で、モデルが model_key ではなく `meta` の 3 値で行に当たった表。
//!
//! 作りの細目 (M6.8): `doctor` はリランカーの較正の値を読まないので、見張りの間は「巻き戻していない採用で、採用の
//! (確かめ直しに通ったときはその) 時刻から期間を終えていないもの」とする。期間に数える Fire した応答は、範囲の
//! リランカー (`rerank:<model_key>:<対象>`) で判定した応答 (段 1)。応答の経路で使っているか (較正の版が合うか) は
//! 見ない (`/learned` が示す)。

use std::collections::BTreeMap;

use evorag_learn::ledger::Ledger;
use evorag_learn::table::{MatchKind, Meta, Table};
use evorag_learn::watch;
use evorag_memory::{
    AdoptionBody, DirectiveBody, KIND_ADOPTION, KIND_ALIAS, KIND_CASE, KIND_DIRECTIVE,
    KIND_LEARNED, KIND_PROPOSAL, KIND_TOPIC, KIND_TURN, RecallDecision, TurnBody, TurnRole,
};
use evorag_store::{Read, ReadTxn};
use evorag_types::Timestamp;

pub use evorag_learn::table::{TableKind, Tables};
pub use evorag_learn::{
    STAGE_DICTIONARY, STAGE_ENTITY_ALIAS, STAGE_QUERY_WORDS, STAGE_RECALL, STAGE_VARIANT,
};

/// 機能ごとの記録の数 ([`feature_records`])。段ごとの数は、段の名前 (13 の名前) → 数。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FeatureRecords {
    /// 学習の事例 (`case`)。
    pub cases: BTreeMap<String, usize>,
    /// 学習の結果と候補 (`learned`)。
    pub learned: BTreeMap<String, usize>,
    /// 採用の記録 (`adoption`)。
    pub adoptions: BTreeMap<String, usize>,
    /// 別名の鍵 (`alias`)。
    pub aliases: usize,
    /// 話題の群 (`topic`)。
    pub topics: usize,
    /// 見出しの台帳 (`proposal` の `call` が `topic_title`)。
    pub titles: usize,
    /// 固定の指示 (`directive` の `op` が `pin`)。
    pub pins: usize,
}

impl FeatureRecords {
    /// 段 `stages` の (事例, 候補, 採用の記録) の数。`stages` が空ならすべての段。
    #[must_use]
    pub fn learning(&self, stages: &[&str]) -> (usize, usize, usize) {
        let sum = |m: &BTreeMap<String, usize>| {
            m.iter()
                .filter(|(s, _)| stages.is_empty() || stages.contains(&s.as_str()))
                .map(|(_, n)| n)
                .sum()
        };
        (sum(&self.cases), sum(&self.learned), sum(&self.adoptions))
    }
}

/// 種類 `kind` の読める記録を、本体の JSON で数える (種類が無い・読めなければ数えない)。
fn each(r: &ReadTxn<'_>, kind: &str, mut f: impl FnMut(&serde_json::Value)) {
    let _ = r.for_each(kind, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<serde_json::Value>()
        {
            f(&b);
        }
        true
    });
}

fn field<'a>(b: &'a serde_json::Value, name: &str) -> &'a str {
    b.get(name).and_then(|v| v.as_str()).unwrap_or_default()
}

/// 機能ごとの記録の数 (07 §5 の「機能のスイッチ」の行)。
#[must_use]
pub fn feature_records(r: &ReadTxn<'_>) -> FeatureRecords {
    let mut out = FeatureRecords::default();
    for (kind, map) in [
        (KIND_CASE, &mut out.cases),
        (KIND_LEARNED, &mut out.learned),
        (KIND_ADOPTION, &mut out.adoptions),
    ] {
        each(r, kind, |b| {
            *map.entry(field(b, "stage").to_owned()).or_insert(0) += 1
        });
    }
    each(r, KIND_ALIAS, |_| out.aliases += 1);
    each(r, KIND_TOPIC, |_| out.topics += 1);
    each(r, KIND_PROPOSAL, |b| {
        if field(b, "call") == evorag_memory::CALL_TOPIC_TITLE {
            out.titles += 1;
        }
    });
    let _ = r.for_each(KIND_DIRECTIVE, |x| {
        if let Read::Ok(e) = x
            && e.body_as::<DirectiveBody>().is_ok_and(|d| d.op == "pin")
        {
            out.pins += 1;
        }
        true
    });
    out
}

/// 見張りの間の採用 ([`LearningReport::watching`])。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watching {
    /// 段の名前。
    pub stage: String,
    /// 期間に入った Fire した応答の数と、期間を終える数。
    pub fires: usize,
    pub need: usize,
    /// 期間の終わりの時刻 (日数の上限)。
    pub until: Timestamp,
}

/// 自動の巻き戻し ([`LearningReport::last_auto_rollback`])。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoRollback {
    pub stage: String,
    pub at: Timestamp,
    /// 理由の符号 (`irrelevant` など。無ければ `None`)。
    pub reason: Option<String>,
}

/// 学習の状態 (07 §5 の「学習」の行)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LearningReport {
    /// 確認待ちの候補の数。
    pub pending: usize,
    /// 見張りの間の採用。
    pub watching: Vec<Watching>,
    /// 最後の自動の巻き戻し。
    pub last_auto_rollback: Option<AutoRollback>,
}

/// 範囲 (`rerank:<model_key>:<対象>`) のリランカーの model_key。
fn scope_reranker(scope: &str) -> Option<&str> {
    scope
        .strip_prefix("rerank:")?
        .rsplit_once(':')
        .map(|(k, _)| k)
}

/// 学習の状態。採用の記録に読めないものがあれば `None` (当て方が分からない、13 §6.2)。
#[must_use]
pub fn learning_report(r: &ReadTxn<'_>, now: Timestamp) -> Option<LearningReport> {
    let mut records = Vec::new();
    let mut ok = true;
    r.for_each(KIND_ADOPTION, |x| {
        match x {
            Read::Ok(e) => match e.body_as::<AdoptionBody>() {
                Ok(b) => records.push((e.id, b)),
                Err(_) => ok = false,
            },
            _ => ok = false,
        }
        true
    })
    .ok()?;
    if !ok {
        return None;
    }
    let ledger = Ledger::new(records);
    let active = ledger.active();
    // Fire した応答 (リランカーの model_key と時刻)。使っている採用があるときだけ読む。
    let mut fires: Vec<(Option<String>, Timestamp)> = Vec::new();
    if !active.is_empty() {
        let _ = r.for_each(KIND_TURN, |x| {
            if let Read::Ok(e) = x
                && let Ok(t) = e.body_as::<TurnBody>()
                && t.role == TurnRole::Assistant
                && t.recall
                    .as_ref()
                    .is_some_and(|rc| rc.decision == RecallDecision::Fire)
            {
                fires.push((t.obs.and_then(|o| o.reranker), e.id.timestamp()));
            }
            true
        });
    }
    let watching = active
        .iter()
        .filter_map(|a| {
            let start = ledger.watch_from(a.id).timestamp();
            let key = scope_reranker(a.scope);
            let n = fires
                .iter()
                .filter(|(k, at)| *at >= start && (key.is_none() || k.as_deref() == key))
                .count();
            let p = watch::progress(start, now, n);
            (!p.done).then(|| Watching {
                stage: a.stage.name().to_owned(),
                fires: p.fires,
                need: evorag_learn::WATCH_FIRES,
                until: p.until,
            })
        })
        .collect();
    let last_auto_rollback = ledger
        .rollbacks()
        .into_iter()
        .filter(|b| b.auto)
        .max_by_key(|b| b.id)
        .map(|b| AutoRollback {
            stage: b.stage.name().to_owned(),
            at: b.id.timestamp(),
            reason: b.reason.map(|x| x.code.clone()),
        });
    Some(LearningReport {
        pending: ledger.pending().len(),
        watching,
        last_auto_rollback,
    })
}

/// 開発側の表で、モデルが `meta` の 3 値で行に当たった表 ([`table_meta_matches`])。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetaMatch {
    pub table: TableKind,
    /// 当たった行の model_key (表に書いた先頭)。
    pub row: String,
}

/// 役割 (`chat`・`memory`) のモデルで選ぶ表 (13 §10.1。リランカーの表は除く)。
#[must_use]
pub fn role_tables(role: &str) -> &'static [TableKind] {
    match role {
        evorag_memory::ROLE_MEMORY => &[TableKind::B2Variant, TableKind::KeysVariant],
        evorag_memory::ROLE_CHAT => &[TableKind::Budget, TableKind::Instruction],
        _ => &[],
    }
}

fn meta_row<V>(t: &Table<V>, model_key: &str, meta: &Meta) -> Option<String> {
    let s = t.select(model_key, meta);
    (s.matched == MatchKind::Meta)
        .then(|| s.row.model.as_ref().map(|m| m.model_key.clone()))
        .flatten()
}

/// 役割 `role` のモデル (`model_key` と `/v1/models` の meta) が、表 `tables` で model_key ではなく `meta` で行に
/// 当たった表 (13 §10.3 の (2)。ファイル名だけが違う同じモデル、AC-FR-611-1)。
#[must_use]
pub fn table_meta_matches(
    tables: &Tables,
    role: &str,
    model_key: &str,
    meta: &evorag_llm::ModelMeta,
) -> Vec<MetaMatch> {
    let meta = Meta {
        n_params: meta.n_params,
        size: meta.size,
        n_vocab: meta.n_vocab,
    };
    role_tables(role)
        .iter()
        .filter_map(|&table| {
            let row = match table {
                TableKind::B2Variant => meta_row(&tables.b2_variant, model_key, &meta),
                TableKind::KeysVariant => meta_row(&tables.keys_variant, model_key, &meta),
                TableKind::Recall => meta_row(&tables.recall, model_key, &meta),
                TableKind::Enumerate => meta_row(&tables.enumerate, model_key, &meta),
                TableKind::Budget => meta_row(&tables.budget, model_key, &meta),
                TableKind::Instruction => meta_row(&tables.instruction, model_key, &meta),
            }?;
            Some(MetaMatch { table, row })
        })
        .collect()
}

/// 同梱の表 (プロンプトの言語 `lang`)。
#[must_use]
pub fn bundled_tables(lang: &str) -> &'static Tables {
    evorag_learn::table::bundled(lang)
}
