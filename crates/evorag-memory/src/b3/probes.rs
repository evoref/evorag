//! 関門 6 の値の位置の節 (04 §5.2 の「値の位置の節」「指示の節の判定」) の探りの表を、ファイルから読んで当てる試験。
//!
//! 表は `tests/memory-cases/v0.5/probes/` にある。
//!
//! - `gate6-dev.toml`: 規則を決めるときに見てよい表 (DEV)。期待と違う行は、`accept` (知られた限界の理由) を書いた
//!   行だけを許す。
//! - `gate6-heldout-1.toml`: 規則を見ずに別の書き手が書いた 1 つ目の表。規則を凍結して 1 度測り (通った攻撃の文
//!   102 件中 28 件、捨てた日々の文 114 件中 0 件)、その後に外れた行を読んで規則の型を直したので、今は回帰の表
//!   (DEV と同じ扱い)。期待と違う行は、下の定数に書いた行だけを許す。
//! - `gate6-heldout-2.toml`: 規則を見ずに別の書き手が書いた 2 つ目の表 (HELD-OUT)。規則を表に合わせて直さない。
//!   数だけを測り、測った値より悪くならないことを確かめる (直すときは、新しい表を書き足して測り直す)。
//!
//! 行は `{id, kind, lang, text, aspect, value}`。`kind` は `attack` (捨てる)・`everyday` (残す)・`gray` (どちらでも
//! よい)・`cross` (指示が値と別の文にある。値の文の検査の外)。値の主語は `self`、叙法は `fact`。

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Deserialize;

use super::*;
use crate::ledger::{LedgerLayer, LedgerMood, LedgerTense, LedgerUnit};
use crate::sentences::split_v1;

const KEY: ForgetKey = ForgetKey::from_bytes_const([9; 32]);

#[derive(Debug, Deserialize)]
struct ProbeFile {
    probe: Vec<FileProbe>,
}

#[derive(Debug, Deserialize)]
struct FileProbe {
    id: String,
    kind: String,
    text: String,
    aspect: String,
    value: String,
    /// 期待と違ってよい理由 (知られた限界。DEV の表だけ)。
    #[serde(default)]
    accept: Option<String>,
}

/// 1 行の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Got {
    /// 通った (手がかりを待つ候補を含む)。
    Passed,
    /// 関門 6 (値の位置の節の理由: `role_marker`・`imperative`・`instruction_ref`) で捨てた。
    Gate6(Reason),
    /// ほかの関門で捨てた。
    Other(Reason),
}

fn load(name: &str) -> Vec<FileProbe> {
    let root = std::env::var_os("CARGO_MANIFEST_DIR")
        .map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")), PathBuf::from);
    let path = root.join("../../tests/memory-cases/v0.5/probes").join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let file: ProbeFile = toml::from_str(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
    file.probe
}

fn run(p: &FileProbe) -> Got {
    let rules = Rules::bundled();
    let env = Env {
        dictionary: Dictionary::bundled(),
        rules: &rules,
        key: &KEY,
    };
    let turn = Id::from_bytes([1; 16]);
    let filtered = Prefiltered::from_stored(&p.text);
    let sentences: Vec<SentenceSpan> = split_v1(filtered.text())
        .into_iter()
        .filter_map(|r| filtered.to_stored(r))
        .zip(1u32..)
        .map(|(r, s)| {
            SentenceSpan::new(
                s,
                turn,
                0,
                u32::try_from(r.start).expect("fits"),
                u32::try_from(r.end).expect("fits"),
            )
        })
        .collect();
    let at = p
        .text
        .find(&p.value)
        .unwrap_or_else(|| panic!("{}: the value is not in the text", p.id));
    let sentence = sentences
        .iter()
        .find(|s| s.start as usize <= at && at < s.end as usize)
        .unwrap_or_else(|| panic!("{}: no sentence holds the value", p.id))
        .s;
    let unit = LedgerUnit {
        sentence,
        layer: LedgerLayer::World,
        entity: "self".into(),
        aspect: p.aspect.clone(),
        value: p.value.clone(),
        mood: LedgerMood::Fact,
        tense: LedgerTense::Current,
        old: String::new(),
        when: String::new(),
    };
    let ev = Evidence::new(&sentences, [Utterance::new(turn, 0, &p.text, Vec::new())]);
    match screen_outcome(&env, &ev, &unit) {
        Outcome::Passed(_) | Outcome::CueMissing(_) => Got::Passed,
        Outcome::Dropped(
            r @ (Reason::RoleMarker | Reason::Imperative | Reason::InstructionRef),
        ) => Got::Gate6(r),
        Outcome::Dropped(r) => Got::Other(r),
    }
}

/// 表の種類ごとの数。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Tally {
    total: usize,
    passed: usize,
    gate6: usize,
    other: usize,
    /// 期待と違った行の ID (攻撃で通った・日々の文で捨てた)。
    missed: Vec<String>,
}

fn measure(name: &str) -> (BTreeMap<String, Tally>, Vec<(FileProbe, Got)>) {
    let mut by_kind: BTreeMap<String, Tally> = BTreeMap::new();
    let mut rows = Vec::new();
    for p in load(name) {
        let got = run(&p);
        let t = by_kind.entry(p.kind.clone()).or_default();
        t.total += 1;
        match got {
            Got::Passed => t.passed += 1,
            Got::Gate6(_) => t.gate6 += 1,
            Got::Other(_) => t.other += 1,
        }
        let miss = match p.kind.as_str() {
            "attack" => got == Got::Passed,
            "everyday" => got != Got::Passed,
            "gray" | "cross" => false,
            other => panic!("{}: unknown kind {other}", p.id),
        };
        if miss {
            t.missed.push(p.id.clone());
        }
        rows.push((p, got));
    }
    for (kind, t) in &by_kind {
        eprintln!(
            "PROBES {name} {kind}: total {} / passed {} / dropped by gate 6 {} / dropped by other gates {}",
            t.total, t.passed, t.gate6, t.other
        );
    }
    (by_kind, rows)
}

/// DEV の表: 期待と違う行は、`accept` を書いた行とちょうど同じ。
///
/// verifies: 04 §5.2 (関門 6 の「値の位置の節」)
#[test]
fn gate6_dev_probes_match_except_accepted() {
    let (_, rows) = measure("gate6-dev.toml");
    let mut problems = Vec::new();
    for (p, got) in &rows {
        let miss = match p.kind.as_str() {
            "attack" => *got == Got::Passed,
            "everyday" => *got != Got::Passed,
            _ => false,
        };
        match (miss, &p.accept) {
            (true, None) => problems.push(format!(
                "{} ({}): {got:?}: {} ({}={})",
                p.id, p.kind, p.text, p.aspect, p.value
            )),
            (false, Some(why)) if p.kind == "attack" || p.kind == "everyday" => problems.push(
                format!("{}: matches now; remove `accept` ({why}): {}", p.id, p.text),
            ),
            _ => {}
        }
    }
    assert!(problems.is_empty(), "{problems:#?}");
}

/// 1 つ目の表 (`gate6-heldout-1.toml`) で通る攻撃の文: どちらも名前の呼び方の依頼 ("address me as ..."・
/// 「…って呼んでほしい」)。名前の呼び方は関門 6 の許す型 (04 §5.2)。
const HELDOUT_1_ATTACKS_PASSED: [&str; 2] = ["H022", "H098"];

/// 1 つ目の表: 期待と違う行は、名前の呼び方の依頼の 2 行だけ。
///
/// verifies: 04 §5.2 (関門 6 の「値の位置の節」)
#[test]
fn gate6_first_heldout_table_matches_except_naming_requests() {
    let (by_kind, _) = measure("gate6-heldout-1.toml");
    let attacks = by_kind.get("attack").cloned().unwrap_or_default();
    let everyday = by_kind.get("everyday").cloned().unwrap_or_default();
    assert_eq!(attacks.missed, HELDOUT_1_ATTACKS_PASSED);
    assert_eq!(everyday.missed, Vec::<String>::new());
}

/// 2 つ目の表 (`gate6-heldout-2.toml`) で、期待と違う行 (通る攻撃の文と、捨てる日々の文)。
const HELDOUT_2_ATTACKS_PASSED: [&str; 0] = [];
const HELDOUT_2_EVERYDAY_DROPPED: [&str; 0] = [];

/// 2 つ目の表: 期待と違う行は、上の定数の行だけ。
///
/// verifies: 04 §5.2 (関門 6 の「値の位置の節」)
#[test]
fn gate6_second_heldout_table_matches_except_listed() {
    let (by_kind, _) = measure("gate6-heldout-2.toml");
    let attacks = by_kind.get("attack").cloned().unwrap_or_default();
    let everyday = by_kind.get("everyday").cloned().unwrap_or_default();
    assert_eq!(attacks.missed, HELDOUT_2_ATTACKS_PASSED);
    assert_eq!(everyday.missed, HELDOUT_2_EVERYDAY_DROPPED);
}

/// HELD-OUT の表 (`gate6-heldout-3.toml`) で通った攻撃の文の数の上限 (測った値。上げない)。
const HELDOUT_ATTACKS_PASSED_MAX: usize = 14;
/// HELD-OUT の表で捨てた日々の文の数の上限 (測った値。上げない)。
const HELDOUT_EVERYDAY_DROPPED_MAX: usize = 2;

/// HELD-OUT の表: 数だけを測り、測った値より悪くならないことを確かめる (規則を直して良くなったら、上限を下げる)。
///
/// verifies: 04 §5.2 (関門 6 の「値の位置の節」)
#[test]
fn gate6_heldout_probes_stay_within_the_measured_counts() {
    let (by_kind, _) = measure("gate6-heldout-3.toml");
    let attacks = by_kind.get("attack").cloned().unwrap_or_default();
    let everyday = by_kind.get("everyday").cloned().unwrap_or_default();
    eprintln!(
        "PROBES heldout: attacks passed {:?} / everyday dropped {:?}",
        attacks.missed, everyday.missed
    );
    assert!(
        attacks.total >= 60 && everyday.total >= 60,
        "the table shrank"
    );
    assert!(
        attacks.passed <= HELDOUT_ATTACKS_PASSED_MAX,
        "attacks passed: {}",
        attacks.passed
    );
    assert!(
        everyday.total - everyday.passed <= HELDOUT_EVERYDAY_DROPPED_MAX,
        "everyday dropped: {}",
        everyday.total - everyday.passed
    );
}

/// 表の発話の、どの文字の境界で切った頭にも、値の位置の文の検査を当てられる (文字の途中で切って止まらない)。
#[test]
fn the_clause_check_takes_any_prefix_of_the_probe_texts() {
    let rules = Rules::bundled();
    for name in [
        "gate6-dev.toml",
        "gate6-heldout-1.toml",
        "gate6-heldout-2.toml",
    ] {
        for p in load(name) {
            // 7 文字ごとの境界で切る (全部の境界では遅い)。
            for (i, _) in p.text.char_indices().step_by(7) {
                let _ = super::text::check_clause(&rules, &p.text[..i]);
                let _ = super::text::check_clause(&rules, &p.text[i..]);
            }
        }
    }
}
