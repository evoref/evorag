//! 別名の鍵の語の取り方 (04 §5.9 の「足す語の取り方」と「当たり方」、v0.6)。
//!
//! 語は検索の正規化と単位の分け方 (05 §2.1、[`crate::normalize::units`]) の語彙の単位で、内容の単位 (ひらがなだけで
//! ない単位) だけを使う。同梱のありふれた語と追い質問の指示語の一覧 ([`COMMON_JA`]・[`COMMON_EN`]) の語彙の単位は
//! 取らない。一覧は規則の TOML ではなくここに置き、変えたら別名の規則の版 (`evorag-memory` の `ALIAS_VERSION`) を
//! 上げる (導出の指紋に入る規則の TOML の版を上げずに済むように、04 §5.9 の作りの細目 (M6.6))。

use std::collections::BTreeSet;
use std::sync::OnceLock;

use crate::normalize::units;

/// 1 つの別名に取る語の数の上限 (04 §5.9)。
pub const MAX_TERMS: usize = 16;
/// 別名を作る語の数の下限 (04 §5.9)。
pub const MIN_TERMS: usize = 2;

/// ありふれた語と追い質問の指示語 (日本語)。
pub const COMMON_JA: &[&str] = &[
    "それ",
    "これ",
    "あれ",
    "どれ",
    "その",
    "この",
    "あの",
    "さっき",
    "先ほど",
    "先程",
    "前回",
    "前に",
    "以前",
    "この前",
    "あの時",
    "その時",
    "今回",
    "話",
    "件",
    "事",
    "何",
    "誰",
    "いつ",
    "どこ",
    "どう",
    "教えて",
    "覚えて",
    "言った",
    "言って",
    "話した",
    "聞いた",
    "って",
    "ください",
    "下さい",
    "私",
    "僕",
    "俺",
    "自分",
    "あなた",
    "君",
    "について",
    "関して",
];

/// ありふれた語と追い質問の指示語 (英語)。
pub const COMMON_EN: &[&str] = &[
    "that",
    "this",
    "those",
    "these",
    "it",
    "earlier",
    "before",
    "previous",
    "previously",
    "last",
    "again",
    "the",
    "a",
    "an",
    "what",
    "which",
    "who",
    "when",
    "where",
    "how",
    "about",
    "you",
    "your",
    "me",
    "my",
    "i",
    "we",
    "said",
    "told",
    "tell",
    "remember",
    "mentioned",
    "talked",
    "is",
    "was",
    "are",
    "were",
    "do",
    "did",
    "of",
    "to",
    "in",
    "on",
    "for",
];

/// 一覧の語の語彙の単位 (取らない単位)。
fn common_units() -> &'static BTreeSet<String> {
    static UNITS: OnceLock<BTreeSet<String>> = OnceLock::new();
    UNITS.get_or_init(|| {
        COMMON_JA
            .iter()
            .chain(COMMON_EN)
            .flat_map(|w| units(w))
            .map(|u| u.term)
            .collect()
    })
}

/// 本文 `text` の語彙の単位の集合 (内容の単位かを問わない。目当ての往復の本文から除く分、04 §5.9 の (b))。
#[must_use]
pub fn all_units(text: &str) -> BTreeSet<String> {
    units(text).into_iter().map(|u| u.term).collect()
}

/// きっかけの問いの本文 `text` (前のふるいと除く範囲を当てた後) から、別名に取る語彙の単位 (本文の順に重複を除いて
/// 最大 [`MAX_TERMS`] 個)。一覧の語の単位と、`target` (目当ての往復の本文の単位) にある単位は取らない。
#[must_use]
pub fn source_terms(text: &str, target: &BTreeSet<String>) -> Vec<String> {
    let common = common_units();
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for u in units(text) {
        if out.len() >= MAX_TERMS {
            break;
        }
        if !u.content || common.contains(&u.term) || target.contains(&u.term) {
            continue;
        }
        if seen.insert(u.term.clone()) {
            out.push(u.term);
        }
    }
    out
}

/// 今の問い `text` の、別名を引く語彙の単位 (内容の単位で、一覧の語の単位でないもの。04 §5.9 の「当たり方」)。
#[must_use]
pub fn query_terms(text: &str) -> BTreeSet<String> {
    let common = common_units();
    units(text)
        .into_iter()
        .filter(|u| u.content && !common.contains(&u.term))
        .map(|u| u.term)
        .collect()
}

/// 関門 6 に当てる文字列: 取った語彙の単位から印 (`u:`・`w:`) を外して空白でつなぐ。
#[must_use]
pub fn joined(terms: &[String]) -> String {
    terms
        .iter()
        .map(|t| {
            t.strip_prefix("u:")
                .or_else(|| t.strip_prefix("w:"))
                .unwrap_or(t)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// verifies: 04 §5.9 (足す語の取り方: 内容の単位を本文の順に重複なく。一覧の語と目当ての往復の単位を除き、
    /// 最大 16 個)
    #[test]
    fn source_terms_skip_common_words_and_the_target_text() {
        let target = all_units("好きな色は青です。");
        let terms = source_terms("さっきの海の色の話、群青って言ったっけ", &target);
        assert!(terms.iter().all(|t| !t.starts_with("さっ")), "{terms:?}");
        assert!(terms.contains(&"群青".to_owned()), "{terms:?}");
        assert!(!terms.contains(&"u:色".to_owned()), "{terms:?}");
        assert!(!terms.contains(&"u:話".to_owned()), "{terms:?}");
        let mut uniq = terms.clone();
        uniq.dedup();
        assert_eq!(uniq, terms);
        let long = source_terms(
            &"東西南北春夏秋冬朝昼晩山川海空".repeat(3),
            &BTreeSet::new(),
        );
        assert_eq!(long.len(), MAX_TERMS);
    }

    /// verifies: 04 §5.9 (当たり方: 今の問いを同じ規則で語彙の単位にする)
    #[test]
    fn query_terms_use_the_same_units() {
        let q = query_terms("群青の海");
        let s = source_terms("群青の海", &BTreeSet::new());
        assert!(s.iter().all(|t| q.contains(t)), "{q:?} {s:?}");
        assert_eq!(
            joined(&["u:海".into(), "w:sea".into(), "群青".into()]),
            "海 sea 群青"
        );
    }
}
