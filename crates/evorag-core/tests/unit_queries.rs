//! v0.5 の根の単位への照会 (07 §3 の `/memory`・`/memory history`・`/memory forgotten`、04 §7.1)。llama-server は記録の
//! 再生で置き換える (09 §3.3)。会話の文と値は架空のもの。

use std::path::Path;
use std::sync::Arc;

use evorag_core::{Core, CoreConfig, MemoryConfig, PromptLanguage};
use evorag_llm::Generation;
use evorag_llm::replay::ReplayClient;
use evorag_memory::{
    AssistantTurn, DirectiveBody, DirectiveOp, KIND_SESSION, KIND_TURN, ModelProbeBody, TurnState,
    Writes,
};
use evorag_store::testutil::TempDir;
use evorag_store::{
    Envelope, OpenOptions, Read, Store, WriteOp, WriteRequest, Writer, WriterHandle,
};
use evorag_types::api::{
    Command, Event, ForgottenAspect, OldRootState, PrivateScope, UnitAspect, UnitGroup,
    UnitGroupKey, UnitRef, UnitRow, UnitRowRef, UnitSubject,
};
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

async fn event_of(rx: &mut UnboundedReceiver<Event>, pred: impl Fn(&Event) -> bool) -> Event {
    loop {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
            .await
            .expect("an event in time")
            .expect("open");
        if pred(&ev) {
            return ev;
        }
    }
}

fn values(g: &UnitGroup) -> Vec<String> {
    g.rows
        .iter()
        .map(|r| match r {
            UnitRow::Value { value, .. } => value.clone(),
            UnitRow::Vacant { .. } => "(vacant)".into(),
            UnitRow::RuleOnly { .. } => "(rule)".into(),
        })
        .collect()
}

/// 一覧は記録した単位から作り、置き換えた値は履歴の照会で届く。忘れた単位の一覧は値を持たず、根拠のセッションの題名を
/// 示す。取り込んでいない根の古い根の状態は「取り込んでいない」。
///
/// verifies: 04 §7.1 (番号を振る行), 04 §7.4 (`/memory history`), 04 §7.5 (忘れた単位の一覧), 07 §3
#[tokio::test(flavor = "multi_thread")]
async fn units_history_and_forgotten_units_are_listed() {
    let dir = TempDir::new("unit-queries");
    let root = dir.path().to_path_buf();
    let first = {
        let seed = Seed::open(&root, NOW - 90 * MIN, 1);
        seed.probe();
        let a = seed.session("住まい");
        let t = seed.pair(a, "私は京都に住んでいます。", "いい街ですね。");
        seed.clock.advance(20 * MIN);
        let b = seed.session("引っ越し");
        seed.pair(b, "先月、汐見坂に引っ越しました。", "新しい街ですね。");
        t
    };
    let llm = chat(&[
        output(&["京都"], &[unit(1, "residence", "京都")]),
        output(&["引っ越し"], &[unit(1, "residence", "汐見坂")]),
    ]);
    let (core, mut rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;

    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } =
        event_of(&mut rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    let residence = list
        .groups
        .iter()
        .find(|g| g.aspect == UnitAspect::Dict("residence".into()))
        .expect("a residence group");
    assert_eq!(values(residence), ["汐見坂"]);
    assert_eq!(residence.history, 1);
    assert!(list.notes.is_empty(), "{:?}", list.notes);
    assert_eq!(list.old_root, OldRootState::NotImported);

    core.command(Command::ShowUnitHistory {
        group: UnitGroupKey {
            subject: UnitSubject::User,
            attribute: "residence".into(),
        },
    });
    let Event::UnitHistoryInfo { history } =
        event_of(&mut rx, |e| matches!(e, Event::UnitHistoryInfo { .. })).await
    else {
        unreachable!()
    };
    let vals: Vec<&str> = history.items.iter().map(|h| h.value.as_str()).collect();
    assert_eq!(vals, ["京都"]);
    core.shutdown().await;

    // 伏せ字にしないで忘れる指示を書き (忘れるの実行の経路は後の PR で入る)、忘れた単位の一覧を出す。
    {
        let seed = Seed::open(&root, NOW + MIN, 9);
        let mut d = DirectiveBody::new(DirectiveOp::Forget);
        d.entity = Some("self".into());
        d.aspect = Some("residence".into());
        d.vks = vec![seed.vk("京都")];
        d.norm = Some(1);
        d.turns = vec![first];
        let (_, ops) = seed.writes().directive(&d).expect("a directive");
        seed.write(ops);
    }
    let (core, mut rx) = start(&root, NOW + 2 * MIN, &chat(&[])).await;
    core.command(Command::ShowForgottenUnits);
    let Event::ForgottenUnitsInfo { items } =
        event_of(&mut rx, |e| matches!(e, Event::ForgottenUnitsInfo { .. })).await
    else {
        unreachable!()
    };
    core.shutdown().await;
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(
        items[0].aspect,
        Some(ForgottenAspect::Dict("residence".into()))
    );
    assert_eq!(items[0].sessions, ["住まい"]);
    assert!(!items[0].redacted);
}

/// 一覧の組の、値の行 (参照・値・private の指示)。
fn value_rows(list: &evorag_types::api::UnitList, aspect: &str) -> Vec<(UnitRef, String, Vec<Id>)> {
    list.groups
        .iter()
        .filter(|g| g.aspect == UnitAspect::Dict(aspect.into()))
        .flat_map(|g| &g.rows)
        .filter_map(|r| match r {
            UnitRow::Value {
                key,
                value,
                private,
                ..
            } => Some((
                key.clone(),
                value.clone(),
                private
                    .as_ref()
                    .map(|p| p.directives.clone())
                    .unwrap_or_default(),
            )),
            _ => None,
        })
        .collect()
}

async fn updated(rx: &mut UnboundedReceiver<Event>) -> evorag_types::api::UnitList {
    match event_of(rx, |e| {
        matches!(e, Event::UnitsUpdated { .. } | Event::UnitOpRejected { .. })
    })
    .await
    {
        Event::UnitsUpdated { list, .. } => list,
        other => panic!("the operation was rejected: {other:?}"),
    }
}

async fn rejected_with(rx: &mut UnboundedReceiver<Event>) -> (String, bool) {
    match event_of(rx, |e| {
        matches!(e, Event::UnitsUpdated { .. } | Event::UnitOpRejected { .. })
    })
    .await
    {
        Event::UnitOpRejected { error, list } => (error.key.as_str().to_owned(), list.is_some()),
        other => panic!("the operation was not rejected: {other:?}"),
    }
}

/// 単位への操作: private を付けると一覧に印が付き、往復の値が伏せられる。指した行の指示の集合が今と違えば
/// 「一覧が更新されました」で断る。解くと印が外れる。履歴の値は戻せて、履歴の値には private を付けられない。
/// 忘れた単位の印は解ける。どの操作も、裏の処理を止めたままで導き直す。
///
/// verifies: 04 §7.1 (番号), 04 §7.5 (private・private_off・revert・unblock、指示を作る細目)
#[tokio::test(flavor = "multi_thread")]
async fn units_are_made_private_released_reverted_and_unblocked() {
    let dir = TempDir::new("unit-ops");
    let root = dir.path().to_path_buf();
    let (first, later) = {
        let seed = Seed::open(&root, NOW - 90 * MIN, 1);
        seed.probe();
        let a = seed.session("住まい");
        let first = seed.pair(a, "私は京都に住んでいます。", "いい街ですね。");
        seed.clock.advance(20 * MIN);
        let b = seed.session("引っ越し");
        let later = seed.pair(b, "先月、汐見坂に引っ越しました。", "新しい街ですね。");
        (first, later)
    };
    let llm = chat(&[
        output(&["京都"], &[unit(1, "residence", "京都")]),
        output(&["引っ越し"], &[unit(1, "residence", "汐見坂")]),
    ]);
    let (core, mut rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } =
        event_of(&mut rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    let rows = value_rows(&list, "residence");
    assert_eq!(rows.len(), 1, "{rows:?}");
    let current = rows[0].0.clone();

    // private: 印が付き、往復の値が伏せられる (裏の処理は止めたまま)。
    core.command(Command::SetUnitPrivate {
        target: current.clone(),
        scope: PrivateScope::Successors,
    });
    let list = updated(&mut rx).await;
    let rows = value_rows(&list, "residence");
    assert_eq!(rows[0].1, "汐見坂");
    assert_eq!(rows[0].2.len(), 1, "{rows:?}");
    let shown = core.masked_exchange(later).expect("the exchange");
    assert!(shown.iter().all(|t| !t.contains("汐見坂")), "{shown:?}");

    // 同じ範囲の private は足さない。
    core.command(Command::SetUnitPrivate {
        target: rows[0].0.clone(),
        scope: PrivateScope::ValueOnly,
    });
    assert_eq!(rejected_with(&mut rx).await.0, "error.facts.not_allowed");

    // 確認の画面に示した指示の集合が今と違えば断り、新しい一覧を返す。
    core.command(Command::UnsetUnitPrivate {
        target: UnitRowRef::Value(rows[0].0.clone()),
        directives: Vec::new(),
    });
    assert_eq!(
        rejected_with(&mut rx).await,
        ("error.facts.list_outdated".to_owned(), true)
    );
    core.command(Command::UnsetUnitPrivate {
        target: UnitRowRef::Value(rows[0].0.clone()),
        directives: rows[0].2.clone(),
    });
    let list = updated(&mut rx).await;
    assert!(value_rows(&list, "residence")[0].2.is_empty(), "{list:?}");
    let shown = core.masked_exchange(later).expect("the exchange");
    assert!(shown[0].contains("汐見坂"), "{shown:?}");

    // 履歴の値: private は付けられず、戻せる。
    core.command(Command::ShowUnitHistory {
        group: UnitGroupKey {
            subject: UnitSubject::User,
            attribute: "residence".into(),
        },
    });
    let Event::UnitHistoryInfo { history } =
        event_of(&mut rx, |e| matches!(e, Event::UnitHistoryInfo { .. })).await
    else {
        unreachable!()
    };
    let old = history.items[0].key.clone();
    core.command(Command::SetUnitPrivate {
        target: old.clone(),
        scope: PrivateScope::ValueOnly,
    });
    assert_eq!(rejected_with(&mut rx).await.0, "error.facts.not_allowed");
    core.command(Command::RevertUnit { target: old });
    let list = updated(&mut rx).await;
    let vals: Vec<String> = value_rows(&list, "residence")
        .into_iter()
        .map(|r| r.1)
        .collect();
    assert_eq!(vals, ["京都"]);
    core.shutdown().await;

    // 印を解く: 忘れた単位の一覧から消える。
    {
        let seed = Seed::open(&root, NOW + MIN, 9);
        let mut d = DirectiveBody::new(DirectiveOp::Forget);
        d.entity = Some("self".into());
        d.aspect = Some("residence".into());
        d.vks = vec![seed.vk("汐見坂")];
        d.norm = Some(1);
        d.turns = vec![later];
        let (_, ops) = seed.writes().directive(&d).expect("a directive");
        seed.write(ops);
    }
    let (core, mut rx) = start(&root, NOW + 2 * MIN, &chat(&[])).await;
    core.command(Command::ShowForgottenUnits);
    let Event::ForgottenUnitsInfo { items } =
        event_of(&mut rx, |e| matches!(e, Event::ForgottenUnitsInfo { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(items.len(), 1, "{items:?}");
    core.command(Command::UnblockUnit {
        target: items[0].target,
    });
    updated(&mut rx).await;
    let Event::ForgottenUnitsInfo { items } =
        event_of(&mut rx, |e| matches!(e, Event::ForgottenUnitsInfo { .. })).await
    else {
        unreachable!()
    };
    core.shutdown().await;
    assert!(items.is_empty(), "{items:?}");
    let _ = first;
}

/// 忘れるの見本: 伏せ字にするターンの前と後の本文、忘れる単位、置き換えの履歴の値の数、計画のハッシュを持つ。
/// 「ほかのターンの一致も伏せる」(`others`) も断らずに見本を返す (v0.6、M6.7)。記録は変えない。
///
/// verifies: 04 §7.1 (見本と計画)
#[tokio::test(flavor = "multi_thread")]
async fn a_forget_preview_shows_samples_and_a_plan() {
    let dir = TempDir::new("unit-forget-preview");
    let root = dir.path().to_path_buf();
    let later = {
        let seed = Seed::open(&root, NOW - 90 * MIN, 1);
        seed.probe();
        let a = seed.session("住まい");
        seed.pair(a, "私は京都に住んでいます。", "いい街ですね。");
        seed.clock.advance(20 * MIN);
        let b = seed.session("引っ越し");
        seed.pair(b, "先月、汐見坂に引っ越しました。", "新しい街ですね。")
    };
    let llm = chat(&[
        output(&["京都"], &[unit(1, "residence", "京都")]),
        output(&["引っ越し"], &[unit(1, "residence", "汐見坂")]),
    ]);
    let (core, mut rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } =
        event_of(&mut rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    let target = value_rows(&list, "residence")[0].0.clone();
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
    let preview = match event_of(&mut rx, |e| {
        matches!(
            e,
            Event::UnitForgetPreviewInfo { .. } | Event::UnitForgetRejected { .. }
        )
    })
    .await
    {
        Event::UnitForgetPreviewInfo { preview } => preview,
        other => panic!("no preview: {other:?}"),
    };
    assert!(preview.plan.is_ok(), "{:?}", preview.plan);
    assert_eq!(preview.forgotten.len(), 1);
    assert_eq!(preview.forgotten[0].value, "汐見坂");
    assert_eq!(preview.history_values, 1);
    let sample = preview
        .samples
        .iter()
        .find(|s| s.turn == later)
        .expect("the utterance is redacted");
    assert!(sample.before.contains("汐見坂"));
    assert!(!sample.after.contains("汐見坂"), "{}", sample.after);

    core.command(Command::PreviewUnitForget {
        target,
        options: evorag_types::api::ForgetOptions {
            others: true,
            ..options
        },
    });
    // v0.6 (M6.7) から `others` を断らずに見本を返す。ほかのターンに値の一致は無い。
    let with_others = match event_of(&mut rx, |e| {
        matches!(
            e,
            Event::UnitForgetPreviewInfo { .. } | Event::UnitForgetRejected { .. }
        )
    })
    .await
    {
        Event::UnitForgetPreviewInfo { preview } => preview,
        other => panic!("no preview with others: {other:?}"),
    };
    assert!(with_others.plan.is_ok(), "{:?}", with_others.plan);
    assert_eq!(with_others.others.matches, 0);
    assert!(with_others.samples.iter().all(|s| !s.other));
    // 見本は記録を変えない。
    let shown = core.masked_exchange(later).expect("the exchange");
    core.shutdown().await;
    assert!(shown[0].contains("汐見坂"), "{shown:?}");
}

/// 忘れるの実行: 見本の計画のハッシュで実行すると、単位が一覧から消え、根拠の発話が伏せ字になり、台帳から値が
/// 消え、忘れた単位の一覧に出る。導き直しの指紋も書き直す。ハッシュが違えば実行せずに新しい見本を返す。
///
/// verifies: 04 §7.1 (見本と計画), 04 §7.2 (即時に反映する範囲), 04 §7.3 (伏せ字)
#[tokio::test(flavor = "multi_thread")]
async fn a_unit_is_forgotten_with_its_utterance_redacted() {
    let dir = TempDir::new("unit-forget");
    let root = dir.path().to_path_buf();
    let later = {
        let seed = Seed::open(&root, NOW - 90 * MIN, 1);
        seed.probe();
        let a = seed.session("住まい");
        seed.pair(a, "私は京都に住んでいます。", "いい街ですね。");
        seed.clock.advance(20 * MIN);
        let b = seed.session("引っ越し");
        seed.pair(b, "先月、汐見坂に引っ越しました。", "新しい街ですね。")
    };
    let llm = chat(&[
        output(&["京都"], &[unit(1, "residence", "京都")]),
        output(&["汐見坂の家"], &[unit(1, "residence", "汐見坂")]),
    ]);
    let (core, mut rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } =
        event_of(&mut rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    let target = value_rows(&list, "residence")[0].0.clone();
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
    let hash = preview.plan.clone().expect("a plan");

    // ハッシュが違えば実行しない。
    core.command(Command::ForgetUnit {
        target: target.clone(),
        options,
        plan: evorag_types::api::ForgetPlanHash::new("0".repeat(64)),
    });
    let Event::UnitForgetRejected { error, preview, .. } =
        event_of(&mut rx, |e| matches!(e, Event::UnitForgetRejected { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(error.key.as_str(), "error.forget.outdated");
    assert_eq!(preview.expect("a new preview").plan, Ok(hash.clone()));

    core.command(Command::ForgetUnit {
        target,
        options,
        plan: hash,
    });
    let ev = event_of(&mut rx, |e| {
        matches!(
            e,
            Event::UnitForgotten { .. } | Event::UnitForgetRejected { .. }
        )
    })
    .await;
    let Event::UnitForgotten { list, redacted, .. } = ev else {
        panic!("not forgotten: {ev:?}");
    };
    assert_eq!(redacted, 1);
    let list = list.expect("a list");
    assert!(
        !list.notes.contains(&evorag_types::api::UnitsNote::Deriving),
        "the fingerprint is written again: {:?}",
        list.notes
    );
    let vals: Vec<String> = value_rows(&list, "residence")
        .into_iter()
        .map(|r| r.1)
        .collect();
    assert!(!vals.iter().any(|v| v == "汐見坂"), "{vals:?}");
    let body = core.turn_body(later).expect("the turn");
    assert!(!body.text.contains("汐見坂"), "{}", body.text);
    for (_, l) in core.ledger_bodies() {
        let text = serde_json::to_string(&l.output).expect("json");
        assert!(!text.contains("汐見坂"), "{text}");
    }
    let found = core.eval_exchanges(later, "汐見坂", 10).await;
    assert!(found.iter().flatten().all(|t| *t != later), "{found:?}");
    core.command(Command::ShowForgottenUnits);
    let Event::ForgottenUnitsInfo { items } =
        event_of(&mut rx, |e| matches!(e, Event::ForgottenUnitsInfo { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].sessions, ["引っ越し"]);
    core.shutdown().await;
}

/// `dir` の下で `needle` を含むファイル。
fn files_with(dir: &Path, needle: &str) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(files_with(&p, needle));
        } else if let Ok(b) = std::fs::read(&p)
            && b.windows(needle.len()).any(|w| w == needle.as_bytes())
        {
            out.push(p);
        }
    }
    out
}

/// repair の試験で忘れる値 (ほかの本文と重ならない)。
const REPAIR_VALUE: &str = "汐見坂";

/// `forget.recheck` の印。
fn recheck_flag(root: &Path, at: i64) -> Option<String> {
    let seed = Seed::open(root, at, 4);
    seed.store
        .meta(evorag_store::meta::FORGET_RECHECK)
        .expect("meta")
}

/// 単位を伏せ字で忘れた根。伏せ字の前の写しがジャーナルの後ろに書き戻され、その状態の退避もある (写し直しの job は
/// 無い)。ターンと指示の ID を返す。
async fn forget_with_a_stale_backup(root: &Path) -> (Id, Id) {
    let (turn, before) = {
        let seed = Seed::open(root, NOW - 90 * MIN, 1);
        seed.probe();
        let s = seed.session("引っ越し");
        let turn = seed.pair(s, "先月、汐見坂に引っ越しました。", "新しい街ですね。");
        (turn, seed.get(KIND_TURN, turn))
    };
    let llm = chat(&[output(
        &["汐見坂の家"],
        &[unit(1, "residence", REPAIR_VALUE)],
    )]);
    let (core, mut rx) = start(root, NOW, &llm).await;
    run_background(&core).await;
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } =
        event_of(&mut rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    let target = value_rows(&list, "residence")[0].0.clone();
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
        plan: preview.plan.clone().expect("a plan"),
    });
    let ev = event_of(&mut rx, |e| {
        matches!(
            e,
            Event::UnitForgotten { .. } | Event::UnitForgetRejected { .. }
        )
    })
    .await;
    assert!(matches!(ev, Event::UnitForgotten { .. }), "{ev:?}");
    run_background(&core).await;
    core.shutdown().await;
    let journal = root.join(evorag_store::JOURNAL_DIR);
    assert!(files_with(&journal, REPAIR_VALUE).is_empty());

    let directive = {
        let seed = Seed::open(root, NOW + MIN, 2);
        // 伏せ字の前の写しが、ジャーナルの後ろに書き戻された (改訂の番号の小さい行)。その状態の退避もある
        // (写し直しの job は失った DB と一緒に無くなる)。
        seed.write(vec![WriteOp::Put(before)]);
        seed.store.pre_op_backup("test", &[]).expect("a backup");
        let r = seed.store.read().expect("read");
        let mut ids = Vec::new();
        r.for_each(evorag_memory::KIND_DIRECTIVE, |x| {
            if let Read::Ok(e) = x {
                ids.push(e.id);
            }
            true
        })
        .expect("for each");
        assert_eq!(ids.len(), 1, "{ids:?}");
        ids[0]
    };
    assert!(!files_with(&journal, REPAIR_VALUE).is_empty());
    assert!(!files_with(&root.join("backups"), REPAIR_VALUE).is_empty());
    (turn, directive)
}

/// [`forget_with_a_stale_backup`] の後に、DB からターン・忘れるの指示・セッションの副索引を失い、`repair` で直した根。
/// ターンと指示の ID と、`repair` の結果を返す。
async fn forget_then_lose_and_repair(root: &Path) -> (Id, Id, evorag_core::repair::RepairReport) {
    let (turn, directive) = forget_with_a_stale_backup(root).await;
    // DB から、ターンと忘れるの指示と、セッションの副索引を失う。
    evorag_store::testutil::raw_remove_record(root, KIND_TURN, turn);
    evorag_store::testutil::raw_remove_record(root, evorag_memory::KIND_DIRECTIVE, directive);
    assert!(evorag_store::testutil::raw_remove_lookups(root, KIND_SESSION) > 0);

    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW + 2 * MIN)));
    let r = evorag_core::repair::run(evorag_core::repair::RepairOptions {
        data_root: root.to_path_buf(),
        evorag_version: "0.5.0".into(),
        config_file: None,
        prompt_language: PromptLanguage::Ja,
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, 11)),
    })
    .expect("repair");
    (turn, directive, r)
}

/// v0.5 の根の `repair` は、実行の前に退避し、DB から消えたターンと忘れるの指示をジャーナルから戻し (改訂の番号を
/// 下げる行は当てない)、失った副索引を作り直し、忘れるを当て直す (ジャーナルの伏せ字の前の行を除く)。
///
/// verifies: 03 §10 (`repair`), 04 §7.2 (repair の当て直し), AC-FR-211-1 (v0.5 の根で、忘れるの当て直しまで)
#[tokio::test(flavor = "multi_thread")]
async fn repair_restores_a_lost_turn_and_directive_and_replays_the_forget() {
    let dir = TempDir::new("unit-repair");
    let root = dir.path().to_path_buf();
    let (turn, directive, r) = forget_then_lose_and_repair(&root).await;
    assert!(r.backup.join(evorag_store::DB_FILE).is_file(), "{r:?}");
    assert_eq!(r.store.restored.get(KIND_TURN), Some(&1), "{r:?}");
    assert_eq!(
        r.store.restored.get(evorag_memory::KIND_DIRECTIVE),
        Some(&1),
        "{r:?}"
    );
    assert!(r.store.lower_rev_skipped >= 1, "{r:?}");
    assert!(r.store.lookups_added >= 1, "{r:?}");
    assert!(
        !r.forgets.journal_pending && !r.forgets.key_missing,
        "{r:?}"
    );
    assert!(files_with(&root.join(evorag_store::JOURNAL_DIR), REPAIR_VALUE).is_empty());
    let seed = Seed::open(&root, NOW + 3 * MIN, 3);
    let body: evorag_memory::TurnBody = seed.get(KIND_TURN, turn).body_as().expect("a turn");
    assert!(!body.text.contains(REPAIR_VALUE), "{}", body.text);
    seed.get(evorag_memory::KIND_DIRECTIVE, directive);
}

/// v0.5 の根の `repair` が忘れるの指示のある根を直したら、`forget.recheck` を立て (03 §3.1.1・§7.3)、次の起動で
/// すべての忘れるの指示の退避の写し直しを作り直して、失った job の分の退避からも値を除き、印を消す。
///
/// M5.5 の旧エンジンを外す (b) で見つけた不具合 (v0.4 の `fact_directive` だけを見ていたので、v0.5 の根では印が
/// 立たず、退避に値が残った) を直した後の確かめ。
///
/// verifies: 03 §10 (`repair`), 03 §7.3 (`forget.recheck` で写し直しの job を作り直す)
#[tokio::test(flavor = "multi_thread")]
async fn repair_sets_the_recheck_flag_and_the_next_start_scrubs_the_backups() {
    let dir = TempDir::new("unit-repair-recheck");
    let root = dir.path().to_path_buf();
    forget_then_lose_and_repair(&root).await;
    assert_eq!(
        recheck_flag(&root, NOW + 3 * MIN).as_deref(),
        Some(evorag_store::meta::FORGET_RECHECK_SET)
    );
    let (core, _rx) = start(&root, NOW + 4 * MIN, &chat(&[])).await;
    run_background(&core).await;
    assert_eq!(core.pending_cleanup_jobs(), 0);
    core.shutdown().await;
    let hits = files_with(&root.join("backups"), REPAIR_VALUE);
    assert!(hits.is_empty(), "{hits:?}");
    assert_eq!(recheck_flag(&root, NOW + 5 * MIN), None);
}

/// DB のファイルを失った根を、`repair` を通さずに起動してジャーナルから作り直したときも、失った DB にあった退避の
/// 写し直しの job を作り直し、忘れた値を退避とジャーナルから除く。
///
/// verifies: 03 §3.1.1 (`forget.recheck`: DB の無い根をジャーナルから作り直したとき), 03 §7.3
#[tokio::test(flavor = "multi_thread")]
async fn a_start_that_rebuilds_a_lost_database_scrubs_the_backups() {
    let dir = TempDir::new("unit-lost-recheck");
    let root = dir.path().to_path_buf();
    forget_with_a_stale_backup(&root).await;
    std::fs::remove_file(root.join(evorag_store::DB_FILE)).expect("lose the database");
    let (core, _rx) = start(&root, NOW + 4 * MIN, &chat(&[])).await;
    run_background(&core).await;
    assert_eq!(core.pending_cleanup_jobs(), 0);
    core.shutdown().await;
    for part in ["backups", evorag_store::JOURNAL_DIR] {
        let hits = files_with(&root.join(part), REPAIR_VALUE);
        assert!(hits.is_empty(), "{hits:?}");
    }
    assert_eq!(recheck_flag(&root, NOW + 5 * MIN), None);
}

/// 単位の忘れるを実行している間 (命令を受けてから結果を知らせるまで) は、発話と作り直しを受け付けない。発話は
/// 入力欄に戻す。忘れた後の発話は、値を含まずに送る。
///
/// verifies: 04 §7.1 (受け付けないとき), AC-FR-318-1 (llama-server への要求の本文)
#[tokio::test(flavor = "multi_thread")]
async fn sending_during_a_unit_forget_is_refused() {
    const ASK: &str = "前に話した引っ越しの話、覚えてる？";
    let dir = TempDir::new("unit-forget-pending");
    let root = dir.path().to_path_buf();
    let session = {
        let seed = Seed::open(&root, NOW - 90 * MIN, 1);
        seed.probe();
        let s = seed.session("引っ越し");
        seed.pair(s, "先月、汐見坂に引っ越しました。", "新しい街ですね。");
        s
    };
    let llm = chat(&[
        output(&["汐見坂の家"], &[unit(1, "residence", "汐見坂")]),
        out("覚えています。"),
    ]);
    let (core, mut rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    core.command(Command::OpenSession { id: session });
    event_of(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } =
        event_of(&mut rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    let target = value_rows(&list, "residence")[0].0.clone();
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
    let from = llm.requests().len();
    // 忘れるを、索引の鍵を待つところで止めておく。
    let lock = core.hold_index_lock().await;
    core.command(Command::ForgetUnit {
        target,
        options,
        plan: preview.plan.clone().expect("a plan"),
    });
    core.command(Command::Send {
        text: ASK.into(),
        long_inputs: Vec::new(),
    });
    let ev = event_of(&mut rx, |e| {
        matches!(e, Event::SendRejected { .. } | Event::UserTurnSaved { .. })
    })
    .await;
    let Event::SendRejected { text, error, .. } = ev else {
        panic!("not refused: {ev:?}");
    };
    assert_eq!(text, ASK, "the utterance goes back to the input");
    assert_eq!(error.key, evorag_types::MessageKey::ForgetInProgress);
    core.command(Command::Retry);
    let Event::Rejected { error } =
        event_of(&mut rx, |e| matches!(e, Event::Rejected { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(error.key, evorag_types::MessageKey::ForgetInProgress);
    drop(lock);
    let ev = event_of(&mut rx, |e| {
        matches!(
            e,
            Event::UnitForgotten { .. } | Event::UnitForgetRejected { .. }
        )
    })
    .await;
    assert!(matches!(ev, Event::UnitForgotten { .. }), "{ev:?}");
    core.command(Command::Send {
        text: ASK.into(),
        long_inputs: Vec::new(),
    });
    event_of(&mut rx, |e| matches!(e, Event::ResponseFinished { .. })).await;
    let sent: Vec<String> = llm.requests()[from..]
        .iter()
        .flat_map(|r| r.messages.iter().map(|m| m.content.clone()))
        .collect();
    assert!(!sent.is_empty());
    assert!(sent.iter().all(|m| !m.contains("汐見坂")), "{sent:?}");
    core.shutdown().await;
}

/// 開いて消し、導き直した後の一覧。
async fn delete_and_list(
    core: &Core,
    rx: &mut UnboundedReceiver<Event>,
    session: Id,
) -> evorag_types::api::UnitList {
    core.command(Command::OpenSession { id: session });
    event_of(rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.command(Command::DeleteSession);
    event_of(rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    run_background(core).await;
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } = event_of(rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    list
}

/// セッションの削除: 今の値を言ったセッションを消しても、置き換えられた前の値は今の値に戻らない (`end` を同じ依頼で
/// 足す)。
///
/// verifies: AC-FR-317-1, AC-FR-318-3 (削除で前の値が Live に戻らない), 04 §7.1 (セッションの削除)
#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_session_ends_the_previous_value() {
    let dir = TempDir::new("unit-delete");
    let root = dir.path().to_path_buf();
    let moved = {
        let seed = Seed::open(&root, NOW - 90 * MIN, 1);
        seed.probe();
        let a = seed.session("住まい");
        seed.pair(a, "私は京都に住んでいます。", "いい街ですね。");
        seed.clock.advance(10 * MIN);
        let b = seed.session("引っ越し");
        seed.pair(b, "先月、汐見坂に引っ越しました。", "新しい街ですね。");
        b
    };
    let llm = chat(&[
        output(&["京都"], &[unit(1, "residence", "京都")]),
        output(&["汐見坂"], &[unit(1, "residence", "汐見坂")]),
    ]);
    let (core, mut rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    // (a) 今の値 (汐見坂) を言ったセッションを消す: 京都は今の値に戻らない。
    let list = delete_and_list(&core, &mut rx, moved).await;
    let values: Vec<String> = value_rows(&list, "residence")
        .into_iter()
        .map(|r| r.1)
        .collect();
    assert!(
        !values.iter().any(|v| v == "京都"),
        "the previous value came back: {values:?}"
    );
    core.shutdown().await;
}

/// 削除で後継でなくなった private の値には、その値だけの private が残る。その private は削除と同じ依頼で足す
/// (ジャーナルの同じ組に入る)。
///
/// verifies: AC-FR-309-4, 04 §7.5 (後継: セッションの削除で後継でなくなる値), 04 §7.1 (セッションの削除)
#[tokio::test(flavor = "multi_thread")]
async fn deleting_the_restating_session_keeps_the_successor_private() {
    use evorag_types::api::PrivateCause;
    let dir = TempDir::new("unit-delete-private");
    let root = dir.path().to_path_buf();
    {
        let seed = Seed::open(&root, NOW - 90 * MIN, 1);
        seed.probe();
        let a = seed.session("住まい");
        seed.pair(a, "私は京都に住んでいます。", "いい街ですね。");
        seed.clock.advance(10 * MIN);
        let b = seed.session("引っ越し");
        seed.pair(b, "先月、汐見坂に引っ越しました。", "新しい街ですね。");
    }
    let llm = chat(&[
        output(&["京都"], &[unit(1, "residence", "京都")]),
        output(&["汐見坂"], &[unit(1, "residence", "汐見坂")]),
    ]);
    let (core, _rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    core.shutdown().await;
    // 置き換えられた京都に「後継まで」の private の指示を書き (汐見坂はその前に言ったので、まだ後継ではない)、後の
    // セッションで汐見坂を言い直す (後継になる)。
    let again = {
        let seed = Seed::open(&root, NOW + MIN, 9);
        let mut d = DirectiveBody::new(DirectiveOp::Private);
        d.entity = Some("self".into());
        d.aspect = Some("residence".into());
        d.vks = vec![seed.vk("京都")];
        d.norm = Some(1);
        d.scope = Some(evorag_memory::PrivateScope::Successors.name().to_owned());
        let (_, ops) = seed.writes().directive(&d).expect("a directive");
        seed.write(ops);
        seed.clock.advance(MIN);
        let c = seed.session("近況");
        seed.pair(c, "今も汐見坂に住んでいます。", "そうなんですね。");
        c
    };
    let (core, mut rx) = start(&root, NOW + 10 * MIN, &llm_again()).await;
    run_background(&core).await;
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } =
        event_of(&mut rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    let private_of = |list: &evorag_types::api::UnitList| {
        list.groups
            .iter()
            .flat_map(|g| &g.rows)
            .find_map(|r| match r {
                UnitRow::Value { value, private, .. } if value == "汐見坂" => {
                    Some(private.clone())
                }
                _ => None,
            })
            .flatten()
    };
    let before = private_of(&list).expect("the restated value is private as a successor");
    assert_eq!(before.causes, [PrivateCause::Successor], "{before:?}");
    // 言い直したセッションを消す: 汐見坂は後継でなくなるが、その値だけの private が残る。
    let list = delete_and_list(&core, &mut rx, again).await;
    core.shutdown().await;
    let after = private_of(&list).expect("the value stays private after the delete");
    assert_eq!(after.causes, [PrivateCause::KeptAfterDelete], "{after:?}");
    // 「この値だけ」の private は削除と同じ依頼で足す: セッションの削除の行と、その private の行が、ジャーナルの同じ
    // 組に入る (03 §6 の組の行)。
    let lines: Vec<serde_json::Value> = {
        let mut files: Vec<std::path::PathBuf> =
            std::fs::read_dir(root.join(evorag_store::JOURNAL_DIR))
                .expect("the journal")
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
                .collect();
        files.sort();
        files
            .iter()
            .flat_map(|f| {
                std::fs::read_to_string(f)
                    .expect("a journal file")
                    .lines()
                    .filter_map(|l| serde_json::from_str(l).ok())
                    .collect::<Vec<serde_json::Value>>()
            })
            .collect()
    };
    let groups = |pred: &dyn Fn(&serde_json::Value) -> bool| -> Vec<u64> {
        lines
            .iter()
            .filter(|v| pred(v))
            .map(|v| v["grp"]["id"].as_u64().expect("a line of a group"))
            .collect()
    };
    let deleted = again.to_string();
    let delete_groups = groups(&|v| {
        v["op"] == "delete"
            && v["env"]["kind"] == KIND_SESSION
            && v["env"]["id"] == deleted.as_str()
    });
    let private_groups = groups(&|v| {
        v["op"] == "put"
            && v["env"]["kind"] == evorag_memory::KIND_DIRECTIVE
            && v["env"]["body"]["op"] == "private"
            && v["env"]["body"]["origin"] == "delete"
    });
    assert_eq!(delete_groups.len(), 1, "{delete_groups:?}");
    assert_eq!(private_groups, delete_groups, "{private_groups:?}");
}

/// 言い直しのセッションの台帳の答え。
fn llm_again() -> ReplayClient {
    chat(&[output(&["汐見坂"], &[unit(1, "residence", "汐見坂")])])
}

/// 一覧の住まいの値の行の値。
fn residences(list: &evorag_types::api::UnitList) -> Vec<String> {
    value_rows(list, "residence")
        .into_iter()
        .map(|r| r.1)
        .collect()
}

/// 一覧を照会する。
async fn show_units(core: &Core, rx: &mut UnboundedReceiver<Event>) -> evorag_types::api::UnitList {
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } = event_of(rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    list
}

/// 住まいの値 `value` の行を、見本の計画のハッシュで忘れる。見本を 2 回作ってハッシュが同じことと、実行が断られない
/// (実行の計画のハッシュが見本と同じ) ことを確かめ、実行の後の一覧を返す。
async fn forget_residence(
    core: &Core,
    rx: &mut UnboundedReceiver<Event>,
    value: &str,
) -> evorag_types::api::UnitList {
    let list = show_units(core, rx).await;
    let target = value_rows(&list, "residence")
        .into_iter()
        .find(|r| r.1 == value)
        .unwrap_or_else(|| panic!("no row {value}: {list:?}"))
        .0;
    let options = evorag_types::api::ForgetOptions {
        redact: true,
        history: false,
        echo: true,
        others: false,
    };
    let mut hashes = Vec::new();
    for _ in 0..2 {
        core.command(Command::PreviewUnitForget {
            target: target.clone(),
            options,
        });
        // 計画が収まらなければ、見本は断られる (`UnitForgetRejected`)。
        let ev = event_of(rx, |e| {
            matches!(
                e,
                Event::UnitForgetPreviewInfo { .. } | Event::UnitForgetRejected { .. }
            )
        })
        .await;
        let Event::UnitForgetPreviewInfo { preview } = ev else {
            panic!("the preview was refused: {ev:?}");
        };
        hashes.push(preview.plan.clone().expect("a plan (the ends settle)"));
    }
    assert_eq!(hashes[0], hashes[1], "the plan hash is deterministic");
    core.command(Command::ForgetUnit {
        target,
        options,
        plan: hashes.remove(0),
    });
    let ev = event_of(rx, |e| {
        matches!(
            e,
            Event::UnitForgotten { .. } | Event::UnitForgetRejected { .. }
        )
    })
    .await;
    let Event::UnitForgotten { list, .. } = ev else {
        panic!("not forgotten: {ev:?}");
    };
    list.expect("a list")
}

/// セッションを開いて消す。削除が断られない (`error.delete_failed` にならない) ことを確かめ、導き直した後の一覧を返す。
async fn delete_settled(
    core: &Core,
    rx: &mut UnboundedReceiver<Event>,
    session: Id,
) -> evorag_types::api::UnitList {
    core.command(Command::OpenSession { id: session });
    event_of(rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.command(Command::DeleteSession);
    let ev = event_of(rx, |e| {
        matches!(e, Event::SessionDeleted { .. } | Event::Rejected { .. })
    })
    .await;
    assert!(
        matches!(ev, Event::SessionDeleted { .. }),
        "the delete was refused: {ev:?}"
    );
    run_background(core).await;
    show_units(core, rx).await
}

/// 港南台 (A) → 汐見坂 (B、引っ越し) → 霧笛町 (C、手がかりなし。Contested) の根。セッション B の ID。
fn seed_later_contested(root: &Path) -> (Id, ReplayClient) {
    let seed = Seed::open(root, NOW - 90 * MIN, 1);
    seed.probe();
    let a = seed.session("住まい");
    seed.pair(a, "私は港南台に住んでいます。", "いい街ですね。");
    seed.clock.advance(10 * MIN);
    let b = seed.session("引っ越し");
    seed.pair(b, "先月、汐見坂に引っ越しました。", "新しい街ですね。");
    seed.clock.advance(10 * MIN);
    let c = seed.session("近況");
    seed.pair(c, "霧笛町に住んでるよ。", "そうなんですね。");
    let llm = chat(&[
        output(&["港南台"], &[unit(1, "residence", "港南台")]),
        output(&["引っ越し"], &[unit(1, "residence", "汐見坂")]),
        output(&["霧笛町"], &[unit(1, "residence", "霧笛町")]),
    ]);
    (b, llm)
}

/// 今の値より後に言った `Contested` の値がある組で今の値を忘れる・消す: 計画が収まり (見本と実行のハッシュが同じで
/// 実行でき、削除は断られない)、前の値は戻らず、後に言った値が今の値になる (事例 FG25・FG27 のコアの経路)。
///
/// verifies: AC-FR-317-1, AC-FR-309-4, 04 §7.4 (「`end` を足すとき」: 根拠がすべて位置より後の値・止め方), 04 §7.1 (見本と計画、セッションの削除)
#[tokio::test(flavor = "multi_thread")]
async fn forgetting_or_deleting_with_a_later_contested_value_settles() {
    // 忘れる。
    let dir = TempDir::new("unit-forget-later-contested");
    let root = dir.path().to_path_buf();
    let (_, llm) = seed_later_contested(&root);
    let (core, mut rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    let list = show_units(&core, &mut rx).await;
    assert_eq!(residences(&list), ["汐見坂", "霧笛町"], "{list:?}");
    let list = forget_residence(&core, &mut rx, "汐見坂").await;
    assert_eq!(residences(&list), ["霧笛町"], "{list:?}");
    core.shutdown().await;

    // 汐見坂のセッションを消す。
    let dir = TempDir::new("unit-delete-later-contested");
    let root = dir.path().to_path_buf();
    let (b, llm) = seed_later_contested(&root);
    let (core, mut rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    let list = delete_settled(&core, &mut rx, b).await;
    core.shutdown().await;
    assert_eq!(residences(&list), ["霧笛町"], "{list:?}");
}

/// 港南台 (A) → 汐見坂 (B、引っ越し) の根で港南台を戻す (`revert`)。セッション A の ID と、起動したコア。
async fn seed_reverted(root: &Path) -> (Id, Core, UnboundedReceiver<Event>) {
    let a = {
        let seed = Seed::open(root, NOW - 90 * MIN, 1);
        seed.probe();
        let a = seed.session("住まい");
        seed.pair(a, "私は港南台に住んでいます。", "いい街ですね。");
        seed.clock.advance(10 * MIN);
        let b = seed.session("引っ越し");
        seed.pair(b, "先月、汐見坂に引っ越しました。", "新しい街ですね。");
        a
    };
    let llm = chat(&[
        output(&["港南台"], &[unit(1, "residence", "港南台")]),
        output(&["引っ越し"], &[unit(1, "residence", "汐見坂")]),
    ]);
    let (core, mut rx) = start(root, NOW, &llm).await;
    run_background(&core).await;
    core.command(Command::ShowUnitHistory {
        group: UnitGroupKey {
            subject: UnitSubject::User,
            attribute: "residence".into(),
        },
    });
    let Event::UnitHistoryInfo { history } =
        event_of(&mut rx, |e| matches!(e, Event::UnitHistoryInfo { .. })).await
    else {
        unreachable!()
    };
    core.command(Command::RevertUnit {
        target: history.items[0].key.clone(),
    });
    let list = updated(&mut rx).await;
    assert_eq!(residences(&list), ["港南台"], "{list:?}");
    (a, core, rx)
}

/// 戻した値を忘れる・消す: 計画が収まり (見本と実行のハッシュが同じで実行でき、削除は断られない)、退けた値 (汐見坂)
/// は戻すの指示の位置で終わって今の値にならない (事例 GV07・GV08 のコアの経路)。
///
/// verifies: AC-FR-317-1, AC-FR-309-4, 04 §7.4 (「`end` を足すとき」: 採る・戻すの指示の位置), 04 §7.1 (見本と計画、セッションの削除), 04 §7.5 (revert)
#[tokio::test(flavor = "multi_thread")]
async fn forgetting_or_deleting_a_reverted_value_settles() {
    // 忘れる。
    let dir = TempDir::new("unit-forget-reverted");
    let root = dir.path().to_path_buf();
    let (_, core, mut rx) = seed_reverted(&root).await;
    let list = forget_residence(&core, &mut rx, "港南台").await;
    assert!(residences(&list).is_empty(), "{list:?}");
    let ends: Vec<DirectiveBody> = core
        .records(evorag_memory::KIND_DIRECTIVE)
        .into_iter()
        .filter_map(|e| e.body_as::<DirectiveBody>().ok())
        .filter(|b| b.op() == DirectiveOp::End)
        .collect();
    let reverts: Vec<Id> = core
        .records(evorag_memory::KIND_DIRECTIVE)
        .into_iter()
        .filter(|e| {
            e.body_as::<DirectiveBody>()
                .is_ok_and(|b| b.op() == DirectiveOp::Revert)
        })
        .map(|e| e.id)
        .collect();
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(
        ends[0].turn,
        reverts.first().copied(),
        "ended at the revert"
    );
    core.shutdown().await;

    // 戻した値のセッションを消す。
    let dir = TempDir::new("unit-delete-reverted");
    let root = dir.path().to_path_buf();
    let (a, core, mut rx) = seed_reverted(&root).await;
    let list = delete_settled(&core, &mut rx, a).await;
    core.shutdown().await;
    assert!(residences(&list).is_empty(), "{list:?}");
}

/// 忘れるで伏せ字にしたターンのチャンクは、起動し直さなくても今の改訂の番号で作り直され、語彙の索引に入る
/// (前の番号のチャンクは索引から除かれる)。
///
/// verifies: 09 §3.5.2 (検索の鍵と語彙・ベクトルの索引の行), 04 §7.2 (索引), 04 §7.3
#[tokio::test(flavor = "multi_thread")]
async fn a_redacted_utterance_is_chunked_again_at_its_new_revision() {
    let dir = TempDir::new("unit-forget-rechunk");
    let root = dir.path().to_path_buf();
    let later = {
        let seed = Seed::open(&root, NOW - 90 * MIN, 1);
        seed.probe();
        let b = seed.session("引っ越し");
        seed.pair(b, "先月、汐見坂に引っ越しました。", "新しい街ですね。")
    };
    let llm = chat(&[output(&["引っ越し"], &[unit(1, "residence", "汐見坂")])]);
    let (core, mut rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    let chunks_of = |core: &Core| -> Vec<(Id, u32)> {
        core.records(evorag_memory::KIND_CHUNK)
            .into_iter()
            .filter_map(|e| {
                let b = e.body_as::<evorag_memory::ChunkBody>().ok()?;
                (b.turn == later).then_some((e.id, b.src_rev.unwrap_or(0)))
            })
            .collect()
    };
    let before = chunks_of(&core);
    assert!(!before.is_empty() && before.iter().all(|(_, r)| *r == 0));
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } =
        event_of(&mut rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    let target = value_rows(&list, "residence")[0].0.clone();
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
    event_of(&mut rx, |e| matches!(e, Event::UnitForgotten { .. })).await;
    core.settle().await;
    let after = chunks_of(&core);
    let lexical = core.lexical_ids();
    core.shutdown().await;
    assert!(!after.is_empty(), "the redacted utterance has chunks again");
    assert!(
        after.iter().all(|(id, r)| *r == 1 && lexical.contains(id)),
        "{after:?}"
    );
    assert!(
        before.iter().all(|(id, _)| !lexical.contains(id)),
        "{before:?}"
    );
}

/// 指示の封筒 (ID の順の (ID, 封筒のバイト列))。封筒は ID・種類・版・時刻・書き手・本体を含む。
fn directive_envelopes(core: &Core) -> Vec<(Id, Vec<u8>)> {
    let mut out: Vec<(Id, Vec<u8>)> = core
        .records(evorag_memory::KIND_DIRECTIVE)
        .into_iter()
        .map(|e| (e.id, e.encode(b"")))
        .collect();
    out.sort_by_key(|(id, _)| *id);
    out
}

/// 履歴の値の行の参照 (`/memory history`)。
async fn history_refs(
    core: &Core,
    rx: &mut UnboundedReceiver<Event>,
    aspect: &str,
) -> Vec<(UnitRef, String)> {
    core.command(Command::ShowUnitHistory {
        group: UnitGroupKey {
            subject: UnitSubject::User,
            attribute: aspect.into(),
        },
    });
    let Event::UnitHistoryInfo { history } =
        event_of(rx, |e| matches!(e, Event::UnitHistoryInfo { .. })).await
    else {
        unreachable!()
    };
    history
        .items
        .iter()
        .map(|h| (h.key.clone(), h.value.clone()))
        .collect()
}

async fn units_list(core: &Core, rx: &mut UnboundedReceiver<Event>) -> evorag_types::api::UnitList {
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } = event_of(rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    list
}

/// 値 `value` の行の参照。
fn row_of(list: &evorag_types::api::UnitList, aspect: &str, value: &str) -> UnitRef {
    value_rows(list, aspect)
        .into_iter()
        .find(|r| r.1 == value)
        .unwrap_or_else(|| panic!("no row {value} in {list:?}"))
        .0
}

/// 港南台 → 京都 (主語を明示した言い直しで置き換える) → 霧笛町 (主語も変化の語も無いので `Contested`) の 3 つの
/// セッション。最後のセッションでは趣味 (多値) も言う。B2 の答えも返す。
fn seed_three(root: &Path) -> ReplayClient {
    let seed = Seed::open(root, NOW - 90 * MIN, 1);
    seed.probe();
    let a = seed.session("前の住まい");
    seed.pair(a, "私は港南台に住んでいます。", "いい街ですね。");
    seed.clock.advance(20 * MIN);
    let b = seed.session("住まい");
    seed.pair(b, "私は京都に住んでいます。", "古い街ですね。");
    seed.clock.advance(20 * MIN);
    let c = seed.session("近所");
    seed.pair(c, "霧笛町に住んでるよ。", "海の近くですね。");
    seed.pair(c, "趣味は将棋です。", "いいですね。");
    chat(&[
        output(&["港南台"], &[unit(1, "residence", "港南台")]),
        output(&["京都"], &[unit(1, "residence", "京都")]),
        output(
            &["霧笛町"],
            &[unit(1, "residence", "霧笛町"), unit(2, "hobby", "将棋")],
        ),
    ])
}

/// 番号の操作 (`/private`・`/private off`・`/memory accept`・`/memory revert`・`/forget` の見本と実行) は、一覧を
/// 表示した後に台帳が足されて導き直され、指した行の状態が変わっていたら、実行せずに「一覧が更新されました」で新しい
/// 一覧を返す (指示は 1 件も増えない)。
///
/// verifies: AC-FR-310-3, 04 §7.1 (番号: 操作は今の入力から導き直した結果で照合する), 07 §3 (`/memory`)
#[tokio::test(flavor = "multi_thread")]
async fn numbers_shown_before_a_new_derivation_are_rejected() {
    let dir = TempDir::new("unit-numbers-outdated");
    let root = dir.path().to_path_buf();
    let llm = seed_three(&root);
    let (core, mut rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    let list = units_list(&core, &mut rx).await;
    let live = row_of(&list, "residence", "京都");
    let contested = row_of(&list, "residence", "霧笛町");
    assert_eq!(live.state, Some(evorag_types::api::UnitStatus::Live));
    assert_eq!(
        contested.state,
        Some(evorag_types::api::UnitStatus::Contested)
    );
    let history = history_refs(&core, &mut rx, "residence").await;
    let old = history
        .iter()
        .find(|h| h.1 == "港南台")
        .expect("a history value")
        .0
        .clone();
    let options = evorag_types::api::ForgetOptions {
        redact: true,
        history: false,
        echo: true,
        others: false,
    };
    core.command(Command::PreviewUnitForget {
        target: contested.clone(),
        options,
    });
    let preview = match event_of(&mut rx, |e| {
        matches!(
            e,
            Event::UnitForgetPreviewInfo { .. } | Event::UnitForgetRejected { .. }
        )
    })
    .await
    {
        Event::UnitForgetPreviewInfo { preview } => preview,
        other => panic!("no preview: {other:?}"),
    };
    let hash = preview.plan.expect("a plan");
    core.shutdown().await;

    // 一覧の後に、霧笛町を別のターンで言い直し (今の値になる)、港南台を主語を明示して言い直す (今の値に戻る)。
    {
        let seed = Seed::open(&root, NOW + MIN, 9);
        let d = seed.session("引っ越し");
        seed.pair(d, "霧笛町に住んでるよ。", "そうでしたね。");
        seed.pair(d, "私は港南台に住んでいます。", "戻ったのですね。");
    }
    let llm = chat(&[output(
        &["引っ越し"],
        &[
            unit(1, "residence", "霧笛町"),
            unit(2, "residence", "港南台"),
        ],
    )]);
    let (core, mut rx) = start(&root, NOW + 40 * MIN, &llm).await;
    run_background(&core).await;
    let fresh = units_list(&core, &mut rx).await;
    assert_eq!(
        value_rows(&fresh, "residence")
            .into_iter()
            .map(|r| r.1)
            .collect::<Vec<_>>(),
        ["港南台"],
        "derived again: {fresh:?}"
    );
    let before = directive_envelopes(&core);

    let outdated = ("error.facts.list_outdated".to_owned(), true);
    core.command(Command::SetUnitPrivate {
        target: live.clone(),
        scope: PrivateScope::Successors,
    });
    assert_eq!(rejected_with(&mut rx).await, outdated, "private");
    core.command(Command::UnsetUnitPrivate {
        target: UnitRowRef::Value(live.clone()),
        directives: Vec::new(),
    });
    assert_eq!(rejected_with(&mut rx).await, outdated, "private off");
    core.command(Command::AcceptUnit {
        target: contested.clone(),
    });
    assert_eq!(rejected_with(&mut rx).await, outdated, "accept");
    core.command(Command::RevertUnit { target: old });
    assert_eq!(rejected_with(&mut rx).await, outdated, "revert");
    for target in [live, contested.clone()] {
        core.command(Command::PreviewUnitForget { target, options });
        let ev = event_of(&mut rx, |e| {
            matches!(
                e,
                Event::UnitForgetPreviewInfo { .. } | Event::UnitForgetRejected { .. }
            )
        })
        .await;
        let Event::UnitForgetRejected { error, list, .. } = ev else {
            panic!("the forget preview was not rejected: {ev:?}");
        };
        assert_eq!(error.key.as_str(), "error.facts.list_outdated");
        assert!(list.is_some(), "a fresh list");
    }
    core.command(Command::ForgetUnit {
        target: contested,
        options,
        plan: hash,
    });
    let ev = event_of(&mut rx, |e| {
        matches!(
            e,
            Event::UnitForgotten { .. } | Event::UnitForgetRejected { .. }
        )
    })
    .await;
    let Event::UnitForgetRejected { error, .. } = ev else {
        panic!("the forget was not rejected: {ev:?}");
    };
    assert_eq!(error.key.as_str(), "error.facts.list_outdated");
    core.settle_background().await;
    let after = directive_envelopes(&core);
    let units = units_list(&core, &mut rx).await;
    core.shutdown().await;
    assert_eq!(after, before, "no directive is added");
    assert_eq!(units, fresh, "the units are as they were");
}

/// `/memory accept` は `Contested` の値の行にだけ当たり、その値を今の値にする (前の今の値は履歴に移る)。今の値の行は
/// 採れない。
///
/// verifies: AC-FR-310-3 (`/memory accept` を番号で), 04 §7.4・§7.5 (`accept`)
#[tokio::test(flavor = "multi_thread")]
async fn a_contested_value_is_accepted_by_its_number() {
    let dir = TempDir::new("unit-accept");
    let root = dir.path().to_path_buf();
    let llm = seed_three(&root);
    let (core, mut rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    let list = units_list(&core, &mut rx).await;
    let live = row_of(&list, "residence", "京都");
    let contested = row_of(&list, "residence", "霧笛町");
    let before = directive_envelopes(&core);

    core.command(Command::AcceptUnit { target: live });
    assert_eq!(rejected_with(&mut rx).await.0, "error.facts.not_allowed");
    assert_eq!(directive_envelopes(&core), before);

    core.command(Command::AcceptUnit { target: contested });
    let list = updated(&mut rx).await;
    let rows = value_rows(&list, "residence");
    assert_eq!(
        rows.iter().map(|r| r.1.as_str()).collect::<Vec<_>>(),
        ["霧笛町"],
        "{list:?}"
    );
    assert_eq!(
        rows[0].0.state,
        Some(evorag_types::api::UnitStatus::Live),
        "{rows:?}"
    );
    let history: Vec<String> = history_refs(&core, &mut rx, "residence")
        .await
        .into_iter()
        .map(|h| h.1)
        .collect();
    let added: Vec<DirectiveBody> = core
        .records(evorag_memory::KIND_DIRECTIVE)
        .into_iter()
        .map(|e| e.body_as().expect("a directive"))
        .collect();
    core.shutdown().await;
    assert!(history.contains(&"京都".to_owned()), "{history:?}");
    assert_eq!(added.len(), before.len() + 1);
    assert_eq!(added[added.len() - 1].op(), DirectiveOp::Accept);
}

/// 指示は追記だけ: 番号の操作 (private・解除・採る・戻す・忘れる・印を解く・セッションの削除) は、どれも新しい ID の
/// 指示を足すだけで、前からある指示の封筒 (ID・時刻・書き手・本体) をバイト列まで変えない。
///
/// verifies: AC-FR-317-4 (指示は追記だけ), 04 §7.5 (指示を作る細目), 03 §3.4
#[tokio::test(flavor = "multi_thread")]
async fn operations_only_append_directives() {
    let dir = TempDir::new("unit-append-only");
    let root = dir.path().to_path_buf();
    let llm = seed_three(&root);
    let (core, mut rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    let mut seen = directive_envelopes(&core);
    assert!(seen.is_empty(), "{seen:?}");
    // 操作の後の指示の封筒: 前からある封筒はそのままで、後ろに新しい ID の封筒が足される。
    let appended = |seen: &mut Vec<(Id, Vec<u8>)>, now: Vec<(Id, Vec<u8>)>, op: &str| {
        assert!(now.len() > seen.len(), "{op}: no directive was added");
        assert_eq!(
            &now[..seen.len()],
            &seen[..],
            "{op}: an earlier directive changed"
        );
        let last = seen.last().map(|(id, _)| *id);
        assert!(
            now[seen.len()..].iter().all(|(id, _)| Some(*id) > last),
            "{op}: the new directives have new IDs"
        );
        *seen = now;
    };

    // private と、その解除。
    let list = units_list(&core, &mut rx).await;
    core.command(Command::SetUnitPrivate {
        target: row_of(&list, "residence", "京都"),
        scope: PrivateScope::Successors,
    });
    let list = updated(&mut rx).await;
    appended(&mut seen, directive_envelopes(&core), "private");
    let (key, _, directives) = value_rows(&list, "residence")
        .into_iter()
        .find(|r| r.1 == "京都")
        .expect("the private row");
    core.command(Command::UnsetUnitPrivate {
        target: UnitRowRef::Value(key),
        directives,
    });
    let list = updated(&mut rx).await;
    appended(&mut seen, directive_envelopes(&core), "private off");

    // 採る・戻す。
    core.command(Command::AcceptUnit {
        target: row_of(&list, "residence", "霧笛町"),
    });
    updated(&mut rx).await;
    appended(&mut seen, directive_envelopes(&core), "accept");
    let old = history_refs(&core, &mut rx, "residence")
        .await
        .into_iter()
        .find(|h| h.1 == "港南台")
        .expect("a history value")
        .0;
    core.command(Command::RevertUnit { target: old });
    let list = updated(&mut rx).await;
    appended(&mut seen, directive_envelopes(&core), "revert");

    // 忘れる (伏せ字にしない) と、印を解く。
    let _ = list;
    let list = units_list(&core, &mut rx).await;
    let target = row_of(&list, "hobby", "将棋");
    let options = evorag_types::api::ForgetOptions {
        redact: false,
        history: false,
        echo: true,
        others: false,
    };
    core.command(Command::PreviewUnitForget {
        target: target.clone(),
        options,
    });
    let preview = match event_of(&mut rx, |e| {
        matches!(
            e,
            Event::UnitForgetPreviewInfo { .. } | Event::UnitForgetRejected { .. }
        )
    })
    .await
    {
        Event::UnitForgetPreviewInfo { preview } => preview,
        other => panic!("no preview: {other:?}"),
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
    appended(&mut seen, directive_envelopes(&core), "forget");
    core.command(Command::ShowForgottenUnits);
    let Event::ForgottenUnitsInfo { items } =
        event_of(&mut rx, |e| matches!(e, Event::ForgottenUnitsInfo { .. })).await
    else {
        unreachable!()
    };
    core.command(Command::UnblockUnit {
        target: items[0].target,
    });
    updated(&mut rx).await;
    appended(&mut seen, directive_envelopes(&core), "unblock");

    core.shutdown().await;

    // セッションの削除: 置き換えた側のセッションを消すと、前の値の `end` を足す (前からある private はそのまま)。
    let dir = TempDir::new("unit-append-only-delete");
    let root = dir.path().to_path_buf();
    let moved = {
        let seed = Seed::open(&root, NOW - 90 * MIN, 1);
        seed.probe();
        let a = seed.session("住まい");
        seed.pair(a, "私は京都に住んでいます。", "いい街ですね。");
        seed.clock.advance(20 * MIN);
        let b = seed.session("引っ越し");
        seed.pair(b, "先月、汐見坂に引っ越しました。", "新しい街ですね。");
        b
    };
    let llm = chat(&[
        output(&["京都"], &[unit(1, "residence", "京都")]),
        output(&["引っ越し"], &[unit(1, "residence", "汐見坂")]),
    ]);
    let (core, mut rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    let list = units_list(&core, &mut rx).await;
    core.command(Command::SetUnitPrivate {
        target: row_of(&list, "residence", "汐見坂"),
        scope: PrivateScope::ValueOnly,
    });
    updated(&mut rx).await;
    let mut seen = directive_envelopes(&core);
    assert_eq!(seen.len(), 1, "{seen:?}");
    delete_and_list(&core, &mut rx, moved).await;
    appended(&mut seen, directive_envelopes(&core), "delete");
    core.shutdown().await;
}
