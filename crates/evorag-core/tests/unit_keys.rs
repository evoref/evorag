//! 単位の鍵を語彙の索引に入れて想起に使う (04 §5.5、05 §3.2、v0.5 の根)。llama-server は記録の再生で置き換える
//! (09 §3.3)。
//!
//! 会話と指示は、コアを起動する前に v0.5 の根へ直接書いておく (v0.5 の根の忘れる・private の操作は M5.4 で入る)。
//! 応答の要求は、裏の処理を止めた (`hold`) まま送り、台帳と導出は止めを解いてから進める (再生の答えの順を決める
//! ため)。会話の文と値は架空のもの。

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use evorag_core::{Core, CoreConfig, MemoryConfig, PromptLanguage};
use evorag_llm::replay::ReplayClient;
use evorag_llm::{ChatRequest, Generation};
use evorag_memory::{
    AssistantTurn, DirectiveBody, DirectiveOp, KIND_SESSION, KIND_TURN, ModelProbeBody, TurnState,
    Writes,
};
use evorag_store::testutil::TempDir;
use evorag_store::{
    Envelope, OpenOptions, Read, Store, WriteOp, WriteRequest, Writer, WriterHandle,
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

    /// 値の鍵 (04 §5.6) の 16 進 (忘れるの鍵が無ければ作る)。
    fn vk(&self, value: &str) -> String {
        let key = evorag_core::forget_key::ensure(&self.store, Some(&self.handle)).expect("a key");
        evorag_memory::value_key(key.key().expect("ready"), value).to_hex()
    }

    /// 自分の属性 `aspect` の値 `value` の private の指示 (後継まで効く)。
    fn private(&self, aspect: &str, value: &str) {
        let key = evorag_core::forget_key::ensure(&self.store, Some(&self.handle)).expect("a key");
        let mut d = DirectiveBody::new(DirectiveOp::Private);
        d.entity = Some("self".into());
        d.aspect = Some(aspect.into());
        d.vks = vec![evorag_memory::value_key(key.key().expect("ready"), value).to_hex()];
        let (_, ops) = self.writes().directive(&d).expect("a directive");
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

/// 裏の処理を止めたまま発話し、応答を待つ。発話のターンの ID を返す。
async fn ask(core: &Core, rx: &mut UnboundedReceiver<Event>, text: &str) -> Id {
    core.command(Command::Send {
        text: text.into(),
        long_inputs: Vec::new(),
    });
    let Event::ResponseFinished { turn, .. } =
        until(rx, |e| matches!(e, Event::ResponseFinished { .. })).await
    else {
        unreachable!()
    };
    core.settle().await;
    core.settle_precompute().await;
    turn.reply_to.expect("an answer to the utterance")
}

async fn open_session(core: &Core, rx: &mut UnboundedReceiver<Event>, id: Id) {
    core.command(Command::OpenSession { id });
    until(rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.settle_precompute().await;
}

async fn new_session(core: &Core, rx: &mut UnboundedReceiver<Event>) {
    core.command(Command::NewSession {
        title: "新しい話".into(),
    });
    until(rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.settle_precompute().await;
}

/// 発話 `text` への応答の要求 (B2 の呼び出しと、次のターンの分の先の処理を除く)。
fn answer_request(llm: &ReplayClient, text: &str) -> ChatRequest {
    let found: Vec<ChatRequest> = llm
        .requests()
        .into_iter()
        .filter(|r| r.messages.last().is_some_and(|m| m.content.ends_with(text)))
        .collect();
    assert_eq!(found.len(), 1, "one answer request for {text}");
    found.into_iter().next().expect("a request")
}

/// 閉じた区切り 1 つ (2 往復) のセッション。
fn seed_basic(seed: &Seed) -> Id {
    let s = seed.session("暮らし");
    seed.pair(s, "私は京都に住んでいます。", "京都はいい街ですね。");
    seed.pair(s, "週末は将棋を指します。", "将棋は奥が深いですね。");
    s
}

/// 区切りの鍵を出さない B2 の出力 (単位だけ)。単位の鍵の当たりを区切りの鍵と見分けるため。
fn units_only(units: &[String]) -> String {
    output(&[], units)
}

/// 導き終えたら、辞書の属性の `world` の Live の単位の鍵が、単位の ID の項目として語彙の索引に入る。起動し直しても、
/// 指紋が合うので入れ替えない。
///
/// verifies: 04 §5.5 (単位の鍵の作り直し・単位の ID の項目), 04 §4 (手順 5)
#[tokio::test(flavor = "multi_thread")]
async fn unit_keys_are_indexed_after_the_derivation_and_kept_on_restart() {
    let dir = TempDir::new("unit-keys-basic");
    let root = dir.path().to_path_buf();
    {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.probe();
        seed_basic(&seed);
    }
    let llm = chat(&[units_only(&[
        unit(1, "residence", "京都"),
        unit(2, "hobby", "将棋"),
    ])]);
    let (core, _rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    let first = (core.indexed_unit_keys(), core.ledger_stats());
    core.shutdown().await;
    assert_eq!(first.0.len(), 2, "{first:?}");
    assert_eq!(first.1.unit_keys_changed, 2);

    let (core, _rx) = start(&root, NOW + MIN, &chat(&[])).await;
    run_background(&core).await;
    let again = (core.indexed_unit_keys(), core.ledger_stats());
    core.shutdown().await;
    assert_eq!(again.0, first.0, "the same items");
    assert_eq!(again.1.unit_keys_changed, 0, "not rebuilt: {:?}", again.1);
    assert_eq!(again.1.unit_keys_removed, 0);
}

/// 問いが単位の鍵 (「属性 値」の属性の名前) にだけ当たるとき、単位の根拠のターンの往復を添える。単位が private なら
/// 鍵が無いので添えない。
///
/// verifies: AC-FR-320-1 (private の単位は単位の鍵で引けない), 04 §5.5 (単位の鍵の指す往復), 05 §3.2 (単位の鍵で候補を
/// 集める), 05 §3.4 (単位は添えず往復を添える)
#[tokio::test(flavor = "multi_thread")]
async fn a_query_that_hits_only_a_unit_key_attaches_the_anchor_exchange() {
    const ASKED: &str = "私は京都に住んでいます。";
    const ANSWERED: &str = "京都はいい街ですね。";
    // 「residence」は会話の本文に無く、単位の鍵の本文 (「residence 京都」) にだけある。
    const QUERY: &str = "私の residence について前に話したことを教えて";
    for private in [false, true] {
        let dir = TempDir::new(&format!("unit-keys-hit-{private}"));
        let root = dir.path().to_path_buf();
        {
            let seed = Seed::open(&root, NOW - 30 * MIN, 1);
            seed.probe();
            if private {
                seed.private("residence", "京都");
            }
            let s = seed.session("住まい");
            seed.pair(s, ASKED, ANSWERED);
        }
        let llm = chat(&[
            units_only(&[unit(1, "residence", "京都")]),
            out("覚えています"),
        ]);
        let (core, mut rx) = start(&root, NOW, &llm).await;
        run_background(&core).await;
        assert_eq!(core.indexed_unit_keys().len(), usize::from(!private));
        new_session(&core, &mut rx).await;
        ask(&core, &mut rx, QUERY).await;
        core.shutdown().await;

        let req = answer_request(&llm, QUERY);
        let user_side: String = req
            .messages
            .iter()
            .filter(|m| m.role != evorag_llm::Role::System)
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if private {
            assert!(!user_side.contains(ANSWERED), "{user_side}");
        } else {
            assert!(
                user_side.contains(ASKED) && user_side.contains(ANSWERED),
                "{user_side}"
            );
            assert!(
                !user_side.contains("residence 京都"),
                "the key itself is not attached: {user_side}"
            );
        }
    }
}

/// 自由記述の属性の単位からは鍵を作らない (v0.6 の単位の索引で引く)。
///
/// verifies: AC-FR-320-1 (範囲は v0.5 と同じ), 04 §5.5 (単位の鍵の範囲)
#[tokio::test(flavor = "multi_thread")]
async fn free_attribute_units_have_no_unit_key() {
    let dir = TempDir::new("unit-keys-free");
    let root = dir.path().to_path_buf();
    {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.probe();
        seed_basic(&seed);
    }
    // 辞書に無い属性 (自由記述) の単位。値は根拠の文にある。
    let free = r#"{"s": 2, "l": "world", "e": "self", "a": "週末の過ごし方", "v": "将棋", "m": "fact", "tn": "current", "old": "", "when": ""}"#;
    let llm = chat(&[units_only(&[unit(1, "residence", "京都"), free.to_owned()])]);
    let (core, _rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    let stats = core.ledger_stats();
    let keys = core.indexed_unit_keys();
    core.shutdown().await;
    assert_eq!(
        stats.derived_units,
        Some(2),
        "the free unit exists: {stats:?}"
    );
    assert_eq!(keys.len(), 1, "{keys:?} {stats:?}");
}

/// セッションを消すと、そのセッションだけを根拠とする単位の鍵が索引から消える。
///
/// verifies: 04 §5.5 (作り直し), 04 §7.1 (削除)
#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_session_removes_its_unit_keys() {
    let dir = TempDir::new("unit-keys-delete");
    let root = dir.path().to_path_buf();
    let session = {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.probe();
        seed_basic(&seed)
    };
    let llm = chat(&[units_only(&[
        unit(1, "residence", "京都"),
        unit(2, "hobby", "将棋"),
    ])]);
    let (core, mut rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    assert_eq!(core.indexed_unit_keys().len(), 2);
    open_session(&core, &mut rx, session).await;
    core.command(Command::DeleteSession);
    until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    core.settle().await;
    // 消した単位の項目は、削除の依頼の直後に索引から除く (裏の処理を待たない)。
    assert!(core.indexed_unit_keys().is_empty());
    run_background(&core).await;
    let left = core.indexed_unit_keys();
    core.shutdown().await;
    assert!(left.is_empty(), "{left:?}");
}

/// 導出が今の入力で済んでいない (指示が増えたのに導き直せない) 間は、単位の鍵をすべて外す (古い単位の private の
/// 印を信じない)。導き終えたら、private でない単位の鍵だけを入れ直す。
///
/// verifies: 04 §5.5 (単位の鍵のフェイルクローズ。区切りの鍵の「導出の後に移した細目」と同じ)
#[tokio::test(flavor = "multi_thread")]
async fn unit_keys_are_withdrawn_until_the_units_are_derived_again() {
    let dir = TempDir::new("unit-keys-closed");
    let root = dir.path().to_path_buf();
    {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.probe();
        seed_basic(&seed);
    }
    let llm = chat(&[units_only(&[
        unit(1, "residence", "京都"),
        unit(2, "hobby", "将棋"),
    ])]);
    let (core, _rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    assert_eq!(core.indexed_unit_keys().len(), 2);
    core.shutdown().await;
    {
        let seed = Seed::open(&root, NOW + MIN, 9);
        seed.private("hobby", "将棋");
    }
    // 導出を失敗させたまま起動する: 記録した導出の指紋の成分 (指示の件数) が今と合わない。
    let (core, _rx) = start(&root, NOW + 2 * MIN, &chat(&[])).await;
    core.inject_derive(1_000, None, None);
    core.hold(false);
    // 導出の手順は失敗し続けるので、裏の処理は落ち着かない。項目が外れるまで待つ。
    let started = std::time::Instant::now();
    while !core.indexed_unit_keys().is_empty() && started.elapsed() < WAIT {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let closed = core.indexed_unit_keys();
    let stats = core.ledger_stats();
    core.shutdown().await;
    assert!(closed.is_empty(), "withdrawn: {closed:?}");
    assert_eq!(stats.derive_runs, 0, "the derivation failed: {stats:?}");

    let (core, _rx) = start(&root, NOW + 3 * MIN, &chat(&[])).await;
    run_background(&core).await;
    let back = core.indexed_unit_keys();
    core.shutdown().await;
    assert_eq!(back.len(), 1, "only the unit that is not private: {back:?}");
}

/// 埋め込みのサーバ (文字の bi-gram から作る決定的なベクトル)。
fn embedder() -> ReplayClient {
    ReplayClient::from_json(
        r#"{
          "props": {"build_info": "b1-test", "model_path": "/m/emb-9.gguf", "total_slots": 4,
                    "default_generation_settings": {"n_ctx": 8192}},
          "models": {"data": [{"id": "emb", "meta": {"n_params": 5, "size": 9, "n_vocab": 7}}]},
          "embed": {"dim": 64}
        }"#,
    )
    .expect("an embedder")
}

/// 埋め込みのサーバつきで起動し、裏の処理が落ち着いたときの単位の鍵の項目と行。
async fn run_embedded(root: &Path, at: i64, llm: &ReplayClient) -> (Vec<Id>, BTreeSet<Id>) {
    let (core, _rx, _) = Core::start(
        config_with(root, at, Some(&embedder())),
        Arc::new(llm.clone()),
    )
    .await
    .expect("start");
    core.settle().await;
    core.settle_background().await;
    let seen = (
        core.indexed_unit_keys(),
        core.vector_unit_keys().into_iter().collect(),
    );
    core.shutdown().await;
    seen
}

/// 記録した単位の鍵の埋め込み (記録の ID → 対象の単位・値の鍵)。
fn unit_key_embeddings(root: &Path) -> BTreeMap<Id, (Id, Option<String>)> {
    let seed = Seed::open(root, NOW + 200 * MIN, 77);
    let r = seed.store.read().expect("read");
    evorag_memory::embedding_bodies(&r)
        .expect("embeddings")
        .into_iter()
        .filter(|(_, b)| b.unit == evorag_memory::UNIT_UNIT_KEY)
        .map(|(id, b)| (id, (b.target, b.vk)))
        .collect()
}

/// 単位の鍵は、単位ごとに埋め込んでベクトルの索引に単位の ID の行で入れ、記録は単位を指す (値の鍵は鍵の本文の値の鍵)。
/// 起動し直しても埋め込み直さない。単位が private になったら行を除き記録は残し、単位が消えたら記録も消す。
///
/// verifies: 04 §5.5 (単位の鍵の埋め込みは単位の ID で指す), 03 §3.3 (`embedding`), 09 §3 の忘れるの置き場所の表
/// (検索の鍵の埋め込み)
#[tokio::test(flavor = "multi_thread")]
async fn unit_keys_are_embedded_and_their_records_point_at_the_unit() {
    let dir = TempDir::new("unit-keys-embedded");
    let root = dir.path().to_path_buf();
    let session = {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.probe();
        seed_basic(&seed)
    };
    let llm = chat(&[units_only(&[
        unit(1, "residence", "京都"),
        unit(2, "hobby", "将棋"),
    ])]);
    let (items, rows) = run_embedded(&root, NOW, &llm).await;
    assert_eq!(items.len(), 2);
    assert_eq!(rows, items.iter().copied().collect(), "one row per unit");
    let records = unit_key_embeddings(&root);
    assert_eq!(records.len(), 2, "{records:?}");
    let targets: BTreeSet<Id> = records.values().map(|(t, _)| *t).collect();
    assert_eq!(targets, rows);
    let vks: BTreeSet<String> = records.values().filter_map(|(_, v)| v.clone()).collect();
    let want: BTreeSet<String> = {
        let seed = Seed::open(&root, NOW + MIN, 9);
        ["residence 京都", "hobby 将棋"]
            .into_iter()
            .map(|t| seed.vk(t))
            .collect()
    };
    assert_eq!(vks, want, "the value keys of the key texts");

    // 起動し直しても、項目と行はそのまま (埋め込み直さない)。
    let again = run_embedded(&root, NOW + 2 * MIN, &chat(&[])).await;
    assert_eq!(again, (items.clone(), rows.clone()));
    assert_eq!(
        unit_key_embeddings(&root),
        records,
        "nothing is embedded again"
    );

    // private にした単位は、項目と行を除き、記録は残す (`/private off` で使い直す)。
    {
        let seed = Seed::open(&root, NOW + 3 * MIN, 10);
        seed.private("hobby", "将棋");
    }
    let private = run_embedded(&root, NOW + 4 * MIN, &chat(&[])).await;
    assert_eq!(private.0.len(), 1);
    assert_eq!(private.1, private.0.iter().copied().collect());
    assert_eq!(
        unit_key_embeddings(&root),
        records,
        "the record of the private unit stays"
    );

    // セッションを消すと単位が消え、単位の鍵の埋め込みの記録も消える。
    let (core, mut rx, _) = Core::start(
        config_with(&root, NOW + 5 * MIN, Some(&embedder())),
        Arc::new(chat(&[])),
    )
    .await
    .expect("start");
    core.settle().await;
    core.settle_background().await;
    open_session(&core, &mut rx, session).await;
    core.command(Command::DeleteSession);
    until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    core.settle().await;
    core.settle_background().await;
    let rows_left = core.vector_unit_keys();
    core.shutdown().await;
    assert!(rows_left.is_empty(), "{rows_left:?}");
    assert!(
        unit_key_embeddings(&root).is_empty(),
        "the records are gone"
    );
}
