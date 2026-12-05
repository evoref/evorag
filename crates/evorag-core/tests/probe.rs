//! モデルの性質の点検 (06 §3.3、FR-514)。llama-server は記録の再生で置き換える (09 §3.3)。

use std::path::Path;
use std::sync::Arc;

use evorag_core::probe::{self, ProbeIssue};
use evorag_core::{Core, CoreConfig, PromptLanguage};
use evorag_llm::replay::ReplayClient;
use evorag_llm::{Generation, LlmClient};
use evorag_store::testutil::TempDir;
use evorag_types::api::Event;
use evorag_types::{ManualClock, Timestamp, UuidV7Gen};

/// 型縛りの課題に型どおりに答え、速さの課題に答える chat のサーバ。
const GOOD: &str = r#"
  {"events": [{"delta": "{\"n\": 3}"}, {"done": {}}]},
  {"events": [{"delta": "1"}, {"wait_ms": 20}, {"delta": " 2 3"},
              {"done": {"prompt_tokens": 300, "completion_tokens": 11}}]}"#;

/// 思考を出し、型縛りの出力が空になる chat のサーバ。
const BROKEN: &str = r#"
  {"events": [{"reasoning": "考え中"}, {"done": {}}]},
  {"events": [{"reasoning": "考え中"}, {"delta": "1 2 3"},
              {"done": {"prompt_tokens": 300, "completion_tokens": 11}}]}"#;

fn server(chats: &str, extra: &str) -> ReplayClient {
    ReplayClient::from_json(&format!(
        r#"{{
          "props": {{"build_info": "b1-test", "model_path": "/m/qwen.gguf", "total_slots": 1,
                     "default_generation_settings": {{"n_ctx": 8192}}}},
          "models": {{"data": [{{"id": "test", "meta": {{"n_params": 1, "size": 2, "n_vocab": 3}}}}]}},
          "chats": [{chats}]{extra}
        }}"#
    ))
    .unwrap()
}

fn config(root: &Path, seed: u64) -> CoreConfig {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(1_762_650_000_000)));
    let mut aux = evorag_llm::RequestExtra::new();
    aux.insert(
        "chat_template_kwargs".into(),
        serde_json::json!({"enable_thinking": false}),
    );
    CoreConfig {
        root_format: evorag_core::RootFormat::V05,
        data_root: root.to_path_buf(),
        config_file: None,
        evorag_version: "0.0.6".into(),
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
        embed: None,
        rerank: None,
        memory: Default::default(),
        aux_request_extra: aux,
        probe_models: true,
        sleep: evorag_core::SleepConfig::immediate(),
        memory_enabled: true,
        precompute: true,
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, seed)),
    }
}

/// verifies: AC-FR-514-1 (chat の点検: 型縛り・思考・速さ)
#[tokio::test]
async fn the_chat_probe_checks_structured_output_thinking_and_speed() {
    let llm = server(GOOD, "");
    let mut aux = evorag_llm::RequestExtra::new();
    aux.insert("x_aux".into(), serde_json::json!(1));
    let p = probe::chat(
        &llm,
        "k",
        "b",
        &aux,
        Some(1),
        probe::DEFAULT_REASONING_BUDGET,
    )
    .await;
    assert_eq!(p.structured_ok, Some(true));
    assert_eq!(p.thinking_off, Some(true));
    assert!(p.prompt_tps.is_some_and(|v| v > 0.0), "{p:?}");
    assert!(p.gen_tps.is_some_and(|v| v > 0.0), "{p:?}");
    assert_eq!(p.error, None);
    assert!(probe::issues(&p).is_empty());
    // 補助の呼び出しの設定を足し、型縛りの課題には型を付け、最後のスロットを使う。
    let reqs = llm.requests();
    assert_eq!(reqs.len(), 2);
    assert!(reqs.iter().all(|r| r.extra.contains_key("x_aux")));
    assert!(reqs.iter().all(|r| r.id_slot == Some(1)));
    assert!(reqs[0].extra.contains_key("response_format"));
    assert!(!reqs[1].extra.contains_key("response_format"));

    let p = probe::chat(
        &server(BROKEN, ""),
        "k",
        "b",
        &aux,
        None,
        probe::DEFAULT_REASONING_BUDGET,
    )
    .await;
    assert_eq!(p.structured_ok, Some(false));
    assert_eq!(p.thinking_off, Some(false));
    // v0.6: 思考を切る指定を足しても思考が出るので思考だけのモデル (`always`)。思考を切れないことは問題に数えず、
    // 思考の後の型縛りの出力が空なことだけを数える (06 §3.3)。
    assert_eq!(p.thinking.as_deref(), Some("always"));
    assert_eq!(probe::issues(&p), [ProbeIssue::StructuredBroken]);
}

/// 設定の指定では思考が出て型縛りの出力が空になり、思考を切る指定を足すと型どおりに答える chat のサーバ。
const THINKS_UNLESS_TOLD: &str = r#"
  {"events": [{"reasoning": "考え中"}, {"done": {"finish_reason": "length"}}]},
  {"events": [{"delta": "{\"n\": 3}"}, {"done": {}}]},
  {"events": [{"delta": "1"}, {"wait_ms": 20}, {"delta": " 2 3"},
              {"done": {"prompt_tokens": 300, "completion_tokens": 11}}]}"#;

/// verifies: AC-FR-422-1 (点検が思考を切る指定を足して確かめ直し、通れば記録して補助の呼び出しに足す)
#[tokio::test]
async fn the_chat_probe_adds_the_thinking_off_setting_when_it_helps() {
    let kwargs = "chat_template_kwargs";
    // 設定に思考を切る指定が無い: 足して確かめ直し、通ったことを記録する。
    let llm = server(THINKS_UNLESS_TOLD, "");
    let p = probe::chat(
        &llm,
        "k",
        "b",
        &evorag_llm::RequestExtra::new(),
        None,
        probe::DEFAULT_REASONING_BUDGET,
    )
    .await;
    assert_eq!(p.thinking_off, Some(true));
    assert_eq!(p.structured_ok, Some(true));
    assert_eq!(p.aux_thinking_off, Some(true));
    assert!(probe::issues(&p).is_empty());
    let reqs = llm.requests();
    assert_eq!(reqs.len(), 3);
    assert!(!reqs[0].extra.contains_key(kwargs));
    assert_eq!(
        reqs[1].extra.get(kwargs),
        Some(&serde_json::json!({"enable_thinking": false}))
    );
    // 速さの課題も、補助の呼び出しと同じ設定で流す。
    assert!(reqs[2].extra.contains_key(kwargs));
    // 補助の呼び出しの指定: 点検の結果から足す。設定に書いた指定は上書きしない。
    let none = evorag_llm::RequestExtra::new();
    assert_eq!(
        probe::aux_extra_with(&none, Some(&p)).get(kwargs),
        Some(&serde_json::json!({"enable_thinking": false}))
    );
    let mut own = evorag_llm::RequestExtra::new();
    own.insert(kwargs.into(), serde_json::json!({"enable_thinking": true}));
    assert_eq!(
        probe::aux_extra_with(&own, Some(&p)).get(kwargs),
        Some(&serde_json::json!({"enable_thinking": true}))
    );
    assert!(!probe::aux_extra_with(&none, None).contains_key(kwargs));

    // 設定に思考を切る指定があれば、確かめ直さない (利用者の指定を変えない)。
    let llm = server(BROKEN, "");
    let mut aux = evorag_llm::RequestExtra::new();
    aux.insert(kwargs.into(), serde_json::json!({"enable_thinking": false}));
    let p = probe::chat(&llm, "k", "b", &aux, None, probe::DEFAULT_REASONING_BUDGET).await;
    assert_eq!(p.aux_thinking_off, None);
    assert_eq!(p.thinking_off, Some(false));
    assert_eq!(llm.requests().len(), 2);
}

/// verifies: AC-FR-514-1 (embed と rerank の点検)
#[tokio::test]
async fn the_embed_and_rerank_probes_measure_dims_and_time() {
    let e = probe::embed(&server("", r#", "embed": {"dim": 8}"#), "k", "b").await;
    assert_eq!(e.dims, Some(8));
    assert!(e.embed_ms.is_some());
    assert_eq!(e.error, None);
    let r = probe::rerank(&server("", r#", "rerank": true"#), "k", "b").await;
    assert!(r.rerank6_ms.is_some());
    assert_eq!(r.error, None);
    // 答えないサーバでは失敗を記録する (埋め込み・リランカーが無いものとして動く)。
    let none = probe::embed(&server("", ""), "k", "b").await;
    assert!(none.dims.is_none() && none.error.is_some());
}

/// verifies: AC-FR-514-1 (起動の後に裏で点検し、結果を保存し、同じモデルでは繰り返さない)
#[tokio::test(flavor = "multi_thread")]
async fn the_core_probes_once_per_model_and_reports_issues() {
    let dir = TempDir::new("probe");
    let llm = Arc::new(server(BROKEN, ""));
    let (core, mut rx, _) = Core::start(config(dir.path(), 1), llm.clone() as Arc<dyn LlmClient>)
        .await
        .unwrap();
    core.settle_probe().await;
    let p = core.probe_result("chat").expect("probe saved");
    assert_eq!(p.thinking_off, Some(false));
    assert_eq!(llm.remaining(), 0);
    let mut issues = None;
    while let Ok(ev) = rx.try_recv() {
        if let Event::ProbeIssues {
            role,
            thinking_not_off,
            structured_broken,
        } = ev
        {
            issues = Some((role, thinking_not_off, structured_broken));
        }
    }
    // 思考を切れないことは問題にしない (思考だけのモデル、06 §3.3)。型縛りが壊れていることだけを知らせる。
    assert_eq!(issues, Some(("chat".to_owned(), false, true)));
    core.shutdown().await;

    // 同じモデル・同じ build_info では、次の起動で点検しない (NFR-101)。
    let again = Arc::new(server("", ""));
    let (core, _, _) = Core::start(config(dir.path(), 2), again.clone() as Arc<dyn LlmClient>)
        .await
        .unwrap();
    core.settle_probe().await;
    assert!(again.requests().is_empty());
    assert!(core.probe_result("chat").is_some());
    core.shutdown().await;
}

/// verifies: AC-FR-422-1 (v0.3 までの点検で思考を切れなかった chat は、思考を切る指定を試して点検し直す。
/// 試した後は、通らなくても繰り返さない)
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_probe_from_before_v0_4_is_redone_once() {
    let dir = TempDir::new("probe-stale");
    // 設定に思考を切る指定が無い構成で、v0.3 の形の点検の結果 (試していない) を残す。
    let no_kwargs = |seed| {
        let mut c = config(dir.path(), seed);
        c.aux_request_extra = evorag_llm::RequestExtra::new();
        c
    };
    let llm = Arc::new(server(BROKEN, ""));
    let (core, _, _) = Core::start(no_kwargs(1), llm.clone() as Arc<dyn LlmClient>)
        .await
        .unwrap();
    core.settle_probe().await;
    let p = core.probe_result("chat").expect("probe saved");
    // BROKEN は 2 つの答えしか持たない: 試した指定でも思考が出て、試したことが残る。
    assert_eq!(p.aux_thinking_off, Some(false));
    core.shutdown().await;
    // 試した記録があれば、次の起動で点検し直さない。
    let again = Arc::new(server("", ""));
    let (core, _, _) = Core::start(no_kwargs(2), again.clone() as Arc<dyn LlmClient>)
        .await
        .unwrap();
    core.settle_probe().await;
    assert!(again.requests().is_empty());
    core.shutdown().await;

    // 試していない記録 (v0.3 の点検) なら、点検し直して指定を足す。
    let stale = evorag_memory::ModelProbeBody {
        aux_thinking_off: None,
        ..p
    };
    {
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(1_762_650_000_001)));
        let m = evorag_core::rebind::DataRootModels::open(
            dir.path(),
            evorag_core::RootFormat::V05,
            "0.0.6",
            clock.clone(),
            Arc::new(UuidV7Gen::with_seed(clock, 9)),
        )
        .unwrap();
        m.save_probe(&stale).unwrap();
    }
    let fixed = Arc::new(server(THINKS_UNLESS_TOLD, ""));
    // 点検し直した結果が、残した記録より新しくなるように、時計を進めて開く。
    let later = {
        let mut c = no_kwargs(3);
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(1_762_650_000_002)));
        c.clock = clock.clone();
        c.ids = Arc::new(UuidV7Gen::with_seed(clock, 3));
        c
    };
    let (core, _, _) = Core::start(later, fixed.clone() as Arc<dyn LlmClient>)
        .await
        .unwrap();
    core.settle_probe().await;
    let p = core.probe_result("chat").expect("probe saved");
    assert_eq!(p.aux_thinking_off, Some(true));
    assert_eq!(p.thinking_off, Some(true));
    core.shutdown().await;
}
