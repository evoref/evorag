//! 製品の経路は v0.5 の根だけを開く (03 §12.4、08 §2.6 の M5.1 の「ステップの分け方」)。
//!
//! - 新しいデータ根は v0.5 の形式 (`0.5`) で作る。
//! - v0.4 の根 (形式の版 `0.3`) は在り場所で移行せず、何も書かずに `NeedsImport` で断る。取り込んだ後は、新しい根の
//!   ロックを持ったまま新しい根で続ける (TUI の起動の「y」の経路)。
//! - v0.5 の根では、旧エンジンの裏の処理 (ノート・抽出・訂正の検証・事実の表) を動かさず、`fact`・`note`・
//!   `correction`・`fact_directive` を書かない。事実への操作は断る。会話と想起の索引 (チャンク) は v0.4 のまま動く。
//! - 取り込んだ伏せ字にしない忘れるの `[非表示]` の範囲と private の値は、v0.5 の根でも想起で伏せ続ける。
//! - 正しく閉じていない・DB の無い・壊れた v0.4 の根は、修復も作り直しもせずに断る。v0.5 の根はジャーナルに印を書く。
//!
//! 見本 `tests/fixtures/db/0.4.0/root` を一時のフォルダに写して使う。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use evorag_core::import_v04::{Finished, ImportOptions, import_and_swap};
use evorag_core::{Core, CoreConfig, PromptLanguage, RootFormat, StartError};
use evorag_llm::Generation;
use evorag_llm::replay::ReplayClient;
use evorag_memory::{
    KIND_CHUNK, KIND_CORRECTION, KIND_FACT, KIND_FACT_DIRECTIVE, KIND_NOTE, KIND_TURN, TurnBody,
    TurnForgets, redaction_marker, turn_rev,
};
use evorag_store::location::Verdict;
use evorag_store::testutil::TempDir;
use evorag_store::{OpenError, OpenOptions, Read, Store, meta};
use evorag_types::api::{Command, Event, FactStatus, FactSubject, FactTense, ForgetOptions};
use evorag_types::{Id, ManualClock, MessageKey, Timestamp, UuidV7Gen};
use tokio::sync::mpsc::UnboundedReceiver;

const NOW: i64 = 1_795_000_000_000;

/// 伏せ字にしないで忘れた「将棋」の出典のターン (見本の README の「伏せ字にしない忘れる」)。
const HIDDEN_TURN: &str = "01a1dc95-1440-7000-aa3f-7fb9fcd4241d";

fn fixture_root() -> PathBuf {
    let dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    dir.join("../../tests/fixtures/db/0.4.0/root")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create the copy");
    for e in std::fs::read_dir(from).expect("read the fixture") {
        let e = e.expect("an entry");
        let target = to.join(e.file_name());
        if e.file_type().expect("a file type").is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            std::fs::copy(e.path(), &target).expect("copy a file");
        }
    }
}

/// 見本を `<一時>/evorag` に写す。
fn copied_fixture(label: &str) -> (TempDir, PathBuf) {
    let tmp = TempDir::new(label);
    let root = tmp.path().join("evorag");
    copy_dir(&fixture_root(), &root);
    (tmp, root)
}

/// データ根のファイルの (大きさ・中身)。ロックのファイルは除く (03 §12.4 の「読み方」)。
fn files(root: &Path) -> BTreeMap<String, (u64, Vec<u8>)> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, (u64, Vec<u8>)>) {
        for e in std::fs::read_dir(dir).expect("read a directory") {
            let path = e.expect("an entry").path();
            if path.is_dir() {
                walk(base, &path, out);
                continue;
            }
            let rel = path
                .strip_prefix(base)
                .expect("under the base")
                .to_string_lossy()
                .replace('\\', "/");
            if ["lock", "lock.pid", "lock.pid.tmp"].contains(&rel.as_str()) {
                continue;
            }
            let bytes = std::fs::read(&path).expect("read");
            out.insert(rel, (bytes.len() as u64, bytes));
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// 見本の根の chat の記録と同じモデルの llama-server (応答を `replies` 回返す)。
fn cassette(replies: usize) -> ReplayClient {
    let chat = r#"{"events": [{"delta": "了解です"}, {"done": {}}]}"#;
    ReplayClient::from_json(&format!(
        r#"{{
          "props": {{"build_info": "b1-test", "model_path": "/m/chat.gguf", "total_slots": 1,
                     "default_generation_settings": {{"n_ctx": 8192}}}},
          "models": {{"data": [{{"id": "test", "meta": {{"n_params": 1, "size": 2, "n_vocab": 3}}}}]}},
          "chats": [{}]
        }}"#,
        vec![chat; replies].join(", ")
    ))
    .expect("a cassette")
}

fn config(root: &Path, root_format: RootFormat) -> CoreConfig {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
    CoreConfig {
        data_root: root.to_path_buf(),
        root_format,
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
        memory: Default::default(),
        aux_request_extra: Default::default(),
        probe_models: false,
        sleep: evorag_core::SleepConfig::immediate(),
        memory_enabled: true,
        precompute: false,
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, 11)),
    }
}

/// 終了の後に、v0.5 の根を開く。
fn open_v05(root: &Path) -> Store {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
    let (kinds, plan) = evorag_memory::v05_root();
    Store::open_with(
        OpenOptions {
            data_root: root.to_path_buf(),
            evorag_version: "0.5.0".into(),
            kinds,
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::with_seed(clock, 12)),
            config_file: None,
        },
        plan,
    )
    .expect("open the v0.5 root")
    .0
}

fn count(store: &Store, kind: &str) -> usize {
    let r = store.read().expect("read");
    let mut n = 0;
    r.for_each(kind, |_| {
        n += 1;
        true
    })
    .expect("for each");
    n
}

async fn until(rx: &mut UnboundedReceiver<Event>, pred: impl Fn(&Event) -> bool) -> Event {
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("timed out waiting for an event")
            .expect("event channel closed");
        if pred(&ev) {
            return ev;
        }
    }
}

async fn new_session(core: &Core, rx: &mut UnboundedReceiver<Event>, title: &str) {
    core.command(Command::NewSession {
        title: title.into(),
    });
    until(rx, |e| matches!(e, Event::SessionOpened { .. })).await;
}

async fn say(core: &Core, rx: &mut UnboundedReceiver<Event>, text: &str) {
    core.command(Command::Send {
        text: text.into(),
        long_inputs: Vec::new(),
    });
    until(rx, |e| matches!(e, Event::ResponseFinished { .. })).await;
    core.settle().await;
}

/// 新しいデータ根は v0.5 の形式で作る (`format.version`・`min_read`・`min_write` が `0.5`)。忘れるの鍵も作る。
///
/// verifies: AC-FR-219-1 (新しい根の形式の版は `0.5`)
#[tokio::test(flavor = "multi_thread")]
async fn a_new_data_root_is_created_in_the_v05_format() {
    let dir = TempDir::new("v05-new-root");
    let root = dir.path().join("data");
    let (core, _rx, _) = Core::start(config(&root, RootFormat::V05), Arc::new(cassette(0)))
        .await
        .expect("start");
    core.settle().await;
    core.shutdown().await;
    let m = evorag_store::inspect::inspect(&root, evorag_memory::kinds_v05(), None)
        .expect("inspect")
        .meta;
    for key in [
        meta::FORMAT_VERSION,
        meta::FORMAT_MIN_READ,
        meta::FORMAT_MIN_WRITE,
    ] {
        assert_eq!(m.get(key).map(String::as_str), Some("0.5"), "{key}");
    }
    assert!(m.contains_key(meta::FORGET_KEY), "{m:?}");
    assert!(open_v05(&root).is_v05_root());
}

/// v0.4 の根は、在り場所で移行せずに `NeedsImport` で断り、何も書かない (ロックのファイルを除く)。
#[tokio::test(flavor = "multi_thread")]
async fn a_v04_root_is_refused_without_writing_anything() {
    let (_tmp, root) = copied_fixture("v05-refuse-v04");
    let before = files(&root);
    let started = Core::start(config(&root, RootFormat::V05), Arc::new(cassette(0))).await;
    match started {
        Err(StartError::Store(OpenError::NeedsImport { format })) => assert_eq!(format, "0.3"),
        Err(e) => panic!("unexpected error: {e}"),
        Ok(_) => panic!("a v0.4 root must not be opened"),
    }
    assert_eq!(before, files(&root), "the v0.4 root is unchanged");
    assert!(
        !root.with_file_name("evorag.v05-import").exists(),
        "no new root is made"
    );
}

/// 取り込んだ後 (TUI の起動の確認で y)、新しい根のロックを渡したまま新しい根で続ける。会話はそのまま見え、事実は
/// 写さない。取り込んだ伏せ字にしない忘れるの `[非表示]` の範囲は、v0.5 の根でも当たる。
///
/// verifies: 03 §12.4 の「きっかけ」(y なら同じ手順を行い、終えたら新しい根で続ける)
#[tokio::test(flavor = "multi_thread")]
async fn an_imported_root_is_continued_with_the_lock_handed_over() {
    let (_tmp, old) = copied_fixture("v05-continue");
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
    let opts = ImportOptions {
        old_root: old.clone(),
        evorag_version: "0.5.0".into(),
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, 7)),
        location: |_| Verdict::Ok,
        allow_unsafe_location: false,
        before_verify: None,
        swap_hooks: Default::default(),
    };
    let Finished {
        root,
        renamed_old_root,
        new_root_lock,
        old_root_lock,
        ..
    } = import_and_swap(&opts, &mut |_| true).expect("import");
    drop(old_root_lock);
    assert_eq!(root, old);
    assert!(renamed_old_root.is_dir(), "the old root is kept");

    let (core, _rx, _) = Core::start_locked(
        config(&root, RootFormat::V05),
        Arc::new(cassette(0)),
        Some(new_root_lock),
    )
    .await
    .expect("start on the new root with the handed-over lock");
    core.settle().await;
    let titles: Vec<String> = core.sessions(50).into_iter().map(|s| s.title).collect();
    assert!(titles.iter().any(|t| t == "暮らしの話"), "{titles:?}");
    core.shutdown().await;

    let store = open_v05(&root);
    assert_eq!(count(&store, KIND_FACT), 0);
    assert_eq!(count(&store, KIND_FACT_DIRECTIVE), 0);
    let r = store.read().expect("read");
    let forgets = TurnForgets::load(&r).expect("load the forgets");
    let turn: Id = HIDDEN_TURN.parse().expect("an id");
    let Some(Read::Ok(env)) = r.get(KIND_TURN, turn).expect("get") else {
        panic!("the turn is imported");
    };
    let body: TurnBody = env.body_as().expect("a turn");
    let hidden = forgets
        .hidden_ranges(turn, &body.text, turn_rev(&env), redaction_marker("ja"))
        .expect("the turn matches its forget directives");
    let values: Vec<&str> = hidden.iter().map(|r| &body.text[r.clone()]).collect();
    assert_eq!(values, ["将棋"], "{}", body.text);
}

/// v0.5 の根には、v0.4 だけの種類 (`fact`・`note`・`correction`・`fact_directive`) を書かない (セッションの削除でも)。
/// ノート・抽出・訂正の検証の補助の呼び出しは送らない。会話のチャンク (想起の索引) は作る。
#[tokio::test(flavor = "multi_thread")]
async fn the_old_engine_does_not_run_on_a_v05_root() {
    let dir = TempDir::new("v05-no-old-engine");
    let root = dir.path().join("data");
    let llm = cassette(3);
    let (core, mut rx, _) = Core::start(config(&root, RootFormat::V05), Arc::new(llm.clone()))
        .await
        .expect("start");
    core.settle().await;
    new_session(&core, &mut rx, "暮らし").await;
    say(&core, &mut rx, "私は大阪に住んでいて、趣味は将棋です。").await;
    say(&core, &mut rx, "猫を飼っています。").await;
    core.settle_background().await;

    new_session(&core, &mut rx, "消す").await;
    say(&core, &mut rx, "これは消すセッションです。").await;
    core.command(Command::DeleteSession);
    until(&mut rx, |e| matches!(e, Event::SessionDeleted { .. })).await;
    core.settle().await;
    core.settle_background().await;
    core.shutdown().await;

    // 送ったのは 3 つの応答の要求だけ (ノート・抽出・訂正の検証の補助の呼び出しは無い)。
    assert_eq!(llm.requests().len(), 3, "only the replies are requested");
    let store = open_v05(&root);
    for kind in [KIND_FACT, KIND_NOTE, KIND_CORRECTION, KIND_FACT_DIRECTIVE] {
        assert_eq!(count(&store, kind), 0, "{kind}");
    }
    assert_eq!(
        count(&store, KIND_TURN),
        4,
        "the deleted session's turns are gone"
    );
    assert!(count(&store, KIND_CHUNK) > 0, "recall chunks are made");
}

/// 見本を写して取り込み、新しい根のロックを返す。
fn imported_fixture(label: &str) -> (TempDir, PathBuf, evorag_store::lock::DataRootLock) {
    let (tmp, old) = copied_fixture(label);
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
    let opts = ImportOptions {
        old_root: old.clone(),
        evorag_version: "0.5.0".into(),
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, 7)),
        location: |_| Verdict::Ok,
        allow_unsafe_location: false,
        before_verify: None,
        swap_hooks: Default::default(),
    };
    let done = import_and_swap(&opts, &mut |_| true).expect("import");
    (tmp, done.root, done.new_root_lock)
}

/// LLM への要求の、今の発話の側 (想起の引用の枠を含む、05 §4.1)。
fn user_side(messages: &[evorag_llm::ChatMessage]) -> String {
    messages
        .iter()
        .filter(|m| m.role == evorag_llm::Role::User)
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// 正しく閉じていない・DB の無い・空の・壊れた v0.4 の根は、v0.5 の形式で開くときに、修復も作り直しも `broken/` へ
/// 移すこともせずに断る。ロックのファイルを除くすべてのファイルのバイト列が変わらない。
///
/// verifies: 03 §8 (v0.4 のデータ根を v0.5 で開いた)
#[tokio::test(flavor = "multi_thread")]
async fn unclean_or_damaged_v04_roots_are_refused_without_writing_anything() {
    type Damage = fn(&Path);
    let cases: [(&str, Damage, Option<&str>); 4] = [
        (
            "unclean",
            |r| {
                // redb の修復が要る印 (ファイルの頭の god byte、redb 4 の header.rs)。
                let p = r.join("evorag.redb");
                let mut b = std::fs::read(&p).expect("read");
                b[9] |= 2;
                std::fs::write(&p, b).expect("write");
            },
            Some("0.3"),
        ),
        (
            "no-db",
            |r| std::fs::remove_file(r.join("evorag.redb")).expect("remove"),
            None,
        ),
        (
            "empty-db",
            |r| std::fs::write(r.join("evorag.redb"), b"").expect("write"),
            None,
        ),
        (
            "broken-db",
            |r| std::fs::write(r.join("evorag.redb"), b"garbage").expect("write"),
            None,
        ),
    ];
    for (label, damage, want) in cases {
        let (_tmp, root) = copied_fixture(&format!("v05-refuse-{label}"));
        damage(&root);
        let before = files(&root);
        let started = Core::start(config(&root, RootFormat::V05), Arc::new(cassette(0))).await;
        match started {
            Err(StartError::Store(OpenError::NeedsV04Open { format })) => {
                assert_eq!(format.as_deref(), want, "{label}");
            }
            Err(e) => panic!("{label}: unexpected error: {e}"),
            Ok(_) => panic!("{label}: a damaged v0.4 root must not be opened"),
        }
        assert_eq!(before, files(&root), "{label}: the v0.4 root is unchanged");
        assert!(!root.join("broken").exists(), "{label}");
    }
}

/// v0.5 の根は、作るときにジャーナルへ v0.5 の根の印 (`format.version` の `meta` の行) を書く。DB を失っても、
/// ジャーナルから v0.5 の根として作り直せる。
///
/// verifies: 03 §6 (`format.version` の `meta` の行)
#[tokio::test(flavor = "multi_thread")]
async fn a_v05_root_marks_its_journal_and_rebuilds_a_lost_database() {
    let dir = TempDir::new("v05-journal-mark");
    let root = dir.path().join("data");
    let (core, mut rx, _) = Core::start(config(&root, RootFormat::V05), Arc::new(cassette(1)))
        .await
        .expect("start");
    core.settle().await;
    new_session(&core, &mut rx, "印の確かめ").await;
    say(&core, &mut rx, "こんにちは").await;
    core.shutdown().await;
    let journal: String = std::fs::read_dir(root.join("journal"))
        .expect("the journal")
        .map(|e| std::fs::read_to_string(e.expect("an entry").path()).expect("read"))
        .collect();
    let first = journal.lines().next().expect("a line");
    assert!(
        first.contains("\"format.version\"") && first.contains("\"0.5\""),
        "the first line marks the root: {first}"
    );
    assert_eq!(journal.matches("\"format.version\"").count(), 1);

    std::fs::remove_file(root.join("evorag.redb")).expect("lose the database");
    let (core, _rx, report) = Core::start(config(&root, RootFormat::V05), Arc::new(cassette(0)))
        .await
        .expect("rebuild from the journal");
    core.settle().await;
    assert!(report.store.created, "{report:?}");
    let titles: Vec<String> = core.sessions(10).into_iter().map(|s| s.title).collect();
    assert_eq!(titles, ["印の確かめ"]);
    core.shutdown().await;
    assert!(open_v05(&root).is_v05_root());
}

/// 取り込んだ private (dietary の「えび」、`value_only`) と、伏せ字にしない忘れる (hobby の「将棋」) の値は、v0.5 の根の
/// 想起で添える本文 (LLM への要求) に出ない。忘れるの `[非表示]` は、セッションの画面の印にも出る。
///
/// verifies: 04 §7.9 (private と伏せ字にしない忘れるは想起で `[非表示]`、08 §2.6 の M5.1〜M5.3 の扱い)
#[tokio::test(flavor = "multi_thread")]
async fn imported_private_and_forgotten_values_stay_hidden_in_recall_and_on_screen() {
    let (_tmp, root, lock) = imported_fixture("v05-hidden");
    let llm = cassette(2);
    let (core, mut rx, _) = Core::start_locked(
        config(&root, RootFormat::V05),
        Arc::new(llm.clone()),
        Some(lock),
    )
    .await
    .expect("start");
    core.settle().await;

    // 画面: 暮らしの話のセッションの「趣味は将棋です」は、`[非表示]` の印の範囲を持つ。
    core.command(Command::OpenSession {
        id: "01a1dc8a-17c0-7000-a698-4080bab12a02"
            .parse()
            .expect("an id"),
    });
    let Event::SessionOpened { turns, .. } =
        until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await
    else {
        unreachable!()
    };
    let hidden_turn: Id = HIDDEN_TURN.parse().expect("an id");
    let t = turns
        .iter()
        .find(|t| t.id == hidden_turn)
        .expect("the turn is shown");
    let marked: Vec<&str> = t
        .marks
        .iter()
        .filter(|m| m.kind == evorag_types::api::TurnMarkKind::Hidden)
        .map(|m| &t.text[m.range.clone()])
        .collect();
    assert_eq!(marked, ["将棋"], "{t:?}");

    // 想起: 別のセッションから問うと、以前の往復を添えるが、値は `[非表示]` になる。
    new_session(&core, &mut rx, "別の話").await;
    say(
        &core,
        &mut rx,
        "実は食べられないんです、と前に言ったのを覚えていますか",
    )
    .await;
    say(
        &core,
        &mut rx,
        "趣味は何です、と前に言ったのを覚えていますか",
    )
    .await;
    core.shutdown().await;

    // 伏せる材料: 取り込んだ private の指示は値の文字列を持たないが、`vks` と根拠の位置で伏せる。
    {
        let store = open_v05(&root);
        let r = store.read().expect("read");
        let masker = evorag_memory::Masker::load(&r, redaction_marker("ja")).expect("a masker");
        let turn: Id = "01a1dc91-6ac0-7000-81df-da7a5eb236f8"
            .parse()
            .expect("an id");
        let Some(Read::Ok(env)) = r.get(KIND_TURN, turn).expect("get") else {
            panic!("the turn is imported");
        };
        let body: TurnBody = env.body_as().expect("a turn");
        assert!(body.text.contains("えび"), "{}", body.text);
        let masked = masker.mask(
            &[evorag_memory::TurnText {
                id: turn,
                rev: turn_rev(&env),
                text: &body.text,
            }],
            "[非表示]",
        );
        assert!(!masked[0].contains("えび"), "{masked:?}");
        assert!(masked[0].contains("[非表示]"), "{masked:?}");
    }
    let sent: Vec<String> = llm
        .requests()
        .iter()
        .map(|r| user_side(&r.messages))
        .collect();
    assert_eq!(sent.len(), 2, "{sent:?}");
    // 添えた往復は、伏せた後の本文で入る (private は根拠の位置 (取り込んだ v0.4 の出典の範囲) ごと伏せる)。
    assert!(sent[0].contains("実は、[非表示]んです"), "{}", sent[0]);
    assert!(sent[1].contains("趣味は[非表示]です"), "{}", sent[1]);
    for (i, s) in sent.iter().enumerate() {
        assert!(
            s.contains("<<引用-"),
            "request {i} recalls earlier turns: {s}"
        );
        assert!(s.contains("[非表示]"), "request {i}: {s}");
        assert!(
            !s.contains("えび"),
            "request {i} leaks the private value: {s}"
        );
        assert!(
            !s.contains("将棋"),
            "request {i} leaks the forgotten value: {s}"
        );
    }
}

/// 取り込んだ古い根: 照会で「残っている・処分できる」と示し、残っている間は忘れるを断る。処分すると古い根の
/// フォルダが消え、照会は「処分した」になる (`evorag reset --old` と同じ関数)。
///
/// verifies: 04 §7.1 (古い根の処分を先に求める), 03 §10.2
#[tokio::test(flavor = "multi_thread")]
async fn the_old_root_is_shown_refuses_forgets_and_is_disposed() {
    use evorag_types::api::{OldRootState, OldRootStatus, UnitAspect, UnitLayer, UnitRef};
    let (_tmp, root, lock) = imported_fixture("v05-old-root");
    let (core, mut rx, _) = Core::start_locked(
        config(&root, RootFormat::V05),
        Arc::new(cassette(0)),
        Some(lock),
    )
    .await
    .expect("start");
    core.settle().await;
    core.command(Command::ShowOldRoot);
    let Event::OldRootInfo { state } =
        until(&mut rx, |e| matches!(e, Event::OldRootInfo { .. })).await
    else {
        unreachable!()
    };
    let OldRootState::Kept(notice) = state else {
        panic!("the old root is kept: {state:?}");
    };
    assert_eq!(notice.status, OldRootStatus::Disposable);
    let old = PathBuf::from(&notice.path);
    assert!(old.join("evorag.redb").is_file(), "{}", old.display());

    // 古い根が残っている間は、忘れるを断る (古い根に値が残るため)。
    core.command(Command::ForgetUnit {
        target: UnitRef {
            unit: Id::from_bytes([1; 16]),
            layer: UnitLayer::World,
            entity: FactSubject::User,
            aspect: UnitAspect::Dict("residence".into()),
            vk: String::new(),
            state: Some(FactStatus::Live),
            tense: FactTense::Current,
        },
        options: ForgetOptions {
            redact: true,
            history: false,
            echo: true,
            others: false,
        },
        plan: evorag_types::api::ForgetPlanHash::new(String::new()),
    });
    let Event::UnitForgetRejected { error, .. } =
        until(&mut rx, |e| matches!(e, Event::UnitForgetRejected { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(error.key, MessageKey::ForgetOldRootKept);
    // セッションの削除も断る。
    core.command(Command::OpenSession {
        id: "01a1dc8a-17c0-7000-a698-4080bab12a02"
            .parse()
            .expect("an id"),
    });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.command(Command::DeleteSession);
    let Event::Rejected { error } = until(&mut rx, |e| matches!(e, Event::Rejected { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(error.key, MessageKey::DeleteOldRootKept);

    // 示した後に古い根が変われば、足した記録でなくても、消さずに新しい様子を返す (03 §10.2 の「確かめた後の変化」)。
    let seen = notice.seen.clone().expect("the state was checked");
    let dispose = |seen| Command::DisposeOldRoot {
        seen,
        missing_ok: false,
        discard_added: None,
    };
    let reserve = old.join("reserve.space");
    std::fs::write(&reserve, b"x").expect("change a file");
    core.command(dispose(seen.clone()));
    let ev = until(&mut rx, |e| {
        matches!(
            e,
            Event::OldRootDisposed { .. } | Event::OldRootRejected { .. }
        )
    })
    .await;
    let Event::OldRootRejected {
        error,
        state: OldRootState::Kept(now),
    } = ev
    else {
        panic!("{ev:?}")
    };
    assert_eq!(error.key, MessageKey::ResetStateChanged);
    assert!(old.join("evorag.redb").is_file());
    let now = now.seen.expect("checked again");
    assert_ne!(now, seen);
    // 見つからない古い根は、中身の無い消しかけがあっても、確かめずに処分したと記録しない。
    let away = old.with_file_name("away");
    std::fs::rename(&old, &away).expect("move it away");
    let left = old.with_file_name(format!(
        "{}.deleting-20261127T000000000Z",
        old.file_name().expect("a name").to_string_lossy()
    ));
    std::fs::create_dir(&left).expect("an empty leftover");
    core.command(dispose(now.clone()));
    let Event::OldRootRejected {
        error,
        state: OldRootState::Kept(missing),
    } = until(&mut rx, |e| matches!(e, Event::OldRootRejected { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(error.key, MessageKey::ResetAskOldMissing);
    assert_eq!(missing.status, OldRootStatus::Missing);
    std::fs::remove_dir_all(&left).expect("remove the leftover");
    std::fs::rename(&away, &old).expect("put it back");
    core.command(dispose(now));
    let ev = until(&mut rx, |e| {
        matches!(
            e,
            Event::OldRootDisposed { .. } | Event::OldRootRejected { .. }
        )
    })
    .await;
    assert!(matches!(ev, Event::OldRootDisposed { .. }), "{ev:?}");
    assert!(!old.exists(), "the old root is removed");
    core.command(Command::ShowOldRoot);
    let Event::OldRootInfo { state } =
        until(&mut rx, |e| matches!(e, Event::OldRootInfo { .. })).await
    else {
        unreachable!()
    };
    core.shutdown().await;
    assert_eq!(state, OldRootState::Disposed);
}

/// DB を失い、ターンの行の壊れたジャーナルから作り直した根: 照会は、古い根にだけある会話の数を「足された」様子に入れて返す。確かめ
/// た様子を添えない処分は断り、添えれば消す (`evorag reset --old` と同じ関数)。
///
/// verifies: AC-FR-220-2 (コアの層: 古い根にだけある会話), 03 §10.2 (古い根にだけある会話)
#[tokio::test(flavor = "multi_thread")]
async fn the_old_root_is_not_disposed_silently_when_it_alone_has_a_conversation() {
    use evorag_types::api::{OldRootLines, OldRootState, OldRootStatus};
    let (_tmp, root, lock) = imported_fixture("v05-old-root-only-here");
    drop(lock);
    let journal = std::fs::read_dir(root.join("journal"))
        .expect("the journal")
        .map(|e| e.expect("an entry").path())
        .next()
        .expect("a file");
    let mut left = 5;
    let damaged: String = std::fs::read_to_string(&journal)
        .expect("read")
        .lines()
        .map(|l| {
            let turn = l.contains("\"op\":\"put\"") && l.contains("\"kind\":\"turn\"");
            let hit = turn && left > 0;
            left -= i32::from(hit);
            let l = if hit {
                l.replace("\"kind\":\"turn\"", "\"kind\":\"tuRn\"")
            } else {
                l.to_owned()
            };
            l + "\n"
        })
        .collect();
    assert_eq!(left, 0);
    std::fs::write(&journal, damaged).expect("damage");
    std::fs::remove_file(root.join(evorag_store::DB_FILE)).expect("lose the database");

    let (core, mut rx, _) = Core::start(config(&root, RootFormat::V05), Arc::new(cassette(0)))
        .await
        .expect("rebuild and start");
    core.settle().await;
    core.command(Command::ShowOldRoot);
    let Event::OldRootInfo {
        state: OldRootState::Kept(notice),
    } = until(&mut rx, |e| matches!(e, Event::OldRootInfo { .. })).await
    else {
        panic!("the old root is kept")
    };
    let OldRootStatus::Changed { added } = notice.status else {
        panic!("{:?}", notice.status)
    };
    assert_eq!(
        (added.lines, added.only_here, added.confirm_word().as_str()),
        (OldRootLines::Count(0), 5, "5")
    );
    let old = PathBuf::from(&notice.path);
    let seen = notice.seen.clone().expect("the state was checked");
    for discard_added in [None, Some(added)] {
        core.command(Command::DisposeOldRoot {
            seen: seen.clone(),
            missing_ok: false,
            discard_added,
        });
        let ev = until(&mut rx, |e| {
            matches!(
                e,
                Event::OldRootDisposed { .. } | Event::OldRootRejected { .. }
            )
        })
        .await;
        if discard_added.is_none() {
            let Event::OldRootRejected { error, .. } = ev else {
                panic!("{ev:?}")
            };
            assert_eq!(error.key, MessageKey::ResetOldChanged);
            assert!(old.join("evorag.redb").is_file());
        } else {
            assert!(matches!(ev, Event::OldRootDisposed { .. }), "{ev:?}");
            assert!(!old.exists());
        }
    }
    core.shutdown().await;
}

/// 古い根が別の根に替わっていれば、処分を断る理由と次にすることを状態に入れ (忘れるの画面が開いたままになる)、フォルダを
/// 手で消した後は、見つからない古い根として処分を記録できる (忘れるが止まり続けない)。
///
/// verifies: AC-FR-220-2 (コアの層: 断る理由と次にすること), 03 §10.2 (古い根の読み方)
#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_old_root_is_blocked_until_it_is_removed_by_hand() {
    use evorag_types::api::{OldRootState, OldRootStatus};
    let (_tmp, root, lock) = imported_fixture("v05-old-root-replaced");
    let (core, mut rx, _) = Core::start_locked(
        config(&root, RootFormat::V05),
        Arc::new(cassette(0)),
        Some(lock),
    )
    .await
    .expect("start");
    core.settle().await;
    let mut old: Option<PathBuf> = None;
    let mut hash = None;
    for step in ["kept", "replaced", "removed"] {
        match (step, &old) {
            ("replaced", Some(p)) => {
                evorag_store::testutil::raw_set_meta(p, "data_root.id", "another");
            }
            ("removed", Some(p)) => {
                std::fs::remove_dir_all(p).expect("remove by hand");
            }
            _ => {}
        }
        core.command(Command::ShowOldRoot);
        let Event::OldRootInfo {
            state: OldRootState::Kept(notice),
        } = until(&mut rx, |e| matches!(e, Event::OldRootInfo { .. })).await
        else {
            panic!("the old root is kept ({step})");
        };
        let keys: Vec<MessageKey> = notice.reasons.iter().map(|m| m.key).collect();
        let want = match step {
            "kept" => (OldRootStatus::Disposable, vec![]),
            "replaced" => (
                OldRootStatus::Blocked,
                vec![
                    MessageKey::ResetIdMismatch,
                    MessageKey::ResetOldNextByHand,
                    MessageKey::ResetOldNextMissing,
                ],
            ),
            _ => (OldRootStatus::Missing, vec![]),
        };
        assert_eq!((notice.status, keys), want, "{step}");
        hash = notice.seen;
        if step == "kept" {
            old = Some(PathBuf::from(&notice.path));
        }
    }
    core.command(Command::DisposeOldRoot {
        seen: hash.expect("the missing root was checked"),
        missing_ok: true,
        discard_added: None,
    });
    let ev = until(&mut rx, |e| {
        matches!(
            e,
            Event::OldRootDisposed { .. } | Event::OldRootRejected { .. }
        )
    })
    .await;
    core.shutdown().await;
    assert!(matches!(ev, Event::OldRootDisposed { .. }), "{ev:?}");
}

/// DB の壊れた古い根は、ジャーナルの会話が今の根にあるときだけ、数えられないものとして処分できる。手がかりを失えば、
/// 処分を断って、v0.4 で開かずにフォルダごと写すことを示す。手がかりが戻れば、確かめた様子で処分できる。
///
/// verifies: AC-FR-220-2 (コアの層: DB の無い古い根を会話で見分ける), 03 §10.2 (古い根の読み方)
#[tokio::test(flavor = "multi_thread")]
async fn an_old_root_without_a_database_is_recognized_by_its_conversations() {
    use evorag_types::api::{OldRootLines, OldRootState, OldRootStatus};
    let (tmp, root, lock) = imported_fixture("v05-old-root-broken");
    let (core, mut rx, _) = Core::start_locked(
        config(&root, RootFormat::V05),
        Arc::new(cassette(0)),
        Some(lock),
    )
    .await
    .expect("start");
    core.settle().await;
    let mut old: Option<PathBuf> = None;
    let mut hash = None;
    let mut seen = Vec::new();
    for step in ["kept", "broken", "no journal", "journal"] {
        if let Some(old) = &old {
            let journal = old.join(evorag_store::JOURNAL_DIR);
            let aside = tmp.path().join("journal-aside");
            match step {
                "broken" => {
                    // 中の退避の ID は手がかりになるので、会話だけにする。
                    let _ = std::fs::remove_dir_all(old.join("backups"));
                    std::fs::write(old.join(evorag_store::DB_FILE), b"not a database")
                        .expect("damage");
                }
                "no journal" => std::fs::rename(&journal, &aside).expect("move the journal"),
                _ => std::fs::rename(&aside, &journal).expect("move it back"),
            }
        }
        core.command(Command::ShowOldRoot);
        let Event::OldRootInfo {
            state: OldRootState::Kept(notice),
        } = until(&mut rx, |e| matches!(e, Event::OldRootInfo { .. })).await
        else {
            panic!("the old root is kept ({step})");
        };
        let keys: Vec<MessageKey> = notice.reasons.iter().map(|m| m.key).collect();
        old.get_or_insert_with(|| PathBuf::from(&notice.path));
        hash = notice.seen;
        seen.push((notice.status, keys));
    }
    let added = match seen[1].0 {
        OldRootStatus::Changed { added } => added,
        other => panic!("{other:?}"),
    };
    assert_eq!(added.lines, OldRootLines::NoDatabase);
    assert_eq!(
        seen,
        [
            (OldRootStatus::Disposable, vec![]),
            (OldRootStatus::Changed { added }, vec![]),
            (
                OldRootStatus::Blocked,
                vec![
                    MessageKey::ResetOldUnconfirmed,
                    MessageKey::ResetOldNextNoDatabase,
                    MessageKey::ResetOldNextMissing
                ]
            ),
            (OldRootStatus::Changed { added }, vec![]),
        ]
    );
    core.command(Command::DisposeOldRoot {
        seen: hash.expect("the root was checked"),
        missing_ok: false,
        discard_added: Some(added),
    });
    let ev = until(&mut rx, |e| {
        matches!(
            e,
            Event::OldRootDisposed { .. } | Event::OldRootRejected { .. }
        )
    })
    .await;
    core.shutdown().await;
    assert!(matches!(ev, Event::OldRootDisposed { .. }), "{ev:?}");
    assert!(!old.expect("a path").exists());
}

/// 読むだけで開いた v0.5 の根の報告 (`doctor` と同じ求め方、03 §10)。
fn root_report(root: &Path) -> evorag_core::root_report::RootReport {
    evorag_store::inspect::with_read(root, |r| {
        evorag_core::root_report::report(r, PromptLanguage::Ja, false, NOW)
    })
    .expect("not in use")
    .expect("a database")
}

/// どの単位にも当たらなかった取り込みの private: 取り込みの最初の導出の前は数えず (`doctor` は「まだ導いていない」)、
/// 導出の後は数える。見本の解かずに残る private (えびの値だけ) は、台帳が無く単位が無いので当たらない (猫の private
/// は解いたので数えない)。`/memory` の一覧も同じ数を持つ。取り込んでいない根では数えない。
///
/// verifies: 04 §7.5 (取り込んだ指示の位置: `doctor` と `/memory` で示す), AC-FR-219-4 (どの単位にも当たらなかった取り込みの private が `doctor` に示される)
#[tokio::test(flavor = "multi_thread")]
async fn unmatched_imported_privates_are_counted_for_doctor_and_memory() {
    use evorag_core::root_report::ImportedPrivates;
    let (_tmp, root, lock) = imported_fixture("v05-unmatched");
    drop(lock);
    // 取り込んだだけ (導出の前)。
    assert_eq!(
        root_report(&root).imported_privates,
        Some(ImportedPrivates::NotDerived)
    );
    let lock = evorag_store::lock::DataRootLock::acquire(&root).expect("lock");
    let (core, mut rx, _) = Core::start_locked(
        config(&root, RootFormat::V05),
        Arc::new(cassette(0)),
        Some(lock),
    )
    .await
    .expect("start");
    core.settle().await;
    core.settle_background().await;
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } = until(&mut rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    core.shutdown().await;
    assert_eq!(list.unmatched_imported_privates, 1, "{list:?}");
    assert_eq!(
        root_report(&root).imported_privates,
        Some(ImportedPrivates::Unmatched(1))
    );

    // 取り込んでいない根は数えない。
    let tmp = TempDir::new("v05-not-imported");
    let fresh = tmp.path().join("evorag");
    let (core, mut rx, _) = Core::start(config(&fresh, RootFormat::V05), Arc::new(cassette(0)))
        .await
        .expect("start");
    core.settle().await;
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } = until(&mut rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    core.shutdown().await;
    assert_eq!(list.unmatched_imported_privates, 0);
    assert_eq!(
        root_report(&fresh).imported_privates,
        Some(ImportedPrivates::NotImported)
    );
}

/// ジャーナルに書く種類の記録 (種類と ID → 封筒)。
fn journaled(store: &Store) -> BTreeMap<(&'static str, Id), evorag_store::Envelope> {
    let r = store.read().expect("read");
    let mut out = BTreeMap::new();
    for kind in [
        evorag_memory::KIND_SESSION,
        KIND_TURN,
        "signal",
        "recall_feedback",
        "setting",
        "model_binding",
        evorag_memory::KIND_DIRECTIVE,
    ] {
        r.for_each(kind, |x| {
            if let Read::Ok(e) = x {
                out.insert((kind, e.id), e);
            }
            true
        })
        .expect("for each");
    }
    out
}

/// 利用者の操作 (private) を、取り込みの後の根に書く。
fn mark_private(root: &Path) {
    let store = Arc::new(open_v05(root));
    let (writer, handle) = evorag_store::Writer::new(store.clone()).expect("a writer");
    let thread = std::thread::spawn(move || writer.run());
    let clock: Arc<ManualClock> = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
    let ids = UuidV7Gen::with_seed(clock.clone(), 21);
    let w = evorag_memory::Writes {
        clock: &*clock,
        ids: &ids,
    };
    let mut body = evorag_memory::DirectiveBody::new(evorag_memory::DirectiveOp::Private);
    body.entity = Some("self".into());
    body.aspect = Some("hobby".into());
    body.vks = vec!["00".repeat(32)];
    let (_, ops) = w.directive(&body).expect("a directive");
    handle
        .submit_wait(evorag_store::WriteRequest::conversation(ops))
        .expect("write");
    handle.shutdown();
    thread.join().expect("the writer");
}

/// 取り込んで使ってきた根は、DB を失っても (ファイルが無い・壊れている、退避も無い)、ジャーナルから作り直して、通常の
/// 起動・寝かせ・`repair` で開ける。取り込んだ記録と指示、取り込みの後の会話と操作は残らず戻り、忘れる・private は
/// 伏せ続け、取り込みの記録 (`import.*`) と `doctor` の報告も戻る。何度開き直しても同じ。
///
/// verifies: 03 §8 (DB のファイルの破損), 03 §3.1.1 (`import.report` をジャーナルにも書く), 03 §12.4 (書き方)
#[tokio::test(flavor = "multi_thread")]
async fn an_imported_root_that_lost_its_database_is_rebuilt_from_the_journal() {
    const IMPORT_META: [&str; 4] = [
        meta::IMPORT_SOURCE,
        meta::IMPORT_REPORT,
        meta::IMPORT_OLD_ROOT,
        meta::FORGET_KEY,
    ];
    let (tmp, root, lock) = imported_fixture("v05-lost-db");
    let (core, mut rx, _) = Core::start_locked(
        config(&root, RootFormat::V05),
        Arc::new(cassette(1)),
        Some(lock),
    )
    .await
    .expect("start the imported root");
    core.settle().await;
    core.settle_background().await;
    new_session(&core, &mut rx, "取り込みの後の話").await;
    say(&core, &mut rx, "週末は川沿いを走っています。").await;
    core.shutdown().await;
    mark_private(&root);
    let (before, metas) = {
        let store = open_v05(&root);
        (
            journaled(&store),
            IMPORT_META.map(|k| store.meta(k).expect("meta")),
        )
    };
    assert!(metas.iter().all(Option::is_some), "{metas:?}");
    assert!(before.len() > 40, "{}", before.len());
    let _ = std::fs::remove_dir_all(root.join("backups"));

    for (case, broken, repair) in [
        ("missing, start", false, false),
        ("missing, repair", false, true),
        ("broken, start", true, false),
        ("broken, repair", true, true),
    ] {
        let lost = tmp.path().join(case.replace(", ", "-"));
        copy_dir(&root, &lost);
        let db = lost.join(evorag_store::DB_FILE);
        let repair_run = || {
            let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
            evorag_core::repair::run(evorag_core::repair::RepairOptions {
                data_root: lost.clone(),
                root_format: RootFormat::V05,
                evorag_version: "0.5.0".into(),
                config_file: None,
                prompt_language: PromptLanguage::Ja,
                clock: clock.clone(),
                ids: Arc::new(UuidV7Gen::with_seed(clock, 13)),
            })
        };
        if broken {
            // 壊れたファイルは、消さずに `broken/` へ移して知らせる。次は DB の無い根として開く。
            std::fs::write(&db, vec![7u8; 40_000]).expect("damage the database");
            if repair {
                let e = repair_run().expect_err("the broken file is moved aside");
                assert!(format!("{e:?}").contains("Broken"), "{case}: {e:?}");
            } else {
                let e = Core::start(config(&lost, RootFormat::V05), Arc::new(cassette(0)))
                    .await
                    .err()
                    .expect("the broken file is moved aside");
                assert!(
                    matches!(e, StartError::Store(OpenError::Broken { .. })),
                    "{case}: {e:?}"
                );
            }
            assert!(lost.join("broken").is_dir(), "{case}");
        } else {
            std::fs::remove_file(&db).expect("lose the database");
        }
        if repair {
            repair_run().unwrap_or_else(|e| panic!("{case}: {e:?}"));
        }
        // 通常の起動と寝かせ (`evorag sleep` も同じ開き方) を、2 回。
        for round in 0..2 {
            let (core, mut rx, _) =
                Core::start(config(&lost, RootFormat::V05), Arc::new(cassette(0)))
                    .await
                    .unwrap_or_else(|e| panic!("{case}, round {round}: {e:?}"));
            core.settle().await;
            core.command(Command::Sleep);
            until(&mut rx, |e| matches!(e, Event::SleepFinished { .. })).await;
            core.settle_background().await;
            let titles: Vec<String> = core.sessions(20).into_iter().map(|s| s.title).collect();
            assert!(
                titles.iter().any(|t| t == "取り込みの後の話"),
                "{case}: {titles:?}"
            );
            core.shutdown().await;
        }

        let report = root_report(&lost);
        assert!(report.imported_privates.is_some(), "{case}: {report:?}");
        let store = open_v05(&lost);
        assert_eq!(
            IMPORT_META.map(|k| store.meta(k).expect("meta")),
            metas,
            "{case}"
        );
        let after = journaled(&store);
        for (id, e) in &before {
            assert_eq!(after.get(id), Some(e), "{case}: {id:?}");
        }
        // 忘れるの `[非表示]` と、取り込んだ private は、戻した根でも伏せる。
        let r = store.read().expect("read");
        let masker = evorag_memory::Masker::load(&r, redaction_marker("ja")).expect("a masker");
        for (turn, value) in [
            (HIDDEN_TURN, "将棋"),
            ("01a1dc91-6ac0-7000-81df-da7a5eb236f8", "えび"),
        ] {
            let turn: Id = turn.parse().expect("an id");
            let Some(Read::Ok(env)) = r.get(KIND_TURN, turn).expect("get") else {
                panic!("{case}: the turn is back");
            };
            let body: TurnBody = env.body_as().expect("a turn");
            assert!(body.text.contains(value), "{case}: {}", body.text);
            let masked = masker.mask(
                &[evorag_memory::TurnText {
                    id: turn,
                    rev: turn_rev(&env),
                    text: &body.text,
                }],
                "[非表示]",
            );
            assert!(!masked[0].contains(value), "{case}: {masked:?}");
        }
    }
}
