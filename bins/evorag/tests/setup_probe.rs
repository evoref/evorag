//! `evorag setup` の点検 (06 §3.3 の「速さの値を測り直す条件」、OQ-57 の 7)。実行ファイルを起動し、ループバックの
//! 偽の llama-server (chat と rerank の 2 つ) に繋ぐ。会話は書かない。
//!
//! setup は、確認の後に、記録したすべての役割を点検し直す (前回と同じモデルと版で、前回の点検に通っていても)。

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

mod common;

use evorag_memory::{KIND_MODEL_PROBE, ModelProbeBody};
use evorag_store::testutil::TempDir;
use evorag_store::{OpenOptions, Read as Got, Store};
use evorag_types::{Clock, SystemClock, UuidV7Gen};

/// 点検のリランクの問い (`evorag_core::probe::rerank`。較正の問いと見分ける)。
const RERANK_PROBE_QUERY: &str = "観葉植物の水やりの頻度";

/// 偽のサーバが受けた、点検の要求の数。
#[derive(Default)]
struct Seen {
    /// `/v1/chat/completions` (setup の chat の要求は点検だけ)。
    chats: AtomicUsize,
    /// 点検の `/v1/rerank` (往復 6 件の呼び出し。列挙の時間の呼び出し (40 件) は数えない)。
    rerank_probes: AtomicUsize,
}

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

fn reply(sock: &mut TcpStream, status: &str, body: &str) {
    let _ = write!(
        sock,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

/// 型に合う短い答えを逐次表示で返す (型縛りの確かめと速さの課題のどちらにも)。
fn stream(sock: &mut TcpStream) {
    let _ = sock.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
    );
    let _ = sock.write_all(
        b"data: {\"choices\":[{\"delta\":{\"content\":\"{\\\"n\\\": 3}\"}}]}\n\n\
          data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":300,\"completion_tokens\":11}}\n\n\
          data: [DONE]\n\n",
    );
}

fn answer(mut sock: TcpStream, seen: &Seen, model_path: &str, id: &str, rerank: bool) {
    let Some((head, body)) = read_request(&mut sock) else {
        return;
    };
    let line = head.lines().next().unwrap_or_default().to_owned();
    if line.starts_with("GET /props") {
        let props = format!(
            r#"{{"build_info":"b1-test","model_path":"{model_path}","total_slots":1,"default_generation_settings":{{"n_ctx":8192}}}}"#
        );
        reply(&mut sock, "200 OK", &props);
    } else if line.starts_with("GET /v1/models") {
        let models =
            format!(r#"{{"data":[{{"id":"{id}","meta":{{"n_params":1,"size":2,"n_vocab":3}}}}]}}"#);
        reply(&mut sock, "200 OK", &models);
    } else if line.starts_with("POST /v1/rerank") && rerank {
        let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        let docs = v
            .get("documents")
            .and_then(|d| d.as_array())
            .map_or(0, Vec::len);
        if v.get("query").and_then(|q| q.as_str()) == Some(RERANK_PROBE_QUERY) && docs == 6 {
            seen.rerank_probes.fetch_add(1, Ordering::SeqCst);
        }
        let n = v
            .get("documents")
            .and_then(|d| d.as_array())
            .map_or(0, Vec::len);
        let results: Vec<String> = (0..n)
            .map(|i| format!(r#"{{"index":{i},"relevance_score":{}}}"#, -(i as f64)))
            .collect();
        reply(
            &mut sock,
            "200 OK",
            &format!(r#"{{"results":[{}]}}"#, results.join(",")),
        );
    } else if line.starts_with("POST /v1/chat/completions") && !rerank {
        seen.chats.fetch_add(1, Ordering::SeqCst);
        stream(&mut sock);
    } else if line.starts_with("POST /v1/embeddings") || line.starts_with("POST /v1/rerank") {
        reply(
            &mut sock,
            "501 Not Implemented",
            r#"{"error":"not supported"}"#,
        );
    } else {
        reply(&mut sock, "200 OK", r#"{"status":"ok"}"#);
    }
}

/// 偽の llama-server。`rerank` なら `/v1/rerank` に答えるリランカー、そうでなければ chat のサーバ。
fn fake_server(model_path: &'static str, id: &'static str, rerank: bool) -> (String, Arc<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Seen::default());
    let s = seen.clone();
    std::thread::spawn(move || {
        for sock in listener.incoming().flatten() {
            let s = s.clone();
            std::thread::spawn(move || answer(sock, &s, model_path, id, rerank));
        }
    });
    (url, seen)
}

fn setup(dir: &Path, chat: &str) -> Output {
    common::evorag_command(dir)
        .arg("--config")
        .arg(dir.join("config.toml"))
        .arg("--data-root")
        .arg(dir.join("data"))
        .args(["setup", "--url", chat, "--yes"])
        // 既定の探索 (8080〜8082) をしない。手元の llama-server に繋がない。
        .env("EVORAG_TEST_SETUP_CANDIDATES", "")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap()
}

fn open_store(root: &Path) -> Store {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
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

/// データ根の点検の結果 (役割ごと)。
fn probes(root: &Path) -> Vec<ModelProbeBody> {
    let store = open_store(root);
    let mut out = Vec::new();
    store
        .read()
        .unwrap()
        .for_each(KIND_MODEL_PROBE, |r| {
            if let Got::Ok(e) = r {
                out.push(e.body_as::<ModelProbeBody>().unwrap());
            }
            true
        })
        .unwrap();
    out
}

/// setup は、記録と同じモデルと版で、前回の点検に通っていても、記録したすべての役割 (chat と rerank) を点検し直し、
/// 前の結果を置き換える (積み増さない)。
///
/// verifies: AC-FR-514-1 (06 §3.3 の例外: `evorag setup` はすべての役割を点検し直す), 06 §3.3 (速さの値を測り直す条件)
#[test]
fn setup_probes_every_recorded_role_again() {
    let dir = TempDir::new("setup-reprobe");
    let (chat, chat_seen) = fake_server("/m/chat.gguf", "chat", false);
    let (rerank, rerank_seen) = fake_server("/m/rr.gguf", "rr", true);
    std::fs::write(
        dir.path().join("config.toml"),
        format!(
            "[prompt]\nlanguage = \"ja\"\n\n[llm.chat]\nurl = \"{chat}\"\n\n[llm.rerank]\nurl = \"{rerank}\"\n"
        ),
    )
    .unwrap();
    // 既にあるデータ根 (setup がモデルを記録して点検する)。
    drop(open_store(&dir.path().join("data")));

    // 1 回目: モデルを記録して点検する。
    let out = setup(dir.path(), &chat);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    let first_chats = chat_seen.chats.load(Ordering::SeqCst);
    assert!(first_chats > 0, "chat was probed: {err}");
    assert_eq!(rerank_seen.rerank_probes.load(Ordering::SeqCst), 1, "{err}");
    let first = probes(&dir.path().join("data"));
    let roles = |p: &[ModelProbeBody]| {
        let mut r: Vec<String> = p.iter().map(|b| b.role.clone()).collect();
        r.sort();
        r
    };
    assert_eq!(roles(&first), ["chat", "rerank"], "{first:?}");
    assert!(
        first
            .iter()
            .all(|p| p.error.is_none() && evorag_core::probe::issues(p).is_empty()),
        "both probes passed: {first:?}"
    );

    // 2 回目: 記録と同じモデルと版で、点検に通っていても、すべての役割を点検し直す。
    let out = setup(dir.path(), &chat);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(
        chat_seen.chats.load(Ordering::SeqCst),
        2 * first_chats,
        "chat was probed again: {err}"
    );
    assert_eq!(
        rerank_seen.rerank_probes.load(Ordering::SeqCst),
        2,
        "rerank was probed again: {err}"
    );
    assert_eq!(
        err.matches("のモデルの性質を点検しています").count(),
        2,
        "{err}"
    );
    // 前の結果を置き換える (役割ごとに 1 つ)。
    let second = probes(&dir.path().join("data"));
    assert_eq!(roles(&second), ["chat", "rerank"], "{second:?}");
}
