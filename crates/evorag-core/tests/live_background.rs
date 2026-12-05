//! BM-108: 裏の処理で 1 日分の見本の会話を覚え終えるまでの、裏の LLM の呼び出しの数・トークン数・時間と、
//! 操作で止められて出力を捨てた呼び出しの率を測る (09 §5.1 の「BM-108 の流し方」、NFR-108、AC-NFR-108-1、
//! 08 §2.6 の v0.5 の合格条件 (3))。実際の llama-server が要るので、本番は `cargo xtask live-llm` で流す
//! (`#[ignore]`)。偽のサーバの試験は、短い見本で同じ流しが最後まで動き、数えと記録の形が正しいことを確かめる。
//!
//! - 流し方: 構成ごとに、点検と較正を空のデータ根で 1 回済ませて結果を持ち越す (点検の要求を数に入れない)。
//!   流し方 (`uninterrupted`: 止めずに最後まで、`ops`: 操作の注入の列で止めながら最後まで) ごとに新しいデータ根を
//!   作り、見本の会話 (`tests/bench/day-v0.5.toml`) を書き込みの入口で時刻どおりに書き、コアを開いて裏の処理が
//!   済むまで待つ (待機の時間は 0、点検はしない)。`ops` では、裏の要求が飛んでいる時間が列 (`day-v0.5-ops.toml`)
//!   の値に達するたびに操作 (`Core::touch`) を注入する (止まったら待機を待たずに続ける)。`ops` は種を替えて 10 回
//!   流し (種は `seed + k`)、種ごとの行と合計の行を書く。捨てた率と生成トークンの比は合計で見る (09 §5.1)。
//! - 数え方はエンジンに依らない (`bm108` の `Counting` が `LlmClient` を包んで数える)。止めた・捨てた・`partial` の
//!   見分け方は `bm108` の冒頭。エンジンごとに違うところは `bm108/engine.rs`。
//! - 構成: `chat` (区切りの呼び出しも chat のサーバ)。`EVORAG_LIVE_MEMORY_URL` を置けば、memory の役割にその
//!   サーバを置いた `memory` も流す (v0.5 だけ。06 §2.1。memory のモデルを替えて流し直すと、前の記録の同じ構成・
//!   流し方の行のうち memory のモデルが違うものは残す)。埋め込みとリランカー (`EVORAG_LIVE_EMBED_URL`・
//!   `EVORAG_LIVE_RERANK_URL`) を置けば、埋め込みも流し、数に入れずに `aux` に記録する。
//! - 記録: `BM-108.json` (`EVORAG_BENCH_OUT`)。起点の記録 (`EVORAG_BM108_BASELINE`、無ければ
//!   `docs/perf/0.5.0/baseline/BM-108.json`) と比べた判定 (`judgement`) を書く。起点が無い・読めない・使えない (種 1 つの
//!   古い形・見本か注入の列か道具か chat・embed・rerank のモデルが違う) ときは、流す前に失敗にする。起点が無くてよい
//!   のは、起点のエンジンを流すときだけ。起点を取るときは `EVORAG_BENCH_OUT` を `docs/perf/0.5.0/baseline` にする。
//! - そのほかの環境変数: `EVORAG_BM108_CONFIGS` (流す構成。カンマで区切る。既定は使えるすべて)、
//!   `EVORAG_BM108_ENGINE_COMMIT`・`EVORAG_BM108_TOOL_COMMIT` (記録に書くエンジンと道具のコミット)、
//!   `EVORAG_BM108_SETTLE` (1 回の流しを待つ上限の秒。既定 7200)。

mod bm108;
mod eval;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bm108::engine::Engine;
use bm108::{Counter, Counting, DAY_FILE, Day, OPS_FILE, Ops, Summary};
use eval::{Checks, Servers};
use evorag_core::{Core, CoreConfig};
use evorag_llm::replay::ReplayClient;
use evorag_llm::{
    BoxFuture, ChatRequest, ChatStream, Endpoint, HttpClient, LlmClient, LlmError, RetryPolicy,
    ServerInfo,
};
use evorag_store::testutil::TempDir;
use evorag_types::{Clock, SystemClock};
use serde_json::{Value, json};

/// 1 回の流しを待つ既定の上限。
const SETTLE: Duration = Duration::from_secs(7200);

/// 結果に書く流し方の説明。
const METHOD: &str = "per config: checks and calibration once on an empty root (carried over, not counted); per mode: a new data root, the sample day written through the write path at its own times, the core opened with idle 0 and no probes, run until no background step is left. mode ops injects a user operation (Core::touch) each time the background requests have been in flight for the next run_ms of the ops sequence; it is run once for each of the ten seeds seed + k (k = 0..9, fixed before measuring), and ops_pooled is the sum over the ten (rates are ratios of the sums). Counted by wrapping LlmClient: calls = chat requests (chat and memory roles), tokens from usage/timings (generated tokens of a request without Done are estimated by its streamed fragments), stopped = in flight at an injection and ended without Done, kept_partial = stopped requests whose output a new partial ledger kept (read before the injection and before the next request), discarded = stopped - kept_partial. Embedding, rerank and tokenize are recorded in aux only.";

/// 流し方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// 止めずに最後まで。
    Uninterrupted,
    /// 操作の注入の列で止めながら最後まで。
    Ops,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Self::Uninterrupted => bm108::MODE_UNINTERRUPTED,
            Self::Ops => bm108::MODE_OPS,
        }
    }
}

/// 1 回の流しの結果。
struct Ran {
    summary: Summary,
    wall_ms: u64,
    settled: bool,
}

/// 1 回の流し: 新しいデータ根に見本を書き、`prepare` (点検の結果の持ち越し) の後にコアを開いて、裏の処理が済む
/// まで (`ops` があれば操作を注入しながら) 待つ。
#[allow(clippy::too_many_arguments, reason = "one run takes the whole setup")]
async fn run_once(
    engine: Engine,
    day: &Day,
    ops: Option<&Ops>,
    prepare: &dyn Fn(&Path),
    config: &dyn Fn(&Path) -> CoreConfig,
    chat: Arc<dyn LlmClient>,
    memory: Option<Arc<dyn LlmClient>>,
    limit: Duration,
) -> Ran {
    let dir = TempDir::new("bm-108");
    engine.write_day(dir.path(), day);
    prepare(dir.path());
    let counter = Counter::new();
    let mut cfg = config(dir.path());
    cfg.probe_models = false;
    cfg.embed = cfg
        .embed
        .take()
        .map(|c| Counting::wrap(c, "embed", &counter));
    cfg.rerank = cfg
        .rerank
        .take()
        .map(|c| Counting::wrap(c, "rerank", &counter));
    if let Some(m) = memory {
        engine.set_memory(&mut cfg, Counting::wrap(m, "memory", &counter));
    }
    let chat = Counting::wrap(chat, "chat", &counter);
    let started = Instant::now();
    let (core, _rx, _) = Core::start(cfg, chat).await.expect("the core starts");
    let observed = core.clone();
    counter.observe(Box::new(move || engine.kept_ledgers(&observed)));
    let stop = Arc::new(AtomicBool::new(false));
    let injector = ops
        .cloned()
        .map(|ops| tokio::spawn(inject(counter.clone(), ops, core.clone(), stop.clone())));
    core.settle().await;
    let settled = eval::settle(&core, limit).await;
    let wall = started.elapsed();
    stop.store(true, Ordering::SeqCst);
    if let Some(t) = injector {
        let _ = t.await;
    }
    counter.detach();
    core.shutdown().await;
    Ran {
        summary: counter.summary(),
        wall_ms: u64::try_from(wall.as_millis()).unwrap_or(u64::MAX),
        settled,
    }
}

/// 操作の注入: 裏の要求が飛んでいる時間が、前の注入から列の次の値に達したら、操作を 1 回注入する。
async fn inject(counter: Arc<Counter>, ops: Ops, core: Core, stop: Arc<AtomicBool>) {
    let mut k = 0;
    while !stop.load(Ordering::SeqCst) {
        let Some(len) = ops.run_length(k) else {
            return;
        };
        if counter.busy_since_mark() >= len.max(Duration::from_millis(1)) {
            counter.inject(|| core.touch());
            k += 1;
            continue;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// 構成ごとの点検と較正を、空のデータ根で済ませて拾う (流す回の数に入れない)。
async fn warm_up(
    engine: Engine,
    servers: &Servers,
    memory: Option<Arc<dyn LlmClient>>,
    limit: Duration,
) -> Checks {
    let dir = TempDir::new("bm-108-checks");
    let mut cfg = engine.config(dir.path(), servers, Arc::new(SystemClock));
    if let Some(m) = memory {
        engine.set_memory(&mut cfg, m);
    }
    let (core, _rx, _) = Core::start(cfg, servers.chat_client())
        .await
        .expect("the core starts");
    core.settle().await;
    assert!(
        eval::settle(&core, limit).await,
        "the checks did not settle"
    );
    let mut checks = Checks::default();
    checks.capture(&core);
    core.shutdown().await;
    checks
}

fn http(url: &str, key: Option<String>) -> Arc<dyn LlmClient> {
    Arc::new(
        HttpClient::new(
            Endpoint::new(url, key, false).expect("a valid llama-server URL"),
            RetryPolicy::default(),
        )
        .expect("an HTTP client"),
    )
}

fn settle_limit() -> Duration {
    std::env::var("EVORAG_BM108_SETTLE")
        .ok()
        .and_then(|s| s.parse().ok())
        .map_or(SETTLE, Duration::from_secs)
}

fn env_or_null(name: &str) -> Value {
    std::env::var(name).map_or(Value::Null, Value::String)
}

/// 記録の全体 (09 §5.1 の「記録」: 版・日付・構成とモデル・見本の SHA-256・操作の注入の列の種・数えたもの・率。
/// 本文は書かない)。判定は、起点があれば後で入れる。
fn report(
    engine: Engine,
    setup: &str,
    models: Value,
    day: &Day,
    ops: &Ops,
    runs: Vec<Value>,
) -> Value {
    json!({
        "id": "BM-108",
        "evorag": env!("CARGO_PKG_VERSION"),
        "date": eval::today(),
        "engine": engine.label(),
        "engine_commit": env_or_null("EVORAG_BM108_ENGINE_COMMIT"),
        "tool_commit": env_or_null("EVORAG_BM108_TOOL_COMMIT"),
        "tool_sha256": bm108::tool_sha256(),
        "root_format": engine.root_format(),
        "setup": setup,
        "models": models,
        "sample": day.record(DAY_FILE),
        "ops": ops.record(OPS_FILE),
        "method": METHOD,
        "runs": runs,
        "judgement": null,
    })
}

/// 1 行の記録 (`runs` の要素)。`ops` は注入の回の列 (止めずに流した回は `None` で、`seed` は null)。
fn row(ran: &Ran, config: &str, ops: Option<&Ops>, memory_model: Option<&Value>) -> Value {
    let mode = ops.map_or(Mode::Uninterrupted, |_| Mode::Ops);
    let mut r = ran
        .summary
        .record(config, mode.name(), ran.wall_ms, ran.settled);
    r["seed"] = ops.map_or(Value::Null, |o| json!(o.seed));
    r["date"] = Value::String(eval::today());
    r["memory_model"] = memory_model.cloned().unwrap_or(Value::Null);
    r["memory_model_fp"] = memory_model.map_or(Value::Null, |m| m["model_fp"].clone());
    r
}

/// 1 つの構成を流す: 止めずに 1 回、注入の回を種 `seed + k` ごとに 1 回ずつ (09 §5.1)。行は、止めずに流した回・
/// 種ごとの注入の回・注入の回の合計の順。
async fn run_config(
    config: &str,
    ops: &Ops,
    memory_model: Option<&Value>,
    run: impl AsyncFn(Option<&Ops>) -> Ran,
) -> Vec<Value> {
    let mut rows = vec![row(&run(None).await, config, None, memory_model)];
    println!("BM-108 {config}: {}", rows[0]);
    for k in 0..ops.seeds {
        let ops = ops.for_seed(k);
        let r = row(&run(Some(&ops)).await, config, Some(&ops), memory_model);
        println!("BM-108 {config} seed {}: {r}", ops.seed);
        rows.push(r);
    }
    let seeded: Vec<&Value> = rows[1..].iter().collect();
    let pooled = bm108::pool(&seeded, &ops.record(OPS_FILE)).expect("a row for every seed");
    println!("BM-108 {config} pooled: {pooled}");
    rows.push(pooled);
    rows
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a chat llama-server (cargo xtask live-llm)"]
/// verifies: AC-NFR-108-1 (BM-108 を実際の llama-server で流して BM-108.json に記録し、起点があれば判定を書く)
async fn bm_108_background_cost() {
    let Some(servers) = Servers::from_env() else {
        eprintln!("BM-108: set EVORAG_LIVE_LLM_URL (skipped)");
        return;
    };
    eval::init_log();
    let day = Day::load(DAY_FILE);
    let ops = Ops::load(OPS_FILE);
    let engine = Engine::from_env();
    let limit = settle_limit();
    let system: Arc<dyn Clock> = Arc::new(SystemClock);

    // 起点が無い・使えないなら、時間のかかる計測の前に失敗にする (黙って比べない・判定なしで終わらない)。
    let baseline = bm108::load_baseline(
        std::env::var_os("EVORAG_BM108_BASELINE")
            .map(PathBuf::from)
            .as_deref(),
        &bm108::workspace_root().join(bm108::BASELINE_FILE),
        engine.label(),
        engine.is_baseline(),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let mut configs: Vec<(&str, Option<Arc<dyn LlmClient>>)> = vec![("chat", None)];
    if let Ok(url) = std::env::var("EVORAG_LIVE_MEMORY_URL") {
        if engine.has_memory_role() {
            configs.push(("memory", Some(http(&url, None))));
        } else {
            eprintln!(
                "BM-108: the {} engine has no memory role; EVORAG_LIVE_MEMORY_URL is ignored",
                engine.label()
            );
        }
    }
    // `EVORAG_BM108_CONFIGS` (カンマで区切る) を置けば、その構成だけを流す (memory のモデルを替えて流し直すとき)。
    if let Ok(only) = std::env::var("EVORAG_BM108_CONFIGS") {
        let only: Vec<&str> = only.split(',').map(str::trim).collect();
        configs.retain(|(name, _)| only.contains(name));
    }
    let mut models = json!({ "chat": bm108::server_record(&*servers.chat_client()).await });
    if let Some((e, r)) = &servers.aux {
        models["embed"] = bm108::server_record(&*http(e, None)).await;
        models["rerank"] = bm108::server_record(&*http(r, None)).await;
    }
    let mut v = report(engine, servers.setup(), models, &day, &ops, Vec::new());
    if let Some(b) = &baseline {
        bm108::check_baseline(b, &v).unwrap_or_else(|e| panic!("{e}"));
    }

    let mut runs = Vec::new();
    for (name, memory) in &configs {
        let memory_model = match memory {
            Some(m) => Some(bm108::server_record(&**m).await),
            None => None,
        };
        let checks = warm_up(engine, &servers, memory.clone(), limit).await;
        let rows = run_config(name, &ops, memory_model.as_ref(), async |ops| {
            run_once(
                engine,
                &day,
                ops,
                &|root| engine.seed(root, &checks),
                &|root| engine.config(root, &servers, system.clone()),
                servers.chat_client(),
                memory.clone(),
                limit,
            )
            .await
        })
        .await;
        runs.extend(rows);
    }

    let out = eval::out_dir().join("BM-108.json");
    v["runs"] = Value::Array(runs);
    v["runs"] = Value::Array(bm108::merge_runs(bm108::read_json(&out).as_ref(), &v));
    let judged = baseline.map(|b| bm108::judge(&v, &b)).transpose();
    v["judgement"] = match &judged {
        Ok(j) => json!(j),
        Err(e) => json!({ "passed": false, "refused": e }),
    };
    println!("BM-108 judgement: {}", v["judgement"]);
    // 断ったときも、数えたものは残してから失敗にする。
    eval::write_json(&out, &v);
    if let Err(e) = judged {
        panic!("BM-108 was not judged: {e}");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// 偽のサーバでの試験
// ---------------------------------------------------------------------------------------------------------------

/// 試験の短い見本 (作った会話。2 セッション、利用者の発話 4。15 分の間で区切りが閉じる)。
const SHORT_DAY: &str = r#"
version = 1
tz = "+09:00"

[[session]]
id = "A"
title = "週末の予定"
start = "2026-06-10T09:00:00+09:00"
turns = [
  { dt = 0, role = "user", text = "週末は近所の公園で写真を撮るつもりです。" },
  { dt = 10, role = "assistant", text = "いいですね。朝の光がきれいな時間がおすすめです。" },
  { dt = 60, role = "user", text = "カメラは古い一眼レフを使っています。" },
  { dt = 10, role = "assistant", text = "古い一眼レフは味のある写真が撮れますね。" },
  { dt = 900, role = "user", text = "戻りました。昼は家でパスタを作ります。" },
  { dt = 10, role = "assistant", text = "パスタならトマトのソースが手軽です。" },
]

[[session]]
id = "B"
title = "Evening plan"
start = "2026-06-10T20:00:00+09:00"
turns = [
  { dt = 0, role = "user", text = "I am reading a short mystery novel tonight." },
  { dt = 10, role = "assistant", text = "Enjoy it! Mysteries are great for a quiet evening." },
]
"#;

/// 偽のサーバの情報 (再生の記録の JSON の中身)。
const FAKE_PROPS: &str = r#""props": {"build_info": "b1-test", "model_path": "/m/chat.gguf", "total_slots": 1,
          "default_generation_settings": {"n_ctx": 8192}},
  "models": {"data": [{"id": "chat.gguf", "meta": {"n_params": 1, "size": 2, "n_vocab": 3}}]},
  "health": true"#;
/// 偽のサーバが返す入力のトークン数 (`Done` の `prompt_tokens`)。
const FAKE_PROMPT_TOKENS: u64 = 100;

/// 偽のサーバの 1 つの答えの流し方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// `lead_ms` 待ってから、断片を続けて送る。
    Fast,
    /// 最初の断片の前に長く待つ (止めると断片が 1 つも届かない)。
    SlowStart,
    /// 最初の節 (`keys`) までを送ってから長く待つ (止めると、閉じた `keys` だけが届く)。
    KeysThenSlow,
}

/// 偽の llama-server: 型縛りの名前ごとに型に合う答え (区切りの呼び出し・ノートの鍵・事実の候補・訂正の検証) を、
/// 断片に分けて送る。答えの流し方は、要求の順に `script` から取る (無くなれば `Fast`)。`Fast` は最初の断片の前に
/// `lead_ms` 待ってから、残りを続けて送る (要求が飛んでいる時間を作り、注入の列を当てる)。
struct FakeLlm {
    info: ReplayClient,
    script: Mutex<VecDeque<Shape>>,
    pause_ms: u64,
    lead_ms: u64,
}

impl FakeLlm {
    fn new(script: Vec<Shape>, pause_ms: u64, lead_ms: u64) -> Arc<Self> {
        Arc::new(Self {
            info: Self::cassette(&[]),
            script: Mutex::new(script.into()),
            pause_ms,
            lead_ms,
        })
    }

    fn cassette(chats: &[String]) -> ReplayClient {
        ReplayClient::from_json(&format!(
            "{{{FAKE_PROPS}, \"chats\": [{}]}}",
            chats.join(", ")
        ))
        .expect("a cassette")
    }

    fn model_key() -> String {
        let meta = evorag_llm::ModelMeta {
            n_params: Some(1),
            size: Some(2),
            n_vocab: Some(3),
            n_ctx_train: None,
        };
        evorag_llm::model_key("/m/chat.gguf", &meta, "chat.gguf")
    }

    /// 要求の型縛りの名前に合う答え。
    fn answer(req: &ChatRequest) -> &'static str {
        let name = req
            .extra
            .get("response_format")
            .and_then(|f| f["json_schema"]["name"].as_str())
            .unwrap_or_default();
        match name {
            "b2_segment" => {
                r#"{"keys": ["週末の写真"], "units": [{"s": 1, "l": "world", "e": "self", "a": "hobby", "v": "写真", "m": "fact", "tn": "current", "old": "", "when": ""}], "corrections": []}"#
            }
            "note_keys" => r#"{"keys": ["週末の写真"]}"#,
            "fact_candidates" => r#"{"c": []}"#,
            "correction" => r#"{"target": "response", "old": "", "new": "", "e": ""}"#,
            _ => "了解しました。",
        }
    }

    /// 答え `text` を `shape` で流す再生の記録の 1 件 (`Done` の生成トークン数は断片の数)。
    fn events(&self, text: &str, shape: Shape) -> String {
        let chars: Vec<char> = text.chars().collect();
        let (head, tail): (Vec<String>, &[char]) = match shape {
            Shape::KeysThenSlow => {
                let cut = text
                    .find("\"units\"")
                    .map_or(chars.len() / 2, |i| text[..i].chars().count());
                (vec![chars[..cut].iter().collect()], &chars[cut..])
            }
            _ => (Vec::new(), &chars[..]),
        };
        let mut steps = Vec::new();
        let mut deltas = 0u64;
        for d in head {
            steps.push(json!({ "delta": d }));
            deltas += 1;
        }
        let wait = match shape {
            Shape::Fast => self.lead_ms,
            Shape::SlowStart | Shape::KeysThenSlow => self.pause_ms,
        };
        if wait > 0 {
            steps.push(json!({ "wait_ms": wait }));
        }
        // 断片の間は待たない (Windows の時計の粒度で、短い待ちが 15 ミリ秒ほどに延びるため)。
        for c in tail.chunks(12) {
            steps.push(json!({ "delta": c.iter().collect::<String>() }));
            deltas += 1;
        }
        steps.push(json!({ "done": {
            "prompt_tokens": FAKE_PROMPT_TOKENS,
            "completion_tokens": deltas,
        }}));
        json!({ "events": steps }).to_string()
    }
}

impl LlmClient for FakeLlm {
    fn health(&self) -> BoxFuture<'_, Result<(), LlmError>> {
        self.info.health()
    }

    fn server_info(&self) -> BoxFuture<'_, Result<ServerInfo, LlmError>> {
        self.info.server_info()
    }

    fn count_tokens<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<usize, LlmError>> {
        // 再生の記録は文字で数えるが、区切りの要求の上限 (04 §5.2.1) に入るように 4 文字を 1 トークンとみる。
        Box::pin(async move { Ok(text.chars().count().div_ceil(4)) })
    }

    fn chat(&self, req: ChatRequest) -> BoxFuture<'_, Result<Box<dyn ChatStream>, LlmError>> {
        let shape = self
            .script
            .lock()
            .expect("the script")
            .pop_front()
            .unwrap_or(Shape::Fast);
        let one = Self::cassette(&[self.events(Self::answer(&req), shape)]);
        Box::pin(async move { one.chat(req).await })
    }
}

/// 偽のサーバで 1 回流す。
async fn fake_run(engine: Engine, day: &Day, ops: Option<&Ops>, fake: Arc<FakeLlm>) -> Ran {
    let servers = Servers {
        chat: "http://127.0.0.1:9".into(),
        api_key: None,
        aux: None,
    };
    run_once(
        engine,
        day,
        ops,
        &|root| engine.seed_fake_probe(root, &FakeLlm::model_key(), "b1-test"),
        &|root| engine.config(root, &servers, Arc::new(SystemClock)),
        fake,
        None,
        Duration::from_secs(60),
    )
    .await
}

/// 数えの釣り合い: 始めた要求は、終わり方のどれか 1 つに数え、止めたものは残した・捨てたのどちらか。
fn assert_balanced(s: &Summary, what: &str) {
    assert_eq!(
        s.completed + s.stopped + s.dropped_other + s.errors,
        s.calls,
        "{what}: {s:?}"
    );
    assert_eq!(s.kept_partial + s.discarded, s.stopped, "{what}: {s:?}");
    assert_eq!(s.calls_by_role.values().sum::<usize>(), s.calls, "{what}");
    assert_eq!(
        s.generated_by_role.values().sum::<u64>(),
        s.generated_tokens,
        "{what}"
    );
    assert_eq!((s.dropped_other, s.errors), (0, 0), "{what}: {s:?}");
    // 入力のトークンは `Done` まで受け取った要求の分だけ (偽のサーバは `timings` を返さない)。
    assert_eq!(
        s.prompt_tokens,
        FAKE_PROMPT_TOKENS * s.completed as u64,
        "{what}"
    );
    assert_eq!(s.processed_tokens, s.prompt_tokens, "{what}");
    assert!(s.llm_ms >= s.busy_ms, "{what}: {s:?}");
}

/// 見本の会話と操作の注入の列のファイルを読み、列を種から生成し直して一致を確かめる。
///
/// verifies: AC-NFR-108-1 (BM-108 の見本と操作の注入の列を読み、列を生成し直して一致を確かめる)
#[test]
fn bm_108_sample_and_ops_files_are_read_and_the_ops_regenerate() {
    let day = Day::load(DAY_FILE);
    assert_eq!(day.version, 1);
    assert_eq!(day.tz_minutes, 9 * 60);
    assert_eq!(day.sessions.len(), 4);
    assert_eq!(day.user_turns(), 30, "09 §5.1: 20〜40 の発話");
    assert_eq!(day.sha256.len(), 64);
    // S1 は 2026-06-10T07:40:00+09:00 に始まり、11 番目のターンは 25 分の間の後。
    let s1 = &day.sessions[0];
    assert_eq!(s1.start_ms, 1_781_044_800_000);
    assert_eq!(
        s1.turns[10].at_ms - s1.turns[9].at_ms,
        1_500_000,
        "the 25-minute gap"
    );
    assert!(s1.turns.windows(2).all(|w| w[0].at_ms <= w[1].at_ms));

    let ops = Ops::load(OPS_FILE);
    assert_eq!(
        (ops.seed, ops.seeds, ops.count),
        (20_261_126, bm108::OPS_SEEDS, 120)
    );
    assert_eq!(ops.run_length(0), Some(Duration::from_millis(107_472)));
    assert_eq!(ops.run_length(119), Some(Duration::from_millis(4_133)));
    // 使い切ったら、同じ種で続きを生成する。
    let more = bm108::generate(ops.seed, &ops.quantiles_ms, 130);
    assert_eq!(&more[..120], &ops.listed[..]);
    assert_eq!(ops.run_length(125), Some(Duration::from_millis(more[125])));
    assert!(more.iter().all(|v| (3_000..=600_000).contains(v)));
    // 列を書き換えると、生成し直した列と合わないことが分かる。
    let mut bad = ops.clone();
    bad.listed[3] += 1;
    assert!(bad.check().is_err());
    // 注入の回の列: k = 0 はファイルの列のまま、k が 1 以上は種 seed + k から同じ手順で作る。回の数は変えられない。
    assert_eq!(ops.for_seed(0), ops);
    for k in 1..bm108::OPS_SEEDS {
        let other = ops.for_seed(k);
        assert_eq!(other.seed, ops.seed + k as u64);
        assert_eq!(other.quantiles_ms, ops.quantiles_ms);
        assert_eq!(other.check(), Ok(()), "the sequence of seed + {k}");
        assert_ne!(other.listed, ops.listed, "seed + {k}");
    }
    let mut fewer = ops.clone();
    fewer.seeds -= 1;
    assert!(fewer.check().is_err());
    assert_eq!(bm108::parse_time("1970-01-01T09:00:00+09:00"), Some(0));
    assert_eq!(
        bm108::parse_time("2000-03-01T00:00:00Z"),
        Some(951_868_800_000)
    );
}

/// 偽のサーバで、短い見本の流しが両方の流し方で最後まで動き、数えが釣り合い、記録の形が正しい (エンジンごと)。
///
/// verifies: AC-NFR-108-1 (BM-108 の道具: 偽のサーバで最後まで流れ、呼び出し・トークン・止めた・捨てた・partial を数え、BM-108.json の形で書く)
#[tokio::test(flavor = "multi_thread")]
async fn bm_108_runs_to_the_end_on_a_fake_server() {
    let day = Day::parse(SHORT_DAY).expect("the short day");
    // 偽のサーバの要求は数十ミリ秒 (最初の断片の前に 30 ミリ秒待つ) なので、列を 1/4000 にして注入を起こす (最初の
    // 値は 26 ミリ秒で、最初の要求の最中に当たる)。
    let ops = Ops::load(OPS_FILE).scaled(4000);
    for engine in Engine::all() {
        let what = engine.label();
        let summaries = Mutex::new(Vec::new());
        let runs = run_config("chat", &ops, None, async |ops| {
            let ran = fake_run(engine, &day, ops, FakeLlm::new(Vec::new(), 0, 30)).await;
            assert!(ran.settled, "{what}: {:?}", ran.summary);
            summaries
                .lock()
                .expect("the summaries")
                .push(ran.summary.clone());
            ran
        })
        .await;
        let summaries = summaries.into_inner().expect("the summaries");
        let (s, seeded) = summaries.split_first().expect("the uninterrupted run");
        assert!(s.calls >= 1, "{what}: background calls were made: {s:?}");
        assert_balanced(s, what);
        assert_eq!((s.injections, s.stopped), (0, 0), "{what}: {s:?}");
        assert_eq!(s.completed, s.calls, "{what}: {s:?}");
        assert_eq!(s.estimated_calls, 0, "{what}: {s:?}");
        assert!(s.generated_tokens > 0, "{what}: {s:?}");

        assert_eq!(seeded.len(), bm108::OPS_SEEDS, "{what}");
        for t in seeded {
            assert_balanced(t, what);
            // 止めて呼び直した分だけ、止めずに流したときより要求は減らない。
            assert!(t.completed >= s.completed.min(1), "{what}: {t:?}");
        }
        assert!(seeded[0].injections >= 1, "{what}: {:?}", seeded[0]);

        // 記録の形: 止めずに流した回・種ごとの注入の回・注入の回の合計。
        let v = report(
            engine,
            "chat",
            json!({ "chat": bm108::server_record(&*FakeLlm::new(Vec::new(), 0, 0)).await }),
            &day,
            &ops,
            runs,
        );
        let keys = |o: &Value| -> Vec<String> {
            let mut k: Vec<String> = o.as_object().expect("an object").keys().cloned().collect();
            k.sort();
            k
        };
        assert_eq!(
            keys(&v),
            [
                "date",
                "engine",
                "engine_commit",
                "evorag",
                "id",
                "judgement",
                "method",
                "models",
                "ops",
                "root_format",
                "runs",
                "sample",
                "setup",
                "tool_commit",
                "tool_sha256",
            ],
            "{what}"
        );
        assert_eq!(v["id"], "BM-108");
        assert_eq!(v["engine"], what);
        assert_eq!(
            v["models"]["chat"]["model_fp"].as_str().map(str::len),
            Some(12)
        );
        assert_eq!(v["sample"]["sessions"], 2);
        assert_eq!(v["sample"]["user_turns"], 4);
        assert_eq!(v["ops"]["seed"], 20_261_126);
        assert_eq!(v["ops"]["seeds"], bm108::OPS_SEEDS);
        assert_eq!(v["ops"]["provisional"], true);
        assert_eq!(v["ops"]["quantiles_ms"].as_array().map(Vec::len), Some(11));
        let r = &v["runs"][1];
        assert_eq!(
            keys(r),
            [
                "aux",
                "busy_ms",
                "calls",
                "calls_by_role",
                "completed",
                "config",
                "date",
                "discard_rate",
                "discarded",
                "dropped_other",
                "errors",
                "estimated_calls",
                "generated_by_role",
                "generated_tokens",
                "injections",
                "kept_partial",
                "llm_ms",
                "memory_model",
                "memory_model_fp",
                "mode",
                "processed_tokens",
                "prompt_tokens",
                "reasoning_deltas",
                "reasoning_ms",
                "seed",
                "settled",
                "stopped",
                "thinking_budget",
                "thinking_exhausted",
                "wall_ms",
            ],
            "{what}"
        );
        let runs = v["runs"].as_array().expect("the runs");
        assert_eq!(runs.len(), 1 + bm108::OPS_SEEDS + 1, "{what}");
        assert_eq!(runs[0]["mode"], "uninterrupted");
        assert_eq!(runs[0]["seed"], Value::Null);
        for (k, (r, t)) in runs[1..].iter().zip(seeded).enumerate() {
            assert_eq!(r["mode"], "ops");
            assert_eq!(r["seed"], 20_261_126 + k);
            assert_eq!(r["calls"], t.calls);
            assert_eq!(r["discarded"], t.discarded);
            assert_eq!(r["kept_partial"], t.kept_partial);
            assert_eq!(r["injections"], t.injections);
        }
        let pooled = &runs[1 + bm108::OPS_SEEDS];
        assert_eq!(pooled["mode"], "ops_pooled");
        assert_eq!(pooled["config"], "chat");
        assert_eq!(pooled["settled"], true);
        assert_eq!(
            pooled["seeds"].as_array().map(Vec::len),
            Some(bm108::OPS_SEEDS)
        );
        let sum = |f: fn(&Summary) -> usize| seeded.iter().map(f).sum::<usize>();
        assert_eq!(pooled["calls"], sum(|t| t.calls));
        assert_eq!(pooled["discarded"], sum(|t| t.discarded));
        assert_eq!(pooled["injections"], sum(|t| t.injections));
        assert_eq!(
            pooled["injections_by_seed"],
            json!(seeded.iter().map(|t| t.injections).collect::<Vec<_>>())
        );
        // 本文は書かない。
        let text = v.to_string();
        for s in &day.sessions {
            for turn in &s.turns {
                assert!(!text.contains(&turn.text), "{what}: no text in the record");
            }
        }
    }
}

/// 止めた要求のうち、`partial` の台帳に出力を残したものは捨てたに数えず、残さなかったものは捨てたに数える。
/// 1 つ目の要求は断片の届く前に止め (残せない)、2 つ目の要求は `keys` の節が閉じた後に止める (v0.5 は `partial`
/// に残し、旧エンジンは捨てる)。
///
/// verifies: AC-NFR-108-1 (止めた呼び出しの数と、そのうち出力を捨てた数。partial を残した呼び出しは捨てたに数えない)
#[tokio::test(flavor = "multi_thread")]
async fn bm_108_tells_kept_partials_from_discarded_calls() {
    let day = Day::parse(SHORT_DAY).expect("the short day");
    // 要求が飛んで 100 ミリ秒で止める、を 2 回。どちらも長い待ちの最中に当たる。
    let ops = Ops::fixed(vec![100, 100]);
    for engine in Engine::all() {
        let what = engine.label();
        let fake = FakeLlm::new(vec![Shape::SlowStart, Shape::KeysThenSlow], 5_000, 0);
        let ran = fake_run(engine, &day, Some(&ops), fake).await;
        let s = &ran.summary;
        assert!(ran.settled, "{what}: {s:?}");
        assert_balanced(s, what);
        assert_eq!((s.injections, s.stopped), (2, 2), "{what}: {s:?}");
        if engine.keeps_partials() {
            assert_eq!((s.kept_partial, s.discarded), (1, 1), "{what}: {s:?}");
        } else {
            assert_eq!((s.kept_partial, s.discarded), (0, 2), "{what}: {s:?}");
        }
        assert!(
            (s.discard_rate() - s.discarded as f64 / s.calls as f64).abs() < 1e-12,
            "{what}"
        );
        // 止めた要求の生成トークンは届いた断片の数で見積もる (1 つ目は 0、2 つ目は `keys` までの 1)。
        assert_eq!(s.estimated_calls, 2, "{what}: {s:?}");
        assert!(
            ran.wall_ms < 30_000,
            "{what}: stopped calls do not wait for the pause"
        );
    }
}

/// 思考の断片は本文の断片と別の列 (`reasoning_deltas`) に数え、思考の時間・思考で上限を使い切った要求・要求に
/// 付けた思考の予算も数える。生成トークンは思考の分を含めて数える (09 §5.1 の「v0.6 の足し」、06 §6.1)。
///
/// verifies: 09 §5.1 (BM-108 の思考の列), 06 §6.1 (裏の処理の数え方)
#[tokio::test]
async fn bm_108_counts_thinking_in_its_own_columns() {
    let thinks = json!({ "events": [
        { "reasoning": "a" }, { "wait_ms": 30 }, { "reasoning": "b" }, { "wait_ms": 30 },
        { "delta": "{}" },
        { "done": { "finish_reason": "stop", "prompt_tokens": 5, "completion_tokens": 3 } },
    ]})
    .to_string();
    let exhausted = json!({ "events": [
        { "reasoning": "a" }, { "reasoning": "b" }, { "reasoning": "c" },
        { "done": { "finish_reason": "length", "prompt_tokens": 5, "completion_tokens": 3 } },
    ]})
    .to_string();
    let plain = json!({ "events": [
        { "delta": "はい" },
        { "done": { "finish_reason": "stop", "prompt_tokens": 5, "completion_tokens": 1 } },
    ]})
    .to_string();
    let inner: Arc<dyn LlmClient> = Arc::new(FakeLlm::cassette(&[thinks, exhausted, plain]));
    let counter = Counter::new();
    let llm = Counting::wrap(inner, "memory", &counter);
    let request = |budget: Option<u64>| {
        let mut extra = evorag_llm::RequestExtra::new();
        if let Some(b) = budget {
            extra.insert("thinking_budget_tokens".into(), json!(b));
        }
        ChatRequest {
            messages: Vec::new(),
            generation: evorag_llm::Generation::default(),
            id_slot: None,
            model: None,
            extra,
        }
    };
    for budget in [Some(128), Some(128), None] {
        let mut stream = llm.chat(request(budget)).await.expect("a stream");
        while let Some(ev) = stream.next().await {
            ev.expect("an event");
        }
    }
    counter.detach();
    let s = counter.summary();
    assert_eq!(s.calls, 3);
    assert_eq!(s.reasoning_deltas, 5, "{s:?}");
    assert_eq!(s.generated_tokens, 7, "the thinking counts: {s:?}");
    assert_eq!(s.thinking_exhausted, 1, "{s:?}");
    assert!(s.reasoning_ms >= 50, "{s:?}");
    assert_eq!(
        (s.thinking_budget, s.thinking_budget_calls),
        (Some(128), 2),
        "{s:?}"
    );
    let row = s.record("memory", bm108::MODE_UNINTERRUPTED, 0, true);
    assert_eq!(row["reasoning_deltas"], 5);
    assert_eq!(row["thinking_exhausted"], 1);
    assert_eq!(
        row["thinking_budget"],
        json!({ "value": 128, "attached_calls": 2 })
    );
}

/// 種ごとの注入の回の数えたもの (試験の記録の材料)。
#[derive(Debug, Clone, Copy)]
struct Seeded {
    calls: usize,
    discarded: usize,
    generated: u64,
    injections: usize,
}

/// 試験の記録の 1 つの構成の行: 止めずに流した回 (生成トークン `generated`) と、種ごとの注入の回 (`ops(k)`)。要求の
/// 時間は、どの回も `llm_ms`。
fn fake_rows(
    config: &str,
    memory_model_fp: Value,
    (generated, llm_ms): (u64, u64),
    ops: impl Fn(usize) -> Seeded,
) -> Vec<Value> {
    let record = |mode: &str, seed: Value, s: Summary| {
        let mut r = s.record(config, mode, llm_ms, true);
        r["seed"] = seed;
        r["memory_model_fp"] = memory_model_fp.clone();
        r
    };
    let plain = Summary {
        calls: 5,
        completed: 5,
        generated_tokens: generated,
        llm_ms,
        ..Summary::default()
    };
    let mut rows = vec![record(bm108::MODE_UNINTERRUPTED, Value::Null, plain)];
    rows.extend((0..bm108::OPS_SEEDS).map(|k| {
        let c = ops(k);
        let s = Summary {
            calls: c.calls,
            completed: c.calls - c.discarded,
            stopped: c.discarded,
            discarded: c.discarded,
            generated_tokens: c.generated,
            llm_ms,
            injections: c.injections,
            ..Summary::default()
        };
        record(bm108::MODE_OPS, json!(20_261_126 + k), s)
    }));
    rows
}

/// 試験の記録 (見本と注入の列の情報は本物のファイルのもの)。
fn fake_record(engine: &str, runs: Vec<Value>) -> Value {
    json!({
        "id": "BM-108", "engine": engine, "date": "2026-12-02",
        "sample": Day::load(DAY_FILE).record(DAY_FILE),
        "ops": Ops::load(OPS_FILE).record(OPS_FILE),
        "tool_sha256": bm108::tool_sha256(),
        "models": {
            "chat": { "model_fp": "chat-fp", "build_info": "b1-test", "n_ctx": 16_384 },
            "embed": { "model_fp": "embed-fp", "build_info": "b1-test", "n_ctx": 8_192 },
            "rerank": { "model_fp": "rerank-fp", "build_info": "b1-test", "n_ctx": 8_192 },
        },
        "runs": runs,
    })
}

/// 試験の起点: 止めずに 10,000 トークン、注入の回は種ごとに 12,000 トークン (合計 120,000)。
fn fake_baseline() -> Value {
    let rows = fake_rows("chat", Value::Null, (10_000, 100_000), |_| Seeded {
        calls: 10,
        discarded: 3,
        generated: 12_000,
        injections: 3,
    });
    fake_record("v0.4.0", rows)
}

/// 試験の v0.5 の chat の行: 始めた呼び出しは種ごとに 5。始めの `discarding` 個の種だけ、注入が 1 回あって 1 回捨てた。
/// 生成トークンは、k = 9 の種だけ `last`、ほかは 5,000。
fn fake_chat(discarding: usize, last: u64) -> Vec<Value> {
    fake_rows("chat", Value::Null, (5_000, 45_000), |k| Seeded {
        calls: 5,
        discarded: usize::from(k < discarding),
        generated: if k == 9 { last } else { 5_000 },
        injections: usize::from(k < discarding),
    })
}

fn judged(record: &Value, baseline: &Value) -> Value {
    bm108::judge(record, baseline).expect("comparable records")
}

/// 注入の回は 10 個の種の合計で見る (種ごとの率では見ない)。
///
/// verifies: AC-NFR-108-1 (生成トークンが起点の 1/2 以下、捨てた ÷ 始めたが 10% 以下で合格。注入の回は 10 個の種の合計)
#[test]
fn bm_108_judges_the_pooled_injection_runs_against_the_baseline() {
    let baseline = fake_baseline();
    // 捨てた率は 5 ÷ 50 = 10% ちょうど (種ごとには 20% の種がある)。生成トークンは 60,000 ÷ 120,000 = 1/2 ちょうど
    // (種ごとには 1/2 を超える種がある)。
    let j = judged(&fake_record("v0.5", fake_chat(5, 15_000)), &baseline);
    assert_eq!(j["passed"], true, "{j}");
    assert_eq!(j["discard"], "ok");
    assert_eq!(
        j["injections"],
        json!({ "total": 5, "by_seed": [1, 1, 1, 1, 1, 0, 0, 0, 0, 0] })
    );
    let (plain, pooled) = (&j["rows"][0], &j["rows"][1]);
    assert_eq!(plain["mode"], "uninterrupted");
    assert_eq!(plain["generated_ratio"], 0.5);
    assert_eq!(plain["time_target_met"], true);
    assert_eq!(pooled["mode"], "ops_pooled");
    assert_eq!(pooled["generated_ratio"], 0.5);
    assert_eq!(pooled["llm_time_ratio"], 0.45);
    assert_eq!(pooled["discard_rate"], 0.1);

    // どちらも、合計で 1 つ超えれば不合格。
    let j = judged(&fake_record("v0.5", fake_chat(5, 15_001)), &baseline);
    assert_eq!(j["generated_ok"], false, "{j}");
    assert_eq!(j["passed"], false, "{j}");
    let j = judged(&fake_record("v0.5", fake_chat(6, 15_000)), &baseline);
    assert_eq!(j["discard"], "over", "{j}");
    assert_eq!(j["passed"], false, "{j}");

    // 止めずに流した回の比は、注入の回と別に見る。
    let mut talkative = fake_chat(1, 5_000);
    talkative[0]["generated_tokens"] = json!(5_001);
    let j = judged(&fake_record("v0.5", talkative), &baseline);
    assert_eq!(j["generated_ok"], false, "{j}");
    assert_eq!(j["discard_ok"], true, "{j}");
    assert_eq!(j["passed"], false, "{j}");

    // memory の構成は記録だけ (目標は起点の chat の構成の 1/3)。
    let mut both = fake_chat(1, 5_000);
    both.extend(fake_rows("memory", json!("abc"), (9_000, 30_000), |_| {
        Seeded {
            calls: 5,
            discarded: 5,
            generated: 9_000,
            injections: 5,
        }
    }));
    let j = judged(&fake_record("v0.5", both), &baseline);
    assert_eq!(j["rows"].as_array().map(Vec::len), Some(4));
    assert_eq!(j["rows"][2]["config"], "memory");
    assert_eq!(j["rows"][2]["time_target_met"], true, "30/100 <= 1/3");
    assert_eq!(j["passed"], true, "{j}");
}

/// 流し切れていない回が 1 つでもあれば (起点の側でも、memory の構成でも) 合格にせず、判定の行に理由を書く。
///
/// verifies: AC-NFR-108-1 (流し切れていない回があれば合格にしない)
#[test]
fn bm_108_does_not_pass_with_an_unsettled_run() {
    let baseline = fake_baseline();
    let mut rows = fake_chat(1, 5_000);
    rows.extend(fake_rows("memory", json!("abc"), (3_000, 20_000), |_| {
        Seeded {
            calls: 5,
            discarded: 0,
            generated: 3_000,
            injections: 1,
        }
    }));
    let ours = fake_record("v0.5", rows);
    let j = judged(&ours, &baseline);
    assert_eq!(
        (&j["settled_ok"], &j["passed"]),
        (&json!(true), &json!(true))
    );
    assert_eq!(j["rows"][1]["unsettled"], json!([]));

    let memory = 1 + bm108::OPS_SEEDS;
    // (起点の側か, 流し切れていない行, 判定の行, 理由に入る文字列)
    for (in_baseline, run, judged_row, why) in [
        (false, 0, 0, "this record: \"chat\" \"uninterrupted\""),
        (false, 4, 1, "20261129"),
        (false, memory + 2, 3, "this record: \"memory\""),
        (true, 0, 0, "the baseline: \"chat\" \"uninterrupted\""),
        (true, 10, 1, "20261135"),
    ] {
        let (mut ours, mut baseline) = (ours.clone(), baseline.clone());
        let side = if in_baseline {
            &mut baseline
        } else {
            &mut ours
        };
        side["runs"][run]["settled"] = json!(false);
        let j = judged(&ours, &baseline);
        assert_eq!(
            (&j["settled_ok"], &j["passed"]),
            (&json!(false), &json!(false))
        );
        // ほかの基準は満たしたまま。
        assert_eq!(
            (&j["generated_ok"], &j["discard_ok"]),
            (&json!(true), &json!(true))
        );
        let reason = j["rows"][judged_row]["unsettled"].to_string();
        assert!(reason.replace('\\', "").contains(why), "{why}: {reason}");
    }
}

/// 起点の指定: v0.5 のエンジンは、起点が無い・読めない・別のエンジンの記録でないと失敗にする。起点のエンジンだけ、
/// 起点が無くてよい (場所を指したなら、読めることは確かめる)。
///
/// verifies: AC-NFR-108-1 (起点が無いまま、判定なしで終わらない)
#[test]
fn bm_108_needs_a_readable_baseline_unless_the_engine_is_the_baseline() {
    let dir = TempDir::new("bm-108-baseline");
    let missing = dir.path().join("missing.json");
    let broken = dir.path().join("broken.json");
    std::fs::write(&broken, "{").expect("write the broken record");
    let good = dir.path().join("good.json");
    std::fs::write(&good, fake_baseline().to_string()).expect("write the baseline");

    for bad in [&missing, &broken] {
        for (named, default) in [(Some(bad.as_path()), &good), (None, bad)] {
            assert!(bm108::load_baseline(named, default, "v0.5", false).is_err());
        }
        assert!(bm108::load_baseline(Some(bad), &good, "v0.4.0", true).is_err());
    }
    let loaded = bm108::load_baseline(None, &good, "v0.5", false);
    assert_eq!(loaded, Ok(Some(fake_baseline())));
    // 判定するエンジン自身の記録は、起点にならない。
    assert!(bm108::load_baseline(Some(&good), &missing, "v0.4.0", false).is_err());
    // 起点のエンジン。
    assert_eq!(
        bm108::load_baseline(None, &missing, "v0.4.0", true),
        Ok(None)
    );
    assert_eq!(
        bm108::load_baseline(Some(&good), &missing, "v0.4.0", true),
        Ok(None)
    );
}

/// 道具の SHA-256 は、起点と v0.5 の作業ツリーに同じ中身で置く共通の 2 つのファイルだけで決まる (エンジンの口は
/// 入らない)。起点の作業ツリーでも同じ試験を流し、2 つのツリーの値が一致することを確かめる。
///
/// verifies: AC-NFR-108-1 (起点と新しい版で道具の SHA-256 が一致する)
#[test]
fn bm_108_tool_sha256_covers_only_the_files_shared_by_both_engines() {
    use sha2::{Digest, Sha256};
    let tests = bm108::workspace_root().join("crates/evorag-core/tests");
    let mut shared = Vec::new();
    for file in ["bm108/mod.rs", "live_background.rs"] {
        shared.extend(std::fs::read(tests.join(file)).expect("a tool file"));
    }
    assert_eq!(bm108::tool_sha256(), bm108::hex(&Sha256::digest(&shared)));
}

/// 10 個の種のどれでも注入が起きなければ、捨てた率は測れていないので合格にしない。
///
/// verifies: AC-NFR-108-1 (注入の合計が 0 なら合格にしない)
#[test]
fn bm_108_does_not_pass_without_any_injection() {
    let j = judged(&fake_record("v0.5", fake_chat(0, 5_000)), &fake_baseline());
    assert_eq!(j["generated_ok"], true, "{j}");
    assert_eq!(j["injections"]["total"], 0);
    assert_eq!(j["discard"], "not_measured");
    assert_eq!(j["discard_ok"], false, "{j}");
    assert_eq!(j["passed"], false, "{j}");
}

/// 種の欠け・差し替え・重複のある記録と、比べられない起点 (種 1 つの古い形・種や十分位や見本の違い) は断る。
///
/// verifies: AC-NFR-108-1 (種を外した記録と、比べられない起点の記録は判定しない)
#[test]
fn bm_108_refuses_dropped_seeds_and_mismatched_baselines() {
    let baseline = fake_baseline();
    let ours = fake_record("v0.5", fake_chat(1, 5_000));
    assert!(bm108::judge(&ours, &baseline).is_ok());
    let refused = |record: &Value, baseline: &Value, why: &str| {
        let e = bm108::judge(record, baseline).expect_err(why);
        assert!(e.contains(why), "{why}: {e}");
    };
    let edited = |record: &Value, edit: fn(&mut Vec<Value>)| {
        let mut r = record.clone();
        edit(r["runs"].as_array_mut().expect("the runs"));
        r
    };

    let edits: [fn(&mut Vec<Value>); 3] = [
        // k = 0 の種を外す・別の種に差し替える・1 つの種を 2 回入れる。
        |runs| drop(runs.remove(1)),
        |runs| runs[1]["seed"] = json!(20_261_136),
        |runs| runs.push(runs[4].clone()),
    ];
    for edit in edits {
        refused(&edited(&ours, edit), &baseline, "no seed may be dropped");
        refused(&ours, &edited(&baseline, edit), "no seed may be dropped");
    }
    let no_plain = edited(&ours, |runs| drop(runs.remove(0)));
    refused(&no_plain, &baseline, "one uninterrupted run");

    // 種 1 つで取った古い形の起点 (`ops.seeds` も行の `seed` も無い) は、流す前の確かめでも断る。
    let mut old = edited(&baseline, |runs| {
        runs.truncate(2);
        for r in runs {
            r.as_object_mut().expect("a row").remove("seed");
        }
    });
    old["ops"].as_object_mut().expect("ops").remove("seeds");
    refused(&ours, &old, "old single-seed record");
    assert!(bm108::check_baseline(&old, &ours).is_err());

    for (part, key, other) in [
        ("ops", "seed", json!(1)),
        ("ops", "seeds", json!(5)),
        ("ops", "quantiles_ms", json!([1, 2])),
        ("sample", "sha256", json!("00")),
    ] {
        let mut b = baseline.clone();
        b[part][key] = other;
        refused(&ours, &b, &format!("its {part}.{key} is"));
    }

    // 道具とモデル (memory の役割のモデルは照合しない)。
    let mut b = baseline.clone();
    b["tool_sha256"] = json!("00");
    refused(&ours, &b, "its tool_sha256 is");
    for role in ["chat", "embed", "rerank"] {
        for key in ["model_fp", "build_info", "n_ctx"] {
            let why = format!("its models.{role}.{key} is");
            let mut b = baseline.clone();
            b["models"][role][key] = json!("other");
            refused(&ours, &b, &why);
            // どちらの記録もサーバの情報を読めていないなら、同じとはみなさない。
            let (mut a, mut b) = (ours.clone(), baseline.clone());
            a["models"][role][key] = Value::Null;
            b["models"][role][key] = Value::Null;
            refused(&a, &b, &why);
        }
        let mut b = baseline.clone();
        b["models"].as_object_mut().expect("models").remove(role);
        refused(&ours, &b, &format!("its models.{role}.model_fp is null"));
    }
    // 埋め込みとリランカーの無い構成どうしは比べられる。
    let (mut a, mut b) = (ours.clone(), baseline.clone());
    for r in [&mut a, &mut b] {
        let models = r["models"].as_object_mut().expect("models");
        models.retain(|role, _| role == "chat");
    }
    assert!(bm108::judge(&a, &b).is_ok());
}

/// 前の記録の行は、流し直した構成の分だけをまとめて置き換える (種ごとには差し替えない)。
#[test]
fn bm_108_keeps_other_memory_models_and_replaces_a_config_as_a_whole() {
    let per_config = 1 + bm108::OPS_SEEDS;
    let memory = |fp: &str| {
        fake_rows("memory", json!(fp), (3_000, 20_000), |_| Seeded {
            calls: 5,
            discarded: 0,
            generated: 3_000,
            injections: 0,
        })
    };
    let mut runs = fake_chat(1, 5_000);
    runs.extend(memory("abc"));
    let previous = fake_record("v0.5", runs);

    let other_model = fake_record("v0.5", memory("def"));
    let merged = bm108::merge_runs(Some(&previous), &other_model);
    assert_eq!(merged.len(), 3 * per_config);
    let again = fake_record("v0.5", fake_chat(2, 5_000));
    let merged = bm108::merge_runs(Some(&previous), &again);
    assert_eq!(merged.len(), 2 * per_config);
    assert_eq!(merged[per_config..], fake_chat(2, 5_000)[..]);

    // 別のエンジンの記録と、種 1 つの古い形の記録は持ち越さない。
    let base = fake_record("v0.4.0", memory("def"));
    assert_eq!(bm108::merge_runs(Some(&previous), &base).len(), per_config);
    let mut old = previous.clone();
    old["ops"].as_object_mut().expect("ops").remove("seeds");
    assert_eq!(
        bm108::merge_runs(Some(&old), &other_model).len(),
        per_config
    );
}
