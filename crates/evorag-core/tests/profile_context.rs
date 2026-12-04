//! プロファイルを文脈に置く (04 §5.4、05 §4.1 の順 4 と「プロファイルの差し替え」、v0.5 の根)。llama-server は記録の
//! 再生で置き換える (09 §3.3)。再生のサーバのトークンの数は文字の数なので、予算 (600) は 600 文字として効く。
//!
//! 会話と指示は、コアを起動する前に v0.5 の根へ直接書いておく (v0.5 の根の忘れる・private の操作は M5.4 で入る)。
//! 応答の要求は、裏の処理を止めた (`hold`) まま送り、台帳と導出は止めを解いてから進める (再生の答えの順を決める
//! ため)。会話の文と値は架空のもの。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use evorag_core::{Core, CoreConfig, MemoryConfig, PromptLanguage, RootFormat};
use evorag_llm::replay::ReplayClient;
use evorag_llm::{ChatRequest, Generation};
use evorag_memory::{
    AssistantTurn, DirectiveBody, DirectiveOp, KIND_SESSION, KIND_TURN, ModelProbeBody, TurnObs,
    TurnRole, TurnState, Writes,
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

const KYOTO_ROW: &str = "| 利用者 | residence | 京都 |";
const SHOGI_ROW: &str = "| 利用者 | hobby | 将棋 |";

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

    /// 発話 `user` への応答のターンの観測値。
    fn answer_obs(&self, user: Id) -> TurnObs {
        let r = self.store.read().expect("read");
        evorag_memory::list_sessions(&r, usize::MAX)
            .expect("sessions")
            .into_iter()
            .flat_map(|s| evorag_memory::session_turns(&r, s.envelope.id).expect("turns"))
            .find(|t| t.body.role == TurnRole::Assistant && t.body.reply_to == Some(user))
            .expect("an answer")
            .body
            .obs
            .expect("observations")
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

fn system(req: &ChatRequest) -> &str {
    &req.messages[0].content
}

/// システムプロンプトのプロファイル (前置きから終わりまで)。置いていなければ `None`。
fn profile_of(system: &str) -> Option<&str> {
    let head = evorag_memory::profile::head(PromptLanguage::Ja);
    let head = head.lines().next().expect("a preface");
    system.find(head).map(|i| &system[i..])
}

/// 閉じた区切り 1 つ (2 往復) のセッション。
fn seed_basic(seed: &Seed) -> Id {
    let s = seed.session("暮らし");
    seed.pair(s, "私は京都に住んでいます。", "京都はいい街ですね。");
    seed.pair(s, "週末は将棋を指します。", "将棋は奥が深いですね。");
    s
}

fn basic_output() -> String {
    output(
        &["京都の暮らし", "将棋の趣味"],
        &[unit(1, "residence", "京都"), unit(2, "hobby", "将棋")],
    )
}

/// 導いた単位から作ったプロファイルが、前置きつきの表としてシステムプロンプトの順 4 に入る。単位が変わらない 2 つの
/// ターンでは、要求の先頭 (システムプロンプト) がバイト列まで同じになる。版は応答のターンの観測値 `profile` に残り、
/// v0.5 の根では `fact_table` を書かない。
///
/// verifies: AC-FR-316-1 (core: 2 つのターンでプロファイルのバイト列が同じ), 05 §3.6 (`profile`)
#[tokio::test(flavor = "multi_thread")]
async fn the_profile_sits_in_the_system_prompt_and_keeps_its_bytes() {
    let dir = TempDir::new("profile-basic");
    let root = dir.path().to_path_buf();
    {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.probe();
        seed_basic(&seed);
    }
    let llm = chat(&[basic_output(), out("こんにちは"), out("元気です")]);
    let (core, mut rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    new_session(&core, &mut rx).await;
    let first = ask(&core, &mut rx, "こんにちは").await;
    let second = ask(&core, &mut rx, "元気？").await;
    core.shutdown().await;

    let (a, b) = (
        answer_request(&llm, "こんにちは"),
        answer_request(&llm, "元気？"),
    );
    assert_eq!(system(&a), system(&b), "the same prefix");
    let profile = profile_of(system(&a)).expect("a profile in the system prompt");
    assert!(profile.contains(KYOTO_ROW), "{profile}");
    assert!(profile.contains(SHOGI_ROW), "{profile}");
    assert!(!profile.ends_with('\n'));
    // 再生のサーバのトークンの数は文字の数 (予算 600 トークン)。
    assert!(profile.chars().count() <= 600, "{profile}");

    let seed = Seed::open(&root, NOW + MIN, 9);
    for user in [first, second] {
        let obs = seed.answer_obs(user);
        assert_eq!(
            obs.profile.as_deref(),
            Some(evorag_memory::profile::version_of(profile).as_str())
        );
        assert_eq!(obs.fact_table, None, "not on a v0.5 root");
    }
}

/// private の指示 (後継まで効く) の値は、導出が単位に付けた印でプロファイルから外れる。
///
/// verifies: AC-FR-316-1 (private でない単位だけ), 04 §5.4 (入れないもの)
#[tokio::test(flavor = "multi_thread")]
async fn private_units_stay_out_of_the_profile() {
    let dir = TempDir::new("profile-private");
    let root = dir.path().to_path_buf();
    {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.probe();
        seed.private("hobby", "将棋");
        seed_basic(&seed);
    }
    let llm = chat(&[basic_output(), out("こんにちは")]);
    let (core, mut rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    new_session(&core, &mut rx).await;
    ask(&core, &mut rx, "こんにちは").await;
    core.shutdown().await;

    let req = answer_request(&llm, "こんにちは");
    let profile = profile_of(system(&req)).expect("a profile");
    assert!(profile.contains(KYOTO_ROW), "{profile}");
    assert!(!system(&req).contains("将棋"), "{}", system(&req));
}

/// 長い返事の往復 (履歴の見積もりを 1,000 トークン以上にする)。
fn long_reply() -> String {
    "なるほど、それは興味深いお話ですね。".repeat(20)
}

/// 導き直してプロファイルが変わっても、履歴が 1,000 トークン以上ある続きのターンでは差し替えず (要求の先頭が
/// 変わらない)、新しいセッションで差し替える。
///
/// verifies: AC-FR-419-1 (core: 続きのターンでは差し替えず、新しいセッションで差し替わる), 04 §4 (手順 6)
#[tokio::test(flavor = "multi_thread")]
async fn a_changed_profile_waits_for_a_new_session_when_the_history_is_long() {
    let dir = TempDir::new("profile-wait");
    let root = dir.path().to_path_buf();
    {
        let seed = Seed::open(&root, NOW - 120 * MIN, 1);
        seed.probe();
        let s = seed.session("住まい");
        seed.pair(s, "私は京都に住んでいます。", "京都はいい街ですね。");
    }
    // 1 回目の起動: 住まいの台帳と単位。
    {
        let llm = chat(&[output(&["京都"], &[unit(1, "residence", "京都")])]);
        let (core, _rx) = start(&root, NOW - 90 * MIN, &llm).await;
        run_background(&core).await;
        core.shutdown().await;
    }
    // 長い履歴のセッション (閉じた区切り 1 つ。台帳はまだ無い)。
    let long = {
        let seed = Seed::open(&root, NOW - 60 * MIN, 2);
        let s = seed.session("趣味");
        seed.pair(s, "週末は将棋を指します。", &long_reply());
        seed.pair(s, "それから？", &long_reply());
        seed.pair(s, "ほかには？", &long_reply());
        s
    };
    let llm = chat(&[
        out("はい"),
        output(&["将棋"], &[unit(1, "hobby", "将棋")]),
        out("いいえ"),
        out("どうぞ"),
    ]);
    let (core, mut rx) = start(&root, NOW, &llm).await;
    open_session(&core, &mut rx, long).await;
    let first = ask(&core, &mut rx, "続きです").await;
    // 台帳を作って導き直す (趣味の単位が足され、プロファイルが変わる)。
    run_background(&core).await;
    assert_eq!(core.ledger_stats().derived_units, Some(2));
    let second = ask(&core, &mut rx, "もう一つ").await;
    new_session(&core, &mut rx).await;
    let third = ask(&core, &mut rx, "新しい話です").await;
    core.shutdown().await;

    let (a, b, c) = (
        answer_request(&llm, "続きです"),
        answer_request(&llm, "もう一つ"),
        answer_request(&llm, "新しい話です"),
    );
    assert!(system(&a).contains(KYOTO_ROW), "{}", system(&a));
    assert!(!system(&a).contains(SHOGI_ROW));
    assert_eq!(system(&a), system(&b), "kept while the history is long");
    let swapped = profile_of(system(&c)).expect("a profile");
    assert!(
        swapped.contains(KYOTO_ROW) && swapped.contains(SHOGI_ROW),
        "{swapped}"
    );

    let seed = Seed::open(&root, NOW + MIN, 9);
    let v = |u| seed.answer_obs(u).profile.expect("a profile version");
    assert_eq!(v(first), v(second));
    assert_ne!(v(second), v(third));
}

/// セッションを消すと、次のターンで必ず差し替える: 導出の指紋を消すので、導き直すまでは置かない (消した値を古い
/// プロファイルで送らない)。導き直したら、履歴が長くても次のターンで置き直し、消したセッションの値は入らない。
///
/// verifies: AC-FR-419-1 (core: 削除の後は次のターンで必ず差し替わる), 04 §5.4 (core に繋いだときの細目の
/// 「作れないとき」)
#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_session_swaps_the_profile_at_the_next_turn() {
    let dir = TempDir::new("profile-delete");
    let root = dir.path().to_path_buf();
    let (shogi, long) = {
        let seed = Seed::open(&root, NOW - 120 * MIN, 1);
        seed.probe();
        let home = seed.session("住まい");
        seed.pair(home, "私は京都に住んでいます。", "京都はいい街ですね。");
        seed.clock.advance(20 * MIN);
        let shogi = seed.session("趣味");
        seed.pair(shogi, "週末は将棋を指します。", "将棋は奥が深いですね。");
        seed.clock.advance(20 * MIN);
        let long = seed.session("雑談");
        seed.pair(long, "今日は晴れです。", &long_reply());
        seed.pair(long, "それから？", &long_reply());
        seed.pair(long, "ほかには？", &long_reply());
        (shogi, long)
    };
    let llm = chat(&[
        output(&["京都"], &[unit(1, "residence", "京都")]),
        output(&["将棋"], &[unit(1, "hobby", "将棋")]),
        output(&["天気"], &[]),
        out("はい"),
        out("いいえ"),
        // 末尾の区切りに往復が 2 つ増えたので、導き直す前に呼ぶ (呼ばなければ、次の応答の答えになる)。
        output(&["雑談"], &[]),
        out("どうぞ"),
    ]);
    let (core, mut rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    assert_eq!(core.ledger_stats().derived_units, Some(2));
    open_session(&core, &mut rx, long).await;
    let before = ask(&core, &mut rx, "続きです").await;
    open_session(&core, &mut rx, shogi).await;
    core.command(Command::DeleteSession);
    until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    core.settle().await;
    open_session(&core, &mut rx, long).await;
    let after = ask(&core, &mut rx, "もう一つ").await;
    run_background(&core).await;
    let again = ask(&core, &mut rx, "まだあります").await;
    core.shutdown().await;

    let (a, b, c) = (
        answer_request(&llm, "続きです"),
        answer_request(&llm, "もう一つ"),
        answer_request(&llm, "まだあります"),
    );
    assert!(system(&a).contains(SHOGI_ROW), "{}", system(&a));
    assert_eq!(
        profile_of(system(&b)),
        None,
        "not placed until derived again"
    );
    let restored = profile_of(system(&c)).expect("placed again");
    assert!(restored.contains(KYOTO_ROW), "{restored}");
    assert!(!system(&c).contains("将棋"), "the deleted value is gone");

    let seed = Seed::open(&root, NOW + MIN, 9);
    assert!(seed.answer_obs(before).profile.is_some());
    assert_eq!(seed.answer_obs(after).profile, None);
    assert_eq!(
        seed.answer_obs(again).profile.as_deref(),
        Some(evorag_memory::profile::version_of(restored).as_str())
    );
}

/// メモリを切ったセッション (FR-409) にはプロファイルを置かず、入れ直した次のターンで置く。
///
/// verifies: 04 §5.4 (core に繋いだときの細目の「メモリを切ったセッション」)
#[tokio::test(flavor = "multi_thread")]
async fn a_session_without_memory_gets_no_profile() {
    let dir = TempDir::new("profile-sources-off");
    let root = dir.path().to_path_buf();
    {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.probe();
        seed_basic(&seed);
    }
    let llm = chat(&[basic_output(), out("こんにちは"), out("どうぞ")]);
    let (core, mut rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    new_session(&core, &mut rx).await;
    core.command(Command::Sources {
        memory: Some(false),
    });
    until(&mut rx, |e| matches!(e, Event::SourcesInfo { .. })).await;
    ask(&core, &mut rx, "こんにちは").await;
    core.command(Command::Sources { memory: Some(true) });
    until(&mut rx, |e| matches!(e, Event::SourcesInfo { .. })).await;
    ask(&core, &mut rx, "また").await;
    core.shutdown().await;

    assert_eq!(
        profile_of(system(&answer_request(&llm, "こんにちは"))),
        None
    );
    let back = answer_request(&llm, "また");
    assert!(profile_of(system(&back)).is_some_and(|p| p.contains(KYOTO_ROW)));
}
