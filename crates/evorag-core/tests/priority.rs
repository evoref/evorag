//! 優先度 (04 §5.8、v0.6) の `/memory pin` と、詰める順 (05 §3.8 の 4)。llama-server は記録の再生で置き換える
//! (09 §3.3)。再生のリランカーは、共通の文字の数 − 10 を値にする。
//!
//! 会話と点検の結果としきい値は、コアを起動する前に v0.6 の根へ直接書いておく。往復のしきい値は低くし (帯の下限は
//! さらに低く)、関係する 2 つの往復がどちらも添えられ、同じ組 (δ の幅) に入るようにする。会話の文と値は架空のもの。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use evorag_core::{Core, CoreConfig, MemoryConfig, PrioritySwitches, PromptLanguage};
use evorag_llm::replay::ReplayClient;
use evorag_llm::{Generation, LlmClient};
use evorag_memory::{
    AssistantTurn, DirectiveBody, FEEDBACK_ATTACH, KIND_DIRECTIVE, KIND_SESSION, KIND_TURN,
    KIND_UNIT, METHOD_BUNDLED, ModelProbeBody, RecallFeedbackBody, TARGET_CONVERSATION,
    ThresholdBody, TurnBody, TurnObs, TurnState, UnitBody, Writes,
};
use evorag_store::testutil::TempDir;
use evorag_store::{
    Envelope, OpenOptions, Read, Store, WriteOp, WriteRequest, Writer, WriterHandle,
};
use evorag_types::api::{Command, Event, UnitList, UnitOp, UnitRef, UnitRow};
use evorag_types::{Id, ManualClock, Timestamp, UuidV7Gen};
use tokio::sync::mpsc::UnboundedReceiver;

const NOW: i64 = 1_795_000_000_000;
const MIN: i64 = 60_000;
const WAIT: Duration = Duration::from_secs(30);

/// 値の高い往復 (問いと共通の文字が多い)。
const FRUIT: &str = "好きな果物はりんごとみかんです。";
/// 値の低い往復 (固定する単位の根拠)。
const COLOR: &str = "好きな色は青です。";
/// 両方の往復に当たる問い。
const QUERY: &str = "好きな果物のりんごとみかんと色は？";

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
    fn pair(&self, session: Id, user: &str, reply: &str) -> (Id, Id) {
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
                    attached: Vec::new(),
                    error: None,
                    recall: None,
                    obs: None,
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

/// 操作の答え: 更新なら `Ok(list)`、断り・知らせなら `Err(文言のキー)`。
async fn op_result(rx: &mut UnboundedReceiver<Event>) -> Result<(UnitOp, UnitList), String> {
    match until(rx, |e| {
        matches!(e, Event::UnitsUpdated { .. } | Event::UnitOpRejected { .. })
    })
    .await
    {
        Event::UnitsUpdated { op, list, .. } => Ok((op, list)),
        Event::UnitOpRejected { error, .. } => Err(error.key.as_str().to_owned()),
        _ => unreachable!(),
    }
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
        .unwrap_or_else(|| panic!("a unit of {value}"))
}

/// ジャーナルの全部の行。
fn journal_lines(root: &Path) -> Vec<serde_json::Value> {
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
}

/// 往復の代表のターン (果物, 色) と、根拠に問いと同じ文の発話を持つ応答 (明示の対の問い) を書いた根。
struct Seeded {
    fruit: Id,
    color: Id,
    /// 前に同じ問いをした応答 (明示の対の `answer`)。
    asked: Id,
}

/// 2 つのセッションに果物と色の往復を書き、`feedback` なら、前の同じ問いへの応答で色の往復を「添える」とした
/// 記録を足す。導出を済ませてコアを返す。
async fn seeded(
    root: &Path,
    switches: PrioritySwitches,
    feedback: bool,
) -> (Core, UnboundedReceiver<Event>, Seeded) {
    let s = {
        let seed = Seed::open(root, NOW - 90 * MIN, 1);
        seed.ready();
        let a = seed.session("果物の話");
        let (fruit, _) = seed.pair(a, FRUIT, "いいですね。");
        seed.clock.advance(20 * MIN);
        let b = seed.session("色の話");
        let (color, _) = seed.pair(b, COLOR, "落ち着く色ですね。");
        seed.clock.advance(20 * MIN);
        let c = seed.session("前の問い");
        let (_, asked) = seed.pair(c, QUERY, "覚えていません。");
        if feedback {
            let (_, ops) = seed
                .writes()
                .recall_feedback(&RecallFeedbackBody {
                    op: FEEDBACK_ATTACH.into(),
                    answer: asked,
                    target: color,
                    score: None,
                    reranker: None,
                })
                .expect("a feedback");
            seed.write(ops);
        }
        Seeded {
            fruit,
            color,
            asked,
        }
    };
    let chats = vec![
        units_only(&[world(1, "好きな果物", "りんご")]),
        units_only(&[world(1, "好きな色", "青")]),
        units_only(&[]),
        out("答え"),
    ];
    let llm = chat(&chats);
    let (core, mut rx, _) = Core::start(config(root, NOW, switches), Arc::new(llm))
        .await
        .expect("start");
    core.hold(true);
    core.hold(false);
    core.settle().await;
    core.settle_background().await;
    core.hold(true);
    core.command(Command::NewSession {
        title: "新しい話".into(),
    });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    (core, rx, s)
}

const ON: PrioritySwitches = PrioritySwitches {
    priority: true,
    pair_priority: true,
    alias_keys: true,
};

/// 固定するとジャーナルと DB に `pin` の指示が入り、単位の印と一覧の印が付く。2 度目は何もしない。固定を解くと
/// `pin_off` が入り、印が外れる。固定していない行を解くのも何もしない。
///
/// verifies: AC-FR-323-1, AC-FR-912-1, 04 §5.8 (`pin`・`pin_off`、照合は private と同じ), 04 §7.5 (`pin`・`pin_off` の
/// 指示), 07 §3 (`/memory pin`)
#[tokio::test(flavor = "multi_thread")]
async fn pin_is_recorded_in_both_places_and_can_be_released() {
    let dir = TempDir::new("priority-pin");
    let (core, mut rx, _) = seeded(dir.path(), ON, false).await;
    let l = list(&core, &mut rx).await;
    let (key, value, pinned) = rows(&l, "青").into_iter().next().expect("a row");
    assert_eq!((value.as_str(), pinned), ("青", false));
    core.command(Command::PinUnit {
        target: key.clone(),
    });
    let (op, l) = op_result(&mut rx).await.expect("pinned");
    assert_eq!(op, UnitOp::Pin);
    let (key, _, pinned) = rows(&l, "青").into_iter().next().expect("a row");
    assert!(pinned);
    assert!(unit_of(&core, "青").1.pinned);
    assert!(!unit_of(&core, "りんご").1.pinned);
    // 同じ行をもう一度固定しても何もしない。
    core.command(Command::PinUnit {
        target: key.clone(),
    });
    assert_eq!(
        op_result(&mut rx).await.err().as_deref(),
        Some("ui.facts.pin_already")
    );
    let pins: Vec<Id> = core
        .records(KIND_DIRECTIVE)
        .into_iter()
        .filter(|e| e.body_as::<DirectiveBody>().is_ok_and(|b| b.op == "pin"))
        .map(|e| e.id)
        .collect();
    assert_eq!(pins.len(), 1);
    core.command(Command::UnpinUnit { target: key });
    let (op, l) = op_result(&mut rx).await.expect("released");
    assert_eq!(op, UnitOp::PinOff);
    let (key, _, pinned) = rows(&l, "青").into_iter().next().expect("a row");
    assert!(!pinned);
    assert!(!unit_of(&core, "青").1.pinned);
    core.command(Command::UnpinUnit { target: key });
    assert_eq!(
        op_result(&mut rx).await.err().as_deref(),
        Some("ui.facts.pin_not_pinned")
    );
    core.shutdown().await;
    // ジャーナルにも `pin` と `pin_off` の指示がある (利用者の明示の操作は 2 か所に持つ、03 §6)。
    let text: Vec<String> = journal_lines(dir.path())
        .iter()
        .map(|v| v.to_string())
        .collect();
    let has = |id: Id, op: &str| {
        text.iter()
            .any(|l| l.contains(&id.to_string()) && l.contains(&format!("\"op\":\"{op}\"")))
    };
    assert!(has(pins[0], "pin"), "the pin is in the journal");
    assert!(
        text.iter().any(|l| l.contains("\"op\":\"pin_off\"")),
        "the pin_off is in the journal"
    );
}

/// 添える 2 つの往復が同じ組に入るとき、値の低い往復でも、固定した単位の根拠なら先に詰める。観測値に、前へ動かした
/// 往復と優先度の版を残す。固定する前は、値の順のまま (動かした往復は無い)。
///
/// verifies: AC-FR-323-2, 05 §3.8 (4: 組の中は優先度の順), 05 §3.6 (`packed` の `reordered`・`priority_version`)
#[tokio::test(flavor = "multi_thread")]
async fn a_pinned_exchange_is_packed_first_within_its_group() {
    let dir = TempDir::new("priority-pack");
    let (core, mut rx, s) = seeded(dir.path(), ON, false).await;
    let l = list(&core, &mut rx).await;
    let (key, _, _) = rows(&l, "青").into_iter().next().expect("a row");
    core.command(Command::PinUnit { target: key });
    op_result(&mut rx).await.expect("pinned");
    let obs = ask(&core, &mut rx, QUERY).await;
    core.shutdown().await;
    let packed = obs.packed.clone().expect("packed");
    let turns: Vec<Id> = packed.windows.iter().map(|w| w.turn).collect();
    assert!(
        turns.contains(&s.fruit) && turns.contains(&s.color),
        "both exchanges are packed: {obs:?}"
    );
    assert_eq!(packed.reordered, [s.color], "{packed:?}");
    assert_eq!(
        packed.priority_version,
        Some(evorag_memory::priority::PRIORITY_VERSION)
    );
    let first = packed.windows.first().expect("a window").turn;
    assert_ne!(first, s.fruit, "the pinned exchange goes first: {packed:?}");
    let _ = s.asked;
}

/// 固定の前後で、添える往復 (詰めた窓の往復の集合)・帯・リランクの値と、引用の枠のトークン数は変わらず、組の中の
/// 詰める順だけが変わる。`memory.priority = false` では、固定しても詰める順も変わらない (固定しない構成と同じ)。同じ
/// 種で書いた別々の根で比べる (会話の ID がそろう)。
///
/// verifies: AC-FR-912-1, 05 §3.8 (4: 優先度は関係の判定を覆さない), 07 §4.2 (`memory.priority`)
#[tokio::test(flavor = "multi_thread")]
async fn pinning_changes_only_the_order_within_a_group() {
    async fn asked(label: &str, switches: PrioritySwitches, pin: bool) -> (Seeded, TurnObs) {
        let dir = TempDir::new(label);
        let (core, mut rx, s) = seeded(dir.path(), switches, false).await;
        if pin {
            let l = list(&core, &mut rx).await;
            let (key, _, _) = rows(&l, "青").into_iter().next().expect("a row");
            core.command(Command::PinUnit { target: key });
            op_result(&mut rx).await.expect("pinned");
        }
        let obs = ask(&core, &mut rx, QUERY).await;
        core.shutdown().await;
        (s, obs)
    }
    let (s, before) = asked("priority-same-before", ON, false).await;
    let (s_pinned, after) = asked("priority-same-after", ON, true).await;
    let off = PrioritySwitches {
        priority: false,
        ..ON
    };
    let (s_off, switched_off) = asked("priority-same-off", off, true).await;
    let (s_off_plain, off_plain) = asked("priority-same-off-plain", off, false).await;
    for other in [&s_pinned, &s_off, &s_off_plain] {
        assert_eq!(
            (other.fruit, other.color),
            (s.fruit, s.color),
            "the same ids"
        );
    }
    let turns = |o: &TurnObs| -> Vec<Id> {
        o.packed
            .as_ref()
            .expect("packed")
            .windows
            .iter()
            .map(|w| w.turn)
            .collect()
    };
    let sorted = |o: &TurnObs| {
        let mut t = turns(o);
        t.sort();
        t.dedup();
        t
    };
    let reranked = |o: &TurnObs| -> Vec<(Id, u32)> {
        o.reranked
            .iter()
            .map(|r| (r.id, r.score.to_bits()))
            .collect()
    };
    let tokens = |o: &TurnObs| o.packed.as_ref().map(|p| p.tokens);
    assert!(
        turns(&before).contains(&s.fruit) && turns(&before).contains(&s.color),
        "both exchanges are attached: {before:?}"
    );
    for (name, o) in [
        ("pinned", &after),
        ("priority off", &switched_off),
        ("priority off, not pinned", &off_plain),
    ] {
        assert_eq!(sorted(o), sorted(&before), "{name}: the attached exchanges");
        assert_eq!(o.band, before.band, "{name}: the band");
        assert_eq!(reranked(o), reranked(&before), "{name}: the rerank scores");
        assert_eq!(tokens(o), tokens(&before), "{name}: the quote tokens");
        assert_eq!(o.recall_position, before.recall_position, "{name}");
    }
    assert_eq!(turns(&before).first(), Some(&s.fruit), "{before:?}");
    assert_ne!(
        turns(&after),
        turns(&before),
        "the order changes when pinned"
    );
    assert_ne!(turns(&after).first(), Some(&s.fruit), "{after:?}");
    assert_eq!(
        turns(&switched_off),
        turns(&off_plain),
        "pinning has no effect with memory.priority = false"
    );
    assert!(
        switched_off
            .packed
            .as_ref()
            .is_some_and(|p| p.reordered.is_empty()),
        "{switched_off:?}"
    );
}

/// `memory.priority` と `learning.pair_priority` を切ると、固定していても値の順のまま詰め、観測値に優先度を
/// 書かない (固定の記録は残る)。
///
/// verifies: 07 §4.2 (機能ごとのスイッチの約束), 05 §3.8 (4 の「機能のスイッチ」)
#[tokio::test(flavor = "multi_thread")]
async fn switched_off_priority_keeps_the_score_order() {
    let dir = TempDir::new("priority-off");
    let off = PrioritySwitches {
        priority: false,
        pair_priority: false,
        alias_keys: false,
    };
    let (core, mut rx, _) = seeded(dir.path(), off, true).await;
    let l = list(&core, &mut rx).await;
    let (key, _, _) = rows(&l, "青").into_iter().next().expect("a row");
    core.command(Command::PinUnit { target: key });
    let (_, l) = op_result(&mut rx).await.expect("pinned");
    assert!(
        l.notes.contains(&evorag_types::api::UnitsNote::PriorityOff),
        "{:?}",
        l.notes
    );
    let obs = ask(&core, &mut rx, QUERY).await;
    core.shutdown().await;
    let packed = obs.packed.expect("packed");
    assert!(packed.reordered.is_empty(), "{packed:?}");
    assert_eq!(packed.priority_version, None);
}

/// 前に同じ問いで「添える」とした往復 (明示の対) は、値が低くても組の中で先に詰める。
///
/// verifies: 05 §3.8 (4: 明示の対。問いの内容の単位の Jaccard が 0.5 以上の `recall_feedback`)
#[tokio::test(flavor = "multi_thread")]
async fn an_explicit_pair_moves_the_exchange_forward() {
    let dir = TempDir::new("priority-pair");
    let (core, mut rx, s) = seeded(dir.path(), ON, true).await;
    let obs = ask(&core, &mut rx, QUERY).await;
    core.shutdown().await;
    let packed = obs.packed.expect("packed");
    assert_eq!(packed.reordered, [s.color], "{packed:?}");
}
