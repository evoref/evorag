//! 区切りの鍵と単位の鍵を、変わった分だけ読んで作る (04 §5.5 の「変わった分だけ読む」、FR-320、AC-FR-320-2、09 §3.5.3
//! の「変わった分だけ読む」)。llama-server は記録の再生で置き換える (09 §3.3)。
//!
//! 会話は、コアを起動する前に根へ直接書いておく。台帳と導出は裏の処理で進める。会話の文と値は架空のもの。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use evorag_core::{Core, CoreConfig, KeyFingerprints, MemoryConfig, PromptLanguage};
use evorag_llm::Generation;
use evorag_llm::replay::ReplayClient;
use evorag_memory::{AssistantTurn, KIND_SESSION, KIND_TURN, ModelProbeBody, TurnState, Writes};
use evorag_store::testutil::{TempDir, raw_set_meta};
use evorag_store::{
    Envelope, OpenOptions, Read, Store, WriteOp, WriteRequest, Writer, WriterHandle, meta,
};
use evorag_types::api::{Command, Event};
use evorag_types::{Id, ManualClock, Timestamp, UuidV7Gen};
use tokio::sync::mpsc::UnboundedReceiver;

const NOW: i64 = 1_795_000_000_000;
const MIN: i64 = 60_000;
const WAIT: Duration = Duration::from_secs(30);

fn chat_key() -> String {
    let meta = evorag_llm::ModelMeta {
        n_params: Some(1),
        size: Some(2),
        n_vocab: Some(3),
        n_ctx_train: None,
    };
    evorag_llm::model_key("/m/chat.gguf", &meta, "chat.gguf")
}

/// 応答のモデル (記録の再生の llama-server)。`chats` は順に使う答え。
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

/// B2 の出力 (鍵と単位)。
fn output(keys: &[&str], units: &[String]) -> String {
    out(&format!(
        r#"{{"keys": {}, "units": [{}], "corrections": []}}"#,
        serde_json::to_string(keys).expect("keys"),
        units.join(", ")
    ))
}

/// コアを起動する前に、根に会話と点検の結果を書く口。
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
        let (kinds, plan) = evorag_memory::v06_root();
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
        .expect("open the root");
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
    fn pair(&self, session: Id, user: &str, reply: &str) {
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
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(at)));
    let mut aux = evorag_llm::RequestExtra::new();
    aux.insert(
        "chat_template_kwargs".into(),
        serde_json::json!({"enable_thinking": false}),
    );
    CoreConfig {
        data_root: root.to_path_buf(),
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
        embed: None,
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

async fn until(rx: &mut UnboundedReceiver<Event>, pred: impl Fn(&Event) -> bool) -> Event {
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

/// 起動して、裏の処理が落ち着くまで待つ。
async fn start(root: &Path, at: i64, llm: &ReplayClient) -> (Core, UnboundedReceiver<Event>) {
    let (core, rx, _) = Core::start(config(root, at), Arc::new(llm.clone()))
        .await
        .expect("start");
    core.settle().await;
    core.settle_background().await;
    (core, rx)
}

/// 起動して裏の処理が落ち着いたときの、鍵の索引の様子。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    /// 指紋のファイルの指紋 (組は除く)。
    segments: std::collections::BTreeMap<Id, String>,
    units: std::collections::BTreeMap<Id, String>,
    /// 索引に入れた区切りの鍵と単位の鍵の本文。
    segment_keys: Vec<(Id, Vec<String>)>,
    unit_keys: Vec<String>,
}

fn seen(core: &Core) -> Seen {
    let KeyFingerprints {
        segments, units, ..
    } = core.key_fingerprints();
    Seen {
        segments,
        units,
        segment_keys: core.indexed_segment_keys(),
        unit_keys: core.indexed_unit_key_texts(),
    }
}

/// 閉じた区切り 1 つ (2 往復) のセッション。
fn conversation(seed: &Seed, title: &str, lines: [&str; 4]) -> Id {
    let s = seed.session(title);
    seed.pair(s, lines[0], lines[1]);
    seed.pair(s, lines[2], lines[3]);
    s
}

/// 1 つのセッションを足しただけなら、区切りの鍵と単位の鍵は、足した区切りと単位だけを読んで作る。結果は、変わった分
/// の記録 (`index.changed`) を壊して全件から作り直したものと、指紋と鍵の本文で一致する。起動し直しただけなら何も
/// 読まない。
///
/// verifies: AC-FR-320-2, FR-320, 04 §5.5 (変わった分だけ読む (a)〜(c)・守り), 03 §3.1.1 (`index.changed`)
#[tokio::test(flavor = "multi_thread")]
async fn keys_built_from_the_changes_match_keys_built_from_everything() {
    let dir = TempDir::new("changed-keys");
    let root = dir.path().to_path_buf();
    {
        let seed = Seed::open(&root, NOW - 60 * MIN, 1);
        seed.probe();
        conversation(
            &seed,
            "暮らし",
            [
                "私は京都に住んでいます。",
                "京都はいい街ですね。",
                "週末は将棋を指します。",
                "将棋は奥が深いですね。",
            ],
        );
    }
    let llm = chat(&[output(
        &["京都の暮らし", "将棋の趣味"],
        &[unit(1, "residence", "京都"), unit(2, "hobby", "将棋")],
    )]);
    let (core, _rx) = start(&root, NOW - 50 * MIN, &llm).await;
    let first = seen(&core);
    let stats = core.ledger_stats();
    core.shutdown().await;
    assert_eq!(first.segment_keys.len(), 1, "{first:?}");
    assert_eq!(first.unit_keys.len(), 2, "{first:?}");
    assert!(stats.segment_key_reads.full >= 1, "{stats:?}");

    // 起動し直しただけ: 何も読まない ((a))。
    let (core, _rx) = start(&root, NOW - 40 * MIN, &chat(&[])).await;
    let again = seen(&core);
    let stats = core.ledger_stats();
    core.shutdown().await;
    assert_eq!(again, first);
    assert_eq!(stats.segment_key_reads.full, 0, "{stats:?}");
    assert_eq!(stats.unit_key_reads.full, 0, "{stats:?}");
    assert!(stats.segment_key_reads.none >= 1, "{stats:?}");
    assert_eq!(stats.segment_keys_changed + stats.unit_keys_changed, 0);

    // セッションを 1 つ足す: 足した区切りと単位だけを読む ((b))。
    {
        let seed = Seed::open(&root, NOW - 30 * MIN, 2);
        conversation(
            &seed,
            "仕事",
            [
                "仕事は図書館の司書です。",
                "司書は大切な仕事ですね。",
                "毎朝自転車で通っています。",
                "自転車は気持ちがいいですね。",
            ],
        );
    }
    let llm = chat(&[output(
        &["図書館の仕事", "自転車の通勤"],
        &[unit(1, "occupation", "司書"), unit(2, "commute", "自転車")],
    )]);
    let (core, _rx) = start(&root, NOW - 20 * MIN, &llm).await;
    let grown = seen(&core);
    let stats = core.ledger_stats();
    core.shutdown().await;
    assert_eq!(grown.segment_keys.len(), 2, "{grown:?}");
    assert!(grown.unit_keys.len() >= 3, "{grown:?}");
    assert_eq!(stats.segment_key_reads.full, 0, "{stats:?}");
    assert_eq!(stats.unit_key_reads.full, 0, "{stats:?}");
    assert!(stats.segment_key_reads.partial >= 1, "{stats:?}");
    assert!(stats.unit_key_reads.partial >= 1, "{stats:?}");
    assert!(
        stats.segment_key_reads.partial_items <= 2,
        "only the new segment: {stats:?}"
    );

    // 変わった分の記録を壊すと、全件を読んで同じものを作る ((c))。項目は入れ替えない。
    raw_set_meta(&root, meta::INDEX_CHANGED, "not json");
    let (core, _rx) = start(&root, NOW - 10 * MIN, &chat(&[])).await;
    let full = seen(&core);
    let stats = core.ledger_stats();
    core.shutdown().await;
    assert!(stats.segment_key_reads.full >= 1, "{stats:?}");
    assert!(stats.unit_key_reads.full >= 1, "{stats:?}");
    assert_eq!(full, grown, "the same fingerprints and keys");
    assert_eq!(
        stats.segment_keys_changed + stats.segment_keys_removed,
        0,
        "{stats:?}"
    );
    assert_eq!(
        stats.unit_keys_changed + stats.unit_keys_removed,
        0,
        "{stats:?}"
    );
}

/// セッションを消したときも、消した区切りと単位だけを読んで除く。結果は全件から作ったものと一致する。
///
/// verifies: AC-FR-320-2, 04 §5.5 (変わった分だけ読む「書く側」: セッションの削除), 04 §7.1
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_session_is_removed_from_the_changes_only() {
    let dir = TempDir::new("changed-keys-delete");
    let root = dir.path().to_path_buf();
    let gone = {
        let seed = Seed::open(&root, NOW - 60 * MIN, 1);
        seed.probe();
        conversation(
            &seed,
            "暮らし",
            [
                "私は京都に住んでいます。",
                "京都はいい街ですね。",
                "週末は将棋を指します。",
                "将棋は奥が深いですね。",
            ],
        );
        conversation(
            &seed,
            "仕事",
            [
                "仕事は図書館の司書です。",
                "司書は大切な仕事ですね。",
                "毎朝自転車で通っています。",
                "自転車は気持ちがいいですね。",
            ],
        )
    };
    let llm = chat(&[
        output(
            &["京都の暮らし", "将棋の趣味"],
            &[unit(1, "residence", "京都"), unit(2, "hobby", "将棋")],
        ),
        output(
            &["図書館の仕事", "自転車の通勤"],
            &[unit(1, "occupation", "司書"), unit(2, "commute", "自転車")],
        ),
    ]);
    let (core, mut rx) = start(&root, NOW - 50 * MIN, &llm).await;
    let before = seen(&core);
    assert_eq!(before.segment_keys.len(), 2, "{before:?}");
    let full_before = core.ledger_stats().segment_key_reads.full;
    core.command(Command::OpenSession { id: gone });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.command(Command::DeleteSession);
    until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    core.settle().await;
    core.settle_background().await;
    let after = seen(&core);
    let stats = core.ledger_stats();
    core.shutdown().await;
    assert_eq!(after.segment_keys.len(), 1, "{after:?}");
    assert_eq!(
        stats.segment_key_reads.full, full_before,
        "no full read after the deletion: {stats:?}"
    );

    raw_set_meta(&root, meta::INDEX_CHANGED, "not json");
    let (core, _rx) = start(&root, NOW - 10 * MIN, &chat(&[])).await;
    let full = seen(&core);
    core.shutdown().await;
    assert_eq!(full, after);
}
