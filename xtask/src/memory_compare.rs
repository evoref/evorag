//! 旧エンジンとの比較の台 (09 §3.5.1、08 §2.6): `cargo xtask memory-compare`。開発中だけで、判定には使わない。
//!
//! 2 つのエンジンを流すのは `crates/evorag-core/tests/memory_compare.rs` (`#[ignore]` の試験) で、ここは環境変数を
//! 置いてそれを呼び、書かれた JSON から事例ごとの差 (辞書の属性の Live の組 `<主語>/<属性>=<値>` の、旧だけ・
//! 新だけ・両方) を求めて Markdown の報告にする。差と報告は純粋な関数 ([`diff`]・[`render`]) で、記録が同じなら
//! 報告もバイト列まで同じ。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

pub const USAGE: &str = "usage: cargo xtask memory-compare [--server URL] [--model NAME] [--cases PATH...] \
[--only IDS] [--record DIR | --replay DIR] [--settle SECS] [--out REPORT.md] [--from RESULTS.json]";

/// 1 回の比較の結果 (試験が書く JSON)。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Results {
    /// `live`・`record`・`replay`。
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub model: Option<serde_json::Value>,
    #[serde(default)]
    pub skipped: Vec<SkippedCase>,
    #[serde(default)]
    pub cases: Vec<CaseResult>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SkippedCase {
    pub file: String,
    pub id: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CaseResult {
    pub file: String,
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub lang: String,
    #[serde(default)]
    pub turns: Vec<TurnRec>,
    /// 会話にしなかった事例の部分 (操作など)。
    #[serde(default)]
    pub ignored: Vec<String>,
    #[serde(default)]
    pub old: OldEngine,
    #[serde(default)]
    pub new: NewEngine,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct TurnRec {
    #[serde(default)]
    pub session: String,
    pub user: bool,
    pub text: String,
}

/// 型縛りの名前ごとの呼び出しの数。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CallStats {
    #[serde(default)]
    pub calls: u64,
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub ms: u64,
    #[serde(default)]
    pub errors: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Calls {
    #[serde(default)]
    pub by_schema: BTreeMap<String, CallStats>,
    #[serde(default)]
    pub replay_misses: u64,
}

/// 旧エンジン (v0.4 の抽出と統合) の結果。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct OldEngine {
    /// 事実の組 → 状態 (`live current` など。同じ組の行が 2 つ以上なら `; ` でつなぐ)。
    #[serde(default)]
    pub facts: BTreeMap<String, String>,
    /// 関門と属性の一覧の確認で捨てた候補 (理由ごと)。
    #[serde(default)]
    pub gates: BTreeMap<String, u64>,
    #[serde(default)]
    pub calls: Calls,
    #[serde(default)]
    pub error: Option<String>,
}

/// 新しい導出 (B2 の台帳 → 全件の導出) の結果。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct NewEngine {
    /// 辞書の属性の `world` の単位の組 → 状態。
    #[serde(default)]
    pub units: BTreeMap<String, String>,
    #[serde(default)]
    pub free_units: u64,
    #[serde(default)]
    pub episodes: u64,
    /// B2 の出力の単位の候補 (関門の前)。
    #[serde(default)]
    pub candidates: Vec<String>,
    /// B2 に送った訂正の候補 (字句の型と穴の本文) と判定。
    #[serde(default)]
    pub correction_inputs: Vec<String>,
    /// 台帳の状態ごとの数。
    #[serde(default)]
    pub ledgers: BTreeMap<String, u64>,
    #[serde(default)]
    pub failed_parts: u64,
    #[serde(default)]
    pub gates: BTreeMap<String, u64>,
    #[serde(default)]
    pub corrections: BTreeMap<String, u64>,
    #[serde(default)]
    pub calls: Calls,
    #[serde(default)]
    pub halted: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// 1 つの事例の差。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CaseDiff {
    /// 旧エンジンだけが Live の組と、新しい導出での状態 (無ければ `None`)。
    pub only_old: Vec<(String, Option<String>)>,
    /// 新しい導出だけが Live の組と、旧エンジンでの状態。
    pub only_new: Vec<(String, Option<String>)>,
    pub both: Vec<String>,
}

impl CaseDiff {
    #[must_use]
    pub fn differs(&self) -> bool {
        !self.only_old.is_empty() || !self.only_new.is_empty()
    }
}

/// 状態の文字列 (`live current`、2 つ以上なら `; ` でつないだもの) のどれかが Live か。
fn is_live(state: &str) -> bool {
    state.split("; ").any(|s| s.starts_with("live"))
}

fn live_keys(m: &BTreeMap<String, String>) -> BTreeSet<&str> {
    m.iter()
        .filter(|(_, s)| is_live(s))
        .map(|(k, _)| k.as_str())
        .collect()
}

/// 事例の Live の組の差。
#[must_use]
pub fn diff(case: &CaseResult) -> CaseDiff {
    let old = live_keys(&case.old.facts);
    let new = live_keys(&case.new.units);
    CaseDiff {
        only_old: old
            .difference(&new)
            .map(|k| ((*k).to_owned(), case.new.units.get(*k).cloned()))
            .collect(),
        only_new: new
            .difference(&old)
            .map(|k| ((*k).to_owned(), case.old.facts.get(*k).cloned()))
            .collect(),
        both: old.intersection(&new).map(|k| (*k).to_owned()).collect(),
    }
}

/// 表の升に入れる文字列 (`|` と改行を逃がす)。
fn cell(s: &str) -> String {
    s.replace('|', "\\|").replace(['\n', '\r'], " ")
}

fn code(s: &str) -> String {
    format!("`{}`", s.replace('`', "'"))
}

fn short(s: &str, n: usize) -> String {
    let mut out: String = s.chars().take(n).collect();
    if s.chars().count() > n {
        out.push('…');
    }
    out
}

fn add_calls(into: &mut BTreeMap<String, CallStats>, from: &Calls) {
    for (k, c) in &from.by_schema {
        let t = into.entry(k.clone()).or_default();
        t.calls += c.calls;
        t.prompt_tokens += c.prompt_tokens;
        t.completion_tokens += c.completion_tokens;
        t.ms += c.ms;
        t.errors += c.errors;
    }
}

fn counts_line(m: &BTreeMap<String, u64>) -> String {
    if m.is_empty() {
        return "なし".into();
    }
    m.iter()
        .map(|(k, n)| format!("{k} {n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn model_line(model: Option<&serde_json::Value>) -> String {
    let Some(m) = model else {
        return "不明".into();
    };
    let s = |k: &str| m[k].as_str().unwrap_or("?").to_owned();
    format!(
        "{} (`model_fp` {}, build {}, n_ctx {})",
        s("model_file"),
        s("model_fp"),
        s("build_info"),
        m["n_ctx"]
    )
}

/// 報告 (Markdown)。
#[must_use]
pub fn render(r: &Results) -> String {
    let diffs: Vec<(&CaseResult, CaseDiff)> = r.cases.iter().map(|c| (c, diff(c))).collect();
    let mut o = String::new();
    let w = &mut o;
    let _ = writeln!(w, "# 旧エンジンと新しい導出の比較 (memory-compare)\n");
    let _ = writeln!(
        w,
        "開発中だけの台で、判定には使わない (09 §3.5.1)。旧エンジン = v0.4 の抽出と統合 (`V04Bench` の根)、\
         新しい導出 = B2 の台帳 → 全件の導出 (v0.5 の根)。比べるのは辞書の属性の Live の組 \
         (`<主語>/<属性>=<値>`)。\n"
    );
    let _ = writeln!(w, "- 実行の形: {}", r.mode);
    let _ = writeln!(w, "- モデル: {}", model_line(r.model.as_ref()));
    let _ = writeln!(
        w,
        "- 事例: {} (流さなかった事例 {})\n",
        r.cases.len(),
        r.skipped.len()
    );

    // まとめ
    let differing = diffs.iter().filter(|(_, d)| d.differs()).count();
    let (oo, on, b): (usize, usize, usize) = diffs.iter().fold((0, 0, 0), |(a, b, c), (_, d)| {
        (a + d.only_old.len(), b + d.only_new.len(), c + d.both.len())
    });
    let errors = r
        .cases
        .iter()
        .filter(|c| c.old.error.is_some() || c.new.error.is_some())
        .count();
    let _ = writeln!(w, "## まとめ\n");
    let _ = writeln!(w, "| 項目 | 数 |\n|---|---:|");
    let _ = writeln!(w, "| 事例 | {} |", r.cases.len());
    let _ = writeln!(w, "| 差のある事例 | {differing} |");
    let _ = writeln!(w, "| 旧だけが Live の組 | {oo} |");
    let _ = writeln!(w, "| 新だけが Live の組 | {on} |");
    let _ = writeln!(w, "| 両方で Live の組 | {b} |");
    let _ = writeln!(w, "| 流せなかった事例 (エラー) | {errors} |\n");

    let mut files: BTreeMap<&str, [usize; 5]> = BTreeMap::new();
    for (c, d) in &diffs {
        let f = files.entry(c.file.as_str()).or_default();
        f[0] += 1;
        f[1] += usize::from(d.differs());
        f[2] += d.only_old.len();
        f[3] += d.only_new.len();
        f[4] += d.both.len();
    }
    let _ = writeln!(
        w,
        "| ファイル | 事例 | 差のある事例 | 旧だけ | 新だけ | 両方 |\n|---|---:|---:|---:|---:|---:|"
    );
    for (f, n) in &files {
        let _ = writeln!(
            w,
            "| {} | {} | {} | {} | {} | {} |",
            cell(f),
            n[0],
            n[1],
            n[2],
            n[3],
            n[4]
        );
    }
    let _ = writeln!(w);

    // 関門
    let mut gates: BTreeMap<&str, [u64; 2]> = BTreeMap::new();
    for c in &r.cases {
        for (k, n) in &c.old.gates {
            gates.entry(k).or_default()[0] += n;
        }
        for (k, n) in &c.new.gates {
            gates.entry(k).or_default()[1] += n;
        }
    }
    let _ = writeln!(w, "## 関門で捨てた候補 (理由ごと、全事例の和)\n");
    let _ = writeln!(
        w,
        "旧エンジンは抽出の手順の記録 (`fact extraction pass` の `gate`。通った候補の別に数える理由を含む)、\
         新しい導出は導出の数 (`Counts::gates`) から。理由の名前は 2 つのエンジンで一部が違う。\n"
    );
    let _ = writeln!(w, "| 理由 | 旧 | 新 |\n|---|---:|---:|");
    for (k, n) in &gates {
        let _ = writeln!(w, "| {} | {} | {} |", cell(k), n[0], n[1]);
    }
    let _ = writeln!(w);

    // 呼び出し
    let (mut old_calls, mut new_calls) = (BTreeMap::new(), BTreeMap::new());
    let (mut old_miss, mut new_miss) = (0, 0);
    let mut ledgers: BTreeMap<&str, u64> = BTreeMap::new();
    let (mut failed_parts, mut halted, mut candidates) = (0, 0, 0);
    let (mut free, mut episodes) = (0, 0);
    for c in &r.cases {
        add_calls(&mut old_calls, &c.old.calls);
        add_calls(&mut new_calls, &c.new.calls);
        old_miss += c.old.calls.replay_misses;
        new_miss += c.new.calls.replay_misses;
        for (k, n) in &c.new.ledgers {
            *ledgers.entry(k).or_default() += n;
        }
        failed_parts += c.new.failed_parts;
        halted += usize::from(c.new.halted.is_some());
        candidates += c.new.candidates.len();
        free += c.new.free_units;
        episodes += c.new.episodes;
    }
    let _ = writeln!(w, "## LLM の呼び出し (型縛りの名前ごと、全事例の和)\n");
    let _ = writeln!(
        w,
        "| エンジン | 型縛り | 回数 | 入力トークン | 出力トークン | 時間 (秒) | エラー |\n|---|---|---:|---:|---:|---:|---:|"
    );
    for (engine, calls) in [("旧", &old_calls), ("新", &new_calls)] {
        for (k, c) in calls {
            let _ = writeln!(
                w,
                "| {engine} | {} | {} | {} | {} | {:.1} | {} |",
                cell(k),
                c.calls,
                c.prompt_tokens,
                c.completion_tokens,
                c.ms as f64 / 1000.0,
                c.errors
            );
        }
    }
    let _ = writeln!(w);
    let _ = writeln!(
        w,
        "- 再生で記録に無かった要求: 旧 {old_miss}、新 {new_miss}"
    );
    let _ = writeln!(
        w,
        "- 台帳: {} (部分の失敗 {failed_parts}、呼び出しを止めた事例 {halted})",
        counts_line(&ledgers.iter().map(|(k, n)| ((*k).to_owned(), *n)).collect())
    );
    let _ = writeln!(
        w,
        "- B2 の単位の候補 {candidates} 件 → 辞書の属性の `world` の単位のほか、自由記述の属性の単位 {free} 件・出来事 {episodes} 件\n"
    );

    // 事例ごとの数
    let _ = writeln!(w, "## 事例ごとの差\n");
    let _ = writeln!(
        w,
        "| ファイル | 事例 | 旧だけ | 新だけ | 両方 | 備考 |\n|---|---|---:|---:|---:|---|"
    );
    for (c, d) in &diffs {
        let mut note = Vec::new();
        if let Some(e) = &c.old.error {
            note.push(format!("旧: {}", short(e, 60)));
        }
        if let Some(e) = &c.new.error {
            note.push(format!("新: {}", short(e, 60)));
        }
        if !c.ignored.is_empty() {
            note.push(format!("当てなかった: {}", c.ignored.join(", ")));
        }
        let _ = writeln!(
            w,
            "| {} | {} | {} | {} | {} | {} |",
            cell(&c.file),
            cell(&c.id),
            d.only_old.len(),
            d.only_new.len(),
            d.both.len(),
            cell(&note.join("; "))
        );
    }
    let _ = writeln!(w);

    // 差の中身
    let _ = writeln!(w, "## 差の中身\n");
    if differing == 0 {
        let _ = writeln!(w, "差は無い。\n");
    }
    for (c, d) in diffs.iter().filter(|(_, d)| d.differs()) {
        let _ = writeln!(w, "### {} {} — {}\n", c.file, c.id, cell(&c.title));
        for (k, s) in &d.only_old {
            let _ = writeln!(
                w,
                "- 旧だけ: {} (新: {})",
                code(k),
                s.as_deref().unwrap_or("なし")
            );
        }
        for (k, s) in &d.only_new {
            let _ = writeln!(
                w,
                "- 新だけ: {} (旧: {})",
                code(k),
                s.as_deref().unwrap_or("なし")
            );
        }
        if !d.both.is_empty() {
            let both: Vec<String> = d.both.iter().map(|k| code(k)).collect();
            let _ = writeln!(w, "- 両方: {}", both.join(", "));
        }
        if c.new.candidates.is_empty() {
            let _ = writeln!(w, "- B2 の候補: なし");
        } else {
            let _ = writeln!(w, "- B2 の候補:");
            for x in &c.new.candidates {
                let _ = writeln!(w, "  - {}", code(x));
            }
        }
        let _ = writeln!(
            w,
            "- 関門: 旧 {} / 新 {}",
            counts_line(&c.old.gates),
            counts_line(&c.new.gates)
        );
        for x in &c.new.correction_inputs {
            let _ = writeln!(w, "- 訂正の候補 (B2): {}", code(x));
        }
        if !c.new.corrections.is_empty() {
            let _ = writeln!(w, "- 訂正 (新): {}", counts_line(&c.new.corrections));
        }
        if !c.ignored.is_empty() {
            let _ = writeln!(w, "- 当てなかった部分: {}", c.ignored.join(", "));
        }
        let _ = writeln!(w, "- 会話 ({}):", c.lang);
        for t in &c.turns {
            let _ = writeln!(
                w,
                "  - [{}] {}: {}",
                t.session,
                if t.user { "U" } else { "A" },
                short(&t.text.replace('\n', " "), 160)
            );
        }
        let _ = writeln!(w);
    }

    if !r.skipped.is_empty() {
        let _ = writeln!(w, "## 流さなかった事例\n");
        for s in &r.skipped {
            let _ = writeln!(w, "- {} {}: {}", s.file, s.id, s.reason);
        }
        let _ = writeln!(w);
    }
    o
}

/// 引数。
#[derive(Debug, Default, PartialEq, Eq)]
struct Args {
    server: Option<String>,
    model: Option<String>,
    cases: Vec<PathBuf>,
    only: Option<String>,
    record: Option<PathBuf>,
    replay: Option<PathBuf>,
    settle: Option<u64>,
    out: Option<PathBuf>,
    from: Option<PathBuf>,
}

fn parse_args(args: &[String], cwd: &Path) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = args.iter().peekable();
    while let Some(flag) = it.next() {
        if flag == "--cases" {
            while let Some(v) = it.next_if(|v| !v.starts_with("--")) {
                a.cases.push(cwd.join(v));
            }
            if a.cases.is_empty() {
                return Err(USAGE.into());
            }
            continue;
        }
        let value = it.next().ok_or_else(|| USAGE.to_owned())?;
        match flag.as_str() {
            "--server" => a.server = Some(value.clone()),
            "--model" => a.model = Some(value.clone()),
            "--only" => a.only = Some(value.clone()),
            "--record" => a.record = Some(cwd.join(value)),
            "--replay" => a.replay = Some(cwd.join(value)),
            "--settle" => a.settle = Some(value.parse().map_err(|_| USAGE.to_owned())?),
            "--out" => a.out = Some(cwd.join(value)),
            "--from" => a.from = Some(cwd.join(value)),
            _ => return Err(USAGE.into()),
        }
    }
    if a.record.is_some() && a.replay.is_some() {
        return Err("--record and --replay cannot be used together".into());
    }
    Ok(a)
}

/// 比較の台を流して (`--from` なら流さずに) 報告を書く。
///
/// # Errors
///
/// 引数が違う、試験が失敗した、結果を読めない・報告を書けないとき。
pub fn run(root: &Path, args: &[String]) -> Result<(), String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let a = parse_args(args, &cwd)?;
    let out = a
        .out
        .clone()
        .unwrap_or_else(|| root.join("target").join("memory-compare").join("REPORT.md"));
    let json = match &a.from {
        Some(f) => f.clone(),
        None => {
            let json = out.with_extension("json");
            run_engines(root, &a, &json)?;
            json
        }
    };
    let text = std::fs::read_to_string(&json)
        .map_err(|e| format!("cannot read {}: {e}", json.display()))?;
    let results: Results =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", json.display()))?;
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(&out, render(&results)).map_err(|e| format!("{}: {e}", out.display()))?;
    println!("wrote {}", out.display());
    Ok(())
}

fn run_engines(root: &Path, a: &Args, json: &Path) -> Result<(), String> {
    println!("==> memory-compare (results in {})", json.display());
    let mut cmd = Command::new("cargo");
    cmd.current_dir(root)
        .args([
            "nextest",
            "run",
            "--locked",
            "-p",
            "evorag-core",
            "--test",
            "memory_compare",
            "--run-ignored",
            "only",
            "--no-capture",
            "-E",
            "test(=memory_compare)",
        ])
        .env("EVORAG_COMPARE_OUT", json);
    if let Some(s) = &a.server {
        cmd.env("EVORAG_COMPARE_URL", s);
    }
    if let Some(m) = &a.model {
        cmd.env("EVORAG_COMPARE_MODEL", m);
    }
    if !a.cases.is_empty() {
        let joined: Vec<String> = a.cases.iter().map(|p| p.display().to_string()).collect();
        cmd.env("EVORAG_COMPARE_CASES", joined.join(";"));
    }
    if let Some(o) = &a.only {
        cmd.env("EVORAG_COMPARE_ONLY", o);
    }
    if let Some(d) = &a.record {
        cmd.env("EVORAG_COMPARE_RECORD", d);
    }
    if let Some(d) = &a.replay {
        cmd.env("EVORAG_COMPARE_REPLAY", d);
    }
    if let Some(s) = a.settle {
        cmd.env("EVORAG_COMPARE_SETTLE", s.to_string());
    }
    let status = cmd.status().map_err(|e| format!("cargo nextest: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("the comparison run failed ({status})"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{
      "mode": "replay",
      "model": {"model_file": "m.gguf", "model_fp": "0123456789ab", "build_info": "b1", "n_ctx": 8192},
      "skipped": [{"file": "tests/memory-cases/prefilter.toml", "id": "P18", "reason": "mode `coding`"}],
      "cases": [
        {
          "file": "tests/memory-cases/gates.toml", "id": "G01", "title": "言い切り", "lang": "ja",
          "turns": [{"session": "A", "user": true, "text": "私は大阪に住んでいます"},
                    {"session": "A", "user": false, "text": "なるほど。"}],
          "ignored": [],
          "old": {"facts": {"self/residence=大阪": "live current", "self/likes=将棋": "live current"},
                  "gates": {"mood": 1},
                  "calls": {"by_schema": {"fact_candidates": {"calls": 1, "prompt_tokens": 100,
                            "completion_tokens": 20, "ms": 1500, "errors": 0}}, "replay_misses": 0}},
          "new": {"units": {"self/residence=大阪": "live current", "self/likes=将棋": "contested current",
                            "self/hometown=京都": "superseded past; live current"},
                  "candidates": ["self/residence=大阪 (World, Fact, Current)"],
                  "correction_inputs": ["{old}じゃなくて{new} old=«大阪» new=«東京» → Accept"],
                  "ledgers": {"complete": 1}, "gates": {"mood": 2, "quoted": 1},
                  "calls": {"by_schema": {"b2_segment": {"calls": 1, "prompt_tokens": 300,
                            "completion_tokens": 40, "ms": 2500, "errors": 0}}, "replay_misses": 1}}
        },
        {
          "file": "tests/facts/recall-v0.3.toml", "id": "F01", "title": "fact: どこ？", "lang": "ja",
          "turns": [], "ignored": ["op forget"],
          "old": {"facts": {"self/residence=仙台": "live current"}},
          "new": {"units": {"self/residence=仙台": "live current"}}
        }
      ]
    }"#;

    fn fixture() -> Results {
        serde_json::from_str(FIXTURE).expect("a valid fixture")
    }

    #[test]
    fn the_diff_splits_live_pairs_and_keeps_the_other_state() {
        let r = fixture();
        let d = diff(&r.cases[0]);
        assert_eq!(
            d.only_old,
            vec![(
                "self/likes=将棋".to_owned(),
                Some("contested current".to_owned())
            )]
        );
        assert_eq!(d.only_new, vec![("self/hometown=京都".to_owned(), None)]);
        assert_eq!(d.both, vec!["self/residence=大阪".to_owned()]);
        assert!(d.differs());
        assert!(!diff(&r.cases[1]).differs());
    }

    #[test]
    fn a_state_is_live_if_any_of_its_rows_is_live() {
        assert!(is_live("live current"));
        assert!(is_live("superseded past; live planned"));
        assert!(!is_live("contested current; superseded past"));
    }

    #[test]
    fn the_report_lists_totals_cases_and_details() {
        let text = render(&fixture());
        for want in [
            "- 実行の形: replay",
            "- モデル: m.gguf (`model_fp` 0123456789ab, build b1, n_ctx 8192)",
            "| 差のある事例 | 1 |",
            "| 旧だけが Live の組 | 1 |",
            "| 新だけが Live の組 | 1 |",
            "| 両方で Live の組 | 2 |",
            "| tests/memory-cases/gates.toml | 1 | 1 | 1 | 1 | 1 |",
            "| mood | 1 | 2 |",
            "| quoted | 0 | 1 |",
            "| 旧 | fact_candidates | 1 | 100 | 20 | 1.5 | 0 |",
            "| 新 | b2_segment | 1 | 300 | 40 | 2.5 | 0 |",
            "- 再生で記録に無かった要求: 旧 0、新 1",
            "| tests/facts/recall-v0.3.toml | F01 | 0 | 0 | 1 | 当てなかった: op forget |",
            "### tests/memory-cases/gates.toml G01 — 言い切り",
            "- 旧だけ: `self/likes=将棋` (新: contested current)",
            "- 新だけ: `self/hometown=京都` (旧: なし)",
            "  - `self/residence=大阪 (World, Fact, Current)`",
            "- 関門: 旧 mood 1 / 新 mood 2, quoted 1",
            "- 訂正の候補 (B2): `{old}じゃなくて{new} old=«大阪» new=«東京» → Accept`",
            "  - [A] U: 私は大阪に住んでいます",
            "- tests/memory-cases/prefilter.toml P18: mode `coding`",
        ] {
            assert!(text.contains(want), "missing {want:?} in\n{text}");
        }
        // 差の無い事例は中身の節に出ない。
        assert!(!text.contains("### tests/facts/recall-v0.3.toml F01"));
    }

    #[test]
    fn the_report_is_the_same_for_the_same_results() {
        assert_eq!(render(&fixture()), render(&fixture()));
    }

    #[test]
    fn table_cells_escape_pipes() {
        assert_eq!(cell("a|b\nc"), "a\\|b c");
        assert_eq!(code("x`y"), "`x'y`");
    }

    #[test]
    fn arguments_are_parsed() {
        let cwd = Path::new("/w");
        let args: Vec<String> = [
            "--server",
            "http://127.0.0.1:8099",
            "--cases",
            "a.toml",
            "b",
            "--record",
            "rec",
            "--out",
            "r.md",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        let a = parse_args(&args, cwd).expect("valid");
        assert_eq!(a.server.as_deref(), Some("http://127.0.0.1:8099"));
        assert_eq!(a.cases, vec![cwd.join("a.toml"), cwd.join("b")]);
        assert_eq!(a.record, Some(cwd.join("rec")));
        assert_eq!(a.out, Some(cwd.join("r.md")));
        let both: Vec<String> = ["--record", "a", "--replay", "b"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        assert!(parse_args(&both, cwd).is_err());
        assert!(parse_args(&["--cases".to_owned()], cwd).is_err());
        assert!(parse_args(&["--bogus".to_owned(), "x".to_owned()], cwd).is_err());
    }
}
