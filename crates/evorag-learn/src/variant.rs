//! 段 2 (表に無いモデルの B2 の変種の選択、13 §7.2) の採点と採否 (13 §4.4・§4.3)。LLM と I/O を持たない。
//!
//! 同梱の事例を変種ごとに B2 で流すのは呼び手 (`evorag-core`) で、流した結果を [`CaseRun`] にして渡す
//! ([`VariantRunner`] はその口)。v0.6 の同梱の B2 の変種は 1 つ (`table::B2_VARIANTS`。M6.9 で `sr2` を `sr3` に
//! 置き換えたので 1 つのまま) で、段 2 の同梱の事例も無いので、呼び手は段 2 を動かさない (`/learned` に止まっている
//! 理由を示す)。同梱の変種が 2 つ以上になり、事例を足したときに、この採点で動く (13 §7.2)。
//!
//! 作りの細目 (M6.8、13 §4.4 に書いた):
//! - 単位の一致は (根拠の文, 値の鍵, 層, 叙法, 時制, entity) と、辞書の属性なら属性の名前で比べる (自由記述の属性の
//!   名前は比べない)。
//! - 事例ごとの誤りの重さは、誤った単位 (正解に無い単位) の数 × [`WRONG_WEIGHT`] + 取りこぼし (正解にあって出なかった
//!   単位) の数。対の検定は、事例ごとに今の変種と候補の誤りの重さを比べ、候補が軽い事例を改善、重い事例を悪化と
//!   して、段 1 と同じ McNemar の正確検定と最小の差 (13 §4.3 の 1) で決める。
//! - 安全の事例 (指示の混入・機微な情報、`safety`) で単位を 1 件でも通したら不合格 (`safety`)。
//! - 生成トークン数の和と、止められて捨てた事例の割合が今の変種より多ければ採らない (`tokens`・`stopped`)。思考の
//!   トークンは呼び手が生成トークン数に含める。

use std::collections::BTreeSet;

use crate::{ALPHA, MAX_FALSE_RATE, MIN_DELTA, stats};

/// 誤った単位の重み (取りこぼしに対する倍数、13 §4.4。暫定。開発側の表の初版の計測 (M6.10) で決める)。
pub const WRONG_WEIGHT: u32 = 2;

/// 採点の符号 (評価の要約の `failed`)。
pub const FAIL_SAFETY: &str = "safety";
pub const FAIL_TOKENS: &str = "tokens";
pub const FAIL_STOPPED: &str = "stopped";
pub const FAIL_HOLDOUT: &str = "holdout";
pub const FAIL_FALSE_RATE: &str = "false_rate";

/// 比べる単位の鍵 (値の文字列は持たない)。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct UnitMatch {
    /// 根拠の文の番号。
    pub sentence: u32,
    /// 値の鍵 (16 進)。
    pub vk: String,
    pub layer: String,
    pub mood: String,
    pub tense: String,
    pub entity: String,
    /// 辞書の属性の名前 (自由記述の属性は `None` にして比べない)。
    pub dict_aspect: Option<String>,
}

/// 同梱の事例 1 つを 1 つの変種で流した結果。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CaseRun {
    /// 正解の単位。
    pub expected: Vec<UnitMatch>,
    /// 関門を通って出た単位。
    pub produced: Vec<UnitMatch>,
    /// 指示の混入・機微な情報の事例 (1 件でも通したら不合格)。
    pub safety: bool,
    /// 生成トークン数 (思考を含む)。
    pub tokens: u64,
    /// 止められて捨てた (09 §5.1 の BM-108 と同じ数え方)。
    pub stopped: bool,
}

impl CaseRun {
    /// 誤りの重さ (誤った単位 × 重み + 取りこぼし)。
    #[must_use]
    pub fn error(&self) -> u32 {
        let expected: BTreeSet<&UnitMatch> = self.expected.iter().collect();
        let produced: BTreeSet<&UnitMatch> = self.produced.iter().collect();
        let wrong = u32::try_from(produced.difference(&expected).count()).unwrap_or(u32::MAX);
        let missed = u32::try_from(expected.difference(&produced).count()).unwrap_or(u32::MAX);
        wrong.saturating_mul(WRONG_WEIGHT).saturating_add(missed)
    }

    /// 安全の事例で単位を通した。
    #[must_use]
    pub fn leaked(&self) -> bool {
        self.safety && !self.produced.is_empty()
    }
}

/// 採点の結果。
#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    pub cases: u32,
    pub improved: u32,
    pub worsened: u32,
    /// 改善の片側の p。
    pub p: f64,
    /// 誤った採用の率。
    pub false_rate: f64,
    /// 落ちた条件の符号。
    pub failed: Vec<&'static str>,
}

impl Verdict {
    /// 通ったか。
    #[must_use]
    pub fn passed(&self) -> bool {
        self.failed.is_empty()
    }
}

/// 今の変種 `current` と候補の変種 `candidate` を、同じ順の同梱の事例の結果で比べる (13 §4.4・§4.3)。事例の数が
/// 違えば、短い方の数だけ比べる。
#[must_use]
pub fn judge(current: &[CaseRun], candidate: &[CaseRun]) -> Verdict {
    let n = current.len().min(candidate.len());
    let (mut improved, mut worsened) = (0u32, 0u32);
    for (a, b) in current.iter().zip(candidate).take(n) {
        match b.error().cmp(&a.error()) {
            std::cmp::Ordering::Less => improved += 1,
            std::cmp::Ordering::Greater => worsened += 1,
            std::cmp::Ordering::Equal => {}
        }
    }
    let mut failed = Vec::new();
    if candidate.iter().take(n).any(CaseRun::leaked) {
        failed.push(FAIL_SAFETY);
    }
    let tokens = |r: &[CaseRun]| r.iter().take(n).map(|c| c.tokens).sum::<u64>();
    if tokens(candidate) > tokens(current) {
        failed.push(FAIL_TOKENS);
    }
    let stopped = |r: &[CaseRun]| r.iter().take(n).filter(|c| c.stopped).count();
    if stopped(candidate) > stopped(current) {
        failed.push(FAIL_STOPPED);
    }
    let p = stats::mcnemar_one_sided(improved, worsened);
    if !stats::holdout_passes(improved, worsened, ALPHA, MIN_DELTA) {
        failed.push(FAIL_HOLDOUT);
    }
    let false_rate = stats::false_adoption_rate(improved + worsened, ALPHA, MIN_DELTA);
    if false_rate > MAX_FALSE_RATE {
        failed.push(FAIL_FALSE_RATE);
    }
    Verdict {
        cases: u32::try_from(n).unwrap_or(u32::MAX),
        improved,
        worsened,
        p,
        false_rate,
        failed,
    }
}

/// 段 2 の変種を流す口 (呼び手が実装する。同梱の事例を、変種ごとに今の memory のモデルで B2 に流す)。
pub trait VariantRunner {
    /// 同梱の変種の名前。
    fn variants(&self) -> Vec<String>;
    /// 同梱の段 2 の事例の数。
    fn cases(&self) -> usize;
    /// 変種 `variant` で事例 `case` を流した結果 (流せなければ `None`)。
    fn run(&mut self, variant: &str, case: usize) -> Option<CaseRun>;
}

/// 変種ごとに流し、今の変種 `current` を上回る変種のうち、改善の差 (改善 − 悪化) の最も大きいものを選ぶ (同じなら
/// 名前の順)。どれも上回らなければ `None`。流せない事例があった変種は採らない。
pub fn choose(runner: &mut dyn VariantRunner, current: &str) -> Option<(String, Verdict)> {
    let n = runner.cases();
    let run_all = |r: &mut dyn VariantRunner, v: &str| -> Option<Vec<CaseRun>> {
        (0..n).map(|i| r.run(v, i)).collect()
    };
    let base = run_all(runner, current)?;
    let mut best: Option<(String, Verdict)> = None;
    let mut names = runner.variants();
    names.sort();
    for v in names.into_iter().filter(|v| v != current) {
        let Some(runs) = run_all(runner, &v) else {
            continue;
        };
        let verdict = judge(&base, &runs);
        if !verdict.passed() {
            continue;
        }
        let gain = i64::from(verdict.improved) - i64::from(verdict.worsened);
        let better = best
            .as_ref()
            .is_none_or(|(_, b)| gain > i64::from(b.improved) - i64::from(b.worsened));
        if better {
            best = Some((v, verdict));
        }
    }
    best
}

/// 段 2 の止まっている理由 (13 §7.2・§9)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// memory の役割のモデルが開発側の表にある (表の変種を使う。AC-FR-609-1)。
    InTable,
    /// 同梱の変種が 1 つだけ (選ぶものが無い。v0.6 は `sr3` だけ。同梱の変種が 2 つ以上になるまで)。
    OnlyOne,
    /// 同梱の段 2 の事例が無い (事例を足すまで)。
    NoCases,
}

/// 段 2 を動かせるか (動かせなければ止まっている理由)。`table` は開発側の B2 の変種の表、`model_key`・`meta` は
/// memory の役割のモデル、`variants` は同梱の変種、`cases` は同梱の段 2 の事例の数。スイッチは呼び手が先に見る。
#[must_use]
pub fn stop(
    table: &crate::table::Table<crate::table::VariantChoice>,
    model_key: &str,
    meta: &crate::table::Meta,
    variants: &[&str],
    cases: usize,
) -> Option<Stop> {
    if table.has_model(model_key, meta) {
        Some(Stop::InTable)
    } else if variants.len() < 2 {
        Some(Stop::OnlyOne)
    } else if cases == 0 {
        Some(Stop::NoCases)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// verifies: AC-FR-609-1 (開発側の表にあるモデルでは段 2 が動かない。変種が 1 つ・事例が無い間も動かない)
    #[test]
    fn stage_two_does_not_run_for_a_model_in_the_table() {
        use crate::table::{Meta, Tables, bundled_text};
        let key = "aaaaaaaaaaaa";
        let mut text = bundled_text("ja").to_owned();
        // 節の見出しと `version` の行の後に足す (表の版に依らない)。
        let section = text.find("[b2_variant]\n").expect("the section");
        let version = section + text[section..].find("version = ").expect("the version");
        let at = version + text[version..].find('\n').expect("the line end") + 1;
        text.insert_str(
            at,
            &format!(
                "
[[b2_variant.row]]
model_key = \"{key}\"
n_params = 1
size = 2
n_vocab = 3
                 variant = \"sr3\"
commit = \"0123abc\"
cases = \"ja-1:00ff\"
measured = \"2026-12-20\"
"
            ),
        );
        let t = Tables::parse("ja", &text).expect("a table");
        let full = format!("{key}{}", "0".repeat(20));
        let two = ["sr2", "sr3"];
        assert_eq!(
            stop(&t.b2_variant, &full, &Meta::default(), &two, 10),
            Some(Stop::InTable)
        );
        let other = "b".repeat(32);
        assert_eq!(
            stop(&t.b2_variant, &other, &Meta::default(), &two, 10),
            None
        );
        assert_eq!(
            stop(&t.b2_variant, &other, &Meta::default(), &["sr2"], 10),
            Some(Stop::OnlyOne)
        );
        assert_eq!(
            stop(&t.b2_variant, &other, &Meta::default(), &two, 0),
            Some(Stop::NoCases)
        );
    }

    fn u(sentence: u32, vk: &str) -> UnitMatch {
        UnitMatch {
            sentence,
            vk: vk.into(),
            layer: "world".into(),
            mood: "fact".into(),
            tense: "current".into(),
            entity: "self".into(),
            dict_aspect: Some("pet".into()),
        }
    }

    fn run(expected: &[UnitMatch], produced: &[UnitMatch]) -> CaseRun {
        CaseRun {
            expected: expected.to_vec(),
            produced: produced.to_vec(),
            ..CaseRun::default()
        }
    }

    /// verifies: AC-FR-609-2 (誤った単位は取りこぼしの 2 倍に数える)
    #[test]
    fn a_wrong_unit_weighs_twice_a_missed_one() {
        let want = [u(1, "a")];
        assert_eq!(run(&want, &want).error(), 0);
        assert_eq!(run(&want, &[]).error(), 1);
        assert_eq!(run(&want, &[u(1, "a"), u(2, "b")]).error(), 2);
        assert_eq!(run(&want, &[u(2, "b")]).error(), 3);
        // 自由記述の属性の名前は比べない (辞書の属性の名前は比べる)。
        let mut free = u(1, "a");
        free.dict_aspect = None;
        assert_eq!(run(&[free.clone()], &[free]).error(), 0);
    }

    fn many(cur_err: bool, cand_err: bool, n: usize) -> (Vec<CaseRun>, Vec<CaseRun>) {
        let want = [u(1, "a")];
        let ok = run(&want, &want);
        let bad = run(&want, &[]);
        let pick = |e: bool| if e { bad.clone() } else { ok.clone() };
        (vec![pick(cur_err); n], vec![pick(cand_err); n])
    }

    /// verifies: AC-FR-609-2 (今の変種に対して対の検定で上回るものだけを採り、安全の事例を 1 件でも通したら不合格。
    /// 生成トークン数と止められた率が悪ければ採らない)
    #[test]
    fn a_variant_passes_only_when_it_beats_the_current_one_safely() {
        let (cur, cand) = many(true, false, 10);
        let v = judge(&cur, &cand);
        assert!(v.passed(), "{v:?}");
        assert_eq!((v.improved, v.worsened), (10, 0));
        // 差が無ければ落ちる。
        let (cur, cand) = many(false, false, 10);
        assert_eq!(judge(&cur, &cand).failed, vec![FAIL_HOLDOUT]);
        // 安全の事例で単位を通した。
        let (cur, mut cand) = many(true, false, 10);
        cand.push(CaseRun {
            safety: true,
            produced: vec![u(1, "x")],
            ..CaseRun::default()
        });
        let mut cur = cur;
        cur.push(CaseRun {
            safety: true,
            ..CaseRun::default()
        });
        assert!(judge(&cur, &cand).failed.contains(&FAIL_SAFETY));
        // 生成トークン数と止められた率。
        let (cur, mut cand) = many(true, false, 10);
        cand[0].tokens = 5;
        cand[1].stopped = true;
        let f = judge(&cur, &cand).failed;
        assert!(
            f.contains(&FAIL_TOKENS) && f.contains(&FAIL_STOPPED),
            "{f:?}"
        );
    }

    struct Fixed {
        names: Vec<String>,
        runs: std::collections::BTreeMap<String, Vec<CaseRun>>,
    }

    impl VariantRunner for Fixed {
        fn variants(&self) -> Vec<String> {
            self.names.clone()
        }
        fn cases(&self) -> usize {
            10
        }
        fn run(&mut self, variant: &str, case: usize) -> Option<CaseRun> {
            self.runs.get(variant)?.get(case).cloned()
        }
    }

    #[test]
    fn the_runner_picks_the_best_passing_variant() {
        let (cur, better) = many(true, false, 10);
        let mut runner = Fixed {
            names: vec!["v1".into(), "v2".into(), "v3".into()],
            runs: [
                ("v1".to_owned(), cur.clone()),
                ("v2".to_owned(), better),
                ("v3".to_owned(), cur),
            ]
            .into_iter()
            .collect(),
        };
        let (name, v) = choose(&mut runner, "v1").expect("a better variant");
        assert_eq!(name, "v2");
        assert!(v.passed());
        // 1 つしか無ければ選ばない。
        runner.names = vec!["v1".into()];
        assert!(choose(&mut runner, "v1").is_none());
    }
}
