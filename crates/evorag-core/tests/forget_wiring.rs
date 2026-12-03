//! セッションの削除の後の、応答のモデルのスロットのキャッシュの消去 (04 §7.2 の llama-server の行、06 §4) と、
//! v0.5 の根の忘れるの指示と合わないターン・当て直し・書き出しの伏せ字の印 (04 §7.2・§7.3、03 §11)。
//! llama-server は記録の再生で置き換える。試験の値は架空のもの。
//!
//! v0.4 の事実の忘れる (旧エンジンの `plan_forget`・`Core::forget_now`・`/forget` の事実の命令) を確かめていた試験は、
//! 旧エンジンと一緒に外した (M5.5)。そのうち、v0.5 の根と共有の経路 (合わないターンを除く `masking.rs` の
//! `excluded`・`withhold`、画面と要求の履歴、想起、埋め込み、書き出しの確かめ、当て直しの DB とジャーナルの層) を
//! 確かめていたものは、v0.5 の根の単位の忘れる (`ForgetUnit`) で書き直してここに置く。ほかの v0.5 の根の忘れるは
//! `unit_queries.rs`・`memory_cases.rs`・`doctor_deep.rs` が確かめる。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use evorag_core::export_checks::ExportFilter;
use evorag_core::rebind::DataRootModels;
use evorag_core::{Core, CoreConfig, MemoryConfig, PromptLanguage, RootFormat, StartReport};
use evorag_llm::Generation;
use evorag_llm::replay::ReplayClient;
use evorag_memory::{
    AssistantTurn, ChunkBody, EmbeddingBody, ForgetEnv, ForgetKey, KIND_CHUNK, KIND_EMBEDDING,
    KIND_SESSION, KIND_TURN, ModelProbeBody, REL_CHUNK_OF, TurnBody, TurnState, Writes,
};
use evorag_store::export::{ExportError, ExportOptions, export};
use evorag_store::testutil::TempDir;
use evorag_store::{
    BodyPatch, Envelope, JournalCut, OpenOptions, Read, RevSpan, Store, WriteOp, WriteRequest,
    Writer, WriterHandle, meta,
};
use evorag_types::api::{Command, Event, UnitAspect, UnitRef, UnitRow};
use evorag_types::{Clock, Id, ManualClock, Timestamp, UuidV7Gen};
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

// ---------------------------------------------------------------------------------------------------------------
// v0.5 の根: 忘れるの指示と合わないターン・当て直し・書き出しの伏せ字の印
// ---------------------------------------------------------------------------------------------------------------

/// 忘れる値 (ほかの本文と重ならない)。
const VALUE: &str = "汐見坂";
/// 値を含む発話 (1 文目が値の根拠)。
const LIVES: &str = "私は汐見坂に住んでいます。モンステラの水やりは、どれくらいの頻度がいい？";
const LIVES_REPLY: &str = "週に一度くらいが目安です。";
/// 想起の問い (伏せ字の後の本文にも残る語で引く)。
const ASK: &str = "モンステラの水やりの頻度";
const MARKER: &str = "[伏せ字]";
const NOW: i64 = 1_795_000_000_000;
const MIN: i64 = 60_000;

fn v05_chat_key() -> String {
    let meta = evorag_llm::ModelMeta {
        n_params: Some(1),
        size: Some(2),
        n_vocab: Some(3),
        n_ctx_train: None,
    };
    evorag_llm::model_key("/m/chat.gguf", &meta, "chat.gguf")
}

/// 応答のモデル (記録の再生の llama-server)。`chats` は順に使う答え (B2 の呼び出しと応答の両方)。
fn v05_chat(chats: &[String]) -> ReplayClient {
    ReplayClient::from_json(&format!(
        r#"{{
          "props": {{"build_info": "b1-test", "model_path": "/m/chat.gguf", "total_slots": 1,
                     "default_generation_settings": {{"n_ctx": 8192}}}},
          "models": {{"data": [{{"id": "chat.gguf", "meta": {{"n_params": 1, "size": 2, "n_vocab": 3}}}}]}},
          "health": true,
          "chats": [{}]
        }}"#,
        chats.join(", ")
    ))
    .expect("a cassette")
}

/// 埋め込みの llama-server。
fn embedder() -> ReplayClient {
    ReplayClient::from_json(
        r#"{
          "props": {"build_info": "b1-test", "model_path": "/m/emb.gguf", "total_slots": 4,
                    "default_generation_settings": {"n_ctx": 8192}},
          "models": {"data": [{"id": "emb", "meta": {"n_params": 5, "size": 6, "n_vocab": 7}}]},
          "embed": {"dim": 8}
        }"#,
    )
    .expect("a cassette")
}

/// 生成を終えた答え。
fn out(text: &str) -> String {
    format!(
        r#"{{"events": [{{"delta": {}}}, {{"done": {{"prompt_tokens": 120, "completion_tokens": 30}}}}]}}"#,
        serde_json::to_string(text).expect("a string")
    )
}

/// B2 の出力 (単位の候補 1 つ、wire の形)。
fn b2_output(key: &str, aspect: &str, value: &str) -> String {
    out(&format!(
        r#"{{"keys": [{}], "units": [{{"s": 1, "l": "world", "e": "self", "a": "{aspect}", "v": "{value}", "m": "fact", "tn": "current", "old": "", "when": ""}}], "corrections": []}}"#,
        serde_json::to_string(key).expect("a key"),
    ))
}

/// コアを閉じている間に、v0.5 の根を直接開く口。
struct Seed {
    store: Arc<Store>,
    handle: WriterHandle,
    thread: Option<std::thread::JoinHandle<()>>,
    clock: Arc<ManualClock>,
    ids: Arc<UuidV7Gen>,
}

impl Seed {
    fn open(root: &Path, at: i64, seed: u64) -> Self {
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(at)));
        let (kinds, plan) = evorag_memory::v05_root();
        let (store, _) = Store::open_with(
            OpenOptions {
                data_root: root.to_path_buf(),
                evorag_version: "0.5.0".into(),
                kinds,
                clock: clock.clone(),
                ids: Arc::new(UuidV7Gen::with_seed(clock.clone(), seed)),
                config_file: None,
            },
            plan,
        )
        .expect("open the v0.5 root");
        let store = Arc::new(store);
        let (writer, handle) = Writer::new(store.clone()).expect("a writer");
        let thread = std::thread::spawn(move || writer.run());
        Self {
            store,
            handle,
            thread: Some(thread),
            ids: Arc::new(UuidV7Gen::with_seed(clock.clone(), seed + 100)),
            clock,
        }
    }

    fn writes(&self) -> Writes<'_> {
        Writes {
            clock: &*self.clock,
            ids: &*self.ids,
        }
    }

    fn write(&self, ops: Vec<WriteOp>) {
        self.handle
            .submit_wait(WriteRequest::conversation(ops))
            .expect("write");
    }

    fn get(&self, kind: &str, id: Id) -> Envelope {
        match self.store.read().expect("read").get(kind, id).expect("get") {
            Some(Read::Ok(e)) => e,
            other => panic!("{kind} {id} is not readable: {other:?}"),
        }
    }

    fn exists(&self, kind: &str, id: Id) -> bool {
        self.store
            .read()
            .expect("read")
            .get(kind, id)
            .expect("get")
            .is_some()
    }

    /// ターンの本体と改訂の番号。
    fn turn(&self, id: Id) -> (TurnBody, u32) {
        let e = self.get(KIND_TURN, id);
        (
            e.body_as::<TurnBody>().expect("a turn"),
            evorag_memory::turn_rev(&e),
        )
    }

    /// ターンの本文を、規則を通さずに (改訂の番号を変えずに) 書き換える (DB の壊れの模擬。網羅の事例の `tamper`)。
    fn tamper(&self, id: Id, text: &str) {
        self.write(vec![WriteOp::Patch {
            kind: KIND_TURN.into(),
            id,
            fields: BodyPatch::new().set("text", &text).expect("a patch"),
            updated_at: None,
        }]);
    }

    /// 忘れるの鍵。
    fn key(&self) -> ForgetKey {
        self.store
            .meta(meta::FORGET_KEY)
            .expect("meta")
            .and_then(|h| ForgetKey::from_hex(&h))
            .expect("a forget key")
    }

    /// 忘れるの当て直しの DB の層 (`replay_forgets`) を、今の記録に当てた結果 (書かない)。
    fn replay(&self) -> evorag_memory::Replay {
        let key = self.key();
        let tx = self.store.read().expect("read");
        let env = ForgetEnv {
            key: Some(&key),
            marker: MARKER,
            ids: &*self.ids,
            now: self.clock.now(),
        };
        evorag_memory::replay_forgets(&tx, &env).expect("replay")
    }
}

impl Drop for Seed {
    fn drop(&mut self) {
        self.handle.shutdown();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn v05_config(root: &Path, at: i64, embed: Option<&ReplayClient>) -> CoreConfig {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(at)));
    let mut aux = evorag_llm::RequestExtra::new();
    aux.insert(
        "chat_template_kwargs".into(),
        serde_json::json!({"enable_thinking": false}),
    );
    CoreConfig {
        data_root: root.to_path_buf(),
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
        embed: embed.map(|e| Arc::new(e.clone()) as Arc<dyn evorag_llm::LlmClient>),
        rerank: None,
        memory: MemoryConfig::default(),
        aux_request_extra: aux,
        probe_models: false,
        sleep: evorag_core::SleepConfig::immediate(),
        memory_enabled: true,
        precompute: false,
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, (at / 1_000) as u64)),
    }
}

/// 裏の処理を止めて起動する。
async fn v05_start(
    root: &Path,
    at: i64,
    llm: &ReplayClient,
    embed: Option<&ReplayClient>,
) -> (Core, UnboundedReceiver<Event>, StartReport) {
    let (core, rx, report) = Core::start(v05_config(root, at, embed), Arc::new(llm.clone()))
        .await
        .expect("start");
    core.hold(true);
    (core, rx, report)
}

/// 止めを解き、裏の処理の手順が終わるまで待ってから、また止める。
async fn run_background(core: &Core) {
    core.hold(false);
    core.settle().await;
    core.settle_background_within(WAIT).await;
    core.hold(true);
}

async fn event_of(rx: &mut UnboundedReceiver<Event>, pred: impl Fn(&Event) -> bool) -> Event {
    loop {
        let ev = tokio::time::timeout(WAIT, rx.recv())
            .await
            .expect("an event in time")
            .expect("open");
        if pred(&ev) {
            return ev;
        }
    }
}

/// 単位の一覧の、辞書の属性 `aspect` の値の行。
fn value_rows(list: &evorag_types::api::UnitList, aspect: &str) -> Vec<UnitRef> {
    list.groups
        .iter()
        .filter(|g| g.aspect == UnitAspect::Dict(aspect.into()))
        .flat_map(|g| &g.rows)
        .filter_map(|r| match r {
            UnitRow::Value { key, .. } => Some(key.clone()),
            _ => None,
        })
        .collect()
}

/// 値を含む往復 (発話 [`LIVES`]) のある v0.5 の根を作り、台帳と導出を済ませてから、その単位を伏せ字で忘れる
/// (`ForgetUnit`、04 §7.1)。忘れた後は、裏の処理を止めたまま閉じる (伏せ字の後のチャンクは埋め込まない)。発話の
/// ターン・セッション・忘れる前のターンの封筒を返す。
async fn forgotten(root: &Path, embed: Option<&ReplayClient>) -> (Id, Id, Envelope) {
    let (turn, session, before) = {
        let seed = Seed::open(root, NOW - 90 * MIN, 1);
        let ops = seed
            .writes()
            .save_probe(
                None,
                &ModelProbeBody {
                    role: "chat".into(),
                    model_key: v05_chat_key(),
                    build_info: "b1-test".into(),
                    structured_ok: Some(true),
                    thinking_off: Some(true),
                    b2_ok: Some(true),
                    ..ModelProbeBody::default()
                },
            )
            .expect("a probe");
        seed.write(ops);
        let (session, ops) = seed.writes().create_session("住まい").expect("a session");
        seed.write(ops);
        seed.clock.advance(1_000);
        let s = seed.get(KIND_SESSION, session);
        let (turn, ops) = seed.writes().user_turn(&s, LIVES).expect("an utterance");
        seed.write(ops);
        seed.clock.advance(1_000);
        let s = seed.get(KIND_SESSION, session);
        let ue = seed.get(KIND_TURN, turn);
        let (_, ops) = seed
            .writes()
            .assistant_turn(
                &s,
                &ue,
                AssistantTurn {
                    state: TurnState::Completed,
                    text: LIVES_REPLY.into(),
                    model_key: Some(v05_chat_key()),
                    generation: None,
                    attached: Vec::new(),
                    error: None,
                    recall: None,
                    obs: None,
                },
            )
            .expect("a reply");
        seed.write(ops);
        (turn, session, seed.get(KIND_TURN, turn))
    };
    let llm = v05_chat(&[b2_output("住まい", "residence", VALUE)]);
    let (core, mut rx, _) = v05_start(root, NOW, &llm, embed).await;
    run_background(&core).await;
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } =
        event_of(&mut rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    let target = value_rows(&list, "residence")
        .into_iter()
        .next()
        .expect("the residence unit");
    let options = evorag_types::api::ForgetOptions {
        redact: true,
        history: false,
        echo: true,
        others: false,
    };
    core.command(Command::PreviewUnitForget {
        target: target.clone(),
        options,
    });
    let Event::UnitForgetPreviewInfo { preview } = event_of(&mut rx, |e| {
        matches!(e, Event::UnitForgetPreviewInfo { .. })
    })
    .await
    else {
        unreachable!()
    };
    core.command(Command::ForgetUnit {
        target,
        options,
        plan: preview.plan.expect("a plan"),
    });
    let ev = event_of(&mut rx, |e| {
        matches!(
            e,
            Event::UnitForgotten { .. } | Event::UnitForgetRejected { .. }
        )
    })
    .await;
    assert!(matches!(ev, Event::UnitForgotten { .. }), "{ev:?}");
    core.settle().await;
    core.shutdown().await;
    let seed = Seed::open(root, NOW + MIN, 2);
    let (body, rev) = seed.turn(turn);
    assert_eq!(rev, 1, "the utterance is redacted");
    assert!(!body.text.contains(VALUE), "{}", body.text);
    (turn, session, before)
}

/// ターン `turn` のチャンクの ID。
fn chunks_of(core: &Core, turn: Id) -> Vec<Id> {
    core.records(KIND_CHUNK)
        .into_iter()
        .filter(|e| e.body_as::<ChunkBody>().is_ok_and(|b| b.turn == turn))
        .map(|e| e.id)
        .collect()
}

/// 書き出したファイルの記録の ID (先頭の形式の行を除く)。
fn exported_ids(file: &Path) -> Vec<String> {
    std::fs::read_to_string(file)
        .expect("the export")
        .lines()
        .skip(1)
        .map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).expect("a line");
            v["id"].as_str().expect("an id").to_owned()
        })
        .collect()
}

/// `evorag export` と同じ関数で、`out` に書き出す。
fn export_to(root: &Path, out: &Path) -> Result<(), ExportError> {
    let checks = ExportFilter::new();
    let opts = ExportOptions {
        evorag_version: "0.5.0",
        now_ms: NOW,
        exclude: evorag_core::export_checks::EXPORT_EXCLUDED_KINDS,
        checks: &checks,
    };
    export(root, out, &opts).map(|_| ())
}

/// 本文が忘れるの指示と合わないターン (伏せ字の後の番号のまま、値を含む本文に壊れた) は、本文を変えずに残し、
/// 状態に示す。画面には本文を出さずに「確かめられない」とし、会話の履歴には伏せ字の印だけを送り (本文も値も
/// llama-server へ送らない)、そのチャンクを埋め込まない。
///
/// verifies: AC-FR-318-1, 04 §7.2 (合わないターン), 04 §7.3
#[tokio::test(flavor = "multi_thread")]
async fn a_mismatched_turn_is_withheld_from_the_history_the_view_and_embeddings() {
    let dir = TempDir::new("forget-withheld");
    let root = dir.path().to_path_buf();
    let first = embedder();
    let (turn, session, _) = forgotten(&root, Some(&first)).await;
    // 伏せ字の後の番号のまま、値を含む本文に戻す (DB の壊れの模擬)。
    Seed::open(&root, NOW + 2 * MIN, 3).tamper(turn, LIVES);

    let llm = v05_chat(&[out("了解です。")]);
    let emb = embedder();
    let (core, mut rx, report) = v05_start(&root, NOW + 10 * MIN, &llm, Some(&emb)).await;
    // 状態に示す。
    assert_eq!(report.forget.mismatched, [turn]);
    assert_eq!(core.forget_status().mismatched, [turn]);
    // 画面: 本文を出さずに「確かめられない」とする。
    let view = core.turns(session);
    let shown = view
        .iter()
        .find(|t| t.id == turn)
        .expect("the turn is listed");
    assert!(shown.unverified && shown.text.is_empty(), "{shown:?}");
    core.command(Command::OpenSession { id: session });
    let Event::SessionOpened { turns, .. } =
        event_of(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await
    else {
        unreachable!()
    };
    assert!(turns.iter().all(|t| !t.text.contains(VALUE)), "{turns:?}");
    assert!(turns.iter().any(|t| t.id == turn && t.unverified));
    // 会話の履歴: そのターンは伏せ字の印だけにして送る (本文も値も送らない)。
    core.command(Command::Send {
        text: "なるほど、覚えておきます".into(),
        long_inputs: Vec::new(),
    });
    let ev = event_of(&mut rx, |e| {
        matches!(e, Event::ResponseFinished { .. } | Event::Rejected { .. })
    })
    .await;
    assert!(matches!(ev, Event::ResponseFinished { .. }), "{ev:?}");
    run_background(&core).await;
    let sent: Vec<String> = llm
        .requests()
        .iter()
        .chain(llm.warm_requests().iter())
        .flat_map(|r| r.messages.iter().map(|m| m.content.clone()))
        .collect();
    assert!(!sent.is_empty());
    assert!(
        sent.iter()
            .all(|m| !m.contains(VALUE) && !m.contains("モンステラ")),
        "{sent:?}"
    );
    assert!(
        sent.iter().any(|m| m.contains(MARKER)),
        "the turn is sent as the marker: {sent:?}"
    );
    // 埋め込み: ほかのチャンクは埋め込み、合わないターンのチャンクは埋め込まない。
    assert!(emb.aux_calls().0 > 0, "other chunks are embedded");
    let chunks = chunks_of(&core, turn);
    assert!(!chunks.is_empty());
    let embedded: BTreeSet<Id> = core
        .records(KIND_EMBEDDING)
        .into_iter()
        .filter_map(|e| e.body_as::<EmbeddingBody>().ok().map(|b| b.target))
        .collect();
    assert!(
        chunks.iter().all(|c| !embedded.contains(c)),
        "a chunk of the mismatched turn was embedded"
    );
    core.shutdown().await;
    // 本文は変えない。
    assert_eq!(
        Seed::open(&root, NOW + 20 * MIN, 4).turn(turn).0.text,
        LIVES
    );
}

/// 本文が忘れるの指示と合わないターン (伏せ字の後の本文の値の外が壊れた) は、想起の候補と書き出しから除き、
/// `doctor` の数に示す。合わなくなる前は、伏せ字の後の往復を想起の候補にする (対照)。
///
/// verifies: AC-FR-318-1, 04 §7.2 (合わないターン), 03 §11 (書き出しの確かめ)
#[tokio::test(flavor = "multi_thread")]
async fn a_mismatched_turn_is_kept_out_of_recall_and_export() {
    let dir = TempDir::new("forget-mismatch");
    let root = dir.path().to_path_buf();
    let (turn, _, _) = forgotten(&root, None).await;
    let elsewhere = Id::from_bytes([7; 16]);
    // 対照: 合わなくなる前は、その往復を想起の候補にする。
    {
        let (core, _rx, report) = v05_start(&root, NOW + 2 * MIN, &v05_chat(&[]), None).await;
        assert!(report.forget.mismatched.is_empty());
        let found = core.eval_exchanges(elsewhere, ASK, 10).await;
        assert!(found.iter().any(|x| x.contains(&turn)), "{found:?}");
        core.shutdown().await;
    }
    // 伏せ字の後の番号のまま、本文を記録と合わないものにする (値の外の壊れ)。
    let tampered = {
        let seed = Seed::open(&root, NOW + 3 * MIN, 3);
        let text = seed.turn(turn).0.text.replace("私は", "僕は");
        seed.tamper(turn, &text);
        text
    };
    let llm = v05_chat(&[out("了解です。")]);
    let (core, mut rx, report) = v05_start(&root, NOW + 10 * MIN, &llm, None).await;
    assert_eq!(report.forget.mismatched, [turn]);
    assert_eq!(core.forget_status().mismatched, [turn]);
    let found = core.eval_exchanges(elsewhere, ASK, 10).await;
    assert!(found.iter().all(|x| !x.contains(&turn)), "{found:?}");
    // 応答の要求にも、その本文を添えない。
    core.command(Command::NewSession { title: "s".into() });
    event_of(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.command(Command::Send {
        text: format!("前に聞いた{ASK}、もう一度教えて"),
        long_inputs: Vec::new(),
    });
    let ev = event_of(&mut rx, |e| {
        matches!(e, Event::ResponseFinished { .. } | Event::Rejected { .. })
    })
    .await;
    let Event::ResponseFinished { turn: answer, .. } = ev else {
        panic!("{ev:?}")
    };
    assert_eq!(answer.sources, 0);
    let sent: String = llm
        .requests()
        .iter()
        .flat_map(|r| r.messages.iter().map(|m| m.content.clone()))
        .collect();
    assert!(!sent.contains("僕は"), "{sent}");
    core.shutdown().await;
    // 本文は変えない。
    assert_eq!(
        Seed::open(&root, NOW + 20 * MIN, 4).turn(turn).0.text,
        tampered
    );
    // 書き出しから除く。
    let outside = TempDir::new("forget-mismatch-out");
    let out = outside.path().join("export");
    export_to(&root, &out).expect("exported");
    let ids = exported_ids(&out.join("turn.jsonl"));
    assert!(!ids.is_empty());
    assert!(!ids.contains(&turn.to_string()), "{ids:?}");
    // doctor の数。
    let check = evorag_store::inspect::with_view(&root, |v| {
        evorag_core::export_checks::forget_check(v, Some("ja"))
    })
    .expect("a view")
    .flatten()
    .expect("a check");
    assert_eq!(check.mismatched, 1);
    assert!(!check.pending);
}

/// 当て直しの DB の層は、伏せ字の後の改訂の番号と合わないチャンク (`src_rev` が前の番号) とその埋め込み、今のチャンクの
/// 前の番号の埋め込みを消し、何度当てても同じ。本文が記録と合わないターンは、伏せ字にせずに合わないターンとして
/// 報告する。ジャーナルの層は、伏せ字の後の番号の `put` の行があり、前の行も残っているターンだけを書き直しの対象に
/// する。
///
/// verifies: AC-FR-307-4, 04 §7.2 (当て直しの一覧の 4、DB の層、ジャーナルの層の見つけ方), 03 §6
#[tokio::test(flavor = "multi_thread")]
async fn replay_drops_stale_derived_records_and_reports_mismatches() {
    let dir = TempDir::new("forget-replay");
    let root = dir.path().to_path_buf();
    let (turn, session, _) = forgotten(&root, None).await;
    let seed = Seed::open(&root, NOW + 2 * MIN, 3);
    assert!(!seed.replay().changed(), "the forget is applied already");
    // 今のチャンク (伏せ字の後の番号で作り直したもの)。
    let current: Vec<Id> = {
        let tx = seed.store.read().expect("read");
        evorag_memory::chunks_of(&tx, turn)
            .expect("chunks")
            .into_iter()
            .map(|(id, b)| {
                assert_eq!(b.src_rev, Some(1));
                id
            })
            .collect()
    };
    assert!(!current.is_empty());
    // 古い版が伏せ字の前の本文から作ったチャンク (`src_rev` が無い = 0) とその埋め込み、今のチャンクの前の番号の
    // 埋め込み。
    let (made, ops) = seed
        .writes()
        .chunks(
            &[],
            &[ChunkBody {
                turn,
                session,
                start: 0,
                end: 6,
                rules: 1,
                src_rev: None,
            }],
        )
        .expect("a chunk");
    seed.write(ops);
    let stale = made[0].0;
    let embedding = |target: Id, src_rev: Option<u32>| EmbeddingBody {
        target,
        unit: "chunk".into(),
        session,
        model_key: "emb".into(),
        dim: 2,
        key: None,
        src_rev,
        vk: None,
    };
    let (of_stale, ops) = seed
        .writes()
        .embedding(&embedding(stale, None), &[0.0, 1.0])
        .expect("an embedding");
    seed.write(ops);
    let (of_current, ops) = seed
        .writes()
        .embedding(&embedding(current[0], Some(0)), &[1.0, 0.0])
        .expect("an embedding");
    seed.write(ops);
    let r = seed.replay();
    assert!(r.changed());
    let mut deleted = r.deleted.clone();
    deleted.sort_unstable();
    let mut want = vec![stale, of_stale, of_current];
    want.sort_unstable();
    assert_eq!(deleted, want);
    assert!(r.mismatched.is_empty() && r.patched.is_empty(), "{r:?}");
    seed.write(r.ops);
    assert!(!seed.exists(KIND_CHUNK, stale));
    assert!(!seed.exists(KIND_EMBEDDING, of_stale));
    assert!(!seed.exists(KIND_EMBEDDING, of_current));
    assert!(current.iter().all(|c| seed.exists(KIND_CHUNK, *c)));
    assert!(!seed.replay().changed(), "idempotent");
    // 伏せ字の後の番号で、本文が記録と合わないターン。
    seed.tamper(turn, "別の本文");
    let r = seed.replay();
    assert_eq!(r.mismatched, [turn]);
    assert!(r.patched.is_empty());
    // ジャーナルの層: 伏せ字の後の番号 (1) の行があり、前の行も残っているときだけ。
    let tx = seed.store.read().expect("read");
    let cut = |min, max| {
        evorag_memory::journal_cuts(&tx, &|t| (t == turn).then_some(RevSpan { min, max }))
            .expect("cuts")
    };
    assert_eq!(cut(0, 1).get(&turn), Some(&JournalCut::Below(1)));
    assert!(cut(1, 1).is_empty(), "already rewritten");
    assert!(cut(0, 0).is_empty(), "no redacted line yet");
    let links = tx.links_to(turn, REL_CHUNK_OF).expect("links");
    assert_eq!(links.len(), current.len());
}

/// 書き出しは、伏せ字の印をデータ根のプロンプトの言語 (`meta` の `prompt.language`) で選ぶ。まだ伏せ字にしていない
/// ターン (当て直しが済んでいない) は、知っている言語ならその言語の印だけで突き合わせ (日本語の印で計画した伏せ字は、
/// 英語の印では本文と合わないので、合わないターンとして除いて書き出す)、言語の記録が無い・知らない値なら、どちらか
/// の印で合えば合うとみなす (日本語の印で当て直せるので、当て直しが済むまで書き出しを断る)。
///
/// verifies: AC-FR-318-1, 04 §7.3 (伏せ字の印とプロンプトの言語), 03 §11 (書き出しの確かめ)
#[tokio::test(flavor = "multi_thread")]
async fn export_picks_the_redaction_marker_by_the_prompt_language() {
    let dir = TempDir::new("forget-export-marker");
    let root = dir.path().to_path_buf();
    let (turn, _, before) = forgotten(&root, None).await;
    {
        // 伏せ字の前の本文 (番号 0) に戻す: 指示はあるが、ターンの伏せ字が当たっていない (当て直しの前)。
        let seed = Seed::open(&root, NOW + 2 * MIN, 3);
        seed.write(vec![WriteOp::Put(before)]);
        assert_eq!(seed.turn(turn).1, 0);
        assert_eq!(
            seed.store
                .meta(meta::PROMPT_LANGUAGE)
                .expect("meta")
                .as_deref(),
            Some("ja")
        );
    }
    let outside = TempDir::new("forget-export-marker-out");
    let export_as = |language: Option<&str>| {
        match language {
            Some(l) => evorag_store::testutil::raw_set_meta(&root, meta::PROMPT_LANGUAGE, l),
            None => evorag_store::testutil::raw_remove_meta(&root, meta::PROMPT_LANGUAGE),
        }
        let out: PathBuf = outside
            .path()
            .join(format!("export-{}", language.unwrap_or("none")));
        export_to(&root, &out)
            .map(|()| exported_ids(&out.join("turn.jsonl")).contains(&turn.to_string()))
    };
    // 日本語: 当て直せる (済んでいない) ので断る。
    assert!(matches!(
        export_as(Some("ja")),
        Err(ExportError::PendingForget)
    ));
    // 英語: 英語の印だけで突き合わせるので合わず、そのターンを除いて書き出す。
    assert!(
        !export_as(Some("en")).expect("exported"),
        "only the en marker counts"
    );
    // 知らない言語・記録が無い: どちらの印も数えるので、日本語の印で当て直せる。
    assert!(matches!(
        export_as(Some("xx")),
        Err(ExportError::PendingForget)
    ));
    assert!(matches!(export_as(None), Err(ExportError::PendingForget)));
}
