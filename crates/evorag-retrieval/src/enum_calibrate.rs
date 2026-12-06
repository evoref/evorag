//! 列挙用のしきい値の較正 (05 §3.7 の「列挙用のしきい値」、v0.6) と、列挙の前順位の語彙の並び (§3.9 の 3)。
//!
//! 本体に同梱した列挙の事例 (単位の本文の組と、件数・一覧の問い、プロンプトの言語ごと) で、単位の本文のリランクの
//! 値に当てるしきい値を求める。往復のしきい値とは目盛りが違うので別に求める。利用者の入力は要らず、埋め込みにも
//! 頼らない。
//!
//! 1. 問いごとに、事例の単位を項目の本文の語彙 (BM25) で並べた上位 [`PRERANK`] 件を候補にする (正しい組の単位は
//!    必ず含める)。
//! 2. 候補を、問いから件数・一覧の言い方を除いた問い ([`crate::window::without_count_words`]。応答の経路で単位を
//!    リランクする問いと同じ、05 §3.9 の 4) でリランクし、単位ごとの値と、正しい組の単位かを残す。
//! 3. しきい値の候補は、すべての値を昇順に並べた隣り合う異なる値の中点。「しきい値以上の単位の集合が正しい組と
//!    一致する問いの数」が最大の点を採る (同じなら高い点)。関係の無い問いでは、しきい値以上が 0 件なら一致。
//! 4. 合否は、一致が 6 割以上、かつ、しきい値以上で数えた単位のうち正しい組のものが 9 割以上。

use std::collections::HashSet;

use evorag_index::lex::Snapshot;
use evorag_llm::{LlmClient, LlmError};
use evorag_types::Id;
use serde::Deserialize;

use crate::normalize::units;

/// 列挙の事例の版。事例か採点の問いを変えたら上げる (記録した列挙用のしきい値を求め直すため)。
/// 2: 問いから件数・一覧の言い方を除いて採点する (05 §3.7 の「件数の言い方を除いた問いで採点する」)。
pub const ENUM_CASES_VERSION: u32 = 2;
/// 列挙の前順位で残してリランクに回す単位の数 (05 §3.9 の 3)。
pub const PRERANK: usize = 30;

/// 列挙の事例の名前 (`enum-ja-1` など)。記録の `cases` に残し、変わったら求め直す。
#[must_use]
pub fn enum_cases_id(lang: &str) -> String {
    format!("enum-{lang}-{ENUM_CASES_VERSION}")
}

/// 項目の本文の組 `entries` を、問い `query` に対するその場の語彙の値 (組の中での BM25、05 §3.9 の 3) で並べる。
/// 値の高い順で、同じ値は ID の大きい (新しい) 順。語が 1 つも当たらない項目は入れない。
#[must_use]
pub fn pool_lex_order(query: &str, entries: &[(Id, &str)]) -> Vec<Id> {
    if entries.is_empty() {
        return Vec::new();
    }
    let docs: Vec<_> = entries
        .iter()
        .map(|(id, text)| crate::doc_input(*id, Id::from_bytes([0; 16]), text))
        .collect();
    let snap = Snapshot::in_memory(&docs);
    let q = units(query);
    let terms: Vec<&str> = q.iter().map(|u| u.term.as_str()).collect();
    let mut scored: Vec<(Id, f64)> = snap
        .score(&terms, &|_| false)
        .into_iter()
        .filter(|(_, s)| *s > 0.0)
        .map(|(r, s)| (snap.doc(r).id, s))
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then(b.0.cmp(&a.0)));
    scored.into_iter().map(|(id, _)| id).collect()
}

#[derive(Deserialize)]
struct File {
    unit: Vec<UnitDef>,
    case: Vec<CaseDef>,
}

#[derive(Deserialize)]
struct UnitDef {
    id: String,
    text: String,
}

#[derive(Deserialize)]
struct CaseDef {
    category: String,
    #[serde(default)]
    gold: Vec<String>,
    query: String,
}

/// 問いの区分。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnumKind {
    /// 語の重なる問い。
    Easy,
    /// 言い方を変えた問い。
    Variant,
    /// 組の単位がどれも関係の無い問い。
    None,
}

struct Case {
    kind: EnumKind,
    /// 正しく数える単位の番号。
    gold: HashSet<usize>,
    query: String,
}

impl Case {
    /// 採点する問い (件数・一覧の言い方を除いたもの、05 §3.7)。
    fn unit_query(&self) -> String {
        crate::window::without_count_words(&self.query)
    }
}

/// 列挙の事例を読んだもの。
pub struct EnumBundled {
    lang: String,
    /// 単位の項目の本文。
    texts: Vec<String>,
    cases: Vec<Case>,
}

fn unit_id(n: usize) -> Id {
    Id::from_bytes((n as u128 + 1).to_be_bytes())
}

impl EnumBundled {
    /// プロンプトの言語の事例 (`ja`・`en`。ほかは `ja`)。
    ///
    /// # Panics
    /// 同梱の事例が読めないとき (試験で確かめる、作りの誤り)。
    #[must_use]
    pub fn load(lang: &str) -> Self {
        let (lang, text) = match lang {
            "en" => ("en", include_str!("../calibration/enum-en.toml")),
            _ => ("ja", include_str!("../calibration/enum-ja.toml")),
        };
        let file: File = toml::from_str(text).expect("the bundled enumeration cases parse");
        let index: std::collections::HashMap<&str, usize> = file
            .unit
            .iter()
            .enumerate()
            .map(|(i, u)| (u.id.as_str(), i))
            .collect();
        let cases = file
            .case
            .iter()
            .map(|c| Case {
                kind: match c.category.as_str() {
                    "easy" => EnumKind::Easy,
                    "variant" => EnumKind::Variant,
                    _ => EnumKind::None,
                },
                gold: c
                    .gold
                    .iter()
                    .filter_map(|g| index.get(g.as_str()).copied())
                    .collect(),
                query: c.query.clone(),
            })
            .collect();
        Self {
            lang: lang.to_owned(),
            texts: file.unit.into_iter().map(|u| u.text).collect(),
            cases,
        }
    }

    /// 事例の名前 (`enum-ja-1` など)。
    #[must_use]
    pub fn id(&self) -> String {
        enum_cases_id(&self.lang)
    }

    /// 問いの数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.cases.len()
    }

    /// 問いが無いか。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cases.is_empty()
    }

    /// 問いの候補の単位の番号 (語彙の上位 [`PRERANK`] 件。正しい組の単位は必ず含め、溢れた分は下位から外す)。
    fn candidates(&self, case: &Case) -> Vec<usize> {
        let entries: Vec<(Id, &str)> = self
            .texts
            .iter()
            .enumerate()
            .map(|(i, t)| (unit_id(i), t.as_str()))
            .collect();
        let mut out: Vec<usize> = pool_lex_order(&case.query, &entries)
            .into_iter()
            .map(|id| u128::from_be_bytes(*id.as_bytes()) as usize - 1)
            .take(PRERANK)
            .collect();
        let mut gold: Vec<usize> = case.gold.iter().copied().collect();
        gold.sort_unstable();
        for g in gold {
            if out.contains(&g) {
                continue;
            }
            // 正しい組でない最も下位の単位を外して入れる。
            if out.len() >= PRERANK
                && let Some(i) = out.iter().rposition(|x| !case.gold.contains(x))
            {
                out.remove(i);
            }
            out.push(g);
        }
        out
    }

    /// すべての問いをリランクする。`progress` は (済んだ数, 全体の数) で呼ぶ。
    ///
    /// # Errors
    /// リランクの要求が失敗したとき・値の数が合わないとき。
    pub async fn run(
        &self,
        rerank: &dyn LlmClient,
        progress: &mut (dyn FnMut(usize, usize) + Send),
    ) -> Result<Vec<EnumCaseResult>, LlmError> {
        let mut out = Vec::with_capacity(self.cases.len());
        for (i, case) in self.cases.iter().enumerate() {
            let cand = self.candidates(case);
            let mut scores: Vec<(bool, f32)> = Vec::new();
            if !cand.is_empty() {
                let docs: Vec<String> = cand.iter().map(|&u| self.texts[u].clone()).collect();
                let s = rerank.rerank(&case.unit_query(), &docs).await?;
                if s.len() != docs.len() {
                    return Err(LlmError::Protocol(format!(
                        "rerank returned {} scores for {} documents",
                        s.len(),
                        docs.len()
                    )));
                }
                scores = cand
                    .iter()
                    .zip(s)
                    .map(|(u, v)| (case.gold.contains(u), v))
                    .collect();
            }
            out.push(EnumCaseResult {
                kind: case.kind,
                gold: case.gold.len() as u32,
                scores,
            });
            progress(i + 1, self.cases.len());
        }
        Ok(out)
    }
}

/// 1 つの問いの結果。
#[derive(Debug, Clone, PartialEq)]
pub struct EnumCaseResult {
    pub kind: EnumKind,
    /// 正しく数える単位の数 (関係の無い問いは 0)。
    pub gold: u32,
    /// 候補の単位ごとの (正しい組の単位か, 生の値)。
    pub scores: Vec<(bool, f32)>,
}

/// 列挙用のしきい値の較正の結果。
#[derive(Debug, Clone, PartialEq)]
pub struct EnumCalibration {
    pub threshold: f64,
    /// しきい値以上の単位の集合が正しい組と一致した問いの数と、問いの数。
    pub agree: u32,
    pub n: u32,
    /// しきい値以上で数えた単位の数と、そのうち正しい組のもの。
    pub counted: u32,
    pub correct: u32,
    /// 関係の無い問いで 0 件だった数と、関係の無い問いの数。
    pub none_ok: u32,
    pub none_n: u32,
    pub passed: bool,
}

/// 問い 1 つが、しきい値 `t` で正しい組と一致するか。
fn agrees(r: &EnumCaseResult, t: f64) -> bool {
    let above = r.scores.iter().filter(|(_, v)| f64::from(*v) >= t);
    let (mut gold, mut other) = (0u32, 0u32);
    for (g, _) in above {
        if *g {
            gold += 1;
        } else {
            other += 1;
        }
    }
    other == 0 && gold == r.gold
}

/// 結果から列挙用のしきい値を求め、合否を決める (05 §3.7)。値が 2 つ未満なら `None`。
#[must_use]
pub fn calibrate_enum(results: &[EnumCaseResult]) -> Option<EnumCalibration> {
    let mut values: Vec<f64> = results
        .iter()
        .flat_map(|r| r.scores.iter().map(|(_, v)| f64::from(*v)))
        .filter(|v| v.is_finite())
        .collect();
    values.sort_by(f64::total_cmp);
    values.dedup();
    if values.len() < 2 {
        return None;
    }
    let mut best: Option<(u32, f64)> = None;
    for w in values.windows(2) {
        let t = (w[0] + w[1]) / 2.0;
        let agree = results.iter().filter(|r| agrees(r, t)).count() as u32;
        // 同じ数なら高い点 (点は昇順に見るので、等しくても置き換える)。
        if best.is_none_or(|(a, _)| agree >= a) {
            best = Some((agree, t));
        }
    }
    let (agree, threshold) = best?;
    let (mut counted, mut correct) = (0u32, 0u32);
    for r in results {
        for (g, v) in &r.scores {
            if f64::from(*v) >= threshold {
                counted += 1;
                if *g {
                    correct += 1;
                }
            }
        }
    }
    let none = |r: &&EnumCaseResult| r.kind == EnumKind::None;
    let none_n = results.iter().filter(none).count() as u32;
    let none_ok = results
        .iter()
        .filter(none)
        .filter(|r| agrees(r, threshold))
        .count() as u32;
    let n = results.len() as u32;
    // 一致 6 割以上、適合率 9 割以上 (数えた単位が無ければ落ちる)。
    let passed = n > 0 && agree * 5 >= n * 3 && counted > 0 && correct * 10 >= counted * 9;
    Some(EnumCalibration {
        threshold,
        agree,
        n,
        counted,
        correct,
        none_ok,
        none_n,
        passed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// verifies: 05 §3.7 (列挙の事例: 問い 20 件を言い方の重なる問いと変えた問いで半々、関係の無い問い 10 件)
    #[test]
    fn the_bundled_enumeration_cases_load_with_gold_sets() {
        for lang in ["ja", "en"] {
            let b = EnumBundled::load(lang);
            assert_eq!(b.len(), 30, "{lang}");
            assert_eq!(b.id(), format!("enum-{lang}-{ENUM_CASES_VERSION}"));
            let count = |k: EnumKind| b.cases.iter().filter(|c| c.kind == k).count();
            assert_eq!(
                (
                    count(EnumKind::Easy),
                    count(EnumKind::Variant),
                    count(EnumKind::None)
                ),
                (10, 10, 10),
                "{lang}"
            );
            for c in &b.cases {
                // 関係のある問いは正しい組を持ち (名前がすべて単位に当たる)、関係の無い問いは持たない。
                assert_eq!(c.gold.is_empty(), c.kind == EnumKind::None, "{}", c.query);
                let cand = b.candidates(c);
                assert!(cand.len() <= PRERANK);
                assert!(c.gold.iter().all(|g| cand.contains(g)), "{}", c.query);
            }
        }
    }

    /// 同梱の事例の問いは、件数・一覧の言い方を除いてから採点する。事例の版は 2。
    ///
    /// verifies: 05 §3.7 (件数の言い方を除いた問いで採点する・事例の版を上げる)
    #[tokio::test]
    async fn the_bundled_cases_are_scored_without_count_words() {
        assert_eq!(enum_cases_id("ja"), "enum-ja-2");
        assert_eq!(enum_cases_id("en"), "enum-en-2");
        let en = EnumBundled::load("en");
        let ja = EnumBundled::load("ja");
        let query = |b: &EnumBundled, q: &str| {
            b.cases
                .iter()
                .find(|c| c.query == q)
                .unwrap_or_else(|| panic!("{q}"))
                .unit_query()
        };
        assert_eq!(
            query(&en, "How many films did I watch?"),
            "films did I watch?"
        );
        assert_eq!(query(&en, "List all the books I read"), "books I read");
        assert_eq!(query(&ja, "映画を観たのは何回？"), "映画を観たのは？");
        assert_eq!(query(&ja, "読んだ本を全部教えて"), "読んだ本を教えて");
        for b in [&en, &ja] {
            for c in &b.cases {
                let q = c.unit_query();
                assert!(!q.is_empty(), "{}", c.query);
                // 件数の語で見分けた問いは、除いた後に件数の語が残らない。
                if crate::window::analyze(&c.query).count {
                    assert_ne!(q, c.query);
                    assert!(!crate::window::analyze(&q).count, "{} -> {q}", c.query);
                }
            }
        }

        // リランカーへは、除いた後の問いを送る。
        let rr = evorag_llm::replay::ReplayClient::from_json(
            r#"{"props": {}, "models": {}, "rerank": true}"#,
        )
        .expect("a reranker");
        let results = en.run(&rr, &mut |_, _| {}).await.expect("results");
        assert_eq!(results.len(), en.len());
        let sent: Vec<String> = rr.rerank_requests().into_iter().map(|(q, _)| q).collect();
        let expected: Vec<String> = en
            .cases
            .iter()
            .filter(|c| !en.candidates(c).is_empty())
            .map(Case::unit_query)
            .collect();
        assert_eq!(sent, expected);
        assert!(sent.iter().any(|q| q == "films did I watch?"));
    }

    fn r(kind: EnumKind, scores: &[(bool, f32)]) -> EnumCaseResult {
        EnumCaseResult {
            kind,
            gold: scores.iter().filter(|(g, _)| *g).count() as u32,
            scores: scores.to_vec(),
        }
    }

    /// verifies: 05 §3.7 (求め方: 一致する問いの数が最大の点、同じなら高い点。合否: 一致 6 割・適合率 9 割)
    #[test]
    fn the_enumeration_threshold_maximizes_agreement() {
        // 関係のある問い: 正しい組は 1.0 以上、ほかは 0 以下。関係の無い問い: どれも −1 以下。
        let mut v: Vec<EnumCaseResult> = (0..6)
            .map(|_| r(EnumKind::Easy, &[(true, 2.0), (true, 1.0), (false, 0.0)]))
            .collect();
        v.extend((0..4).map(|_| r(EnumKind::None, &[(false, -1.0), (false, -2.0)])));
        let c = calibrate_enum(&v).expect("a result");
        // 0.0 と 1.0 の間 (0.5) で、すべての問いが一致する。
        assert!((c.threshold - 0.5).abs() < 1e-9, "{c:?}");
        assert_eq!((c.agree, c.n), (10, 10));
        assert_eq!((c.counted, c.correct), (12, 12));
        assert_eq!((c.none_ok, c.none_n), (4, 4));
        assert!(c.passed);

        // 正しい組と関係の無い単位の値が混ざると、一致が 6 割に届かず落ちる。
        let mixed: Vec<EnumCaseResult> = (0..10)
            .map(|i| {
                let f = i as f32;
                r(EnumKind::Easy, &[(true, f), (false, f + 0.5)])
            })
            .collect();
        assert!(!calibrate_enum(&mixed).expect("a result").passed);
        // 値が 1 つしか無ければ求めない。
        assert!(calibrate_enum(&[r(EnumKind::None, &[(false, 1.0)])]).is_none());
    }

    /// 一致の数が同じ点が並ぶときは、高い点を採る (誤って数えるのを重く見る)。
    ///
    /// verifies: 05 §3.7 (同じなら高い点)
    #[test]
    fn ties_take_the_higher_point() {
        let v = vec![
            r(EnumKind::None, &[(false, 0.0)]),
            r(EnumKind::None, &[(false, 1.0)]),
            r(EnumKind::None, &[(false, 2.0)]),
        ];
        let c = calibrate_enum(&v).expect("a result");
        // 1.5 で 2 件 (0.0 と 1.0) が一致し、0.5 では 1 件。
        assert!((c.threshold - 1.5).abs() < 1e-9, "{c:?}");
        assert_eq!(c.agree, 2);
        // 数えた単位の適合率は 0/1 なので落ちる。
        assert!(!c.passed);
    }

    /// verifies: 05 §3.9 (3 の前順位の語彙: 集めた単位の中での BM25)
    #[test]
    fn the_pool_order_is_lexical_within_the_pool() {
        let id = |n: u8| Id::from_bytes([n; 16]);
        let entries = [
            (id(1), "高尾山に登った"),
            (id(2), "歯医者で歯石を取った"),
            (id(3), "丹沢の塔ノ岳に登った"),
        ];
        let order = pool_lex_order("山に登った", &entries);
        // 語の多く重なる 2 つが先で、同じ値なら新しい (ID の大きい) 方が先。
        assert_eq!(order.first(), Some(&id(1)), "{order:?}");
        assert_eq!(order.get(1), Some(&id(3)), "{order:?}");
        assert!(
            order
                .iter()
                .position(|x| *x == id(2))
                .is_none_or(|p| p == 2)
        );
        assert!(pool_lex_order("登った", &[]).is_empty());
    }
}
