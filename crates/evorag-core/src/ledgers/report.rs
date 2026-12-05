//! `evorag doctor` (読むだけの点検) が v0.5 の根について示す数を、記録から求める (03 §10)。llama-server に繋がず、
//! 何も書かない。判定は裏の処理と `doctor --deep` と同じ関数を使う: 導出の指紋の比べ ([`super::derive`])、使う台帳の
//! 選び方と呼び直すかの判定と呼び直しの job ([`super::snapshot::census`])、どの単位にも当たらなかった取り込みの
//! private ([`super::derive::imported_privates`])。

use std::collections::HashMap;

use evorag_memory::{ForgetKey, Stage};
use evorag_store::{ReadTxn, meta};
use evorag_types::PromptLanguage;

use super::derive;
use super::{save, snapshot};
use crate::deep::SelectionBasis;
use crate::root_report::{DeriveRecord, LedgerCensus, RootReport, SelectionCount, StageCounts};

/// [`crate::root_report::report`] の中身。
pub(crate) fn report(
    r: &ReadTxn<'_>,
    lang: PromptLanguage,
    memory_configured: bool,
    now_ms: i64,
) -> RootReport {
    let check = derive::offline_check(r, memory_configured);
    let ledgers = check.as_ref().and_then(|c| {
        // 段と残りの区切りは、指紋を比べたのと同じ選択で数える。導出の記録に選択が無ければ、呼ぶ先の `build_info`
        // の代わりに、役割の記録の `build_info` を使う (llama-server に繋がないため)。
        let build_info = if c.basis == SelectionBasis::Recorded {
            c.choice.build_info.clone()
        } else {
            save::role_build_info_of(r, memory_configured)
        };
        let unsent = HashMap::new();
        let judge = snapshot::Judge {
            current: c.choice.current(),
            build_info: &build_info,
            // 呼ぶ先に繋がないので、要求の付け足しと思考の予算は比べない。
            extra_hash: None,
            reasoning_budget: None,
            n_ctx: None,
            previous: c.choice.previous.clone(),
            unsent: &unsent,
        };
        snapshot::census(r, now_ms, &judge).map(|n| census(r, n))
    });
    let key = r
        .meta(meta::FORGET_KEY)
        .ok()
        .flatten()
        .and_then(|h| ForgetKey::from_hex(&h));
    let imported_privates = derive::imported_privates(r, lang, key.as_ref()).ok();
    RootReport {
        derive: check.map(|c| DeriveRecord {
            fingerprint: c.fingerprint,
            basis: c.basis,
            selection_changed: c.selection_changed,
            counts: c.counts,
        }),
        ledgers,
        imported_privates,
    }
}

/// 数えた結果を、示す形にする (選択の model_key は、モデルの記録にあるファイルの名前で示す)。
fn census(r: &ReadTxn<'_>, n: snapshot::Census) -> LedgerCensus {
    let mut names: HashMap<String, String> = HashMap::new();
    if let Ok(b) = evorag_memory::load_bindings(r) {
        for binding in b.by_role.values() {
            for o in binding
                .body
                .history
                .iter()
                .chain(std::iter::once(&binding.body.current))
            {
                names.insert(o.model_key.clone(), o.file_name.clone());
            }
        }
    }
    let stage = |s: Stage| n.stages.get(&s).copied().unwrap_or(0);
    LedgerCensus {
        by_selection: n
            .by_selection
            .iter()
            .map(|((variant, model_key, fallback), count)| SelectionCount {
                variant: variant.clone(),
                file_name: names.get(model_key).cloned(),
                model_key: model_key.clone(),
                fallback: *fallback,
                count: *count,
            })
            .collect(),
        total: n.by_selection.values().sum(),
        invalid: n.invalid,
        partial: n.partial,
        failed: n.failed,
        failed_by_reason: n
            .failed_by_reason
            .iter()
            .map(|(r, c)| ((*r).to_owned(), *c))
            .collect(),
        segments: n.segments,
        stages: StageCounts {
            current: stage(Stage::Current),
            previous: stage(Stage::Previous),
            latest: stage(Stage::Latest),
            version_mismatch: stage(Stage::VersionMismatch),
            none: n.no_ledger,
        },
        closed_without_ledger: n.closed_without_ledger,
        remaining: n.to_call,
        needs_call: n.needs_call,
        newer: n.newer,
    }
}
