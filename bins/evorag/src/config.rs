//! `config.toml` (07 §4)。
//!
//! - 先頭に `version = 2` (v0.5 から。v0.4 までは 1、07 §4.1)。
//! - 読めないキー・型の誤り・範囲外の値は、行番号つきのエラーで起動しない (FR-904)。
//! - 後の版で足すキーは、警告を出して無視する (古い版に戻しても起動できるように)。

use std::path::{Path, PathBuf};

use evorag_tui::catalog::Language;
use serde::Deserialize;

/// 設定の形式の版 (03 §12.3)。v0.5 で `[llm.memory]` を足すために 2 に上げた (07 §4.1、OQ-55 の 3)。
pub const CONFIG_VERSION: u32 = 2;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub version: Option<u32>,
    pub ui: Ui,
    pub prompt: Prompt,
    pub llm: Llm,
    pub storage: Storage,
    pub context: Context,
    /// v0.1 のキー (`memory.enabled`) と後の版のキー。中身は使うタスクで読む。
    pub memory: Option<toml::Table>,
    pub retrieval: Option<toml::Table>,
    pub learning: Option<toml::Table>,
    pub update: Option<toml::Table>,
    pub cartridge: Option<toml::Table>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Ui {
    pub language: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Prompt {
    pub language: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Llm {
    pub chat: Chat,
    pub allow_remote: bool,
    /// v0.2 のキー。
    pub embed: Option<toml::Table>,
    pub rerank: Option<toml::Table>,
    /// v0.5 のキー (06 §2.1)。書かなければ chat のサーバとモデルで区切りの呼び出しを行う。
    pub memory: Option<toml::Table>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Chat {
    pub url: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub api_key_env: Option<String>,
    pub generation: GenerationConfig,
    /// v0.1 の Should (`/model`)。
    pub models: Option<Vec<toml::Table>>,
    /// 応答の要求に足す JSON (07 §4.2)。
    pub request_extra: Option<toml::Table>,
    /// v0.2 のキー。
    pub aux_request_extra: Option<toml::Table>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GenerationConfig {
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub max_tokens: Option<u32>,
    pub seed: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Storage {
    pub data_root: Option<PathBuf>,
    pub backup_dir: Option<PathBuf>,
    pub allow_unsafe_location: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Context {
    pub reserve_for_output: Option<usize>,
    pub budget: Option<toml::Table>,
}

/// 読んだ設定と、警告 (後の版のキー)。
#[derive(Debug)]
pub struct Loaded {
    pub config: Config,
    pub ignored: Vec<String>,
    /// 古い版の設定を書き換えたときの、元のファイルの写し (03 §12.3、FR-807)。
    pub migrated: Option<PathBuf>,
    /// 古い版の設定を書き換えられなかった・見送った理由 (ファイルの名前を含む)。古い版のまま読んで続ける
    /// (07 §4.1 の「移行の書き方」)。
    pub migrate_failed: Option<String>,
    /// `[llm.memory]` に `url` も `model` も無いのに `request_extra` を書いた (使わないことを警告する、07 §4.2)。
    pub memory_extra_unused: bool,
}

fn line_of(text: &str, key: &str) -> usize {
    text.lines()
        .position(|l| l.trim_start().starts_with(key))
        .map_or(0, |i| i + 1)
}

/// 表の見出しの行 (`[name]`・`[[name]]`。後ろのコメントは許す) なら、表の名前。
fn table_header(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('[')?;
    let (rest, close) = match rest.strip_prefix('[') {
        Some(r) => (r, "]]"),
        None => (rest, "]"),
    };
    let end = rest.find(close)?;
    let after = rest[end + close.len()..].trim_start();
    (after.is_empty() || after.starts_with('#')).then(|| rest[..end].trim())
}

/// 表 `table` のキー `key` の行。`[table]` の下の `key = …`、`table.key = …`、インラインの表
/// (`table = { key = … }`) の行を探す。見つからなければ `line_of` と同じく、キーの名前で始まる最初の行。
fn line_of_in(text: &str, table: &str, key: &str) -> usize {
    // `k = …` の `=` の後ろ (k の後に `=` が無ければ `None`)。
    let value_of = |l: &str, k: &str| -> Option<String> {
        let rest = l.strip_prefix(k)?.trim_start();
        rest.strip_prefix('=').map(|v| v.trim_start().to_owned())
    };
    let dotted = format!("{table}.{key}");
    let mut current = String::new();
    for (i, l) in text.lines().enumerate() {
        let l = l.trim();
        if let Some(name) = table_header(l) {
            current = name.to_owned();
            continue;
        }
        let found = if current == table {
            value_of(l, key).is_some()
        } else if current.is_empty() {
            value_of(l, &dotted).is_some()
                || value_of(l, table).is_some_and(|v| {
                    v.starts_with('{')
                        && v[1..]
                            .split(',')
                            .any(|item| value_of(item.trim(), key).is_some())
                })
        } else {
            false
        };
        if found {
            return i + 1;
        }
    }
    line_of(text, key)
}

/// 先頭の BOM (UTF-8 の `EF BB BF`)。設定の先頭にあれば許し、移行でもそのまま残す (07 §4.1)。
const BOM: char = '\u{feff}';

/// 読む。ファイルが無ければ既定の設定 (setup で作る、07 §5)。
///
/// `migrate` なら、古い版の設定を、元のファイルを `config.toml.bak-v<旧版>` に写してから今の版に書き換える
/// (03 §12.3、FR-807、07 §4.1 の「移行の細目」と「移行の書き方」)。どの移行も中身を変えずに版だけを上げる
/// (コメントを残す)。
/// - 版 0 (`version` の無いもの) から: 先頭に `version = 2` を足す。
/// - 版 1 (v0.1〜v0.4) から: `version = 1` の値を 2 に書き換える (07 §4.1。v0.4 は `[llm.memory]` を読めない)。
///
/// 書き換えられない・見送ったときは、`migrate_failed` に理由を入れて古い版のまま返す (止めない)。
///
/// # Errors
///
/// 設定を読めない・設定の誤り (行番号つき)。
pub fn load(path: &Path, migrate: bool) -> Result<Loaded, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let at = |e: String| format!("{}: {e}", path.display());
    let mut loaded = parse(&text).map_err(at)?;
    let old = loaded.config.version.unwrap_or(0);
    if migrate && old < CONFIG_VERSION && !text.trim_start_matches(BOM).trim().is_empty() {
        match migrate_file(path, &text, old) {
            Ok(backup) => {
                loaded.config.version = Some(CONFIG_VERSION);
                loaded.migrated = Some(backup);
            }
            Err(e) => loaded.migrate_failed = Some(e),
        }
    }
    Ok(loaded)
}

/// 版 `old` の設定のファイルを今の版に書き換え、元の写しの置き場所を返す (07 §4.1 の「移行の書き方」)。
/// 写しと書き換えた設定は所有者だけの権限で作り、一時のファイルに書き切ってから入れ替える。失敗したら
/// 一時のファイルを消す。誤りの文言は、失敗したファイルの名前を含む。
fn migrate_file(path: &Path, text: &str, old: u32) -> Result<PathBuf, String> {
    use evorag_store::fsutil;
    let at = |p: &Path, e: &dyn std::fmt::Display| format!("{}: {e}", p.display());
    // リンクを入れ替えると、リンクの先ではなくリンクそのものが普通のファイルになるので見送る。
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => {
            return Err(at(path, &"a symbolic link is not rewritten"));
        }
        // 読み取り専用の設定は、利用者が書き換えないよう求めたものとみなして見送る (Unix ではフォルダが書ければ
        // 入れ替えに成功してしまうため、OS に頼らずここで止める。07 §4.1 の「移行の書き方」)。
        Ok(m) if m.permissions().readonly() => {
            return Err(at(path, &"a read-only file is not rewritten"));
        }
        Ok(_) => {}
        Err(e) => return Err(at(path, &e)),
    }
    let new = migrated_text(text, old).map_err(|e| at(path, &e))?;
    let backup = free_backup_name(path, old);
    if let Err(e) = write_private_durable(&backup, text.as_bytes()) {
        let _ = std::fs::remove_file(&backup);
        return Err(at(&backup, &e));
    }
    let tmp = path.with_extension("toml.tmp");
    let replaced = (|| -> std::io::Result<()> {
        // 前の移行の残り。
        match std::fs::remove_file(&tmp) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        write_private_durable(&tmp, new.as_bytes())?;
        fsutil::rename_durable(&tmp, path)
    })();
    if let Err(e) = replaced {
        let _ = std::fs::remove_file(&tmp);
        // 元のファイルは変わっていないので、この回の写しも残さない (失敗が続くたびに写しが増えないように)。
        let _ = std::fs::remove_file(&backup);
        return Err(at(path, &e));
    }
    Ok(backup)
}

/// 所有者だけが読み書きできるファイルとして書き (03 §2.1)、ディスクへ書き切る。
fn write_private_durable(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    evorag_store::fsutil::prepare_private_file(path)?;
    std::fs::write(path, bytes)?;
    evorag_store::fsutil::sync_file(path)
}

/// 元の写しの名前 (`config.toml.bak-v<旧版>`)。既にあれば上書きせず、`.<番号>` を足した空いている名前。
fn free_backup_name(path: &Path, old: u32) -> PathBuf {
    let name = path
        .file_name()
        .map_or("config.toml".into(), |n| n.to_string_lossy());
    let base = format!("{name}.bak-v{old}");
    let taken = |p: &Path| std::fs::symlink_metadata(p).is_ok();
    let first = path.with_file_name(&base);
    if !taken(&first) {
        return first;
    }
    (1u32..)
        .map(|n| path.with_file_name(format!("{base}.{n}")))
        .find(|p| !taken(p))
        .expect("a free backup name")
}

/// 版 `old` の設定の文を、今の版の文に書き換える (中身を変えずに版だけを上げる、03 §12.3)。書き換えた文が
/// 今の版として読めることを確かめる。先頭の BOM はそのまま残す。
fn migrated_text(text: &str, old: u32) -> Result<String, String> {
    let (bom, text) = match text.strip_prefix(BOM) {
        Some(rest) => (BOM.to_string(), rest),
        None => (String::new(), text),
    };
    let new = if old == 0 {
        format!(
            "version = {CONFIG_VERSION}
{text}"
        )
    } else {
        // 最初の表の見出しより前にある `version = <old>` の行の値だけを書き換える (後ろのコメントは残す)。
        let mut done = false;
        let mut out = String::with_capacity(text.len());
        let mut in_table = false;
        for line in text.split_inclusive('\n') {
            let trimmed = line.trim_start();
            in_table |= table_header(trimmed.trim_end()).is_some();
            if !done && !in_table {
                let indent = &line[..line.len() - trimmed.len()];
                let value = trimmed
                    .strip_prefix("version")
                    .map(str::trim_start)
                    .and_then(|r| r.strip_prefix('='))
                    .map(str::trim_start);
                let old_text = old.to_string();
                if let Some(rest) = value.and_then(|v| v.strip_prefix(old_text.as_str()))
                    && !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                {
                    out.push_str(&format!("{indent}version = {CONFIG_VERSION}{rest}"));
                    done = true;
                    continue;
                }
            }
            out.push_str(line);
        }
        if !done {
            return Err(format!(
                "line {}: version = {old} could not be rewritten",
                line_of(text, "version")
            ));
        }
        out
    };
    let new = format!("{bom}{new}");
    match parse(&new) {
        Ok(l) if l.config.version == Some(CONFIG_VERSION) => Ok(new),
        Ok(_) => Err(format!(
            "line {}: version = {old} could not be rewritten",
            line_of(text, "version")
        )),
        Err(e) => Err(e),
    }
}

/// 古い版の設定を今の版に書き換える ([`load`] の `migrate`)。書き換えたら、元のファイルの写しを返す。
/// TUI の起動は、v0.5 の根を開けた後にこれを呼ぶ (07 §4.1。取り込みを断った・起動が止まったときは設定に
/// 触れない)。
///
/// # Errors
///
/// 書き換えられなかった・見送った理由 (ファイルの名前を含む)。呼ぶ側は警告して古い版のまま続ける。
pub fn migrate(path: &Path) -> Result<Option<PathBuf>, String> {
    let l = load(path, true)?;
    match l.migrate_failed {
        Some(e) => Err(e),
        None => Ok(l.migrated),
    }
}

/// `evorag update` が読む設定 (12 §7.2)。設定を書き換えない。
#[derive(Debug)]
pub struct UpdateConfig {
    pub data_root: Option<PathBuf>,
    pub backup_dir: Option<PathBuf>,
    /// `update.trusted_keys` (読むときに確かめた)。
    pub trusted_keys: Vec<evorag_update::TrustedKey>,
    /// 設定の形式の版 (`version`。書いていなければ 0。ファイルが無ければ `None`)。
    pub version: Option<u32>,
    /// 後の版のキー (警告する)。
    pub ignored: Vec<String>,
}

/// `evorag update` の設定を読む。設定は書き換えない (移行しない)。
///
/// `config.toml` がこの版の読めない新しい形式の版 (`version` が [`CONFIG_VERSION`] より大きい) でも、
/// 更新で古い版に戻した後や、新しい版を入れ直すときに使えるように、TOML として読めれば
/// `storage.data_root`・`storage.backup_dir`・`update.trusted_keys` だけを読む。`update.trusted_keys` の
/// 誤りと、ほかの設定の誤りは、これまでどおり誤りにする (終了コード 4)。
pub fn load_for_update(path: &Path) -> Result<UpdateConfig, String> {
    let (text, exists) = match std::fs::read_to_string(path) {
        Ok(t) => (t, true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (String::new(), false),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let at = |e: String| format!("{}: {e}", path.display());
    match parse(&text) {
        Ok(l) => Ok(UpdateConfig {
            trusted_keys: l.config.trusted_keys(),
            data_root: l.config.storage.data_root,
            backup_dir: l.config.storage.backup_dir,
            version: exists.then(|| l.config.version.unwrap_or(0)),
            ignored: l.ignored,
        }),
        Err(e) => {
            let Ok(table) = toml::from_str::<toml::Table>(&text) else {
                return Err(at(e));
            };
            match table.get("version").and_then(toml::Value::as_integer) {
                Some(v) if v > i64::from(CONFIG_VERSION) => {
                    let version = u32::try_from(v).map_err(|_| {
                        at(format!(
                            "line {}: version = {v} is out of range",
                            line_of(&text, "version")
                        ))
                    })?;
                    newer_for_update(&text, &table, version).map_err(at)
                }
                _ => Err(at(e)),
            }
        }
    }
}

/// 設定が、この版の読めない新しい形式の版 (`version` が [`CONFIG_VERSION`] より大きい) なら、
/// `evorag update` と同じ読み方 ([`load_for_update`]) で読んだもの。ほか (読めない理由が版でない、
/// `evorag update` の読み方でも読めない) は `None`。
pub fn newer_config(path: &Path) -> Option<UpdateConfig> {
    load_for_update(path)
        .ok()
        .filter(|u| u.version.is_some_and(|v| v > CONFIG_VERSION))
}

/// 新しい形式の版の設定から、`evorag update` の使うキーだけを読む ([`load_for_update`])。
///
/// `storage`・`update` が表でないときは、既定の値を使わずに誤りにする (行番号つき)。
fn newer_for_update(text: &str, table: &toml::Table, version: u32) -> Result<UpdateConfig, String> {
    let section = |name: &str| -> Result<Option<&toml::Table>, String> {
        match table.get(name) {
            None => Ok(None),
            Some(toml::Value::Table(t)) => Ok(Some(t)),
            Some(_) => Err(format!(
                "line {}: {name} must be a table",
                line_of(text, name)
            )),
        }
    };
    let storage = section("storage")?;
    let update = section("update")?;
    let path_of = |key: &str| -> Result<Option<PathBuf>, String> {
        match storage.and_then(|s| s.get(key)) {
            None => Ok(None),
            Some(toml::Value::String(s)) => Ok(Some(PathBuf::from(s))),
            Some(_) => Err(format!(
                "line {}: storage.{key} must be a string",
                line_of(text, key)
            )),
        }
    };
    let trusted_keys = match update.and_then(|u| u.get(TRUSTED_KEYS)) {
        None => Vec::new(),
        Some(keys) => trusted_keys(keys).map_err(|e| {
            format!(
                "line {}: update.{TRUSTED_KEYS} {e}",
                line_of(text, TRUSTED_KEYS)
            )
        })?,
    };
    Ok(UpdateConfig {
        data_root: path_of("data_root")?,
        backup_dir: path_of("backup_dir")?,
        trusted_keys,
        version: Some(version),
        ignored: Vec::new(),
    })
}

pub fn parse(text: &str) -> Result<Loaded, String> {
    let text = text.strip_prefix(BOM).unwrap_or(text);
    // toml の誤りは行と桁を含む。
    let config: Config = toml::from_str(text).map_err(|e| e.to_string().trim().to_owned())?;
    // 古い版 (1) は読める (TUI の起動で今の版に書き換える)。新しい版は読めない。
    if let Some(v) = config.version
        && !(1..=CONFIG_VERSION).contains(&v)
    {
        return Err(format!(
            "line {}: version = {v} is not supported (this evorag reads version {CONFIG_VERSION})",
            line_of(text, "version")
        ));
    }
    let g = &config.llm.chat.generation;
    if let Some(t) = g.temperature
        && !(0.0..=2.0).contains(&t)
    {
        return Err(format!(
            "line {}: llm.chat.generation.temperature must be between 0 and 2",
            line_of(text, "temperature")
        ));
    }
    if let Some(p) = g.top_p
        && !(0.0..=1.0).contains(&p)
    {
        return Err(format!(
            "line {}: llm.chat.generation.top_p must be between 0 and 1",
            line_of(text, "top_p")
        ));
    }
    if let Some(l) = &config.prompt.language
        && !matches!(l.as_str(), "ja" | "en")
    {
        return Err(format!(
            "line {}: prompt.language must be \"ja\" or \"en\"",
            line_of_in(text, "prompt", "language")
        ));
    }
    if let Some(l) = &config.ui.language
        && Language::parse(l).is_none()
    {
        return Err(format!(
            "line {}: ui.language must be \"ja\" or \"en\"",
            line_of_in(text, "ui", "language")
        ));
    }
    let mut ignored = Vec::new();
    let mut memory_extra_unused = false;
    for (name, t) in [
        ("llm.embed", &config.llm.embed),
        ("llm.rerank", &config.llm.rerank),
    ] {
        if let Some(t) = t {
            for k in ROLE_KEYS {
                if t.get(k).is_some_and(|v| !v.is_str()) {
                    return Err(format!(
                        "line {}: {name}.{k} must be a string",
                        line_of(text, k)
                    ));
                }
            }
            for k in t.keys().filter(|k| !ROLE_KEYS.contains(&k.as_str())) {
                ignored.push(format!("{name}.{k}"));
            }
        }
    }
    if let Some(t) = &config.llm.memory {
        for k in ROLE_KEYS {
            if t.get(k).is_some_and(|v| !v.is_str()) {
                return Err(format!(
                    "line {}: llm.memory.{k} must be a string",
                    line_of_in(text, "llm.memory", k)
                ));
            }
        }
        if t.get(REQUEST_EXTRA).is_some_and(|v| !v.is_table()) {
            return Err(format!(
                "line {}: llm.memory.{REQUEST_EXTRA} must be a table",
                line_of_in(text, "llm.memory", REQUEST_EXTRA)
            ));
        }
        for k in t
            .keys()
            .filter(|k| !ROLE_KEYS.contains(&k.as_str()) && k.as_str() != REQUEST_EXTRA)
        {
            ignored.push(format!("llm.memory.{k}"));
        }
        // `url` も `model` も無ければ memory の役割は無い (chat と同じ) ので、`request_extra` は使わない
        // (chat には `llm.chat.aux_request_extra` が効く、07 §4.2)。
        let set = |k: &str| {
            t.get(k)
                .and_then(|v| v.as_str())
                .is_some_and(|v| !v.trim().is_empty())
        };
        if t.contains_key(REQUEST_EXTRA) && !set("url") && !set("model") {
            memory_extra_unused = true;
        }
    }
    if let Some(u) = &config.update {
        if let Some(keys) = u.get(TRUSTED_KEYS) {
            trusted_keys(keys).map_err(|e| {
                format!(
                    "line {}: update.{TRUSTED_KEYS} {e}",
                    line_of(text, TRUSTED_KEYS)
                )
            })?;
        }
        for k in u.keys().filter(|k| k.as_str() != TRUSTED_KEYS) {
            ignored.push(format!("update.{k}"));
        }
    }
    if config.cartridge.is_some() {
        ignored.push("cartridge".to_owned());
    }
    if let Some(l) = &config.learning {
        // 読むのは、学習の輪のまとめのスイッチ、優先度の明示の対・別名の鍵のスイッチ (M6.6)、段ごとのスイッチと
        // `require_approval` (M6.8) (07 §4.2)。ほかの `learning.*` (`proposer_model` など) は読んで無視し、通知を
        // 出す。
        for k in LEARNING_SWITCHES {
            if l.get(*k).is_some_and(|v| !v.is_bool()) {
                return Err(format!(
                    "line {}: learning.{k} must be true or false",
                    line_of(text, k)
                ));
            }
        }
        for k in l
            .keys()
            .filter(|k| !LEARNING_SWITCHES.contains(&k.as_str()))
        {
            ignored.push(format!("learning.{k}"));
        }
    }
    if let Some(m) = &config.memory {
        if m.get("enabled").is_some_and(|v| !v.is_bool()) {
            return Err(format!(
                "line {}: memory.enabled must be true or false",
                line_of(text, "enabled")
            ));
        }
        if m.get(PRIORITY).is_some_and(|v| !v.is_bool()) {
            return Err(format!(
                "line {}: memory.{PRIORITY} must be true or false",
                line_of(text, PRIORITY)
            ));
        }
        if m.get("sleep_time").is_some_and(|v| !v.is_bool()) {
            return Err(format!(
                "line {}: memory.sleep_time must be true or false",
                line_of(text, "sleep_time")
            ));
        }
        if m.get("idle_seconds")
            .is_some_and(|v| v.as_integer().is_none_or(|n| !(1..=86_400).contains(&n)))
        {
            return Err(format!(
                "line {}: memory.idle_seconds must be an integer from 1 to 86400",
                line_of(text, "idle_seconds")
            ));
        }
        if m.get("on_battery")
            .is_some_and(|v| v.as_str().and_then(evorag_core::OnBattery::parse).is_none())
        {
            return Err(format!(
                "line {}: memory.on_battery must be \"reduce\", \"normal\" or \"stop\"",
                line_of(text, "on_battery")
            ));
        }
        for k in [ORGANIZE, TOPIC_TITLES] {
            if m.get(k).is_some_and(|v| !v.is_bool()) {
                return Err(format!(
                    "line {}: memory.{k} must be true or false",
                    line_of(text, k)
                ));
            }
        }
        if m.get(LONG_IDLE_SECONDS)
            .is_some_and(|v| v.as_integer().is_none_or(|n| !(1..=86_400).contains(&n)))
        {
            return Err(format!(
                "line {}: memory.{LONG_IDLE_SECONDS} must be an integer from 1 to 86400",
                line_of(text, LONG_IDLE_SECONDS)
            ));
        }
        let max = i64::from(evorag_core::probe::MAX_REASONING_BUDGET);
        if m.get(REASONING_BUDGET)
            .is_some_and(|v| v.as_integer().is_none_or(|n| !(0..=max).contains(&n)))
        {
            return Err(format!(
                "line {}: memory.{REASONING_BUDGET} must be an integer from 0 to {max}",
                line_of(text, REASONING_BUDGET)
            ));
        }
        for k in m.keys().filter(|k| {
            ![
                "enabled",
                "sleep_time",
                "idle_seconds",
                "on_battery",
                REASONING_BUDGET,
                ORGANIZE,
                TOPIC_TITLES,
                LONG_IDLE_SECONDS,
                PRIORITY,
            ]
            .contains(&k.as_str())
        }) {
            ignored.push(format!("memory.{k}"));
        }
    }
    if config
        .retrieval
        .as_ref()
        .and_then(|r| r.get("precompute"))
        .is_some_and(|v| !v.is_bool())
    {
        return Err(format!(
            "line {}: retrieval.precompute must be true or false",
            line_of(text, "precompute")
        ));
    }
    Ok(Loaded {
        config,
        ignored,
        migrated: None,
        migrate_failed: None,
        memory_extra_unused,
    })
}

/// `memory.priority` のキー (v0.6、07 §4.2)。
const PRIORITY: &str = "priority";

/// 読む `learning.*` のスイッチ (v0.6 の M6.6・M6.8、07 §4.2)。
const LEARNING_SWITCHES: &[&str] = &[
    "enabled",
    "alias_keys",
    "pair_priority",
    "recall",
    "variant",
    "dictionary",
    "query_words",
    "require_approval",
];

/// `update.trusted_keys` のキー (07 §4.2)。
const TRUSTED_KEYS: &str = "trusted_keys";
/// `memory.reasoning_budget` のキー (v0.6、07 §4.2)。
const REASONING_BUDGET: &str = "reasoning_budget";
/// `memory.organize`・`memory.topic_titles`・`memory.long_idle_seconds` のキー (v0.6、07 §4.2)。
const ORGANIZE: &str = "organize";
const TOPIC_TITLES: &str = "topic_titles";
const LONG_IDLE_SECONDS: &str = "long_idle_seconds";
/// 役割の表 (`llm.embed`・`llm.rerank`・`llm.memory`) の接続のキー (06 §2)。
const ROLE_KEYS: [&str; 4] = ["url", "model", "api_key", "api_key_env"];
/// `llm.memory` の要求に足す JSON のキー (07 §4.2)。
const REQUEST_EXTRA: &str = "request_extra";

/// `update.trusted_keys` の値を、更新の署名を確かめる鍵として読む (07 §4.2)。
fn trusted_keys(value: &toml::Value) -> Result<Vec<evorag_update::TrustedKey>, String> {
    let not_strings = || "must be an array of strings".to_owned();
    value
        .as_array()
        .ok_or_else(not_strings)?
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let s = v.as_str().ok_or_else(not_strings)?;
            evorag_update::TrustedKey::from_config(s).map_err(|e| format!("[{i}]: {e}"))
        })
        .collect()
}

impl Config {
    /// 設定で足した、更新の署名を確かめる鍵 (`update.trusted_keys`、07 §4.2)。値は読むときに確かめた。
    pub fn trusted_keys(&self) -> Vec<evorag_update::TrustedKey> {
        self.update
            .as_ref()
            .and_then(|u| u.get(TRUSTED_KEYS))
            .and_then(|v| trusted_keys(v).ok())
            .unwrap_or_default()
    }

    /// UI の言語 (`ui.language`、07 §6)。書かなければ `ja`。値は読むときに確かめた。
    pub fn ui_language(&self) -> Language {
        self.ui
            .language
            .as_deref()
            .and_then(Language::parse)
            .unwrap_or_default()
    }

    /// 新しいデータ根に記録するプロンプトの言語 (07 §6.1)。設定の `prompt.language` が無ければ、UI の言語。
    /// データ根に記録があれば、コアは記録した言語で動く (この値は使わない)。
    pub fn prompt_language(&self) -> evorag_core::PromptLanguage {
        use evorag_core::PromptLanguage;
        self.prompt
            .language
            .as_deref()
            .and_then(PromptLanguage::parse)
            .unwrap_or(match self.ui_language() {
                Language::Ja => PromptLanguage::Ja,
                Language::En => PromptLanguage::En,
            })
    }

    /// `prompt.language` を設定に書いたか (書いた値が記録と違うときだけ知らせる、07 §6.1)。
    pub fn prompt_language_explicit(&self) -> bool {
        self.prompt.language.is_some()
    }

    /// 裏の処理の設定 (`memory.sleep_time`・`idle_seconds`・`on_battery`、07 §4.2)。値は読むときに確かめた。
    pub fn sleep(&self) -> evorag_core::SleepConfig {
        let d = evorag_core::SleepConfig::default();
        let m = self.memory.as_ref();
        let get = |k: &str| m.and_then(|m| m.get(k));
        evorag_core::SleepConfig {
            enabled: get("sleep_time")
                .and_then(toml::Value::as_bool)
                .unwrap_or(d.enabled),
            idle: get("idle_seconds")
                .and_then(toml::Value::as_integer)
                .and_then(|n| u64::try_from(n).ok())
                .map_or(d.idle, std::time::Duration::from_secs),
            on_battery: get("on_battery")
                .and_then(toml::Value::as_str)
                .and_then(evorag_core::OnBattery::parse)
                .unwrap_or(d.on_battery),
            organize: get(ORGANIZE)
                .and_then(toml::Value::as_bool)
                .unwrap_or(d.organize),
            topic_titles: get(TOPIC_TITLES)
                .and_then(toml::Value::as_bool)
                .unwrap_or(d.topic_titles),
            long_idle: get(LONG_IDLE_SECONDS)
                .and_then(toml::Value::as_integer)
                .and_then(|n| u64::try_from(n).ok())
                .map_or(d.long_idle, std::time::Duration::from_secs),
        }
    }

    /// `retrieval.precompute` (07 §4.2)。書かないときは、ループバック以外を許した設定では切る (送っていない
    /// 入力が別の機械へ出るため、05 §4.5)。
    pub fn precompute(&self) -> bool {
        self.retrieval
            .as_ref()
            .and_then(|r| r.get("precompute"))
            .and_then(toml::Value::as_bool)
            .unwrap_or(!self.llm.allow_remote)
    }

    /// `memory.reasoning_budget` (v0.6、07 §4.2): 思考だけのモデルの思考の予算 (トークン)。書かなければ 2,048。値は
    /// 読むときに確かめた。
    pub fn reasoning_budget(&self) -> u32 {
        self.memory
            .as_ref()
            .and_then(|m| m.get(REASONING_BUDGET))
            .and_then(toml::Value::as_integer)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(evorag_core::probe::DEFAULT_REASONING_BUDGET)
    }

    /// 優先度と別名の鍵のスイッチ (v0.6、07 §4.2 の `memory.priority`・`learning.pair_priority`・
    /// `learning.alias_keys`。`learning.enabled = false` は `learning.*` をまとめて切る)。値は読むときに確かめた。
    pub fn priority_switches(&self) -> evorag_core::PrioritySwitches {
        let memory = |k: &str| {
            self.memory
                .as_ref()
                .and_then(|m| m.get(k))
                .and_then(toml::Value::as_bool)
        };
        let learning = |k: &str| {
            self.learning
                .as_ref()
                .and_then(|l| l.get(k))
                .and_then(toml::Value::as_bool)
        };
        evorag_core::PrioritySwitches {
            priority: memory(PRIORITY).unwrap_or(true),
            pair_priority: learning("pair_priority").unwrap_or(true),
            alias_keys: learning("alias_keys").unwrap_or(true),
        }
        .within(&self.learning_switches())
    }

    /// 学習の輪のスイッチ (v0.6 の M6.8、07 §4.2 の `learning.*`)。`learning.enabled = false` は段のスイッチを
    /// まとめて切る。値は読むときに確かめた。
    pub fn learning_switches(&self) -> evorag_core::LearningSwitches {
        let learning = |k: &str| {
            self.learning
                .as_ref()
                .and_then(|l| l.get(k))
                .and_then(toml::Value::as_bool)
                .unwrap_or(true)
        };
        evorag_core::LearningSwitches {
            enabled: learning("enabled"),
            recall: learning("recall"),
            variant: learning("variant"),
            dictionary: learning("dictionary"),
            query_words: learning("query_words"),
        }
    }

    /// `learning.require_approval = false` と書いてある (v0.6 は承認制だけで動かし、起動と `doctor` で知らせる、
    /// 07 §4.2・13 §6.1)。
    pub fn approval_ignored(&self) -> bool {
        self.learning
            .as_ref()
            .and_then(|l| l.get("require_approval"))
            .and_then(toml::Value::as_bool)
            == Some(false)
    }

    /// `memory.enabled` (既定は true、07 §4.2)。
    pub fn memory_enabled(&self) -> bool {
        self.memory
            .as_ref()
            .and_then(|m| m.get("enabled"))
            .and_then(toml::Value::as_bool)
            .unwrap_or(true)
    }
}

/// 引数を読む前に、`--help` と誤りの文言に使う UI の言語を決める。設定ファイルを読むだけで (移行しない)、
/// 読めない・知らない値のときは `ja` (誤りは、後の本当の読み込みが行番号つきで知らせる)。
pub fn early_ui_language(path: &Path) -> Language {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| toml::from_str::<toml::Table>(&t).ok())
        .and_then(|t| {
            t.get("ui")?
                .get("language")?
                .as_str()
                .and_then(Language::parse)
        })
        .unwrap_or_default()
}

/// 既定の置き場所 (03 §2.1)。
pub struct Places {
    pub config_file: PathBuf,
    pub data_root: PathBuf,
    /// 状態のフォルダ (下書きと外部のエディタの一時ファイル、03 §2.1)。
    pub state_dir: PathBuf,
}

/// 環境変数の値 (空は無いものとみなす)。
fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub fn default_places() -> Option<Places> {
    let app = "evorag";
    if cfg!(windows) {
        // Roaming (%APPDATA%) は使わない (03 §2.1)。
        let base = env_path("LOCALAPPDATA")?.join(app);
        Some(Places {
            config_file: base.join("config").join("config.toml"),
            data_root: base.join("data"),
            state_dir: base.join("state"),
        })
    } else if cfg!(target_os = "macos") {
        let base = env_path("HOME")?
            .join("Library")
            .join("Application Support")
            .join(app);
        let home = env_path("HOME")?;
        Some(Places {
            config_file: base.join("config").join("config.toml"),
            data_root: base.join("data"),
            state_dir: home.join("Library").join("Caches").join(app),
        })
    } else {
        let home = env_path("HOME");
        let config =
            env_path("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config")))?;
        let data = env_path("XDG_DATA_HOME")
            .or_else(|| home.as_ref().map(|h| h.join(".local").join("share")))?;
        let state = env_path("XDG_STATE_HOME")
            .or_else(|| home.as_ref().map(|h| h.join(".local").join("state")))?;
        Some(Places {
            config_file: config.join(app).join("config.toml"),
            data_root: data.join(app),
            state_dir: state.join(app),
        })
    }
}

/// chat の接続先の既定 (07 §4.2)。
pub const DEFAULT_CHAT_URL: &str = "http://127.0.0.1:8080";

/// embed・rerank・memory の役割の接続先の設定 (07 §4.2)。`url` が無ければ、その役割は無い。
pub struct RoleConfig {
    pub url: String,
    pub api_key: Option<String>,
    /// ルーターモードのときのモデルの名前 (06 §2)。
    pub model: Option<String>,
}

impl Config {
    /// chat の接続先 (書かなければ既定)。
    pub fn chat_url(&self) -> String {
        self.llm
            .chat
            .url
            .clone()
            .unwrap_or_else(|| DEFAULT_CHAT_URL.to_owned())
    }

    /// chat の API キー (`llm.chat.api_key`、無ければ `api_key_env` の環境変数)。
    pub fn chat_api_key(&self) -> Option<String> {
        self.llm.chat.api_key.clone().or_else(|| {
            self.llm
                .chat
                .api_key_env
                .as_ref()
                .and_then(|v| std::env::var(v).ok())
        })
    }

    /// memory の役割の接続先 (06 §2.1、07 §4.2)。`llm.memory.url` が空で `model` だけを書いたときは、chat の
    /// 接続先のルーターの別のモデルとして使い、API キーも chat のものを使う。どちらも空なら `None` (chat の
    /// サーバとモデルで区切りの呼び出しを行う、既定)。
    pub fn memory_role(&self) -> Option<RoleConfig> {
        let t = self.llm.memory.as_ref()?;
        let s = |k: &str| {
            t.get(k)
                .and_then(|v| v.as_str())
                .map(str::to_owned)
                .filter(|v| !v.trim().is_empty())
        };
        let own_key = s("api_key").or_else(|| s("api_key_env").and_then(|v| std::env::var(v).ok()));
        match (s("url"), s("model")) {
            (Some(url), model) => Some(RoleConfig {
                url,
                api_key: own_key,
                model,
            }),
            (None, Some(model)) => Some(RoleConfig {
                url: self.chat_url(),
                api_key: own_key.or_else(|| self.chat_api_key()),
                model: Some(model),
            }),
            (None, None) => None,
        }
    }

    /// `llm.chat.aux_request_extra` (補助の呼び出しに足す JSON、06 §6)。
    pub fn chat_aux_request_extra(&self) -> serde_json::Map<String, serde_json::Value> {
        self.llm
            .chat
            .aux_request_extra
            .as_ref()
            .and_then(|t| serde_json::to_value(t).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    }

    /// `llm.memory.request_extra` (memory の呼び出しに足す JSON、06 §6)。値は読むときに確かめた。
    pub fn memory_request_extra(&self) -> serde_json::Map<String, serde_json::Value> {
        self.llm
            .memory
            .as_ref()
            .and_then(|t| t.get(REQUEST_EXTRA))
            .and_then(|v| serde_json::to_value(v).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    }

    pub fn role(&self, role: &str) -> Option<RoleConfig> {
        let t = match role {
            "embed" => self.llm.embed.as_ref()?,
            "rerank" => self.llm.rerank.as_ref()?,
            _ => return None,
        };
        let s = |k: &str| t.get(k).and_then(|v| v.as_str()).map(str::to_owned);
        let url = s("url").filter(|u| !u.trim().is_empty())?;
        let api_key = s("api_key").or_else(|| s("api_key_env").and_then(|v| std::env::var(v).ok()));
        Some(RoleConfig {
            url,
            api_key,
            model: s("model"),
        })
    }
}

/// v0.2 で使わなくなったキーと、その内容のハッシュ (07 §4.2・§4.1)。読んで無視し、内容が変わった
/// ときだけ知らせる (知らせたかはデータ根に記録する)。
pub fn obsolete(config: &Config) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(models) = &config.llm.chat.models {
        let text = models
            .iter()
            .map(|t| t.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        out.push(("llm.chat.models".to_owned(), fnv(&text)));
    }
    if let Some(t) = config.retrieval.as_ref().and_then(|r| r.get("thresholds")) {
        out.push(("retrieval.thresholds".to_owned(), fnv(&t.to_string())));
    }
    out
}

/// 版をまたいで変わらないハッシュ (FNV-1a、64 ビット)。
fn fnv(text: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `learning.enabled = false` は `learning.pair_priority`・`learning.alias_keys` も切り、`memory.priority` は
    /// 残す (07 §4.2、13 §9。縦断の台の学習を切った構成も同じ規則を使う、09 §5.4)。
    #[test]
    fn learning_off_also_turns_off_the_pair_priority_and_the_alias_keys() {
        let l = parse(
            r#"
version = 2
[learning]
enabled = false
pair_priority = true
alias_keys = true
"#,
        )
        .unwrap();
        let p = l.config.priority_switches();
        assert!(p.priority);
        assert!(!p.pair_priority);
        assert!(!p.alias_keys);
        assert!(!l.config.learning_switches().enabled);
        let on = parse("version = 2").unwrap().config.priority_switches();
        assert_eq!(on, evorag_core::PrioritySwitches::default());
    }

    #[test]
    fn an_empty_file_gives_the_defaults() {
        let l = parse("").unwrap();
        assert!(l.config.llm.chat.url.is_none());
        assert!(l.ignored.is_empty());
    }

    #[test]
    fn reads_the_v0_1_keys() {
        let l = parse(
            r#"
version = 1
[prompt]
language = "en"
[llm]
allow_remote = false
[llm.chat]
url = "http://127.0.0.1:9000"
api_key_env = "KEY"
[llm.chat.generation]
temperature = 0.2
max_tokens = 256
[llm.chat.request_extra]
chat_template_kwargs = { enable_thinking = false }
[memory]
enabled = true
"#,
        )
        .unwrap();
        assert_eq!(
            l.config.llm.chat.url.as_deref(),
            Some("http://127.0.0.1:9000")
        );
        assert_eq!(l.config.llm.chat.generation.max_tokens, Some(256));
        assert_eq!(l.config.prompt.language.as_deref(), Some("en"));
        assert!(l.config.llm.chat.request_extra.is_some());
        assert!(l.ignored.is_empty());
    }

    /// verifies: AC-FR-301-2 (設定の層: memory.sleep_time・idle_seconds・on_battery)
    #[test]
    fn sleep_settings_are_read_and_checked() {
        let d = parse("").unwrap().config.sleep();
        assert_eq!(d, evorag_core::SleepConfig::default());
        let s = parse("[memory]\nsleep_time = false\nidle_seconds = 120\non_battery = \"stop\"\n")
            .unwrap()
            .config
            .sleep();
        assert!(!s.enabled);
        assert_eq!(s.idle, std::time::Duration::from_secs(120));
        assert_eq!(s.on_battery, evorag_core::OnBattery::Stop);
        for bad in [
            "[memory]\non_battery = \"sometimes\"\n",
            "[memory]\nidle_seconds = 0\n",
            "[memory]\nsleep_time = \"yes\"\n",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    /// `memory.reasoning_budget` (v0.6、07 §4.2): 書かなければ 2,048。0〜16,384 の整数で、範囲外と整数でない値は
    /// 設定の誤り。知らないキーとして警告しない。
    ///
    /// verifies: 07 §4.2 (`memory.organize`・`memory.topic_titles`・`memory.long_idle_seconds` の既定と型)
    #[test]
    fn the_organize_switches_are_read_and_checked() {
        let d = parse("").unwrap().config.sleep();
        assert!(d.organize && d.topic_titles);
        assert_eq!(d.long_idle, std::time::Duration::from_secs(600));
        let c = parse(
            "[memory]
organize = false
topic_titles = false
long_idle_seconds = 900
",
        )
        .unwrap();
        let s = c.config.sleep();
        assert!(!s.organize && !s.topic_titles);
        assert_eq!(s.long_idle, std::time::Duration::from_secs(900));
        assert!(c.ignored.is_empty(), "{:?}", c.ignored);
        assert!(
            parse(
                "[memory]
organize = 1
"
            )
            .is_err()
        );
        assert!(
            parse(
                "[memory]
long_idle_seconds = 0
"
            )
            .is_err()
        );
    }

    /// verifies: 07 §4.2 (`memory.reasoning_budget` の既定と範囲)
    #[test]
    fn the_reasoning_budget_is_read_and_checked() {
        assert_eq!(parse("").unwrap().config.reasoning_budget(), 2_048);
        for (text, want) in [
            ("[memory]\nreasoning_budget = 0\n", 0),
            ("[memory]\nreasoning_budget = 4096\n", 4_096),
            ("[memory]\nreasoning_budget = 16384\n", 16_384),
        ] {
            let l = parse(text).unwrap();
            assert_eq!(l.config.reasoning_budget(), want, "{text}");
            assert!(l.ignored.is_empty(), "{text}");
        }
        for bad in [
            "[memory]\nreasoning_budget = -1\n",
            "[memory]\nreasoning_budget = 16385\n",
            "[memory]\nreasoning_budget = \"big\"\n",
        ] {
            let e = parse(bad).unwrap_err();
            assert!(e.contains("memory.reasoning_budget"), "{e}");
        }
    }

    #[test]
    fn keys_of_later_versions_are_ignored_with_a_warning() {
        // v0.2 から llm.embed の url は使う。知らないキーだけを警告して無視する。
        let l = parse(
            "[llm.embed]\nurl = \"http://127.0.0.1:8081\"\nfuture = 1\n[memory]\nsleep_time = true\nfuture = 2\n",
        )
        .unwrap();
        assert_eq!(l.ignored, ["llm.embed.future", "memory.future"]);
        let r = l.config.role("embed").unwrap();
        assert_eq!(r.url, "http://127.0.0.1:8081");
        assert!(l.config.role("rerank").is_none());
    }

    /// `update.trusted_keys` は読むときに確かめ、鍵として読めない値は行番号つきの誤りにする (07 §4.2)。
    #[test]
    fn trusted_keys_are_checked_when_the_config_is_read() {
        let line = include_str!("../../../minisign.pub")
            .lines()
            .nth(1)
            .expect("the second line of minisign.pub");
        let l = parse(&format!(
            "version = 1
[update]
trusted_keys = [\"{line}\"]
future = 1
"
        ))
        .unwrap();
        assert_eq!(l.config.trusted_keys().len(), 1);
        assert_eq!(l.ignored, ["update.future"]);
        assert!(
            parse(
                "[update]
"
            )
            .unwrap()
            .config
            .trusted_keys()
            .is_empty()
        );
        for bad in [
            "[update]
trusted_keys = \"RWQ\"
",
            "[update]
trusted_keys = [1]
",
            "[update]
trusted_keys = [\"not base64!\"]
",
            "[update]
trusted_keys = [\"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\"]
",
        ] {
            let e = parse(bad).expect_err(bad);
            assert!(e.starts_with("line 2: update.trusted_keys"), "{e}");
        }
    }

    /// verifies: AC-FR-415-2 (ループバック以外を許した設定では、書かなければ入力が止まったときの処理を切る)
    #[test]
    fn precompute_defaults_to_off_only_when_remote_servers_are_allowed() {
        assert!(parse("").unwrap().config.precompute());
        assert!(
            !parse("[llm]\nallow_remote = true\n")
                .unwrap()
                .config
                .precompute()
        );
        assert!(
            parse("[llm]\nallow_remote = true\n[retrieval]\nprecompute = true\n")
                .unwrap()
                .config
                .precompute()
        );
        assert!(
            !parse("[retrieval]\nprecompute = false\n")
                .unwrap()
                .config
                .precompute()
        );
        let e = parse("[retrieval]\nprecompute = \"yes\"\n").unwrap_err();
        assert!(
            e.contains("line 2") && e.contains("retrieval.precompute"),
            "{e}"
        );
    }

    /// verifies: AC-FR-108-2 (使わなくなったキーを見つける)
    #[test]
    fn obsolete_keys_are_found_with_a_stable_hash() {
        let l =
            parse("[[llm.chat.models]]\nname = \"a\"\nurl = \"http://127.0.0.1:8081\"\n").unwrap();
        let o = obsolete(&l.config);
        assert_eq!(o.len(), 1);
        assert_eq!(o[0].0, "llm.chat.models");
        assert_eq!(o, obsolete(&l.config));
        assert!(obsolete(&parse("").unwrap().config).is_empty());
    }

    /// FR-904: 読めないキー・型の誤り・範囲外の値は、行番号つきのエラー。
    /// verifies: AC-FR-904-1
    #[test]
    fn unknown_keys_bad_types_and_ranges_are_errors_with_a_line() {
        let e = parse("[llm.chat]\nurll = \"x\"\n").unwrap_err();
        assert!(e.contains("line 2"), "{e}");
        let e = parse("[llm]\nallow_remote = \"yes\"\n").unwrap_err();
        assert!(e.contains("line 2"), "{e}");
        let e = parse("[llm.chat.generation]\n\ntemperature = 9\n").unwrap_err();
        assert!(e.contains("line 3"), "{e}");
        let e = parse("version = 3\n").unwrap_err();
        assert!(e.contains("line 1"), "{e}");
        let e = parse("version = 0\n").unwrap_err();
        assert!(e.contains("line 1"), "{e}");
    }

    /// UI の言語は ja と en (v0.3)。知らない値は、その行の番号つきの誤り。prompt.language の行と取り違えない。
    #[test]
    fn ui_language_takes_ja_and_en_and_reports_the_line_of_other_values() {
        assert_eq!(parse("").unwrap().config.ui_language(), Language::Ja);
        let en = parse("[ui]\nlanguage = \"en\"\n").unwrap().config;
        assert_eq!(en.ui_language(), Language::En);
        assert_eq!(
            parse("ui.language = \"ja\"\n")
                .unwrap()
                .config
                .ui_language(),
            Language::Ja
        );
        let e = parse("[prompt]\nlanguage = \"ja\"\n\n[ui]\nlanguage = \"fr\"\n").unwrap_err();
        assert!(e.contains("line 5") && e.contains("ui.language"), "{e}");
        let e = parse("[ui]\nlanguage = \"en\"\n[prompt]\nlanguage = \"de\"\n").unwrap_err();
        assert!(e.contains("line 4") && e.contains("prompt.language"), "{e}");
        let e = parse("[ui]\nlanguage = 1\n").unwrap_err();
        assert!(e.contains("line 2"), "{e}");
        // 見出しの後ろのコメント・インラインの表・点でつないだキー。
        let e = parse("[prompt]\nlanguage = \"ja\"\n[ui] # 画面\nlanguage = \"fr\"\n").unwrap_err();
        assert!(e.contains("line 4"), "{e}");
        let e = parse("prompt = { language = \"ja\" }\nui = { language = \"fr\" }\n").unwrap_err();
        assert!(e.contains("line 2") && e.contains("ui.language"), "{e}");
        let e = parse("prompt.language = \"ja\"\nui.language = \"fr\"\n").unwrap_err();
        assert!(e.contains("line 2"), "{e}");
    }

    /// 引数を読む前の言語: 読めない・無い・知らない値は ja。
    #[test]
    fn the_early_ui_language_falls_back_to_ja() {
        let dir = std::env::temp_dir().join(format!("evorag-early-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        assert_eq!(early_ui_language(&path), Language::Ja, "missing file");
        for (text, want) in [
            ("[ui]\nlanguage = \"en\"\n", Language::En),
            ("[ui]\nlanguage = \"en\"\nunknown_key = 1\n", Language::En),
            ("[ui]\nlanguage = \"fr\"\n", Language::Ja),
            ("[ui\nlanguage = \"en\"\n", Language::Ja),
        ] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(early_ui_language(&path), want, "{text}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// verifies: AC-FR-807-1
    #[test]
    fn an_old_config_is_backed_up_and_rewritten() {
        let dir = std::env::temp_dir().join(format!("evorag-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let old = "# 自分のメモ
[llm.chat]
url = \"http://127.0.0.1:8081\"
";
        std::fs::write(&path, old).unwrap();

        // 読むだけ (doctor) のときは書き換えない。
        let l = load(&path, false).unwrap();
        assert_eq!((l.config.version, l.migrated), (None, None));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), old);

        let l = load(&path, true).unwrap();
        let backup = dir.join("config.toml.bak-v0");
        assert_eq!(l.migrated.as_deref(), Some(backup.as_path()));
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), old);
        let new = std::fs::read_to_string(&path).unwrap();
        assert!(
            new.starts_with(
                "version = 2
"
            ),
            "{new}"
        );
        assert!(new.contains("# 自分のメモ"), "comments are kept");
        assert_eq!(
            l.config.llm.chat.url.as_deref(),
            Some("http://127.0.0.1:8081")
        );
        // 2 回目は何もしない。
        assert_eq!(load(&path, true).unwrap().migrated, None);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `evorag update` は、この版の読めない新しい形式の設定でも、データ根・退避先・足した鍵だけを読んで
    /// 動く。鍵の誤りと、ほかの設定の誤りは誤りのまま (終了コード 4)。設定は書き換えない。
    #[test]
    fn update_reads_only_its_keys_from_a_newer_config() {
        let dir = evorag_store::testutil::TempDir::new("config-update-newer");
        let path = dir.path().join("config.toml");
        let line = include_str!("../../../minisign.pub")
            .lines()
            .nth(1)
            .expect("the second line of minisign.pub");
        let keys = format!(
            "trusted_keys = [\"{line}\"]
"
        );
        let text = format!(
            "version = 9
future = true
[storage]
data_root = \"d\"
backup_dir = \"b\"
new_key = 1
[update]
{keys}channel = \"x\"
"
        );
        std::fs::write(&path, &text).unwrap();
        assert!(load(&path, false).is_err(), "the normal reader refuses it");
        let u = load_for_update(&path).expect("update can read it");
        assert_eq!(u.data_root.as_deref(), Some(Path::new("d")));
        assert_eq!(u.backup_dir.as_deref(), Some(Path::new("b")));
        assert_eq!(u.version, Some(9));
        assert_eq!(u.trusted_keys.len(), 1);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            text,
            "not rewritten"
        );

        for bad in [
            "version = 9
[update]
trusted_keys = [\"not-a-key\"]
",
            "version = 9
[storage]
data_root = 1
",
            "version = 9
[storage
",
            // 今の版の設定の誤りは、これまでどおり誤り。
            "version = 1
unknown = 1
",
            "version = 1
[update]
trusted_keys = [1]
",
        ] {
            std::fs::write(&path, bad).unwrap();
            assert!(load_for_update(&path).is_err(), "{bad}");
        }
        // 古い版 (version の無いもの) は読めて、書き換えない。
        std::fs::write(
            &path,
            "[storage]
data_root = \"d\"
",
        )
        .unwrap();
        let u = load_for_update(&path).expect("v0");
        assert_eq!(u.version, Some(0));
        assert!(!dir.path().join("config.toml.bak-v0").exists());
        // ファイルが無ければ、版も無い。
        let u = load_for_update(&dir.path().join("none.toml")).expect("missing");
        assert_eq!(u.version, None);
    }

    /// `evorag update` の読み方でも、表でない `storage`・`update` と、範囲外の `version` は、既定の値を
    /// 使わずに行番号つきの誤りにする (終了コード 4)。
    #[test]
    fn update_refuses_malformed_sections_of_a_newer_config() {
        let dir = evorag_store::testutil::TempDir::new("config-update-malformed");
        let path = dir.path().join("config.toml");
        for (bad, line, what) in [
            ("version = 9\nstorage = 1\n", 2, "storage must be a table"),
            (
                "version = 9\n\nupdate = \"x\"\n",
                3,
                "update must be a table",
            ),
            ("version = 9\nupdate = [1]\n", 2, "update must be a table"),
            ("version = 99999999999\n", 1, "out of range"),
        ] {
            std::fs::write(&path, bad).unwrap();
            let e = load_for_update(&path).expect_err(bad);
            assert!(e.contains(&format!("line {line}: ")), "{bad}: {e}");
            assert!(e.contains(what), "{bad}: {e}");
            assert!(newer_config(&path).is_none(), "{bad}");
        }
    }

    /// TUI が設定の誤りで止まる前に更新の片付けをするのは、設定がこの版の読めない新しい形式の版のとき
    /// だけ。データ根は `evorag update` と同じ読み方で読む。
    #[test]
    fn only_a_newer_config_is_read_for_the_startup_cleanup() {
        let dir = evorag_store::testutil::TempDir::new("config-newer");
        let path = dir.path().join("config.toml");
        let text = "version = 3\nfuture = 1\n[storage]\ndata_root = \"d\"\n";
        std::fs::write(&path, text).unwrap();
        assert!(load(&path, false).is_err());
        let u = newer_config(&path).expect("a newer config");
        assert_eq!(u.data_root.as_deref(), Some(Path::new("d")));
        assert_eq!(u.version, Some(3));
        for other in [
            "version = 1\nunknown = 1\n",
            "unknown = 1\n",
            "version = 1\n",
            "version = 2\n",
            "[storage\n",
        ] {
            std::fs::write(&path, other).unwrap();
            assert!(newer_config(&path).is_none(), "{other}");
        }
        assert!(newer_config(&dir.path().join("none.toml")).is_none());
    }

    /// v0.4 までの設定 (版 1) は、中身を変えずに版だけを 2 に上げ、元のファイルを `config.toml.bak-v1` に写す
    /// (07 §4.1、03 §12.3)。読むだけ (doctor) のときは書き換えない。
    /// verifies: AC-FR-807-1 (版 1 から 2 への移行)
    #[test]
    fn a_version_1_config_is_backed_up_and_raised_to_version_2() {
        let dir = evorag_store::testutil::TempDir::new("config-v1");
        let path = dir.path().join("config.toml");
        let old = "# 自分のメモ\nversion = 1   # 版\n[llm.chat]\nurl = \"http://127.0.0.1:8081\"\n[memory]\nversion = 1\n";
        std::fs::write(&path, old).unwrap();

        let l = load(&path, false).unwrap();
        assert_eq!((l.config.version, l.migrated), (Some(1), None));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), old);

        let l = load(&path, true).unwrap();
        let backup = dir.path().join("config.toml.bak-v1");
        assert_eq!(l.migrated.as_deref(), Some(backup.as_path()));
        assert_eq!(l.config.version, Some(CONFIG_VERSION));
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), old);
        let new = std::fs::read_to_string(&path).unwrap();
        // 版の行だけが変わる (コメントと、表の中の同じ名前のキーは残る)。
        assert_eq!(
            new,
            old.replacen("version = 1   # 版", "version = 2   # 版", 1),
            "{new}"
        );
        assert_eq!(
            parse(&new).unwrap().config.llm.chat.url.as_deref(),
            Some("http://127.0.0.1:8081")
        );
        // 2 回目は何もしない。
        assert_eq!(load(&path, true).unwrap().migrated, None);
        assert!(!dir.path().join("config.toml.bak-v2").exists());
    }

    /// 移行の書き方 (07 §4.1): 写しと書き換えた設定は所有者だけの権限。前の移行の一時のファイルは消す。写しの名前が
    /// 既にあれば上書きせずに別の名前にする (読み取り専用の写しで失敗し続けない)。先頭の BOM は許して残す。
    #[test]
    fn the_migration_keeps_the_file_private_and_never_overwrites_a_backup() {
        use evorag_store::fsutil;
        let dir = evorag_store::testutil::TempDir::new("config-migrate-write");
        let path = dir.path().join("config.toml");
        let backup = dir.path().join("config.toml.bak-v1");
        let tmp = dir.path().join("config.toml.tmp");
        let old = "\u{feff}version = 1\n[llm.chat]\napi_key = \"secret\"\n";
        std::fs::write(&path, old).unwrap();
        std::fs::write(&backup, "earlier backup").unwrap();
        let writable = std::fs::metadata(&backup).unwrap().permissions();
        let mut ro = writable.clone();
        ro.set_readonly(true);
        std::fs::set_permissions(&backup, ro).unwrap();
        std::fs::write(&tmp, "left by an earlier migration").unwrap();

        let l = load(&path, true).unwrap();
        assert_eq!(l.migrate_failed, None);
        let second = dir.path().join("config.toml.bak-v1.1");
        assert_eq!(l.migrated.as_deref(), Some(second.as_path()));
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "earlier backup");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), old);
        let new = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            new,
            "\u{feff}version = 2\n[llm.chat]\napi_key = \"secret\"\n"
        );
        assert!(!tmp.exists(), "the leftover temporary file is removed");
        if fsutil::acl_applicable(dir.path()).unwrap() {
            assert!(
                fsutil::is_private(&path).unwrap(),
                "the config stays private"
            );
            assert!(
                fsutil::is_private(&second).unwrap(),
                "the backup is private"
            );
        }
        std::fs::set_permissions(&backup, writable).unwrap();

        // 版 0 の BOM の後ろに版を足す (BOM を途中に入れない)。
        std::fs::write(&path, "\u{feff}[storage]\n").unwrap();
        let l = load(&path, true).unwrap();
        assert!(l.migrated.is_some(), "{:?}", l.migrate_failed);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "\u{feff}version = 2\n[storage]\n"
        );
    }

    /// 移行に失敗・見送ったら、ファイルの名前と理由を返して古い版のまま読む (起動を止めない、07 §4.1)。この回の
    /// 写しと一時のファイルは残さない。
    #[test]
    fn a_failed_migration_keeps_the_old_version_and_names_the_file() {
        let dir = evorag_store::testutil::TempDir::new("config-migrate-fail");
        let path = dir.path().join("config.toml");
        let old = "version = 1\n[llm.chat]\nurl = \"http://127.0.0.1:8081\"\n";
        std::fs::write(&path, old).unwrap();
        // 一時のファイルの名前にフォルダがあって、書けない。
        let tmp = dir.path().join("config.toml.tmp");
        std::fs::create_dir_all(tmp.join("x")).unwrap();
        let l = load(&path, true).unwrap();
        let e = l.migrate_failed.expect("the migration fails");
        assert!(e.contains("config.toml"), "{e}");
        assert_eq!(l.config.version, Some(1));
        assert_eq!(l.migrated, None);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), old);
        assert!(!dir.path().join("config.toml.bak-v1").exists());
        assert!(migrate(&path).is_err());
        std::fs::remove_dir_all(&tmp).unwrap();

        // 読み取り専用の設定: どの OS でも書き換えずに見送り、古い版のまま続ける (Unix ではフォルダが書ければ入れ替え
        // に成功してしまうので、OS に頼らずに見送る)。
        let writable = std::fs::metadata(&path).unwrap().permissions();
        let mut ro = writable.clone();
        ro.set_readonly(true);
        std::fs::set_permissions(&path, ro).unwrap();
        let l = load(&path, true).unwrap();
        assert!(l.migrate_failed.is_some());
        assert_eq!(l.config.version, Some(1));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), old);
        assert!(!dir.path().join("config.toml.bak-v1").exists());
        assert!(!dir.path().join("config.toml.tmp").exists());
        std::fs::set_permissions(&path, writable).unwrap();
    }

    /// 設定のファイルがシンボリックリンクなら移行を見送る (リンクそのものを普通のファイルに替えないため)。リンクを
    /// 作れない環境 (Windows の権限) では試さない。
    #[test]
    fn a_symlinked_config_is_not_migrated() {
        let dir = evorag_store::testutil::TempDir::new("config-migrate-link");
        let real = dir.path().join("real.toml");
        let link = dir.path().join("config.toml");
        std::fs::write(&real, "version = 1\n").unwrap();
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&real, &link).is_ok();
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&real, &link).is_ok();
        if !made {
            return;
        }
        let l = load(&link, true).unwrap();
        let e = l.migrate_failed.expect("skipped");
        assert!(
            e.contains("config.toml") && e.contains("symbolic link"),
            "{e}"
        );
        assert_eq!(l.config.version, Some(1));
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "version = 1\n");
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(!dir.path().join("config.toml.bak-v1").exists());
    }

    /// `[llm.memory]` (v0.5、07 §4.2): 書かなければ chat と同じサーバとモデル。`url` か、chat のルーターの
    /// `model` を書くと memory の役割になる。型の誤りは行番号つきの誤り、知らないキーは警告して無視する。
    #[test]
    fn the_memory_role_is_read_from_llm_memory() {
        let l = parse("version = 2\n").unwrap();
        assert!(l.config.memory_role().is_none());
        assert!(l.config.memory_request_extra().is_empty());
        // 空の url も設定なし。
        assert!(
            parse("[llm.memory]\nurl = \"\"\n")
                .unwrap()
                .config
                .memory_role()
                .is_none()
        );

        let l = parse(
            "version = 2\n[llm.memory]\nurl = \"http://127.0.0.1:8083\"\napi_key = \"k\"\nfuture = 1\n[llm.memory.request_extra]\nchat_template_kwargs = { enable_thinking = false }\n",
        )
        .unwrap();
        assert_eq!(l.ignored, ["llm.memory.future"]);
        let r = l.config.memory_role().unwrap();
        assert_eq!(
            (r.url.as_str(), r.api_key.as_deref(), r.model),
            ("http://127.0.0.1:8083", Some("k"), None)
        );
        assert!(
            l.config
                .memory_request_extra()
                .contains_key("chat_template_kwargs")
        );

        // url が空で model だけ: chat の接続先のルーターの別のモデル。API キーも chat のもの。
        let l = parse(
            "[llm.chat]\nurl = \"http://127.0.0.1:9000\"\napi_key = \"c\"\n[llm.memory]\nmodel = \"qwen3-4b\"\n",
        )
        .unwrap();
        let r = l.config.memory_role().unwrap();
        assert_eq!(
            (r.url.as_str(), r.api_key.as_deref(), r.model.as_deref()),
            ("http://127.0.0.1:9000", Some("c"), Some("qwen3-4b"))
        );
        let r = parse("[llm.memory]\nmodel = \"m\"\n")
            .unwrap()
            .config
            .memory_role()
            .unwrap();
        assert_eq!(r.url, DEFAULT_CHAT_URL);

        for (bad, line) in [
            ("[llm.memory]\nurl = 1\n", 2),
            ("version = 2\n[llm.memory]\n\nmodel = true\n", 4),
            ("[llm.memory]\nrequest_extra = 1\n", 2),
            ("llm.memory.api_key_env = 3\n", 1),
        ] {
            let e = parse(bad).expect_err(bad);
            assert!(
                e.contains(&format!("line {line}: llm.memory.")),
                "{bad}: {e}"
            );
        }
    }

    /// 配布物に同梱する設定の例 (日本語と英語) が、そのまま読める (12 §5.1)。英語の例の説明に日本語は無い。
    #[test]
    fn the_shipped_examples_are_valid() {
        let ja = include_str!("../../../dist/config.example.toml");
        let en = include_str!("../../../dist/config.example.en.toml");
        for text in [ja, en] {
            let l = parse(text).unwrap();
            assert!(l.ignored.is_empty(), "{:?}", l.ignored);
            assert_eq!(l.config.version, Some(CONFIG_VERSION));
        }
        assert!(!evorag_types::has_cjk(en), "{en}");
        assert_eq!(parse(en).unwrap().config.ui_language(), Language::En);
        // 同じキーを、同じ順に書く (説明の言語だけが違う)。
        let keys = |text: &str| -> Vec<String> {
            let name = |s: &str| {
                !s.is_empty()
                    && s.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.[]".contains(&b)
                    })
            };
            text.lines()
                .map(|l| l.trim().trim_start_matches("# "))
                .filter_map(|l| {
                    let k = l.split(" = ").next().unwrap_or(l);
                    (name(k) && (l.starts_with('[') || l.contains(" = "))).then(|| k.to_owned())
                })
                .collect()
        };
        assert_eq!(keys(en), keys(ja));
    }
}
