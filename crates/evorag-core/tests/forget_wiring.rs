//! セッションの削除の後の、応答のモデルのスロットのキャッシュの消去 (04 §7.2 の llama-server の行、06 §4)。
//! llama-server は記録の再生で置き換える。試験の値は架空のもの。
//!
//! v0.4 の事実の忘れる (旧エンジンの `plan_forget`・`Core::forget_now`・`/forget` の事実の命令) を確かめていた試験は、
//! 旧エンジンと一緒に外した (M5.5)。v0.5 の根の忘れるは `unit_queries.rs`・`memory_cases.rs`・`doctor_deep.rs` が
//! 確かめる。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use evorag_core::rebind::DataRootModels;
use evorag_core::{Core, CoreConfig, PromptLanguage};
use evorag_llm::Generation;
use evorag_llm::replay::ReplayClient;
use evorag_memory::ModelProbeBody;
use evorag_store::testutil::TempDir;
use evorag_types::api::{Command, Event};
use evorag_types::{ManualClock, Timestamp, UuidV7Gen};
use tokio::sync::mpsc::UnboundedReceiver;

const T0: i64 = 1_762_650_000_000;

/// 待ち合わせの上限 (遅い CI でも足りるように、長めにする)。
const WAIT: Duration = Duration::from_secs(30);

/// 応答の llama-server (スロット 2 つ)。`chats` は順に使う答え。
fn chat(chats: &[String]) -> ReplayClient {
    ReplayClient::from_json(&format!(
        r#"{{
          "props": {{"build_info": "b1-test", "model_path": "/m/chat.gguf", "total_slots": 2,
                     "default_generation_settings": {{"n_ctx": 8192}}}},
          "models": {{"data": [{{"id": "test", "meta": {{"n_params": 1, "size": 2, "n_vocab": 3}}}}]}},
          "chats": [{}],
          "slots": [{{"id": 0, "is_processing": false}}, {{"id": 1, "is_processing": false}}]
        }}"#,
        chats.join(", ")
    ))
    .unwrap()
}

fn chat_key() -> String {
    let meta = evorag_llm::ModelMeta {
        n_params: Some(1),
        size: Some(2),
        n_vocab: Some(3),
        n_ctx_train: None,
    };
    evorag_llm::model_key("/m/chat.gguf", &meta, "test")
}

/// v0.5 の根に、応答のモデルの点検の結果 (型縛りを使える) を書いておく。
fn prepare(root: &Path) {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(T0 - 10_000_000)));
    let m = DataRootModels::open(
        root,
        evorag_core::RootFormat::V05,
        "0.0.6",
        clock.clone(),
        Arc::new(UuidV7Gen::with_seed(clock, 3)),
    )
    .unwrap();
    m.save_probe(&ModelProbeBody {
        role: "chat".into(),
        model_key: chat_key(),
        build_info: "b1-test".into(),
        structured_ok: Some(true),
        thinking_off: Some(true),
        ..ModelProbeBody::default()
    })
    .unwrap();
}

fn config(root: &Path, seed: u64, clock: Arc<ManualClock>) -> CoreConfig {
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
        aux_request_extra: Default::default(),
        probe_models: false,
        sleep: evorag_core::SleepConfig::immediate(),
        memory_enabled: true,
        precompute: true,
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, seed)),
    }
}

fn clock_at(ms: i64) -> Arc<ManualClock> {
    Arc::new(ManualClock::new(Timestamp::from_millis(ms)))
}

async fn until(rx: &mut UnboundedReceiver<Event>, pred: impl Fn(&Event) -> bool) -> Vec<Event> {
    let mut got = Vec::new();
    loop {
        let ev = tokio::time::timeout(WAIT, rx.recv())
            .await
            .expect("timed out waiting for an event")
            .expect("event channel closed");
        let stop = pred(&ev);
        got.push(ev);
        if stop {
            return got;
        }
    }
}

/// 裏の処理の要る手順と、次のターンの分の先の処理が無くなるまで待つ。
async fn settle(core: &Core) {
    core.settle_background_within(WAIT).await;
    core.settle_precompute().await;
}

async fn new_session(core: &Core, rx: &mut UnboundedReceiver<Event>) {
    core.command(Command::NewSession { title: "s".into() });
    until(rx, |e| matches!(e, Event::SessionOpened { .. })).await;
}

/// セッションを消した後も、応答のモデルのすべてのスロットにキャッシュの消去を求める (06 §4)。
///
/// verifies: 04 §7.2 (llama-server の行)、06 §4
#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_session_asks_to_erase_the_slot_caches() {
    let dir = TempDir::new("delete-erase");
    let root = dir.path();
    prepare(root);
    let llm = chat(&[]);
    let cfg = config(root, 7, clock_at(T0));
    let (core, mut rx, _) = Core::start(cfg, Arc::new(llm.clone())).await.unwrap();
    core.settle().await;
    settle(&core).await;
    new_session(&core, &mut rx).await;
    core.command(Command::DeleteSession);
    until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    core.settle().await;
    assert_eq!(llm.erased_slots(), [0, 1]);
    core.shutdown().await;
}

/// `llm.memory` を設定したときは、memory の役割のモデルのスロットにも消去を求める (06 §4、v0.5)。
///
/// verifies: 06 §4 (memory の役割のスロットの消去)
#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_session_also_erases_the_memory_role_slots() {
    let dir = TempDir::new("delete-erase-memory");
    let root = dir.path();
    prepare(root);
    let llm = chat(&[]);
    let memory = ReplayClient::from_json(
        r#"{
          "props": {"build_info": "b1-test", "model_path": "/m/memory.gguf", "total_slots": 3,
                    "default_generation_settings": {"n_ctx": 8192}},
          "models": {"data": [{"id": "memory", "meta": {"n_params": 1, "size": 9, "n_vocab": 3}}]}
        }"#,
    )
    .unwrap();
    let mut cfg = config(root, 7, clock_at(T0));
    cfg.memory.client = Some(Arc::new(memory.clone()));
    let (core, mut rx, _) = Core::start(cfg, Arc::new(llm.clone())).await.unwrap();
    core.settle().await;
    settle(&core).await;
    new_session(&core, &mut rx).await;
    core.command(Command::DeleteSession);
    until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    core.settle().await;
    assert_eq!(llm.erased_slots(), [0, 1]);
    // `/slots` に答えないので、`total_slots` から数える。
    assert_eq!(memory.erased_slots(), [0, 1, 2]);
    core.shutdown().await;
}
