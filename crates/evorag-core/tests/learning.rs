//! 学習の輪の段 1 (13、v0.6 の M6.8)。llama-server は記録の再生で置き換える (09 §3.3)。再生のリランカーは、共通の
//! 文字の数 − 10 を値にする。
//!
//! 応答の観測値 (リランクした往復と生の値) と想起への操作を、コアを起動する前に v0.6 の根へ直接書いておく。値は
//! 合成したもので、会話の文は架空のもの。較正のしきい値を 100・帯の下限を 0 に置く (同梱の較正の事例の値はどれも
//! これより低いので、段 1 の候補はしきい値を動かさず、2 件目の下限だけで良くなる)。

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use evorag_core::power::Power;
use evorag_core::{Core, CoreConfig, LearningSwitches, MemoryConfig, PromptLanguage, SleepConfig};
use evorag_llm::replay::ReplayClient;
use evorag_llm::{Generation, LlmClient};
use evorag_memory::{
    AdoptionBody, AssistantTurn, CaseBody, EvalSummary, KIND_ADOPTION, KIND_CASE, KIND_SESSION,
    KIND_TURN, LearnedPayload, METHOD_BUNDLED, ORIGIN_LEARNING_AUTO, RecallDecision,
    RecallFeedbackBody, RecallRecord, Reranked, TARGET_CONVERSATION, ThresholdBody, TurnObs,
    TurnState, Writes,
};
use evorag_store::testutil::TempDir;
use evorag_store::{
    Envelope, OpenOptions, Read, Store, WriteOp, WriteRequest, Writer, WriterHandle,
};
use evorag_types::api::{Command, Event, LearnedList, LearningStop};
use evorag_types::{Id, ManualClock, MessageKey, Timestamp, UuidV7Gen};
use tokio::sync::mpsc::UnboundedReceiver;

const NOW: i64 = 1_795_000_000_000;
const HOUR: i64 = 3_600_000;
const WAIT: Duration = Duration::from_secs(60);

fn rr_key() -> String {
    let meta = evorag_llm::ModelMeta {
        n_params: Some(5),
        size: Some(6),
        n_vocab: Some(7),
        n_ctx_train: None,
    };
    evorag_llm::model_key("/m/rr.gguf", &meta, "rr")
}

fn scope() -> String {
    format!("rerank:{}:conversation", rr_key())
}

fn chat(replies: usize) -> ReplayClient {
    let one = r#"{"events": [{"delta": "了解です"}, {"done": {}}]}"#;
    ReplayClient::from_json(&format!(
        r#"{{
          "props": {{"build_info": "b1-test", "model_path": "/m/chat.gguf", "total_slots": 1,
                     "default_generation_settings": {{"n_ctx": 8192}}}},
          "models": {{"data": [{{"id": "chat.gguf", "meta": {{"n_params": 1, "size": 2, "n_vocab": 3}}}}]}},
          "health": true,
          "chats": [{}]
        }}"#,
        vec![one; replies].join(", ")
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

/// コアを起動する前に、v0.6 の根へ書く口。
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
    fn pair(&self, session: Id, user: &str, obs: Option<TurnObs>, fire: bool) -> (Id, Id) {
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
                    text: "了解です".into(),
                    model_key: None,
                    generation: None,
                    attached: Vec::new(),
                    error: None,
                    recall: Some(RecallRecord {
                        decision: if fire {
                            RecallDecision::Fire
                        } else {
                            RecallDecision::Abstain
                        },
                        sources: Vec::new(),
                    }),
                    obs,
                },
            )
            .expect("a reply");
        self.write(ops);
        (u, a)
    }

    fn feedback(&self, op: &str, answer: Id, target: Id) {
        let (_, ops) = self
            .writes()
            .recall_feedback(&RecallFeedbackBody {
                op: op.into(),
                answer,
                target,
                score: None,
                reranker: Some(rr_key()),
            })
            .expect("feedback");
        self.write(ops);
    }

    fn adoption(&self, body: &AdoptionBody) -> Id {
        let (id, req) = self.writes().adoption(body).expect("an adoption");
        self.handle.submit_wait(req).expect("write");
        id
    }

    fn threshold(&self, version: u32) {
        self.threshold_with(version, 0.0);
    }

    /// しきい値 100・帯の下限 `band_low` の較正の値。
    fn threshold_with(&self, version: u32, band_low: f64) {
        let ops = self
            .writes()
            .save_threshold(&ThresholdBody {
                reranker_key: rr_key(),
                target: TARGET_CONVERSATION.into(),
                version,
                method: METHOD_BUNDLED.into(),
                cases: evorag_retrieval::calibrate::cases_id("ja"),
                passed: true,
                threshold: Some(100.0),
                band_low: Some(band_low),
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

/// 往復の観測値 (リランクした往復と生の値、値の高い順)。
fn obs(reranked: &[(Id, f32)]) -> TurnObs {
    TurnObs {
        reranked: reranked
            .iter()
            .map(|(id, score)| Reranked {
                id: *id,
                score: *score,
            })
            .collect(),
        reranker: Some(rr_key()),
        threshold_version: Some(1),
        versions: BTreeMap::from([("recall".to_owned(), "4".to_owned())]),
        ..TurnObs::default()
    }
}

/// 記憶の往復 (候補の往復として指す) を 5 つ書く。
fn memory_pairs(seed: &Seed) -> Vec<Id> {
    let s = seed.session("記憶");
    (0..5)
        .map(|i| {
            seed.pair(s, &format!("観葉植物の水やりの記録 {i}"), None, false)
                .0
        })
        .collect()
}

/// 段 1 の事例になる往復と印を書く。正の事例は、目当ての往復が 2 件目の下限 (50) より下の 40 にあり、下限を
/// 下げると添わる。負の事例は、目当ての往復が 10 で、どの下限でも添わらない (4 件を添えている)。
fn mark(seed: &Seed, s: Id, pool: &[Id], positive: bool, n: usize) {
    let (top, a, b, c, target) = (pool[4], pool[2], pool[3], pool[1], pool[0]);
    let reranked: Vec<(Id, f32)> = if positive {
        vec![(top, 120.0), (a, 70.0), (b, 70.0), (target, 40.0)]
    } else {
        vec![
            (top, 120.0),
            (a, 70.0),
            (b, 70.0),
            (c, 70.0),
            (target, 10.0),
        ]
    };
    let (_, answer) = seed.pair(
        s,
        &format!("観葉植物の水やりの頻度 {n}"),
        Some(obs(&reranked)),
        true,
    );
    seed.feedback(
        if positive { "attach" } else { "irrelevant" },
        answer,
        target,
    );
}

/// 材料 (正 10・負 20) と保留の切片 (正 6・負 24) の 60 件の事例を書く。
fn seed_cases(seed: &Seed, pool: &[Id]) {
    let s = seed.session("問い");
    let mut n = 0;
    for (pos, neg) in [(10, 20), (6, 24)] {
        for i in 0..30 {
            n += 1;
            mark(seed, s, pool, i < pos, n);
        }
        assert_eq!(pos + neg, 30);
    }
}

fn config(root: &Path, at: i64, learning: LearningSwitches) -> CoreConfig {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(at)));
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
        probe: evorag_core::Probe {
            power: || Power::Ac,
            ..evorag_core::Probe::system()
        },
        model_name: "test".into(),
        ignored_config: Vec::new(),
        embed: None,
        rerank: Some(reranker() as Arc<dyn LlmClient>),
        memory: MemoryConfig {
            learning,
            ..MemoryConfig::default()
        },
        aux_request_extra: Default::default(),
        probe_models: false,
        sleep: SleepConfig {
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

async fn learned(core: &Core, rx: &mut UnboundedReceiver<Event>) -> LearnedList {
    core.command(Command::ShowLearned);
    match until(rx, |e| matches!(e, Event::LearnedInfo { .. })).await {
        Event::LearnedInfo { list } => list,
        _ => unreachable!(),
    }
}

/// 操作の答え (更新した一覧か、断った理由)。
async fn answer(
    core: &Core,
    rx: &mut UnboundedReceiver<Event>,
    cmd: Command,
) -> Result<LearnedList, MessageKey> {
    core.command(cmd);
    match until(rx, |e| {
        matches!(
            e,
            Event::LearnedUpdated { .. } | Event::LearnedRejected { .. }
        )
    })
    .await
    {
        Event::LearnedUpdated { list, .. } => Ok(list),
        Event::LearnedRejected { error, .. } => Err(error.key),
        _ => unreachable!(),
    }
}

fn read_all<T: serde::de::DeserializeOwned>(store: &Store, kind: &str) -> Vec<(Id, T)> {
    let r = store.read().expect("read");
    let mut out = Vec::new();
    r.for_each(kind, |x| {
        if let Read::Ok(e) = x {
            out.push((e.id, e.body_as().expect("a body")));
        }
        true
    })
    .expect("scan");
    out
}

fn open_store(root: &Path) -> Store {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(0)));
    let (kinds, plan) = evorag_memory::v06_root();
    Store::open_with(
        OpenOptions {
            data_root: root.to_path_buf(),
            evorag_version: "0.5.0".into(),
            kinds,
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::with_seed(clock, 1)),
            config_file: None,
        },
        plan,
    )
    .expect("open")
    .0
}

fn cases(root: &Path) -> BTreeMap<Id, CaseBody> {
    read_all::<CaseBody>(&open_store(root), KIND_CASE)
        .into_iter()
        .collect()
}

fn adoptions(root: &Path) -> Vec<(Id, AdoptionBody)> {
    read_all(&open_store(root), KIND_ADOPTION)
}

/// 問いを送り、応答の観測値を返す。
async fn ask(core: &Core, rx: &mut UnboundedReceiver<Event>, root: &Path) -> TurnObs {
    core.command(Command::NewSession {
        title: "今日".into(),
    });
    until(rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.command(Command::Send {
        text: "観葉植物の水やりの記録を教えて".into(),
        long_inputs: Vec::new(),
    });
    let Event::ResponseFinished { turn, .. } =
        until(rx, |e| matches!(e, Event::ResponseFinished { .. })).await
    else {
        unreachable!()
    };
    core.settle().await;
    let _ = root;
    core.turn_body(turn.id).expect("a turn").obs.expect("obs")
}

/// 動いているコアの記録の本体。
fn live<T: serde::de::DeserializeOwned>(core: &Core, kind: &str) -> Vec<(Id, T)> {
    core.records(kind)
        .into_iter()
        .map(|e| (e.id, e.body_as().expect("a body")))
        .collect()
}

/// 動いているコアの事例の数。
fn live_cases(core: &Core) -> usize {
    core.records(KIND_CASE).len()
}

fn source(o: &TurnObs) -> Option<String> {
    o.recall_params
        .as_ref()
        .and_then(|p| p.threshold.as_ref())
        .map(|t| t.source.clone())
}

/// 事例を増えた分だけ導いた結果と、全件で導き直した結果が同じ。評価を通った候補は確認待ちになり、承認すると応答の
/// 経路で使われ、DB を消してジャーナルから戻しても採用中の値と評価の回数が同じ。較正の版を上げると使われなくなり
/// (出どころが `calibrated`)、確かめ直しに通ると戻る。
///
/// verifies: AC-FR-601-1, AC-FR-604-1, AC-FR-607-1
#[tokio::test(flavor = "multi_thread")]
async fn stage_one_is_learned_adopted_restored_and_rechecked() {
    let dir = TempDir::new("learning-stage1");
    let root = dir.path();
    {
        let seed = Seed::open(root, NOW, 11);
        seed.threshold(1);
        let pool = memory_pairs(&seed);
        // 半分だけ書いて起動し (増えた分だけ導く)、残りは後で足す。
        let s = seed.session("問い");
        for n in 0..30 {
            mark(&seed, s, &pool, n < 10, n);
        }
        drop(seed);
        let (core, _rx, _) = Core::start(
            config(root, NOW + HOUR, LearningSwitches::default()),
            Arc::new(chat(0)),
        )
        .await
        .expect("start");
        core.settle_background().await;
        core.shutdown().await;
        assert_eq!(cases(root).len(), 30, "the first marks became cases");
        let seed = Seed::open(root, NOW + 2 * HOUR, 12);
        for n in 30..60 {
            mark(&seed, s, &pool, n < 36, n);
        }
    }
    let (core, mut rx, _) = Core::start(
        config(root, NOW + 3 * HOUR, LearningSwitches::default()),
        Arc::new(chat(4)),
    )
    .await
    .expect("start");
    until(&mut rx, |e| matches!(e, Event::LearningCandidate { .. })).await;
    core.settle_background().await;
    core.shutdown().await;
    let incremental = cases(root);
    assert_eq!(incremental.len(), 60);
    // 事例を消して、全件で導き直す。
    {
        let seed = Seed::open(root, NOW + 4 * HOUR, 13);
        let ops: Vec<WriteOp> = read_all::<CaseBody>(&seed.store, KIND_CASE)
            .into_iter()
            .flat_map(|(id, _)| evorag_memory::case_delete_ops(&seed.get(KIND_CASE, id)))
            .collect();
        seed.write(ops);
    }
    let (core, mut rx, _) = Core::start(
        config(root, NOW + 5 * HOUR, LearningSwitches::default()),
        Arc::new(chat(4)),
    )
    .await
    .expect("start");
    core.settle_background().await;
    let full: BTreeMap<Id, CaseBody> = live(&core, KIND_CASE).into_iter().collect();
    assert_eq!(full, incremental, "incremental and full derivation agree");

    // 確認待ちの候補を採る。
    let list = learned(&core, &mut rx).await;
    assert_eq!(list.pending.len(), 1, "{list:?}");
    let e = &list.pending[0].evidence;
    assert_eq!((e.cases, e.improved, e.worsened), (30, Some(6), Some(0)));
    let id = list.pending[0].id;
    let list = answer(
        &core,
        &mut rx,
        Command::ApproveLearned {
            id,
            canonical: None,
        },
    )
    .await
    .expect("approved");
    assert_eq!(list.adopted.len(), 1);
    assert!(list.adopted[0].in_use && list.adopted[0].watch.is_some());
    let adoption = list.adopted[0].id;
    let o = ask(&core, &mut rx, root).await;
    assert_eq!(source(&o).as_deref(), Some("adopted"), "{o:?}");
    assert_eq!(o.versions.get("adoption"), Some(&adoption.to_string()));
    let floor = o
        .recall_params
        .as_ref()
        .unwrap()
        .floor
        .as_ref()
        .unwrap()
        .value;
    assert!(
        (floor - 40.0).abs() < 1e-6,
        "the learned floor is used: {floor}"
    );
    core.shutdown().await;
    let before = adoptions(root);

    // DB を消してジャーナルから戻しても、採用中の値と評価の回数は同じ。
    std::fs::remove_file(root.join("evorag.redb")).expect("remove the database");
    let (core, mut rx, _) = Core::start(
        config(root, NOW + 6 * HOUR, LearningSwitches::default()),
        Arc::new(chat(4)),
    )
    .await
    .expect("restore");
    core.settle_background().await;
    let list = learned(&core, &mut rx).await;
    assert_eq!(
        list.adopted.iter().map(|a| a.id).collect::<Vec<_>>(),
        [adoption]
    );
    core.shutdown().await;
    assert_eq!(adoptions(root), before);

    // 較正の版を上げると、段 1 の値を使わず (出どころは較正の値)、確かめ直しに通ると戻る。
    {
        let seed = Seed::open(root, NOW + 7 * HOUR, 14);
        seed.threshold(2);
    }
    // 長い待機に入らない (確かめ直しが走らない) 設定で、較正の値が使われることを見る。
    let mut waiting = config(root, NOW + 8 * HOUR, LearningSwitches::default());
    waiting.sleep.long_idle = Duration::from_secs(3_600);
    let (core, mut rx, _) = Core::start(waiting, Arc::new(chat(4)))
        .await
        .expect("start");
    core.settle().await;
    let o = ask(&core, &mut rx, root).await;
    assert_eq!(source(&o).as_deref(), Some("calibrated"), "{o:?}");
    core.shutdown().await;
    // 長い待機で確かめ直す。
    let (core, mut rx, _) = Core::start(
        config(root, NOW + 9 * HOUR, LearningSwitches::default()),
        Arc::new(chat(4)),
    )
    .await
    .expect("start");
    core.settle_background().await;
    let recheck = live::<AdoptionBody>(&core, KIND_ADOPTION)
        .into_iter()
        .filter(|(_, b)| b.action == "recheck")
        .collect::<Vec<_>>();
    assert_eq!(recheck.len(), 1, "{}", core.cleanup_report());
    assert_eq!(
        recheck[0].1.eval.as_ref().and_then(|e| e.passed),
        Some(true)
    );
    let o = ask(&core, &mut rx, root).await;
    assert_eq!(source(&o).as_deref(), Some("adopted"), "{o:?}");
    core.shutdown().await;
}

/// 「無関係」の印を取り消すと、その印から導いた事例が消える (同じ書き込みで)。
///
/// verifies: AC-FR-601-2
#[tokio::test(flavor = "multi_thread")]
async fn undoing_an_irrelevant_mark_removes_its_case() {
    let dir = TempDir::new("learning-undo");
    let root = dir.path();
    let (answer_id, target) = {
        let seed = Seed::open(root, NOW, 21);
        seed.threshold(1);
        let pool = memory_pairs(&seed);
        let s = seed.session("問い");
        let (_, a) = seed.pair(
            s,
            "観葉植物の水やりの頻度",
            Some(obs(&[(pool[4], 120.0), (pool[0], 10.0)])),
            true,
        );
        (a, pool[0])
    };
    let (core, mut rx, _) = Core::start(
        config(root, NOW + HOUR, LearningSwitches::default()),
        Arc::new(chat(0)),
    )
    .await
    .expect("start");
    core.settle_background().await;
    let toggle = Command::ToggleIrrelevant {
        answer: answer_id,
        target,
    };
    core.command(toggle.clone());
    until(&mut rx, |e| {
        matches!(
            e,
            Event::IrrelevantChanged {
                irrelevant: true,
                ..
            }
        )
    })
    .await;
    core.settle_background().await;
    assert_eq!(live_cases(&core), 1);
    core.command(toggle);
    until(&mut rx, |e| {
        matches!(
            e,
            Event::IrrelevantChanged {
                irrelevant: false,
                ..
            }
        )
    })
    .await;
    assert_eq!(live_cases(&core), 0, "the case went with the mark");
    core.settle_background().await;
    core.shutdown().await;
    assert!(cases(root).is_empty());
}

/// 評価の記録 (通ったもの) と、その採用。
fn seed_adoption(seed: &Seed, at_floor: f64) -> (Id, Id) {
    let mut e = AdoptionBody::new("recall", &scope(), "evaluate");
    e.payload = Some(LearnedPayload {
        numbers: evorag_memory::named_numbers([
            ("floor_delta".to_owned(), at_floor),
            ("threshold_delta".to_owned(), 0.0),
        ]),
        ..LearnedPayload::default()
    });
    e.eval = Some(EvalSummary {
        cases: 30,
        passed: Some(true),
        base: evorag_memory::named_numbers([
            ("band_low".to_owned(), 0.0),
            ("threshold".to_owned(), 100.0),
        ]),
        base_versions: BTreeMap::from([("threshold".to_owned(), 1)]),
        ..EvalSummary::default()
    });
    let eval = seed.adoption(&e);
    let mut a = AdoptionBody::new("recall", &scope(), "adopt");
    a.target = Some(eval);
    (eval, seed.adoption(&a))
}

/// 採用の後に悪化 (「無関係」の率が 5% から 30%) を注入すると、自動で戻り、知らせのイベントが出る。見張りの間は、
/// ほかの候補の承認を断る。
///
/// verifies: AC-FR-605-1, AC-FR-603-3
#[tokio::test(flavor = "multi_thread")]
async fn a_worse_watch_rolls_back_and_approval_waits_for_the_watch() {
    // 見張りの間の承認を断る。
    let dir = TempDir::new("learning-watching");
    let root = dir.path();
    let second = {
        let seed = Seed::open(root, NOW, 31);
        seed.threshold(1);
        seed_adoption(&seed, -10.0);
        seed.clock.advance(1_000);
        // 採用の後の評価 (確認待ち)。
        let mut e = AdoptionBody::new("recall", &scope(), "evaluate");
        e.payload = Some(LearnedPayload {
            numbers: evorag_memory::named_numbers([
                ("floor_delta".to_owned(), -15.0),
                ("threshold_delta".to_owned(), 0.0),
            ]),
            ..LearnedPayload::default()
        });
        e.eval = Some(EvalSummary {
            cases: 30,
            passed: Some(true),
            base: evorag_memory::named_numbers([
                ("band_low".to_owned(), 0.0),
                ("threshold".to_owned(), 100.0),
            ]),
            base_versions: BTreeMap::from([("threshold".to_owned(), 1)]),
            ..EvalSummary::default()
        });
        seed.adoption(&e)
    };
    let (core, mut rx, _) = Core::start(
        config(root, NOW + HOUR, LearningSwitches::default()),
        Arc::new(chat(0)),
    )
    .await
    .expect("start");
    core.settle_background().await;
    let err = answer(
        &core,
        &mut rx,
        Command::ApproveLearned {
            id: second,
            canonical: None,
        },
    )
    .await
    .expect_err("refused while watching");
    assert_eq!(err, MessageKey::LearnedWatching);
    let list = learned(&core, &mut rx).await;
    assert!(
        list.stops
            .iter()
            .any(|s| matches!(s, LearningStop::Pending | LearningStop::Watching { .. }))
    );
    core.shutdown().await;

    // 悪化を注入すると、自動で戻る。
    let dir = TempDir::new("learning-rollback");
    let root = dir.path();
    {
        let seed = Seed::open(root, NOW, 41);
        seed.threshold(1);
        let pool = memory_pairs(&seed);
        let s = seed.session("前");
        let reranked = [(pool[4], 120.0), (pool[0], 70.0)];
        for i in 0..100 {
            let (_, a) = seed.pair(s, &format!("観葉植物の話 {i}"), Some(obs(&reranked)), true);
            if i % 20 == 0 {
                seed.feedback("irrelevant", a, pool[0]);
            }
        }
        seed.clock.advance(1_000);
        seed_adoption(&seed, -10.0);
        let s = seed.session("後");
        for i in 0..100 {
            let (_, a) = seed.pair(s, &format!("観葉植物の話 {i}"), Some(obs(&reranked)), true);
            if i % 10 < 3 {
                seed.feedback("irrelevant", a, pool[0]);
            }
        }
    }
    let (core, mut rx, _) = Core::start(
        config(root, NOW + HOUR, LearningSwitches::default()),
        Arc::new(chat(0)),
    )
    .await
    .expect("start");
    core.record_points(None);
    let ev = until(&mut rx, |e| matches!(e, Event::LearningRolledBack { .. })).await;
    assert!(matches!(
        ev,
        Event::LearningRolledBack { reason: Some(ref r), .. } if r == "irrelevant"
    ));
    core.settle_background().await;
    let points = core.take_points();
    assert!(points.contains(&"adoption_before_write") && points.contains(&"adoption_commit"));
    let list = learned(&core, &mut rx).await;
    assert!(list.adopted.is_empty());
    assert!(list.rolled_back[0].auto);
    core.shutdown().await;
}

/// `learning.enabled = false` の間は、確認待ちの候補の承認を断る (見張りの間の断りより先に、切っていることを理由に
/// する) が、採用中のものの巻き戻しはできる (戻した記録を書き、採用の一覧から外れる)。
///
/// verifies: AC-FR-913-2, 13 §9 (学習を切っている間の `/learned`)
#[tokio::test(flavor = "multi_thread")]
async fn approval_is_refused_while_learning_is_off_but_rollback_works() {
    let dir = TempDir::new("learning-off-approve");
    let root = dir.path();
    let (adopted, pending) = {
        let seed = Seed::open(root, NOW, 33);
        seed.threshold(1);
        let (_, adopted) = seed_adoption(&seed, -10.0);
        seed.clock.advance(1_000);
        let mut e = AdoptionBody::new("recall", &scope(), "evaluate");
        e.payload = Some(LearnedPayload {
            numbers: evorag_memory::named_numbers([
                ("floor_delta".to_owned(), -15.0),
                ("threshold_delta".to_owned(), 0.0),
            ]),
            ..LearnedPayload::default()
        });
        e.eval = Some(EvalSummary {
            cases: 30,
            passed: Some(true),
            base: evorag_memory::named_numbers([
                ("band_low".to_owned(), 0.0),
                ("threshold".to_owned(), 100.0),
            ]),
            base_versions: BTreeMap::from([("threshold".to_owned(), 1)]),
            ..EvalSummary::default()
        });
        (adopted, seed.adoption(&e))
    };
    let off = LearningSwitches {
        enabled: false,
        ..LearningSwitches::default()
    };
    let (core, mut rx, _) = Core::start(config(root, NOW + HOUR, off), Arc::new(chat(0)))
        .await
        .expect("start");
    core.settle_background().await;
    let err = answer(
        &core,
        &mut rx,
        Command::ApproveLearned {
            id: pending,
            canonical: None,
        },
    )
    .await
    .expect_err("refused while learning is off");
    assert_eq!(err, MessageKey::LearnedOff);
    let list = answer(
        &core,
        &mut rx,
        Command::RollbackLearned { id: Some(adopted) },
    )
    .await
    .expect("a rollback works while learning is off");
    assert!(list.adopted.is_empty(), "{:?}", list.adopted);
    assert_eq!(list.rolled_back.len(), 1, "{:?}", list.rolled_back);
    assert!(!list.rolled_back[0].auto);
    core.shutdown().await;
    let rollbacks: Vec<AdoptionBody> = adoptions(root)
        .into_iter()
        .map(|(_, b)| b)
        .filter(|b| b.action == "rollback")
        .collect();
    assert_eq!(rollbacks.len(), 1);
    assert_eq!(rollbacks[0].target, Some(adopted));
}

/// 1 日の評価の回数の上限を超えた評価は、その日は走らない。
///
/// verifies: AC-FR-603-2
#[tokio::test(flavor = "multi_thread")]
async fn evaluations_stop_at_the_daily_limit() {
    let dir = TempDir::new("learning-daily");
    let root = dir.path();
    {
        let seed = Seed::open(root, NOW, 51);
        seed.threshold(1);
        for _ in 0..3 {
            seed.clock.advance(HOUR);
            let mut e = AdoptionBody::new("recall", &scope(), "evaluate");
            e.eval = Some(EvalSummary {
                passed: Some(false),
                ..EvalSummary::default()
            });
            // 裏の評価 (`origin = auto`) だけを数える (13 §5.2)。
            e.origin = Some(ORIGIN_LEARNING_AUTO.to_owned());
            seed.adoption(&e);
        }
        let pool = memory_pairs(&seed);
        seed_cases(&seed, &pool);
    }
    let (core, mut rx, _) = Core::start(
        config(root, NOW + 4 * HOUR, LearningSwitches::default()),
        Arc::new(chat(0)),
    )
    .await
    .expect("start");
    core.settle_background().await;
    let list = learned(&core, &mut rx).await;
    // 段 2 (変種) の止まっている理由が後に続く (v0.6 は動かない、13 §7.2)。
    assert_eq!(
        list.stops,
        [LearningStop::DailyLimit, LearningStop::VariantOnlyOne]
    );
    core.shutdown().await;
    assert_eq!(adoptions(root).len(), 3, "no evaluation ran");
    assert_eq!(cases(root).len(), 60);
}

/// `learning.enabled = false` (と `learning.recall = false`) では、事例を書かず、評価せず、採用の記録も書かない。
/// `/learned` は切っていることを示す。
#[tokio::test(flavor = "multi_thread")]
async fn switched_off_learning_writes_nothing() {
    for switches in [
        LearningSwitches {
            enabled: false,
            ..LearningSwitches::default()
        },
        LearningSwitches {
            recall: false,
            ..LearningSwitches::default()
        },
    ] {
        let dir = TempDir::new("learning-off");
        let root = dir.path();
        {
            let seed = Seed::open(root, NOW, 61);
            seed.threshold(1);
            let pool = memory_pairs(&seed);
            seed_cases(&seed, &pool);
        }
        let (core, mut rx, _) = Core::start(config(root, NOW + HOUR, switches), Arc::new(chat(0)))
            .await
            .expect("start");
        core.settle_background().await;
        let list = learned(&core, &mut rx).await;
        assert_eq!(list.enabled, switches.enabled);
        assert!(!list.stops.is_empty());
        core.shutdown().await;
        assert!(cases(root).is_empty());
        assert!(adoptions(root).is_empty());
    }
}

/// 候補の往復に別のセッションの往復を持つ事例は、そのセッションを消すと消え、次の短い待機 (ここでは起動の後の
/// 突き合わせ) でも作り直されない。候補にその往復を持たない事例は残る。
///
/// verifies: AC-FR-612-1, AC-FR-612-3
#[tokio::test(flavor = "multi_thread")]
async fn a_case_with_a_candidate_from_a_deleted_session_is_not_rebuilt() {
    let dir = TempDir::new("learning-candidate-delete");
    let root = dir.path();
    let (other_session, other, kept) = {
        let seed = Seed::open(root, NOW, 71);
        seed.threshold(1);
        let pool = memory_pairs(&seed);
        let other_session = seed.session("別の話");
        let (other, _) = seed.pair(other_session, "週末の山歩きの予定", None, false);
        let s = seed.session("問い");
        // 想起の候補に、別のセッションの往復 `other` を持つ応答への印。
        let (_, a) = seed.pair(
            s,
            "観葉植物の水やりの頻度",
            Some(obs(&[(pool[4], 120.0), (other, 70.0), (pool[0], 40.0)])),
            true,
        );
        seed.feedback("attach", a, pool[0]);
        // 候補に `other` を持たない応答への印 (残る)。
        let (_, b) = seed.pair(
            s,
            "観葉植物の置き場所",
            Some(obs(&[(pool[4], 120.0), (pool[1], 10.0)])),
            true,
        );
        seed.feedback("irrelevant", b, pool[1]);
        (other_session, other, b)
    };
    let with_other = |c: &CaseBody| c.input.candidates.iter().any(|x| x.pair == other);
    let (core, mut rx, _) = Core::start(
        config(root, NOW + HOUR, LearningSwitches::default()),
        Arc::new(chat(0)),
    )
    .await
    .expect("start");
    core.settle_background().await;
    let before: Vec<CaseBody> = live(&core, KIND_CASE).into_iter().map(|(_, b)| b).collect();
    assert_eq!(before.len(), 2, "{before:?}");
    assert_eq!(before.iter().filter(|c| with_other(c)).count(), 1);
    core.command(Command::OpenSession { id: other_session });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.command(Command::DeleteSession);
    until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    core.settle_background().await;
    let after: Vec<CaseBody> = live(&core, KIND_CASE).into_iter().map(|(_, b)| b).collect();
    assert!(!after.iter().any(with_other), "deleted with the session");
    core.shutdown().await;
    // 起動の後の突き合わせ (想起への操作の全件から導き直す) でも戻らない。
    let (core, _rx, _) = Core::start(
        config(root, NOW + 2 * HOUR, LearningSwitches::default()),
        Arc::new(chat(0)),
    )
    .await
    .expect("start");
    core.settle_background().await;
    let again: Vec<CaseBody> = live(&core, KIND_CASE).into_iter().map(|(_, b)| b).collect();
    core.shutdown().await;
    assert!(!again.iter().any(with_other), "not rebuilt: {again:?}");
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].src[1].turn, kept, "the other case stays");
}

/// `learning.enabled` を入れたまま段のスイッチ (`learning.recall`・`learning.variant`・`learning.dictionary`・
/// `learning.query_words`) をすべて切ると、裏の処理で学習の手順に入らない (07 §4.2・13 §9 の「切ると裏の処理の手順に
/// 入らず」)。段を入れた基準では、同じ材料で学習の手順に入る。
///
/// verifies: AC-FR-606-1
#[tokio::test(flavor = "multi_thread")]
async fn all_stages_off_skip_the_learning_step() {
    let off = LearningSwitches {
        enabled: true,
        recall: false,
        variant: false,
        dictionary: false,
        query_words: false,
    };
    for (switches, expect) in [(LearningSwitches::default(), true), (off, false)] {
        let dir = TempDir::new("learning-stages-off");
        let root = dir.path();
        {
            let seed = Seed::open(root, NOW, 81);
            seed.threshold(1);
            let pool = memory_pairs(&seed);
            seed_cases(&seed, &pool);
        }
        let mut cfg = config(root, NOW + HOUR, switches);
        cfg.sleep.enabled = false;
        let (core, mut rx, _) = Core::start(cfg, Arc::new(chat(0))).await.expect("start");
        core.command(Command::Sleep);
        let mut steps = Vec::new();
        tokio::time::timeout(WAIT, async {
            loop {
                match rx.recv().await.expect("events") {
                    Event::SleepProgress { step, .. } => steps.push(step),
                    Event::SleepFinished { .. } => return,
                    _ => {}
                }
            }
        })
        .await
        .expect("the foreground sleep ends");
        core.shutdown().await;
        assert_eq!(
            steps.contains(&evorag_types::api::SleepStep::Learning),
            expect,
            "{switches:?}: {steps:?}"
        );
        if !expect {
            assert!(cases(root).is_empty());
        }
    }
}

/// 較正の値が変わって確かめ直しに落ちる (差を新しい較正の値に当てると読むときの守りの外) と、`recheck` の記録と
/// 自動の巻き戻しを 1 つの依頼で書き、知らせのイベントが出る。
///
/// verifies: AC-FR-607-1, AC-FR-605-1
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_recheck_and_its_rollback_are_one_write() {
    let dir = TempDir::new("learning-recheck-fail");
    let root = dir.path();
    let adoption = {
        let seed = Seed::open(root, NOW, 91);
        seed.threshold(1);
        let pool = memory_pairs(&seed);
        seed_cases(&seed, &pool);
        seed.clock.advance(1_000);
        let (_, adoption) = seed_adoption(&seed, -10.0);
        // 帯の下限を 95 に上げる: 2 件目の下限の既定は 97.5 で、差 -10 を当てた 87.5 は帯の下限より下 (守りの外)。
        seed.clock.advance(1_000);
        seed.threshold_with(2, 95.0);
        adoption
    };
    let mut cfg = config(root, NOW + HOUR, LearningSwitches::default());
    cfg.sleep.enabled = false;
    let (core, mut rx, _) = Core::start(cfg, Arc::new(chat(0))).await.expect("start");
    core.record_points(None);
    core.command(Command::Sleep);
    let mut rolled = None;
    tokio::time::timeout(WAIT, async {
        loop {
            match rx.recv().await.expect("events") {
                Event::LearningRolledBack { reason, .. } => rolled = reason,
                Event::SleepFinished { .. } => return,
                _ => {}
            }
        }
    })
    .await
    .expect("the foreground sleep ends");
    let points = core.take_points();
    core.shutdown().await;
    assert_eq!(rolled.as_deref(), Some("recheck"));
    let records = adoptions(root);
    let recheck = records
        .iter()
        .find(|(_, b)| b.action == "recheck")
        .expect("a recheck");
    assert_eq!(recheck.1.target, Some(adoption));
    assert_eq!(recheck.1.eval.as_ref().and_then(|e| e.passed), Some(false));
    let rollback = records
        .iter()
        .find(|(_, b)| b.action == "rollback")
        .expect("a rollback");
    assert_eq!(rollback.1.target, Some(adoption));
    assert_eq!(rollback.1.origin.as_deref(), Some(ORIGIN_LEARNING_AUTO));
    assert!(recheck.0 < rollback.0);
    assert_eq!(
        points.iter().filter(|p| **p == "adoption_commit").count(),
        1,
        "the recheck and the rollback are one write: {points:?}"
    );
}

/// 学習の手順が動いている間に要る手順を繰り返し求めても (状態の行・試験の待ち合わせと同じ)、学習の手順は待たされず、
/// 長い待機の確かめ直しが続けて動く。要るかの判定が段 3 の導き直しの印を立てていた間は、手順が印を取ってから覚え
/// 直すまでの間に判定が挟まると、手順の後もまだ要ると見えて 5 分待たされ、その間は確かめ直しが始まらなかった。
///
/// verifies: AC-FR-607-1
#[tokio::test(flavor = "multi_thread")]
async fn asking_what_is_pending_does_not_hold_back_the_recheck() {
    let dir = TempDir::new("learning-recheck-pending");
    let root = dir.path();
    let adoption = {
        let seed = Seed::open(root, NOW, 92);
        seed.threshold(1);
        let pool = memory_pairs(&seed);
        seed_cases(&seed, &pool);
        seed.clock.advance(1_000);
        let (_, adoption) = seed_adoption(&seed, -10.0);
        seed.clock.advance(1_000);
        seed.threshold(2);
        adoption
    };
    let (core, _rx, _) = Core::start(
        config(root, NOW + HOUR, LearningSwitches::default()),
        Arc::new(chat(0)),
    )
    .await
    .expect("start");
    let settled = std::sync::atomic::AtomicBool::new(false);
    let ask_pending = async {
        while !settled.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = core.cleanup_report();
            tokio::task::yield_now().await;
        }
    };
    let settle = async {
        core.settle_background().await;
        settled.store(true, std::sync::atomic::Ordering::SeqCst);
    };
    tokio::join!(ask_pending, settle);
    let report = core.cleanup_report();
    let recheck = live::<AdoptionBody>(&core, KIND_ADOPTION)
        .into_iter()
        .filter(|(_, b)| b.action == "recheck")
        .collect::<Vec<_>>();
    core.shutdown().await;
    assert_eq!(recheck.len(), 1, "{report}");
    assert_eq!(recheck[0].1.target, Some(adoption));
    assert!(!report.contains("Learning for"), "{report}");
}

/// 本体を読めない事例 (新しい版・壊れた記録) は、事例の突き合わせで消さない (04 §7.9 の作りの細目 (M6.7)、13 §3.3)。
///
/// verifies: AC-FR-601-1
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_case_is_kept_by_the_reconciliation() {
    let dir = TempDir::new("learning-unreadable-case");
    let root = dir.path();
    let planted = {
        let seed = Seed::open(root, NOW, 101);
        seed.threshold(1);
        let pool = memory_pairs(&seed);
        let s = seed.session("問い");
        mark(&seed, s, &pool, true, 0);
        // 想起への操作の無い事例 (読めれば突き合わせで消える) の本体を、読めない形にする。
        let src = vec![evorag_memory::SrcRev {
            turn: pool[1],
            rev: 0,
        }];
        let target = evorag_memory::CaseTarget {
            pair: Some(pool[2]),
            units: Vec::new(),
        };
        let id = evorag_memory::case_id("recall", &src, &target);
        let body = CaseBody {
            stage: "recall".into(),
            src,
            input: evorag_memory::CaseInput::default(),
            target,
            label: evorag_memory::CaseLabel {
                positive: true,
                record: pool[3],
            },
            at: NOW,
            rules: 1,
        };
        let ops = evorag_memory::case_ops(id, Timestamp::from_millis(NOW), &body, None)
            .expect("case")
            .into_iter()
            .map(|op| match op {
                WriteOp::Put(mut e) => {
                    e.set_body(&serde_json::json!({"stage": 7}))
                        .expect("a body");
                    WriteOp::Put(e)
                }
                other => other,
            })
            .collect();
        seed.write(ops);
        id
    };
    let (core, _rx, _) = Core::start(
        config(root, NOW + HOUR, LearningSwitches::default()),
        Arc::new(chat(0)),
    )
    .await
    .expect("start");
    core.settle_background().await;
    let ids: Vec<Id> = core.records(KIND_CASE).iter().map(|e| e.id).collect();
    core.shutdown().await;
    assert!(ids.contains(&planted), "the unreadable case stays: {ids:?}");
    assert_eq!(ids.len(), 2, "the mark became a case: {ids:?}");
}
