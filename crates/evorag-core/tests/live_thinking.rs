//! 思考の分け方と、思考するモデルでの区切りの呼び出し (06 §3.3 の「思考の分け方」・§6.1、09 §3.4、AC-FR-516-4)。
//! 実際の llama-server が要るので、`cargo xtask live-llm` で明示したときだけ流す (`#[ignore]`)。
//!
//! - 接続先は環境変数 `EVORAG_LIVE_LLM_URL` (例: `http://127.0.0.1:8080`)。無ければ何もしない。API キーは
//!   `EVORAG_LIVE_LLM_API_KEY` (任意)。
//! - 期待する思考の型 (`none`・`off`・`kept`・`always`) は `EVORAG_LIVE_THINKING` で渡す (型は実際のモデルと
//!   llama-server の起動の引数で決まるため)。無ければ型を確かめずに結果を示すだけにする (区切りの呼び出しは確かめる)。
//!   3 つの型 (思考しない・思考を切れる・思考だけ) を確かめるには、モデルを替えて 3 回流す (08 §2.7 の合格条件 (13))。
//! - 流し方: 空のデータ根でコアを起動し、起動後の点検 (B2 の型の点検を含む) を流す。新しいセッションで 1 往復を
//!   話し (応答の経路で思考の本文が残らないことと、観測値の TTFT・思考の時間を見る)、時計を進めて区切りを閉じ、
//!   起動し直して裏の処理で区切りの呼び出し (B2) を流す。`complete` の台帳ができれば、区切りを作れたとする。
//! - 応答の要求には思考の予算 ([`REPLY_THINKING_BUDGET`]) を付ける (evorag は応答には付けないので、利用者と同じく
//!   `llm.chat.request_extra` に書く、06 §6.1)。それでも思考で上限を使い切った応答は、仕様どおりの失敗のターン
//!   (`error` が `thinking_exhausted`) として認める。
//!
//! verifies: AC-FR-516-4

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use evorag_core::{Core, CoreConfig, PromptLanguage};
use evorag_llm::{Endpoint, Generation, HttpClient, RequestExtra, RetryPolicy};
use evorag_memory::{TurnBody, TurnRole};
use evorag_store::testutil::TempDir;
use evorag_store::{OpenOptions, Store};
use evorag_types::api::{Command, Event, TurnStatus};
use evorag_types::{Clock, ManualClock, SystemClock, UuidV7Gen};

/// 区切りの呼び出しが出るまで待つ上限 (思考だけのモデルは、思考の分だけ長い)。
const SETTLE: Duration = Duration::from_secs(1_800);
/// 区切りが閉じるまで進める時間 (04 §5.2 の 10 分 + 余裕)。
const CLOSE: i64 = 11 * 60_000;
/// 応答の要求に付ける思考の予算 (生成の上限 4,096 の半分。残りを本文に残す)。
const REPLY_THINKING_BUDGET: u32 = 2_048;
/// 話す 1 文 (B2 の型の点検と同じ形の、単位になる文)。
const UTTERANCE: &str = "私は大阪に住んでいて、週末は将棋を指します。";

fn client(url: &str) -> Arc<HttpClient> {
    let key = std::env::var("EVORAG_LIVE_LLM_API_KEY").ok();
    Arc::new(
        HttpClient::new(
            Endpoint::new(url, key, false).expect("an endpoint"),
            RetryPolicy::default(),
        )
        .expect("a client"),
    )
}

fn config(root: &Path, clock: Arc<ManualClock>) -> CoreConfig {
    CoreConfig {
        data_root: root.to_path_buf(),
        config_file: None,
        evorag_version: env!("CARGO_PKG_VERSION").into(),
        prompt_language: PromptLanguage::Ja,
        prompt_language_explicit: true,
        // 応答の思考は切らない (思考するモデルの応答の経路を見る)。思考は予算で打ち切らせ、本文の分を残す。
        generation: Generation {
            temperature: 0.7,
            max_tokens: Some(4_096),
            ..Generation::default()
        },
        request_extra: reply_extra(),
        reserve_for_output: None,
        backup_dir: None,
        allow_unsafe_location: false,
        probe: evorag_core::Probe::system(),
        model_name: "live".into(),
        ignored_config: Vec::new(),
        embed: None,
        rerank: None,
        memory: Default::default(),
        // 思考を切る指定を設定に書かない (点検が足すかを決める)。
        aux_request_extra: RequestExtra::new(),
        probe_models: true,
        sleep: evorag_core::SleepConfig::immediate(),
        memory_enabled: true,
        precompute: false,
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::new(clock)),
    }
}

/// 応答の要求の付け足し (思考の予算だけ)。
fn reply_extra() -> RequestExtra {
    let mut e = RequestExtra::new();
    e.insert(
        evorag_core::probe::THINKING_BUDGET_KEY.into(),
        serde_json::json!(REPLY_THINKING_BUDGET),
    );
    e
}

/// 応答のターンの本体 (コアを閉じた後に読む)。
fn replies(root: &Path) -> Vec<TurnBody> {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let (kinds, plan) = evorag_memory::v05_root();
    let (store, _) = Store::open_with(
        OpenOptions {
            data_root: root.to_path_buf(),
            evorag_version: env!("CARGO_PKG_VERSION").into(),
            kinds,
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::new(clock)),
            config_file: None,
        },
        plan,
    )
    .expect("open the root");
    let r = store.read().expect("read");
    evorag_memory::list_sessions(&r, usize::MAX)
        .expect("sessions")
        .into_iter()
        .flat_map(|s| evorag_memory::session_turns(&r, s.envelope.id).expect("turns"))
        .map(|t| t.body)
        .filter(|t| t.role == TurnRole::Assistant)
        .collect()
}

/// 台帳の単位の数 (wire の形の `output.units` の要素の数)。
fn units(l: &evorag_memory::LedgerBody) -> usize {
    serde_json::to_value(l)
        .ok()
        .and_then(|v| {
            v.pointer("/output/units")
                .and_then(|u| u.as_array().map(Vec::len))
        })
        .unwrap_or(0)
}

/// verifies: AC-FR-516-4
#[ignore = "needs a real llama-server: run with cargo xtask live-llm"]
#[tokio::test(flavor = "multi_thread")]
async fn the_probe_sorts_how_the_model_thinks_and_segment_calls_write_a_ledger() {
    let Ok(url) = std::env::var("EVORAG_LIVE_LLM_URL") else {
        eprintln!("skipped: set EVORAG_LIVE_LLM_URL");
        return;
    };
    let want = std::env::var("EVORAG_LIVE_THINKING").ok();
    let dir = TempDir::new("live-thinking");
    let root = dir.path().join("a");
    let clock = Arc::new(ManualClock::new(SystemClock.now()));

    // 1. 起動後の点検と、1 往復。
    let started = Instant::now();
    let (core, mut rx, _) = Core::start(config(&root, clock.clone()), client(&url))
        .await
        .expect("start");
    core.settle().await;
    core.settle_background_within(SETTLE).await;
    let probe_time = started.elapsed();
    let p = core.probe_result("chat").expect("the chat model is probed");
    println!(
        "probe: thinking={:?} structured_ok={:?} aux_thinking_off={:?} b2_ok={:?} b2_reasoning={:?} \
         gen_tps={:?} error={:?} ({:.1} s)",
        p.thinking,
        p.structured_ok,
        p.aux_thinking_off,
        p.b2_ok,
        p.b2_reasoning,
        p.gen_tps,
        p.error,
        probe_time.as_secs_f64()
    );
    core.command(Command::NewSession {
        title: "live".into(),
    });
    let replied = Instant::now();
    let turn = tokio::time::timeout(SETTLE, async {
        loop {
            match rx.recv().await.expect("events") {
                Event::SessionOpened { .. } => core.command(Command::Send {
                    text: UTTERANCE.into(),
                    long_inputs: Vec::new(),
                }),
                Event::Token { text, .. } => {
                    assert!(!text.contains("<think>"), "thinking is not shown");
                }
                Event::ResponseFinished { turn, .. } => return turn,
                _ => {}
            }
        }
    })
    .await
    .expect("the reply finishes");
    println!(
        "reply: status={:?} chars={} ({:.1} s)",
        turn.status,
        turn.text.chars().count(),
        replied.elapsed().as_secs_f64()
    );
    core.settle_background_within(SETTLE).await;
    core.shutdown().await;

    // 2. 区切りを閉じて、区切りの呼び出し。
    clock.advance(CLOSE);
    let called = Instant::now();
    let (core, _rx, _) = Core::start(config(&root, clock.clone()), client(&url))
        .await
        .expect("restart");
    core.settle().await;
    core.settle_background_within(SETTLE).await;
    let ledgers = core.ledger_bodies();
    let halted = core.ledger_stats().halted;
    core.shutdown().await;
    for (_, l) in &ledgers {
        println!(
            "ledger: status={} units={} reasoning={:?} tokens={:?} n_ctx={:?}",
            l.status,
            units(l),
            l.reasoning,
            l.tokens,
            l.n_ctx
        );
    }
    println!(
        "segment calls: ledgers={} halted={halted:?} ({:.1} s)",
        ledgers.len(),
        called.elapsed().as_secs_f64()
    );
    let bodies = replies(&root);
    let reply_errors: Vec<Option<String>> = bodies.iter().map(|b| b.error.clone()).collect();
    for b in bodies {
        let o = b.obs.unwrap_or_default();
        println!(
            "reply obs: state={:?} ttft_ms={:?} reasoning_first_ms={:?} thinking_ms={:?} error={:?}",
            b.state,
            o.prefetch.and_then(|p| p.ttft_ms),
            o.reasoning_first_ms,
            o.thinking_ms,
            b.error
        );
        assert!(!b.text.contains("<think>"), "thinking is not saved");
    }

    if let Some(w) = &want {
        assert_eq!(p.thinking.as_deref(), Some(w.as_str()), "{p:?}");
    }
    assert_eq!(p.structured_ok, Some(true), "{p:?}");
    assert_eq!(p.b2_ok, Some(true), "{p:?}");
    // 応答は本文で終わるか、思考で上限を使い切った失敗のターン (06 §6.1 の仕様どおりの動き) のどちらか。
    match turn.status {
        TurnStatus::Completed => {}
        TurnStatus::Failed => assert_eq!(
            reply_errors,
            [Some("thinking_exhausted".to_owned())],
            "a failed reply is only allowed when the thinking used up the limit"
        ),
        other => panic!("the reply ended as {other:?}"),
    }
    assert_eq!(halted, None);
    assert!(
        ledgers.iter().any(|(_, l)| l.status == "complete"),
        "a segment ledger is written: {ledgers:?}"
    );
}
