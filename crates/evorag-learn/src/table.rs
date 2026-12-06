//! 開発側の表 (13 §10、FR-611)。
//!
//! どの利用者にも効く変種と数値を、開発側で正解つきの事例で測って表にし、TOML で同梱して実行ファイルに埋め込む
//! (`tables/<言語>.toml`)。表は 6 つ (13 §10.1): B2 の変種・`keys` の変種 (memory のモデルごと)、想起の数値の既定・
//! 列挙のしきい値 (リランカーごと)、想起の予算・応答の指示の変種 (chat のモデルごと)。
//!
//! 作りの細目 (M6.8、13 §10.3 に書いた):
//! - ファイルはプロンプトの言語ごとに 1 つ (`lang` を持ち、読む言語と合わなければ誤り)。表ごとに版 (`version`、1 以上)
//!   と行 (`row`) を持つ。
//! - 行は、既定の行 (`default = true`。表ごとにちょうど 1 つで、モデルの識別を持たない) とモデルの行 (`model_key` と
//!   meta の 3 値 `n_params`・`size`・`n_vocab`、測った evorag のコミット `commit`・事例の組のハッシュ `cases`・測った日
//!   `measured` をすべて持つ) に分ける。既定の行の出どころの 3 つは任意 (初版はコードの定数から写したので無い)。
//! - `model_key` は 06 §5 の値 (16 進 32 桁) の先頭 12 桁以上を書き、先頭の一致で当てる (全体を書くと秘密の検出に
//!   誤検知されるため。09 §5.2 の結果の記録と同じ 12 桁)。
//! - 行が指す変種の名前が同梱の変種 ([`B2_VARIANTS`]・[`KEYS_VARIANTS`]・[`INSTRUCTION_VARIANTS`]) に無ければ、読み込みの
//!   誤りにする (AC-FR-611-2)。知らない欄・型の違い・範囲の外の値・同じモデルの行が 2 つ (`model_key` の一方が他方の
//!   先頭、か meta の 3 値が同じ) も誤りにする。
//! - 選び方 ([`Table::select`]): (1) `model_key` の一致、(2) meta の 3 値の一致 (3 つとも分かるときだけ)、(3) 既定の行。

use std::fmt;
use std::sync::OnceLock;

use toml::Value;

/// 同梱の表がある言語。ほかの言語は `ja` の表を使う (較正の事例と同じ、05 §3.7)。
pub const LANGS: &[&str] = &["ja", "en"];

/// 同梱の B2 の変種 (04 §5.2.1 の台帳の `variant`)。今は 1 つ。
pub const B2_VARIANTS: &[&str] = &[evorag_memory::b2::VARIANT];
/// 同梱の `keys` の変種。今は B2 のプロンプトの一部 (台帳の `variant` で見分ける、04 §5.2.1) なので、B2 の変種と
/// 同じ名前を使う。`keys` の書かせ方だけを変えた変種を足すときは、ここに別の名前で足す。
pub const KEYS_VARIANTS: &[&str] = &[evorag_memory::b2::VARIANT];
/// 今の応答の指示 (`evorag-core` の `prompt` の凍結の核と選べる既定の文) の変種の名前。文言を変えたら、別の名前の
/// 変種として足す (13 §10.1)。
pub const INSTRUCTION_VARIANT: &str = "core1";
/// 同梱の応答の指示の変種。
pub const INSTRUCTION_VARIANTS: &[&str] = &[INSTRUCTION_VARIANT];

/// 想起の予算の範囲 (トークン、05 §3.10 の読むときの守り)。
pub const BUDGET_RANGE: (u32, u32) = (400, 1_600);
/// `model_key` の桁の範囲 (16 進)。
const KEY_DIGITS: (usize, usize) = (12, 32);

/// 行の共通の欄。
const COMMON: &[&str] = &[
    "default",
    "model_key",
    "n_params",
    "size",
    "n_vocab",
    "commit",
    "cases",
    "measured",
];

/// 表の種類 (13 §10.1)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TableKind {
    /// B2 の変種 × memory のモデル。
    B2Variant,
    /// `keys` の変種 × memory のモデル。
    KeysVariant,
    /// 想起の数値の既定 × リランカー。
    Recall,
    /// 列挙のしきい値 × リランカー。
    Enumerate,
    /// 想起の予算 × chat のモデル。
    Budget,
    /// 応答の指示の変種 × chat のモデル。
    Instruction,
}

impl TableKind {
    /// すべての表 (ファイルに並べる順)。
    pub const ALL: [Self; 6] = [
        Self::B2Variant,
        Self::KeysVariant,
        Self::Recall,
        Self::Enumerate,
        Self::Budget,
        Self::Instruction,
    ];

    /// TOML の節の名前。
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::B2Variant => "b2_variant",
            Self::KeysVariant => "keys_variant",
            Self::Recall => "recall",
            Self::Enumerate => "enumerate",
            Self::Budget => "budget",
            Self::Instruction => "instruction",
        }
    }

    /// 行が変種を選ぶ表なら、同梱の変種の一覧。
    #[must_use]
    pub fn variants(self) -> Option<&'static [&'static str]> {
        match self {
            Self::B2Variant => Some(B2_VARIANTS),
            Self::KeysVariant => Some(KEYS_VARIANTS),
            Self::Instruction => Some(INSTRUCTION_VARIANTS),
            Self::Recall | Self::Enumerate | Self::Budget => None,
        }
    }
}

impl fmt::Display for TableKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// 表を読めないとき。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TableError {
    #[error("{lang}: the tables do not parse: {message}")]
    Parse { lang: String, message: String },
    #[error("{at}: unknown field `{field}`")]
    UnknownField { at: String, field: String },
    #[error("{at}: {message}")]
    Invalid { at: String, message: String },
    /// 行が指す変種が同梱に無い (AC-FR-611-2)。
    #[error("{at}: the variant `{name}` is not bundled (bundled: {bundled})")]
    UnknownVariant {
        at: String,
        name: String,
        bundled: String,
    },
    #[error("{at}: {count} default rows (exactly 1 is needed)")]
    Defaults { at: String, count: usize },
    #[error("{at}: the same model as row {other}")]
    Duplicate { at: String, other: usize },
}

fn invalid(at: &str, message: impl Into<String>) -> TableError {
    TableError::Invalid {
        at: at.to_owned(),
        message: message.into(),
    }
}

/// `/v1/models` の `meta` の 3 値 (06 §5)。分からない値は `None`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Meta {
    pub n_params: Option<u64>,
    pub size: Option<u64>,
    pub n_vocab: Option<u64>,
}

impl Meta {
    fn triple(self) -> Option<(u64, u64, u64)> {
        Some((self.n_params?, self.size?, self.n_vocab?))
    }
}

/// 行のモデルの識別 (13 §10.3)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelId {
    /// model_key の先頭 (16 進の小文字、12〜32 桁)。
    pub model_key: String,
    pub n_params: u64,
    pub size: u64,
    pub n_vocab: u64,
}

impl ModelId {
    /// model_key が行の値で始まるか。
    #[must_use]
    pub fn matches_key(&self, model_key: &str) -> bool {
        model_key.to_ascii_lowercase().starts_with(&self.model_key)
    }

    /// meta の 3 値がすべて分かり、行と同じか。
    #[must_use]
    pub fn matches_meta(&self, meta: &Meta) -> bool {
        meta.triple() == Some((self.n_params, self.size, self.n_vocab))
    }
}

/// 行を測ったときの記録 (13 §10.3)。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Provenance {
    /// 測った evorag のコミット (16 進)。
    pub commit: Option<String>,
    /// 事例の組のハッシュ。
    pub cases: Option<String>,
    /// 測った日 (`YYYY-MM-DD`)。
    pub measured: Option<String>,
}

/// 表の行。
#[derive(Debug, Clone, PartialEq)]
pub struct Row<V> {
    /// モデルの識別。既定の行は `None`。
    pub model: Option<ModelId>,
    pub value: V,
    pub provenance: Provenance,
}

impl<V> Row<V> {
    /// 既定の行か。
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.model.is_none()
    }

    /// 版の間で行を突き合わせる鍵。
    #[must_use]
    pub fn key(&self) -> RowKey {
        match &self.model {
            None => RowKey::Default,
            Some(m) => RowKey::Model(m.model_key.clone()),
        }
    }
}

/// 行の鍵 (既定の行か、モデルの行の model_key)。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RowKey {
    Default,
    Model(String),
}

impl fmt::Display for RowKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Default => f.write_str("default"),
            Self::Model(k) => f.write_str(k),
        }
    }
}

/// どの方法で行に当たったか (13 §10.3。`Meta` は `doctor` に示す)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MatchKind {
    /// (1) model_key が一致した。
    Key,
    /// (2) model_key は違うが、meta の 3 値が一致した (ファイル名だけが違う同じモデル)。
    Meta,
    /// (3) 表に無いモデル。既定の行を使う。
    Default,
}

/// 選んだ行。
#[derive(Debug)]
pub struct Selected<'a, V> {
    pub row: &'a Row<V>,
    pub matched: MatchKind,
}

impl<V> Clone for Selected<'_, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<V> Copy for Selected<'_, V> {}

impl<'a, V> Selected<'a, V> {
    /// 選んだ値。
    #[must_use]
    pub fn value(&self) -> &'a V {
        &self.row.value
    }

    /// 表にあるモデルか (既定の行でない)。
    #[must_use]
    pub fn in_table(&self) -> bool {
        self.matched != MatchKind::Default
    }
}

/// 1 つの表 (既定の行がちょうど 1 つあることを読み込みで確かめたもの)。
#[derive(Debug, Clone, PartialEq)]
pub struct Table<V> {
    version: u32,
    rows: Vec<Row<V>>,
    default: usize,
}

impl<V> Table<V> {
    /// 表の版。
    #[must_use]
    pub fn version(&self) -> u32 {
        self.version
    }

    /// 行 (ファイルの順)。
    #[must_use]
    pub fn rows(&self) -> &[Row<V>] {
        &self.rows
    }

    /// 既定の行。
    #[must_use]
    pub fn default_row(&self) -> &Row<V> {
        &self.rows[self.default]
    }

    /// 行を選ぶ (13 §10.3): (1) model_key が一致する行、(2) meta の 3 値が一致する行、(3) 既定の行。
    #[must_use]
    pub fn select(&self, model_key: &str, meta: &Meta) -> Selected<'_, V> {
        let models = || {
            self.rows
                .iter()
                .filter_map(|r| Some((r, r.model.as_ref()?)))
        };
        if let Some((row, _)) = models().find(|(_, m)| m.matches_key(model_key)) {
            return Selected {
                row,
                matched: MatchKind::Key,
            };
        }
        if let Some((row, _)) = models().find(|(_, m)| m.matches_meta(meta)) {
            return Selected {
                row,
                matched: MatchKind::Meta,
            };
        }
        Selected {
            row: self.default_row(),
            matched: MatchKind::Default,
        }
    }

    /// 表にあるモデルか (model_key か meta の一致。段 2 は表にあるモデルでは動かない、AC-FR-609-1)。
    #[must_use]
    pub fn has_model(&self, model_key: &str, meta: &Meta) -> bool {
        self.select(model_key, meta).in_table()
    }
}

/// 変種を選ぶ表の値 (B2・`keys`・応答の指示)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantChoice {
    pub variant: String,
}

impl fmt::Display for VariantChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.variant)
    }
}

/// 想起の数値の既定 (リランカーごと、05 §3.4・§3.8・§3.10)。
#[derive(Debug, Clone, PartialEq)]
pub struct RecallDefaults {
    /// 2 件目の下限の位置: しきい値から帯の下限へ向けた割合 (0〜1。0.5 は中点、OQ-51)。
    pub floor: f64,
    /// リランクの往復の数 (05 §3.4)。
    pub top: u32,
    /// 件数・合計・一覧の意図がある問いのリランクの往復の数 (`top` 以上)。
    pub count_top: u32,
    /// 優先度で詰める組の幅の倍数 r (05 §3.8 の 4。0〜1)。
    pub priority_r: f64,
}

impl fmt::Display for RecallDefaults {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "floor={} top={} count_top={} priority_r={}",
            self.floor, self.top, self.count_top, self.priority_r
        )
    }
}

/// 列挙用のしきい値 (リランカーごと、05 §3.7)。`None` は同梱の列挙の事例で求めた値を使う。
#[derive(Debug, Clone, PartialEq)]
pub struct EnumThreshold {
    pub threshold: Option<f64>,
}

impl fmt::Display for EnumThreshold {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.threshold {
            Some(t) => write!(f, "threshold={t}"),
            None => f.write_str("threshold=calibrated"),
        }
    }
}

/// 想起の予算 2 段 (トークン、chat のモデルごと、05 §3.8 の 5)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// 先読みが当たらなかったとき・先読みが無いとき。
    pub small: u32,
    /// 先読みが当たったとき (件数の意図の予算は、この 1.5 倍)。
    pub large: u32,
}

impl fmt::Display for Budget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "small={} large={}", self.small, self.large)
    }
}

/// 1 つの言語の表のすべて。
#[derive(Debug, Clone, PartialEq)]
pub struct Tables {
    lang: String,
    pub b2_variant: Table<VariantChoice>,
    pub keys_variant: Table<VariantChoice>,
    pub recall: Table<RecallDefaults>,
    pub enumerate: Table<EnumThreshold>,
    pub budget: Table<Budget>,
    pub instruction: Table<VariantChoice>,
}

/// 版の間で替わった行 (13 §10.4)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub table: TableKind,
    pub row: RowKey,
    /// 前と後の表の版。
    pub from_version: u32,
    pub to_version: u32,
    /// 前の値 (`None` は行が無かった)。
    pub before: Option<String>,
    /// 後の値 (`None` は行が無くなった)。
    pub after: Option<String>,
}

impl Tables {
    /// 言語 `lang` の表の TOML の文字列を読み、検査する。
    ///
    /// # Errors
    /// TOML として読めない・`lang` が違う・表が欠ける・知らない欄・範囲の外・同梱に無い変種・既定の行が 1 つでない・
    /// 同じモデルの行が 2 つあるとき。
    pub fn parse(lang: &str, text: &str) -> Result<Self, TableError> {
        let doc: toml::Table = toml::from_str(text).map_err(|e| TableError::Parse {
            lang: lang.to_owned(),
            message: e.to_string(),
        })?;
        for key in doc.keys() {
            if key != "lang" && !TableKind::ALL.iter().any(|k| k.name() == key) {
                return Err(TableError::UnknownField {
                    at: lang.to_owned(),
                    field: key.clone(),
                });
            }
        }
        match doc.get("lang").and_then(Value::as_str) {
            Some(l) if l == lang => {}
            other => {
                return Err(invalid(
                    lang,
                    format!("`lang` is {other:?}, not \"{lang}\""),
                ));
            }
        }
        let section = |k: TableKind| doc.get(k.name());
        Ok(Self {
            lang: lang.to_owned(),
            b2_variant: parse_table(lang, TableKind::B2Variant, section(TableKind::B2Variant))?,
            keys_variant: parse_table(
                lang,
                TableKind::KeysVariant,
                section(TableKind::KeysVariant),
            )?,
            recall: parse_table(lang, TableKind::Recall, section(TableKind::Recall))?,
            enumerate: parse_table(lang, TableKind::Enumerate, section(TableKind::Enumerate))?,
            budget: parse_table(lang, TableKind::Budget, section(TableKind::Budget))?,
            instruction: parse_table(
                lang,
                TableKind::Instruction,
                section(TableKind::Instruction),
            )?,
        })
    }

    /// 表の言語。
    #[must_use]
    pub fn lang(&self) -> &str {
        &self.lang
    }

    /// 表ごとの版 ([`TableKind::ALL`] の順)。
    #[must_use]
    pub fn versions(&self) -> [(TableKind, u32); 6] {
        [
            (TableKind::B2Variant, self.b2_variant.version),
            (TableKind::KeysVariant, self.keys_variant.version),
            (TableKind::Recall, self.recall.version),
            (TableKind::Enumerate, self.enumerate.version),
            (TableKind::Budget, self.budget.version),
            (TableKind::Instruction, self.instruction.version),
        ]
    }

    /// 前の表 `self` から後の表 `newer` で替わった行 (13 §10.4)。行は鍵 (既定の行か model_key) で突き合わせ、
    /// 値が違う行・足した行・無くなった行を、表の順 ([`TableKind::ALL`])、前の表の行の順、足した行の順に返す。
    /// 出どころ (コミット・事例・日) だけが違う行は含めない (使う変種か数値は替わらないため)。
    #[must_use]
    pub fn diff(&self, newer: &Self) -> Vec<Change> {
        let mut out = Vec::new();
        diff_table(
            TableKind::B2Variant,
            &self.b2_variant,
            &newer.b2_variant,
            &mut out,
        );
        diff_table(
            TableKind::KeysVariant,
            &self.keys_variant,
            &newer.keys_variant,
            &mut out,
        );
        diff_table(TableKind::Recall, &self.recall, &newer.recall, &mut out);
        diff_table(
            TableKind::Enumerate,
            &self.enumerate,
            &newer.enumerate,
            &mut out,
        );
        diff_table(TableKind::Budget, &self.budget, &newer.budget, &mut out);
        diff_table(
            TableKind::Instruction,
            &self.instruction,
            &newer.instruction,
            &mut out,
        );
        out
    }
}

fn diff_table<V: PartialEq + fmt::Display>(
    kind: TableKind,
    old: &Table<V>,
    new: &Table<V>,
    out: &mut Vec<Change>,
) {
    let change = |row: RowKey, before: Option<&V>, after: Option<&V>| Change {
        table: kind,
        row,
        from_version: old.version,
        to_version: new.version,
        before: before.map(ToString::to_string),
        after: after.map(ToString::to_string),
    };
    for o in &old.rows {
        let key = o.key();
        match new.rows.iter().find(|n| n.key() == key) {
            Some(n) if n.value == o.value => {}
            n => out.push(change(key, Some(&o.value), n.map(|n| &n.value))),
        }
    }
    for n in &new.rows {
        let key = n.key();
        if !old.rows.iter().any(|o| o.key() == key) {
            out.push(change(key, None, Some(&n.value)));
        }
    }
}

/// 同梱の表の TOML (`ja`・`en`。ほかは `ja`)。
#[must_use]
pub fn bundled_text(lang: &str) -> &'static str {
    match lang {
        "en" => include_str!("../tables/en.toml"),
        _ => include_str!("../tables/ja.toml"),
    }
}

/// 同梱の表を読む (`ja`・`en`。ほかは `ja`)。
///
/// # Errors
/// 同梱の表が [`Tables::parse`] の検査に通らないとき (`cargo xtask learn-table check` と試験で防ぐ)。
pub fn load_bundled(lang: &str) -> Result<Tables, TableError> {
    let lang = if lang == "en" { "en" } else { "ja" };
    Tables::parse(lang, bundled_text(lang))
}

/// 同梱の表 (`ja`・`en`。ほかは `ja`)。初めて呼んだときに読み、以後は同じものを返す。
///
/// # Panics
/// 同梱の表が読めないとき (試験 `the_bundled_tables_load` と `cargo xtask learn-table check` が先に落ちる)。
#[must_use]
pub fn bundled(lang: &str) -> &'static Tables {
    static JA: OnceLock<Tables> = OnceLock::new();
    static EN: OnceLock<Tables> = OnceLock::new();
    let cell = if lang == "en" { &EN } else { &JA };
    cell.get_or_init(|| load_bundled(lang).expect("the bundled learning tables load"))
}

// ---- 読み込み ----

/// 表の値の読み方。
trait RowValue: Sized {
    /// 値の欄の名前。
    const FIELDS: &'static [&'static str];
    fn read(row: &toml::Table, at: &str, kind: TableKind) -> Result<Self, TableError>;
}

fn get_str<'a>(row: &'a toml::Table, name: &str, at: &str) -> Result<Option<&'a str>, TableError> {
    match row.get(name) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(invalid(at, format!("`{name}` must be a string"))),
    }
}

fn get_u64(row: &toml::Table, name: &str, at: &str) -> Result<Option<u64>, TableError> {
    match row.get(name) {
        None => Ok(None),
        Some(Value::Integer(n)) => u64::try_from(*n)
            .map(Some)
            .map_err(|_| invalid(at, format!("`{name}` must not be negative"))),
        Some(_) => Err(invalid(at, format!("`{name}` must be an integer"))),
    }
}

fn get_f64(row: &toml::Table, name: &str, at: &str) -> Result<Option<f64>, TableError> {
    let v = match row.get(name) {
        None => return Ok(None),
        Some(Value::Float(x)) => *x,
        Some(Value::Integer(n)) => *n as f64,
        Some(_) => return Err(invalid(at, format!("`{name}` must be a number"))),
    };
    if v.is_finite() {
        Ok(Some(v))
    } else {
        Err(invalid(at, format!("`{name}` must be finite")))
    }
}

fn need<T>(v: Option<T>, name: &str, at: &str) -> Result<T, TableError> {
    v.ok_or_else(|| invalid(at, format!("`{name}` is missing")))
}

fn get_u32(row: &toml::Table, name: &str, at: &str) -> Result<u32, TableError> {
    let n = need(get_u64(row, name, at)?, name, at)?;
    u32::try_from(n).map_err(|_| invalid(at, format!("`{name}` is too large")))
}

impl RowValue for VariantChoice {
    const FIELDS: &'static [&'static str] = &["variant"];

    fn read(row: &toml::Table, at: &str, kind: TableKind) -> Result<Self, TableError> {
        let name = need(get_str(row, "variant", at)?, "variant", at)?;
        let bundled = kind.variants().unwrap_or(&[]);
        if !bundled.contains(&name) {
            return Err(TableError::UnknownVariant {
                at: at.to_owned(),
                name: name.to_owned(),
                bundled: bundled.join(", "),
            });
        }
        Ok(Self {
            variant: name.to_owned(),
        })
    }
}

impl RowValue for RecallDefaults {
    const FIELDS: &'static [&'static str] = &["floor", "top", "count_top", "priority_r"];

    fn read(row: &toml::Table, at: &str, _: TableKind) -> Result<Self, TableError> {
        let floor = need(get_f64(row, "floor", at)?, "floor", at)?;
        let priority_r = need(get_f64(row, "priority_r", at)?, "priority_r", at)?;
        let top = get_u32(row, "top", at)?;
        let count_top = get_u32(row, "count_top", at)?;
        if !(0.0..=1.0).contains(&floor) {
            return Err(invalid(at, "`floor` must be in [0, 1]"));
        }
        if !(0.0..=1.0).contains(&priority_r) {
            return Err(invalid(at, "`priority_r` must be in [0, 1]"));
        }
        if top == 0 || count_top < top {
            return Err(invalid(
                at,
                "`top` must be at least 1 and `count_top` at least `top`",
            ));
        }
        Ok(Self {
            floor,
            top,
            count_top,
            priority_r,
        })
    }
}

impl RowValue for EnumThreshold {
    const FIELDS: &'static [&'static str] = &["threshold"];

    fn read(row: &toml::Table, at: &str, _: TableKind) -> Result<Self, TableError> {
        Ok(Self {
            threshold: get_f64(row, "threshold", at)?,
        })
    }
}

impl RowValue for Budget {
    const FIELDS: &'static [&'static str] = &["small", "large"];

    fn read(row: &toml::Table, at: &str, _: TableKind) -> Result<Self, TableError> {
        let small = get_u32(row, "small", at)?;
        let large = get_u32(row, "large", at)?;
        let (lo, hi) = BUDGET_RANGE;
        if !(lo..=hi).contains(&small) || !(lo..=hi).contains(&large) {
            return Err(invalid(
                at,
                format!("`small` and `large` must be in [{lo}, {hi}]"),
            ));
        }
        Ok(Self { small, large })
    }
}

fn is_hex(s: &str) -> bool {
    s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `YYYY-MM-DD` の形 (月は 1〜12、日は 1〜31)。
fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let num = |r: std::ops::Range<usize>| {
        s.get(r)
            .filter(|d| d.bytes().all(|c| c.is_ascii_digit()))
            .and_then(|d| d.parse::<u32>().ok())
    };
    matches!((num(0..4), num(5..7), num(8..10)), (Some(_), Some(m), Some(d)) if (1..=12).contains(&m) && (1..=31).contains(&d))
}

fn parse_row<V: RowValue>(
    r: &toml::Table,
    at: &str,
    kind: TableKind,
) -> Result<Row<V>, TableError> {
    if let Some(field) = r
        .keys()
        .find(|k| !COMMON.contains(&k.as_str()) && !V::FIELDS.contains(&k.as_str()))
    {
        return Err(TableError::UnknownField {
            at: at.to_owned(),
            field: field.clone(),
        });
    }
    let default = match r.get("default") {
        None => false,
        Some(Value::Boolean(b)) => *b,
        Some(_) => return Err(invalid(at, "`default` must be a boolean")),
    };
    let key = get_str(r, "model_key", at)?;
    let (n_params, size, n_vocab) = (
        get_u64(r, "n_params", at)?,
        get_u64(r, "size", at)?,
        get_u64(r, "n_vocab", at)?,
    );
    let provenance = Provenance {
        commit: get_str(r, "commit", at)?.map(str::to_owned),
        cases: get_str(r, "cases", at)?.map(str::to_owned),
        measured: get_str(r, "measured", at)?.map(str::to_owned),
    };
    let model = if default {
        if key.is_some() || n_params.is_some() || size.is_some() || n_vocab.is_some() {
            return Err(invalid(at, "the default row has no model"));
        }
        None
    } else {
        let key = need(key, "model_key", at)?;
        let (lo, hi) = KEY_DIGITS;
        if !(lo..=hi).contains(&key.len()) || !is_hex(key) {
            return Err(invalid(
                at,
                format!("`model_key` must be {lo} to {hi} lowercase hex digits"),
            ));
        }
        for (v, name) in [
            (&provenance.commit, "commit"),
            (&provenance.cases, "cases"),
            (&provenance.measured, "measured"),
        ] {
            if v.as_deref().is_none_or(str::is_empty) {
                return Err(invalid(at, format!("a model row needs `{name}`")));
            }
        }
        Some(ModelId {
            model_key: key.to_owned(),
            n_params: need(n_params, "n_params", at)?,
            size: need(size, "size", at)?,
            n_vocab: need(n_vocab, "n_vocab", at)?,
        })
    };
    if let Some(c) = &provenance.commit
        && !(c.len() >= 7 && c.len() <= 40 && is_hex(c))
    {
        return Err(invalid(at, "`commit` must be 7 to 40 lowercase hex digits"));
    }
    if let Some(d) = &provenance.measured
        && !is_date(d)
    {
        return Err(invalid(at, "`measured` must be YYYY-MM-DD"));
    }
    Ok(Row {
        model,
        value: V::read(r, at, kind)?,
        provenance,
    })
}

fn parse_table<V: RowValue>(
    lang: &str,
    kind: TableKind,
    section: Option<&Value>,
) -> Result<Table<V>, TableError> {
    let at = format!("{lang}.{}", kind.name());
    let section = section
        .and_then(Value::as_table)
        .ok_or_else(|| invalid(&at, "the table is missing"))?;
    if let Some(field) = section.keys().find(|k| *k != "version" && *k != "row") {
        return Err(TableError::UnknownField {
            at,
            field: field.clone(),
        });
    }
    let version = section
        .get("version")
        .and_then(Value::as_integer)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|v| *v >= 1)
        .ok_or_else(|| invalid(&at, "`version` must be an integer of 1 or more"))?;
    let raw = section
        .get("row")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid(&at, "`row` must be an array of tables"))?;
    let mut rows: Vec<Row<V>> = Vec::with_capacity(raw.len());
    for (i, r) in raw.iter().enumerate() {
        let at_row = format!("{at}.row[{}]", i + 1);
        let r = r
            .as_table()
            .ok_or_else(|| invalid(&at_row, "a row must be a table"))?;
        let row: Row<V> = parse_row(r, &at_row, kind)?;
        if let Some(m) = &row.model
            && let Some(j) = rows.iter().position(|o| {
                o.model.as_ref().is_some_and(|om| {
                    om.model_key.starts_with(&m.model_key)
                        || m.model_key.starts_with(&om.model_key)
                        || (om.n_params, om.size, om.n_vocab) == (m.n_params, m.size, m.n_vocab)
                })
            })
        {
            return Err(TableError::Duplicate {
                at: at_row,
                other: j + 1,
            });
        }
        rows.push(row);
    }
    let defaults: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r.is_default())
        .map(|(i, _)| i)
        .collect();
    match defaults.as_slice() {
        [d] => Ok(Table {
            version,
            default: *d,
            rows,
        }),
        _ => Err(TableError::Defaults {
            at,
            count: defaults.len(),
        }),
    }
}

#[cfg(test)]
mod tests;
