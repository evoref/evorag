//! 旧エンジンとの比較の台 (09 §3.5.1、08 §2.6 の「ステップの分け方」。開発中だけで、判定には使わない)。
//! `cargo xtask memory-compare` が流す (この試験は `#[ignore]`。xtask が環境変数を置いて呼ぶ)。
//!
//! 同じ事例 (`tests/memory-cases/*.toml` と事実の想起の事例 `tests/facts/*.toml`) の会話を、
//!
//! - **旧エンジン**: v0.4 の形式の根 ([`RootFormat::V04Bench`]) に書き、コアの裏の処理 (点検・ノート・事実の抽出と
//!   統合・訂正の検証・事実の表) が済むまで待って、事実の一覧 (`/memory`) を読む。
//! - **新しい導出**: v0.5 の根 ([`RootFormat::V05`]) に書き、コアの裏の処理 (区切り・B2) が済むまで待って台帳を読み、
//!   区切りごとに使う台帳を選んで ([`evorag_memory::select_ledger`]) 全件の導出 ([`evorag_memory::derive::derive`])
//!   に通す。
//!
//! に通し、辞書の属性の `world` の単位・事実の組 (`<主語>/<属性>=<値>`) と状態を事例ごとに JSON に書く。差の一覧と
//! 報告 (Markdown) は xtask が作る (`xtask/src/memory_compare.rs`)。
//!
//! LLM の呼び出しは、要求の中身のハッシュを鍵にして記録し (`EVORAG_COMPARE_RECORD`)、後で再生できる
//! (`EVORAG_COMPARE_REPLAY`、09 §3.3)。再生は llama-server に繋がない。鍵で引くので、裏の処理の順が変わっても
//! 同じ要求には同じ答えを返す。時計 (`ManualClock`) と ID の生成器 (種を固定) も固定するので、記録が同じなら
//! 結果は同じ。
//!
//! 環境変数 (xtask が置く):
//!
//! | 変数 | 意味 |
//! |---|---|
//! | `EVORAG_COMPARE_URL` | llama-server (記録と、記録しない実行で使う) |
//! | `EVORAG_COMPARE_MODEL` | ルーターモードのモデルの名前 (任意) |
//! | `EVORAG_COMPARE_CASES` | 事例のファイルかフォルダ (`;` で区切る)。無ければ既定の事例 |
//! | `EVORAG_COMPARE_RECORD` / `EVORAG_COMPARE_REPLAY` | 記録のフォルダ (`llm.json` を置く) |
//! | `EVORAG_COMPARE_ONLY` | 流す事例の ID (`,` で区切る。`<ファイル名>:<ID>` か `<ID>`) |
//! | `EVORAG_COMPARE_OUT` | 結果の JSON のパス (必須) |
//! | `EVORAG_COMPARE_SETTLE` | 裏の処理を待つ上限 (秒、1 件・1 エンジンあたり。既定 600) |

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use evorag_core::rebind::DataRootModels;
use evorag_core::{Core, CoreConfig, MemoryConfig, PromptLanguage, RootFormat};
use evorag_llm::{
    BoxFuture, ChatEvent, ChatRequest, ChatStream, Endpoint, Generation, HttpClient, LlmClient,
    LlmError, ModelMeta, RequestExtra, RetryPolicy, ServerInfo, SlotState, Usage,
};
use evorag_memory::b3::{Dictionary, Env, Rules};
use evorag_memory::corrections::CORRECTION_V1;
use evorag_memory::derive::{self, GateCache, Inputs, Speaker, TurnInput};
use evorag_memory::{
    AssistantTurn, Current, DirectiveSet, ForgetKey, KIND_TURN, LedgerBody, ModelProbeBody,
    RuleVersions, SelectEnv, Selection, StoredLedger, TurnBody, TurnRole, TurnState, UnitLayer,
    UnitState, Writes,
};
use evorag_store::migrate::FormatPlan;
use evorag_store::testutil::TempDir;
use evorag_store::{Envelope, KindSpec, OpenOptions, Read, Store, WriteRequest, Writer};
use evorag_types::api::{Command, Event, FactRow, FactSubject};
use evorag_types::{Clock, Id, ManualClock, Timestamp, UuidV7Gen};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::UnboundedReceiver;

/// 既定の事例 (ワークスペースの根からの相対。フォルダは直下の `*.toml`)。
const DEFAULT_CASES: [&str; 2] = ["tests/memory-cases", "tests/facts"];
/// 会話の始まり (2026-01-05T09:00:00Z)。`at` の無い事例のセッションは、ここから 1 日ずつずらす。
const BASE: i64 = 1_767_603_600_000;
const DAY: i64 = 24 * 60 * 60 * 1000;
/// `at` の無いターンの間隔 (ミリ秒)。
const TURN_GAP: i64 = 30_000;
/// 発話が続いたとき・最後の発話の後に挟む応答 (内容を持たない相槌。応答の無い発話は往復にならないため)。
const ACK_JA: &str = "なるほど。";
const ACK_EN: &str = "I see.";
/// 応答の前に発話の無い事例 (訂正の事例の `previous` だけ) で、先に置く発話 (挨拶なので前のふるいで落ちる)。
const OPEN_JA: &str = "こんにちは。";
const OPEN_EN: &str = "Hello.";
/// 新しい導出の関門の鍵 (値の鍵は比べないので、固定の鍵でよい)。
const DERIVE_KEY: [u8; 32] = [7; 32];

// ---------------------------------------------------------------------------------------------------------------
// 事例
// ---------------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lang {
    Ja,
    En,
}

impl Lang {
    fn parse(v: Option<&str>) -> Result<Self, String> {
        match v {
            None | Some("ja") => Ok(Self::Ja),
            Some("en") => Ok(Self::En),
            Some(other) => Err(format!("unknown lang `{other}`")),
        }
    }

    fn prompt(self) -> PromptLanguage {
        match self {
            Self::Ja => PromptLanguage::Ja,
            Self::En => PromptLanguage::En,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Ja => "ja",
            Self::En => "en",
        }
    }

    fn ack(self) -> &'static str {
        match self {
            Self::Ja => ACK_JA,
            Self::En => ACK_EN,
        }
    }

    fn opener(self) -> &'static str {
        match self {
            Self::Ja => OPEN_JA,
            Self::En => OPEN_EN,
        }
    }
}

/// 事例の 1 つのターン。
#[derive(Debug, Clone, PartialEq, Eq)]
struct CaseTurn {
    session: String,
    user: bool,
    text: String,
    /// 時刻 (ミリ秒)。無ければ並びから決める。
    at: Option<i64>,
}

/// 比べる会話 1 つ。
#[derive(Debug, Clone)]
struct Conversation {
    /// 事例のファイル (ワークスペースの根からの相対、`/` で区切る)。
    file: String,
    id: String,
    title: String,
    lang: Lang,
    turns: Vec<CaseTurn>,
    /// 会話にしなかった事例の部分 (操作・前もって置く値など)。
    ignored: Vec<String>,
}

/// 流さない事例と理由。
#[derive(Debug, Clone)]
struct Skipped {
    file: String,
    id: String,
    reason: String,
}

fn workspace_root() -> PathBuf {
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR")
        .map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")), PathBuf::from);
    manifest
        .parent()
        .and_then(Path::parent)
        .expect("crates/evorag-core lives two levels below the workspace root")
        .to_path_buf()
}

/// 事例のファイルの一覧 (フォルダは直下の `*.toml` を名前の順に)。
fn case_files(root: &Path, specs: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    for s in specs {
        let p = if s.is_absolute() {
            s.clone()
        } else {
            root.join(s)
        };
        if p.is_dir() {
            let mut files: Vec<PathBuf> = std::fs::read_dir(&p)
                .map_err(|e| format!("{}: {e}", p.display()))?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|f| f.extension().is_some_and(|x| x == "toml"))
                .collect();
            files.sort();
            out.extend(files);
        } else if p.is_file() {
            out.push(p);
        } else {
            return Err(format!("no such case file or folder: {}", p.display()));
        }
    }
    Ok(out)
}

/// 表示の名前 (ワークスペースの根の中なら相対、`/` で区切る)。
fn display_name(root: &Path, file: &Path) -> String {
    file.strip_prefix(root)
        .unwrap_or(file)
        .to_string_lossy()
        .replace('\\', "/")
}

/// `YYYY-MM-DDTHH:MM:SSZ` を UTC のミリ秒に。
fn parse_at(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[19] != b'Z' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hh, mm, ss) = (num(11..13)?, num(14..16)?, num(17..19)?);
    // 暦の日付から 1970-01-01 からの日数 (proleptic Gregorian、Howard Hinnant の days_from_civil)。
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + hh) * 60 + mm) * 60_000 + ss * 1000)
}

fn str_of<'v>(t: &'v toml::Table, k: &str) -> Option<&'v str> {
    t.get(k).and_then(toml::Value::as_str)
}

/// 事例のファイル 1 つを会話にする。書式は 3 つ:
///
/// - 事実の想起の事例 (`sessions`): セッションの並び (`"U: "`・`"A: "`)。
/// - 段の事例 (`step`、`consolidation.toml`・`forget.toml`): `turn` の段を会話にする。操作 (`op`)・細工 (`tamper`)
///   は当てずに数える (新しい導出の統治は M5.4)。候補・訂正・期待の段は LLM の固定の出力なので使わない。
/// - 1 つの発話の事例 (`text`、`gates.toml`・`prefilter.toml`・`corrections.toml`): `earlier` の発話、`previous`
///   の応答、`text` の発話の順。`live`・`forgotten` (前もって置く値) は置かずに数える。
fn parse_file(root: &Path, path: &Path) -> Result<(Vec<Conversation>, Vec<Skipped>), String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let doc: toml::Table = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let file = display_name(root, path);
    let mut convs = Vec::new();
    let mut skipped = Vec::new();
    let Some(cases) = doc.get("case").and_then(toml::Value::as_array) else {
        return Ok((convs, skipped));
    };
    for c in cases {
        let c = c
            .as_table()
            .ok_or_else(|| format!("{file}: a case is not a table"))?;
        let id = str_of(c, "id")
            .ok_or_else(|| format!("{file}: a case without an id"))?
            .to_owned();
        let lang = Lang::parse(str_of(c, "lang")).map_err(|e| format!("{file} {id}: {e}"))?;
        if let Some(mode) = str_of(c, "mode").filter(|m| *m != "chat") {
            skipped.push(Skipped {
                file: file.clone(),
                id,
                reason: format!("mode `{mode}` (only chat sessions are compared)"),
            });
            continue;
        }
        let mut ignored = Vec::new();
        let mut turns = Vec::new();
        let title;
        if let Some(sessions) = c.get("sessions").and_then(toml::Value::as_array) {
            title = format!(
                "{}: {}",
                str_of(c, "kind").unwrap_or("?"),
                str_of(c, "question").unwrap_or("")
            );
            for (i, s) in sessions.iter().enumerate() {
                for t in s.as_array().into_iter().flatten() {
                    let t = t.as_str().ok_or_else(|| format!("{file} {id}: a turn"))?;
                    let (user, body) = if let Some(rest) = t.strip_prefix("U: ") {
                        (true, rest)
                    } else if let Some(rest) = t.strip_prefix("A: ") {
                        (false, rest)
                    } else {
                        return Err(format!("{file} {id}: a turn without U: or A:"));
                    };
                    turns.push(CaseTurn {
                        session: format!("#{}", i + 1),
                        user,
                        text: body.to_owned(),
                        at: None,
                    });
                }
            }
        } else if let Some(steps) = c.get("step").and_then(toml::Value::as_array) {
            title = str_of(c, "title").unwrap_or("").to_owned();
            for s in steps {
                let Some(s) = s.as_table() else { continue };
                if let Some(t) = s.get("turn").and_then(toml::Value::as_table) {
                    let at = str_of(t, "at").map(|a| {
                        parse_at(a).ok_or_else(|| format!("{file} {id}: a bad time `{a}`"))
                    });
                    turns.push(CaseTurn {
                        session: str_of(t, "session").unwrap_or("A").to_owned(),
                        user: str_of(t, "role").unwrap_or("user") == "user",
                        text: str_of(t, "text").unwrap_or("").to_owned(),
                        at: at.transpose()?,
                    });
                } else if let Some(op) = s.get("op").and_then(toml::Value::as_table) {
                    ignored.push(format!("op {}", str_of(op, "kind").unwrap_or("?")));
                } else if s.contains_key("tamper") {
                    ignored.push("tamper".to_owned());
                }
            }
        } else if let Some(text) = str_of(c, "text") {
            title = str_of(c, "title").unwrap_or("").to_owned();
            let user = |t: &str| CaseTurn {
                session: "A".into(),
                user: true,
                text: t.to_owned(),
                at: None,
            };
            for e in c
                .get("earlier")
                .and_then(toml::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(toml::Value::as_str)
            {
                turns.push(user(e));
            }
            if let Some(prev) = str_of(c, "previous") {
                if turns.is_empty() {
                    turns.push(user(lang.opener()));
                }
                turns.push(CaseTurn {
                    session: "A".into(),
                    user: false,
                    text: prev.to_owned(),
                    at: None,
                });
            }
            turns.push(user(text));
            for k in ["live", "forgotten"] {
                if c.contains_key(k) {
                    ignored.push(format!("{k} not seeded"));
                }
            }
        } else {
            skipped.push(Skipped {
                file: file.clone(),
                id,
                reason: "no conversation".into(),
            });
            continue;
        }
        if !turns.iter().any(|t| t.user) {
            skipped.push(Skipped {
                file: file.clone(),
                id,
                reason: "no utterance".into(),
            });
            continue;
        }
        convs.push(Conversation {
            file: file.clone(),
            id,
            title,
            lang,
            turns,
            ignored,
        });
    }
    Ok((convs, skipped))
}

/// 書き込むターン (時刻を決め、相槌を挟んだもの)。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Planned {
    session: String,
    user: bool,
    text: String,
    at: i64,
}

/// 会話を書く順のターンにする: 時刻は単調に増やし (`at` を優先)、同じセッションの次のターンが応答でない発話
/// (セッションの最後の発話を含む) の直後に相槌の応答を挟む。応答の前に同じセッションの発話が無い応答は捨てる。
fn plan_turns(conv: &Conversation) -> Vec<Planned> {
    /// セッションの番号 (初めて出た順) と、次のターンの時刻を決める。
    struct Times {
        sessions: Vec<String>,
        now: i64,
    }
    impl Times {
        fn next(&mut self, at: Option<i64>, session: &str) -> i64 {
            let idx = match self.sessions.iter().position(|s| s == session) {
                Some(i) => i,
                None => {
                    self.sessions.push(session.to_owned());
                    self.sessions.len() - 1
                }
            };
            let day = i64::try_from(idx).expect("few sessions") * DAY;
            self.now = at.unwrap_or(BASE + day).max(self.now + TURN_GAP);
            self.now
        }
    }
    let mut times = Times {
        sessions: Vec::new(),
        now: BASE - TURN_GAP,
    };
    let mut out: Vec<Planned> = Vec::new();
    let mut last_role: BTreeMap<String, bool> = BTreeMap::new();
    let ack = |session: &str, at: i64| Planned {
        session: session.to_owned(),
        user: false,
        text: conv.lang.ack().into(),
        at,
    };
    for (i, t) in conv.turns.iter().enumerate() {
        if !t.user && last_role.get(&t.session) != Some(&true) {
            continue;
        }
        let at = times.next(t.at, &t.session);
        out.push(Planned {
            session: t.session.clone(),
            user: t.user,
            text: t.text.clone(),
            at,
        });
        last_role.insert(t.session.clone(), t.user);
        // 同じセッションの次のターンが応答でなければ (無いときも)、すぐに相槌を挟む。
        let replied = conv.turns[i + 1..]
            .iter()
            .find(|n| n.session == t.session)
            .is_some_and(|n| !n.user);
        if t.user && !replied {
            let at = times.next(None, &t.session);
            out.push(ack(&t.session, at));
            last_role.insert(t.session.clone(), false);
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------------------------
// LLM の記録と再生 (09 §3.3)
// ---------------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// 記録しないで llama-server を呼ぶ。
    Live,
    /// llama-server を呼び、答えを記録する。
    Record,
    /// 記録だけを使う (llama-server に繋がない)。
    Replay,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Record => "record",
            Self::Replay => "replay",
        }
    }
}

/// 記録した `/props`・`/v1/models` (06 §3) の要る部分。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ServerRec {
    build_info: String,
    model_path: String,
    model_name: String,
    total_slots: u32,
    n_ctx: u32,
    n_params: Option<u64>,
    size: Option<u64>,
    n_vocab: Option<u64>,
    n_ctx_train: Option<u64>,
    model_key: String,
    /// `/slots` が使えたか。
    slots: bool,
}

impl ServerRec {
    fn of(s: &ServerInfo, slots: bool) -> Self {
        Self {
            build_info: s.build_info.clone(),
            model_path: s.model_path.clone(),
            model_name: s.model_name.clone(),
            total_slots: s.total_slots,
            n_ctx: s.n_ctx,
            n_params: s.meta.n_params,
            size: s.meta.size,
            n_vocab: s.meta.n_vocab,
            n_ctx_train: s.meta.n_ctx_train,
            model_key: s.model_key.clone(),
            slots,
        }
    }

    fn info(&self) -> ServerInfo {
        ServerInfo {
            build_info: self.build_info.clone(),
            model_path: self.model_path.clone(),
            model_name: self.model_name.clone(),
            total_slots: self.total_slots,
            n_ctx: self.n_ctx,
            meta: ModelMeta {
                n_params: self.n_params,
                size: self.size,
                n_vocab: self.n_vocab,
                n_ctx_train: self.n_ctx_train,
            },
            model_key: self.model_key.clone(),
        }
    }
}

/// 逐次表示の 1 つの出来事 (記録の形)。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Step {
    Delta(String),
    Reasoning(String),
    Done {
        finish_reason: Option<String>,
        prompt_tokens: Option<u64>,
        completion_tokens: Option<u64>,
    },
    /// 要求の始まる前の失敗 (`chat` の `Err`) と、逐次表示の途中の失敗。
    Error {
        kind: String,
        message: String,
        status: Option<u16>,
    },
}

impl Step {
    fn of_error(e: &LlmError) -> Self {
        let (kind, message, status) = match e {
            LlmError::Http { status, body } => ("http", body.clone(), Some(*status)),
            LlmError::Connect(m) => ("connect", m.clone(), None),
            LlmError::Server(m) => ("server", m.clone(), None),
            LlmError::Cut(m) => ("cut", m.clone(), None),
            LlmError::Protocol(m) => ("protocol", m.clone(), None),
            other => ("protocol", other.to_string(), None),
        };
        Self::Error {
            kind: kind.into(),
            message,
            status,
        }
    }

    fn event(&self) -> Result<ChatEvent, LlmError> {
        match self {
            Self::Delta(d) => Ok(ChatEvent::Delta(d.clone())),
            Self::Reasoning(r) => Ok(ChatEvent::Reasoning(r.clone())),
            Self::Done {
                finish_reason,
                prompt_tokens,
                completion_tokens,
            } => Ok(ChatEvent::Done {
                finish_reason: finish_reason.clone(),
                usage: (prompt_tokens.is_some() || completion_tokens.is_some()).then(|| Usage {
                    prompt_tokens: prompt_tokens.unwrap_or(0),
                    completion_tokens: completion_tokens.unwrap_or(0),
                    processed: None,
                }),
            }),
            Self::Error {
                kind,
                message,
                status,
            } => Err(match kind.as_str() {
                "http" => LlmError::Http {
                    status: status.unwrap_or(500),
                    body: message.clone(),
                },
                "connect" => LlmError::Connect(message.clone()),
                "server" => LlmError::Server(message.clone()),
                "cut" => LlmError::Cut(message.clone()),
                _ => LlmError::Protocol(message.clone()),
            }),
        }
    }
}

/// 1 回の chat の答え。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ChatRec {
    /// 型縛りの名前 (`response_format.json_schema.name`。無ければ `text`)。
    schema: String,
    /// 記録したときにかかった時間 (ミリ秒)。
    ms: u64,
    steps: Vec<Step>,
}

/// 記録の全体 (`<記録のフォルダ>/llm.json`)。要求の鍵 → 答えの並び (同じ要求の n 回目に n 番目を返す)。
#[derive(Debug, Default, Serialize, Deserialize)]
struct Tape {
    server: Option<ServerRec>,
    tokens: BTreeMap<String, usize>,
    chats: BTreeMap<String, Vec<ChatRec>>,
}

const TAPE_FILE: &str = "llm.json";

impl Tape {
    fn load(dir: &Path) -> Result<Self, String> {
        let p = dir.join(TAPE_FILE);
        let text =
            std::fs::read_to_string(&p).map_err(|e| format!("cannot read {}: {e}", p.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))
    }

    fn save(&self, dir: &Path) {
        std::fs::create_dir_all(dir).expect("create the recording folder");
        let tmp = dir.join(format!("{TAPE_FILE}.tmp"));
        let text = serde_json::to_string(self).expect("serialize the recording");
        std::fs::write(&tmp, text).expect("write the recording");
        std::fs::rename(&tmp, dir.join(TAPE_FILE)).expect("replace the recording");
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// 要求の鍵: メッセージ・生成の設定・スロット・モデル・付け足しの JSON の SHA-256。
fn request_key(req: &ChatRequest) -> String {
    let v = json!({
        "messages": req.messages,
        "generation": req.generation,
        "id_slot": req.id_slot,
        "model": req.model,
        "extra": req.extra,
    });
    hex(&Sha256::digest(
        serde_json::to_vec(&v).expect("serialize the request"),
    ))
}

fn schema_of(req: &ChatRequest) -> String {
    req.extra
        .get("response_format")
        .and_then(|f| f.pointer("/json_schema/name"))
        .and_then(Value::as_str)
        .unwrap_or("text")
        .to_owned()
}

/// 呼び出しの数 (型縛りの名前ごと)。
#[derive(Debug, Clone, Default, Serialize)]
struct CallStats {
    calls: usize,
    prompt_tokens: u64,
    completion_tokens: u64,
    ms: u64,
    errors: usize,
}

#[derive(Debug, Default)]
struct RunStats {
    by_schema: BTreeMap<String, CallStats>,
    /// 再生で記録に無かった要求。
    misses: usize,
}

/// 記録と再生の `LlmClient`。1 回の流し (1 つの事例の 1 つのエンジン) ごとに作り、記録 (`tape`) を共有する。
#[derive(Clone)]
struct Taped {
    inner: Option<Arc<dyn LlmClient>>,
    mode: Mode,
    tape: Arc<Mutex<Tape>>,
    /// 同じ要求の何回目か (この流しの中で)。
    seen: Arc<Mutex<HashMap<String, usize>>>,
    stats: Arc<Mutex<RunStats>>,
}

impl Taped {
    fn new(inner: Option<Arc<dyn LlmClient>>, mode: Mode, tape: Arc<Mutex<Tape>>) -> Self {
        Self {
            inner,
            mode,
            tape,
            seen: Arc::default(),
            stats: Arc::default(),
        }
    }

    fn inner(&self) -> &Arc<dyn LlmClient> {
        self.inner
            .as_ref()
            .expect("a live llama-server outside the replay")
    }

    fn tape(&self) -> std::sync::MutexGuard<'_, Tape> {
        self.tape.lock().expect("the recording lock")
    }

    fn count(&self, rec: &ChatRec) {
        let mut st = self.stats.lock().expect("the stats lock");
        let s = st.by_schema.entry(rec.schema.clone()).or_default();
        s.calls += 1;
        s.ms += rec.ms;
        for step in &rec.steps {
            match step {
                Step::Done {
                    prompt_tokens,
                    completion_tokens,
                    ..
                } => {
                    s.prompt_tokens += prompt_tokens.unwrap_or(0);
                    s.completion_tokens += completion_tokens.unwrap_or(0);
                }
                Step::Error { .. } => s.errors += 1,
                _ => {}
            }
        }
    }

    fn json_stats(&self) -> Value {
        let st = self.stats.lock().expect("the stats lock");
        json!({ "by_schema": st.by_schema, "replay_misses": st.misses })
    }

    async fn server(&self) -> Result<ServerRec, LlmError> {
        if self.mode == Mode::Replay {
            return self
                .tape()
                .server
                .clone()
                .ok_or_else(|| LlmError::Connect("replay: no server in the recording".into()));
        }
        let info = self.inner().server_info().await?;
        let slots = self.inner().slots().await.is_ok();
        let rec = ServerRec::of(&info, slots);
        self.tape().server = Some(rec.clone());
        Ok(rec)
    }
}

/// 記録している途中の逐次表示。終わったとき (か、落とされたとき) に記録に書く。
struct RecordingStream {
    inner: Box<dyn ChatStream>,
    owner: Taped,
    key: String,
    index: usize,
    rec: Option<ChatRec>,
    started: Instant,
}

impl RecordingStream {
    fn finish(&mut self) {
        let Some(mut rec) = self.rec.take() else {
            return;
        };
        rec.ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.owner.count(&rec);
        if self.owner.mode == Mode::Record {
            let mut tape = self.owner.tape();
            let list = tape.chats.entry(self.key.clone()).or_default();
            if self.index < list.len() {
                list[self.index] = rec;
            } else {
                list.push(rec);
            }
        }
    }
}

impl Drop for RecordingStream {
    fn drop(&mut self) {
        if let Some(rec) = &mut self.rec {
            rec.steps.push(Step::Error {
                kind: "cut".into(),
                message: "dropped by the caller while recording".into(),
                status: None,
            });
        }
        self.finish();
    }
}

impl ChatStream for RecordingStream {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<ChatEvent, LlmError>>> {
        Box::pin(async move {
            let ev = self.inner.next().await;
            let Some(rec) = &mut self.rec else {
                return ev;
            };
            match &ev {
                Some(Ok(ChatEvent::Delta(d))) => rec.steps.push(Step::Delta(d.clone())),
                Some(Ok(ChatEvent::Reasoning(r))) => rec.steps.push(Step::Reasoning(r.clone())),
                Some(Ok(ChatEvent::Done {
                    finish_reason,
                    usage,
                })) => {
                    rec.steps.push(Step::Done {
                        finish_reason: finish_reason.clone(),
                        prompt_tokens: usage.map(|u| u.prompt_tokens),
                        completion_tokens: usage.map(|u| u.completion_tokens),
                    });
                    self.finish();
                }
                Some(Err(e)) => {
                    rec.steps.push(Step::of_error(e));
                    self.finish();
                }
                None => {
                    rec.steps.push(Step::Error {
                        kind: "cut".into(),
                        message: "the stream ended before [DONE]".into(),
                        status: None,
                    });
                    self.finish();
                }
            }
            ev
        })
    }
}

/// 記録を流す逐次表示。
struct ReplayStream {
    steps: std::vec::IntoIter<Step>,
    done: bool,
}

impl ChatStream for ReplayStream {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<ChatEvent, LlmError>>> {
        Box::pin(async move {
            if self.done {
                return None;
            }
            let Some(step) = self.steps.next() else {
                self.done = true;
                return Some(Err(LlmError::Cut(
                    "the recording ended before [DONE]".into(),
                )));
            };
            let ev = step.event();
            if matches!(ev, Ok(ChatEvent::Done { .. }) | Err(_)) {
                self.done = true;
            }
            Some(ev)
        })
    }
}

impl LlmClient for Taped {
    fn health(&self) -> BoxFuture<'_, Result<(), LlmError>> {
        Box::pin(async move {
            match self.mode {
                Mode::Replay => Ok(()),
                _ => self.inner().health().await,
            }
        })
    }

    fn server_info(&self) -> BoxFuture<'_, Result<ServerInfo, LlmError>> {
        Box::pin(async move { self.server().await.map(|s| s.info()) })
    }

    fn count_tokens<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<usize, LlmError>> {
        Box::pin(async move {
            let key = hex(&Sha256::digest(text.as_bytes()));
            if let Some(n) = self.tape().tokens.get(&key) {
                return Ok(*n);
            }
            if self.mode == Mode::Replay {
                // 記録に無い文字列 (再生で要求が違ったとき): 文字の数で数える (決定的にするため)。
                return Ok(text.chars().count());
            }
            let n = self.inner().count_tokens(text).await?;
            if self.mode == Mode::Record {
                self.tape().tokens.insert(key, n);
            }
            Ok(n)
        })
    }

    fn slots(&self) -> BoxFuture<'_, Result<Vec<SlotState>, LlmError>> {
        Box::pin(async move {
            if self.mode != Mode::Replay {
                return self.inner().slots().await;
            }
            let s = self.server().await?;
            if s.slots {
                Ok((0..s.total_slots)
                    .map(|id| SlotState {
                        id,
                        is_processing: false,
                    })
                    .collect())
            } else {
                Err(LlmError::Http {
                    status: 501,
                    body: "replay: no slots".into(),
                })
            }
        })
    }

    fn erase_slot(&self, id: u32) -> BoxFuture<'_, Result<(), LlmError>> {
        Box::pin(async move {
            match self.mode {
                Mode::Replay => Err(LlmError::Http {
                    status: 501,
                    body: "replay: slot erase is not recorded".into(),
                }),
                _ => self.inner().erase_slot(id).await,
            }
        })
    }

    fn chat(&self, req: ChatRequest) -> BoxFuture<'_, Result<Box<dyn ChatStream>, LlmError>> {
        Box::pin(async move {
            let key = request_key(&req);
            let schema = schema_of(&req);
            let index = {
                let mut seen = self.seen.lock().expect("the seen lock");
                let n = seen.entry(key.clone()).or_default();
                *n += 1;
                *n - 1
            };
            if self.mode == Mode::Replay {
                let rec = {
                    let tape = self.tape();
                    tape.chats
                        .get(&key)
                        .and_then(|l| l.get(index).or_else(|| l.last()))
                        .cloned()
                };
                let Some(rec) = rec else {
                    self.stats.lock().expect("the stats lock").misses += 1;
                    return Err(LlmError::Connect(format!(
                        "replay: a `{schema}` request is not in the recording"
                    )));
                };
                self.count(&rec);
                if let Some(Step::Error { .. }) = rec.steps.first() {
                    return Err(rec.steps[0].event().expect_err("an error step"));
                }
                return Ok(Box::new(ReplayStream {
                    steps: rec.steps.into_iter(),
                    done: false,
                }) as Box<dyn ChatStream>);
            }
            let started = Instant::now();
            match self.inner().chat(req).await {
                Ok(stream) => Ok(Box::new(RecordingStream {
                    inner: stream,
                    owner: self.clone(),
                    key,
                    index,
                    rec: Some(ChatRec {
                        schema,
                        ms: 0,
                        steps: Vec::new(),
                    }),
                    started,
                }) as Box<dyn ChatStream>),
                Err(e) => {
                    let mut rs = RecordingStream {
                        inner: Box::new(ReplayStream {
                            steps: Vec::new().into_iter(),
                            done: true,
                        }),
                        owner: self.clone(),
                        key,
                        index,
                        rec: Some(ChatRec {
                            schema,
                            ms: 0,
                            steps: vec![Step::of_error(&e)],
                        }),
                        started,
                    };
                    rs.finish();
                    Err(e)
                }
            }
        })
    }
}

// ---------------------------------------------------------------------------------------------------------------
// 旧エンジンの件数 (tracing の `fact extraction pass` から拾う)
// ---------------------------------------------------------------------------------------------------------------

/// 旧エンジンの抽出の手順が記録する件数 (`extraction.rs` の `Tally`)。関門の理由ごとの数は記録にしか出ないので、
/// tracing の層で拾う。
#[derive(Debug, Default, Clone)]
struct OldTally {
    gate: BTreeMap<String, usize>,
    skipped: BTreeMap<String, usize>,
    passes: usize,
}

static OLD_TALLY: Mutex<Option<OldTally>> = Mutex::new(None);

#[derive(Default)]
struct Fields {
    message: String,
    map: BTreeMap<String, String>,
}

impl tracing::field::Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let text = format!("{value:?}");
        if field.name() == "message" {
            self.message = text;
        } else {
            self.map.insert(field.name().to_owned(), text);
        }
    }
}

struct TallyLayer;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for TallyLayer {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        let mut f = Fields::default();
        event.record(&mut f);
        if f.message != "fact extraction pass" {
            return;
        }
        // `BTreeMap<&str, usize>` の Debug の形 (`{"mood": 1}`) は JSON として読める。
        let read = |k: &str| -> BTreeMap<String, usize> {
            f.map
                .get(k)
                .and_then(|t| serde_json::from_str(t).ok())
                .unwrap_or_default()
        };
        let mut guard = OLD_TALLY.lock().expect("the tally lock");
        let t = guard.get_or_insert_with(OldTally::default);
        t.passes += 1;
        for (k, n) in read("gate") {
            *t.gate.entry(k).or_default() += n;
        }
        for (k, n) in read("skipped") {
            *t.skipped.entry(k).or_default() += n;
        }
    }
}

fn init_tally() {
    use tracing_subscriber::layer::SubscriberExt;
    let subscriber = tracing_subscriber::registry().with(TallyLayer);
    let _ = tracing::subscriber::set_global_default(subscriber);
}

fn take_tally() -> OldTally {
    OLD_TALLY
        .lock()
        .expect("the tally lock")
        .take()
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------------------------
// 2 つのエンジンを流す
// ---------------------------------------------------------------------------------------------------------------

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn kinds_and_plan(format: RootFormat) -> (Vec<KindSpec>, FormatPlan) {
    match format {
        RootFormat::V04Bench => (evorag_memory::kinds(), FormatPlan::current()),
        _ => evorag_memory::v05_root(),
    }
}

fn open_store(root: &Path, format: RootFormat, clock: Arc<dyn Clock>, seed: u64) -> Arc<Store> {
    let (kinds, plan) = kinds_and_plan(format);
    let (store, _) = Store::open_with(
        OpenOptions {
            data_root: root.to_path_buf(),
            evorag_version: VERSION.into(),
            kinds,
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::with_seed(clock, seed)),
            config_file: None,
        },
        plan,
    )
    .expect("open the data root");
    Arc::new(store)
}

/// 会話を根に書く (コアと同じ書き込みの入口 `Writes`)。書いた最後の時刻を返す。
fn write_conversation(root: &Path, format: RootFormat, turns: &[Planned]) -> i64 {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(BASE - DAY)));
    let store = open_store(root, format, clock.clone(), 7);
    let (w, h) = Writer::new(store.clone()).expect("a writer");
    let thread = std::thread::spawn(move || w.run());
    let ids = UuidV7Gen::with_seed(clock.clone(), 11);
    let writes = Writes {
        clock: &*clock,
        ids: &ids,
    };
    let get = |kind: &str, id: Id| -> Envelope {
        match store.read().expect("read").get(kind, id).expect("get") {
            Some(Read::Ok(e)) => e,
            other => panic!("cannot read back {kind} {id:?}: {other:?}"),
        }
    };
    let mut sessions: BTreeMap<&str, Id> = BTreeMap::new();
    let mut last_user: BTreeMap<&str, Id> = BTreeMap::new();
    for t in turns {
        clock.set(Timestamp::from_millis(t.at));
        let sid = match sessions.get(t.session.as_str()) {
            Some(id) => *id,
            None => {
                let (id, ops) = writes
                    .create_session(&format!("session {}", t.session))
                    .expect("a session");
                h.submit_wait(WriteRequest::conversation(ops))
                    .expect("write the session");
                sessions.insert(&t.session, id);
                id
            }
        };
        let session = get(evorag_memory::KIND_SESSION, sid);
        if t.user {
            let (id, ops) = writes.user_turn(&session, &t.text).expect("a user turn");
            h.submit_wait(WriteRequest::conversation(ops))
                .expect("write the turn");
            last_user.insert(&t.session, id);
        } else {
            let u = get(KIND_TURN, last_user[t.session.as_str()]);
            let (_, ops) = writes
                .assistant_turn(
                    &session,
                    &u,
                    AssistantTurn {
                        state: TurnState::Completed,
                        text: t.text.clone(),
                        model_key: None,
                        generation: None,
                        attached: Vec::new(),
                        error: None,
                        recall: None,
                        obs: None,
                    },
                )
                .expect("an answer turn");
            h.submit_wait(WriteRequest::conversation(ops))
                .expect("write the turn");
        }
    }
    h.shutdown();
    thread.join().expect("the writer thread");
    clock.now().as_millis()
}

/// 前の事例で済んだ点検の結果 (06 §3.3)。同じサーバなら次の根に書いておき、点検を事例ごとにやり直さない。
#[derive(Debug, Default)]
struct Probes(Vec<ModelProbeBody>);

impl Probes {
    fn capture(&mut self, core: &Core) {
        for role in [evorag_memory::ROLE_CHAT, evorag_memory::ROLE_MEMORY] {
            if let Some(p) = core.probe_result(role) {
                self.0.retain(|q| q.role != p.role);
                self.0.push(p);
            }
        }
    }

    fn seed(&self, root: &Path, format: RootFormat, at: i64) {
        if self.0.is_empty() {
            return;
        }
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(Timestamp::from_millis(at)));
        let m = DataRootModels::open(
            root,
            format,
            VERSION,
            clock.clone(),
            Arc::new(UuidV7Gen::with_seed(clock, 5)),
        )
        .expect("open the data root");
        for p in &self.0 {
            m.save_probe(p).expect("save the probe result");
        }
    }
}

fn thinking_off() -> RequestExtra {
    let mut extra = RequestExtra::new();
    extra.insert(
        "chat_template_kwargs".into(),
        json!({"enable_thinking": false}),
    );
    extra
}

fn config(root: &Path, format: RootFormat, lang: Lang, at: i64) -> CoreConfig {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(at)));
    CoreConfig {
        root_format: format,
        data_root: root.to_path_buf(),
        config_file: None,
        evorag_version: VERSION.into(),
        prompt_language: lang.prompt(),
        prompt_language_explicit: true,
        generation: Generation {
            temperature: 0.0,
            max_tokens: Some(512),
            seed: Some(42),
            ..Generation::default()
        },
        request_extra: thinking_off(),
        reserve_for_output: None,
        backup_dir: None,
        allow_unsafe_location: false,
        probe: evorag_core::Probe::system(),
        model_name: "memory-compare".into(),
        ignored_config: Vec::new(),
        embed: None,
        rerank: None,
        memory: MemoryConfig::default(),
        aux_request_extra: thinking_off(),
        probe_models: true,
        sleep: evorag_core::SleepConfig::immediate(),
        memory_enabled: true,
        precompute: false,
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, 13)),
    }
}

async fn until(
    rx: &mut UnboundedReceiver<Event>,
    limit: Duration,
    pred: impl Fn(&Event) -> bool,
) -> Option<Event> {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        let ev = tokio::time::timeout_at(deadline, rx.recv()).await.ok()??;
        if pred(&ev) {
            return Some(ev);
        }
    }
}

/// 旧エンジンの事実の一覧 (`/memory`): 組 → 状態 (`Live current` など)。同じ組の行が 2 つ以上あれば `; ` でつなぐ。
async fn old_facts(core: &Core, rx: &mut UnboundedReceiver<Event>) -> BTreeMap<String, String> {
    core.command(Command::ShowFacts);
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    let Some(Event::FactsInfo { list }) = until(rx, Duration::from_secs(30), |e| {
        matches!(e, Event::FactsInfo { .. })
    })
    .await
    else {
        return out;
    };
    for g in &list.groups {
        let subject = match &g.group.subject {
            FactSubject::User => "self",
            FactSubject::Named(n) => n.as_str(),
        };
        for row in &g.rows {
            if let FactRow::Value { key, value, .. } = row {
                let k = format!("{subject}/{}={value}", key.attribute);
                let state = format!("{:?} {:?}", key.status, key.tense).to_lowercase();
                out.entry(k)
                    .and_modify(|s| {
                        s.push_str("; ");
                        s.push_str(&state);
                    })
                    .or_insert(state);
            }
        }
    }
    out
}

/// 1 つのエンジンを流した結果の共通の部分。
struct Run {
    core: Core,
    rx: UnboundedReceiver<Event>,
    seconds: f64,
}

async fn start_and_settle(
    root: &Path,
    format: RootFormat,
    conv: &Conversation,
    at: i64,
    llm: &Taped,
    probes: &mut Probes,
    settle: Duration,
) -> Result<Run, String> {
    probes.seed(root, format, at);
    let started = Instant::now();
    let (core, rx, _) = Core::start(config(root, format, conv.lang, at), Arc::new(llm.clone()))
        .await
        .map_err(|e| format!("the core did not start: {e:?}"))?;
    core.settle().await;
    let c = core.clone();
    let settled = tokio::spawn(async move { c.settle_background_within(settle).await })
        .await
        .is_ok();
    if !settled {
        return Err("the background steps panicked".into());
    }
    probes.capture(&core);
    Ok(Run {
        core,
        rx,
        seconds: started.elapsed().as_secs_f64(),
    })
}

async fn run_old(
    conv: &Conversation,
    turns: &[Planned],
    llm: Taped,
    probes: &mut Probes,
    settle: Duration,
) -> Value {
    let dir = TempDir::new("compare-old");
    let last = write_conversation(dir.path(), RootFormat::V04Bench, turns);
    let _ = take_tally();
    let run = start_and_settle(
        dir.path(),
        RootFormat::V04Bench,
        conv,
        last + DAY,
        &llm,
        probes,
        settle,
    )
    .await;
    let Run {
        core,
        mut rx,
        seconds,
    } = match run {
        Ok(r) => r,
        Err(e) => return json!({ "error": e, "calls": llm.json_stats() }),
    };
    let facts = old_facts(&core, &mut rx).await;
    core.shutdown().await;
    let tally = take_tally();
    json!({
        "facts": facts,
        "gates": tally.gate,
        "skipped": tally.skipped,
        "passes": tally.passes,
        "calls": llm.json_stats(),
        "seconds": seconds,
    })
}

/// 読んだターン 1 つ。
struct StoredTurn {
    id: Id,
    created: i64,
    rev: u32,
    body: TurnBody,
}

fn read_turns(store: &Store) -> Vec<StoredTurn> {
    let r = store.read().expect("read");
    let mut out = Vec::new();
    r.for_each(KIND_TURN, |x| {
        if let Read::Ok(e) = x
            && let (Ok(body), Some(rev)) =
                (e.body_as::<TurnBody>(), evorag_memory::turn_rev_checked(&e))
        {
            out.push(StoredTurn {
                id: e.id,
                created: e.created_at.as_millis(),
                rev,
                body,
            });
        }
        true
    })
    .expect("read the turns");
    out.sort_by_key(|t| (t.created, t.id));
    out
}

fn short(s: &str, n: usize) -> String {
    let mut out: String = s.chars().take(n).collect();
    if s.chars().count() > n {
        out.push('…');
    }
    out
}

/// 台帳を区切りごとに選んで全件の導出に通す。辞書の属性の `world` の単位 (組 → 状態) と件数を返す。
fn derive_units(root: &Path, ledgers: &[(Id, LedgerBody)]) -> Value {
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(Timestamp::from_millis(BASE)));
    let store = open_store(root, RootFormat::V05, clock, 17);
    let stored = read_turns(&store);
    drop(store);
    let no_ranges: Vec<std::ops::Range<usize>> = Vec::new();
    let mut last: BTreeMap<Id, Id> = BTreeMap::new();
    let mut turns: BTreeMap<Id, TurnInput<'_>> = BTreeMap::new();
    let mut texts: BTreeMap<Id, &str> = BTreeMap::new();
    for t in &stored {
        let speaker = match t.body.role {
            TurnRole::User => Speaker::User,
            _ => Speaker::Assistant,
        };
        texts.insert(t.id, &t.body.text);
        turns.insert(
            t.id,
            TurnInput {
                session: t.body.session,
                prev: last.insert(t.body.session, t.id),
                speaker,
                rev: t.rev,
                text: &t.body.text,
                tz_offset: t.body.obs.as_ref().and_then(|o| o.tz_offset),
                long_inputs: &no_ranges,
            },
        );
    }
    let revs: HashMap<Id, u32> = stored.iter().map(|t| (t.id, t.rev)).collect();
    let all: Vec<StoredLedger<'_>> = ledgers
        .iter()
        .map(|(id, body)| StoredLedger { id: *id, body })
        .collect();
    // 今の選択: 最も新しい区切りの台帳の変種と model_key (この台では、どの台帳も同じモデルで作る)。
    let newest = all
        .iter()
        .filter(|l| l.body.is_segment_call())
        .max_by_key(|l| l.id);
    let mut by_status: BTreeMap<String, usize> = BTreeMap::new();
    let mut candidates: Vec<String> = Vec::new();
    let mut corrections: Vec<String> = Vec::new();
    let mut failed_parts = 0u32;
    for l in &all {
        *by_status.entry(l.body.status.clone()).or_default() += 1;
        failed_parts += l.body.failed_parts;
    }
    let mut selected = Vec::new();
    if let Some(newest) = newest {
        let env = SelectEnv {
            current: Current::Ready(Selection {
                variant: &newest.body.variant,
                model_key: &newest.body.model_key,
            }),
            build_info: newest.body.build_info.as_deref().unwrap_or(""),
            previous: None,
            versions: RuleVersions::current(CORRECTION_V1),
            turn_rev: |id: Id| revs.get(&id).copied(),
        };
        let mut segments: Vec<Id> = all.iter().filter_map(|l| l.body.segment).collect();
        segments.sort();
        segments.dedup();
        for seg in segments {
            if let Some(sel) = evorag_memory::select_ledger(seg, &all, &env) {
                selected.push(sel);
            }
        }
    }
    selected.sort_by_key(|s| s.ledger.id);
    for s in &selected {
        let b = s.ledger.body;
        for u in b.output.units().items {
            let at = b
                .sentences
                .iter()
                .find(|x| x.s == u.sentence)
                .and_then(|x| {
                    let text = texts.get(&x.turn)?;
                    text.get(x.start as usize..x.end as usize)
                })
                .map_or_else(String::new, |t| format!(" «{}»", short(t, 60)));
            candidates.push(format!(
                "{}/{}={} ({:?}, {:?}, {:?}{}){at}",
                u.entity,
                u.aspect,
                u.value,
                u.layer,
                u.mood,
                u.tense,
                if u.old.is_empty() {
                    String::new()
                } else {
                    format!(", old={}", u.old)
                },
            ));
        }
        // 送った訂正の候補 (字句の型と穴の本文) と、B2 の判定。
        let verdicts = b.output.corrections().items;
        for c in &b.inputs.corr {
            let hole = |r: &evorag_memory::ByteRange| {
                texts
                    .get(&c.turn)
                    .and_then(|t| t.get(r.start as usize..r.end as usize))
                    .map_or_else(|| "?".to_owned(), |t| short(t, 40))
            };
            let verdict = verdicts
                .iter()
                .find(|v| v.id == c.id)
                .map_or_else(|| "none".to_owned(), |v| format!("{:?}", v.verdict));
            corrections.push(format!(
                "{} old=«{}» new=«{}» → {verdict}",
                c.pattern,
                c.old.as_ref().map_or_else(|| "-".to_owned(), hole),
                hole(&c.new),
            ));
        }
    }
    let rules = Rules::bundled();
    let directives = DirectiveSet::new(Vec::new(), "[伏せ字]", |s| rules.resolve_entity(s));
    let key = ForgetKey::from_bytes(DERIVE_KEY);
    let inputs = Inputs {
        ledgers: &selected,
        turns: &turns,
        directives: &directives,
        env: Env {
            dictionary: Dictionary::bundled(),
            rules: &rules,
            key: &key,
        },
        dates: derive::dates::date_rules(),
    };
    let derived = derive::derive(&inputs, &mut GateCache::new());
    let mut units: BTreeMap<String, String> = BTreeMap::new();
    let (mut free, mut episodes) = (0usize, 0usize);
    for u in &derived.units {
        let b = &u.body;
        if b.layer == UnitLayer::Episode {
            episodes += 1;
            continue;
        }
        if b.free {
            free += 1;
            continue;
        }
        let k = format!("{}/{}={}", b.entity, b.aspect, b.value);
        let state = match b.state {
            Some(UnitState::Live) => "live",
            Some(UnitState::Contested) => "contested",
            Some(UnitState::Superseded) => "superseded",
            None => "none",
        };
        let state = format!("{state} {:?}", b.tense).to_lowercase();
        let state = if b.private {
            format!("{state} private")
        } else {
            state
        };
        units
            .entry(k)
            .and_modify(|s| {
                s.push_str("; ");
                s.push_str(&state);
            })
            .or_insert(state);
    }
    let named = |m: &dyn Fn() -> Vec<(String, usize)>| -> BTreeMap<String, usize> {
        m().into_iter().collect()
    };
    let c = &derived.counts;
    json!({
        "units": units,
        "free_units": free,
        "episodes": episodes,
        "candidates": candidates,
        "correction_inputs": corrections,
        "ledgers": by_status,
        "failed_parts": failed_parts,
        "selected": selected.len(),
        "gates": named(&|| c.gates.iter().map(|(r, n)| (r.as_str().to_owned(), *n)).collect()),
        "notes": named(&|| c.notes.iter().map(|(r, n)| (r.as_str().to_owned(), *n)).collect()),
        "corrections": named(&|| c.corrections.iter().map(|(r, n)| (r.as_str().to_owned(), *n)).collect()),
        "fold": named(&|| c.fold.iter().map(|(r, n)| (r.as_str().to_owned(), *n)).collect()),
        "mismatched": c.mismatched,
    })
}

async fn run_new(
    conv: &Conversation,
    turns: &[Planned],
    llm: Taped,
    probes: &mut Probes,
    settle: Duration,
) -> Value {
    let dir = TempDir::new("compare-new");
    let last = write_conversation(dir.path(), RootFormat::V05, turns);
    let run = start_and_settle(
        dir.path(),
        RootFormat::V05,
        conv,
        last + DAY,
        &llm,
        probes,
        settle,
    )
    .await;
    let run = match run {
        Ok(r) => r,
        Err(e) => return json!({ "error": e, "calls": llm.json_stats() }),
    };
    let ledgers = run.core.ledger_bodies();
    let halted = run.core.ledger_stats().halted.map(|h| format!("{h:?}"));
    let nothing_sent = run.core.ledger_stats().nothing_sent;
    run.core.shutdown().await;
    drop(run.rx);
    let mut v = derive_units(dir.path(), &ledgers);
    v["calls"] = llm.json_stats();
    v["seconds"] = json!(run.seconds);
    v["halted"] = json!(halted);
    v["nothing_sent"] = json!(nothing_sent);
    v
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn http(url: &str, model: Option<String>) -> Arc<dyn LlmClient> {
    Arc::new(
        HttpClient::new(
            Endpoint::new(url, None, false).expect("a valid llama-server URL"),
            RetryPolicy::default(),
        )
        .expect("an HTTP client")
        .with_model(model),
    )
}

/// 比べる会話を集める (`EVORAG_COMPARE_CASES`・`EVORAG_COMPARE_ONLY`)。
fn collect(root: &Path) -> Result<(Vec<Conversation>, Vec<Skipped>), String> {
    let specs: Vec<PathBuf> = match std::env::var("EVORAG_COMPARE_CASES") {
        Ok(v) if !v.is_empty() => v.split(';').map(PathBuf::from).collect(),
        _ => DEFAULT_CASES.iter().map(PathBuf::from).collect(),
    };
    let only: Vec<String> = std::env::var("EVORAG_COMPARE_ONLY")
        .map(|v| v.split(',').map(|s| s.trim().to_owned()).collect())
        .unwrap_or_default();
    let mut convs = Vec::new();
    let mut skipped = Vec::new();
    for f in case_files(root, &specs)? {
        let (c, s) = parse_file(root, &f)?;
        convs.extend(c);
        skipped.extend(s);
    }
    if !only.is_empty() {
        convs.retain(|c| {
            let stem = Path::new(&c.file)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            only.iter()
                .any(|o| *o == c.id || *o == format!("{stem}:{}", c.id))
        });
    }
    Ok((convs, skipped))
}

/// 2 つのエンジンで同じ会話を流し、結果を JSON に書く (`cargo xtask memory-compare`)。
#[tokio::test(flavor = "multi_thread")]
#[ignore = "runs real llama-server calls or a recording; use `cargo xtask memory-compare`"]
async fn memory_compare() {
    let Some(out) = env_path("EVORAG_COMPARE_OUT") else {
        eprintln!("EVORAG_COMPARE_OUT is not set; run `cargo xtask memory-compare`");
        return;
    };
    let record = env_path("EVORAG_COMPARE_RECORD");
    let replay = env_path("EVORAG_COMPARE_REPLAY");
    let (mode, tape_dir) = match (&record, &replay) {
        (Some(_), Some(_)) => {
            panic!("set EVORAG_COMPARE_RECORD or EVORAG_COMPARE_REPLAY, not both")
        }
        (Some(d), None) => (Mode::Record, Some(d.clone())),
        (None, Some(d)) => (Mode::Replay, Some(d.clone())),
        (None, None) => (Mode::Live, None),
    };
    let tape = match (mode, &tape_dir) {
        (Mode::Replay, Some(d)) => Tape::load(d).expect("read the recording"),
        // 記録は、前の記録があれば足す (一部の事例だけを記録し直せるように。同じ要求の答えは置き換える)。
        (Mode::Record, Some(d)) if d.join(TAPE_FILE).exists() => {
            Tape::load(d).expect("read the earlier recording")
        }
        _ => Tape::default(),
    };
    let tape = Arc::new(Mutex::new(tape));
    let inner = match mode {
        Mode::Replay => None,
        _ => {
            let url = std::env::var("EVORAG_COMPARE_URL")
                .unwrap_or_else(|_| "http://127.0.0.1:8080".into());
            let model = std::env::var("EVORAG_COMPARE_MODEL")
                .ok()
                .filter(|m| !m.is_empty());
            Some(http(&url, model))
        }
    };
    let settle = Duration::from_secs(
        std::env::var("EVORAG_COMPARE_SETTLE")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(600),
    );
    init_tally();
    let root = workspace_root();
    let (convs, skipped) = collect(&root).expect("read the cases");
    println!(
        "memory-compare: {} cases ({} skipped), mode {}",
        convs.len(),
        skipped.len(),
        mode.name()
    );
    let mut old_probes = Probes::default();
    let mut new_probes = Probes::default();
    let mut results = Vec::new();
    for (i, conv) in convs.iter().enumerate() {
        let turns = plan_turns(conv);
        let old = run_old(
            conv,
            &turns,
            Taped::new(inner.clone(), mode, tape.clone()),
            &mut old_probes,
            settle,
        )
        .await;
        let new = run_new(
            conv,
            &turns,
            Taped::new(inner.clone(), mode, tape.clone()),
            &mut new_probes,
            settle,
        )
        .await;
        if let (Mode::Record, Some(d)) = (mode, &tape_dir) {
            tape.lock().expect("the recording lock").save(d);
        }
        println!(
            "[{}/{}] {} {}: old {} / new {}",
            i + 1,
            convs.len(),
            conv.file,
            conv.id,
            old["facts"].as_object().map_or(0, serde_json::Map::len),
            new["units"].as_object().map_or(0, serde_json::Map::len),
        );
        results.push(json!({
            "file": conv.file,
            "id": conv.id,
            "title": conv.title,
            "lang": conv.lang.name(),
            "turns": turns
                .iter()
                .map(|t| json!({ "session": t.session, "user": t.user, "text": t.text }))
                .collect::<Vec<_>>(),
            "ignored": conv.ignored,
            "old": old,
            "new": new,
        }));
    }
    let server = tape.lock().expect("the recording lock").server.clone();
    let model = server.map(|s| {
        json!({
            "model_file": s.model_path.rsplit(['/', '\\']).next().unwrap_or(&s.model_path),
            "model_name": s.model_name.rsplit(['/', '\\']).next().unwrap_or(&s.model_name),
            // model_key の全体は書かない (gitleaks の誤検知、08 §6)。
            "model_fp": s.model_key.get(..12).unwrap_or(&s.model_key),
            "build_info": s.build_info,
            "n_ctx": s.n_ctx,
        })
    });
    let v = json!({
        "mode": mode.name(),
        "model": model,
        "skipped": skipped
            .iter()
            .map(|s| json!({ "file": s.file, "id": s.id, "reason": s.reason }))
            .collect::<Vec<_>>(),
        "cases": results,
    });
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).expect("create the output folder");
    }
    std::fs::write(
        &out,
        serde_json::to_string_pretty(&v).expect("serialize") + "\n",
    )
    .expect("write the results");
    println!("wrote {}", out.display());
}

// ---------------------------------------------------------------------------------------------------------------
// 純粋な部分の試験
// ---------------------------------------------------------------------------------------------------------------

/// 既定の事例のファイルがすべて会話になる (書式が変わったら、この台も直す)。
#[test]
fn the_default_cases_become_conversations() {
    let root = workspace_root();
    let specs: Vec<PathBuf> = DEFAULT_CASES.iter().map(PathBuf::from).collect();
    let files = case_files(&root, &specs).expect("the case files");
    assert!(files.len() >= 6, "{files:?}");
    let mut n = 0;
    for f in files {
        let (convs, _) = parse_file(&root, &f).expect("a valid case file");
        for c in &convs {
            let turns = plan_turns(c);
            assert!(turns.iter().any(|t| t.user), "{} {}", c.file, c.id);
            // どのセッションも応答で終わり、時刻は増える。
            assert!(turns.windows(2).all(|w| w[0].at < w[1].at), "{}", c.id);
            let mut last: BTreeMap<&str, bool> = BTreeMap::new();
            for t in &turns {
                last.insert(&t.session, t.user);
            }
            assert!(last.values().all(|u| !u), "{} {}", c.file, c.id);
        }
        n += convs.len();
    }
    assert!(n > 200, "only {n} conversations");
}

#[test]
fn times_parse_as_utc() {
    assert_eq!(parse_at("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(parse_at("2026-01-05T09:00:00Z"), Some(BASE));
    assert_eq!(parse_at("2000-03-01T00:00:01Z"), Some(951_868_801_000));
    assert_eq!(parse_at("2026-01-05 09:00:00"), None);
}

#[test]
fn turns_get_acks_and_increasing_times() {
    let conv = Conversation {
        file: "x.toml".into(),
        id: "X".into(),
        title: String::new(),
        lang: Lang::Ja,
        turns: vec![
            CaseTurn {
                session: "A".into(),
                user: true,
                text: "一".into(),
                at: None,
            },
            CaseTurn {
                session: "A".into(),
                user: true,
                text: "二".into(),
                at: None,
            },
            CaseTurn {
                session: "B".into(),
                user: false,
                text: "前に発話の無い応答".into(),
                at: None,
            },
            CaseTurn {
                session: "B".into(),
                user: true,
                text: "三".into(),
                at: Some(BASE + 5 * DAY),
            },
        ],
        ignored: Vec::new(),
    };
    let planned = plan_turns(&conv);
    assert_eq!(
        planned
            .iter()
            .map(|t| (t.session.clone(), t.user, t.text.clone()))
            .collect::<Vec<_>>(),
        vec![
            ("A".to_owned(), true, "一".to_owned()),
            ("A".to_owned(), false, ACK_JA.to_owned()),
            ("A".to_owned(), true, "二".to_owned()),
            ("A".to_owned(), false, ACK_JA.to_owned()),
            ("B".to_owned(), true, "三".to_owned()),
            ("B".to_owned(), false, ACK_JA.to_owned()),
        ]
    );
    assert_eq!(planned[4].at, BASE + 5 * DAY);
}

#[test]
fn request_keys_depend_on_the_content_only() {
    let req = |text: &str| ChatRequest {
        messages: vec![evorag_llm::ChatMessage::new(evorag_llm::Role::User, text)],
        generation: Generation::default(),
        id_slot: Some(0),
        model: None,
        extra: RequestExtra::new(),
    };
    assert_eq!(request_key(&req("a")), request_key(&req("a")));
    assert_ne!(request_key(&req("a")), request_key(&req("b")));
    assert_eq!(schema_of(&req("a")), "text");
}

/// 記録した答えを再生すると、同じ出来事の並びが返り、同じ要求の 2 回目には 2 つ目の答えが返る。記録に無い要求は
/// 繋がらないエラーになり、数えられる。
#[tokio::test(flavor = "multi_thread")]
async fn a_recording_replays_by_request() {
    let req = |text: &str| ChatRequest {
        messages: vec![evorag_llm::ChatMessage::new(evorag_llm::Role::User, text)],
        generation: Generation::default(),
        id_slot: None,
        model: None,
        extra: RequestExtra::new(),
    };
    let mut tape = Tape {
        server: Some(ServerRec {
            build_info: "b1".into(),
            model_path: "/m/x.gguf".into(),
            model_name: "x".into(),
            total_slots: 2,
            n_ctx: 4096,
            n_params: Some(1),
            size: Some(2),
            n_vocab: Some(3),
            n_ctx_train: None,
            model_key: "k".into(),
            slots: true,
        }),
        ..Tape::default()
    };
    let done = Step::Done {
        finish_reason: Some("stop".into()),
        prompt_tokens: Some(3),
        completion_tokens: Some(1),
    };
    tape.chats.insert(
        request_key(&req("q")),
        vec![
            ChatRec {
                schema: "text".into(),
                ms: 5,
                steps: vec![Step::Delta("one".into()), done.clone()],
            },
            ChatRec {
                schema: "text".into(),
                ms: 5,
                steps: vec![Step::Delta("two".into()), done],
            },
        ],
    );
    let t = Taped::new(None, Mode::Replay, Arc::new(Mutex::new(tape)));
    assert_eq!(t.server_info().await.expect("info").n_ctx, 4096);
    assert_eq!(t.slots().await.expect("slots").len(), 2);
    for want in ["one", "two", "two"] {
        let mut s = t.chat(req("q")).await.expect("a stream");
        let first = s.next().await.expect("an event").expect("ok");
        assert_eq!(first, ChatEvent::Delta(want.into()));
        assert!(matches!(s.next().await, Some(Ok(ChatEvent::Done { .. }))));
        assert!(s.next().await.is_none());
    }
    assert!(matches!(
        t.chat(req("other")).await.err(),
        Some(LlmError::Connect(_))
    ));
    let stats = t.json_stats();
    assert_eq!(stats["replay_misses"], 1);
    assert_eq!(stats["by_schema"]["text"]["calls"], 3);
    assert_eq!(stats["by_schema"]["text"]["completion_tokens"], 3);
}
