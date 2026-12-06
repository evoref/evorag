//! 学習の段 3 (辞書の写し・entity の別名、13 §7.3) と利用者の明示の「まとめる」(13 §6.4) の試験 (v0.6 の M6.8)。
//! llama-server は記録の再生で置き換え、区切りの呼び出し (B2) は区切りの文から決めた単位を返す (09 §3.3)。会話の
//! 文と値は架空のもの。

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use evorag_core::power::Power;
use evorag_core::{Core, CoreConfig, LearningSwitches, MemoryConfig, PromptLanguage, SleepConfig};
use evorag_llm::replay::ReplayClient;
use evorag_llm::{BoxFuture, ChatRequest, ChatStream, Generation, LlmClient, LlmError, ServerInfo};
use evorag_memory::{
    AdoptionBody, AssistantTurn, CaseBody, DirectiveBody, DirectiveOp, EvalSummary, KIND_ADOPTION,
    KIND_CASE, KIND_DIRECTIVE, KIND_LEARNED, KIND_SESSION, KIND_TURN, KIND_UNIT, LearnedBody,
    LearnedPayload, ModelProbeBody, TurnState, UnitBody, Writes,
};
use evorag_store::testutil::TempDir;
use evorag_store::{
    Envelope, OpenOptions, Read, Store, WriteOp, WriteRequest, Writer, WriterHandle,
};
use evorag_types::api::{
    Command, Event, ForgetOptions, LearnedList, LearnedStage, LearningStop, PrivateScope,
    UnitAspect, UnitList, UnitRef, UnitRow,
};
use evorag_types::{Id, ManualClock, MessageKey, Timestamp, UuidV7Gen};
use tokio::sync::mpsc::UnboundedReceiver;

const NOW: i64 = 1_795_000_000_000;
const MIN: i64 = 60_000;
const DAY: i64 = 86_400_000;
const WAIT: Duration = Duration::from_secs(60);

fn chat_key() -> String {
    let meta = evorag_llm::ModelMeta {
        n_params: Some(1),
        size: Some(2),
        n_vocab: Some(3),
        n_ctx_train: None,
    };
    evorag_llm::model_key("/m/chat.gguf", &meta, "chat.gguf")
}

const CHAT_SERVER: &str = r#"{
  "props": {"build_info": "b1-test", "model_path": "/m/chat.gguf", "total_slots": 1,
            "default_generation_settings": {"n_ctx": 8192}},
  "models": {"data": [{"id": "chat.gguf", "meta": {"n_params": 1, "size": 2, "n_vocab": 3}}]},
  "health": true,
  "chats": []
}"#;

// ---- 材料 ----

const PET: &str = "柴犬を飼っています。";
const DOG1: &str = "相棒の犬種は柴犬です。";
const DOG2: &str = "相棒の犬種はやっぱり柴犬です。";
const HIKE: &str = "太郎は登山が好きです。";
const TARO: &str = "タロは釣りが好きです。";
const TARO2: &str = "タロは将棋が好きです。";
const ALIAS: &str = "タロって太郎のことね。";
const DOG3: &str = "相棒の犬種は秋田犬です。";
const HANAKO: &str = "花子は読書が好きです。";
const HANA: &str = "ハナは料理が好きです。";
const ALIAS2: &str = "ハナって花子のことね。";
const JIRO: &str = "次郎は水泳が好きです。";
const JI: &str = "ジロは囲碁が好きです。";
const ALIAS3: &str = "ジロって次郎のことね。";
const SABURO: &str = "三郎は写真が好きです。";
const SABU: &str = "サブは陶芸が好きです。";
const ALIAS4: &str = "サブって三郎のことね。";

fn unit(e: &str, a: &str, v: &str) -> String {
    format!(
        r#"{{"s": 1, "l": "world", "e": "{e}", "a": "{a}", "v": "{v}", "m": "fact", "tn": "current", "old": "", "when": ""}}"#
    )
}

/// 区切りの呼び出し (B2) の答え: 区切りの文にある材料の単位。
fn b2_answer(text: &str) -> String {
    let units: Vec<String> = [
        (PET, unit("self", "pet", "柴犬")),
        (DOG1, unit("self", "相棒の犬種", "柴犬")),
        (DOG2, unit("self", "相棒の犬種", "柴犬")),
        (HIKE, unit("太郎", "好きなこと", "登山")),
        (TARO, unit("タロ", "好きなこと", "釣り")),
        (TARO2, unit("タロ", "好きなこと", "将棋")),
        (DOG3, unit("self", "相棒の犬種", "秋田犬")),
        (HANAKO, unit("花子", "好きなこと", "読書")),
        (HANA, unit("ハナ", "好きなこと", "料理")),
        (JIRO, unit("次郎", "好きなこと", "水泳")),
        (JI, unit("ジロ", "好きなこと", "囲碁")),
        (SABURO, unit("三郎", "好きなこと", "写真")),
        (SABU, unit("サブ", "好きなこと", "陶芸")),
    ]
    .into_iter()
    .filter(|(said, _)| text.contains(said))
    .map(|(_, u)| u)
    .collect();
    format!(
        r#"{{"keys": [], "units": [{}], "corrections": []}}"#,
        units.join(", ")
    )
}

fn schema_of(req: &ChatRequest) -> Option<String> {
    req.extra
        .get("response_format")
        .and_then(|f| f.get("json_schema"))
        .and_then(|s| s.get("name"))
        .and_then(|n| n.as_str())
        .map(str::to_owned)
}

/// 要求の種類ごとに答える再生の llama-server。
struct Router {
    base: ReplayClient,
}

impl LlmClient for Router {
    fn health(&self) -> BoxFuture<'_, Result<(), LlmError>> {
        self.base.health()
    }
    fn server_info(&self) -> BoxFuture<'_, Result<ServerInfo, LlmError>> {
        self.base.server_info()
    }
    fn count_tokens<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<usize, LlmError>> {
        self.base.count_tokens(text)
    }
    fn chat(&self, req: ChatRequest) -> BoxFuture<'_, Result<Box<dyn ChatStream>, LlmError>> {
        if req.generation.max_tokens == Some(1) {
            return self.base.chat(req);
        }
        let text: String = req
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let answer = match schema_of(&req).as_deref() {
            Some("b2_segment") => b2_answer(&text),
            Some("topic_title") => serde_json::json!({"title": "話", "picks": [1]}).to_string(),
            Some(_) => "{}".to_owned(),
            None => "了解です".to_owned(),
        };
        Box::pin(async move {
            let one = ReplayClient::from_json(&format!(
                r#"{{"props": {{}}, "models": {{}}, "chats": [{{"events": [{{"delta": {}}}, {{"done": {{"prompt_tokens": 120, "completion_tokens": 30}}}}]}}]}}"#,
                serde_json::to_string(&answer).expect("a string")
            ))
            .map_err(|e| LlmError::Protocol(e.to_string()))?;
            one.chat(req).await
        })
    }
}

/// コアを起動する前に、v0.6 の根へ書く口。
struct Seed {
    handle: WriterHandle,
    store: Arc<Store>,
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
            handle,
            store,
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

    /// 新しいセッションに発話と応答の往復を 1 つ書く (1 つの区切りになる)。
    fn talk(&self, text: &str) {
        self.clock.advance(MIN);
        let (session, ops) = self.writes().create_session("話").expect("a session");
        self.write(ops);
        self.clock.advance(1_000);
        let s = self.get(KIND_SESSION, session);
        let (u, ops) = self.writes().user_turn(&s, text).expect("an utterance");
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
                    text: "了解です".into(),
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
    }

    fn adoption(&self, body: &AdoptionBody) -> Id {
        self.clock.advance(1_000);
        let (id, req) = self.writes().adoption(body).expect("an adoption");
        self.handle.submit_wait(req).expect("write");
        id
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

fn config_with(root: &Path, clock: Arc<ManualClock>, learning: LearningSwitches) -> CoreConfig {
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
        probe: evorag_core::Probe {
            power: || Power::Ac,
            ..evorag_core::Probe::system()
        },
        model_name: "test".into(),
        ignored_config: Vec::new(),
        embed: None,
        rerank: None,
        memory: MemoryConfig {
            learning,
            ..MemoryConfig::default()
        },
        aux_request_extra: aux,
        probe_models: false,
        sleep: SleepConfig {
            long_idle: Duration::ZERO,
            ..SleepConfig::immediate()
        },
        memory_enabled: true,
        precompute: false,
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, 7)),
    }
}

async fn start(root: &Path, at: i64) -> (Core, UnboundedReceiver<Event>, Arc<ManualClock>) {
    start_with(root, at, LearningSwitches::default()).await
}

async fn start_with(
    root: &Path,
    at: i64,
    learning: LearningSwitches,
) -> (Core, UnboundedReceiver<Event>, Arc<ManualClock>) {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(at)));
    let llm = Arc::new(Router {
        base: ReplayClient::from_json(CHAT_SERVER).expect("a cassette"),
    });
    let (core, rx, _) = Core::start(config_with(root, clock.clone(), learning), llm)
        .await
        .expect("start");
    core.settle().await;
    core.settle_background().await;
    (core, rx, clock)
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

async fn units_list(core: &Core, rx: &mut UnboundedReceiver<Event>) -> UnitList {
    core.command(Command::ShowUnits);
    match until(rx, |e| matches!(e, Event::UnitsInfo { .. })).await {
        Event::UnitsInfo { list } => list,
        _ => unreachable!(),
    }
}

/// 一覧の、値が `value` の行。
fn row(list: &UnitList, value: &str) -> UnitRef {
    list.groups
        .iter()
        .flat_map(|g| &g.rows)
        .find_map(|r| match r {
            UnitRow::Value { key, value: v, .. } if v == value => Some(key.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no row for {value}: {list:?}"))
}

/// 動いているコアの単位。
fn units(core: &Core) -> Vec<UnitBody> {
    core.records(KIND_UNIT)
        .into_iter()
        .map(|e| e.body_as().expect("a unit"))
        .collect()
}

fn candidate(list: &LearnedList, stage: &LearnedStage) -> Option<Id> {
    list.pending
        .iter()
        .find(|p| p.stage == *stage)
        .map(|p| p.id)
}

/// 段 3 の候補は承認待ちになり、承認の前は導出に効かない。承認すると、辞書の写しは自由記述の属性を辞書の属性へ、
/// entity の別名は呼び名をまとめた後の呼び名へ写す。段 3 の採用の見張りの間は、ほかの候補を採らない。戻すと写さ
/// なくなる。
///
/// verifies: AC-FR-610-2
#[tokio::test(flavor = "multi_thread")]
async fn dictionary_candidates_apply_only_after_approval() {
    let dir = TempDir::new("dictionary-approve");
    let root = dir.path();
    {
        let seed = Seed::open(root, NOW - DAY, 1);
        seed.ready();
        for text in [PET, DOG1, DOG2, HIKE, TARO, ALIAS] {
            seed.talk(text);
        }
    }
    let (core, mut rx, clock) = start(root, NOW).await;
    let list = learned(&core, &mut rx).await;
    let dict = list
        .pending
        .iter()
        .find(|p| p.stage == LearnedStage::Dictionary)
        .expect("a dictionary candidate");
    assert_eq!(dict.changes[0].before.as_deref(), Some("相棒の犬種"));
    assert_eq!(dict.changes[0].after.as_deref(), Some("pet"));
    let alias = list
        .pending
        .iter()
        .find(|p| p.stage == LearnedStage::EntityAlias)
        .expect("an alias candidate");
    assert_eq!(alias.changes[0].before.as_deref(), Some("タロ"));
    assert_eq!(alias.changes[0].after.as_deref(), Some("太郎"));
    assert!(
        list.stops.contains(&LearningStop::VariantOnlyOne),
        "{:?}",
        list.stops
    );
    // 承認の前は、写しも別名も導出に効かない (13 §6.6)。
    let before = units(&core);
    assert!(before.iter().any(|u| u.free && u.aspect == "相棒の犬種"));
    assert!(before.iter().any(|u| u.entity == "タロ"));

    // 辞書の写しを採る。
    let (dict, alias) = (dict.id, alias.id);
    let after = answer(
        &core,
        &mut rx,
        Command::ApproveLearned {
            id: dict,
            canonical: None,
        },
    )
    .await
    .expect("adopted");
    let adopted = after
        .adopted
        .iter()
        .find(|a| a.stage == LearnedStage::Dictionary)
        .expect("in the adopted list");
    assert!(adopted.in_use && adopted.watch.is_some());
    assert!(candidate(&after, &LearnedStage::Dictionary).is_none());
    core.settle_background().await;
    let mapped = units(&core);
    assert!(
        !mapped.iter().any(|u| u.aspect == "相棒の犬種"),
        "{mapped:?}"
    );
    assert!(mapped.iter().any(|u| !u.free && u.aspect == "pet"));

    // 見張りの間は、ほかの段 3 の候補も採らない (13 §5.4)。
    let err = answer(
        &core,
        &mut rx,
        Command::ApproveLearned {
            id: alias,
            canonical: None,
        },
    )
    .await
    .expect_err("watching");
    assert_eq!(err, MessageKey::LearnedWatching);

    // 見張りの期間 (28 日) を過ぎたら採れる。
    clock.advance(29 * DAY);
    answer(
        &core,
        &mut rx,
        Command::ApproveLearned {
            id: alias,
            canonical: None,
        },
    )
    .await
    .expect("adopted");
    core.settle_background().await;
    let renamed = units(&core);
    assert!(!renamed.iter().any(|u| u.entity == "タロ"), "{renamed:?}");
    assert!(
        renamed
            .iter()
            .any(|u| u.entity == "太郎" && u.value == "釣り")
    );

    // 辞書の写しを戻すと、自由記述の属性に戻る。
    let list = learned(&core, &mut rx).await;
    let target = list
        .adopted
        .iter()
        .find(|a| a.stage == LearnedStage::Dictionary)
        .map(|a| a.id);
    answer(&core, &mut rx, Command::RollbackLearned { id: target })
        .await
        .expect("rolled back");
    core.settle_background().await;
    assert!(
        units(&core)
            .iter()
            .any(|u| u.free && u.aspect == "相棒の犬種")
    );
    core.shutdown().await;
}

/// 採ると private の指示が当たる単位が縮む entity の別名の候補は、承認待ちにならない。まとめるにも同じ確かめを
/// 当てる。まとめられない組は断る。指示は根拠の位置 (`at`) を持たないもの (値の鍵と entity と属性だけで当たる。
/// 位置を持つ指示は、写した後も位置で当たり続けるので縮まない)。
///
/// verifies: AC-FR-610-1
#[tokio::test(flavor = "multi_thread")]
async fn a_candidate_that_shrinks_a_directive_is_not_proposed() {
    let dir = TempDir::new("dictionary-shrink");
    let root = dir.path();
    {
        let seed = Seed::open(root, NOW - DAY, 2);
        seed.ready();
        // 「タロ」の「好きなこと」の「釣り」だけを private にする指示 (位置を持たない)。
        let key = evorag_core::forget_key::ensure(&seed.store, Some(&seed.handle)).expect("a key");
        let key = key.key().expect("ready");
        let mut d = DirectiveBody::new(DirectiveOp::Private);
        d.entity = Some("タロ".into());
        d.aspect_mac = Some(evorag_memory::aspect_key(key, "好きなこと").to_hex());
        d.vks = vec![evorag_memory::value_key(key, "釣り").to_hex()];
        d.scope = Some("value_only".into());
        let (_, ops) = seed.writes().directive(&d).expect("a directive");
        seed.write(ops);
        for text in [HIKE, TARO, TARO2, ALIAS] {
            seed.talk(text);
        }
    }
    let (core, mut rx, _) = start(root, NOW).await;
    assert!(
        units(&core)
            .iter()
            .any(|u| u.entity == "タロ" && u.value == "釣り" && u.private)
    );
    // 別名を採ると「釣り」の単位が「太郎」へ移り、指示から外れるので、候補にしない。
    let list = learned(&core, &mut rx).await;
    assert!(
        candidate(&list, &LearnedStage::EntityAlias).is_none(),
        "{list:?}"
    );
    // 利用者のまとめるも同じ確かめで断る (13 §6.4)。
    let rows = units_list(&core, &mut rx).await;
    let err = answer(
        &core,
        &mut rx,
        Command::MergeLearned {
            a: Box::new(row(&rows, "将棋")),
            b: Box::new(row(&rows, "登山")),
        },
    )
    .await
    .expect_err("shrinks");
    assert_eq!(err, MessageKey::LearnedShrinks);
    // 呼び名が同じで、自由記述の属性と辞書の属性の組でもない 2 つの行は、まとめられない。
    let err = answer(
        &core,
        &mut rx,
        Command::MergeLearned {
            a: Box::new(row(&rows, "将棋")),
            b: Box::new(row(&rows, "将棋")),
        },
    )
    .await
    .expect_err("unsupported");
    assert_eq!(err, MessageKey::LearnedMergeUnsupported);
    core.shutdown().await;
}

fn payload_dictionary() -> LearnedPayload {
    LearnedPayload {
        aspect_mac: Some("ab".repeat(32)),
        aspect: Some("pet".into()),
        ..LearnedPayload::default()
    }
}

/// 上流 (段 3) の採用を戻すと、その後に採った下流 (段 1) の採用も一緒に戻る。利用者のまとめるは、学習の巻き戻しで
/// 消えない。まとめるは `/learned unmerge` で外せる。
///
/// verifies: AC-FR-605-2, AC-FR-605-3, AC-FR-913-1 (下流の採用も戻り、「まとめる」は残る)
#[tokio::test(flavor = "multi_thread")]
async fn rolling_back_upstream_drags_downstream_but_keeps_merges() {
    let dir = TempDir::new("dictionary-rollback");
    let root = dir.path();
    let (upstream, downstream, merge) = {
        let seed = Seed::open(root, NOW - 40 * DAY, 3);
        seed.ready();
        // 利用者のまとめる (呼び名)。
        let mut m = AdoptionBody::new("entity_alias", "root", "merge");
        m.payload = Some(LearnedPayload {
            names: vec!["01".repeat(32), "02".repeat(32)],
            canonical: Some("02".repeat(32)),
            ..LearnedPayload::default()
        });
        let merge = seed.adoption(&m);
        // 段 3 の採用 (評価と採用)。
        let mut e = AdoptionBody::new("dictionary", "root", "evaluate");
        e.payload = Some(payload_dictionary());
        e.eval = Some(EvalSummary {
            cases: 3,
            passed: Some(true),
            ..EvalSummary::default()
        });
        let eval = seed.adoption(&e);
        let mut a = AdoptionBody::new("dictionary", "root", "adopt");
        a.target = Some(eval);
        let upstream = seed.adoption(&a);
        // その後の段 1 の採用。
        let mut e = AdoptionBody::new("recall", "rerank:x:conversation", "evaluate");
        e.payload = Some(LearnedPayload {
            numbers: evorag_memory::named_numbers([
                ("floor_delta".to_owned(), -1.0),
                ("threshold_delta".to_owned(), 0.0),
            ]),
            ..LearnedPayload::default()
        });
        e.eval = Some(EvalSummary {
            cases: 30,
            passed: Some(true),
            base_versions: BTreeMap::from([("threshold".to_owned(), 1)]),
            ..EvalSummary::default()
        });
        let eval = seed.adoption(&e);
        let mut a = AdoptionBody::new("recall", "rerank:x:conversation", "adopt");
        a.target = Some(eval);
        (upstream, seed.adoption(&a), merge)
    };
    let (core, mut rx, _) = start(root, NOW).await;
    let list = learned(&core, &mut rx).await;
    let up = list
        .adopted
        .iter()
        .find(|a| a.id == upstream)
        .expect("the upstream adoption");
    assert_eq!(up.downstream, vec![downstream]);
    assert_eq!(list.merges.len(), 1);

    let after = answer(
        &core,
        &mut rx,
        Command::RollbackLearned { id: Some(upstream) },
    )
    .await
    .expect("rolled back");
    assert!(after.adopted.is_empty(), "{:?}", after.adopted);
    assert_eq!(after.rolled_back[0].also, 1);
    assert_eq!(after.merges.len(), 1, "the merge stays");
    assert_eq!(after.merges[0].id, merge);

    // まとめるは、利用者の操作で外す。
    let after = answer(&core, &mut rx, Command::UnmergeLearned { id: merge })
        .await
        .expect("unmerged");
    assert!(after.merges.is_empty());
    core.shutdown().await;

    let store = {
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
    };
    let r = store.read().expect("read");
    let mut rollback = None;
    r.for_each(KIND_ADOPTION, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<AdoptionBody>()
            && b.action == "rollback"
        {
            rollback = Some(b);
        }
        true
    })
    .expect("scan");
    let rollback = rollback.expect("a rollback record");
    assert_eq!(rollback.target, Some(upstream));
    assert_eq!(rollback.also, vec![downstream]);
}

// ---- 忘れる・削除の波及 (13 §12)、スイッチ (13 §9)、指示の別名 (13 §6.5) ----

/// 一覧の、値が `value` で属性が `aspect` の行。
fn row_of(list: &UnitList, value: &str, aspect: &UnitAspect) -> UnitRef {
    list.groups
        .iter()
        .flat_map(|g| &g.rows)
        .find_map(|r| match r {
            UnitRow::Value { key, value: v, .. } if v == value && key.aspect == *aspect => {
                Some(key.clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no row for {value} {aspect:?}: {list:?}"))
}

/// 行を伏せ字にして忘れる (見本を求めてから実行する)。
async fn forget(core: &Core, rx: &mut UnboundedReceiver<Event>, target: UnitRef) {
    let options = ForgetOptions {
        redact: true,
        history: false,
        echo: true,
        others: false,
    };
    core.command(Command::PreviewUnitForget {
        target: target.clone(),
        options,
    });
    let Event::UnitForgetPreviewInfo { preview } =
        until(rx, |e| matches!(e, Event::UnitForgetPreviewInfo { .. })).await
    else {
        unreachable!()
    };
    core.command(Command::ForgetUnit {
        target,
        options,
        plan: preview.plan.expect("a plan"),
    });
    let ev = until(rx, |e| {
        matches!(
            e,
            Event::UnitForgotten { .. } | Event::UnitForgetRejected { .. }
        )
    })
    .await;
    assert!(matches!(ev, Event::UnitForgotten { .. }), "{ev:?}");
}

/// 段 3 の `learned` の記録 (ID と本体)。
fn stage3_learned(core: &Core) -> Vec<(Id, LearnedBody)> {
    core.records(KIND_LEARNED)
        .into_iter()
        .filter_map(|e| Some((e.id, e.body_as::<LearnedBody>().ok()?)))
        .filter(|(_, b)| b.stage == "dictionary" || b.stage == "entity_alias")
        .collect()
}

/// 学習の事例・候補の本体に、値の鍵 `vk` (16 進) が残っているか。
fn learning_mentions(core: &Core, vk: &str) -> bool {
    let cases = core.records(KIND_CASE).into_iter().any(|e| {
        e.body_as::<CaseBody>()
            .is_ok_and(|b| b.target.units.iter().any(|u| u.vk == vk))
    });
    let learned = stage3_learned(core).into_iter().any(|(_, b)| {
        b.payload.src_vks.iter().any(|v| v == vk) || b.support.units.iter().any(|u| u.vk == vk)
    });
    cases || learned
}

/// 段 3 の材料 (辞書の写しの候補と、entity の別名の候補ができる会話) を書く。
fn seed_stage3(root: &Path, seed: u64) {
    let s = Seed::open(root, NOW - DAY, seed);
    s.ready();
    for text in [PET, DOG1, DOG2, HIKE, TARO, ALIAS] {
        s.talk(text);
    }
}

/// 忘れると、忘れた値に支えられた承認の前の写し (辞書の写し・entity の別名の候補) が消え、学習の事例と候補のどこ
/// にも忘れた値の鍵が残らない。entity の別名の候補は、支えの発話 (別名の言い方) が残っていても、出典の値の鍵の
/// 一部が忘れた値に当たれば消える (13 §12 の作りの細目)。
///
/// verifies: AC-FR-612-1
#[tokio::test(flavor = "multi_thread")]
async fn forgetting_removes_the_forgotten_unit_from_cases_and_candidates() {
    let dir = TempDir::new("dictionary-forget");
    let root = dir.path();
    seed_stage3(root, 4);
    let (core, mut rx, _) = start(root, NOW).await;
    let list = learned(&core, &mut rx).await;
    assert!(
        candidate(&list, &LearnedStage::Dictionary).is_some(),
        "{list:?}"
    );
    assert!(
        candidate(&list, &LearnedStage::EntityAlias).is_some(),
        "{list:?}"
    );

    // 自由記述の属性の「柴犬」(辞書の写しの出典) を忘れる。
    let rows = units_list(&core, &mut rx).await;
    let dog = row_of(&rows, "柴犬", &UnitAspect::Free("相棒の犬種".into()));
    let dog_vk = dog.vk.clone();
    forget(&core, &mut rx, dog).await;
    core.settle_background().await;
    assert!(
        !learning_mentions(&core, &dog_vk),
        "the forgotten value is left"
    );
    let list = learned(&core, &mut rx).await;
    assert!(
        candidate(&list, &LearnedStage::Dictionary).is_none(),
        "{list:?}"
    );

    // 「太郎」の「登山」(entity の別名の候補の出典の値の 1 つ) を忘れる。
    let rows = units_list(&core, &mut rx).await;
    let hike = row(&rows, "登山");
    let hike_vk = hike.vk.clone();
    forget(&core, &mut rx, hike).await;
    core.settle_background().await;
    assert!(
        !learning_mentions(&core, &hike_vk),
        "the forgotten value is left"
    );
    let list = learned(&core, &mut rx).await;
    assert!(
        candidate(&list, &LearnedStage::EntityAlias).is_none(),
        "{list:?}"
    );
    core.shutdown().await;
}

/// 段 3 のスイッチ (`learning.dictionary`) を切っている間の忘れるも、入れていた間に作った段 3 の候補に当たり、同じ
/// 依頼で消す (切っている間は候補を導き直さないので、消えるのは忘れるの波及による)。支えの発話は残り、出典の値の鍵
/// の一部だけが当たる候補も消す。
///
/// verifies: AC-FR-606-2
#[tokio::test(flavor = "multi_thread")]
async fn a_forget_while_switched_off_reaches_the_records_made_before() {
    let dir = TempDir::new("dictionary-forget-off");
    let root = dir.path();
    seed_stage3(root, 5);
    let alias = {
        let (core, mut rx, _) = start(root, NOW).await;
        let list = learned(&core, &mut rx).await;
        let id = candidate(&list, &LearnedStage::EntityAlias).expect("an alias candidate");
        core.shutdown().await;
        id
    };
    let off = LearningSwitches {
        dictionary: false,
        ..LearningSwitches::default()
    };
    let (core, mut rx, _) = start_with(root, NOW + MIN, off).await;
    assert!(
        stage3_learned(&core).iter().any(|(id, _)| *id == alias),
        "switching off keeps the records"
    );
    let rows = units_list(&core, &mut rx).await;
    let hike = row(&rows, "登山");
    let hike_vk = hike.vk.clone();
    forget(&core, &mut rx, hike).await;
    core.settle_background().await;
    let left = stage3_learned(&core);
    assert!(
        !left.iter().any(|(id, _)| *id == alias),
        "the candidate is left: {left:?}"
    );
    assert!(!learning_mentions(&core, &hike_vk));
    core.shutdown().await;
}

/// 忘れるの `vks` に出典が当たる採用の対応付け (辞書の写し) は、導出で使われない。写しで辞書の属性になっていた
/// ほかの値は、自由記述の属性に戻り、`/learned` の採用は「使っていない」になる。
///
/// verifies: AC-FR-612-2
#[tokio::test(flavor = "multi_thread")]
async fn an_adopted_mapping_hit_by_a_forget_is_not_used() {
    let dir = TempDir::new("dictionary-forget-adopted");
    let root = dir.path();
    {
        let s = Seed::open(root, NOW - DAY, 6);
        s.ready();
        for text in [DOG3, PET, DOG1, DOG2, HIKE] {
            s.talk(text);
        }
    }
    let (core, mut rx, _) = start(root, NOW).await;
    let list = learned(&core, &mut rx).await;
    let dict = candidate(&list, &LearnedStage::Dictionary).expect("a dictionary candidate");
    answer(
        &core,
        &mut rx,
        Command::ApproveLearned {
            id: dict,
            canonical: None,
        },
    )
    .await
    .expect("adopted");
    core.settle_background().await;
    let mapped = units(&core);
    assert!(
        mapped
            .iter()
            .any(|u| !u.free && u.aspect == "pet" && u.value == "秋田犬"),
        "{mapped:?}"
    );
    // 写しの出典の値 (「柴犬」) を忘れる。
    let rows = units_list(&core, &mut rx).await;
    let dog = row_of(&rows, "柴犬", &UnitAspect::Dict("pet".into()));
    forget(&core, &mut rx, dog).await;
    core.settle_background().await;
    let after = units(&core);
    assert!(
        after
            .iter()
            .any(|u| u.free && u.aspect == "相棒の犬種" && u.value == "秋田犬"),
        "the mapping is still used: {after:?}"
    );
    let list = learned(&core, &mut rx).await;
    let adopted = list
        .adopted
        .iter()
        .find(|a| a.stage == LearnedStage::Dictionary)
        .expect("the adoption is listed");
    assert!(!adopted.in_use, "{adopted:?}");
    core.shutdown().await;
}

/// 利用者の `pin` は、学習の巻き戻しで消えない (指示はそのまま残り、戻した後も単位に当たる)。
///
/// verifies: AC-FR-605-3, AC-FR-913-1 (採用の前の値で動き、`pin` は残る)
#[tokio::test(flavor = "multi_thread")]
async fn a_pin_survives_rolling_back_the_mapping() {
    let dir = TempDir::new("dictionary-pin");
    let root = dir.path();
    {
        let s = Seed::open(root, NOW - DAY, 8);
        s.ready();
        for text in [PET, DOG1, DOG2, HIKE] {
            s.talk(text);
        }
    }
    let (core, mut rx, _) = start(root, NOW).await;
    let list = learned(&core, &mut rx).await;
    let dict = candidate(&list, &LearnedStage::Dictionary).expect("a dictionary candidate");
    let list = answer(
        &core,
        &mut rx,
        Command::ApproveLearned {
            id: dict,
            canonical: None,
        },
    )
    .await
    .expect("adopted");
    let adoption = list.adopted[0].id;
    core.settle_background().await;
    let rows = units_list(&core, &mut rx).await;
    core.command(Command::PinUnit {
        target: row_of(&rows, "柴犬", &UnitAspect::Dict("pet".into())),
    });
    until(&mut rx, |e| matches!(e, Event::UnitsUpdated { .. })).await;
    core.settle_background().await;
    assert!(units(&core).iter().any(|u| u.value == "柴犬" && u.pinned));
    answer(
        &core,
        &mut rx,
        Command::RollbackLearned { id: Some(adoption) },
    )
    .await
    .expect("rolled back");
    core.settle_background().await;
    let pins = core
        .records(KIND_DIRECTIVE)
        .into_iter()
        .filter_map(|e| e.body_as::<DirectiveBody>().ok())
        .filter(|b| matches!(b.op(), DirectiveOp::Pin | DirectiveOp::PinOff))
        .map(|b| b.op())
        .collect::<Vec<_>>();
    assert_eq!(pins, vec![DirectiveOp::Pin], "the pin stays as it was");
    let after = units(&core);
    assert!(
        after
            .iter()
            .any(|u| u.free && u.aspect == "相棒の犬種" && u.value == "柴犬" && u.pinned),
        "the pin still reaches the unit after the rollback: {after:?}"
    );
    core.shutdown().await;
}

/// entity の別名を採った後に書く指示は、写す前の呼び名を `aliases` に持ち、別名の採用を戻した後も、写す前の呼び名の
/// 単位に当たり続ける (13 §6.5 の作りの細目 (M6.8)、04 §7.5)。
///
/// verifies: 13 §6.5 (指示の `aliases`), 04 §7.5, 04 §7.6 (entity の同値類)
#[tokio::test(flavor = "multi_thread")]
async fn directives_written_after_an_alias_keep_the_old_name() {
    let dir = TempDir::new("dictionary-aliases");
    let root = dir.path();
    {
        let s = Seed::open(root, NOW - DAY, 9);
        s.ready();
        for text in [HIKE, TARO, ALIAS] {
            s.talk(text);
        }
    }
    let (core, mut rx, _) = start(root, NOW).await;
    let list = learned(&core, &mut rx).await;
    let alias = candidate(&list, &LearnedStage::EntityAlias).expect("an alias candidate");
    let list = answer(
        &core,
        &mut rx,
        Command::ApproveLearned {
            id: alias,
            canonical: None,
        },
    )
    .await
    .expect("adopted");
    let adoption = list.adopted[0].id;
    core.settle_background().await;
    assert!(
        units(&core)
            .iter()
            .any(|u| u.entity == "太郎" && u.value == "釣り")
    );
    let rows = units_list(&core, &mut rx).await;
    core.command(Command::SetUnitPrivate {
        target: row(&rows, "釣り"),
        scope: PrivateScope::ValueOnly,
    });
    until(&mut rx, |e| matches!(e, Event::UnitsUpdated { .. })).await;
    let private = core
        .records(KIND_DIRECTIVE)
        .into_iter()
        .filter_map(|e| e.body_as::<DirectiveBody>().ok())
        .find(|b| b.op() == DirectiveOp::Private)
        .expect("a private directive");
    assert_eq!(private.entity.as_deref(), Some("太郎"));
    assert_eq!(private.aliases, vec!["タロ".to_owned()]);
    answer(
        &core,
        &mut rx,
        Command::RollbackLearned { id: Some(adoption) },
    )
    .await
    .expect("rolled back");
    core.settle_background().await;
    let after = units(&core);
    assert!(
        after
            .iter()
            .any(|u| u.entity == "タロ" && u.value == "釣り" && u.private),
        "the directive no longer reaches the old name: {after:?}"
    );
    core.shutdown().await;
}

/// 縮まないことの確かめを 1 回に 3 件までにしても (13 §6.5 の作りの細目)、送った候補は次の回に確かめて、すべて
/// 承認待ちに出る。
///
/// verifies: 13 §6.5 (確かめの費用の上限)
#[tokio::test(flavor = "multi_thread")]
async fn shrink_checks_beyond_the_cap_are_done_in_later_runs() {
    let dir = TempDir::new("dictionary-cap");
    let root = dir.path();
    {
        let s = Seed::open(root, NOW - DAY, 10);
        s.ready();
        for text in [
            HIKE, TARO, ALIAS, HANAKO, HANA, ALIAS2, JIRO, JI, ALIAS3, SABURO, SABU, ALIAS4,
        ] {
            s.talk(text);
        }
    }
    let (core, mut rx, _) = start(root, NOW).await;
    core.settle_background().await;
    let list = learned(&core, &mut rx).await;
    let n = list
        .pending
        .iter()
        .filter(|p| p.stage == LearnedStage::EntityAlias)
        .count();
    assert_eq!(n, 4, "{list:?}");
    core.shutdown().await;
}

/// セッションを消すと、そのターンに支えの一部がある段 3 の候補 (entity の別名の候補で、別名の言い方の発話の 1 つが
/// そのセッションにあるもの) を同じ依頼で消す (13 §12 の作りの細目。残りの支えでの数え直しは導き直しで行う)。段 3
/// のスイッチを切って、導き直しで消えるのではないことを確かめる。
///
/// verifies: AC-FR-612-3, 13 §12 (セッションの削除と段 3 の候補)
#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_session_removes_stage3_candidates_partly_supported_by_it() {
    let dir = TempDir::new("dictionary-delete-session");
    let root = dir.path();
    {
        let s = Seed::open(root, NOW - DAY, 11);
        s.ready();
        for text in [HIKE, TARO, ALIAS, ALIAS] {
            s.talk(text);
        }
    }
    let alias = {
        let (core, mut rx, _) = start(root, NOW).await;
        let list = learned(&core, &mut rx).await;
        let c = list
            .pending
            .iter()
            .find(|p| p.stage == LearnedStage::EntityAlias)
            .expect("an alias candidate");
        assert_eq!(c.evidence.cases, 2);
        let id = c.id;
        core.shutdown().await;
        id
    };
    let off = LearningSwitches {
        dictionary: false,
        ..LearningSwitches::default()
    };
    let (core, mut rx, _) = start_with(root, NOW + MIN, off).await;
    assert!(stage3_learned(&core).iter().any(|(id, _)| *id == alias));
    let session = core
        .records(KIND_TURN)
        .into_iter()
        .filter_map(|e| e.body_as::<evorag_memory::TurnBody>().ok())
        .find(|t| t.text == ALIAS)
        .expect("an alias turn")
        .session;
    core.command(Command::OpenSession { id: session });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.command(Command::DeleteSession);
    until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    core.settle().await;
    let left = stage3_learned(&core);
    assert!(
        !left.iter().any(|(id, _)| *id == alias),
        "the candidate is left: {left:?}"
    );
    core.shutdown().await;
}
