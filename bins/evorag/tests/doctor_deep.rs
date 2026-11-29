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

/// v0.5 の根に、セッション 1 つと忘れるの鍵を書く (導出はしていないので、導出の記録は無い)。
fn v05_root(root: &Path) {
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
    let (_, ops) = writes.create_session("架空の題").expect("a session");
    h.submit_wait(WriteRequest::conversation(ops))
        .expect("write");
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
