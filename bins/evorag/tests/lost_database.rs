//! 取り込んだ v0.5 の根が DB を失ったときの復元 (03 §6・§8・§12.4)。実行ファイルを起動して確かめる。会話はすべて架空
//! (11 §9.7)。見本 `tests/fixtures/db/0.4.0/root` を一時のフォルダの `data` に写して使う。

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::Arc;

mod common;

use evorag_memory::{DirectiveBody, DirectiveOp, KIND_SESSION, Writes};
use evorag_store::reset::read_records;
use evorag_store::root_rename::read_meta;
use evorag_store::testutil::{TempDir, raw_put_envelope};
use evorag_store::{
    DB_FILE, Envelope, OpenError, OpenOptions, OpenReport, Read, Store, WriteOp, WriteRequest,
    Writer, meta,
};
use evorag_types::{Clock, SystemClock, UuidV7Gen};

/// llama-server の無い設定 (どのコマンドも、利用者の llama-server に繋がない)。
const CONFIG: &str = "[llm.chat]\nurl = \"http://127.0.0.1:9\"\n";

fn fixture_root() -> PathBuf {
    let dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    dir.join("../../tests/fixtures/db/0.4.0/root")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create the copy");
    for e in std::fs::read_dir(from).expect("read the source") {
        let e = e.expect("an entry");
        let target = to.join(e.file_name());
        if e.file_type().expect("a file type").is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            std::fs::copy(e.path(), &target).expect("copy a file");
        }
    }
}

fn evorag(dir: &Path, args: &[&str], stdin: &str) -> Output {
    evorag_with(dir, CONFIG, args, stdin)
}

fn evorag_with(dir: &Path, config: &str, args: &[&str], stdin: &str) -> Output {
    let cfg = dir.join("config.toml");
    std::fs::write(&cfg, config).expect("write the config");
    let mut child = common::evorag_command(dir)
        .arg("--config")
        .arg(&cfg)
        .arg("--data-root")
        .arg(dir.join("data"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start evorag");
    // 標準入力を読まずに終わるコマンドもある。
    let _ = child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes());
    child.wait_with_output().expect("wait")
}

/// 偽の chat の llama-server (ループバック)。`setup` が見つけてモデルを記録しようとする相手。埋め込みとリランクは 501 で
/// 断る (chat のサーバと見分けさせる、S-02)。
fn fake_chat_server() -> String {
    use std::io::Read as _;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("an address"));
    std::thread::spawn(move || {
        for mut sock in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut tmp) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&tmp[..n]),
                    }
                }
                let head = String::from_utf8_lossy(&buf);
                let line = head.lines().next().unwrap_or_default();
                let (status, body) = if line.starts_with("GET /props") {
                    (
                        "200 OK",
                        r#"{"build_info":"b1-test","model_path":"/m/chat.gguf","total_slots":1,"default_generation_settings":{"n_ctx":8192}}"#,
                    )
                } else if line.starts_with("GET /v1/models") {
                    (
                        "200 OK",
                        r#"{"data":[{"id":"chat","meta":{"n_params":1,"size":2,"n_vocab":3}}]}"#,
                    )
                } else if line.starts_with("POST /v1/embeddings")
                    || line.starts_with("POST /v1/rerank")
                {
                    ("501 Not Implemented", r#"{"error":"not supported"}"#)
                } else {
                    ("200 OK", r#"{"status":"ok"}"#)
                };
                let _ = write!(
                    sock,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    url
}

/// `evorag setup --url <chat> --yes` (既定の接続先は探さない。手元の llama-server に繋がない)。
fn setup(dir: &Path, chat: &str) -> Output {
    let cfg = dir.join("config.toml");
    std::fs::write(&cfg, format!("[llm.chat]\nurl = \"{chat}\"\n")).expect("write the config");
    common::evorag_command(dir)
        .arg("--config")
        .arg(&cfg)
        .arg("--data-root")
        .arg(dir.join("data"))
        .args(["setup", "--url", chat, "--yes"])
        .env("EVORAG_TEST_SETUP_CANDIDATES", "")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run evorag setup")
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn open_store(root: &Path) -> Result<(Store, OpenReport), OpenError> {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let (kinds, plan) = evorag_memory::v06_root();
    Store::open_with(
        OpenOptions {
            data_root: root.to_path_buf(),
            evorag_version: env!("CARGO_PKG_VERSION").to_owned(),
            kinds,
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::new(clock)),
            config_file: None,
        },
        plan,
    )
}

/// 取り込みの後の会話の題。
const LATER: &str = "取り込みの後の話";

/// 見本を取り込んで入れ替え、その後に会話 (セッションと発話) と、利用者の操作 (private) を書く。
fn imported_with_later_work(dir: &Path) -> PathBuf {
    let data = dir.join("data");
    copy_dir(&fixture_root(), &data);
    let out = evorag(dir, &["import-v04"], "y\n");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    later_work(&data);
    data
}

/// 根 `data` (無ければ作る) に、会話 (セッションと発話) と、利用者の操作 (private) を書く。
fn later_work(data: &Path) {
    let store = Arc::new(open_store(data).expect("open the root").0);
    let (writer, handle) = Writer::new(store.clone()).expect("a writer");
    let thread = std::thread::spawn(move || writer.run());
    let ids = UuidV7Gen::new(Arc::new(SystemClock));
    let w = Writes {
        clock: &SystemClock,
        ids: &ids,
    };
    let write = |ops| {
        handle
            .submit_wait(WriteRequest::conversation(ops))
            .expect("write")
    };
    let (s, ops) = w.create_session(LATER).expect("a session");
    write(ops);
    let Ok(Some(Read::Ok(session))) = store.read().expect("read").get(KIND_SESSION, s) else {
        panic!("the session is readable");
    };
    let (_, ops) = w
        .user_turn(&session, "週末は川沿いを走っています。")
        .expect("a turn");
    write(ops);
    let mut private = DirectiveBody::new(DirectiveOp::Private);
    private.entity = Some("self".into());
    private.aspect = Some("hobby".into());
    private.vks = vec!["00".repeat(32)];
    let (_, ops) = w.directive(&private).expect("a directive");
    write(ops);
    handle.shutdown();
    thread.join().expect("the writer");
}

/// ジャーナルに書く種類の記録 (種類と ID → 封筒の本体)。
fn journaled(store: &Store) -> BTreeMap<(String, String), Envelope> {
    let r = store.read().expect("read");
    let mut out = BTreeMap::new();
    for kind in [
        "session",
        "turn",
        "signal",
        "recall_feedback",
        "setting",
        "model_binding",
        "directive",
    ] {
        r.for_each(kind, |x| {
            if let Read::Ok(e) = x {
                out.insert((kind.to_owned(), e.id.to_string()), e);
            }
            true
        })
        .expect("for each");
    }
    out
}

/// 根の全ファイル (ロックのファイルを除く) の相対パスと中身。
fn contents(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for e in std::fs::read_dir(dir).expect("read a directory") {
            let p = e.expect("an entry").path();
            if p.is_dir() {
                walk(base, &p, out);
            } else {
                let rel = p.strip_prefix(base).expect("under the base").to_path_buf();
                let name = rel.to_string_lossy().into_owned();
                if !name.starts_with("lock") {
                    out.insert(rel, std::fs::read(&p).expect("read"));
                }
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// 取り込んで使ってきた根 (退避なし) と、そのジャーナルに書く種類の記録。
fn used_root(dir: &Path) -> (PathBuf, BTreeMap<(String, String), Envelope>) {
    let data = imported_with_later_work(dir);
    let before = journaled(&open_store(&data).expect("open").0);
    let _ = std::fs::remove_dir_all(data.join("backups"));
    (data, before)
}

/// ジャーナルのファイル `f` から、照合の結果 (`import.report`) の行を除く。
fn drop_report_line(f: &Path) {
    let kept: String = std::fs::read_to_string(f)
        .expect("read")
        .lines()
        .filter(|l| !l.contains("\"import.report\""))
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(f, kept).expect("write");
}

fn lose_database(data: &Path, broken: bool) {
    let db = data.join(DB_FILE);
    if broken {
        std::fs::write(db, vec![7u8; 40_000]).expect("damage the database");
    } else {
        std::fs::remove_file(db).expect("lose the database");
    }
}

/// 取り込んで使ってきた根が DB を失った (ファイルが無い・壊れている、退避なし) ときの、`doctor`・`doctor --deep`・
/// `import-v04`・`repair`・`rebuild`。`doctor` はジャーナルから作り直せることを示し、`import-v04` は「取り込みは
/// 要らない」と断り (v0.4 の evorag を勧めない)、何も変えない。`repair` と `rebuild` はジャーナルから作り直して終わり、
/// 会話・取り込んだ記録・利用者の操作は残らず戻る。
///
/// verifies: 03 §8 (DB のファイルの破損), 03 §10 (`doctor`・`repair`), 03 §12.4 (取り込める根)
#[test]
fn an_imported_root_without_its_database_is_rebuilt_by_the_commands() {
    let tmp = TempDir::new("cli-lost-db");
    let (data, before) = used_root(tmp.path());
    for (broken, command) in [(false, "repair"), (false, "rebuild"), (true, "repair")] {
        let t = TempDir::new("cli-lost-db-case");
        let d = t.path().join("data");
        copy_dir(&data, &d);
        lose_database(&d, broken);
        let label = format!("broken {broken}, {command}");
        let lost = contents(&d);

        let out = evorag(t.path(), &["doctor"], "");
        let shown = text(&out);
        assert!(
            !shown.contains("まだありません (初回の起動"),
            "{label}: {shown}"
        );
        if !broken {
            assert!(
                shown.contains("次の起動でジャーナルから作り直します"),
                "{label}: {shown}"
            );
        }
        let out = evorag(t.path(), &["reset", "--old", "--yes"], "");
        let shown = text(&out);
        assert_eq!(out.status.code(), Some(1), "{label}: {shown}");
        assert!(shown.contains("evorag を一度起動して"), "{label}: {shown}");
        assert!(!shown.contains("作った根ではない"), "{label}: {shown}");
        assert_eq!(contents(&d), lost, "{label}: nothing changed");
        let out = evorag(t.path(), &["import-v04"], "y\ny\n");
        let shown = text(&out);
        assert_eq!(out.status.code(), Some(1), "{label}: {shown}");
        assert!(shown.contains("もう新しい形式 (0.5)"), "{label}: {shown}");
        assert!(!shown.contains("v0.4 の evorag"), "{label}: {shown}");
        assert_eq!(contents(&d), lost, "{label}: nothing changed");

        if broken {
            // 壊れたファイルは消さずに移し、次にすることを示す (退避が無いときを含む)。
            let out = evorag(t.path(), &[command], "");
            let shown = text(&out);
            assert_eq!(out.status.code(), Some(2), "{label}: {shown}");
            assert!(
                shown.contains("退避が無ければ、evorag を起動すると"),
                "{label}: {shown}"
            );
        }
        let out = evorag(t.path(), &[command], "");
        assert_eq!(out.status.code(), Some(0), "{label}: {}", text(&out));
        let out = evorag(t.path(), &["doctor"], "");
        let shown = text(&out);
        assert_eq!(out.status.code(), Some(0), "{label}: {shown}");
        assert!(shown.contains("写した記録 47 件"), "{label}: {shown}");
        let (store, _) = open_store(&d).unwrap_or_else(|e| panic!("{label}: {e}"));
        assert_eq!(journaled(&store), before, "{label}");
    }
}

/// 照合の結果 (`import.report`) の行も失った根 (行の壊れたジャーナル) は、どのコマンドも開かずに断る。ふだん使う名前の
/// データ根では、フォルダを残して退避から戻すよう示し、`import-v04` を勧めない。`.v05-import` の根では、元のデータ根で
/// `import-v04` を実行するよう示す。どれも何も消さない。
///
/// verifies: 03 §12.4 (書き方), NFR-604
#[test]
fn a_root_without_its_import_report_is_refused_without_advising_an_import() {
    let tmp = TempDir::new("cli-no-report");
    let (data, _) = used_root(tmp.path());
    for f in std::fs::read_dir(data.join("journal")).expect("the journal") {
        drop_report_line(&f.expect("an entry").path());
    }
    lose_database(&data, false);

    // `repair` の前 (DB が無い): 作り直すとは示さず、何も書かない。
    let journal = contents(&data.join("journal"));
    for (args, code) in [(&["doctor"][..], 0), (&["doctor", "--deep"], 1)] {
        let out = evorag(tmp.path(), args, "");
        let shown = text(&out);
        assert_eq!(out.status.code(), Some(code), "{args:?}: {shown}");
        assert!(
            shown.contains("このフォルダを消さずに残し")
                && shown.contains("journal フォルダに残っています"),
            "{args:?}: {shown}"
        );
        assert!(
            !shown.contains("次の起動でジャーナルから作り直します"),
            "{args:?}: {shown}"
        );
        assert!(!data.join(DB_FILE).exists());
    }
    for (args, code) in [
        (&["repair"][..], 2),
        (&["rebuild"], 2),
        (&["rebuild", "--ledgers", "--yes"], 2),
        (&["doctor"], 0),
        (&["doctor", "--deep"], 1),
    ] {
        let out = evorag(tmp.path(), args, "");
        let shown = text(&out);
        assert_eq!(out.status.code(), Some(code), "{args:?}: {shown}");
        assert!(
            shown.contains("このフォルダを消さずに残し") && shown.contains("evorag restore"),
            "{args:?}: {shown}"
        );
        assert!(
            !shown.contains("evorag import-v04 を実行"),
            "{args:?}: {shown}"
        );
        assert!(data.join(DB_FILE).is_file());
    }
    let out = evorag(tmp.path(), &["reset", "--old", "--yes"], "");
    let shown = text(&out);
    assert_eq!(out.status.code(), Some(1), "{shown}");
    assert!(shown.contains("フォルダも消さずに残し"), "{shown}");
    assert!(!shown.contains("evorag import-v04"), "{shown}");
    // 断るたびに、ジャーナルはそのまま。
    assert_eq!(contents(&data.join("journal")), journal);

    // 止まった取り込みの新しい根の名前。
    let t = TempDir::new("cli-no-report-new");
    let new = t.path().join("data.v05-import");
    copy_dir(&data, &new);
    std::fs::create_dir(t.path().join("data")).expect("the original");
    let out = common::evorag_command(t.path())
        .arg("--config")
        .arg(tmp.path().join("config.toml"))
        .arg("--data-root")
        .arg(&new)
        .arg("repair")
        .output()
        .expect("start evorag");
    let shown = text(&out);
    assert_eq!(out.status.code(), Some(2), "{shown}");
    assert!(shown.contains("evorag import-v04 を実行"), "{shown}");
    assert!(new.join(DB_FILE).is_file() && new.join("journal").is_dir());
}

/// 退避から戻した取り込みの根も、そのまま開ける (退避の DB は照合の結果を持つ)。
#[test]
fn an_imported_root_is_restored_from_its_backup() {
    let tmp = TempDir::new("cli-lost-restore");
    let data = imported_with_later_work(tmp.path());
    let (before, backup) = {
        let (s, _) = open_store(&data).expect("open");
        let b = s.daily_backup(None).expect("a backup").expect("made");
        (journaled(&s), b)
    };
    lose_database(&data, false);
    let out = evorag(
        tmp.path(),
        &["restore", &backup.display().to_string()],
        "y\n",
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(journaled(&open_store(&data).expect("open").0), before);

    // 照合の結果の行も失った根: 断る案内のとおりに、`backups list` に退避が出て、戻せば開ける (断る前に作った DB は、
    // 前の `data_root.id` を持たない)。
    for f in std::fs::read_dir(data.join("journal")).expect("the journal") {
        drop_report_line(&f.expect("an entry").path());
    }
    lose_database(&data, false);
    let out = evorag(tmp.path(), &["repair"], "");
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    let out = evorag(tmp.path(), &["backups", "list"], "");
    let shown = text(&out);
    assert!(
        shown.contains(&backup.file_name().expect("named").display().to_string()),
        "{shown}"
    );
    let out = evorag(
        tmp.path(),
        &["restore", &backup.display().to_string()],
        "y\n",
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(journaled(&open_store(&data).expect("open").0), before);
}

/// DB のファイルを失った根に、この根の退避があれば、尋ねられない書くコマンド (`repair`・`rebuild`・`sleep`・`setup` の
/// モデルの記録) は作り直さずに、退避から戻せることと `evorag restore` を示して 2 で終わる (DB を作らず、データ根の何も
/// 変えない)。`doctor` は読むだけで DB を作らず、次の起動で退避から戻すかを尋ねることと `evorag restore` を示す (ジャーナルから作り直すとは言わない)。示したとおりに
/// 戻すと、退避の後の会話もジャーナルから戻る。退避が無ければ、今までどおり作り直す (上の
/// `an_imported_root_without_its_database_is_rebuilt_by_the_commands`)。
///
/// verifies: AC-FR-224-1, 03 §8 (DB のファイルが無いとき: TUI のほかの書くコマンドは退避から戻せることを示して 2)
#[test]
fn a_root_that_lost_its_database_points_at_its_backup_instead_of_rebuilding() {
    let tmp = TempDir::new("cli-lost-backup");
    let data = imported_with_later_work(tmp.path());
    let (before, backup) = {
        let (s, _) = open_store(&data).expect("open");
        let b = s.daily_backup(None).expect("a backup").expect("made");
        (journaled(&s), b)
    };
    lose_database(&data, false);
    let lost = contents(&data);
    let shown_backup = data.join("backups").display().to_string();

    let out = evorag(tmp.path(), &["doctor"], "");
    let shown = text(&out);
    assert_eq!(out.status.code(), Some(0), "doctor: {shown}");
    assert!(
        shown.contains("退避とジャーナルから戻すかを尋ねます")
            && shown.contains(&shown_backup)
            && !shown.contains("次の起動でジャーナルから作り直します"),
        "doctor: {shown}"
    );
    assert_eq!(contents(&data), lost, "doctor: nothing changed");

    let out = setup(tmp.path(), &fake_chat_server());
    let shown = text(&out);
    assert_eq!(out.status.code(), Some(2), "setup: {shown}");
    assert!(
        shown.contains("データベースのファイルがありません")
            && shown.contains("evorag restore")
            && shown.contains(&shown_backup),
        "setup: {shown}"
    );
    assert!(!data.join(DB_FILE).exists(), "setup: no database is made");
    assert_eq!(contents(&data), lost, "setup: nothing changed");
    for args in [
        &["repair"][..],
        &["rebuild"],
        &["rebuild", "--index"],
        &["sleep", "--yes"],
    ] {
        let out = evorag(tmp.path(), args, "y\n");
        let shown = text(&out);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {shown}");
        assert!(
            shown.contains("データベースのファイルがありません")
                && shown.contains("evorag restore")
                && shown.contains(&data.join("backups").display().to_string()),
            "{args:?}: {shown}"
        );
        assert_eq!(contents(&data), lost, "{args:?}: nothing changed");
    }
    let out = evorag(tmp.path(), &["doctor"], "");
    let shown = text(&out);
    assert!(
        shown.contains("ファイルがありません") && shown.contains("evorag restore"),
        "doctor: {shown}"
    );
    assert_eq!(contents(&data), lost, "doctor: nothing changed");
    let out = evorag(
        tmp.path(),
        &["restore", &backup.display().to_string()],
        "y\n",
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(journaled(&open_store(&data).expect("open").0), before);
}

/// TUI の起動 (下位のコマンドなし) を、標準入力に `answer` を渡して動かす。戻すかの問いの後は llama-server に繋がらない
/// (設定の接続先 `127.0.0.1:9` は閉じている) ので、画面を出す前に終わる。終わらなければ `LIMIT` で止めて、それまでの
/// 出力を返す。
fn evorag_start(dir: &Path, answer: &str) -> Output {
    const LIMIT: std::time::Duration = std::time::Duration::from_secs(120);
    let cfg = dir.join("config.toml");
    std::fs::write(&cfg, CONFIG).expect("write the config");
    let mut child = common::evorag_command(dir)
        .arg("--config")
        .arg(&cfg)
        .arg("--data-root")
        .arg(dir.join("data"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start evorag");
    let _ = child
        .stdin
        .take()
        .expect("stdin")
        .write_all(answer.as_bytes());
    let started = std::time::Instant::now();
    while child.try_wait().expect("wait").is_none() {
        if started.elapsed() > LIMIT {
            let _ = child.kill();
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    child.wait_with_output().expect("wait")
}

/// DB のファイルを失った根に、この根の退避があれば、TUI の起動は作り直す前に、退避があることを示して、最新の退避と
/// ジャーナルから戻すかを尋ねる。y なら示した退避から戻し、退避の後の会話もジャーナルから戻る。y 以外なら、退避を使わずに
/// ジャーナルだけから作り直すと示し、退避は残す。
///
/// verifies: AC-FR-224-1, 03 §8 (DB のファイルが無いとき: TUI は戻すかを尋ねる)
#[test]
fn the_tui_start_asks_to_restore_a_root_that_lost_its_database() {
    for answer in ["y\n", "n\n"] {
        let tmp = TempDir::new("cli-lost-ask");
        let data = imported_with_later_work(tmp.path());
        let (before, backup) = {
            let (s, _) = open_store(&data).expect("open");
            let b = s.daily_backup(None).expect("a backup").expect("made");
            (journaled(&s), b)
        };
        lose_database(&data, false);
        let out = evorag_start(tmp.path(), answer);
        let shown = text(&out);
        // 示す退避は、いま作った日次か、同じ時に作った週次 (最新のもの)。
        assert!(backup.starts_with(data.join("backups")));
        let place = data.join("backups").display().to_string();
        assert!(
            shown.contains("データベースのファイルがありません。ジャーナルに記録があり")
                && shown.contains(&format!("このデータ根の退避 ({place}"))
                && shown.contains("最新の退避とジャーナルから会話を戻しますか?"),
            "{answer:?}: {shown}"
        );
        if answer == "y\n" {
            assert!(
                shown.contains(&format!("退避 {place}")) && shown.contains("から戻しました"),
                "{shown}"
            );
        } else {
            assert!(
                shown.contains("退避を使わずに、ジャーナルだけから会話を作り直します")
                    && !shown.contains("から戻しました"),
                "{shown}"
            );
            assert!(backup.join(DB_FILE).is_file(), "the backup stays");
        }
        // どちらでも、会話と利用者の操作は残らず戻る。
        assert_eq!(
            journaled(&open_store(&data).expect("open").0),
            before,
            "{answer:?}"
        );
    }
}

/// 退避の置き場所 (`storage.backup_dir`) を変えた後も、`doctor` と `reset` が前の置き場所のこの根の退避を見つける。
/// DB を消しても (ジャーナルの行で)、ジャーナルから DB を作り直した後も見つける。
///
/// verifies: AC-FR-221-1, 03 §3.1.1 (`backups.dirs`), 03 §7.1 (前の置き場所)
#[test]
fn doctor_and_reset_find_the_backups_in_a_previous_place() {
    let tmp = TempDir::new("cli-previous-place");
    let data = imported_with_later_work(tmp.path());
    let first = tmp.path().join("place-a");
    let second = tmp.path().join("place-b");
    let backup = {
        let (s, _) = open_store(&data).expect("open");
        s.daily_backup(Some(&first))
            .expect("a backup")
            .expect("made")
    };
    assert!(backup.starts_with(&first));
    // 取り込みの前の退避 (データ根の中) を除き、前の置き場所の退避だけにする。
    std::fs::remove_dir_all(data.join("backups")).expect("remove the inside backups");
    let config = format!(
        "{CONFIG}[storage]\nbackup_dir = \"{}\"\n",
        second.to_string_lossy().replace('\\', "/")
    );
    let doctor = |when: &str| {
        let out = evorag_with(tmp.path(), &config, &["doctor"], "");
        let shown = text(&out);
        // 日次と週次の 2 個で、最新は前の置き場所にある。
        assert!(
            shown.contains(&format!("退避: 2 個 (最新 {}", first.display())),
            "{when}: {shown}"
        );
    };
    doctor("the database is there");
    lose_database(&data, false);
    doctor("the database is lost");
    // ジャーナルから作り直す (退避の置き場所の一覧も、ジャーナルの行から戻る)。
    drop(open_store(&data).expect("rebuild from the journal"));
    doctor("rebuilt from the journal");

    let out = evorag_with(tmp.path(), &config, &["reset", "--yes"], "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(!data.exists(), "the root is removed");
    assert!(!backup.exists(), "the daily backup in the previous place");
    for kind in ["daily", "weekly"] {
        let left: Vec<_> = std::fs::read_dir(first.join(kind))
            .map(|d| d.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        assert!(
            left.is_empty(),
            "the {kind} backups in the previous place: {left:?}"
        );
    }
}

/// DB のページを 1 つずつ 0 で埋めて壊しても、読むだけのコマンド (`doctor`・`doctor --deep`・`backups list`・`export`) と
/// 書き込みで開くコマンド (`repair`・`restore`) は redb の panic で落ちない (終了コード 101 と panic の文を出さない)。
/// 読むだけのコマンドは DB に触れない。panic を受け止めた読むだけのコマンドは、壊れていることと次の起動で戻すかを
/// 尋ねることを示して 1 で終わる。
///
/// verifies: AC-FR-224-2, 03 §8 (読む途中の redb の panic)
#[test]
fn damaged_database_pages_do_not_crash_the_commands() {
    let tmp = TempDir::new("cli-damaged-pages");
    let data = imported_with_later_work(tmp.path());
    let good = std::fs::read(data.join(DB_FILE)).expect("read");
    let commands: [(&[&str], bool); 6] = [
        (&["doctor"], true),
        (&["doctor", "--deep"], true),
        (&["backups", "list"], true),
        (&["export", "OUT"], true),
        (&["repair"], false),
        (&["restore", "BACKUP"], false),
    ];
    // コマンドごとに別のフォルダで並べて流す (子のプロセスの起動を待つ時間を重ねる)。
    let crashed: usize = std::thread::scope(|scope| {
        let handles: Vec<_> = commands
            .iter()
            .enumerate()
            .map(|(n, (args, reads_only))| {
                let (data, good, base) = (&data, &good, tmp.path());
                scope.spawn(move || {
                    let dir = base.join(format!("command-{n}"));
                    let root = dir.join("data");
                    let backup = dir.join("backup");
                    let out_dir = dir.join("out");
                    let (out_arg, backup_arg) =
                        (out_dir.display().to_string(), backup.display().to_string());
                    let args: Vec<&str> = args
                        .iter()
                        .map(|a| match *a {
                            "OUT" => out_arg.as_str(),
                            "BACKUP" => backup_arg.as_str(),
                            a => a,
                        })
                        .collect();
                    let mut crashed = 0;
                    // 既定では頭の 2 ページ (redb の見出し) と、その後は 3 ページおきだけを壊す (CI の時間を抑える)。
                    // `EVORAG_ALL_PAGES` があれば全ページを壊す (手元で全部を確かめるとき)。
                    let all = std::env::var_os("EVORAG_ALL_PAGES").is_some();
                    for page in (0..good.len())
                        .step_by(4096)
                        .filter(|p| all || *p / 4096 < 2 || (*p / 4096) % 3 == 0)
                    {
                        let end = (page + 4096).min(good.len());
                        if good[page..end].iter().all(|x| *x == 0) {
                            continue;
                        }
                        let mut b = good.clone();
                        b[page..end].fill(0);
                        let _ = std::fs::remove_dir_all(&root);
                        let _ = std::fs::remove_dir_all(&out_dir);
                        copy_dir(data, &root);
                        std::fs::write(root.join(DB_FILE), &b).expect("damage");
                        std::fs::create_dir_all(&backup).expect("a backup folder");
                        std::fs::write(backup.join(DB_FILE), good).expect("a backup");
                        let out = evorag(&dir, &args, "y\n");
                        let shown = text(&out);
                        assert_ne!(
                            out.status.code(),
                            Some(101),
                            "page {page} {args:?}: {shown}"
                        );
                        assert!(!shown.contains("panicked"), "page {page} {args:?}: {shown}");
                        if *reads_only {
                            assert_eq!(
                                std::fs::read(root.join(DB_FILE)).expect("the database"),
                                b,
                                "page {page} {args:?}: the database is not touched"
                            );
                        }
                        if shown.contains("壊れていて読めません") {
                            assert_eq!(out.status.code(), Some(1), "page {page} {args:?}: {shown}");
                            crashed += 1;
                        }
                    }
                    crashed
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("a command thread"))
            .sum()
    });
    // 壊れ方によっては redb が panic する (受け止めたことを示した回がある)。
    assert!(crashed > 0, "no page made redb panic");
}

/// ジャーナルの、`hit` に当たる行を、`n` 行まで壊す (チェックサムが合わない)。
fn damage_lines(data: &Path, n: usize, hit: fn(&str) -> bool) {
    for f in std::fs::read_dir(data.join("journal")).expect("the journal") {
        let f = f.expect("an entry").path();
        let mut left = n;
        let damaged: String = std::fs::read_to_string(&f)
            .expect("read")
            .lines()
            .map(|l| {
                let hit = left > 0 && hit(l);
                left -= usize::from(hit);
                let l = if hit {
                    l.replacen("\"seq\":", "\"seQ\":", 1)
                } else {
                    l.to_owned()
                };
                l + "\n"
            })
            .collect();
        std::fs::write(&f, damaged).expect("write");
    }
}

fn is_imported_directive(line: &str) -> bool {
    line.contains("\"kind\":\"directive\"") && line.contains("\"imported\":true")
}

fn is_turn(line: &str) -> bool {
    line.contains("\"op\":\"put\"") && line.contains("\"kind\":\"turn\"")
}

/// 最初の 8 件のターンの行が入った月のファイルを失う (壊れた行は残らない)。
fn lose_a_month(data: &Path) {
    let journal = data.join("journal");
    let files: Vec<PathBuf> = std::fs::read_dir(&journal)
        .expect("the journal")
        .map(|e| e.expect("an entry").path())
        .collect();
    assert_eq!(files.len(), 1, "{files:?}");
    let all = std::fs::read_to_string(&files[0]).expect("read");
    let lines: Vec<&str> = all.lines().collect();
    let turns: Vec<usize> = (0..lines.len()).filter(|i| is_turn(lines[*i])).collect();
    let join = |l: &[&str]| l.iter().map(|l| format!("{l}\n")).collect::<String>();
    // 前の月のファイル・失う月のファイル (書かない)・今の月のファイル。
    std::fs::write(journal.join("2026-01.jsonl"), join(&lines[..turns[0]])).expect("write");
    std::fs::write(&files[0], join(&lines[turns[8]..])).expect("write");
}

/// DB を失い、ターンの行が壊れたか月のファイルを失ったジャーナルから作り直した根では、欠けた会話は取り込みの前の古い根にだけ
/// ある。`reset --old` はその数を示し、`--yes` でもその数を打つまで消さない。
///
/// verifies: AC-FR-220-2 (CLI の層: 古い根にだけある会話), 03 §10.2 (古い根にだけある会話)
#[test]
fn reset_old_keeps_the_conversation_that_the_rebuilt_root_lost() {
    type Damage = fn(&Path);
    let damages: [(&str, Damage); 3] = [
        ("damaged lines", |d| damage_lines(d, 8, is_turn)),
        // 利用者の明示の操作 (取り込んだ忘れる・private などの指示) だけを失った。
        ("damaged directives", |d| {
            damage_lines(d, usize::MAX, is_imported_directive);
        }),
        ("a lost month", lose_a_month),
    ];
    for (label, damage) in damages {
        let tmp = TempDir::new("cli-lost-only-old");
        let (data, before) = used_root(tmp.path());
        damage(&data);
        lose_database(&data, false);
        let out = evorag(tmp.path(), &["repair"], "");
        assert_eq!(out.status.code(), Some(0), "{label}: {}", text(&out));
        let after = journaled(&open_store(&data).expect("open").0);
        let lost = before
            .keys()
            .filter(|k| ["session", "turn", "directive"].contains(&k.0.as_str()))
            .filter(|k| !after.contains_key(*k))
            .count();
        assert!(lost >= 8, "{label}: {lost}");
        let old = std::fs::read_dir(tmp.path())
            .expect("read")
            .map(|e| e.expect("an entry").path())
            .find(|p| p.to_string_lossy().contains("-v0.4-"))
            .expect("the old root");
        for answer in [String::new(), "y\n".into(), format!("{}\n", lost + 1)] {
            let out = evorag(tmp.path(), &["reset", "--old", "--yes"], &answer);
            let shown = text(&out);
            assert_eq!(out.status.code(), Some(1), "{label}, {answer:?}: {shown}");
            assert!(
                shown.contains(&format!(
                    "古い根にだけある会話と操作の記録 (セッション・ターンと、忘れる・private などの指示) が {lost} 件"
                )) && shown.contains(&format!("{lost} と入力してください")),
                "{label}, {answer:?}: {shown}"
            );
            assert!(!shown.contains("v0.4 で足された記録"), "{label}: {shown}");
            assert!(old.join(DB_FILE).is_file(), "{label}, {answer:?}");
        }
        let out = evorag(
            tmp.path(),
            &["reset", "--old", "--yes"],
            &format!("{lost}\n"),
        );
        assert_eq!(out.status.code(), Some(0), "{label}: {}", text(&out));
        assert!(!old.exists(), "{label}");
    }
}

/// ふつうに取り込んで使った根では、古い根の処分は数を尋ねない。取り込みで除いた指示 (ジャーナルに削除の行のある
/// `fact_directive`) と除いたターンがあり、取り込みの後に操作をしていても同じ。
///
/// verifies: AC-FR-220-2 (CLI の層: ふつうの根で尋ねない), 03 §10.2 (古い根にだけある会話)
#[test]
fn reset_old_asks_for_no_number_after_an_ordinary_import() {
    let tmp = TempDir::new("cli-only-old-none");
    let data = tmp.path().join("data");
    copy_dir(&fixture_root(), &data);
    let mut directives = read_records(&data, "fact_directive").expect("read");
    let gone = directives.pop().expect("a directive");
    {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let (store, _) = Store::open(OpenOptions {
            data_root: data.clone(),
            evorag_version: "0.4.0".to_owned(),
            kinds: evorag_memory::kinds_v04(),
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::new(clock)),
            config_file: None,
        })
        .expect("open the v0.4 root");
        let (writer, handle) = Writer::new(Arc::new(store)).expect("a writer");
        let thread = std::thread::spawn(move || writer.run());
        handle
            .submit_wait(WriteRequest::conversation(vec![WriteOp::Delete {
                kind: gone.kind.clone(),
                id: gone.id,
            }]))
            .expect("delete");
        handle.shutdown();
        thread.join().expect("the writer");
    }
    // 削除の行があるのに DB に残っている記録。
    raw_put_envelope(&data, &gone);
    let out = evorag(tmp.path(), &["import-v04"], "y\n");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    later_work(&data);
    let report = read_meta(&data).expect("meta")[meta::IMPORT_REPORT].clone();
    assert!(
        report.contains(&format!("{}", gone.id)) && report.contains("\"fact_directive\""),
        "{report}"
    );
    let out = evorag(tmp.path(), &["reset", "--old", "--yes"], "");
    let shown = text(&out);
    assert_eq!(out.status.code(), Some(0), "{shown}");
    assert!(!shown.contains("古い根にだけある"), "{shown}");
}

/// 退避の置き場所を共有する 2 つの根 (同じ v0.4 の根を別々に取り込んだので、会話の ID は同じ): DB と照合の結果の行を失った
/// 根の `backups list` は、ほかの根の退避を出さない。`restore` は、ほかの根の退避を断って何も変えず、自分の退避は戻す。
///
/// verifies: 03 §7.1 (退避と根の ID)
#[test]
fn another_imported_root_is_never_restored_into_a_root_without_its_id() {
    let shared = TempDir::new("cli-shared-backups");
    let config = format!(
        "{CONFIG}[storage]\nbackup_dir = \"{}\"\n",
        shared.path().to_string_lossy().replace('\\', "/")
    );
    let (a, b) = (TempDir::new("cli-shared-a"), TempDir::new("cli-shared-b"));
    let backup_of = |t: &TempDir| {
        let (data, before) = used_root(t.path());
        let (s, _) = open_store(&data).expect("open");
        let backup = s.daily_backup(Some(shared.path())).expect("a backup");
        (data, before, backup.expect("made"))
    };
    let (data, before, own) = backup_of(&a);
    let (_, _, other) = backup_of(&b);
    for f in std::fs::read_dir(data.join("journal")).expect("the journal") {
        drop_report_line(&f.expect("an entry").path());
    }
    lose_database(&data, false);
    let out = evorag_with(a.path(), &config, &["repair"], "");
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));

    let out = evorag_with(a.path(), &config, &["backups", "list"], "");
    let shown = text(&out);
    // この根の日次と週次だけ。同じ日のほかの根の退避は、名前に根の ID が付く。
    let name = |dir: &Path| dir.file_name().expect("a name").display().to_string();
    assert_ne!(name(&own), name(&other));
    assert_eq!(shown.matches("ジャーナルの連番").count(), 2, "{shown}");
    assert!(
        shown.contains(&name(&own)) && !shown.contains(&name(&other)),
        "{shown}"
    );

    // 退避のフォルダでも、中の DB でも、別の名前で写したファイルでも同じ。
    let left = contents(&data);
    for other in [other.clone(), other.join(DB_FILE)]
        .into_iter()
        .chain(renamed(&other, a.path()))
    {
        let out = evorag_with(
            a.path(),
            &config,
            &["restore", &other.display().to_string()],
            "y\ny\n",
        );
        let shown = text(&out);
        assert_eq!(out.status.code(), Some(1), "{shown}");
        assert!(
            shown.contains("ほかのデータ根の退避です") && shown.contains("--data-root"),
            "{shown}"
        );
        assert_eq!(contents(&data), left, "nothing changed");
    }
    // 示すとおり、別のデータ根へなら戻せる。
    let apart = TempDir::new("cli-shared-apart");
    std::fs::create_dir(apart.path().join("data")).expect("an empty folder");
    let apart = evorag_with(
        apart.path(),
        &config,
        &["restore", &other.display().to_string()],
        "",
    );
    assert_eq!(apart.status.code(), Some(0), "{}", text(&apart));

    let own_file = renamed(&own, a.path()).remove(0);
    let out = evorag_with(
        a.path(),
        &config,
        &["restore", &own_file.display().to_string()],
        "",
    );
    let shown = text(&out);
    assert_eq!(out.status.code(), Some(0), "{shown}");
    assert!(!shown.contains("確かめられません"), "{shown}");
    assert_eq!(journaled(&open_store(&data).expect("open").0), before);
}

/// 退避 `backup` の DB の写しを、`evorag.redb` と違う名前で `dir` に置いたもの (Windows では、大文字の `EVORAG.REDB` の指し方
/// も)。
fn renamed(backup: &Path, dir: &Path) -> Vec<PathBuf> {
    let copy = dir.join("copy.redb");
    std::fs::copy(backup.join(DB_FILE), &copy).expect("copy the backup");
    let mut out = vec![copy];
    if cfg!(windows) {
        out.push(backup.join("EVORAG.REDB"));
    }
    out
}

/// 取り込みで作ったのでない根では、会話の ID の重なる退避だけを自分の退避とする。重ならない退避は、どの根のものか分からない
/// と示し、`restore` は混ざりうることを示して尋ねる (断れば何も変えない)。
///
/// verifies: 03 §7.1 (退避と根の ID)
#[test]
fn a_backup_that_is_not_proven_to_be_of_the_root_is_restored_only_after_a_question() {
    let shared = TempDir::new("cli-unproven-backups");
    let config = format!(
        "{CONFIG}[storage]\nbackup_dir = \"{}\"\n",
        shared.path().to_string_lossy().replace('\\', "/")
    );
    let (a, b) = (
        TempDir::new("cli-unproven-a"),
        TempDir::new("cli-unproven-b"),
    );
    let backup_of = |t: &TempDir| {
        let data = t.path().join("data");
        later_work(&data);
        let (s, _) = open_store(&data).expect("open");
        let backup = s.daily_backup(Some(shared.path())).expect("a backup");
        (data, backup.expect("made"))
    };
    let (data, own) = backup_of(&a);
    let (_, other) = backup_of(&b);
    let before = journaled(&open_store(&data).expect("open").0);
    let _ = std::fs::remove_dir_all(data.join("backups"));
    lose_database(&data, false);

    let out = evorag_with(a.path(), &config, &["backups", "list"], "");
    let shown = text(&out);
    assert_eq!(
        shown.matches("どの根の退避か分かりません").count(),
        // ほかの根の日次と週次。
        2,
        "{shown}"
    );
    let left = contents(&data);
    let restore = |backup: &Path, answer: &str| {
        evorag_with(
            a.path(),
            &config,
            &["restore", &backup.display().to_string()],
            answer,
        )
    };
    // `meta` を読めないファイルも、確かめずに通さない。
    let garbage = a.path().join("garbage.redb");
    std::fs::write(&garbage, b"not a database").expect("write");
    for (other, answer) in [
        (other.clone(), ""),
        (other.clone(), "n\n"),
        (garbage, "n\n"),
    ]
    .into_iter()
    .chain(renamed(&other, a.path()).into_iter().map(|p| (p, "n\n")))
    {
        let out = restore(&other, answer);
        let shown = text(&out);
        assert_eq!(out.status.code(), Some(1), "{shown}");
        assert!(shown.contains("確かめられません"), "{shown}");
        assert!(!shown.contains("壊れた行があります"), "{shown}");
        assert_eq!(contents(&data), left, "nothing changed");
    }
    let out = restore(&renamed(&own, a.path()).remove(0), "");
    let shown = text(&out);
    assert_eq!(out.status.code(), Some(0), "{shown}");
    assert!(!shown.contains("確かめられません"), "{shown}");
    assert_eq!(journaled(&open_store(&data).expect("open").0), before);

    // y と答えれば戻す (利用者の決めること)。
    let out = restore(&other, "y\n");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
}

/// 取り込みの記録 (`import.source`) の行も壊れて DB を失った根は、自分の退避も確かめられない。尋ねるときに、ジャーナルの壊れた
/// 行のためかもしれないことを示し、y なら戻す。
///
/// verifies: 03 §7.1 (退避と根の ID)
#[test]
fn a_damaged_journal_is_named_when_the_backup_cannot_be_proven() {
    let tmp = TempDir::new("cli-unproven-damaged");
    let data = imported_with_later_work(tmp.path());
    let (before, backup) = {
        let (s, _) = open_store(&data).expect("open");
        let b = s.daily_backup(None).expect("a backup").expect("made");
        (journaled(&s), b)
    };
    damage_lines(&data, 1, |l| l.contains("\"key\":\"import.source\""));
    lose_database(&data, false);
    let restore = |answer| {
        evorag(
            tmp.path(),
            &["restore", &backup.display().to_string()],
            answer,
        )
    };
    let out = restore("n\n");
    let shown = text(&out);
    assert_eq!(out.status.code(), Some(1), "{shown}");
    assert!(
        shown.contains("確かめられません") && shown.contains("壊れた行があります"),
        "{shown}"
    );
    let out = restore("y\n");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(journaled(&open_store(&data).expect("open").0), before);
}
