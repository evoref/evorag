//! BM-108 (09 §5.1 の「BM-108 の流し方」、NFR-108、AC-NFR-108-1) の数える側。**エンジンに依らない** 部品だけを
//! 置く (`evorag_llm` の口と、見本のファイルの読み方と、記録の形)。起点 (v0.4.0 のエンジン、コミット `03ad9ac`) の
//! 作業ツリーにも、このファイルをそのまま載せて同じ数え方で流す (08 §2.6 の「M5.5 の PR の単位と順」の 4)。
//! エンジンごとに違うところ (データ根の作り方・コアの設定・出力を残す台帳の見つけ方) は [`engine`] に置く。
//!
//! - [`Day`]: 見本の会話 `tests/bench/day-v0.5.toml` (時刻どおりに書くための絶対時刻と、ファイルの SHA-256)。
//! - [`Ops`]: 操作の注入の列 `tests/bench/day-v0.5-ops.toml` (splitmix64 と十分位の補間で生成し直して一致を
//!   確かめ、`count` より先も同じ種で続ける)。注入の回は [`OPS_SEEDS`] 個の種で流す ([`Ops::for_seed`])。
//! - [`pool`]・[`judge`]: 注入の回の行を合計し、起点と比べる。種の欠けた記録と、古い形 (種 1 つ) の起点は断る。
//! - [`Counter`]・[`Counting`]: `LlmClient` を包んで数える。chat の要求 (応答と memory の役割) の数・`usage` と
//!   `timings` のトークン数・要求ごとの壁時計の時間・要求が飛んでいる時間 (注入の時計)・止めた要求と、そのうち
//!   出力を台帳 (`partial`) に残したもの。埋め込み・リランク・`/tokenize` は別に数える (BM-108 の数には入れない)。
//!
//! **止めた・捨てた・`partial` の見分け方** (09 §5.1 の「数えるもの」):
//! - 止めた要求: 操作を注入した時に飛んでいて、`Done` を受け取らずに終わった (落とされた・誤りで終わった) 要求。
//! - `partial` を残した: 注入の直前に、エンジンの口 ([`Counter::observe`]。v0.5 は区切りの台帳のうち `partial` と
//!   `complete` の集合) を読んでおき、止めた後に次の要求を出す時 (無ければ流し終えた時) にもう一度読む。増えた
//!   台帳の数だけ (止めた要求の数を上限に)、止めた要求が出力を残したと数える。区切りの呼び出しは 1 つずつ出すので、
//!   注入から次の要求までに書かれる台帳は、止めた要求の台帳 (止めたときは `partial`。出力の全体が読めれば
//!   `complete`、04 §5.2.1 の「止められたとき」「状態の決め方」) だけ。前の `partial` の方が要素が多くて新しい
//!   `partial` を書かなかったときは増えないので、捨てたに数える (要素を 1 つも残していないため)。区切りを分けた
//!   呼び出しで、止めた要求ではなく前の要求の要素だけが残ったときも残したに数える (分けた呼び出しは稀なので、
//!   この差は受け入れる)。
//! - 捨てた: 止めた要求のうち、`partial` を残さなかったもの。旧エンジン (ノート・抽出・訂正の検証) は止めたら
//!   手順の future を落として結果を書かない (`partial` が無い) ので、止めた要求はすべて捨てたに数える。
//! - 生成トークン: `Done` の `usage.completion_tokens` (llama-server の `timings.predicted_n` と同じ数)。`Done` の
//!   無い要求 (止めた・切れた) は、受け取った断片 (本文と思考) の数で見積もる (llama-server は 1 トークンずつ
//!   送る)。入力のトークンは `timings.prompt_n` (処理した数。無ければ `usage.prompt_tokens`)。
//!
//! **思考の列** (v0.6、09 §5.1 の「v0.6 の足し」、06 §6.1 の「裏の処理の数え方」): 思考の断片は本文の断片と別に
//! 数える (`reasoning_deltas`)。思考の時間 (`reasoning_ms`: 要求ごとの、最初の思考の断片から最初の本文の断片 (無ければ
//! 要求の終わり) まで)、思考で上限を使い切った要求の数 (`thinking_exhausted`: 本文が空で `finish_reason` が `length`
//! で、思考の断片があった)、要求に付けた思考の予算 (`thinking_budget`: `thinking_budget_tokens` の値と、付けた要求の
//! 数) も残す。どれも記録だけで、判定には使わない。

#![allow(
    dead_code,
    reason = "the live run and the fake-server tests use different parts"
)]

pub mod engine;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use evorag_llm::{
    BoxFuture, ChatEvent, ChatRequest, ChatStream, LlmClient, LlmError, ServerInfo, SlotState,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// 見本の会話 (ワークスペースの根からの相対)。
pub const DAY_FILE: &str = "tests/bench/day-v0.5.toml";
/// 操作の注入の列 (ワークスペースの根からの相対)。
pub const OPS_FILE: &str = "tests/bench/day-v0.5-ops.toml";
/// 起点の記録の既定の場所 (ワークスペースの根からの相対、09 §5.1 の「比べるもの」)。
pub const BASELINE_FILE: &str = "docs/perf/0.5.0/baseline/BM-108.json";
/// 注入の回の数。k 回目 (0 から) の種は `seed + k` (09 §5.1。計測の前に決めた値で、結果を見て変えない)。
pub const OPS_SEEDS: usize = 10;
/// 記録の行の `mode`: 止めずに流した回・注入の回 (種ごと)・注入の回の合計。
pub const MODE_UNINTERRUPTED: &str = "uninterrupted";
pub const MODE_OPS: &str = "ops";
pub const MODE_POOLED: &str = "ops_pooled";
/// 判定 (AC-NFR-108-1): 生成トークンは起点の 1/2 以下、捨てた ÷ 始めたは 10% 以下。
pub const MAX_GENERATED_RATIO: f64 = 0.5;
pub const MAX_DISCARD_RATE: f64 = 0.10;
/// 時間の目標 (記録だけ): chat のモデルで起点の 1/2 以下、速い memory のモデルで 1/3 以下。
pub const TIME_TARGET_CHAT: f64 = 0.5;
pub const TIME_TARGET_MEMORY: f64 = 1.0 / 3.0;

/// 道具の版の印: エンジンに依らない部品 (このファイルと走らせる側の `live_background.rs`) の SHA-256。起点と
/// 新しい版で同じ道具を当てたことを確かめられるように (エンジンの口 `engine.rs` は含めない。09 §5.1 の「判定」)。
pub fn tool_sha256() -> String {
    let mut h = Sha256::new();
    h.update(include_str!("mod.rs").as_bytes());
    h.update(include_str!("../live_background.rs").as_bytes());
    hex(&h.finalize())
}

/// ワークスペースの根 (実行時の `CARGO_MANIFEST_DIR` を先に使う)。
pub fn workspace_root() -> PathBuf {
    std::env::var_os("CARGO_MANIFEST_DIR")
        .map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")), PathBuf::from)
        .join("../..")
}

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        write!(s, "{b:02x}").expect("writing to a String");
        s
    })
}

// ---------------------------------------------------------------------------------------------------------------
// 見本の会話
// ---------------------------------------------------------------------------------------------------------------

/// 見本の 1 つのターン。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Turn {
    /// 書く時刻 (UTC のミリ秒)。
    pub at_ms: i64,
    pub user: bool,
    pub text: String,
}

/// 見本の 1 つのセッション。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    pub title: String,
    /// セッションを作る時刻 (UTC のミリ秒)。
    pub start_ms: i64,
    pub turns: Vec<Turn>,
}

/// 見本の会話 (`day-v0.5.toml` の書式)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Day {
    pub version: i64,
    /// 発話のターンに記録する UTC からのずれ (分)。
    pub tz_minutes: i32,
    pub sessions: Vec<Session>,
    /// ファイルの中身の SHA-256 (16 進)。
    pub sha256: String,
}

impl Day {
    /// 書式を読む。ターンは利用者から始めて交互であること。
    pub fn parse(text: &str) -> Result<Self, String> {
        let v: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
        let version = v
            .get("version")
            .and_then(toml::Value::as_integer)
            .ok_or("version")?;
        let tz_minutes = v
            .get("tz")
            .and_then(toml::Value::as_str)
            .and_then(parse_offset)
            .ok_or("tz")?;
        let mut sessions = Vec::new();
        for s in v
            .get("session")
            .and_then(toml::Value::as_array)
            .ok_or("session")?
        {
            let field = |k: &str| {
                s.get(k)
                    .and_then(toml::Value::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| format!("session.{k}"))
            };
            let id = field("id")?;
            let start_ms = parse_time(&field("start")?).ok_or_else(|| format!("{id}: start"))?;
            let mut at = start_ms;
            let mut turns = Vec::new();
            for (i, t) in s
                .get("turns")
                .and_then(toml::Value::as_array)
                .ok_or_else(|| format!("{id}: turns"))?
                .iter()
                .enumerate()
            {
                let dt = t
                    .get("dt")
                    .and_then(toml::Value::as_integer)
                    .ok_or_else(|| format!("{id}[{i}]: dt"))?;
                let role = t
                    .get("role")
                    .and_then(toml::Value::as_str)
                    .ok_or_else(|| format!("{id}[{i}]: role"))?;
                let text = t
                    .get("text")
                    .and_then(toml::Value::as_str)
                    .ok_or_else(|| format!("{id}[{i}]: text"))?;
                let user = match role {
                    "user" => true,
                    "assistant" => false,
                    _ => return Err(format!("{id}[{i}]: role {role}")),
                };
                if user != (i % 2 == 0) {
                    return Err(format!("{id}[{i}]: turns must alternate from the user"));
                }
                at += dt * 1000;
                turns.push(Turn {
                    at_ms: at,
                    user,
                    text: text.to_owned(),
                });
            }
            sessions.push(Session {
                id,
                title: field("title")?,
                start_ms,
                turns,
            });
        }
        Ok(Self {
            version,
            tz_minutes,
            sessions,
            sha256: hex(&Sha256::digest(text.as_bytes())),
        })
    }

    /// ワークスペースの根からの相対の `file` を読む。
    ///
    /// # Panics
    ///
    /// 読めない・書式が違うとき。
    pub fn load(file: &str) -> Self {
        let path = workspace_root().join(file);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        Self::parse(&text).unwrap_or_else(|e| panic!("{file}: {e}"))
    }

    /// 利用者の発話の数。
    pub fn user_turns(&self) -> usize {
        self.sessions
            .iter()
            .flat_map(|s| &s.turns)
            .filter(|t| t.user)
            .count()
    }

    /// 記録に書く見本の情報 (本文は書かない)。
    pub fn record(&self, file: &str) -> Value {
        json!({
            "file": file,
            "version": self.version,
            "sha256": self.sha256,
            "sessions": self.sessions.len(),
            "user_turns": self.user_turns(),
        })
    }
}

/// `+09:00`・`-05:30`・`Z` を分にする。
fn parse_offset(s: &str) -> Option<i32> {
    if s == "Z" {
        return Some(0);
    }
    let sign = match s.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let (h, m) = s[1..].split_once(':')?;
    Some(sign * (h.parse::<i32>().ok()? * 60 + m.parse::<i32>().ok()?))
}

/// RFC 3339 の時刻 (`2026-06-10T07:40:00+09:00`。秒の小数は持たない) を UTC のミリ秒にする。
pub fn parse_time(s: &str) -> Option<i64> {
    let (date, rest) = s.split_once('T')?;
    let (clock, offset) = match rest.strip_suffix('Z') {
        Some(c) => (c, 0),
        None => {
            let i = rest.rfind(['+', '-'])?;
            (&rest[..i], parse_offset(&rest[i..])?)
        }
    };
    let num = |p: Option<&str>| p.and_then(|x| x.parse::<i64>().ok());
    let mut d = date.split('-');
    let (y, mo, da) = (num(d.next())?, num(d.next())?, num(d.next())?);
    let mut c = clock.split(':');
    let (h, mi, se) = (num(c.next())?, num(c.next())?, num(c.next())?);
    let days = days_from_civil(y, mo, da);
    Some((days * 86_400 + h * 3600 + mi * 60 + se - i64::from(offset) * 60) * 1000)
}

/// 1970-01-01 からの日数 (先発グレゴリオ暦)。
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// ---------------------------------------------------------------------------------------------------------------
// 操作の注入の列
// ---------------------------------------------------------------------------------------------------------------

/// 操作の注入の列 (`day-v0.5-ops.toml`)。`run_ms[k]` は、k 回目の注入までに裏の要求が飛んでいる時間 (前の注入から)。
#[derive(Debug, Clone, PartialEq)]
pub struct Ops {
    pub seed: u64,
    /// 注入の回の数 (ファイルの `seeds`。[`OPS_SEEDS`] と同じであることを [`Self::check`] で確かめる)。
    pub seeds: usize,
    pub count: usize,
    pub quantiles_ms: Vec<u64>,
    pub provisional: bool,
    /// ファイルに書いた列 (生成し直して一致を確かめる)。
    pub listed: Vec<u64>,
    pub sha256: String,
    /// 試験のため: 列の値をこの数で割る (偽のサーバの短い要求で注入を起こす)。本番は 1。
    divisor: u64,
    /// 試験のため: 生成せず、`listed` だけを使う (使い切ったら注入しない)。
    fixed: bool,
}

impl Ops {
    /// 書式を読む (生成し直した列との一致は [`Self::check`] で確かめる)。
    pub fn parse(text: &str) -> Result<Self, String> {
        let v: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
        let int = |k: &str| {
            v.get(k)
                .and_then(toml::Value::as_integer)
                .and_then(|i| u64::try_from(i).ok())
                .ok_or_else(|| k.to_owned())
        };
        let list = |k: &str| -> Result<Vec<u64>, String> {
            v.get(k)
                .and_then(toml::Value::as_array)
                .ok_or_else(|| k.to_owned())?
                .iter()
                .map(|x| {
                    x.as_integer()
                        .and_then(|i| u64::try_from(i).ok())
                        .ok_or_else(|| k.to_owned())
                })
                .collect()
        };
        let quantiles_ms = list("quantiles_ms")?;
        if quantiles_ms.len() != 11 || quantiles_ms.windows(2).any(|w| w[0] > w[1]) {
            return Err("quantiles_ms must be 11 non-decreasing values".into());
        }
        Ok(Self {
            seed: int("seed")?,
            seeds: usize::try_from(int("seeds")?).map_err(|e| e.to_string())?,
            count: usize::try_from(int("count")?).map_err(|e| e.to_string())?,
            quantiles_ms,
            provisional: v
                .get("provisional")
                .and_then(toml::Value::as_bool)
                .unwrap_or(false),
            listed: list("run_ms")?,
            sha256: hex(&Sha256::digest(text.as_bytes())),
            divisor: 1,
            fixed: false,
        })
    }

    /// ワークスペースの根からの相対の `file` を読み、生成し直した列と一致することを確かめる。
    ///
    /// # Panics
    ///
    /// 読めない・書式が違う・列が生成し直したものと違うとき。
    pub fn load(file: &str) -> Self {
        let path = workspace_root().join(file);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let ops = Self::parse(&text).unwrap_or_else(|e| panic!("{file}: {e}"));
        ops.check().unwrap_or_else(|e| panic!("{file}: {e}"));
        ops
    }

    /// 試験のため: 決まった列 (ミリ秒)。使い切ったら注入しない。
    pub fn fixed(run_ms: Vec<u64>) -> Self {
        Self {
            seed: 0,
            seeds: OPS_SEEDS,
            count: run_ms.len(),
            quantiles_ms: Vec::new(),
            provisional: true,
            listed: run_ms,
            sha256: String::new(),
            divisor: 1,
            fixed: true,
        }
    }

    /// 試験のため: 列の値を `divisor` で割る。
    #[must_use]
    pub fn scaled(mut self, divisor: u64) -> Self {
        self.divisor = divisor.max(1);
        self
    }

    /// k 回目 (0 から) の注入の回の列: 種 `seed + k` から、同じ手順と同じ十分位で生成する (k = 0 はファイルの列の
    /// まま)。決まった列 ([`Self::fixed`]) は、種だけを替えて同じ列を使う。
    #[must_use]
    pub fn for_seed(&self, k: usize) -> Self {
        let mut ops = self.clone();
        ops.seed += k as u64;
        if k > 0 && !self.fixed {
            ops.listed = generate(ops.seed, &ops.quantiles_ms, ops.count);
        }
        ops
    }

    /// ファイルの列 (`run_ms`) が、種と十分位から生成し直した `count` 個と同じで、回の数が決めた数か。
    pub fn check(&self) -> Result<(), String> {
        if self.seeds != OPS_SEEDS {
            return Err(format!(
                "seeds is {} but BM-108 runs {OPS_SEEDS} injection seeds (09 §5.1)",
                self.seeds
            ));
        }
        let again = generate(self.seed, &self.quantiles_ms, self.count);
        if self.listed.len() != self.count {
            return Err(format!(
                "run_ms has {} values, count is {}",
                self.listed.len(),
                self.count
            ));
        }
        match again.iter().zip(&self.listed).position(|(a, b)| a != b) {
            Some(i) => Err(format!(
                "run_ms[{i}] is {} but the generator gives {}",
                self.listed[i], again[i]
            )),
            None => Ok(()),
        }
    }

    /// k 回目 (0 から) の注入までの、要求が飛んでいる時間。`count` より先も同じ種で生成する。決まった列を使い切ったら
    /// `None` (もう注入しない)。
    pub fn run_length(&self, k: usize) -> Option<Duration> {
        let ms = if self.fixed {
            *self.listed.get(k)?
        } else if let Some(v) = self.listed.get(k) {
            *v
        } else {
            *generate(self.seed, &self.quantiles_ms, k + 1).last()?
        };
        Some(Duration::from_millis(ms / self.divisor))
    }

    /// 記録に書く列の情報 (09 §5.1 の「記録」: 種と十分位)。
    pub fn record(&self, file: &str) -> Value {
        json!({
            "file": file,
            "sha256": self.sha256,
            "seed": self.seed,
            "seeds": self.seeds,
            "count": self.count,
            "quantiles_ms": self.quantiles_ms,
            "provisional": self.provisional,
        })
    }
}

/// splitmix64 の次の値 (`day-v0.5-ops.toml` の冒頭の手順 1)。
fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// 値の上位 32 ビットから、十分位の間を線形に補って 1 つ引く (手順 2。どの積も 2^64 を超えない)。
fn draw(value: u64, q: &[u64]) -> u64 {
    let x = value >> 32;
    let pos = x * 10;
    let k = usize::try_from(pos >> 32).expect("0..=9");
    let frac = pos & 0xFFFF_FFFF;
    q[k] + (((q[k + 1] - q[k]) * frac) >> 32)
}

/// 種 `seed` と十分位 `q` から `n` 個の列を作る。
pub fn generate(seed: u64, q: &[u64], n: usize) -> Vec<u64> {
    let mut state = seed;
    (0..n).map(|_| draw(splitmix64(&mut state), q)).collect()
}

// ---------------------------------------------------------------------------------------------------------------
// 数える包み
// ---------------------------------------------------------------------------------------------------------------

/// 1 つの chat の要求の終わり方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Running,
    /// `Done` を受け取った。
    Done,
    /// 始まる前か途中で誤りが返った。
    Error,
    /// `Done` の前に落とされた (接続を閉じた)。
    Dropped,
}

/// 1 つの chat の要求の記録 (本文は持たない)。
#[derive(Debug, Clone)]
struct Call {
    role: &'static str,
    start: Instant,
    end: Option<Instant>,
    outcome: Outcome,
    /// 飛んでいる間に操作を注入した。
    interrupted: bool,
    prompt_tokens: u64,
    processed: Option<u64>,
    completion_tokens: Option<u64>,
    /// 受け取った本文の断片の数。
    events: u64,
    /// 受け取った思考の断片の数。
    reasoning: u64,
    /// 最初の思考の断片と、最初の本文の断片を受け取った時。
    reasoning_first: Option<Instant>,
    text_first: Option<Instant>,
    /// 本文が空のまま `length` で終わり、思考の断片があった (思考で上限を使い切った)。
    thinking_exhausted: bool,
    /// 要求に付いていた思考の予算 (`thinking_budget_tokens`)。
    thinking_budget: Option<u64>,
}

/// 思考の予算を要求に付ける項目の名前 (llama-server。エンジンに依らないよう、ここに書く)。
const THINKING_BUDGET_KEY: &str = "thinking_budget_tokens";

/// 止めた要求の出力を残す台帳の集合を読む口 (エンジンの口。記録の ID を返す)。
type Observer = Box<dyn Fn() -> BTreeSet<String> + Send + Sync>;

#[derive(Debug, Default)]
struct State {
    calls: Vec<Call>,
    in_flight: usize,
    /// 要求が飛んでいた時間の和 (閉じた分) と、今の飛んでいる時間の始まり。
    busy: Duration,
    busy_since: Option<Instant>,
    /// 前の注入の時の飛んでいた時間。
    mark: Duration,
    injections: usize,
    /// 注入の直前に読んだ、出力を残す台帳の集合 (止めた後の読み直しを待っている間だけ)。
    before: Option<BTreeSet<String>>,
    /// 前の読み直しの後に終わった、止めた要求の数。
    stopped_unresolved: usize,
    kept: usize,
    embed_calls: usize,
    embed_inputs: usize,
    embed_time: Duration,
    rerank_calls: usize,
    tokenize_calls: usize,
}

/// 数える側 (1 回の流しに 1 つ)。包み ([`Counting`]) が共有する。
#[derive(Default)]
pub struct Counter {
    state: Mutex<State>,
    observer: Mutex<Option<Observer>>,
}

impl Counter {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 止めた要求の出力を残す台帳 (v0.5 は `partial` と `complete`) の集合を読む口を置く (コアを開いた後に。コアを
    /// 閉じる前に [`Self::detach`] で外す)。
    pub fn observe(&self, f: Observer) {
        *self.observer.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    }

    /// 口を外す (包みがコアを持ち続けないように)。読み直しを待っていれば、先に済ませる。
    pub fn detach(&self) {
        self.resolve();
        *self.observer.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn observed(&self) -> BTreeSet<String> {
        self.observer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map_or_else(BTreeSet::new, |f| f())
    }

    /// 前の注入の後に要求が飛んでいた時間。
    pub fn busy_since_mark(&self) -> Duration {
        let s = self.lock();
        busy_now(&s).saturating_sub(s.mark)
    }

    /// 操作を注入する: 飛んでいる要求に印を付け、出力を残す台帳の集合を読んでから `touch` を呼ぶ (読む前に止めると、
    /// 止めた要求の `partial` が読む前に書かれうるため)。
    pub fn inject(&self, touch: impl FnOnce()) {
        let need_before = {
            let mut s = self.lock();
            let mut any = false;
            for c in s.calls.iter_mut().filter(|c| c.outcome == Outcome::Running) {
                c.interrupted = true;
                any = true;
            }
            any && s.before.is_none()
        };
        if need_before {
            let before = self.observed();
            let mut s = self.lock();
            if s.before.is_none() {
                s.before = Some(before);
                // 前の読み直しの後に遅れて終わった止めた要求は、捨てたに数える (残したかを確かめられないため)。
                s.stopped_unresolved = 0;
            }
        }
        touch();
        let mut s = self.lock();
        s.mark = busy_now(&s);
        s.injections += 1;
    }

    /// 止めた後の読み直し: 注入の前より増えた台帳の数だけ (止めた要求の数まで) 出力を残したと数える。
    /// 次の要求を出す時と、流し終えた時に呼ぶ。
    pub fn resolve(&self) {
        let Some(before) = self.lock().before.take() else {
            return;
        };
        let after = self.observed();
        let added = after.difference(&before).count();
        let mut s = self.lock();
        let kept = added.min(s.stopped_unresolved);
        s.kept += kept;
        s.stopped_unresolved = 0;
    }

    fn begin(self: &Arc<Self>, role: &'static str, thinking_budget: Option<u64>) -> Guard {
        let now = Instant::now();
        let mut s = self.lock();
        if s.in_flight == 0 {
            s.busy_since = Some(now);
        }
        s.in_flight += 1;
        s.calls.push(Call {
            role,
            start: now,
            end: None,
            outcome: Outcome::Running,
            interrupted: false,
            prompt_tokens: 0,
            processed: None,
            completion_tokens: None,
            events: 0,
            reasoning: 0,
            reasoning_first: None,
            text_first: None,
            thinking_exhausted: false,
            thinking_budget,
        });
        Guard {
            counter: self.clone(),
            index: s.calls.len() - 1,
        }
    }

    /// 要求 `i` が終わった (1 回だけ数える)。
    fn finish(&self, i: usize, outcome: Outcome) {
        let now = Instant::now();
        let mut s = self.lock();
        if s.calls[i].outcome != Outcome::Running {
            return;
        }
        s.calls[i].outcome = outcome;
        s.calls[i].end = Some(now);
        if s.calls[i].interrupted && outcome != Outcome::Done {
            s.stopped_unresolved += 1;
        }
        s.in_flight -= 1;
        if s.in_flight == 0
            && let Some(since) = s.busy_since.take()
        {
            s.busy += now - since;
        }
    }

    /// 数えたもの (流し終えて [`Self::detach`] した後に)。
    pub fn summary(&self) -> Summary {
        let s = self.lock();
        let mut out = Summary {
            injections: s.injections,
            embed_calls: s.embed_calls,
            embed_inputs: s.embed_inputs,
            embed_ms: millis(s.embed_time),
            rerank_calls: s.rerank_calls,
            tokenize_calls: s.tokenize_calls,
            busy_ms: millis(busy_now(&s)),
            ..Summary::default()
        };
        let mut llm = Duration::ZERO;
        let mut llm_reasoning = Duration::ZERO;
        for c in &s.calls {
            out.calls += 1;
            *out.calls_by_role.entry(c.role).or_default() += 1;
            let stopped = c.interrupted && c.outcome != Outcome::Done;
            match c.outcome {
                Outcome::Done => out.completed += 1,
                _ if stopped => out.stopped += 1,
                Outcome::Error => out.errors += 1,
                Outcome::Dropped | Outcome::Running => out.dropped_other += 1,
            }
            out.prompt_tokens += c.prompt_tokens;
            out.processed_tokens += c.processed.unwrap_or(c.prompt_tokens);
            out.reasoning_deltas += c.reasoning;
            if let Some(first) = c.reasoning_first {
                // 思考の時間: 最初の本文の断片まで (無ければ要求の終わりまで。終わっていなければ数えない)。
                if let Some(until) = c.text_first.or(c.end) {
                    llm_reasoning += until.saturating_duration_since(first);
                }
            }
            out.thinking_exhausted += usize::from(c.thinking_exhausted);
            if let Some(b) = c.thinking_budget {
                out.thinking_budget_calls += 1;
                out.thinking_budget = out.thinking_budget.max(Some(b));
            }
            let generated = match (c.outcome, c.completion_tokens) {
                (Outcome::Done, Some(n)) => n,
                _ => {
                    out.estimated_calls += 1;
                    c.events + c.reasoning
                }
            };
            out.generated_tokens += generated;
            *out.generated_by_role.entry(c.role).or_default() += generated;
            if let Some(end) = c.end {
                llm += end - c.start;
            }
        }
        out.llm_ms = millis(llm);
        out.reasoning_ms = millis(llm_reasoning);
        out.kept_partial = s.kept.min(out.stopped);
        out.discarded = out.stopped - out.kept_partial;
        out
    }
}

fn busy_now(s: &State) -> Duration {
    s.busy + s.busy_since.map_or(Duration::ZERO, |t| t.elapsed())
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// 飛んでいる要求の印。落とすと (`Done` の前なら) 落とされたと数える。
struct Guard {
    counter: Arc<Counter>,
    index: usize,
}

impl Guard {
    fn update(&self, f: impl FnOnce(&mut Call)) {
        f(&mut self.counter.lock().calls[self.index]);
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.counter.finish(self.index, Outcome::Dropped);
    }
}

struct CountingStream {
    inner: Box<dyn ChatStream>,
    guard: Guard,
}

impl ChatStream for CountingStream {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<ChatEvent, LlmError>>> {
        Box::pin(async move {
            let ev = self.inner.next().await;
            match &ev {
                Some(Ok(ChatEvent::Delta(_))) => {
                    let now = Instant::now();
                    self.guard.update(|c| {
                        c.events += 1;
                        c.text_first.get_or_insert(now);
                    });
                }
                Some(Ok(ChatEvent::Reasoning(_))) => {
                    let now = Instant::now();
                    self.guard.update(|c| {
                        c.reasoning += 1;
                        c.reasoning_first.get_or_insert(now);
                    });
                }
                Some(Ok(ChatEvent::Done {
                    usage,
                    finish_reason,
                })) => {
                    let usage = *usage;
                    let length = finish_reason.as_deref() == Some("length");
                    self.guard.update(|c| {
                        c.thinking_exhausted = length && c.events == 0 && c.reasoning > 0;
                        if let Some(u) = usage {
                            c.prompt_tokens = u.prompt_tokens;
                            c.processed = u.processed;
                            c.completion_tokens = Some(u.completion_tokens);
                        }
                    });
                    self.guard.counter.finish(self.guard.index, Outcome::Done);
                }
                Some(Err(_)) => self.guard.counter.finish(self.guard.index, Outcome::Error),
                None => {}
            }
            ev
        })
    }
}

/// 数える `LlmClient` の包み。chat の要求は `role` で数え、埋め込み・リランク・`/tokenize` は別に数える。ほかは
/// そのまま渡す。
pub struct Counting {
    inner: Arc<dyn LlmClient>,
    role: &'static str,
    counter: Arc<Counter>,
}

impl Counting {
    pub fn wrap(
        inner: Arc<dyn LlmClient>,
        role: &'static str,
        counter: &Arc<Counter>,
    ) -> Arc<dyn LlmClient> {
        Arc::new(Self {
            inner,
            role,
            counter: counter.clone(),
        })
    }
}

impl LlmClient for Counting {
    fn health(&self) -> BoxFuture<'_, Result<(), LlmError>> {
        self.inner.health()
    }

    fn server_info(&self) -> BoxFuture<'_, Result<ServerInfo, LlmError>> {
        self.inner.server_info()
    }

    fn count_tokens<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<usize, LlmError>> {
        self.counter.lock().tokenize_calls += 1;
        self.inner.count_tokens(text)
    }

    fn chat(&self, req: ChatRequest) -> BoxFuture<'_, Result<Box<dyn ChatStream>, LlmError>> {
        Box::pin(async move {
            // 止めた後の次の要求の前に、止めた要求が出力を残したかを読み直す。
            self.counter.resolve();
            let budget = req.extra.get(THINKING_BUDGET_KEY).and_then(Value::as_u64);
            let guard = self.counter.begin(self.role, budget);
            match self.inner.chat(req).await {
                Ok(inner) => Ok(Box::new(CountingStream { inner, guard }) as Box<dyn ChatStream>),
                Err(e) => {
                    self.counter.finish(guard.index, Outcome::Error);
                    Err(e)
                }
            }
        })
    }

    fn embed<'a>(&'a self, inputs: &'a [String]) -> BoxFuture<'a, Result<Vec<Vec<f32>>, LlmError>> {
        Box::pin(async move {
            let t = Instant::now();
            let r = self.inner.embed(inputs).await;
            let mut s = self.counter.lock();
            s.embed_calls += 1;
            s.embed_inputs += inputs.len();
            s.embed_time += t.elapsed();
            r
        })
    }

    fn rerank<'a>(
        &'a self,
        query: &'a str,
        documents: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<f32>, LlmError>> {
        self.counter.lock().rerank_calls += 1;
        self.inner.rerank(query, documents)
    }

    fn slots(&self) -> BoxFuture<'_, Result<Vec<SlotState>, LlmError>> {
        self.inner.slots()
    }

    fn is_loopback(&self) -> bool {
        self.inner.is_loopback()
    }

    fn erase_slot(&self, id: u32) -> BoxFuture<'_, Result<(), LlmError>> {
        self.inner.erase_slot(id)
    }
}

/// 1 回の流しで数えたもの (09 §5.1 の「数えるもの」)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    /// 始めた chat の要求 (裏の LLM の呼び出し。応答と memory の役割)。
    pub calls: usize,
    pub calls_by_role: BTreeMap<&'static str, usize>,
    /// `Done` まで受け取った。
    pub completed: usize,
    /// 操作で止めた (注入の時に飛んでいて、`Done` を受け取らずに終わった)。
    pub stopped: usize,
    /// 止めたうち、出力を台帳に残した (`partial`。出力の全体が読めたときは `complete`)。
    pub kept_partial: usize,
    /// 止めたうち、出力を捨てた (`stopped - kept_partial`)。
    pub discarded: usize,
    /// 注入と関係なく `Done` の前に落とされた。
    pub dropped_other: usize,
    /// 注入と関係なく誤りで終わった。
    pub errors: usize,
    /// `usage.prompt_tokens` の和。
    pub prompt_tokens: u64,
    /// `timings.prompt_n` (処理した入力のトークン。無ければ `prompt_tokens`) の和。
    pub processed_tokens: u64,
    /// 生成トークンの和 (`Done` の無い要求は受け取った断片の数で見積もる)。
    pub generated_tokens: u64,
    pub generated_by_role: BTreeMap<&'static str, u64>,
    /// 生成トークンを見積もった要求の数。
    pub estimated_calls: usize,
    /// 思考の断片の数の和 (生成トークンのうち思考の分の目安。`generated_tokens` にも含まれる)。
    pub reasoning_deltas: u64,
    /// 要求ごとの思考の時間の和 (最初の思考の断片から最初の本文の断片、無ければ要求の終わりまで)。
    pub reasoning_ms: u64,
    /// 思考で上限を使い切った要求の数 (本文が空で `length`、思考の断片があった)。
    pub thinking_exhausted: usize,
    /// 要求に付いていた思考の予算 (`thinking_budget_tokens`。違う値があれば大きい方。付いていなければ `None`)。
    pub thinking_budget: Option<u64>,
    /// 思考の予算が付いていた要求の数。
    pub thinking_budget_calls: usize,
    /// 要求ごとの壁時計の時間の和 (始めてから `Done`・誤り・落とすまで)。
    pub llm_ms: u64,
    /// 要求が 1 つ以上飛んでいた時間 (注入の時計)。
    pub busy_ms: u64,
    pub injections: usize,
    pub embed_calls: usize,
    pub embed_inputs: usize,
    pub embed_ms: u64,
    pub rerank_calls: usize,
    pub tokenize_calls: usize,
}

impl Summary {
    /// 捨てた ÷ 始めた (始めた要求が無ければ 0)。
    pub fn discard_rate(&self) -> f64 {
        if self.calls == 0 {
            0.0
        } else {
            self.discarded as f64 / self.calls as f64
        }
    }

    /// 記録の 1 行 (`runs` の要素。注入の回の `seed` は走らせる側が足す)。
    pub fn record(&self, config: &str, mode: &str, wall_ms: u64, settled: bool) -> Value {
        json!({
            "config": config,
            "mode": mode,
            "settled": settled,
            "calls": self.calls,
            "calls_by_role": self.calls_by_role,
            "completed": self.completed,
            "stopped": self.stopped,
            "kept_partial": self.kept_partial,
            "discarded": self.discarded,
            "discard_rate": self.discard_rate(),
            "dropped_other": self.dropped_other,
            "errors": self.errors,
            "prompt_tokens": self.prompt_tokens,
            "processed_tokens": self.processed_tokens,
            "generated_tokens": self.generated_tokens,
            "generated_by_role": self.generated_by_role,
            "estimated_calls": self.estimated_calls,
            "reasoning_deltas": self.reasoning_deltas,
            "reasoning_ms": self.reasoning_ms,
            "thinking_exhausted": self.thinking_exhausted,
            "thinking_budget": {
                "value": self.thinking_budget,
                "attached_calls": self.thinking_budget_calls,
            },
            "llm_ms": self.llm_ms,
            "busy_ms": self.busy_ms,
            "wall_ms": wall_ms,
            "injections": self.injections,
            "aux": {
                "embed_calls": self.embed_calls,
                "embed_inputs": self.embed_inputs,
                "embed_ms": self.embed_ms,
                "rerank_calls": self.rerank_calls,
                "tokenize_calls": self.tokenize_calls,
            },
        })
    }
}

// ---------------------------------------------------------------------------------------------------------------
// 記録
// ---------------------------------------------------------------------------------------------------------------

/// サーバの情報 (`/props` と `/v1/models`)。model_key は先頭の 12 桁だけ、ファイルと名前は最後の部分だけにする
/// (09 §5.1 の「記録」、09 §8.2 の「固有の情報は記録に書かない」)。
pub async fn server_record(client: &dyn LlmClient) -> Value {
    fn last(path: &str) -> &str {
        path.rsplit(['/', '\\']).next().unwrap_or(path)
    }
    match client.server_info().await {
        Ok(s) => json!({
            "model_file": last(&s.model_path),
            "model_name": last(&s.model_name),
            "model_fp": s.model_key.get(..12).unwrap_or(&s.model_key),
            "build_info": s.build_info,
            "n_ctx": s.n_ctx,
        }),
        Err(e) => json!({ "error": e.to_string() }),
    }
}

/// 構成の鍵 (構成の名前と memory のモデル)。
fn config_key(run: &Value) -> (String, String) {
    let s = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    (s(&run["config"]), s(&run["memory_model_fp"]))
}

fn chat_key() -> (String, String) {
    ("chat".to_owned(), String::new())
}

fn runs_of(record: &Value) -> &[Value] {
    record["runs"].as_array().map_or(&[], Vec::as_slice)
}

/// 今の記録 `current` の行に、前の記録 `previous` (同じ `id`・エンジン・見本・注入の列のもの) の行のうち、`current` が
/// 流していない構成の行を足す (memory の役割のモデルを替えて流し直しても、前の構成の行を失わないため)。流した構成の
/// 行はまとめて置き換える (一部の種だけを差し替えない、09 §5.1)。
pub fn merge_runs(previous: Option<&Value>, current: &Value) -> Vec<Value> {
    let runs = runs_of(current);
    let keys: BTreeSet<_> = runs.iter().map(config_key).collect();
    previous
        .filter(|p| p["id"] == "BM-108" && p["engine"] == current["engine"])
        .filter(|p| same_inputs(p, current).is_ok())
        .map_or(&[][..], runs_of)
        .iter()
        .filter(|r| !keys.contains(&config_key(r)))
        .chain(runs)
        .cloned()
        .collect()
}

/// 記録 `other` が、`current` と同じ見本・同じ注入の列 (種・回の数・十分位)・同じ道具・同じモデルで流したものか。
/// memory の役割のモデルは見ない (起点と違うのが目的なので、09 §5.1)。
fn same_inputs(other: &Value, current: &Value) -> Result<(), String> {
    if other["ops"]["seeds"].is_null() {
        return Err(format!(
            "it is an old single-seed record (no ops.seeds); run it again with this tool \
             ({OPS_SEEDS} injection seeds, 09 §5.1)"
        ));
    }
    for (part, key) in [
        ("ops", "seed"),
        ("ops", "seeds"),
        ("ops", "quantiles_ms"),
        ("sample", "sha256"),
    ] {
        let (a, b) = (&other[part][key], &current[part][key]);
        if a != b {
            return Err(format!("its {part}.{key} is {a}, this run has {b}"));
        }
    }
    let (a, b) = (&other["tool_sha256"], &current["tool_sha256"]);
    if a != b || b.is_null() {
        return Err(format!("its tool_sha256 is {a}, this run has {b}"));
    }
    for role in ["chat", "embed", "rerank"] {
        let (a, b) = (&other["models"][role], &current["models"][role]);
        // 埋め込みとリランカーは、どちらの記録にも無ければよい。
        if role != "chat" && a.is_null() && b.is_null() {
            continue;
        }
        for key in ["model_fp", "build_info", "n_ctx"] {
            let (a, b) = (&a[key], &b[key]);
            // サーバの情報を読めなかった記録 (どちらも null) は、同じと確かめられないので断る。
            if a != b || b.is_null() {
                return Err(format!("its models.{role}.{key} is {a}, this run has {b}"));
            }
        }
    }
    Ok(())
}

/// 合計する欄 (注入の回の行の数えたもの)。
const POOLED_FIELDS: [&str; 15] = [
    "calls",
    "completed",
    "stopped",
    "kept_partial",
    "discarded",
    "dropped_other",
    "errors",
    "prompt_tokens",
    "processed_tokens",
    "generated_tokens",
    "estimated_calls",
    "llm_ms",
    "busy_ms",
    "wall_ms",
    "injections",
];

/// 合計する思考の欄 (v0.6。古い行には無いので、全部の行にあるときだけ合計する)。
const POOLED_REASONING_FIELDS: [&str; 3] =
    ["reasoning_deltas", "reasoning_ms", "thinking_exhausted"];

/// 注入の回の行 `rows` (1 つの構成の、種ごとの行) を合計した行を作る。`ops` は記録の `ops` ([`Ops::record`])。
/// 率は合計どうしの比 (種ごとの率の平均ではない)。
///
/// # Errors
///
/// 種が `seed` から続く [`OPS_SEEDS`] 個とちょうど 1 行ずつ合わない (欠け・重複・別の種) か、数えた欄が無いとき。
pub fn pool(rows: &[&Value], ops: &Value) -> Result<Value, String> {
    let first_seed = ops["seed"].as_u64().ok_or("ops.seed is missing")?;
    let expected: Vec<u64> = (first_seed..).take(OPS_SEEDS).collect();
    let mut rows = rows.to_vec();
    rows.sort_by_key(|r| r["seed"].as_u64());
    let found: Vec<Option<u64>> = rows.iter().map(|r| r["seed"].as_u64()).collect();
    if !found.iter().copied().eq(expected.iter().copied().map(Some)) {
        return Err(format!(
            "the injection runs must have one row for each of the seeds {expected:?} \
             (no seed may be dropped or replaced, 09 §5.1), found {found:?}"
        ));
    }
    let field = |r: &Value, name: &str| {
        r[name]
            .as_u64()
            .ok_or_else(|| format!("seed {}: {name} is missing", r["seed"]))
    };
    let by_seed = rows
        .iter()
        .map(|r| field(r, "injections"))
        .collect::<Result<Vec<u64>, String>>()?;
    let unsettled: Vec<&Value> = rows
        .iter()
        .filter(|r| r["settled"] != true)
        .map(|r| &r["seed"])
        .collect();
    let mut out = json!({
        "mode": MODE_POOLED,
        "seeds": expected,
        "settled": unsettled.is_empty(),
        "unsettled_seeds": unsettled,
        "injections_by_seed": by_seed,
    });
    for name in POOLED_FIELDS {
        let sum: u64 = rows
            .iter()
            .map(|r| field(r, name))
            .sum::<Result<u64, String>>()?;
        out[name] = json!(sum);
    }
    // 思考の列 (v0.6) は記録だけ。欄の無い古い行があれば、その欄は合計しない (項目を足すだけ、09 §5.1)。
    for name in POOLED_REASONING_FIELDS {
        let sums: Option<Vec<u64>> = rows.iter().map(|r| r[name].as_u64()).collect();
        if let Some(v) = sums {
            out[name] = json!(v.iter().sum::<u64>());
        }
    }
    let attached: Option<Vec<u64>> = rows
        .iter()
        .map(|r| r["thinking_budget"]["attached_calls"].as_u64())
        .collect();
    if let Some(v) = attached {
        let value = rows
            .iter()
            .filter_map(|r| r["thinking_budget"]["value"].as_u64())
            .max();
        out["thinking_budget"] = json!({
            "value": value,
            "attached_calls": v.iter().sum::<u64>(),
        });
    }
    out["discard_rate"] = json!(ratio(&out["discarded"], &out["calls"]).unwrap_or(0.0));
    for name in ["config", "date", "memory_model", "memory_model_fp"] {
        out[name] = rows[0][name].clone();
    }
    Ok(out)
}

/// `a / b` (`b` が正の数のときだけ)。
fn ratio(a: &Value, b: &Value) -> Option<f64> {
    match (a.as_f64(), b.as_f64()) {
        (Some(a), Some(b)) if b > 0.0 => Some(a / b),
        _ => None,
    }
}

/// 1 つの構成の、判定に使う行: 止めずに流した回と、注入の回の合計 (種ごとの行から合計し直す)。
fn config_runs(record: &Value, key: &(String, String)) -> Result<[Value; 2], String> {
    let of = |mode: &str| -> Vec<&Value> {
        runs_of(record)
            .iter()
            .filter(|r| config_key(r) == *key && r["mode"] == mode)
            .collect()
    };
    let name = &key.0;
    let [plain] = of(MODE_UNINTERRUPTED)[..] else {
        return Err(format!("{name}: there must be one uninterrupted run"));
    };
    let pooled = pool(&of(MODE_OPS), &record["ops"]).map_err(|e| format!("{name}: {e}"))?;
    Ok([plain.clone(), pooled])
}

/// 起点の記録を読む。`named` は利用者が指した場所 (`EVORAG_BM108_BASELINE`)、`default` は既定の場所。起点のエンジン
/// `engine` を流すとき (`engine_is_baseline`) だけ、起点が無くてよい (`None`)。
///
/// # Errors
///
/// 起点が要るのに、ファイルが無い・読めない・別のエンジンの BM-108 の記録でないとき。起点のエンジンでも、`named` の
/// ファイルを読めないとき。
pub fn load_baseline(
    named: Option<&Path>,
    default: &Path,
    engine: &str,
    engine_is_baseline: bool,
) -> Result<Option<Value>, String> {
    if engine_is_baseline && named.is_none() {
        return Ok(None);
    }
    let path = named.unwrap_or(default);
    let fail = |e: String| format!("the BM-108 baseline {}: {e}", path.display());
    let text = std::fs::read_to_string(path).map_err(|e| fail(e.to_string()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| fail(e.to_string()))?;
    if engine_is_baseline {
        return Ok(None);
    }
    if v["id"] != "BM-108" || v["engine"].is_null() || v["engine"] == engine {
        return Err(fail(format!(
            "it must be a BM-108 record of another engine than {engine} (id {}, engine {})",
            v["id"], v["engine"]
        )));
    }
    Ok(Some(v))
}

/// 流し切れていない行なら、その理由 (`side` は「どちらの記録か」)。
fn unsettled(side: &str, run: &Value) -> Option<String> {
    if run["settled"] == true {
        return None;
    }
    let seeds = match &run["unsettled_seeds"] {
        Value::Null => String::new(),
        s => format!(" (seeds {s})"),
    };
    Some(format!(
        "{side}: {} {} did not settle{seeds}",
        run["config"], run["mode"]
    ))
}

/// 起点の記録 `baseline` を、`current` (見本・注入の列・道具・モデルの情報だけを見る) の起点に使えるか。時間のかかる計測の前にも
/// 確かめる。
///
/// # Errors
///
/// 古い形 (種 1 つ) の記録・見本か注入の列か道具かモデルが違う記録・chat の構成の行が足りない記録のとき。
pub fn check_baseline(baseline: &Value, current: &Value) -> Result<(), String> {
    baseline_runs(baseline, current).map(|_| ())
}

fn baseline_runs(baseline: &Value, current: &Value) -> Result<[Value; 2], String> {
    same_inputs(baseline, current)
        .and_then(|()| config_runs(baseline, &chat_key()))
        .map_err(|e| format!("the BM-108 baseline cannot be used: {e}"))
}

/// 記録 `record` を起点 `baseline` と比べた判定 (AC-NFR-108-1)。chat の構成の、止めずに流した回と注入の回の合計の
/// それぞれで生成トークンを起点の chat の構成と比べ、捨てた率は注入の回の合計で見る。注入の合計が 0 なら、捨てた率は
/// 測れていない (`not_measured`) とし、合格にしない。流し切れていない回が、`record` (memory の構成も) か起点の chat の
/// 構成に 1 つでもあれば合格にしない。時間 (要求の時間の和) は記録だけ (目標: chat で 1/2、memory で 1/3)。
///
/// # Errors
///
/// 起点が使えない ([`check_baseline`]) か、`record` の構成の行 (止めずに流した回と 10 個の種) がそろわないとき。
pub fn judge(record: &Value, baseline: &Value) -> Result<Value, String> {
    let base = baseline_runs(baseline, record)?;
    let mut rows = Vec::new();
    let mut generated_ok = false;
    let mut settled_ok = true;
    let mut discard = "not_measured";
    let mut injections = Value::Null;
    let configs: BTreeSet<_> = runs_of(record).iter().map(config_key).collect();
    for key in configs {
        let ours = config_runs(record, &key)?;
        let is_chat = key == chat_key();
        let target = if is_chat {
            TIME_TARGET_CHAT
        } else {
            TIME_TARGET_MEMORY
        };
        let mut few_tokens = true;
        for (r, b) in ours.iter().zip(&base) {
            let generated = ratio(&r["generated_tokens"], &b["generated_tokens"]);
            let time = ratio(&r["llm_ms"], &b["llm_ms"]);
            few_tokens &= generated.is_some_and(|g| g <= MAX_GENERATED_RATIO);
            let reasons: Vec<String> = [unsettled("this record", r), unsettled("the baseline", b)]
                .into_iter()
                .flatten()
                .collect();
            settled_ok &= reasons.is_empty();
            rows.push(json!({
                "config": r["config"],
                "mode": r["mode"],
                "memory_model_fp": r["memory_model_fp"],
                "settled": r["settled"],
                "baseline_settled": b["settled"],
                "unsettled": reasons,
                "generated_ratio": generated,
                "llm_time_ratio": time,
                "time_target": target,
                "time_target_met": time.map(|t| t <= target),
                "calls": r["calls"],
                "discarded": r["discarded"],
                "discard_rate": r["discard_rate"],
                "injections": r["injections"],
            }));
        }
        if is_chat {
            let [_, pooled] = &ours;
            generated_ok = few_tokens;
            injections = json!({
                "total": pooled["injections"],
                "by_seed": pooled["injections_by_seed"],
            });
            discard = match (
                pooled["injections"].as_u64(),
                ratio(&pooled["discarded"], &pooled["calls"]),
            ) {
                (Some(1..), Some(d)) if d <= MAX_DISCARD_RATE => "ok",
                (Some(1..), Some(_)) => "over",
                _ => "not_measured",
            };
        }
    }
    let discard_ok = discard == "ok";
    Ok(json!({
        "baseline_engine": baseline["engine"],
        "baseline_date": baseline["date"],
        "max_generated_ratio": MAX_GENERATED_RATIO,
        "max_discard_rate": MAX_DISCARD_RATE,
        "rows": rows,
        "injections": injections,
        "generated_ok": generated_ok,
        "discard": discard,
        "discard_ok": discard_ok,
        "settled_ok": settled_ok,
        "passed": generated_ok && discard_ok && settled_ok,
    }))
}

/// JSON のファイルを読む (無い・読めなければ `None`)。
pub fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}
