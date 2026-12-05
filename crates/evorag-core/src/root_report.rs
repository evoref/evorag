//! `evorag doctor` (読むだけの点検) が v0.5 の根について示す数 (03 §10 の `doctor` の行の「v0.5 から」の項目)。
//!
//! データ根を読むだけで開いた読み取り ([`evorag_store::inspect::with_read`]) で求める。llama-server に繋がず、LLM を
//! 使わず、何も書かない。結果は件数と状態だけで、値と本文を持たない (NFR-502)。
//!
//! - 取り込みの記録 (`meta` の `import.report`) の要約 ([`import_summary`]) と古い根の処分の状態 ([`old_root_state`])。
//! - 台帳の数・使う台帳の選び方の段ごとの区切りの数・残っている区切りの数 ([`LedgerCensus`]。04 §5.2.1)。
//! - どの単位にも当たらなかった取り込みの private の数 ([`ImportedPrivates`]。04 §7.5)。
//! - 欠けた組のジャーナルの行の数 (`meta` の `journal.partial_groups`、[`partial_group_records`]。03 §6)。
//! - 当てずに数えた指示の数 ([`directive_counts`]。v0.6、04 §7.5)。
//! - `index.changed` と単位の索引の状態 ([`index_report`]。v0.6、05 §2.5・04 §5.5)。
//! - 導出の指紋が合うか ([`DeriveRecord`])。導き直さずに、今の台帳と指示の成分から指紋を求めて記録と比べる
//!   (`doctor --deep` と同じ比べ方と選択)。最後の導出で数えた理由の件数 ([`DeriveCounts`]。04 §5.3) も、記録から読む。
//!
//! 段と残りの区切りは、導出の記録にある選択 (無ければ区切りの呼び出しの役割の記録のモデル) で数える (llama-server に
//! 繋がないため。次の起動で呼ぶ先が変われば、数も変わりうる)。

use std::collections::BTreeMap;

use evorag_store::ReadTxn;
use evorag_types::PromptLanguage;

pub use crate::deep::{FingerprintState, SelectionBasis};
pub use crate::ledgers::derive::ImportedPrivates;

/// v0.5 の根の報告 ([`report`])。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootReport {
    /// 導出の指紋の照合 (台帳か指示の件数を読めなければ `None`)。
    pub derive: Option<DeriveRecord>,
    /// 台帳と区切りの数 (記録を読めなければ `None`)。
    pub ledgers: Option<LedgerCensus>,
    /// どの単位にも当たらなかった取り込みの private (記録を読めなければ `None`)。
    pub imported_privates: Option<ImportedPrivates>,
}

/// 導出の指紋の照合 (03 §3.1.1 の `memory.derive_fingerprint`)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeriveRecord {
    pub fingerprint: FingerprintState,
    /// 比べた選択の出どころ。
    pub basis: SelectionBasis,
    /// 記録した選択のモデルが、区切りの呼び出しの役割の記録の今のモデルと違う (次の起動で導き直す)。
    pub selection_changed: bool,
    /// 最後の導出で数えた理由の件数 (記録が無い・読めなければ `None`)。
    pub counts: Option<DeriveCounts>,
}

/// 最後の導出で数えた理由の件数 (04 §5.3 の「数えた理由」。導出の記録に指紋と一緒に書いたものを読むだけで、導き
/// 直さない)。理由の名前 (04 §5.3 の「数えた理由の名前」) と数だけで、値と本文を持たない。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeriveCounts {
    /// 書いた単位の数。
    pub units: usize,
    /// 関門で捨てた候補 (理由 → 数。04 §5.2)。
    pub gates: BTreeMap<String, usize>,
    /// 関門を通ったが別に数えた候補。
    pub notes: BTreeMap<String, usize>,
    /// 訂正の関門と効き方 (04 §6)。
    pub corrections: BTreeMap<String, usize>,
    /// 畳み (04 §5.3)。
    pub fold: BTreeMap<String, usize>,
    /// 読むときの型が合わずに捨てた台帳の要素の数。
    pub mismatched: usize,
}

/// 台帳の数と区切りの数 (04 §5.2.1)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerCensus {
    /// 選択 (変種と呼んだモデル) ごとの台帳の数 (変種・model_key・縮退で作ったかの順)。
    pub by_selection: Vec<SelectionCount>,
    /// 区切りの呼び出しの台帳の数 (選択ごとの数の合計)。
    pub total: usize,
    /// 有効でない台帳の数 (出典の `{turn, rev}` か規則の版が今と合わない・本体を型として読めない)。
    pub invalid: usize,
    pub partial: usize,
    pub failed: usize,
    /// `failed` の台帳の、理由の種類 (`unsendable`・`request_rejected`・`thinking_exhausted`・`server_error`・
    /// `invalid`) ごとの数 (理由の順。v0.6、07 §5 の「呼ぶのをやめた区切り」)。
    pub failed_by_reason: Vec<(String, usize)>,
    /// 今ある区切りの数。
    pub segments: usize,
    /// 使う台帳の選び方の段ごとの区切りの数。
    pub stages: StageCounts,
    /// 台帳の 1 つも無い閉じた区切りの数 (まだ呼んでいない区切りと、1 文も送れなかった区切りを含む)。
    pub closed_without_ledger: usize,
    /// 残っている区切りの数 (呼び直すかの判定 `needs_call` が真の区切りと、`evorag rebuild --ledgers` の呼び直しの
    /// job の区切り。裏の処理と `evorag sleep` と同じ数え方)。
    pub remaining: usize,
    /// そのうち `needs_call` が真の区切りの数 (残りは呼び直しの job の区切り)。
    pub needs_call: usize,
    /// 新しい版の台帳の数 (`v` がこの版より新しいものと、封筒を読めない新しい形のもの)。1 以上なら、この版は台帳を
    /// 書けないので区切りの呼び出しを止めている (04 §5.2.1 の「新しい版の台帳があるとき」)。
    pub newer: usize,
}

/// 選択 1 つの台帳の数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionCount {
    pub variant: String,
    /// モデルの記録 (`model_binding` の今と前のモデル) にあるファイルの名前 (無ければ `None`)。
    pub file_name: Option<String>,
    pub model_key: String,
    /// 縮退で chat のモデルで作った台帳 (06 §2.1)。
    pub fallback: bool,
    pub count: usize,
}

/// 使う台帳の選び方の段 (04 §5.2.1) ごとの区切りの数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StageCounts {
    pub current: usize,
    pub previous: usize,
    pub latest: usize,
    pub version_mismatch: usize,
    /// 使える台帳がどの段にも無い区切り。
    pub none: usize,
}

/// v0.5 の根の報告を求める。`lang` はデータ根のプロンプトの言語 (07 §6.1)、`memory_configured` は設定 `llm.memory`
/// を置いたか (区切りの呼び出しの役割を決める、06 §2.1)、`now_ms` は今の時刻 (末尾の区切りが閉じたかを決める)。
#[must_use]
pub fn report(
    r: &ReadTxn<'_>,
    lang: PromptLanguage,
    memory_configured: bool,
    now_ms: i64,
) -> RootReport {
    crate::ledgers::report::report(r, lang, memory_configured, now_ms)
}

/// 当てずに数えた指示の数 (v0.6、03 §10 の `doctor` の行、04 §7.5)。記録した指示から、効いている指示の集合を作る
/// ときに数えたもの ([`evorag_memory::DirectiveSet::counts`]) を読むだけで、何も書かない。読めない指示があれば
/// `None` (忘れるの範囲を確かめられないので、数を示さない)。
#[must_use]
pub fn directive_counts(
    r: &ReadTxn<'_>,
    lang: PromptLanguage,
) -> Option<evorag_memory::apply::DirectiveCounts> {
    crate::ledgers::directive_set(r, lang).map(|s| s.counts())
}

/// 次の突き合わせの読み方の見込み (04 §5.5 の (a)〜(c))。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextRead {
    /// (a) 何も読まない (合っている)。
    Nothing,
    /// (b) 並びの ID (この数) だけを読む。
    Changed(usize),
    /// (c) 全件を読む。
    All,
}

/// 単位の索引の状態 (05 §2.5)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnitIndexState {
    /// 世代が無い (導き終えた後に作る)。
    Missing,
    /// 読めない・合わない世代がある (次の起動で作り直す)。
    Unreadable,
    Ready {
        /// 世代のフォルダの名前。
        name: String,
        units: u64,
        /// ベクトルの行の数と、埋め込みの model_key (行が無ければ `None`)。
        vectors: u64,
        embed_key: Option<String>,
        /// 世代の導出の指紋が、記録した導出の指紋と同じ。
        derive_matches: bool,
    },
}

/// `index.changed` と単位の索引の行 (v0.6、03 §10 の `doctor` の行)。ID と件数だけで、値を持たない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexReport {
    /// 並びの区切りと単位の数。
    pub segments: usize,
    pub units: usize,
    pub all_segments: bool,
    pub all_units: bool,
    /// 区切りの鍵と単位の鍵のそれぞれの、次の突き合わせの読み方の見込み。
    pub segment_keys: NextRead,
    pub unit_keys: NextRead,
    pub unit_index: UnitIndexState,
}

/// `index.changed` と単位の索引の行を求める (v0.6 の形式の根だけ。ほかは `None`)。`data_root` の索引のファイルは
/// 読むだけ。
#[must_use]
pub fn index_report(data_root: &std::path::Path, r: &ReadTxn<'_>) -> Option<IndexReport> {
    use crate::ledgers::changed::{Mark, Scope, Side, scope};
    use evorag_store::meta;
    use evorag_store::meta_values::IndexChanged;
    if r.meta(meta::FORMAT_VERSION).ok().flatten().as_deref() != Some(evorag_store::FORMAT_V06) {
        return None;
    }
    let changed = IndexChanged::read(r.meta(meta::INDEX_CHANGED).ok().flatten().as_deref());
    let files = crate::ledgers::changed::fingerprints(data_root);
    let next = |side: Side, at: Option<(u64, u64)>| {
        let mark = at.map(|(generation, epoch)| Mark { generation, epoch });
        match scope(side, &changed, mark) {
            Scope::Nothing => NextRead::Nothing,
            Scope::Only(ids) => NextRead::Changed(ids.len()),
            Scope::All => NextRead::All,
        }
    };
    let recorded = crate::ledgers::derive::recorded_fingerprint(r);
    let unit_index = match evorag_index::unit::UnitIndex::inspect(
        &crate::ledgers::unit_index::dir(data_root),
        crate::ledgers::unit_index::versions(),
    ) {
        Ok(None) => UnitIndexState::Missing,
        Ok(Some(g)) => UnitIndexState::Ready {
            derive_matches: recorded.as_deref() == Some(g.derive.as_str()),
            name: g.name,
            units: g.units,
            vectors: g.vectors,
            embed_key: g.embed_key,
        },
        Err(_) => UnitIndexState::Unreadable,
    };
    Some(IndexReport {
        segments: changed.segments.len(),
        units: changed.units.len(),
        all_segments: changed.all_segments,
        all_units: changed.all_units,
        segment_keys: next(Side::Segments, files.segments_at),
        unit_keys: next(Side::Units, files.units_at),
        unit_index,
    })
}

/// 取り込みの記録 (`meta` の `import.report`、03 §3.1.1) の要約。ID と値を持たない。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportSummary {
    /// 写した記録の種類ごとの数 (`directive` を除く)。
    pub kinds: BTreeMap<String, u64>,
    /// 写した指示の数。
    pub directives: u64,
    /// 根拠の位置 (`at`) を持たずに写した指示の数 (値の鍵だけで当たる)。
    pub without_at: u64,
    /// `import.v04_ended` の表の値の数。
    pub v04_ended: u64,
    /// 除いた記録の理由ごとの数。
    pub excluded: BTreeMap<String, u64>,
}

/// `import.report` の値を読む。読めない・知らない版 (`v` が 1 でない) なら `None`。
#[must_use]
pub fn import_summary(raw: &str) -> Option<ImportSummary> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    if v.get("v")?.as_u64()? != 1 {
        return None;
    }
    let counts = |m: Option<&serde_json::Value>, field: Option<&str>| -> BTreeMap<String, u64> {
        m.and_then(serde_json::Value::as_object)
            .map(|o| {
                o.iter()
                    .filter_map(|(k, x)| {
                        let n = match field {
                            Some(f) => x.get(f)?.as_u64()?,
                            None => x.as_u64()?,
                        };
                        Some((k.clone(), n))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let directive = v.get("directive");
    let num = |x: Option<&serde_json::Value>| x.and_then(serde_json::Value::as_u64).unwrap_or(0);
    Some(ImportSummary {
        kinds: counts(v.get("kinds"), Some("count")),
        directives: num(directive.and_then(|d| d.get("count"))),
        without_at: num(directive.and_then(|d| d.get("without_at"))),
        v04_ended: num(v.get("v04_ended")),
        excluded: counts(v.get("excluded_counts"), None),
    })
}

/// 古い根の処分の状態 (`meta` の `import.old_root`、03 §3.1.1)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OldRoot {
    /// 取り込みの後、まだ残っている。
    Kept,
    /// 消し終えた (UTC の時刻の文字列)。
    Disposed(String),
    /// 知らない値。
    Unknown,
}

/// `import.old_root` の値を読む。
#[must_use]
pub fn old_root_state(raw: &str) -> OldRoot {
    if raw == evorag_store::meta::IMPORT_OLD_ROOT_KEPT {
        OldRoot::Kept
    } else if let Some(at) = raw.strip_prefix(evorag_store::meta::IMPORT_OLD_ROOT_DISPOSED) {
        OldRoot::Disposed(at.to_owned())
    } else {
        OldRoot::Unknown
    }
}

/// 行の欠けた組の読める行を当てたときの、その組の `put` の行の記録の数 (`meta` の `journal.partial_groups` の
/// 空白区切りの ID の数、03 §6 の「そろわない組」)。
#[must_use]
pub fn partial_group_records(raw: &str) -> usize {
    raw.split_whitespace().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `import.report` の要約は種類ごとの数・指示の数・除いた理由ごとの数だけを持ち、ID を持たない。知らない版は
    /// 読まない。
    ///
    /// verifies: 03 §3.1.1 (`import.report`), 03 §10 (`doctor` の取り込みの記録)
    #[test]
    fn the_import_report_summary_has_counts_only() {
        let raw = r#"{"v":1,"kinds":{"turn":{"count":24,"sha256":"aa"},"session":{"count":5,"sha256":"bb"}},
            "directive":{"count":10,"sha256":"cc","without_at":2},"v04_ended":3,
            "excluded":[{"kind":"turn","id":"01a1dd27-9040-7000-bdd7-32262feb6e95","reason":"turn_without_session"}],
            "excluded_counts":{"turn_without_session":1,"redaction_mismatch":1},"rebuild":"match",
            "old_root":"unchanged","journal_last_seq":7}"#;
        let s = import_summary(raw).expect("a summary");
        assert_eq!(s.kinds.get("turn"), Some(&24));
        assert_eq!(s.kinds.get("session"), Some(&5));
        assert_eq!((s.directives, s.without_at, s.v04_ended), (10, 2, 3));
        assert_eq!(s.excluded.get("turn_without_session"), Some(&1));
        assert_eq!(s.excluded.get("redaction_mismatch"), Some(&1));
        assert!(!format!("{s:?}").contains("01a1dd27"), "{s:?}");
        assert_eq!(import_summary(r#"{"v":2}"#), None);
        assert_eq!(import_summary("not json"), None);
    }

    /// verifies: 03 §3.1.1 (`import.old_root`、`journal.partial_groups`)
    #[test]
    fn the_old_root_state_and_partial_groups_are_read() {
        assert_eq!(old_root_state("kept"), OldRoot::Kept);
        assert_eq!(
            old_root_state("disposed:2026-11-30T00:00:00.000Z"),
            OldRoot::Disposed("2026-11-30T00:00:00.000Z".into())
        );
        assert_eq!(old_root_state("x"), OldRoot::Unknown);
        assert_eq!(partial_group_records(""), 0);
        assert_eq!(
            partial_group_records(
                "01a1dd27-9040-7000-bdd7-32262feb6e95 01a1dd27-9040-7000-bdd7-32262feb6e96"
            ),
            2
        );
    }
}
