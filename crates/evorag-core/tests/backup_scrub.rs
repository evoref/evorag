//! v0.5 の根の退避の写しの中の台帳の掃除 (03 §7.3、04 §7.2 の「退避」の行)。忘れるの退避の写し直しの job が、写しの
//! 台帳から忘れた値の要素を除く。llama-server は記録の再生で置き換える (09 §3.3)。会話の文と値は架空のもの。

use std::path::Path;
use std::sync::Arc;

use evorag_core::deep::{ForgetScan, Leftovers, RootCopy, forget_scan};
use evorag_core::{Core, CoreConfig, MemoryConfig, PromptLanguage};
use evorag_llm::Generation;
use evorag_llm::replay::ReplayClient;
use evorag_memory::{
    AssistantTurn, DirectiveBody, DirectiveOp, FactBody, KIND_CORRECTION, KIND_FACT, KIND_NOTE,
    KIND_PROPOSAL, KIND_SESSION, KIND_TURN, LedgerBody, ModelProbeBody, TurnState, Writes,
};
use evorag_store::testutil::{TempDir, raw_remove_meta, raw_set_meta};
use evorag_store::{
    Envelope, OpenOptions, Read, Store, WriteOp, WriteRequest, Writer, WriterHandle, meta,
};
use evorag_types::api::Event;
use evorag_types::{Clock, Id, IdGen, ManualClock, Timestamp, UuidV7Gen};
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

/// 操作の前の退避の写しの台帳 (ID と本体)。
fn backup_ledgers(root: &Path) -> Vec<(Id, LedgerBody)> {
    let backups = evorag_store::restore::list_backups(root, None);
    let daily = backups
        .iter()
        .find(|b| b.kind == evorag_store::restore::BackupKind::PreOp)
        .expect("a pre-op backup");
    let dir = TempDir::new("backup-scrub-copy");
    std::fs::copy(
        daily.dir.join(evorag_store::DB_FILE),
        dir.path().join(evorag_store::DB_FILE),
    )
    .expect("copy the backup");
    let seed = Seed::open(dir.path(), NOW + 300 * MIN, 99);
    let r = seed.store.read().expect("read");
    let mut out = Vec::new();
    r.for_each(KIND_PROPOSAL, |x| {
        if let Read::Ok(e) = x {
            out.push((e.id, e.body_as::<LedgerBody>().expect("a ledger")));
        }
        true
    })
    .expect("for each");
    out
}

/// 台帳の出力に `needle` (値か鍵の文字列) が残っているか。
fn ledger_has(b: &LedgerBody, needle: &str) -> bool {
    serde_json::to_string(&b.output)
        .expect("json")
        .contains(needle)
}

/// 忘れるの退避の写し直しの job は、v0.5 の根の退避の写しの中の台帳を、生きている DB のすべての忘れるの指示で掃除する
/// (忘れた値の単位の候補と鍵を除く)。ほかの値の要素は残る。済んだ job は消える。
///
/// verifies: 03 §7.3 (退避の写しの台帳の掃除), 04 §7.2 (「退避」の行), 09 §3 の忘れるの置き場所の表 (退避)
#[tokio::test(flavor = "multi_thread")]
async fn forget_backup_jobs_scrub_the_ledgers_in_backups() {
    let dir = TempDir::new("backup-scrub");
    let root = dir.path().to_path_buf();
    let turn = {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.probe();
        let s = seed.session("暮らし");
        let t = seed.pair(s, "私は霧ヶ丘に住んでいます。", "いい所ですね。");
        seed.pair(s, "週末は将棋を指します。", "奥が深いですね。");
        t
    };
    let llm = chat(&[output(
        &["霧ヶ丘の暮らし", "将棋の趣味"],
        &[unit(1, "residence", "霧ヶ丘"), unit(2, "hobby", "将棋")],
    )]);
    let (core, _rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    core.shutdown().await;
    // 台帳を含む退避を作る (日ごとの退避は起動のときに作られ、その日のうちは作り直さないので、操作の前の退避で)。
    {
        let seed = Seed::open(&root, NOW + MIN / 2, 8);
        seed.store.pre_op_backup("test", &[]).expect("a backup");
    }
    let before = backup_ledgers(&root);
    assert_eq!(before.len(), 1);
    assert!(ledger_has(&before[0].1, "霧ヶ丘"));

    // 伏せ字にしないで忘れる指示と、退避の写し直しの job を書く (忘れるの実行の経路は後の PR で入る)。
    {
        let seed = Seed::open(&root, NOW + MIN, 9);
        let mut d = DirectiveBody::new(DirectiveOp::Forget);
        d.entity = Some("self".into());
        d.aspect = Some("residence".into());
        d.vks = vec![seed.vk("霧ヶ丘")];
        d.norm = Some(1);
        d.turns = vec![turn];
        d.redact = false;
        let (forget, ops) = seed.writes().directive(&d).expect("a directive");
        seed.write(ops);
        let job = evorag_memory::forget_backups_job(
            &*seed.ids,
            Timestamp::from_millis(NOW + MIN),
            forget,
            Vec::new(),
        )
        .expect("a job");
        seed.write(vec![job]);
    }
    let (core, _rx) = start(&root, NOW + 2 * MIN, &chat(&[])).await;
    run_background(&core).await;
    let pending = core.pending_cleanup_jobs();
    core.shutdown().await;
    assert_eq!(pending, 0, "the forget backup job is done");
    let after = backup_ledgers(&root);
    assert_eq!(after.len(), 1);
    assert!(
        !ledger_has(&after[0].1, "霧ヶ丘"),
        "{:?}",
        after[0].1.output
    );
    assert!(ledger_has(&after[0].1, "将棋"), "the other value stays");
}

/// 退避ごと (フォルダの名前) の、区切りの鍵の埋め込み (対象の ID と値の鍵)。
type KeyEmbeddings = Vec<(String, Vec<(Id, Option<String>)>)>;

/// すべての退避の写しの中の区切りの鍵の埋め込み (単位 `segment_key`) の (台帳の ID, 鍵の値の鍵)。退避ごとに並べる。
fn backup_key_embeddings(root: &Path) -> KeyEmbeddings {
    let mut all = Vec::new();
    for b in evorag_store::restore::list_backups(root, None) {
        let dir = TempDir::new("backup-scrub-emb");
        std::fs::copy(
            b.dir.join(evorag_store::DB_FILE),
            dir.path().join(evorag_store::DB_FILE),
        )
        .expect("copy the backup");
        let seed = Seed::open(dir.path(), NOW + 300 * MIN, 98);
        let r = seed.store.read().expect("read");
        let mut out: Vec<(Id, Option<String>)> = evorag_memory::embedding_bodies(&r)
            .expect("embeddings")
            .into_iter()
            .filter(|(_, b)| b.unit == evorag_memory::UNIT_SEGMENT_KEY)
            .map(|(_, b)| (b.target, b.vk))
            .collect();
        out.sort();
        all.push((
            b.dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            out,
        ));
    }
    all
}

/// 退避の写し直しは、写しの中で掃除した台帳の、掃除で除いた区切りの鍵の埋め込み (ベクトルと値の鍵) も写しから除く。
/// 残った鍵の埋め込みは残す (v0.6)。前の写し直しが残した、今の台帳に無い鍵の埋め込みも、次の写し直しで除く。
///
/// verifies: 03 §7.3 (「v0.6 の掃除の結果の渡し方」・作りの細目 (M6.7)、退避の写しの埋め込みの掃除), 04 §7.2 (「退避」の行), 08 §6 (v0.5 の行の区切りの鍵の埋め込み)
#[tokio::test(flavor = "multi_thread")]
async fn forget_backup_jobs_drop_the_scrubbed_key_embeddings_in_backups() {
    let dir = TempDir::new("backup-scrub-keys");
    let root = dir.path().to_path_buf();
    // 区切りの鍵だけが忘れる値を持つ台帳 (単位の候補は将棋だけ。忘れる値の根拠のターンはこの区切りの外): 掃除の 4 で
    // 霧ヶ丘の鍵だけを除き、将棋の鍵は残る。
    {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.probe();
        let s = seed.session("暮らし");
        seed.pair(s, "週末は将棋を指します。", "奥が深いですね。");
    }
    let llm = chat(&[output(
        &["霧ヶ丘の暮らし", "将棋の趣味"],
        &[unit(1, "hobby", "将棋")],
    )]);
    let (core, _rx) = start(&root, NOW, &llm).await;
    run_background(&core).await;
    core.shutdown().await;
    // 台帳の 2 つの鍵の埋め込みを書いてから (埋め込みのモデルの無い構成なので、記録を直に書く)、退避を作る。
    let (ledger, kept_vk, gone_vk) = {
        let seed = Seed::open(&root, NOW + MIN / 2, 8);
        let mut ledgers = Vec::new();
        seed.store
            .read()
            .expect("read")
            .for_each(KIND_PROPOSAL, |x| {
                if let Read::Ok(e) = x {
                    ledgers.push(e.id);
                }
                true
            })
            .expect("for each");
        assert_eq!(ledgers.len(), 1);
        let ledger = ledgers[0];
        let gone_vk = seed.vk("霧ヶ丘の暮らし");
        let kept_vk = seed.vk("将棋の趣味");
        let mut made = Vec::new();
        for (i, vk) in [&gone_vk, &kept_vk].into_iter().enumerate() {
            let body = evorag_memory::EmbeddingBody {
                target: ledger,
                unit: evorag_memory::UNIT_SEGMENT_KEY.into(),
                session: Id::from_bytes([0; 16]),
                model_key: "embed-test".into(),
                dim: 2,
                key: Some(u32::try_from(i).expect("small")),
                src_rev: None,
                vk: Some(vk.clone()),
            };
            let (id, ops) = seed
                .writes()
                .embedding(&body, &[0.5, 0.5])
                .expect("an embedding");
            seed.write(ops);
            made.push(id);
        }
        seed.store.pre_op_backup("test", &[]).expect("a backup");
        // 生きている DB からは消す (退避にだけ残る埋め込み: 生きている DB の当て直しが ID を job に書かないので、写しの
        // 中の台帳の前と後からだけ求まる)。
        for id in made {
            seed.write(seed.writes().delete_embedding(id));
        }
        (ledger, kept_vk, gone_vk)
    };
    let both = {
        let mut v = vec![
            (ledger, Some(gone_vk.clone())),
            (ledger, Some(kept_vk.clone())),
        ];
        v.sort();
        v
    };
    let before = backup_key_embeddings(&root);
    let (name, _) = before
        .iter()
        .find(|(_, e)| *e == both)
        .unwrap_or_else(|| panic!("{before:?}"))
        .clone();
    // 伏せ字にしないで忘れる指示と、退避の写し直しの job を書く。
    {
        let seed = Seed::open(&root, NOW + MIN, 9);
        let mut d = DirectiveBody::new(DirectiveOp::Forget);
        d.entity = Some("self".into());
        d.aspect = Some("residence".into());
        d.vks = vec![seed.vk("霧ヶ丘")];
        d.norm = Some(1);
        d.turns = Vec::new();
        d.redact = false;
        let (forget, ops) = seed.writes().directive(&d).expect("a directive");
        seed.write(ops);
        let job = evorag_memory::forget_backups_job(
            &*seed.ids,
            Timestamp::from_millis(NOW + MIN),
            forget,
            Vec::new(),
        )
        .expect("a job");
        seed.write(vec![job]);
    }
    let (core, _rx) = start(&root, NOW + 2 * MIN, &chat(&[])).await;
    run_background(&core).await;
    let pending = core.pending_cleanup_jobs();
    core.shutdown().await;
    assert_eq!(pending, 0, "the forget backup job is done");
    let after = backup_ledgers(&root);
    assert!(
        !ledger_has(&after[0].1, "霧ヶ丘"),
        "{:?}",
        after[0].1.output
    );
    assert!(
        ledger_has(&after[0].1, "将棋の趣味"),
        "{:?}",
        after[0].1.output
    );
    let after = backup_key_embeddings(&root);
    assert!(!after.is_empty());
    // 鍵の埋め込みを持っていた退避の写しで、除いた鍵 (霧ヶ丘の暮らし) の埋め込みだけが消え、残った鍵のものは残る。
    let copy = after
        .iter()
        .find(|(n, _)| *n == name)
        .unwrap_or_else(|| panic!("{name}: {after:?}"));
    assert_eq!(copy.1, vec![(ledger, Some(kept_vk.clone()))], "{after:?}");

    // 前の写し直し (v0.5 の版) が除かずに残した埋め込みを模す: 掃除の済んだ写しに、除いた鍵の埋め込みを書き戻す。
    // 起動の印 (`forget.recheck`、v0.5 の根を v0.6 に移したときに立つ) で写し直しの job を作り直すと、写しの台帳は
    // もう変わらない (書き換えが無い) が、今の台帳の鍵に無い鍵の埋め込みとして除く (03 §7.3 の作りの細目 (M6.7))。
    let backup_dir = evorag_store::restore::list_backups(&root, None)
        .into_iter()
        .find(|b| {
            b.dir
                .file_name()
                .is_some_and(|n| n.to_string_lossy() == name)
        })
        .expect("the backup")
        .dir;
    {
        let seed = Seed::open(&root, NOW + 3 * MIN, 10);
        let body = evorag_memory::EmbeddingBody {
            target: ledger,
            unit: evorag_memory::UNIT_SEGMENT_KEY.into(),
            session: Id::from_bytes([0; 16]),
            model_key: "embed-test".into(),
            dim: 2,
            key: Some(0),
            src_rev: None,
            vk: Some(gone_vk.clone()),
        };
        let (_, ops) = seed
            .writes()
            .embedding(&body, &[0.5, 0.5])
            .expect("an embedding");
        for op in ops {
            if let evorag_store::WriteOp::Put(e) = op {
                evorag_store::testutil::raw_put_envelope(&backup_dir, &e);
            }
        }
    }
    let stale = backup_key_embeddings(&root);
    let copy = stale.iter().find(|(n, _)| *n == name).expect("the copy");
    assert_eq!(copy.1.len(), 2, "{stale:?}");
    raw_set_meta(&root, evorag_store::meta::FORGET_RECHECK, "1");
    let (core, _rx) = start(&root, NOW + 4 * MIN, &chat(&[])).await;
    run_background(&core).await;
    let pending = core.pending_cleanup_jobs();
    core.shutdown().await;
    assert_eq!(pending, 0, "the recreated job is done");
    let last = backup_key_embeddings(&root);
    let copy = last.iter().find(|(n, _)| *n == name).expect("the copy");
    assert_eq!(copy.1, vec![(ledger, Some(kept_vk.clone()))], "{last:?}");
}

/// v0.4 の事実 1 件 (値と状態。値の鍵は `vk` で求めた 16 進)。出典は持たせない (写し直しの判定は値の鍵だけを見る)。
fn v04_fact(attribute: &str, value: Option<&str>, vk: String, state: &str) -> FactBody {
    FactBody {
        subject: "self".into(),
        attribute: attribute.into(),
        value: value.map(str::to_owned),
        vk: Some(vk),
        norm: evorag_memory::NORM_V1,
        tense: "current".into(),
        valid_from: None,
        valid_to: None,
        state: state.into(),
        against: None,
        by: None,
        state_at: None,
        recorded_at: NOW - 600 * MIN,
        private: false,
        sources: Vec::new(),
    }
}

/// v0.4 の根 (v0.4.0 が書いた根) を `old` に作り、記録 `records` (種類と本体) を書いて、日次の退避を共有の置き場所
/// `shared` に作る (v0.4 が閉じるときに作る退避)。根の ID (`data_root.id`) を返す。
fn v04_backup(
    old: &Path,
    shared: &Path,
    seed: u64,
    records: &[(&str, serde_json::Value)],
) -> String {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW - 600 * MIN)));
    let ids = Arc::new(UuidV7Gen::with_seed(clock.clone(), seed));
    let (store, _) = Store::open(OpenOptions {
        data_root: old.to_path_buf(),
        evorag_version: "0.4.0".into(),
        kinds: evorag_memory::kinds_v04(),
        clock: clock.clone(),
        ids: ids.clone(),
        config_file: None,
    })
    .expect("open the v0.4 root");
    let store = Arc::new(store);
    let (writer, handle) = Writer::new(store.clone()).expect("a writer");
    let thread = std::thread::spawn(move || writer.run());
    let ops = records
        .iter()
        .map(|(kind, body)| {
            let mut e = Envelope::new(ids.next_id(), kind, 1, clock.now(), "0.4.0");
            e.set_body(body).expect("a body");
            WriteOp::Put(e)
        })
        .collect();
    handle
        .submit_wait(WriteRequest::conversation(ops))
        .expect("write the v0.4 records");
    store
        .daily_backup(Some(shared))
        .expect("a v0.4 backup")
        .expect("the daily backup is made");
    let id = store
        .meta(meta::DATA_ROOT_ID)
        .expect("meta")
        .expect("a data root id");
    handle.shutdown();
    let _ = thread.join();
    id
}

/// v0.4 の根の記録: 事実 4 件 (汐見坂・「7 月 22 日」・将棋・値を持たない `Retracted`)、汐見坂を新しい値とする訂正、
/// 往復 `exchange` のノート。値の鍵は `vk` で求める (根の忘れるの鍵が違えば、ほかの値の鍵になる)。
fn v04_records(
    vk: &dyn Fn(&str) -> String,
    session: Id,
    exchange: Id,
) -> Vec<(&'static str, serde_json::Value)> {
    let fact = |b: FactBody| (KIND_FACT, serde_json::to_value(b).expect("a fact"));
    vec![
        fact(v04_fact("residence", Some("汐見坂"), vk("汐見坂"), "live")),
        fact(v04_fact(
            "birthday",
            Some("7 月 22 日"),
            vk("7 月 22 日"),
            "live",
        )),
        fact(v04_fact("hobby", Some("将棋"), vk("将棋"), "live")),
        fact(v04_fact("residence", None, vk("汐見坂"), "retracted")),
        (
            KIND_CORRECTION,
            serde_json::json!({
                "stage": "verified", "turn": exchange, "rev": 0, "previous": null, "pattern": "move",
                "dir_old": null, "checked": true, "new": "汐見坂", "new_vk": vk("汐見坂"), "norm": 1,
            }),
        ),
        (
            KIND_NOTE,
            serde_json::json!({
                "session": session, "exchanges": [exchange], "keys": ["住まい"], "model_key": "m",
                "rules": 1, "src_revs": [], "forgets_seen": null,
            }),
        ),
    ]
}

/// 共有の置き場所の退避のうち、`data_root.id` が `root_id` (`None` は読めない) の退避ごとの v0.4 の記録の見出し
/// (`fact <値> <状態>`・`correction`・`note`)。退避は写しを読む (退避を変えない)。
fn v04_records_in(shared: &Path, root: &Path, root_id: Option<&str>) -> Vec<Vec<String>> {
    let mut all = Vec::new();
    for b in evorag_store::restore::list_backups(root, Some(shared)) {
        if b.data_root_id.as_deref() != root_id {
            continue;
        }
        let tmp = TempDir::new("backup-scrub-v04-copy");
        let file = tmp.path().join(evorag_store::DB_FILE);
        let mut out = Vec::new();
        std::fs::copy(b.dir.join(evorag_store::DB_FILE), &file).expect("copy the backup");
        evorag_store::inspect::with_db_view(&file, |v| {
            for kind in [KIND_FACT, KIND_CORRECTION, KIND_NOTE] {
                v.for_each(kind, |x| {
                    if let Read::Ok(e) = x {
                        out.push(if kind == KIND_FACT {
                            let f = e.body_as::<FactBody>().expect("a v0.4 fact");
                            format!("fact {} {}", f.value.as_deref().unwrap_or("-"), f.state)
                        } else {
                            kind.to_owned()
                        });
                    }
                    true
                })
                .expect("for each");
            }
        })
        .expect("the backup opens");
        out.sort();
        all.push(out);
    }
    all
}

/// 取り込みで作った根の `meta` (`import.source`・`import.report`・`import.old_root`) を、古い根 `old_root_id` を処分した
/// 後の形で書く (`doctor --deep` が、取り込み元の古い根の退避を見分けるため)。`false` なら消す (コアを起動する前。
/// 処分の手順は試験の外)。
fn imported_from(root: &Path, old_root_id: &str, on: bool) {
    let keys = [
        meta::IMPORT_SOURCE,
        meta::IMPORT_REPORT,
        meta::IMPORT_OLD_ROOT,
    ];
    if !on {
        for k in keys {
            raw_remove_meta(root, k);
        }
        return;
    }
    let source = serde_json::json!({
        "data_root_id": old_root_id,
        "path": root.with_file_name("evorag-v0.4-20261101T000000Z").display().to_string(),
        "journal_last_seq": 0,
        "files": 0,
        "files_sha256": "",
    });
    raw_set_meta(root, meta::IMPORT_SOURCE, &source.to_string());
    raw_set_meta(root, meta::IMPORT_REPORT, "{}");
    raw_set_meta(root, meta::IMPORT_OLD_ROOT, "disposed:2026-11-02T00:00:00Z");
}

/// 写しを作って、共有の退避の置き場所も含めて忘れた値の残りを走査する (写しは落とすと消える)。
fn deep_scan(root: &Path, shared: &Path) -> ForgetScan {
    let copy = RootCopy::open(root).expect("a copy");
    forget_scan(&copy, Some(shared), PromptLanguage::Ja).expect("scanned")
}

/// 共有の退避の置き場所 (`storage.backup_dir`) に残った v0.4 の根の退避 (古い根の処分が途中で止まったときに残りうる)
/// の事実のうち、値の鍵か、値から求めた照合の鍵が v0.5 の根の忘れるの指示の `vks` に当たるものは、忘れるの退避の
/// 写し直しで除く (印は見ない)。ほかの値の事実と、値を持たない `Retracted` の事実は残る。v0.4 の記録 (事実・訂正・
/// ノート) を除くのは、この根の退避と、取り込み元の古い根の退避だけで、同じ置き場所の無関係の v0.4 の根の退避と、
/// `data_root.id` を読めない退避の記録は、同じ値でも消さない (P1)。`doctor --deep` の退避の走査は、取り込み元の古い根
/// の退避と ID の分からない退避の事実を残りとして数え (無関係の根の退避は数えない)、写し直しの後は古い根の分が消える。
///
/// verifies: AC-FR-318-1, AC-FR-207-2, 03 §7.1 (退避と根の ID), 03 §7.3 (写し方), 03 §10.1 の (7) (退避の走査)
#[tokio::test(flavor = "multi_thread")]
async fn forget_backup_jobs_drop_forgotten_v04_facts_in_a_shared_backup_dir() {
    let dir = TempDir::new("backup-scrub-v04");
    let base = dir.path();
    let root = base.join("evorag");
    let shared = base.join("backups");
    std::fs::create_dir_all(&shared).expect("the shared backup dir");

    // v0.5 の根: 値を含む往復と、忘れるの指示 2 つ (伏せ字にしないで忘れた汐見坂 (その往復を `[非表示]` にする)・
    // 7月22日) と、退避の写し直しの job。
    let (vks, session, exchange) = {
        let seed = Seed::open(&root, NOW - 30 * MIN, 1);
        seed.probe();
        let s = seed.session("住まい");
        let t = seed.pair(s, "私は汐見坂に住んでいます。", "いい所ですね。");
        let start = u32::try_from("私は".len()).expect("short");
        let end = start + u32::try_from("汐見坂".len()).expect("short");
        for (aspect, value) in [("residence", "汐見坂"), ("birthday", "7月22日")] {
            let mut d = DirectiveBody::new(DirectiveOp::Forget);
            d.entity = Some("self".into());
            d.aspect = Some(aspect.into());
            d.vks = vec![seed.vk(value)];
            d.norm = Some(1);
            d.redact = false;
            if aspect == "residence" {
                d.turns = vec![t];
                d.hidden = vec![evorag_memory::TurnSpan {
                    turn: t,
                    rev: 0,
                    start,
                    end,
                }];
            }
            let (forget, ops) = seed.writes().directive(&d).expect("a directive");
            seed.write(ops);
            let job = evorag_memory::forget_backups_job(
                &*seed.ids,
                Timestamp::from_millis(NOW - 29 * MIN),
                forget,
                Vec::new(),
            )
            .expect("a job");
            seed.write(vec![job]);
        }
        // 空白だけが違う書き方の値は、値の鍵が違い、照合の鍵で当たる。
        assert_ne!(seed.vk("7 月 22 日"), seed.vk("7月22日"));
        let vks: std::collections::BTreeMap<String, String> = ["汐見坂", "7 月 22 日", "将棋"]
            .into_iter()
            .map(|v| (v.to_owned(), seed.vk(v)))
            .collect();
        (vks, s, t)
    };
    // 取り込み元の古い根 (v0.4) の退避が、共有の置き場所に残っている (取り込みは鍵を写すので、同じ鍵の値の鍵を持つ)。
    let ours = |v: &str| vks[v].clone();
    let old_id = v04_backup(
        &base.join("evorag-v0.4"),
        &shared,
        41,
        &v04_records(&ours, session, exchange),
    );
    // 同じ置き場所を使う、無関係の v0.4 の根 (別の鍵なので値の鍵は違うが、同じ値を持つ) の退避と、その退避の
    // `data_root.id` を読めなくした写し (どの根の退避か分からない)。
    let theirs = |_: &str| "ab".repeat(32);
    let other_id = v04_backup(
        &base.join("other-v0.4"),
        &shared,
        42,
        &v04_records(&theirs, session, exchange),
    );
    assert_ne!(other_id, old_id);
    let other_backup = evorag_store::restore::list_backups(&root, Some(&shared))
        .into_iter()
        .find(|b| b.data_root_id.as_deref() == Some(other_id.as_str()))
        .expect("the other root's backup");
    let unknown = shared.join("daily").join("unknown-root");
    std::fs::create_dir_all(&unknown).expect("a folder");
    std::fs::copy(
        other_backup.dir.join(evorag_store::DB_FILE),
        unknown.join(evorag_store::DB_FILE),
    )
    .expect("copy the backup");
    raw_remove_meta(&unknown, meta::DATA_ROOT_ID);

    let full: Vec<String> = [
        "correction",
        "fact - retracted",
        "fact 7 月 22 日 live",
        "fact 将棋 live",
        "fact 汐見坂 live",
        "note",
    ]
    .map(str::to_owned)
    .into();
    // v0.4 が作った日次の退避 (週の最初の日次なので週次にも残す)。
    let olds = v04_records_in(&shared, &root, Some(&old_id));
    let copies = olds.len();
    assert!(copies >= 1, "{olds:?}");
    assert!(olds.iter().all(|r| *r == full), "{olds:?}");
    let others = v04_records_in(&shared, &root, Some(&other_id));
    assert!(
        !others.is_empty() && others.iter().all(|r| *r == full),
        "{others:?}"
    );
    assert_eq!(v04_records_in(&shared, &root, None), vec![full.clone()]);

    // doctor --deep: 取り込み元の古い根の退避と ID の分からない退避の事実を数える。取り込んだ根でなければ、古い根の
    // 退避はほかの根の退避なので数えない。無関係の根の退避は数えない。
    let not_imported = deep_scan(&root, &shared);
    assert_eq!(
        not_imported.backups.facts,
        Leftovers {
            left: 2,
            unknown: 0
        },
        "{not_imported:?}"
    );
    imported_from(&root, &old_id, true);
    let before = deep_scan(&root, &shared);
    assert_eq!(
        before.backups.facts,
        Leftovers {
            left: 2 * copies + 2,
            unknown: 0
        },
        "{before:?}"
    );
    assert!(before.backups.any() && before.found(), "{before:?}");

    // 写し直し: 取り込み元の古い根の退避からだけ、忘れた値の事実・訂正と、`[非表示]` の往復のノートを除く。
    let mut cfg = config(&root, NOW);
    cfg.backup_dir = Some(shared.clone());
    let (core, _rx, _) = Core::start(cfg, Arc::new(chat(&[output(&["住まい"], &[])])))
        .await
        .expect("start");
    run_background(&core).await;
    let pending = core.pending_cleanup_jobs();
    core.shutdown().await;
    assert_eq!(pending, 0, "the forget backup jobs are done");
    let kept: Vec<String> = ["fact - retracted", "fact 将棋 live"]
        .map(str::to_owned)
        .into();
    assert_eq!(
        v04_records_in(&shared, &root, Some(&old_id)),
        vec![kept; copies]
    );
    // 無関係の根の退避と、ID の分からない退避の記録は消さない。
    assert_eq!(v04_records_in(&shared, &root, Some(&other_id)), others);
    assert_eq!(v04_records_in(&shared, &root, None), vec![full]);

    let after = deep_scan(&root, &shared);
    assert_eq!(
        after.backups.facts,
        Leftovers {
            left: 2,
            unknown: 0
        },
        "only the backup of an unknown root is left: {after:?}"
    );
}
