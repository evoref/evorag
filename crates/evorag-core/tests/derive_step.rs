//! 全件の導出 (B4) の sleep-time の手順 (04 §4 の手順 4、§5.3、v0.5 の根)。台帳の後に単位と導出の指紋を書き、
//! 起動時の軽い検査で記録した成分が今と合えば導き直さない。llama-server は記録の再生で置き換える (09 §3.3)。
//!
//! 会話と指示は、コアを起動する前に v0.5 の根へ直接書いておく (v0.5 の根の忘れる・private の操作は M5.4 で入る)。
//! 会話の文と値は架空のもの。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use evorag_core::{Core, CoreConfig, LedgerStats, MemoryConfig, PromptLanguage, RootFormat};
use evorag_llm::Generation;
use evorag_llm::replay::ReplayClient;
use evorag_memory::{
    AssistantTurn, DirectiveBody, DirectiveOp, KIND_SESSION, KIND_TURN, KIND_UNIT, ModelProbeBody,
    TurnState, UnitBody, UnitState, Writes,
};
use evorag_store::testutil::TempDir;
use evorag_store::{
    Envelope, OpenOptions, Read, Store, WriteOp, WriteRequest, Writer, WriterHandle, meta,
};
use evorag_types::api::{Command, Event};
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

/// 応答のモデル (記録の再生の llama-server)。`chats` は順に使う答え。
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

    /// 自分の属性 `aspect` の値 `value` の private の指示 (後継まで効く)。
    fn private(&self, aspect: &str, value: &str) -> Id {
        let mut d = DirectiveBody::new(DirectiveOp::Private);
        d.entity = Some("self".into());
        d.aspect = Some(aspect.into());
        d.vks = vec![self.vk(value)];
        let (id, ops) = self.writes().directive(&d).expect("a directive");
        self.write(ops);
        id
    }

    /// 自分の属性 `aspect` の値 `value` の忘れるの指示 (伏せ字にしない。印だけ)。
    fn forget(&self, aspect: &str, value: &str) -> Id {
        let mut d = DirectiveBody::new(DirectiveOp::Forget);
        d.entity = Some("self".into());
        d.aspect = Some(aspect.into());
        d.vks = vec![self.vk(value)];
        d.norm = Some(1);
        let (id, ops) = self.writes().directive(&d).expect("a directive");
        self.write(ops);
        id
    }

    /// 指示 `target` を解く指示 (`private_off`・`unblock`)。
    fn release(&self, op: DirectiveOp, target: Id) -> Id {
        let mut d = DirectiveBody::new(op);
        d.target = Some(target);
        let (id, ops) = self.writes().directive(&d).expect("a directive");
        self.write(ops);
        id
    }

    /// 記録した指示 (ID の順の (ID, 本体のバイト列, 封筒のバイト列))。
    fn directives(&self) -> Vec<(Id, Vec<u8>, Vec<u8>)> {
        let r = self.store.read().expect("read");
        let mut out = Vec::new();
        r.for_each(evorag_memory::KIND_DIRECTIVE, |x| {
            if let Read::Ok(e) = x {
                out.push((e.id, e.body_cbor(), e.encode(b"")));
            }
            true
        })
        .expect("for each");
        out.sort_by_key(|(id, _, _)| *id);
        out
    }

    /// 記録した単位 (ID の順)。
    fn units(&self) -> Vec<(Id, UnitBody)> {
        let r = self.store.read().expect("read");
        let mut out = Vec::new();
        r.for_each(KIND_UNIT, |x| {
            if let Read::Ok(e) = x {
                out.push((e.id, e.body_as::<UnitBody>().expect("a unit body")));
            }
            true
        })
        .expect("for each");
        out
    }

    /// 記録した導出の指紋 (`meta` の `memory.derive_fingerprint`)。
    fn fingerprint(&self) -> Option<serde_json::Value> {
        self.store
            .read()
            .expect("read")
            .meta(meta::DERIVE_FINGERPRINT)
            .expect("meta")
            .map(|s| serde_json::from_str(&s).expect("json"))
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

/// 埋め込みのサーバ (文字の bi-gram から作る決定的なベクトル)。
fn embedder() -> ReplayClient {
    ReplayClient::from_json(
        r#"{
          "props": {"build_info": "b1-test", "model_path": "/m/emb-9.gguf", "total_slots": 4,
                    "default_generation_settings": {"n_ctx": 8192}},
          "models": {"data": [{"id": "emb", "meta": {"n_params": 5, "size": 9, "n_vocab": 7}}]},
          "embed": {"dim": 64}
        }"#,
    )
    .expect("an embedder")
}

fn config(root: &Path, at: i64) -> CoreConfig {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(at)));
    let mut aux = evorag_llm::RequestExtra::new();
    aux.insert(
        "chat_template_kwargs".into(),
        serde_json::json!({"enable_thinking": false}),
    );
    CoreConfig {
        data_root: root.to_path_buf(),
        root_format: RootFormat::V05,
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

/// 起動して裏の処理が落ち着いたときの様子。
#[derive(Debug)]
struct Seen {
    stats: LedgerStats,
    keys: Vec<(Id, Vec<String>)>,
    /// 届いた `FactsChanged` (足した・置き換えた・矛盾の数)。
    notices: Vec<(usize, usize, usize)>,
}

fn drain(rx: &mut UnboundedReceiver<Event>) -> Vec<(usize, usize, usize)> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let Event::FactsChanged {
            added,
            replaced,
            contested,
        } = ev
        {
            out.push((added, replaced, contested));
        }
    }
    out
}

/// 試験の注入 (`Core::inject_derive` の引数)。
#[derive(Debug, Clone, Copy, Default)]
struct Inject {
    failures: usize,
    ops_per_write: Option<usize>,
    stale_batch: Option<usize>,
}

/// 起動して裏の処理が落ち着いたときの様子 (埋め込みのサーバと注入つき)。区切りの鍵のベクトルの行も返す。
async fn run_injected(
    root: &Path,
    at: i64,
    llm: &ReplayClient,
    embed: Option<&ReplayClient>,
    inject: Inject,
) -> (Seen, std::collections::HashSet<Id>) {
    let mut cfg = config(root, at);
    cfg.embed = embed.map(|e| Arc::new(e.clone()) as Arc<dyn evorag_llm::LlmClient>);
    let (core, mut rx, _) = Core::start(cfg, Arc::new(llm.clone()))
        .await
        .expect("start");
    // 裏の処理を止めてから注入する (起動の後の突き合わせが済む前に)。
    core.hold(true);
    core.inject_derive(inject.failures, inject.ops_per_write, inject.stale_batch);
    core.hold(false);
    core.settle().await;
    core.settle_background().await;
    let seen = Seen {
        stats: core.ledger_stats(),
        keys: core.indexed_segment_keys(),
        notices: drain(&mut rx),
    };
    let vectors = core.vector_segment_keys();
    core.shutdown().await;
    (seen, vectors)
}

async fn run_core(root: &Path, at: i64, llm: &ReplayClient) -> Seen {
    let (core, mut rx, _) = Core::start(config(root, at), Arc::new(llm.clone()))
        .await
        .expect("start");
    core.settle().await;
    core.settle_background().await;
    let seen = Seen {
        stats: core.ledger_stats(),
        keys: core.indexed_segment_keys(),
        notices: drain(&mut rx),
    };
    core.shutdown().await;
    seen
}

/// 閉じた区切り 1 つ (2 往復)。セッションの ID を返す。
fn seed_basic(root: &Path) -> Id {
    let seed = Seed::open(root, NOW - 30 * MIN, 1);
    seed.probe();
    let s = seed.session("暮らし");
    seed.pair(s, "私は京都に住んでいます。", "京都はいい街ですね。");
    seed.pair(s, "週末は将棋を指します。", "将棋は奥が深いですね。");
    s
}

fn basic_output() -> String {
    output(
        &["京都の暮らし", "将棋の趣味"],
        &[unit(1, "residence", "京都"), unit(2, "hobby", "将棋")],
    )
}

fn value_of<'u>(units: &'u [(Id, UnitBody)], aspect: &str) -> &'u UnitBody {
    &units
        .iter()
        .find(|(_, u)| u.aspect == aspect)
        .unwrap_or_else(|| panic!("no {aspect} unit in {units:?}"))
        .1
}

/// 台帳を書いた後の同じ短い待機の中で、全件の導出が単位と導出の指紋 (軽い検査の成分・数えた理由の件数と一緒に)
/// を書き、状態の行に件数だけを知らせる。起動し直しても、記録した成分が今と合うので導き直さない。
///
/// verifies: 04 §4 (手順 4・起動時の軽い検査), 04 §5.3 (導出の指紋・数えた理由・知らせ), 03 §3.1.1
/// (`memory.derive_fingerprint`)
#[tokio::test(flavor = "multi_thread")]
async fn units_are_derived_after_ledgers_and_not_again_on_restart() {
    let dir = TempDir::new("derive-basic");
    let root = dir.path().to_path_buf();
    seed_basic(&root);
    let seen = run_core(&root, NOW, &chat(&[basic_output()])).await;
    assert_eq!(seen.stats.derive_runs, 1, "{seen:?}");
    assert_eq!(seen.stats.derived_units, Some(2));
    assert_eq!(seen.notices, [(2, 0, 0)], "counts only");

    let (units, fp) = {
        let seed = Seed::open(&root, NOW + MIN, 9);
        (seed.units(), seed.fingerprint().expect("a fingerprint"))
    };
    assert_eq!(units.len(), 2, "{units:?}");
    let residence = value_of(&units, "residence");
    assert_eq!(residence.value, "京都");
    assert_eq!(residence.state, Some(UnitState::Live));
    assert!(!residence.private);
    assert_eq!(value_of(&units, "hobby").value, "将棋");
    assert_eq!(fp["v"], 1);
    assert_eq!(fp["units"], 2);
    assert_eq!(fp["fingerprint"].as_str().map(str::len), Some(64));
    assert!(fp["stamp"]["components"]["ledgers.count"].is_string());
    assert_eq!(fp["counts"]["fold"]["added"], 2, "{fp}");
    assert!(
        !fp.to_string().contains("京都"),
        "the record keeps no values: {fp}"
    );

    // 起動し直しても導き直さない (起動時の軽い検査で済む)。
    let again = run_core(&root, NOW + 2 * MIN, &chat(&[])).await;
    assert_eq!(again.stats.derive_runs, 0, "{again:?}");
    assert!(again.stats.derive_skipped >= 1, "{again:?}");
    assert!(again.notices.is_empty());
    let seed = Seed::open(&root, NOW + 3 * MIN, 10);
    assert_eq!(seed.units(), units, "the units are kept as they are");
    assert_eq!(seed.fingerprint().expect("a fingerprint"), fp);
}

/// 指示が増えたら (記録した成分の指示の件数と最大の ID が合わない)、起動の後に導き直し、private の印を付ける。
/// 台帳が増えたら、同じ短い待機の中で導き直す。
///
/// verifies: AC-FR-315-2 (指示を足した・台帳を足した), 04 §4 (起動時の軽い検査の成分), 04 §5.3 (入力を変える操作で
/// 指紋が変わる), 04 §7.5 (private の印)
#[tokio::test(flavor = "multi_thread")]
async fn a_new_directive_or_ledger_derives_again() {
    let dir = TempDir::new("derive-again");
    let root = dir.path().to_path_buf();
    seed_basic(&root);
    run_core(&root, NOW, &chat(&[basic_output()])).await;
    let before = {
        let seed = Seed::open(&root, NOW + MIN, 9);
        seed.private("residence", "京都");
        seed.fingerprint().expect("a fingerprint")
    };
    let seen = run_core(&root, NOW + 2 * MIN, &chat(&[])).await;
    assert_eq!(seen.stats.derive_runs, 1, "{seen:?}");
    let after = {
        let seed = Seed::open(&root, NOW + 3 * MIN, 10);
        let units = seed.units();
        assert!(value_of(&units, "residence").private);
        assert!(!value_of(&units, "hobby").private);
        seed.fingerprint().expect("a fingerprint")
    };
    assert_ne!(before["fingerprint"], after["fingerprint"]);

    // 新しい区切りの台帳 (別の値) で、単位が足される。
    {
        let seed = Seed::open(&root, NOW + 4 * MIN, 11);
        let s = seed.session("仕事");
        seed.pair(s, "私の仕事は看護師です。", "大切なお仕事ですね。");
    }
    let seen = run_core(
        &root,
        NOW + 40 * MIN,
        &chat(&[output(&["仕事"], &[unit(1, "occupation", "看護師")])]),
    )
    .await;
    assert_eq!(seen.stats.derive_runs, 1, "{seen:?}");
    assert_eq!(seen.stats.derived_units, Some(3));
    assert_eq!(seen.notices, [(1, 0, 0)]);
}

/// 導出で private の印を付けた単位 (後継で private になったもの) の値は、区切りの鍵から除く。区切りの鍵は導出の後に
/// 入れ替える。
///
/// verifies: 04 §5.5 (区切りの鍵の検査の導出の時点のふるい、導出の後の手順 5), 04 §7.5 (後継)
#[tokio::test(flavor = "multi_thread")]
async fn keys_matching_private_units_are_left_out() {
    let dir = TempDir::new("derive-private-keys");
    let root = dir.path().to_path_buf();
    {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.probe();
        // 趣味の別の値への private (後継まで効く)。この後に言った趣味の値も private になる。
        seed.private("hobby", "囲碁");
        let s = seed.session("暮らし");
        seed.pair(s, "私は京都に住んでいます。", "京都はいい街ですね。");
        seed.pair(s, "週末は将棋を指します。", "将棋は奥が深いですね。");
    }
    let seen = run_core(&root, NOW, &chat(&[basic_output()])).await;
    assert_eq!(seen.stats.derive_runs, 1, "{seen:?}");
    let units = Seed::open(&root, NOW + MIN, 9).units();
    assert!(value_of(&units, "hobby").private, "a successor");
    assert_eq!(seen.keys.len(), 1, "{seen:?}");
    assert_eq!(
        seen.keys[0].1,
        ["京都の暮らし"],
        "the key with the private value is screened"
    );
}

/// セッションを消すと、その台帳が無くなるので導き直し、そのセッションだけを根拠とする単位が消える。
///
/// verifies: 04 §7.1 (セッションの削除で単位を全件導き直す), 04 §5.3 (台帳の成分で指紋が変わる)
#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_session_derives_again() {
    let dir = TempDir::new("derive-delete");
    let root = dir.path().to_path_buf();
    let session = seed_basic(&root);
    let (core, mut rx, _) = Core::start(config(&root, NOW), Arc::new(chat(&[basic_output()])))
        .await
        .expect("start");
    core.settle().await;
    core.settle_background().await;
    assert_eq!(core.ledger_stats().derive_runs, 1);
    core.command(Command::OpenSession { id: session });
    core.command(Command::DeleteSession);
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("an event")
            .expect("open");
        if matches!(ev, Event::SessionDeleted { .. }) {
            break;
        }
    }
    core.settle_background().await;
    let stats = core.ledger_stats();
    core.shutdown().await;
    assert_eq!(stats.derive_runs, 2, "{stats:?}");
    assert_eq!(stats.derived_units, Some(0));
    let seed = Seed::open(&root, NOW + MIN, 9);
    assert!(seed.units().is_empty());
    assert_eq!(seed.fingerprint().expect("a fingerprint")["units"], 0);
}

/// 単位を書く途中で止まった (指紋を消した最初の依頼の後・指紋の無いまま単位の一部だけ) ときと、指紋が今の入力と
/// 合わないとき (別の版が書いた・壊れた・辞書の版が上がった) は、次の起動で導き直して同じ単位と指紋に戻る (導出は
/// 台帳と正本だけの関数)。
///
/// verifies: AC-FR-315-2 (単位を消した・辞書の版を上げた), 04 §4 (要る作り直しは状態から求める), 04 §5.3 (全件の
/// 導出を定義にする), 03 §3.4 (単位は `None` で書く)
#[tokio::test(flavor = "multi_thread")]
async fn a_crash_while_writing_units_is_derived_again() {
    let dir = TempDir::new("derive-crash");
    let root = dir.path().to_path_buf();
    seed_basic(&root);
    run_core(&root, NOW, &chat(&[basic_output()])).await;
    let units = Seed::open(&root, NOW + MIN, 9).units();
    assert_eq!(units.len(), 2);

    // 指紋が無く、単位が 1 つ欠けている (分けた書き込みの途中で止まった形)。
    {
        let seed = Seed::open(&root, NOW + 2 * MIN, 10);
        let gone = seed.get(KIND_UNIT, units[0].0);
        let mut ops = evorag_memory::unit_delete_ops(&gone);
        ops.push(WriteOp::SetDeriveFingerprint(None));
        seed.write(ops);
    }
    let seen = run_core(&root, NOW + 3 * MIN, &chat(&[])).await;
    assert_eq!(seen.stats.derive_runs, 1, "{seen:?}");
    let seed = Seed::open(&root, NOW + 4 * MIN, 11);
    assert_eq!(seed.units(), units);
    let fp = seed.fingerprint().expect("a fingerprint");
    drop(seed);

    // 指紋が今の入力と合わない (別の版が書いた・壊れた) ときも導き直す。
    {
        let seed = Seed::open(&root, NOW + 5 * MIN, 12);
        let mut wrong = fp.clone();
        wrong["fingerprint"] = serde_json::json!("0".repeat(64));
        wrong["stamp"]["components"]["ledgers.count"] = serde_json::json!("ff");
        seed.write(vec![WriteOp::SetDeriveFingerprint(Some(wrong.to_string()))]);
    }
    let seen = run_core(&root, NOW + 6 * MIN, &chat(&[])).await;
    assert_eq!(seen.stats.derive_runs, 1, "{seen:?}");
    assert!(seen.notices.is_empty(), "nothing changed: {seen:?}");
    let seed = Seed::open(&root, NOW + 7 * MIN, 13);
    assert_eq!(seed.units(), units);
    assert_eq!(seed.fingerprint().expect("a fingerprint"), fp);
    drop(seed);

    // 前の版の辞書で導いた根 (記録した成分の辞書の版が今より古い) は、起動で全件を導き直し、今の版の指紋になる。
    {
        let seed = Seed::open(&root, NOW + 8 * MIN, 14);
        let mut old = fp.clone();
        let now = evorag_memory::b3::Dictionary::bundled().version();
        let hex = |v: u32| {
            v.to_string()
                .bytes()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        assert_eq!(
            old["stamp"]["components"]["version.dictionary"],
            serde_json::json!(hex(now)),
            "{fp}"
        );
        old["stamp"]["components"]["version.dictionary"] = serde_json::json!(hex(now - 1));
        old["fingerprint"] = serde_json::json!("1".repeat(64));
        seed.write(vec![WriteOp::SetDeriveFingerprint(Some(old.to_string()))]);
    }
    let seen = run_core(&root, NOW + 9 * MIN, &chat(&[])).await;
    assert_eq!(seen.stats.derive_runs, 1, "{seen:?}");
    let seed = Seed::open(&root, NOW + 10 * MIN, 15);
    assert_eq!(seed.units(), units);
    assert_eq!(seed.fingerprint().expect("a fingerprint"), fp);
}

/// フォルダを丸ごと写す。
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create the copy");
    for e in std::fs::read_dir(from).expect("read the folder") {
        let e = e.expect("an entry");
        let target = to.join(e.file_name());
        if e.file_type().expect("a file type").is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            std::fs::copy(e.path(), &target).expect("copy a file");
        }
    }
}

/// 仕事の区切り (2 つ目のセッション) と、その B2 の答え。
fn seed_work(root: &Path) -> ReplayClient {
    let seed = Seed::open(root, NOW + 4 * MIN, 11);
    let s = seed.session("仕事");
    seed.pair(s, "私の仕事は看護師です。", "大切なお仕事ですね。");
    chat(&[output(&["仕事"], &[unit(1, "occupation", "看護師")])])
}

/// 台帳を足したのに導いていない根 (台帳を書いた後、導出の前に止まった) は、起動で全件を導き直し、同じ会話と答えを
/// 止まらずに通した根と、単位の集合・本体・導出の指紋がバイト列まで同じになる (AC-FR-315-1 と同じ結果)。
///
/// verifies: AC-FR-315-2 (台帳を足した状態で起動), 04 §4 (起動時の軽い検査), 04 §5.3
#[tokio::test(flavor = "multi_thread")]
async fn a_ledger_added_without_a_derivation_is_derived_at_startup() {
    // 1 つ目の区切りを導いた根を写して、2 つの根を同じ状態 (忘れるの鍵を含む) から始める。
    let dir = TempDir::new("derive-ledger-added");
    let root = dir.path().to_path_buf();
    seed_basic(&root);
    run_core(&root, NOW, &chat(&[basic_output()])).await;
    let whole = TempDir::new("derive-ledger-whole");
    copy_dir(&root, whole.path());

    // 止まらずに通した根。
    let work = seed_work(whole.path());
    let seen = run_core(whole.path(), NOW + 40 * MIN, &work).await;
    assert_eq!(seen.stats.derive_runs, 1, "{seen:?}");
    let (units, fp) = {
        let seed = Seed::open(whole.path(), NOW + 50 * MIN, 30);
        (seed.units(), seed.fingerprint().expect("a fingerprint"))
    };
    assert_eq!(units.len(), 3, "{units:?}");

    // 台帳を書いた後、導出が通らずに止まった根。
    let work = seed_work(&root);
    let failing = Inject {
        failures: 1_000,
        ..Inject::default()
    };
    let (seen, _) = run_injected(&root, NOW + 40 * MIN, &work, None, failing).await;
    assert_eq!(seen.stats.derive_runs, 0, "{seen:?}");
    {
        let seed = Seed::open(&root, NOW + 41 * MIN, 31);
        assert_eq!(seed.units().len(), 2, "not derived yet");
        assert_ne!(seed.fingerprint().expect("the old fingerprint"), fp);
    }
    let seen = run_core(&root, NOW + 42 * MIN, &chat(&[])).await;
    assert_eq!(seen.stats.derive_runs, 1, "{seen:?}");
    let seed = Seed::open(&root, NOW + 50 * MIN, 32);
    assert_eq!(seed.units(), units);
    assert_eq!(seed.fingerprint().expect("a fingerprint"), fp);
}

/// 退避の後に足す指示: private・忘れる (伏せ字にしない)・private の解除・もう一度の private。
fn add_directives(root: &Path, at: i64) {
    let seed = Seed::open(root, at, 40);
    let first = seed.private("residence", "京都");
    seed.forget("hobby", "将棋");
    seed.release(DirectiveOp::PrivateOff, first);
    seed.private("residence", "京都");
}

/// 根の指示・単位・導出の指紋。
type State = (
    Vec<(Id, Vec<u8>, Vec<u8>)>,
    Vec<(Id, UnitBody)>,
    serde_json::Value,
);

fn state_of(root: &Path, at: i64, seed: u64) -> State {
    let seed = Seed::open(root, at, seed);
    (
        seed.directives(),
        seed.units(),
        seed.fingerprint().expect("a fingerprint"),
    )
}

/// 退避から戻して (`restore`) ジャーナルを当て直すと、退避の後に足した指示を含めて、指示が (ID, 本体のバイト列)
/// まで元の順に戻り、単位と導出の指紋が戻す前と同じになる (台帳は退避で守る)。
///
/// verifies: AC-FR-317-4 (restore とジャーナルの当て直しで導出が同じ), 03 §10 (restore), 03 §6 (ジャーナルの取り込み)
#[tokio::test(flavor = "multi_thread")]
async fn restoring_a_backup_derives_the_same_units() {
    let dir = TempDir::new("derive-restore");
    let root = dir.path().to_path_buf();
    seed_basic(&root);
    run_core(&root, NOW, &chat(&[basic_output()])).await;
    let backup = {
        let seed = Seed::open(&root, NOW + MIN, 9);
        assert!(seed.directives().is_empty());
        seed.store.pre_op_backup("test", &[]).expect("a backup")
    };
    add_directives(&root, NOW + 2 * MIN);
    let seen = run_core(&root, NOW + 3 * MIN, &chat(&[])).await;
    assert_eq!(seen.stats.derive_runs, 1, "{seen:?}");
    let before = state_of(&root, NOW + 4 * MIN, 41);
    assert_eq!(before.0.len(), 4, "{:?}", before.0);
    assert!(value_of(&before.1, "residence").private);
    assert!(
        before.1.iter().all(|(_, u)| u.aspect != "hobby"),
        "{:?}",
        before.1
    );

    evorag_store::restore::restore(
        &root,
        &backup,
        NOW + 5 * MIN,
        None,
        &evorag_memory::carried_on_restore,
    )
    .expect("restore");
    let seen = run_core(&root, NOW + 6 * MIN, &chat(&[])).await;
    assert_eq!(seen.stats.derive_runs, 1, "{seen:?}");
    let after = state_of(&root, NOW + 7 * MIN, 42);
    assert_eq!(after.0, before.0, "the directives come back in order");
    assert_eq!(after.1, before.1, "the same units");
    assert_eq!(after.2, before.2, "the same fingerprint");
}

/// 台帳を残して DB の指示だけを失った根 (指示を書く前の DB のファイルに戻した根) は、開くときにジャーナルから指示を
/// 取り込み直し、指示・単位・導出の指紋が失う前と同じになる。
///
/// verifies: AC-FR-317-4 (DB の指示を失ってジャーナルから取り込み直しても導出が同じ), 03 §6 (ジャーナルの取り込み)
#[tokio::test(flavor = "multi_thread")]
async fn directives_lost_from_the_database_are_imported_from_the_journal() {
    let dir = TempDir::new("derive-journal-directives");
    let root = dir.path().to_path_buf();
    seed_basic(&root);
    run_core(&root, NOW, &chat(&[basic_output()])).await;
    let db = root.join(evorag_store::DB_FILE);
    let without = std::fs::read(&db).expect("the database");
    add_directives(&root, NOW + 2 * MIN);
    let seen = run_core(&root, NOW + 3 * MIN, &chat(&[])).await;
    assert_eq!(seen.stats.derive_runs, 1, "{seen:?}");
    let before = state_of(&root, NOW + 4 * MIN, 41);
    assert_eq!(before.0.len(), 4, "{:?}", before.0);

    // 台帳と単位はあるが、指示の無い DB に戻す (ジャーナルには指示の行が残る)。
    std::fs::write(&db, &without).expect("put the old database back");
    let seen = run_core(&root, NOW + 6 * MIN, &chat(&[])).await;
    assert_eq!(seen.stats.derive_runs, 1, "{seen:?}");
    assert_eq!(seen.stats.derived_units, Some(1), "{seen:?}");
    let after = state_of(&root, NOW + 7 * MIN, 42);
    assert_eq!(after.0, before.0, "the directives come back in order");
    assert_eq!(after.1, before.1, "the same units");
    assert_eq!(after.2, before.2, "the same fingerprint");
}

/// v0.4 の形式の根 (比較の台) では導かず、単位も指紋も書かない。
///
/// verifies: 08 §2.6 (旧エンジンの根は変えない)
#[tokio::test(flavor = "multi_thread")]
async fn a_v04_bench_root_is_not_derived() {
    let dir = TempDir::new("derive-v04");
    let root = dir.path().to_path_buf();
    let mut cfg = config(&root, NOW);
    cfg.root_format = RootFormat::V04Bench;
    let (core, _rx, _) = Core::start(cfg, Arc::new(chat(&[]))).await.expect("start");
    core.settle().await;
    core.settle_background().await;
    let stats = core.ledger_stats();
    core.shutdown().await;
    assert_eq!(stats.derive_runs, 0);
    assert_eq!(stats.derive_skipped, 0);
    let (kinds, plan) = (
        evorag_memory::kinds(),
        evorag_store::migrate::FormatPlan::current(),
    );
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
    let (store, _) = Store::open_with(
        OpenOptions {
            data_root: root.clone(),
            evorag_version: "0.5.0".into(),
            kinds,
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::with_seed(clock, 3)),
            config_file: None,
        },
        plan,
    )
    .expect("open the v0.4 root");
    assert_eq!(store.meta(meta::DERIVE_FINGERPRINT).expect("meta"), None);
}

/// `import-v04` で作った根では、v0.4 で今の値でなかった値の表 (`import.v04_ended`) の値が導出で `Live` になったら、
/// その値の `end` を足して導き直す (`origin` は `import`)。取り込んだターンの区切りに台帳がそろったら、照らし終えた
/// 印を書く。
///
/// verifies: 04 §7.4 (`import-v04` の `end`), 03 §12.4 (`import.v04_ended` の `end` の足し方)
#[tokio::test(flavor = "multi_thread")]
async fn values_ended_in_v04_are_ended_after_the_derivation() {
    let dir = TempDir::new("derive-import-ends");
    let root = dir.path().to_path_buf();
    seed_basic(&root);
    {
        let seed = Seed::open(&root, NOW - 20 * MIN, 5);
        let table = evorag_memory::V04Ended {
            v: evorag_memory::V04_ENDED_V,
            done: false,
            values: vec![evorag_memory::EndedValue {
                entity: "self".into(),
                aspect: "residence".into(),
                vks: vec![seed.vk("京都")],
                turn: None,
            }],
        };
        seed.write(vec![
            WriteOp::SetMetaOnce {
                key: meta::IMPORT_SOURCE.into(),
                value: serde_json::json!({"v": 1, "imported_at": NOW - 10 * MIN}).to_string(),
            },
            WriteOp::SetMetaOnce {
                key: meta::IMPORT_REPORT.into(),
                value: "{}".into(),
            },
            WriteOp::SetMetaLatest {
                key: meta::IMPORT_V04_ENDED.into(),
                value: serde_json::to_string(&table).expect("json"),
            },
        ]);
    }
    let seen = run_core(&root, NOW, &chat(&[basic_output()])).await;
    assert_eq!(seen.stats.import_ends, 1, "{seen:?}");
    assert_eq!(seen.stats.derive_runs, 1);
    let seed = Seed::open(&root, NOW + MIN, 9);
    let units = seed.units();
    assert_eq!(
        value_of(&units, "residence").state,
        Some(UnitState::Superseded),
        "the value was not current in v0.4"
    );
    assert_eq!(value_of(&units, "hobby").state, Some(UnitState::Live));
    let r = seed.store.read().expect("read");
    let mut ends = Vec::new();
    r.for_each(evorag_memory::KIND_DIRECTIVE, |x| {
        if let Read::Ok(e) = x {
            let b: DirectiveBody = e.body_as().expect("a directive");
            ends.push((b.op, b.origin));
        }
        true
    })
    .expect("for each");
    assert_eq!(ends, [("end".to_owned(), "import".to_owned())]);
    let table: evorag_memory::V04Ended = serde_json::from_str(
        &r.meta(meta::IMPORT_V04_ENDED)
            .expect("meta")
            .expect("the table"),
    )
    .expect("json");
    assert!(table.done, "the imported segment has its ledger");
    drop(r);
    drop(seed);

    // 照らし終えた後は足さず、導き直しもしない。
    let again = run_core(&root, NOW + 2 * MIN, &chat(&[])).await;
    assert_eq!(again.stats.import_ends, 0);
    assert_eq!(again.stats.derive_runs, 0, "{again:?}");
}

/// 導出が済んでいない (台帳を書いた後で導出が失敗している) 間は、区切りの鍵を入れない (根拠の位置・後継で効く
/// private は導出の印でしか当たらないため)。起動し直しても、導出が済むまでは入れない。導き終えたら、private の
/// 単位の値を除いて入れる。
///
/// verifies: 04 §5.5 (導出が済むまで区切りの鍵を入れない), 04 §7.5 (後継)
#[tokio::test(flavor = "multi_thread")]
async fn segment_keys_wait_until_the_units_are_derived() {
    let dir = TempDir::new("derive-keys-wait");
    let root = dir.path().to_path_buf();
    {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.probe();
        seed.private("hobby", "囲碁");
        let s = seed.session("暮らし");
        seed.pair(s, "私は京都に住んでいます。", "京都はいい街ですね。");
        seed.pair(s, "週末は将棋を指します。", "将棋は奥が深いですね。");
    }
    let failing = Inject {
        failures: 1_000,
        ..Inject::default()
    };
    let emb = embedder();
    let (seen, vectors) =
        run_injected(&root, NOW, &chat(&[basic_output()]), Some(&emb), failing).await;
    assert_eq!(seen.stats.derive_runs, 0, "{seen:?}");
    assert!(
        seen.keys.is_empty(),
        "no keys before the derivation: {seen:?}"
    );
    assert!(vectors.is_empty());
    let (seen, vectors) = run_injected(&root, NOW + MIN, &chat(&[]), Some(&emb), failing).await;
    assert!(seen.keys.is_empty(), "nor after a restart: {seen:?}");
    assert!(vectors.is_empty());
    assert!(Seed::open(&root, NOW + 2 * MIN, 9).units().is_empty());

    let (seen, vectors) = run_injected(
        &root,
        NOW + 3 * MIN,
        &chat(&[]),
        Some(&emb),
        Inject::default(),
    )
    .await;
    assert_eq!(seen.stats.derive_runs, 1, "{seen:?}");
    assert_eq!(seen.keys.len(), 1, "{seen:?}");
    assert_eq!(
        seen.keys[0].1,
        ["京都の暮らし"],
        "the successor value is screened"
    );
    assert!(vectors.contains(&seen.keys[0].0));
}

/// 読めない単位 (本体の形の合わない記録) があれば、区切りの鍵を外し、導出の指紋を消して導き直す。同じ ID の
/// 読めない単位は消してから書き直す。
///
/// verifies: 04 §5.5 (読めない単位でフェイルクローズ), 03 §8 (単位を消したら導き直す), 03 §4.2 の規則 6
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_unit_withdraws_keys_and_is_derived_again() {
    let dir = TempDir::new("derive-unreadable-unit");
    let root = dir.path().to_path_buf();
    seed_basic(&root);
    let first = run_core(&root, NOW, &chat(&[basic_output()])).await;
    assert_eq!(first.keys.len(), 1);
    let units = Seed::open(&root, NOW + MIN, 9).units();
    {
        let seed = Seed::open(&root, NOW + 2 * MIN, 10);
        let mut broken = seed.get(KIND_UNIT, units[0].0);
        broken
            .set_body(&serde_json::json!({"layer": 3}))
            .expect("a body");
        seed.write(vec![WriteOp::Put(broken)]);
    }
    let seen = run_core(&root, NOW + 3 * MIN, &chat(&[])).await;
    assert_eq!(seen.stats.derive_runs, 1, "{seen:?}");
    assert!(seen.stats.segment_keys_removed >= 1, "withdrawn: {seen:?}");
    assert_eq!(seen.keys, first.keys, "put back after the derivation");
    let seed = Seed::open(&root, NOW + 4 * MIN, 11);
    assert_eq!(seed.units(), units);
    assert!(seed.fingerprint().is_some());
}

/// セッションを消すと、その依頼の中で、そのセッションのターンを根拠に持つ単位と導出の指紋を消す (導出が動かなく
/// ても、消した会話の単位が残らない)。
///
/// verifies: 04 §5.2.1 (セッションを消すとき), 04 §7.1 (セッションの削除)
#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_session_removes_its_units_at_once() {
    let dir = TempDir::new("derive-delete-now");
    let root = dir.path().to_path_buf();
    let session = seed_basic(&root);
    let (core, mut rx, _) = Core::start(config(&root, NOW), Arc::new(chat(&[basic_output()])))
        .await
        .expect("start");
    core.settle().await;
    core.settle_background().await;
    assert_eq!(core.ledger_stats().derived_units, Some(2));
    core.inject_derive(1_000, None, None);
    core.command(Command::OpenSession { id: session });
    core.command(Command::DeleteSession);
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("an event")
            .expect("open");
        if matches!(ev, Event::SessionDeleted { .. }) {
            break;
        }
    }
    core.shutdown().await;
    let seed = Seed::open(&root, NOW + MIN, 9);
    assert!(seed.units().is_empty());
    assert_eq!(seed.fingerprint(), None);
    let r = seed.store.read().expect("read");
    for field in [
        evorag_memory::LOOKUP_UNIT_SRC,
        evorag_memory::LOOKUP_UNIT_EA,
    ] {
        let all = evorag_store::LookupRange::Between {
            from: None,
            to: None,
        };
        assert!(
            r.lookup(KIND_UNIT, field, &all, false, None)
                .expect("lookup")
                .is_empty(),
            "{field}"
        );
    }
}

/// 単位の書き込みを分けたとき: 2 つ目の依頼が断られても、待たずに導き直して書き終える。最後の (1 つだけの) 依頼が
/// 前提の外れで断られたら、単位も指紋も書かず、次の機会に導き直す。
///
/// verifies: 04 §5.3 (単位の書き方: 分けた依頼・最後の依頼の前提)
#[tokio::test(flavor = "multi_thread")]
async fn split_and_refused_unit_writes_are_derived_again() {
    let dir = TempDir::new("derive-split");
    let root = dir.path().to_path_buf();
    seed_basic(&root);
    let split = Inject {
        ops_per_write: Some(1),
        stale_batch: Some(1),
        ..Inject::default()
    };
    let (seen, _) = run_injected(&root, NOW, &chat(&[basic_output()]), None, split).await;
    assert_eq!(seen.stats.derive_runs, 1, "retried at once: {seen:?}");
    {
        let seed = Seed::open(&root, NOW + MIN, 9);
        assert_eq!(seed.units().len(), 2);
        assert_eq!(seed.fingerprint().expect("a fingerprint")["units"], 2);
    }

    let dir = TempDir::new("derive-stale");
    let root = dir.path().to_path_buf();
    seed_basic(&root);
    let stale = Inject {
        stale_batch: Some(0),
        ..Inject::default()
    };
    let (seen, _) = run_injected(&root, NOW, &chat(&[basic_output()]), None, stale).await;
    assert_eq!(seen.stats.derive_runs, 0, "{seen:?}");
    {
        let seed = Seed::open(&root, NOW + MIN, 9);
        assert!(seed.units().is_empty());
        assert_eq!(seed.fingerprint(), None);
    }
    let seen = run_core(&root, NOW + 2 * MIN, &chat(&[])).await;
    assert_eq!(seen.stats.derive_runs, 1, "{seen:?}");
}

/// 単位の根拠のターンが DB から無くなっていたら (古い版・取り込みの経路)、起動時の突き合わせが導出の指紋を消し、
/// 全件を導き直す。
///
/// verifies: 03 §4.2 の規則 12 (v0.5 の単位の見つけ方)
#[tokio::test(flavor = "multi_thread")]
async fn a_missing_anchor_turn_derives_again_at_startup() {
    let dir = TempDir::new("derive-rule12");
    let root = dir.path().to_path_buf();
    seed_basic(&root);
    run_core(&root, NOW, &chat(&[basic_output()])).await;
    let turn = {
        let seed = Seed::open(&root, NOW + MIN, 9);
        let units = seed.units();
        let turn = value_of(&units, "hobby").anchors[0].turn;
        seed.write(vec![
            WriteOp::Delete {
                kind: KIND_TURN.into(),
                id: turn,
            },
            WriteOp::DeleteLinksOf(turn),
        ]);
        turn
    };
    let seen = run_core(&root, NOW + 2 * MIN, &chat(&[])).await;
    assert_eq!(seen.stats.derive_runs, 1, "{seen:?}");
    // 台帳の根拠のターンが欠けたので、その台帳は有効でなくなり、単位は残らない (04 §5.2.1 の有効な台帳)。
    let seed = Seed::open(&root, NOW + 3 * MIN, 10);
    let units = seed.units();
    assert!(
        units
            .iter()
            .all(|(_, u)| u.anchors.iter().all(|a| a.turn != turn)),
        "{units:?}"
    );
    assert!(seed.fingerprint().is_some());
}

/// `import.v04_ended` に書いた値の `end` を書く `meta` の行を、取り込んだ根に書く。
fn mark_imported(seed: &Seed, imported_at: i64) {
    let table = evorag_memory::V04Ended {
        v: evorag_memory::V04_ENDED_V,
        done: false,
        values: vec![evorag_memory::EndedValue {
            entity: "self".into(),
            aspect: "residence".into(),
            vks: vec![seed.vk("京都")],
            turn: None,
        }],
    };
    seed.write(vec![
        WriteOp::SetMetaOnce {
            key: meta::IMPORT_SOURCE.into(),
            value: serde_json::json!({"v": 1, "imported_at": imported_at}).to_string(),
        },
        WriteOp::SetMetaOnce {
            key: meta::IMPORT_REPORT.into(),
            value: "{}".into(),
        },
        WriteOp::SetMetaLatest {
            key: meta::IMPORT_V04_ENDED.into(),
            value: serde_json::to_string(&table).expect("json"),
        },
    ]);
}

/// 記録した `import.v04_ended` の照らし終えた印。
fn import_done(root: &Path) -> bool {
    let seed = Seed::open(root, NOW + 5 * MIN, 20);
    let raw = seed
        .store
        .read()
        .expect("read")
        .meta(meta::IMPORT_V04_ENDED)
        .expect("meta")
        .expect("the table");
    serde_json::from_str::<evorag_memory::V04Ended>(&raw)
        .expect("json")
        .done
}

/// `import.v04_ended` の値でも、取り込みの後に言い直した値には `end` を足さない。取り込んだターンの区切りの台帳が
/// `failed` なら、照らし終えた印を立てない。
///
/// verifies: 04 §7.4 (`import-v04` の `end` の照らし方)
#[tokio::test(flavor = "multi_thread")]
async fn import_ends_skip_restated_values_and_wait_for_complete_ledgers() {
    // 取り込んだ時点が会話より前 (会話は取り込みの後に言い直した値)。
    let dir = TempDir::new("derive-import-restated");
    let root = dir.path().to_path_buf();
    seed_basic(&root);
    mark_imported(&Seed::open(&root, NOW - 20 * MIN, 5), NOW - 60 * MIN);
    let seen = run_core(&root, NOW, &chat(&[basic_output()])).await;
    assert_eq!(seen.stats.import_ends, 0, "{seen:?}");
    let units = Seed::open(&root, NOW + MIN, 9).units();
    assert_eq!(value_of(&units, "residence").state, Some(UnitState::Live));

    // 取り込んだターンの区切りの台帳が `failed` (型が合わない出力が 2 回)。
    let dir = TempDir::new("derive-import-failed");
    let root = dir.path().to_path_buf();
    seed_basic(&root);
    mark_imported(&Seed::open(&root, NOW - 20 * MIN, 5), NOW - 10 * MIN);
    let seen = run_core(&root, NOW, &chat(&[out("not json"), out("not json")])).await;
    assert_eq!(seen.stats.import_ends, 0, "{seen:?}");
    assert!(
        !import_done(&root),
        "a failed ledger does not settle the table"
    );
}
