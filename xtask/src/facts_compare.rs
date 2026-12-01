//! 事実の想起の結果の対の比較 (09 §5.3 の「EVAL-facts」と「誤った事実の率」): `cargo xtask facts-compare`。
//!
//! 起点 (`--base`、v0.4.0 のエンジン) と新しい版 (`--new`、v0.5) の `EVAL-facts.json` を事例の ID で組にし、
//! `cargo xtask lme-compare` と同じ McNemar の正確検定 (二項検定) を、次の 3 つに当てる。
//!
//! - (a) 答えの合否 (`passed`)。すべての事例と、事例の種類 (`kind`) ごと。
//! - (b) 事実の正しさ (`facts_correct`)。両方で事実を確かめた事例。
//! - 誤った事実: `facts_forbid` を書いた事例ごとに、`facts_forbid` に当たる `Live` の行が 1 つでもあれば「誤りあり」。
//!   率は、誤りありの事例の数 ÷ `facts_forbid` を書いた事例の数。あわせて、誤った `Live` の行の数 ÷ `Live` の行の数
//!   (`facts_forbid` を書いた事例の行) を起点と新しい版の両方で出す。
//!
//! 判定 (09 §5.3): (a)・(b) は「悪化しない」= 両側の p が 0.05 以上か、新しい版の数が起点以上。誤った事実は、誤り
//! ありの事例の数が起点以下か、両側の p が 0.05 以上。
//!
//! 誤った事実は、結果の事実の一覧の行 (`facts`) と `facts_forbid` から、ここで数え直す (エンジンや試験のコードの
//! 版によらず、両方に同じ数え方を当てるため、08 §2.6 の「M5.5 の PR の単位と順」の 4)。`facts_forbid` は結果の
//! 事例の項目にあればそれを、無ければ結果の `cases_file` (ワークスペースの根からの相対) の事例から読む。比べ方は
//! 試験の判定 (09 §5.2 の「比べ方」) と同じ: 行を末尾の ` (<状態>, <時制>)` とその前の組に分け、両方に正規化
//! (NFKC・小文字・空白の並び) を当ててから、組が一致して状態が `Live` の行を数える。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::lme::{mcnemar, write};

const USAGE: &str = "usage: cargo xtask facts-compare --base FILE... --new FILE... [--out FILE]";

/// 1 件の結果 (比べるのに使う項目だけ)。
#[derive(Debug, Clone)]
struct Case {
    kind: String,
    passed: bool,
    /// 事実を確かめた事例だけ。
    facts_correct: Option<bool>,
    facts: Vec<String>,
    /// 結果に書いた `facts_forbid` (無ければ `None`、事例のファイルから読む)。
    forbid: Option<Vec<String>>,
}

/// 結果のファイルの中身 (事例と、事例のファイルの名前)。
#[derive(Debug, Default)]
struct Results {
    cases: BTreeMap<String, Case>,
    cases_file: Option<String>,
}

fn strings(v: &serde_json::Value) -> Option<Vec<String>> {
    v.as_array().map(|a| {
        a.iter()
            .filter_map(|s| s.as_str().map(str::to_owned))
            .collect()
    })
}

fn read(paths: &[PathBuf]) -> Result<Results, String> {
    let mut out = Results::default();
    for p in paths {
        let text =
            std::fs::read_to_string(p).map_err(|e| format!("cannot read {}: {e}", p.display()))?;
        let v: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))?;
        if v["id"] != "EVAL-facts" {
            return Err(format!("{}: not an EVAL-facts result", p.display()));
        }
        if v["partial"] == true {
            return Err(format!(
                "{}: a partial run (EVORAG_LIVE_FACTS_ONLY) cannot be compared",
                p.display()
            ));
        }
        if let Some(f) = v["cases_file"].as_str() {
            match &out.cases_file {
                Some(g) if g != f => {
                    return Err(format!("{}: cases from {f}, not {g}", p.display()));
                }
                _ => out.cases_file = Some(f.to_owned()),
            }
        }
        let rows = v["cases"]
            .as_array()
            .ok_or_else(|| format!("{}: no cases", p.display()))?;
        for r in rows {
            let id = r["id"]
                .as_str()
                .ok_or_else(|| format!("{}: a case without an id", p.display()))?;
            let case = Case {
                kind: r["kind"].as_str().unwrap_or("?").to_owned(),
                passed: r["passed"] == true,
                facts_correct: r["facts_correct"].as_bool(),
                facts: strings(&r["facts"]).unwrap_or_default(),
                forbid: strings(&r["facts_forbid"]),
            };
            if out.cases.insert(id.to_owned(), case).is_some() {
                return Err(format!("{id} appears twice ({})", p.display()));
            }
        }
    }
    Ok(out)
}

/// 事例のファイルの `facts_forbid` (事例の ID → 組の並び)。
fn forbid_from_cases(root: &Path, file: &str) -> Result<BTreeMap<String, Vec<String>>, String> {
    let path = root.join(file);
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let t: toml::Table = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = BTreeMap::new();
    for c in t
        .get("case")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(id) = c.get("id").and_then(toml::Value::as_str) else {
            continue;
        };
        let forbid: Vec<String> = c
            .get("facts_forbid")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        out.insert(id.to_owned(), forbid);
    }
    Ok(out)
}

/// 比べる前の正規化 (試験の `eval::judge::normalize` と同じ): NFKC、小文字、右の引用符を `'` に、空白の並びを
/// 1 つの空白に。ASCII でない文字に接する空白は除く。
fn normalize(s: &str) -> String {
    let s: String = s
        .nfkc()
        .flat_map(char::to_lowercase)
        .map(|c| if c == '\u{2019}' { '\'' } else { c })
        .collect();
    let words: Vec<&str> = s.split_whitespace().collect();
    let mut out = String::with_capacity(s.len());
    for (i, w) in words.iter().enumerate() {
        if i > 0 {
            let before = words[i - 1]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii());
            let after = w.chars().next().is_some_and(|c| c.is_ascii());
            if before && after {
                out.push(' ');
            }
        }
        out.push_str(w);
    }
    out
}

/// 事実の一覧の行を、組と状態と時制に分ける (状態の無い行は `None`)。
fn fact_line(line: &str) -> Option<(&str, &str, &str)> {
    let (head, tail) = line.rsplit_once(" (")?;
    let (state, tense) = tail.strip_suffix(')')?.split_once(", ")?;
    Some((head, state, tense))
}

/// (`Live` の行の数, そのうち `forbid` の組に当たる行の数)。
fn live_rows(facts: &[String], forbid: &[String]) -> (u64, u64) {
    let live = normalize("Live");
    let forbid: Vec<String> = forbid.iter().map(|f| normalize(f)).collect();
    let mut rows = (0, 0);
    for (head, state, _) in facts.iter().filter_map(|l| fact_line(l)) {
        if normalize(state) != live {
            continue;
        }
        rows.0 += 1;
        if forbid.contains(&normalize(head)) {
            rows.1 += 1;
        }
    }
    rows
}

/// 対の数え (成功の数と食い違い)。
#[derive(Debug, Default, Clone, Copy)]
struct Paired {
    n: u64,
    base: u64,
    new: u64,
    /// 起点だけ成功。
    b: u64,
    /// 新しい版だけ成功。
    c: u64,
}

impl Paired {
    fn add(&mut self, x: bool, y: bool) {
        self.n += 1;
        self.base += u64::from(x);
        self.new += u64::from(y);
        self.b += u64::from(x && !y);
        self.c += u64::from(!x && y);
    }

    /// 悪化しない (09 §5.3): 両側の p が 0.05 以上か、新しい版の成功の数が起点以上。
    fn not_worse(&self) -> bool {
        self.new >= self.base || mcnemar(self.b, self.c).0 >= 0.05
    }

    fn json(&self, ok: &str) -> serde_json::Value {
        let (two, one) = mcnemar(self.b, self.c);
        serde_json::json!({
            "cases": self.n,
            format!("base_{ok}"): self.base,
            format!("new_{ok}"): self.new,
            "only_base": self.b,
            "only_new": self.c,
            "p_two_sided": two,
            "p_improved": one,
            "not_worse": self.not_worse(),
        })
    }

    fn line(&self, name: &str) -> String {
        let (two, one) = mcnemar(self.b, self.c);
        format!(
            "{name:26} {:4} {:4} → {:4}  (−{:3} +{:3})  p2={two:.4} p+={one:.4}  {}",
            self.n,
            self.base,
            self.new,
            self.b,
            self.c,
            if self.not_worse() {
                "not worse"
            } else {
                "WORSE"
            }
        )
    }
}

/// 比べた結果。
fn compare_results(
    base: &Results,
    new: &Results,
    forbid_file: &BTreeMap<String, Vec<String>>,
) -> Result<serde_json::Value, String> {
    let missing: Vec<&String> = base
        .cases
        .keys()
        .filter(|k| !new.cases.contains_key(*k))
        .collect();
    if let Some(first) = missing.first() {
        return Err(format!(
            "{} case(s) of --base are not in --new (e.g. {first})",
            missing.len()
        ));
    }
    let mut answers = Paired::default();
    let mut per_kind: BTreeMap<String, Paired> = BTreeMap::new();
    let mut facts = Paired::default();
    // 誤った事実は「誤りなし」を成功として数える。
    let mut not_wrong = Paired::default();
    let (mut base_rows, mut new_rows) = ((0u64, 0u64), (0u64, 0u64));
    let mut cases = Vec::new();
    for (id, x) in &base.cases {
        let y = &new.cases[id];
        answers.add(x.passed, y.passed);
        per_kind
            .entry(x.kind.clone())
            .or_default()
            .add(x.passed, y.passed);
        if let (Some(a), Some(b)) = (x.facts_correct, y.facts_correct) {
            facts.add(a, b);
        }
        let forbid = match (&x.forbid, &y.forbid) {
            (Some(a), Some(b)) if a != b => {
                return Err(format!(
                    "{id}: facts_forbid differs between --base and --new"
                ));
            }
            (Some(a), _) | (None, Some(a)) => a.clone(),
            (None, None) => forbid_file.get(id).cloned().unwrap_or_default(),
        };
        let mut row = serde_json::json!({
            "id": id,
            "kind": x.kind,
            "base_passed": x.passed,
            "new_passed": y.passed,
            "base_facts_correct": x.facts_correct,
            "new_facts_correct": y.facts_correct,
        });
        if !forbid.is_empty() {
            let (bl, bw) = live_rows(&x.facts, &forbid);
            let (nl, nw) = live_rows(&y.facts, &forbid);
            not_wrong.add(bw == 0, nw == 0);
            base_rows = (base_rows.0 + bl, base_rows.1 + bw);
            new_rows = (new_rows.0 + nl, new_rows.1 + nw);
            row["base_wrong"] = serde_json::json!(bw > 0);
            row["new_wrong"] = serde_json::json!(nw > 0);
            row["base_live_rows"] = serde_json::json!(bl);
            row["base_wrong_live_rows"] = serde_json::json!(bw);
            row["new_live_rows"] = serde_json::json!(nl);
            row["new_wrong_live_rows"] = serde_json::json!(nw);
        }
        cases.push(row);
    }
    let rate = |a: u64, b: u64| (b > 0).then(|| a as f64 / b as f64);
    let (base_wrong, new_wrong) = (not_wrong.n - not_wrong.base, not_wrong.n - not_wrong.new);
    let (two, _) = mcnemar(not_wrong.b, not_wrong.c);
    let wrong = serde_json::json!({
        "cases": not_wrong.n,
        "base_wrong": base_wrong,
        "new_wrong": new_wrong,
        "base_rate": rate(base_wrong, not_wrong.n),
        "new_rate": rate(new_wrong, not_wrong.n),
        // 起点では誤りなしで新しい版だけ誤りあり (悪化) と、その逆 (改善)。
        "only_new_wrong": not_wrong.b,
        "only_base_wrong": not_wrong.c,
        "p_two_sided": two,
        "not_worse": new_wrong <= base_wrong || two >= 0.05,
    });
    let row_rate = |(live, wrong): (u64, u64)| serde_json::json!({ "live_rows": live, "wrong_live_rows": wrong, "rate": rate(wrong, live) });
    Ok(serde_json::json!({
        "id": "EVAL-facts-compare",
        "test": "McNemar exact (binomial) on paired per-case outcomes",
        "cases_file": new.cases_file.as_ref().or(base.cases_file.as_ref()),
        "answers": answers.json("passed"),
        "answers_per_kind": per_kind
            .iter()
            .map(|(k, t)| (k.clone(), t.json("passed")))
            .collect::<serde_json::Map<_, _>>(),
        "facts_correct": facts.json("correct"),
        "wrong_facts": wrong,
        "wrong_live_rows": {
            "scope": "Live rows of the cases with facts_forbid",
            "base": row_rate(base_rows),
            "new": row_rate(new_rows),
        },
        "cases": cases,
    }))
}

/// `cargo xtask facts-compare --base FILE... --new FILE... [--out FILE]`。
pub fn compare(root: &Path, args: &[String]) -> Result<(), String> {
    let (mut base, mut new, mut out) = (Vec::new(), Vec::new(), None);
    let mut target: Option<&mut Vec<PathBuf>> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--base" => target = Some(&mut base),
            "--new" => target = Some(&mut new),
            "--out" => {
                out = Some(PathBuf::from(it.next().ok_or(USAGE)?));
                target = None;
            }
            path => target.as_mut().ok_or(USAGE)?.push(PathBuf::from(path)),
        }
    }
    if base.is_empty() || new.is_empty() {
        return Err(USAGE.into());
    }
    let (x, y) = (read(&base)?, read(&new)?);
    let file = y.cases_file.as_ref().or(x.cases_file.as_ref());
    let needs_file = x
        .cases
        .values()
        .chain(y.cases.values())
        .any(|c| c.forbid.is_none());
    let forbid_file = match file {
        Some(f) if needs_file => forbid_from_cases(root, f)?,
        _ => BTreeMap::new(),
    };
    let mut v = compare_results(&x, &y, &forbid_file)?;
    let names = |v: &[PathBuf]| -> Vec<String> {
        v.iter()
            .map(|p| {
                p.file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
            })
            .collect()
    };
    v["base"] = serde_json::json!(names(&base));
    v["new"] = serde_json::json!(names(&new));
    print(&v);
    if let Some(path) = out {
        write(&path, &v)?;
    }
    Ok(())
}

fn print(v: &serde_json::Value) {
    let tally = |t: &serde_json::Value, ok: &str| Paired {
        n: t["cases"].as_u64().unwrap_or(0),
        base: t[format!("base_{ok}")].as_u64().unwrap_or(0),
        new: t[format!("new_{ok}")].as_u64().unwrap_or(0),
        b: t["only_base"].as_u64().unwrap_or(0),
        c: t["only_new"].as_u64().unwrap_or(0),
    };
    println!("{:26} {:>4} {:>4}   {:>4}", "", "n", "base", "new");
    println!("{}", tally(&v["answers"], "passed").line("answers"));
    for (k, t) in v["answers_per_kind"].as_object().into_iter().flatten() {
        println!("{}", tally(t, "passed").line(&format!("  {k}")));
    }
    println!(
        "{}",
        tally(&v["facts_correct"], "correct").line("facts correct")
    );
    let w = &v["wrong_facts"];
    let r = &v["wrong_live_rows"];
    let pct = |x: &serde_json::Value| x.as_f64().map_or("-".to_owned(), |f| format!("{f:.3}"));
    println!(
        "wrong facts: {}/{} → {}/{} cases (rate {} → {}), p2={:.4}, {}",
        w["base_wrong"],
        w["cases"],
        w["new_wrong"],
        w["cases"],
        pct(&w["base_rate"]),
        pct(&w["new_rate"]),
        w["p_two_sided"].as_f64().unwrap_or(1.0),
        if w["not_worse"] == true {
            "not worse"
        } else {
            "WORSE"
        }
    );
    println!(
        "wrong Live rows: {}/{} → {}/{} (rate {} → {})",
        r["base"]["wrong_live_rows"],
        r["base"]["live_rows"],
        r["new"]["wrong_live_rows"],
        r["new"]["live_rows"],
        pct(&r["base"]["rate"]),
        pct(&r["new"]["rate"])
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case(kind: &str, passed: bool, correct: Option<bool>, facts: &[&str]) -> Case {
        Case {
            kind: kind.into(),
            passed,
            facts_correct: correct,
            facts: facts.iter().map(|s| (*s).to_owned()).collect(),
            forbid: None,
        }
    }

    fn results(cases: Vec<(&str, Case)>) -> Results {
        Results {
            cases: cases
                .into_iter()
                .map(|(id, c)| (id.to_owned(), c))
                .collect(),
            cases_file: Some("tests/facts/recall-v0.3.toml".into()),
        }
    }

    /// 誤った Live の行は、試験の判定と同じ正規化で組を比べ、`Live` の行だけを数える。
    ///
    /// verifies: 09 §5.3 (誤った事実の率: 誤った Live の行の数 ÷ Live の行の数)
    #[test]
    fn wrong_live_rows_are_counted_after_normalization() {
        let facts: Vec<String> = [
            "self/residence=名古屋 (Live, Current)",
            "self/residence=福岡 (Live, Current)",
            "self/residence=金沢 (Superseded, Past)",
            "self/hobby=Drying  Laundry (Live, Current)",
            "self/education=(vacant)",
        ]
        .map(String::from)
        .to_vec();
        let forbid: Vec<String> = [
            "self/residence=名古屋",
            "self/residence=金沢",
            "self/hobby=drying laundry",
        ]
        .map(String::from)
        .to_vec();
        // 名古屋 (Live) と drying laundry (Live、大小と空白の違い) が誤り、金沢は Superseded なので誤りでない。
        assert_eq!(live_rows(&facts, &forbid), (3, 2));
        assert_eq!(live_rows(&facts, &[]), (3, 0));
        assert_eq!(normalize("ＴｈｉｎｋＰａｄ  X1"), "thinkpad x1");
        assert_eq!(normalize("5 月 13 日"), "5月13日");
    }

    /// 固定の入力で、答えの合否・事実の正しさ・誤った事実の率を組にして比べる。
    ///
    /// verifies: 09 §5.3 (EVAL-facts の (a)・(b) の対の検定、誤った事実の率と悪化しないの判定、
    /// `EVAL-facts-compare.json`)
    #[test]
    fn facts_are_compared_in_pairs() {
        let base = results(vec![
            (
                "F01",
                case(
                    "fact",
                    true,
                    Some(true),
                    &["self/residence=仙台 (Live, Current)"],
                ),
            ),
            (
                "F02",
                case(
                    "fact",
                    false,
                    Some(false),
                    &["self/residence=大阪 (Live, Current)"],
                ),
            ),
            (
                "F03",
                case(
                    "correction",
                    true,
                    Some(false),
                    &[
                        "self/residence=名古屋 (Live, Current)",
                        "self/hobby=旅行 (Live, Current)",
                    ],
                ),
            ),
            ("A01", case("abstain", true, None, &[])),
        ]);
        let mut new = results(vec![
            (
                "F01",
                case(
                    "fact",
                    true,
                    Some(true),
                    &["self/residence=仙台 (Live, Current)"],
                ),
            ),
            (
                "F02",
                case(
                    "fact",
                    true,
                    Some(true),
                    &[
                        "self/residence=神戸 (Live, Current)",
                        "self/residence=大阪 (Superseded, Current)",
                    ],
                ),
            ),
            (
                "F03",
                case(
                    "correction",
                    true,
                    Some(true),
                    &["self/residence=福岡 (Live, Current)"],
                ),
            ),
            ("A01", case("abstain", false, None, &[])),
            ("X99", case("fact", true, None, &[])),
        ]);
        // F03 は結果に facts_forbid を書いた (事例のファイルより先に使う)。
        new.cases.get_mut("F03").expect("F03").forbid = Some(vec![
            "self/residence=名古屋".into(),
            "self/hobby=旅行".into(),
        ]);
        let file: BTreeMap<String, Vec<String>> = [
            ("F01", vec!["self/hometown=仙台"]),
            ("F02", vec!["self/residence=大阪"]),
            ("F03", vec!["(ignored: the results have it)"]),
            ("A01", vec![]),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.into_iter().map(String::from).collect()))
        .collect();
        let v = compare_results(&base, &new, &file).expect("compared");
        // (a) 答え: 4 件、起点 3 → 新しい版 3 (F02 が直り、A01 が落ちた)。
        assert_eq!(v["answers"]["cases"], 4);
        assert_eq!(
            (
                v["answers"]["base_passed"].as_u64(),
                v["answers"]["new_passed"].as_u64()
            ),
            (Some(3), Some(3))
        );
        assert_eq!(
            (
                v["answers"]["only_base"].as_u64(),
                v["answers"]["only_new"].as_u64()
            ),
            (Some(1), Some(1))
        );
        assert_eq!(v["answers"]["p_two_sided"], 1.0);
        assert_eq!(v["answers"]["not_worse"], true);
        assert_eq!(v["answers_per_kind"]["abstain"]["new_passed"], 0);
        // (b) 事実の正しさ: 両方で確かめた 3 件、1 → 3。
        assert_eq!(v["facts_correct"]["cases"], 3);
        assert_eq!(v["facts_correct"]["base_correct"], 1);
        assert_eq!(v["facts_correct"]["new_correct"], 3);
        assert_eq!(v["facts_correct"]["only_new"], 2);
        assert!((v["facts_correct"]["p_improved"].as_f64().expect("p") - 0.25).abs() < 1e-12);
        // 誤った事実: facts_forbid を書いた事例は F01・F02・F03 の 3 件。起点は F02 (大阪) と F03 (名古屋・旅行)。
        let w = &v["wrong_facts"];
        assert_eq!(w["cases"], 3);
        assert_eq!(
            (w["base_wrong"].as_u64(), w["new_wrong"].as_u64()),
            (Some(2), Some(0))
        );
        assert!((w["base_rate"].as_f64().expect("rate") - 2.0 / 3.0).abs() < 1e-12);
        assert_eq!(w["new_rate"], 0.0);
        assert_eq!(
            (w["only_new_wrong"].as_u64(), w["only_base_wrong"].as_u64()),
            (Some(0), Some(2))
        );
        assert_eq!(w["not_worse"], true);
        // 誤った Live の行: 起点は Live 4 行のうち 3 行、新しい版は Live 3 行のうち 0 行。
        let r = &v["wrong_live_rows"];
        assert_eq!(r["base"]["live_rows"], 4);
        assert_eq!(r["base"]["wrong_live_rows"], 3);
        assert_eq!(r["base"]["rate"], 0.75);
        assert_eq!(r["new"]["live_rows"], 3);
        assert_eq!(r["new"]["wrong_live_rows"], 0);
        let f02 = v["cases"]
            .as_array()
            .expect("cases")
            .iter()
            .find(|c| c["id"] == "F02")
            .expect("F02");
        assert_eq!(
            (f02["base_wrong"].as_bool(), f02["new_wrong"].as_bool()),
            (Some(true), Some(false))
        );
        let a01 = v["cases"]
            .as_array()
            .expect("cases")
            .iter()
            .find(|c| c["id"] == "A01")
            .expect("A01");
        assert!(a01.get("base_wrong").is_none(), "no facts_forbid: {a01}");
    }

    /// 悪化の判定: 誤りありが増え、両側の p が 0.05 未満なら悪化。起点に無い事例が新しい版に無ければ比べない。
    ///
    /// verifies: 09 §5.3 (誤った事実の率の判定: 誤りありの事例の数が起点以下か、両側の p が 0.05 以上)
    #[test]
    fn more_wrong_facts_with_a_small_p_is_worse() {
        let ok = |id: &str| (id.to_owned(), case("fact", true, Some(true), &[]));
        let bad = |id: &str| {
            (
                id.to_owned(),
                case(
                    "fact",
                    true,
                    Some(false),
                    &["self/residence=大阪 (Live, Current)"],
                ),
            )
        };
        let ids: Vec<String> = (0..8).map(|i| format!("F{i:02}")).collect();
        let base = Results {
            cases: ids.iter().map(|i| ok(i)).collect(),
            cases_file: None,
        };
        let new = Results {
            cases: ids.iter().map(|i| bad(i)).collect(),
            cases_file: None,
        };
        let file: BTreeMap<String, Vec<String>> = ids
            .iter()
            .map(|i| (i.clone(), vec!["self/residence=大阪".to_owned()]))
            .collect();
        let v = compare_results(&base, &new, &file).expect("compared");
        assert_eq!(v["wrong_facts"]["new_wrong"], 8);
        assert!(v["wrong_facts"]["p_two_sided"].as_f64().expect("p") < 0.05);
        assert_eq!(v["wrong_facts"]["not_worse"], false);
        assert_eq!(v["facts_correct"]["not_worse"], false);
        // 新しい版に無い事例があれば比べない。
        let short = Results {
            cases: ids.iter().take(7).map(|i| ok(i)).collect(),
            cases_file: None,
        };
        assert!(compare_results(&base, &short, &file).is_err());
    }

    /// 事例のファイルから `facts_forbid` を読む (リポジトリの事例)。
    #[test]
    fn forbid_pairs_are_read_from_the_case_file() {
        // 実行時の値を先に使う (CI の no-network は、試験を別の利用者で写しの中から走らせ、ビルド時の場所を
        // 読めない)。
        let manifest = std::env::var_os("CARGO_MANIFEST_DIR")
            .map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")), PathBuf::from);
        let root = manifest.parent().expect("the workspace root");
        let f = forbid_from_cases(root, "tests/facts/recall-v0.3.toml").expect("the cases");
        assert_eq!(f["F23"], ["self/residence=名古屋"]);
        assert!(f.values().filter(|v| !v.is_empty()).count() >= 20);
    }
}
