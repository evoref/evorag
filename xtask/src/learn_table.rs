//! 開発側の表の道具 (`cargo xtask learn-table`、13 §10.2・§10.3)。
//!
//! - `check`: 同梱の表 (`crates/evorag-learn/tables/*.toml`) を `evorag-learn` と同じ読み手で読み、変種の名前
//!   (AC-FR-611-2)・既定の行・重複・値の範囲を検査する。実サーバは要らない (CI で流せる)。
//! - `measure`: 実際のリランカー (llama-server) で同梱の較正の事例を流し、表の行の候補を作る。事例は開発の組と保留の
//!   組に分け、開発の組で候補を絞り、保留の組の対の検定 (McNemar の正確検定) で今の既定を有意に上回るときだけ行を
//!   替える案を出す。結果は `--out` (既定は `docs/perf/<X.Y.Z>/`) に JSON で残す (本文は書かない)。
//!
//! 作りの細目 (M6.8、13 §10.2 に書いた): 今の版で `measure` が候補を作れるのは列挙のしきい値の行だけ。想起の数値の
//! 既定 (2 件目の下限の位置・リランクの往復の数・r) は、較正の事例が最上位の値しか返さないので測れず、較正の結果を
//! 記録して既定の行のままとする。B2・`keys`・応答の指示の変種は同梱の変種が 1 つなので既定の行のまま、予算は chat の
//! モデルの評価 (M6.10) で測る。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use evorag_learn::table::{self, MatchKind, Meta, TableKind, Tables};
use evorag_learn::{ALPHA, stats};
use evorag_llm::{Endpoint, HttpClient, LlmClient, RetryPolicy, ServerInfo};
use evorag_retrieval::calibrate::{self, Bundled, Calibration, CaseResult};
use evorag_retrieval::enum_calibrate::{self, EnumBundled, EnumCaseResult};
use serde::Serialize;
use sha2::{Digest, Sha256};

const USAGE: &str = "usage: cargo xtask learn-table check
       cargo xtask learn-table measure [--url URL] [--lang ja|en] [--out DIR]
         (URL defaults to EVORAG_LIVE_RERANK_URL, then EVORAG_LIVE_LLM_URL)";

/// `cargo xtask learn-table <check|measure> ...`。
pub fn run(root: &Path, args: &[String]) -> Result<(), String> {
    match args.split_first() {
        Some((cmd, [])) if cmd == "check" => check(),
        Some((cmd, rest)) if cmd == "measure" => measure(root, rest),
        _ => Err(USAGE.to_owned()),
    }
}

// ---- check ----

fn check() -> Result<(), String> {
    let mut errors = Vec::new();
    for lang in table::LANGS {
        match table::load_bundled(lang) {
            Ok(t) => {
                for line in summary(&t) {
                    println!("{line}");
                }
            }
            Err(e) => errors.push(e.to_string()),
        }
    }
    if errors.is_empty() {
        println!("learn-table check: ok");
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

/// 表ごとに 1 行: 言語・表・版・行の数・既定の値。
fn summary(t: &Tables) -> Vec<String> {
    let line = |kind: TableKind, version: u32, rows: usize, default: String| {
        format!(
            "{} {kind} v{version}: {rows} row(s), default {default}",
            t.lang()
        )
    };
    vec![
        line(
            TableKind::B2Variant,
            t.b2_variant.version(),
            t.b2_variant.rows().len(),
            t.b2_variant.default_row().value.to_string(),
        ),
        line(
            TableKind::KeysVariant,
            t.keys_variant.version(),
            t.keys_variant.rows().len(),
            t.keys_variant.default_row().value.to_string(),
        ),
        line(
            TableKind::Recall,
            t.recall.version(),
            t.recall.rows().len(),
            t.recall.default_row().value.to_string(),
        ),
        line(
            TableKind::Enumerate,
            t.enumerate.version(),
            t.enumerate.rows().len(),
            t.enumerate.default_row().value.to_string(),
        ),
        line(
            TableKind::Budget,
            t.budget.version(),
            t.budget.rows().len(),
            t.budget.default_row().value.to_string(),
        ),
        line(
            TableKind::Instruction,
            t.instruction.version(),
            t.instruction.rows().len(),
            t.instruction.default_row().value.to_string(),
        ),
    ]
}

// ---- 行を作る純粋な部分 ----

/// 事例を開発の組と保留の組に分ける: 同梱の順で偶数番目 (0 から数える) を開発、奇数番目を保留にする。決定論で、
/// 事例の版 (`ja-1` など) が同じなら同じ分け方になる。
fn split(n: usize) -> (Vec<usize>, Vec<usize>) {
    (0..n).partition(|i| i.is_multiple_of(2))
}

/// 行を替えるか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    /// 既定の行のまま。
    Keep,
    /// 候補の行に替える案を出す。
    Replace,
}

/// 保留の組の対の検定の結果。
#[derive(Debug, Clone, PartialEq, Serialize)]
struct Holdout {
    n: usize,
    /// 既定と候補の正しい問いの数。
    default_ok: usize,
    candidate_ok: usize,
    /// 候補だけが正しい数と、既定だけが正しい数。
    improved: u32,
    worsened: u32,
    /// 改善の片側の p (McNemar の正確検定)。
    p: f64,
    verdict: Verdict,
}

/// 保留の組の対の検定 (13 §10.2): 問いごとの正誤 (既定 `default`・候補 `candidate`、同じ問いの順) を組にし、
/// 候補が有意に上回る (改善の片側の p が [`ALPHA`] 未満、かつ改善が悪化より多い) ときだけ替える。
fn decide(default: &[bool], candidate: &[bool]) -> Holdout {
    assert_eq!(default.len(), candidate.len(), "paired by question");
    let pairs = default.iter().zip(candidate);
    let improved = pairs.clone().filter(|(d, c)| !**d && **c).count() as u32;
    let worsened = pairs.filter(|(d, c)| **d && !**c).count() as u32;
    let replace = stats::holdout_passes(improved, worsened, ALPHA, 1);
    Holdout {
        n: default.len(),
        default_ok: default.iter().filter(|b| **b).count(),
        candidate_ok: candidate.iter().filter(|b| **b).count(),
        improved,
        worsened,
        p: stats::mcnemar_one_sided(improved, worsened),
        verdict: if replace {
            Verdict::Replace
        } else {
            Verdict::Keep
        },
    }
}

/// 開発の組で候補を絞る: 正しい問いの数が既定より多い候補のうち、最も多いもの (同じなら先のもの)。無ければ `None`。
fn best_on_dev(default: &[bool], candidates: &[Vec<bool>]) -> Option<usize> {
    let ok = |v: &[bool]| v.iter().filter(|b| **b).count();
    let base = ok(default);
    let mut best: Option<(usize, usize)> = None;
    for (i, c) in candidates.iter().enumerate() {
        let n = ok(c);
        if n > base && best.is_none_or(|(_, b)| n > b) {
            best = Some((i, n));
        }
    }
    best.map(|(i, _)| i)
}

/// 列挙の問い 1 つが、しきい値 `t` で正しい組と一致するか (05 §3.7。`enum_calibrate` の判定と同じ)。
fn enum_agrees(r: &EnumCaseResult, t: f64) -> bool {
    let (mut gold, mut other) = (0u32, 0u32);
    for (g, v) in &r.scores {
        if f64::from(*v) >= t {
            if *g {
                gold += 1;
            } else {
                other += 1;
            }
        }
    }
    other == 0 && gold == r.gold
}

/// 列挙のしきい値の候補: 開発の組の値の隣り合う異なる値の中点 (較正と同じ点の集合)。
fn enum_candidates(dev: &[&EnumCaseResult]) -> Vec<f64> {
    let mut values: Vec<f64> = dev
        .iter()
        .flat_map(|r| r.scores.iter().map(|(_, v)| f64::from(*v)))
        .filter(|v| v.is_finite())
        .collect();
    values.sort_by(f64::total_cmp);
    values.dedup();
    values.windows(2).map(|w| (w[0] + w[1]) / 2.0).collect()
}

/// 列挙のしきい値の行の候補 (開発の組で絞り、保留の組で検定する)。既定の行は「較正の値を使う」なので、既定の正誤は
/// 開発の組だけで求めた較正の値で数える (保留の組を較正に使わない)。
fn enum_row(results: &[EnumCaseResult]) -> RowReport {
    let (dev_i, hold_i) = split(results.len());
    let dev: Vec<&EnumCaseResult> = dev_i.iter().map(|&i| &results[i]).collect();
    let hold: Vec<&EnumCaseResult> = hold_i.iter().map(|&i| &results[i]).collect();
    let owned: Vec<EnumCaseResult> = dev.iter().map(|r| (*r).clone()).collect();
    let Some(cal) = enum_calibrate::calibrate_enum(&owned) else {
        return RowReport::keep(
            TableKind::Enumerate,
            "the dev set has fewer than 2 rerank values",
        );
    };
    let on = |set: &[&EnumCaseResult], t: f64| -> Vec<bool> {
        set.iter().map(|r| enum_agrees(r, t)).collect()
    };
    let candidates = enum_candidates(&dev);
    let dev_default = on(&dev, cal.threshold);
    let dev_cands: Vec<Vec<bool>> = candidates.iter().map(|&t| on(&dev, t)).collect();
    let mut row = RowReport::keep(TableKind::Enumerate, "");
    row.dev_n = dev.len();
    row.holdout_n = hold.len();
    row.dev_threshold = Some(cal.threshold);
    match best_on_dev(&dev_default, &dev_cands) {
        None => {
            row.note = "no candidate beats the calibrated threshold on the dev set".to_owned();
        }
        Some(i) => {
            let h = decide(&on(&hold, cal.threshold), &on(&hold, candidates[i]));
            row.verdict = h.verdict;
            row.candidate = Some(format!("threshold={}", candidates[i]));
            row.note = match h.verdict {
                Verdict::Replace => "the candidate beats the default on the holdout set",
                Verdict::Keep => "the candidate does not beat the default on the holdout set",
            }
            .to_owned();
            row.holdout = Some(h);
        }
    }
    row
}

/// 較正の結果の要約 (本文は書かない)。
#[derive(Debug, Clone, PartialEq, Serialize)]
struct CalibrationSummary {
    threshold: f64,
    band_low: f64,
    rank_ok: u32,
    rank_n: u32,
    value_ok: u32,
    value_n: u32,
    none_below: u32,
    none_n: u32,
    passed: bool,
}

impl From<&Calibration> for CalibrationSummary {
    fn from(c: &Calibration) -> Self {
        Self {
            threshold: c.threshold,
            band_low: c.band_low,
            rank_ok: c.rank_ok,
            rank_n: c.rank_n,
            value_ok: c.value_ok,
            value_n: c.value_n,
            none_below: c.none_below,
            none_n: c.none_n,
            passed: c.passed,
        }
    }
}

/// 想起の数値の既定の行: 較正の事例は最上位の値しか返さないので、行の数値 (2 件目の下限の位置・往復の数・r) を
/// 測れない。開発の組と保留の組の較正を記録し、既定の行のままとする。
fn recall_row(results: &[CaseResult]) -> RowReport {
    let (dev_i, hold_i) = split(results.len());
    let pick = |ix: &[usize]| -> Vec<CaseResult> { ix.iter().map(|&i| results[i]).collect() };
    let mut row = RowReport::keep(
        TableKind::Recall,
        "floor, top, count_top and priority_r are not measurable from the calibration cases \
         (top scores only); measured with the dev questions (M6.10)",
    );
    row.dev_n = dev_i.len();
    row.holdout_n = hold_i.len();
    row.calibration_dev = calibrate::calibrate(&pick(&dev_i)).as_ref().map(Into::into);
    row.calibration_holdout = calibrate::calibrate(&pick(&hold_i))
        .as_ref()
        .map(Into::into);
    row
}

// ---- 結果の記録 ----

/// 表の行 1 つの結果。
#[derive(Debug, Clone, PartialEq, Serialize)]
struct RowReport {
    table: &'static str,
    /// 今の表で当たった行の値と、当たり方 (`key`・`meta`・`default`)。
    current: Option<String>,
    matched: Option<&'static str>,
    /// 事例の組の名前と、事例のファイルの SHA-256。
    cases: Option<String>,
    cases_sha256: Option<String>,
    dev_n: usize,
    holdout_n: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    dev_threshold: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    calibration_dev: Option<CalibrationSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    calibration_holdout: Option<CalibrationSummary>,
    candidate: Option<String>,
    holdout: Option<Holdout>,
    verdict: Verdict,
    note: String,
}

impl RowReport {
    fn keep(kind: TableKind, note: &str) -> Self {
        Self {
            table: kind.name(),
            current: None,
            matched: None,
            cases: None,
            cases_sha256: None,
            dev_n: 0,
            holdout_n: 0,
            dev_threshold: None,
            calibration_dev: None,
            calibration_holdout: None,
            candidate: None,
            holdout: None,
            verdict: Verdict::Keep,
            note: note.to_owned(),
        }
    }
}

#[derive(Debug, Serialize)]
struct ModelReport {
    role: &'static str,
    /// model_key の先頭 12 桁 (全体は秘密の検出に誤検知される、09 §5.2)。
    model_key: String,
    file: String,
    n_params: Option<u64>,
    size: Option<u64>,
    n_vocab: Option<u64>,
}

#[derive(Debug, Serialize)]
struct Report {
    tool: &'static str,
    evorag: String,
    commit: String,
    date: String,
    lang: String,
    split: &'static str,
    table_versions: Vec<(String, u32)>,
    model: ModelReport,
    rows: Vec<RowReport>,
}

fn matched_name(m: MatchKind) -> &'static str {
    match m {
        MatchKind::Key => "key",
        MatchKind::Meta => "meta",
        MatchKind::Default => "default",
    }
}

/// UNIX の日数から暦の日 (UTC、先発グレゴリオ暦)。
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

fn today() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (y, m, d) = civil((secs / 86_400) as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn head_commit(root: &Path) -> String {
    Command::new("git")
        .current_dir(root)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map_or_else(
            || "unknown".to_owned(),
            |o| String::from_utf8_lossy(&o.stdout).trim().to_owned(),
        )
}

// ---- measure ----

struct MeasureArgs {
    url: String,
    lang: String,
    out: PathBuf,
}

fn measure_args(root: &Path, args: &[String]) -> Result<MeasureArgs, String> {
    let (mut url, mut lang, mut out) = (None, "ja".to_owned(), None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned().ok_or_else(|| USAGE.to_owned());
        match a.as_str() {
            "--url" => url = Some(value()?),
            "--lang" => lang = value()?,
            "--out" => {
                let dir = value()?;
                let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
                out = Some(cwd.join(dir));
            }
            _ => return Err(USAGE.to_owned()),
        }
    }
    if !table::LANGS.contains(&lang.as_str()) {
        return Err(format!("--lang must be one of {:?}", table::LANGS));
    }
    let url = url
        .or_else(|| std::env::var("EVORAG_LIVE_RERANK_URL").ok())
        .or_else(|| std::env::var("EVORAG_LIVE_LLM_URL").ok())
        .ok_or_else(|| {
            format!(
                "set --url, EVORAG_LIVE_RERANK_URL or EVORAG_LIVE_LLM_URL (a llama-server with \
                 a reranker)\n{USAGE}"
            )
        })?;
    let out = match out {
        Some(o) => o,
        None => root
            .join("docs")
            .join("perf")
            .join(crate::dist::workspace_version(root)?),
    };
    Ok(MeasureArgs { url, lang, out })
}

fn measure(root: &Path, args: &[String]) -> Result<(), String> {
    let a = measure_args(root, args)?;
    let client = HttpClient::new(
        Endpoint::new(&a.url, None, false).map_err(|e| e.to_string())?,
        RetryPolicy::default(),
    )
    .map_err(|e| e.to_string())?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let (info, recall, enumerate) = rt.block_on(async {
        let info = client.server_info().await.map_err(|e| e.to_string())?;
        println!(
            "==> learn-table measure: recall calibration cases ({})",
            a.lang
        );
        let bundled = Bundled::load(&a.lang);
        let done = Mutex::new(Vec::new());
        let recall = bundled
            .run(&client, &done, &mut |i, n| progress(i, n))
            .await
            .map_err(|e| e.to_string())?;
        println!("==> learn-table measure: enumeration cases ({})", a.lang);
        let enumerate = EnumBundled::load(&a.lang)
            .run(&client, &mut |i, n| progress(i, n))
            .await
            .map_err(|e| e.to_string())?;
        Ok::<_, String>((info, recall, enumerate))
    })?;
    let report = build_report(root, &a.lang, &info, &recall, &enumerate)?;
    std::fs::create_dir_all(&a.out).map_err(|e| format!("{}: {e}", a.out.display()))?;
    let path = a.out.join(format!(
        "LEARN-TABLE-{}-{}.json",
        a.lang, report.model.model_key
    ));
    let text = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    std::fs::write(&path, text + "\n").map_err(|e| format!("{}: {e}", path.display()))?;
    for r in &report.rows {
        println!("{}: {:?} ({})", r.table, r.verdict, r.note);
    }
    println!("learn-table measure: wrote {}", path.display());
    Ok(())
}

fn progress(i: usize, n: usize) {
    if i == n || i.is_multiple_of(10) {
        eprintln!("  {i}/{n}");
    }
}

fn build_report(
    root: &Path,
    lang: &str,
    info: &ServerInfo,
    recall: &[CaseResult],
    enumerate: &[EnumCaseResult],
) -> Result<Report, String> {
    let tables = table::bundled(lang);
    let meta = Meta {
        n_params: info.meta.n_params,
        size: info.meta.size,
        n_vocab: info.meta.n_vocab,
    };
    let cal_dir = root.join("crates/evorag-retrieval/calibration");
    let mut rows = Vec::new();

    let mut r = recall_row(recall);
    let s = tables.recall.select(&info.model_key, &meta);
    r.current = Some(s.value().to_string());
    r.matched = Some(matched_name(s.matched));
    r.cases = Some(calibrate::cases_id(lang));
    r.cases_sha256 = Some(sha256_file(&cal_dir.join(format!("{lang}.toml")))?);
    rows.push(r);

    let mut r = enum_row(enumerate);
    let s = tables.enumerate.select(&info.model_key, &meta);
    r.current = Some(s.value().to_string());
    r.matched = Some(matched_name(s.matched));
    r.cases = Some(enum_calibrate::enum_cases_id(lang));
    r.cases_sha256 = Some(sha256_file(&cal_dir.join(format!("enum-{lang}.toml")))?);
    rows.push(r);

    // 変種の表: 同梱の変種が 1 つなので既定の行のまま (リランカーでは測らない)。予算は chat のモデルで測る。
    for kind in [
        TableKind::B2Variant,
        TableKind::KeysVariant,
        TableKind::Instruction,
    ] {
        let bundled = kind.variants().unwrap_or(&[]);
        let note = if bundled.len() <= 1 {
            "only one variant is bundled; the default row stays"
        } else {
            "measured with the memory / chat model (M6.10)"
        };
        rows.push(RowReport::keep(kind, note));
    }
    rows.push(RowReport::keep(
        TableKind::Budget,
        "measured with the chat model (correctness and TTFT, M6.10)",
    ));

    let key12: String = info.model_key.chars().take(12).collect();
    Ok(Report {
        tool: "learn-table measure",
        evorag: crate::dist::workspace_version(root)?,
        commit: head_commit(root),
        date: today(),
        lang: lang.to_owned(),
        split: "dev = even case index, holdout = odd case index (bundled order)",
        table_versions: tables
            .versions()
            .iter()
            .map(|(k, v)| (k.name().to_owned(), *v))
            .collect(),
        model: ModelReport {
            role: "rerank",
            model_key: key12,
            file: evorag_llm::file_name(&info.model_path).to_owned(),
            n_params: info.meta.n_params,
            size: info.meta.size,
            n_vocab: info.meta.n_vocab,
        },
        rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use evorag_retrieval::enum_calibrate::EnumKind;

    #[test]
    fn check_passes_on_the_bundled_tables() {
        check().unwrap();
        let lines = summary(table::bundled("ja"));
        assert_eq!(lines.len(), TableKind::ALL.len());
        assert!(lines[0].starts_with("ja b2_variant v"));
        assert!(lines[0].contains(": 1 row(s), default "));
    }

    #[test]
    fn usage_errors() {
        assert!(run(Path::new("."), &[]).is_err());
        assert!(run(Path::new("."), &["check".into(), "x".into()]).is_err());
        assert!(run(Path::new("."), &["other".into()]).is_err());
        let e = measure_args(Path::new("."), &["--lang".into(), "de".into()]).err();
        assert!(e.unwrap().contains("--lang"));
    }

    #[test]
    fn split_alternates_dev_and_holdout() {
        assert_eq!(split(5), (vec![0, 2, 4], vec![1, 3]));
        assert_eq!(split(0), (vec![], vec![]));
    }

    #[test]
    fn the_row_changes_only_when_the_holdout_test_is_significant() {
        // 改善 6・悪化 0: 片側の p = 1/64 < 0.05 で替える。
        let default = [vec![false; 6], vec![true; 4]].concat();
        let cand = vec![true; 10];
        let h = decide(&default, &cand);
        assert_eq!((h.improved, h.worsened), (6, 0));
        assert_eq!(h.verdict, Verdict::Replace);
        assert!((h.p - 1.0 / 64.0).abs() < 1e-12);
        // 改善 4・悪化 0: p = 1/16 で有意でない。
        let default = [vec![false; 4], vec![true; 6]].concat();
        assert_eq!(decide(&default, &cand).verdict, Verdict::Keep);
        // 改善 6・悪化 3: 差はあるが有意でない。
        let default = [vec![false; 6], vec![true; 3]].concat();
        let cand = [vec![true; 6], vec![false; 3]].concat();
        assert_eq!(decide(&default, &cand).verdict, Verdict::Keep);
        // 同じ正誤は替えない。
        assert_eq!(decide(&cand, &cand).verdict, Verdict::Keep);
    }

    #[test]
    fn the_dev_set_picks_the_best_candidate_above_the_default() {
        let default = vec![true, false, false];
        let cands = vec![
            vec![true, false, false],
            vec![true, true, false],
            vec![true, true, true],
            vec![true, true, true],
        ];
        assert_eq!(best_on_dev(&default, &cands), Some(2));
        assert_eq!(best_on_dev(&default, &cands[..1]), None);
        assert_eq!(best_on_dev(&default, &[]), None);
    }

    fn enum_case(kind: EnumKind, gold: u32, scores: &[(bool, f32)]) -> EnumCaseResult {
        EnumCaseResult {
            kind,
            gold,
            scores: scores.to_vec(),
        }
    }

    #[test]
    fn the_enumeration_row_keeps_the_calibrated_default_on_the_dev_set() {
        // 正しい組の単位は高い値、ほかは低い値: 開発の組の較正の値がすでに最良なので、候補は出ない。
        let results: Vec<EnumCaseResult> = (0..8)
            .map(|i| {
                if i % 4 == 3 {
                    enum_case(EnumKind::None, 0, &[(false, -2.0), (false, -1.5)])
                } else {
                    enum_case(
                        EnumKind::Easy,
                        2,
                        &[(true, 3.0), (true, 2.5), (false, -1.0)],
                    )
                }
            })
            .collect();
        let row = enum_row(&results);
        assert_eq!(row.verdict, Verdict::Keep);
        assert_eq!((row.dev_n, row.holdout_n), (4, 4));
        assert!(row.candidate.is_none());
        assert!(row.dev_threshold.is_some());
        assert!(enum_agrees(&results[0], row.dev_threshold.unwrap()));
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(11_017), (2000, 3, 1));
        assert_eq!(civil(19_782), (2024, 2, 29));
        assert_eq!(civil(20_793), (2026, 12, 6));
        assert_eq!(today().len(), 10);
    }
}
