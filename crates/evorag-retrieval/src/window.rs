//! 文の窓 (05 §3.4、v0.4): 添える往復の中で、問いに当たった文を中心に前後の文を足して引用にする。
//!
//! - 文の区切り: `evorag-memory` の文の分け方 v1 (04 §2。中身は 05 §3.8 の 1) を呼ぶ。区切りの文番号と同じ分け方
//!   にし、別に持たない。チャンクの規則 (`chunk.rs`) とは別で、索引を作り直さない。
//! - 文の点数: 問いの内容の単位 (05 §2.1) のうち、その文にあるものの重みの和。重みは、渡した文の集まりの中での
//!   出現の少なさ (ln(1 + 文の数 / 出現した文の数))。
//! - 問いの分析 (決定論): 件数・合計・一覧の意図、日付の表現、記憶を明示する言い方。

use std::collections::{HashMap, HashSet};

use crate::normalize::units;

/// 文の範囲 (UTF-8 のバイト位置。先頭と末尾の空白を除く)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sentence {
    pub start: usize,
    pub end: usize,
}

/// 文に分ける。空の文は返さない。分け方は `evorag-memory` の文の分け方 v1 ([`evorag_memory::split_v1`]) で、
/// 区切りの文番号 (04 §5.2) と同じ (05 §3.8 の 1)。
#[must_use]
pub fn sentences(text: &str) -> Vec<Sentence> {
    evorag_memory::split_v1(text)
        .into_iter()
        .map(|r| Sentence {
            start: r.start,
            end: r.end,
        })
        .collect()
}

/// 文ごとの点数 (問いの内容の単位のうち、その文にあるものの重みの和)。重みは `sentences` の集まりで求める。
#[must_use]
pub fn sentence_scores(query: &str, sentences: &[&str]) -> Vec<f64> {
    let q: HashSet<String> = units(query)
        .into_iter()
        .filter(|u| u.content)
        .map(|u| u.term)
        .collect();
    if q.is_empty() {
        return vec![0.0; sentences.len()];
    }
    let per: Vec<HashSet<String>> = sentences
        .iter()
        .map(|s| {
            units(s)
                .into_iter()
                .filter(|u| u.content && q.contains(&u.term))
                .map(|u| u.term)
                .collect()
        })
        .collect();
    let mut df: HashMap<&str, usize> = HashMap::new();
    for set in &per {
        for t in set {
            *df.entry(t.as_str()).or_default() += 1;
        }
    }
    let n = sentences.len() as f64;
    per.iter()
        .map(|set| {
            set.iter()
                .map(|t| (1.0 + n / df[t.as_str()] as f64).ln())
                .sum()
        })
        .collect()
}

/// 問いの分析の結果 (05 §3.1、v0.4)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct QueryIntent {
    /// 件数・合計・一覧を問う。
    pub count: bool,
    /// 日付・時期の表現がある。
    pub date: bool,
    /// 以前の会話を明示して問う。
    pub explicit: bool,
}

const COUNT_EN: &[&str] = &[
    "how many",
    "how much",
    "in total",
    "total ",
    "altogether",
    "combined",
    "number of",
    "list ",
    "all the ",
    "all of the ",
    "each of",
    "every ",
];
const COUNT_JA: &[&str] = &[
    "何回",
    "何度",
    "いくつ",
    "何個",
    "何件",
    "何人",
    "何冊",
    "何本",
    "何枚",
    "何軒",
    "何か所",
    "何カ所",
    "何時間",
    "何日間",
    "合計",
    "全部で",
    "全部",
    "すべて",
    "全て",
    "一覧",
    "いくら",
    "どれだけ",
    "何種類",
];
const DATE_EN: &[&str] = &[
    "when ",
    "yesterday",
    "last week",
    "last month",
    "last year",
    " ago",
    "how long",
    "which day",
    "what date",
    "january",
    "february",
    "march",
    "april",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
    "first ",
    "before ",
    "after ",
];
const DATE_JA: &[&str] = &[
    "いつ",
    "昨日",
    "先週",
    "先月",
    "去年",
    "昨年",
    "何日前",
    "何年",
    "何月",
    "前に",
    "後に",
    "最初",
    "最後",
];
const EXPLICIT_EN: &[&str] = &[
    "remember",
    "did i mention",
    "i mentioned",
    "i told you",
    "i said",
    "we talked",
    "we discussed",
    "previously",
    "last time",
    "earlier",
    "you told me",
    "you said",
    "you suggested",
    "you recommended",
];
const EXPLICIT_JA: &[&str] = &[
    "覚えて",
    "前に話",
    "以前",
    "話した",
    "言った",
    "伝えた",
    "教えた",
    "この前",
    "前回",
];

/// 問いの分析の語の一覧 (件数・日付・明示の語、05 §3.1 の 5) の版 (観測値の `versions` の `query_words`、§3.6)。
/// 語を変えたら上げる。
pub const QUERY_WORDS_VERSION: u32 = 1;

/// 問いを分析する (決定論。ほぼ 0 ms)。
#[must_use]
pub fn analyze(query: &str) -> QueryIntent {
    let q = format!(" {} ", query.to_lowercase());
    let any = |list: &[&str]| list.iter().any(|w| q.contains(w));
    QueryIntent {
        count: any(COUNT_EN) || any(COUNT_JA),
        date: any(DATE_EN) || any(DATE_JA) || q.chars().any(|c| c.is_ascii_digit()),
        explicit: any(EXPLICIT_EN) || any(EXPLICIT_JA),
    }
}

/// 問いから件数・合計・一覧の言い方 ([`analyze`] の件数の語の一覧) を除く (05 §3.9 の 4 の「単位の問い」)。列挙の
/// 単位のリランクと、列挙用のしきい値の較正 (§3.7) の採点に使う。除いた後に内容の単位 (§2.1) が残らなければ、
/// 除く前の問いを返す。
///
/// 英語の語は大文字と小文字を区別せず、語の頭 (前が英数字でない位置) でだけ当てる (「checklist」の「list」を除かない
/// ため)。長い語から先に除き、残った空白は 1 つにまとめる。
#[must_use]
pub fn without_count_words(query: &str) -> String {
    let mut words: Vec<(&str, bool)> = COUNT_EN
        .iter()
        .map(|w| (*w, true))
        .chain(COUNT_JA.iter().map(|w| (*w, false)))
        .collect();
    words.sort_by_key(|(w, _)| std::cmp::Reverse(w.len()));
    let mut text = query.to_owned();
    for (word, english) in words {
        text = remove_word(&text, word, english);
    }
    let stripped = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if units(&stripped).iter().any(|u| u.content) {
        stripped
    } else {
        query.to_owned()
    }
}

/// `text` から `word` をすべて除く。`english` なら ASCII の大文字と小文字を区別せず、語の頭と終わりでだけ当て、
/// 除いた所に空白を置く。一覧の語の末尾に空白があれば、本文の空白か終わりの前でだけ当てる。
fn remove_word(text: &str, word: &str, english: bool) -> String {
    // ASCII の小文字化はバイトの長さを変えないので、位置をそのまま元の本文に使える。
    let hay = if english {
        text.to_ascii_lowercase()
    } else {
        text.to_owned()
    };
    // 一覧の語の末尾の空白は、本文の終わりにも当てる (`analyze` は本文の前後に空白を足して当てる)。
    let core = word.trim_end();
    let needs_end = core.len() != word.len();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(found) = hay[at..].find(core) {
        let start = at + found;
        let end = start + core.len();
        let head_ok = !english
            || hay[..start]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric());
        let next = hay[end..].chars().next();
        let tail_ok = if needs_end {
            next.is_none_or(char::is_whitespace)
        } else {
            !english || next.is_none_or(|c| !c.is_alphanumeric())
        };
        if head_ok && tail_ok {
            out.push_str(&text[at..start]);
            if english {
                out.push(' ');
            }
        } else {
            out.push_str(&text[at..end]);
        }
        at = end;
    }
    out.push_str(&text[at..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(text: &str) -> Vec<&str> {
        sentences(text)
            .into_iter()
            .map(|s| &text[s.start..s.end])
            .collect()
    }

    #[test]
    fn japanese_sentences_end_at_marks_and_keep_closers() {
        assert_eq!(
            split("今日は晴れ。「明日は？」と聞いた！\nはい"),
            ["今日は晴れ。", "「明日は？」", "と聞いた！", "はい"]
        );
    }

    #[test]
    fn periods_split_only_between_sentences() {
        assert_eq!(
            split("It costs 3.5 dollars. See example.com for more. Mr. Smith agreed."),
            [
                "It costs 3.5 dollars.",
                "See example.com for more.",
                "Mr. Smith agreed."
            ]
        );
        assert_eq!(split("Use e.g. salt. Done"), ["Use e.g. salt.", "Done"]);
        assert_eq!(split("Really?! Yes."), ["Really?!", "Yes."]);
    }

    #[test]
    fn empty_and_blank_lines_are_skipped() {
        assert!(sentences("").is_empty());
        assert_eq!(split("a\n\n\nb"), ["a", "b"]);
    }

    #[test]
    fn rare_query_words_score_higher() {
        let s = [
            "I like coffee in the morning.",
            "My dog is a golden retriever.",
            "The morning walk is nice.",
        ];
        let v = sentence_scores("what breed is my dog?", &s);
        assert!(v[1] > v[0] && v[1] > v[2], "{v:?}");
        assert_eq!(sentence_scores("", &s), vec![0.0; 3]);
    }

    #[test]
    fn queries_are_analyzed() {
        let a = analyze("How many weddings did I attend this year?");
        assert!(a.count);
        assert!(analyze("先月、何回ジムに行った?").count);
        assert!(analyze("When did I buy the bike?").date);
        assert!(analyze("Do you remember my dog's name?").explicit);
        assert_eq!(analyze("hello"), QueryIntent::default());
    }

    #[test]
    fn count_words_are_removed_from_the_unit_query() {
        assert_eq!(
            without_count_words("How many weddings did I attend this year?"),
            "weddings did I attend this year?"
        );
        assert_eq!(
            without_count_words("List all the books I read in total"),
            "books I read"
        );
        assert_eq!(
            without_count_words("先月、何回ジムに行った?"),
            "先月、ジムに行った?"
        );
        assert_eq!(
            without_count_words("映画を全部で何本観た？"),
            "映画を観た？"
        );
        // 語の途中は除かない。
        assert_eq!(
            without_count_words("my checklist for every day"),
            "my checklist for day"
        );
        assert_eq!(without_count_words("totally fine"), "totally fine");
        // 内容の単位が残らなければ、除く前の問い。
        assert_eq!(without_count_words("How many?"), "How many?");
        assert_eq!(without_count_words("何回？"), "何回？");
        // 件数の語が無ければそのまま。
        assert_eq!(without_count_words("my dog's name"), "my dog's name");
    }
}
