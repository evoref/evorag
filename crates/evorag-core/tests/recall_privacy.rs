//! v0.5 の根の想起での private (04 §7.5 の「想起での private」、05 §3.4 の「添える直前のふるい分け」)。llama-server は
//! 記録の再生で置き換える (09 §3.3)。会話の文と値は架空のもの。

use std::path::Path;
use std::sync::Arc;

use evorag_core::{Core, CoreConfig, MemoryConfig, PromptLanguage, RootFormat};
use evorag_llm::Generation;
use evorag_llm::replay::ReplayClient;
use evorag_memory::{
    AssistantTurn, DirectiveBody, DirectiveOp, KIND_SESSION, KIND_TURN, ModelProbeBody,
    PrivateScope, TurnState, Writes,
};
use evorag_store::testutil::TempDir;
use evorag_store::{
    Envelope, OpenOptions, Read, Store, WriteOp, WriteRequest, Writer, WriterHandle,
};
use evorag_types::api::Event;
use evorag_types::{Id, ManualClock, Timestamp, UuidV7Gen};
use tokio::sync::mpsc::UnboundedReceiver;

const NOW: i64 = 1_795_000_000_000;
const MIN: i64 = 60_000;

fn chat_key() -> String {
    let meta = evorag_llm::ModelMeta {
        n_params: Some(1),
        size: Some(2),
        n_vocab: Some(3),
        n_ctx_train: None,
    };
    evorag_llm::model_key("/m/chat.gguf", &meta, "chat.gguf")
}

/// 応答のモデル (記録の再生の llama-server)。`chats` は順に使う答え (B2 の呼び出しと応答の両方)。
fn chat(chats: &[String]) -> ReplayClient {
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

/// 生成を終えた答え。
fn out(text: &str) -> String {
    format!(
        r#"{{"events": [{{"delta": {}}}, {{"done": {{"prompt_tokens": 120, "completion_tokens": 30}}}}]}}"#,
        serde_json::to_string(text).expect("a string")
    )
}

/// 単位の候補 1 つ (wire の形)。
fn unit(s: u32, a: &str, v: &str) -> String {
    format!(
        r#"{{"s": {s}, "l": "world", "e": "self", "a": "{a}", "v": "{v}", "m": "fact", "tn": "current", "old": "", "when": ""}}"#
    )
}

/// B2 の出力。
fn output(keys: &[&str], units: &[String]) -> String {
    out(&format!(
        r#"{{"keys": {}, "units": [{}], "corrections": []}}"#,
        serde_json::to_string(keys).expect("keys"),
        units.join(", ")
    ))
}

/// コアを起動する前に、v0.5 の根に会話・点検の結果・指示を書く口。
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

    fn session(&self, title: &str) -> Id {
        let (id, ops) = self.writes().create_session(title).expect("a session");
        self.write(ops);
        id
    }

    /// 往復 1 つ (発話と完了した応答)。1 秒ずつ時計を進める。
    fn pair(&self, session: Id, user: &str, reply: &str) -> Id {
        self.clock.advance(1_000);
        let s = self.get(KIND_SESSION, session);
        let (u, ops) = self.writes().user_turn(&s, user).expect("an utterance");
        self.write(ops);
        self.clock.advance(1_000);
        let s = self.get(KIND_SESSION, session);
        let ue = self.get(KIND_TURN, u);
        let (_, ops) = self
            .writes()
            .assistant_turn(
                &s,
                &ue,
                AssistantTurn {
                    state: TurnState::Completed,
                    text: reply.into(),
                    model_key: Some(chat_key()),
                    generation: None,
                    attached: Vec::new(),
                    error: None,
                    recall: None,
                    obs: None,
                },
            )
            .expect("a reply");
        self.write(ops);
        u
    }

    /// 点検の結果 (型縛りと B2 の型の点検に通った)。
    fn probe(&self) {
        let ops = self
            .writes()
            .save_probe(
                None,
                &ModelProbeBody {
                    role: "chat".into(),
                    model_key: chat_key(),
                    build_info: "b1-test".into(),
                    structured_ok: Some(true),
                    thinking_off: Some(true),
                    b2_ok: Some(true),
                    ..ModelProbeBody::default()
                },
            )
            .expect("a probe");
        self.write(ops);
    }

    /// 値の鍵 (04 §5.6) の 16 進 (忘れるの鍵が無ければ作る)。
    fn vk(&self, value: &str) -> String {
        let key = evorag_core::forget_key::ensure(&self.store, Some(&self.handle)).expect("a key");
        evorag_memory::value_key(key.key().expect("ready"), value).to_hex()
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

fn config(root: &Path, at: i64) -> CoreConfig {
    config_with(root, at, None)
}

fn config_with(root: &Path, at: i64, embed: Option<&ReplayClient>) -> CoreConfig {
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
async fn start(root: &Path, at: i64, llm: &ReplayClient) -> (Core, UnboundedReceiver<Event>) {
    let (core, rx, _) = Core::start(config(root, at), Arc::new(llm.clone()))
        .await
        .expect("start");
    core.hold(true);
    (core, rx)
}

/// 止めを解き、台帳・導出・プロファイルの手順が終わるまで待ってから、また止める。
async fn run_background(core: &Core) {
    core.hold(false);
    core.settle().await;
    core.settle_background().await;
    core.hold(true);
}

/// 往復の中に、この語を含む本文があるか。
fn mentions(exchanges: &[Vec<Id>], turn: Id) -> bool {
    exchanges.iter().any(|x| x.contains(&turn))
}

/// 「後継まで」の private の後に言った値: 導出が今の入力で済むまでは、その往復を想起から除く。台帳と導出が済むと
/// 添えるが、値は `[非表示]` になる。指示の前の値は、導き直す前から (今の指示の集合で当てて) 伏せる。
///
/// verifies: 04 §7.5 (想起での private), 05 §3.4 (添える直前のふるい分け)
#[tokio::test(flavor = "multi_thread")]
async fn successor_values_stay_out_of_recall_until_derived_and_are_hidden_after() {
    let dir = TempDir::new("recall-privacy");
    let root = dir.path().to_path_buf();
    let first = {
        let seed = Seed::open(&root, NOW - 90 * MIN, 1);
        seed.probe();
        let a = seed.session("住まい");
        seed.pair(a, "私は港南台に住んでいます。", "いい所ですね。")
    };
    let (core, _rx) = start(
        &root,
        NOW - 60 * MIN,
        &chat(&[output(&["港南台"], &[unit(1, "residence", "港南台")])]),
    )
    .await;
    run_background(&core).await;
    core.shutdown().await;

    // 後継まで効く private の指示を書き、その後のセッションで別の値を言う (台帳と導出はまだ)。
    let (later, other) = {
        let seed = Seed::open(&root, NOW - 30 * MIN, 9);
        let mut d = DirectiveBody::new(DirectiveOp::Private);
        d.entity = Some("self".into());
        d.aspect = Some("residence".into());
        d.vks = vec![seed.vk("港南台")];
        d.norm = Some(1);
        d.scope = Some(PrivateScope::Successors.name().to_owned());
        let (_, ops) = seed.writes().directive(&d).expect("a directive");
        seed.write(ops);
        seed.clock.advance(MIN);
        let b = seed.session("引っ越し");
        let later = seed.pair(b, "先月、汐見坂に引っ越しました。", "新しい街ですね。");
        let c = seed.session("別の話");
        (later, c)
    };
    let (core, _rx) = start(
        &root,
        NOW - 20 * MIN,
        &chat(&[output(&["汐見坂"], &[unit(1, "residence", "汐見坂")])]),
    )
    .await;
    core.settle().await;
    // 導出がまだ: 後の往復は想起の候補に出ない。前の往復は出るが、値は今の指示の集合で当てて伏せる。
    let found = core.eval_exchanges(other, "汐見坂に引っ越し", 10).await;
    assert!(!mentions(&found, later), "{found:?}");
    let found = core.eval_exchanges(other, "港南台に住んで", 10).await;
    assert!(mentions(&found, first), "{found:?}");
    let shown = core.masked_exchange(first).expect("the exchange");
    assert!(shown.iter().all(|t| !t.contains("港南台")), "{shown:?}");
    assert!(shown[0].contains("[非表示]"), "{shown:?}");

    // 台帳と導出が済むと、後の往復も候補に出て、値 (後継) は伏せる。
    run_background(&core).await;
    let found = core.eval_exchanges(other, "汐見坂に引っ越し", 10).await;
    assert!(mentions(&found, later), "{found:?}");
    let shown = core.masked_exchange(later).expect("the exchange");
    core.shutdown().await;
    assert!(shown.iter().all(|t| !t.contains("汐見坂")), "{shown:?}");
    assert!(shown[0].contains("[非表示]"), "{shown:?}");
}
