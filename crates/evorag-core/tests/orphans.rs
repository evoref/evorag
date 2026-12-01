//! 出典の無い派生の記録の突き合わせ (03 §4.2 の規則 12、AC-NFR-307-2)。古い版 (v0.1.2) でセッションを消した
//! データ根を、記録を直接書き換えてまねる。llama-server は記録の再生で置き換える。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use evorag_core::rebind::DataRootModels;
use evorag_core::{Core, CoreConfig, PromptLanguage, RootFormat};
use evorag_llm::Generation;
use evorag_llm::replay::ReplayClient;
use evorag_memory::{
    KIND_PROPOSAL, KIND_SEGMENT, LedgerBody, ModelProbeBody, SEGMENT_CLOSE_AFTER_MS, SegmentBody,
};
use evorag_store::Read;
use evorag_store::testutil::TempDir;
use evorag_types::api::{Command, Event, TurnView};
use evorag_types::{ManualClock, Timestamp, UuidV7Gen};
use tokio::sync::mpsc::UnboundedReceiver;

const REPLY: &str = "了解です";

fn reply(text: &str) -> String {
    format!(
        r#"{{"events": [{{"delta": {}}}, {{"done": {{}}}}]}}"#,
        serde_json::to_string(text).unwrap()
    )
}

/// 応答の llama-server (スロット 2 つ)。`chats` は順に使う答え。`busy` なら応答のスロットが処理中。
fn chat(chats: &[String], busy: bool) -> ReplayClient {
    ReplayClient::from_json(&format!(
        r#"{{
          "props": {{"build_info": "b1-test", "model_path": "/m/chat.gguf", "total_slots": 2,
                     "default_generation_settings": {{"n_ctx": 8192}}}},
          "models": {{"data": [{{"id": "test", "meta": {{"n_params": 1, "size": 2, "n_vocab": 3}}}}]}},
          "chats": [{}],
          "slots": [{{"id": 0, "is_processing": {busy}}}, {{"id": 1, "is_processing": false}}]
        }}"#,
        chats.join(", ")
    ))
    .unwrap()
}

fn chat_key() -> String {
    let meta = evorag_llm::ModelMeta {
        n_params: Some(1),
        size: Some(2),
        n_vocab: Some(3),
        n_ctx_train: None,
    };
    evorag_llm::model_key("/m/chat.gguf", &meta, "test")
}

/// 起動の前に、応答のモデルの点検の結果を書いておく (型縛りを使えるか)。
fn prepare(root: &Path, structured_ok: bool) {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(1_762_640_000_000)));
    let m = DataRootModels::open(
        root,
        RootFormat::V05,
        "0.0.6",
        clock.clone(),
        Arc::new(UuidV7Gen::with_seed(clock, 3)),
    )
    .unwrap();
    m.save_probe(&ModelProbeBody {
        role: "chat".into(),
        model_key: chat_key(),
        build_info: "b1-test".into(),
        structured_ok: Some(structured_ok),
        thinking_off: Some(true),
        // v0.5 の根の chat の点検は、B2 の型の点検も含む (06 §3.3)。
        b2_ok: Some(structured_ok),
        ..ModelProbeBody::default()
    })
    .unwrap();
}

fn config(root: &Path, clock: Arc<ManualClock>) -> CoreConfig {
    CoreConfig {
        root_format: RootFormat::V05,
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
        rerank: None,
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

async fn say(core: &Core, rx: &mut UnboundedReceiver<Event>, text: &str) -> TurnView {
    core.command(Command::Send {
        text: text.into(),
        long_inputs: Vec::new(),
    });
    let ev = until(rx, |e| matches!(e, Event::ResponseFinished { .. })).await;
    core.settle().await;
    core.settle_precompute().await;
    let Some(Event::ResponseFinished { turn, .. }) = ev.last() else {
        panic!()
    };
    turn.clone()
}

fn embedder() -> ReplayClient {
    ReplayClient::from_json(
        r#"{
          "props": {"build_info": "b1-test", "model_path": "/m/emb.gguf", "total_slots": 4,
                    "default_generation_settings": {"n_ctx": 8192}},
          "models": {"data": [{"id": "emb", "meta": {"n_params": 5, "size": 9, "n_vocab": 7}}]},
          "embed": {"dim": 16}
        }"#,
    )
    .unwrap()
}

fn open(root: &Path, clock: Arc<ManualClock>, seed: u64) -> evorag_store::Store {
    let (kinds, plan) = evorag_memory::v05_root();
    evorag_store::Store::open_with(
        evorag_store::OpenOptions {
            data_root: root.to_path_buf(),
            evorag_version: "0.0.6".into(),
            kinds,
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::with_seed(clock, seed)),
            config_file: None,
        },
        plan,
    )
    .unwrap()
    .0
}

fn file_contains(file: &Path, text: &str) -> bool {
    std::fs::read(file)
        .map(|b| b.windows(text.len()).any(|w| w == text.as_bytes()))
        .unwrap_or(false)
}

const T0: i64 = 1_762_650_000_000;
const DAY: i64 = 86_400_000;
/// 消すセッションの区切りの台帳の鍵 (退避に残っていないことを、この文字で確かめる)。
const MARK: &str = "孤立した鍵の印";

/// 区切りの呼び出し (B2) の答え: 鍵 `key` だけで、単位と訂正の無い台帳。
fn b2_keys(key: &str) -> String {
    reply(&format!(
        r#"{{"keys": [{}], "units": [], "corrections": []}}"#,
        serde_json::to_string(key).unwrap()
    ))
}

/// 区切りの呼び出し (B2) の要求か (応答の型の名前で見分ける)。
fn is_b2(r: &evorag_llm::ChatRequest) -> bool {
    r.extra
        .get("response_format")
        .and_then(|f| f.pointer("/json_schema/name"))
        .and_then(|n| n.as_str())
        == Some("b2_segment")
}

/// v0.5 の根では、古い版の知らない派生の記録を、ノートと訂正の記録 (旧エンジン) の代わりに、区切りと区切りの
/// 台帳 (04 §5.2.1) で確かめる。
///
/// verifies: AC-NFR-307-2 (v0.1.2 でセッションを消した後に v0.2 で開くと、出典の無くなった派生の記録と想起への
/// 操作が DB と退避から消え、索引から除かれる。v0.1.2 で足した会話はチャンクと埋め込みが作られる)
#[tokio::test(flavor = "multi_thread")]
async fn records_left_by_an_older_version_are_cleaned_up() {
    let dir = TempDir::new("orphans");
    prepare(dir.path(), true);
    // 1. 2 つのセッションに会話し、区切りの台帳と埋め込みを作る (区切りの呼び出しは古いセッションから)。
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(T0)));
    let llm = chat(
        &[
            reply(REPLY),
            reply(REPLY),
            b2_keys(MARK),
            b2_keys("車の手入れ"),
        ],
        false,
    );
    let mut cfg = config(dir.path(), clock.clone());
    cfg.embed = Some(Arc::new(embedder()));
    let (core, mut rx, _) = Core::start(cfg, Arc::new(llm.clone())).await.unwrap();
    core.settle().await;
    // 発話の間は裏の処理を止めておく (事実の抽出が、次の応答の答えを先に使わないように)。
    core.hold(true);
    core.command(Command::NewSession {
        title: "植物".into(),
    });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    let a = say(&core, &mut rx, "モンステラの水やり").await;
    core.command(Command::NewSession {
        title: "車".into()
    });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    let b = say(&core, &mut rx, "オイル交換").await;
    clock.advance(SEGMENT_CLOSE_AFTER_MS);
    core.hold(false);
    core.settle_background().await;
    let ledgers = core.ledger_bodies();
    core.shutdown().await;
    assert_eq!(llm.remaining(), 0, "both segments were called");
    let b2: Vec<_> = llm.requests().into_iter().filter(is_b2).collect();
    assert_eq!(b2.len(), 2);
    assert!(
        b2[0]
            .messages
            .iter()
            .any(|m| m.content.contains("モンステラの水やり")),
        "the older session is called first"
    );
    assert_eq!(ledgers.len(), 2, "both ledgers were written");

    // 2. 古い版をまねる: 想起への操作を足し、その日の退避を作ってから、セッション A のターンとセッションだけを
    //    消し、セッション B に発話を足す (チャンクは作らない)。
    let added;
    {
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(T0 + DAY)));
        let store = Arc::new(open(dir.path(), clock.clone(), 31));
        let (w, h) = evorag_store::Writer::new(store.clone()).unwrap();
        let t = std::thread::spawn(move || w.run());
        let writes = evorag_memory::Writes {
            clock: &*clock,
            ids: &**store.ids(),
        };
        let (_, ops) = writes
            .recall_feedback(&evorag_memory::RecallFeedbackBody {
                op: evorag_memory::FEEDBACK_IRRELEVANT.into(),
                answer: a.id,
                target: a.reply_to.unwrap(),
                score: None,
                reranker: None,
            })
            .unwrap();
        h.submit_wait(evorag_store::WriteRequest::conversation(ops))
            .unwrap();
        store
            .daily_backup(None)
            .unwrap()
            .expect("a backup for the day");
        let (session_a, turns_a, session_b) = {
            let r = store.read().unwrap();
            let sa = evorag_memory::load_session(&r, a.session).unwrap();
            let ta: Vec<_> = evorag_memory::session_turns(&r, a.session)
                .unwrap()
                .into_iter()
                .map(|t| t.envelope.id)
                .collect();
            let sb = evorag_memory::load_session(&r, b.session).unwrap();
            (sa.envelope, ta, sb.envelope)
        };
        let mut ops = Vec::new();
        for id in turns_a {
            ops.push(evorag_store::WriteOp::Delete {
                kind: evorag_memory::KIND_TURN.into(),
                id,
            });
            ops.push(evorag_store::WriteOp::DeleteLinksOf(id));
        }
        ops.push(evorag_store::WriteOp::DeleteLookup {
            kind: evorag_memory::KIND_SESSION.into(),
            field: "updated_at".into(),
            value: evorag_store::key::OwnedPart::Int(session_a.updated_at.as_millis()),
            id: session_a.id,
        });
        ops.push(evorag_store::WriteOp::Delete {
            kind: evorag_memory::KIND_SESSION.into(),
            id: session_a.id,
        });
        ops.push(evorag_store::WriteOp::DeleteLinksOf(session_a.id));
        let (id, more) = writes.user_turn(&session_b, "古い版で足した発話").unwrap();
        ops.extend(more);
        added = id;
        h.submit_wait(evorag_store::WriteRequest::conversation(ops))
            .unwrap();
        h.shutdown();
        t.join().unwrap();
    }

    // 3. v0.2 で開き直す (同じ日。退避の整理と、足りないチャンクと埋め込みを作るのを待つ)。
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(T0 + DAY + 1_000)));
    let mut cfg = config(dir.path(), clock.clone());
    cfg.ids = Arc::new(UuidV7Gen::with_seed(clock.clone(), 41));
    cfg.embed = Some(Arc::new(embedder()));
    let (core, _rx, _) = Core::start(cfg, Arc::new(chat(&[], false))).await.unwrap();
    core.settle().await;
    core.settle_background().await;
    core.shutdown().await;

    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(T0 + DAY + 2_000)));
    let store = open(dir.path(), clock, 51);
    let r = store.read().unwrap();
    let mut segments = Vec::new();
    r.for_each(KIND_SEGMENT, |x| {
        if let Read::Ok(e) = x {
            segments.push(e.body_as::<SegmentBody>().unwrap());
        }
        true
    })
    .unwrap();
    // 残るのは、残したセッションの区切り (古い版で足した発話の区切りを含む) だけ。
    assert!(!segments.is_empty());
    assert!(
        segments.iter().all(|x| x.session == b.session),
        "only the segments of the kept session"
    );
    let mut ledgers = Vec::new();
    r.for_each(KIND_PROPOSAL, |x| {
        if let Read::Ok(e) = x {
            ledgers.push((e.id, e.body_as::<LedgerBody>().unwrap()));
        }
        true
    })
    .unwrap();
    assert_eq!(ledgers.len(), 1, "only the ledger of the kept session");
    assert!(
        ledgers[0]
            .1
            .sentences
            .iter()
            .all(|x| Some(x.turn) == b.reply_to || x.turn == b.id),
        "{:?}",
        ledgers[0].1.sentences
    );
    let mut feedback = 0;
    r.for_each(evorag_memory::KIND_RECALL_FEEDBACK, |_| {
        feedback += 1;
        true
    })
    .unwrap();
    assert_eq!(feedback, 0, "the feedback on the deleted session is gone");
    // 埋め込みの対象は、チャンクと、区切りの鍵を持つ台帳 (04 §5.5)。
    let mut targets: std::collections::HashSet<_> = ledgers.iter().map(|(id, _)| *id).collect();
    let mut added_chunks = Vec::new();
    r.for_each(evorag_memory::KIND_CHUNK, |x| {
        if let Read::Ok(e) = x {
            let c: evorag_memory::ChunkBody = e.body_as().unwrap();
            assert_ne!(c.session, a.session, "no chunk of the deleted session");
            if c.turn == added {
                added_chunks.push(e.id);
            }
            targets.insert(e.id);
        }
        true
    })
    .unwrap();
    assert!(
        !added_chunks.is_empty(),
        "the turn added by the older version is chunked"
    );
    let embeddings = evorag_memory::embedding_bodies(&r).unwrap();
    assert!(
        embeddings.iter().all(|(_, b)| targets.contains(&b.target)),
        "no embedding without its chunk or ledger"
    );
    assert!(
        embeddings
            .iter()
            .any(|(_, b)| added_chunks.contains(&b.target)),
        "the added turn is embedded"
    );
    let mut jobs = 0;
    r.for_each(evorag_memory::KIND_JOB, |_| {
        jobs += 1;
        true
    })
    .unwrap();
    assert_eq!(jobs, 0, "the purge job is done");
    let daily = dir.path().join("backups").join("daily");
    let backups: Vec<_> = std::fs::read_dir(&daily)
        .unwrap()
        .map(|e| e.unwrap().path().join("evorag.redb"))
        .collect();
    assert!(!backups.is_empty());
    for b in backups {
        assert!(!file_contains(&b, MARK), "{}", b.display());
    }
}

/// 削除の行をジャーナルに書いた後、DB に確定する前に落ちた状態 (DB のファイルを削除の前の写しに戻して作る) から
/// 開くと、ジャーナルの取り込みがターンとセッションを消し、起動時の突き合わせが残った派生の記録 (チャンク・
/// 埋め込み・区切り・区切りの台帳) を消す。
/// verifies: AC-NFR-506-2
#[tokio::test(flavor = "multi_thread")]
async fn derived_records_go_when_a_deletion_is_replayed_from_the_journal() {
    let dir = TempDir::new("orphans-journal");
    prepare(dir.path(), true);
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(T0)));
    let llm = chat(&[reply(REPLY), b2_keys(MARK)], false);
    let mut cfg = config(dir.path(), clock.clone());
    cfg.embed = Some(Arc::new(embedder()));
    let (core, mut rx, _) = Core::start(cfg, Arc::new(llm.clone())).await.unwrap();
    core.settle().await;
    core.hold(true);
    core.command(Command::NewSession {
        title: "植物".into(),
    });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    let a = say(&core, &mut rx, "モンステラの水やり").await;
    clock.advance(SEGMENT_CLOSE_AFTER_MS);
    core.hold(false);
    core.settle_background().await;
    assert_eq!(core.ledger_bodies().len(), 1, "the ledger was written");
    core.shutdown().await;
    assert_eq!(llm.remaining(), 0, "the segment was called");

    // 削除の前の DB を写しておき、v0.2 で消してから、DB だけを写しに戻す (ジャーナルには削除の行が残る)。
    let db = dir.path().join("evorag.redb");
    let before = dir.path().join("evorag.redb.before");
    std::fs::copy(&db, &before).unwrap();
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(T0 + 60_000)));
    let mut cfg = config(dir.path(), clock.clone());
    cfg.ids = Arc::new(UuidV7Gen::with_seed(clock.clone(), 61));
    let (core, mut rx, _) = Core::start(cfg, Arc::new(chat(&[], false))).await.unwrap();
    core.settle().await;
    core.command(Command::OpenSession { id: a.session });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.command(Command::DeleteSession);
    until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    core.settle().await;
    core.shutdown().await;
    std::fs::copy(&before, &db).unwrap();

    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(T0 + 120_000)));
    let mut cfg = config(dir.path(), clock.clone());
    cfg.ids = Arc::new(UuidV7Gen::with_seed(clock.clone(), 71));
    cfg.embed = Some(Arc::new(embedder()));
    let (core, _rx, _) = Core::start(cfg, Arc::new(chat(&[], false))).await.unwrap();
    core.settle().await;
    core.settle_background().await;
    assert!(core.sessions(10).iter().all(|s| s.id != a.session));
    core.shutdown().await;

    let store = open(
        dir.path(),
        Arc::new(ManualClock::new(Timestamp::from_millis(T0 + 180_000))),
        81,
    );
    let r = store.read().unwrap();
    let mut left = 0;
    for kind in [
        evorag_memory::KIND_TURN,
        evorag_memory::KIND_CHUNK,
        KIND_SEGMENT,
        KIND_PROPOSAL,
        evorag_memory::KIND_EMBEDDING,
    ] {
        r.for_each(kind, |_| {
            left += 1;
            true
        })
        .unwrap();
    }
    assert_eq!(
        left, 0,
        "no turn and no derived record of the deleted session"
    );
}

/// 消す前の退避から戻すと (restore)、開くときにジャーナルの削除の行を当て直す。当て直した削除は索引と退避の
/// 整理の job になり、戻した元の退避からも、消した本文が除かれる。
/// verifies: AC-NFR-506-2、04 §7.2 (当て直し)、03 §7.3
#[tokio::test(flavor = "multi_thread")]
async fn deletes_replayed_after_a_restore_are_purged_from_the_backups() {
    const TEXT: &str = "架空の戻した後に消える本文";
    let dir = TempDir::new("orphans-restore-purge");
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(T0)));
    let (core, mut rx, _) = Core::start(
        config(dir.path(), clock.clone()),
        Arc::new(chat(&[reply(REPLY)], false)),
    )
    .await
    .unwrap();
    core.settle().await;
    core.hold(true);
    core.command(Command::NewSession { title: "s".into() });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    let a = say(&core, &mut rx, TEXT).await;
    core.shutdown().await;
    // 消す前の DB を写しておく (戻す元の退避)。
    let db = dir.path().join("evorag.redb");
    let before = dir.path().join("evorag.redb.before");
    std::fs::copy(&db, &before).unwrap();

    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(T0 + 60_000)));
    let mut cfg = config(dir.path(), clock.clone());
    cfg.ids = Arc::new(UuidV7Gen::with_seed(clock.clone(), 41));
    let (core, mut rx, _) = Core::start(cfg, Arc::new(chat(&[], false))).await.unwrap();
    core.settle().await;
    core.command(Command::OpenSession { id: a.session });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.command(Command::DeleteSession);
    until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    core.settle().await;
    core.shutdown().await;

    // 消す前の退避から戻す (戻す元の退避も、保持している退避として残る)。
    let source = dir.path().join("backups").join("daily").join("20251101");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::copy(&before, source.join("evorag.redb")).unwrap();
    std::fs::copy(&before, &db).unwrap();
    assert!(file_contains(&source.join("evorag.redb"), TEXT));

    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(T0 + 120_000)));
    let mut cfg = config(dir.path(), clock.clone());
    cfg.ids = Arc::new(UuidV7Gen::with_seed(clock.clone(), 51));
    let (core, _rx, _) = Core::start(cfg, Arc::new(chat(&[], false))).await.unwrap();
    core.settle().await;
    assert!(core.sessions(10).iter().all(|s| s.id != a.session));
    assert_eq!(
        core.pending_cleanup_jobs(),
        0,
        "the replayed deletes are purged"
    );
    core.shutdown().await;
    assert!(
        !file_contains(&source.join("evorag.redb"), TEXT),
        "the restored-from backup no longer holds the deleted text"
    );
    let store = open(
        dir.path(),
        Arc::new(ManualClock::new(Timestamp::from_millis(T0 + 180_000))),
        61,
    );
    assert!(
        store.pending_deletes().unwrap().ids.is_empty(),
        "the store-side mark is cleared with the job"
    );
}
