//! 応答の経路のリランクと縮退 (05 §3.3〜§3.6、FR-402・FR-416)。llama-server は記録の再生で置き換える。
//! 再生のリランカーは、問いと文書で共通の文字の数 − 10 を値にする (決定的)。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use evorag_core::rebind::DataRootModels;
use evorag_core::{Core, CoreConfig, PromptLanguage};
use evorag_llm::replay::{ReplayClient, toy_rerank};
use evorag_llm::{Generation, LlmClient};
use evorag_memory::{
    KIND_TURN, METHOD_BUNDLED, ModelProbeBody, RecallDecision, TARGET_CONVERSATION, TARGET_UNIT,
    ThresholdBody, TurnBody,
};
use evorag_retrieval::calibrate::exchange_text;
use evorag_store::Read;
use evorag_store::testutil::TempDir;
use evorag_types::api::{Command, Event, TurnView};
use evorag_types::{Id, ManualClock, Timestamp, UuidV7Gen};
use tokio::sync::mpsc::UnboundedReceiver;

const REPLY: &str = "了解です";
const PLANT: &str = "モンステラの水やりは、どれくらいの頻度がいい？";
/// 問いと「頻度」だけが共通 (語彙の候補には入るが、リランクの値は低い)。
const CAR: &str = "車のオイル交換の頻度は、どのくらいがいい？";
const ASK: &str = "前に聞いたモンステラの水やりの頻度、もう一度教えて";

fn chat(replies: usize) -> ReplayClient {
    let one = format!(r#"{{"events": [{{"delta": "{REPLY}"}}, {{"done": {{}}}}]}}"#);
    ReplayClient::from_json(&format!(
        r#"{{
          "props": {{"build_info": "b1-test", "model_path": "/m/chat.gguf", "total_slots": 1,
                     "default_generation_settings": {{"n_ctx": 8192}}}},
          "models": {{"data": [{{"id": "test", "meta": {{"n_params": 1, "size": 2, "n_vocab": 3}}}}]}},
          "chats": [{}]
        }}"#,
        vec![one; replies].join(", ")
    ))
    .unwrap()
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
        .unwrap(),
    )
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

fn config(root: &Path, rerank: Option<Arc<ReplayClient>>) -> CoreConfig {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(1_762_650_000_000)));
    CoreConfig {
        data_root: root.to_path_buf(),
        config_file: None,
        evorag_version: "0.0.6".into(),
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
        rerank: rerank.map(|r| r as Arc<dyn LlmClient>),
        memory: Default::default(),
        aux_request_extra: Default::default(),
        probe_models: false,
        sleep: evorag_core::SleepConfig::immediate(),
        memory_enabled: true,
        precompute: true,
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, 7)),
    }
}

/// 起動の前に、データ根にしきい値と点検の記録を書いておく。
fn prepare(root: &Path, threshold: Option<(bool, f64, f64)>, rerank6_ms: Option<u32>) {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(1_762_640_000_000)));
    let m = DataRootModels::open(
        root,
        "0.0.6",
        clock.clone(),
        Arc::new(UuidV7Gen::with_seed(clock, 3)),
    )
    .unwrap();
    if let Some((passed, thr, band)) = threshold {
        m.save_threshold(&ThresholdBody {
            reranker_key: rr_key(),
            target: TARGET_CONVERSATION.into(),
            version: 1,
            method: METHOD_BUNDLED.into(),
            cases: evorag_retrieval::calibrate::cases_id("ja"),
            passed,
            threshold: Some(thr),
            band_low: Some(band),
            stats: Default::default(),
        })
        .unwrap();
        // 列挙用のしきい値も済ませておく (v0.6 の根で裏の較正を走らせない。この試験はリランクの点検だけを見る)。
        m.save_threshold(&ThresholdBody {
            reranker_key: rr_key(),
            target: TARGET_UNIT.into(),
            version: 1,
            method: METHOD_BUNDLED.into(),
            cases: evorag_retrieval::enum_calibrate::enum_cases_id("ja"),
            passed: false,
            threshold: None,
            band_low: None,
            stats: Default::default(),
        })
        .unwrap();
    }
    if let Some(ms) = rerank6_ms {
        m.save_probe(&ModelProbeBody {
            role: "rerank".into(),
            model_key: rr_key(),
            build_info: "b1-test".into(),
            rerank6_ms: Some(ms),
            ..ModelProbeBody::default()
        })
        .unwrap();
    }
}

async fn until(rx: &mut UnboundedReceiver<Event>, pred: impl Fn(&Event) -> bool) -> Vec<Event> {
    let mut got = Vec::new();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("timed out waiting for an event")
            .expect("event channel closed");
        let stop = pred(&ev);
        got.push(ev);
        if stop {
            return got;
        }
    }
}

async fn session(core: &Core, rx: &mut UnboundedReceiver<Event>, title: &str) {
    core.command(Command::NewSession {
        title: title.into(),
    });
    until(rx, |e| matches!(e, Event::SessionOpened { .. })).await;
}

async fn say(core: &Core, rx: &mut UnboundedReceiver<Event>, text: &str) -> TurnView {
    core.command(Command::Send {
        text: text.into(),
        long_inputs: Vec::new(),
    });
    let ev = until(rx, |e| matches!(e, Event::ResponseFinished { .. })).await;
    core.settle().await;
    let Some(Event::ResponseFinished { turn, .. }) = ev.last() else {
        panic!()
    };
    turn.clone()
}

fn turn_body(root: &Path, id: Id) -> TurnBody {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(0)));
    let (store, _) = evorag_store::Store::open_with(
        evorag_store::OpenOptions {
            data_root: root.to_path_buf(),
            evorag_version: "0.0.6".into(),
            kinds: evorag_memory::kinds_v05(),
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::with_seed(clock, 1)),
            config_file: None,
        },
        evorag_store::migrate::FormatPlan::v05(),
    )
    .unwrap();
    let rtx = store.read().unwrap();
    match rtx.get(KIND_TURN, id).unwrap() {
        Some(Read::Ok(e)) => e.body_as().unwrap(),
        other => panic!("{other:?}"),
    }
}

/// 縮退の印から `no_unit_index` を除いたもの (単位を導かない根では、問う時点で裏の手順が単位の索引の空の世代を
/// 作り終えたかどうかで付くかが変わる)。
fn degraded(obs: &evorag_memory::TurnObs) -> Vec<&str> {
    obs.degraded
        .iter()
        .map(String::as_str)
        .filter(|d| *d != evorag_memory::DEGRADED_NO_UNIT_INDEX)
        .collect()
}

/// 往復の値 (再生のリランカーと同じ式)。
fn score(user: &str) -> f64 {
    f64::from(toy_rerank(ASK, &exchange_text("ja", user, REPLY)))
}

struct Run {
    plant: Id,
    car: Id,
    answer: TurnBody,
    /// 最後の要求の今の発話 (引用の枠はここに入る)。
    current: String,
}

/// 2 つの以前のセッションを作り、新しいセッションで ASK を送る。
async fn run(dir: &TempDir, rerank: Option<Arc<ReplayClient>>) -> Run {
    let llm = chat(3);
    let (core, mut rx, _) = Core::start(config(dir.path(), rerank), Arc::new(llm.clone()))
        .await
        .unwrap();
    core.settle().await;
    session(&core, &mut rx, "観葉植物").await;
    let plant = say(&core, &mut rx, PLANT).await.reply_to.unwrap();
    session(&core, &mut rx, "車").await;
    let car = say(&core, &mut rx, CAR).await.reply_to.unwrap();
    session(&core, &mut rx, "今日").await;
    let answer = say(&core, &mut rx, ASK).await;
    core.shutdown().await;
    let current = user_side(&llm.requests()[2].messages);
    Run {
        plant,
        car,
        answer: turn_body(dir.path(), answer.id),
        current,
    }
}

/// verifies: AC-FR-402-1 (v0.2: しきい値以上の最上位の 1 往復だけを添える), AC-FR-416-1, AC-FR-412-1 (帯の選び方)
#[tokio::test(flavor = "multi_thread")]
async fn the_top_exchange_above_the_threshold_is_attached_and_the_next_goes_to_the_band() {
    let (sp, sc) = (score(PLANT), score(CAR));
    assert!(sp > sc + 1.0, "{sp} {sc}");
    let dir = TempDir::new("rerank-fire");
    prepare(dir.path(), Some((true, sp - 0.5, sc - 1.0)), None);
    let r = run(&dir, Some(reranker())).await;
    let rec = r.answer.recall.clone().unwrap();
    assert_eq!(rec.decision, RecallDecision::Fire);
    assert_eq!(rec.sources, [2]);
    assert!(r.answer.attached.contains(&r.plant));
    assert!(r.current.contains("モンステラ") && !r.current.contains("オイル"));
    let obs = r.answer.obs.unwrap();
    let ids: Vec<Id> = obs.reranked.iter().map(|x| x.id).collect();
    assert_eq!(ids, [r.plant, r.car]);
    assert!((f64::from(obs.reranked[0].score) - sp).abs() < 1e-6);
    assert_eq!(obs.reranker.as_deref(), Some(rr_key().as_str()));
    assert_eq!(obs.threshold_version, Some(1));
    assert_eq!(obs.band, [r.car]);
    // 単位を導いていない根。単位の索引は、問う前に裏の手順が空の世代を作り終えたかで `no_unit_index` が付くか
    // どうかが変わるので、それを除いて比べる (05 §2.5・§3.5)。
    assert_eq!(degraded(&obs), ["no_embed"]);
    assert_eq!(
        obs.recall_position.as_deref(),
        Some(evorag_memory::RECALL_SEPARATE_MESSAGE)
    );
    // 出典の番号の始まり・履歴の始まり・選んでいた既定 (M2.1 から)。
    assert_eq!(obs.source_base, Some(1));
    assert!(obs.history_from.is_some());
    assert_eq!(obs.answer.get("language").map(String::as_str), Some("auto"));
}

/// verifies: AC-FR-402-4 (添える往復が無ければ引用を付けず Abstain), AC-FR-412-1 (しきい値の少し下は帯)
#[tokio::test(flavor = "multi_thread")]
async fn below_the_threshold_nothing_is_attached_and_the_band_is_recorded() {
    let (sp, sc) = (score(PLANT), score(CAR));
    let dir = TempDir::new("rerank-abstain");
    prepare(dir.path(), Some((true, sp + 1.0, sc - 1.0)), None);
    let r = run(&dir, Some(reranker())).await;
    assert_eq!(r.answer.recall.unwrap().decision, RecallDecision::Abstain);
    assert!(r.answer.attached.is_empty());
    assert!(!r.current.contains("<<引用-"));
    let obs = r.answer.obs.unwrap();
    assert_eq!(obs.band, [r.plant, r.car]);
    assert_eq!(obs.recall_position, None);
}

/// verifies: AC-FR-413-1 (しきい値が無い・較正に落ちたリランカーでは添えず、上位を帯にだけ出す)
#[tokio::test(flavor = "multi_thread")]
async fn without_a_passed_threshold_the_top_exchanges_only_go_to_the_band() {
    for (name, threshold) in [
        ("rerank-none", None),
        ("rerank-failed", Some((false, -100.0, -200.0))),
    ] {
        let dir = TempDir::new(name);
        prepare(dir.path(), threshold, None);
        let r = run(&dir, Some(reranker())).await;
        assert_eq!(
            r.answer.recall.unwrap().decision,
            RecallDecision::Abstain,
            "{name}"
        );
        let obs = r.answer.obs.unwrap();
        assert_eq!(obs.band, [r.plant, r.car], "{name}");
        assert_eq!(degraded(&obs), ["no_embed", "no_threshold"], "{name}");
        assert_eq!(obs.threshold_version, None);
    }
}

/// verifies: AC-FR-402-1 (縮退: リランカーが無い・遅いときは v0.1 の語彙の規則)
#[tokio::test(flavor = "multi_thread")]
async fn without_a_usable_reranker_the_lexical_rule_is_used() {
    let dir = TempDir::new("rerank-missing");
    let r = run(&dir, None).await;
    assert_eq!(r.answer.recall.unwrap().decision, RecallDecision::Fire);
    let obs = r.answer.obs.unwrap();
    assert_eq!(obs.degraded, ["no_embed", "no_rerank"]);
    assert!(obs.reranked.is_empty() && obs.band.is_empty());

    // 点検で往復 6 件に 5 秒かかったリランカーは、3 往復でも締切に収まらないので使わない。
    let dir = TempDir::new("rerank-slow");
    prepare(dir.path(), Some((true, -100.0, -200.0)), Some(5000));
    let rr = reranker();
    let r = run(&dir, Some(rr.clone())).await;
    let obs = r.answer.obs.unwrap();
    assert_eq!(obs.degraded, ["no_embed", "rerank_slow"]);
    assert_eq!(rr.aux_calls().1, 0);
}

/// 今の発話の側 (v0.4 から、引用の枠は発話の直前の別のメッセージ、05 §4.1)。枠があれば、枠と発話をつなぐ。
fn user_side(messages: &[evorag_llm::ChatMessage]) -> String {
    let n = messages.len();
    if n >= 2
        && messages[n - 2].role == evorag_llm::Role::User
        && messages[n - 2].content.starts_with("<<引用-")
    {
        format!("{}{}", messages[n - 2].content, messages[n - 1].content)
    } else {
        messages[n - 1].content.clone()
    }
}

// ---------------------------------------------------------------------------------------------------------------
// 速さの値を測り直す条件 (06 §3.3、OQ-57 の 7)
// ---------------------------------------------------------------------------------------------------------------

/// 応答のモデルの model_key (`chat` の再生のサーバ)。
fn chat_key() -> String {
    let meta = evorag_llm::ModelMeta {
        n_params: Some(1),
        size: Some(2),
        n_vocab: Some(3),
        n_ctx_train: None,
    };
    evorag_llm::model_key("/m/chat.gguf", &meta, "test")
}

/// 起動の前に、応答のモデルの点検の結果を書いておく (起動の後の点検が chat を点検しないように)。
fn prepare_chat_probe(root: &Path) {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(1_762_640_000_000)));
    let m = DataRootModels::open(
        root,
        "0.0.6",
        clock.clone(),
        Arc::new(UuidV7Gen::with_seed(clock, 4)),
    )
    .unwrap();
    m.save_probe(&ModelProbeBody {
        role: "chat".into(),
        model_key: chat_key(),
        build_info: "b1-test".into(),
        structured_ok: Some(true),
        thinking_off: Some(true),
        ..ModelProbeBody::default()
    })
    .unwrap();
}

/// 起動の後の点検を流す構成。
fn probing_config(root: &Path, rerank: Arc<dyn LlmClient>) -> CoreConfig {
    let mut cfg = config(root, None);
    cfg.rerank = Some(rerank);
    cfg.probe_models = true;
    cfg
}

/// リランクに `delay` かかるリランカー (GPU から CPU へ移したときのように、点検で測る時間が締切を超える)。
struct SlowRerank(Arc<ReplayClient>, Duration);

impl LlmClient for SlowRerank {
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
            tokio::time::sleep(self.1).await;
            self.0.rerank(query, documents).await
        })
    }
}

/// 点検で速さで使えない (`rerank_slow`) と記録したリランカーは、起動の後の点検で 1 度だけ測り直し、締切に収まれば
/// そのプロセスの次の要求からリランクに使う (GPU に移した後も古い遅さの記録で使わないままにしない)。
///
/// verifies: AC-FR-514-1 (06 §3.3 の例外: 速さで使えない結果は起動のたびに 1 度測り直す), 06 §3.3 (速さの値を測り直す条件: 測り直して締切に収まれば、そのプロセスの次の要求から使う), AC-FR-402-1
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_reranker_is_measured_again_at_startup_and_used_once_fast() {
    let (sp, sc) = (score(PLANT), score(CAR));
    let dir = TempDir::new("rerank-slow-remeasured");
    prepare(dir.path(), Some((true, sp - 0.5, sc - 1.0)), Some(5000));
    prepare_chat_probe(dir.path());
    let rr = reranker();
    let llm = chat(3);
    let (core, mut rx, _) = Core::start(
        probing_config(dir.path(), rr.clone()),
        Arc::new(llm.clone()),
    )
    .await
    .unwrap();
    core.settle().await;
    core.settle_probe().await;
    // 点検は 2 回呼ぶ (往復 6 件と、列挙の時間の 40 件)。
    assert_eq!(rr.aux_calls().1, 2, "measured again once");
    let p = core.probe_result("rerank").expect("the new result");
    assert!(p.rerank6_ms.is_some_and(|ms| ms < 400), "{p:?}");
    // 同じプロセスの次の要求から使う。
    session(&core, &mut rx, "観葉植物").await;
    let plant = say(&core, &mut rx, PLANT).await.reply_to.unwrap();
    session(&core, &mut rx, "車").await;
    say(&core, &mut rx, CAR).await;
    session(&core, &mut rx, "今日").await;
    let answer = say(&core, &mut rx, ASK).await;
    core.shutdown().await;
    let body = turn_body(dir.path(), answer.id);
    assert!(body.attached.contains(&plant));
    let obs = body.obs.unwrap();
    assert_eq!(obs.degraded, ["no_embed"]);
    assert_eq!(obs.reranker.as_deref(), Some(rr_key().as_str()));
}

/// 測り直しても遅いままなら、そのプロセスでは測り直さない (起動のたびに 1 度だけ)。次の起動では、もう 1 度測り直す。
/// 速い記録は、起動のたびには測り直さない (遅くなったときは応答の経路の締切が要求ごとに縮退させる)。
///
/// verifies: AC-FR-514-1 (点検は起動のたびには流れない。例外の速さで使えない結果は起動のたびに 1 度), 06 §3.3 (速さの値を測り直す条件: 速い記録のまま遅くなったときは測り直さない)
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_result_is_measured_once_per_startup_and_a_fast_one_is_kept() {
    let dir = TempDir::new("rerank-slow-once");
    prepare(dir.path(), Some((true, -100.0, -200.0)), Some(5000));
    prepare_chat_probe(dir.path());
    for round in 0..2 {
        let rr = reranker();
        let slow = Arc::new(SlowRerank(rr.clone(), Duration::from_millis(1_000)));
        let (core, _rx, _) = Core::start(probing_config(dir.path(), slow), Arc::new(chat(0)))
            .await
            .unwrap();
        core.settle().await;
        core.settle_probe().await;
        // 点検は 2 回呼ぶ (往復 6 件と、列挙の時間の 40 件)。
        assert_eq!(rr.aux_calls().1, 2, "round {round}: measured again once");
        let p = core.probe_result("rerank").expect("a result");
        assert!(
            p.rerank6_ms.is_some_and(|ms| ms >= 1_000),
            "still slow: {p:?}"
        );
        // 待たせている手順を解き、裏の処理を何回か見直させても、もう測らない。
        core.retry_background_now();
        tokio::time::sleep(Duration::from_secs(3)).await;
        core.settle_probe().await;
        assert_eq!(
            rr.aux_calls().1,
            2,
            "round {round}: not again in the process"
        );
        core.shutdown().await;
    }

    // 速い記録は、起動のたびには測り直さない。
    let dir = TempDir::new("rerank-fast-kept");
    prepare(dir.path(), Some((true, -100.0, -200.0)), Some(120));
    prepare_chat_probe(dir.path());
    let rr = reranker();
    let slow = Arc::new(SlowRerank(rr.clone(), Duration::from_millis(1_000)));
    let (core, _rx, _) = Core::start(probing_config(dir.path(), slow), Arc::new(chat(0)))
        .await
        .unwrap();
    core.settle().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    core.settle_probe().await;
    assert_eq!(rr.aux_calls().1, 0, "a fast result is not measured again");
    assert_eq!(
        core.probe_result("rerank").and_then(|p| p.rerank6_ms),
        Some(120)
    );
    core.shutdown().await;
}
