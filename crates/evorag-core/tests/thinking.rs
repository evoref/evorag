//! 思考だけのモデル (v0.6、06 §3.3 の「思考の分け方」・§6.1、04 §5.2.1、FR-516・FR-517)。llama-server は記録の
//! 再生で置き換える (09 §3.3)。思考の断片を含む逐次表示・思考で上限を使い切った応答・本文が `<think>` で始まる応答を
//! 作って流す。
//!
//! 会話は、コアを起動する前に v0.5 の根へ直接書いておく (応答の要求と B2 の要求が同じ記録の列を取り合わないように)。
//! 応答のモデルの点検の結果も書いておき、起動の後の裏の処理が B2 を呼ぶ。

use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use evorag_core::probe::{self, Thinking};
use evorag_core::{Core, CoreConfig, MemoryConfig, PromptLanguage};
use evorag_llm::replay::ReplayClient;
use evorag_llm::{ChatRequest, Generation, RequestExtra};
use evorag_memory::{
    AssistantTurn, KIND_SESSION, KIND_TURN, LedgerBody, ModelProbeBody, TurnState, Writes,
};
use evorag_store::testutil::TempDir;
use evorag_store::{
    Envelope, OpenOptions, Read, Store, WriteOp, WriteRequest, Writer, WriterHandle,
};
use evorag_types::api::{Command, Event, SleepOutcome};
use evorag_types::{Id, ManualClock, Timestamp, UuidV7Gen};

const NOW: i64 = 1_795_000_000_000;
const MIN: i64 = 60_000;
/// 思考の断片に入れる目印 (どこにも残ってはいけない、AC-FR-517-1)。
const MARK: &str = "MARK-reasoning-Zq7xK";
/// 思考を切る指定の項目の名前。
const KWARGS: &str = "chat_template_kwargs";
/// 思考の予算の項目の名前 (06 §6.1 の「思考の予算を要求に付ける」)。
const BUDGET_KEY: &str = probe::THINKING_BUDGET_KEY;

/// 要求に付けた思考の予算 (付けていなければ `None`)。
fn budget_of(r: &ChatRequest) -> Option<u64> {
    r.extra.get(BUDGET_KEY).and_then(serde_json::Value::as_u64)
}

// ---- 記録の再生 ----

fn chat_key() -> String {
    let meta = evorag_llm::ModelMeta {
        n_params: Some(1),
        size: Some(2),
        n_vocab: Some(3),
        n_ctx_train: None,
    };
    evorag_llm::model_key("/m/chat.gguf", &meta, "chat.gguf")
}

/// 応答のモデルを動かす llama-server。`chats` は順に使う答え。
fn server(n_ctx: u32, chats: &[String]) -> ReplayClient {
    ReplayClient::from_json(&format!(
        r#"{{
          "props": {{"build_info": "b1-test", "model_path": "/m/chat.gguf", "total_slots": 1,
                     "default_generation_settings": {{"n_ctx": {n_ctx}}}}},
          "models": {{"data": [{{"id": "chat.gguf", "meta": {{"n_params": 1, "size": 2, "n_vocab": 3}}}}]}},
          "chats": [{}]
        }}"#,
        chats.join(", ")
    ))
    .expect("a cassette")
}

/// 思考の断片 `thinking` 個 (中身は目印) の後に、本文 `text` を返して終える答え。
fn answer(thinking: usize, text: &str) -> String {
    let mut events: Vec<String> = (0..thinking)
        .map(|_| format!(r#"{{"reasoning": "{MARK} "}}"#))
        .collect();
    if !text.is_empty() {
        events.push(format!(
            r#"{{"delta": {}}}"#,
            serde_json::to_string(text).expect("a string")
        ));
    }
    events.push(format!(
        r#"{{"done": {{"finish_reason": "stop", "prompt_tokens": 120, "completion_tokens": {}}}}}"#,
        thinking + 30
    ));
    format!(r#"{{"events": [{}]}}"#, events.join(", "))
}

/// 思考の断片 `thinking` 個で生成の上限を使い切り、本文が空のまま `length` で終える答え。
fn exhausted(thinking: usize) -> String {
    let events: Vec<String> = (0..thinking)
        .map(|_| format!(r#"{{"reasoning": "{MARK} "}}"#))
        .collect();
    format!(
        r#"{{"events": [{}, {{"done": {{"finish_reason": "length", "prompt_tokens": 120, "completion_tokens": {thinking}}}}}]}}"#,
        events.join(", ")
    )
}

/// 速さの課題への答え (思考の断片を含めてよい)。
fn speed(thinking: usize) -> String {
    let mut events: Vec<String> = (0..thinking)
        .map(|_| format!(r#"{{"reasoning": "{MARK} "}}"#))
        .collect();
    events.push(r#"{"delta": "1"}, {"wait_ms": 20}, {"delta": " 2 3"}"#.to_owned());
    events.push(r#"{"done": {"prompt_tokens": 300, "completion_tokens": 11}}"#.to_owned());
    format!(r#"{{"events": [{}]}}"#, events.join(", "))
}

/// B2 の出力 (区切りの文 1 の単位 1 つ)。
fn b2_output() -> String {
    r#"{"keys": ["大阪の暮らし"], "units": [{"s": 1, "l": "world", "e": "self", "a": "residence", "v": "大阪", "m": "fact", "tn": "current", "old": "", "when": ""}], "corrections": []}"#
        .to_owned()
}

fn is_b2(r: &ChatRequest) -> bool {
    r.extra
        .get("response_format")
        .and_then(|f| f.pointer("/json_schema/name"))
        .and_then(|n| n.as_str())
        == Some("b2_segment")
}

/// 要求の本文 (すべてのメッセージ) に目印が無いこと。
fn assert_no_mark_in(reqs: &[ChatRequest]) {
    for r in reqs {
        for m in &r.messages {
            assert!(!m.content.contains(MARK), "a request carries the mark");
        }
    }
}

// ---- 点検 (06 §3.3) ----

const BUDGET: u32 = probe::DEFAULT_REASONING_BUDGET;

/// 型縛りの課題への、型どおりの答え。
const N3: &str = "{\"n\": 3}";

async fn probe_with(
    chats: &[String],
    config: &RequestExtra,
    budget: u32,
) -> (ModelProbeBody, ReplayClient) {
    let llm = server(8192, chats);
    let mut p = probe::chat(&llm, "k", "b", config, None, budget).await;
    probe::add_b2(&mut p, &llm, config, None, PromptLanguage::Ja, budget).await;
    (p, llm)
}

/// 点検は、思考を切る指定なしで思考が出ないモデルを `none`、切る指定で思考が消えるモデルを `off`、設定に
/// `chat_template_kwargs` があって思考が出るモデルを `kept`、切る指定を足しても思考が出るモデルを `always` に分ける。
/// 思考だけのモデルは、思考の後の本文で型縛りを確かめ、B2 の型の点検に通れば `b2_ok` が真で、B2 を止めない。
/// 生成の上限は、型縛りの確かめが 64 + 思考の予算、思考だけのモデルの B2 の型の点検が 512 + 思考の予算。
///
/// 思考の予算が 1 以上なら、型縛りの確かめと思考だけのモデルの B2 の型の点検に `thinking_budget_tokens` を付け、0 なら
/// 付けない。設定の付け足しに同じ項目があれば、そちらを送る。
///
/// verifies: AC-FR-516-1, AC-FR-516-2 (思考を切る指定を含まない), AC-FR-516-5, FR-516, 06 §3.3 (思考の分け方)
#[tokio::test]
async fn the_probe_sorts_models_by_how_they_think() {
    let none = RequestExtra::new();
    // 思考しないモデル。
    let (p, llm) = probe_with(
        &[answer(0, N3), speed(0), answer(0, &b2_output())],
        &none,
        BUDGET,
    )
    .await;
    assert_eq!(p.thinking.as_deref(), Some("none"), "{p:?}");
    assert_eq!((p.thinking_off, p.structured_ok), (Some(true), Some(true)));
    assert_eq!((p.b2_ok, p.b2_reasoning), (Some(true), Some(0)), "{p:?}");
    assert_eq!(p.aux_thinking_off, None);
    let reqs = llm.requests();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0].generation.max_tokens, Some(64 + BUDGET));
    // 型縛りの確かめは思考の分け方を決める前なので予算を付ける。B2 の型の点検は思考しないモデルなので付けない。
    assert_eq!(budget_of(&reqs[0]), Some(u64::from(BUDGET)));
    assert_eq!(
        reqs[2].generation.max_tokens,
        Some(512),
        "no thinking budget"
    );
    assert_eq!(budget_of(&reqs[2]), None, "no thinking budget");

    // 思考を切れるモデル: 切る指定を足すと思考が消えて型に合う。
    let (p, llm) = probe_with(
        &[
            exhausted(64),
            answer(0, N3),
            speed(0),
            answer(0, &b2_output()),
        ],
        &none,
        BUDGET,
    )
    .await;
    assert_eq!(p.thinking.as_deref(), Some("off"), "{p:?}");
    assert_eq!(p.aux_thinking_off, Some(true));
    assert_eq!((p.structured_ok, p.b2_ok), (Some(true), Some(true)));
    let reqs = llm.requests();
    assert!(!reqs[0].extra.contains_key(KWARGS));
    assert!(reqs[1..].iter().all(|r| r.extra.contains_key(KWARGS)));
    assert!(probe::issues(&p).is_empty());

    // 設定に思考を残す指定がある: 切る指定を試さない (`kept`)。思考だけのモデルとして B2 の型を確かめる。
    let mut kept = RequestExtra::new();
    kept.insert(KWARGS.into(), serde_json::json!({"enable_thinking": true}));
    let (p, llm) = probe_with(
        &[answer(3, N3), speed(2), answer(4, &b2_output())],
        &kept,
        BUDGET,
    )
    .await;
    assert_eq!(p.thinking.as_deref(), Some("kept"), "{p:?}");
    assert_eq!((p.thinking_off, p.structured_ok), (Some(false), Some(true)));
    assert_eq!((p.b2_ok, p.b2_reasoning), (Some(true), Some(4)), "{p:?}");
    assert_eq!(llm.requests().len(), 3, "the off setting is not tried");
    assert!(probe::thinking_only(&p) && !probe::failed(&p));

    // 思考を切れないモデル (思考だけのモデル)。
    let (p, llm) = probe_with(
        &[
            answer(3, N3),
            answer(3, N3),
            speed(5),
            answer(6, &b2_output()),
        ],
        &none,
        BUDGET,
    )
    .await;
    assert_eq!(p.thinking.as_deref(), Some("always"), "{p:?}");
    assert_eq!(probe::thinking_of(&p), Some(Thinking::Always));
    assert_eq!(p.aux_thinking_off, Some(false));
    assert_eq!((p.thinking_off, p.structured_ok), (Some(false), Some(true)));
    assert_eq!((p.b2_ok, p.b2_reasoning), (Some(true), Some(6)), "{p:?}");
    assert!(p.gen_tps.is_some(), "the thinking counts for the speed");
    assert!(probe::issues(&p).is_empty(), "{:?}", probe::issues(&p));
    assert!(!probe::failed(&p));
    let reqs = llm.requests();
    assert_eq!(reqs.len(), 4);
    assert_eq!(reqs[0].generation.max_tokens, Some(64 + BUDGET));
    assert!(is_b2(&reqs[3]));
    assert_eq!(reqs[3].generation.max_tokens, Some(512 + BUDGET));
    assert_eq!(
        budget_of(&reqs[3]),
        Some(u64::from(BUDGET)),
        "the thinking budget is sent (AC-FR-516-5)"
    );
    assert!(
        reqs[..2]
            .iter()
            .all(|r| budget_of(r) == Some(u64::from(BUDGET)))
    );
    assert!(
        !reqs[3].extra.contains_key(KWARGS),
        "no off setting for a thinking-only model"
    );
    assert!(p.error.is_none(), "{p:?}");
    // 点検の結果に思考の本文は残らない。
    assert!(!format!("{p:?}").contains(MARK));

    // 思考の予算が 0: 思考だけのモデルは型縛りの確かめに通らず、B2 の型の点検を呼ばない (B2 を止める)。
    let (p, llm) = probe_with(&[answer(3, N3), answer(3, N3), speed(1)], &none, 0).await;
    assert_eq!(p.thinking.as_deref(), Some("always"));
    assert_eq!(
        (p.structured_ok, p.b2_ok),
        (Some(false), Some(false)),
        "{p:?}"
    );
    assert_eq!(llm.requests().len(), 3, "the B2 check is not called");
    assert_eq!(llm.requests()[0].generation.max_tokens, Some(64));
    assert!(
        llm.requests().iter().all(|r| budget_of(r).is_none()),
        "a zero budget is not sent (AC-FR-516-5)"
    );
    assert!(probe::failed(&p));

    // 設定の付け足しに思考の予算があれば、そちらを送る。
    let mut own = RequestExtra::new();
    own.insert(BUDGET_KEY.into(), serde_json::json!(64));
    let (p, llm) = probe_with(
        &[
            answer(3, N3),
            answer(3, N3),
            speed(5),
            answer(6, &b2_output()),
        ],
        &own,
        BUDGET,
    )
    .await;
    assert_eq!(p.b2_ok, Some(true), "{p:?}");
    let reqs = llm.requests();
    assert_eq!(reqs.len(), 4);
    assert!(
        reqs.iter().all(|r| budget_of(r) == Some(64)),
        "the settings win"
    );
}

/// 本文が `<think>` で始まる (サーバが思考を本文に混ぜて返す) ときは、型縛りの確かめに通らないものとし、`error` に
/// `thinking_inline` を書く。思考を切る指定で混ざらなくなれば、思考を切れるモデル (`off`) として通る。
///
/// verifies: 06 §3.3 (`thinking_inline`)
#[tokio::test]
async fn reasoning_mixed_into_the_text_fails_the_probe() {
    let none = RequestExtra::new();
    let inline = answer(0, &format!("<think>{MARK}</think>{N3}"));
    let (p, _) = probe_with(&[inline.clone(), inline.clone(), speed(0)], &none, BUDGET).await;
    assert_eq!(p.thinking.as_deref(), Some("always"), "{p:?}");
    assert_eq!(p.structured_ok, Some(false));
    assert_eq!(p.error.as_deref(), Some(probe::THINKING_INLINE));
    assert_eq!(p.b2_ok, Some(false));
    assert!(!format!("{p:?}").contains(MARK));

    let (p, _) = probe_with(
        &[inline, answer(0, N3), speed(0), answer(0, &b2_output())],
        &none,
        BUDGET,
    )
    .await;
    assert_eq!(p.thinking.as_deref(), Some("off"), "{p:?}");
    assert_eq!((p.structured_ok, p.b2_ok), (Some(true), Some(true)));
    assert_eq!(p.error, None);
}

/// 要求の付け足しのハッシュは、思考の予算が既定なら v0.5 と同じで、変えたら変わる (点検し直す)。v0.5 の点検の結果
/// (`thinking` が無い) は、通らなかったものだけを点検し直し、通ったものは `none`・`off` とみなす。
///
/// verifies: 06 §3.3 (ハッシュに思考の予算を含める・v0.5 の点検の結果)
#[test]
fn the_budget_joins_the_probe_hash_and_old_results_are_redone_once() {
    let mut extra = RequestExtra::new();
    extra.insert("x".into(), serde_json::json!(1));
    assert_eq!(
        probe::extra_hash_with(&extra, BUDGET),
        probe::extra_hash(&extra)
    );
    assert_ne!(
        probe::extra_hash_with(&extra, 4_096),
        probe::extra_hash(&extra)
    );
    let p = ModelProbeBody {
        role: "memory".into(),
        extra_hash: Some(probe::extra_hash(&extra)),
        thinking_off: Some(false),
        structured_ok: Some(false),
        ..ModelProbeBody::default()
    };
    assert!(probe::is_current(&p, &extra, BUDGET));
    assert!(!probe::is_current(&p, &extra, 4_096));
    // v0.5 で思考を切れなかった結果は点検し直す。v0.6 の結果は点検し直さない。
    assert!(probe::unclassified(&p));
    let v06 = ModelProbeBody {
        thinking: Some("always".into()),
        ..p.clone()
    };
    assert!(!probe::unclassified(&v06));
    let passed = ModelProbeBody {
        thinking_off: Some(true),
        structured_ok: Some(true),
        b2_ok: Some(true),
        ..p.clone()
    };
    assert!(!probe::unclassified(&passed));
    assert_eq!(probe::thinking_of(&passed), Some(Thinking::None));
    let auto_off = ModelProbeBody {
        aux_thinking_off: Some(true),
        ..passed
    };
    assert_eq!(probe::thinking_of(&auto_off), Some(Thinking::Off));
}

// ---- 区切りの呼び出し (04 §5.2.1) ----

/// コアを起動する前に、v0.5 の根に会話と点検の結果を書く口。
struct Seed {
    store: Arc<Store>,
    handle: WriterHandle,
    thread: Option<std::thread::JoinHandle<()>>,
    clock: Arc<ManualClock>,
    ids: Arc<UuidV7Gen>,
}

impl Seed {
    fn open(root: &Path) -> Self {
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW - 30 * MIN)));
        let (kinds, plan) = evorag_memory::v05_root();
        let (store, _) = Store::open_with(
            OpenOptions {
                data_root: root.to_path_buf(),
                evorag_version: "0.5.0".into(),
                kinds,
                clock: clock.clone(),
                ids: Arc::new(UuidV7Gen::with_seed(clock.clone(), 1)),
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
            ids: Arc::new(UuidV7Gen::with_seed(clock.clone(), 101)),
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

    /// 閉じた区切り 1 つ (往復 1 つ) のセッション。
    fn session(&self, n: usize) {
        let (s, ops) = self
            .writes()
            .create_session(&format!("話 {n}"))
            .expect("a session");
        self.write(ops);
        self.clock.advance(1_000);
        let se = self.get(KIND_SESSION, s);
        let (u, ops) = self
            .writes()
            .user_turn(&se, "私は大阪に住んでいます。")
            .expect("an utterance");
        self.write(ops);
        self.clock.advance(1_000);
        let se = self.get(KIND_SESSION, s);
        let ue = self.get(KIND_TURN, u);
        let (_, ops) = self
            .writes()
            .assistant_turn(
                &se,
                &ue,
                AssistantTurn {
                    state: TurnState::Completed,
                    text: "大阪はいい街ですね。".into(),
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

    /// chat のモデルの点検の結果 (思考だけのモデルで、型縛りと B2 の型の点検に通った)。
    fn thinking_only_probe(&self) {
        let ops = self
            .writes()
            .save_probe(
                None,
                &ModelProbeBody {
                    role: "chat".into(),
                    model_key: chat_key(),
                    build_info: "b1-test".into(),
                    structured_ok: Some(true),
                    thinking_off: Some(false),
                    aux_thinking_off: Some(false),
                    thinking: Some("always".into()),
                    b2_ok: Some(true),
                    b2_reasoning: Some(300),
                    gen_tps: Some(10.0),
                    ..ModelProbeBody::default()
                },
            )
            .expect("a probe");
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

/// `sessions` 個の閉じた区切りと、思考だけのモデルの点検の結果を書く。
fn seed(root: &Path, sessions: usize) {
    let seed = Seed::open(root);
    seed.thinking_only_probe();
    for n in 0..sessions {
        seed.session(n);
    }
}

fn config(root: &Path, at: i64, budget: u32, sleep: evorag_core::SleepConfig) -> CoreConfig {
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
        probe: evorag_core::Probe::system(),
        model_name: "test".into(),
        ignored_config: Vec::new(),
        embed: None,
        rerank: None,
        memory: MemoryConfig {
            reasoning_budget: budget,
            ..MemoryConfig::default()
        },
        // 思考を切る指定を設定に書かない (思考だけのモデルは、点検が足す指定も無い)。
        aux_request_extra: RequestExtra::new(),
        probe_models: false,
        sleep,
        memory_enabled: true,
        precompute: false,
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, (at / 1_000) as u64)),
    }
}

/// 起動して裏の処理が落ち着くまで待ち、台帳と止めた理由を返す。
async fn run_core(
    root: &Path,
    at: i64,
    budget: u32,
    llm: &ReplayClient,
) -> (Vec<(Id, LedgerBody)>, Option<evorag_core::HaltReason>) {
    let (core, _rx, _) = Core::start(
        config(root, at, budget, evorag_core::SleepConfig::immediate()),
        Arc::new(llm.clone()),
    )
    .await
    .expect("start");
    core.settle().await;
    core.settle_background().await;
    let ledgers = core.ledger_bodies();
    let halted = core.ledger_stats().halted;
    core.shutdown().await;
    (ledgers, halted)
}

/// ログを試験の中で受け取る (このバイナリの全体で 1 つ。デバッグの段まで)。
fn log_buffer() -> Arc<Mutex<Vec<u8>>> {
    static BUF: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    BUF.get_or_init(|| {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let writer = buf.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || LogWriter(writer.clone()))
            .finish();
        let _ = tracing::subscriber::set_global_default(subscriber);
        buf
    })
    .clone()
}

struct LogWriter(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogWriter {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend_from_slice(b);
        Ok(b.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// `dir` の下のすべてのファイルのバイト列に `needle` が無いこと (DB・ジャーナル・ログ・退避・書き出し)。返り値は
/// 調べたファイルの数。
fn assert_absent_under(dir: &Path, needle: &str) -> usize {
    let mut n = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let path = e.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(bytes) = std::fs::read(&path) {
                n += 1;
                assert!(
                    !bytes.windows(needle.len()).any(|w| w == needle.as_bytes()),
                    "{} carries the mark",
                    path.display()
                );
            }
        }
    }
    n
}

/// 思考だけのモデルへの B2 の要求は、思考を切る指定を含めず、生成の上限を B2 の上限 + 思考の予算にする。思考の
/// 断片は数えて捨て、台帳の最上位に `reasoning` (予算・断片の数・時間) と `extra_hash` を書く。思考の断片に入れた
/// 目印は、DB・ジャーナル・ログ・退避・書き出し・次の要求の本文・応答のターンのどこにも残らない。
///
/// verifies: AC-FR-516-2, AC-FR-516-5, AC-FR-517-1, FR-517, 04 §5.2.1 (思考だけのモデル), 06 §6.1 (思考の本文の扱い)
#[tokio::test(flavor = "multi_thread")]
async fn a_thinking_only_model_is_called_with_room_for_thinking_and_its_thinking_is_dropped() {
    let logs = log_buffer();
    let dir = TempDir::new("thinking-b2");
    let root = dir.path().join("a");
    seed(&root, 2);
    let budget = 1_000;
    let llm = server(
        8192,
        &[
            answer(3, &b2_output()),
            answer(2, &b2_output()),
            // 応答の経路の答え (思考の後に本文)。
            answer(4, "はい、覚えました。"),
        ],
    );
    let (core, mut rx, _) = Core::start(
        config(&root, NOW, budget, evorag_core::SleepConfig::immediate()),
        Arc::new(llm.clone()),
    )
    .await
    .expect("start");
    core.settle().await;
    core.settle_background().await;
    let ledgers = core.ledger_bodies();
    assert_eq!(ledgers.len(), 2, "{ledgers:?}");
    for (_, l) in &ledgers {
        assert_eq!(l.status, "complete", "{l:?}");
        let r = l.reasoning.expect("the thinking is counted");
        assert_eq!(r.budget, budget);
        assert!(r.deltas == 3 || r.deltas == 2, "{r:?}");
        assert!(l.extra_hash.is_some());
    }
    let reqs = llm.requests();
    assert_eq!(reqs.len(), 2);
    for r in &reqs {
        assert!(is_b2(r));
        assert_eq!(
            r.generation.max_tokens,
            Some(evorag_memory::b2::MAX_TOKENS + budget)
        );
        assert!(!r.extra.contains_key(KWARGS), "no off setting is added");
        assert_eq!(
            budget_of(r),
            Some(u64::from(budget)),
            "the thinking budget is sent (AC-FR-516-5)"
        );
    }

    // 応答の経路: 思考の断片は表示も保存もしない。
    core.command(Command::NewSession {
        title: "試験".into(),
    });
    let reply = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match rx.recv().await.expect("events") {
                Event::Token { text, .. } => assert!(!text.contains(MARK)),
                Event::SessionOpened { .. } => core.command(Command::Send {
                    text: "大阪に住んでいます".into(),
                    long_inputs: Vec::new(),
                }),
                Event::ResponseFinished { .. } => return,
                _ => {}
            }
        }
    })
    .await;
    assert!(reply.is_ok(), "the reply finishes");
    core.settle_background().await;
    core.shutdown().await;
    // 次の要求 (B2 の後の要求と応答の要求) の本文に目印が無い。
    assert_no_mark_in(&llm.requests());

    // 書き出し。
    let out_dir = dir.path().join("export");
    let checks = evorag_core::export_checks::ExportFilter::new();
    evorag_store::export::export(
        &root,
        &out_dir,
        &evorag_store::export::ExportOptions {
            evorag_version: "0.5.0",
            now_ms: NOW + MIN,
            exclude: &[],
            checks: &checks,
        },
    )
    .expect("export");
    // DB・ジャーナル・ログのファイル・退避・書き出しのどこにも目印が無い。
    let files = assert_absent_under(dir.path(), MARK);
    assert!(files > 3, "{files} files");
    // ログ (デバッグの段まで) にも出ない。
    let logged = logs.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let logged = String::from_utf8_lossy(&logged);
    assert!(!logged.contains(MARK), "the log carries the mark");
}

/// 本文が空で `length` で終わり思考の断片がある応答は、区切りを分けず、やり直さず、`thinking_exhausted` の `failed` の
/// 台帳を書き、続けての失敗に数える。3 区切り続くと区切りの呼び出しを止め (4 つ目は呼ばない)、要求の数は区切りの数と
/// 同じ。`doctor` の数え (呼ぶのをやめた区切り) に理由が出る。思考の予算を増やしたら呼び直す。
///
/// verifies: AC-FR-516-3, 06 §6.1 (思考で上限を使い切ったとき), 04 §5.2.1 (`needs_call` の (v0.6))
#[tokio::test(flavor = "multi_thread")]
async fn thinking_exhaustion_writes_failed_ledgers_and_halts_after_three_segments() {
    let dir = TempDir::new("thinking-exhausted");
    let root = dir.path().join("a");
    seed(&root, 4);
    let llm = server(8192, &[exhausted(40), exhausted(40), exhausted(40)]);
    let (ledgers, halted) = run_core(&root, NOW, BUDGET, &llm).await;
    let reqs = llm.requests();
    assert_eq!(
        reqs.len(),
        3,
        "one request per segment; the fourth is not called"
    );
    assert!(
        reqs.iter()
            .all(|r| r.generation.max_tokens == Some(evorag_memory::b2::MAX_TOKENS + BUDGET))
    );
    assert_eq!(ledgers.len(), 3, "{ledgers:?}");
    for (_, l) in &ledgers {
        assert_eq!(l.status, "failed");
        assert!(l.thinking_exhausted(), "{l:?}");
        assert_eq!(
            l.reasoning.map(|r| (r.budget, r.deltas)),
            Some((BUDGET, 40))
        );
        assert_eq!(l.tokens.output, 40);
    }
    assert_eq!(halted, Some(evorag_core::HaltReason::ThinkingExhausted));

    // `doctor` の数え: 理由ごとの `failed` の区切りの数。
    let report = evorag_store::inspect::with_read(&root, |r| {
        evorag_core::root_report::report(r, PromptLanguage::Ja, false, NOW + MIN)
    })
    .expect("read")
    .expect("a root");
    let census = report.ledgers.expect("ledgers are counted");
    assert_eq!(
        census.failed_by_reason,
        [("thinking_exhausted".to_owned(), 3)]
    );

    // 同じ予算で起動し直しても、失敗した区切りは呼ばない (残りの 4 つ目だけを呼ぶ)。
    let llm = server(8192, &[answer(2, &b2_output())]);
    let (ledgers, _) = run_core(&root, NOW + 2 * MIN, BUDGET, &llm).await;
    assert_eq!(llm.requests().len(), 1);
    assert_eq!(ledgers.len(), 4);
    // 思考の予算を増やしたら、思考で上限を使い切った区切りを呼び直す (要る文脈の長さ 5,632 + 予算が n_ctx の
    // 8,192 に収まる予算にする)。
    const MORE: u32 = 2_500;
    let more: Vec<String> = (0..3).map(|_| answer(2, &b2_output())).collect();
    let llm = server(8192, &more);
    let (ledgers, halted) = run_core(&root, NOW + 4 * MIN, MORE, &llm).await;
    assert_eq!(
        llm.requests().len(),
        3,
        "the exhausted segments are called again"
    );
    assert!(
        llm.requests()
            .iter()
            .all(|r| r.generation.max_tokens == Some(evorag_memory::b2::MAX_TOKENS + MORE))
    );
    assert_eq!(halted, None);
    assert!(
        ledgers.iter().all(|(_, l)| l.status == "complete"),
        "{ledgers:?}"
    );
}

/// `evorag sleep` は、呼ぶのをやめた区切り (`failed` の台帳を書いた区切り) しか残っていなければ 0 で終え、まとめに
/// 理由ごとの数を持つ。
///
/// verifies: 07 §5 (`evorag sleep` の「呼ぶのをやめた区切り」と終了コード)
#[tokio::test(flavor = "multi_thread")]
async fn the_foreground_sleep_ends_with_zero_when_only_given_up_segments_are_left() {
    let dir = TempDir::new("thinking-sleep");
    let root = dir.path().join("a");
    seed(&root, 2);
    let llm = server(8192, &[exhausted(10), answer(1, &b2_output())]);
    let (core, mut rx, _) = Core::start(
        config(
            &root,
            NOW,
            BUDGET,
            evorag_core::SleepConfig {
                enabled: false,
                idle: Duration::from_secs(3_600),
                on_battery: evorag_core::OnBattery::Normal,
                ..evorag_core::SleepConfig::default()
            },
        ),
        Arc::new(llm.clone()),
    )
    .await
    .expect("start");
    core.command(Command::Sleep);
    let summary = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Event::SleepFinished { summary } = rx.recv().await.expect("events") {
                return summary;
            }
        }
    })
    .await
    .expect("the foreground sleep ends");
    assert_eq!(summary.outcome, SleepOutcome::Done, "{summary:?}");
    assert_eq!(summary.exit_code(), 0);
    assert_eq!(summary.remaining_segments, Some(0));
    assert_eq!(
        summary.failed,
        [("thinking_exhausted".to_owned(), 1)],
        "{summary:?}"
    );
    core.shutdown().await;
}

// ---- 応答の経路 (06 §6.1 の「応答の経路」) ----

/// 応答 1 つの結果: 画面に流した本文の断片、「考えています」を知らせた回数、書いた応答、知らせ。
struct Replied {
    tokens: Vec<String>,
    thinking: usize,
    turn: evorag_types::api::TurnView,
    notice: Option<evorag_types::Message>,
}

/// 新しいセッションで `text` を送り、応答が終わるまで待つ。
async fn reply(
    core: &Core,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<Event>,
    text: &str,
) -> Replied {
    core.command(Command::NewSession {
        title: "試験".into(),
    });
    let (mut tokens, mut thinking) = (Vec::new(), 0);
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match rx.recv().await.expect("events") {
                Event::SessionOpened { .. } => core.command(Command::Send {
                    text: text.into(),
                    long_inputs: Vec::new(),
                }),
                Event::Token { text, .. } => tokens.push(text),
                Event::Thinking { .. } => thinking += 1,
                Event::ResponseFinished { turn, notice } => {
                    return Replied {
                        tokens,
                        thinking,
                        turn,
                        notice,
                    };
                }
                _ => {}
            }
        }
    })
    .await
    .expect("the reply finishes")
}

/// 書いた応答のターンの本体 (コアを閉じた後に読む)。
fn reply_bodies(root: &Path) -> Vec<evorag_memory::TurnBody> {
    let seed = Seed::open(root);
    let r = seed.store.read().expect("read");
    evorag_memory::list_sessions(&r, usize::MAX)
        .expect("sessions")
        .into_iter()
        .flat_map(|s| evorag_memory::session_turns(&r, s.envelope.id).expect("turns"))
        .map(|t| t.body)
        .filter(|t| t.role == evorag_memory::TurnRole::Assistant)
        .collect()
}

/// 思考するモデルの TTFT は最初の本文の断片までで数え、観測値に最初の思考の断片までの時間 (`reasoning_first_ms`) と
/// 思考の時間 (`thinking_ms`) を残す。思考しないモデルは書かない。本文が空のまま思考で上限を使い切った応答は、失敗の
/// ターンとして記録し、理由を知らせる (再試行しない)。
///
/// verifies: AC-FR-517-2, AC-FR-516-5, FR-517, 06 §6.1 (応答の経路の TTFT と思考で使い切った応答), 05 §3.6 (`reasoning_first_ms`・
/// `thinking_ms`)
#[tokio::test(flavor = "multi_thread")]
async fn a_thinking_reply_counts_the_ttft_to_the_first_text_and_keeps_the_thinking_time() {
    let dir = TempDir::new("thinking-ttft");
    let root = dir.path().join("a");
    let thinks = format!(
        r#"{{"events": [{{"reasoning": "{MARK}"}}, {{"wait_ms": 60}}, {{"reasoning": "{MARK}"}},
                       {{"wait_ms": 60}}, {{"delta": "答えです"}}, {{"done": {{"finish_reason": "stop"}}}}]}}"#
    );
    let llm = server(8192, &[thinks, answer(0, "はい"), exhausted(5)]);
    let (core, mut rx, _) = Core::start(
        config(&root, NOW, BUDGET, evorag_core::SleepConfig::immediate()),
        Arc::new(llm.clone()),
    )
    .await
    .expect("start");
    core.settle().await;
    let first = reply(&core, &mut rx, "考えて答えて").await;
    assert_eq!(first.turn.text, "答えです");
    assert_eq!(first.thinking, 1, "announced once");
    assert!(first.tokens.iter().all(|t| !t.contains(MARK)));
    let plain = reply(&core, &mut rx, "すぐ答えて").await;
    assert_eq!(plain.turn.text, "はい");
    assert_eq!(plain.thinking, 0);
    let used_up = reply(&core, &mut rx, "考え続けて").await;
    assert_eq!(used_up.turn.status, evorag_types::api::TurnStatus::Failed);
    assert_eq!(used_up.turn.text, "");
    assert_eq!(
        used_up.notice.map(|m| m.key),
        Some(evorag_types::MessageKey::ResponseThinkingExhausted)
    );
    core.shutdown().await;
    assert_eq!(llm.requests().len(), 3, "the used-up reply is not retried");
    assert!(
        llm.requests().iter().all(|r| budget_of(r).is_none()),
        "no thinking budget on the reply requests (AC-FR-516-5)"
    );

    let bodies = reply_bodies(&root);
    let by_text = |t: &str| {
        bodies
            .iter()
            .find(|b| b.text == t)
            .and_then(|b| b.obs.clone())
            .expect("observations")
    };
    let o = by_text("答えです");
    let first_ms = o.reasoning_first_ms.expect("time to the first thinking");
    let thinking_ms = o.thinking_ms.expect("thinking time");
    let ttft = o.prefetch.and_then(|p| p.ttft_ms).expect("ttft");
    assert!(thinking_ms >= 120, "{thinking_ms}");
    assert!(
        ttft >= first_ms + thinking_ms,
        "{ttft} {first_ms} {thinking_ms}"
    );
    let o = by_text("はい");
    assert_eq!((o.reasoning_first_ms, o.thinking_ms), (None, None));
    assert!(o.prefetch.and_then(|p| p.ttft_ms).is_some());
    let failed = bodies
        .iter()
        .find(|b| b.state == TurnState::Failed)
        .expect("the failed turn");
    assert_eq!(failed.error.as_deref(), Some("thinking_exhausted"));
    let o = failed.obs.clone().expect("observations");
    assert!(o.thinking_ms.is_some());
    assert_eq!(o.prefetch.and_then(|p| p.ttft_ms), None, "no text");
    assert!(assert_absent_under(dir.path(), MARK) > 0);
}

/// 本文が (先頭の空白を除いて) `<think>` で始まる応答は、`</think>` までを思考として除き、残りを表示し保存する (除いた
/// 分は画面にも保存にも出ない。`</think>` が来るまでは「考えています」)。本文の途中の `<think>` は除かない。
/// `</think>` が無いまま終わった応答は、失敗のターンとして記録する。
///
/// verifies: AC-FR-517-3, FR-517, 06 §6.1 (本文に混ざった思考)
#[tokio::test(flavor = "multi_thread")]
async fn a_think_head_in_the_text_is_dropped_and_an_unclosed_one_fails() {
    let dir = TempDir::new("thinking-inline");
    let root = dir.path().join("a");
    let inline = format!(
        r#"{{"events": [{{"delta": "\n<thi"}}, {{"delta": "nk>{MARK}"}}, {{"delta": "{MARK}</th"}},
                       {{"delta": "ink>\n\n本文"}}, {{"delta": "です"}}, {{"done": {{"finish_reason": "stop"}}}}]}}"#
    );
    let middle = r#"{"events": [{"delta": "式は <think> と書きます"}, {"done": {"finish_reason": "stop"}}]}"#
        .to_owned();
    let unclosed = format!(
        r#"{{"events": [{{"delta": "<think>{MARK}"}}, {{"delta": "{MARK}"}}, {{"done": {{"finish_reason": "stop"}}}}]}}"#
    );
    let llm = server(8192, &[inline, middle, unclosed]);
    let (core, mut rx, _) = Core::start(
        config(&root, NOW, BUDGET, evorag_core::SleepConfig::immediate()),
        Arc::new(llm.clone()),
    )
    .await
    .expect("start");
    core.settle().await;
    let first = reply(&core, &mut rx, "答えて").await;
    assert_eq!(first.turn.text, "本文です");
    assert_eq!(first.tokens.concat(), "本文です", "shown");
    assert_eq!(first.thinking, 1);
    let middle = reply(&core, &mut rx, "書き方は").await;
    assert_eq!(middle.turn.text, "式は <think> と書きます");
    assert_eq!(middle.thinking, 0);
    let unclosed = reply(&core, &mut rx, "答えて").await;
    assert_eq!(unclosed.turn.status, evorag_types::api::TurnStatus::Failed);
    assert_eq!(unclosed.turn.text, "");
    assert!(unclosed.tokens.is_empty(), "nothing shown");
    assert_eq!(
        unclosed.notice.map(|m| m.key),
        Some(evorag_types::MessageKey::ResponseThinkingUnclosed)
    );
    core.shutdown().await;
    assert_eq!(llm.requests().len(), 3);
    // 要求の本文にも無い。
    assert_no_mark_in(&llm.requests());

    let bodies = reply_bodies(&root);
    let o = bodies
        .iter()
        .find(|b| b.text == "本文です")
        .and_then(|b| b.obs.clone())
        .expect("observations");
    assert!(o.reasoning_first_ms.is_some() && o.thinking_ms.is_some());
    let failed = bodies
        .iter()
        .find(|b| b.state == TurnState::Failed)
        .expect("the failed turn");
    assert_eq!(failed.error.as_deref(), Some("thinking_unclosed"));
    // DB・ジャーナル・ログのどこにも目印が無い。
    assert!(assert_absent_under(dir.path(), MARK) > 0);
}
