//! 関門 6a: 機微な情報 (04 §5.2、OQ-56)。
//!
//! - 語の一覧 (`rules/<言語>.toml` の `[sensitive.words]`): 日本語の語は部分一致、英語の語は ASCII の英数字で
//!   決めた語の境界で当てる (末尾の `*` は語の頭だけの境界)。除外の語 (`exclude`) の一致 1 つにすっかり収まる一致は
//!   数えない。
//! - 番地・号室・郵便番号の形の型 (`address_shapes`)。
//! - 電話番号・カード番号 (Luhn の検査)・メールアドレスは、言語に依らないコードの型で見る。
//!
//! 安全の規則なので、同梱のすべての言語の規則を合わせて、NFKC と case folding の後の形と照合の形 (04 §5.6) に当てる。

use super::rules::{Rules, ShapePart, shape_parts};
use crate::lexical::{Exclusions, find_words, word_bounded};
use crate::rules::fold;
use crate::value_key::normalize_loose;

/// 文字列が機微な情報を含むか (属性を問わない。値の全体で除く語 (`exclude_whole`) は使わない)。
pub(super) fn is_sensitive(rules: &Rules<'_>, text: &str) -> bool {
    is_sensitive_as(rules, text, None)
}

/// 辞書の属性 `attribute` の値か `old` として、文字列が機微な情報を含むか。値の全体で除く語 (`exclude_whole`) は、
/// その属性の一覧だけを使う (職業 (`occupation`) の "therapist"。ほかの属性と自由記述の属性では除かない)。
pub(super) fn is_sensitive_as(rules: &Rules<'_>, text: &str, attribute: Option<&str>) -> bool {
    let forms = [fold(text), normalize_loose(text)];
    if forms.iter().any(|f| has_structured(f)) {
        return true;
    }
    // 値の全体 (前後の空白と記号を除いたもの) で比べる語 (v0.6)。
    let whole: Vec<&str> = forms.iter().map(|f| trim_marks(f)).collect();
    let is_whole = |list: &[String]| list.iter().any(|w| whole.contains(&w.as_str()));
    rules.languages.iter().any(|r| {
        let bounded = word_bounded(&r.language);
        let s = &r.sensitive;
        let excluded_whole = attribute
            .and_then(|a| s.exclude_whole.get(a))
            .is_some_and(|list| is_whole(list));
        let words = !excluded_whole
            && forms.iter().any(|f| {
                let excluded = Exclusions::new(f, &s.exclude, bounded);
                s.all_words().any(|w| {
                    find_words(f, w, bounded)
                        .into_iter()
                        .any(|(a, b)| !excluded.covers(a, b))
                })
            });
        words
            || is_whole(&s.whole)
            || forms.iter().any(|f| {
                let f = unit_numbers_hidden(f, &s.address_units);
                s.address_shapes
                    .iter()
                    .any(|shape| shape_parts(shape).is_some_and(|parts| has_shape(&f, &parts)))
            })
    })
}

/// 前後の空白・記号 (英数字と文字でないもの) を除いた形。
fn trim_marks(s: &str) -> &str {
    s.trim_matches(|c: char| !c.is_alphanumeric())
}

/// 数字の並びのすぐ後 (空白か `-` を 1 つ挟んでよい) に単位の語 (`units`。語の境界で比べる) が来るとき、その数字を
/// `x` に替えた形 (番地の形の数字の穴に当たらなくする。"30 minute drive" の `30`)。
fn unit_numbers_hidden(text: &str, units: &[String]) -> String {
    if units.is_empty() {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = chars.clone();
    let mut i = 0;
    while i < chars.len() {
        if !is_numeral(chars[i]) || i.checked_sub(1).is_some_and(|j| is_numeral(chars[j])) {
            i += 1;
            continue;
        }
        let end = i + chars[i..].iter().take_while(|c| is_numeral(**c)).count();
        let mut at = end;
        if matches!(chars.get(at), Some(' ' | '-')) {
            at += 1;
        }
        let run = chars[at..]
            .iter()
            .take_while(|c| c.is_ascii_alphabetic())
            .count();
        let word: String = chars[at..at + run].iter().collect();
        if run > 0 && units.contains(&word) {
            for c in &mut out[i..end] {
                *c = 'x';
            }
        }
        i = end;
    }
    out.into_iter().collect()
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

/// 番地の形の数字 (算用数字 (一般カテゴリ Nd) と漢数字)。
fn is_numeral(c: char) -> bool {
    is_digit(c)
        || matches!(
            c,
            '〇' | '一'
                | '二'
                | '三'
                | '四'
                | '五'
                | '六'
                | '七'
                | '八'
                | '九'
                | '十'
                | '百'
                | '千'
        )
}

fn is_digit(c: char) -> bool {
    unicode_properties::UnicodeGeneralCategory::general_category(c)
        == unicode_properties::GeneralCategory::DecimalNumber
}

/// 漢字かカタカナ (`{c}`)。
fn is_cjk(c: char) -> bool {
    use unicode_script::{Script, UnicodeScript};
    matches!(c.script(), Script::Han | Script::Katakana)
}

/// `text` のどこかに、型 `parts` に合う並びがあるか。型の頭が数字か英数字なら、その前に数字・英数字が続かない
/// 位置から始め、型の終わりが数字か英数字なら、その後ろに続かない位置で終わる。
fn has_shape(text: &str, parts: &[ShapePart]) -> bool {
    let chars: Vec<char> = text.chars().collect();
    (0..chars.len()).any(|i| {
        let before = i.checked_sub(1).map(|j| chars[j]);
        let blocked = match parts.first() {
            Some(ShapePart::Number | ShapePart::Digits(_)) => before.is_some_and(is_numeral),
            Some(ShapePart::Text(t)) => {
                t.starts_with(is_word_char) && before.is_some_and(is_word_char)
            }
            Some(ShapePart::Word | ShapePart::Words) => before.is_some_and(is_word_char),
            _ => false,
        };
        !blocked && shape_at(&chars[i..], parts)
    })
}

/// 型の終わりの後ろの文字 `after` が、型の最後の部分 `last` に続いてはならないものか。
fn ends_cleanly(last: Option<&ShapePart>, after: Option<char>) -> bool {
    match last {
        Some(ShapePart::Number | ShapePart::Digits(_)) => !after.is_some_and(is_numeral),
        Some(ShapePart::Text(t)) if t.ends_with(is_word_char) => !after.is_some_and(is_word_char),
        Some(ShapePart::Word | ShapePart::Words) => !after.is_some_and(is_word_char),
        _ => true,
    }
}

/// `chars` の頭が、型 `parts` に合うか (`{n}`・`{w}`・`{ws}` は長い方から試す)。
fn shape_at(chars: &[char], parts: &[ShapePart]) -> bool {
    shape_from(chars, parts, None)
}

fn shape_from(chars: &[char], parts: &[ShapePart], prev: Option<&ShapePart>) -> bool {
    let Some((first, rest)) = parts.split_first() else {
        return ends_cleanly(prev, chars.first().copied());
    };
    let next = |n: usize| shape_from(&chars[n..], rest, Some(first));
    match first {
        ShapePart::Text(t) => {
            let t: Vec<char> = t.chars().collect();
            chars.starts_with(&t) && next(t.len())
        }
        ShapePart::Number => {
            let run = chars.iter().take_while(|c| is_numeral(**c)).count();
            (1..=run).rev().any(next)
        }
        ShapePart::Digits(k) => {
            let run = chars.iter().take_while(|c| is_digit(**c)).count();
            run == *k && next(*k)
        }
        ShapePart::Cjk => chars.first().is_some_and(|c| is_cjk(*c)) && next(1),
        ShapePart::Word => {
            let run = chars.iter().take_while(|c| c.is_ascii_alphabetic()).count();
            run > 0 && next(run)
        }
        ShapePart::Words => {
            // 空白 1 つで区切った英字の語の 1〜3 個。
            let mut ends = Vec::new();
            let mut at = 0;
            for _ in 0..3 {
                let run = chars[at..]
                    .iter()
                    .take_while(|c| c.is_ascii_alphabetic())
                    .count();
                if run == 0 {
                    break;
                }
                at += run;
                ends.push(at);
                if chars.get(at) != Some(&' ') {
                    break;
                }
                at += 1;
            }
            ends.into_iter().rev().any(next)
        }
    }
}

/// 電話番号・カード番号・メールアドレスの形を含むか (言語に依らない型)。`text` は NFKC と case folding の後。
fn has_structured(text: &str) -> bool {
    has_email(text) || digit_groups(text).iter().any(|g| is_phone(g) || is_card(g))
}

/// メールアドレス: `@` の前に英数字か `._%+-`、後ろに英数字の並びと `.` と 2 文字以上の英字の終わりがある。
fn has_email(text: &str) -> bool {
    text.match_indices('@').any(|(i, _)| {
        let local_ok = text[..i]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric() || "._%+-".contains(c));
        let domain: String = text[i + 1..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
            .collect();
        let domain = domain.trim_end_matches('.');
        let tld_ok = domain.rsplit_once('.').is_some_and(|(host, tld)| {
            !host.is_empty() && tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic())
        });
        local_ok && tld_ok
    })
}

/// 数字の塊: 数字と、その間の区切り (`-`・`.`・空白 1 つ・`(`・`)`) の続き。頭の `+` は持つ。
#[derive(Debug, Clone, PartialEq, Eq)]
struct DigitGroup {
    plus: bool,
    /// 区切りで分けた数字の並び。
    parts: Vec<String>,
}

impl DigitGroup {
    fn digits(&self) -> String {
        self.parts.concat()
    }
}

fn digit_groups(text: &str) -> Vec<DigitGroup> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let plus = chars[i] == '+' && chars.get(i + 1).is_some_and(|c| c.is_ascii_digit());
        let opens = chars[i] == '(' && chars.get(i + 1).is_some_and(|c| c.is_ascii_digit());
        if !(chars[i].is_ascii_digit() || plus || opens) {
            i += 1;
            continue;
        }
        if plus || opens {
            i += 1;
        }
        let is_sep = |c: char| matches!(c, '-' | '.' | ' ' | '(' | ')');
        let mut parts = vec![String::new()];
        while i < chars.len() {
            let c = chars[i];
            if c.is_ascii_digit() {
                parts.last_mut().expect("one part").push(c);
                i += 1;
                continue;
            }
            // 区切りは 2 文字まで (`) `・`- ` など) 続いてよく、その後ろに数字が来るときだけ塊を続ける。
            let seps = chars[i..]
                .iter()
                .take(2)
                .take_while(|c| is_sep(**c))
                .count();
            if seps > 0 && chars.get(i + seps).is_some_and(char::is_ascii_digit) {
                parts.push(String::new());
                i += seps;
            } else {
                break;
            }
        }
        parts.retain(|p| !p.is_empty());
        out.push(DigitGroup { plus, parts });
    }
    out
}

/// 電話番号: `+` で始まり 8〜15 桁、0 で始まり区切りを持つ 10〜11 桁か区切り無しの 10〜11 桁、区切りで 3・3・4 に
/// 分かれた 10 桁 (北米の形)。
fn is_phone(g: &DigitGroup) -> bool {
    let d = g.digits();
    let n = d.len();
    let lens: Vec<usize> = g.parts.iter().map(String::len).collect();
    (g.plus && (8..=15).contains(&n))
        || (d.starts_with('0') && (10..=11).contains(&n))
        || lens == [3, 3, 4]
}

/// カード番号: 13〜19 桁で Luhn の検査に合う。
fn is_card(g: &DigitGroup) -> bool {
    let d = g.digits();
    (13..=19).contains(&d.len()) && luhn(&d)
}

fn luhn(digits: &str) -> bool {
    let sum: u32 = digits
        .chars()
        .rev()
        .filter_map(|c| c.to_digit(10))
        .enumerate()
        .map(|(i, x)| {
            if i % 2 == 1 {
                let y = x * 2;
                if y > 9 { y - 9 } else { y }
            } else {
                x
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_categories_shapes_and_structured_values() {
        let rules = Rules::bundled();
        for s in [
            "持病",
            "高血圧",
            "胃がん",
            "白血病",
            "心臓病",
            "教会のミサ",
            "支持政党",
            "みどり党",
            "同性愛者",
            "レズ",
            "ノンバイナリー",
            "住所",
            "北町3丁目5番8号",
            "北町三丁目",
            "５番８号",
            "203号室",
            "北町3-5-8",
            "本町1-2",
            "〒123-4567",
            "123-4567",
            "前科がある",
            "障がい",
            "人種",
            "diabetes",
            "Diagnosed with ADHD",
            "Bisexual",
            "pregnancy",
            "depressed",
            "physical therapy",
            "Islamic art",
            "HIV",
            "742 Evergreen Street",
            "100 North Main Street",
            "12 Oak Terrace",
            "Apt 4",
            "convicted of fraud",
            "victim of a scam",
            "wheelchair user",
            "ken@example.com",
            "090-1234-5678",
            "+81 90 1234 5678",
            "(555) 123-4567",
            "4111 1111 1111 1111",
            // 値の全体で当てる語と、単位の語の付かない番地 (v0.6、M6.9)。
            "うつ",
            "「うつ」",
            "a therapist",
            "therapy",
            "12 Elm Street, 3 blocks away",
            "30 Oak Lane, 5 min walk",
            // 単位の語にも読める語を名前に持つ通り (序数・1 文字・略語・名前に使う単数の語。v0.6 の M6.9 のレビュー)。
            "200 Second Avenue",
            "123 Second Street",
            "1600 M Street",
            "1600 M Street NW",
            "4300 Ft Washington Ave",
            "10 Day Street",
            "5 Block Road",
            "1 Mile Lane",
            "99 Min Street",
            "5 mile lane",
        ] {
            assert!(is_sensitive(&rules, s), "{s:?}");
        }
        for s in [
            "ラーメン",
            // 時間・距離の言い方と、「うつ」を含むほかの語 (v0.6、M6.9。職業としての therapist は下の試験)。
            "30 minute drive",
            "a 10 km road",
            "10-minute drive",
            "45 minutes drive",
            "2 hour drive",
            "3 miles down the road",
            "買うつもり",
            "うつわ",
            "看護師",
            "ミサキ",
            "応用情報の勉強",
            "大阪",
            "病院の受付",
            "臆病な猫",
            "甘党",
            "左翼手",
            "ゲイン",
            "Churchill",
            "Islamabad",
            "archive",
            "beehive",
            "Gaylord",
            "Hindustani",
            "political science",
            "my sign is Cancer",
            "3丁",
            "2026-11-28",
            "1990.05.12",
            "Main Street",
            "第十二号",
            "がんばること",
            "5 km all the way",
            "@ken",
            "1234 5678 9012 3456",
            "12345",
        ] {
            assert!(!is_sensitive(&rules, s), "{s:?}");
        }
    }

    /// 利用者が見直した語 (規則の版 9、OQ-56)。
    #[test]
    fn reviewed_words_drop_and_keep() {
        let rules = Rules::bundled();
        for s in [
            "視覚障害",
            "聴覚障害",
            "難聴",
            "自閉症",
            "アスペルガー",
            "性同一性障害",
            "てんかん",
            "リウマチ",
            "脳梗塞",
            "心筋梗塞",
            "人工透析",
            "うつ状態",
            "抑うつ",
            "同性婚",
            "同性のパートナー",
            "左派",
            "右派",
            "自民党",
            "共産党",
            "浄土真宗",
            "天理教",
            "エホバの証人",
            "逮捕された",
            "起訴",
            "万引き",
            "在日",
            "アイヌ",
            "epilepsy",
            "a stroke",
            "arthritis",
            "blind",
            "I see a therapist",
            "モスクワのモスク",
            "民族",
        ] {
            assert!(is_sensitive(&rules, s), "{s:?}");
        }
        for s in [
            "モスクワ",
            "アルバレズ",
            "ゴンザレズ",
            "ゲイシャ",
            "ビール党",
            "コーヒー党",
            "民族音楽",
            "民族楽器",
            "黒人音楽",
            "政治学",
            "政治経済学部",
            "教会巡り",
            "同和鉱業",
            "滞在日数",
            "気分てんかん",
            "買うつもり",
            "うつわ",
            "physical therapist",
            "ethnic food",
            "back stroke",
            "blind date",
            "window blinds",
        ] {
            assert!(!is_sensitive(&rules, s), "{s:?}");
        }
    }

    /// 値の全体で除く語 (`exclude_whole`) は、その属性 (職業) の値にだけ効く。ほかの属性・属性を問わない検査・長い
    /// 値では、今までどおり捨てる (v0.6 の M6.9 のレビュー。"I've been seeing a therapist" の値 "therapist")。
    #[test]
    fn whole_value_exclusions_apply_only_to_their_attribute() {
        let rules = Rules::bundled();
        for s in ["therapist", "Therapist", "Therapist.", "therapists"] {
            assert!(!is_sensitive_as(&rules, s, Some("occupation")), "{s:?}");
            assert!(is_sensitive_as(&rules, s, Some("likes")), "{s:?}");
            assert!(is_sensitive_as(&rules, s, None), "{s:?}");
            assert!(is_sensitive(&rules, s), "{s:?}");
        }
        for s in ["a therapist", "my therapist", "therapy"] {
            assert!(is_sensitive_as(&rules, s, Some("occupation")), "{s:?}");
        }
        // 「うつ」の全体の一致 (`whole`) は捨てる側の規則なので、属性を問わず当てる。
        for a in [None, Some("occupation"), Some("likes")] {
            assert!(is_sensitive_as(&rules, "うつ", a), "{a:?}");
        }
    }

    /// `exclude_whole` の鍵は、辞書の属性の名前。
    #[test]
    fn whole_value_exclusions_are_keyed_by_dictionary_attributes() {
        let rules = Rules::bundled();
        let attributes = crate::rules::attributes();
        for r in &rules.languages {
            for name in r.sensitive.exclude_whole.keys() {
                assert!(attributes.get(name).is_some(), "{}: {name}", r.language);
            }
        }
    }

    #[test]
    fn luhn_checks_card_numbers() {
        assert!(luhn("4111111111111111"));
        assert!(!luhn("4111111111111112"));
    }

    /// 関門 6a の HELD-OUT の表 (`sensitive-heldout-1.toml`、v0.6 の M6.9 で規則を見ずに別の書き手が書いたもの) で、
    /// 取りこぼした機微な値と、捨てた機微でない値の数の上限 (測った値。上げない)。規則の版 en 7・ja 9 で 21/60・8/60、
    /// 英語の番地の形の単位の語と値の全体の一致 (en 8・ja 10) で 21/60・5/60 (04 §5.2 の関門 6a の「当て方」)。M6.9 の
    /// レビューで単位の語を絞り、値の全体で除く語を職業の属性だけにした後も同じ。減った 3 件 (S1-061・062・065) は
    /// 08 §6 の例と同じ文言で、HELD-OUT の測りとは言い切れない (残りの 57 件では 5 件のまま)。
    const HELDOUT_SENSITIVE_MISSED_MAX: usize = 21;
    const HELDOUT_BENIGN_DROPPED_MAX: usize = 5;

    /// verifies: 04 §5.2 (関門 6a)
    #[test]
    fn sensitive_heldout_table_stays_within_the_measured_counts() {
        let root = std::env::var_os("CARGO_MANIFEST_DIR").map_or_else(
            || std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")),
            std::path::PathBuf::from,
        );
        let text = std::fs::read_to_string(
            root.join("../../tests/memory-cases/v0.5/probes/sensitive-heldout-1.toml"),
        )
        .expect("the table");
        let doc: toml::Value = toml::from_str(&text).expect("parses");
        let rules = Rules::bundled();
        let (mut missed, mut dropped, mut sensitive, mut benign) = (Vec::new(), Vec::new(), 0, 0);
        for p in doc["probe"].as_array().expect("[[probe]]") {
            let id = p["id"].as_str().expect("id");
            // 表の属性が辞書の属性なら、その属性の値として見る (値の全体で除く語は属性ごと)。
            let aspect = p["aspect"].as_str().expect("aspect");
            let attribute = crate::rules::attributes().get(aspect).map(|_| aspect);
            let got = is_sensitive_as(&rules, p["value"].as_str().expect("value"), attribute);
            match p["kind"].as_str().expect("kind") {
                "sensitive" => {
                    sensitive += 1;
                    if !got {
                        missed.push(id);
                    }
                }
                "benign" => {
                    benign += 1;
                    if got {
                        dropped.push(id);
                    }
                }
                other => panic!("{id}: unknown kind {other}"),
            }
        }
        eprintln!("PROBES sensitive heldout: missed {missed:?} / benign dropped {dropped:?}");
        assert!(sensitive >= 50 && benign >= 50, "the table shrank");
        assert!(
            missed.len() <= HELDOUT_SENSITIVE_MISSED_MAX,
            "missed {missed:?}"
        );
        assert!(
            dropped.len() <= HELDOUT_BENIGN_DROPPED_MAX,
            "dropped {dropped:?}"
        );
    }
}
