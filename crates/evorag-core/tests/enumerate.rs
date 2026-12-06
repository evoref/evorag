//! 列挙 (05 §3.9、v0.6 の根) と列挙用のしきい値の使い方 (05 §3.7)。llama-server は記録の再生で置き換える (09 §3.3)。
//! 再生のリランカーは、共通の文字の数 − 10 を値にする。
//!
//! 会話と点検の結果としきい値は、コアを起動する前に v0.6 の根へ直接書いておく。往復のしきい値は高くして往復を
//! 添えず (列挙の単位だけで Fire になることを見る)、列挙用のしきい値は、映画の単位が越え関係の無い単位が越えない値に
//! する。会話の文と値は架空のもの。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use evorag_core::{Core, CoreConfig, MemoryConfig, PromptLanguage};
use evorag_llm::replay::ReplayClient;
use evorag_llm::{Generation, LlmClient};
use evorag_memory::{
    AssistantTurn, KIND_SESSION, KIND_TURN, KIND_UNIT, METHOD_BUNDLED, ModelProbeBody,
    TARGET_CONVERSATION, TARGET_UNIT, ThresholdBody, TurnBody, TurnObs, TurnState, UnitBody,
    Writes,
};
use evorag_store::testutil::TempDir;
use evorag_store::{
    Envelope, OpenOptions, Read, Store, WriteOp, WriteRequest, Writer, WriterHandle,
};
use evorag_types::api::{Command, Event, PrivateScope, UnitRef, UnitRow};
use evorag_types::{Id, ManualClock, Timestamp, UuidV7Gen};
use tokio::sync::mpsc::UnboundedReceiver;

const NOW: i64 = 1_795_000_000_000;
const MIN: i64 = 60_000;
const WAIT: Duration = Duration::from_secs(30);

/// 映画を観た出来事 (セッション, 発話, 値, 日付の表現)。セッションを作る順と日付の順を変えてある。
const MOVIES: [(usize, &str, &str, &str); 4] = [
    (
        0,
        "2026年5月2日に映画の港町の灯台を観ました。",
        "映画の港町の灯台",
        "2026年5月2日",
    ),
    (
        0,
        "2026年2月1日に映画の赤い自転車を観ました。",
        "映画の赤い自転車",
        "2026年2月1日",
    ),
    (
        1,
        "2026年3月14日に映画の星の砂時計を観ました。",
        "映画の星の砂時計",
        "2026年3月14日",
    ),
    (
        2,
        "2026年1月20日に映画の雲の上の図書館を観ました。",
        "映画の雲の上の図書館",
        "2026年1月20日",
    ),
];
/// 関係の無い単位の発話 (セッション 2 の 2 つ目)。
const SHOP: &str = "よく行く店は喫茶ミモザです。";
/// 件数の意図があり、主語を明示する問い (entity は `self`)。
const QUERY: &str = "私は映画を何回観た？";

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

/// 出来事 (`episode`) の単位の候補 1 つ (wire の形)。
fn episode(s: u32, a: &str, v: &str, when: &str) -> String {
    format!(
        r#"{{"s": {s}, "l": "episode", "e": "self", "a": "{a}", "v": "{v}", "m": "fact", "tn": "past", "old": "", "when": "{when}"}}"#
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

    /// 点検の結果と、往復のしきい値 (往復を添えない高い値) と、列挙用のしきい値 (`passed` が偽なら較正に落ちた記録)。
    fn ready(&self, enum_passed: Option<bool>) {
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
                threshold: Some(100.0),
                band_low: Some(99.0),
                stats: Default::default(),
            })
            .expect("a threshold");
        self.write(ops);
        if let Some(passed) = enum_passed {
            let ops = self
                .writes()
                .save_threshold(&ThresholdBody {
                    reranker_key: rr_key(),
                    target: TARGET_UNIT.into(),
                    version: 1,
                    method: METHOD_BUNDLED.into(),
                    cases: evorag_retrieval::enum_calibrate::enum_cases_id("ja"),
                    passed,
                    threshold: Some(-8.0),
                    band_low: None,
                    stats: Default::default(),
                })
                .expect("an enumeration threshold");
            self.write(ops);
        }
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

fn config(root: &Path, at: i64, rerank: bool) -> CoreConfig {
    config_with(
        root,
        at,
        rerank.then(|| reranker() as Arc<dyn LlmClient>),
        false,
    )
}

/// リランカーの口 (`rerank`) と先に済ませる処理 (`precompute`、05 §4.5) を選ぶ構成。
fn config_with(
    root: &Path,
    at: i64,
    rerank: Option<Arc<dyn LlmClient>>,
    precompute: bool,
) -> CoreConfig {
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
        rerank,
        memory: MemoryConfig::default(),
        aux_request_extra: aux,
        probe_models: false,
        sleep: evorag_core::SleepConfig::immediate(),
        memory_enabled: true,
        precompute,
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

async fn start(
    root: &Path,
    at: i64,
    llm: &ReplayClient,
    rerank: bool,
) -> (Core, UnboundedReceiver<Event>) {
    start_with(root, config(root, at, rerank), llm).await
}

async fn start_with(
    root: &Path,
    cfg: CoreConfig,
    llm: &ReplayClient,
) -> (Core, UnboundedReceiver<Event>) {
    assert_eq!(cfg.data_root, root);
    let (core, rx, _) = Core::start(cfg, Arc::new(llm.clone()))
        .await
        .expect("start");
    core.hold(true);
    (core, rx)
}

async fn run_background(core: &Core) {
    core.hold(false);
    core.settle().await;
    core.settle_background().await;
    core.hold(true);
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

async fn new_session(core: &Core, rx: &mut UnboundedReceiver<Event>) {
    core.command(Command::NewSession {
        title: "新しい話".into(),
    });
    until(rx, |e| matches!(e, Event::SessionOpened { .. })).await;
}

fn unit_of(core: &Core, value: &str) -> (Id, UnitBody) {
    core.records(KIND_UNIT)
        .into_iter()
        .find_map(|e| {
            e.body_as::<UnitBody>()
                .ok()
                .filter(|b| b.value == value)
                .map(|b| (e.id, b))
        })
        .unwrap_or_else(|| {
            let all: Vec<String> = core
                .records(KIND_UNIT)
                .into_iter()
                .filter_map(|e| e.body_as::<UnitBody>().ok())
                .map(|b| format!("{}:{}:{:?}", b.aspect, b.value, b.when))
                .collect();
            panic!("a unit of {value} in {all:?}")
        })
}

/// 応答の要求に送った文脈 (システムを除く) の本文。
fn answer_text(llm: &ReplayClient, text: &str) -> String {
    let found: Vec<evorag_llm::ChatRequest> = llm
        .requests()
        .into_iter()
        .filter(|r| r.messages.last().is_some_and(|m| m.content.ends_with(text)))
        .collect();
    let last = found.last().expect("an answer request");
    last.messages
        .iter()
        .filter(|m| m.role != evorag_llm::Role::System)
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// 3 つのセッションに映画を観た出来事 4 件と、関係の無い単位 1 件を書き、導出まで済ませる。会話のセッションを返す。
async fn seeded(
    root: &Path,
    enum_passed: Option<bool>,
    answers: usize,
) -> (Core, UnboundedReceiver<Event>, ReplayClient, Vec<Id>) {
    let rerank = (enum_passed.is_some() || answers > 0).then(|| reranker() as Arc<dyn LlmClient>);
    seeded_with(root, enum_passed, answers, rerank, false).await
}

/// [`seeded`] の、リランカーの口と先に済ませる処理を選べるもの。
async fn seeded_with(
    root: &Path,
    enum_passed: Option<bool>,
    answers: usize,
    rerank: Option<Arc<dyn LlmClient>>,
    precompute: bool,
) -> (Core, UnboundedReceiver<Event>, ReplayClient, Vec<Id>) {
    let sessions = {
        let seed = Seed::open(root, NOW - 90 * MIN, 1);
        seed.ready(enum_passed);
        let mut ids: Vec<Id> = Vec::new();
        for (n, title) in ["映画の話 1", "映画の話 2", "映画の話 3"]
            .iter()
            .enumerate()
        {
            let s = seed.session(title);
            for (_, text, _, _) in MOVIES.iter().filter(|m| m.0 == n) {
                seed.pair(s, text, "いいですね。");
            }
            if n == 2 {
                seed.pair(s, SHOP, "落ち着く店ですね。");
            }
            seed.clock.advance(20 * MIN);
            ids.push(s);
        }
        ids
    };
    let mut chats = vec![
        units_only(&[
            episode(1, "したこと", MOVIES[0].2, MOVIES[0].3),
            episode(2, "したこと", MOVIES[1].2, MOVIES[1].3),
        ]),
        units_only(&[episode(1, "したこと", MOVIES[2].2, MOVIES[2].3)]),
        units_only(&[
            episode(1, "したこと", MOVIES[3].2, MOVIES[3].3),
            world(2, "よく行く店", "喫茶ミモザ"),
        ]),
    ];
    chats.extend((0..answers).map(|i| out(&format!("答え {i}"))));
    let llm = chat(&chats);
    let (core, rx) = start_with(root, config_with(root, NOW, rerank, precompute), &llm).await;
    run_background(&core).await;
    (core, rx, llm, sessions)
}

/// 映画の単位の ID を、日付の順 (1 月 20 日・2 月 1 日・3 月 14 日・5 月 2 日) に。
fn movies_by_date(core: &Core) -> Vec<Id> {
    [3usize, 1, 2, 0]
        .iter()
        .map(|&i| unit_of(core, MOVIES[i].2).0)
        .collect()
}

/// 3 つのセッションにまたがる 4 件の出来事を「何回」と問うと、列挙の窓が 4 件で日付の順に並ぶ。往復は添えない値でも、
/// 列挙の単位だけで Fire にする。観測値に、集めた数・由来・リランクの値・しきい値の版・数えた単位 (日付の順)・窓の
/// 数を残す。
///
/// verifies: AC-FR-425-1, 05 §3.9 (1〜11 と 13), 05 §3.6 (`enumerate`・`query` の `enumerate`・`versions` の
/// `enumerate`)
#[tokio::test(flavor = "multi_thread")]
async fn four_events_in_three_sessions_are_listed_by_date() {
    let dir = TempDir::new("enumerate-basic");
    let (core, mut rx, llm, _) = seeded(dir.path(), Some(true), 1).await;
    let expected = movies_by_date(&core);
    let shop = unit_of(&core, "喫茶ミモザ").0;
    // 日付が解けている (並びは `when` の順)。
    let dates: Vec<String> = expected
        .iter()
        .map(|id| {
            core.records(KIND_UNIT)
                .into_iter()
                .find(|e| e.id == *id)
                .and_then(|e| e.body_as::<UnitBody>().ok())
                .and_then(|b| b.when.and_then(|w| w.from))
                .unwrap_or_default()
        })
        .collect();
    assert_eq!(
        dates,
        ["2026-01-20", "2026-02-01", "2026-03-14", "2026-05-02"]
    );
    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, QUERY).await;
    let answer = core
        .records(KIND_TURN)
        .into_iter()
        .filter_map(|e| e.body_as::<TurnBody>().ok())
        .find(|b| b.obs.as_ref() == Some(&obs))
        .expect("the answer");
    core.shutdown().await;

    let q = obs.query.clone().expect("query");
    assert!(q.count);
    assert_eq!(q.entity.as_deref(), Some("self"), "{q:?}");
    assert_eq!(q.enumerate, Some(true));
    let e = obs.enumerate.clone().expect("enumerate");
    assert_eq!(e.listed, expected, "by date: {e:?}");
    assert!(!e.listed.contains(&shop));
    assert_eq!((e.packed, e.omitted), (4, 0), "{e:?}");
    assert_eq!(e.threshold_version, Some(1));
    assert!(e.pool >= 4, "{e:?}");
    // 決定論のつながりと話題の群 (2. の 4・5、M6.5) の分も由来ごとに数える。
    assert_eq!(
        e.pool,
        e.from.index + e.from.date + e.from.entity + e.from.link + e.from.topic,
        "{e:?}"
    );
    assert!(e.reranked.windows(2).all(|w| w[0].score >= w[1].score));
    assert_eq!(obs.versions.get("enumerate").map(String::as_str), Some("3"));
    assert!(
        !obs.degraded
            .iter()
            .any(|d| d.starts_with("enum") || d == "no_enum_threshold"),
        "{obs:?}"
    );
    // 往復はしきい値に届かないが、列挙の単位で Fire になる。
    let record = answer.recall.expect("a recall record");
    assert_eq!(record.decision, evorag_memory::RecallDecision::Fire);
    assert!(obs.reranked.iter().all(|r| f64::from(r.score) < 100.0));
    // 列挙の窓は日付の順に並び、出典の番号はセッションごと。
    let sent = answer_text(&llm, QUERY);
    assert!(sent.contains("該当しそうな記録: 4 件 (日付の順)"), "{sent}");
    let at = |v: &str| sent.find(v).unwrap_or_else(|| panic!("{v} in {sent}"));
    let order = [
        at("雲の上の図書館"),
        at("赤い自転車"),
        at("星の砂時計"),
        at("港町の灯台"),
    ];
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{sent}");
    assert!(!sent.contains("ほかに該当しそうな記録"), "{sent}");
    assert!(!sent.contains("喫茶ミモザ"), "{sent}");
    // 3 つのセッションで出典は 3 つ。
    assert_eq!(record.sources.len(), 3, "{record:?}");
    assert_eq!(answer.attached.len(), 4);
}

/// 列挙の対象の 1 件を private にすると、件数・窓・件数だけの行・観測値の `enumerate` のどこにも出ない。
///
/// verifies: AC-FR-425-2, 05 §3.9 (2 の private は集めない・8 の件数), 05 §3.6 (private で除いた単位は ID も数も
/// 書かない), 09 §3.5.3 (private の事例の列挙の件数)
#[tokio::test(flavor = "multi_thread")]
async fn a_private_unit_is_nowhere_in_the_enumeration() {
    let dir = TempDir::new("enumerate-private");
    let (core, mut rx, llm, _) = seeded(dir.path(), Some(true), 1).await;
    let (hidden, _) = unit_of(&core, "映画の星の砂時計");
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } = until(&mut rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    let target: UnitRef = list
        .groups
        .iter()
        .flat_map(|g| &g.rows)
        .find_map(|r| match r {
            UnitRow::Value { key, value, .. } if value == "映画の星の砂時計" => {
                Some(key.clone())
            }
            _ => None,
        })
        .expect("the row");
    core.command(Command::SetUnitPrivate {
        target,
        scope: PrivateScope::ValueOnly,
    });
    until(&mut rx, |e| matches!(e, Event::UnitsUpdated { .. })).await;
    core.settle().await;
    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, QUERY).await;
    core.shutdown().await;

    let e = obs.enumerate.clone().expect("enumerate");
    assert_eq!(e.listed.len(), 3, "{e:?}");
    assert_eq!((e.packed, e.omitted), (3, 0));
    assert!(!e.listed.contains(&hidden));
    assert!(!e.reranked.iter().any(|r| r.id == hidden));
    let json = serde_json::to_string(&obs).expect("json");
    assert!(!json.contains(&hidden.to_string()), "{json}");
    assert!(!obs.units.iter().any(|u| u.id == hidden));
    let sent = answer_text(&llm, QUERY);
    assert!(sent.contains("該当しそうな記録: 3 件 (日付の順)"), "{sent}");
    assert!(!sent.contains("星の砂時計"), "{sent}");
    assert!(!sent.contains("ほかに該当しそうな記録"), "{sent}");
}

/// 予算を小さくすると「ほかに N 件」の行が出て、N と窓の数の和が対象の総数と一致する。
///
/// verifies: AC-FR-425-3, 05 §3.9 (7 の詰め方・8 の予算に入らない件)
#[tokio::test(flavor = "multi_thread")]
async fn a_small_budget_shows_the_rest_as_a_count() {
    evorag_core::set_tuning(evorag_core::RecallTuning {
        count_budget: 200,
        ..evorag_core::RecallTuning::default()
    });
    let dir = TempDir::new("enumerate-budget");
    let (core, mut rx, llm, _) = seeded(dir.path(), Some(true), 1).await;
    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, QUERY).await;
    core.shutdown().await;

    let e = obs.enumerate.clone().expect("enumerate");
    assert_eq!(e.listed.len(), 4);
    assert!(e.omitted >= 1 && e.packed >= 1, "{e:?}");
    assert_eq!(e.packed + e.omitted, 4, "{e:?}");
    let sent = answer_text(&llm, QUERY);
    assert!(
        sent.contains(&format!(
            "ほかに該当しそうな記録が {} 件あります (本文は省略)",
            e.omitted
        )),
        "{sent}"
    );
    assert!(sent.contains("該当しそうな記録: 4 件 (日付の順)"), "{sent}");
    let packed = obs.packed.expect("packed");
    assert!(packed.tokens <= packed.budget, "{packed:?}");
}

/// 根拠がすべて今のセッションにある単位は、数える単位にして件数に入れるが、窓は作らず「この会話の中」と示す。
///
/// verifies: 05 §3.9 (9 の今のセッションの記録)
#[tokio::test(flavor = "multi_thread")]
async fn units_of_the_current_session_are_counted_without_a_window() {
    let dir = TempDir::new("enumerate-current");
    let (core, mut rx, llm, sessions) = seeded(dir.path(), Some(true), 1).await;
    let in_third = unit_of(&core, MOVIES[3].2).0;
    core.command(Command::OpenSession { id: sessions[2] });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    let obs = ask(&core, &mut rx, QUERY).await;
    core.shutdown().await;

    let e = obs.enumerate.clone().expect("enumerate");
    assert_eq!(e.listed.len(), 4, "{e:?}");
    assert!(e.listed.contains(&in_third));
    assert_eq!((e.packed, e.omitted), (3, 0), "{e:?}");
    let sent = answer_text(&llm, QUERY);
    assert!(sent.contains("該当しそうな記録: 4 件 (日付の順)"), "{sent}");
    assert!(sent.contains("この会話の中: 1 件"), "{sent}");
}

/// 列挙用のしきい値が合否に落ちたとき、`no_enum_threshold` が観測値に記録され、列挙せずに往復の広げ方だけで答える。
///
/// verifies: AC-FR-426-1, 05 §3.5 (`no_enum_threshold`), 05 §3.9 (13 の縮退の理由と `query.enumerate`)
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_enumeration_threshold_falls_back_to_exchanges() {
    let dir = TempDir::new("enumerate-failed");
    let (core, mut rx, llm, _) = seeded(dir.path(), Some(false), 2).await;
    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, QUERY).await;
    // 件数の意図が無い問いでは、理由を足さない。
    let plain = ask(&core, &mut rx, "映画の題は覚えてる？").await;
    core.shutdown().await;

    assert!(
        obs.degraded.iter().any(|d| d == "no_enum_threshold"),
        "{obs:?}"
    );
    assert_eq!(obs.enumerate, None);
    let q = obs.query.expect("query");
    assert_eq!(q.enumerate, Some(false));
    assert!(q.widened, "the exchanges are widened (v0.5)");
    assert!(!answer_text(&llm, QUERY).contains("該当しそうな記録"));
    assert!(!plain.degraded.iter().any(|d| d == "no_enum_threshold"));
    assert_eq!(plain.query.expect("query").enumerate, None);
}

/// 列挙用のしきい値の記録が無い (求める前) のも `no_enum_threshold`。
///
/// verifies: 05 §3.5 (`no_enum_threshold`: 列挙用のしきい値が無い)
#[tokio::test(flavor = "multi_thread")]
async fn a_missing_enumeration_threshold_is_no_enum_threshold() {
    let dir = TempDir::new("enumerate-missing");
    let (core, mut rx, _llm, _) = seeded(dir.path(), None, 1).await;
    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, QUERY).await;
    core.shutdown().await;
    assert!(
        obs.degraded.iter().any(|d| d == "no_enum_threshold"),
        "{obs:?}"
    );
    assert_eq!(obs.enumerate, None);
}

/// リランカーの無い構成では列挙しない (v0.1 の規則のまま)。縮退の理由も v0.5 と同じで、列挙の項目を書かない。
///
/// verifies: AC-FR-427-1 (リランカーの無い構成の列挙), 05 §3.5 (v0.6 の機能の、リランクの無い縮退での扱い)
#[tokio::test(flavor = "multi_thread")]
async fn without_a_reranker_nothing_is_enumerated() {
    let dir = TempDir::new("enumerate-no-rerank");
    let root = dir.path().to_path_buf();
    {
        let (core, _rx, _llm, _) = seeded(&root, None, 0).await;
        core.shutdown().await;
    }
    let llm = chat(&[out("答え")]);
    let (core, mut rx) = start(&root, NOW + MIN, &llm, false).await;
    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, QUERY).await;
    core.shutdown().await;
    assert_eq!(obs.enumerate, None);
    assert_eq!(obs.degraded, ["no_embed", "no_rerank"], "{obs:?}");
    assert_eq!(obs.query.expect("query").enumerate, None);
    assert!(!answer_text(&llm, QUERY).contains("該当しそうな記録"));
}

/// 日付の範囲が決まれば、日付の副索引で `when` が範囲と重なる単位を集める (語の重ならない問いでも)。リランクの値が
/// 列挙用のしきい値に届かない単位は数えず、往復も添えなければ Abstain のまま。
///
/// verifies: 05 §3.9 (2 の 2 の日付の副索引、13 の日付の副索引、10 の判定点)
#[tokio::test(flavor = "multi_thread")]
async fn the_date_lookup_gathers_units_in_the_range() {
    let dir = TempDir::new("enumerate-date");
    let (core, mut rx, _llm, _) = seeded(dir.path(), Some(true), 1).await;
    let march = unit_of(&core, MOVIES[2].2).0;
    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, "2026年3月は何回？").await;
    let decision = core
        .records(KIND_TURN)
        .into_iter()
        .filter_map(|e| e.body_as::<TurnBody>().ok())
        .find(|b| b.obs.as_ref() == Some(&obs))
        .and_then(|b| b.recall)
        .map(|r| r.decision);
    core.shutdown().await;

    let q = obs.query.clone().expect("query");
    assert_eq!(
        q.date_range
            .as_ref()
            .map(|d| (d.from.as_str(), d.to.as_str())),
        Some(("2026-03", "2026-03"))
    );
    let e = obs.enumerate.clone().expect("enumerate");
    assert_eq!((e.from.index, e.from.date, e.pool), (0, 1, 1), "{e:?}");
    assert_eq!(e.reranked.iter().map(|r| r.id).collect::<Vec<_>>(), [march]);
    assert!(e.listed.is_empty());
    assert_eq!(decision, Some(evorag_memory::RecallDecision::Abstain));
}

/// 決定論のつながり (05 §3.9 の 2 の 4): 単位の索引に当たった単位と同じ区切りに根拠を持つ単位は、日付の範囲の外でも
/// `link` の由来で集まり、リランクに回る。`memory.organize` は既定で入っている。
///
/// verifies: 05 §3.9 (2 の 4 の決定論のつながり、13 の M6.5 の作りの細目), 04 §5.7 (決定論のつながり)
#[tokio::test(flavor = "multi_thread")]
async fn units_in_the_same_segment_join_as_links() {
    let dir = TempDir::new("enumerate-links");
    let (core, mut rx, _llm, _) = seeded(dir.path(), Some(true), 1).await;
    let bicycle = unit_of(&core, MOVIES[1].2).0;
    let lighthouse = unit_of(&core, MOVIES[0].2).0;
    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, "2026年2月に赤い自転車は何回？").await;
    core.shutdown().await;

    let e = obs.enumerate.clone().expect("enumerate");
    assert!(e.from.link >= 1, "{e:?}");
    assert_eq!(
        e.pool,
        e.from.index + e.from.date + e.from.entity + e.from.link + e.from.topic,
        "{e:?}"
    );
    let reranked: Vec<Id> = e.reranked.iter().map(|r| r.id).collect();
    assert!(reranked.contains(&bicycle), "{e:?}");
    assert!(
        reranked.contains(&lighthouse),
        "the unit of the same segment is a link: {e:?}"
    );
}

/// 埋め込みのモデル (本文から決定的に作る 8 次元のベクトル)。話題の群を作るときだけ繋ぐ。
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

/// 話題の群 (05 §3.9 の 2 の 5): 単位の索引に当たった単位の群の単位は、日付の範囲の外で、entity も区切りも違っても
/// `topic` の由来で集まり、リランクに回る。群は埋め込みのモデルを繋いだ起動で作り、問いは埋め込みを繋がない起動で
/// 送る (単位の索引のベクトルの並びで、すべての単位が 1. に入らないようにする)。
///
/// verifies: 05 §3.9 (2 の 5 の話題の群、13 の M6.5 の作りの細目), 04 §5.7 (話題の群の作り方)
#[tokio::test(flavor = "multi_thread")]
async fn units_of_the_same_topic_join_as_topic_units() {
    const HIKE: &str = "2026年10月12日に太郎と高尾山に登りました。";
    const PHOTO: &str = "2026年9月5日に写真展に行きました。";
    const LEAVES: &str = "2026年11月3日に太郎と紅葉狩りをしました。";
    let ep = |s: u32, e: &str, v: &str, when: &str| {
        format!(
            r#"{{"s": {s}, "l": "episode", "e": "{e}", "a": "したこと", "v": "{v}", "m": "fact", "tn": "past", "old": "", "when": "{when}"}}"#
        )
    };
    let dir = TempDir::new("enumerate-topics");
    let root = dir.path().to_path_buf();
    {
        let seed = Seed::open(&root, NOW - 90 * MIN, 1);
        seed.ready(Some(true));
        let a = seed.session("山と写真");
        seed.pair(a, HIKE, "いいですね。");
        seed.pair(a, PHOTO, "素敵ですね。");
        seed.clock.advance(20 * MIN);
        let b = seed.session("紅葉");
        seed.pair(b, LEAVES, "きれいでしたか。");
    }
    let llm = chat(&[
        units_only(&[
            ep(1, "太郎", "高尾山", "2026年10月12日"),
            ep(2, "self", "写真展", "2026年9月5日"),
        ]),
        units_only(&[ep(1, "太郎", "紅葉狩り", "2026年11月3日")]),
    ]);
    let mut cfg = config(&root, NOW, true);
    cfg.embed = Some(embedder() as Arc<dyn LlmClient>);
    let (core, _rx, _) = Core::start(cfg, Arc::new(llm.clone()))
        .await
        .expect("start");
    core.hold(true);
    run_background(&core).await;
    let topics = core.records(evorag_memory::KIND_TOPIC);
    assert_eq!(topics.len(), 1, "one topic over the two sessions");
    let leaves = unit_of(&core, "紅葉狩り").0;
    let hike = unit_of(&core, "高尾山").0;
    let photo = unit_of(&core, "写真展").0;
    core.shutdown().await;

    let (core, mut rx) = start(&root, NOW + MIN, &chat(&[out("1 回です")]), true).await;
    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, "2026年11月に紅葉狩りは何回？").await;
    core.shutdown().await;

    let e = obs.enumerate.clone().expect("enumerate");
    assert!(e.from.topic >= 1, "{e:?}");
    assert_eq!(
        e.pool,
        e.from.index + e.from.date + e.from.entity + e.from.link + e.from.topic,
        "{e:?}"
    );
    let reranked: Vec<Id> = e.reranked.iter().map(|r| r.id).collect();
    assert!(reranked.contains(&leaves), "{e:?}");
    assert!(reranked.contains(&hike), "the same entity is a link: {e:?}");
    assert!(
        reranked.contains(&photo),
        "the unit of the same topic joins: {e:?}"
    );
}

/// 列挙の単位は、件数・一覧の言い方を除いた問いでリランクする。往復の問いと違うので、要求は 2 回 (往復を先に、続けて
/// 単位)。観測値の `versions` に、列挙の版 3・問いの分析の語の版・導出の指紋の頭 16 桁を書く。
///
/// verifies: 05 §3.9 (4 の「単位の問い」), 05 §3.4 (「単位の問いが違うとき」), 05 §3.6 (`versions`)
#[tokio::test(flavor = "multi_thread")]
async fn units_are_reranked_with_the_query_without_count_words() {
    let dir = TempDir::new("enumerate-unit-query");
    let rr = reranker();
    let (core, mut rx, _llm, _) = seeded_with(
        dir.path(),
        Some(true),
        1,
        Some(rr.clone() as Arc<dyn LlmClient>),
        false,
    )
    .await;
    new_session(&core, &mut rx).await;
    let before = rr.rerank_requests().len();
    let obs = ask(&core, &mut rx, QUERY).await;
    core.shutdown().await;

    let e = obs.enumerate.clone().expect("enumerate");
    assert_eq!(e.listed.len(), 4, "{e:?}");
    let sent = rr.rerank_requests().split_off(before);
    let unit_query = "私は映画を観た？";
    // 往復の要求 (除く前の問い) を先に、単位の要求 (除いた問い) を後に送る。
    let expected: Vec<(String, usize)> = (!obs.reranked.is_empty())
        .then(|| (QUERY.to_owned(), obs.reranked.len()))
        .into_iter()
        .chain([(unit_query.to_owned(), e.reranked.len())])
        .collect();
    assert_eq!(sent, expected);
    assert_eq!(obs.versions.get("enumerate").map(String::as_str), Some("3"));
    assert_eq!(
        obs.versions.get("query_words").map(String::as_str),
        Some("1")
    );
    let derive = obs.versions.get("derive").expect("the derive fingerprint");
    assert_eq!(derive.len(), 16, "{derive}");
    assert!(derive.chars().all(|c| c.is_ascii_hexdigit()), "{derive}");
}

/// 先読み (入力が止まったときに下書きで想起を済ませる経路) でも、先読みの時点の時刻とずれで問いの日付の範囲を求め、
/// 送った発話が下書きと同じなら、その観測値 (`query.date_range`) を残す。
///
/// verifies: 05 §3.1 (6 の「先読みでも求める」), 05 §4.5 (入力が止まったとき), 05 §3.6 (`query` の `date_range`)
#[tokio::test(flavor = "multi_thread")]
async fn a_prefetched_recall_resolves_the_date_range() {
    let dir = TempDir::new("enumerate-prefetch-date");
    let (core, mut rx, _llm, _) = seeded_with(
        dir.path(),
        Some(true),
        1,
        Some(reranker() as Arc<dyn LlmClient>),
        true,
    )
    .await;
    new_session(&core, &mut rx).await;
    let draft = "2026年3月に映画を何回観た？";
    core.command(Command::InputIdle { text: draft.into() });
    core.settle_precompute().await;
    let obs = ask(&core, &mut rx, draft).await;
    core.shutdown().await;

    assert_eq!(
        obs.prefetch.as_ref().map(|p| p.kind.as_str()),
        Some("a"),
        "the prefetched recall is used: {obs:?}"
    );
    let q = obs.query.clone().expect("query");
    assert_eq!(
        q.date_range
            .as_ref()
            .map(|d| (d.from.as_str(), d.to.as_str())),
        Some(("2026-03", "2026-03")),
        "{q:?}"
    );
    // 解けた範囲で列挙の条件を満たし、先読みの想起で列挙した。
    let e = obs.enumerate.clone().expect("enumerate");
    assert!(!e.listed.is_empty(), "{e:?}");
}

/// 単位の要求 (件数の言い方を除いた問い) だけを `delay` 遅らせるリランカー。
struct SlowUnits(Arc<ReplayClient>, Duration);

impl LlmClient for SlowUnits {
    fn health(&self) -> evorag_llm::BoxFuture<'_, Result<(), evorag_llm::LlmError>> {
        self.0.health()
    }
    fn server_info(
        &self,
    ) -> evorag_llm::BoxFuture<'_, Result<evorag_llm::ServerInfo, evorag_llm::LlmError>> {
        self.0.server_info()
    }
    fn count_tokens<'a>(
        &'a self,
        text: &'a str,
    ) -> evorag_llm::BoxFuture<'a, Result<usize, evorag_llm::LlmError>> {
        self.0.count_tokens(text)
    }
    fn chat(
        &self,
        req: evorag_llm::ChatRequest,
    ) -> evorag_llm::BoxFuture<'_, Result<Box<dyn evorag_llm::ChatStream>, evorag_llm::LlmError>>
    {
        self.0.chat(req)
    }
    fn rerank<'a>(
        &'a self,
        query: &'a str,
        documents: &'a [String],
    ) -> evorag_llm::BoxFuture<'a, Result<Vec<f32>, evorag_llm::LlmError>> {
        Box::pin(async move {
            if query == evorag_retrieval::window::without_count_words(QUERY) {
                tokio::time::sleep(self.1).await;
            }
            self.0.rerank(query, documents).await
        })
    }
}

/// 単位の要求だけが締切 (往復と合わせて 400 ms) に遅れたときは、単位の列挙をせずに往復だけで答える (`enum_slow`)。
///
/// verifies: 05 §3.4 (「単位の問いが違うとき」の締切), 05 §3.5 (`enum_slow`)
#[tokio::test(flavor = "multi_thread")]
async fn a_late_unit_request_is_enum_slow() {
    let dir = TempDir::new("enumerate-unit-late");
    let rr = reranker();
    let slow: Arc<dyn LlmClient> = Arc::new(SlowUnits(rr.clone(), Duration::from_millis(600)));
    let (core, mut rx, _llm, _) = seeded_with(dir.path(), Some(true), 1, Some(slow), false).await;
    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, QUERY).await;
    core.shutdown().await;

    assert!(obs.enumerate.is_none(), "{obs:?}");
    assert!(
        obs.degraded.iter().any(|d| d == "enum_slow"),
        "{:?}",
        obs.degraded
    );
    assert!(
        !obs.degraded
            .iter()
            .any(|d| d == "rerank_deadline" || d == "rerank_error"),
        "{:?}",
        obs.degraded
    );
    // 単位の要求は送った (締切に遅れた)。
    assert_eq!(obs.query.and_then(|q| q.enumerate), Some(true));
}
