//! `evorag doctor --deep` の終了コードと文言 (03 §10.1、07 §5)。実行ファイルを起動して確かめる。食い違いの数え方は
//! evorag-core の試験 (`crates/evorag-core/tests/doctor_deep.rs`) で確かめる。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;

use evorag_store::lock::DataRootLock;
use evorag_store::testutil::TempDir;
use evorag_store::{OpenOptions, Store, WriteRequest, Writer};
use evorag_types::{SystemClock, UuidV7Gen};

/// 繋がらない llama-server (読むだけの点検の接続の行が、すぐに失敗する)。
const CONFIG: &str = "[llm.chat]\nurl = \"http://127.0.0.1:9\"\n";

fn evorag(dir: &Path, args: &[&str]) -> Output {
    let cfg = dir.join("config.toml");
    std::fs::write(&cfg, CONFIG).expect("write the config");
    let exe = std::env::var_os("NEXTEST_BIN_EXE_evorag")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_evorag").into());
    Command::new(exe)
        .arg("--config")
        .arg(&cfg)
        .arg("--data-root")
        .arg(dir.join("data"))
        .args(args)
        .output()
        .expect("run evorag")
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// v0.5 の根に、セッション 1 つと忘れるの鍵を書く (導出はしていないので、導出の記録は無い)。`leftover` なら、発話の
/// ターンを 1 つと、そのターンを伏せ字にしたことにする忘れるの指示を書く (ターンの本文は伏せ字にしない。忘れた値の
/// 残りとして数える)。
fn v05_root(root: &Path) {
    v05_root_with(root, false);
}

fn v05_root_with(root: &Path, leftover: bool) {
    let clock = Arc::new(SystemClock);
    let (kinds, plan) = evorag_memory::v05_root();
    let (store, _) = Store::open_with(
        OpenOptions {
            data_root: root.to_path_buf(),
            evorag_version: "0.5.0".into(),
            kinds,
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::new(clock.clone())),
            config_file: None,
        },
        plan,
    )
    .expect("open the v0.5 root");
    let store = Arc::new(store);
    let (w, h) = Writer::new(store.clone()).expect("a writer");
    let t = std::thread::spawn(move || w.run());
    evorag_core::forget_key::ensure(&store, Some(&h)).expect("a forget key");
    let writes = evorag_memory::Writes {
        clock: &*clock,
        ids: &**store.ids(),
    };
    let (session, ops) = writes.create_session("架空の題").expect("a session");
    h.submit_wait(WriteRequest::conversation(ops))
        .expect("write");
    if leftover {
        let s = match store
            .read()
            .expect("read")
            .get(evorag_memory::KIND_SESSION, session)
        {
            Ok(Some(evorag_store::Read::Ok(e))) => e,
            other => panic!("the session is not readable: {other:?}"),
        };
        let (turn, ops) = writes
            .user_turn(&s, "架空の町に住んでいます。")
            .expect("an utterance");
        h.submit_wait(WriteRequest::conversation(ops))
            .expect("write");
        let mut forget = evorag_memory::DirectiveBody::new(evorag_memory::DirectiveOp::Forget);
        forget.redact = true;
        forget.turns = vec![turn];
        forget.redactions = vec![evorag_memory::DirectiveRedaction {
            turn,
            rev_before: 0,
            rev_after: 1,
            start: 0,
            end: 9,
            hash: "0".repeat(64),
        }];
        let (_, ops) = writes.directive(&forget).expect("a directive");
        h.submit_wait(WriteRequest::conversation(ops))
            .expect("write");
    }
    h.shutdown();
    t.join().expect("the writer");
}

/// データ根のすべてのファイルの (相対パス → (中身, 更新時刻))。
fn files(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)> {
    fn walk(
        base: &Path,
        dir: &Path,
        out: &mut BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)>,
    ) {
        for e in std::fs::read_dir(dir).expect("read the folder") {
            let e = e.expect("an entry");
            let p = e.path();
            let m = e.metadata().expect("metadata");
            if m.is_dir() {
                walk(base, &p, out);
            } else {
                let rel = p.strip_prefix(base).expect("inside").to_path_buf();
                out.insert(
                    rel,
                    (
                        std::fs::read(&p).expect("read a file"),
                        m.modified().expect("a modification time"),
                    ),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// まだ導いていない v0.5 の根では、指紋の記録が無いことを示して 1 で終わり、データ根のファイルを変えない。ロックを
/// ほかのプロセスが持っていれば 2。DB が無ければ 0。
///
/// verifies: 03 §10.1 (終了コード 0・1・2、書かない), AC-FR-207-2 (書き込みをしない)
#[test]
fn doctor_deep_exit_codes_and_no_writes() {
    let tmp = TempDir::new("cli-doctor-deep");
    let data = tmp.path().join("data");

    // DB が無い根。
    std::fs::create_dir_all(&data).expect("the data root");
    let out = evorag(tmp.path(), &["doctor", "--deep"]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{t}");
    assert!(t.contains("データベースがまだ無いので"), "{t}");

    // まだ導いていない根。
    v05_root(&data);
    let before = files(&data);
    let out = evorag(tmp.path(), &["doctor", "--deep"]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(t.contains("導出のし直しの照合: 単位を"), "{t}");
    assert!(t.contains("導出の記録が無いので"), "{t}");
    assert!(
        t.contains("world: 足りない 0 件、余分 0 件、中身が違う 0 件"),
        "{t}"
    );
    assert!(t.contains("導出の指紋: 記録がありません"), "{t}");
    assert!(
        t.contains("evorag を一度起動すると、単位を導き直します"),
        "{t}"
    );
    assert_eq!(files(&data), before, "doctor --deep must not write");

    // ほかのプロセスがデータ根を使っている。
    let lock = DataRootLock::acquire(&data).expect("the lock");
    let out = evorag(tmp.path(), &["doctor", "--deep"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    drop(lock);
}

/// 忘れた値の残りがあれば、置き場所ごとの件数と次にすることを示して 1 で終わり、データ根のファイルを変えない。
/// 忘れるの指示が無ければ、走査するものが無いことを示す。
///
/// verifies: 03 §10.1 (忘れた値の残りの走査、終了コード 1), AC-FR-207-2 (書き込みをしない)
#[test]
fn doctor_deep_reports_leftovers_of_forgotten_values() {
    let tmp = TempDir::new("cli-doctor-deep-forget");
    let data = tmp.path().join("data");
    v05_root(&data);
    let out = evorag(tmp.path(), &["doctor", "--deep"]);
    let t = text(&out);
    assert!(t.contains("忘れるの指示が無いので"), "{t}");

    let tmp = TempDir::new("cli-doctor-deep-forget-left");
    let data = tmp.path().join("data");
    v05_root_with(&data, true);
    let before = files(&data);
    let out = evorag(tmp.path(), &["doctor", "--deep"]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(t.contains("忘れるの指示 1 件について"), "{t}");
    assert!(
        t.contains("(1) ターンの本文: 残り 1 件、確かめられない 0 件"),
        "{t}"
    );
    assert!(t.contains("evorag repair"), "{t}");
    assert!(!t.contains("架空の町"), "values must not be shown: {t}");
    assert_eq!(files(&data), before, "doctor --deep must not write");
}

/// 記録の整合に食い違いが無ければそのことを示し、副索引を失った根では項目の件数と次にすることを示して 1 で終わり、
/// データ根のファイルを変えない。
///
/// verifies: 03 §10.1 (記録の整合、終了コード 1), AC-FR-207-2 (書き込みをしない)
#[test]
fn doctor_deep_reports_integrity_problems() {
    let tmp = TempDir::new("cli-doctor-deep-integrity");
    let data = tmp.path().join("data");
    v05_root(&data);
    let out = evorag(tmp.path(), &["doctor", "--deep"]);
    let t = text(&out);
    assert!(t.contains("記録の整合: 食い違いはありません"), "{t}");

    // セッションの更新時刻の副索引を失った根。
    let lost = evorag_store::testutil::raw_remove_lookups(&data, evorag_memory::KIND_SESSION);
    assert_eq!(lost, 1);
    let before = files(&data);
    let out = evorag(tmp.path(), &["doctor", "--deep"]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(
        t.contains(
            "副索引: 指す記録が無い 0 件、記録から作れるのに無い 1 件、記録から作れない 0 件"
        ),
        "{t}"
    );
    assert!(t.contains("記録の整合: 食い違いがあります"), "{t}");
    assert!(t.contains("evorag repair"), "{t}");
    assert!(!t.contains("架空の題"), "values must not be shown: {t}");
    assert_eq!(files(&data), before, "doctor --deep must not write");
}

/// `--deep` の `--help` の文は、UI の言語のカタログから当てる (07 §5)。
#[test]
fn doctor_deep_has_help() {
    let tmp = TempDir::new("cli-doctor-deep-help");
    let out = evorag(tmp.path(), &["doctor", "--help"]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{t}");
    assert!(t.contains("--deep"), "{t}");
    assert!(t.contains("全記録を深く調べる"), "{t}");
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

/// 導き終えた v0.5 の根を、コアを同じプロセスで動かして作る (llama-server は記録の再生、09 §3.3)。会話の文と値は
/// 架空のもの。
mod derived {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use evorag_core::{Core, CoreConfig, MemoryConfig, PromptLanguage, RootFormat};
    use evorag_llm::Generation;
    use evorag_llm::replay::ReplayClient;
    use evorag_memory::{
        AssistantTurn, KIND_SESSION, KIND_TURN, ModelProbeBody, TurnState, Writes,
    };
    use evorag_store::{Envelope, OpenOptions, Read, Store, WriteRequest, Writer};
    use evorag_types::api::{Command, Event, ForgetOptions, UnitAspect, UnitRow};
    use evorag_types::{Clock, ManualClock, SystemClock, Timestamp, UuidV7Gen};
    use tokio::sync::mpsc::UnboundedReceiver;

    const MIN: i64 = 60_000;

    /// 会話の値 (出力とログに出てはならない)。
    pub const VALUES: &[&str] = &["京都", "汐見坂", "住まい", "引っ越し"];

    fn chat_key() -> String {
        let meta = evorag_llm::ModelMeta {
            n_params: Some(1),
            size: Some(2),
            n_vocab: Some(3),
            n_ctx_train: None,
        };
        evorag_llm::model_key("/m/chat.gguf", &meta, "chat.gguf")
    }

    fn out(text: &str) -> String {
        format!(
            r#"{{"events": [{{"delta": {}}}, {{"done": {{"prompt_tokens": 120, "completion_tokens": 30}}}}]}}"#,
            serde_json::to_string(text).expect("a string")
        )
    }

    fn output(key: &str, aspect: &str, value: &str) -> String {
        out(&format!(
            r#"{{"keys": ["{key}"], "units": [{{"s": 1, "l": "world", "e": "self", "a": "{aspect}", "v": "{value}", "m": "fact", "tn": "current", "old": "", "when": ""}}], "corrections": []}}"#
        ))
    }

    fn chat() -> ReplayClient {
        ReplayClient::from_json(&format!(
            r#"{{
              "props": {{"build_info": "b1-test", "model_path": "/m/chat.gguf", "total_slots": 1,
                         "default_generation_settings": {{"n_ctx": 8192}}}},
              "models": {{"data": [{{"id": "chat.gguf", "meta": {{"n_params": 1, "size": 2, "n_vocab": 3}}}}]}},
              "health": true,
              "chats": [{}, {}]
            }}"#,
            output("家", "residence", "京都"),
            output("新居", "residence", "汐見坂"),
        ))
        .expect("a cassette")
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
            ids: Arc::new(UuidV7Gen::with_seed(clock, 7)),
        }
    }

    pub fn open_store(root: &Path, at: i64) -> Store {
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(at)));
        let (kinds, plan) = evorag_memory::v05_root();
        Store::open_with(
            OpenOptions {
                data_root: root.to_path_buf(),
                evorag_version: "0.5.0".into(),
                kinds,
                clock: clock.clone(),
                ids: Arc::new(UuidV7Gen::with_seed(clock, 5)),
                config_file: None,
            },
            plan,
        )
        .expect("open the v0.5 root")
        .0
    }

    /// 根の始まりの時刻 (今より 3 時間前。区切りは閉じている)。
    pub fn start_at() -> i64 {
        SystemClock.now().as_millis() - 180 * MIN
    }

    /// 2 つのセッション (住まい: 京都、引っ越し: 汐見坂) と点検の結果を書き、コアで区切りを呼んで単位を導き終える。
    pub async fn root(root: &Path) -> (Core, UnboundedReceiver<Event>) {
        let at = start_at();
        {
            let clock = Arc::new(ManualClock::new(Timestamp::from_millis(at)));
            let store = Arc::new(open_store(root, at));
            let (writer, handle) = Writer::new(store.clone()).expect("a writer");
            let thread = std::thread::spawn(move || writer.run());
            let ids = UuidV7Gen::with_seed(clock.clone(), 3);
            let w = Writes {
                clock: &*clock,
                ids: &ids,
            };
            let write = |ops| {
                handle
                    .submit_wait(WriteRequest::conversation(ops))
                    .expect("write");
            };
            let get = |kind: &str, id| -> Envelope {
                match store.read().expect("read").get(kind, id).expect("get") {
                    Some(Read::Ok(e)) => e,
                    other => panic!("{kind} is not readable: {other:?}"),
                }
            };
            write(
                w.save_probe(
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
                .expect("a probe"),
            );
            for (title, text) in [
                ("住まい", "私は京都に住んでいます。"),
                ("引っ越し", "先月、汐見坂に引っ越しました。"),
            ] {
                clock.advance(20 * MIN);
                let (s, ops) = w.create_session(title).expect("a session");
                write(ops);
                clock.advance(1_000);
                let (u, ops) = w.user_turn(&get(KIND_SESSION, s), text).expect("a turn");
                write(ops);
                clock.advance(1_000);
                let (_, ops) = w
                    .assistant_turn(
                        &get(KIND_SESSION, s),
                        &get(KIND_TURN, u),
                        AssistantTurn {
                            state: TurnState::Completed,
                            text: "そうなのですね。".into(),
                            model_key: Some(chat_key()),
                            generation: None,
                            attached: Vec::new(),
                            error: None,
                            recall: None,
                            obs: None,
                        },
                    )
                    .expect("a reply");
                write(ops);
            }
            handle.shutdown();
            thread.join().expect("the writer");
        }
        let (core, rx, _) = Core::start(config(root, at + 90 * MIN), Arc::new(chat()))
            .await
            .expect("start");
        core.hold(false);
        core.settle().await;
        core.settle_background().await;
        (core, rx)
    }

    /// 導き終えた根で、コアをもう一度起動する (区切りを呼ぶものは残っていない)。
    pub async fn root_again(root: &Path) -> (Core, UnboundedReceiver<Event>) {
        let empty = ReplayClient::from_json(
            r#"{
              "props": {"build_info": "b1-test", "model_path": "/m/chat.gguf", "total_slots": 1,
                        "default_generation_settings": {"n_ctx": 8192}},
              "models": {"data": [{"id": "chat.gguf", "meta": {"n_params": 1, "size": 2, "n_vocab": 3}}]},
              "health": true,
              "chats": []
            }"#,
        )
        .expect("a cassette");
        let (core, rx, _) = Core::start(config(root, start_at() + 120 * MIN), Arc::new(empty))
            .await
            .expect("start");
        core.hold(false);
        core.settle().await;
        core.settle_background().await;
        (core, rx)
    }

    async fn event_of(rx: &mut UnboundedReceiver<Event>, pred: impl Fn(&Event) -> bool) -> Event {
        loop {
            let ev = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("an event in time")
                .expect("open");
            if pred(&ev) {
                return ev;
            }
        }
    }

    /// 動いているコアで、辞書の属性 `aspect` の値 `value` の単位を伏せ字にして忘れる。
    pub async fn forget(core: &Core, rx: &mut UnboundedReceiver<Event>, value: &str) {
        core.hold(true);
        core.command(Command::ShowUnits);
        let Event::UnitsInfo { list } =
            event_of(rx, |e| matches!(e, Event::UnitsInfo { .. })).await
        else {
            unreachable!()
        };
        let target = list
            .groups
            .iter()
            .filter(|g| g.aspect == UnitAspect::Dict("residence".into()))
            .flat_map(|g| &g.rows)
            .find_map(|r| match r {
                UnitRow::Value { key, value: v, .. } if v == value => Some(key.clone()),
                _ => None,
            })
            .expect("the row");
        let options = ForgetOptions {
            redact: true,
            history: false,
            echo: true,
            others: false,
        };
        core.command(Command::PreviewUnitForget {
            target: target.clone(),
            options,
        });
        let Event::UnitForgetPreviewInfo { preview } =
            event_of(rx, |e| matches!(e, Event::UnitForgetPreviewInfo { .. })).await
        else {
            unreachable!()
        };
        core.command(Command::ForgetUnit {
            target,
            options,
            plan: preview.plan.expect("a plan"),
        });
        let ev = event_of(rx, |e| {
            matches!(
                e,
                Event::UnitForgotten { .. } | Event::UnitForgetRejected { .. }
            )
        })
        .await;
        assert!(matches!(ev, Event::UnitForgotten { .. }), "{ev:?}");
        core.hold(false);
        core.settle().await;
        core.settle_background().await;
    }

    /// 退避の一覧 (データ根の `backups/` の下の、DB を持つフォルダ)。
    pub fn backups(root: &Path) -> Vec<PathBuf> {
        evorag_store::restore::list_backups(root, None)
            .into_iter()
            .map(|b| b.dir)
            .collect()
    }
}

/// 出力に会話の値が出ていない。
fn assert_no_values(t: &str) {
    for v in derived::VALUES {
        assert!(!t.contains(v), "values must not be shown: {t}");
    }
}

/// 導き終えたきれいな根では、3 つの照合のどれにも食い違いが無く 0 で終わり、データ根のファイルを変えない。単位を
/// 1 件書き換えると、導出の食い違いの件数を示して 1 で終わる。値は出力に出さない。
///
/// verifies: AC-FR-207-2 (きれいな根で 0、単位を 1 件書き換えた根で導出の食い違いを示して 1、書き込みをしない、値を
/// 出さない), 03 §10.1
#[tokio::test(flavor = "multi_thread")]
async fn doctor_deep_exits_with_0_on_a_clean_root_and_1_on_a_rewritten_unit() {
    let tmp = TempDir::new("cli-doctor-deep-clean");
    let data = tmp.path().join("data");
    let (core, _rx) = derived::root(&data).await;
    core.shutdown().await;

    let before = files(&data);
    let out = evorag(tmp.path(), &["doctor", "--deep"]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{t}");
    assert!(t.contains("記録の整合: 食い違いはありません"), "{t}");
    assert!(t.contains("単位: 導き直した 2 件、保存した 2 件"), "{t}");
    assert!(
        t.contains("world: 足りない 0 件、余分 0 件、中身が違う 0 件"),
        "{t}"
    );
    assert!(t.contains("導出の指紋: 今の入力と合います"), "{t}");
    assert!(
        t.contains("導出のし直しの照合: 食い違いはありません"),
        "{t}"
    );
    assert!(t.contains("忘れるの指示が無いので"), "{t}");
    assert_no_values(&t);
    assert_eq!(files(&data), before, "doctor --deep must not write");

    // 単位を 1 件書き換える (保存した単位の本体の状態を変える)。
    let unit = {
        let store = derived::open_store(&data, derived::start_at());
        let mut found = None;
        store
            .read()
            .expect("read")
            .for_each(evorag_memory::KIND_UNIT, |x| {
                if let evorag_store::Read::Ok(e) = x
                    && found.is_none()
                {
                    found = Some(e);
                }
                true
            })
            .expect("units");
        found.expect("a unit")
    };
    let mut body: serde_json::Value = unit.body_as().expect("a unit body");
    body["private"] = serde_json::json!(!body["private"].as_bool().unwrap_or(false));
    let mut changed = unit.clone();
    changed.set_body(&body).expect("a body");
    evorag_store::testutil::raw_put_envelope(&data, &changed);
    let before = files(&data);
    let out = evorag(tmp.path(), &["doctor", "--deep"]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(
        t.contains("world: 足りない 0 件、余分 0 件、中身が違う 1 件"),
        "{t}"
    );
    assert!(t.contains("導出の指紋: 今の入力と合います"), "{t}");
    assert!(t.contains("evorag rebuild"), "{t}");
    assert_no_values(&t);
    assert_eq!(files(&data), before, "doctor --deep must not write");
}

/// 忘れた値が退避にだけ残る根 (忘れる前の退避を、写し直さずに置いた根) では、(7) に件数を示して 1 で終わり、データ根
/// の中の置き場所はどれも 0 のまま。忘れる前の台帳を書き戻すと (3) に数える。値は出力に出さない。
///
/// verifies: AC-FR-207-2 (忘れた値の残る退避・台帳に忘れた値の要素を残した根で、置き場所ごとの件数を示して 1、
/// 書き込みをしない、値を出さない), 03 §10.1 (忘れた値の残りの走査)
#[tokio::test(flavor = "multi_thread")]
async fn doctor_deep_exits_with_1_on_leftovers_in_a_backup_or_a_ledger() {
    let tmp = TempDir::new("cli-doctor-deep-backup");
    let data = tmp.path().join("data");
    let (core, rx) = derived::root(&data).await;
    core.shutdown().await;
    drop(rx);
    // 忘れる前の退避と台帳 (データ根の外にも写しておく)。
    let saved = tmp.path().join("saved-backup");
    let (made, ledgers) = {
        let store = derived::open_store(&data, derived::start_at() + 100 * 60_000);
        let made = store.pre_op_backup("test", &[]).expect("a backup");
        let mut ledgers = Vec::new();
        store
            .read()
            .expect("read")
            .for_each(evorag_memory::KIND_PROPOSAL, |x| {
                if let evorag_store::Read::Ok(e) = x {
                    ledgers.push(e);
                }
                true
            })
            .expect("ledgers");
        (made, ledgers)
    };
    copy_dir(&made, &saved);

    // コアで汐見坂を伏せ字にして忘れる (忘れる前の退避は写し直される)。
    let (core, mut rx) = derived::root_again(&data).await;
    derived::forget(&core, &mut rx, "汐見坂").await;
    core.shutdown().await;
    let out = evorag(tmp.path(), &["doctor", "--deep"]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{t}");
    assert!(
        t.contains("忘れた値の残りの走査: 残りは見つかりませんでした"),
        "{t}"
    );

    // 写し直す前の退避を置き場所に戻す: 退避にだけ残る。
    let kept = derived::backups(&data).len();
    copy_dir(
        &saved,
        &data
            .join("backups")
            .join("pre-op")
            .join("20261118T000000000Z-test-vcurrent"),
    );
    let before = files(&data);
    let out = evorag(tmp.path(), &["doctor", "--deep"]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(
        t.contains(&format!(
            "(7) 退避: {} 件を調べました (開けない退避 0 件)",
            kept + 1
        )),
        "{t}"
    );
    assert!(t.contains("本文の残り 1 件 (確かめられない 0 件)"), "{t}");
    for place in [
        "(1) ターンの本文: 残り 0 件",
        "(2) ジャーナル: 伏せ字の前の行の残り 0 行",
        "(3) 台帳: 残り 0 件",
        "(4) 単位: 残り 0 件",
    ] {
        assert!(t.contains(place), "{place}: {t}");
    }
    assert!(t.contains("evorag backups purge"), "{t}");
    assert_no_values(&t);
    assert_eq!(files(&data), before, "doctor --deep must not write");

    // 忘れる前の台帳 (汐見坂の要素を持つ) を書き戻す: (3) に数える。
    for l in &ledgers {
        evorag_store::testutil::raw_put_envelope(&data, l);
    }
    let before = files(&data);
    let out = evorag(tmp.path(), &["doctor", "--deep"]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(
        t.contains("(3) 台帳: 残り 1 件、確かめられない 0 件"),
        "{t}"
    );
    assert!(t.contains("データ根に残りがあります"), "{t}");
    assert_no_values(&t);
    assert_eq!(files(&data), before, "doctor --deep must not write");
}

/// v0.4 の根は調べずに取り込みを案内して 1 で終わり、何も書かない (03 §12.4)。
///
/// verifies: 03 §10.1 (v0.5 の根だけを調べる細目)
#[test]
fn doctor_deep_guides_a_v04_root_to_import() {
    let tmp = TempDir::new("cli-doctor-deep-v04");
    let data = tmp.path().join("data");
    // nextest が写しの中で走らせるとき (CI の no-network) は、実行時の値が写しの場所を指す (import_v04.rs と同じ)。
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    let fixture = manifest.join("../../tests/fixtures/db/0.4.0/root");
    copy_dir(&fixture, &data);
    let before = files(&data);
    let out = evorag(tmp.path(), &["doctor", "--deep"]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(t.contains("v0.4 の形式のデータ根は調べません"), "{t}");
    assert!(!t.contains("導出のし直しの照合"), "{t}");
    assert_eq!(files(&data), before, "doctor --deep must not write");
}

/// 起動 (ここでは `doctor` と `doctor --deep`) は、前の強制終了で一時のフォルダに残った写し (名前の PID のプロセスが
/// 無いもの) を消し、ほかの名前のものには触れない。`doctor --deep` の写しも、終われば残らない。
///
/// verifies: 03 §2.3 (起動での残りの片付け), 03 §10.1 (写しは調べ終えたら消す)
#[test]
fn startup_removes_leftover_temporary_copies() {
    let tmp = TempDir::new("cli-temp-copies");
    v05_root(&tmp.path().join("data"));
    let temp = tmp.path().join("temp");
    std::fs::create_dir(&temp).expect("the temporary folder");
    let mut child = Command::new(if cfg!(windows) { "cmd" } else { "true" })
        .args(if cfg!(windows) {
            &["/C", "exit 0"][..]
        } else {
            &[][..]
        })
        .spawn()
        .expect("a child process");
    let dead = child.id();
    child.wait().expect("the child ends");
    let leftover = temp.join(format!("evorag-deep-{dead}-1-0"));
    evorag_store::fsutil::create_private_dir_new(&leftover).expect("a leftover");
    std::fs::write(leftover.join("evorag.redb"), b"conversation").expect("a copy");
    let other = temp.join("evorag-deep-x");
    std::fs::create_dir(&other).expect("another folder");

    let run = |args: &[&str]| {
        let cfg = tmp.path().join("config.toml");
        std::fs::write(&cfg, CONFIG).expect("write the config");
        let exe = std::env::var_os("NEXTEST_BIN_EXE_evorag")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_evorag").into());
        Command::new(exe)
            .arg("--config")
            .arg(&cfg)
            .arg("--data-root")
            .arg(tmp.path().join("data"))
            .args(args)
            .env("TMP", &temp)
            .env("TEMP", &temp)
            .env("TMPDIR", &temp)
            .output()
            .expect("run evorag")
    };
    let out = run(&["doctor"]);
    assert!(!leftover.exists(), "{}", text(&out));
    assert!(other.is_dir());
    let out = run(&["doctor", "--deep"]);
    let left: Vec<String> = std::fs::read_dir(&temp)
        .expect("the temporary folder")
        .map(|e| {
            e.expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(left, ["evorag-deep-x"], "{}", text(&out));
}
