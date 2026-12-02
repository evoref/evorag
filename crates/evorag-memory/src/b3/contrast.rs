//! 発話に当たった訂正の型が、関門 3b の否定の印と叙法に及ぼすこと (04 §5.2 の関門 3b の「訂正の型の否定」「訂正の型の
//! 叙法」)。位置は、前のふるいの後の本文のもの。

use std::ops::Range;

use super::place::{has_negation_outside, mentions_negation, to_sent};
use crate::corrections::{COPULAS, find_holes, fixed_regions};
use crate::prefilter::{MODE_CHAT, Prefiltered};
use crate::rules::{LanguageRules, fold};

/// 発話に当たった訂正の型 (`{old}` の穴のある型だけ)。
#[derive(Debug, Clone)]
pub(super) struct Contrast {
    pattern: &'static str,
    new: Range<usize>,
    old: Range<usize>,
    /// 否定の印を見ない範囲: 型の固定の部分と `{old}` の穴。
    mask: Vec<Range<usize>>,
    /// 前のふるいで除いた行がある (発話の全体が型の形かを決められない)。
    partial: bool,
}

/// 型の固定の部分 (最初の穴の前・穴の間・最後の穴の後)。
fn fixed_parts(pattern: &str) -> (&str, &str, &str) {
    let (head, rest) = pattern.split_once('{').unwrap_or((pattern, ""));
    let (inner, tail) = rest.rsplit_once('}').unwrap_or((rest, ""));
    let between = inner
        .split_once('}')
        .and_then(|(_, r)| r.rsplit_once('{'))
        .map_or("", |(b, _)| b);
    (head, between, tail)
}

/// 固定の部分を本文と比べる形 (NFKC と case folding の後に、アポストロフィをそろえる)。
fn comparable(s: &str) -> String {
    fold(s).replace(['\u{2018}', '\u{2019}', '\u{02BC}'], "'")
}

/// [`comparable`] から、空白と読点 (訂正の型の照合で区別しない文字) を除いた形。
fn compact(s: &str) -> String {
    comparable(s)
        .chars()
        .filter(|c| !(c.is_whitespace() || matches!(c, '、' | ',')))
        .collect()
}

/// 許しの前置き・後置きの区切りの文字 (NFKC の後。条件 5)。
fn is_cut(c: char) -> bool {
    c.is_whitespace() || matches!(c, ',' | '、' | '。' | '.' | '!' | '-' | '–' | '—')
}

/// `text` ([`comparable`] の形) を空白のほかの区切りの文字で切った 1 つずつが、空か `allowed` の語か。
fn only_words(text: &str, allowed: impl Fn(&str) -> bool) -> bool {
    text.split(|c: char| is_cut(c) && !c.is_whitespace())
        .map(|w| w.split_whitespace().collect::<Vec<_>>().join(" "))
        .all(|w| w.is_empty() || allowed(&w))
}

impl Contrast {
    /// 保存した本文 `text` に訂正の型を当てる。`{old}` の穴の無い型と、穴を前のふるいの後の本文に戻せないときは
    /// `None`。
    pub(super) fn find(text: &str, filtered: &Prefiltered) -> Option<Self> {
        let h = find_holes(MODE_CHAT, text)?;
        let new = to_sent(filtered, &h.new)?;
        let old = to_sent(filtered, &h.old?)?;
        let mut mask = fixed_regions(filtered.text(), h.pattern, &new, &old);
        mask.push(old.clone());
        Some(Self {
            pattern: h.pattern,
            new,
            old,
            mask,
            partial: filtered.text() != text.trim(),
        })
    }

    /// 値の位置 `place` が `{new}` の穴の中なら、否定の印を見ない範囲 (訂正の型の否定)。外なら空。
    pub(super) fn mask_for(&self, place: &Range<usize>) -> &[Range<usize>] {
        if self.holds(place) { &self.mask } else { &[] }
    }

    fn holds(&self, place: &Range<usize>) -> bool {
        self.new.start <= place.start && place.end <= self.new.end
    }

    /// 型が、位置 `place` の値を言い切るか (訂正の型の叙法の 2〜6)。許す形だけを並べ、ほかは `false` (叙法を変えない側に
    /// 倒す)。
    pub(super) fn asserts(
        &self,
        sent: &str,
        place: &Range<usize>,
        languages: &[&LanguageRules],
    ) -> bool {
        let (head, between, tail) = fixed_parts(self.pattern);
        let negates = [head, between, tail]
            .iter()
            .any(|p| mentions_negation(p, languages));
        // 穴の間が読点だけの型は、並べた値のすべてを否定する文と見分けられない。
        let listed = compact(between).is_empty();
        let mut mask = self.mask.clone();
        mask.push(place.clone());
        self.value_fills_new(sent, place)
            && negates
            && !listed
            && self.fills_utterance(sent, languages)
            && !has_negation_outside(sent, &mask, languages)
    }

    /// 条件 2: 値の位置が `{new}` の穴の全体と同じ (前後に残るのは区切りの文字と、末尾の `COPULAS` の 1 つだけ)。
    fn value_fills_new(&self, sent: &str, place: &Range<usize>) -> bool {
        if !self.holds(place) {
            return false;
        }
        let only_cuts = |s: &str| s.chars().all(is_cut);
        let before = comparable(&sent[self.new.start..place.start]);
        let after = comparable(&sent[place.end..self.new.end]);
        let after = after.trim_start();
        only_cuts(&before)
            && (only_cuts(after)
                || COPULAS
                    .iter()
                    .any(|c| after.strip_prefix(c).is_some_and(only_cuts)))
    }

    /// 条件 5: 発話の全体が「許しの前置き + 型 + 許しの後置き」の形か。
    fn fills_utterance(&self, sent: &str, languages: &[&LanguageRules]) -> bool {
        let (first, last) = if self.new.start <= self.old.start {
            (&self.new, &self.old)
        } else {
            (&self.old, &self.new)
        };
        let (Some(before), Some(inner), Some(after)) = (
            sent.get(..first.start),
            sent.get(first.end..last.start),
            sent.get(last.end..),
        ) else {
            return false;
        };
        let (head, between, tail) = fixed_parts(self.pattern);
        let before = comparable(before);
        let Some(lead) = before.trim_end().strip_suffix(comparable(head).trim()) else {
            return false;
        };
        let after = comparable(after);
        let Some(rest) = after.trim_start().strip_prefix(comparable(tail).trim()) else {
            return false;
        };
        let rest = rest.strip_prefix("です").unwrap_or(rest);
        let rest = rest.strip_prefix('よ').unwrap_or(rest);
        let apology = |w: &str| {
            languages
                .iter()
                .any(|r| r.polarity.correction_apology.iter().any(|x| x == w))
        };
        let notice = |w: &str| {
            languages
                .iter()
                .any(|r| r.polarity.correction_lead.iter().any(|x| x == w))
        };
        !self.partial
            && compact(inner) == compact(between)
            && only_words(lead, |w| apology(w) || notice(w))
            && only_words(rest, apology)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::b3::Rules;

    fn asserts_with(languages: &[&LanguageRules], text: &str, value: &str) -> bool {
        let f = Prefiltered::from_stored(text);
        let s = f.text().find(value).expect("value in text");
        Contrast::find(text, &f)
            .is_some_and(|c| c.asserts(f.text(), &(s..s + value.len()), languages))
    }

    #[test]
    fn fixed_parts_split_around_the_holes() {
        assert_eq!(
            fixed_parts("it's {new}, not {old}"),
            ("it's ", ", not ", "")
        );
        assert_eq!(fixed_parts("{new}、{old}ではなく"), ("", "、", "ではなく"));
        assert_eq!(fixed_parts("i meant {new}"), ("i meant ", "", ""));
    }

    /// 04 §5.2 の「訂正の型の叙法」の 2〜6 (値は本文の中の最初の一致)。
    #[test]
    fn only_an_unambiguous_correction_asserts_the_new_value() {
        let rules = Rules::bundled();
        let asserts = |text, value| asserts_with(&rules.languages, text, value);
        for (text, value) in [
            ("Sorry, it's Boulder, not Denver.", "Boulder"),
            ("Sorry it’s Boulder, not Denver!", "Boulder"),
            ("Oh, my bad... it's Boulder, not Denver", "Boulder"),
            ("Boulder, not Denver", "Boulder"),
            ("It's not Denver, it's Boulder.", "Boulder"),
            ("Oops. It's Boulder, not Denver. My bad.", "Boulder"),
            ("いや、デンバーじゃなくてボルダーです。", "ボルダー"),
            ("デンバーじゃなくてボルダーでした。", "ボルダー"),
            ("デンバーじゃなくてボルダーですよ。", "ボルダー"),
            (
                "あ、すみません、デンバーじゃなくてボルダーです。",
                "ボルダー",
            ),
            ("デンバーじゃなくてボルダーです。すみません。", "ボルダー"),
            ("デンバーではありません。ボルダーです。", "ボルダー"),
            ("ボルダーです。デンバーではありません。", "ボルダー"),
            ("ボルダーだよ、デンバーじゃない", "ボルダー"),
        ] {
            assert!(asserts(text, value), "{text:?}");
        }
        for (text, value) in [
            // 2: 穴が値の全体でない。
            ("Boulder City, not Denver.", "Boulder"),
            ("New Boulder, not Denver.", "Boulder"),
            ("デンバーじゃなくてボルダー🙃です。", "ボルダー"),
            // 2: `{old}` の側の値。
            ("Sorry, it's Boulder, not Denver.", "Denver"),
            // 3: 型に否定の語が無い。
            ("Boulder instead of Denver.", "Boulder"),
            ("デンバーは間違いでボルダー", "ボルダー"),
            // 4: 並べた値のすべてを否定する文。
            ("Not Boulder, Denver.", "Denver"),
            ("ボルダー、デンバーではなく", "ボルダー"),
            // 5: 許しの一覧に無い前置き。
            ("If only, it's Boulder, not Denver.", "Boulder"),
            ("I hope it's Boulder, not Denver.", "Boulder"),
            ("It rained. Sorry, it's Boulder, not Denver.", "Boulder"),
            (
                "もし引っ越せるなら、デンバーじゃなくてボルダーです。",
                "ボルダー",
            ),
            // 5: 許しの一覧に無い後置き (気付きの語と「いや」は前だけ)。
            ("It's Boulder, not Denver. Just kidding!", "Boulder"),
            ("It's Boulder, not Denver. Oops.", "Boulder"),
            ("デンバーじゃなくてボルダーです。いや。", "ボルダー"),
            ("デンバーじゃなくてボルダーです。嘘です。", "ボルダー"),
            // 5: 型の間の語。
            ("ボルダーです。嘘、デンバーではありません。", "ボルダー"),
            // 5: 区切りの文字でない記号。
            ("It's Boulder, not Denver?", "Boulder"),
            ("Sorry? It's Boulder, not Denver.", "Boulder"),
            ("Sorry: it's Boulder, not Denver.", "Boulder"),
            ("~~It's Boulder, not Denver.~~", "Boulder"),
            ("デンバーじゃなくてボルダーです🙃", "ボルダー"),
            ("デンバーじゃなくてボルダーです(笑)", "ボルダー"),
            // 5: 前のふるいで除いた行。
            (
                "> Where would you rather live\nIt's Boulder, not Denver.",
                "Boulder",
            ),
            // 5・6: 別の否定の印。
            ("It's not Boulder, not Denver either.", "Boulder"),
            (
                "Sorry, it's Boulder, not Denver — no, actually I don't live in Boulder.",
                "Boulder",
            ),
            (
                "デンバーじゃなくてボルダーです、もう住んでないけど",
                "ボルダー",
            ),
            // 知られた取りこぼし。
            ("No, it's Boulder, not Denver.", "Boulder"),
            ("Actually, it's Boulder, not Denver.", "Boulder"),
            // 型の当たらない文。
            ("I live in Boulder.", "Boulder"),
        ] {
            assert!(!asserts(text, value), "{text:?}");
        }
    }

    /// 条件 6 は条件 5 と重なる守り: 一覧に否定の語を誤って足しても、叙法を変えない。
    #[test]
    fn a_negation_in_the_allow_lists_does_not_assert() {
        let rules = Rules::bundled();
        let mut wide: Vec<LanguageRules> = rules.languages.iter().copied().cloned().collect();
        for r in &mut wide {
            let words = ["no".to_owned(), "nah".to_owned()];
            r.polarity.correction_lead.extend(words);
        }
        let wide: Vec<&LanguageRules> = wide.iter().collect();
        assert!(asserts_with(
            &wide,
            "Nah, it's Boulder, not Denver.",
            "Boulder"
        ));
        assert!(!asserts_with(
            &wide,
            "No, it's Boulder, not Denver.",
            "Boulder"
        ));
    }
}
