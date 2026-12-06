//! 別名の鍵 (04 §5.9、05 §3.2、v0.6)。llama-server は記録の再生で置き換える (09 §3.3)。再生のリランカーは、共通の
//! 文字の数 − 10 を値にする。
//!
//! 言い直して引けた応答 (`obs.rephrase`) と、その後の発話を、コアを起動する前に v0.6 の根へ直接書いておく
//! (`memory.alias_state` が無いので、起動の後の裏の処理が全件で作り直す)。会話の文と値は架空のもの。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use evorag_core::{Core, CoreConfig, MemoryConfig, PrioritySwitches, PromptLanguage};
use evorag_llm::replay::ReplayClient;
use evorag_llm::{Generation, LlmClient};
use evorag_memory::{
    AliasBody, AssistantTurn, KIND_ALIAS, KIND_SESSION, KIND_TURN, METHOD_BUNDLED, ModelProbeBody,
    RecallCandidate, SignalKind, TARGET_CONVERSATION, ThresholdBody, TurnBody, TurnObs, TurnState,
    UnitKeyRef, Writes,
};
use evorag_store::testutil::TempDir;
use evorag_store::{
    Envelope, OpenOptions, Read, Store, WriteOp, WriteRequest, Writer, WriterHandle,
};
use evorag_types::api::{Command, Event, UnitList, UnitRef, UnitRow};
use evorag_types::{Id, ManualClock, Timestamp, UuidV7Gen};
use tokio::sync::mpsc::UnboundedReceiver;

#[path = "kill/mod.rs"]
mod kill;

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

fn rr_key() -> String {
    let meta = evorag_llm::ModelMeta {
        n_params: Some(5),
        size: Some(6),
        n_vocab: Some(7),
        n_ctx_train: None,
    };
    evorag_llm::model_key("/m/rr.gguf", &meta, "rr")
}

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

fn reranker() -> Arc<ReplayClient> {
    Arc::new(
        ReplayClient::from_json(
            r#"{
              "props": {"build_info": "b1-test", "model_path": "/m/rr.gguf", "total_slots": 4,
                        "default_generation_settings": {"n_ctx": 8192}},
              "models": {"data": [{"id": "rr", "meta": {"n_params": 5, "size": 6, "n_vocab": 7}}]},
              "rerank": true
            }"#,
        )
        .expect("a reranker"),
    )
}

fn out(text: &str) -> String {
    format!(
        r#"{{"events": [{{"delta": {}}}, {{"done": {{"prompt_tokens": 120, "completion_tokens": 30}}}}]}}"#,
        serde_json::to_string(text).expect("a string")
    )
}

fn world(s: u32, a: &str, v: &str) -> String {
    format!(
        r#"{{"s": {s}, "l": "world", "e": "self", "a": "{a}", "v": "{v}", "m": "fact", "tn": "current", "old": "", "when": ""}}"#
    )
}

fn units_only(units: &[String]) -> String {
    out(&format!(
        r#"{{"keys": [], "units": [{}], "corrections": []}}"#,
        units.join(", ")
    ))
}

/// コアを起動する前に、v0.6 の根に会話・点検の結果・しきい値を書く口。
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
        .expect("open the v0.6 root");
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

    /// 発話と応答の往復を書き、(発話, 応答) の ID を返す。
    fn pair(
        &self,
        session: Id,
        user: &str,
        reply: &str,
        obs: Option<TurnObs>,
        attached: Vec<Id>,
    ) -> (Id, Id) {
        self.clock.advance(1_000);
        let s = self.get(KIND_SESSION, session);
        let (u, ops) = self.writes().user_turn(&s, user).expect("an utterance");
        self.write(ops);
        self.clock.advance(1_000);
        let s = self.get(KIND_SESSION, session);
        let ue = self.get(KIND_TURN, u);
        let (a, ops) = self
            .writes()
            .assistant_turn(
                &s,
                &ue,
                AssistantTurn {
                    state: TurnState::Completed,
                    text: reply.into(),
                    model_key: Some(chat_key()),
                    generation: None,
                    attached,
                    error: None,
                    recall: None,
                    obs,
                },
            )
            .expect("a reply");
        self.write(ops);
        (u, a)
    }

    /// 点検の結果と、往復のしきい値 (関係する往復をどちらも添え、同じ組に入れる値)。
    fn ready(&self) {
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
        let ops = self
            .writes()
            .save_threshold(&ThresholdBody {
                reranker_key: rr_key(),
                target: TARGET_CONVERSATION.into(),
                version: 1,
                method: METHOD_BUNDLED.into(),
                cases: evorag_retrieval::calibrate::cases_id("ja"),
                passed: true,
                threshold: Some(-9.0),
                band_low: Some(-1000.0),
                stats: Default::default(),
            })
            .expect("a threshold");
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

fn config(root: &Path, at: i64, switches: PrioritySwitches) -> CoreConfig {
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
        rerank: Some(reranker() as Arc<dyn LlmClient>),
        memory: MemoryConfig {
            switches,
            ..MemoryConfig::default()
        },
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

async fn ask(core: &Core, rx: &mut UnboundedReceiver<Event>, text: &str) -> TurnObs {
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
    core.records(KIND_TURN)
        .into_iter()
        .find(|e| e.id == turn.id)
        .and_then(|e| e.body_as::<TurnBody>().ok())
        .and_then(|b| b.obs)
        .expect("the answer has observations")
}

async fn list(core: &Core, rx: &mut UnboundedReceiver<Event>) -> UnitList {
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } = until(rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    list
}

/// 一覧の、値が `value` の行 (参照, 値, 固定の印)。
fn rows(list: &UnitList, value: &str) -> Vec<(UnitRef, String, bool)> {
    list.groups
        .iter()
        .flat_map(|g| &g.rows)
        .filter_map(|r| match r {
            UnitRow::Value {
                key,
                value: v,
                pinned,
                ..
            } if v == value => Some((key.clone(), v.clone(), *pinned)),
            _ => None,
        })
        .collect()
}

/// 目当ての往復の発話。
const COLOR: &str = "好きな色は青です。";
/// 前の問い (目当てを引けなかった言い方)。
const EARLIER: &str = "群青の空模様について覚えてる？";
/// 言い直した問い (目当てを引けた)。
const AGAIN: &str = "好きな色は何だっけ？";
/// 前の問いと同じ言い方の、後の問い。
const LATER: &str = "群青の空模様は？";

/// 書いた根の ID。
struct Seeded {
    /// 目当ての往復の発話のターン。
    color: Id,
    /// 目当ての往復のセッション。
    color_session: Id,
    /// 前の問いのターン。
    earlier: Id,
    /// 言い直して引けた応答。
    answer: Id,
    /// 言い直しのセッション。
    talk: Id,
}

/// 3 つのセッションを書く: 色の往復、果物の往復、前の問い → 言い直して色の往復を引けた問い (→ `confirm` なら
/// その後の発話)。`bad` なら、言い直して引けた応答に `/bad` を付ける。
fn seed(root: &Path, confirm: bool, bad: bool) -> Seeded {
    let seed = Seed::open(root, NOW - 90 * MIN, 1);
    seed.ready();
    let color_session = seed.session("色の話");
    let (color, _) = seed.pair(color_session, COLOR, "落ち着く色ですね。", None, Vec::new());
    seed.clock.advance(20 * MIN);
    let fruit_session = seed.session("果物の話");
    let (fruit, _) = seed.pair(
        fruit_session,
        "好きな果物はりんごです。",
        "おいしいですね。",
        None,
        Vec::new(),
    );
    seed.clock.advance(20 * MIN);
    let talk = seed.session("思い出す");
    let (earlier, _) = seed.pair(
        talk,
        EARLIER,
        "覚えていません。",
        Some(TurnObs {
            candidates: vec![RecallCandidate {
                id: fruit,
                lex: Some(1),
                vec: None,
                unit_lex: None,
                unit_vec: None,
                alias: None,
            }],
            ..TurnObs::default()
        }),
        Vec::new(),
    );
    let (_, answer) = seed.pair(
        talk,
        AGAIN,
        "青と話していました。",
        Some(TurnObs {
            rephrase: Some(earlier),
            ..TurnObs::default()
        }),
        vec![color],
    );
    if bad {
        let (_, ops) = seed
            .writes()
            .signal(SignalKind::Bad, answer, None)
            .expect("a signal");
        seed.write(ops);
    }
    if confirm {
        seed.pair(talk, "ありがとう。", "どういたしまして。", None, Vec::new());
    }
    Seeded {
        color,
        color_session,
        earlier,
        answer,
        talk,
    }
}

const ON: PrioritySwitches = PrioritySwitches {
    priority: true,
    pair_priority: true,
    alias_keys: true,
};

/// コアを起動して裏の処理を済ませる (別名の作り直しを含む)。`answers` は応答の数。
async fn start(
    root: &Path,
    switches: PrioritySwitches,
    answers: usize,
) -> (Core, UnboundedReceiver<Event>) {
    start_with(root, switches, Vec::new(), answers).await
}

/// `ledgers` は区切りの呼び出しの出力 (セッションの順)。
async fn start_with(
    root: &Path,
    switches: PrioritySwitches,
    ledgers: Vec<String>,
    answers: usize,
) -> (Core, UnboundedReceiver<Event>) {
    let mut chats = ledgers;
    chats.extend((0..answers).map(|i| out(&format!("答え {i}"))));
    let llm = chat(&chats);
    let (core, rx, _) = Core::start(config(root, NOW, switches), Arc::new(llm))
        .await
        .expect("start");
    core.hold(true);
    background(&core).await;
    (core, rx)
}

async fn background(core: &Core) {
    core.hold(false);
    core.settle().await;
    core.settle_background().await;
    core.hold(true);
}

fn aliases(core: &Core) -> Vec<(Id, AliasBody)> {
    core.records(KIND_ALIAS)
        .into_iter()
        .filter_map(|e| e.body_as::<AliasBody>().ok().map(|b| (e.id, b)))
        .collect()
}

async fn new_session(core: &Core, rx: &mut UnboundedReceiver<Event>) {
    core.command(Command::NewSession {
        title: "新しい話".into(),
    });
    until(rx, |e| matches!(e, Event::SessionOpened { .. })).await;
}

/// 別名が書かれるまで待つ (発話の確定の後に裏で書く)。
async fn wait_aliases(core: &Core, n: usize) -> Vec<(Id, AliasBody)> {
    for _ in 0..200 {
        let found = aliases(core);
        if found.len() >= n {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    aliases(core)
}

/// 言い直して引けた問いの後に発話が確定していれば、前の問いの言い方から目当ての往復への別名を足す (全件の作り直し
/// で、`memory.alias_state` も書く)。後で同じ言い方で問うと、別名の並びから目当ての往復が候補に入り、観測値に
/// 使った別名と候補の順位を残す。その往復に「無関係」を付けると、その別名を消す。
///
/// verifies: AC-FR-324-1, AC-FR-324-2, 04 §5.9 (足すきっかけ 2・足す語の取り方・本体・当たり方・外すとき・導出として
/// 作り直す), 05 §3.2 (別名の鍵), 05 §3.6 (`alias_hits`・候補の `alias`・`versions` の `alias`)
#[tokio::test(flavor = "multi_thread")]
async fn a_rephrased_question_adds_an_alias_that_later_recalls_the_exchange() {
    let dir = TempDir::new("alias-basic");
    let s = seed(dir.path(), true, false);
    let (core, mut rx) = start(dir.path(), ON, 1).await;
    let found = aliases(&core);
    assert_eq!(found.len(), 1, "{found:?}");
    let (id, body) = found[0].clone();
    assert_eq!(id, evorag_memory::alias_id(s.earlier, s.color));
    assert_eq!(body.trigger, "rephrase");
    assert_eq!(
        (body.src.turn, body.to, body.cause),
        (s.earlier, s.color, s.answer)
    );
    assert!(body.terms.len() >= 2 && body.terms.len() <= 16, "{body:?}");
    assert!(body.terms.iter().all(|t| t.len() == 64));
    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, LATER).await;
    assert_eq!(obs.alias_hits, [id], "{obs:?}");
    let cand = obs
        .candidates
        .iter()
        .find(|c| c.id == s.color)
        .expect("the exchange is a candidate");
    assert_eq!(cand.alias, Some(1));
    assert_eq!(
        obs.versions.get("alias").map(String::as_str),
        Some(evorag_memory::ALIAS_VERSION.to_string().as_str())
    );
    // 「無関係」を付けると、その別名を消す。
    let answer = core
        .records(KIND_TURN)
        .into_iter()
        .filter_map(|e| e.body_as::<TurnBody>().ok().map(|b| (e.id, b)))
        .find(|(_, b)| b.obs.as_ref() == Some(&obs))
        .expect("the answer")
        .0;
    core.command(Command::ToggleIrrelevant {
        answer,
        target: s.color,
    });
    until(&mut rx, |e| matches!(e, Event::IrrelevantChanged { .. })).await;
    assert!(aliases(&core).is_empty());
    core.shutdown().await;
}

/// 言い直して引けた応答に `/bad` が付いていれば、別名を足さない。
///
/// verifies: 04 §5.9 (足す時機: `/bad`・`/retry`・「無関係」が付いていないときだけ)
#[tokio::test(flavor = "multi_thread")]
async fn no_alias_when_the_exchange_was_rated_bad() {
    let dir = TempDir::new("alias-bad");
    seed(dir.path(), true, true);
    let (core, _rx) = start(dir.path(), ON, 0).await;
    assert!(aliases(&core).is_empty());
    core.shutdown().await;
}

/// 次の発話が来るまでは足さず、同じセッションで発話を確定したときに足す。
///
/// verifies: 04 §5.9 (足す時機: 次の利用者の発話のターンが確定した時点)
#[tokio::test(flavor = "multi_thread")]
async fn the_alias_is_added_when_the_next_utterance_is_saved() {
    let dir = TempDir::new("alias-confirm");
    let s = seed(dir.path(), false, false);
    let (core, mut rx) = start(dir.path(), ON, 1).await;
    assert!(aliases(&core).is_empty(), "not before the next utterance");
    core.command(Command::OpenSession { id: s.talk });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    let _ = ask(&core, &mut rx, "ありがとう。").await;
    let found = wait_aliases(&core, 1).await;
    core.shutdown().await;
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].1.to, s.color);
}

/// 目当ての往復のセッションを消すと、別名も消す。
///
/// verifies: AC-FR-324-2, 04 §5.9 (セッションの削除では、`src` か `to` がそのセッションのターンである別名を消す)
#[tokio::test(flavor = "multi_thread")]
async fn deleting_the_target_session_deletes_the_alias() {
    let dir = TempDir::new("alias-delete");
    let s = seed(dir.path(), true, false);
    let (core, mut rx) = start(dir.path(), ON, 0).await;
    assert_eq!(aliases(&core).len(), 1);
    core.command(Command::OpenSession {
        id: s.color_session,
    });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.command(Command::DeleteSession);
    until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    core.settle().await;
    assert!(aliases(&core).is_empty());
    core.shutdown().await;
}

/// `learning.alias_keys = false` では、別名を作らず、引かない (観測値にも版を書かない)。
///
/// verifies: 07 §4.2 (`learning.alias_keys`、機能ごとのスイッチの約束)
#[tokio::test(flavor = "multi_thread")]
async fn switched_off_alias_keys_neither_add_nor_use() {
    let dir = TempDir::new("alias-off");
    seed(dir.path(), true, false);
    let off = PrioritySwitches {
        alias_keys: false,
        ..ON
    };
    let (core, mut rx) = start(dir.path(), off, 1).await;
    assert!(aliases(&core).is_empty());
    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, LATER).await;
    core.shutdown().await;
    assert!(obs.alias_hits.is_empty());
    assert!(!obs.versions.contains_key("alias"));
}

/// 目当ての往復を根拠に持つ単位を忘れると、その往復を目当てにする別名を同じ依頼で消す。
///
/// verifies: AC-FR-324-2, AC-FR-328-1, 04 §5.9 (忘れるでは、`to` の往復のターンが対象のターンである別名を消す)
#[tokio::test(flavor = "multi_thread")]
async fn forgetting_a_value_of_the_target_exchange_deletes_the_alias() {
    let dir = TempDir::new("alias-forget");
    seed(dir.path(), true, false);
    let ledgers = vec![
        units_only(&[world(1, "好きな色", "青")]),
        units_only(&[]),
        units_only(&[]),
    ];
    let (core, mut rx) = start_with(dir.path(), ON, ledgers, 0).await;
    assert_eq!(aliases(&core).len(), 1);
    let l = list(&core, &mut rx).await;
    let target = rows(&l, "青").into_iter().next().expect("a row").0;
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
    let Event::UnitForgetPreviewInfo { preview } = until(&mut rx, |e| {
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
    let ev = until(&mut rx, |e| {
        matches!(
            e,
            Event::UnitForgotten { .. } | Event::UnitForgetRejected { .. }
        )
    })
    .await;
    assert!(matches!(ev, Event::UnitForgotten { .. }), "{ev:?}");
    assert!(aliases(&core).is_empty());
    // 作り直しても、忘れた往復を目当てにする別名は戻らない。
    background(&core).await;
    assert!(aliases(&core).is_empty());
    core.shutdown().await;
}

fn alias_lookups(seed: &Seed) -> usize {
    let r = seed.store.read().expect("read");
    let all = evorag_store::LookupRange::Between {
        from: None,
        to: None,
    };
    [
        evorag_memory::LOOKUP_ALIAS_TERM,
        evorag_memory::LOOKUP_ALIAS_SRC,
        evorag_memory::LOOKUP_ALIAS_TO,
    ]
    .iter()
    .map(|f| {
        r.lookup(KIND_ALIAS, f, &all, false, None)
            .expect("lookup")
            .len()
    })
    .sum()
}

/// セッションの削除をジャーナルから当てて、DB のコミットの前に止まった形 (ターンは無いが、ジャーナルに書かない別名と
/// その副索引が残る) と、本体を読めない別名 (副索引だけが残る) を、起動の突き合わせが副索引ごと消す。
///
/// verifies: 04 §7.2 (当て直し), 04 §5.9 (セッションの削除), 03 §4.2 (規則 6・規則 12)
#[tokio::test(flavor = "multi_thread")]
async fn aliases_left_by_a_replayed_delete_are_removed_at_startup() {
    let dir = TempDir::new("alias-orphan");
    let s = seed(dir.path(), true, false);
    let (core, _rx) = start(dir.path(), ON, 0).await;
    assert_eq!(aliases(&core).len(), 1);
    core.shutdown().await;
    {
        let seed = Seed::open(dir.path(), NOW + MIN, 7);
        assert!(alias_lookups(&seed) > 0);
        // 目当ての往復のターンだけを消す (別名は消さない)。
        let r = seed.store.read().expect("read");
        let turns: Vec<Id> = evorag_memory::session_turns(&r, s.color_session)
            .expect("turns")
            .iter()
            .map(|t| t.envelope.id)
            .collect();
        drop(r);
        let mut ops = Vec::new();
        for t in turns {
            ops.push(WriteOp::Delete {
                kind: KIND_TURN.into(),
                id: t,
            });
        }
        // 本体を読めない別名と、その副索引の項目。
        let bogus = Id::from_bytes([7; 16]);
        let mut e = Envelope::new(bogus, KIND_ALIAS, 1, Timestamp::from_millis(NOW), "");
        e.set_body(&serde_json::json!({"trigger": 3}))
            .expect("a body");
        ops.push(WriteOp::Put(e));
        ops.push(WriteOp::PutLookup {
            kind: KIND_ALIAS.into(),
            field: evorag_memory::LOOKUP_ALIAS_TERM.into(),
            value: evorag_store::key::OwnedPart::Str("00".repeat(32)),
            id: bogus,
        });
        seed.handle
            .submit_wait(WriteRequest::background(ops))
            .expect("write");
    }
    let (core, _rx) = start(dir.path(), ON, 0).await;
    assert!(aliases(&core).is_empty());
    assert!(core.records(KIND_ALIAS).is_empty());
    core.shutdown().await;
    let seed = Seed::open(dir.path(), NOW + 2 * MIN, 9);
    assert_eq!(alias_lookups(&seed), 0, "no index entry is left behind");
}

/// `learning.alias_keys` を切っている間に付いた `/bad` は別名を消さないが、入れ直した後は、その別名を使わない。
///
/// verifies: 04 §5.9 (足す時機の `/bad`), 07 §4.2 (機能ごとのスイッチの約束)
#[tokio::test(flavor = "multi_thread")]
async fn a_bad_rating_while_switched_off_stops_the_alias_after_switching_on() {
    let dir = TempDir::new("alias-reenable");
    let s = seed(dir.path(), true, false);
    let (core, _rx) = start(dir.path(), ON, 0).await;
    assert_eq!(aliases(&core).len(), 1);
    core.shutdown().await;
    {
        // 切っている間に付いた `/bad` (別名には何もしない)。
        let seed = Seed::open(dir.path(), NOW + MIN, 7);
        let (_, ops) = seed
            .writes()
            .signal(SignalKind::Bad, s.answer, None)
            .expect("a signal");
        seed.write(ops);
    }
    let (core, mut rx) = start(dir.path(), ON, 1).await;
    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, LATER).await;
    core.shutdown().await;
    assert!(obs.alias_hits.is_empty(), "{obs:?}");
}

/// 学習の事例と候補を書く (M6.8 までは書き手が無いので、試験で直接書く)。返すのは、(対象の往復を出典に持つ事例、
/// ほかの往復の事例、対象の往復だけが支える候補、ほかの往復も支える候補、支えの無い候補)。
fn plant_learning(seed: &Seed, target: Id, other: Id) -> [(&'static str, Id); 5] {
    use evorag_memory::{
        CandidateKey, CaseBody, CaseInput, CaseLabel, CaseTarget, LearnedBody, LearnedPayload,
        LearnedSupport, SrcRev, case_id, case_ops, learned_id, learned_ops,
    };
    let now = Timestamp::from_millis(NOW - MIN);
    // 段 1 (`recall`) の事例は、起動の後の短い待機の突き合わせ (想起への操作から導き直す) が、操作の無い事例を
    // 消すので、突き合わせの対象でない段の名で植える (忘れる・削除の波及は段を問わない)。
    let case = |turn: Id| {
        let src = vec![SrcRev { turn, rev: 0 }];
        let target = CaseTarget {
            pair: Some(turn),
            units: Vec::new(),
        };
        let id = case_id("analysis", &src, &target);
        let body = CaseBody {
            stage: "analysis".into(),
            src,
            input: CaseInput::default(),
            target,
            label: CaseLabel {
                positive: true,
                record: turn,
            },
            at: NOW - MIN,
            rules: 1,
        };
        seed.write(case_ops(id, now, &body, None).expect("case"));
        id
    };
    let learned = |term: &str, turns: &[Id]| {
        let id = learned_id("analysis", "root", &CandidateKey::Term(term));
        let body = LearnedBody {
            stage: "analysis".into(),
            scope: "root".into(),
            payload: LearnedPayload::default(),
            support: LearnedSupport {
                src: turns.iter().map(|&turn| SrcRev { turn, rev: 0 }).collect(),
                units: Vec::new(),
                count: u32::try_from(turns.len()).expect("small"),
            },
            eval: None,
            state: evorag_memory::LEARNED_CANDIDATE.into(),
            rules: 1,
        };
        seed.write(learned_ops(id, now, &body, None).expect("learned"));
        id
    };
    [
        (evorag_memory::KIND_CASE, case(target)),
        (evorag_memory::KIND_CASE, case(other)),
        (evorag_memory::KIND_LEARNED, learned("aa", &[target])),
        (evorag_memory::KIND_LEARNED, learned("bb", &[target, other])),
        (evorag_memory::KIND_LEARNED, learned("cc", &[])),
    ]
}

fn has(core: &Core, (kind, id): (&str, Id)) -> bool {
    core.records(kind).iter().any(|e| e.id == id)
}

/// 忘れると、対象のターンを出典か目当てに持つ学習の事例と、支えがすべて消える候補を、同じ依頼で消す。ほかの往復の
/// 事例と、ほかの支えが残る候補と、支えの無い候補は残す。
///
/// verifies: AC-FR-612-1, 04 §7.9 (学習の事例・学習の結果と候補の行), 04 §5.10
#[tokio::test(flavor = "multi_thread")]
async fn forgetting_a_value_deletes_the_learning_records_built_on_it() {
    let dir = TempDir::new("learning-forget");
    let s = seed(dir.path(), true, false);
    let planted = {
        let seed = Seed::open(dir.path(), NOW - MIN, 11);
        plant_learning(&seed, s.color, s.answer)
    };
    let ledgers = vec![
        units_only(&[world(1, "好きな色", "青")]),
        units_only(&[]),
        units_only(&[]),
    ];
    let (core, mut rx) = start_with(dir.path(), ON, ledgers, 0).await;
    assert!(planted.iter().all(|&p| has(&core, p)));
    let l = list(&core, &mut rx).await;
    let target = rows(&l, "青").into_iter().next().expect("a row").0;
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
    let Event::UnitForgetPreviewInfo { preview } = until(&mut rx, |e| {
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
    let ev = until(&mut rx, |e| {
        matches!(
            e,
            Event::UnitForgotten { .. } | Event::UnitForgetRejected { .. }
        )
    })
    .await;
    assert!(matches!(ev, Event::UnitForgotten { .. }), "{ev:?}");
    let left: Vec<bool> = planted.iter().map(|&p| has(&core, p)).collect();
    core.shutdown().await;
    assert_eq!(left, [false, true, false, true, true]);
}

/// セッションを消すと、そのターンを出典か目当てに持つ学習の事例と、支えがすべて消える候補を消す。
///
/// verifies: AC-FR-612-3, 04 §7.9 (学習の事例・学習の結果と候補の行), 04 §7.1 (セッションの削除)
#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_session_deletes_the_learning_records_built_on_it() {
    let dir = TempDir::new("learning-delete");
    let s = seed(dir.path(), true, false);
    let planted = {
        let seed = Seed::open(dir.path(), NOW - MIN, 11);
        plant_learning(&seed, s.color, s.answer)
    };
    let (core, mut rx) = start(dir.path(), ON, 0).await;
    assert!(planted.iter().all(|&p| has(&core, p)));
    core.command(Command::OpenSession {
        id: s.color_session,
    });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.command(Command::DeleteSession);
    until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    core.settle().await;
    let left: Vec<bool> = planted.iter().map(|&p| has(&core, p)).collect();
    core.shutdown().await;
    assert_eq!(left, [false, true, false, true, true]);
}

/// 想起への操作の事例のうち、入力の候補に `pair` を持つものの数。
fn cases_with_candidate(core: &Core, pair: Id) -> usize {
    core.records(evorag_memory::KIND_CASE)
        .iter()
        .filter(|e| {
            e.body_as::<evorag_memory::CaseBody>()
                .is_ok_and(|b| b.input.candidates.iter().any(|c| c.pair == pair))
        })
        .count()
}

/// 入力の候補に忘れた往復を持つ段 1 の事例 (本物の想起への操作から作ったもの) は、忘れると消え、次の短い待機
/// (ここでは起動の後の突き合わせ) でも作り直されない。
///
/// verifies: AC-FR-612-1, AC-FR-612-3
#[tokio::test(flavor = "multi_thread")]
async fn a_case_with_a_forgotten_candidate_is_not_rebuilt() {
    let dir = TempDir::new("learning-candidate-forget");
    let s = seed(dir.path(), true, false);
    {
        let seed = Seed::open(dir.path(), NOW - MIN, 11);
        let session = seed.session("植物の話");
        // 想起の候補に色の往復を持ち、目当ては前の問いの往復にした応答への「無関係」の印。
        let (_, a) = seed.pair(
            session,
            "観葉植物の水やりの頻度は？",
            "週に一度です。",
            Some(TurnObs {
                reranked: vec![
                    evorag_memory::Reranked {
                        id: s.color,
                        score: 5.0,
                    },
                    evorag_memory::Reranked {
                        id: s.earlier,
                        score: 1.0,
                    },
                ],
                reranker: Some(rr_key()),
                threshold_version: Some(1),
                ..TurnObs::default()
            }),
            Vec::new(),
        );
        let (_, ops) = seed
            .writes()
            .recall_feedback(&evorag_memory::RecallFeedbackBody {
                op: "irrelevant".into(),
                answer: a,
                target: s.earlier,
                score: None,
                reranker: Some(rr_key()),
            })
            .expect("feedback");
        seed.write(ops);
    }
    let ledgers = vec![
        units_only(&[world(1, "好きな色", "青")]),
        units_only(&[]),
        units_only(&[]),
        units_only(&[]),
    ];
    let (core, mut rx) = start_with(dir.path(), ON, ledgers, 0).await;
    assert_eq!(cases_with_candidate(&core, s.color), 1, "the case is built");
    let l = list(&core, &mut rx).await;
    let target = rows(&l, "青").into_iter().next().expect("a row").0;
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
    let Event::UnitForgetPreviewInfo { preview } = until(&mut rx, |e| {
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
    let ev = until(&mut rx, |e| {
        matches!(
            e,
            Event::UnitForgotten { .. } | Event::UnitForgetRejected { .. }
        )
    })
    .await;
    assert!(matches!(ev, Event::UnitForgotten { .. }), "{ev:?}");
    background(&core).await;
    assert_eq!(cases_with_candidate(&core, s.color), 0, "deleted on forget");
    core.shutdown().await;
    // 起動の後の突き合わせ (想起への操作の全件から導き直す) でも戻らない。
    let (core, _rx) = start(dir.path(), ON, 0).await;
    let left = cases_with_candidate(&core, s.color);
    core.shutdown().await;
    assert_eq!(left, 0, "not rebuilt");
}

/// 別名の形 (語の鍵は根の鍵の HMAC なので根ごとに違う。数だけを比べる)。
fn alias_shapes(core: &Core) -> Vec<(String, Id, Id, usize, Id)> {
    aliases(core)
        .into_iter()
        .map(|(_, b)| (b.trigger, b.src.turn, b.to, b.terms.len(), b.cause))
        .collect()
}

/// 強制終了の子: 起動して裏の処理 (別名の全件の作り直し) を `kill` の点まで流す。
#[tokio::test(flavor = "multi_thread")]
async fn v06_alias_fault_child() {
    let Some((point, root)) = kill::child() else {
        return;
    };
    Core::record_points_at_start(&root, kill::stop_at(&point));
    let (core, _rx) = start(&root, ON, 0).await;
    core.record_points(Some(kill::stop_at(&point)));
    background(&core).await;
    kill::not_reached();
    core.shutdown().await;
}

/// v0.6 の注入の点: 別名の鍵の書き込みのコミットの前と後で子のプロセスを強制終了し、起動し直すと、会話を失わず、
/// 別名が止めずに通したときと同じに作り直される。作り直した後に目当てのセッションを消すと別名が消え、もう一度
/// 起動して作り直しても戻らない (消した会話から作った別名が残らない)。
///
/// verifies: 09 §4 (v0.6 の注入の点), 04 §5.9 (導出として作り直す・セッションの削除)
#[tokio::test(flavor = "multi_thread")]
async fn v06_alias_commits_killed_midway_are_rebuilt() {
    let reference = {
        let dir = TempDir::new("alias-fault-ref");
        seed(dir.path(), true, false);
        let (core, _rx) = start(dir.path(), ON, 0).await;
        let a = alias_shapes(&core);
        core.shutdown().await;
        a
    };
    assert_eq!(reference.len(), 1);
    for point in ["alias_before_write", "alias_commit"] {
        let dir = TempDir::new("alias-fault");
        let s = seed(dir.path(), true, false);
        let ended = kill::run_child("v06_alias_fault_child", point, dir.path());
        assert_eq!(ended, kill::Ended::Killed, "{point}");
        let (core, mut rx) = start(dir.path(), ON, 0).await;
        let got = alias_shapes(&core);
        assert_eq!(got, reference, "{point}");
        for turn in [s.color, s.earlier, s.answer] {
            assert!(
                core.records(KIND_TURN).iter().any(|e| e.id == turn),
                "{point}: {turn}"
            );
        }
        core.command(Command::OpenSession {
            id: s.color_session,
        });
        until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
        core.command(Command::DeleteSession);
        until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
        core.settle().await;
        assert!(aliases(&core).is_empty(), "{point}");
        core.shutdown().await;
        let (core, _rx) = start(dir.path(), ON, 0).await;
        let left = aliases(&core);
        core.shutdown().await;
        assert!(left.is_empty(), "{point}: {left:?}");
    }
}

/// v0.6 の注入の点 (採用の記録): 採用の記録 (`adoption`) は正本で、ジャーナルの行を書いてから DB にコミットする。
/// 行を書いた後・コミットの前に止まった形 (DB を書く前の写しに戻し、ジャーナルの行を残す) から開き直すと、ジャーナルの
/// 取り込みで同じ記録が戻る。行を書く前に止まった形 (DB もジャーナルも書く前) では、記録は無く、ほかの記録も変わらない。
/// 採用の記録を書く手順は M6.8 で足すので、ここでは記録を直接書く。
///
/// verifies: 09 §4 (v0.6 の注入の点の `adoption`), 03 §3.3 (正本は DB とジャーナルの 2 か所), 04 §5.10
#[tokio::test(flavor = "multi_thread")]
async fn v06_an_adoption_killed_before_its_commit_comes_back_from_the_journal() {
    use evorag_memory::{AdoptionBody, KIND_ADOPTION};
    let dir = TempDir::new("adoption-fault");
    let s = seed(dir.path(), true, false);
    let db = dir.path().join(evorag_store::DB_FILE);
    let journal = dir.path().join(evorag_store::JOURNAL_DIR);
    let copy = |from: &Path, to: &Path| {
        std::fs::create_dir_all(to).expect("a folder");
        for e in std::fs::read_dir(from).expect("read").flatten() {
            std::fs::copy(e.path(), to.join(e.file_name())).expect("copy");
        }
    };
    let saved = dir.path().join("saved");
    std::fs::create_dir_all(&saved).expect("a folder");
    std::fs::copy(&db, saved.join("db")).expect("copy the db");
    copy(&journal, &saved.join("journal"));
    let mut body = AdoptionBody::new("recall", "root", evorag_memory::ACTION_EVALUATE);
    body.versions = std::collections::BTreeMap::from([("recall".to_owned(), 1)]);
    let id = {
        let seed = Seed::open(dir.path(), NOW - MIN, 13);
        let (id, req) = seed.writes().adoption(&body).expect("an adoption");
        seed.handle.submit_wait(req).expect("write");
        id
    };
    // 行を書いた後・コミットの前: DB だけを書く前に戻す。
    std::fs::copy(saved.join("db"), &db).expect("restore the db");
    {
        let (core, _rx) = start(dir.path(), ON, 0).await;
        let back: Vec<AdoptionBody> = core
            .records(KIND_ADOPTION)
            .into_iter()
            .filter(|e| e.id == id)
            .filter_map(|e| e.body_as::<AdoptionBody>().ok())
            .collect();
        let turns = core.records(KIND_TURN).len();
        core.shutdown().await;
        assert_eq!(back, vec![body.clone()]);
        assert!(turns >= 6, "{turns}");
    }
    // 行を書く前: DB もジャーナルも書く前に戻す。
    std::fs::copy(saved.join("db"), &db).expect("restore the db");
    std::fs::remove_dir_all(&journal).expect("remove the journal");
    copy(&saved.join("journal"), &journal);
    let (core, _rx) = start(dir.path(), ON, 0).await;
    let none = core.records(KIND_ADOPTION).is_empty();
    let color = core.records(KIND_TURN).iter().any(|e| e.id == s.color);
    core.shutdown().await;
    assert!(none);
    assert!(color);
}

/// 根の忘れるの鍵 (試験で単位の鍵と値の鍵を作るため)。
fn root_key(seed: &Seed) -> evorag_memory::ForgetKey {
    let k = evorag_core::forget_key::ensure(&seed.store, Some(&seed.handle)).expect("a key");
    k.key().expect("ready").clone()
}

/// 単位の記録の単位の鍵 (`UnitKeyRef` の書き方。自由記述の属性は属性の鍵)。
fn unit_key_of(core: &Core, key: &evorag_memory::ForgetKey, value: &str) -> UnitKeyRef {
    let b = core
        .records(evorag_memory::KIND_UNIT)
        .into_iter()
        .filter_map(|e| e.body_as::<evorag_memory::UnitBody>().ok())
        .find(|b| b.value == value)
        .unwrap_or_else(|| panic!("a unit of {value}"));
    UnitKeyRef {
        aspect: if b.free {
            evorag_memory::aspect_key(key, &b.aspect).to_hex()
        } else {
            b.aspect.clone()
        },
        entity: b.entity,
        vk: b.vk,
    }
}

/// 支え (`support`) を `turns` と `units` にした学習の候補を書く。
fn plant_learned(seed: &Seed, term: &str, turns: &[Id], units: Vec<UnitKeyRef>) -> Id {
    use evorag_memory::{
        CandidateKey, LearnedBody, LearnedPayload, LearnedSupport, SrcRev, learned_id, learned_ops,
    };
    let id = learned_id("analysis", "root", &CandidateKey::Term(term));
    let body = LearnedBody {
        stage: "analysis".into(),
        scope: "root".into(),
        payload: LearnedPayload::default(),
        support: LearnedSupport {
            src: turns.iter().map(|&turn| SrcRev { turn, rev: 0 }).collect(),
            count: u32::try_from(turns.len() + units.len()).expect("small"),
            units,
        },
        eval: None,
        state: evorag_memory::LEARNED_CANDIDATE.into(),
        rules: 1,
    };
    seed.write(learned_ops(id, Timestamp::from_millis(NOW), &body, None).expect("learned"));
    id
}

/// 目当ての単位の鍵を `units` にし、出典を `turn` にした学習の事例を書く。
fn plant_case(seed: &Seed, turn: Id, units: Vec<UnitKeyRef>) -> Id {
    use evorag_memory::{CaseBody, CaseInput, CaseLabel, CaseTarget, SrcRev, case_id, case_ops};
    let src = vec![SrcRev { turn, rev: 0 }];
    let target = CaseTarget { pair: None, units };
    let id = case_id("dictionary", &src, &target);
    let body = CaseBody {
        stage: "dictionary".into(),
        src,
        input: CaseInput::default(),
        target,
        label: CaseLabel {
            positive: true,
            record: turn,
        },
        at: NOW,
        rules: 1,
    };
    seed.write(case_ops(id, Timestamp::from_millis(NOW), &body, None).expect("case"));
    id
}

const COLOR_LEDGERS: fn() -> Vec<String> = || {
    vec![
        units_only(&[world(1, "好きな色", "青")]),
        units_only(&[]),
        units_only(&[]),
    ]
};

/// 色の往復の「青」を伏せ字にして忘れ (応答も伏せる)、その印を解く。終えたコアは止める。
async fn forget_and_unblock_blue(root: &Path) -> Seeded {
    let s = seed(root, true, false);
    let (core, mut rx) = start_with(root, ON, COLOR_LEDGERS(), 0).await;
    let l = list(&core, &mut rx).await;
    let target = rows(&l, "青").into_iter().next().expect("a row").0;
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
    let Event::UnitForgetPreviewInfo { preview } = until(&mut rx, |e| {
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
    let ev = until(&mut rx, |e| {
        matches!(
            e,
            Event::UnitForgotten { .. } | Event::UnitForgetRejected { .. }
        )
    })
    .await;
    assert!(matches!(ev, Event::UnitForgotten { .. }), "{ev:?}");
    core.command(Command::ShowForgottenUnits);
    let Event::ForgottenUnitsInfo { items } =
        until(&mut rx, |e| matches!(e, Event::ForgottenUnitsInfo { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(items.len(), 1, "{items:?}");
    core.command(Command::UnblockUnit {
        target: items[0].target,
    });
    until(&mut rx, |e| matches!(e, Event::ForgottenUnitsInfo { .. })).await;
    core.shutdown().await;
    s
}

/// セッションを消すと、支えの根拠のターンがすべてそのセッションにあり、支えの単位がそのセッションだけから導いた
/// 単位の鍵である候補を消す (値の鍵の指示が無くても、単位が消えるので支えが消える)。支えの単位の鍵だけの候補も
/// 同じ。ほかに残る単位の鍵を支えに持つ候補は残す。
///
/// verifies: 04 §7.9 (学習の結果と候補の行: 支えがすべて消える候補を消す), 04 §5.10, 04 §7.1 (セッションの削除)
#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_session_deletes_candidates_supported_by_its_units() {
    let dir = TempDir::new("learning-delete-units");
    let s = seed(dir.path(), true, false);
    let (core, _rx) = start_with(dir.path(), ON, COLOR_LEDGERS(), 0).await;
    core.shutdown().await;
    let planted = {
        let seed = Seed::open(dir.path(), NOW + MIN, 17);
        let key = root_key(&seed);
        let (core, _rx) = {
            drop(seed);
            start(dir.path(), ON, 0).await
        };
        let blue = unit_key_of(&core, &key, "青");
        core.shutdown().await;
        let seed = Seed::open(dir.path(), NOW + MIN, 18);
        let other = UnitKeyRef {
            entity: "self".into(),
            aspect: "pet".into(),
            vk: "00".repeat(32),
        };
        [
            plant_learned(&seed, "both", &[s.color], vec![blue.clone()]),
            plant_learned(&seed, "units", &[], vec![blue]),
            plant_learned(&seed, "kept", &[s.color], vec![other]),
        ]
    };
    let (core, mut rx) = start(dir.path(), ON, 0).await;
    assert!(
        planted
            .iter()
            .all(|&id| has(&core, (evorag_memory::KIND_LEARNED, id)))
    );
    core.command(Command::OpenSession {
        id: s.color_session,
    });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.command(Command::DeleteSession);
    until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    core.settle().await;
    let left: Vec<bool> = planted
        .iter()
        .map(|&id| has(&core, (evorag_memory::KIND_LEARNED, id)))
        .collect();
    core.shutdown().await;
    assert_eq!(left, [false, false, true]);
}

/// 忘れた値の印を `unblock` で解いた後に、言い直したターンから学んだ事例は、起動の当て直しで消えない (印を解いた
/// 忘れるは、根拠のターンが `unblock` の指示より前のものだけに当たる)。解く前のターンから学んだ同じ値の事例は、
/// 当て直しで消える。
///
/// verifies: 04 §7.2 (当て直し・印を解いた忘れる), 04 §7.5 (`unblock`), 04 §7.9 (学習の事例の行)
#[tokio::test(flavor = "multi_thread")]
async fn cases_learned_after_an_unblock_survive_the_startup_replay() {
    let dir = TempDir::new("learning-unblock");
    let s = forget_and_unblock_blue(dir.path()).await;
    let (later, before) = {
        let seed = Seed::open(dir.path(), NOW + 30 * MIN, 19);
        let key = root_key(&seed);
        let blue = UnitKeyRef {
            entity: "self".into(),
            aspect: evorag_memory::aspect_key(&key, "好きな色").to_hex(),
            vk: evorag_memory::value_key(&key, "青").to_hex(),
        };
        let again = seed.session("また色の話");
        let (said, _) = seed.pair(
            again,
            "やっぱり好きな色は青です。",
            "そうでしたか。",
            None,
            Vec::new(),
        );
        (
            plant_case(&seed, said, vec![blue.clone()]),
            plant_case(&seed, s.answer, vec![blue]),
        )
    };
    let (core, _rx) = start(dir.path(), ON, 0).await;
    let kept = has(&core, (evorag_memory::KIND_CASE, later));
    let old = has(&core, (evorag_memory::KIND_CASE, before));
    core.shutdown().await;
    assert!(kept, "a case learned after the unblock was deleted");
    assert!(!old, "a case from before the unblock was kept");
}

/// 忘れる → 印を解く → 値を言い直す → 言い直した値を含む問いから別名ができる → 起動し直す、で別名が残る。印を
/// 解いた忘れるは、解く前のきっかけの問いにだけ当てる (別名を足すときのふるいと、忘れる・起動時の当て直しで消す
/// 判定の両方)。
///
/// verifies: 04 §5.9 (「忘れる・private・削除」), 04 §7.2 (当て直し・印を解いた指示), 04 §7.5 (`unblock`)
#[tokio::test(flavor = "multi_thread")]
async fn aliases_built_after_an_unblock_survive_the_startup_replay() {
    let dir = TempDir::new("alias-unblock");
    forget_and_unblock_blue(dir.path()).await;
    let earlier = {
        let seed = Seed::open(dir.path(), NOW + 30 * MIN, 19);
        let again = seed.session("また色の話");
        let (said, _) = seed.pair(
            again,
            "やっぱり好きな色は青です。",
            "そうでしたか。",
            None,
            Vec::new(),
        );
        seed.clock.advance(20 * MIN);
        let talk = seed.session("もう一度思い出す");
        let (earlier, _) = seed.pair(
            talk,
            "群青の空模様と青について覚えてる？",
            "覚えていません。",
            Some(TurnObs::default()),
            Vec::new(),
        );
        seed.pair(
            talk,
            "好きな色は何だったかな？",
            "青と話していました。",
            Some(TurnObs {
                rephrase: Some(earlier),
                ..TurnObs::default()
            }),
            vec![said],
        );
        seed.pair(talk, "ありがとう。", "どういたしまして。", None, Vec::new());
        earlier
    };
    // 書き足したターンからも別名を求めるよう、全件の作り直しにする (ふつうは発話の確定の後に足す)。
    evorag_store::testutil::raw_remove_meta(dir.path(), evorag_store::meta::ALIAS_STATE);
    let (core, _rx) = start(dir.path(), ON, 0).await;
    let built: Vec<Id> = aliases(&core)
        .into_iter()
        .filter(|(_, b)| b.src.turn == earlier)
        .map(|(id, _)| id)
        .collect();
    core.shutdown().await;
    assert_eq!(built.len(), 1, "no alias was built from the re-said value");
    let (core, _rx) = start(dir.path(), ON, 0).await;
    let kept = aliases(&core).into_iter().any(|(id, _)| id == built[0]);
    core.shutdown().await;
    assert!(
        kept,
        "the alias built after the unblock was deleted at startup"
    );
}
