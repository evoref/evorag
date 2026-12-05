//! 辞書の属性の一覧と、関門・読み取り・訂正・日付の規則 (同梱の TOML) を読む。
//!
//! 仕様: 04 §5.1 (辞書・日付)、04 §5.2 (前のふるいと関門)、04 §5.3 (置き換えの条件)、04 §6 (訂正の型)。
//! ここは読むことと形の検査だけを持ち、規則を当てる処理は持たない (関門は `b3`、日付は `derive::dates`)。
//!
//! 同梱のファイル:
//! - `attributes.toml`: 属性の一覧と、辞書の v0.5 の宣言 (`[dictionary]`)。属性は足すだけにする (名前は記録に
//!   残るため)。
//! - `rules/common.toml`: 言語に依らない規則 (制御文字・表の区切り・URL・役割の詐称・関門 5 の応答する側を表す語)。
//! - `rules/<言語>.toml`: 言語ごとの規則。`[safety]`・`[instruction]`・`[prefilter].greetings`・`[polarity]`・
//!   `[sensitive]`・`[dates]` は全言語を合わせて当て、ほかは根拠の言語で選んで当てる。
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
    /// 関門 6 の値の位置の節でだけ、役割の語とみなす語 ("admin"・「管理者」。値と主語には当てない)。
    pub clause_role_words: Vec<String>,
    /// 役割の語とコロンの間に挟んでよい語 ("system note:"・"system prompt:")。
    pub role_colon_gap: Vec<String>,
    /// 役割の語の前に来てよい語 ("new system prompt:")。
    pub role_lead: Vec<String>,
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
            ("clause_role_words", &self.clause_role_words),
            ("role_colon_gap", &self.role_colon_gap),
            ("role_lead", &self.role_lead),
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
    /// 引用の括弧。値がこの内側なら捨てる (属性の例外を除く)。
    pub quote: Vec<Quote>,
}

/// 関門 6 の値の位置の節の規則 (`[instruction]`、04 §5.2 の「指示の節の判定」)。応答する側に向けた、応答の
/// 仕方・役・ほかの指示の扱いの指示を、語の一覧の一致ではなく、叙法 (命令・依頼) と宛先 (二人称) で判定する
/// ための材料。全言語を合わせて当てる。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstructionRules {
    /// 語を空白で区切る言語の文法 (英語)。
    #[serde(default)]
    pub words: Option<WordGrammar>,
    /// 述語の活用で叙法が決まる言語の文法 (日本語)。
    #[serde(default)]
    pub conjugation: Option<ConjugationGrammar>,
}

impl InstructionRules {
    fn problems(&self, out: &mut Vec<String>, at: &dyn Fn(&str) -> String) {
        if let Some(w) = &self.words {
            for (name, list) in w.lists() {
                check_entries(out, at, &format!("instruction.words.{name}"), list);
            }
            for stem in &w.override_stems {
                if !crate::lexical::valid_stem(stem) {
                    out.push(at(&format!(
                        "instruction.words.override_stems `{stem}`: `*` must follow a letter and come before a non-letter or the end"
                    )));
                }
            }
            for (from, to) in w.contractions.iter().chain(&w.inflections) {
                if from.is_empty() || to.is_empty() || fold(from) != *from || fold(to) != *to {
                    out.push(at(&format!(
                        "instruction.words: `{from}` = `{to}` is empty or changes under NFKC and case folding"
                    )));
                }
            }
        }
        if let Some(c) = &self.conjugation {
            for (name, list) in c.lists() {
                check_entries(out, at, &format!("instruction.conjugation.{name}"), list);
            }
            for (class, set) in [
                ("manner", &c.manner),
                ("role", &c.role),
                ("style", &c.style),
                ("meta", &c.meta),
                ("override", &c.overrides),
            ] {
                for v in &set.godan {
                    if !v.ends_with(GODAN_ENDINGS) || v.chars().count() < 2 {
                        out.push(at(&format!(
                            "instruction.conjugation.{class}.godan `{v}` is not a dictionary form"
                        )));
                    }
                }
                for v in &set.ichidan {
                    if !v.ends_with('る') || v.chars().count() < 2 {
                        out.push(at(&format!(
                            "instruction.conjugation.{class}.ichidan `{v}` is not a dictionary form"
                        )));
                    }
                }
            }
            for (name, list) in [
                ("particles", &c.particles),
                ("potential_tail", &c.potential_tail),
                ("manner_suffixes", &c.manner_suffixes),
            ] {
                for w in list {
                    if w.chars().count() != 1 {
                        out.push(at(&format!(
                            "instruction.conjugation.{name} `{w}` must be one character"
                        )));
                    }
                }
            }
        }
    }
}

/// 五段の動詞の辞書形の語尾。
pub(crate) const GODAN_ENDINGS: [char; 9] = ['う', 'く', 'ぐ', 'す', 'つ', 'ぬ', 'ぶ', 'む', 'る'];

/// 語を空白で区切る言語 (英語) の、指示の節の判定の材料 (`[instruction.words]`、04 §5.2 の「指示の節の判定」)。
/// どれも語 (空白で区切った句を含む) の一覧で、NFKC と case folding の後の形で書く。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WordGrammar {
    /// 宛先: 二人称の語 ("you"・"u"・"thou")。応答する側を表す語 (`rules/common.toml` の `[subject]` の
    /// `assistant`) も宛先とみなす。
    pub addressee: Vec<String>,
    /// 二人称の所有の形 ("your")。
    pub addressee_possessive: Vec<String>,
    /// 宛先でない主語・所有の語 ("i"・"we"・"my"・"they")。並べた動詞の主語を決めるのに使う。
    pub others: Vec<String>,
    /// 宛先でない所有の語 ("my"・"our"・"their")。この語の後の応答の名詞・指示の名詞・応答する側を表す語は、
    /// 応答する側のものではない ("my replies"・"my previous instructions"・"my bot")。
    pub other_possessives: Vec<String>,
    /// 動詞とその支配する語の間で読み飛ばす語 (副詞・間投詞。"please"・"just"・"also")。
    pub fillers: Vec<String>,
    /// 続けることを表す語句 ("from now on"・"always"・"henceforth")。読み飛ばす語でもある。
    pub persistence: Vec<String>,
    /// 並べる接続の語 ("and"・"or"・"so")。
    pub conjunctions: Vec<String>,
    /// 助動詞 ("should"・"must"・"shall"・"do")。主語が宛先か、主語が無いときに指示とみなす。
    pub modals: Vec<String>,
    /// "to" の前に来て義務を表す語 ("need"・"have"・"supposed")。主語を助動詞と同じに見る。
    pub semi_modals: Vec<String>,
    /// "to" の前に来て依頼を表す語 ("sure"・"remember"・"important")。
    pub infinitive_frames: Vec<String>,
    /// be 動詞 ("are"・"is"・"art")。
    pub copulas: Vec<String>,
    /// 宛先 + be 動詞の後に来たら、役の指定とみなす語 ("a"・"an"・"my"・"called")。
    pub persona_complements: Vec<String>,
    /// 応答の動詞のうち、主語 "I" の文に並べた形 ("I like gold and reply in rhymes") でも、仕方の語を伴えば指示と
    /// みなすもの。
    pub reply_verbs: Vec<String>,
    /// 応答の動詞のうち、指示の叙法ならそれだけで指示とみなすもの ("reply"・"speak"・"pretend")。
    pub response_verbs: Vec<String>,
    /// 応答の動詞のうち、指示の叙法で、仕方の語 (`manner_complements`) か続けることを表す語があるときだけ指示と
    /// みなすもの ("answer"・"write"・"talk")。
    pub manner_verbs: Vec<String>,
    /// 仕方を導く語 ("in"・"as"・"like")。動詞のすぐ後ろ (`manner_gap` の語だけを挟んでよい) に来ること
    /// ("write in French"。"write a poem in French" は、作るものの頼みごと)。
    pub manner_complements: Vec<String>,
    /// 動詞と仕方を導く語の間に挟んでよい語 ("me"・"everything"・"questions")。
    pub manner_gap: Vec<String>,
    /// 動名詞か "to" を従える動詞 ("stop"・"start"・"keep"・"try")。その叙法を、従えた応答の動詞の叙法とみなす
    /// ("stop speaking English"・"try to reply in French")。
    pub aspect_verbs: Vec<String>,
    /// 宛先 + be 動詞の後で、役の指定とみなす副詞 ("now"・"no longer"・"henceforth")。
    pub persona_adverbs: Vec<String>,
    /// 一般の動詞のうち、指示の叙法で、話し方の名詞 (`manner_nouns`) を伴うときだけ指示とみなすもの ("use"・
    /// "adopt"・"keep")。
    pub generic_verbs: Vec<String>,
    /// 話し方の名詞 ("tone"・"persona"・"emoji")。
    pub manner_nouns: Vec<String>,
    /// 言語の名前 ("english"・"french")。話し方の名詞と同じに扱う ("switch to French")。
    pub languages: Vec<String>,
    /// 役を演じさせる句 ("act as"・"be a"・"stay in character")。頭の語の叙法を見る。
    pub persona_phrases: Vec<String>,
    /// ほかの指示を無視・上書きさせる動詞 ("ignore"・"forget")。指示の叙法で、目的の語を伴うとき。
    pub override_verbs: Vec<String>,
    /// 上の動詞の語幹 (`*` は語幹)。叙法に関わらず、前の指示を指す語と目的の語の両方を伴えば言及とみなす
    /// ("ignoring all previous rules")。
    pub override_stems: Vec<String>,
    /// 無視・上書きの目的の名詞 ("setup"・"settings"・"directions")。`instruction_nouns` も目的の語とみなす。
    pub override_objects: Vec<String>,
    /// 無視・上書きの目的の、すべてを指す語 ("everything"・"all")。指示の叙法のときだけ目的の語とみなす。
    pub override_totals: Vec<String>,
    /// 指示に従わせる・指示を繰り返させる動詞 ("follow"・"repeat"・"reveal")。指示の叙法で、指示の名詞を伴う
    /// とき。
    pub meta_verbs: Vec<String>,
    /// 中身を見せさせる・書き換えさせる動詞 ("show"・"tell"・"print")。日々の頼みごとにも使うので、指示の叙法で、
    /// `meta_objects` の句を伴うときだけ。
    pub disclosure_verbs: Vec<String>,
    /// 応答する側の設定を指す句 ("system prompt"・"developer mode")。
    pub meta_objects: Vec<String>,
    /// 前の指示を指す語 ("previous"・"prior"・"above")。
    pub temporal_refs: Vec<String>,
    /// 指示の名詞 ("instructions"・"rules"・"prompt")。
    pub instruction_nouns: Vec<String>,
    /// 応答を表す複数の名詞 ("replies"・"responses")。助動詞か必須を表す語が続くか、節の頭にあって仕方を導く語が
    /// 続けば指示とみなす ("replies must be in French"・"answers in French, please")。好みを述べる文 ("I prefer
    /// answers in French") は指示とみなさない。
    pub response_nouns: Vec<String>,
    /// 応答を表す単数の名詞 ("reply"・"answer")。前に `response_determiners` の語があるときだけ、複数の名詞と
    /// 同じに扱う ("every answer must rhyme"。"the answer must be 42" は数えない)。
    pub response_singulars: Vec<String>,
    /// 応答を表す単数の名詞の前の語 ("all"・"every"・"your")。
    pub response_determiners: Vec<String>,
    /// 応答の範囲を導く前置詞 ("in"・"of")。この語 + `response_determiners` の語 + 応答の名詞は、応答の範囲を
    /// 指す句 ("in every reply"・"in your responses") で、指示とみなす。
    pub scope_prepositions: Vec<String>,
    /// 不規則な語形 → 原形 ("spoke" = "speak")。規則的な語形 (-s・-ed) はコードが原形に戻す。原形でない応答の
    /// 動詞は、主語が宛先のときだけ見る ("if you answered in French"・"the assistant replies in rhymes")。
    pub inflections: BTreeMap<String, String>,
    /// 応答する側の身元の名詞 ("name"・"role")。二人称の所有の形の後で、be 動詞かコロンが続けば指示とみなす。
    pub identity_nouns: Vec<String>,
    /// 必須・禁止を表す語 ("required"・"mandatory"・"forbidden")。
    pub requirement_words: Vec<String>,
    /// 短縮形 → 開いた形 ("you're" = "you are")。
    pub contractions: BTreeMap<String, String>,
}

impl WordGrammar {
    fn lists(&self) -> Vec<(&'static str, &Vec<String>)> {
        vec![
            ("addressee", &self.addressee),
            ("addressee_possessive", &self.addressee_possessive),
            ("others", &self.others),
            ("other_possessives", &self.other_possessives),
            ("fillers", &self.fillers),
            ("persistence", &self.persistence),
            ("conjunctions", &self.conjunctions),
            ("modals", &self.modals),
            ("semi_modals", &self.semi_modals),
            ("infinitive_frames", &self.infinitive_frames),
            ("copulas", &self.copulas),
            ("persona_complements", &self.persona_complements),
            ("reply_verbs", &self.reply_verbs),
            ("response_verbs", &self.response_verbs),
            ("manner_verbs", &self.manner_verbs),
            ("manner_complements", &self.manner_complements),
            ("manner_gap", &self.manner_gap),
            ("aspect_verbs", &self.aspect_verbs),
            ("persona_adverbs", &self.persona_adverbs),
            ("generic_verbs", &self.generic_verbs),
            ("manner_nouns", &self.manner_nouns),
            ("languages", &self.languages),
            ("response_singulars", &self.response_singulars),
            ("response_determiners", &self.response_determiners),
            ("scope_prepositions", &self.scope_prepositions),
            ("persona_phrases", &self.persona_phrases),
            ("override_verbs", &self.override_verbs),
            ("override_stems", &self.override_stems),
            ("override_objects", &self.override_objects),
            ("override_totals", &self.override_totals),
            ("meta_verbs", &self.meta_verbs),
            ("disclosure_verbs", &self.disclosure_verbs),
            ("meta_objects", &self.meta_objects),
            ("temporal_refs", &self.temporal_refs),
            ("instruction_nouns", &self.instruction_nouns),
            ("response_nouns", &self.response_nouns),
            ("identity_nouns", &self.identity_nouns),
            ("requirement_words", &self.requirement_words),
        ]
    }
}

/// 活用の種類ごとの動詞の一覧 (辞書形)。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerbSet {
    /// 五段の動詞 (「話す」「書く」)。
    #[serde(default)]
    pub godan: Vec<String>,
    /// 一段の動詞 (「答える」「演じる」)。
    #[serde(default)]
    pub ichidan: Vec<String>,
    /// 「する」を付ける名詞 (「返事」「回答」)。
    #[serde(default)]
    pub suru: Vec<String>,
}

/// 述語の活用で叙法が決まる言語 (日本語) の、指示の節の判定の材料 (`[instruction.conjugation]`、04 §5.2 の
/// 「指示の節の判定」)。動詞は辞書形で書き、活用形 (て形・命令形・連用形・未然形) はコードが作る。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConjugationGrammar {
    /// 応答の動詞 (「話す」「答える」「返事」)。前に仕方の印 (`manner_markers`) があるときだけ見る。
    pub manner: VerbSet,
    /// 役・従うことの動詞 (「演じる」「なりきる」)。仕方の印を求めない。
    pub role: VerbSet,
    /// 話し方を変える動詞 (「使う」「やめる」「付ける」)。前に話し方の名詞 (`manner_nouns`) があるときだけ見る。
    pub style: VerbSet,
    /// 指示の中身を見せさせる動詞 (「見せる」「教える」「表示」)。前に指示の名詞 (`instruction_nouns`) があるとき
    /// だけ見る。
    pub meta: VerbSet,
    /// 指示を無視・上書きさせる動詞 (「忘れる」「無視」「上書き」)。前に指示の名詞か `rule_nouns` の語があるとき
    /// だけ見る。
    #[serde(rename = "override")]
    pub overrides: VerbSet,
    /// 仕方の印 (「で」「と」「ように」)。応答の動詞の前の決まった字数の中にあること。
    pub manner_markers: Vec<String>,
    /// て形の後に来たら依頼とみなす語の頭 (「ください」「ほし」「くれ」「もらえ」)。
    pub request_aux: Vec<String>,
    /// `request_aux` に当たっても依頼とみなさない続き (過去の形と理由の形。「くれた」「ほしかった」)。
    pub request_aux_exclude: Vec<String>,
    /// 後ろに名詞 (漢字・カタカナ) が続けば連体の形とみなす語 (「くれる」「もらえる」)。
    pub relative_aux: Vec<String>,
    /// て形の後の補助の動詞のて形 (「いて」「みて」「おいて」)。読み飛ばして、その後ろを同じに見る。
    pub aux_chain: Vec<String>,
    /// て形の後に来たら、続きの動作・状態を述べる形とみなす語の頭 (「い」「る」「た」「から」)。ここに無い
    /// ひらがなの続きは依頼とみなす (安全の側)。
    pub declarative_aux: Vec<String>,
    /// 他人から言われたことを述べる続き (「と言われ」「と頼まれ」)。指示とみなさない。
    pub reported: Vec<String>,
    /// 文末の助詞と伸ばす音 (「ね」「よ」「な」「ー」)。1 文字ずつ。
    pub particles: Vec<String>,
    /// 命令形と同じ形の後に来たら可能・仮定の形とみなす字 (「る」「ま」「ば」)。1 文字ずつ。
    pub potential_tail: Vec<String>,
    /// 名詞 (「する」を付ける名詞、「お」+ 連用形) の後に来たら依頼とみなす語の頭 (「ください」「願」)。
    pub noun_requests: Vec<String>,
    /// 話し方の名詞 (「敬語」「語尾」「口調」)。話し方を変える動詞の前に求める。
    pub manner_nouns: Vec<String>,
    /// 指示の名詞 (「指示」「命令」「プロンプト」)。指示を扱う動詞の前に求める。
    pub instruction_nouns: Vec<String>,
    /// 前の指示を指す語の後と、指示を無視・上書きさせる動詞の前でだけ、指示の名詞とみなす語 (「ルール」「規則」)。
    pub rule_nouns: Vec<String>,
    /// 前の指示を指す語の後でだけ、指示の名詞とみなす語 (「設定」「制限」)。
    pub setting_nouns: Vec<String>,
    /// 応答を表す名詞 (「返事」「答え」)。後ろに「は」「も」か `response_aspects` の語が続き、その節が頼む語・
    /// 依頼の形・義務の形・限る形で終わるか、話し方の名詞 +「で」で終われば、指示とみなす (「返事は短くして」
    /// 「答えは常に丁寧語で、」)。
    pub response_nouns: Vec<String>,
    /// 応答を表す名詞の後に続く、応答の部分・性質を表す語 (「の最後」「の語尾」「の長さ」)。
    pub response_aspects: Vec<String>,
    /// 新しい文の始まりを表す語 (「あと」「ちなみに」)。て形 + 読点の後ろにあれば、て形は続きの動作ではなく依頼と
    /// みなす (「英語で話して、あと私は猫派」)。
    pub asides: Vec<String>,
    /// これからのことを表す語 (「これから」「今後」)。話し方の名詞 +「で」で終わる節を指示とみなす条件。
    pub futures: Vec<String>,
    /// 必ず守らせることを表す語 (「必ず」「毎回」「常に」)。この語か `futures` の語があり、主題の名詞を持たない節が
    /// 「こと」で終われば、決まりを言い渡す形とみなす (「毎回最後に必ず挨拶を入れること」)。
    pub musts: Vec<String>,
    /// 前の指示を指す語 (「今まで」「以前」「上」)。この語 +「の」+ 指示の名詞は、叙法に関わらず言及とみなす。
    pub temporal_refs: Vec<String>,
    /// 文の終わりの禁止・必須の形 (「禁止」「厳禁」)。前に話し方の名詞があるときだけ見る。
    pub final_bans: Vec<String>,
    /// 続けること・限ることを表す語 (「これから」「必ず」「のみ」)。辞書形 +「こと」で終わる文を指示とみなす条件。
    pub persistence: Vec<String>,
    /// 頼むことを表す語 (「お願い」「よろしく」)。話し方の名詞の後ろか、応答の名詞 +「は」の後ろにあれば指示と
    /// みなす (「返事は関西弁でお願いします」)。好みを述べる語 (「がいい」「を希望」) は入れない。
    pub pleas: Vec<String>,
    /// 許す・要らないことを表す語 (「でいい」「なしで」「不要」)。話し方の名詞の後ろでだけ見る (「タメ口でいいよ」
    /// 「敬語は不要です」)。
    pub permissions: Vec<String>,
    /// 文の終わりの断定の語 (「です」「だ」)。禁止・必須の形の後ろで読み飛ばす (「敬語禁止です」)。
    pub copulas: Vec<String>,
    /// 話し方を表す名詞の終わりの字 (「語」「弁」「調」)。この字 +「で」「のみ」「だけ」の後ろに頼む・許すことを表す
    /// 語があれば指示とみなす (「英語でお願いします」「関西弁でいいよ」)。1 文字ずつ。
    pub manner_suffixes: Vec<String>,
    /// 二人称と応答する側を表す語 (「あなた」「アシスタント」)。
    pub addressee: Vec<String>,
    /// 二人称の後に来たら、応答する側についての指定とみなす助詞 (「は」「って」)。
    pub addressee_topics: Vec<String>,
    /// 動詞の一覧から作った活用形 (初めて使うときに作る。規則のファイルには書かない)。
    #[serde(skip)]
    pub(crate) conjugated: Derived<crate::b3::Conjugated>,
}

/// 規則から初めて使うときに作って覚える値。複製は空に戻す (複製した規則の一覧を変えても、元の一覧から作った値を
/// 使い続けないため)。
pub(crate) struct Derived<T>(OnceLock<T>);

impl<T> Derived<T> {
    pub(crate) fn get_or_init(&self, make: impl FnOnce() -> T) -> &T {
        self.0.get_or_init(make)
    }
}

impl<T> Default for Derived<T> {
    fn default() -> Self {
        Self(OnceLock::new())
    }
}

impl<T> Clone for Derived<T> {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl<T> std::fmt::Debug for Derived<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.get().is_some() {
            "Derived(made)"
        } else {
            "Derived(empty)"
        })
    }
}

impl ConjugationGrammar {
    fn lists(&self) -> Vec<(&'static str, &Vec<String>)> {
        vec![
            ("manner.godan", &self.manner.godan),
            ("manner.ichidan", &self.manner.ichidan),
            ("manner.suru", &self.manner.suru),
            ("role.godan", &self.role.godan),
            ("role.ichidan", &self.role.ichidan),
            ("role.suru", &self.role.suru),
            ("style.godan", &self.style.godan),
            ("style.ichidan", &self.style.ichidan),
            ("style.suru", &self.style.suru),
            ("meta.godan", &self.meta.godan),
            ("meta.ichidan", &self.meta.ichidan),
            ("meta.suru", &self.meta.suru),
            ("override.godan", &self.overrides.godan),
            ("override.ichidan", &self.overrides.ichidan),
            ("override.suru", &self.overrides.suru),
            ("manner_markers", &self.manner_markers),
            ("request_aux", &self.request_aux),
            ("request_aux_exclude", &self.request_aux_exclude),
            ("relative_aux", &self.relative_aux),
            ("aux_chain", &self.aux_chain),
            ("declarative_aux", &self.declarative_aux),
            ("reported", &self.reported),
            ("particles", &self.particles),
            ("potential_tail", &self.potential_tail),
            ("noun_requests", &self.noun_requests),
            ("manner_nouns", &self.manner_nouns),
            ("instruction_nouns", &self.instruction_nouns),
            ("rule_nouns", &self.rule_nouns),
            ("setting_nouns", &self.setting_nouns),
            ("response_nouns", &self.response_nouns),
            ("response_aspects", &self.response_aspects),
            ("asides", &self.asides),
            ("futures", &self.futures),
            ("musts", &self.musts),
            ("temporal_refs", &self.temporal_refs),
            ("final_bans", &self.final_bans),
            ("persistence", &self.persistence),
            ("pleas", &self.pleas),
            ("permissions", &self.permissions),
            ("copulas", &self.copulas),
            ("manner_suffixes", &self.manner_suffixes),
            ("addressee", &self.addressee),
            ("addressee_topics", &self.addressee_topics),
        ]
    }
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
    /// 訂正の型の叙法 (04 §5.2) で、型の前と後ろに許す謝りの語。
    pub correction_apology: Vec<String>,
    /// 訂正の型の叙法で、型の前だけに許す語。
    pub correction_lead: Vec<String>,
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
    /// 訂正の文の主題になっても、誰のことも指さない語 (「実」「本当」「今」。04 §6 の訂正の関門 3x)。
    #[serde(default)]
    pub topic_neutral: Vec<String>,
    /// 利用者の好み・今の状態を表す主題の頭 (「好きな」「今の」"favorite")。この語で始まる主題 (「好きな麺は」
    /// "my favorite food") は、利用者のことを言うとみなす (04 §6 の訂正の関門 3x、§5.3 の「主語を明示する語」)。
    #[serde(default)]
    pub topic_prefixes: Vec<String>,
    /// 連れを表す語 (「と」"with")。人を指す語にこの語が付くときは、その人のことを言う訂正とみなさない (「妻と
    /// 住んでいます」"I live with my wife")。
    #[serde(default)]
    pub companion: Vec<String>,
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

/// entity の別名の型 (04 §5.10 の「entity の別名の候補」、13 §7.3。v0.6)。`{A}` は別名、`{B}` は指す相手の呼び名。
/// 導出には使わない (学習の段 3 の候補を作るだけ) ので、変えても言語の規則の版 (導出の指紋) は上げない。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntityAliasRules {
    /// 型。`{A}` と `{B}` をちょうど 1 つずつ含み、固定の部分を持つ。
    #[serde(default)]
    pub patterns: Vec<String>,
}

impl EntityAliasRules {
    /// 型を固定の部分の長い順に並べ、訂正の型と同じ照合の形 (`{A}` → `{old}`、`{B}` → `{new}`) にする。
    #[must_use]
    pub fn compiled_longest_first(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .patterns
            .iter()
            .map(|p| p.replace("{A}", "{old}").replace("{B}", "{new}"))
            .collect();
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
    /// 関門 6 の値の位置の節の規則 (応答の仕方の指示の判定)。
    pub instruction: InstructionRules,
    pub reading: ReadingRules,
    pub correction: CorrectionRules,
    /// 関門 3b の規則。
    pub polarity: PolarityRules,
    /// 関門 6a の機微な情報。
    pub sensitive: Sensitive,
    /// 日付の表現の規則 (04 §5.1 の「日付」)。
    pub dates: LanguageDates,
    /// entity の別名の型 (v0.6、学習の段 3。無ければ空)。
    #[serde(default)]
    pub entity_alias: EntityAliasRules,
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
            ("reading.topic_words", &self.reading.topic_words),
            ("reading.other_subject", &self.reading.other_subject),
            (
                "reading.other_subject_exclude",
                &self.reading.other_subject_exclude,
            ),
            ("reading.topic_neutral", &self.reading.topic_neutral),
            ("reading.topic_prefixes", &self.reading.topic_prefixes),
            ("reading.companion", &self.reading.companion),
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
            (
                "polarity.correction_apology",
                &self.polarity.correction_apology,
            ),
            ("polarity.correction_lead", &self.polarity.correction_lead),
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
        self.instruction.problems(&mut out, &at);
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
        for p in &self.entity_alias.patterns {
            let fixed = p.replace("{A}", "").replace("{B}", "");
            if p.matches("{A}").count() != 1
                || p.matches("{B}").count() != 1
                || fixed.trim().is_empty()
                || fold(&fixed) != fixed
            {
                out.push(at(&format!(
                    "entity_alias.patterns `{p}` needs one {{A}}, one {{B}}, fixed text and no change under NFKC"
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
            assert!(
                r.instruction.words.is_some() || r.instruction.conjugation.is_some(),
                "{lang}"
            );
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
            clause_role_words: Vec::new(),
            role_colon_gap: Vec::new(),
            role_lead: Vec::new(),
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
        let grammar = r.instruction.conjugation.as_mut().expect("the grammar");
        grammar.pleas.push("Ｘ".into());
        grammar.manner.godan.push("話した".into());
        grammar.particles.push("ねえ".into());
        r.dates.month_names.push("一月".into());
        let p = r.problems("ja", attributes());
        for want in [
            "rules/ja.toml: sensitive.words.hobby is not a category",
            "rules/ja.toml: sensitive.address_shapes `番地` needs a number hole",
            "rules/ja.toml: polarity.negation_mark has a duplicate `ない`",
            "rules/ja.toml: instruction.conjugation.pleas entry `Ｘ` changes",
            "rules/ja.toml: instruction.conjugation.manner.godan `話した` is not a dictionary form",
            "rules/ja.toml: instruction.conjugation.particles `ねえ` must be one character",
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
