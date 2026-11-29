//! v0.5 のメモリの回帰ケース (`tests/memory-cases/v0.5/*.toml`、書式は同じ場所の README.md) のうち、コアの経路が要る
//! 事例 (`stage = "M5.4"`) を、コアの命令とイベントで走らせる走らせる側 (09 §3.5.2)。会話はすべて架空 (11 §9.7)。
//!
//! - **種を書く**: ターンの段は、コアを閉じている間に v0.5 の根へ書く (`seed.rs`。時刻は事例の `at`)。台帳の段は、
//!   その区切りの B2 の出力を偽の llama-server (`server.rs`、09 §3.3) に積み、裏の処理を 1 回流して、コアの経路
//!   (区切りを決め、B2 を呼び、書く前の確かめと掃除を通して台帳を書く、04 §2・§4・§5.2.1) で台帳を書かせる。書いた
//!   台帳を事例の名前に結び、区切りの往復が事例の `segment` の段と同じことを確かめる。
//! - **操作**: 忘れるは単位の一覧から行を選び、見本 (`PreviewUnitForget`) の計画のハッシュを添えて実行する
//!   (`ForgetUnit`、04 §7.1)。`derive`・`jobs`・`sleep` は裏の処理を流す。`select` は memory の役割のモデルの記録を
//!   付け替える (06 §3.2)。`quarantine`・`backup` はコアを閉じて書く。
//! - **期待**: README の項目のうち、書いた項目を比べる。比べない項目は [`SKIPPED_FIELDS`] に理由と並べる。
//! - **全件に当てること** (README の「走らせる側が全件に当てること」): 忘れる・private・削除の操作から次の期待までに
//!   B2 の要求が出ないことと、忘れるのある事例は最後に起動し直しても記録が変わらないこと (冪等、04 §7.2) を確かめる。
//!   到着の順を乱した導出は [`SKIPPED_FIELDS`] の `order` を見る。
//!
//! 失敗の文は事例の ID と、違った期待の項目を示す。値は事例のファイルにある文字列のほかは出さない。

#[path = "memory_cases/seed.rs"]
mod seed;
#[path = "memory_cases/server.rs"]
mod server;

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use evorag_core::{Core, CoreConfig, MemoryConfig, PromptLanguage, RootFormat};
use evorag_llm::replay::ReplayClient;
use evorag_llm::{Generation, LlmClient};
use evorag_memory::{
    ChunkBody, DirectiveBody, DirectiveOp, ForgetKey, KIND_CHUNK, KIND_DIRECTIVE, KIND_EMBEDDING,
    KIND_TURN, KIND_UNIT, LedgerBody, TurnBody, UnitBody, UnitState, UnitTense,
};
use evorag_store::KIND_QUARANTINE;
use evorag_store::testutil::TempDir;
use evorag_types::api::{
    Command, Event, FactSubject, ForgetOptions, UnitAspect, UnitList, UnitRef, UnitRow,
};
use evorag_types::{Id, ManualClock, Timestamp, UuidV7Gen};
use serde_json::{Value as Json, json};
use tokio::sync::mpsc::UnboundedReceiver;
use toml::{Table, Value};

use seed::Seed;
use server::{Answer, Server, Shared, finished};

const MIN: i64 = 60_000;

/// 比べない期待の項目と、走らせる側が事例のとおりに流せない所 (事例の ID か `*`, 項目, 理由)。ここに挙げた項目は、
/// 事例に書いてあっても比べない。事例ごとの項目は、仕様か事例を直すまでの印で、直したら消す。
const SKIPPED_FIELDS: &[(&str, &str, &str)] = &[
    (
        "*",
        "scan.lex_index",
        "語彙の索引は項目の語を外から列挙する口が無い (チャンクの ID の有無は `chunks` で見る)",
    ),
    (
        "*",
        "scan.vec_index",
        "ベクトルの索引は数値だけで、文字列を持たない (埋め込みの記録は `embeddings` で見る)",
    ),
    (
        "*",
        "chunks.vec_index",
        "前の改訂の番号のチャンクが前の世代のベクトルの索引に無いことは見ない (語彙の索引と記録だけ)",
    ),
    (
        "*",
        "order",
        "導出の到着の順を乱す口がコアに無い (README の「導出の決定性」も同じ。純粋な走らせる側 \
         `evorag-memory` の derive::cases が見る)",
    ),
    (
        "FG02",
        "ledgers.L2.corrections",
        "訂正の候補の `old` の穴はコアの字句の型では「出身は霧ヶ丘」(04 §6 の「古い値は穴の全体」) で、掃除の 3 \
         (04 §7.2) は範囲の文字列の全体の値の鍵で比べるので当たらない。主題の語句 (04 §6) の後ろの「霧ヶ丘」も比べる \
         かを仕様で決める (`evorag-memory` の apply::scrub の corr_hits)",
    ),
    (
        "FG02",
        "ledgers.L2.corr",
        "上の ledgers.L2.corrections と同じ",
    ),
    (
        "FG02",
        "ledgers.L2.scrubbed",
        "上の ledgers.L2.corrections と同じ (除かれない判定の 1 件の分だけ少ない)",
    ),
    (
        "FG02",
        "seg_keys.S3",
        "掃除した台帳の残った鍵は、次の鍵の同期の手順で索引に入れ直す (04 §7.2 の「索引から除く ID」)。事例は忘れるの \
         直後に期待を置き、`jobs` の段が無い",
    ),
    (
        "FG03",
        "ledger.forced_call",
        "閉じた区切りは選択が変わっても呼び直さず (04 §5.2.1 の `needs_call` の 5)、明示の作り直し (`evorag rebuild \
         --ledgers`) がコアに無い。L1・L2 は、コアが書いた S1 の台帳を型にして走らせる側が書く",
    ),
    (
        "FG03",
        "extra_call.S1",
        "`partial` の L2 は次の機会に毎回呼び直す (04 §5.2.1 の `needs_call` の 2) ので、L3 の段で S1 も呼ばれる。事例に \
         出力が無いので、走らせる側は出力の無い答え (4xx) を返す (`failed` の台帳が 1 つ増える)",
    ),
];

/// 事例 `case` で項目 `field` を比べないか。
fn skipped(case: &str, field: &str) -> bool {
    SKIPPED_FIELDS
        .iter()
        .any(|(c, f, _)| (*c == "*" || *c == case) && *f == field)
}

/// 事例の変種 (台帳の `variant` の既定)。
const VARIANT: &str = "v1";

/// 応答の段 (`send`) の答え (目印の文字列を含まない)。
const REPLY: &str = "承知しました。";

fn cases_dir() -> PathBuf {
    // nextest が写しの中で走らせるとき (CI の no-network) は、実行時の値が写しの場所を指す (ビルド時の値は runner の
    // 作業フォルダを指し、試験の利用者から読めない)。
    std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
        .join("../../tests/memory-cases/v0.5")
}

fn load(file: &str, id: &str) -> Table {
    let text = std::fs::read_to_string(cases_dir().join(file)).expect(file);
    let doc: Table = toml::from_str(&text).expect("parses");
    doc["case"]
        .as_array()
        .expect("cases")
        .iter()
        .filter_map(Value::as_table)
        .find(|c| c.get("id").and_then(Value::as_str) == Some(id))
        .unwrap_or_else(|| panic!("no case {id} in {file}"))
        .clone()
}

fn str_of<'v>(t: &'v Table, k: &str) -> Option<&'v str> {
    t.get(k).and_then(Value::as_str)
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// `2026-04-01T10:00:00Z` を UNIX 時刻のミリ秒に。
fn parse_at(s: &str) -> i64 {
    let n = |r: Range<usize>| -> i64 { s[r].parse().expect("a number") };
    let (y, mo, d) = (n(0..4), n(5..7), n(8..10));
    let (h, mi, sec) = (n(11..13), n(14..16), n(17..19));
    // H. Hinnant の days_from_civil。
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    ((days * 24 + h) * 60 + mi) * 60_000 + sec * 1000
}

/// `"+09:00"` を分に。`"none"` は記録しない。
fn parse_tz(s: &str) -> Option<i32> {
    if s == "none" {
        return None;
    }
    let sign = if s.starts_with('-') { -1 } else { 1 };
    let h: i32 = s[1..3].parse().expect("hours");
    let m: i32 = s[4..6].parse().expect("minutes");
    Some(sign * (h * 60 + m))
}

/// 事例のモデルの名前 (`chat`・`m0`…) のサーバのファイル名と大きさ (大きさを変えると別のモデルになる)。
fn model_file(name: &str) -> (String, u64) {
    if name == "chat" {
        return ("chat.gguf".into(), 2);
    }
    let n: u64 = name.trim_start_matches('m').parse().unwrap_or(50);
    (format!("{name}.gguf"), 10 + n)
}

fn origin(name: &str) -> evorag_memory::ModelOrigin {
    let (file, size) = model_file(name);
    let meta = evorag_llm::ModelMeta {
        n_params: Some(1),
        size: Some(size),
        n_vocab: Some(3),
        n_ctx_train: None,
    };
    evorag_memory::ModelOrigin {
        model_key: evorag_llm::model_key(&format!("/m/{file}"), &meta, &file),
        file_name: file,
        model_name: format!("{name}.gguf"),
        n_params: meta.n_params,
        size: meta.size,
        n_vocab: meta.n_vocab,
        build_info: "b1-test".into(),
    }
}

/// 台帳の候補の要素を wire の形に (長い名前 → `s`・`l`・`e`・`a`・`v`・`m`・`tn`)。
fn wire_unit(v: &Value) -> Json {
    let t = v.as_table().expect("a unit is a table");
    let s = |k: &str, d: &str| str_of(t, k).unwrap_or(d).to_owned();
    json!({
        "s": t["sentence"].as_integer().expect("sentence"),
        "l": s("layer", "world"),
        "e": s("entity", "self"),
        "a": s("aspect", ""),
        "v": s("value", ""),
        "m": s("mood", "fact"),
        "tn": s("tense", "current"),
        "old": s("old", ""),
        "when": s("when", ""),
    })
}

/// 台帳の段の B2 の出力 (JSON の文字列)。
fn b2_output(l: &Table) -> String {
    let list = |k: &str| -> Vec<Json> {
        l.get(k)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|v| serde_json::to_value(v).expect("json"))
                    .collect()
            })
            .unwrap_or_default()
    };
    let units: Vec<Json> = l
        .get("units")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(wire_unit).collect())
        .unwrap_or_default();
    json!({"keys": list("keys"), "units": units, "corrections": list("corrections")}).to_string()
}

/// 台帳の出力の候補を `"<aspect>=<value>"` (主語が `self` でなければ `"<entity>/<aspect>=<value>"`) に。
fn ledger_units(b: &LedgerBody) -> Vec<String> {
    let out = serde_json::to_value(&b.output).expect("json");
    out.get("units")
        .and_then(Json::as_array)
        .map(|a| {
            a.iter()
                .map(|u| {
                    let g = |k: &str| u.get(k).and_then(Json::as_str).unwrap_or("").to_owned();
                    let (e, a, v) = (g("e"), g("a"), g("v"));
                    if e == "self" {
                        format!("{a}={v}")
                    } else {
                        format!("{e}/{a}={v}")
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn ledger_keys(b: &LedgerBody) -> Vec<String> {
    let out = serde_json::to_value(&b.output).expect("json");
    out.get("keys")
        .and_then(Json::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Json::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn ledger_corrections(b: &LedgerBody) -> Vec<i64> {
    let out = serde_json::to_value(&b.output).expect("json");
    out.get("corrections")
        .and_then(Json::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|c| c.get("id").and_then(Json::as_i64))
                .collect()
        })
        .unwrap_or_default()
}

/// 単位の札 (`"<entity>/<aspect>=<value>"`、予定は ` (予定)` を足す)。
fn unit_tag(b: &UnitBody) -> String {
    let planned = if b.tense == UnitTense::Planned {
        " (予定)"
    } else {
        ""
    };
    format!("{}/{}={}{planned}", b.entity, b.aspect, b.value)
}

/// 起動したコア。
struct Live {
    core: Core,
    rx: UnboundedReceiver<Event>,
}

enum Phase {
    Closed,
    Seeding(Seed),
    Up(Live),
}

/// 事例を 1 回 (`modes` の 1 つの型で) 流す状態。
struct Run {
    case: String,
    /// `modes` の事例の今の型 (`redact`・`keep`)。
    mode: Option<&'static str>,
    _dir: TempDir,
    root: PathBuf,
    phase: Phase,
    /// これまでに使った最も新しい時刻 (種・コアの時計。戻さない)。
    now: i64,
    /// 最後に書いたターンの時刻。
    last_turn: i64,
    starts: u64,
    shared: Arc<Shared>,
    embed: ReplayClient,
    /// memory の役割の選択 (`None` は設定しない)、縮退 (memory のサーバが繋がらない)。
    memory: Option<String>,
    memory_down: bool,
    /// ターンの名前 → ID、応答 → 発話。
    names: BTreeMap<String, Id>,
    reply_of: BTreeMap<Id, Id>,
    sessions: BTreeMap<String, Id>,
    /// セッションの名前 → 直前の利用者の発話。
    last_user: BTreeMap<String, Id>,
    segments: BTreeMap<String, Vec<Id>>,
    ledgers: BTreeMap<String, Id>,
    /// 退避の名前 → (場所, 作ったときの DB のファイルの SHA-256)。
    backups: BTreeMap<String, (PathBuf, [u8; 32])>,
    key: Option<ForgetKey>,
    markers: Vec<String>,
    /// 忘れた値 (ジャーナルの指示の行に無いことを確かめる)。
    forgotten: Vec<String>,
    /// 前の期待の時点の要求の数 (chat と B2、埋め込み)。
    seen_requests: usize,
    seen_embeds: usize,
    /// 忘れる・private・削除の操作をした時点の要求の数 (次の期待で、その後に B2 の要求が無いことを確かめる)。
    governed_at: Option<usize>,
    /// 直前の `send` の要求の本文。
    chat_request: Option<String>,
    /// 忘れるの前のチャンクの記録 (ターン, チャンク, 改訂の番号)。
    old_chunks: Vec<(Id, Id, u32)>,
    had_forget: bool,
    problems: Vec<String>,
    seed_no: u64,
}

impl Run {
    fn new(case: &str, mode: Option<&'static str>, markers: Vec<String>) -> Self {
        let dir = TempDir::new(&format!("case-{}", case.to_lowercase()));
        let root = dir.path().to_path_buf();
        let embed = ReplayClient::from_json(
            r#"{
              "props": {"build_info": "b1-test", "model_path": "/m/emb.gguf", "total_slots": 4,
                        "default_generation_settings": {"n_ctx": 8192}},
              "models": {"data": [{"id": "emb", "meta": {"n_params": 5, "size": 9, "n_vocab": 7}}]},
              "embed": {"dim": 32}
            }"#,
        )
        .expect("an embedder");
        Self {
            case: case.to_owned(),
            mode,
            _dir: dir,
            root,
            phase: Phase::Closed,
            now: 0,
            last_turn: 0,
            starts: 0,
            shared: Arc::new(Shared::default()),
            embed,
            memory: None,
            memory_down: false,
            names: BTreeMap::new(),
            reply_of: BTreeMap::new(),
            sessions: BTreeMap::new(),
            last_user: BTreeMap::new(),
            segments: BTreeMap::new(),
            ledgers: BTreeMap::new(),
            backups: BTreeMap::new(),
            key: None,
            markers,
            forgotten: Vec::new(),
            seen_requests: 0,
            seen_embeds: 0,
            governed_at: None,
            chat_request: None,
            old_chunks: Vec::new(),
            had_forget: false,
            problems: Vec::new(),
            seed_no: 0,
        }
    }

    fn fail(&mut self, msg: impl Into<String>) {
        let mode = self.mode.map(|m| format!(" [{m}]")).unwrap_or_default();
        self.problems
            .push(format!("{}{mode}: {}", self.case, msg.into()));
    }

    fn name_of_turn(&self, id: Id) -> String {
        self.names
            .iter()
            .find(|(_, v)| **v == id)
            .map_or_else(|| id.to_string(), |(k, _)| k.clone())
    }

    fn core(&self) -> &Core {
        match &self.phase {
            Phase::Up(l) => &l.core,
            _ => panic!("the core is not running"),
        }
    }

    fn live(&mut self) -> &mut Live {
        match &mut self.phase {
            Phase::Up(l) => l,
            _ => panic!("the core is not running"),
        }
    }

    fn chat_key() -> String {
        origin("chat").model_key
    }

    // ---- コアと種の切り替え ----

    async fn close(&mut self) {
        match std::mem::replace(&mut self.phase, Phase::Closed) {
            Phase::Up(l) => l.core.shutdown().await,
            Phase::Seeding(s) => drop(s),
            Phase::Closed => {}
        }
    }

    /// 種を書く口を開く (コアを閉じる)。
    async fn seed(&mut self) -> &Seed {
        if !matches!(self.phase, Phase::Seeding(_)) {
            self.close().await;
            self.seed_no += 1;
            self.now += 1_000;
            let seed = Seed::open(&self.root, self.now, self.seed_no * 1_000);
            if self.key.is_none() {
                seed.probe("chat", &Self::chat_key());
                self.key = Some(seed.forget_key());
            }
            self.phase = Phase::Seeding(seed);
        }
        match &self.phase {
            Phase::Seeding(s) => s,
            _ => unreachable!(),
        }
    }

    /// コアを起動する (種を閉じる)。時計は最後のターンから区切りが閉じる時間 (04 §2) より後にする。
    async fn up(&mut self) {
        if matches!(self.phase, Phase::Up(_)) {
            return;
        }
        if self.key.is_none() {
            self.seed().await;
        }
        self.close().await;
        self.now = self.now.max(self.last_turn + 11 * MIN) + MIN;
        self.starts += 1;
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(self.now)));
        let mut aux = evorag_llm::RequestExtra::new();
        aux.insert(
            "chat_template_kwargs".into(),
            serde_json::json!({"enable_thinking": false}),
        );
        let memory = MemoryConfig {
            client: self.memory.as_deref().map(|m| {
                let (file, size) = model_file(m);
                Arc::new(Server::new(
                    &file,
                    size,
                    !self.memory_down,
                    self.shared.clone(),
                )) as Arc<dyn LlmClient>
            }),
            request_extra: Default::default(),
        };
        let config = CoreConfig {
            data_root: self.root.clone(),
            root_format: RootFormat::V05,
            config_file: None,
            evorag_version: "0.5.0".into(),
            prompt_language: PromptLanguage::Ja,
            prompt_language_explicit: true,
            generation: Generation::default(),
            request_extra: Default::default(),
            reserve_for_output: None,
            backup_dir: None,
            allow_unsafe_location: false,
            probe: evorag_core::Probe::system(),
            model_name: "test".into(),
            ignored_config: Vec::new(),
            embed: Some(Arc::new(self.embed.clone()) as Arc<dyn LlmClient>),
            rerank: None,
            memory,
            aux_request_extra: aux,
            probe_models: false,
            sleep: evorag_core::SleepConfig::immediate(),
            memory_enabled: true,
            precompute: false,
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::with_seed(clock, 7_000 + self.starts)),
        };
        let chat = Arc::new(Server::new("chat.gguf", 2, true, self.shared.clone()));
        let (core, rx, _) = Core::start(config, chat as Arc<dyn LlmClient>)
            .await
            .expect("start");
        core.hold(true);
        self.phase = Phase::Up(Live { core, rx });
    }

    /// 止めを解き、裏の処理の手順が終わるまで待ってから、また止める。
    async fn background(&mut self) {
        self.up().await;
        let n = self.requests();
        let core = self.core();
        core.hold(false);
        core.settle().await;
        core.settle_background().await;
        core.hold(true);
        core.settle().await;
        self.extra_calls(n);
    }

    /// 要求の記録の `from` より後の、事例に答えの無い要求 (事例に無い区切りの呼び出し) を知らせる。
    fn extra_calls(&mut self, from: usize) {
        let log = self.shared.log();
        for l in log.get(from..).unwrap_or_default() {
            if l.answer.is_some() {
                continue;
            }
            let text: String = l
                .request
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let seg = self
                .segments
                .iter()
                .find(|(_, p)| {
                    self.turn_record(p[0])
                        .is_some_and(|(t, _)| text.contains(t.as_str()))
                })
                .map_or_else(|| "?".to_owned(), |(k, _)| k.clone());
            if !skipped(&self.case, &format!("extra_call.{seg}")) {
                self.fail(format!(
                    "the core made a request the case has no answer for ({seg})"
                ));
            }
        }
    }

    /// 届いているイベントを捨てる。
    fn drain(&mut self) {
        let live = self.live();
        while live.rx.try_recv().is_ok() {}
    }

    async fn event(&mut self, pred: impl Fn(&Event) -> bool) -> Event {
        let live = self.live();
        loop {
            let ev = tokio::time::timeout(std::time::Duration::from_secs(30), live.rx.recv())
                .await
                .expect("an event in time")
                .expect("open");
            if pred(&ev) {
                return ev;
            }
        }
    }

    fn requests(&self) -> usize {
        self.shared.count()
    }

    fn embeds(&self) -> usize {
        self.embed.aux_calls().0
    }

    // ---- 段 ----

    /// 段 1 つを当てる。`next` は次の段 (`sleep` の後の台帳の段は、その段が出力を返して裏の処理を流す)。
    async fn step(&mut self, step: &Table, next: Option<&Table>) {
        if let Some(t) = step.get("turn").and_then(Value::as_table) {
            self.turn(t).await;
        } else if let Some(s) = step.get("segment").and_then(Value::as_table) {
            let name = str_of(s, "name").expect("name").to_owned();
            let pairs = strings(s.get("pairs"))
                .iter()
                .map(|n| self.names[n.as_str()])
                .collect();
            if s.get("closed").and_then(Value::as_bool) == Some(false) {
                self.fail(format!("segment {name}: the runner closes every segment"));
            }
            self.segments.insert(name, pairs);
        } else if let Some(l) = step.get("ledger").and_then(Value::as_table) {
            self.ledger(l).await;
        } else if let Some(op) = step.get("op").and_then(Value::as_table) {
            let ledger_next = next.is_some_and(|n| n.contains_key("ledger"));
            if str_of(op, "kind") == Some("sleep") && ledger_next && !op.contains_key("interrupt") {
                return;
            }
            self.op(op).await;
        } else if let Some(e) = step.get("expect").and_then(Value::as_table) {
            self.expect(e).await;
        } else {
            let keys: Vec<&String> = step.keys().collect();
            self.fail(format!("the runner does not run the step {keys:?}"));
        }
    }

    async fn turn(&mut self, t: &Table) {
        let name = str_of(t, "id").expect("id").to_owned();
        let session = str_of(t, "session").expect("session").to_owned();
        let at = parse_at(str_of(t, "at").expect("at"));
        let text = str_of(t, "text").expect("text").to_owned();
        let tz = parse_tz(str_of(t, "tz").unwrap_or("+09:00"));
        let assistant = str_of(t, "role") == Some("assistant");
        if at <= self.now {
            self.fail(format!("turn {name} is not after the earlier steps"));
        }
        if t.contains_key("long_input") {
            self.fail(format!(
                "turn {name}: the runner does not write `long_input`"
            ));
        }
        let to = if assistant {
            match str_of(t, "reply_to") {
                Some(r) => self.names.get(r).copied(),
                None => self.last_user.get(&session).copied(),
            }
        } else {
            None
        };
        let known = self.sessions.get(&session).copied();
        let seed = self.seed().await;
        seed.clock.set(Timestamp::from_millis(at));
        let sid = known.unwrap_or_else(|| seed.session(&session));
        let id = if assistant {
            let to = to.expect("an assistant turn answers an utterance");
            let id = seed.reply(sid, to, &text, &Self::chat_key());
            self.reply_of.insert(id, to);
            id
        } else {
            let id = seed.utterance(sid, &text, tz);
            self.last_user.insert(session.clone(), id);
            id
        };
        self.sessions.insert(session, sid);
        self.names.insert(name, id);
        self.now = at;
        self.last_turn = at;
    }

    async fn ledger(&mut self, l: &Table) {
        let name = str_of(l, "name").expect("name").to_owned();
        let seg = str_of(l, "seg").expect("seg").to_owned();
        let Some(pairs) = self.segments.get(&seg).cloned() else {
            self.fail(format!("ledger {name}: no segment {seg}"));
            return;
        };
        if l.contains_key("rules") {
            self.fail(format!("ledger {name}: the runner does not write `rules`"));
        }
        let segment = evorag_memory::segment_id(pairs[0]);
        self.up().await;
        let before: BTreeSet<Id> = self
            .core()
            .ledger_bodies()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let needle = self.turn_record(pairs[0]).map(|(t, _)| t);
        self.shared
            .push(Answer::Ledger, needle, finished(&b2_output(l)));
        let called = self.core().segments_to_call().contains(&segment);
        self.background().await;
        if self.shared.left() > 0 {
            self.shared.clear();
            if called {
                self.fail(format!("ledger {name}: the core did not call {seg}"));
            } else {
                // 閉じた区切りは、選択が変わっても自動では呼び直さない (04 §5.2.1 の「台帳を作り直すとき」、
                // `needs_call` の 5)。明示の作り直し (`evorag rebuild --ledgers`) がコアに無いので、コアが書いた
                // その区切りの台帳を型にして、今の選択の台帳を書く (SKIPPED_FIELDS の `ledger.forced_call`)。
                self.seed_ledger(&name, segment, l).await;
                self.up().await;
            }
        }
        let written: Vec<(Id, LedgerBody)> = self
            .core()
            .ledger_bodies()
            .into_iter()
            .filter(|(id, b)| !before.contains(id) && b.segment == Some(segment))
            .collect();
        let have = self
            .core()
            .segment_bodies()
            .into_iter()
            .find(|b| b.pairs.first() == Some(&pairs[0]));
        match have {
            Some(b) if b.pairs == pairs => {}
            Some(b) => {
                let got: Vec<String> = b.pairs.iter().map(|t| self.name_of_turn(*t)).collect();
                self.fail(format!("segment {seg}: the core made the pairs {got:?}"));
            }
            None => self.fail(format!("segment {seg}: the core made no such segment")),
        }
        let [(id, body)] = written.as_slice() else {
            self.fail(format!(
                "ledger {name}: {} ledgers were written for {seg}",
                written.len()
            ));
            return;
        };
        if let Some(m) = str_of(l, "model")
            && body.model_key != origin(m).model_key
        {
            self.fail(format!("ledger {name}: not written with the model {m}"));
        }
        let fallback = l.get("fallback").and_then(Value::as_bool) == Some(true);
        if body.inputs.role_fallback != fallback {
            self.fail(format!(
                "ledger {name}: role_fallback is {}",
                body.inputs.role_fallback
            ));
        }
        // 事例の変種の名前は事例の中だけのもの。`v1` を同梱の変種 (`b2::VARIANT`) に写す。
        if str_of(l, "variant").unwrap_or(VARIANT) != VARIANT
            || body.variant != evorag_memory::b2::VARIANT
        {
            self.fail(format!(
                "ledger {name}: the runner writes only the bundled variant"
            ));
        }
        self.ledgers.insert(name.clone(), *id);
        let status = str_of(l, "status").unwrap_or("complete");
        if status != body.status {
            self.fail(format!("ledger {name}: written as {}", body.status));
        }
    }

    /// 区切り `segment` の台帳を、コアが書いた最新の台帳を型にして、今の選択と段の出力で書く (コアを閉じて書く)。
    async fn seed_ledger(&mut self, name: &str, segment: Id, l: &Table) {
        let template = self
            .core()
            .records(evorag_memory::KIND_PROPOSAL)
            .into_iter()
            .filter_map(|e| {
                let b = e.body_as::<LedgerBody>().ok()?;
                (b.segment == Some(segment)).then_some((e, b))
            })
            .max_by_key(|(e, _)| e.id);
        let Some((env, mut body)) = template else {
            self.fail(format!("ledger {name}: the core did not call the segment"));
            return;
        };
        let out: Json = serde_json::from_str(&b2_output(l)).expect("json");
        let section = |k: &str| out[k].as_array().cloned().unwrap_or_default();
        let mut output = evorag_memory::LedgerOutput::default();
        for k in [
            evorag_memory::LedgerOutput::KEYS,
            evorag_memory::LedgerOutput::UNITS,
            evorag_memory::LedgerOutput::CORRECTIONS,
        ] {
            output.set_section(k, &section(k)).expect("a section");
        }
        body.output = output;
        let memory = self.memory.as_deref().map(|m| origin(m).model_key);
        body.model_key = match (&memory, self.memory_down) {
            (Some(m), false) => m.clone(),
            _ => Self::chat_key(),
        };
        body.inputs.role_fallback = self.memory_down;
        body.inputs.role_model_key = memory.or_else(|| Some(Self::chat_key()));
        body.status = str_of(l, "status").unwrap_or("complete").to_owned();
        let v = env.v;
        let seed = self.seed().await;
        seed.put_new(evorag_memory::KIND_PROPOSAL, v, &body);
    }

    async fn op(&mut self, op: &Table) {
        let kind = str_of(op, "kind").expect("kind");
        match kind {
            // `order = "shuffle"` は SKIPPED_FIELDS の `order` (乱さずに導く)。
            "derive" => self.background().await,
            "jobs" => self.background().await,
            "sleep" => {
                if op.contains_key("interrupt") {
                    self.fail("the runner does not interrupt `sleep`");
                }
                self.background().await;
            }
            "forget" => self.forget(op).await,
            "select" => self.select(op).await,
            "send" => self.send(op).await,
            "quarantine" => self.quarantine(op).await,
            "backup" => {
                let name = str_of(op, "name").expect("name").to_owned();
                let dir = self.seed().await.backup();
                let digest = seed::read_backup(&dir).digest;
                self.backups.insert(name, (dir, digest));
            }
            other => self.fail(format!("the runner does not run the op `{other}`")),
        }
    }

    async fn select(&mut self, op: &Table) {
        if let Some(f) = op.get("fallback").and_then(Value::as_bool) {
            self.memory_down = f;
        }
        let Some(model) = str_of(op, "model").map(str::to_owned) else {
            return;
        };
        if op.contains_key("variant") {
            self.fail("the runner selects only the bundled variant");
        }
        // 選択を替えるのは、データ根を閉じている間 (06 §3.2 の `evorag setup` の記録の付け替え)。
        self.close().await;
        if self.key.is_none() {
            self.seed().await;
            self.close().await;
        }
        self.now += 1_000;
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(self.now)));
        self.seed_no += 1;
        let m = evorag_core::rebind::DataRootModels::open(
            &self.root,
            RootFormat::V05,
            "0.5.0",
            clock.clone(),
            Arc::new(UuidV7Gen::with_seed(clock, self.seed_no * 1_000 + 7)),
        )
        .expect("the models");
        let o = origin(&model);
        m.bind("memory", o.clone()).expect("bind");
        m.save_probe(&evorag_memory::ModelProbeBody {
            role: "memory".into(),
            model_key: o.model_key,
            build_info: "b1-test".into(),
            structured_ok: Some(true),
            thinking_off: Some(true),
            b2_ok: Some(true),
            ..evorag_memory::ModelProbeBody::default()
        })
        .expect("a probe");
        drop(m);
        self.memory = Some(model);
    }

    /// 段の `target` の行を単位の一覧から探す。
    async fn target_row(&mut self, op: &Table) -> Option<UnitRef> {
        let target = op["target"].as_table().expect("target");
        let entity = str_of(target, "entity").unwrap_or("self");
        let aspect = str_of(target, "aspect").expect("aspect");
        let value = str_of(target, "value").expect("value");
        let free = target.get("free").and_then(Value::as_bool);
        self.drain();
        self.core().command(Command::ShowUnits);
        let Event::UnitsInfo { list } = self.event(|e| matches!(e, Event::UnitsInfo { .. })).await
        else {
            unreachable!()
        };
        let found = find_row(&list, entity, aspect, value, free);
        if found.is_none() {
            self.fail(format!("no unit row {entity}/{aspect}={value}"));
        }
        found
    }

    async fn forget(&mut self, op: &Table) {
        self.up().await;
        let Some(target) = self.target_row(op).await else {
            return;
        };
        let flag = |k: &str, d: bool| op.get(k).and_then(Value::as_bool).unwrap_or(d);
        let redact = match self.mode {
            Some("keep") if !op.contains_key("redact") => false,
            _ => flag("redact", true),
        };
        let options = ForgetOptions {
            redact,
            history: flag("history", false),
            echo: flag("echo", true),
            others: flag("others", false),
        };
        let value = op["target"]["value"].as_str().expect("value").to_owned();
        // 忘れるの前のチャンク (前の改訂の番号のチャンクが索引から消えることを後で確かめる)。
        self.old_chunks = self
            .core()
            .records(KIND_CHUNK)
            .into_iter()
            .filter_map(|e| {
                let b = e.body_as::<ChunkBody>().ok()?;
                Some((b.turn, e.id, b.src_rev.unwrap_or(0)))
            })
            .collect();
        self.drain();
        self.core().command(Command::PreviewUnitForget {
            target: target.clone(),
            options,
        });
        let preview = match self
            .event(|e| {
                matches!(
                    e,
                    Event::UnitForgetPreviewInfo { .. } | Event::UnitForgetRejected { .. }
                )
            })
            .await
        {
            Event::UnitForgetPreviewInfo { preview } => preview,
            Event::UnitForgetRejected { error, .. } => {
                self.fail(format!(
                    "forget {value}: no preview ({})",
                    error.key.as_str()
                ));
                return;
            }
            _ => unreachable!(),
        };
        let plan = match preview.plan {
            Ok(p) => p,
            Err(w) => {
                self.fail(format!("forget {value}: the plan aborts ({w:?})"));
                return;
            }
        };
        self.core().command(Command::ForgetUnit {
            target,
            options,
            plan,
        });
        match self
            .event(|e| {
                matches!(
                    e,
                    Event::UnitForgotten { .. } | Event::UnitForgetRejected { .. }
                )
            })
            .await
        {
            Event::UnitForgotten { .. } => {}
            Event::UnitForgetRejected { error, .. } => {
                self.fail(format!("forget {value}: rejected ({})", error.key.as_str()));
                return;
            }
            _ => unreachable!(),
        }
        self.core().settle().await;
        self.governed_at = Some(self.requests());
        self.forgotten.push(value);
        self.had_forget = true;
    }

    async fn send(&mut self, op: &Table) {
        let session = str_of(op, "session").expect("session").to_owned();
        let text = str_of(op, "text").expect("text").to_owned();
        self.up().await;
        self.drain();
        match self.sessions.get(&session).copied() {
            Some(id) => self.core().command(Command::OpenSession { id }),
            None => self.core().command(Command::NewSession {
                title: session.clone(),
            }),
        }
        let Event::SessionOpened { session: view, .. } = self
            .event(|e| matches!(e, Event::SessionOpened { .. }))
            .await
        else {
            unreachable!()
        };
        self.sessions.insert(session, view.id);
        self.shared.push(Answer::Reply, None, finished(REPLY));
        self.core().command(Command::Send { text: text.clone() });
        self.event(|e| matches!(e, Event::ResponseFinished { .. } | Event::Rejected { .. }))
            .await;
        self.core().settle().await;
        if self.shared.left() > 0 {
            self.fail(format!("send {text}: no answer was requested"));
            self.shared.clear();
        }
        self.chat_request = self
            .shared
            .log()
            .into_iter()
            .rev()
            .find(|l| l.answer == Some(Answer::Reply))
            .map(|l| {
                l.request
                    .messages
                    .iter()
                    .map(|m| m.content.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            });
    }

    async fn quarantine(&mut self, op: &Table) {
        let copy = op.get("copy").and_then(Value::as_bool) == Some(true);
        let (kind, id) = if let Some(t) = str_of(op, "turn") {
            (KIND_TURN, self.names.get(t).copied())
        } else if let Some(l) = str_of(op, "ledger") {
            (evorag_memory::KIND_PROPOSAL, self.ledgers.get(l).copied())
        } else {
            self.fail("quarantine names neither a turn nor a ledger");
            return;
        };
        let Some(id) = id else {
            self.fail("quarantine names an unknown record");
            return;
        };
        self.seed().await.quarantine(kind, id, copy);
    }

    // ---- 期待 ----

    async fn expect(&mut self, e: &Table) {
        if let Some(m) = str_of(e, "mode")
            && Some(m) != self.mode
        {
            return;
        }
        if e.contains_key("point") {
            return;
        }
        self.up().await;
        self.core().settle().await;
        const KNOWN: &[&str] = &[
            "mode",
            "label",
            "units",
            "not_live",
            "profile",
            "turns",
            "recall",
            "requests",
            "ledgers",
            "seg_keys",
            "unit_keys",
            "ends",
            "scan",
            "chunks",
            "chat_request",
            "quarantine",
            "needs_call",
            "journal",
            "backups",
        ];
        for k in e.keys() {
            if !KNOWN.contains(&k.as_str()) && !skipped(&self.case, k) {
                self.fail(format!("the runner does not compare `{k}`"));
            }
        }
        // 忘れる・private・削除の後は、B2 の要求が出ない (04 §7.2 の台帳の掃除、AC-FR-318-2)。
        if let Some(n) = self.governed_at.take() {
            let b2 = self.shared.log()[n..]
                .iter()
                .filter(|l| l.answer != Some(Answer::Reply))
                .count();
            if b2 > 0 {
                self.fail(format!("{b2} B2 requests after the governance operation"));
            }
        }
        let units = self.units();
        if let Some(want) = e.get("units").and_then(Value::as_array) {
            self.compare_units(&units, want);
        }
        for w in strings(e.get("not_live")) {
            if units
                .iter()
                .any(|(_, b)| b.state == Some(UnitState::Live) && unit_tag(b) == w)
            {
                self.fail(format!("not_live: {w} is live"));
            }
        }
        if let Some(want) = e.get("profile") {
            self.compare_profile(&units, want).await;
        }
        if let Some(want) = e.get("turns").and_then(Value::as_array) {
            self.compare_turns(want);
        }
        if let Some(want) = e.get("recall").and_then(Value::as_array) {
            self.compare_recall(want);
        }
        if let Some(n) = e.get("requests").and_then(Value::as_integer) {
            let have = (self.requests() - self.seen_requests) + (self.embeds() - self.seen_embeds);
            if i64::try_from(have).ok() != Some(n) {
                self.fail(format!("requests: {have}, want {n}"));
            }
        }
        if let Some(want) = e.get("ledgers").and_then(Value::as_array) {
            self.compare_ledgers(want);
        }
        if let Some(want) = e.get("seg_keys").and_then(Value::as_table) {
            self.compare_seg_keys(want);
        }
        if let Some(want) = e.get("unit_keys") {
            let mut have = self.core().indexed_unit_key_texts();
            have.sort();
            let mut want = strings(Some(want));
            want.sort();
            if have != want {
                self.fail(format!("unit_keys: {have:?}"));
            }
        }
        if let Some(want) = e.get("ends").and_then(Value::as_array) {
            self.compare_ends(want);
        }
        if let Some(want) = e.get("chunks").and_then(Value::as_array) {
            self.compare_chunks(want);
        }
        if let Some(want) = e.get("chat_request").and_then(Value::as_table) {
            self.compare_chat_request(want);
        }
        if let Some(want) = e.get("quarantine").and_then(Value::as_array) {
            self.compare_quarantine(want);
        }
        if let Some(want) = e.get("needs_call") {
            let ids = self.core().segments_to_call();
            let have: BTreeSet<String> = ids.iter().map(|id| self.segment_name(*id)).collect();
            let want: BTreeSet<String> = strings(Some(want)).into_iter().collect();
            if have != want {
                self.fail(format!("needs_call: {have:?}"));
            }
        }
        if let Some(want) = e.get("journal").and_then(Value::as_table) {
            self.compare_journal(want);
        }
        if let Some(want) = e.get("backups").and_then(Value::as_array) {
            self.compare_backups(want);
        }
        if let Some(want) = e.get("scan").and_then(Value::as_table) {
            self.scan(want, &units).await;
        }
        self.seen_requests = self.requests();
        self.seen_embeds = self.embeds();
    }

    fn segment_name(&self, id: Id) -> String {
        self.segments
            .iter()
            .find(|(_, p)| evorag_memory::segment_id(p[0]) == id)
            .map_or_else(|| id.to_string(), |(k, _)| k.clone())
    }

    fn units(&self) -> Vec<(Id, UnitBody)> {
        self.core()
            .records(KIND_UNIT)
            .into_iter()
            .filter_map(|e| Some((e.id, e.body_as::<UnitBody>().ok()?)))
            .collect()
    }

    fn compare_units(&mut self, units: &[(Id, UnitBody)], want: &[Value]) {
        let mut left: Vec<&UnitBody> = units.iter().map(|(_, b)| b).collect();
        let by_id: BTreeMap<Id, &UnitBody> = units.iter().map(|(id, b)| (*id, b)).collect();
        for w in want {
            let w = w.as_table().expect("a unit");
            let s = |k: &str, d: &'static str| str_of(w, k).unwrap_or(d).to_owned();
            let tag = format!(
                "{}/{}={}",
                s("entity", "self"),
                s("aspect", ""),
                s("value", "")
            );
            let anchors: Option<BTreeSet<String>> = w
                .get("anchors")
                .map(|a| strings(Some(a)).into_iter().collect());
            let pos = left.iter().position(|b| {
                let state = b.state.map(|st| match st {
                    UnitState::Live => "Live",
                    UnitState::Contested => "Contested",
                    UnitState::Superseded => "Superseded",
                });
                let layer = match b.layer {
                    evorag_memory::UnitLayer::World => "world",
                    evorag_memory::UnitLayer::Episode => "episode",
                };
                let tense = match b.tense {
                    UnitTense::Current => "current",
                    UnitTense::Past => "past",
                    UnitTense::Planned => "planned",
                };
                let have_anchors: BTreeSet<String> = b
                    .anchors
                    .iter()
                    .map(|a| self.name_of_turn(a.turn))
                    .collect();
                let other = |id: Option<Id>| {
                    id.and_then(|i| by_id.get(&i).map(|u| u.value.clone()))
                        .unwrap_or_else(|| "(none)".into())
                };
                layer == s("layer", "world")
                    && b.entity == s("entity", "self")
                    && b.aspect == s("aspect", "")
                    && b.free == w.get("free").and_then(Value::as_bool).unwrap_or(false)
                    && b.value == s("value", "")
                    && state == str_of(w, "state")
                    && tense == s("tense", "current")
                    && b.private == w.get("private").and_then(Value::as_bool).unwrap_or(false)
                    && anchors.as_ref().is_none_or(|a| *a == have_anchors)
                    && str_of(w, "by").is_none_or(|v| other(b.by) == v)
                    && str_of(w, "against").is_none_or(|v| other(b.against) == v)
            });
            if w.contains_key("when") {
                self.fail(format!("units: the runner does not compare `when` ({tag})"));
            }
            match pos {
                Some(i) => {
                    left.remove(i);
                }
                None => self.fail(format!("units: no unit {tag} as written")),
            }
        }
        for b in left {
            let tag = unit_tag(b);
            self.fail(format!("units: an extra unit {tag}"));
        }
    }

    /// プロファイルの行を比べる (README の `profile`): 属性と entity の組の並びは順で、同じ組の中は集合で比べる。
    async fn compare_profile(&mut self, units: &[(Id, UnitBody)], want: &Value) {
        let placed = self.core().profile_units().await;
        if let Some(t) = want.as_table() {
            if t.get("absent").and_then(Value::as_bool) == Some(true)
                && placed.as_ref().is_some_and(|p| !p.is_empty())
            {
                self.fail("profile: placed");
            }
            return;
        }
        let Some(placed) = placed else {
            self.fail("profile: not placed");
            return;
        };
        let tags: Vec<String> = placed
            .iter()
            .filter_map(|id| units.iter().find(|(u, _)| u == id))
            .map(|(_, b)| unit_tag(b))
            .collect();
        let want = strings(Some(want));
        let grouped = |rows: &[String]| -> Vec<(String, BTreeSet<String>)> {
            let mut out: Vec<(String, BTreeSet<String>)> = Vec::new();
            for r in rows {
                let group = r.split_once('=').map_or(r.as_str(), |(g, _)| g).to_owned();
                match out.last_mut() {
                    Some((g, set)) if *g == group => {
                        set.insert(r.clone());
                    }
                    _ => out.push((group, BTreeSet::from([r.clone()]))),
                }
            }
            out
        };
        if grouped(&tags) != grouped(&want) {
            self.fail(format!("profile: {tags:?}"));
        }
    }

    fn turn_record(&self, id: Id) -> Option<(String, u32)> {
        self.core()
            .records(KIND_TURN)
            .into_iter()
            .find(|e| e.id == id)
            .and_then(|e| {
                let rev = evorag_memory::turn_rev(&e);
                e.body_as::<TurnBody>().ok().map(|b| (b.text, rev))
            })
    }

    fn compare_turns(&mut self, want: &[Value]) {
        for w in want {
            let w = w.as_table().expect("a turn");
            let name = str_of(w, "id").expect("id");
            let Some(id) = self.names.get(name).copied() else {
                self.fail(format!("turns: no turn {name} in the case"));
                continue;
            };
            let Some((text, rev)) = self.turn_record(id) else {
                self.fail(format!("turns: {name} cannot be read"));
                continue;
            };
            if str_of(w, "text").is_some_and(|t| t != text) {
                self.fail(format!("turns: {name} text {text:?}"));
            }
            if let Some(r) = w.get("rev").and_then(Value::as_integer)
                && r != i64::from(rev)
            {
                self.fail(format!("turns: {name} rev {rev}"));
            }
        }
    }

    fn compare_recall(&mut self, want: &[Value]) {
        for w in want {
            let w = w.as_table().expect("a recall");
            let name = str_of(w, "turn").expect("turn");
            let id = self.names[name];
            let (user, index) = match self.reply_of.get(&id) {
                Some(u) => (*u, 1),
                None => (id, 0),
            };
            let shown = self.core().masked_exchange(user).unwrap_or_default();
            let text = shown.get(index).cloned().unwrap_or_default();
            if Some(text.as_str()) != str_of(w, "text") {
                self.fail(format!("recall: {name} text {text:?}"));
            }
        }
    }

    fn compare_ledgers(&mut self, want: &[Value]) {
        let bodies: BTreeMap<Id, LedgerBody> = self.core().ledger_bodies().into_iter().collect();
        for w in want {
            let w = w.as_table().expect("a ledger");
            let name = str_of(w, "name").expect("name");
            let Some(id) = self.ledgers.get(name).copied() else {
                self.fail(format!("ledgers: no ledger {name} in the case"));
                continue;
            };
            let body = bodies.get(&id);
            let present = w.get("present").and_then(Value::as_bool).unwrap_or(true);
            if present != body.is_some() {
                self.fail(format!("ledgers: {name} present is {}", body.is_some()));
            }
            let Some(b) = body else { continue };
            let case = self.case.clone();
            let check = |field: &str| {
                w.contains_key(field) && !skipped(&case, &format!("ledgers.{name}.{field}"))
            };
            if w.contains_key("unchanged") {
                self.fail(format!(
                    "ledgers: {name}: the runner does not compare `unchanged`"
                ));
            }
            if let Some(u) = w.get("units").filter(|_| check("units")) {
                let have = ledger_units(b);
                if have != strings(Some(u)) {
                    self.fail(format!("ledgers: {name} units {have:?}"));
                }
            }
            if let Some(k) = w.get("keys").filter(|_| check("keys")) {
                let have = ledger_keys(b);
                if have != strings(Some(k)) {
                    self.fail(format!("ledgers: {name} keys {have:?}"));
                }
            }
            let ints = |v: &Value| -> Vec<i64> {
                v.as_array()
                    .map(|a| a.iter().filter_map(Value::as_integer).collect())
                    .unwrap_or_default()
            };
            if let Some(c) = w.get("corrections").filter(|_| check("corrections")) {
                let have = ledger_corrections(b);
                if have != ints(c) {
                    self.fail(format!("ledgers: {name} corrections {have:?}"));
                }
            }
            if let Some(c) = w.get("corr").filter(|_| check("corr")) {
                let have: Vec<i64> = b.inputs.corr.iter().map(|c| i64::from(c.id)).collect();
                if have != ints(c) {
                    self.fail(format!("ledgers: {name} corr {have:?}"));
                }
            }
            if let Some(n) = w.get("scrubbed").and_then(Value::as_integer)
                && check("scrubbed")
                && n != i64::from(b.scrubbed)
            {
                self.fail(format!("ledgers: {name} scrubbed {}", b.scrubbed));
            }
            if let Some(h) = str_of(w, "input_hash") {
                let have = if b.inputs.input_hash.is_some() {
                    "set"
                } else {
                    "null"
                };
                if h != have {
                    self.fail(format!("ledgers: {name} input_hash {have}"));
                }
            }
            if let Some(s) = str_of(w, "status")
                && s != b.status
            {
                self.fail(format!("ledgers: {name} status {}", b.status));
            }
            if let Some(r) = w.get("rev").and_then(Value::as_table) {
                let mut have: BTreeMap<String, u32> = BTreeMap::new();
                for s in &b.sentences {
                    have.insert(self.name_of_turn(s.turn), s.rev);
                }
                let want: BTreeMap<String, u32> = r
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            u32::try_from(v.as_integer().expect("a rev")).expect("fits"),
                        )
                    })
                    .collect();
                if have != want {
                    self.fail(format!("ledgers: {name} rev {have:?}"));
                }
            }
        }
    }

    fn compare_seg_keys(&mut self, want: &Table) {
        let indexed: BTreeMap<Id, Vec<String>> =
            self.core().indexed_segment_keys().into_iter().collect();
        for (name, keys) in want {
            let Some(pairs) = self.segments.get(name) else {
                self.fail(format!("seg_keys: no segment {name} in the case"));
                continue;
            };
            if skipped(&self.case, &format!("seg_keys.{name}")) {
                continue;
            }
            let id = evorag_memory::segment_id(pairs[0]);
            let mut have = indexed.get(&id).cloned().unwrap_or_default();
            have.sort();
            let mut want = strings(Some(keys));
            want.sort();
            if have != want {
                self.fail(format!("seg_keys: {name} {have:?}"));
            }
        }
    }

    fn directives(&self) -> Vec<(Id, DirectiveBody)> {
        self.core()
            .records(KIND_DIRECTIVE)
            .into_iter()
            .filter_map(|e| Some((e.id, e.body_as::<DirectiveBody>().ok()?)))
            .collect()
    }

    fn compare_ends(&mut self, want: &[Value]) {
        let ends: Vec<(Id, DirectiveBody)> = self
            .directives()
            .into_iter()
            .filter(|(_, b)| b.op() == DirectiveOp::End)
            .collect();
        if ends.len() != want.len() {
            self.fail(format!("ends: {} ends, want {}", ends.len(), want.len()));
        }
        let key = self.key.clone().expect("a key");
        for w in want {
            let w = w.as_table().expect("an end");
            let aspect = str_of(w, "aspect").expect("aspect");
            let free = w.get("free").and_then(Value::as_bool) == Some(true);
            let mac = evorag_memory::aspect_key(&key, aspect).to_hex();
            let vk = evorag_memory::value_key(&key, str_of(w, "value").expect("value")).to_hex();
            let origin = str_of(w, "origin").unwrap_or("user");
            let turn = str_of(w, "turn").expect("turn");
            let found = ends.iter().any(|(id, b)| {
                let at_name = match b.turn {
                    None => "(self)".to_owned(),
                    Some(t) => self.name_of_turn(t),
                };
                let _ = id;
                (if free {
                    b.aspect_mac.as_deref() == Some(mac.as_str())
                } else {
                    b.aspect.as_deref() == Some(aspect)
                }) && b.vks.contains(&vk)
                    && b.origin().name() == origin
                    && at_name == turn
            });
            if !found {
                self.fail(format!("ends: no end {aspect} at {turn} ({origin})"));
            }
        }
    }

    fn compare_chunks(&mut self, want: &[Value]) {
        let lexical = self.core().lexical_ids();
        let chunks: Vec<(Id, ChunkBody)> = self
            .core()
            .records(KIND_CHUNK)
            .into_iter()
            .filter_map(|e| Some((e.id, e.body_as::<ChunkBody>().ok()?)))
            .collect();
        for w in want {
            let w = w.as_table().expect("a chunk");
            let name = str_of(w, "turn").expect("turn");
            let rev = u32::try_from(w["rev"].as_integer().expect("rev")).expect("fits");
            let turn = self.names[name];
            let mine: Vec<&(Id, ChunkBody)> =
                chunks.iter().filter(|(_, b)| b.turn == turn).collect();
            if mine.is_empty() {
                self.fail(format!("chunks: {name} has no chunk"));
            }
            for (id, b) in &mine {
                let have = b.src_rev.unwrap_or(0);
                if have != rev {
                    self.fail(format!("chunks: {name} has a chunk of rev {have}"));
                }
                if !lexical.contains(id) {
                    self.fail(format!(
                        "chunks: a chunk of {name} is not in the lexical index"
                    ));
                }
            }
            let stale = self
                .old_chunks
                .iter()
                .filter(|(t, id, r)| *t == turn && *r != rev && lexical.contains(id))
                .count();
            if stale > 0 {
                self.fail(format!(
                    "chunks: {stale} chunks of {name} from another rev stay in the lexical index"
                ));
            }
        }
    }

    fn compare_chat_request(&mut self, want: &Table) {
        let Some(text) = self.chat_request.clone() else {
            self.fail("chat_request: no request");
            return;
        };
        for p in strings(want.get("present")) {
            if !text.contains(&p) {
                self.fail(format!("chat_request: {p} is not in the request"));
            }
        }
        for a in strings(want.get("absent")) {
            if text.contains(&a) {
                self.fail(format!("chat_request: {a} is in the request"));
            }
        }
        if want.contains_key("profile_same_as") {
            self.fail("chat_request: the runner does not compare `profile_same_as`");
        }
    }

    fn compare_quarantine(&mut self, want: &[Value]) {
        let mut have: BTreeSet<String> = BTreeSet::new();
        for e in self.core().records(KIND_QUARANTINE) {
            let v = evorag_store::envelope_to_json(&e);
            let body = &v["body"];
            let kind = body["kind"].as_str().unwrap_or("").to_owned();
            let id: Option<Id> = body["id"].as_str().and_then(|s| s.parse().ok());
            let name = match (kind.as_str(), id) {
                ("turn", Some(id)) => format!("turn {}", self.name_of_turn(id)),
                ("proposal", Some(id)) => format!(
                    "ledger {}",
                    self.ledgers
                        .iter()
                        .find(|(_, l)| **l == id)
                        .map_or_else(|| id.to_string(), |(k, _)| k.clone())
                ),
                _ => format!("{kind} {id:?}"),
            };
            have.insert(name);
        }
        let want: BTreeSet<String> = want
            .iter()
            .filter_map(Value::as_table)
            .map(|t| {
                if let Some(n) = str_of(t, "turn") {
                    format!("turn {n}")
                } else {
                    format!("ledger {}", str_of(t, "ledger").unwrap_or(""))
                }
            })
            .collect();
        if have != want {
            self.fail(format!("quarantine: {have:?}"));
        }
    }

    fn compare_journal(&mut self, want: &Table) {
        let revs = evorag_store::inspect::journal_revs(
            &self.root,
            KIND_TURN,
            evorag_memory::TURN_REV_FIELD,
        )
        .expect("the journal");
        if let Some(puts) = want.get("turn_puts").and_then(Value::as_array) {
            for p in puts.iter().filter_map(Value::as_table) {
                let name = str_of(p, "id").expect("id");
                let id = self.names[name];
                let have: BTreeSet<u64> = revs.get(&id).into_iter().flatten().copied().collect();
                let want: BTreeSet<u64> = p["revs"]
                    .as_array()
                    .expect("revs")
                    .iter()
                    .filter_map(Value::as_integer)
                    .map(|r| u64::try_from(r).expect("fits"))
                    .collect();
                if have != want {
                    self.fail(format!("journal: {name} puts of revs {have:?}"));
                }
            }
        }
        if want.get("no_value_in_directives").and_then(Value::as_bool) == Some(true) {
            let values: Vec<String> = self
                .forgotten
                .iter()
                .chain(&self.markers)
                .cloned()
                .collect();
            let mut found = 0;
            for line in journal_lines(&self.root) {
                let Ok(v) = serde_json::from_str::<Json>(&line) else {
                    continue;
                };
                if v["env"]["kind"].as_str() == Some(KIND_DIRECTIVE)
                    && values.iter().any(|x| line.contains(x.as_str()))
                {
                    found += 1;
                }
            }
            if found > 0 {
                self.fail(format!("journal: {found} directive lines have a value"));
            }
        }
    }

    fn compare_backups(&mut self, want: &[Value]) {
        for w in want {
            let w = w.as_table().expect("a backup");
            let name = str_of(w, "name").expect("name");
            let Some((dir, hash)) = self.backups.get(name).cloned() else {
                self.fail(format!("backups: no backup {name} in the case"));
                continue;
            };
            let view = seed::read_backup(&dir);
            // 写し直した退避は中身が変わる (飛ばした退避は変わらない、03 §7.3)。DB のファイルのバイト列は、開く
            // だけで変わりうるので比べない。
            if let Some(r) = w.get("rewritten").and_then(Value::as_bool)
                && r != (view.digest != hash)
            {
                self.fail(format!(
                    "backups: {name} rewritten is {}",
                    view.digest != hash
                ));
            }
            if let Some(u) = w.get("units").and_then(Value::as_bool) {
                let have = view.records.iter().any(|e| e.kind == KIND_UNIT);
                if u != have {
                    self.fail(format!("backups: {name} has units: {have}"));
                }
            }
            if let Some(f) = w.get("fingerprint").and_then(Value::as_bool)
                && f != view.fingerprint
            {
                self.fail(format!(
                    "backups: {name} has a fingerprint: {}",
                    view.fingerprint
                ));
            }
            if let Some(ls) = w.get("ledgers").and_then(Value::as_table) {
                for (lname, lw) in ls {
                    let lw = lw.as_table().expect("a ledger");
                    let Some(id) = self.ledgers.get(lname).copied() else {
                        self.fail(format!("backups: no ledger {lname} in the case"));
                        continue;
                    };
                    let Some(b) = view
                        .records
                        .iter()
                        .find(|e| e.id == id)
                        .and_then(|e| e.body_as::<LedgerBody>().ok())
                    else {
                        self.fail(format!("backups: {name} has no ledger {lname}"));
                        continue;
                    };
                    if let Some(u) = lw.get("units")
                        && ledger_units(&b) != strings(Some(u))
                    {
                        self.fail(format!(
                            "backups: {name} {lname} units {:?}",
                            ledger_units(&b)
                        ));
                    }
                    if let Some(k) = lw.get("keys")
                        && ledger_keys(&b) != strings(Some(k))
                    {
                        self.fail(format!(
                            "backups: {name} {lname} keys {:?}",
                            ledger_keys(&b)
                        ));
                    }
                }
            }
            if let Some(ts) = w.get("turns").and_then(Value::as_array) {
                for t in ts.iter().filter_map(Value::as_table) {
                    let tname = str_of(t, "id").expect("id");
                    let id = self.names[tname];
                    let text = view
                        .records
                        .iter()
                        .find(|e| e.id == id)
                        .and_then(|e| e.body_as::<TurnBody>().ok())
                        .map(|b| b.text);
                    if text.as_deref() != str_of(t, "text") {
                        self.fail(format!("backups: {name} {tname} text {text:?}"));
                    }
                }
            }
        }
    }

    /// `scan`: 目印の文字列が、置き場所のバイト列に無い。
    async fn scan(&mut self, want: &Table, units: &[(Id, UnitBody)]) {
        let absent = match want.get("absent") {
            Some(a) => strings(Some(a)),
            None => self.markers.clone(),
        };
        for place in strings(want.get("places")) {
            if skipped(&self.case, &format!("scan.{place}")) {
                continue;
            }
            let Some(bytes) = self.place_bytes(&place, units).await else {
                self.fail(format!(
                    "scan: the runner does not read the place `{place}`"
                ));
                continue;
            };
            for a in &absent {
                if contains(&bytes, a.as_bytes()) {
                    self.fail(format!("scan: {a} is in {place}"));
                }
            }
        }
    }

    async fn place_bytes(&self, place: &str, units: &[(Id, UnitBody)]) -> Option<Vec<u8>> {
        let records = |kind: &str| -> Vec<u8> {
            self.core()
                .records(kind)
                .iter()
                .map(|e| evorag_store::envelope_to_json(e).to_string())
                .collect::<Vec<_>>()
                .join("\n")
                .into_bytes()
        };
        Some(match place {
            "turns" => records(KIND_TURN),
            "ledgers" => records(evorag_memory::KIND_PROPOSAL),
            "units" => records(KIND_UNIT),
            "quarantine" => records(KIND_QUARANTINE),
            "chunks" => records(KIND_CHUNK),
            "embeddings" => records(KIND_EMBEDDING),
            "seg_keys" => {
                let keys: Vec<String> = self
                    .core()
                    .indexed_segment_keys()
                    .into_iter()
                    .flat_map(|(_, k)| k)
                    .collect();
                keys.join("\n").into_bytes()
            }
            "unit_keys" => self.core().indexed_unit_key_texts().join("\n").into_bytes(),
            "profile" => {
                let placed = self.core().profile_units().await.unwrap_or_default();
                placed
                    .iter()
                    .filter_map(|id| units.iter().find(|(u, _)| u == id))
                    .map(|(_, b)| unit_tag(b))
                    .collect::<Vec<_>>()
                    .join("\n")
                    .into_bytes()
            }
            "chat_request" => self.chat_request.clone().unwrap_or_default().into_bytes(),
            "journal" => journal_lines(&self.root).join("\n").into_bytes(),
            "backups" => {
                let mut out = Vec::new();
                for b in evorag_store::restore::list_backups(&self.root, None) {
                    out.extend(dir_bytes(&b.dir));
                }
                out
            }
            _ => return None,
        })
    }

    /// 走らせる側が全件に当てること: 忘れるのある事例は、起動し直して忘れるの指示を当て直しても記録が変わらない
    /// (04 §7.2 の冪等)。
    async fn finish(mut self) -> Vec<String> {
        if self.had_forget && self.problems.is_empty() {
            self.up().await;
            let before = self.snapshot();
            self.close().await;
            self.up().await;
            let after = self.snapshot();
            for (place, (b, a)) in ["units", "ledgers", "turns", "directives"]
                .iter()
                .zip(before.into_iter().zip(after))
            {
                if b != a {
                    self.fail(format!("restart changed the {place}"));
                }
            }
        }
        self.close().await;
        self.problems
    }

    fn snapshot(&self) -> [Vec<String>; 4] {
        let of = |kind: &str| -> Vec<String> {
            self.core()
                .records(kind)
                .iter()
                .map(|e| {
                    let mut v = evorag_store::envelope_to_json(e);
                    // 書いた時刻は比べない (中身だけ)。
                    if let Some(o) = v.as_object_mut() {
                        o.remove("updated_at");
                        o.remove("writer");
                    }
                    v.to_string()
                })
                .collect()
        };
        [
            of(KIND_UNIT),
            of(evorag_memory::KIND_PROPOSAL),
            of(KIND_TURN),
            of(KIND_DIRECTIVE),
        ]
    }
}

/// 一覧から (entity, 属性, 値) の行を探す。`free` が無ければ、辞書の属性・自由記述の属性のどちらでもよい。
fn find_row(
    list: &UnitList,
    entity: &str,
    aspect: &str,
    value: &str,
    free: Option<bool>,
) -> Option<UnitRef> {
    let subject = if entity == "self" {
        FactSubject::User
    } else {
        FactSubject::Named(entity.to_owned())
    };
    list.groups
        .iter()
        .filter(|g| g.entity == subject)
        .filter(|g| match (&g.aspect, free) {
            (UnitAspect::Dict(a), Some(false) | None) => a == aspect,
            (UnitAspect::Free(a), Some(true) | None) => a == aspect,
            _ => false,
        })
        .flat_map(|g| &g.rows)
        .find_map(|r| match r {
            UnitRow::Value { key, value: v, .. } if v == value => Some(key.clone()),
            _ => None,
        })
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

fn dir_bytes(dir: &Path) -> Vec<u8> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(dir_bytes(&p));
            } else if let Ok(b) = std::fs::read(&p) {
                out.extend(b);
            }
        }
    }
    out
}

fn journal_lines(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let dir = root.join(evorag_store::JOURNAL_DIR);
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    files.sort();
    for f in files {
        if let Ok(text) = std::fs::read_to_string(&f) {
            out.extend(text.lines().map(str::to_owned));
        }
    }
    out
}

/// 事例を (`modes` があれば型ごとに) 流し、食い違いをまとめて示す。
async fn run_case(file: &str, id: &str) {
    let case = load(file, id);
    let modes: Vec<Option<&'static str>> = if strings(case.get("modes")).is_empty() {
        vec![None]
    } else {
        strings(case.get("modes"))
            .iter()
            .map(|m| match m.as_str() {
                "redact" => Some("redact"),
                "keep" => Some("keep"),
                other => panic!("{id}: unknown mode {other}"),
            })
            .collect()
    };
    let steps: Vec<Table> = case
        .get("step")
        .and_then(Value::as_array)
        .expect("steps")
        .iter()
        .filter_map(Value::as_table)
        .cloned()
        .collect();
    let mut problems = Vec::new();
    for mode in modes {
        let mut run = Run::new(id, mode, strings(case.get("markers")));
        for (i, s) in steps.iter().enumerate() {
            run.step(s, steps.get(i + 1)).await;
        }
        problems.extend(run.finish().await);
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// ターンの本文: 伏せ字にすると印に置き換わり改訂の番号が上がる。伏せ字にしないと本文は変わらず、想起で `[非表示]`。
///
/// verifies: 09 §3.5.2 (ターンの本文), 04 §7.1, 04 §7.3, 04 §7.5, AC-FR-318-1
#[tokio::test(flavor = "multi_thread")]
async fn fg01_turn_text() {
    run_case("forget.toml", "FG01").await;
}

/// 台帳の掃除: 規則 1〜4 で要素を除き、位置を写し直し、`input_hash` を null にし、`scrubbed` を足し、LLM を呼ばない。
///
/// verifies: 09 §3.5.2 (台帳), 04 §7.2 (台帳の掃除), 04 §7.5 (当て方の述語), AC-FR-318-1, AC-FR-318-2
#[tokio::test(flavor = "multi_thread")]
async fn fg02_ledger_scrub() {
    run_case("forget.toml", "FG02").await;
}

/// 台帳: 今・直前・ほかの選択・`partial`・縮退で作った台帳のすべてが掃除される。
///
/// verifies: 09 §3.5.2 (台帳), 04 §5.2.1 (選択と縮退), 04 §7.2 (台帳の掃除), AC-FR-318-1, AC-FR-318-2
#[tokio::test(flavor = "multi_thread")]
async fn fg03_all_selections() {
    run_case("forget.toml", "FG03").await;
}

/// 検索の鍵と索引: 区切りの鍵・単位の鍵とその埋め込みが消え、伏せ字のターンのチャンクが今の改訂の番号で作り直される。
///
/// verifies: 09 §3.5.2 (検索の鍵と語彙・ベクトルの索引), 04 §5.5, 04 §7.2 (索引), AC-FR-303-2, AC-FR-318-1
#[tokio::test(flavor = "multi_thread")]
async fn fg06_keys_and_indexes() {
    run_case("forget.toml", "FG06").await;
}

/// プロファイル: 忘れた後の次のターンで差し替わり、続きのターンでも値が要求に出ない。
///
/// verifies: 09 §3.5.2 (プロファイル), 04 §5.4 (作り直す時機), 05 §4.1, AC-FR-316-1, AC-FR-419-1, AC-FR-318-1
#[tokio::test(flavor = "multi_thread")]
async fn fg07_profile() {
    run_case("forget.toml", "FG07").await;
}

/// quarantine: 対象のターンの隔離の記録と、隔離したすべての台帳の記録が消える。
///
/// verifies: 09 §3.5.2 (quarantine), 04 §7.2 (隔離した台帳), 03 §8, AC-FR-318-1
#[tokio::test(flavor = "multi_thread")]
async fn fg09_quarantine() {
    run_case("forget.toml", "FG09").await;
}

/// ジャーナル: 伏せ字の前の改訂の番号の `put` の行が除かれ、`directive` の行に値が無い。
///
/// verifies: 09 §3.5.2 (ジャーナル), 04 §7.2 (ジャーナル), 03 §6, AC-FR-318-1
#[tokio::test(flavor = "multi_thread")]
async fn fg10_journal() {
    run_case("forget.toml", "FG10").await;
}

/// 退避: 写しの中の台帳が掃除され、単位と導出の指紋が写されない。掃除の要素も対象のターンも無い退避は飛ばす。
///
/// verifies: 09 §3.5.2 (退避), 03 §7.1, 03 §7.3, AC-FR-318-1
#[tokio::test(flavor = "multi_thread")]
async fn fg11_backups() {
    run_case("forget.toml", "FG11").await;
}
