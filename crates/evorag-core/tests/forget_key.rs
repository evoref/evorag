//! `memory.forget_key` を作る時機とフェイルクローズ (03 §3.1.1)。llama-server は記録の再生で置き換える。

use std::path::Path;
use std::sync::Arc;

use evorag_core::forget_key::FactsKeyProblem;
use evorag_core::{Core, CoreConfig, PromptLanguage, StartReport};
use evorag_llm::Generation;
use evorag_llm::replay::ReplayClient;
use evorag_store::meta;
use evorag_store::testutil::{TempDir, raw_set_meta};
use evorag_types::{ManualClock, Timestamp, UuidV7Gen};

fn cassette() -> ReplayClient {
    ReplayClient::from_json(
        r#"{
          "props": {"build_info": "b1-test", "model_path": "/m/test.gguf", "total_slots": 1,
                    "default_generation_settings": {"n_ctx": 8192}},
          "models": {"data": [{"id": "test", "meta": {"n_params": 1, "size": 2, "n_vocab": 3}}]},
          "chats": []
        }"#,
    )
    .unwrap()
}

async fn start(root: &Path) -> (Core, StartReport) {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(1_762_650_000_000)));
    let config = CoreConfig {
        root_format: evorag_core::RootFormat::V05,
        data_root: root.to_path_buf(),
        config_file: None,
        evorag_version: "0.3.0".into(),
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
        aux_request_extra: Default::default(),
        probe_models: false,
        sleep: evorag_core::SleepConfig::immediate(),
        memory_enabled: true,
        precompute: true,
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, 7)),
    };
    let (core, _rx, report) = Core::start(config, Arc::new(cassette())).await.unwrap();
    core.settle().await;
    (core, report)
}

fn key_in(root: &Path) -> Option<String> {
    meta_in(root, meta::FORGET_KEY)
}

fn meta_in(root: &Path, key: &str) -> Option<String> {
    let (store, _) = evorag_store::Store::open_with(
        evorag_store::OpenOptions {
            data_root: root.to_path_buf(),
            evorag_version: "0.3.0".into(),
            kinds: evorag_memory::kinds_v05(),
            clock: Arc::new(ManualClock::new(Timestamp::from_millis(1_762_650_000_000))),
            ids: Arc::new(UuidV7Gen::with_seed(
                Arc::new(ManualClock::new(Timestamp::from_millis(1_762_650_000_000))),
                1,
            )),
            config_file: None,
        },
        evorag_store::migrate::FormatPlan::v05(),
    )
    .unwrap();
    store.meta(key).unwrap()
}

/// 書き出しを試す (`evorag export` と同じ確かめ)。
fn try_export(root: &Path) -> Result<(), evorag_store::export::ExportError> {
    let checks = evorag_core::export_checks::ExportFilter::new();
    let out = root.with_extension("export");
    let _ = std::fs::remove_dir_all(&out);
    let r = evorag_store::export::export(
        root,
        &out,
        &evorag_store::export::ExportOptions {
            evorag_version: "0.5.0",
            now_ms: 1_762_650_000_000,
            exclude: evorag_core::export_checks::EXPORT_EXCLUDED_KINDS,
            checks: &checks,
        },
    )
    .map(|_| ());
    let _ = std::fs::remove_dir_all(&out);
    r
}

/// 新しいデータ根では作り、次の起動では作り直さない。
#[tokio::test(flavor = "multi_thread")]
async fn the_key_is_created_once_on_the_first_writable_open() {
    let dir = TempDir::new("forget-key-core");
    let (core, report) = start(dir.path()).await;
    assert!(report.forget_key_created);
    assert_eq!(report.facts_disabled, None);
    assert!(core.facts_enabled());
    core.shutdown().await;
    let first = key_in(dir.path()).expect("a key");
    assert_eq!(first.len(), 64);
    assert!(
        first
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );

    let (core, report) = start(dir.path()).await;
    assert!(!report.forget_key_created);
    assert!(core.facts_enabled());
    core.shutdown().await;
    assert_eq!(key_in(dir.path()), Some(first));
}

/// DB の鍵とジャーナルの鍵が違えば、作り直さずに事実の機能を止める (フェイルクローズ)。
#[tokio::test(flavor = "multi_thread")]
async fn a_disagreeing_key_disables_facts_instead_of_making_a_new_one() {
    let dir = TempDir::new("forget-key-core-conflict");
    let (core, _) = start(dir.path()).await;
    core.shutdown().await;
    let other = "0".repeat(64);
    raw_set_meta(dir.path(), meta::FORGET_KEY, &other);

    let (core, report) = start(dir.path()).await;
    assert_eq!(report.facts_disabled, Some(FactsKeyProblem::Conflict));
    assert!(!report.forget_key_created);
    assert!(!core.facts_enabled());
    core.shutdown().await;
    assert_eq!(key_in(dir.path()), Some(other));
}

/// `memory.forget_key` が使えない起動では、忘れるの当て直しを鍵で済ませられないので、`forget.recheck` を消さず、
/// 書き出しを断り続ける。鍵が使えるようになった起動で当て直しを済ませ、印を消す。
///
/// verifies: 03 §3.1.1 (`forget.recheck`・フェイルクローズ), 03 §11 (private と忘れる: 印の間は書き出しを断る)
#[tokio::test(flavor = "multi_thread")]
async fn the_recheck_flag_stays_while_the_forget_key_is_unusable() {
    let dir = TempDir::new("forget-key-recheck");
    let (core, _) = start(dir.path()).await;
    core.shutdown().await;
    let key = key_in(dir.path()).expect("a key");
    // DB の鍵をジャーナルの鍵と食い違わせ (鍵が使えない)、印を立てる (restore・repair の後をまねる)。
    raw_set_meta(dir.path(), meta::FORGET_KEY, &"0".repeat(64));
    raw_set_meta(dir.path(), meta::FORGET_RECHECK, meta::FORGET_RECHECK_SET);

    let (core, report) = start(dir.path()).await;
    assert_eq!(report.facts_disabled, Some(FactsKeyProblem::Conflict));
    core.settle_background().await;
    core.shutdown().await;
    assert_eq!(
        meta_in(dir.path(), meta::FORGET_RECHECK).as_deref(),
        Some(meta::FORGET_RECHECK_SET),
        "the flag is kept"
    );
    let err = try_export(dir.path()).expect_err("refused");
    assert!(
        matches!(err, evorag_store::export::ExportError::PendingForget),
        "{err:?}"
    );

    // 鍵が合うように戻すと、次の起動で印が消え、書き出せる。
    raw_set_meta(dir.path(), meta::FORGET_KEY, &key);
    let (core, report) = start(dir.path()).await;
    assert_eq!(report.facts_disabled, None);
    core.settle_background().await;
    core.shutdown().await;
    assert_eq!(meta_in(dir.path(), meta::FORGET_RECHECK), None);
    try_export(dir.path()).expect("exported");
}
