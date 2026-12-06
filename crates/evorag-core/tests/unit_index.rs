//! 単位の索引 (05 §2.5) と、単位の索引から候補を集める想起 (05 §3.2・§3.3・§3.6、v0.6 の根)。llama-server は記録の
//! 再生で置き換える (09 §3.3)。再生のリランカーは、共通の文字の数 − 10 を値にする。
//!
//! 会話と点検の結果としきい値は、コアを起動する前に v0.6 の根へ直接書いておく。応答の要求は、裏の処理を止めた
//! (`hold`) まま送り、台帳と導出は止めを解いてから進める (再生の答えの順を決めるため)。会話の文と値は架空のもの。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use evorag_core::{Core, CoreConfig, MemoryConfig, PromptLanguage};
use evorag_llm::replay::ReplayClient;
use evorag_llm::{Generation, LlmClient};
use evorag_memory::{
    AssistantTurn, DirectiveBody, DirectiveOp, KIND_SESSION, KIND_TURN, KIND_UNIT, METHOD_BUNDLED,
    ModelProbeBody, TARGET_CONVERSATION, ThresholdBody, TurnBody, TurnObs, TurnState, UnitBody,
    Writes,
};
use evorag_store::testutil::TempDir;
use evorag_store::{
    Envelope, OpenOptions, Read, Store, WriteOp, WriteRequest, Writer, WriterHandle,
};
use evorag_types::api::{Command, Event, PrivateScope, UnitAspect, UnitRef, UnitRow};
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

fn rr_key() -> String {
    let meta = evorag_llm::ModelMeta {
        n_params: Some(5),
        size: Some(6),
        n_vocab: Some(7),
        n_ctx_train: None,
    };
    evorag_llm::model_key("/m/rr.gguf", &meta, "rr")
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

/// 生成を終えた答え。
fn out(text: &str) -> String {
    format!(
        r#"{{"events": [{{"delta": {}}}, {{"done": {{"prompt_tokens": 120, "completion_tokens": 30}}}}]}}"#,
        serde_json::to_string(text).expect("a string")
    )
}

/// `world` の単位の候補 1 つ (wire の形)。
fn unit(s: u32, a: &str, v: &str) -> String {
    format!(
        r#"{{"s": {s}, "l": "world", "e": "self", "a": "{a}", "v": "{v}", "m": "fact", "tn": "current", "old": "", "when": ""}}"#
    )
}

/// entity `e` の `world` の単位の候補 1 つ。
fn unit_of(s: u32, e: &str, a: &str, v: &str) -> String {
    format!(
        r#"{{"s": {s}, "l": "world", "e": "{e}", "a": "{a}", "v": "{v}", "m": "fact", "tn": "current", "old": "", "when": ""}}"#
    )
}

/// 出来事 (`episode`) の単位の候補 1 つ。
fn episode(s: u32, a: &str, v: &str, when: &str) -> String {
    format!(
        r#"{{"s": {s}, "l": "episode", "e": "self", "a": "{a}", "v": "{v}", "m": "fact", "tn": "past", "old": "", "when": "{when}"}}"#
    )
}

/// B2 の出力 (区切りの鍵は出さない)。
fn units_only(units: &[String]) -> String {
    out(&format!(
        r#"{{"keys": [], "units": [{}], "corrections": []}}"#,
        units.join(", ")
    ))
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

    /// 自分の属性 `aspect` の値 `value` の private の指示 (後継まで効く)。
    fn private(&self, aspect: &str, value: &str) {
        self.private_of("self", aspect, value);
    }

    /// entity `entity` の属性 `aspect` の値 `value` の private の指示。
    fn private_of(&self, entity: &str, aspect: &str, value: &str) {
        let key = evorag_core::forget_key::ensure(&self.store, Some(&self.handle)).expect("a key");
        let mut d = DirectiveBody::new(DirectiveOp::Private);
        d.entity = Some(entity.into());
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

fn config(root: &Path, at: i64, rerank: bool) -> CoreConfig {
    config_with(root, at, rerank, None)
}

/// 埋め込みのモデル `embed` を繋ぐ構成。
fn config_with(root: &Path, at: i64, rerank: bool, embed: Option<Arc<ReplayClient>>) -> CoreConfig {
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
        embed: embed.map(|e| e as Arc<dyn LlmClient>),
        rerank: rerank.then(|| reranker() as Arc<dyn LlmClient>),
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
async fn start(
    root: &Path,
    at: i64,
    llm: &ReplayClient,
    rerank: bool,
) -> (Core, UnboundedReceiver<Event>) {
    let (core, rx, _) = Core::start(config(root, at, rerank), Arc::new(llm.clone()))
        .await
        .expect("start");
    core.hold(true);
    (core, rx)
}

/// 埋め込みのモデルを繋いで、裏の処理を止めて起動する。
async fn start_embedded(
    root: &Path,
    at: i64,
    llm: &ReplayClient,
    embed: Arc<ReplayClient>,
) -> (Core, UnboundedReceiver<Event>) {
    let (core, rx, _) = Core::start(
        config_with(root, at, true, Some(embed)),
        Arc::new(llm.clone()),
    )
    .await
    .expect("start");
    core.hold(true);
    (core, rx)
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

/// 単位の索引の埋め込みの記録が指す単位。
fn unit_index_embedding_targets(core: &Core) -> BTreeSet<Id> {
    core.records(evorag_memory::KIND_EMBEDDING)
        .into_iter()
        .filter_map(|e| e.body_as::<evorag_memory::EmbeddingBody>().ok())
        .filter(|b| b.unit == evorag_memory::UNIT_UNIT_INDEX)
        .map(|b| b.target)
        .collect()
}

/// 単位の表から、属性 `aspect` の値の行を引く。
async fn row_of(core: &Core, rx: &mut UnboundedReceiver<Event>, aspect: &str) -> UnitRef {
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } = until(rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    value_row(&list, aspect)
}

/// 止めを解き、台帳・導出・鍵・索引の手順が終わるまで待ってから、また止める。
async fn run_background(core: &Core) {
    core.hold(false);
    core.settle().await;
    core.settle_background().await;
    core.hold(true);
}

/// 裏の処理を止めたまま発話し、応答を待つ。応答のターンの観測値を返す。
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

/// 単位の ID (値 `value` の単位)。
fn unit_id(core: &Core, value: &str) -> Id {
    core.records(KIND_UNIT)
        .into_iter()
        .find(|e| e.body_as::<UnitBody>().is_ok_and(|b| b.value == value))
        .map(|e| e.id)
        .unwrap_or_else(|| panic!("a unit of {value}"))
}

fn unit_dir(root: &Path) -> PathBuf {
    root.join("index").join("memory").join("unit")
}

/// 単位の索引のフォルダのどのファイルにも、`text` の UTF-8 のバイト列が無い。
fn not_on_disk(root: &Path, text: &str) -> bool {
    let needle = text.as_bytes();
    let mut stack = vec![unit_dir(root)];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(b) = std::fs::read(&p)
                && b.windows(needle.len()).any(|w| w == needle)
            {
                return false;
            }
        }
    }
    true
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

const SHOP: &str = "よく行く店は喫茶ミモザです。";
const BBQ: &str = "昨日、海辺の公園でバーベキューをしました。";

/// 自由記述の属性と出来事の単位が単位の索引に入り、問いで当たった単位の根拠の往復が、別の並びとして候補に入る。
/// 当たった単位と順位・時間・版が観測値に残る。導き終える前 (世代が無い) は `no_unit_index` で、単位の索引を
/// 使わない。起動し直しても、導出の指紋が同じなら作り直さない。
///
/// verifies: AC-FR-320-1 (自由記述の属性と出来事を単位の索引で引く), 05 §2.5 (入れる単位・作り直しと入れ替え・作りの
/// 細目), 05 §3.2 (単位の索引の候補), 05 §3.3 (v0.6 で足す並び), 05 §3.5 (`no_unit_index`), 05 §3.6 (v0.6 の観測値の `units`・`candidates` の `unit_lex`・`timing`・`versions`)
#[tokio::test(flavor = "multi_thread")]
async fn free_and_episode_units_are_indexed_and_found() {
    let dir = TempDir::new("unit-index-basic");
    let root = dir.path().to_path_buf();
    let shop_turn = {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.ready();
        let s = seed.session("週末");
        let t = seed.pair(s, SHOP, "落ち着く店ですね。");
        seed.pair(s, BBQ, "楽しそうですね。");
        t
    };
    let llm = chat(&[
        units_only(&[
            unit(1, "よく行く店", "喫茶ミモザ"),
            episode(2, "したこと", "バーベキュー", "昨日"),
        ]),
        out("喫茶ミモザですね"),
    ]);
    let (core, mut rx) = start(&root, NOW, &llm, true).await;
    run_background(&core).await;
    let shop = unit_id(&core, "喫茶ミモザ");
    let bbq = unit_id(&core, "バーベキュー");
    assert_eq!(
        core.unit_index_units(),
        Some(BTreeSet::from([shop, bbq])),
        "a free attribute and an episode"
    );
    assert_eq!(core.ledger_stats().unit_index_built, 1);

    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, "喫茶ミモザの話を覚えてる？").await;
    core.shutdown().await;
    assert!(
        !obs.degraded.iter().any(|d| d == "no_unit_index"),
        "{obs:?}"
    );
    assert_eq!(
        obs.units.first().map(|u| (u.id, u.lex)),
        Some((shop, Some(1)))
    );
    assert!(
        obs.candidates
            .iter()
            .any(|c| c.id == shop_turn && c.unit_lex == Some(1)),
        "{obs:?}"
    );
    assert_eq!(
        obs.versions.get("unit_index").map(String::as_str),
        Some("1")
    );
    let timing = obs.timing.expect("timing");
    assert!(timing.collect.is_some() && timing.prepare.is_some() && timing.pack.is_some());
    assert!(timing.rerank.is_some());

    // 起動し直しても、導出の指紋が同じなら単位を読まずに今の世代を使う。
    let (core, _rx) = start(&root, NOW + MIN, &chat(&[]), true).await;
    run_background(&core).await;
    let again = (core.unit_index_units(), core.ledger_stats());
    core.shutdown().await;
    assert_eq!(again.0, Some(BTreeSet::from([shop, bbq])));
    assert_eq!(again.1.unit_index_built, 0, "{:?}", again.1);

    // 指示を足して、導き直す前に起動する: 導出が今の入力で済んでいないので、世代を外し、想起は単位の索引を使わない。
    {
        let seed = Seed::open(&root, NOW + 2 * MIN, 7);
        seed.private("residence", "札幌");
    }
    let (core, mut rx) = start(&root, NOW + 3 * MIN, &chat(&[out("はい")]), true).await;
    core.settle().await;
    new_session(&core, &mut rx).await;
    let closed = ask(&core, &mut rx, "喫茶ミモザの話を覚えてる？").await;
    let units = core.unit_index_units();
    core.shutdown().await;
    assert_eq!(units, None, "withdrawn");
    assert!(not_on_disk(&root, "喫茶"));
    assert!(
        closed.degraded.iter().any(|d| d == "no_unit_index"),
        "{closed:?}"
    );
    assert!(closed.units.is_empty());
}

/// 自由記述の属性と出来事の単位にだけある語 (発話と応答の本文に無い属性の名前) で問うと、その単位の根拠の往復が、
/// 単位の索引の並びから候補に入る (会話の本文の語彙の並びには無い)。`self` でない entity の単位も単位の索引に入って
/// 引ける。その単位を private にすると、候補にも当たった単位にも入らない。
///
/// verifies: AC-FR-423-1, AC-FR-320-1 (自由記述の属性・出来事・`self` でない entity の単位を単位の索引で引く),
/// 05 §3.2 (単位の索引の候補)
#[tokio::test(flavor = "multi_thread")]
async fn a_word_only_in_a_unit_brings_its_exchange_until_the_unit_is_private() {
    const CAFE: &str = "週末はいつも喫茶ミモザで過ごします。";
    const TRIP: &str = "先月、家族で湖へ出かけました。";
    const UNCLE: &str = "叔父は函館に住んでいます。";
    // 「行きつけの店」と「紅葉狩り」は、会話の本文に無く、単位の属性の名前にだけある。
    const QUERY: &str = "行きつけの店と紅葉狩りについて覚えてる？";
    let dir = TempDir::new("unit-index-only-in-unit");
    let root = dir.path().to_path_buf();
    let (cafe_turn, trip_turn, uncle_turn) = {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.ready();
        let s = seed.session("近況");
        (
            seed.pair(s, CAFE, "いいですね。"),
            seed.pair(s, TRIP, "楽しそうですね。"),
            seed.pair(s, UNCLE, "いい街ですね。"),
        )
    };
    let llm = chat(&[
        units_only(&[
            unit(1, "行きつけの店", "喫茶ミモザ"),
            episode(2, "紅葉狩り", "湖", "先月"),
            unit_of(3, "叔父", "residence", "函館"),
        ]),
        out("はい"),
        out("はい"),
        out("はい"),
    ]);
    let (core, mut rx) = start(&root, NOW, &llm, true).await;
    run_background(&core).await;
    let cafe = unit_id(&core, "喫茶ミモザ");
    let trip = unit_id(&core, "湖");
    let uncle = unit_id(&core, "函館");
    assert_eq!(
        core.unit_index_units(),
        Some(BTreeSet::from([cafe, trip, uncle])),
        "a free attribute, an episode and another entity's unit"
    );

    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, QUERY).await;
    for (turn, u) in [(cafe_turn, cafe), (trip_turn, trip)] {
        let c = obs
            .candidates
            .iter()
            .find(|c| c.id == turn)
            .unwrap_or_else(|| panic!("the exchange of {u} is a candidate: {obs:?}"));
        assert!(c.unit_lex.is_some() && c.lex.is_none(), "{c:?}");
        assert!(obs.units.iter().any(|h| h.id == u), "{obs:?}");
    }
    let obs = ask(&core, &mut rx, "叔父の話を覚えてる？").await;
    assert!(
        obs.units.iter().any(|h| h.id == uncle && h.lex.is_some()),
        "{obs:?}"
    );
    assert!(
        obs.candidates
            .iter()
            .any(|c| c.id == uncle_turn && c.unit_lex.is_some()),
        "{obs:?}"
    );

    // 2 つの単位を private にすると、同じ問いで候補に入らない。
    for aspect in ["行きつけの店", "紅葉狩り"] {
        core.command(Command::ShowUnits);
        let Event::UnitsInfo { list } =
            until(&mut rx, |e| matches!(e, Event::UnitsInfo { .. })).await
        else {
            unreachable!()
        };
        core.command(Command::SetUnitPrivate {
            target: value_row(&list, aspect),
            scope: PrivateScope::ValueOnly,
        });
        let ev = until(&mut rx, |e| {
            matches!(e, Event::UnitsUpdated { .. } | Event::UnitOpRejected { .. })
        })
        .await;
        assert!(matches!(ev, Event::UnitsUpdated { .. }), "{ev:?}");
        core.settle().await;
    }
    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, QUERY).await;
    core.shutdown().await;
    assert!(
        obs.candidates
            .iter()
            .all(|c| c.id != cafe_turn && c.id != trip_turn),
        "{obs:?}"
    );
    assert!(
        obs.units.iter().all(|h| h.id != cafe && h.id != trip),
        "{obs:?}"
    );
}

/// private の単位は、単位の索引にも、索引のファイルにも、観測値にも入らない。リランカーの無い構成では、単位の索引を
/// 使わず縮退の理由も足さない (v0.5 と同じ経路)。
///
/// verifies: AC-FR-320-1 (private の単位は単位の索引で引けない), 05 §2.5 (入れる単位・private), 05 §3.5 (リランクの
/// 無い縮退での扱い), 05 §3.6 (private で除いた単位)
#[tokio::test(flavor = "multi_thread")]
async fn private_units_stay_out_of_the_index_and_the_observations() {
    let dir = TempDir::new("unit-index-private");
    let root = dir.path().to_path_buf();
    {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.ready();
        seed.private("residence", "京都");
        let s = seed.session("暮らし");
        seed.pair(s, "私は京都に住んでいます。", "いい街ですね。");
        seed.pair(s, SHOP, "落ち着く店ですね。");
    }
    let llm = chat(&[
        units_only(&[
            unit(1, "residence", "京都"),
            unit(2, "よく行く店", "喫茶ミモザ"),
        ]),
        out("はい"),
        out("はい"),
    ]);
    let (core, mut rx) = start(&root, NOW, &llm, true).await;
    run_background(&core).await;
    let kyoto = unit_id(&core, "京都");
    let shop = unit_id(&core, "喫茶ミモザ");
    assert_eq!(core.unit_index_units(), Some(BTreeSet::from([shop])));
    assert!(not_on_disk(&root, "京都"));
    assert!(!not_on_disk(&root, "喫茶"), "the public unit is on disk");
    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, "京都に住んでいる話と喫茶ミモザの話").await;
    core.shutdown().await;
    assert!(obs.units.iter().all(|u| u.id != kyoto), "{obs:?}");
    assert!(obs.units.iter().any(|u| u.id == shop), "{obs:?}");
    assert!(
        !serde_json::to_string(&obs)
            .expect("json")
            .contains(&kyoto.to_string())
    );

    // リランカーの無い構成: 単位の索引を使わず、縮退の理由も足さない。
    let (core, mut rx) = start(&root, NOW + MIN, &chat(&[out("はい")]), false).await;
    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, "喫茶ミモザの話").await;
    core.shutdown().await;
    assert!(obs.units.is_empty(), "{obs:?}");
    assert!(
        !obs.degraded.iter().any(|d| d == "no_unit_index"),
        "{obs:?}"
    );
}

/// private の操作・忘れる・セッションの削除が、単位の索引に届く。private は操作の中で作り直し、忘れるとセッションの
/// 削除は、知らせる前に単位を除いた世代に入れ替えるか、導き直すまで使わない。導き直した後は、残った単位だけの世代に
/// なり、消した値の語は索引のファイルに残らない。
///
/// verifies: 05 §2.5 (忘れる・private・削除、作りの細目の「忘れる・削除の後」), 04 §7.1
#[tokio::test(flavor = "multi_thread")]
async fn private_forget_and_deletion_reach_the_unit_index() {
    let dir = TempDir::new("unit-index-governance");
    let root = dir.path().to_path_buf();
    let third = {
        let seed = Seed::open(&root, NOW - 90 * MIN, 1);
        seed.ready();
        let a = seed.session("住まい");
        seed.pair(a, "私は京都に住んでいます。", "いい街ですね。");
        seed.clock.advance(20 * MIN);
        let b = seed.session("趣味");
        seed.pair(b, "週末は将棋を指します。", "奥が深いですね。");
        seed.clock.advance(20 * MIN);
        let c = seed.session("店");
        seed.pair(c, SHOP, "落ち着く店ですね。");
        c
    };
    let llm = chat(&[
        units_only(&[unit(1, "residence", "京都")]),
        units_only(&[unit(1, "hobby", "将棋")]),
        units_only(&[unit(1, "よく行く店", "喫茶ミモザ")]),
    ]);
    let (core, mut rx) = start(&root, NOW, &llm, true).await;
    run_background(&core).await;
    let kyoto = unit_id(&core, "京都");
    let shogi = unit_id(&core, "将棋");
    let shop = unit_id(&core, "喫茶ミモザ");
    assert_eq!(
        core.unit_index_units(),
        Some(BTreeSet::from([kyoto, shogi, shop]))
    );

    // private: 操作の中で導き直して作り直す (裏の処理は止めたまま)。
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } = until(&mut rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    core.command(Command::SetUnitPrivate {
        target: value_row(&list, "residence"),
        scope: PrivateScope::Successors,
    });
    until(&mut rx, |e| matches!(e, Event::UnitsUpdated { .. })).await;
    core.settle().await;
    assert_eq!(
        core.unit_index_units(),
        Some(BTreeSet::from([shogi, shop])),
        "private reaches the index in the operation"
    );
    assert!(not_on_disk(&root, "京都"));

    // 忘れる: 知らせる前に、単位を除いた世代に入れ替える。
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } = until(&mut rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    let target = value_row(&list, "hobby");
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
    assert!(
        core.unit_index_units().is_none_or(|u| !u.contains(&shogi)),
        "the forgotten unit is out before the notice"
    );
    assert!(not_on_disk(&root, "将棋"));

    // セッションの削除: 導き直した後は、残った単位だけの世代になる。
    core.command(Command::OpenSession { id: third });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.command(Command::DeleteSession);
    until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    core.settle().await;
    run_background(&core).await;
    let after = core.unit_index_units();
    core.shutdown().await;
    assert_eq!(
        after,
        Some(BTreeSet::new()),
        "only the private unit was left, and it is out"
    );
    assert!(not_on_disk(&root, "喫茶"));
    assert!(not_on_disk(&root, "将棋"));
    assert!(not_on_disk(&root, "京都"));
}

/// 発話 `text` への応答の要求の、システムプロンプトでない本文。
fn answer_text(llm: &ReplayClient, text: &str) -> String {
    let found: Vec<evorag_llm::ChatRequest> = llm
        .requests()
        .into_iter()
        .filter(|r| r.messages.last().is_some_and(|m| m.content.ends_with(text)))
        .collect();
    assert_eq!(found.len(), 1, "one answer request for {text}");
    found[0]
        .messages
        .iter()
        .filter(|m| m.role != evorag_llm::Role::System)
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// 当たった単位の根拠の文を窓の中心にし、窓の見出しに根拠の日付を付ける。決め方と単位と日付の有無が観測値に残る。
///
/// verifies: AC-FR-424-2 (`stated` の単位の窓の日付), 05 §3.8 (2 の単位の根拠の文・7 の窓の日付), 05 §3.6 (`packed` の
/// `center`・`unit`・`when`)
#[tokio::test(flavor = "multi_thread")]
async fn the_window_is_centred_on_the_anchor_and_dated() {
    const ASKED: &str = "2026年3月14日に海辺の公園でバーベキューをしました。";
    const QUERY: &str = "海辺の公園でバーベキューをした日はいつ？";
    let dir = TempDir::new("unit-index-window");
    let root = dir.path().to_path_buf();
    let asked = {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.ready();
        let s = seed.session("週末");
        seed.pair(s, ASKED, "楽しそうですね。")
    };
    let llm = chat(&[
        units_only(&[episode(1, "したこと", "バーベキュー", "2026年3月14日")]),
        out("3月14日です"),
    ]);
    let (core, mut rx) = start(&root, NOW, &llm, true).await;
    run_background(&core).await;
    let bbq = unit_id(&core, "バーベキュー");
    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, QUERY).await;
    core.shutdown().await;
    let packed = obs.packed.expect("packed windows");
    let w = packed
        .windows
        .iter()
        .find(|w| w.turn == asked)
        .expect("the utterance is quoted");
    assert_eq!(w.center.as_deref(), Some("unit"), "{packed:?}");
    assert_eq!(w.unit, Some(bbq));
    assert_eq!(w.when, Some(true));
    let reply = packed
        .windows
        .iter()
        .find(|w| w.turn != asked)
        .expect("the reply is quoted");
    assert_ne!(reply.center.as_deref(), Some("unit"));
    assert_eq!(reply.unit, None);
    let sent = answer_text(&llm, QUERY);
    assert!(sent.contains("[日付: 2026-03-14]"), "{sent}");
}

/// 単位の根拠の文が、長い利用者の発話の 600 文字目より後にあっても、添えた窓がその文を含む (窓の中心を根拠の文にする)。
/// 発話の頭は窓に入らない (頭から切った窓では届かない位置であることを確かめる)。問いは単位の属性 (発話に無い語) に
/// だけ当たり、発話のどの文とも語が重ならないので、窓が根拠の文に届くのは、問いに当たった文ではなく単位の根拠による。
///
/// verifies: AC-FR-424-1, 05 §3.8 (2 の単位の根拠の文)
#[tokio::test(flavor = "multi_thread")]
async fn a_window_reaches_an_anchor_after_the_600th_character() {
    const ANCHOR: &str = "2026年3月14日に海辺の公園でバーベキューをしました。";
    // 単位の属性 (`週末の行事`) にだけある語で問う。
    const QUERY: &str = "週末の行事は？";
    // 頭の雑談は、長い文 3 つで 600 文字を超える (再生のサーバは文字の数をトークンの数とするので、区切りの呼び出しの
    // 予算に収まる長さにする。予算を超えた後ろの文は呼び出しに入らない、04 §5.2.1)。
    let filler: String = (1..=3)
        .map(|n| {
            format!(
                "Part {n} was small talk{}. ",
                " and more small talk".repeat(9)
            )
        })
        .collect();
    assert!(filler.chars().count() > 600, "{}", filler.chars().count());
    let long = format!("{filler}{ANCHOR}");
    let dir = TempDir::new("unit-index-long");
    let root = dir.path().to_path_buf();
    let asked = {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.ready();
        let s = seed.session("長い話");
        seed.pair(s, &long, "楽しそうですね。")
    };
    let llm = chat(&[
        units_only(&[episode(4, "週末の行事", "バーベキュー", "2026年3月14日")]),
        out("3月14日です"),
    ]);
    let (core, mut rx) = start(&root, NOW, &llm, true).await;
    run_background(&core).await;
    let bbq = unit_id(&core, "バーベキュー");
    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, QUERY).await;
    core.shutdown().await;
    let packed = obs.packed.expect("packed windows");
    let w = packed
        .windows
        .iter()
        .find(|w| w.turn == asked)
        .unwrap_or_else(|| panic!("the utterance is quoted: {packed:?}"));
    assert_eq!(w.center.as_deref(), Some("unit"), "{packed:?}");
    assert_eq!(w.unit, Some(bbq));
    let at = u32::try_from(long.find(ANCHOR).expect("the anchor")).expect("small");
    let end = at + u32::try_from(ANCHOR.len()).expect("small");
    assert!(w.start <= at && end <= w.end, "{w:?} for {at}..{end}");
    let sent = answer_text(&llm, QUERY);
    assert!(sent.contains(ANCHOR), "{sent}");
    assert!(
        !sent.contains("Part 1 was"),
        "the head of the utterance is not in the window: {sent}"
    );
}

/// 問いの分析の足し: 問いに単位の entity の名前があれば `named`、無く主語を明示する語があれば `self`。private の単位の
/// entity は使わない。日付の表現は `{from, to}` に解いて残す。entity の名前は観測値に書かない。
///
/// verifies: 05 §3.1 (6 の日付の範囲・entity), 05 §3.6 (`query` の `date_range`・`entity`)
#[tokio::test(flavor = "multi_thread")]
async fn the_query_analysis_records_the_entity_and_the_date_range() {
    let dir = TempDir::new("unit-index-query");
    let root = dir.path().to_path_buf();
    {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.ready();
        seed.private_of("叔父", "residence", "函館");
        let s = seed.session("家族");
        seed.pair(s, "田中さんはひまわりが好きです。", "素敵ですね。");
        seed.pair(s, "叔父は函館に住んでいます。", "いい街ですね。");
    }
    let llm = chat(&[
        units_only(&[
            unit_of(1, "田中さん", "好きな花", "ひまわり"),
            unit_of(2, "叔父", "residence", "函館"),
        ]),
        out("はい"),
        out("はい"),
        out("はい"),
    ]);
    let (core, mut rx) = start(&root, NOW, &llm, true).await;
    run_background(&core).await;
    new_session(&core, &mut rx).await;
    let named = ask(
        &core,
        &mut rx,
        "田中さんの好きな花は？2026年3月14日に聞いた",
    )
    .await;
    let private = ask(&core, &mut rx, "叔父の住まいはどこ？").await;
    let user = ask(&core, &mut rx, "私は何の花が好きだっけ？").await;
    core.shutdown().await;

    let q = named.query.clone().expect("query");
    assert_eq!(q.entity.as_deref(), Some("named"), "{q:?}");
    assert_eq!(
        q.date_range
            .as_ref()
            .map(|d| (d.from.as_str(), d.to.as_str())),
        Some(("2026-03-14", "2026-03-14"))
    );
    assert!(
        !serde_json::to_string(&q).expect("json").contains("田中"),
        "the name is not written"
    );
    let q = private.query.expect("query");
    assert_eq!(q.entity, None, "a private unit lends no entity: {q:?}");
    assert_eq!(q.date_range, None);
    let q = user.query.expect("query");
    assert_eq!(q.entity.as_deref(), Some("self"), "{q:?}");
}

/// 単位の索引のベクトル: 裏の埋め込みの手順が private でない単位だけを埋め込み、作り直しが世代に写す。問いの埋め込み
/// で引いた単位の並び (`unit_vec`) が候補に入る。private にした単位と忘れた単位は、世代のベクトルの行からも、
/// 埋め込みの記録からも消える。起動し直しても、記録から写すので埋め込み直さない。
///
/// verifies: 05 §2.5 (ベクトル・ベクトルの細目), 05 §3.2 (単位の索引のベクトルの並び), 05 §3.6 (`units` の
/// `vec`・`candidates` の `unit_vec`)
#[tokio::test(flavor = "multi_thread")]
async fn unit_vectors_are_made_used_and_follow_private_and_forget() {
    let dir = TempDir::new("unit-index-vectors");
    let root = dir.path().to_path_buf();
    {
        let seed = Seed::open(&root, NOW - 90 * MIN, 1);
        seed.ready();
        seed.private("residence", "京都");
        let a = seed.session("住まい");
        seed.pair(a, "私は京都に住んでいます。", "いい街ですね。");
        seed.clock.advance(20 * MIN);
        let b = seed.session("趣味");
        seed.pair(b, "週末は将棋を指します。", "奥が深いですね。");
        seed.clock.advance(20 * MIN);
        let c = seed.session("店");
        seed.pair(c, SHOP, "落ち着く店ですね。");
        seed.clock.advance(20 * MIN);
        let d = seed.session("犬");
        seed.pair(d, "柴犬を飼っています。", "かわいいですね。");
    }
    let llm = chat(&[
        units_only(&[unit(1, "residence", "京都")]),
        units_only(&[unit(1, "hobby", "将棋")]),
        units_only(&[unit(1, "よく行く店", "喫茶ミモザ")]),
        units_only(&[unit(1, "pet", "柴犬")]),
        out("はい"),
    ]);
    let emb = embedder();
    let (core, mut rx) = start_embedded(&root, NOW, &llm, emb.clone()).await;
    run_background(&core).await;
    let kyoto = unit_id(&core, "京都");
    let shogi = unit_id(&core, "将棋");
    let shop = unit_id(&core, "喫茶ミモザ");
    let dog = unit_id(&core, "柴犬");
    let (with_vectors, model) = core.unit_index_vectors().expect("a generation");
    assert_eq!(with_vectors, BTreeSet::from([shogi, shop, dog]));
    assert!(model.is_some());
    assert_eq!(
        unit_index_embedding_targets(&core),
        BTreeSet::from([shogi, shop, dog]),
        "a private unit is never embedded"
    );
    assert!(!unit_index_embedding_targets(&core).contains(&kyoto));

    new_session(&core, &mut rx).await;
    let obs = ask(&core, &mut rx, "喫茶ミモザの話を覚えてる？").await;
    assert!(
        obs.units.iter().any(|u| u.id == shop && u.vec.is_some()),
        "{:?}",
        obs.units
    );
    assert!(
        obs.candidates.iter().any(|c| c.unit_vec.is_some()),
        "{:?}",
        obs.candidates
    );
    assert!(obs.units.iter().all(|u| u.id != kyoto));

    // private: 操作の中で作り直し、ベクトルの行と記録を消す。
    let target = row_of(&core, &mut rx, "pet").await;
    core.command(Command::SetUnitPrivate {
        target,
        scope: PrivateScope::Successors,
    });
    let ev = until(&mut rx, |e| {
        matches!(e, Event::UnitsUpdated { .. } | Event::UnitOpRejected { .. })
    })
    .await;
    assert!(matches!(ev, Event::UnitsUpdated { .. }), "{ev:?}");
    core.settle().await;
    let (with_vectors, _) = core.unit_index_vectors().expect("a generation");
    assert!(!with_vectors.contains(&dog));
    assert!(!unit_index_embedding_targets(&core).contains(&dog));

    // 忘れる: 知らせる前に行を除き、記録も消える。
    let target = row_of(&core, &mut rx, "hobby").await;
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
    assert!(
        core.unit_index_vectors()
            .is_none_or(|(v, _)| !v.contains(&shogi)),
        "the forgotten unit has no vector row before the notice"
    );
    run_background(&core).await;
    let left = unit_index_embedding_targets(&core);
    core.shutdown().await;
    assert!(!left.contains(&shogi), "{left:?}");
    assert!(!left.contains(&dog), "{left:?}");
    assert!(left.contains(&shop), "{left:?}");
}

/// 起動し直しても、単位の索引の埋め込みの記録は消さず (ベクトルの索引の突き合わせ・起動の片付け)、世代は作り直さない。
///
/// verifies: 05 §2.5 (ベクトルの細目の「記録の片付け」), 03 §4.2 (規則 12)
#[tokio::test(flavor = "multi_thread")]
async fn unit_vectors_survive_a_restart_without_re_embedding() {
    let dir = TempDir::new("unit-index-vectors-restart");
    let root = dir.path().to_path_buf();
    {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.ready();
        let s = seed.session("店");
        seed.pair(s, SHOP, "落ち着く店ですね。");
    }
    let llm = chat(&[units_only(&[unit(1, "よく行く店", "喫茶ミモザ")])]);
    let (core, _rx) = start_embedded(&root, NOW, &llm, embedder()).await;
    run_background(&core).await;
    let shop = unit_id(&core, "喫茶ミモザ");
    let first = core.unit_index_vectors();
    core.shutdown().await;
    assert_eq!(
        first.as_ref().map(|v| v.0.clone()),
        Some(BTreeSet::from([shop]))
    );

    let again = embedder();
    let (core, _rx) = start_embedded(&root, NOW + MIN, &chat(&[]), again.clone()).await;
    run_background(&core).await;
    let after = (
        core.unit_index_vectors(),
        unit_index_embedding_targets(&core),
        core.ledger_stats().unit_index_built,
    );
    core.shutdown().await;
    assert_eq!(after.0, first);
    assert_eq!(after.1, BTreeSet::from([shop]));
    assert_eq!(after.2, 0, "not built again");
    assert_eq!(again.aux_calls().0, 0, "nothing is embedded again");
}

/// 区切りの鍵と単位の鍵の指紋のファイルを書き換える (`f` に中身の JSON を渡す)。
fn edit_key_file(root: &Path, name: &str, f: impl FnOnce(&mut serde_json::Value)) {
    let path = root.join("index").join("memory").join(name);
    let mut v: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).expect("the file")).expect("json");
    f(&mut v);
    std::fs::write(&path, serde_json::to_vec(&v).expect("json")).expect("written");
}

/// `doctor --deep` の変わった分だけ読む突き合わせの照合: 合わせ終えた根では、ファイルの指紋と全件から求めた指紋が
/// 同じ。ファイルの指紋を書き換えると食い違いに数え、ファイルが無ければ次の起動で全件を読むので比べない。
///
/// verifies: 03 §10.1 (変わった分だけ読む突き合わせの照合), 04 §5.5 (守り)
#[tokio::test(flavor = "multi_thread")]
async fn the_deep_check_compares_the_partial_reads_with_a_full_read() {
    use evorag_core::deep::{KeysSide, RootCopy, keys_check};
    let dir = TempDir::new("unit-index-deep-keys");
    let root = dir.path().to_path_buf();
    {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.ready();
        let s = seed.session("趣味");
        seed.pair(s, "週末は将棋を指します。", "奥が深いですね。");
    }
    let llm = chat(&[units_only(&[unit(1, "hobby", "将棋")])]);
    let (core, _rx) = start(&root, NOW, &llm, true).await;
    run_background(&core).await;
    let shogi = unit_id(&core, "将棋");
    core.shutdown().await;
    let check = |root: &Path| {
        let copy = RootCopy::open(root).expect("a copy");
        keys_check(&copy, PromptLanguage::Ja, false)
    };
    let clean = check(&root);
    assert!(!clean.mismatched(), "{clean:?}");
    assert!(
        matches!(clean.units, KeysSide::Compared { compared: 1, .. }),
        "{clean:?}"
    );
    assert!(
        matches!(clean.segments, KeysSide::Compared { .. }),
        "{clean:?}"
    );

    // ファイルの指紋を書き換える: 変わった分だけ読む経路では直らないので、食い違いに数える。
    edit_key_file(&root, "unit-keys.json", |v| {
        v["units"][shogi.to_string()] = serde_json::Value::String("0".repeat(64));
    });
    let broken = check(&root);
    assert!(broken.mismatched(), "{broken:?}");
    assert!(
        matches!(broken.units, KeysSide::Compared { differ: 1, .. }),
        "{broken:?}"
    );

    // 組の無いファイル: 次の突き合わせは全件を読むので比べない。
    edit_key_file(&root, "unit-keys.json", |v| {
        if let Some(o) = v.as_object_mut() {
            o.remove("synced");
        }
    });
    let full = check(&root);
    assert_eq!(full.units, KeysSide::Full);
    assert!(!full.mismatched());
}
