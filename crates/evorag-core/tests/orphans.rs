//! 出典の無い派生の記録の突き合わせ (03 §4.2 の規則 12、AC-NFR-307-2)。古い版 (v0.1.2) でセッションを消した
//! データ根を、記録を直接書き換えてまねる。llama-server は記録の再生で置き換える。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use evorag_core::rebind::DataRootModels;
use evorag_core::{Core, CoreConfig, PromptLanguage};
use evorag_llm::Generation;
use evorag_llm::replay::ReplayClient;
use evorag_memory::{KIND_NOTE, ModelProbeBody, NoteBody, SEGMENT_QUIET_MS};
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
        evorag_core::RootFormat::V04Bench,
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
        ..ModelProbeBody::default()
    })
    .unwrap();
}

fn config(root: &Path, clock: Arc<ManualClock>) -> CoreConfig {
    CoreConfig {
        root_format: evorag_core::RootFormat::V04Bench,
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

#[allow(dead_code)]
fn notes(root: &Path) -> Vec<NoteBody> {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(0)));
    let (store, _) = evorag_store::Store::open(evorag_store::OpenOptions {
        data_root: root.to_path_buf(),
        evorag_version: "0.0.6".into(),
        kinds: evorag_memory::kinds(),
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, 1)),
        config_file: None,
    })
    .unwrap();
    let rtx = store.read().unwrap();
    let mut out = Vec::new();
    rtx.for_each(KIND_NOTE, |r| {
        if let Read::Ok(e) = r {
            out.push(e.body_as().unwrap());
        }
        true
    })
    .unwrap();
    out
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
    evorag_store::Store::open(evorag_store::OpenOptions {
        data_root: root.to_path_buf(),
        evorag_version: "0.0.6".into(),
        kinds: evorag_memory::kinds(),
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, seed)),
        config_file: None,
    })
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
/// 消すセッションのノートの鍵 (退避に残っていないことを、この文字で確かめる)。
const MARK: &str = "孤立した鍵の印";

/// verifies: AC-NFR-307-2 (v0.1.2 でセッションを消した後に v0.2 で開くと、出典の無くなった派生の記録と想起への
/// 操作が DB と退避から消え、索引から除かれる。v0.1.2 で足した会話はチャンクと埋め込みが作られる)
#[tokio::test(flavor = "multi_thread")]
async fn records_left_by_an_older_version_are_cleaned_up() {
    let dir = TempDir::new("orphans");
    prepare(dir.path(), true);
    // 1. v0.2 で 2 つのセッションに会話し、ノートと埋め込みを作る (ノートは新しいセッションから作る)。
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(T0)));
    let keys_b = reply(r#"{"keys": ["車の手入れ"]}"#);
    let keys_a = reply(&format!(r#"{{"keys": ["{MARK}"]}}"#));
    // 事実の抽出 (04 §5.2.1) は、ノートの後に 2 つの発話を 1 つの束で送る (候補なし)。
    let no_facts = reply(r#"{"c": []}"#);
    let llm = chat(
        &[reply(REPLY), reply(REPLY), keys_b, keys_a, no_facts],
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
    clock.advance(SEGMENT_QUIET_MS);
    core.hold(false);
    core.settle_background().await;
    core.shutdown().await;
    assert_eq!(llm.remaining(), 0, "both notes were made");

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
        // 訂正の記録 (04 §6、v0.3) も古い版は知らない。消すセッションの発話の候補と、残るセッションの検証済みの
        // 候補を置く。
        let pattern = evorag_memory::PatternMatch {
            pattern: "{old}じゃなくて{new}".into(),
            dir_old: Some("見本".into()),
            dir_new: MARK.into(),
        };
        let kept_pattern = evorag_memory::PatternMatch {
            dir_new: "残る値".into(),
            ..pattern.clone()
        };
        let kept =
            evorag_memory::CorrectionBody::candidate(b.reply_to.unwrap(), 0, None, &kept_pattern)
                .checked(&evorag_memory::Verdict::Rejected(
                    evorag_memory::Rejection::Direction,
                ));
        for body in [
            evorag_memory::CorrectionBody::candidate(a.reply_to.unwrap(), 0, None, &pattern),
            kept,
        ] {
            let ops = evorag_memory::candidate_ops(
                &store.read().unwrap(),
                &**store.ids(),
                Timestamp::from_millis(T0 + DAY),
                &body,
            )
            .unwrap()
            .expect("the turn is there");
            h.submit_wait(evorag_store::WriteRequest::background(ops))
                .unwrap();
        }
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
    let mut notes = Vec::new();
    r.for_each(KIND_NOTE, |x| {
        if let Read::Ok(e) = x {
            notes.push((e.id, e.body_as::<NoteBody>().unwrap()));
        }
        true
    })
    .unwrap();
    assert_eq!(notes.len(), 1, "only the note of the kept session");
    assert_eq!(notes[0].1.session, b.session);
    let mut feedback = 0;
    r.for_each(evorag_memory::KIND_RECALL_FEEDBACK, |_| {
        feedback += 1;
        true
    })
    .unwrap();
    assert_eq!(feedback, 0, "the feedback on the deleted session is gone");
    let mut corrections = Vec::new();
    r.for_each(evorag_memory::KIND_CORRECTION, |x| {
        if let Read::Ok(e) = x {
            corrections.push(e.body_as::<evorag_memory::CorrectionBody>().unwrap());
        }
        true
    })
    .unwrap();
    assert_eq!(
        corrections.len(),
        1,
        "the correction on the deleted session is gone; one whose source turn remains is kept"
    );
    assert_eq!(Some(corrections[0].turn), b.reply_to);
    let mut targets: std::collections::HashSet<_> = notes.iter().map(|(id, _)| *id).collect();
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
        "no embedding without its chunk or note"
    );
    assert!(
        embeddings
            .iter()
            .any(|(_, b)| added_chunks.contains(&b.target)),
        "the added turn is embedded"
    );
    // 残るのは事実の抽出の進み具合 (04 §5.2.1) だけ。
    let mut jobs = 0;
    r.for_each(evorag_memory::KIND_JOB, |x| {
        if let Read::Ok(e) = x
            && e.body_as::<evorag_memory::JobBody>().unwrap().task
                != evorag_memory::JOB_EXTRACT_FACTS
        {
            jobs += 1;
        }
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
/// 開くと、ジャーナルの取り込みがターンとセッションを消し、起動時の突き合わせが残った派生の記録を消す。
/// verifies: AC-NFR-506-2
#[tokio::test(flavor = "multi_thread")]
async fn derived_records_go_when_a_deletion_is_replayed_from_the_journal() {
    let dir = TempDir::new("orphans-journal");
    prepare(dir.path(), true);
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(T0)));
    let llm = chat(
        &[
            reply(REPLY),
            reply(&format!(r#"{{"keys": ["{MARK}"]}}"#)),
            reply(r#"{"c": []}"#),
        ],
        false,
    );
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
    clock.advance(SEGMENT_QUIET_MS);
    core.hold(false);
    core.settle_background().await;
    core.shutdown().await;
    assert_eq!(llm.remaining(), 0, "the note was made");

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
        evorag_memory::KIND_NOTE,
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

/// 新しいセッションを開き、その ID を返す。
async fn open_new_session(core: &Core, rx: &mut UnboundedReceiver<Event>) -> evorag_types::Id {
    core.command(Command::NewSession { title: "s".into() });
    let ev = until(rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    let Some(Event::SessionOpened { session, .. }) = ev.last() else {
        panic!()
    };
    session.id
}

/// 発話し、事実の抽出と統合を終えるまで待つ。発話のターンの ID を返す。
async fn say_and_extract(
    core: &Core,
    rx: &mut UnboundedReceiver<Event>,
    text: &str,
) -> evorag_types::Id {
    core.hold(true);
    let turn = say(core, rx, text).await;
    core.hold(false);
    core.settle_background().await;
    turn.reply_to.expect("an answer to the utterance")
}

/// 古い版 (事実を知らない版) でセッションを消した後に開くと、出典のターンの一部が無い事実はその出典を外し、
/// すべて無い事実は消して、退避と索引からも除く (04 §5.3 の「出典の無い事実の掃除」、03 §4.2 の規則 12)。
/// verifies: AC-FR-309-3 (古い版で消したセッションの分を、規則 12 の経路で)
#[tokio::test(flavor = "multi_thread")]
async fn facts_left_by_an_older_version_lose_the_deleted_sources() {
    let dir = TempDir::new("orphans-facts");
    prepare(dir.path(), true);
    // 1. 2 つのセッションで事実を作る。猫の事実は両方のセッションに出典を持つ。
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(T0)));
    let two_facts = reply(
        r#"{"c": [
        {"t": 1, "s": "self", "a": "residence", "v": "大阪", "e": "私は大阪に住んでいて", "m": "fact", "tn": "current", "old": ""},
        {"t": 1, "s": "self", "a": "pet", "v": "猫", "e": "猫を飼っています", "m": "fact", "tn": "current", "old": ""}]}"#,
    );
    let pet = reply(
        r#"{"c": [{"t": 1, "s": "self", "a": "pet", "v": "猫",
        "e": "猫を飼っています", "m": "fact", "tn": "current", "old": ""}]}"#,
    );
    let llm = chat(&[reply(REPLY), two_facts, reply(REPLY), pet], false);
    let (core, mut rx, _) = Core::start(config(dir.path(), clock.clone()), Arc::new(llm.clone()))
        .await
        .unwrap();
    core.settle().await;
    let a = open_new_session(&core, &mut rx).await;
    say_and_extract(&core, &mut rx, "私は大阪に住んでいて、猫を飼っています").await;
    open_new_session(&core, &mut rx).await;
    let b1 = say_and_extract(&core, &mut rx, "今も猫を飼っています").await;
    assert_eq!(core.indexed_fact_keys(), 2);
    core.shutdown().await;
    assert_eq!(llm.remaining(), 0);

    // 2. 古い版をまねる: 事実を含む退避を作り、セッション A のターンとセッションだけを消す (事実は残る)。
    let backup;
    {
        let store = Arc::new(open(dir.path(), clock.clone(), 31));
        backup = store
            .pre_op_backup("test", &[])
            .unwrap()
            .join(evorag_store::DB_FILE);
        assert!(file_contains(&backup, "residence"));
        let (w, h) = evorag_store::Writer::new(store.clone()).unwrap();
        let t = std::thread::spawn(move || w.run());
        let mut ops = Vec::new();
        {
            let r = store.read().unwrap();
            let session = evorag_memory::load_session(&r, a).unwrap().envelope;
            for turn in evorag_memory::session_turns(&r, a).unwrap() {
                ops.push(evorag_store::WriteOp::Delete {
                    kind: evorag_memory::KIND_TURN.into(),
                    id: turn.envelope.id,
                });
                ops.push(evorag_store::WriteOp::DeleteLinksOf(turn.envelope.id));
            }
            ops.push(evorag_store::WriteOp::DeleteLookup {
                kind: evorag_memory::KIND_SESSION.into(),
                field: "updated_at".into(),
                value: evorag_store::key::OwnedPart::Int(session.updated_at.as_millis()),
                id: a,
            });
            ops.push(evorag_store::WriteOp::Delete {
                kind: evorag_memory::KIND_SESSION.into(),
                id: a,
            });
            ops.push(evorag_store::WriteOp::DeleteLinksOf(a));
        }
        h.submit_wait(evorag_store::WriteRequest::conversation(ops))
            .unwrap();
        h.shutdown();
        t.join().unwrap();
    }

    // 3. 開き直す (起動時の突き合わせと、退避の整理を待つ)。
    let mut cfg = config(dir.path(), clock.clone());
    cfg.ids = Arc::new(UuidV7Gen::with_seed(clock.clone(), 41));
    let (core, _rx, _) = Core::start(cfg, Arc::new(chat(&[], false))).await.unwrap();
    core.settle().await;
    core.settle_background().await;
    assert_eq!(core.indexed_fact_keys(), 1);
    core.shutdown().await;

    let store = open(dir.path(), clock, 51);
    let r = store.read().unwrap();
    let facts = evorag_memory::load_facts(&r).unwrap().set.facts;
    assert_eq!(facts.len(), 1, "{facts:?}");
    assert_eq!(facts[0].attribute, "pet");
    let sources: Vec<_> = facts[0].sources.iter().map(|s| s.turn).collect();
    assert_eq!(sources, [b1], "the deleted source is taken off");
    let mut purges = 0;
    r.for_each(evorag_memory::KIND_JOB, |x| {
        if let Read::Ok(e) = x
            && e.body_as::<evorag_memory::JobBody>().unwrap().task
                == evorag_memory::JOB_PURGE_BACKUPS
        {
            purges += 1;
        }
        true
    })
    .unwrap();
    assert_eq!(purges, 0, "the purge job is done");
    assert!(
        !file_contains(&backup, "residence"),
        "the orphaned fact left the backup"
    );
    assert!(file_contains(&backup, "pet"), "the kept fact stays");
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
