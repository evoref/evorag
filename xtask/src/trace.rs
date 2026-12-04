//! `cargo xtask trace [--version X.Y]`: 受入基準 (AC) と、試験・手順の突き合わせ (NFR-702、OQ-19)。
//!
//! - 要件の表 (`docs/01-requirements.md`) から、版 `X.Y` で Must の要件の AC を求める。FR は
//!   「優先度 / 版」の列の `Must / vX.Y` を、NFR は「版」の列のいちばん早い版を見る。
//! - 版の範囲の上限 (01 §1.3 の「版の範囲」、11 §2): 要件の `Must / vA.B〜vC.D` と、AC の判定の欄の頭の
//!   `(〜vC.D)` (と `(vA.B〜vC.D)`) を読み、`X.Y` が上限より後なら、その要件のすべての AC か、その AC を
//!   判定しない。誤りにせず、上限を過ぎた数として別に示す。上限を過ぎた AC の対応表の `tests` が見つから
//!   なくても誤りにしない (上限を過ぎた要件と AC を判定する試験は、その版で消してよいため)。
//! - コード (`crates/`・`bins/`・`xtask/`) の `verifies:` に名前のある AC を「試験で判定する」とみなす。
//! - `tests/ac-checklist.toml` の `status = "manual"`・`"review"` の AC を「手順で判定する」とみなす。
//!   `status = "later"` は、その AC が後の版の範囲 (`note` に理由) であることを示し、数えない。
//! - 次のどれかがあれば失敗にする: どれにも当たらない AC、要件の表に無い AC を指す `verifies:`、
//!   対応表の `tests` に書いた試験の関数が見つからないもの。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// 版 (`(major, minor)`)。
type Version = (u32, u32);

/// 要件か AC の、ある版での扱い。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    /// まだ Must でない (後の版の範囲か、Must でない)。
    NotYet,
    /// その版の Must。
    Must,
    /// 上限の版を過ぎて、判定しない (01 §1.3 の「版の範囲」)。
    Ended,
}

/// `v0.3` の `0.3` の部分 (頭の `v` の後) を読み、版と読んだバイト数を返す。
fn version_after_v(s: &str) -> Option<(Version, usize)> {
    let end = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let mut parts = s[..end].split('.');
    match (
        parts.next().map(str::parse::<u32>),
        parts.next().map(str::parse::<u32>),
    ) {
        (Some(Ok(major)), Some(Ok(minor))) => Some(((major, minor), end)),
        _ => None,
    }
}

/// 文字列の中の版と、その直後に `〜vC.D` があれば上限の版。`v0.3〜v0.4` → `((0, 3), Some((0, 4)))`。
fn version_ranges(s: &str) -> Vec<(Version, Option<Version>)> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i + 1 < b.len() {
        if b[i] == b'v' && b[i + 1].is_ascii_digit() {
            let Some((from, n)) = version_after_v(&s[i + 1..]) else {
                i += 1;
                continue;
            };
            i += 1 + n;
            let until = s[i..]
                .strip_prefix("〜v")
                .and_then(version_after_v)
                .map(|(v, m)| {
                    i += "〜v".len() + m;
                    v
                });
            out.push((from, until));
        } else {
            i += 1;
        }
    }
    out
}

/// 括弧 (`(…)`、入れ子を含む) の中を除く。括弧の中は注で、版の範囲に数えない (01 §1.3)。
fn without_notes(s: &str) -> String {
    let mut depth = 0usize;
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

/// 始まりの版と上限の版の組から、版 `want` での扱いを決める。どれかの組の範囲に入れば Must、入らないが
/// 始まりを過ぎた組があれば (すべて上限を過ぎた) Ended。
fn scope_of(ranges: &[(Version, Option<Version>)], want: Version) -> Scope {
    let started = ranges.iter().filter(|(from, _)| *from <= want);
    let mut ended = false;
    for (_, until) in started {
        match until {
            Some(u) if *u < want => ended = true,
            _ => return Scope::Must,
        }
    }
    if ended { Scope::Ended } else { Scope::NotYet }
}

/// 要件の表の 1 行から、版 `want` での扱いを決める。
fn scope_by(cells: &[&str], is_fr: bool, want: Version) -> Scope {
    if is_fr {
        // `Must / v0.2 / Must / v0.3 (事実)` のように、優先度と版の組が並ぶ。括弧の中は注なので見ない。
        // `Must / v0.3〜v0.4` は v0.4 までの Must (01 §1.3 の「版の範囲」)。
        let col = cells.get(3).copied().unwrap_or_default();
        let head = col.split('(').next().unwrap_or_default();
        let parts: Vec<&str> = head.split('/').map(str::trim).collect();
        let ranges: Vec<_> = parts
            .windows(2)
            .filter(|w| w[0] == "Must")
            .filter_map(|w| version_ranges(w[1]).first().copied())
            .collect();
        scope_of(&ranges, want)
    } else {
        // NFR は優先度の列が無く、節によって目標の列の有無が違う。要件の文より後の列の版 (括弧の中の注を除く)。
        let ranges: Vec<_> = cells
            .iter()
            .skip(3)
            .flat_map(|c| version_ranges(&without_notes(c)))
            .collect();
        scope_of(&ranges, want)
    }
}

/// AC の判定の欄の頭の `(〜vC.D)` か `(vA.B〜vC.D)` の上限の版。`(vA.B)` (上限の無いもの) は注で、`None`。
fn ac_until(judge: &str) -> Option<Version> {
    let rest = judge.strip_prefix('(')?;
    let (head, _) = rest.split_once(')')?;
    let (_, upper) = head.split_once('〜')?;
    let (v, n) = version_after_v(upper.trim().strip_prefix('v')?)?;
    upper.trim()[1 + n..].trim().is_empty().then_some(v)
}

/// 要件の表から読んだもの。
struct Requirements {
    /// 要件の ID → 版での扱い。
    reqs: BTreeMap<String, Scope>,
    /// AC の ID の一覧。
    acs: BTreeSet<String>,
    /// AC の ID → 判定の欄の頭の上限の版 (`(〜vC.D)`)。
    ac_until: BTreeMap<String, Version>,
}

impl Requirements {
    /// AC の、版 `want` での扱い。要件が Must でも、AC の上限を過ぎていれば Ended。
    fn ac_scope(&self, ac: &str, want: Version) -> Scope {
        let req = requirement_of(ac)
            .and_then(|r| self.reqs.get(&r).copied())
            .unwrap_or(Scope::NotYet);
        match (req, self.ac_until.get(ac)) {
            (Scope::Must, Some(u)) if *u < want => Scope::Ended,
            _ => req,
        }
    }
}

/// 要件の表から、要件の ID → 版 `want` での扱いと、AC の ID の一覧と上限を読む。
fn read_requirements(text: &str, want: Version) -> Requirements {
    let mut reqs = BTreeMap::new();
    let mut acs = BTreeSet::new();
    let mut until = BTreeMap::new();
    for line in text.lines() {
        let cells: Vec<&str> = line.split('|').map(str::trim).collect();
        let Some(id) = cells.get(1) else {
            continue;
        };
        if id.starts_with("AC-") {
            // `AC-FR-206-1 (= AC-NFR-303-1)` のような別名と、`AC-NFR-101〜104-1` のような範囲も読む。
            let ids: Vec<String> = ac_ids(id).into_iter().chain(ac_range(id)).collect();
            if let Some(u) = cells.get(2).and_then(|c| ac_until(c)) {
                for ac in &ids {
                    until.insert(ac.clone(), u);
                }
            }
            acs.extend(ids);
        } else if id.starts_with("FR-") || id.starts_with("NFR-") {
            reqs.insert(
                (*id).to_owned(),
                scope_by(&cells, id.starts_with("FR-"), want),
            );
        }
    }
    Requirements {
        reqs,
        acs,
        ac_until: until,
    }
}

/// `AC-NFR-101〜104-1` のような範囲を広げる。
fn ac_range(s: &str) -> Vec<String> {
    let Some(rest) = s.strip_prefix("AC-") else {
        return Vec::new();
    };
    let Some((kind, rest)) = rest.split_once('-') else {
        return Vec::new();
    };
    let Some((from, rest)) = rest.split_once('〜') else {
        return Vec::new();
    };
    let Some((to, n)) = rest.split_once('-') else {
        return Vec::new();
    };
    let n: String = n.chars().take_while(char::is_ascii_digit).collect();
    match (from.parse::<u32>(), to.parse::<u32>()) {
        (Ok(a), Ok(b)) if a <= b && !n.is_empty() => {
            (a..=b).map(|r| format!("AC-{kind}-{r}-{n}")).collect()
        }
        _ => Vec::new(),
    }
}

/// AC の ID から要件の ID (`AC-FR-212-1` → `FR-212`)。
fn requirement_of(ac: &str) -> Option<String> {
    let rest = ac.strip_prefix("AC-")?;
    let (req, _) = rest.rsplit_once('-')?;
    Some(req.to_owned())
}

/// 文字列の中の AC の ID を拾う。
fn ac_ids(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(i) = rest.find("AC-") {
        let tail = &rest[i..];
        let end = tail
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .unwrap_or(tail.len());
        let id = tail[..end].trim_end_matches('-');
        if id.split('-').count() == 4 {
            out.push(id.to_owned());
        }
        rest = &tail[end.max(3)..];
    }
    out
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        let name = e.file_name();
        if p.is_dir() {
            if name != "target" && name != "fixtures" {
                rust_files(&p, out);
            }
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// コードの `verifies:` に名前のある AC と、その場所。
fn verified(root: &Path) -> BTreeMap<String, Vec<String>> {
    let mut files = Vec::new();
    for d in ["crates", "bins", "xtask"] {
        rust_files(&root.join(d), &mut files);
    }
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for f in files {
        let Ok(text) = std::fs::read_to_string(&f) else {
            continue;
        };
        let rel = f
            .strip_prefix(root)
            .unwrap_or(&f)
            .to_string_lossy()
            .replace('\\', "/");
        let lines: Vec<&str> = text.lines().collect();
        for (n, line) in lines.iter().enumerate() {
            if let Some(i) = line.find("verifies:") {
                for id in verifies_ids(&line[i..], &lines[n + 1..]) {
                    out.entry(id).or_default().push(format!("{rel}:{}", n + 1));
                }
            }
        }
    }
    out
}

/// `verifies:` の行 (`first`、`verifies:` から後) と、それを折った続きの行 (`rest` の頭から、同じコメントの空でない
/// 行で、次の `verifies:` の前まで) に名前のある AC。長い `verifies:` を次の行へ折ると、後ろの行の AC を落として
/// いたため (2026-12-01)。
fn verifies_ids(first: &str, rest: &[&str]) -> Vec<String> {
    let mut ids = ac_ids(first);
    for next in rest {
        let t = next.trim_start();
        let Some(body) = t
            .strip_prefix("///")
            .or_else(|| t.strip_prefix("//!"))
            .or_else(|| t.strip_prefix("//"))
        else {
            break;
        };
        if body.trim().is_empty() || body.contains("verifies:") {
            break;
        }
        ids.extend(ac_ids(body));
    }
    ids
}

/// 対応表の 1 件。
struct Entry {
    status: String,
    tests: Vec<String>,
}

fn read_checklist(root: &Path) -> Result<BTreeMap<String, Entry>, String> {
    let path = root.join("tests").join("ac-checklist.toml");
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let doc: toml::Table =
        toml::from_str(&text).map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
    let mut out = BTreeMap::new();
    for item in doc
        .get("ac")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
    {
        let get = |k: &str| item.get(k).and_then(toml::Value::as_str).unwrap_or("");
        out.insert(
            get("id").to_owned(),
            Entry {
                status: get("status").to_owned(),
                tests: item
                    .get("tests")
                    .and_then(toml::Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|t| t.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default(),
            },
        );
    }
    Ok(out)
}

/// 対応表の `tests` の 1 件が見つかるか。`path::関数名` は関数を、`path` と `path#ジョブ` (CI の
/// 定義) はファイルを探す。
fn test_exists(root: &Path, t: &str) -> bool {
    let Some((file, func)) = t.rsplit_once("::") else {
        let file = t.split('#').next().unwrap_or(t);
        return root.join(file).exists();
    };
    std::fs::read_to_string(root.join(file)).is_ok_and(|text| text.contains(&format!("fn {func}(")))
}

fn parse_version(args: &[String]) -> Result<(u32, u32), String> {
    let v = match args {
        [] => "0.2",
        [flag, v] if flag == "--version" => v.as_str(),
        _ => return Err("usage: cargo xtask trace [--version X.Y]".into()),
    };
    let (a, b) = v
        .split_once('.')
        .ok_or_else(|| format!("bad version `{v}`"))?;
    Ok((
        a.parse().map_err(|_| format!("bad version `{v}`"))?,
        b.parse().map_err(|_| format!("bad version `{v}`"))?,
    ))
}

pub fn run(root: &Path, args: &[String]) -> Result<Vec<String>, String> {
    let want = parse_version(args)?;
    let path = root.join("docs").join("01-requirements.md");
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let table = read_requirements(&text, want);
    let acs = &table.acs;
    let code = verified(root);
    let list = read_checklist(root)?;
    let mut errors = Vec::new();
    for (id, places) in &code {
        if !acs.contains(id) {
            errors.push(format!("`verifies: {id}` names no AC ({})", places[0]));
        }
    }
    for (id, e) in &list {
        // 上限を過ぎた AC を判定する試験は消してよい (01 §1.3 の「版の範囲」)。
        if table.ac_scope(id, want) == Scope::Ended {
            continue;
        }
        for t in &e.tests {
            if !test_exists(root, t) {
                errors.push(format!(
                    "{id}: the test `{t}` in tests/ac-checklist.toml is not found"
                ));
            }
        }
    }
    // 対応表の `status = "test"` で、書いた試験がすべて見つかるもの (CI のジョブで判定するものを含む)。
    let listed = |ac: &str| {
        list.get(ac).is_some_and(|e| {
            e.status == "test"
                && !e.tests.is_empty()
                && e.tests.iter().all(|t| test_exists(root, t))
        })
    };
    let (mut by_test, mut by_steps, mut later, mut ended) = (0, 0, 0, 0);
    for ac in acs {
        match table.ac_scope(ac, want) {
            Scope::NotYet => continue,
            Scope::Ended => {
                ended += 1;
                continue;
            }
            Scope::Must => {}
        }
        let status = list.get(ac).map(|e| e.status.as_str()).unwrap_or("");
        if status == "later" {
            later += 1;
        } else if code.contains_key(ac) || listed(ac) {
            by_test += 1;
        } else if matches!(status, "manual" | "review") {
            by_steps += 1;
        } else {
            errors.push(format!(
                "{ac}: no test (`verifies:`) and no manual or review steps in tests/ac-checklist.toml"
            ));
        }
    }
    println!(
        "v{}.{}: {} Must ACs judged by tests, {} by manual or review steps, {} left for later versions, {} past their last version",
        want.0, want.1, by_test, by_steps, later, ended
    );
    Ok(errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// verifies: AC-NFR-702-2 (要件の表から版までの Must の AC を求める)
    #[test]
    fn must_versions_are_read_from_the_priority_column() {
        let must_by =
            |cells: &[&str], is_fr: bool, want| scope_by(cells, is_fr, want) == Scope::Must;
        let fr = |col: &str| {
            let line = format!("| FR-1 | x | {col} | T | 05 |");
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            must_by(&cells, true, (0, 2))
        };
        assert!(fr("Must / v0.2"));
        assert!(fr(
            "Must / v0.1 (`--deep` は Should。v0.2 に繰り越し、08 §6)"
        ));
        assert!(fr("Must / v0.2 / Must / v0.3 (事実)"));
        assert!(!fr("Should / v0.1 (v0.2 に繰り越し)"));
        assert!(!fr("Must / v0.3"));
        let nfr = |col: &str| {
            let line = format!("| NFR-1 | x | 目標 | {col} | B |");
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            must_by(&cells, false, (0, 2))
        };
        assert!(nfr("v0.1 / v0.2"));
        assert!(nfr("v0.2 (確定、OQ-07)"));
        // 目標の列の無い節。
        let line = "| NFR-402 | Linux で動く | v0.2 (確定、OQ-07) | M |";
        let cells: Vec<&str> = line.split('|').map(str::trim).collect();
        assert!(must_by(&cells, false, (0, 2)));
        assert!(!nfr("v0.5"));
    }

    /// 要件の `Must / vA.B〜vC.D` の上限を過ぎた版では、その要件を判定しない (誤りにもしない)。
    ///
    /// verifies: AC-NFR-702-2 (版の範囲の上限、01 §1.3、11 §2)
    #[test]
    fn a_requirement_past_its_last_version_is_not_judged() {
        let fr = |col: &str, want| {
            let line = format!("| FR-1 | x | {col} | T | 04 §5 |");
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            scope_by(&cells, true, want)
        };
        let col = "Must / v0.3〜v0.4 (v0.5 で FR-312〜FR-315 に置き換え)";
        assert_eq!(fr(col, (0, 2)), Scope::NotYet);
        assert_eq!(fr(col, (0, 3)), Scope::Must);
        assert_eq!(fr(col, (0, 4)), Scope::Must);
        assert_eq!(fr(col, (0, 5)), Scope::Ended);
        // 括弧の中の `〜` は注で、上限ではない。
        let col = "Should / v0.1 / Must / v0.5 (v0.1〜v0.3 の Should を繰り越した、08 §6)";
        assert_eq!(fr(col, (0, 4)), Scope::NotYet);
        assert_eq!(fr(col, (0, 9)), Scope::Must);
        // 上限のある組の後に、上限の無い組が続けば、その版からまた Must。
        let col = "Must / v0.3〜v0.4 / Must / v0.6";
        assert_eq!(fr(col, (0, 5)), Scope::Ended);
        assert_eq!(fr(col, (0, 6)), Scope::Must);
        let nfr = |col: &str, want| {
            let line = format!("| NFR-1 | x | 目標 | {col} | T |");
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            scope_by(&cells, false, want)
        };
        assert_eq!(nfr("v0.1〜v0.4", (0, 4)), Scope::Must);
        assert_eq!(nfr("v0.1〜v0.4", (0, 5)), Scope::Ended);
        assert_eq!(
            nfr("v0.1〜v0.4 / v0.6 (新しい置き場所)", (0, 5)),
            Scope::Ended
        );
        assert_eq!(nfr("v0.1 (v0.1〜v0.7 は注)", (0, 9)), Scope::Must);
    }

    /// AC の判定の欄の頭の `(〜vC.D)` の上限を過ぎた版では、その AC だけを判定しない。`(vA.B)` は注。
    ///
    /// verifies: AC-NFR-702-2 (版の範囲の上限、01 §1.3、11 §2)
    #[test]
    fn an_ac_past_its_last_version_is_not_judged() {
        assert_eq!(ac_until("(〜v0.4) 単値・多値の置き換え"), Some((0, 4)));
        assert_eq!(ac_until("(v0.3〜v0.4) 同上"), Some((0, 4)));
        assert_eq!(ac_until("(v0.2) 上限の無い注"), None);
        assert_eq!(ac_until("値が事実にならない (〜v0.4)"), None);
        assert_eq!(ac_until("(OQ-57 の 5) 頭の括弧に版の範囲が無い"), None);
        let text = "\
| ID | 要件 | 優先度 / 版 | 検証 | 正本 |
|---|---|---|---|---|
| FR-304 | 抽出 | Must / v0.3〜v0.4 (v0.5 で置き換え) | T | 04 §5 |
| FR-305 | 置き換え | Must / v0.3 | T | 04 §5 |

| AC | 内容 |
|---|---|
| AC-FR-304-1 | 応答の中の値から事実ができない |
| AC-FR-305-1 | (〜v0.4) 回帰ケースが全件通る。v0.5 の根では AC-FR-305-3 で判定する |
| AC-FR-305-2 | (v0.3) 上限の無い注 |
| AC-FR-305-3 | 単位で回帰ケースが全件通る |
";
        let at = |want| {
            let t = read_requirements(text, want);
            ["AC-FR-304-1", "AC-FR-305-1", "AC-FR-305-2", "AC-FR-305-3"]
                .map(|ac| t.ac_scope(ac, want))
        };
        use Scope::{Ended, Must, NotYet};
        assert_eq!(at((0, 2)), [NotYet, NotYet, NotYet, NotYet]);
        assert_eq!(at((0, 4)), [Must, Must, Must, Must]);
        assert_eq!(at((0, 5)), [Ended, Ended, Must, Must]);
    }

    /// 上限を過ぎた AC は、試験が無くても、対応表の `tests` の試験が消えていても誤りにならない。上限の
    /// 内の版では、今までどおり誤りになる。
    ///
    /// verifies: AC-NFR-702-2 (版の範囲の上限、11 §2)
    #[test]
    fn tests_of_an_ac_past_its_last_version_may_be_removed() {
        let root = std::env::temp_dir().join(format!("evorag-trace-until-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["docs", "tests", "crates/x/tests"] {
            std::fs::create_dir_all(root.join(d)).expect("make the folders");
        }
        std::fs::write(
            root.join("docs/01-requirements.md"),
            "\
| ID | 要件 | 優先度 / 版 | 検証 | 正本 |
|---|---|---|---|---|
| FR-304 | 抽出 | Must / v0.3〜v0.4 | T | 04 §5 |
| FR-305 | 置き換え | Must / v0.3 | T | 04 §5 |

| AC | 内容 |
|---|---|
| AC-FR-304-1 | 応答の中の値から事実ができない |
| AC-FR-305-1 | (〜v0.4) 回帰ケースが全件通る |
| AC-FR-305-3 | 単位で回帰ケースが全件通る |
",
        )
        .expect("write the requirements");
        std::fs::write(
            root.join("tests/ac-checklist.toml"),
            "\
[[ac]]
id = \"AC-FR-305-1\"
status = \"test\"
tests = [\"crates/x/tests/old.rs::cases_hold\"]
",
        )
        .expect("write the checklist");
        std::fs::write(
            root.join("crates/x/tests/new.rs"),
            // `verifies` の後の `:` を `\u{3a}` で書くのは、この行を trace 自身が `verifies:` と読まないため。
            "/// verifies\u{3a} AC-FR-305-3\n#[test]\nfn unit_cases_hold() {}\n",
        )
        .expect("write a test");
        let errors = |v: &str| run(&root, &["--version".to_owned(), v.to_owned()]).expect("run");
        // v0.5 では、FR-304 の AC と AC-FR-305-1 は判定せず、消えた試験も誤りにしない。
        assert_eq!(errors("0.5"), Vec::<String>::new());
        // v0.4 では、どちらも判定するので、試験が無いことと消えた試験が誤りになる。
        let at_04 = errors("0.4");
        assert!(
            at_04.iter().any(|e| e.starts_with("AC-FR-304-1: no test")),
            "{at_04:?}"
        );
        assert!(
            at_04
                .iter()
                .any(|e| e.contains("old.rs::cases_hold") && e.contains("not found")),
            "{at_04:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ac_ids_are_picked_from_a_verifies_line() {
        assert_eq!(
            ac_ids("verifies: AC-FR-402-1 (v0.2: …), AC-FR-416-1, AC-NFR-307-2"),
            ["AC-FR-402-1", "AC-FR-416-1", "AC-NFR-307-2"]
        );
        assert_eq!(requirement_of("AC-NFR-307-2").as_deref(), Some("NFR-307"));
        assert_eq!(
            ac_range("AC-NFR-101〜104-1"),
            [
                "AC-NFR-101-1",
                "AC-NFR-102-1",
                "AC-NFR-103-1",
                "AC-NFR-104-1"
            ]
        );
    }

    /// 折った `verifies:` の続きの行の AC も拾い、空のコメントの行・コメントでない行・次の `verifies:` で止まる。
    ///
    /// verifies: AC-NFR-702-2 (コードの verifies: と AC を突き合わせる)
    #[test]
    fn folded_verifies_lines_are_read_until_the_comment_ends() {
        let rest = [
            "    /// (続き) AC-FR-315-2 (指紋)",
            "    /// AC-FR-421-1",
            "    ///",
            "    /// AC-FR-999-1 (段落の外)",
        ];
        assert_eq!(
            verifies_ids("verifies: AC-FR-315-1,", &rest),
            ["AC-FR-315-1", "AC-FR-315-2", "AC-FR-421-1"]
        );
        let code = ["    #[test]", "    /// AC-FR-999-1"];
        assert_eq!(
            verifies_ids("verifies: AC-FR-101-1", &code),
            ["AC-FR-101-1"]
        );
        let next = ["    /// verifies: AC-FR-102-1"];
        assert_eq!(
            verifies_ids("verifies: AC-FR-101-1", &next),
            ["AC-FR-101-1"]
        );
    }
}
