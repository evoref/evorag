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
