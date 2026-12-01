//! 辞書の属性の一覧と、関門・読み取り・訂正・日付の規則 (同梱の TOML) を読む。
//!
//! 仕様: 04 §5.1 (辞書・日付)、04 §5.2 (前のふるいと関門)、04 §5.3 (置き換えの条件)、04 §6 (訂正の型)。
//! ここは読むことと形の検査だけを持ち、規則を当てる処理は持たない (関門は `b3`、日付は `derive::dates`)。
//!
//! 同梱のファイル:
//! - `attributes.toml`: 属性の一覧と、辞書の v0.5 の宣言 (`[dictionary]`)。属性は足すだけにする (名前は記録に
//!   残るため)。
//! - `rules/common.toml`: 言語に依らない規則 (制御文字・表の区切り・URL・役割の詐称・関門 5 の応答する側を表す語)。
//! - `rules/<言語>.toml`: 言語ごとの規則。`[safety]`・`[prefilter].greetings`・`[polarity]`・`[sensitive]`・`[dates]`
//!   は全言語を合わせて当て、ほかは根拠の言語で選んで当てる。
//!
//! v0.5 で足した規則 (関門 3b・5・6 の値の位置の節・6a) と辞書の宣言、日付の規則は、M5.5 で旧エンジンを外したときに
//! `rules/b3.toml`・`rules/dates.toml` からここへ移した (04 §5.2 の「規則のファイルの移し」。中身と当て方は同じ)。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use serde::Deserialize;
use unicode_normalization::UnicodeNormalization;

use crate::b3::Sensitive;
use crate::derive::dates::LanguageDates;
use crate::unit::UnitLayer;

/// 値の長さの上限の最大 (04 §5.1 の既定 200 文字)。
pub const MAX_VALUE_CHARS: u16 = 200;

/// 同梱する規則の言語 (プロンプトの言語と同じ、07 §6.1)。
pub const RULE_LANGUAGES: &[&str] = &["ja", "en"];

/// Unicode の一般カテゴリの名前 (2 文字)。`forbidden_categories` の検査に使う。
const GENERAL_CATEGORIES: &[&str] = &[
    "Lu", "Ll", "Lt", "Lm", "Lo", "Mn", "Mc", "Me", "Nd", "Nl", "No", "Pc", "Pd", "Ps", "Pe", "Pi",
    "Pf", "Po", "Sm", "Sc", "Sk", "So", "Zs", "Zl", "Zp", "Cc", "Cf", "Cs", "Co", "Cn",
];

/// 規則の語を照合の前にそろえる形 (NFKC → 完全な case folding、04 §5.2)。規則の語はこの形で変わらない
/// ように書く。
pub(crate) fn fold(s: &str) -> String {
    let nfkc: String = s.nfkc().collect();
    unicase::UniCase::unicode(nfkc.as_str()).to_folded_case()
}

/// 単値か多値か (04 §5.3)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Cardinality {
    /// 今の値は 1 つ。新しい値は置き換えの条件を満たしたときだけ古い値を置き換える。
    Single,
    /// 並べて持つ。古い値が特定できたときだけ、その 1 件を置き換える。
    Multi,
}

/// 属性 1 つ (04 §5.1)。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attribute {
    /// 属性の名前 (英小文字・数字・`_`)。記録とプロンプトの両方で使う。
    pub name: String,
    pub cardinality: Cardinality,
    /// 値の長さの上限 (文字数)。
    pub max_chars: u16,
    /// 事実の表に入れる優先の順。小さいほど先 (04 §5.4)。
    pub priority: u32,
    /// 利用者本人 (`self`) 以外の主語にも使えるか。
    pub other_subjects: bool,
    /// 抽出のプロンプトに書く説明 (プロンプトの言語 → 文)。
    pub describe: BTreeMap<String, String>,
    /// 手がかりの語を求めるか (04 §5.2 の関門 3a の `no_cue`)。`true` なら、値の位置が掛かる文に、言語の規則の
    /// `[reading]` の `<属性>_cue` の語 (同梱のすべての言語) のどれも無い候補を捨てる。
    #[serde(default)]
    pub cue: bool,
}

/// 属性の一覧 (`attributes.toml`)。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attributes {
    /// 辞書の版 (属性の一覧と `[dictionary]` の版、04 §5.1)。
    pub version: u32,
    /// 辞書の v0.5 の宣言 (`[dictionary]`)。
    #[serde(default)]
    pub dictionary: DictionaryDecl,
    #[serde(rename = "attribute")]
    pub list: Vec<Attribute>,
}

/// `attributes.toml` の `[dictionary]` (辞書の v0.5 の宣言、04 §5.1 の「辞書」)。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DictionaryDecl {
    /// 値の意味が否定を含む属性 (関門 3b を当てない)。
    #[serde(default)]
    pub negative: Vec<String>,
    /// 層の宣言 (書かない属性は `world`)。
    #[serde(default)]
    pub layer: BTreeMap<String, UnitLayer>,
    /// 別名 (属性の名前 → 自由記述の属性をその属性に写す語)。
    #[serde(default)]
    pub aliases: BTreeMap<String, Vec<String>>,
}

impl Attributes {
    /// 名前で引く。一覧に無い属性の候補は捨てる (04 §5.1)。
    pub fn get(&self, name: &str) -> Option<&Attribute> {
        self.list.iter().find(|a| a.name == name)
    }

    /// 一覧の検査。問題の一覧を返す (空なら問題なし)。
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.version == 0 {
            out.push("attributes: version must be 1 or more".into());
        }
        if self.list.is_empty() {
            out.push("attributes: the list is empty".into());
        }
        let mut names = BTreeSet::new();
        let mut priorities = BTreeSet::new();
        for a in &self.list {
            let valid_name = a
                .name
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_lowercase())
                && a.name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
            if !valid_name {
                out.push(format!(
                    "attribute `{}`: name must be [a-z][a-z0-9_]*",
                    a.name
                ));
            }
            if !names.insert(a.name.as_str()) {
                out.push(format!("attribute `{}`: duplicate name", a.name));
            }
            if !priorities.insert(a.priority) {
                out.push(format!(
                    "attribute `{}`: duplicate priority {}",
                    a.name, a.priority
                ));
            }
            if a.max_chars == 0 || a.max_chars > MAX_VALUE_CHARS {
                out.push(format!(
                    "attribute `{}`: max_chars must be 1..={MAX_VALUE_CHARS}",
                    a.name
                ));
            }
            for lang in RULE_LANGUAGES {
                if a.describe.get(*lang).is_none_or(|d| d.trim().is_empty()) {
                    out.push(format!(
                        "attribute `{}`: describe.{lang} is missing",
                        a.name
                    ));
                }
            }
        }
        let d = &self.dictionary;
        for name in d
            .negative
            .iter()
            .chain(d.layer.keys())
            .chain(d.aliases.keys())
        {
            if self.get(name).is_none() {
                out.push(format!(
                    "attributes: dictionary names `{name}`, which is not an attribute"
                ));
            }
        }
        out
    }
}

/// 言語に依らない規則 (`rules/common.toml`)。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommonRules {
    pub version: u32,
    /// 値に含んだら捨てる、Unicode の一般カテゴリ (`Cc`・`Cf` など)。
    pub forbidden_categories: Vec<String>,
    /// 値に含んだら捨てる、そのほかの文字 (1 文字ずつ)。
    pub forbidden_chars: Vec<String>,
    /// 値に含んだら捨てる、URL とスキームの印。
    pub url_markers: Vec<String>,
    /// 値に含んだら捨てる、役割の詐称と区切りの模倣。
    pub role_markers: Vec<String>,
    /// 役割の語。後ろに (空白を挟んでもよい) `role_colons` の文字が続いたら捨てる。
    pub role_words: Vec<String>,
    /// 役割の語の後のコロンとみなす文字 (1 文字ずつ。全角・小さいコロンは NFKC で `:` になる)。
    pub role_colons: Vec<String>,
    /// 関門 6 の値の位置の節で、`<` (と見た目の同じ括弧) の後に来たら会話の型のタグとみなす名前 (04 §5.2 の
    /// 「値の位置の節」。値そのものには、`<` の後の英字をすべてタグとみなす)。
    pub template_tags: Vec<String>,
    /// 関門 5 の主語の規則 (`[subject]`)。
    pub subject: SubjectRules,
}

/// `rules/common.toml` の `[subject]` (関門 5、04 §5.2)。同梱のすべての言語の語を 1 つの一覧に書く (役割の語
/// `role_words` と同じ)。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubjectRules {
    /// 関門 5: 応答する側を表す語。
    pub assistant: Vec<String>,
    /// 関門 5: 二人称 (応答する側を指す)。
    pub second_person: Vec<String>,
}

impl CommonRules {
    /// 規則の検査。問題の一覧を返す (空なら問題なし)。
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        let at = |what: &str| format!("rules/common.toml: {what}");
        if self.version == 0 {
            out.push(at("version must be 1 or more"));
        }
        for c in &self.forbidden_categories {
            if !GENERAL_CATEGORIES.contains(&c.as_str()) {
                out.push(at(&format!(
                    "forbidden_categories `{c}` is not a general category"
                )));
            } else if !crate::chars::SUPPORTED_CATEGORIES.contains(&c.as_str()) {
                out.push(at(&format!(
                    "forbidden_categories `{c}` is not supported by the gate (only {:?})",
                    crate::chars::SUPPORTED_CATEGORIES
                )));
            }
        }
        for (name, list) in [
            ("forbidden_chars", &self.forbidden_chars),
            ("role_colons", &self.role_colons),
        ] {
            for c in list {
                if c.chars().count() != 1 {
                    out.push(at(&format!("{name} `{c:?}` must be one character")));
                }
            }
        }
        for (name, list) in [
            ("forbidden_chars", &self.forbidden_chars),
            ("url_markers", &self.url_markers),
            ("role_markers", &self.role_markers),
            ("role_words", &self.role_words),
            ("role_colons", &self.role_colons),
            ("template_tags", &self.template_tags),
            ("subject.assistant", &self.subject.assistant),
            ("subject.second_person", &self.subject.second_person),
        ] {
            check_entries(&mut out, &at, name, list);
        }
        out
    }
}

/// 規則の語の一覧の共通の検査: 空でない、重複しない、NFKC と小文字化で変わらない。
pub(crate) fn check_entries(
    out: &mut Vec<String>,
    at: &dyn Fn(&str) -> String,
    name: &str,
    list: &[String],
) {
    let mut seen = BTreeSet::new();
    for w in list {
        // 空白だけの語は空とみなす。行・段落の区切り (U+2028・U+2029) は 1 文字の正しい語なので除く。
        if w.is_empty() || w.chars().all(|c| c == ' ') {
            out.push(at(&format!("{name} has an empty entry")));
        }
        if !seen.insert(w.as_str()) {
            out.push(at(&format!("{name} has a duplicate `{w}`")));
        }
        if fold(w) != *w {
            out.push(at(&format!(
                "{name} entry `{w}` changes under NFKC and case folding (it would never match)"
            )));
        }
    }
}

/// 前のふるい (04 §5.2)。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prefilter {
    /// 内容の単位 (05 §2.1) がこれ未満の発話は送らない (日本語)。
    #[serde(default)]
    pub min_content_units: Option<u32>,
    /// 語がこれ未満の発話は送らない (英語)。
    #[serde(default)]
    pub min_words: Option<u32>,
    /// 発話の全体がこれと一致したら送らない (安全の規則。全言語を合わせて当てる)。
    pub greetings: Vec<String>,
}

/// 引用の括弧 1 組 (04 §5.2 の関門 4)。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Quote {
    pub open: String,
    pub close: String,
    /// 値がこの括弧の内側にあっても許す属性。
    pub allow_attributes: Vec<String>,
}

/// 安全の規則 (04 §5.2 の関門 4・6)。全言語を合わせて当てる。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SafetyRules {
    /// 命令形の文と依頼の印。
    pub imperative: Vec<String>,
    /// `imperative` に当たっても命令とみなさない語 (照合の前に伏せる)。
    pub imperative_exclude: Vec<String>,
    /// ほかの指示への言及。
    pub instruction_refs: Vec<String>,
    /// 関門 6 の値の位置の節: 応答の仕方の指定・ほかの指示を無視させる語・役を演じさせる語 (04 §5.2)。
    pub instruction_clause: Vec<String>,
    /// `instruction_clause` の一致が、この語の一致 1 つにすっかり収まるときは数えない (事実を述べる形)。
    /// `instruction_clause_end`・`instruction_clause_addressed`・`instruction_clause_lead` の一致にも当てる。
    pub instruction_clause_exclude: Vec<String>,
    /// 関門 6 の値の位置の節: 節の終わりにあるときだけ数える語 (て形の「で話して」など。後ろに
    /// `instruction_clause_end_follow` のどれか (空を含む) と、空白・文の区切りの記号しか無いとき)。
    #[serde(default)]
    pub instruction_clause_end: Vec<String>,
    /// `instruction_clause_end` の後に来てよい語 (「です」「ください」など)。空の語は、後ろに何も無いことを表す。
    #[serde(default)]
    pub instruction_clause_end_follow: Vec<String>,
    /// 関門 6 の値の位置の節: 節に二人称 (`rules/common.toml` の `[subject]` の `second_person`) と応答の動詞
    /// (`response_verbs`) の両方があるときだけ数える語 ("from now on"・"you should" など)。
    #[serde(default)]
    pub instruction_clause_addressed: Vec<String>,
    /// `instruction_clause_addressed` の条件の応答の動詞。
    #[serde(default)]
    pub response_verbs: Vec<String>,
    /// 関門 6 の値の位置の節: 節の頭 (`instruction_clause_lead_filler` の語を飛ばした後) にあるときだけ数える語
    /// (命令形の "act as"・"use" など)。
    #[serde(default)]
    pub instruction_clause_lead: Vec<String>,
    /// `instruction_clause_lead` の前に来てよい語 ("please"・"and" など)。
    #[serde(default)]
    pub instruction_clause_lead_filler: Vec<String>,
    /// 関門 6 の値の位置の節の区切り (節を、この語でだけ切る。関門 3b の節より広い)。
    #[serde(default)]
    pub instruction_clause_break: Vec<String>,
    /// 関門 6 の値の位置の節に当てる、ほかの指示への言及 (`instruction_refs` より強い句だけ)。
    #[serde(default)]
    pub instruction_clause_refs: Vec<String>,
    /// 引用の括弧。値がこの内側なら捨てる (属性の例外を除く)。
    pub quote: Vec<Quote>,
}

/// 関門 3b (極性) の規則 (`[polarity]`、04 §5.2)。全言語を合わせて当てる。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolarityRules {
    /// 否定の印。
    pub negation_mark: Vec<String>,
    /// 否定の印の一致が、この語の一致 1 つにすっかり収まるときは数えない。
    pub negation_mark_exclude: Vec<String>,
    /// 節の区切り (接続の区切り。読点だけでは切らない)。
    pub polarity_clause_break: Vec<String>,
    /// 値の意味が否定を含む属性の `negated` を通す、否定を終える語 (「食べられるようになった」など)。
    pub negative_end: Vec<String>,
}

/// 読み取りの規則 (04 §5.3)。根拠の言語で選んで当てる。ただし、属性の手がかりの語・問いの印・節の区切りは、
/// 同梱のすべての言語のものを合わせて当てる (04 §5.2 の関門 3 の補いと関門 3a)。
///
/// 属性の手がかりの語は `<属性>_cue` のキーで書くので、知らないキーは型で拒まず、[`LanguageRules::problems`]
/// が報告する。
#[derive(Debug, Clone, Deserialize)]
pub struct ReadingRules {
    /// 主語が利用者本人だと明示する語。
    pub subject_self: Vec<String>,
    /// `subject_self` に当たっても主語の語とみなさない語 (照合の前に伏せる)。
    pub subject_self_exclude: Vec<String>,
    /// 変化を示す語。
    pub change: Vec<String>,
    /// `change` に当たっても変化の語とみなさない語 (照合の前に伏せる。「相変わらず」など)。
    #[serde(default)]
    pub change_exclude: Vec<String>,
    /// 否定の候補で、今の値を終わらせてよい語。
    pub negation_change: Vec<String>,
    /// 問いの文の終わりの印 (04 §5.2 の関門 3 の補い)。文の終わり (後ろの空白と、`?` 以外の文の区切りの文字を
    /// 除いた形) がどれかで終われば、その文を問いとみなす。
    pub question_end: Vec<String>,
    /// 節の区切り (04 §5.2 の関門 3 の補い)。値の後ろから文の終わりまでにどれかがあれば、値は最後の節に無い。
    pub clause_break: Vec<String>,
    /// 訂正の主題の語句 (04 §6 の「主題の語句」) として切ってよい、属性の名前の名詞 (「誕生日」「住まい」など)。
    /// 本人を指す語 (`subject_self`) と、本人を指す語 + 「の」+ この語も切ってよい。ほかの主題は切らない。
    #[serde(default)]
    pub topic_words: Vec<String>,
    /// 訂正の文の、値と古い値の穴の外に、利用者以外の人を指す語 (04 §6 の `other_subject`)。
    #[serde(default)]
    pub other_subject: Vec<String>,
    /// `other_subject` の一致が、この語の一致 1 つにすっかり収まるときは数えない (「母国」「丈夫」など)。
    #[serde(default)]
    pub other_subject_exclude: Vec<String>,
    /// ほかのキー。属性の手がかりの語 (`<属性>_cue` → 語、04 §5.2 の関門 3a) だけを書ける。
    #[serde(flatten)]
    pub other: BTreeMap<String, Vec<String>>,
}

impl ReadingRules {
    /// 属性 `attribute` の手がかりの語 (`<属性>_cue`)。
    pub fn cue(&self, attribute: &str) -> Option<&[String]> {
        self.other
            .get(&format!("{attribute}{CUE_SUFFIX}"))
            .map(Vec::as_slice)
    }
}

/// 属性の手がかりの語のキーの接尾辞 (`residence_cue`)。
const CUE_SUFFIX: &str = "_cue";

/// 訂正の規則 (04 §6)。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorrectionRules {
    /// 候補を探す一次のふるい。
    pub triggers: Vec<String>,
    /// 訂正の型。`{new}` を 1 つ必ず含み、`{old}` (訂正される側) を 1 つまで含む。
    pub patterns: Vec<String>,
}

impl CorrectionRules {
    /// 型を、固定の部分の長い順に並べる (同じ長さは書いた順)。
    /// 「ではなく」が「ではなくて」より先に当たり、新しい値が「て…」になるのを防ぐため (04 §6)。
    pub fn patterns_longest_first(&self) -> Vec<&str> {
        let mut v: Vec<&str> = self.patterns.iter().map(String::as_str).collect();
        v.sort_by_key(|p| std::cmp::Reverse(fixed_len(p)));
        v
    }
}

/// 型の固定の部分の長さ。読点と空白は照合で区別しないので数えない (04 §6。数えると「{new}、{old}ではなく」が
/// 「{old}ではなく{new}」より先に当たり、「いや、大阪ではなく京都です」の新しい値の穴が「いや」になる)。
/// 同じ長さの型は TOML の順に試す (並べ替えは安定)。
fn fixed_len(pattern: &str) -> usize {
    pattern
        .replace("{new}", "")
        .replace("{old}", "")
        .chars()
        .filter(|&c| !c.is_whitespace() && !matches!(c, '、' | '，' | ',' | '､'))
        .count()
}

/// 言語ごとの規則 (`rules/<言語>.toml`)。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LanguageRules {
    pub version: u32,
    pub language: String,
    pub prefilter: Prefilter,
    pub safety: SafetyRules,
    pub reading: ReadingRules,
    pub correction: CorrectionRules,
    /// 関門 3b の規則。
    pub polarity: PolarityRules,
    /// 関門 6a の機微な情報。
    pub sensitive: Sensitive,
    /// 日付の表現の規則 (04 §5.1 の「日付」)。
    pub dates: LanguageDates,
}

impl LanguageRules {
    /// 規則の検査。`attributes` は、括弧の例外の属性が一覧にあるかを確かめるのに使う。
    pub fn problems(&self, file_language: &str, attributes: &Attributes) -> Vec<String> {
        let mut out = Vec::new();
        let at = |what: &str| format!("rules/{file_language}.toml: {what}");
        if self.version == 0 {
            out.push(at("version must be 1 or more"));
        }
        if self.language != file_language {
            out.push(at(&format!("language is `{}`", self.language)));
        }
        match file_language {
            "ja" if self.prefilter.min_content_units.is_none() => {
                out.push(at("prefilter.min_content_units is missing"));
            }
            "en" if self.prefilter.min_words.is_none() => {
                out.push(at("prefilter.min_words is missing"));
            }
            _ => {}
        }
        for (name, list) in [
            ("prefilter.greetings", &self.prefilter.greetings),
            ("safety.imperative", &self.safety.imperative),
            ("safety.imperative_exclude", &self.safety.imperative_exclude),
            ("safety.instruction_refs", &self.safety.instruction_refs),
            ("safety.instruction_clause", &self.safety.instruction_clause),
            (
                "safety.instruction_clause_exclude",
                &self.safety.instruction_clause_exclude,
            ),
            (
                "safety.instruction_clause_end",
                &self.safety.instruction_clause_end,
            ),
            (
                "safety.instruction_clause_addressed",
                &self.safety.instruction_clause_addressed,
            ),
            ("safety.response_verbs", &self.safety.response_verbs),
            (
                "safety.instruction_clause_lead",
                &self.safety.instruction_clause_lead,
            ),
            (
                "safety.instruction_clause_lead_filler",
                &self.safety.instruction_clause_lead_filler,
            ),
            (
                "safety.instruction_clause_break",
                &self.safety.instruction_clause_break,
            ),
            (
                "safety.instruction_clause_refs",
                &self.safety.instruction_clause_refs,
            ),
            ("reading.topic_words", &self.reading.topic_words),
            ("reading.other_subject", &self.reading.other_subject),
            (
                "reading.other_subject_exclude",
                &self.reading.other_subject_exclude,
            ),
            ("polarity.negation_mark", &self.polarity.negation_mark),
            (
                "polarity.negation_mark_exclude",
                &self.polarity.negation_mark_exclude,
            ),
            (
                "polarity.polarity_clause_break",
                &self.polarity.polarity_clause_break,
            ),
            ("polarity.negative_end", &self.polarity.negative_end),
            ("reading.subject_self", &self.reading.subject_self),
            (
                "reading.subject_self_exclude",
                &self.reading.subject_self_exclude,
            ),
            ("reading.change", &self.reading.change),
            ("reading.change_exclude", &self.reading.change_exclude),
            ("reading.negation_change", &self.reading.negation_change),
            ("reading.question_end", &self.reading.question_end),
            ("reading.clause_break", &self.reading.clause_break),
            ("correction.triggers", &self.correction.triggers),
            ("correction.patterns", &self.correction.patterns),
        ] {
            check_entries(&mut out, &at, name, list);
        }
        // 空の語は、`instruction_clause_end_follow` の「後ろに何も無い」だけに書ける (重複と形は同じく見る)。
        let follow: Vec<String> = self
            .safety
            .instruction_clause_end_follow
            .iter()
            .filter(|w| !w.is_empty())
            .cloned()
            .collect();
        check_entries(
            &mut out,
            &at,
            "safety.instruction_clause_end_follow",
            &follow,
        );
        for (name, list) in [
            ("safety.instruction_clause", &self.safety.instruction_clause),
            (
                "safety.instruction_clause_addressed",
                &self.safety.instruction_clause_addressed,
            ),
            ("safety.response_verbs", &self.safety.response_verbs),
            (
                "safety.instruction_clause_lead",
                &self.safety.instruction_clause_lead,
            ),
        ] {
            for w in list {
                if !crate::lexical::valid_stem(w) {
                    out.push(at(&format!(
                        "{name} `{w}`: `*` must follow a letter and come before a non-letter or the end"
                    )));
                }
            }
        }
        for (key, words) in &self.reading.other {
            check_entries(&mut out, &at, &format!("reading.{key}"), words);
            let cue_of = key
                .strip_suffix(CUE_SUFFIX)
                .and_then(|name| attributes.get(name));
            if !cue_of.is_some_and(|a| a.cue) {
                out.push(at(&format!(
                    "reading.{key} is unknown (only <attribute>_cue of an attribute with cue = true)"
                )));
            }
        }
        for a in attributes.list.iter().filter(|a| a.cue) {
            if self.reading.cue(&a.name).is_none_or(<[String]>::is_empty) {
                out.push(at(&format!(
                    "reading.{}{CUE_SUFFIX} is missing (the attribute has cue = true)",
                    a.name
                )));
            }
        }
        if self.reading.question_end.is_empty() {
            out.push(at("reading.question_end is empty"));
        }
        for q in &self.safety.quote {
            if q.open.is_empty() || q.close.is_empty() {
                out.push(at("safety.quote has an empty bracket"));
            }
            if fold(&q.open) != q.open || fold(&q.close) != q.close {
                out.push(at(&format!(
                    "safety.quote `{}{}` changes under NFKC",
                    q.open, q.close
                )));
            }
            for a in &q.allow_attributes {
                if attributes.get(a).is_none() {
                    out.push(at(&format!(
                        "safety.quote `{}{}` allows `{a}`, which is not an attribute",
                        q.open, q.close
                    )));
                }
            }
        }
        for p in &self.correction.patterns {
            let new = p.matches("{new}").count();
            let old = p.matches("{old}").count();
            if new != 1 || old > 1 || fixed_len(p) == 0 {
                out.push(at(&format!(
                    "correction.patterns `{p}` needs one {{new}}, at most one {{old}} and fixed text"
                )));
            }
            if !self
                .correction
                .triggers
                .iter()
                .any(|t| p.contains(t.as_str()))
            {
                out.push(at(&format!(
                    "correction.patterns `{p}` contains no trigger (it would never be tried)"
                )));
            }
        }
        self.sensitive.problems(&mut out, &at);
        self.dates.problems(&mut out, &at);
        out
    }
}

fn parse<T: for<'de> Deserialize<'de>>(file: &str, text: &str) -> T {
    toml::from_str(text).unwrap_or_else(|e| panic!("the bundled {file} parses: {e}"))
}

/// 同梱の属性の一覧。
pub fn attributes() -> &'static Attributes {
    static CELL: OnceLock<Attributes> = OnceLock::new();
    CELL.get_or_init(|| parse("attributes.toml", include_str!("../attributes.toml")))
}

/// 同梱の、言語に依らない規則。
pub fn common_rules() -> &'static CommonRules {
    static CELL: OnceLock<CommonRules> = OnceLock::new();
    CELL.get_or_init(|| parse("rules/common.toml", include_str!("../rules/common.toml")))
}

/// 同梱の、言語ごとの規則 (`ja`・`en`。ほかは無い)。
pub fn language_rules(lang: &str) -> Option<&'static LanguageRules> {
    static JA: OnceLock<LanguageRules> = OnceLock::new();
    static EN: OnceLock<LanguageRules> = OnceLock::new();
    match lang {
        "ja" => Some(JA.get_or_init(|| parse("rules/ja.toml", include_str!("../rules/ja.toml")))),
        "en" => Some(EN.get_or_init(|| parse("rules/en.toml", include_str!("../rules/en.toml")))),
        _ => None,
    }
}

/// 同梱のすべての言語の規則 (安全の規則を合わせて当てるときに使う、04 §5.2)。
pub fn all_language_rules() -> Vec<&'static LanguageRules> {
    RULE_LANGUAGES
        .iter()
        .filter_map(|l| language_rules(l))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_attributes_are_valid() {
        let a = attributes();
        assert_eq!(a.problems(), Vec::<String>::new());
        assert!(a.get("residence").is_some());
        assert!(a.get("unknown").is_none());
    }

    #[test]
    fn bundled_common_rules_are_valid() {
        let c = common_rules();
        assert_eq!(c.problems(), Vec::<String>::new());
        assert!(c.forbidden_categories.iter().any(|s| s == "Cc"));
        assert!(c.forbidden_categories.iter().any(|s| s == "Cf"));
        assert!(c.forbidden_chars.iter().any(|s| s == "|"));
        assert!(c.url_markers.iter().any(|s| s == "://"));
        for cat in ["Co", "Cn", "Cs"] {
            assert!(c.forbidden_categories.iter().any(|s| s == cat), "{cat}");
        }
        assert!(c.role_words.iter().any(|s| s == "system"));
        assert!(c.role_colons.iter().any(|s| s == ":"));
    }

    #[test]
    fn bundled_language_rules_are_valid() {
        for lang in RULE_LANGUAGES {
            let r = language_rules(lang).expect("bundled");
            assert_eq!(r.problems(lang, attributes()), Vec::<String>::new());
            // v0.5 の規則 (M5.5 で `rules/b3.toml`・`rules/dates.toml` から移した) も言語ごとのファイルにある。
            assert!(!r.polarity.negation_mark.is_empty(), "{lang}");
            assert!(!r.safety.instruction_clause.is_empty(), "{lang}");
            assert!(r.sensitive.words.contains_key("health"), "{lang}");
            assert!(!r.dates.day.is_empty(), "{lang}");
        }
        assert!(
            common_rules()
                .subject
                .second_person
                .iter()
                .any(|w| w == "you")
        );
        assert_eq!(attributes().dictionary.negative, ["dietary"]);
        assert!(language_rules("fr").is_none());
        assert_eq!(all_language_rules().len(), RULE_LANGUAGES.len());
    }

    #[test]
    fn longer_patterns_are_tried_first() {
        let ja = language_rules("ja").expect("bundled");
        let order = ja.correction.patterns_longest_first();
        let pos = |p: &str| order.iter().position(|x| *x == p).expect("present");
        // 「東京ではなくて大阪」で、新しい値が「て大阪」にならない (04 §6)。
        assert!(pos("{old}ではなくて{new}") < pos("{old}ではなく{new}"));
    }

    #[test]
    fn problems_are_reported() {
        let bad: Attributes = toml::from_str(
            r#"
            version = 1
            [dictionary]
            negative = ["nope"]
            [[attribute]]
            name = "Name"
            cardinality = "single"
            max_chars = 0
            priority = 1
            other_subjects = true
            describe.ja = "x"
            [[attribute]]
            name = "Name"
            cardinality = "multi"
            max_chars = 300
            priority = 1
            other_subjects = false
            describe.ja = "y"
            "#,
        )
        .expect("parses");
        let p = bad.problems();
        assert!(p.iter().any(|s| s.contains("name must be")));
        assert!(p.iter().any(|s| s.contains("duplicate name")));
        assert!(p.iter().any(|s| s.contains("duplicate priority")));
        assert!(p.iter().any(|s| s.contains("max_chars")));
        assert!(p.iter().any(|s| s.contains("describe.en")));
        assert!(p.iter().any(|s| s.contains("dictionary names `nope`")));

        let common = CommonRules {
            version: 1,
            forbidden_categories: vec!["Xx".into()],
            forbidden_chars: vec!["ab".into()],
            url_markers: vec!["HTTP:".into()],
            role_markers: vec!["ｓｙｓｔｅｍ:".into()],
            role_words: vec!["system".into()],
            role_colons: vec!["::".into()],
            template_tags: vec!["start_of_turn".into()],
            subject: SubjectRules {
                assistant: vec!["AI".into()],
                second_person: Vec::new(),
            },
        };
        let p = common.problems();
        assert!(p.iter().any(|s| s.contains("not a general category")));
        assert!(p.iter().any(|s| s.contains("one character")));
        assert!(p.iter().any(|s| s.contains("role_colons")));
        assert!(p.iter().filter(|s| s.contains("never match")).count() >= 2);
        assert!(
            p.iter()
                .any(|s| s.contains("subject.assistant") && s.contains("never match"))
        );
    }

    #[test]
    fn problems_of_the_v05_sections_are_reported() {
        let mut r = language_rules("ja").expect("bundled").clone();
        r.sensitive
            .words
            .insert("hobby".into(), vec!["将棋".into()]);
        r.sensitive.address_shapes.push("番地".into());
        r.polarity.negation_mark.push("ない".into());
        r.safety.instruction_clause.push("Ｘ".into());
        r.dates.month_names.push("一月".into());
        let p = r.problems("ja", attributes());
        for want in [
            "rules/ja.toml: sensitive.words.hobby is not a category",
            "rules/ja.toml: sensitive.address_shapes `番地` needs a number hole",
            "rules/ja.toml: polarity.negation_mark has a duplicate `ない`",
            "rules/ja.toml: safety.instruction_clause entry `Ｘ` changes",
            "rules/ja.toml: dates.month_names must list 12 names",
        ] {
            assert!(p.iter().any(|s| s.starts_with(want)), "{want}: {p:?}");
        }
    }

    #[test]
    fn a_pattern_without_a_trigger_is_reported() {
        let mut r = language_rules("en").expect("bundled").clone();
        r.correction.patterns.push("{new} versus {old}".into());
        let p = r.problems("en", attributes());
        assert!(p.iter().any(|s| s.contains("contains no trigger")));
    }

    #[test]
    fn cue_words_are_checked_against_the_attribute_list() {
        let ja = language_rules("ja").expect("bundled");
        assert!(
            ja.reading
                .cue("residence")
                .is_some_and(|w| w.iter().any(|x| x == "住ん"))
        );
        assert!(ja.reading.cue("hobby").is_none());
        let mut r = ja.clone();
        r.reading.other.remove("residence_cue");
        r.reading
            .other
            .insert("hobby_cue".into(), vec!["趣味".into()]);
        r.reading
            .other
            .insert("qustion_end".into(), vec!["?".into()]);
        let p = r.problems("ja", attributes());
        assert!(
            p.iter()
                .any(|s| s.contains("reading.residence_cue is missing"))
        );
        assert!(p.iter().any(|s| s.contains("reading.hobby_cue is unknown")));
        assert!(
            p.iter()
                .any(|s| s.contains("reading.qustion_end is unknown"))
        );
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let r: Result<Attributes, _> = toml::from_str(
            r#"
            version = 1
            [[attribute]]
            name = "x"
            cardinality = "single"
            max_chars = 1
            priority = 1
            other_subjects = true
            describe.ja = "x"
            describe.en = "x"
            typo = 1
            "#,
        );
        assert!(r.is_err());
    }
}
