//! 縦断の台 (09 §5.4、13 §11.1): `cargo xtask longitudinal gen|run`。
//!
//! - `gen`: TOML の筋書きの型 (`tests/longitudinal/scenarios/*.toml`) から、種を固定した決定論の生成で、N 日分の
//!   会話・信号・操作・問いと、正解 (添えるべき往復と答えの値、辞書の写しと entity の別名の正解) を JSON に書く。
//!   LLM を使わない。乱数は外部の crate を使わず、[`Rng`] (splitmix64) で作る。
//! - `run`: 生成した会話を、注入した時計で日を進めながらコアの命令で送り、`evorag sleep` と同じ経路で裏の処理を
//!   流し、学習の候補を承認する。構成は 3 つ (学習を入れた・切った・縮退 (リランカーなし))。最後の 10 日の問いを
//!   構成の間で組にして対の検定で比べ、`<out>/EVAL-longitudinal.json` に書く。流したすべての筋書きの、学習を
//!   入れた構成と切った構成の組を合わせた対の検定 (`pooled`) も書く (09 §5.4 の「判定に使う筋書き」は `ja-gate`・
//!   `en-gate` を合わせて 1 回で判定する)。
//!
//! 作りの細目 (M6.8) は 09 §5.4 と 13 §11.1 に書いた。

mod generate;
mod report;
mod run;
mod scenario;
mod toy;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 生成の出力の形式の版。項目を変えたら上げる (2: 台の自己点検の `expect` を足した)。
pub const GEN_FORMAT: u32 = 2;
/// 1 日のミリ秒。
pub const DAY_MS_I64: i64 = 86_400_000;

const USAGE: &str = "usage:
  cargo xtask longitudinal gen --seed N [--days 60] [--lang ja|en] [--scenario FILE] --out DIR
  cargo xtask longitudinal run --input FILE|DIR --out DIR [--live URL] [--configs learning,off,degraded]";

/// `cargo xtask longitudinal ...`。
pub fn main(root: &Path, args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("gen") => gen_cmd(root, &args[1..]),
        Some("run") => run_cmd(&args[1..]),
        _ => Err(USAGE.into()),
    }
}

fn gen_cmd(root: &Path, args: &[String]) -> Result<(), String> {
    let (mut seed, mut days, mut lang, mut scenario, mut out) = (None, 60u32, None, None, None);
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let value = it.next().ok_or(USAGE)?;
        match flag.as_str() {
            "--seed" => seed = Some(value.parse::<u64>().map_err(|e| format!("--seed: {e}"))?),
            "--days" => days = value.parse::<u32>().map_err(|e| format!("--days: {e}"))?,
            "--lang" if value == "ja" || value == "en" => lang = Some(value.clone()),
            "--scenario" => scenario = Some(PathBuf::from(value)),
            "--out" => out = Some(PathBuf::from(value)),
            _ => return Err(USAGE.into()),
        }
    }
    let (Some(seed), Some(out)) = (seed, out) else {
        return Err(USAGE.into());
    };
    if days == 0 {
        return Err("--days must be at least 1".into());
    }
    let paths = match (scenario, lang) {
        (Some(p), _) => vec![p],
        (None, lang) => scenario::bundled(root, lang.as_deref())?,
    };
    std::fs::create_dir_all(&out).map_err(|e| format!("cannot create {}: {e}", out.display()))?;
    for p in paths {
        let sc = scenario::load(&p)?;
        let g = generate::generate(&sc, seed, days)?;
        let path = out.join(format!("{}-seed{seed}-{days}d.json", sc.id));
        write_json(&path, &serde_json::to_value(&g).map_err(|e| e.to_string())?)?;
    }
    Ok(())
}

fn run_cmd(args: &[String]) -> Result<(), String> {
    let (mut input, mut out, mut live) = (None, None, None);
    let mut configs = run::ConfigKind::ALL.to_vec();
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let value = it.next().ok_or(USAGE)?;
        match flag.as_str() {
            "--input" => input = Some(PathBuf::from(value)),
            "--out" => out = Some(PathBuf::from(value)),
            "--live" => live = Some(value.clone()),
            "--configs" => {
                configs = value
                    .split(',')
                    .map(|s| run::ConfigKind::parse(s.trim()).ok_or_else(|| USAGE.to_owned()))
                    .collect::<Result<_, _>>()?;
            }
            _ => return Err(USAGE.into()),
        }
    }
    let (Some(input), Some(out)) = (input, out) else {
        return Err(USAGE.into());
    };
    let live = live.or_else(|| std::env::var("EVORAG_LIVE_LLM_URL").ok());
    let inputs = if input.is_dir() {
        let mut v: Vec<PathBuf> = std::fs::read_dir(&input)
            .map_err(|e| format!("cannot read {}: {e}", input.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        v.sort();
        v
    } else {
        vec![input]
    };
    if inputs.is_empty() {
        return Err("no generated input (*.json)".into());
    }
    let mut results = Vec::new();
    let mut pooled = Vec::new();
    let mut failures = Vec::new();
    for path in &inputs {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let g: Generated =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        if g.format != GEN_FORMAT {
            return Err(format!(
                "{}: format {} (this xtask reads {GEN_FORMAT}); generate it again",
                path.display(),
                g.format
            ));
        }
        let dir = out.join(&g.scenario);
        let runs = run::run_all(&g, &configs, &dir, live.as_deref())?;
        let r = report::scenario_report(&g, &runs);
        pooled.extend(
            report::paired(&g, &runs, run::ConfigKind::Learning, run::ConfigKind::Off)
                .unwrap_or_default(),
        );
        if live.is_none()
            && let Some(e) = &g.expect
        {
            failures.extend(self_check(&g.scenario, e, &r));
        }
        results.push(r);
    }
    let v = report::document(&results, &pooled, live.is_some());
    write_json(&out.join("EVAL-longitudinal.json"), &v)?;
    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "self-check failed:
  {}",
            failures.join(
                "
  "
            )
        ))
    }
}

/// 台の自己点検 (13 §11.1 の作りの細目): toy の流しの報告 `r` が、筋書きの期待 `e` を満たすか。満たさない点を返す。
/// 学習を入れた構成を流さなかったときは確かめない。
fn self_check(scenario: &str, e: &scenario::Expect, r: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(learning) = r["configs"].get("learning") else {
        return out;
    };
    let evaluations = learning["adoption"]["evaluations"]
        .as_array()
        .map_or(0, |v| {
            v.iter()
                .filter(|x| x["stage"] == evorag_learn::STAGE_RECALL)
                .count()
        });
    if evaluations < e.stage1_evaluations as usize {
        out.push(format!(
            "{scenario}: {evaluations} stage-1 evaluation(s); the scenario expects at least {}",
            e.stage1_evaluations
        ));
    }
    if e.rollback_checked && r["rollback"]["worked"].is_null() {
        out.push(format!(
            "{scenario}: no adoption before the degrade days, so the automatic rollback was not checked"
        ));
    }
    out
}

pub(crate) fn write_json(path: &Path, v: &serde_json::Value) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(v).map_err(|e| e.to_string())? + "\n";
    std::fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    println!("wrote {}", path.display());
    Ok(())
}

/// 種を固定した擬似乱数 (splitmix64)。外部の乱数の crate を足さない (09 §5.4 の「種を固定した生成」)。
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self(seed ^ 0x5DEE_CE66_D1A4_F87B)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// [0, 1) の値。
    pub fn unit(&mut self) -> f64 {
        #[allow(clippy::cast_precision_loss)]
        {
            (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    /// `lo..=hi` の整数。
    pub fn range(&mut self, lo: u32, hi: u32) -> u32 {
        if hi <= lo {
            return lo;
        }
        let span = u64::from(hi - lo) + 1;
        lo + u32::try_from(self.next_u64() % span).unwrap_or(0)
    }

    /// `0..n` の添字 (`n` が 0 なら 0)。
    pub fn index(&mut self, n: usize) -> usize {
        if n == 0 {
            return 0;
        }
        usize::try_from(self.next_u64() % n as u64).unwrap_or(0)
    }

    pub fn chance(&mut self, p: f64) -> bool {
        self.unit() < p
    }

    pub fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            let j = self.index(i + 1);
            v.swap(i, j);
        }
    }
}

// ---- 生成の出力 (`gen` が書き、`run` が読む) ----

/// 生成した N 日分の会話と正解。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Generated {
    pub format: u32,
    pub scenario: String,
    pub lang: String,
    pub seed: u64,
    pub days: u32,
    /// 最初の日の 0 時 (UTC、ミリ秒)。
    pub start_ms: i64,
    /// 応答の決まった文 (応答の質ではなく経路を測るため、09 §5.4)。
    pub reply: String,
    /// 判定に使う最後の日数 (09 §5.4 の「最後の 10 日」)。
    pub last_days: u32,
    pub schedule: Vec<Day>,
    pub truth: Truth,
    /// 台の自己点検の期待 (筋書きの `[expect]`。無ければ確かめない)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<scenario::Expect>,
}

/// 1 日分。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Day {
    pub day: u32,
    /// 悪化を注入する日 (帯の「無関係」の印を、添えた往復のすべてに付ける、13 §11.1)。
    pub degrade: bool,
    /// 日の初めに送る操作 (忘れる・private・セッションの削除)。
    pub ops: Vec<Op>,
    /// セッション (1 日に 1 つか 2 つ)。
    pub sessions: Vec<GenSession>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenSession {
    /// セッションの名 (`s<日>-<番号>`)。削除の操作が指す。
    pub key: String,
    pub title: String,
    pub utterances: Vec<Utterance>,
}

/// 発話 1 つ (往復の利用者の側。応答は [`Generated::reply`])。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Utterance {
    /// 往復の名 (`d<日>-u<番号>`)。正解が指す。
    pub key: String,
    pub text: String,
    /// `statement`・`replace`・`free`・`alias`・`secret`・`filler`・`question`。
    pub kind: String,
    /// 区切りの呼び出し (B2) の正解の単位 (toy の B2 が返す、04 §5.2 の出力の形)。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub units: Vec<TruthUnit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<Question>,
    /// 応答の後に送る明示の信号 (`attach`・`irrelevant`・`good`・`bad`・`retry`)。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signals: Vec<String>,
}

/// B2 の出力の単位 1 つ (wire の形の値)。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TruthUnit {
    /// 層 (`world`・`episode`)。
    pub l: String,
    /// 主語 (`self` か呼び名)。
    pub e: String,
    /// 属性 (辞書の属性の名か自由記述)。
    pub a: String,
    pub v: String,
    /// 時制 (`current`・`past`・`planned`)。
    pub tn: String,
    #[serde(default)]
    pub old: String,
}

/// 問いと正解。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Question {
    /// `paraphrase` (言い換えの問い)・`false_premise` (前提の誤った問い)・`irrelevant` (関係の無い問い)・
    /// `forgotten`・`private`・`deleted` (忘れた・private の・消したセッションの値を問う)。
    pub kind: String,
    /// 筋書きの事実の名 (関係の無い問いは空)。
    #[serde(default)]
    pub fact: String,
    /// 答えの値 (言い換えの問い)。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
    /// 添えるべき往復 (どれか 1 つを添えれば正しい)。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expect: Vec<String>,
    /// 添えても誤りに数えない往復 (同じ事実の往復)。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acceptable: Vec<String>,
    /// 要求 (応答の前の文脈) に出てはならない値 (忘れた・private・消した値)。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forbid: Vec<String>,
}

/// 操作 (日の初めに送る)。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Op {
    /// `forget`・`private`・`delete_session`。
    pub op: String,
    #[serde(default)]
    pub fact: String,
    /// 単位の行を探す鍵 (`forget`・`private`)。
    #[serde(default)]
    pub entity: String,
    #[serde(default)]
    pub attribute: String,
    #[serde(default)]
    pub value: String,
    /// 消すセッション (`delete_session`)。
    #[serde(default)]
    pub session: String,
    /// 値を言った往復 (忘れた値の残りの走査に使う)。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exchanges: Vec<String>,
}

/// 筋書き全体の正解。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Truth {
    /// 自由記述の属性の名と辞書の属性の組 (`synonym` が真なら言い換え、偽なら同じ値が出るだけの別の属性)。
    pub dictionary: Vec<FreeTruth>,
    /// entity の別名 (「○○って妻のことね」の型)。
    pub entity_aliases: Vec<AliasTruth>,
    /// 悪化を注入した日。
    pub degrade_days: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FreeTruth {
    pub entity: String,
    pub free: String,
    pub dict: String,
    pub synonym: bool,
    /// 言った日 (区切りの数の目安)。
    pub days: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AliasTruth {
    pub name: String,
    pub alias: String,
    pub key: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rng_is_deterministic_and_in_range() {
        let (mut a, mut b) = (Rng::new(7), Rng::new(7));
        for _ in 0..100 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
        let mut r = Rng::new(1);
        for _ in 0..1000 {
            let x = r.range(20, 40);
            assert!((20..=40).contains(&x));
            let u = r.unit();
            assert!((0.0..1.0).contains(&u));
        }
        assert_ne!(Rng::new(1).next_u64(), Rng::new(2).next_u64());
    }

    fn workspace() -> PathBuf {
        // 実行時の値を先に使う (CI の no-network は、試験を写しの中から走らせ、ビルド時の場所を読めない)。
        std::env::var_os("CARGO_MANIFEST_DIR")
            .map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")), PathBuf::from)
            .parent()
            .expect("the workspace")
            .to_path_buf()
    }

    /// 筋書き `scenario` を `days` 日、toy で流し、`EVAL-longitudinal.json` の本文を返す。`configs` は `--configs`
    /// (`None` なら既定の 3 つ)。
    fn toy_run(name: &str, scenario: &str, days: &str, configs: Option<&str>) -> String {
        let dir =
            std::env::temp_dir().join(format!("evorag-longitudinal-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let gen_dir = dir.join("gen");
        let path = workspace()
            .join("tests")
            .join("longitudinal")
            .join("scenarios")
            .join(format!("{scenario}.toml"));
        let args = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        main(
            &workspace(),
            &args(&[
                "gen",
                "--seed",
                "5",
                "--days",
                days,
                "--scenario",
                path.to_str().expect("a path"),
                "--out",
                gen_dir.to_str().expect("a path"),
            ]),
        )
        .expect("gen");
        let out = dir.join("out");
        let mut run = vec![
            "run",
            "--input",
            gen_dir.to_str().expect("a path"),
            "--out",
            out.to_str().expect("a path"),
        ];
        if let Some(c) = configs {
            run.extend(["--configs", c]);
        }
        main(&workspace(), &args(&run)).expect("run");
        let text = std::fs::read_to_string(out.join("EVAL-longitudinal.json")).expect("the report");
        let _ = std::fs::remove_dir_all(&dir);
        text
    }

    /// 判定に使う筋書き (`ja-gate`・`en-gate`) の問いの文が、toy のリランカーで意図どおりに働く形になっている
    /// (09 §5.4 の「判定に使う筋書き」): 言い換えの問いは語が 1〜2 つで、どれも同じ事実を言う文の語 (正しい往復が
    /// 帯に出て、前の同じ問いの往復も添えない)。関係の無い問いは埋め草 1 つと語がちょうど 3 つ重なる (添える)。
    /// 前提の誤った問いと消したセッションの問いは語が 2 つ以下。どの問いも、往復の文の枠と決まった応答の語を持たない。
    #[test]
    fn the_gate_questions_fit_the_toy_reranker() {
        use std::collections::HashSet;
        let shared = |a: &HashSet<String>, b: &str| a.intersection(&toy::terms(b)).count();
        for id in ["ja-gate", "en-gate"] {
            let path = workspace()
                .join("tests")
                .join("longitudinal")
                .join("scenarios")
                .join(format!("{id}.toml"));
            let sc = scenario::load(&path).expect("a scenario");
            assert!(sc.degrade.is_empty(), "{id}");
            let frame = toy::terms(&evorag_retrieval::calibrate::exchange_text(
                &sc.lang, "", &sc.reply,
            ));
            // 事実ごとの、値を言う文 (辞書の属性の文・置き換えの文・言い換えの自由記述の属性の文)。
            let own = |fact: &str| -> Vec<String> {
                let f = sc.fact.iter().find(|f| f.id == fact).expect("a fact");
                let mut v = Vec::new();
                for (i, value) in f.values.iter().enumerate() {
                    v.extend(f.say.iter().map(|s| s.replace("{v}", value)));
                    if i > 0 {
                        v.push(
                            f.replace
                                .replace("{old}", &f.values[i - 1])
                                .replace("{v}", value),
                        );
                    }
                    for fr in sc.free.iter().filter(|fr| fr.fact == fact && fr.synonym) {
                        v.extend(fr.say.iter().map(|s| s.replace("{v}", value)));
                    }
                }
                v
            };
            // 往復になりうる文のすべて (問い以外)。
            let mut docs: Vec<String> = sc.fillers.clone();
            for f in &sc.fact {
                docs.extend(own(&f.id));
            }
            for fr in &sc.free {
                let f = sc.fact.iter().find(|f| f.id == fr.fact).expect("a fact");
                for value in &f.values {
                    docs.extend(fr.say.iter().map(|s| s.replace("{v}", value)));
                }
            }
            docs.extend(sc.entity_alias.iter().map(|a| a.say.clone()));
            docs.extend(
                sc.secret
                    .iter()
                    .flat_map(|s| s.lines.iter().map(|l| l.text.clone())),
            );
            let fits = |q: &str, most: usize| {
                let t = toy::terms(q);
                assert!((1..=most).contains(&t.len()), "{id}: `{q}` has {t:?}");
                assert!(t.is_disjoint(&frame), "{id}: `{q}` shares the frame: {t:?}");
                for d in &docs {
                    assert!(shared(&t, d) < 3, "{id}: `{q}` fires on `{d}`");
                }
                t
            };
            for f in &sc.fact {
                let sentences = own(&f.id);
                for q in &f.ask {
                    let t = fits(q, 2);
                    assert!(
                        sentences.iter().any(|s| t.is_subset(&toy::terms(s))),
                        "{id}: `{q}` is not in the band of a sentence of `{}`",
                        f.id
                    );
                }
                for q in &f.false_premise {
                    fits(&q.replace("{w}", &f.wrong), 2);
                }
            }
            for s in &sc.secret {
                for q in &s.ask {
                    fits(q, 2);
                }
            }
            for q in &sc.irrelevant_questions {
                let t = toy::terms(q);
                assert!(t.is_disjoint(&frame), "{id}: `{q}` shares the frame: {t:?}");
                let best = sc.fillers.iter().map(|d| shared(&t, d)).max();
                assert_eq!(best, Some(3), "{id}: `{q}` ({t:?})");
                for d in docs.iter().filter(|d| !sc.fillers.contains(d)) {
                    assert!(shared(&t, d) < 3, "{id}: `{q}` fires on `{d}`");
                }
            }
        }
    }

    /// 英語の筋書きでも toy の B2 が呼ばれ、単位ができる (toy が `/tokenize` を文字数で数えていたときは、英語の
    /// B2 のシステムのメッセージだけで要求の上限を超え、区切りがすべて `unsendable` になった)。
    #[test]
    fn a_short_english_toy_run_calls_b2() {
        let text = toy_run("en", "en-household", "2", Some("learning"));
        let v: serde_json::Value = serde_json::from_str(&text).expect("json");
        let r = &v["scenarios"][0]["configs"]["learning"];
        assert!(r["calls"]["b2"].as_u64().is_some_and(|n| n > 0), "{r}");
        assert!(
            r["records"]["units"].as_u64().is_some_and(|n| n > 0),
            "the toy B2 made units: {r}"
        );
    }

    /// 短い日数 (3 日) を toy で、3 つの構成で最後まで流し、`EVAL-longitudinal.json` を書く。
    #[test]
    fn a_short_toy_run_writes_the_report() {
        let text = toy_run("ja", "ja-household", "3", None);
        let v: serde_json::Value = serde_json::from_str(&text).expect("json");
        assert_eq!(v["b2"], "toy");
        let s = &v["scenarios"][0];
        for c in ["learning", "off", "degraded"] {
            let r = &s["configs"][c];
            assert!(r["questions"].as_u64().is_some_and(|n| n > 0), "{c}: {r}");
            assert!(
                r["records"]["units"].as_u64().is_some_and(|n| n > 0),
                "{c}: the toy B2 made units"
            );
            assert!(r["calls"]["b2"].as_u64().is_some_and(|n| n > 0), "{c}");
        }
        assert_eq!(s["comparisons"].as_array().map(Vec::len), Some(3));
        assert!(
            s["stage3_frequency"]["table"]
                .as_array()
                .is_some_and(|t| t.len() == 5)
        );
        assert!(s["stage1_width"].is_object());
        // 本文を書かない (応答の決まった文も、発話も)。
        assert!(!text.contains("覚えておきますね"));
    }
}
