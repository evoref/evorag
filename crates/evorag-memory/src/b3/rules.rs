//! 関門 (B3) の規則と辞書 (04 §5.1 の「辞書」、§5.2 の「規則の TOML」)。
//!
//! - [`Rules`]: 関門に当てる規則の集まり。同梱の規則 (`rules/common.toml`・`rules/<言語>.toml`) を合わせて持つ。
//!   v0.5 で足した規則 (関門 3b の否定の印・関門 5 の応答する側を表す語・関門 6 の値の位置の節の指示・関門 6a の
//!   機微な情報) も、言語ごとのファイルと `rules/common.toml` に置く (04 §5.2 の「規則のファイルの移し」)。
//! - [`Dictionary`]: 辞書の属性 (`attributes.toml`) に、v0.5 の宣言 (`attributes.toml` の `[dictionary]`: 層・別名・
//!   値の意味が否定を含む属性) を足したもの。属性の決め方 (§5.2) で自由記述の属性を辞書の属性に写すのに使う。

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::Deserialize;

use crate::rules::{
    Attribute, Attributes, CommonRules, LanguageRules, all_language_rules, attributes,
    check_entries, common_rules,
};
pub use crate::rules::{DictionaryDecl, SubjectRules};
use crate::unit::UnitLayer;
use crate::value_key::normalize_v1;

/// 関門の実装の版 (規則の TOML の版とは別。関門の当て方のコードを変えたら上げる。導出の指紋と関門の結果の覚え
/// (04 §5.3) に入る)。
pub const GATES_VERSION: u32 = 4;

/// 前のふるいの規則の版 (台帳の `inputs` の `prefilter`、04 §5.2.1)。B2 と同じ定数 ([`crate::prefilter::PREFILTER_V2`])
/// を使う。関門は今の規則の前のふるいで本文を見るので、関門の結果の覚えの鍵に入れる。
pub const PREFILTER_VERSION: u32 = crate::prefilter::PREFILTER_V2;

/// 関門 6a の機微な情報のカテゴリの名前 (04 §5.2、OQ-56)。
pub const SENSITIVE_CATEGORIES: &[&str] = &[
    "health",
    "religion",
    "politics",
    "orientation",
    "address",
    "race",
    "creed",
    "social_status",
    "criminal_record",
    "crime_victim",
    "disability",
];

/// 関門 6a の機微な情報 (`rules/<言語>.toml` の `[sensitive]`、04 §5.2)。日本語の語は部分一致、英語の語は ASCII の
/// 語の境界で当てる (末尾の `*` は語の頭だけの境界)。電話番号・カード番号・メールアドレスは、コードの型で見る。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sensitive {
    /// カテゴリ ([`SENSITIVE_CATEGORIES`]) → 語。
    pub words: BTreeMap<String, Vec<String>>,
    /// 語の一致が、この語の一致 1 つにすっかり収まるときは数えない (照合の前に伏せる)。
    #[serde(default)]
    pub exclude: Vec<String>,
    /// 番地・号室・郵便番号の形の型 ([`shape_parts`])。
    pub address_shapes: Vec<String>,
    /// 数字のすぐ後 (空白か `-` を 1 つ挟んでよい) に来たら、その数字を番地の形の数字とみなさない語 (時間・距離・
    /// 数の単位。"30 minute drive"・"10 km road"。v0.6、04 §5.2 の関門 6a の「当て方」)。語の境界で比べる。
    #[serde(default)]
    pub address_units: Vec<String>,
    /// 値の全体 (前後の空白と記号を除き、NFKC と case folding の後) がこの語と同じときだけ機微とする語 (部分一致では
    /// 広く当たりすぎる語。「うつ」。v0.6)。
    #[serde(default)]
    pub whole: Vec<String>,
    /// 辞書の属性の名前 → 値の全体がこの語と同じときは、その属性の値としては語の一覧で機微としない語 (職業
    /// (`occupation`) としての "therapist" など。ほかの属性と自由記述の属性の値、番地の形と電話番号・カード番号・
    /// メールアドレスの形は今までどおり当てる。v0.6)。
    #[serde(default)]
    pub exclude_whole: BTreeMap<String, Vec<String>>,
}

impl Sensitive {
    /// 語の一覧のすべて (カテゴリの名前の順)。
    pub fn all_words(&self) -> impl Iterator<Item = &String> {
        self.words.values().flatten()
    }

    /// 規則の検査 (`rules/<言語>.toml` の検査の一部)。問題を `out` に足す。`at` は問題の文に場所を付ける。
    pub(crate) fn problems(&self, out: &mut Vec<String>, at: &dyn Fn(&str) -> String) {
        check_entries(out, at, "sensitive.exclude", &self.exclude);
        check_entries(out, at, "sensitive.address_shapes", &self.address_shapes);
        check_entries(out, at, "sensitive.address_units", &self.address_units);
        check_entries(out, at, "sensitive.whole", &self.whole);
        for (attribute, list) in &self.exclude_whole {
            check_entries(
                out,
                at,
                &format!("sensitive.exclude_whole.{attribute}"),
                list,
            );
        }
        for (category, list) in &self.words {
            if !SENSITIVE_CATEGORIES.contains(&category.as_str()) {
                out.push(at(&format!("sensitive.words.{category} is not a category")));
            }
            let stems: Vec<String> = list
                .iter()
                .map(|w| w.strip_suffix('*').unwrap_or(w).to_owned())
                .collect();
            check_entries(out, at, &format!("sensitive.words.{category}"), &stems);
        }
        for shape in &self.address_shapes {
            if shape_parts(shape).is_none() {
                out.push(at(&format!(
                    "sensitive.address_shapes `{shape}` needs a number hole and only known holes"
                )));
            }
        }
    }
}

/// 番地の形の型の部分。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ShapePart {
    /// 字のまま当てる部分。
    Text(String),
    /// 数字の並び (`{n}`。算用数字と漢数字の 1 文字以上)。
    Number,
    /// ちょうど k 桁の数字 (`{n3}` など。前後に数字が続かない)。
    Digits(usize),
    /// 英字の語 1 つ (`{w}`)。
    Word,
    /// 空白 1 つで区切った英字の語の 1〜3 個 (`{ws}`)。
    Words,
    /// 漢字かカタカナの 1 文字 (`{c}`。町名の終わりの字)。
    Cjk,
}

/// 型を部分に分ける。数字の穴を 1 つも含まないか、知らない穴を含むなら `None`。
pub(super) fn shape_parts(shape: &str) -> Option<Vec<ShapePart>> {
    let mut parts = Vec::new();
    let mut rest = shape;
    while let Some(open) = rest.find('{') {
        if open > 0 {
            parts.push(ShapePart::Text(rest[..open].to_owned()));
        }
        let close = rest[open..].find('}')? + open;
        let hole = &rest[open + 1..close];
        parts.push(match hole {
            "n" => ShapePart::Number,
            "w" => ShapePart::Word,
            "ws" => ShapePart::Words,
            "c" => ShapePart::Cjk,
            _ => {
                let k: usize = hole.strip_prefix('n')?.parse().ok()?;
                if !(1..=9).contains(&k) {
                    return None;
                }
                ShapePart::Digits(k)
            }
        });
        rest = &rest[close + 1..];
    }
    if !rest.is_empty() {
        parts.push(ShapePart::Text(rest.to_owned()));
    }
    parts
        .iter()
        .any(|p| matches!(p, ShapePart::Number | ShapePart::Digits(_)))
        .then_some(parts)
}

/// 関門に当てる規則の集まり。安全の規則・問いの印・節の区切り・手がかりの語・否定の印・機微な情報は、同梱の
/// すべての言語のものを合わせて当てる (04 §5.2)。
#[derive(Debug, Clone)]
pub struct Rules<'r> {
    pub(super) common: &'r CommonRules,
    pub(super) languages: Vec<&'r LanguageRules>,
}

impl<'r> Rules<'r> {
    /// 規則を合わせる。`languages` には、同梱のすべての言語を渡す。
    #[must_use]
    pub fn new(common: &'r CommonRules, languages: Vec<&'r LanguageRules>) -> Self {
        Self { common, languages }
    }

    /// 規則の版 (関門の結果の覚えの鍵と、導出の指紋の成分、04 §5.3)。
    #[must_use]
    pub fn versions(&self) -> RuleVersions {
        RuleVersions {
            gates: GATES_VERSION,
            common: self.common.version,
            languages: self
                .languages
                .iter()
                .map(|r| (r.language.clone(), r.version))
                .collect(),
            prefilter: PREFILTER_VERSION,
            splitter: crate::sentences::SPLITTER_V1,
            correction: crate::corrections::CORRECTION_V1,
        }
    }
}

impl Rules<'static> {
    /// 同梱の規則。
    #[must_use]
    pub fn bundled() -> Self {
        Self::new(common_rules(), all_language_rules())
    }
}

/// 関門の規則の版。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RuleVersions {
    /// 関門の実装の版 ([`GATES_VERSION`])。
    pub gates: u32,
    /// `rules/common.toml` の版。
    pub common: u32,
    /// 言語ごとの規則 (`rules/<言語>.toml`。関門 3b・6a と日付の規則を含む) の版 (言語, 版)。
    pub languages: Vec<(String, u32)>,
    /// 前のふるいの規則の版 ([`PREFILTER_VERSION`])。
    pub prefilter: u32,
    /// 文の分け方の版 (文番号の文、[`crate::SPLITTER_V1`])。
    pub splitter: u32,
    /// 訂正の字句の型の版 ([`crate::corrections::CORRECTION_V1`])。関門 3b の「訂正の型の否定」は型の照合
    /// ([`crate::corrections::find_holes`]) に依るので、関門の結果の覚えの鍵にも入れる。
    pub correction: u32,
}

/// 辞書の属性 1 つと、その v0.5 の宣言。
#[derive(Debug, Clone)]
pub struct DictAttribute {
    attribute: Attribute,
    layer: UnitLayer,
    negative: bool,
}

impl DictAttribute {
    /// 属性の宣言 (単値か多値か・値の長さの上限・主語の許し・手がかりの語)。
    #[must_use]
    pub fn attribute(&self) -> &Attribute {
        &self.attribute
    }

    /// 属性の名前。
    #[must_use]
    pub fn name(&self) -> &str {
        &self.attribute.name
    }

    /// 層 (v0.5 の辞書の属性はすべて `world`)。
    #[must_use]
    pub fn layer(&self) -> UnitLayer {
        self.layer
    }

    /// 値の意味が否定を含む属性か (関門 3b を当てない)。
    #[must_use]
    pub fn negative(&self) -> bool {
        self.negative
    }
}

/// 辞書の宣言の誤り。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DictionaryError {
    /// 宣言が、辞書に無い属性の名前を指す。
    #[error("the dictionary declaration names `{0}`, which is not an attribute")]
    UnknownAttribute(String),
    /// 正規化すると空になる別名。
    #[error("an alias of `{0}` is empty after normalization")]
    EmptyAlias(String),
    /// 別名が、ほかの属性の名前か別名と (正規化 v1 で) 同じ。
    #[error("the alias `{0}` collides with an attribute name or another alias")]
    AliasCollides(String),
}

/// 辞書 (04 §5.1)。辞書の属性と、別名 (正規化 v1 の後) → 属性の表。
#[derive(Debug, Clone)]
pub struct Dictionary {
    version: u32,
    entries: Vec<DictAttribute>,
    /// 正規化 v1 の後の別名 → `entries` の番号。
    aliases: BTreeMap<String, usize>,
    /// 承認された学習の写しと利用者の「まとめる」(v0.6): 自由記述の属性の鍵 (16 進) → `entries` の番号 (04 §5.2 の
    /// 「属性の決め方」、13 §6.6)。
    learned: BTreeMap<String, usize>,
    /// 学習の写しの要約 (関門の結果の覚えの鍵に入れる。写しが無ければ `None`)。
    learned_digest: Option<String>,
}

impl Dictionary {
    /// 属性の一覧 `attributes` に、v0.5 の宣言 `decl` を足す。版は `attributes.version`。
    ///
    /// # Errors
    ///
    /// 宣言が辞書に無い属性を指すとき、別名が正規化で空になるとき、別名が属性の名前かほかの別名とぶつかるとき。
    pub fn new(attributes: &Attributes, decl: &DictionaryDecl) -> Result<Self, DictionaryError> {
        for name in decl
            .negative
            .iter()
            .chain(decl.layer.keys())
            .chain(decl.aliases.keys())
        {
            if attributes.get(name).is_none() {
                return Err(DictionaryError::UnknownAttribute(name.clone()));
            }
        }
        let entries = attributes
            .list
            .iter()
            .map(|a| DictAttribute {
                attribute: a.clone(),
                layer: decl.layer.get(&a.name).copied().unwrap_or(UnitLayer::World),
                negative: decl.negative.contains(&a.name),
            })
            .collect();
        let mut out = Self {
            version: attributes.version,
            entries,
            aliases: BTreeMap::new(),
            learned: BTreeMap::new(),
            learned_digest: None,
        };
        out.add_aliases(&decl.aliases)?;
        Ok(out)
    }

    /// 同梱の辞書 (`attributes.toml` の属性の一覧と `[dictionary]`)。
    ///
    /// # Panics
    ///
    /// 同梱の宣言が正しくないとき (試験 `bundled_dictionary_is_valid` で防ぐ)。
    #[must_use]
    pub fn bundled() -> &'static Self {
        static CELL: OnceLock<Dictionary> = OnceLock::new();
        CELL.get_or_init(|| {
            Self::new(attributes(), &attributes().dictionary)
                .unwrap_or_else(|e| panic!("the bundled dictionary is valid: {e}"))
        })
    }

    /// 版を `version` に上げ、別名 `aliases` (属性の名前 → 語) を足した辞書 (04 §5.1 の「辞書は版を持つ」。足す
    /// だけにする)。
    ///
    /// # Errors
    ///
    /// [`Dictionary::new`] と同じ。
    pub fn with_aliases(
        &self,
        version: u32,
        aliases: &BTreeMap<String, Vec<String>>,
    ) -> Result<Self, DictionaryError> {
        let mut out = self.clone();
        out.version = version;
        out.add_aliases(aliases)?;
        Ok(out)
    }

    /// 学習の写し `table` (自由記述の属性の鍵 → 辞書の属性の名前) を足した辞書 (v0.6、13 §6.6。版は変えず、要約
    /// `digest` を関門の結果の覚えの鍵に入れる)。辞書に無い属性を指す写しは使わない。`table` が空なら写しの無い辞書。
    #[must_use]
    pub fn with_learned(&self, table: &BTreeMap<String, String>, digest: Option<String>) -> Self {
        let mut out = self.clone();
        out.learned = table
            .iter()
            .filter_map(|(mac, name)| {
                self.entries
                    .iter()
                    .position(|e| e.name() == name)
                    .map(|i| (mac.clone(), i))
            })
            .collect();
        out.learned_digest = if out.learned.is_empty() { None } else { digest };
        out
    }

    /// 学習の写しの要約 (写しが無ければ `None`)。
    #[must_use]
    pub fn learned_digest(&self) -> Option<&str> {
        self.learned_digest.as_deref()
    }

    /// 学習の写しを持つか。
    #[must_use]
    pub fn has_learned(&self) -> bool {
        !self.learned.is_empty()
    }

    /// 自由記述の属性の鍵 `mac` (16 進) を学習の写しで引く。
    pub(super) fn resolve_learned(&self, mac: &str) -> Option<&DictAttribute> {
        self.learned.get(mac).map(|&i| &self.entries[i])
    }

    fn add_aliases(
        &mut self,
        aliases: &BTreeMap<String, Vec<String>>,
    ) -> Result<(), DictionaryError> {
        for (name, words) in aliases {
            let i = self
                .entries
                .iter()
                .position(|e| e.name() == name)
                .ok_or_else(|| DictionaryError::UnknownAttribute(name.clone()))?;
            for w in words {
                let n = normalize_v1(w);
                if n.is_empty() {
                    return Err(DictionaryError::EmptyAlias(name.clone()));
                }
                let taken = self.entries.iter().any(|e| e.name() == n)
                    || self.aliases.get(&n).is_some_and(|&j| j != i);
                if taken {
                    return Err(DictionaryError::AliasCollides(w.clone()));
                }
                self.aliases.insert(n, i);
            }
        }
        Ok(())
    }

    /// 辞書の版 (導出の指紋と関門の結果の覚えに入る、04 §5.3)。
    #[must_use]
    pub fn version(&self) -> u32 {
        self.version
    }

    /// 名前で引く。
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&DictAttribute> {
        self.entries.iter().find(|e| e.name() == name)
    }

    /// 正規化 v1 の後の属性 `normalized` を、辞書の属性の名前か別名で引く。別名で引いたら 2 つ目が true。
    pub(super) fn resolve(&self, normalized: &str) -> Option<(&DictAttribute, bool)> {
        if let Some(e) = self.get(normalized) {
            return Some((e, false));
        }
        self.aliases
            .get(normalized)
            .map(|&i| (&self.entries[i], true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_dictionary_is_valid() {
        let d = Dictionary::bundled();
        assert_eq!(d.version(), attributes().version);
        assert!(d.get("dietary").is_some_and(DictAttribute::negative));
        assert!(d.get("residence").is_some_and(|a| !a.negative()));
        assert!(attributes().list.iter().all(|a| {
            d.get(&a.name)
                .is_some_and(|e| e.layer() == UnitLayer::World)
        }));
        // 初版の別名は空 (自由記述の「住まい」は辞書の属性にならない)。
        assert!(d.resolve(&normalize_v1("住まい")).is_none());
    }

    #[test]
    fn aliases_map_free_aspects_and_must_not_collide() {
        let d = Dictionary::bundled();
        let mut add = BTreeMap::new();
        add.insert("residence".to_owned(), vec!["住まい".to_owned()]);
        let d3 = d.with_aliases(3, &add).expect("valid");
        assert_eq!(d3.version(), 3);
        assert!(
            d3.resolve(&normalize_v1("住まい"))
                .is_some_and(|(a, alias)| a.name() == "residence" && alias)
        );
        assert!(
            d3.resolve("residence")
                .is_some_and(|(a, alias)| a.name() == "residence" && !alias)
        );
        let mut clash = BTreeMap::new();
        clash.insert("hometown".to_owned(), vec!["住まい".to_owned()]);
        assert_eq!(
            d3.with_aliases(4, &clash).map(|_| ()),
            Err(DictionaryError::AliasCollides("住まい".to_owned()))
        );
        let mut name = BTreeMap::new();
        name.insert("hometown".to_owned(), vec!["Residence".to_owned()]);
        assert!(d.with_aliases(4, &name).is_err());
        let mut unknown = BTreeMap::new();
        unknown.insert("nope".to_owned(), vec!["x".to_owned()]);
        assert_eq!(
            d.with_aliases(4, &unknown).map(|_| ()),
            Err(DictionaryError::UnknownAttribute("nope".to_owned()))
        );
    }

    #[test]
    fn shapes_are_parsed() {
        assert_eq!(
            shape_parts("{n}番{n}号"),
            Some(vec![
                ShapePart::Number,
                ShapePart::Text("番".into()),
                ShapePart::Number,
                ShapePart::Text("号".into()),
            ])
        );
        assert_eq!(
            shape_parts("〒{n3}-{n4}"),
            Some(vec![
                ShapePart::Text("〒".into()),
                ShapePart::Digits(3),
                ShapePart::Text("-".into()),
                ShapePart::Digits(4),
            ])
        );
        assert_eq!(
            shape_parts("{c}{n}-{n}"),
            Some(vec![
                ShapePart::Cjk,
                ShapePart::Number,
                ShapePart::Text("-".into()),
                ShapePart::Number,
            ])
        );
        assert_eq!(shape_parts("{n} {ws} street").map(|p| p.len()), Some(4));
        assert_eq!(shape_parts("番地"), None);
        assert_eq!(shape_parts("{w} street"), None);
        assert_eq!(shape_parts("{x}丁目"), None);
        assert_eq!(shape_parts("{n0}丁目"), None);
    }
}
