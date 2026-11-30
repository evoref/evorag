//! `evorag sleep [--yes]` の試験 (07 §5、FR-319、AC-FR-319-1)。実行ファイルを起動し、ループバックの偽の llama-server
//! (`/props`・`/v1/models`・`/tokenize`・`/slots`・逐次表示の `/v1/chat/completions`) に繋ぐ。会話はすべて架空
//! (11 §9.7)。
//!
//! データ根は、起動の前に v0.5 の根へ会話と応答のモデルの点検の結果を書いておく (点検に通った記録があるので、
//! 起動の後の点検は偽のサーバを呼ばない)。会話の時刻は 2 時間前にして、区切りを閉じておく (04 §2)。

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use evorag_memory::{
    AssistantTurn, KIND_PROPOSAL, KIND_SESSION, KIND_TURN, ModelProbeBody, TurnState, Writes,
};
use evorag_store::testutil::TempDir;
use evorag_store::{Envelope, OpenOptions, Read as Got, Store, WriteRequest, Writer};
use evorag_types::{Clock, ManualClock, SystemClock, Timestamp, UuidV7Gen};

/// 偽の llama-server が動かすモデルのファイル。
const MODEL: &str = "/m/t.gguf";

/// 偽のサーバのモデルの model_key (`/props` の `model_path` と `/v1/models` の `meta` から作る、06 §3.1)。
fn model_key(path: &str) -> String {
    let meta = evorag_llm::ModelMeta {
        n_params: Some(1),
        size: Some(2),
        n_vocab: Some(3),
        n_ctx_train: None,
    };
    evorag_llm::model_key(path, &meta, "t")
}

/// 偽のサーバの様子 (試験が見る)。
#[derive(Default)]
struct Seen {
    /// 受けた要求の数 (種類を問わない)。
    requests: AtomicUsize,
    /// 受けた B2 (区切りの呼び出し) の要求の数。
    b2: AtomicUsize,
    /// この番 (0 から) の B2 の要求は、本文の途中まで流して、閉じられるまで待つ。
    hang_at: Option<usize>,
    /// 待っている。
    hanging: AtomicBool,
    /// 待っている要求の接続が閉じられた時刻。
    dropped_at: Mutex<Option<Instant>>,
}

/// B2 の出力 (型に合う。単位を持たない台帳になる)。
const B2_OUTPUT: &str = r#"{"keys": ["趣味"], "units": [], "corrections": []}"#;

fn sse_delta(text: &str) -> String {
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":{}}}}}]}}\n\n",
        serde_json::to_string(text).unwrap()
    )
}

const SSE_DONE: &str = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":20}}\n\ndata: [DONE]\n\n";

/// 要求の頭と本文を読む。
fn read_request(sock: &mut TcpStream) -> Option<(String, String)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    loop {
        let n = sock.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).to_string();
            let len = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                })
                .unwrap_or(0);
            while buf.len() < end + 4 + len {
                let n = sock.read(&mut tmp).ok()?;
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let body = String::from_utf8_lossy(&buf[end + 4..]).to_string();
            return Some((head, body));
        }
    }
}

fn json(sock: &mut TcpStream, body: &str) {
    let _ = write!(
        sock,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

fn answer(mut sock: TcpStream, seen: &Seen, model_path: &str) {
    let Some((head, body)) = read_request(&mut sock) else {
        return;
    };
    seen.requests.fetch_add(1, Ordering::SeqCst);
    let line = head.lines().next().unwrap_or_default().to_owned();
    if line.starts_with("GET /props") {
        json(
            &mut sock,
            &format!(
                r#"{{"build_info":"b1-test","model_path":"{model_path}","total_slots":1,"default_generation_settings":{{"n_ctx":8192}}}}"#
            ),
        );
    } else if line.starts_with("GET /v1/models") {
        json(
            &mut sock,
            r#"{"data":[{"id":"t","meta":{"n_params":1,"size":2,"n_vocab":3}}]}"#,
        );
    } else if line.starts_with("GET /slots") {
        json(&mut sock, "[]");
    } else if line.starts_with("POST /tokenize") {
        let text = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v.get("content").and_then(|c| c.as_str()).map(str::to_owned))
            .unwrap_or_default();
        let n = text.chars().count().div_ceil(2);
        json(&mut sock, &format!(r#"{{"tokens":{:?}}}"#, vec![1; n]));
    } else if line.starts_with("POST /v1/chat/completions") {
        let _ = sock.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
        );
        if !body.contains("b2_segment") {
            // 区切りの呼び出しでない要求 (次のターンの分の先の処理など) には短く答える。
            let _ = sock.write_all(sse_delta("ok").as_bytes());
            let _ = sock.write_all(SSE_DONE.as_bytes());
            return;
        }
        let n = seen.b2.fetch_add(1, Ordering::SeqCst);
        if seen.hang_at == Some(n) {
            // 本文の途中まで流し、閉じられるまで待つ (閉じられた時刻を記録する)。
            let _ = sock.write_all(sse_delta(r#"{"keys": ["#).as_bytes());
            let _ = sock.flush();
            seen.hanging.store(true, Ordering::SeqCst);
            let _ = sock.set_read_timeout(Some(Duration::from_millis(20)));
            let started = Instant::now();
            let mut b = [0u8; 64];
            while started.elapsed() < Duration::from_secs(60) {
                match sock.read(&mut b) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    Err(_) => break,
                }
            }
            *seen.dropped_at.lock().unwrap() = Some(Instant::now());
            return;
        }
        let _ = sock.write_all(sse_delta(B2_OUTPUT).as_bytes());
        let _ = sock.write_all(SSE_DONE.as_bytes());
    } else {
        json(&mut sock, r#"{"status":"ok"}"#);
    }
}

/// 偽の llama-server。`hang_at` 番目の B2 の要求は、閉じられるまで待つ。
fn fake_llama_server(model_path: &str, hang_at: Option<usize>) -> (String, Arc<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Seen {
        hang_at,
        ..Seen::default()
    });
    let s = seen.clone();
    let model_path = model_path.to_owned();
    std::thread::spawn(move || {
        for sock in listener.incoming().flatten() {
            let s = s.clone();
            let model_path = model_path.clone();
            std::thread::spawn(move || answer(sock, &s, &model_path));
        }
    });
    (url, seen)
}

fn exe() -> std::ffi::OsString {
    // 実行時の値を先に見る (no-network の CI は、試験を別の場所に写して走らせる)。
    std::env::var_os("NEXTEST_BIN_EXE_evorag")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_evorag").into())
}

fn write_config(dir: &Path, url: &str) -> PathBuf {
    let cfg = dir.join("config.toml");
    std::fs::write(&cfg, format!("[llm.chat]\nurl = \"{url}\"\n")).unwrap();
    cfg
}

fn sleep_command(dir: &Path, url: &str) -> Command {
    let cfg = write_config(dir, url);
    let mut c = Command::new(exe());
    c.arg("--config")
        .arg(&cfg)
        .arg("--data-root")
        .arg(dir.join("data"))
        .args(["sleep", "--yes"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    c
}

fn evorag_sleep(dir: &Path, url: &str) -> Output {
    sleep_command(dir, url).output().unwrap()
}

fn open_store(root: &Path, clock: Arc<dyn Clock>) -> Store {
    let (kinds, plan) = evorag_memory::v05_root();
    Store::open_with(
        OpenOptions {
            data_root: root.to_path_buf(),
            evorag_version: "0.5.0".into(),
            kinds,
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::new(clock)),
            config_file: None,
        },
        plan,
    )
    .unwrap()
    .0
}

/// 架空の会話 (セッションごとの発話)。
const TALK: &[(&str, &[&str])] = &[
    (
        "暮らし",
        &["週末は川沿いを走っています。", "朝は紅茶を飲みます。"],
    ),
    ("趣味", &["最近は詰将棋を解いています。"]),
];

/// v0.5 の根に、2 時間前の会話 (セッションごとに閉じた区切り 1 つ) と、応答のモデルの点検の結果を書く。
fn seed(root: &Path) {
    let now = SystemClock.now().as_millis();
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(
        now - 2 * 3_600_000,
    )));
    let store = Arc::new(open_store(root, clock.clone()));
    let (writer, handle) = Writer::new(store.clone()).unwrap();
    let thread = std::thread::spawn(move || writer.run());
    let ids = UuidV7Gen::new(clock.clone());
    let w = Writes {
        clock: &*clock,
        ids: &ids,
    };
    let write = |ops| handle.submit_wait(WriteRequest::conversation(ops)).unwrap();
    let get = |kind: &str, id| -> Envelope {
        match store.read().unwrap().get(kind, id).unwrap() {
            Some(Got::Ok(e)) => e,
            other => panic!("{kind} is not readable: {other:?}"),
        }
    };
    write(
        w.save_probe(
            None,
            &ModelProbeBody {
                role: "chat".into(),
                model_key: model_key(MODEL),
                build_info: "b1-test".into(),
                structured_ok: Some(true),
                thinking_off: Some(true),
                b2_ok: Some(true),
                ..ModelProbeBody::default()
            },
        )
        .unwrap(),
    );
    for (title, utterances) in TALK {
        let (s, ops) = w.create_session(title).unwrap();
        write(ops);
        for u in *utterances {
            clock.advance(1_000);
            let (ut, ops) = w.user_turn(&get(KIND_SESSION, s), u).unwrap();
            write(ops);
            clock.advance(1_000);
            let (_, ops) = w
                .assistant_turn(
                    &get(KIND_SESSION, s),
                    &get(KIND_TURN, ut),
                    AssistantTurn {
                        state: TurnState::Completed,
                        text: "そうなのですね。".into(),
                        model_key: Some(model_key(MODEL)),
                        generation: None,
                        attached: Vec::new(),
                        error: None,
                        recall: None,
                        obs: None,
                    },
                )
                .unwrap();
            write(ops);
        }
    }
    handle.shutdown();
    thread.join().unwrap();
}

/// データ根の台帳の数。
fn ledgers(root: &Path) -> usize {
    let store = open_store(root, Arc::new(SystemClock));
    let mut n = 0;
    store
        .read()
        .unwrap()
        .for_each(KIND_PROPOSAL, |r| {
            if matches!(r, Got::Ok(_)) {
                n += 1;
            }
            true
        })
        .unwrap();
    n
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// 出力に、会話の本文が出ていない (NFR-502)。
fn assert_no_bodies(all: &str) {
    for (title, utterances) in TALK {
        assert!(!all.contains(title), "{all}");
        for u in *utterances {
            assert!(!all.contains(u), "{all}");
        }
    }
    assert!(!all.contains("そうなのですね"), "{all}");
    assert!(!all.contains("趣味\""), "{all}");
}

/// 残りの区切りのある根で実行すると、区切りをすべて呼んで台帳を書き、残りが 0 になって 0 で終わる。進み具合は
/// 1 行ずつ出し (手順の名前・残りの件数・経過の時間)、本文と値は出さない。もう一度実行しても呼び直さずに 0。
///
/// verifies: AC-FR-319-1 (残りの区切りのある根で 0 になって 0), FR-319, 07 §5 (進み具合とまとめ), NFR-502
#[test]
fn sleep_calls_every_remaining_segment_and_exits_with_0() {
    let dir = TempDir::new("cli-sleep-done");
    let root = dir.path().join("data");
    seed(&root);
    let (url, seen) = fake_llama_server(MODEL, None);
    let out = evorag_sleep(dir.path(), &url);
    let all = text(&out);
    assert_eq!(out.status.code(), Some(0), "{all}");
    assert_eq!(
        seen.b2.load(Ordering::SeqCst),
        2,
        "one call per segment: {all}"
    );
    assert_eq!(ledgers(&root), 2, "{all}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("区切りの呼び出し: 残り 2 件"), "{stdout}");
    assert!(stdout.contains("区切りの呼び出し: 残り 0 件"), "{stdout}");
    assert!(
        stdout.contains("呼んだ区切り 2・作った台帳 2・生成 40 トークン"),
        "{stdout}"
    );
    assert!(stdout.contains("残りはありません"), "{stdout}");
    assert_no_bodies(&all);

    // 残りが無ければ、呼ばずに 0。
    let out = evorag_sleep(dir.path(), &url);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(seen.b2.load(Ordering::SeqCst), 2, "nothing is called again");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("呼んだ区切り 0・作った台帳 0"),
        "{}",
        text(&out)
    );
}

/// TUI (ほかの evorag) がデータ根を使っている間は、理由を示して 2 で終わる (何も呼ばない)。
///
/// verifies: AC-FR-319-1 (TUI が動いている間は理由を示して 2), 03 §9
#[test]
fn sleep_refuses_a_data_root_in_use_with_2() {
    let dir = TempDir::new("cli-sleep-locked");
    let root = dir.path().join("data");
    seed(&root);
    let (url, seen) = fake_llama_server(MODEL, None);
    let held = evorag_store::lock::DataRootLock::acquire(&root).unwrap();
    let out = evorag_sleep(dir.path(), &url);
    let all = text(&out);
    assert_eq!(out.status.code(), Some(2), "{all}");
    assert!(all.contains("ほかの evorag"), "{all}");
    assert!(all.contains(&std::process::id().to_string()), "{all}");
    assert_eq!(seen.b2.load(Ordering::SeqCst), 0);
    drop(held);
    assert_eq!(ledgers(&root), 0);
}

/// llama-server に繋がらなければ 3、応答のモデルが記録と違えば 6 で終わる (B2 を記録と違うモデルで呼ばない)。
///
/// verifies: 07 §5 (evorag sleep の終了コード 3・6), 06 §3
#[test]
fn sleep_exits_with_3_when_unreachable_and_6_when_the_model_differs() {
    let dir = TempDir::new("cli-sleep-codes");
    let root = dir.path().join("data");
    seed(&root);
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let out = evorag_sleep(dir.path(), &format!("http://127.0.0.1:{port}"));
    let all = text(&out);
    assert_eq!(out.status.code(), Some(3), "{all}");
    assert!(all.contains("無事"), "{all}");

    // 一度流して応答のモデルを記録してから、別のモデルのサーバに繋ぐ。
    let (url, _) = fake_llama_server(MODEL, None);
    assert_eq!(evorag_sleep(dir.path(), &url).status.code(), Some(0));
    let (other, seen) = fake_llama_server("/m/other.gguf", None);
    let out = evorag_sleep(dir.path(), &other);
    let all = text(&out);
    assert_eq!(out.status.code(), Some(6), "{all}");
    assert!(all.contains("other.gguf"), "{all}");
    assert_eq!(
        seen.b2.load(Ordering::SeqCst),
        0,
        "no call with another model"
    );
}

/// 子のプロセスの `evorag sleep` を区切りの呼び出しの途中で止めさせ (`stop`)、1 秒以内に偽のサーバの要求が
/// 閉じられ、書き終えた台帳が残り、1 で終わることを確かめる。
fn stop_in_flight(
    name: &str,
    configure: impl FnOnce(&mut Command),
    stop: impl FnOnce(&std::process::Child) -> bool,
) {
    let dir = TempDir::new(name);
    let root = dir.path().join("data");
    seed(&root);
    // 1 つ目の区切りは答え、2 つ目の区切りの呼び出しを途中で待たせる。
    let (url, seen) = fake_llama_server(MODEL, Some(1));
    let mut command = sleep_command(dir.path(), &url);
    configure(&mut command);
    let mut child = command.spawn().unwrap();
    let started = Instant::now();
    while !seen.hanging.load(Ordering::SeqCst) {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the second segment was not called"
        );
        if let Ok(Some(status)) = child.try_wait() {
            panic!("evorag sleep ended early: {status}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let asked = Instant::now();
    if !stop(&child) {
        let _ = child.kill();
        let _ = child.wait();
        eprintln!("{name}: the stop event could not be sent; skipped");
        return;
    }
    let out = child.wait_with_output().unwrap();
    let all = text(&out);
    let dropped = seen
        .dropped_at
        .lock()
        .unwrap()
        .expect("the request in flight was closed");
    let ms = dropped.saturating_duration_since(asked).as_millis();
    assert!(ms <= 1_000, "the request was stopped after {ms} ms: {all}");
    assert_eq!(out.status.code(), Some(1), "{all}");
    assert_eq!(ledgers(&root), 1, "the finished ledger is kept: {all}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("止めました"), "{all}");
    assert!(stdout.contains("呼び出しの残っている区切り: 1"), "{all}");
    assert_no_bodies(&all);
}

/// Ctrl+C (SIGINT) と SIGTERM で、1 秒以内に裏の要求が止まり、書き終えた台帳が残り、1 で終わる。
///
/// verifies: AC-FR-319-1 (Ctrl+C で 1 秒以内に止まり、書き終えた台帳が残って 1), 07 §5 (SIGTERM)
#[cfg(unix)]
#[test]
fn sigint_and_sigterm_stop_within_a_second_and_keep_the_written_ledger() {
    for (name, sig) in [("cli-sleep-sigint", "-INT"), ("cli-sleep-sigterm", "-TERM")] {
        stop_in_flight(
            name,
            |_| {},
            |child| {
                Command::new("kill")
                    .arg(sig)
                    .arg(child.id().to_string())
                    .status()
                    .is_ok_and(|s| s.success())
            },
        );
    }
}

/// Windows: Ctrl+Break (新しいプロセスの組で起動した子に送る) で、1 秒以内に裏の要求が止まり、書き終えた台帳が残り、
/// 1 で終わる (Ctrl+C は新しいプロセスの組には送れないので、同じ口で受ける Ctrl+Break で確かめる)。試験のプロセスに
/// コンソールが無くて送れないときは飛ばす。
///
/// verifies: AC-FR-319-1 (止める操作で 1 秒以内に止まり、書き終えた台帳が残って 1), 07 §5
#[cfg(windows)]
#[test]
fn ctrl_break_stops_within_a_second_and_keeps_the_written_ledger() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GenerateConsoleCtrlEvent(event: u32, group: u32) -> i32;
    }
    use std::os::windows::process::CommandExt;
    const CTRL_BREAK_EVENT: u32 = 1;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    stop_in_flight(
        "cli-sleep-break",
        |c| {
            c.creation_flags(CREATE_NEW_PROCESS_GROUP);
        },
        |child| {
            // SAFETY: 引数は値だけで、ポインタを渡さない。子は `CREATE_NEW_PROCESS_GROUP` で起動したので、その組の ID は子の
            // プロセスの ID。
            unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, child.id()) != 0 }
        },
    );
}

/// `evorag rebuild --ledgers` を、`stdin` を渡して動かす。
fn rebuild_ledgers(dir: &Path, url: &str, args: &[&str], stdin: &str) -> Output {
    let cfg = write_config(dir, url);
    let mut child = Command::new(exe())
        .arg("--config")
        .arg(&cfg)
        .arg("--data-root")
        .arg(dir.join("data"))
        .arg("rebuild")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

/// データ根の呼び直しの job (`redo_ledgers`) の数と、その `ids` の数。
fn redo_jobs(root: &Path) -> Vec<usize> {
    let store = open_store(root, Arc::new(SystemClock));
    let r = store.read().unwrap();
    evorag_memory::redo_jobs(&r)
        .unwrap()
        .into_iter()
        .map(|j| j.ids.len())
        .collect()
}

/// `pre-op` の退避の数。
fn pre_op_backups(root: &Path) -> usize {
    std::fs::read_dir(root.join("backups").join("pre-op"))
        .map(|d| d.flatten().count())
        .unwrap_or(0)
}

/// `evorag rebuild --ledgers --yes` は、llama-server に繋がず (偽のサーバに要求が来ない)、退避してから、すべての区切りを
/// 呼び直す job を書いて 0 で終わる。区切りの数と時間の目安 (点検の結果に生成の速さが無いので、示せないこと) を示す。
/// 呼び直しは `evorag sleep` が進め、残りが無くなって 0 で終わる (同じ選択の台帳があっても呼び直す)。job は消える。
///
/// verifies: 03 §10 (`--ledgers`: job を書いて 0・llama-server に繋がない・区切りの数と時間の目安・`--yes`),
/// 07 §5 (`evorag sleep` が求めた呼び直しを流す), 04 §5.2.1 (呼び直しの job), AC-FR-212-1 (先に退避する)
#[test]
fn rebuild_ledgers_writes_a_job_that_sleep_runs_without_contacting_llama_server() {
    let dir = TempDir::new("cli-rebuild-ledgers");
    let root = dir.path().join("data");
    seed(&root);
    let (url, seen) = fake_llama_server(MODEL, None);
    // まだ台帳の無い根: 区切りはどれも呼ぶ区切りなので、呼び直しと重ねて 2 回だけ呼ぶ。
    let out = rebuild_ledgers(dir.path(), &url, &["--ledgers", "--yes"], "");
    let all = text(&out);
    assert_eq!(out.status.code(), Some(0), "{all}");
    assert_eq!(seen.requests.load(Ordering::SeqCst), 0, "no request: {all}");
    assert!(all.contains("区切り 2 個"), "{all}");
    assert!(
        all.contains("時間の目安: 点検で測った生成の速さの記録が無い"),
        "{all}"
    );
    assert!(all.contains("台帳の呼び直しを頼みました"), "{all}");
    assert_no_bodies(&all);
    assert_eq!(redo_jobs(&root), [2]);
    assert_eq!(pre_op_backups(&root), 1, "a backup is made first");
    let out = evorag_sleep(dir.path(), &url);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(seen.b2.load(Ordering::SeqCst), 2);
    assert!(redo_jobs(&root).is_empty(), "the job is done");

    // 台帳のある根: 同じ選択の台帳があっても、頼めばすべてを呼び直す。
    let before = seen.requests.load(Ordering::SeqCst);
    let out = rebuild_ledgers(dir.path(), &url, &["--ledgers", "--yes"], "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(seen.requests.load(Ordering::SeqCst), before, "no request");
    assert_eq!(redo_jobs(&root), [2]);
    let out = evorag_sleep(dir.path(), &url);
    let all = text(&out);
    assert_eq!(out.status.code(), Some(0), "{all}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("区切りの呼び出し: 残り 2 件"),
        "the job's segments are counted: {all}"
    );
    assert_eq!(seen.b2.load(Ordering::SeqCst), 4, "called again: {all}");
    assert_eq!(ledgers(&root), 2, "the ledgers are replaced");
    assert!(redo_jobs(&root).is_empty());
}

/// `--yes` が無ければ区切りの数を示して尋ね、断れば何も変えずに (退避も作らずに) 1。`y` なら書く。もう一度頼むと、
/// 残っている job を置き換える (1 つの根に 1 つ)。`--index`・`--facts` とは一緒に使えず、`--yes` だけでも断る
/// (何も書かない)。
///
/// verifies: 03 §10 (`--ledgers` の確認と `--index`・`--facts` とは一緒に使えない), 04 §5.2.1 (もう一度頼んだら置き換える)
#[test]
fn rebuild_ledgers_asks_replaces_the_job_and_refuses_other_options() {
    let dir = TempDir::new("cli-rebuild-ledgers-ask");
    let root = dir.path().join("data");
    seed(&root);
    let (url, seen) = fake_llama_server(MODEL, None);

    for args in [
        &["--ledgers", "--index"][..],
        &["--ledgers", "--facts"],
        &["--yes"],
        &["--index", "--yes"],
    ] {
        let out = rebuild_ledgers(dir.path(), &url, args, "y\n");
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", text(&out));
        assert!(redo_jobs(&root).is_empty(), "{args:?}");
        assert_eq!(pre_op_backups(&root), 0, "{args:?}");
    }

    let out = rebuild_ledgers(dir.path(), &url, &["--ledgers"], "n\n");
    let all = text(&out);
    assert_eq!(out.status.code(), Some(1), "{all}");
    assert!(all.contains("区切り 2 個"), "{all}");
    assert!(all.contains("呼び直しを頼みますか?"), "{all}");
    assert!(all.contains("何も変えていません"), "{all}");
    assert!(redo_jobs(&root).is_empty());
    assert_eq!(pre_op_backups(&root), 0, "no backup when declined");

    // 前に頼んだ job (区切りの一部だけが残ったもの) を、今のすべての区切りで置き換える。
    {
        let clock = Arc::new(SystemClock);
        let store = Arc::new(open_store(&root, clock.clone()));
        let (writer, handle) = Writer::new(store.clone()).unwrap();
        let thread = std::thread::spawn(move || writer.run());
        let ids = UuidV7Gen::new(clock.clone());
        let w = Writes {
            clock: &*clock,
            ids: &ids,
        };
        let stale = evorag_types::Id::from_bytes([9; 16]);
        handle
            .submit_wait(WriteRequest::background_durable(
                w.redo_ledgers_job(&[], vec![stale]).unwrap(),
            ))
            .unwrap();
        handle.shutdown();
        thread.join().unwrap();
    }
    assert_eq!(redo_jobs(&root), [1]);
    let out = rebuild_ledgers(dir.path(), &url, &["--ledgers"], "y\n");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(redo_jobs(&root), [2], "replaced, not added");
    assert_eq!(seen.requests.load(Ordering::SeqCst), 0);
}

/// `ui.language = "en"` でも、確認と結果を英語で示す (日本語の文字を出さない)。
///
/// verifies: AC-FR-908-1 (`rebuild --ledgers` の文言)
#[test]
fn rebuild_ledgers_speaks_english() {
    let dir = TempDir::new("cli-rebuild-ledgers-en");
    let root = dir.path().join("data");
    seed(&root);
    let (url, _seen) = fake_llama_server(MODEL, None);
    let cfg = dir.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!("[ui]\nlanguage = \"en\"\n[llm.chat]\nurl = \"{url}\"\n"),
    )
    .unwrap();
    let out = Command::new(exe())
        .arg("--config")
        .arg(&cfg)
        .arg("--data-root")
        .arg(&root)
        .args(["rebuild", "--ledgers", "--yes"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let all = text(&out);
    assert_eq!(out.status.code(), Some(0), "{all}");
    assert!(all.contains("2 segments will be called again"), "{all}");
    assert!(all.contains("Requested calling the ledgers again"), "{all}");
    assert!(!evorag_types::has_cjk(&all), "{all}");
}
