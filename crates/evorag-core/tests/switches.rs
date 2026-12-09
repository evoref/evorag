//! 機能ごとのスイッチ (13 §9、07 §4.2 の「機能ごとのスイッチの約束」、AC-FR-606-1)。llama-server・埋め込み・
//! リランカーは記録の再生で置き換える (09 §3.3)。会話の文と値は架空のもの。
//!
//! どの機能も動かす材料 (段 1 の事例になる想起への操作、言い直して引けた問い、2 つのセッションにまたがる同じ
//! entity の話、段 3 の辞書の写しになる 3 つの区切りの同じ値と entity の別名の言い方) を、コアを起動する前に v0.6 の根へ書き、2 つの段に分けて流す (段の間に材料を足す)。スイッチ
//! 1 つごとに、次の 3 つの根を比べる。
//!
//! - **基準** (`control`): どちらの段もすべて入れる。材料がその機能を動かすこと (記録・要求が 1 件以上) を確かめる。
//! - **切り替え** (`A`): 1 段目をすべて入れて流し (その機能の記録ができる)、2 段目をそのスイッチを切って流す。
//! - **機能の無い構成** (`B`): どちらの段もそのスイッチを切って流す。
//!
//! 確かめること (AC-FR-606-1): (a) その機能の LLM・リランカーの要求が、`A` の 2 段目と `B` で 0 件。(b) その機能の
//! 記録の新しい書き込みが、`A` の 2 段目で 0 件 (前に作った記録は書き換えも消しもしない)、`B` で 1 件も無い。
//! (c) job の記録が `A`・`B` で 1 件も無い。(d) 2 段目の後に問いを 1 つ送ったときの応答の要求 (chat の要求) が、`A`
//! と `B` で同じ。
//!
//! 要求の種類は、要求の `response_format` の JSON Schema の名前で分ける (`b2_segment` は区切りの呼び出し、
//! `topic_title` は話題の見出し、名前の無い要求は応答)。段 3 (`learning.dictionary`) は決定論で LLM を呼ばないので、
//! 記録 (`learned` の段 `dictionary`・`entity_alias`) で確かめる。段 2 (`learning.variant`) と問いの分析の語
//! (`learning.query_words`) は v0.6 では動かない (段 2 は同梱の変種が 2 つ以上になり事例を足すまで。v0.6 の同梱の
//! 変種は M6.9 で置き換えた `sr3` の 1 つ。問いの分析の語は 13 §7.3 の作りの細目) ので、記録と要求が 0 件であること
//! だけを確かめる。

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use evorag_core::power::Power;
use evorag_core::{
    Core, CoreConfig, LearningSwitches, MemoryConfig, PrioritySwitches, PromptLanguage, SleepConfig,
};
use evorag_llm::replay::ReplayClient;
use evorag_llm::{BoxFuture, ChatRequest, ChatStream, Generation, LlmClient, LlmError, ServerInfo};
use evorag_memory::{
    AssistantTurn, KIND_ADOPTION, KIND_ALIAS, KIND_CASE, KIND_JOB, KIND_LEARNED, KIND_PROPOSAL,
    KIND_SESSION, KIND_TOPIC, KIND_TURN, METHOD_BUNDLED, ModelProbeBody, RecallCandidate,
    RecallDecision, RecallFeedbackBody, RecallRecord, Reranked, TARGET_CONVERSATION, ThresholdBody,
    TurnObs, TurnState, Writes,
};
use evorag_store::testutil::TempDir;
use evorag_store::{
    Envelope, OpenOptions, Read, Store, WriteOp, WriteRequest, Writer, WriterHandle,
};
use evorag_types::api::{Command, Event};
use evorag_types::{Id, ManualClock, Timestamp, UuidV7Gen};
use tokio::sync::mpsc::UnboundedReceiver;

const NOW: i64 = 1_795_000_000_000;
const HOUR: i64 = 3_600_000;
const MIN: i64 = 60_000;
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

fn rr_key() -> String {
    let meta = evorag_llm::ModelMeta {
        n_params: Some(5),
        size: Some(6),
        n_vocab: Some(7),
        n_ctx_train: None,
    };
    evorag_llm::model_key("/m/rr.gguf", &meta, "rr")
}

// ---------------------------------------------------------------------------------------------------------------
// 再生の llama-server
// ---------------------------------------------------------------------------------------------------------------

const CHAT_SERVER: &str = r#"{
  "props": {"build_info": "b1-test", "model_path": "/m/chat.gguf", "total_slots": 1,
            "default_generation_settings": {"n_ctx": 8192}},
  "models": {"data": [{"id": "chat.gguf", "meta": {"n_params": 1, "size": 2, "n_vocab": 3}}]},
  "health": true,
  "chats": []
}"#;

/// 要求の種類 (`response_format` の JSON Schema の名前。無ければ応答)。
fn schema_of(req: &ChatRequest) -> Option<String> {
    req.extra
        .get("response_format")
        .and_then(|f| f.get("json_schema"))
        .and_then(|s| s.get("name"))
        .and_then(|n| n.as_str())
        .map(str::to_owned)
}

/// 生成を終えた答え 1 つの記録。
fn out(text: &str) -> String {
    format!(
        r#"{{"events": [{{"delta": {}}}, {{"done": {{"prompt_tokens": 120, "completion_tokens": 30}}}}]}}"#,
        serde_json::to_string(text).expect("a string")
    )
}

fn unit(s: u32, layer: &str, e: &str, a: &str, v: &str, tense: &str, when: &str) -> String {
    format!(
        r#"{{"s": {s}, "l": "{layer}", "e": "{e}", "a": "{a}", "v": "{v}", "m": "fact", "tn": "{tense}", "old": "", "when": "{when}"}}"#
    )
}

/// 区切りの呼び出し (B2) の答え。区切りの文に、話題の材料の発話があれば、その単位を返す (無ければ空)。
fn b2_answer(text: &str) -> String {
    let units: Vec<String> = [
        (
            HIKE,
            unit(
                1,
                "episode",
                "太郎",
                "したこと",
                "高尾山",
                "past",
                "2026年10月12日",
            ),
        ),
        (
            GEAR,
            unit(1, "world", "太郎", "持ち物", "新しい登山靴", "current", ""),
        ),
        (PET, unit(1, "world", "self", "pet", "柴犬", "current", "")),
        (
            DOG1,
            unit(1, "world", "self", "相棒の犬種", "柴犬", "current", ""),
        ),
        (
            DOG2,
            unit(1, "world", "self", "相棒の犬種", "柴犬", "current", ""),
        ),
        (
            TARO,
            unit(1, "world", "タロ", "好きなこと", "釣り", "current", ""),
        ),
        (
            COOK,
            unit(
                1,
                "episode",
                "花子",
                "したこと",
                "料理教室",
                "past",
                "2026年11月3日",
            ),
        ),
        (
            KNIFE,
            unit(1, "world", "花子", "持ち物", "新しい包丁", "current", ""),
        ),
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

/// 見出しの呼び出しの答え。
fn title_answer(text: &str) -> String {
    let title = if text.contains("花子") {
        "花子と料理"
    } else {
        "太郎と登山"
    };
    serde_json::json!({"title": title, "picks": [1]}).to_string()
}

/// 要求の種類ごとに答える再生の llama-server。要求をすべて記録する。答えは要求の中身から決めるので、裏の手順の
/// 順に依らない。
struct Router {
    base: ReplayClient,
    log: Mutex<Vec<ChatRequest>>,
}

impl Router {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            base: ReplayClient::from_json(CHAT_SERVER).expect("a cassette"),
            log: Mutex::new(Vec::new()),
        })
    }

    /// 受け取った要求 (生成を 1 トークンに限った要求を除く)。
    fn requests(&self) -> Vec<ChatRequest> {
        self.log.lock().unwrap().clone()
    }

    /// 種類 `schema` (`None` は応答) の要求の数。
    fn count(&self, schema: Option<&str>) -> usize {
        self.requests()
            .iter()
            .filter(|r| schema_of(r).as_deref() == schema)
            .count()
    }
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
        // 次のターンの分を先に処理させる要求 (生成 1 トークン) は、再生の口に任せる (答えを使わない)。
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
            Some("topic_title") => title_answer(&text),
            Some(_) => "{}".to_owned(),
            None => "了解です".to_owned(),
        };
        self.log.lock().unwrap().push(req.clone());
        Box::pin(async move {
            let one = ReplayClient::from_json(&format!(
                r#"{{"props": {{}}, "models": {{}}, "chats": [{}]}}"#,
                out(&answer)
            ))
            .map_err(|e| LlmError::Protocol(e.to_string()))?;
            one.chat(req).await
        })
    }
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

/// リランカー (共通の文字の数 − 10 を値にする)。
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

// ---------------------------------------------------------------------------------------------------------------
// 材料
// ---------------------------------------------------------------------------------------------------------------

const HIKE: &str = "友だちの太郎と2026年10月12日に高尾山に登りました。";
const GEAR: &str = "太郎は新しい登山靴を買ったそうです。";
const PET: &str = "柴犬を飼っています。";
/// 段 3 の辞書の写しの材料 (自由記述の属性で、辞書の属性 `pet` と同じ値を別の区切りで言う)。
const DOG1: &str = "相棒の犬種は柴犬です。";
const DOG2: &str = "相棒の犬種はやっぱり柴犬です。";
/// 段 3 の entity の別名の材料 (別名の呼び名の話と、別名の言い方)。
const TARO: &str = "タロは釣りが好きです。";
const ALIAS: &str = "タロって太郎のことね。";
const COOK: &str = "友だちの花子と2026年11月3日に料理教室に行きました。";
const KNIFE: &str = "花子は新しい包丁を買ったそうです。";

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

    fn session(&self, title: &str) -> Id {
        self.clock.advance(MIN);
        let (id, ops) = self.writes().create_session(title).expect("a session");
        self.write(ops);
        id
    }

    /// 発話と応答の往復を書き、(発話, 応答) の ID を返す。
    fn pair(
        &self,
        session: Id,
        user: &str,
        obs: Option<TurnObs>,
        attached: Vec<Id>,
        fire: bool,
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
                    text: "了解です".into(),
                    model_key: Some(chat_key()),
                    generation: None,
                    attached,
                    error: None,
                    recall: fire.then(|| RecallRecord {
                        decision: RecallDecision::Fire,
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

    /// 点検の結果 (型縛りと B2 の型の点検に通った) と、リランカーのしきい値。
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
                band_low: Some(-109.0),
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

/// 段 1 の事例になる印を `n` 件書く (先頭の `positive` 件が「帯から添えた」、残りが「無関係」)。
fn marks(seed: &Seed, pool: &[Id], title: &str, positive: usize, n: usize) {
    let s = seed.session(title);
    let (top, a, b, c, target) = (pool[4], pool[2], pool[3], pool[1], pool[0]);
    for i in 0..n {
        let pos = i < positive;
        // しきい値 (-9) と帯の下限 (-109) に対する位置は、learning.rs の試験 (しきい値 100・下限 0) と同じ。
        let at = |v: f32| v - 109.0;
        let reranked: Vec<(Id, f32)> = if pos {
            vec![
                (top, at(120.0)),
                (a, at(70.0)),
                (b, at(70.0)),
                (target, at(40.0)),
            ]
        } else {
            vec![
                (top, at(120.0)),
                (a, at(70.0)),
                (b, at(70.0)),
                (c, at(70.0)),
                (target, at(10.0)),
            ]
        };
        let (_, answer) = seed.pair(
            s,
            &format!("観葉植物の水やりの頻度 {title} {i}"),
            Some(obs(&reranked)),
            Vec::new(),
            true,
        );
        seed.feedback(if pos { "attach" } else { "irrelevant" }, answer, target);
    }
}

/// 言い直して引けた問い (別名の鍵の材料): 目当ての往復、前の問い (目当てを引けなかった)、言い直して目当てを引けた
/// 問い、その後の発話。
fn rephrase(seed: &Seed, target_text: &str, other_text: &str, earlier: &str, again: &str) {
    let ts = seed.session("目当て");
    let (target, _) = seed.pair(ts, target_text, None, Vec::new(), false);
    let os = seed.session("ほか");
    let (other, _) = seed.pair(os, other_text, None, Vec::new(), false);
    let talk = seed.session("思い出す");
    let (first, _) = seed.pair(
        talk,
        earlier,
        Some(TurnObs {
            candidates: vec![RecallCandidate {
                id: other,
                lex: Some(1),
                vec: None,
                unit_lex: None,
                unit_vec: None,
                alias: None,
            }],
            ..TurnObs::default()
        }),
        Vec::new(),
        false,
    );
    seed.pair(
        talk,
        again,
        Some(TurnObs {
            rephrase: Some(first),
            ..TurnObs::default()
        }),
        vec![target],
        false,
    );
    seed.pair(talk, "ありがとう。", None, Vec::new(), false);
}

/// 1 段目の材料。段 1 の事例の候補の往復 (2 段目でも指す) を返す。
fn seed_first(root: &Path) -> Vec<Id> {
    let seed = Seed::open(root, NOW - 10 * HOUR, 1);
    seed.ready();
    let s = seed.session("記憶");
    let pool: Vec<Id> = (0..5)
        .map(|i| {
            seed.pair(
                s,
                &format!("観葉植物の水やりの記録 {i}"),
                None,
                Vec::new(),
                false,
            )
            .0
        })
        .collect();
    marks(&seed, &pool, "問い", 10, 30);
    rephrase(
        &seed,
        "好きな色は青です。",
        "好きな果物はりんごです。",
        "群青の空模様について覚えてる？",
        "好きな色は何だっけ？",
    );
    for text in [HIKE, GEAR, PET, DOG1, DOG2, TARO, ALIAS] {
        let s = seed.session("話");
        seed.pair(s, text, None, Vec::new(), false);
    }
    pool
}

/// 2 段目の材料 (1 段目の後に足す)。
fn seed_second(root: &Path, pool: &[Id]) {
    let seed = Seed::open(root, NOW - 6 * HOUR, 2);
    marks(&seed, pool, "問い2", 6, 30);
    rephrase(
        &seed,
        "好きな食べ物はカレーです。",
        "好きな飲み物は紅茶です。",
        "辛い料理の話を覚えてる？",
        "好きな食べ物は何だっけ？",
    );
    for text in [COOK, KNIFE] {
        let s = seed.session("話");
        seed.pair(s, text, None, Vec::new(), false);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// スイッチと機能
// ---------------------------------------------------------------------------------------------------------------

/// 機能ごとのスイッチ (07 §4.2)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Feature {
    /// `learning.enabled` (`learning.*` をまとめて切る。設定の読み方と同じく、別名の鍵と優先度の明示の対も切る)。
    Learning,
    /// `learning.recall` (段 1)。
    Recall,
    /// `learning.variant` (段 2)。
    Variant,
    /// `learning.dictionary` (段 3 の辞書と entity の別名)。
    Dictionary,
    /// `learning.query_words` (問いの分析の語)。
    QueryWords,
    /// `learning.alias_keys`。
    AliasKeys,
    /// `learning.pair_priority`。
    PairPriority,
    /// `memory.organize`。
    Organize,
    /// `memory.topic_titles`。
    TopicTitles,
    /// `memory.priority`。
    Priority,
}

/// 起動の構成のスイッチ。
#[derive(Debug, Clone, Copy)]
struct Switches {
    learning: LearningSwitches,
    priority: PrioritySwitches,
    organize: bool,
    titles: bool,
}

impl Switches {
    /// すべて入れた構成から `off` を切った構成。
    fn without(off: Option<Feature>) -> Self {
        let mut s = Self {
            learning: LearningSwitches::default(),
            priority: PrioritySwitches::default(),
            organize: true,
            titles: true,
        };
        match off {
            None => {}
            Some(Feature::Learning) => {
                s.learning.enabled = false;
                s.priority.alias_keys = false;
                s.priority.pair_priority = false;
            }
            Some(Feature::Recall) => s.learning.recall = false,
            Some(Feature::Variant) => s.learning.variant = false,
            Some(Feature::Dictionary) => s.learning.dictionary = false,
            Some(Feature::QueryWords) => s.learning.query_words = false,
            Some(Feature::AliasKeys) => s.priority.alias_keys = false,
            Some(Feature::PairPriority) => s.priority.pair_priority = false,
            Some(Feature::Organize) => s.organize = false,
            Some(Feature::TopicTitles) => s.titles = false,
            Some(Feature::Priority) => s.priority.priority = false,
        }
        s
    }
}

/// 学習の記録 (`case`・`learned`・`adoption`) の段。
fn stage_of(e: &Envelope) -> String {
    e.body_as::<serde_json::Value>()
        .ok()
        .and_then(|b| b.get("stage").and_then(|s| s.as_str()).map(str::to_owned))
        .unwrap_or_default()
}

/// 見出しの台帳か。
fn is_title_ledger(e: &Envelope) -> bool {
    e.body_as::<serde_json::Value>().ok().is_some_and(|b| {
        b.get("call").and_then(|c| c.as_str()) == Some(evorag_memory::CALL_TOPIC_TITLE)
    })
}

const LEARNING_KINDS: [&str; 3] = [KIND_CASE, KIND_LEARNED, KIND_ADOPTION];

impl Feature {
    const ALL: [Self; 10] = [
        Self::Learning,
        Self::Recall,
        Self::Variant,
        Self::Dictionary,
        Self::QueryWords,
        Self::AliasKeys,
        Self::PairPriority,
        Self::Organize,
        Self::TopicTitles,
        Self::Priority,
    ];

    /// その機能が出す LLM の要求の種類 (JSON Schema の名前)。
    fn schemas(self) -> &'static [&'static str] {
        match self {
            Self::Organize | Self::TopicTitles => &["topic_title"],
            // 段 3 は決定論で LLM を呼ばない。段 2 は v0.6 では動かない (13 §7.2)。
            Self::Learning
            | Self::Recall
            | Self::Variant
            | Self::Dictionary
            | Self::QueryWords
            | Self::AliasKeys
            | Self::PairPriority
            | Self::Priority => &[],
        }
    }

    /// 裏の処理でリランカーを呼ぶ機能か (段 1 の評価が同梱の較正の事例を流し直す、13 §4)。
    fn reranks(self) -> bool {
        matches!(self, Self::Learning | Self::Recall)
    }

    /// その機能の記録か。優先度と明示の対は記録を持たない (成分は読むときに求める、04 §5.8)。
    fn owns(self, kind: &str, e: &Envelope) -> bool {
        let stages =
            |names: &[&str]| LEARNING_KINDS.contains(&kind) && names.contains(&&*stage_of(e));
        match self {
            Self::Learning => LEARNING_KINDS.contains(&kind) || kind == KIND_ALIAS,
            Self::Recall => stages(&[evorag_learn::STAGE_RECALL]),
            Self::Variant => stages(&[evorag_learn::STAGE_VARIANT]),
            Self::Dictionary => stages(&[
                evorag_learn::STAGE_DICTIONARY,
                evorag_learn::STAGE_ENTITY_ALIAS,
            ]),
            Self::QueryWords => stages(&[evorag_learn::STAGE_QUERY_WORDS]),
            Self::AliasKeys => kind == KIND_ALIAS,
            Self::Organize => kind == KIND_TOPIC || (kind == KIND_PROPOSAL && is_title_ledger(e)),
            Self::TopicTitles => kind == KIND_PROPOSAL && is_title_ledger(e),
            Self::PairPriority | Self::Priority => false,
        }
    }
}

/// 機能の記録を見る種類。
const WATCHED: [&str; 7] = [
    KIND_CASE,
    KIND_LEARNED,
    KIND_ADOPTION,
    KIND_ALIAS,
    KIND_TOPIC,
    KIND_PROPOSAL,
    KIND_JOB,
];

// ---------------------------------------------------------------------------------------------------------------
// 起動と観測
// ---------------------------------------------------------------------------------------------------------------

fn config(root: &Path, at: i64, s: Switches, llm_rerank: Arc<ReplayClient>) -> CoreConfig {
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
        probe: evorag_core::Probe {
            power: || Power::Ac,
            ..evorag_core::Probe::system()
        },
        model_name: "test".into(),
        ignored_config: Vec::new(),
        embed: Some(embedder() as Arc<dyn LlmClient>),
        rerank: Some(llm_rerank as Arc<dyn LlmClient>),
        memory: MemoryConfig {
            switches: s.priority,
            learning: s.learning,
            ..MemoryConfig::default()
        },
        aux_request_extra: aux,
        probe_models: false,
        sleep: SleepConfig {
            organize: s.organize,
            topic_titles: s.titles,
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

/// 記録の中身 (更新の時刻と本体)。書き換えを見分ける。
type Records = BTreeMap<(String, Id), (Timestamp, String)>;

/// 根の、見る種類の記録 (コアを閉じた後に読む)。
fn records(root: &Path) -> Records {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(0)));
    let (kinds, plan) = evorag_memory::v06_root();
    let store = Store::open_with(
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
    .0;
    let r = store.read().expect("read");
    let mut out = Records::new();
    for kind in WATCHED {
        r.for_each(kind, |x| {
            if let Read::Ok(e) = x {
                out.insert(
                    (kind.to_owned(), e.id),
                    (e.updated_at, format!("{:?}", e.body)),
                );
            }
            true
        })
        .expect("scan");
    }
    out
}

/// 根の、機能 `f` の記録の数 (コアを閉じた後に読む)。
fn owned(root: &Path, f: Feature) -> usize {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(0)));
    let (kinds, plan) = evorag_memory::v06_root();
    let store = Store::open_with(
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
    .0;
    let r = store.read().expect("read");
    let mut n = 0;
    for kind in WATCHED {
        r.for_each(kind, |x| {
            if let Read::Ok(e) = x
                && f.owns(kind, &e)
            {
                n += 1;
            }
            true
        })
        .expect("scan");
    }
    n
}

/// 1 つの段で観測したもの。
struct Phase {
    /// 裏の処理の間の LLM の要求 (種類の名前 → 数。応答は `""`)。
    calls: BTreeMap<String, usize>,
    /// 裏の処理の間のリランカーの要求の数。
    reranks: usize,
    /// この段で足した・書き換えた記録 (種類, ID)。
    written: Vec<(String, Id, Envelope)>,
    /// 問いを送ったときの応答の要求 (問いを送った段だけ)。
    answer: Option<ChatRequest>,
    /// 問いへの応答の観測値 (問いを送った段だけ)。
    obs: Option<TurnObs>,
}

/// 根 `root` を構成 `s` で起動し、裏の処理を最後まで流す。`ask` なら、その後に新しいセッションで問いを 1 つ送る。
async fn run(root: &Path, at: i64, s: Switches, ask: bool) -> Phase {
    let before = records(root);
    let llm = Router::new();
    let rr = reranker();
    let (core, mut rx, _) = Core::start(config(root, at, s, rr.clone()), llm.clone())
        .await
        .expect("start");
    core.settle().await;
    core.settle_background().await;
    let mut calls = BTreeMap::new();
    for r in llm.requests() {
        *calls.entry(schema_of(&r).unwrap_or_default()).or_insert(0) += 1;
    }
    let reranks = rr.aux_calls().1;
    let (answer, obs) = if ask {
        core.command(Command::NewSession {
            title: "今日".into(),
        });
        until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
        let n = llm.count(None);
        core.command(Command::Send {
            text: "群青の空模様と、太郎の登山と、花子の料理の話は？".into(),
            long_inputs: Vec::new(),
        });
        let Event::ResponseFinished { turn, .. } =
            until(&mut rx, |e| matches!(e, Event::ResponseFinished { .. })).await
        else {
            unreachable!()
        };
        core.settle().await;
        let answers: Vec<ChatRequest> = llm
            .requests()
            .into_iter()
            .filter(|r| schema_of(r).is_none())
            .collect();
        assert_eq!(answers.len(), n + 1, "one answer request");
        let obs = core
            .records(KIND_TURN)
            .into_iter()
            .find(|e| e.id == turn.id)
            .and_then(|e| e.body_as::<evorag_memory::TurnBody>().ok())
            .and_then(|b| b.obs);
        (answers.last().cloned(), obs)
    } else {
        (None, None)
    };
    // 記録を書き終えるまで待ってから閉じる。
    core.settle_background().await;
    core.shutdown().await;
    let after = records(root);
    let written = written_since(root, &before, &after);
    Phase {
        calls,
        reranks,
        written,
        answer,
        obs,
    }
}

/// `before` から `after` で足した・書き換えた記録 (封筒も読む)。消したものは数えない (忘れるの波及は動く)。
fn written_since(root: &Path, before: &Records, after: &Records) -> Vec<(String, Id, Envelope)> {
    let changed: Vec<(String, Id)> = after
        .iter()
        .filter(|(k, v)| before.get(*k) != Some(*v))
        .map(|(k, _)| k.clone())
        .collect();
    if changed.is_empty() {
        return Vec::new();
    }
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(0)));
    let (kinds, plan) = evorag_memory::v06_root();
    let store = Store::open_with(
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
    .0;
    let r = store.read().expect("read");
    changed
        .into_iter()
        .filter_map(|(kind, id)| match r.get(&kind, id) {
            Ok(Some(Read::Ok(e))) => Some((kind, id, e)),
            _ => None,
        })
        .collect()
}

/// 1 段目と 2 段目を流す (段の間に材料を足す)。2 段目の後に問いを送る。
async fn two_phases(root: &Path, first: Switches, second: Switches) -> (Phase, Phase) {
    let pool = seed_first(root);
    let one = run(root, NOW - 8 * HOUR, first, false).await;
    seed_second(root, &pool);
    let two = run(root, NOW, second, true).await;
    (one, two)
}

fn feature_calls(p: &Phase, f: Feature) -> usize {
    f.schemas()
        .iter()
        .map(|s| p.calls.get(*s).copied().unwrap_or(0))
        .sum()
}

fn feature_writes(p: &Phase, f: Feature) -> Vec<(String, Id)> {
    p.written
        .iter()
        .filter(|(k, _, e)| f.owns(k, e))
        .map(|(k, id, _)| (k.clone(), *id))
        .collect()
}

/// 応答の要求の本文 (役割と文。引用の枠の印の乱数をそろえる)。
fn body(req: &ChatRequest) -> Vec<String> {
    req.messages
        .iter()
        .map(|m| {
            let mut out = format!("{:?}: ", m.role);
            let mut rest = m.content.as_str();
            while let Some(i) = rest.find("引用-") {
                let (head, tail) = rest.split_at(i + "引用-".len());
                out.push_str(head);
                out.push('#');
                rest = tail.trim_start_matches(|c: char| c.is_ascii_hexdigit());
            }
            out.push_str(rest);
            out
        })
        .collect()
}

fn jobs(p: &Phase) -> usize {
    p.written.iter().filter(|(k, _, _)| k == KIND_JOB).count()
}

/// スイッチ `f` を切った構成で、その機能が何も動かないことを確かめる (AC-FR-606-1)。
async fn switched_off(f: Feature) {
    // A: 1 段目はすべて入れ (その機能の記録ができる)、2 段目は切る。
    let a = TempDir::new("switch-a");
    let (_, a2) = two_phases(
        a.path(),
        Switches::without(None),
        Switches::without(Some(f)),
    )
    .await;
    // B: どちらの段も切る (機能の無い構成)。
    let b = TempDir::new("switch-b");
    let (b1, b2) = two_phases(
        b.path(),
        Switches::without(Some(f)),
        Switches::without(Some(f)),
    )
    .await;

    // (a) その機能の LLM・リランカーの要求が 0 件。
    for (name, p) in [("A2", &a2), ("B1", &b1), ("B2", &b2)] {
        assert_eq!(feature_calls(p, f), 0, "{f:?} {name}: {:?}", p.calls);
        if f.reranks() {
            assert_eq!(p.reranks, 0, "{f:?} {name}: reranker requests");
        }
        // 知らない種類の要求 (段 2・段 3 の要求など) も出ない。
        assert!(
            p.calls
                .keys()
                .all(|k| ["", "b2_segment", "topic_title"].contains(&k.as_str())),
            "{f:?} {name}: {:?}",
            p.calls
        );
    }
    // (b) その機能の記録の新しい書き込みが 0 件。機能の無い構成には、その機能の記録が 1 件も無い。
    assert_eq!(feature_writes(&a2, f), [], "{f:?} A2");
    assert_eq!(owned(b.path(), f), 0, "{f:?} B");
    // (c) job が 0 件。
    for (name, p) in [("A2", &a2), ("B1", &b1), ("B2", &b2)] {
        assert_eq!(jobs(p), 0, "{f:?} {name}: jobs");
    }
    // (d) 応答の要求の本文が、機能の無い構成と同じ。
    let (qa, qb) = (
        a2.answer.expect("an answer request"),
        b2.answer.expect("an answer request"),
    );
    // 引用の枠の印 (`<<引用-…>>`) は要求ごとの乱数なので、比べる前にそろえる。
    assert_eq!(body(&qa), body(&qb), "{f:?}: the answer request");
    assert_eq!(qa.extra, qb.extra, "{f:?}: the answer request");
    assert_eq!(qa.generation, qb.generation, "{f:?}: the answer request");
}

/// 基準: すべて入れた構成では、材料が各機能を動かす (切ったときの 0 件が、材料が無いからではないことを示す)。
/// v0.6 で動かない段 2 と問いの分析の語 (`variant`・`query_words`) と、記録の無い機能 (優先度・明示の対) は除く。
#[tokio::test(flavor = "multi_thread")]
async fn the_material_drives_every_feature() {
    let dir = TempDir::new("switch-control");
    let (one, two) = two_phases(dir.path(), Switches::without(None), Switches::without(None)).await;
    for f in Feature::ALL {
        let written = [&one, &two]
            .iter()
            .map(|p| feature_writes(p, f).len())
            .sum::<usize>();
        let calls = feature_calls(&one, f) + feature_calls(&two, f);
        match f {
            Feature::Variant | Feature::QueryWords => assert_eq!(written, 0, "{f:?}"),
            Feature::PairPriority | Feature::Priority => assert_eq!(written, 0, "{f:?}"),
            _ => assert!(written > 0, "{f:?}: no records were written"),
        }
        if !f.schemas().is_empty() {
            assert!(
                calls > 0,
                "{f:?}: no requests: {:?} {:?}",
                one.calls,
                two.calls
            );
        }
        if f.reranks() {
            assert!(one.reranks + two.reranks > 0, "{f:?}: no reranker requests");
        }
    }
    // 2 段目の材料も、その段で機能を動かす (段 1 の事例・評価、話題の群・見出し)。
    for f in [Feature::Recall, Feature::Organize, Feature::TopicTitles] {
        assert!(
            !feature_writes(&two, f).is_empty(),
            "{f:?}: nothing in phase 2"
        );
    }
    // 段 3 は、辞書の写しと entity の別名の両方の候補を作る。
    let stages: std::collections::BTreeSet<String> = one
        .written
        .iter()
        .filter(|(k, _, _)| k == KIND_LEARNED)
        .map(|(_, _, e)| stage_of(e))
        .collect();
    for st in [
        evorag_learn::STAGE_DICTIONARY,
        evorag_learn::STAGE_ENTITY_ALIAS,
    ] {
        assert!(stages.contains(st), "no {st} candidate: {stages:?}");
    }
    assert!(two.reranks > 0, "the evaluation reranks in phase 2");
    assert!(two.answer.is_some());
}

/// 列挙と単位の索引を除く v0.6 の読み出しの機能 (優先度・明示の対・別名の鍵・学習の値) のスイッチをすべて切ると、
/// 同じ問いの候補と詰めた窓 (`packed`) が、それらの機能を一度も使っていない構成 (v0.5 の読み出しに列挙と単位の索引
/// だけを足した構成) と一致する。1 段目をすべて入れて流した根 (別名の鍵・学習の値・事例ができている) の 2 段目と、
/// どちらの段も切った根の 2 段目を比べる。
///
/// verifies: AC-FR-427-2, 07 §4.2 (機能ごとのスイッチの約束), 05 §3.5 (v0.6 の機能)
#[tokio::test(flavor = "multi_thread")]
async fn without_the_v06_read_features_recall_matches_the_unit_index_and_enumeration_only() {
    let mut reads_off = Switches::without(Some(Feature::Learning));
    reads_off.priority.priority = false;
    reads_off.priority.pair_priority = false;
    reads_off.priority.alias_keys = false;
    let a = TempDir::new("switch-reads-a");
    let (a1, a2) = two_phases(a.path(), Switches::without(None), reads_off).await;
    let b = TempDir::new("switch-reads-b");
    let (_, b2) = two_phases(b.path(), reads_off, reads_off).await;
    // 1 段目で、切る機能の記録ができている (切ったときの一致が、材料が無いからではない)。
    for f in [Feature::AliasKeys, Feature::Recall] {
        assert!(
            !feature_writes(&a1, f).is_empty(),
            "{f:?}: nothing in phase 1"
        );
    }
    let (oa, ob) = (a2.obs.expect("observations"), b2.obs.expect("observations"));
    assert!(!oa.candidates.is_empty(), "{oa:?}");
    assert!(
        oa.candidates
            .iter()
            .any(|c| c.unit_lex.is_some() || c.unit_vec.is_some()),
        "the unit index takes part: {oa:?}"
    );
    assert!(oa.candidates.iter().all(|c| c.alias.is_none()), "{oa:?}");
    // ベクトルの並びで値が同じ行 (再生の埋め込みで本文が同じ応答) の順は、索引に入った順で決まり、裏の埋め込みの
    // 順で入れ替わりうる (`evorag-index` の `VecSnapshot::search` は同点を ID の順に並べない)。そこで、ベクトルの
    // 順位は集合で比べ、ほかの並びの順位は候補ごとに比べる。
    let ranks = |o: &TurnObs| {
        let mut by_id: Vec<RecallCandidate> = o
            .candidates
            .iter()
            .cloned()
            .map(|c| RecallCandidate { vec: None, ..c })
            .collect();
        by_id.sort_by_key(|c| c.id);
        let mut vec: Vec<Option<u16>> = o.candidates.iter().map(|c| c.vec).collect();
        vec.sort();
        (by_id, vec)
    };
    assert_eq!(ranks(&oa), ranks(&ob), "the candidates");
    // リランクの結果も同じ理由で、ベクトルの並びだけで来た往復 (主の順位がベクトルの同点の順で決まる、05 §3.3) は
    // 数と値だけを比べ、ほかの往復は ID まで比べる。
    let reranked = |o: &TurnObs| {
        let vec_only = |id: Id| {
            o.candidates.iter().any(|c| {
                c.id == id
                    && c.lex.is_none()
                    && c.unit_lex.is_none()
                    && c.unit_vec.is_none()
                    && c.alias.is_none()
            })
        };
        let scores: Vec<_> = o.reranked.iter().map(|r| r.score).collect();
        let ids: Vec<Id> = o
            .reranked
            .iter()
            .map(|r| r.id)
            .filter(|id| !vec_only(*id))
            .collect();
        (scores, ids)
    };
    assert_eq!(reranked(&oa), reranked(&ob), "the rerank scores");
    assert_eq!(oa.band, ob.band, "the band");
    // 単位の ID は根ごとの鍵で作る値の鍵から決まり、根の間でそろわないので、中心にした単位があるかだけを比べる。
    let same_roots = |p: &Option<evorag_memory::Packed>| {
        p.clone().map(|mut p| {
            for w in &mut p.windows {
                w.unit = w.unit.map(|_| Id::from_bytes([0; 16]));
            }
            p
        })
    };
    assert_eq!(
        same_roots(&oa.packed),
        same_roots(&ob.packed),
        "the packed windows"
    );
    assert!(
        oa.packed.as_ref().is_some_and(|p| !p.windows.is_empty()),
        "something is packed: {oa:?}"
    );
}

/// verifies: AC-FR-606-1 (`learning.enabled`)
#[tokio::test(flavor = "multi_thread")]
async fn learning_off_does_nothing() {
    switched_off(Feature::Learning).await;
}

/// verifies: AC-FR-606-1 (`learning.recall`)
#[tokio::test(flavor = "multi_thread")]
async fn recall_off_does_nothing() {
    switched_off(Feature::Recall).await;
}

/// verifies: AC-FR-606-1 (`learning.variant`。段 2 は v0.6 では動かない、13 §7.2)
#[tokio::test(flavor = "multi_thread")]
async fn variant_off_does_nothing() {
    switched_off(Feature::Variant).await;
}

/// verifies: AC-FR-606-1 (`learning.dictionary`)
#[tokio::test(flavor = "multi_thread")]
async fn dictionary_off_does_nothing() {
    switched_off(Feature::Dictionary).await;
}

/// verifies: AC-FR-606-1 (`learning.query_words`。問いの分析の語は v0.6 では作らない、13 §7.3)
#[tokio::test(flavor = "multi_thread")]
async fn query_words_off_does_nothing() {
    switched_off(Feature::QueryWords).await;
}

/// verifies: AC-FR-606-1 (`learning.alias_keys`)
#[tokio::test(flavor = "multi_thread")]
async fn alias_keys_off_does_nothing() {
    switched_off(Feature::AliasKeys).await;
}

/// verifies: AC-FR-606-1 (`learning.pair_priority`)
#[tokio::test(flavor = "multi_thread")]
async fn pair_priority_off_does_nothing() {
    switched_off(Feature::PairPriority).await;
}

/// verifies: AC-FR-606-1 (`memory.organize`)
#[tokio::test(flavor = "multi_thread")]
async fn organize_off_does_nothing() {
    switched_off(Feature::Organize).await;
}

/// verifies: AC-FR-606-1 (`memory.topic_titles`)
///
/// 1 段目で書いた見出しの台帳が導出の指紋の成分を変えても、導き直して指紋を書き直すので、応答の要求のプロファイルと
/// 単位の日付の注記は、見出しを一度も作っていない構成と同じ。
#[tokio::test(flavor = "multi_thread")]
async fn topic_titles_off_does_nothing() {
    switched_off(Feature::TopicTitles).await;
}

/// verifies: AC-FR-606-1 (`memory.priority`)
#[tokio::test(flavor = "multi_thread")]
async fn priority_off_does_nothing() {
    switched_off(Feature::Priority).await;
}
