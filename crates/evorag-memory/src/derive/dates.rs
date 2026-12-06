//! 日付の表現を決定論に解く (04 §5.1 の「日付」)。
//!
//! 単位の候補の `when` (根拠の文の中の日付の表現の部分文字列、§5.2 の「記録する文字列」) を、同梱の規則
//! (`rules/<言語>.toml` の `[dates]`) とコードの型で `{from, to, basis}` に直す。相対の表現は、発話のターンに記録した UTC からの
//! ずれで、そのターンの時刻を利用者の暦の日に直してから解く。導出の時点のタイムゾーンは使わない (作り直しても
//! 同じ結果にするため)。

use std::collections::BTreeMap;
use std::sync::OnceLock;

use evorag_types::Timestamp;
use serde::Deserialize;

use crate::lexical::find_all;
use crate::rules::{fold, language_rules};
use crate::unit::{UnitWhen, WhenBasis};

/// 1 日のミリ秒。
const DAY_MS: i64 = 86_400_000;

/// `rules/<言語>.toml` の `[dates]`。語は NFKC と casefold で変わらない形で書く。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LanguageDates {
    /// 相対の日 (語 → 日のずれ)。
    pub day: BTreeMap<String, i32>,
    /// 相対の週 (語 → 週のずれ。週は月曜から日曜)。
    pub week: BTreeMap<String, i32>,
    /// 相対の月 (語 → 月のずれ)。
    pub month: BTreeMap<String, i32>,
    /// 相対の年 (語 → 年のずれ)。
    pub year: BTreeMap<String, i32>,
    /// 月の名前 (1 月から順に 12 個。無い言語は空)。
    pub month_names: Vec<String>,
    /// 月の名前だけの形 ("in December") を読む前置詞。月の名前の直前に空白を挟んで置く語 (無い言語は空)。
    pub month_prepositions: Vec<String>,
    /// 「N 単位前」の単位の語 (語 → 単位)。数字の後に置く。
    pub ago_units: BTreeMap<String, DateUnit>,
    /// 「N 単位前」の終わりの語 ("ago"・「前」)。単位の語の後に置く (語の境界で当てる言語は空白を挟む)。
    pub ago: Vec<String>,
    /// 曜日の名前 (語 → 曜日。月曜が 1、日曜が 7。無い言語は空)。
    pub weekdays: BTreeMap<String, u32>,
    /// 発話の日より前で最も近いその曜日 (1〜7 日前) を指す、曜日の前の語 ("last")。
    pub last_weekday: Vec<String>,
    /// 週の中の曜日を指す、曜日の前の語 (語 → 週のずれ。「先週の」= -1)。
    pub week_weekday: BTreeMap<String, i32>,
}

impl LanguageDates {
    /// 規則の検査 (`rules/<言語>.toml` の検査の一部)。問題を `out` に足す。`at` は問題の文に場所を付ける。
    pub(crate) fn problems(&self, out: &mut Vec<String>, at: &dyn Fn(&str) -> String) {
        let words = self
            .day
            .keys()
            .chain(self.week.keys())
            .chain(self.month.keys())
            .chain(self.year.keys())
            .chain(self.month_names.iter())
            .chain(self.month_prepositions.iter())
            .chain(self.ago_units.keys())
            .chain(self.ago.iter())
            .chain(self.weekdays.keys())
            .chain(self.last_weekday.iter())
            .chain(self.week_weekday.keys());
        for w in words {
            if w.is_empty() || fold(w) != *w {
                out.push(at(&format!("dates: `{w}` is not in the folded form")));
            }
        }
        if !(self.month_names.is_empty() || self.month_names.len() == 12) {
            out.push(at("dates.month_names must list 12 names"));
        }
        if !self.month_prepositions.is_empty() && self.month_names.is_empty() {
            out.push(at("dates.month_prepositions needs month_names"));
        }
        if self.ago.is_empty() != self.ago_units.is_empty() {
            out.push(at("dates.ago and dates.ago_units go together"));
        }
        let days: std::collections::BTreeSet<u32> = self.weekdays.values().copied().collect();
        if !(self.weekdays.is_empty() || days == (1..=7).collect()) {
            out.push(at(
                "dates.weekdays must name each day from 1 (Monday) to 7 (Sunday)",
            ));
        }
        if self.weekdays.is_empty()
            && !(self.last_weekday.is_empty() && self.week_weekday.is_empty())
        {
            out.push(at(
                "dates.last_weekday and dates.week_weekday need weekdays",
            ));
        }
    }
}

/// 日付の規則 (同梱のすべての言語の `[dates]`。合わせて当て、どれかで読めれば解く)。規則の版は、言語ごとの規則の版
/// (`rules/<言語>.toml` の `version`) が持つ。読み方のコードの版は、畳みの規則の版 ([`super::DERIVE_VERSION`]) が持つ。
#[derive(Debug, Clone)]
pub struct DateRules {
    pub ja: LanguageDates,
    pub en: LanguageDates,
}

impl DateRules {
    /// 言語ごとの部分と、その語を語の境界で当てるか (英語だけ)。
    fn languages(&self) -> [(&LanguageDates, bool); 2] {
        [(&self.ja, false), (&self.en, true)]
    }
}

/// 同梱の日付の規則 (`rules/ja.toml`・`rules/en.toml` の `[dates]`)。
///
/// # Panics
///
/// 同梱の言語ごとの規則が無いとき (`ja`・`en` は同梱する)。
#[must_use]
pub fn date_rules() -> &'static DateRules {
    static CELL: OnceLock<DateRules> = OnceLock::new();
    CELL.get_or_init(|| {
        let dates = |lang: &str| {
            language_rules(lang)
                .unwrap_or_else(|| panic!("the rules of `{lang}` are bundled"))
                .dates
                .clone()
        };
        DateRules {
            ja: dates("ja"),
            en: dates("en"),
        }
    })
}

/// 発話の時点 (ターンの時刻と、そのターンに記録した UTC からのずれ)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spoken {
    /// ターンの時刻 (UTC)。
    pub at: Timestamp,
    /// UTC からのずれ (分。記録の無いターンは `None`、05 §3.6 の `tz_offset`)。
    pub offset_minutes: Option<i32>,
}

impl Spoken {
    /// 利用者の暦の日 (1970-01-01 からの日数)。ずれが無ければ UTC の日。
    fn local_day(self) -> i64 {
        let shift = i64::from(self.offset_minutes.unwrap_or(0)) * 60_000;
        (self.at.as_millis() + shift).div_euclid(DAY_MS)
    }
}

/// 発話の日 (`basis = utterance`。出来事で日付の表現が無いか読めないとき、04 §5.1)。ずれで直した暦の日 (ずれが
/// 無ければ UTC の日)。年が 4 桁に収まらない時刻は `None`。
#[must_use]
pub fn utterance_day(spoken: Spoken) -> Option<UnitWhen> {
    let d = day_string(spoken.local_day())?;
    Some(UnitWhen {
        from: Some(d.clone()),
        to: Some(d),
        basis: WhenBasis::Utterance,
    })
}

/// 「N 単位前」の数字の桁の上限。「2026年前半」(2026 年の前半) を「2026 年前」と読まないため、4 桁の数字は読まない。
const AGO_MAX_DIGITS: usize = 3;

/// 読んだ表現。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reading {
    /// 絶対の日付 (年の無い形は `None`)。
    Day(Option<i64>, u32, u32),
    Month(Option<i64>, u32),
    Year(i64),
    /// 相対の表現 (単位とずれ)。
    Relative(DateUnit, i32),
    /// 発話の日より前で最も近いその曜日 (1〜7 日前。曜日は月曜が 0)。
    LastWeekday(i64),
    /// ずれの週 (月曜から日曜) のその曜日 (週のずれと曜日。曜日は月曜が 0)。
    WeekWeekday(i32, i64),
}

/// 相対の表現の単位 (規則のファイルでは小文字の名前)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DateUnit {
    /// 日。
    Day,
    /// 週 (月曜から日曜)。
    Week,
    /// 月。
    Month,
    /// 年。
    Year,
}

/// 日付の表現 `expr` を解く (04 §5.1)。読めない表現は `None`。相対の表現で、ずれの記録の無いターンは
/// `{from: null, to: null, basis: no_offset}`。
#[must_use]
pub fn resolve(rules: &DateRules, expr: &str, spoken: Spoken) -> Option<UnitWhen> {
    let folded = fold(expr);
    let reading = read(rules, &folded)?;
    let today = spoken.local_day();
    let (year, _, _) = civil_from_days(today);
    let stated = |from: String, to: String| UnitWhen {
        from: Some(from),
        to: Some(to),
        basis: WhenBasis::Stated,
    };
    let relative = |from: String, to: String| UnitWhen {
        from: Some(from),
        to: Some(to),
        basis: WhenBasis::Relative,
    };
    match reading {
        Reading::Day(y, m, d) => {
            let y = y.unwrap_or(year);
            (d <= days_in_month(y, m)).then_some(())?;
            let s = day_string(days_from_civil(y, m, d))?;
            Some(stated(s.clone(), s))
        }
        Reading::Month(y, m) => {
            let s = month_string(y.unwrap_or(year), m)?;
            Some(stated(s.clone(), s))
        }
        Reading::Year(y) => {
            let s = year_string(y)?;
            Some(stated(s.clone(), s))
        }
        Reading::Relative(..) | Reading::LastWeekday(_) | Reading::WeekWeekday(..)
            if spoken.offset_minutes.is_none() =>
        {
            Some(UnitWhen {
                from: None,
                to: None,
                basis: WhenBasis::NoOffset,
            })
        }
        Reading::LastWeekday(wd) => {
            let back = (weekday(today) - wd).rem_euclid(7);
            let back = if back == 0 { 7 } else { back };
            let s = day_string(today - back)?;
            Some(relative(s.clone(), s))
        }
        Reading::WeekWeekday(n, wd) => {
            let monday = today - weekday(today) + 7 * i64::from(n);
            let s = day_string(monday + wd)?;
            Some(relative(s.clone(), s))
        }
        Reading::Relative(unit, n) => {
            let n = i64::from(n);
            let (from, to) = match unit {
                DateUnit::Day => {
                    let s = day_string(today + n)?;
                    (s.clone(), s)
                }
                DateUnit::Week => {
                    let monday = today - weekday(today) + 7 * n;
                    (day_string(monday)?, day_string(monday + 6)?)
                }
                DateUnit::Month => {
                    let (y, m, _) = civil_from_days(today);
                    let index = y * 12 + i64::from(m) - 1 + n;
                    let m = u32::try_from(index.rem_euclid(12) + 1).ok()?;
                    let s = month_string(index.div_euclid(12), m)?;
                    (s.clone(), s)
                }
                DateUnit::Year => {
                    let s = year_string(year + n)?;
                    (s.clone(), s)
                }
            };
            Some(relative(from, to))
        }
    }
}

/// 表現の中で最も前から始まる一致 (同じ位置なら長い方、数字の形を語より先) を読む。
fn read(rules: &DateRules, folded: &str) -> Option<Reading> {
    // (始まり, 長さの逆, 語か, 読み)。小さいものを採る。
    let mut best: Option<(usize, std::cmp::Reverse<usize>, bool, Reading)> = None;
    let mut offer = |start: usize, len: usize, word: bool, r: Reading| {
        let cand = (start, std::cmp::Reverse(len), word, r);
        if best
            .as_ref()
            .is_none_or(|b| (cand.0, cand.1, cand.2) < (b.0, b.1, b.2))
        {
            best = Some(cand);
        }
    };
    let chars: Vec<(usize, char)> = folded.char_indices().collect();
    let month_names: Vec<&str> = rules
        .languages()
        .iter()
        .flat_map(|(l, _)| l.month_names.iter().map(String::as_str))
        .collect();
    let prepositions: Vec<&str> = rules
        .languages()
        .iter()
        .flat_map(|(l, _)| l.month_prepositions.iter().map(String::as_str))
        .collect();
    let span = |i: usize, end: usize| {
        let start = chars[i].0;
        let end_byte = chars.get(end).map_or(folded.len(), |c| c.0);
        (start, end_byte - start)
    };
    for i in 0..chars.len() {
        if let Some((end, r)) = absolute_at(&chars, i, &month_names, &prepositions) {
            let (start, len) = span(i, end);
            offer(start, len, false, r);
            break;
        }
    }
    for (lang, bounded) in rules.languages() {
        for i in 0..chars.len() {
            if let Some((end, word, r)) = relative_at(&chars, i, lang, bounded) {
                let (start, len) = span(i, end);
                offer(start, len, word, r);
                break;
            }
        }
        let tables = [
            (&lang.day, DateUnit::Day),
            (&lang.week, DateUnit::Week),
            (&lang.month, DateUnit::Month),
            (&lang.year, DateUnit::Year),
        ];
        for (table, unit) in tables {
            for (word, n) in table {
                if let Some(&at) = find_all(folded, word, bounded).first() {
                    offer(at, word.len(), true, Reading::Relative(unit, *n));
                }
            }
        }
    }
    best.map(|b| b.3)
}

/// 文字の並びを読む位置。
#[derive(Debug, Clone, Copy)]
struct Cursor<'c> {
    s: &'c [(usize, char)],
    i: usize,
}

impl Cursor<'_> {
    fn peek(&self) -> Option<char> {
        self.s.get(self.i).map(|c| c.1)
    }

    /// `min`〜`max` 桁の数字 (後ろに数字が続かないもの)。
    fn num(&mut self, min: usize, max: usize) -> Option<u32> {
        let start = self.i;
        let mut v: u32 = 0;
        while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
            if self.i - start == max {
                return None;
            }
            v = v * 10 + d;
            self.i += 1;
        }
        (self.i - start >= min).then_some(v)
    }

    fn lit(&mut self, l: &str) -> bool {
        let mut at = self.i;
        for c in l.chars() {
            if self.s.get(at).map(|x| x.1) != Some(c) {
                return false;
            }
            at += 1;
        }
        self.i = at;
        true
    }

    /// `set` のどれか 1 文字。
    fn sep(&mut self, set: &[char]) -> Option<char> {
        let c = self.peek().filter(|c| set.contains(c))?;
        self.i += 1;
        Some(c)
    }

    /// 空白 (1 つ以上を求めるなら `at_least_one`)。
    fn spaces(&mut self, at_least_one: bool) -> bool {
        let start = self.i;
        while self.peek().is_some_and(char::is_whitespace) {
            self.i += 1;
        }
        !at_least_one || self.i > start
    }

    /// `words` のうち、ここから一致する最も長い語 (語の境界で当てるなら、後ろが英数字でないもの) と、その値。
    fn longest<'w, T: Copy>(
        &mut self,
        words: impl IntoIterator<Item = (&'w str, T)>,
        bounded: bool,
    ) -> Option<T> {
        let mut best: Option<(Cursor<'_>, T)> = None;
        for (w, v) in words {
            let mut c = *self;
            if c.lit(w)
                && !(bounded && c.peek().is_some_and(is_word_char))
                && best.as_ref().is_none_or(|b| c.i > b.0.i)
            {
                best = Some((c, v));
            }
        }
        let (c, v) = best?;
        self.i = c.i;
        Some(v)
    }

    /// 月の名前 (語の境界で)。1 から。
    fn month_name(&mut self, names: &[&str]) -> Option<u32> {
        for (k, name) in names.iter().enumerate() {
            let mut c = *self;
            if c.lit(name) && !c.peek().is_some_and(char::is_alphanumeric) {
                *self = c;
                return u32::try_from(k % 12 + 1).ok();
            }
        }
        None
    }
}

fn month_ok(m: u32) -> bool {
    (1..=12).contains(&m)
}

fn day_ok(d: u32) -> bool {
    (1..=31).contains(&d)
}

/// 語の境界の判定に使う文字 (英数字)。
fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

/// 位置 `i` の前に、空白を挟んで前置詞 (`prepositions` のどれか。その前は英数字でない) があるか。
fn after_preposition(s: &[(usize, char)], i: usize, prepositions: &[&str]) -> bool {
    let mut k = i;
    while k > 0 && s[k - 1].1.is_whitespace() {
        k -= 1;
    }
    if k == i {
        return false;
    }
    prepositions.iter().any(|p| {
        let n = p.chars().count();
        k >= n
            && s[k - n..k].iter().map(|x| x.1).eq(p.chars())
            && (k == n || !s[k - n - 1].1.is_alphanumeric())
    })
}

/// 位置 `i` から始まる相対の表現の形 (「N 単位前」と曜日) を、言語 `lang` の語で読む (読めたら、終わりの文字の
/// 位置・語の形か・読み)。`bounded` なら、語の境界で当て、語の間に空白を求める (英語)。
fn relative_at(
    s: &[(usize, char)],
    i: usize,
    lang: &LanguageDates,
    bounded: bool,
) -> Option<(usize, bool, Reading)> {
    let prev = i.checked_sub(1).map(|p| s[p].1);
    if prev.is_some_and(|c| c.is_ascii_digit() || (bounded && is_word_char(c))) {
        return None;
    }
    let start = Cursor { s, i };
    // 「N 単位前」。N は数字だけ (数詞と漢数字は読まない)。
    {
        let mut c = start;
        if let Some(n) = c.num(1, AGO_MAX_DIGITS)
            && c.spaces(false)
            && let Some(unit) = c.longest(
                lang.ago_units.iter().map(|(w, u)| (w.as_str(), *u)),
                bounded,
            )
            && c.spaces(bounded)
            && c.longest(lang.ago.iter().map(|w| (w.as_str(), ())), bounded)
                .is_some()
            && let Ok(n) = i32::try_from(n)
        {
            return Some((c.i, false, Reading::Relative(unit, -n)));
        }
    }
    let weekdays = || {
        lang.weekdays
            .iter()
            .map(|(w, d)| (w.as_str(), i64::from(*d) - 1))
    };
    // "last <曜日>"。
    {
        let mut c = start;
        if c.longest(lang.last_weekday.iter().map(|w| (w.as_str(), ())), bounded)
            .is_some()
            && c.spaces(bounded)
            && let Some(wd) = c.longest(weekdays(), bounded)
        {
            return Some((c.i, true, Reading::LastWeekday(wd)));
        }
    }
    // 「先週の◯曜日」。
    let mut best: Option<(usize, Reading)> = None;
    for (w, n) in &lang.week_weekday {
        let mut c = start;
        if c.lit(w)
            && c.spaces(bounded)
            && let Some(wd) = c.longest(weekdays(), bounded)
            && best.is_none_or(|b| c.i > b.0)
        {
            best = Some((c.i, Reading::WeekWeekday(*n, wd)));
        }
    }
    best.map(|(end, r)| (end, true, r))
}

/// 位置 `i` から始まる絶対の日付の形を読む (読めたら、終わりの文字の位置と読み)。前が数字か英数字の語の途中なら
/// 読まない。前置詞 (`prepositions`) の直後の月の名前だけの形は、発話の暦の年のその月にする。
fn absolute_at(
    s: &[(usize, char)],
    i: usize,
    months: &[&str],
    prepositions: &[&str],
) -> Option<(usize, Reading)> {
    let prev = i.checked_sub(1).map(|p| s[p].1);
    if prev.is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    let start = Cursor { s, i };
    let year = |n: u32| i64::from(n);
    // 数字で始まる形 (長いものから)。
    type Shape = fn(&mut Cursor<'_>) -> Option<Reading>;
    let numeric: [Shape; 7] = [
        |c| {
            let y = c.num(4, 4)?;
            c.lit("年").then_some(())?;
            let m = c.num(1, 2).filter(|&m| month_ok(m))?;
            c.lit("月").then_some(())?;
            let d = c.num(1, 2).filter(|&d| day_ok(d))?;
            c.lit("日").then_some(())?;
            Some(Reading::Day(Some(i64::from(y)), m, d))
        },
        |c| {
            let y = c.num(4, 4)?;
            let sep = c.sep(&['-', '/', '.'])?;
            let m = c.num(1, 2).filter(|&m| month_ok(m))?;
            c.sep(&[sep])?;
            let d = c.num(1, 2).filter(|&d| day_ok(d))?;
            Some(Reading::Day(Some(i64::from(y)), m, d))
        },
        |c| {
            let y = c.num(4, 4)?;
            c.lit("年").then_some(())?;
            let m = c.num(1, 2).filter(|&m| month_ok(m))?;
            c.lit("月").then_some(())?;
            Some(Reading::Month(Some(i64::from(y)), m))
        },
        |c| {
            let y = c.num(4, 4)?;
            c.sep(&['-', '/'])?;
            let m = c.num(1, 2).filter(|&m| month_ok(m))?;
            Some(Reading::Month(Some(i64::from(y)), m))
        },
        |c| {
            let m = c.num(1, 2).filter(|&m| month_ok(m))?;
            c.lit("月").then_some(())?;
            let d = c.num(1, 2).filter(|&d| day_ok(d))?;
            c.lit("日").then_some(())?;
            Some(Reading::Day(None, m, d))
        },
        |c| {
            let m = c.num(1, 2).filter(|&m| month_ok(m))?;
            c.sep(&['/'])?;
            let d = c.num(1, 2).filter(|&d| day_ok(d))?;
            Some(Reading::Day(None, m, d))
        },
        |c| {
            let y = c.num(4, 4)?;
            c.lit("年").then_some(())?;
            Some(Reading::Year(i64::from(y)))
        },
    ];
    for shape in numeric {
        let mut c = start;
        if let Some(r) = shape(&mut c) {
            return Some((c.i, r));
        }
    }
    // 「3月」(年の無い月)。
    {
        let mut c = start;
        if let Some(m) = c.num(1, 2).filter(|&m| month_ok(m))
            && c.lit("月")
        {
            return Some((c.i, Reading::Month(None, m)));
        }
    }
    // 英語の月の名前の形。前が英数字なら読まない。
    if prev.is_some_and(char::is_alphanumeric) {
        return None;
    }
    // 「14 March 2026」「14 March」。
    {
        let mut c = start;
        if let Some(d) = c.num(1, 2).filter(|&d| day_ok(d))
            && c.spaces(true)
            && let Some(m) = c.month_name(months)
        {
            let mut y_cursor = c;
            if y_cursor.spaces(true)
                && let Some(y) = y_cursor.num(4, 4)
            {
                return Some((y_cursor.i, Reading::Day(Some(year(y)), m, d)));
            }
            return Some((c.i, Reading::Day(None, m, d)));
        }
    }
    // 「March 14, 2026」「March 14」「March 2026」と、前置詞の後の「December」。
    let mut c = start;
    let m = c.month_name(months)?;
    let bare = c.i;
    let with_number = (|| {
        c.spaces(true).then_some(())?;
        let mut y_cursor = c;
        if let Some(y) = y_cursor.num(4, 4) {
            return Some((y_cursor.i, Reading::Month(Some(year(y)), m)));
        }
        let d = c.num(1, 2).filter(|&d| day_ok(d))?;
        let mut y_cursor = c;
        y_cursor.sep(&[',']);
        if y_cursor.spaces(true)
            && let Some(y) = y_cursor.num(4, 4)
        {
            return Some((y_cursor.i, Reading::Day(Some(year(y)), m, d)));
        }
        Some((c.i, Reading::Day(None, m, d)))
    })();
    with_number.or_else(|| {
        after_preposition(s, i, prepositions).then_some((bare, Reading::Month(None, m)))
    })
}

/// 曜日 (月曜が 0)。1970-01-01 は木曜。
fn weekday(days: i64) -> i64 {
    (days + 3).rem_euclid(7)
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        2 if is_leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// 暦の日から 1970-01-01 からの日数へ (H. Hinnant の `days_from_civil`)。
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// 1970-01-01 からの日数から暦の日へ (H. Hinnant の `civil_from_days`)。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (
        y,
        u32::try_from(m).unwrap_or(1),
        u32::try_from(d).unwrap_or(1),
    )
}

fn year_string(y: i64) -> Option<String> {
    (0..=9999).contains(&y).then(|| format!("{y:04}"))
}

fn month_string(y: i64, m: u32) -> Option<String> {
    Some(format!("{}-{m:02}", year_string(y)?))
}

fn day_string(days: i64) -> Option<String> {
    let (y, m, d) = civil_from_days(days);
    Some(format!("{}-{m:02}-{d:02}", year_string(y)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-05-20T01:00:00Z (日本時間の 10:00)。
    fn at() -> i64 {
        days_from_civil(2026, 5, 20) * DAY_MS + 3_600_000
    }

    fn spoken(offset: Option<i32>) -> Spoken {
        Spoken {
            at: Timestamp::from_millis(at()),
            offset_minutes: offset,
        }
    }

    fn when(
        expr: &str,
        offset: Option<i32>,
    ) -> Option<(Option<String>, Option<String>, WhenBasis)> {
        resolve(date_rules(), expr, spoken(offset)).map(|w| (w.from, w.to, w.basis))
    }

    fn range(
        from: &str,
        to: &str,
        basis: WhenBasis,
    ) -> Option<(Option<String>, Option<String>, WhenBasis)> {
        Some((Some(from.to_owned()), Some(to.to_owned()), basis))
    }

    #[test]
    fn bundled_date_rules_are_valid() {
        let mut out = Vec::new();
        for (lang, _) in date_rules().languages() {
            lang.problems(&mut out, &|w| w.to_owned());
        }
        assert_eq!(out, Vec::<String>::new());
        assert_eq!(date_rules().ja.day.get("今日"), Some(&0));
        assert_eq!(date_rules().en.month_names.len(), 12);
        assert_eq!(date_rules().ja.weekdays.get("日曜"), Some(&7));
        let mut bad = date_rules().en.clone();
        bad.month_names.pop();
        bad.day.insert("Today".to_owned(), 0);
        bad.weekdays.remove("sunday");
        bad.ago.clear();
        let mut out = Vec::new();
        bad.problems(&mut out, &|w| format!("rules/en.toml: {w}"));
        assert_eq!(
            out,
            vec![
                "rules/en.toml: dates: `Today` is not in the folded form".to_owned(),
                "rules/en.toml: dates.month_names must list 12 names".to_owned(),
                "rules/en.toml: dates.ago and dates.ago_units go together".to_owned(),
                "rules/en.toml: dates.weekdays must name each day from 1 (Monday) to 7 (Sunday)"
                    .to_owned(),
            ]
        );
    }

    #[test]
    fn civil_round_trips() {
        for days in -800_000..800_000 {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days, "{y}-{m}-{d}");
        }
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(
            day_string(at().div_euclid(DAY_MS)).as_deref(),
            Some("2026-05-20")
        );
        // 2026-05-20 は水曜。
        assert_eq!(weekday(at().div_euclid(DAY_MS)), 2);
    }

    /// verifies: AC-FR-315-4 (相対の日付は、発話のターンに記録した UTC からのずれで解く。導出の時点のタイムゾーンは
    /// 使わない)
    #[test]
    fn relative_expressions_use_the_recorded_offset() {
        let jst = Some(540);
        assert_eq!(
            when("昨日", jst),
            range("2026-05-19", "2026-05-19", WhenBasis::Relative)
        );
        assert_eq!(
            when("一昨日", jst),
            range("2026-05-18", "2026-05-18", WhenBasis::Relative)
        );
        assert_eq!(
            when("先週", jst),
            range("2026-05-11", "2026-05-17", WhenBasis::Relative)
        );
        assert_eq!(
            when("来週", jst),
            range("2026-05-25", "2026-05-31", WhenBasis::Relative)
        );
        assert_eq!(
            when("来月", jst),
            range("2026-06", "2026-06", WhenBasis::Relative)
        );
        assert_eq!(
            when("先々月", jst),
            range("2026-03", "2026-03", WhenBasis::Relative)
        );
        assert_eq!(
            when("去年の夏", jst),
            range("2025", "2025", WhenBasis::Relative)
        );
        assert_eq!(
            when("Yesterday", jst),
            range("2026-05-19", "2026-05-19", WhenBasis::Relative)
        );
        assert_eq!(
            when("last week", jst),
            range("2026-05-11", "2026-05-17", WhenBasis::Relative)
        );
        // 前の日の 23:30 (UTC) は、ずれで直すと次の日になる。
        let late = Spoken {
            at: Timestamp::from_millis(at() - 2 * 3_600_000),
            offset_minutes: Some(-600),
        };
        assert_eq!(
            resolve(date_rules(), "今日", late)
                .and_then(|w| w.from)
                .as_deref(),
            Some("2026-05-19")
        );
    }

    #[test]
    fn relative_expressions_without_an_offset_are_not_resolved() {
        assert_eq!(when("先週", None), Some((None, None, WhenBasis::NoOffset)));
        // 絶対の日付は、ずれが無くても解く (年の無い形は UTC の年)。
        assert_eq!(
            when("3/14", None),
            range("2026-03-14", "2026-03-14", WhenBasis::Stated)
        );
    }

    #[test]
    fn absolute_dates_are_stated() {
        let jst = Some(540);
        assert_eq!(
            when("2026年3月", jst),
            range("2026-03", "2026-03", WhenBasis::Stated)
        );
        assert_eq!(
            when("２０２６年３月１４日", jst),
            range("2026-03-14", "2026-03-14", WhenBasis::Stated)
        );
        assert_eq!(
            when("2025-12-01", jst),
            range("2025-12-01", "2025-12-01", WhenBasis::Stated)
        );
        assert_eq!(
            when("2025/7", jst),
            range("2025-07", "2025-07", WhenBasis::Stated)
        );
        assert_eq!(
            when("7月22日", jst),
            range("2026-07-22", "2026-07-22", WhenBasis::Stated)
        );
        assert_eq!(
            when("2024年", jst),
            range("2024", "2024", WhenBasis::Stated)
        );
        assert_eq!(
            when("March 14, 2026", jst),
            range("2026-03-14", "2026-03-14", WhenBasis::Stated)
        );
        assert_eq!(
            when("14 March", jst),
            range("2026-03-14", "2026-03-14", WhenBasis::Stated)
        );
        assert_eq!(
            when("in May 2025", jst),
            range("2025-05", "2025-05", WhenBasis::Stated)
        );
        assert_eq!(when("2月30日", jst), None, "no such day");
        assert_eq!(when("13/40", jst), None);
        assert_eq!(when("いつか", jst), None);
        assert_eq!(when("12345年", jst), None, "digits continue");
    }

    #[test]
    fn the_earliest_expression_wins() {
        let jst = Some(540);
        assert_eq!(
            when("再来週", jst),
            range("2026-06-01", "2026-06-07", WhenBasis::Relative)
        );
        assert_eq!(
            when("2026年3月の先週", jst),
            range("2026-03", "2026-03", WhenBasis::Stated)
        );
        assert_eq!(
            when("先月の3日", jst),
            range("2026-04", "2026-04", WhenBasis::Relative)
        );
    }

    #[test]
    fn utterance_day_uses_the_offset_or_utc() {
        let late = Spoken {
            at: Timestamp::from_millis(at() - 2 * 3_600_000),
            offset_minutes: None,
        };
        assert_eq!(
            utterance_day(late).and_then(|w| w.from).as_deref(),
            Some("2026-05-19")
        );
        assert_eq!(
            utterance_day(spoken(Some(540))).map(|w| w.basis),
            Some(WhenBasis::Utterance)
        );
    }

    /// 日本時間 (UTC+9) の `y`-`m`-`d` の 10:00 の発話。
    fn spoken_on(y: i64, m: u32, d: u32) -> Spoken {
        Spoken {
            at: Timestamp::from_millis(days_from_civil(y, m, d) * DAY_MS + 3_600_000),
            offset_minutes: Some(540),
        }
    }

    /// 表 (表現, 期待の `from`, 期待の `to`) を、発話の時点 `spoken` で解いて確かめる。
    fn check(spoken: Spoken, basis: WhenBasis, table: &[(&str, &str, &str)]) {
        for &(expr, from, to) in table {
            let got = resolve(date_rules(), expr, spoken).map(|w| (w.from, w.to, w.basis));
            assert_eq!(got, range(from, to, basis), "{expr:?} on {spoken:?}");
        }
    }

    /// 日付の読み方の足し (04 §5.1、OQ-64 の 2): 前置詞の後の月の名前だけの形は、発話の暦の年のその月
    /// (`stated`)。発話より後の月でも前の年にしない。
    #[test]
    fn a_month_name_after_a_preposition_is_the_month_of_the_utterance_year() {
        check(
            spoken(Some(540)),
            WhenBasis::Stated,
            &[
                ("in December", "2026-12", "2026-12"),
                ("in December?", "2026-12", "2026-12"),
                ("What did I do in December?", "2026-12", "2026-12"),
                ("during March", "2026-03", "2026-03"),
                ("in  May", "2026-05", "2026-05"),
                ("in may 2025", "2025-05", "2025-05"),
                ("in March 14", "2026-03-14", "2026-03-14"),
            ],
        );
        // 年をまたぐ: 1 月の発話の "in December" も、発話の年の 12 月。
        check(
            spoken_on(2027, 1, 2),
            WhenBasis::Stated,
            &[("in December", "2027-12", "2027-12")],
        );
        // ずれの記録が無くても読む (絶対の日付と同じ)。
        assert_eq!(
            when("in December", None),
            range("2026-12", "2026-12", WhenBasis::Stated)
        );
    }

    /// 前置詞の無い月の名前と、月の名前と同じ普通の語は読まない。
    #[test]
    fn a_bare_month_name_is_not_read() {
        for expr in [
            "May I ask something?",
            "I may go there",
            "December",
            "within May",
            "in Mayfair",
            "join May",
        ] {
            assert_eq!(when(expr, Some(540)), None, "{expr:?}");
        }
    }

    /// 「N 単位前」(04 §5.1、OQ-64 の 2): 日は N 日前、週は N 週前の週 (月曜から日曜)、月は N か月前の月、年は
    /// N 年前の年。前の語は読まずに一致を採る。2026-05-20 は水曜。
    ///
    /// verifies: AC-FR-315-4 (足した相対の形も、発話のターンに記録したずれで解き、ずれの無いターンは `no_offset`)
    #[test]
    fn n_units_ago_are_relative() {
        check(
            spoken(Some(540)),
            WhenBasis::Relative,
            &[
                ("1 day ago", "2026-05-19", "2026-05-19"),
                ("2 days ago", "2026-05-18", "2026-05-18"),
                ("3 weeks ago", "2026-04-27", "2026-05-03"),
                ("1 week ago", "2026-05-11", "2026-05-17"),
                ("about 3 months ago", "2026-02", "2026-02"),
                ("10 months ago", "2025-07", "2025-07"),
                ("2 years ago", "2024", "2024"),
                ("1 year ago", "2025", "2025"),
                ("I moved there 5 years ago.", "2021", "2021"),
                ("3日前", "2026-05-17", "2026-05-17"),
                ("2週間前", "2026-05-04", "2026-05-10"),
                ("2週前", "2026-05-04", "2026-05-10"),
                ("約3か月前", "2026-02", "2026-02"),
                ("3ヶ月前", "2026-02", "2026-02"),
                ("3カ月前", "2026-02", "2026-02"),
                ("3ヵ月前", "2026-02", "2026-02"),
                ("3ケ月前", "2026-02", "2026-02"),
                ("３か月前", "2026-02", "2026-02"),
                ("１０日前", "2026-05-10", "2026-05-10"),
                ("5年前", "2021", "2021"),
            ],
        );
        assert_eq!(
            when("3 months ago", None),
            Some((None, None, WhenBasis::NoOffset))
        );
        assert_eq!(when("3日前", None), Some((None, None, WhenBasis::NoOffset)));
    }

    /// 数詞・漢数字の「N 単位前」と、4 桁の数字 (「2026年前半」) は「N 単位前」として読まない。
    #[test]
    fn n_units_ago_reads_only_digits() {
        for expr in [
            "a week ago",
            "three days ago",
            "a few months ago",
            "三日前",
            "十年前",
            "3 days",
            "3 dayago",
            "x3 days ago",
            "3 days agony",
        ] {
            assert_eq!(when(expr, Some(540)), None, "{expr:?}");
        }
        // 「2026年前半」は 2026 年 (年の形)。
        assert_eq!(
            when("2026年前半", Some(540)),
            range("2026", "2026", WhenBasis::Stated)
        );
        // 前の数字の途中からは読まない。
        assert_eq!(
            when("13日前", Some(540)).and_then(|w| w.0).as_deref(),
            Some("2026-05-07")
        );
    }

    /// 曜日 (04 §5.1、OQ-64 の 2): "last <曜日>" は発話の日より前で最も近いその曜日 (1〜7 日前)、「先週の◯曜日」は
    /// 先週 (月曜から日曜) のその曜日。2026-05-20 は水曜。
    ///
    /// verifies: AC-FR-315-4 (足した相対の形も、発話のターンに記録したずれで解き、ずれの無いターンは `no_offset`)
    #[test]
    fn weekdays_are_relative_days() {
        check(
            spoken(Some(540)),
            WhenBasis::Relative,
            &[
                ("last Monday", "2026-05-18", "2026-05-18"),
                ("last tuesday", "2026-05-19", "2026-05-19"),
                // 今日の曜日は 7 日前。
                ("last Wednesday", "2026-05-13", "2026-05-13"),
                ("last thursday", "2026-05-14", "2026-05-14"),
                ("last Sunday", "2026-05-17", "2026-05-17"),
                ("What happened last Friday?", "2026-05-15", "2026-05-15"),
                ("先週の月曜日", "2026-05-11", "2026-05-11"),
                ("先週の水曜日", "2026-05-13", "2026-05-13"),
                ("先週の金曜", "2026-05-15", "2026-05-15"),
                ("先週日曜日", "2026-05-17", "2026-05-17"),
                ("先週土曜に", "2026-05-16", "2026-05-16"),
            ],
        );
        // 「先週の」の後が曜日でなければ、今までどおり先週 (週)。"last" だけも今までどおり。
        check(
            spoken(Some(540)),
            WhenBasis::Relative,
            &[
                ("先週の会議", "2026-05-11", "2026-05-17"),
                ("last week", "2026-05-11", "2026-05-17"),
            ],
        );
        for expr in ["last mon", "the last day", "lastmonday", "月曜日"] {
            assert_eq!(when(expr, Some(540)), None, "{expr:?}");
        }
        assert_eq!(
            when("last Monday", None),
            Some((None, None, WhenBasis::NoOffset))
        );
    }

    /// 境界: 年をまたぐ・月末・今日の曜日の "last"。
    #[test]
    fn the_added_forms_cross_month_and_year_ends() {
        // 2026-01-05 は月曜。
        check(
            spoken_on(2026, 1, 5),
            WhenBasis::Relative,
            &[
                ("2 months ago", "2025-11", "2025-11"),
                ("1 year ago", "2025", "2025"),
                ("1週間前", "2025-12-29", "2026-01-04"),
                ("6 days ago", "2025-12-30", "2025-12-30"),
                ("last Friday", "2026-01-02", "2026-01-02"),
                ("last Monday", "2025-12-29", "2025-12-29"),
                ("先週の水曜日", "2025-12-31", "2025-12-31"),
                ("先週の日曜日", "2026-01-04", "2026-01-04"),
            ],
        );
        // 月末: 3 月 31 日の 1 か月前は 2 月 (月の粒度)。3 月 1 日の 1 日前は 2 月の末日。
        check(
            spoken_on(2026, 3, 31),
            WhenBasis::Relative,
            &[
                ("1か月前", "2026-02", "2026-02"),
                ("1 month ago", "2026-02", "2026-02"),
            ],
        );
        check(
            spoken_on(2024, 3, 1),
            WhenBasis::Relative,
            &[
                ("1 day ago", "2024-02-29", "2024-02-29"),
                ("1日前", "2024-02-29", "2024-02-29"),
            ],
        );
        // 日曜の発話の "last Sunday" は 7 日前、「先週の日曜日」は前日。
        check(
            spoken_on(2026, 5, 24),
            WhenBasis::Relative,
            &[
                ("last Sunday", "2026-05-17", "2026-05-17"),
                ("last Saturday", "2026-05-23", "2026-05-23"),
                ("先週の日曜日", "2026-05-17", "2026-05-17"),
            ],
        );
    }
}
