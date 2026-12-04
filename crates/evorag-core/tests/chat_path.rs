//! ヘッドレスのチャット経路の試験 (04 §3、06 §3・§7)。llama-server は記録の再生で置き換える (09 §3.3)。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use evorag_core::{Core, CoreConfig, PromptLanguage, StartError};
use evorag_llm::replay::ReplayClient;
use evorag_llm::{Generation, Role};
use evorag_store::testutil::TempDir;
use evorag_types::api::{Command, Event, TurnStatus};
use evorag_types::{ManualClock, MessageKey, Timestamp, UuidV7Gen};
use tokio::sync::mpsc::UnboundedReceiver;

fn cassette(n_ctx: u32, chats: &str) -> ReplayClient {
    ReplayClient::from_json(&format!(
        r#"{{
          "props": {{"build_info": "b1-test", "model_path": "/m/test.gguf", "total_slots": 2,
                     "default_generation_settings": {{"n_ctx": {n_ctx}}}}},
          "models": {{"data": [{{"id": "test", "meta": {{"n_params": 1, "size": 2, "n_vocab": 3}}}}]}},
          "chats": [{chats}]
        }}"#
    ))
    .unwrap()
}

const HELLO: &str = r#"{"events": [{"delta": "こん"}, {"delta": "にち"}, {"delta": "は"}, {"done": {"finish_reason": "stop"}}]}"#;
const OK: &str = r#"{"events": [{"delta": "了解"}, {"done": {}}]}"#;
const HANG: &str = r#"{"events": [{"delta": "考え"}, {"hang": true}]}"#;
const CUT: &str = r#"{"events": [{"delta": "途中"}, {"cut": "connection reset"}]}"#;

fn config(root: &Path, lang: PromptLanguage) -> CoreConfig {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(1_762_650_000_000)));
    CoreConfig {
        root_format: evorag_core::RootFormat::V05,
        data_root: root.to_path_buf(),
        config_file: None,
        evorag_version: "0.0.3".into(),
        prompt_language: lang,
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
        ids: Arc::new(UuidV7Gen::with_seed(clock, 5)),
    }
}

async fn start(root: &Path, llm: &ReplayClient) -> (Core, UnboundedReceiver<Event>) {
    let (core, rx, _) = Core::start(config(root, PromptLanguage::Ja), Arc::new(llm.clone()))
        .await
        .unwrap();
    (core, rx)
}

/// `pred` に合うイベントまで集める。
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

/// 範囲 1 つの並び (clippy の single_range_in_vec_init を避ける)。
fn one(r: std::ops::Range<usize>) -> Vec<std::ops::Range<usize>> {
    vec![r]
}

fn finished(ev: &Event) -> bool {
    matches!(ev, Event::ResponseFinished { .. })
}

async fn new_session(core: &Core, rx: &mut UnboundedReceiver<Event>) {
    core.command(Command::NewSession {
        title: "試験".into(),
    });
    until(rx, |e| matches!(e, Event::SessionOpened { .. })).await;
}

/// verifies: AC-FR-101-1, AC-FR-508-1, AC-FR-501-1
#[tokio::test(flavor = "multi_thread")]
async fn tokens_arrive_in_order_and_the_reply_is_saved_with_the_model_key() {
    let dir = TempDir::new("core-hello");
    let llm = cassette(8192, HELLO);
    let (core, mut rx, report) = Core::start(
        config(dir.path(), PromptLanguage::Ja),
        Arc::new(llm.clone()),
    )
    .await
    .unwrap();
    assert_eq!((report.server.n_ctx, report.server.total_slots), (8192, 2));
    new_session(&core, &mut rx).await;
    core.command(Command::Send {
        text: "こんにちは".into(),
        long_inputs: Vec::new(),
    });
    let events = until(&mut rx, finished).await;

    let tokens: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Event::Token { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(tokens, ["こん", "にち", "は"]);
    // 起動の後の裏の処理の知らせが先に届くことがあるので、先頭ではなく、発話の保存が最初のトークンより
    // 前に来ることを確かめる。
    let saved = events
        .iter()
        .position(|e| matches!(e, Event::UserTurnSaved { .. }))
        .expect("the user turn is saved");
    let first_token = events
        .iter()
        .position(|e| matches!(e, Event::Token { .. }))
        .expect("tokens arrive");
    assert!(saved < first_token, "{events:?}");
    let Some(Event::ResponseFinished { turn, notice }) = events.last() else {
        panic!()
    };
    assert_eq!(turn.status, TurnStatus::Completed);
    assert_eq!(turn.text, "こんにちは");
    assert_eq!(notice, &None);
    assert_eq!(
        turn.model_key.as_deref(),
        Some(core.server().model_key.as_str())
    );

    // 送った要求: システムプロンプト + 発話。応答は最初のスロット。
    let req = &llm.requests()[0];
    assert_eq!(req.messages[0].role, Role::System);
    // 発話には記録した日時が付く (05 §4.1)。
    assert_eq!(req.id_slot, Some(0));
    core.shutdown().await;
}

/// verifies: AC-FR-102-1
#[tokio::test(flavor = "multi_thread")]
async fn interrupting_closes_the_connection_and_saves_the_partial_reply() {
    let dir = TempDir::new("core-interrupt");
    let llm = cassette(8192, HANG);
    let (core, mut rx) = start(dir.path(), &llm).await;
    new_session(&core, &mut rx).await;
    core.command(Command::Send {
        text: "長い話を".into(),
        long_inputs: Vec::new(),
    });
    until(&mut rx, |e| matches!(e, Event::Token { .. })).await;
    core.command(Command::Interrupt);
    let events = until(&mut rx, finished).await;
    let Some(Event::ResponseFinished { turn, notice }) = events.last() else {
        panic!()
    };
    assert_eq!(turn.status, TurnStatus::Interrupted);
    assert_eq!(turn.text, "考え");
    assert_eq!(
        notice.as_ref().map(|m| m.key),
        Some(MessageKey::Interrupted)
    );
    assert_eq!(llm.dropped_early(), 1, "the stream was not dropped");
    core.shutdown().await;
}

/// verifies: AC-FR-106-1
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_reply_keeps_the_utterance_and_can_be_resent() {
    let dir = TempDir::new("core-fail");
    let llm = cassette(8192, &format!("{CUT}, {OK}"));
    let (core, mut rx) = start(dir.path(), &llm).await;
    new_session(&core, &mut rx).await;
    core.command(Command::Send {
        text: "質問".into(),
        long_inputs: Vec::new(),
    });
    let events = until(&mut rx, finished).await;
    let Some(Event::ResponseFinished { turn, notice }) = events.last() else {
        panic!()
    };
    assert_eq!(turn.status, TurnStatus::Failed);
    assert_eq!(turn.text, "途中");
    assert_eq!(
        notice.as_ref().map(|m| m.key),
        Some(MessageKey::LlmStreamCut)
    );
    let sid = turn.session;

    core.command(Command::Resend);
    let events = until(&mut rx, finished).await;
    let Some(Event::ResponseFinished { turn, .. }) = events.last() else {
        panic!()
    };
    assert_eq!(turn.status, TurnStatus::Completed);
    // 同じ発話を送り直した。失敗した応答は送らない。
    let reqs = llm.requests();
    assert_eq!(utterance(&reqs[1].messages.last().unwrap().content), "質問");
    assert!(reqs[1].messages.iter().all(|m| m.content != "途中"));
    let turns = core.turns(sid);
    assert_eq!(turns.len(), 3, "utterance, failed reply, new reply");
    assert_eq!(turns[0].status, TurnStatus::Confirmed);
    core.shutdown().await;
}

/// verifies: AC-FR-103-1
#[tokio::test(flavor = "multi_thread")]
async fn retry_creates_a_new_reply_keeps_the_old_one_and_records_a_signal() {
    let dir = TempDir::new("core-retry");
    let llm = cassette(8192, &format!("{HELLO}, {OK}"));
    let (core, mut rx) = start(dir.path(), &llm).await;
    new_session(&core, &mut rx).await;
    core.command(Command::Send {
        text: "やあ".into(),
        long_inputs: Vec::new(),
    });
    let first = until(&mut rx, finished).await;
    let Some(Event::ResponseFinished { turn: old, .. }) = first.last() else {
        panic!()
    };
    core.command(Command::Retry);
    let second = until(&mut rx, finished).await;
    let Some(Event::ResponseFinished { turn: new, .. }) = second.last() else {
        panic!()
    };
    assert_ne!(old.id, new.id);
    assert_eq!(new.reply_to, old.reply_to);
    let turns = core.turns(old.session);
    assert_eq!(turns.len(), 3);
    // 作り直しの要求には、前の応答を含めない。
    let reqs = llm.requests();
    assert!(reqs[1].messages.iter().all(|m| m.content != "こんにちは"));
    core.shutdown().await;
    assert_eq!(signals_on(dir.path(), old.id), 1);
}

/// 発話の先頭の日時 (`[…] `) を除いた本文。
fn utterance(content: &str) -> &str {
    content.split_once("] ").map_or(content, |(_, b)| b)
}

fn signals_on(root: &Path, target: evorag_types::Id) -> usize {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(0)));
    let (store, _) = evorag_store::Store::open_with(
        evorag_store::OpenOptions {
            data_root: root.to_path_buf(),
            evorag_version: "0.0.3".into(),
            kinds: evorag_memory::kinds_v05(),
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::with_seed(clock, 1)),
            config_file: None,
        },
        evorag_store::migrate::FormatPlan::v05(),
    )
    .unwrap();
    store
        .read()
        .unwrap()
        .links_to(target, evorag_memory::REL_TARGET)
        .unwrap()
        .len()
}

/// verifies: AC-FR-503-1 (コアの層: 起動しない。終了コードと案内は bin で判定する)
#[tokio::test(flavor = "multi_thread")]
async fn start_fails_when_llama_server_is_down() {
    let dir = TempDir::new("core-down");
    let llm = ReplayClient::from_json(r#"{"props": {}, "models": {}, "health": false}"#).unwrap();
    let r = Core::start(config(dir.path(), PromptLanguage::Ja), Arc::new(llm)).await;
    assert!(matches!(r, Err(StartError::LlmUnreachable(_))));
    // データ根も作らない (繋がらないまま DB を作らない)。
    assert!(!dir.path().join("evorag.redb").exists());
}

/// verifies: AC-FR-506-1, AC-FR-406-1 (n_ctx は 1,100 で、4,096 より厳しい)
#[tokio::test(flavor = "multi_thread")]
async fn the_context_fits_the_budget_and_token_counts_are_cached() {
    let dir = TempDir::new("core-budget");
    // n_ctx 1100 - 予備 1024 = 76 トークン (文字数で数える記録の再生)。
    let llm = cassette(1100, &[OK; 4].join(", "));
    let (core, mut rx) = start(dir.path(), &llm).await;
    new_session(&core, &mut rx).await;
    let long = "あ".repeat(20);
    for _ in 0..3 {
        core.command(Command::Send {
            text: long.clone(),
            long_inputs: Vec::new(),
        });
        until(&mut rx, finished).await;
    }
    let calls_before = core.tokenize_calls();
    core.command(Command::Send {
        text: "最後".into(),
        long_inputs: Vec::new(),
    });
    until(&mut rx, finished).await;
    // 新しく数えたのは、新しい発話と前の応答 (と日時の変わらないシステムプロンプトは数えない)。
    assert!(
        core.tokenize_calls() - calls_before <= 2,
        "{}",
        core.tokenize_calls() - calls_before
    );
    let last = llm.requests().last().unwrap().clone();
    assert_eq!(utterance(&last.messages.last().unwrap().content), "最後");
    // 古い発話は予算に入らず省かれた。
    let kept = last
        .messages
        .iter()
        .filter(|m| utterance(&m.content) == long)
        .count();
    assert!(kept < 3, "kept {kept} long utterances");
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sending_while_generating_is_rejected_and_shutdown_saves_the_partial_reply() {
    let dir = TempDir::new("core-busy");
    let llm = cassette(8192, HANG);
    let (core, mut rx) = start(dir.path(), &llm).await;
    new_session(&core, &mut rx).await;
    core.command(Command::Send {
        text: "一つ目".into(),
        long_inputs: Vec::new(),
    });
    let events = until(&mut rx, |e| matches!(e, Event::Token { .. })).await;
    // 発話の保存は最初の Token より前に来る。その前にほかの知らせ (裏の処理の状態など) が来ることがある
    // (遅い環境で)。
    let Some(turn) = events.iter().find_map(|e| match e {
        Event::UserTurnSaved { turn } => Some(turn),
        _ => None,
    }) else {
        panic!("no UserTurnSaved before the first token: {events:?}")
    };
    let sid = turn.session;
    core.command(Command::Send {
        text: "二つ目".into(),
        long_inputs: Vec::new(),
    });
    let ev = until(&mut rx, |e| matches!(e, Event::Rejected { .. })).await;
    let Some(Event::Rejected { error }) = ev.last() else {
        panic!()
    };
    assert_eq!(error.key, MessageKey::Busy);

    let reader = core.clone();
    core.shutdown().await;
    let turns = reader.turns(sid);
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[1].status, TurnStatus::Interrupted);
    assert_eq!(turns[1].text, "考え");
}

/// 終了 (`shutdown`) が戻った後は、すぐにデータ根を開き直せる。止めた手順の中の切り離した仕事 (落とせない読み取り)
/// がストアを持っていても、それが手放すまで待ってから戻る (戻った直後に根を開くと `Lock(InUse)` で断られていた)。
///
/// verifies: 03 §9 (データ根のロック), 02 §3 (終了)
#[tokio::test(flavor = "multi_thread")]
async fn shutdown_releases_the_data_root_lock_before_returning() {
    let dir = TempDir::new("core-shutdown-lock");
    let llm = cassette(8192, "");
    let (core, _rx) = start(dir.path(), &llm).await;
    core.spawn_detached_reader(Duration::from_millis(500));
    core.shutdown().await;
    evorag_store::lock::DataRootLock::acquire(dir.path()).expect("the lock is free after shutdown");
}

/// ストアの写しだけを持つ切り離した仕事 (`Inner` を持たない) も、終了のときに待つ (CI の負荷の下で、閉じた直後に
/// 根を開くとロックが残っていた、2026-11-30)。
#[tokio::test(flavor = "multi_thread")]
async fn shutdown_waits_for_work_holding_only_the_store() {
    let dir = TempDir::new("core-shutdown-store");
    let llm = cassette(8192, "");
    let (core, _rx) = start(dir.path(), &llm).await;
    core.spawn_detached_store_reader(Duration::from_millis(500));
    core.shutdown().await;
    evorag_store::lock::DataRootLock::acquire(dir.path()).expect("the lock is free after shutdown");
}

/// 07 §6.1: プロンプトの言語は最初の起動で記録し、後で設定を変えても変わらない。
/// verifies: AC-FR-909-1, AC-FR-909-2
#[tokio::test(flavor = "multi_thread")]
async fn the_prompt_language_is_fixed_per_data_root() {
    let dir = TempDir::new("core-lang");
    let llm = cassette(8192, "");
    let (core, _rx, report) = Core::start(
        config(dir.path(), PromptLanguage::En),
        Arc::new(llm.clone()),
    )
    .await
    .unwrap();
    assert_eq!(report.prompt_language, PromptLanguage::En);
    core.shutdown().await;
    let (core, _rx, report) = Core::start(config(dir.path(), PromptLanguage::Ja), Arc::new(llm))
        .await
        .unwrap();
    assert_eq!(report.prompt_language, PromptLanguage::En);
    assert!(report.prompt_language_mismatch);
    core.shutdown().await;
}

/// verifies: AC-FR-105-1 (コアの層: 消したセッションは一覧から消える。確認は画面の層)
#[tokio::test(flavor = "multi_thread")]
async fn sessions_can_be_renamed_and_deleted() {
    let dir = TempDir::new("core-session-ops");
    let llm = cassette(8192, OK);
    let (core, mut rx) = start(dir.path(), &llm).await;
    new_session(&core, &mut rx).await;
    core.command(Command::Send {
        text: "残す?".into(),
        long_inputs: Vec::new(),
    });
    until(&mut rx, finished).await;
    core.command(Command::RenameSession {
        title: "改名した".into(),
    });
    let ev = until(&mut rx, |e| matches!(e, Event::SessionRenamed { .. })).await;
    let Some(Event::SessionRenamed { session }) = ev.last() else {
        panic!()
    };
    assert_eq!(session.title, "改名した");
    assert_eq!(core.sessions(10)[0].title, "改名した");

    core.command(Command::DeleteSession);
    let ev = until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    let Some(Event::SessionDeleted { id }) = ev.last() else {
        panic!()
    };
    assert_eq!(*id, session.id);
    assert!(core.sessions(10).is_empty());
    assert!(core.turns(session.id).is_empty());
    // 開いているセッションは無くなる。
    core.command(Command::Send {
        text: "x".into(),
        long_inputs: Vec::new(),
    });
    let ev = until(&mut rx, |e| matches!(e, Event::Rejected { .. })).await;
    let Some(Event::Rejected { error }) = ev.last() else {
        panic!()
    };
    assert_eq!(error.key, MessageKey::NoSession);
    core.shutdown().await;
}

/// verifies: AC-FR-311-1 (`/good`・`/bad 理由` は直前の応答への関係を持つ信号になる)
#[tokio::test(flavor = "multi_thread")]
async fn ratings_are_recorded_against_the_last_reply() {
    let dir = TempDir::new("core-rate");
    let llm = cassette(8192, OK);
    let (core, mut rx) = start(dir.path(), &llm).await;
    new_session(&core, &mut rx).await;
    core.command(Command::Rate {
        good: true,
        reason: None,
    });
    let ev = until(&mut rx, |e| matches!(e, Event::Rejected { .. })).await;
    let Some(Event::Rejected { error }) = ev.last() else {
        panic!()
    };
    assert_eq!(error.key, MessageKey::NothingToRate);

    core.command(Command::Send {
        text: "評価して".into(),
        long_inputs: Vec::new(),
    });
    let ev = until(&mut rx, finished).await;
    let Some(Event::ResponseFinished { turn, .. }) = ev.last() else {
        panic!()
    };
    let reply = turn.id;
    core.command(Command::Rate {
        good: true,
        reason: None,
    });
    until(&mut rx, |e| matches!(e, Event::Rated { good: true })).await;
    core.command(Command::Rate {
        good: false,
        reason: Some("違う".into()),
    });
    until(&mut rx, |e| matches!(e, Event::Rated { good: false })).await;
    core.shutdown().await;
    assert_eq!(signals_on(dir.path(), reply), 2);
}

/// verifies: AC-FR-202-1
#[tokio::test(flavor = "multi_thread")]
async fn a_journal_failure_keeps_the_utterance_out_of_the_database() {
    let dir = TempDir::new("core-journal-fail");
    let llm = cassette(8192, OK);
    let (core, mut rx) = start(dir.path(), &llm).await;
    new_session(&core, &mut rx).await;
    let sid = core.sessions(1)[0].id;
    core.inject_journal_failure();
    core.command(Command::Send {
        text: "保存できない発話".into(),
        long_inputs: one(3..9),
    });
    let ev = until(&mut rx, |e| matches!(e, Event::SendRejected { .. })).await;
    let Some(Event::SendRejected {
        text,
        long_inputs,
        error,
    }) = ev.last()
    else {
        panic!()
    };
    assert_eq!(text, "保存できない発話");
    // 長い一度の入力の範囲も、渡したまま返す (画面が入力欄に戻す、04 §5.2)。
    assert_eq!(long_inputs, &one(3..9));
    assert_eq!(error.key, MessageKey::SendNotSaved);
    assert!(core.turns(sid).is_empty(), "nothing may reach the database");
    assert!(llm.requests().is_empty(), "nothing may be sent to the LLM");
    // 次は書ける。
    core.command(Command::Send {
        text: "次".into(),
        long_inputs: Vec::new(),
    });
    until(&mut rx, finished).await;
    assert_eq!(core.turns(sid).len(), 2);
    core.shutdown().await;
}

fn file_contains(file: &Path, text: &str) -> bool {
    std::fs::read(file)
        .map(|b| b.windows(text.len()).any(|w| w == text.as_bytes()))
        .unwrap_or(false)
}

/// verifies: AC-NFR-506-1 の退避の部分 (03 §7.3: 消したセッションの本文は、退避からも除かれる)
#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_session_purges_it_from_the_backups() {
    let dir = TempDir::new("core-purge");
    let llm = cassette(8192, OK);
    let (core, mut rx) = start(dir.path(), &llm).await;
    new_session(&core, &mut rx).await;
    core.command(Command::Send {
        text: "退避から消える本文".into(),
        long_inputs: Vec::new(),
    });
    until(&mut rx, finished).await;
    core.shutdown().await;

    // 次の日に起動し直すと、起動時の退避に本文が入る。
    let mut cfg = config(dir.path(), PromptLanguage::Ja);
    cfg.clock = Arc::new(ManualClock::new(Timestamp::from_millis(
        1_762_650_000_000 + 86_400_000,
    )));
    let (core, mut rx, _) = Core::start(cfg, Arc::new(llm.clone())).await.unwrap();
    let sid = core.sessions(1)[0].id;
    core.command(Command::OpenSession { id: sid });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.command(Command::DeleteSession);
    until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    // 整理を終えるまで待つ (終了の合図があると、整理は次の退避に移る前に止まり、次の起動で続ける)。
    core.settle().await;
    core.shutdown().await;

    let daily = dir.path().join("backups").join("daily");
    let backups: Vec<_> = std::fs::read_dir(&daily)
        .unwrap()
        .map(|e| e.unwrap().path().join("evorag.redb"))
        .collect();
    assert_eq!(backups.len(), 2);
    for b in backups {
        assert!(!file_contains(&b, "退避から消える本文"), "{}", b.display());
    }
}

fn unsafe_place(_: &Path) -> evorag_store::location::Verdict {
    evorag_store::location::Verdict::Unsafe("synced folder (test)".into())
}

fn no_space(_: &Path) -> Option<u64> {
    Some(0)
}

/// verifies: AC-FR-216-1 (コアの層: 既定で起動を拒否し、設定で警告だけにできる)
#[tokio::test(flavor = "multi_thread")]
async fn an_unsafe_location_is_refused_unless_allowed() {
    let dir = TempDir::new("core-unsafe");
    let llm = cassette(8192, "");
    let mut cfg = config(dir.path(), PromptLanguage::Ja);
    cfg.probe.location = unsafe_place;
    let r = Core::start(cfg, Arc::new(llm.clone())).await;
    assert!(matches!(r, Err(StartError::UnsafeLocation(_))));
    assert!(!dir.path().join("evorag.redb").exists());

    let mut cfg = config(dir.path(), PromptLanguage::Ja);
    cfg.probe.location = unsafe_place;
    cfg.allow_unsafe_location = true;
    let (core, _rx, report) = Core::start(cfg, Arc::new(llm)).await.unwrap();
    assert_eq!(report.location_warnings.len(), 1);
    core.shutdown().await;
}

/// verifies: AC-FR-217-1
#[tokio::test(flavor = "multi_thread")]
async fn low_space_pauses_background_work_but_the_conversation_continues() {
    let dir = TempDir::new("core-low-space");
    let llm = cassette(8192, OK);
    let mut cfg = config(dir.path(), PromptLanguage::Ja);
    cfg.probe.free_bytes = no_space;
    let (core, mut rx, _) = Core::start(cfg, Arc::new(llm)).await.unwrap();
    let ev = until(&mut rx, |e| matches!(e, Event::BackgroundPaused { .. })).await;
    let Some(Event::BackgroundPaused { reason }) = ev.last() else {
        panic!()
    };
    assert_eq!(reason.key, MessageKey::LowSpace);
    new_session(&core, &mut rx).await;
    core.command(Command::Send {
        text: "空きが無くても話せる".into(),
        long_inputs: Vec::new(),
    });
    let ev = until(&mut rx, finished).await;
    let Some(Event::ResponseFinished { turn, .. }) = ev.last() else {
        panic!()
    };
    assert_eq!(turn.status, TurnStatus::Completed);
    core.shutdown().await;
    assert!(
        !dir.path().join("backups").join("daily").exists(),
        "no backup was taken"
    );
}

/// 07 §2.2・§4.2: 思考は 1 回だけ知らせ、本文に入れない。request_extra は要求に足される。
#[tokio::test(flavor = "multi_thread")]
async fn thinking_is_announced_once_and_not_saved() {
    let dir = TempDir::new("core-thinking");
    let llm = cassette(
        8192,
        r#"{"events": [{"reasoning": "考え1"}, {"reasoning": "考え2"}, {"delta": "答え"}, {"done": {}}]}"#,
    );
    let mut cfg = config(dir.path(), PromptLanguage::Ja);
    cfg.request_extra.insert(
        "chat_template_kwargs".into(),
        serde_json::json!({"enable_thinking": false}),
    );
    let (core, mut rx, _) = Core::start(cfg, Arc::new(llm.clone())).await.unwrap();
    new_session(&core, &mut rx).await;
    core.command(Command::Send {
        text: "考えて".into(),
        long_inputs: Vec::new(),
    });
    let events = until(&mut rx, finished).await;
    let thinking = events
        .iter()
        .filter(|e| matches!(e, Event::Thinking { .. }))
        .count();
    assert_eq!(thinking, 1);
    let Some(Event::ResponseFinished { turn, .. }) = events.last() else {
        panic!()
    };
    assert_eq!(turn.text, "答え");
    assert_eq!(
        llm.requests()[0].extra["chat_template_kwargs"]["enable_thinking"],
        false
    );
    core.shutdown().await;
}

/// verifies: AC-FR-905-1, AC-NFR-503-1 (データ根)
#[tokio::test(flavor = "multi_thread")]
async fn a_new_data_root_is_created_owner_only_and_used() {
    let dir = TempDir::new("core-new-root");
    let root = dir.path().join("指定").join("data");
    let llm = cassette(8192, OK);
    let (core, mut rx) = start(&root, &llm).await;
    new_session(&core, &mut rx).await;
    core.command(Command::Send {
        text: "ここに残す".into(),
        long_inputs: Vec::new(),
    });
    until(&mut rx, finished).await;
    core.shutdown().await;
    // ACL を持たないボリューム (FAT・exFAT) では付けない (03 §2)。
    let private = |p: &std::path::Path| {
        !evorag_store::fsutil::acl_applicable(p).unwrap()
            || evorag_store::fsutil::is_private(p).unwrap()
    };
    assert!(private(&root), "the data root is owner only");
    assert!(private(&root.join("evorag.redb")));
    let journal = std::fs::read_dir(root.join("journal"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(private(&journal), "{}", journal.display());
    assert!(
        file_contains(&journal, "ここに残す"),
        "the data root is used"
    );
}

/// 新しい版が書いたターンを模して、ストアに直接書く。本体の `role` が、この版の知らない値。
fn write_turn_from_a_newer_version(root: &Path, session: evorag_types::Id) {
    use evorag_types::{Clock, IdGen};
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(1_762_650_010_000)));
    let ids = Arc::new(UuidV7Gen::with_seed(clock.clone(), 99));
    let (store, _) = evorag_store::Store::open_with(
        evorag_store::OpenOptions {
            data_root: root.to_path_buf(),
            evorag_version: "0.0.3".into(),
            kinds: evorag_memory::kinds_v05(),
            clock: clock.clone(),
            ids: ids.clone(),
            config_file: None,
        },
        evorag_store::migrate::FormatPlan::v05(),
    )
    .unwrap();
    let store = Arc::new(store);
    let (w, writer) = evorag_store::Writer::new(store.clone()).unwrap();
    let thread = std::thread::spawn(move || w.run());
    let id = ids.next_id();
    let mut e = evorag_store::Envelope::new(id, evorag_memory::KIND_TURN, 1, clock.now(), "");
    e.set_body(&serde_json::json!({
        "session": session.to_string(),
        "role": "tool",
        "state": "completed",
        "text": "新しい版の記録",
        "model_key": null,
        "generation": null,
        "attached": [],
        "reply_to": null,
        "error": null,
    }))
    .unwrap();
    writer
        .submit_wait(evorag_store::WriteRequest::conversation(vec![
            evorag_store::WriteOp::Put(e),
            evorag_store::WriteOp::PutLink {
                from: id,
                rel: evorag_memory::REL_IN_SESSION.into(),
                to: session,
                attrs: Vec::new(),
            },
        ]))
        .unwrap();
    writer.shutdown();
    thread.join().unwrap();
}

/// verifies: AC-FR-215-3 (コアの層: 読めないターンがあってもセッションを開き、件数を知らせる)
#[tokio::test(flavor = "multi_thread")]
async fn a_session_with_a_turn_from_a_newer_version_still_opens() {
    let dir = TempDir::new("core-unreadable-turn");
    let llm = cassette(8192, HELLO);
    let (core, mut rx) = start(dir.path(), &llm).await;
    core.command(Command::NewSession {
        title: "試験".into(),
    });
    let ev = until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    let Some(Event::SessionOpened { session, .. }) = ev.last() else {
        panic!()
    };
    let sid = session.id;
    core.command(Command::Send {
        text: "一".into(),
        long_inputs: Vec::new(),
    });
    until(&mut rx, finished).await;
    core.shutdown().await;

    write_turn_from_a_newer_version(dir.path(), sid);

    let (core, mut rx) = start(dir.path(), &llm).await;
    core.command(Command::OpenSession { id: sid });
    let ev = until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    let Some(Event::SessionOpened {
        turns, unreadable, ..
    }) = ev.last()
    else {
        panic!()
    };
    let texts: Vec<&str> = turns.iter().map(|t| t.text.as_str()).collect();
    assert_eq!(texts, ["一", "こんにちは"], "the readable turns are shown");
    assert_eq!(*unreadable, 1);
    assert_eq!(core.turns(sid).len(), 2);
    core.shutdown().await;
}

/// 開けない退避があると、退避の整理の job は消えずに残り、次の起動で続きを行う (03 §7.3)。
/// verifies: AC-NFR-506-1 の退避の部分 (04 §7.7 の 5: 開けない退避があれば job を残して再試行する)
#[tokio::test(flavor = "multi_thread")]
async fn a_purge_that_cannot_open_a_backup_keeps_its_job() {
    let dir = TempDir::new("core-purge-unopenable");
    let llm = cassette(8192, OK);
    let (core, mut rx) = start(dir.path(), &llm).await;
    core.settle().await;
    new_session(&core, &mut rx).await;
    core.command(Command::Send {
        text: "架空の消す本文".into(),
        long_inputs: Vec::new(),
    });
    until(&mut rx, finished).await;
    // 開けない退避 (前の日の分) を置く。
    let bad = dir.path().join("backups").join("daily").join("20251101");
    std::fs::create_dir_all(&bad).unwrap();
    std::fs::write(bad.join("evorag.redb"), b"not a database").unwrap();
    core.command(Command::DeleteSession);
    until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    core.settle().await;
    assert_eq!(core.pending_cleanup_jobs(), 1, "the job is kept");
    core.shutdown().await;

    // 開けない退避を片付けてから起動し直すと、job から続けて終える。
    std::fs::remove_dir_all(&bad).unwrap();
    let (core, _rx) = start(dir.path(), &cassette(8192, "")).await;
    core.settle().await;
    assert_eq!(core.pending_cleanup_jobs(), 0, "the job is done");
    core.shutdown().await;
    let daily = dir.path().join("backups").join("daily");
    for e in std::fs::read_dir(&daily).unwrap() {
        let b = e.unwrap().path().join("evorag.redb");
        assert!(!file_contains(&b, "架空の消す本文"), "{}", b.display());
    }
}
