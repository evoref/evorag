//! 決定論の整理 (04 §5.7、07 §3、v0.6 の根): 話題の群・見出し・`/memory` の頭・時系列・群を開く・忘れると削除の
//! 波及。llama-server と埋め込みのモデルは記録の再生で置き換える (09 §3.3)。群の辺は、同じ entity (`self` を除く) の
//! 単位を両方の区切りに持つことで決まるようにする (再生の埋め込みの余弦に頼らない)。会話の文と値は架空のもの。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use evorag_core::power::Power;
use evorag_core::{Core, CoreConfig, MemoryConfig, PromptLanguage, SleepConfig};
use evorag_llm::replay::ReplayClient;
use evorag_llm::{Generation, LlmClient};
use evorag_memory::{
    AssistantTurn, KIND_PROPOSAL, KIND_SESSION, KIND_TOPIC, KIND_TURN, KIND_UNIT, METHOD_BUNDLED,
    ModelProbeBody, TARGET_CONVERSATION, ThresholdBody, TopicBody, TopicTitleBody, TurnState,
    UnitBody, Writes,
};
use evorag_store::testutil::TempDir;
use evorag_store::{
    Envelope, OpenOptions, Read, Store, WriteOp, WriteRequest, Writer, WriterHandle,
};
use evorag_types::api::{
    Command, Event, OutlineTopics, PrivateScope, Timeline, TimelineScope, UnitAspect, UnitRef,
    UnitRow,
};
use evorag_types::{Id, IdGen, ManualClock, Timestamp, UuidV7Gen};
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

/// 応答のモデル (記録の再生の llama-server)。`chats` は順に使う答え (B2・見出しの呼び出しと応答)。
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

/// 埋め込みのモデル (本文から決定的に作る 8 次元のベクトル)。
fn embedder() -> Arc<ReplayClient> {
    Arc::new(
        ReplayClient::from_json(
            r#"{
              "props": {"build_info": "b1-test", "model_path": "/m/emb.gguf", "total_slots": 4,
                        "default_generation_settings": {"n_ctx": 8192}},
              "models": {"data": [{"id": "emb", "meta": {"n_params": 5, "size": 3, "n_vocab": 7}}]},
              "embed": {"dim": 8}
            }"#,
        )
        .expect("a cassette"),
    )
}

/// 生成を終えた答え。
fn out(text: &str) -> String {
    format!(
        r#"{{"events": [{{"delta": {}}}, {{"done": {{"prompt_tokens": 120, "completion_tokens": 30}}}}]}}"#,
        serde_json::to_string(text).expect("a string")
    )
}

/// entity `e` の `world` の単位の候補 1 つ。
fn world_of(s: u32, e: &str, a: &str, v: &str) -> String {
    format!(
        r#"{{"s": {s}, "l": "world", "e": "{e}", "a": "{a}", "v": "{v}", "m": "fact", "tn": "current", "old": "", "when": ""}}"#
    )
}

/// entity `e` の出来事 (`episode`) の単位の候補 1 つ。
fn episode_of(s: u32, e: &str, a: &str, v: &str, when: &str) -> String {
    format!(
        r#"{{"s": {s}, "l": "episode", "e": "{e}", "a": "{a}", "v": "{v}", "m": "fact", "tn": "past", "old": "", "when": "{when}"}}"#
    )
}

/// 自分の `world` の単位の候補 1 つ。
fn world(s: u32, a: &str, v: &str) -> String {
    world_of(s, "self", a, v)
}

/// B2 の出力 (区切りの鍵は出さない)。
fn units_only(units: &[String]) -> String {
    out(&format!(
        r#"{{"keys": [], "units": [{}], "corrections": []}}"#,
        units.join(", ")
    ))
}

/// 見出しの呼び出しの答え。
fn title(t: &str, picks: &[u32]) -> String {
    out(&serde_json::json!({"title": t, "picks": picks}).to_string())
}

/// コアを起動する前に、v0.6 の根に会話・点検の結果・しきい値・指示を書く口。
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

    /// 往復 1 つ (発話と完了した応答)。1 秒ずつ時計を進める。発話のターンを返す。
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

    /// 点検の結果 (型縛りと B2 の型の点検に通った) と、どの往復も添えるしきい値。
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
                threshold: Some(-100.0),
                band_low: Some(-200.0),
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

/// 長い待機を試験で起こせる構成 (AC 電源・長い待機の無操作 0 秒)。`organize` と `titles` は整理と見出しの入り切り。
fn config(root: &Path, at: i64, organize: bool, titles: bool) -> CoreConfig {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(at)));
    let mut aux = evorag_llm::RequestExtra::new();
    aux.insert(
        "chat_template_kwargs".into(),
        serde_json::json!({"enable_thinking": false}),
    );
    let probe = evorag_core::Probe {
        power: || Power::Ac,
        ..evorag_core::Probe::system()
    };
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
        probe,
        model_name: "test".into(),
        ignored_config: Vec::new(),
        embed: Some(embedder() as Arc<dyn LlmClient>),
        rerank: None,
        memory: MemoryConfig::default(),
        aux_request_extra: aux,
        probe_models: false,
        sleep: SleepConfig {
            organize,
            topic_titles: titles,
            long_idle: Duration::ZERO,
            ..SleepConfig::immediate()
        },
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
async fn start(
    root: &Path,
    llm: &ReplayClient,
    organize: bool,
    titles: bool,
) -> (Core, UnboundedReceiver<Event>) {
    let (core, rx, _) = Core::start(config(root, NOW, organize, titles), Arc::new(llm.clone()))
        .await
        .expect("start");
    core.hold(true);
    (core, rx)
}

/// 止めを解き、裏の手順 (長い待機の見出しを含む) が終わるまで待ってから、また止める。
async fn run_background(core: &Core) {
    core.hold(false);
    core.settle().await;
    core.settle_background().await;
    core.hold(true);
}

fn unit_id(core: &Core, value: &str) -> Id {
    core.records(KIND_UNIT)
        .into_iter()
        .find(|e| e.body_as::<UnitBody>().is_ok_and(|b| b.value == value))
        .map(|e| e.id)
        .unwrap_or_else(|| panic!("a unit of {value}"))
}

fn topics(core: &Core) -> Vec<(Id, TopicBody)> {
    core.records(KIND_TOPIC)
        .into_iter()
        .filter_map(|e| e.body_as::<TopicBody>().ok().map(|b| (e.id, b)))
        .collect()
}

fn title_ledgers(core: &Core) -> Vec<(Id, TopicTitleBody)> {
    core.records(KIND_PROPOSAL)
        .into_iter()
        .filter_map(|e| {
            e.body_as::<TopicTitleBody>()
                .ok()
                .filter(|b| b.call == evorag_memory::CALL_TOPIC_TITLE)
                .map(|b| (e.id, b))
        })
        .collect()
}

fn value_row(list: &evorag_types::api::UnitList, aspect: &str) -> UnitRef {
    list.groups
        .iter()
        .filter(|g| {
            g.aspect == UnitAspect::Dict(aspect.into())
                || g.aspect == UnitAspect::Free(aspect.into())
        })
        .flat_map(|g| &g.rows)
        .find_map(|r| match r {
            UnitRow::Value { key, .. } => Some(key.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("a value row of {aspect}"))
}

async fn unit_list(core: &Core, rx: &mut UnboundedReceiver<Event>) -> evorag_types::api::UnitList {
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } = until(rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    list
}

async fn timeline(
    core: &Core,
    rx: &mut UnboundedReceiver<Event>,
    scope: TimelineScope,
) -> Timeline {
    core.command(Command::ShowTimeline { scope });
    let Event::TimelineInfo { timeline, .. } =
        until(rx, |e| matches!(e, Event::TimelineInfo { .. })).await
    else {
        unreachable!()
    };
    timeline
}

const HIKE: &str = "友だちの太郎と2026年10月12日に高尾山に登りました。";
const GEAR: &str = "太郎は新しい登山靴を買ったそうです。";
const PET: &str = "柴犬を飼っています。";

/// 太郎の話を 2 つのセッションに、関係の無い犬の話を 3 つ目のセッションに書く。
fn seed_three(root: &Path) -> (Id, Id) {
    let seed = Seed::open(root, NOW - 90 * MIN, 1);
    seed.ready();
    let a = seed.session("山");
    seed.pair(a, HIKE, "いいですね。");
    seed.clock.advance(20 * MIN);
    let b = seed.session("買い物");
    seed.pair(b, GEAR, "楽しみですね。");
    seed.clock.advance(20 * MIN);
    let c = seed.session("犬");
    seed.pair(c, PET, "かわいいですね。");
    (a, b)
}

fn b2_three() -> Vec<String> {
    vec![
        units_only(&[episode_of(
            1,
            "太郎",
            "したこと",
            "高尾山",
            "2026年10月12日",
        )]),
        units_only(&[world_of(1, "太郎", "持ち物", "新しい登山靴")]),
        units_only(&[world(1, "pet", "柴犬")]),
    ]
}

/// 2 つのセッションにまたがる同じ entity の単位が 1 つの話題の群になり、長い待機で見出しを呼んで台帳を書く。`/memory`
/// の頭に予定・目次・最近の話題が、`/memory topic` に代表の単位が先に、`/memory timeline` に日付のある単位が出る。
///
/// verifies: 04 §5.7 (話題の群の作り方・見出しの呼び出し・見出しの台帳・時系列), 04 §4 (長い待機の段取り),
/// 07 §3 (`/memory` の頭・`/memory topic`・`/memory timeline`)
#[tokio::test(flavor = "multi_thread")]
async fn a_topic_is_built_titled_and_shown() {
    let dir = TempDir::new("organize-basic");
    let root = dir.path().to_path_buf();
    seed_three(&root);
    let mut chats = b2_three();
    chats.push(title("太郎と登山", &[1]));
    let llm = chat(&chats);
    let (core, mut rx) = start(&root, &llm, true, true).await;
    run_background(&core).await;
    let hike = unit_id(&core, "高尾山");
    let gear = unit_id(&core, "新しい登山靴");
    let pet = unit_id(&core, "柴犬");
    let all = topics(&core);
    assert_eq!(all.len(), 1, "{all:?}");
    let (topic, body) = &all[0];
    assert_eq!(body.units, {
        let mut v = vec![hike, gear];
        v.sort();
        v
    });
    assert!(!body.units.contains(&pet));
    assert_eq!(body.sessions, 2);
    assert_eq!(body.from.as_deref(), Some("2026-10-12"));
    let ledgers = title_ledgers(&core);
    assert_eq!(ledgers.len(), 1, "{ledgers:?}");
    let (_, t) = &ledgers[0];
    assert_eq!(t.topic, Some(*topic));
    assert_eq!(t.status, "complete");
    assert_eq!(t.output.title.as_deref(), Some("太郎と登山"));
    assert_eq!(t.inputs.lines.len(), 2);
    assert!(t.inputs.lines.iter().all(|l| l.vks.len() == 2));
    // 行は並びの日付の新しい順 (日付の無い単位は後ろ): 1 番は高尾山。
    assert_eq!(t.output.picks, vec![hike]);

    let list = unit_list(&core, &mut rx).await;
    let outline = list.outline.expect("an outline on the v0.6 root");
    let OutlineTopics::Listed { topics: toc, .. } = &outline.topics else {
        panic!("topics are listed: {outline:?}")
    };
    assert_eq!(toc.len(), 1);
    assert_eq!(toc[0].id, *topic);
    assert_eq!(toc[0].title.as_deref(), Some("太郎と登山"));
    assert_eq!(toc[0].units, 2);

    core.command(Command::ShowTopic { topic: *topic });
    let Event::TopicInfo { topic: view, .. } =
        until(&mut rx, |e| matches!(e, Event::TopicInfo { .. })).await
    else {
        unreachable!()
    };
    let view = view.expect("the topic opens");
    assert_eq!(view.picks.len(), 1);
    assert_eq!(view.picks[0].value, "高尾山");
    assert_eq!(view.rest.len(), 1);

    let tl = timeline(&core, &mut rx, TimelineScope::Entity("太郎".into())).await;
    let Timeline::Rows {
        rows,
        undated,
        more,
    } = tl
    else {
        panic!("rows: {tl:?}")
    };
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].value, "高尾山");
    assert_eq!(undated, 1);
    assert_eq!(more, 0);
    let tl = timeline(
        &core,
        &mut rx,
        TimelineScope::Entity("存在しない名前".into()),
    )
    .await;
    assert!(matches!(tl, Timeline::NoEntity), "{tl:?}");
    core.shutdown().await;
}

/// 忘れると、その単位を持つ群と、送った行の値の鍵が当たる見出しの台帳が消える (台帳ごと)。
///
/// verifies: 04 §5.7 (見出しの台帳と忘れる), 04 §7.9 (v0.6 の置き場所への忘れるの波及)
#[tokio::test(flavor = "multi_thread")]
async fn forgetting_a_unit_removes_its_topic_and_title() {
    let dir = TempDir::new("organize-forget");
    let root = dir.path().to_path_buf();
    seed_three(&root);
    let mut chats = b2_three();
    chats.push(title("太郎と登山", &[1]));
    let llm = chat(&chats);
    let (core, mut rx) = start(&root, &llm, true, true).await;
    run_background(&core).await;
    assert_eq!(topics(&core).len(), 1);
    assert_eq!(title_ledgers(&core).len(), 1);
    let list = unit_list(&core, &mut rx).await;
    let target = value_row(&list, "したこと");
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
    core.settle().await;
    assert!(topics(&core).is_empty(), "the topic is gone with the unit");
    assert!(
        title_ledgers(&core).is_empty(),
        "the title ledger is gone with the forgotten value"
    );
    run_background(&core).await;
    assert!(topics(&core).is_empty(), "one session is left; no topic");
    core.shutdown().await;
}

/// セッションを消すと、その単位を持つ群と、行の単位がそのセッションに根拠を持つ見出しの台帳が同じ依頼で消える。
///
/// verifies: 04 §5.7 (見出しの台帳とセッションの削除), 04 §7.9 (セッションの削除)
#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_session_removes_topics_and_titles() {
    let dir = TempDir::new("organize-delete");
    let root = dir.path().to_path_buf();
    let (a, _) = seed_three(&root);
    let mut chats = b2_three();
    chats.push(title("太郎と登山", &[1]));
    let llm = chat(&chats);
    let (core, mut rx) = start(&root, &llm, true, true).await;
    run_background(&core).await;
    assert_eq!(topics(&core).len(), 1);
    assert_eq!(title_ledgers(&core).len(), 1);
    assert_eq!(core.indexed_title_keys().len(), 1);
    core.command(Command::OpenSession { id: a });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.command(Command::DeleteSession);
    until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    // 知らせた時点で、群の ID (見出しの鍵の ID) が索引から外れている。
    assert!(
        core.indexed_title_keys().is_empty(),
        "{:?}",
        core.indexed_title_keys()
    );
    core.settle().await;
    assert!(topics(&core).is_empty());
    assert!(title_ledgers(&core).is_empty());
    core.shutdown().await;
}

/// 行の単位が DB にもう無い見出しの台帳は、関係の無いセッションを消すときにも同じ依頼で消える (消した単位の ID
/// だけでは拾えない台帳を残さない)。
///
/// verifies: 04 §5.7 (見出しの台帳とセッションの削除。作りの細目 (M6.5))
#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_session_removes_a_title_with_a_missing_unit() {
    let dir = TempDir::new("organize-delete-missing");
    let root = dir.path().to_path_buf();
    let a = {
        let seed = Seed::open(&root, NOW - 90 * MIN, 1);
        seed.ready();
        let a = seed.session("犬");
        seed.pair(a, PET, "かわいいですね。");
        let mut body = TopicTitleBody::new(seed.ids.next_id());
        body.inputs.lines = vec![evorag_memory::TitleLine {
            unit: seed.ids.next_id(),
            vks: Vec::new(),
        }];
        body.output.title = Some("架空の見出し".into());
        body.status = "complete".into();
        let (_, req) = seed.writes().topic_title(&body, &[]).expect("a title");
        seed.handle.submit_wait(req).expect("write");
        a
    };
    let llm = chat(&[]);
    let (core, mut rx) = start(&root, &llm, false, false).await;
    assert_eq!(title_ledgers(&core).len(), 1);
    core.command(Command::OpenSession { id: a });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.command(Command::DeleteSession);
    until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    assert!(
        title_ledgers(&core).is_empty(),
        "{:?}",
        title_ledgers(&core)
    );
    core.shutdown().await;
}

/// private にした単位を持つ群は消え、作り直しでも private の単位は群・時系列に入らない。
///
/// verifies: AC-FR-321-2, 04 §5.7 (群の点は private でない単位、時系列は private でない単位), 04 §7.9 (private の単位が
/// 時系列・群に出ない)
#[tokio::test(flavor = "multi_thread")]
async fn a_private_unit_leaves_topics_and_the_timeline() {
    let dir = TempDir::new("organize-private");
    let root = dir.path().to_path_buf();
    seed_three(&root);
    let mut chats = b2_three();
    chats.push(title("太郎と登山", &[1]));
    let llm = chat(&chats);
    let (core, mut rx) = start(&root, &llm, true, true).await;
    run_background(&core).await;
    assert_eq!(topics(&core).len(), 1);
    let list = unit_list(&core, &mut rx).await;
    let target = value_row(&list, "持ち物");
    core.command(Command::SetUnitPrivate {
        target,
        scope: PrivateScope::ValueOnly,
    });
    let ev = until(&mut rx, |e| {
        matches!(e, Event::UnitsUpdated { .. } | Event::UnitOpRejected { .. })
    })
    .await;
    assert!(matches!(ev, Event::UnitsUpdated { .. }), "{ev:?}");
    core.settle().await;
    assert!(
        topics(&core).is_empty(),
        "the topic with the private unit is gone"
    );
    run_background(&core).await;
    assert!(topics(&core).is_empty());
    let tl = timeline(&core, &mut rx, TimelineScope::All).await;
    let Timeline::Rows { rows, undated, .. } = tl else {
        panic!("rows: {tl:?}")
    };
    assert!(rows.iter().any(|r| r.value == "高尾山"), "{rows:?}");
    assert!(rows.iter().all(|r| r.value != "新しい登山靴"), "{rows:?}");
    assert_eq!(undated, 1, "the private unit is not counted");
    core.shutdown().await;
}

/// entity `e` の予定 (`episode`、時制 `planned`) の単位の候補 1 つ。
fn planned_of(s: u32, e: &str, a: &str, v: &str, when: &str) -> String {
    format!(
        r#"{{"s": {s}, "l": "episode", "e": "{e}", "a": "{a}", "v": "{v}", "m": "fact", "tn": "planned", "old": "", "when": "{when}"}}"#
    )
}

/// 日付の順を確かめる会話 (今日は `NOW` の日、2026-11-18)。書く順は日付の順と違えておく。
const PLAN_FAR: &str = "太郎と2026年12月20日に高尾山に登る予定です。";
const BOUGHT: &str = "太郎は2026年10月12日に登山靴を買いました。";
const RAINWEAR: &str = "私も2026年10月12日に雨具を買いました。";
const PLAN_NEAR: &str = "2026年12月5日に京都へ行く予定です。";
const PLAN_PAST: &str = "2026年11月1日に健診を受ける予定でした。";
const PLAN_SOMEDAY: &str = "いつか海の近くへ引っ越す予定です。";
const OPENING: &str = "駅前の喫茶店は2026年12月1日に開店します。";

/// 太郎の話 (予定と買い物) を 2 つのセッションに、ほかの予定と出来事をそれぞれ別のセッションに書く。B2 の答えも返す。
fn seed_dated(root: &Path) -> Vec<String> {
    let seed = Seed::open(root, NOW - 200 * MIN, 1);
    seed.ready();
    let talks: [(&str, &[&str]); 6] = [
        ("山", &[PLAN_FAR]),
        ("買い物", &[BOUGHT, RAINWEAR]),
        ("旅", &[PLAN_NEAR]),
        ("健診", &[PLAN_PAST]),
        ("いつか", &[PLAN_SOMEDAY]),
        ("店", &[OPENING]),
    ];
    for (title, texts) in talks {
        let s = seed.session(title);
        for t in texts {
            seed.pair(s, t, "そうなんですね。");
        }
        seed.clock.advance(20 * MIN);
    }
    vec![
        units_only(&[planned_of(1, "太郎", "予定", "高尾山", "2026年12月20日")]),
        units_only(&[
            episode_of(1, "太郎", "したこと", "登山靴", "2026年10月12日"),
            episode_of(2, "self", "したこと", "雨具", "2026年10月12日"),
        ]),
        units_only(&[planned_of(1, "self", "予定", "京都", "2026年12月5日")]),
        units_only(&[planned_of(1, "self", "予定", "健診", "2026年11月1日")]),
        // 日付の無い予定 (`world` の単位。出来事は日付が無ければ発話の日になる)。
        units_only(&[
            r#"{"s": 1, "l": "world", "e": "self", "a": "residence", "v": "海の近く", "m": "fact", "tn": "planned", "old": "", "when": ""}"#
                .to_owned(),
        ]),
        units_only(&[
            r#"{"s": 1, "l": "episode", "e": "駅前の喫茶店", "a": "できごと", "v": "開店", "m": "fact", "tn": "current", "old": "", "when": "2026年12月1日"}"#
                .to_owned(),
        ]),
    ]
}

/// 時系列の行の値。
fn values(tl: &Timeline) -> (Vec<String>, usize) {
    let Timeline::Rows { rows, undated, .. } = tl else {
        panic!("rows: {tl:?}")
    };
    (rows.iter().map(|r| r.value.clone()).collect(), *undated)
}

/// `/memory` の予定の節には、時制が予定の単位のうち、今日以降の日付のものが日付の順に、その後に日付の無いものが出る
/// (過ぎた日付の予定と、予定でない単位は出ない)。書いた順や単位の ID の順に依らない。
///
/// verifies: AC-FR-910-1, 07 §3 (`/memory` の頭の予定)
#[tokio::test(flavor = "multi_thread")]
async fn the_schedule_lists_upcoming_and_undated_plans_in_date_order() {
    let dir = TempDir::new("organize-schedule");
    let root = dir.path().to_path_buf();
    let llm = chat(&seed_dated(&root));
    let (core, mut rx) = start(&root, &llm, true, false).await;
    run_background(&core).await;
    let list = unit_list(&core, &mut rx).await;
    let outline = list.outline.expect("an outline on the v0.6 root");
    let schedule: Vec<Id> = outline.schedule.iter().map(|r| r.unit).collect();
    let want: Vec<Id> = ["京都", "高尾山", "海の近く"]
        .iter()
        .map(|v| unit_id(&core, v))
        .collect();
    assert_eq!(schedule, want, "{outline:?}");
    assert_eq!(outline.schedule_more, 0);
    core.shutdown().await;
}

/// `/memory timeline` は日付のある単位を日付の順に並べ (同じ日は層・entity・属性・ID の順)、日付の無い単位は数だけを
/// 示す。entity で絞ると、その entity の単位だけ。話題の群で絞ると、その群の単位だけ (群の区切りにある別の entity の
/// 単位を含み、群に入らない単位を含まない)。
///
/// verifies: AC-FR-911-1, 04 §5.7 (時系列の並び), 07 §3 (`/memory timeline`)
#[tokio::test(flavor = "multi_thread")]
async fn the_timeline_is_in_date_order_and_narrows_by_entity_and_topic() {
    let dir = TempDir::new("organize-timeline");
    let root = dir.path().to_path_buf();
    let llm = chat(&seed_dated(&root));
    let (core, mut rx) = start(&root, &llm, true, false).await;
    run_background(&core).await;

    let all = timeline(&core, &mut rx, TimelineScope::All).await;
    assert_eq!(
        values(&all),
        (
            ["雨具", "登山靴", "健診", "開店", "京都", "高尾山"]
                .map(str::to_owned)
                .to_vec(),
            1
        ),
        "{all:?}"
    );
    let taro = timeline(&core, &mut rx, TimelineScope::Entity("太郎".into())).await;
    assert_eq!(
        values(&taro),
        (["登山靴", "高尾山"].map(str::to_owned).to_vec(), 0),
        "{taro:?}"
    );
    let all_topics = topics(&core);
    assert_eq!(all_topics.len(), 1, "{all_topics:?}");
    let topic = timeline(&core, &mut rx, TimelineScope::Topic(all_topics[0].0)).await;
    assert_eq!(
        values(&topic),
        (["雨具", "登山靴", "高尾山"].map(str::to_owned).to_vec(), 0),
        "{topic:?}"
    );
    core.shutdown().await;
}

/// `memory.organize = false` では群を作らず、`/memory` の目次は「切っている」、時系列の群の指定は使えない。
/// `memory.topic_titles = false` では群は作るが見出しを呼ばない。
///
/// verifies: AC-FR-910-2, 07 §4.2 (`memory.organize`・`memory.topic_titles`), 07 §3 (切っているとき)
#[tokio::test(flavor = "multi_thread")]
async fn the_switches_turn_topics_and_titles_off() {
    let dir = TempDir::new("organize-off");
    let root = dir.path().to_path_buf();
    seed_three(&root);
    let llm = chat(&b2_three());
    let (core, mut rx) = start(&root, &llm, false, true).await;
    run_background(&core).await;
    assert!(topics(&core).is_empty());
    assert!(title_ledgers(&core).is_empty());
    let list = unit_list(&core, &mut rx).await;
    let outline = list.outline.expect("an outline");
    assert!(matches!(outline.topics, OutlineTopics::Off), "{outline:?}");
    let tl = timeline(
        &core,
        &mut rx,
        TimelineScope::Topic(Id::from_bytes([7; 16])),
    )
    .await;
    assert!(matches!(tl, Timeline::OrganizeOff), "{tl:?}");
    core.shutdown().await;

    let dir = TempDir::new("organize-no-titles");
    let root = dir.path().to_path_buf();
    seed_three(&root);
    let llm = chat(&b2_three());
    let (core, _rx) = start(&root, &llm, true, false).await;
    run_background(&core).await;
    assert_eq!(topics(&core).len(), 1);
    assert!(title_ledgers(&core).is_empty());
    core.shutdown().await;
}

const SHOP: &str = "よく行く店は喫茶ミモザです。";

/// 見出しは、導出の時点のふるいを通して、群の ID の項目として語彙の索引に入る (検索の鍵)。見出しの語句に当たる
/// 値を忘れると (群の単位でなくても)、見出しの台帳を台帳ごと消し、群も消して、見出しの鍵を知らせる前に索引から
/// 除く。群は次の短い待機で作り直し、見出しは次の長い待機で呼び直す。
///
/// verifies: 04 §5.7 (使い方: 見出しを検索の鍵に足す、見出しの台帳と忘れる), 04 §7.9 (見出しの台帳への忘れるの波及)
#[tokio::test(flavor = "multi_thread")]
async fn forgetting_a_word_of_a_heading_removes_the_heading_and_its_key() {
    let dir = TempDir::new("organize-title-forget");
    let root = dir.path().to_path_buf();
    {
        let seed = Seed::open(&root, NOW - 90 * MIN, 1);
        seed.ready();
        let a = seed.session("山");
        seed.pair(a, HIKE, "いいですね。");
        seed.clock.advance(20 * MIN);
        let b = seed.session("買い物");
        seed.pair(b, GEAR, "楽しみですね。");
        seed.clock.advance(20 * MIN);
        let c = seed.session("店");
        seed.pair(c, SHOP, "落ち着く店ですね。");
    }
    let llm = chat(&[
        units_only(&[episode_of(
            1,
            "太郎",
            "したこと",
            "高尾山",
            "2026年10月12日",
        )]),
        units_only(&[world_of(1, "太郎", "持ち物", "新しい登山靴")]),
        units_only(&[world(1, "よく行く店", "喫茶ミモザ")]),
        title("太郎と喫茶ミモザ", &[1]),
        title("太郎と登山", &[1]),
    ]);
    let (core, mut rx) = start(&root, &llm, true, true).await;
    run_background(&core).await;
    let shop = unit_id(&core, "喫茶ミモザ");
    let all = topics(&core);
    assert_eq!(all.len(), 1, "{all:?}");
    let topic = all[0].0;
    assert!(
        !all[0].1.units.contains(&shop),
        "the shop is not in the topic"
    );
    assert_eq!(
        core.indexed_title_keys(),
        vec![(topic, "太郎と喫茶ミモザ".to_owned())],
        "the heading is a search key with the topic ID"
    );

    let list = unit_list(&core, &mut rx).await;
    let target = value_row(&list, "よく行く店");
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
    // 知らせた時点で、見出しの台帳と群と見出しの鍵が無い。
    assert!(
        title_ledgers(&core).is_empty(),
        "{:?}",
        title_ledgers(&core)
    );
    assert!(topics(&core).is_empty());
    assert!(
        core.indexed_title_keys().is_empty(),
        "{:?}",
        core.indexed_title_keys()
    );

    // 群を作り直し、見出しを呼び直す。忘れた語は見出しにも鍵にも戻らない。
    run_background(&core).await;
    let all = topics(&core);
    assert_eq!(all.len(), 1, "{all:?}");
    let ledgers = title_ledgers(&core);
    assert_eq!(ledgers.len(), 1, "{ledgers:?}");
    assert_eq!(ledgers[0].1.output.title.as_deref(), Some("太郎と登山"));
    assert_eq!(
        core.indexed_title_keys(),
        vec![(all[0].0, "太郎と登山".to_owned())]
    );
    core.shutdown().await;
}

/// 群の (単位の値, 区切り, セッションの数, 期間の初め, 終わり)。
type TopicRow = (Vec<String>, Vec<Id>, u32, Option<String>, Option<String>);

/// 裏の処理を終えた後の根の状態 (強制終了の後に作り直したものと比べる)。単位と群の ID は根の鍵から作るので根ごとに
/// 違い、見出しの台帳の ID と時刻は呼ぶたびに変わるので、値・群の中身・見出しで比べる。
#[derive(Debug, PartialEq)]
struct Rebuilt {
    turns: usize,
    units: Vec<String>,
    /// 群ごとの (単位の値, 区切り, セッションの数, 期間)。
    topics: Vec<TopicRow>,
    /// 見出しの台帳ごとの (群の単位の値, 状態, 見出し)。
    titles: Vec<(Vec<String>, String, Option<String>)>,
}

fn rebuilt(core: &Core) -> Rebuilt {
    let values: std::collections::BTreeMap<Id, String> = core
        .records(KIND_UNIT)
        .into_iter()
        .filter_map(|e| e.body_as::<UnitBody>().ok().map(|b| (e.id, b.value)))
        .collect();
    let named = |ids: &[Id]| {
        let mut v: Vec<String> = ids
            .iter()
            .map(|i| values.get(i).cloned().unwrap_or_else(|| format!("?{i}")))
            .collect();
        v.sort();
        v
    };
    let all = topics(core);
    let mut topic_rows: Vec<_> = all
        .iter()
        .map(|(_, b)| {
            (
                named(&b.units),
                b.segments.clone(),
                b.sessions,
                b.from.clone(),
                b.to.clone(),
            )
        })
        .collect();
    topic_rows.sort();
    let mut titles: Vec<(Vec<String>, String, Option<String>)> = title_ledgers(core)
        .into_iter()
        .map(|(_, t)| {
            let units = all
                .iter()
                .find(|(id, _)| Some(*id) == t.topic)
                .map(|(_, b)| named(&b.units))
                .unwrap_or_default();
            (units, t.status, t.output.title)
        })
        .collect();
    titles.sort();
    let mut units: Vec<String> = values.into_values().collect();
    units.sort();
    Rebuilt {
        turns: core.records(KIND_TURN).len(),
        units,
        topics: topic_rows,
        titles,
    }
}

/// 強制終了の子: `kill` の点まで、3 つの区切りの台帳・導出・話題の群・見出しを流す。
#[tokio::test(flavor = "multi_thread")]
async fn v06_fault_child() {
    let Some((point, root)) = kill::child() else {
        return;
    };
    let mut chats = b2_three();
    chats.push(title("太郎と登山", &[1]));
    let llm = chat(&chats);
    Core::record_points_at_start(&root, kill::stop_at(&point));
    let (core, _rx) = start(&root, &llm, true, true).await;
    core.record_points(Some(kill::stop_at(&point)));
    run_background(&core).await;
    kill::not_reached();
    core.shutdown().await;
}

/// v0.6 の注入の点: 区切りの台帳 (`index.changed` を同じコミットで書く)・話題の群・見出しの台帳の書き込みのコミットの
/// 前と後で子のプロセスを強制終了し、起動し直して裏の処理を流すと、会話を失わず、単位・群・見出しが止めずに通したときと
/// 同じに作り直される。
///
/// verifies: 09 §4 (v0.6 の注入の点), 04 §5.7 (話題の群と見出しは作り直せる派生), 04 §5.5 (`index.changed`)
#[tokio::test(flavor = "multi_thread")]
async fn v06_commits_killed_midway_are_rebuilt() {
    let reference = {
        let dir = TempDir::new("organize-fault-ref");
        seed_three(dir.path());
        let mut chats = b2_three();
        chats.push(title("太郎と登山", &[1]));
        let llm = chat(&chats);
        let (core, _rx) = start(dir.path(), &llm, true, true).await;
        run_background(&core).await;
        let r = rebuilt(&core);
        core.shutdown().await;
        r
    };
    assert_eq!(reference.topics.len(), 1, "{reference:?}");
    assert_eq!(reference.titles.len(), 1, "{reference:?}");
    // 点と、起動し直した後にまだ呼ぶ答え (区切りは順に呼ぶ)。
    let tail = |from: usize| {
        let mut v = b2_three().split_off(from);
        v.push(title("太郎と登山", &[1]));
        v
    };
    for (point, rest) in [
        ("ledger_commit", tail(1)),
        ("topics_before_write", tail(3)),
        ("topics_commit", tail(3)),
        ("title_before_write", tail(3)),
        ("title_commit", Vec::new()),
    ] {
        let dir = TempDir::new("organize-fault");
        seed_three(dir.path());
        let ended = kill::run_child("v06_fault_child", point, dir.path());
        assert_eq!(ended, kill::Ended::Killed, "{point}");
        let llm = chat(&rest);
        let (core, _rx) = start(dir.path(), &llm, true, true).await;
        run_background(&core).await;
        let got = rebuilt(&core);
        core.shutdown().await;
        assert_eq!(got, reference, "{point}");
    }
}
