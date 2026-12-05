//! S-18 の計測の台 (spike。製品の試験ではない)。`crates/evorag-core/tests/` に写して流し、終わったら消す。
//!
//! 合成の会話 (`S18_CORPUS`、`corpus.py` の出力) を新しいデータ根 (`S18_ROOT`) に書き、実際の llama-server
//! (`EVORAG_LIVE_LLM_URL`・`EVORAG_LIVE_EMBED_URL`・`EVORAG_LIVE_RERANK_URL`) で裏の処理を流す。
//! 段 A: 見出しを切って、点検・較正・区切りの呼び出し・導出・鍵・単位の索引・話題の群まで。
//! 段 B: 見出しを入れて開き直し、見出しの呼び出しだけを流す (時間を分けて測るため)。
//! 最後に、単位・区切り・台帳・群・ターン・埋め込み (単位の索引と区切りの鍵の 2 種類のベクトル) を
//! `S18_OUT/dump.json` に書く (群のしきい値を Python で動かすため)。

mod eval;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use evorag_core::power::Power;
use evorag_core::{Core, PromptLanguage};
use evorag_store::Read;
use evorag_types::{Clock, ManualClock, SystemClock, Timestamp};

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("set {name}"))
}

fn ac() -> Power {
    Power::Ac
}

async fn phase(
    root: &std::path::Path,
    servers: &eval::Servers,
    at: i64,
    titles: bool,
    limit: Duration,
) -> (bool, f64) {
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(Timestamp::from_millis(at)));
    let mut cfg = eval::config(root, PromptLanguage::Ja, servers, clock);
    cfg.probe = evorag_core::Probe {
        power: ac,
        ..evorag_core::Probe::system()
    };
    cfg.sleep.organize = true;
    cfg.sleep.topic_titles = titles;
    cfg.sleep.long_idle = Duration::ZERO;
    let t0 = Instant::now();
    let (core, _rx, _) = Core::start(cfg, servers.chat_client())
        .await
        .expect("the core starts");
    core.settle().await;
    let ok = eval::settle(&core, limit).await;
    let secs = t0.elapsed().as_secs_f64();
    core.shutdown().await;
    (ok, secs)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "S-18 spike: needs live llama-servers and S18_* variables"]
async fn s18_build_and_dump() {
    let corpus: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(env("S18_CORPUS")).expect("corpus"))
            .expect("corpus json");
    let root = PathBuf::from(env("S18_ROOT"));
    let out = PathBuf::from(env("S18_OUT"));
    std::fs::create_dir_all(&out).expect("out dir");
    let servers = eval::Servers::from_env().expect("EVORAG_LIVE_LLM_URL");
    let limit = Duration::from_secs(
        std::env::var("S18_SETTLE_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(7200),
    );
    let mut ids_by_session: Vec<Vec<evorag_types::Id>> = Vec::new();
    let mut last = 0i64;
    if !root.join("written.json").exists() {
        std::fs::create_dir_all(&root).expect("root");
        let first = corpus["sessions"][0]["start_ms"].as_i64().expect("start");
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(first - 60_000)));
        let sessions: Vec<eval::Session> = corpus["sessions"]
            .as_array()
            .expect("sessions")
            .iter()
            .map(|s| eval::Session {
                title: s["title"].as_str().expect("title").to_owned(),
                start: Timestamp::from_millis(s["start_ms"].as_i64().expect("start")),
                turns: s["turns"]
                    .as_array()
                    .expect("turns")
                    .iter()
                    .map(|t| {
                        let sp = if t[0] == "user" {
                            eval::Speaker::User
                        } else {
                            eval::Speaker::Assistant
                        };
                        (sp, t[1].as_str().expect("text").to_owned())
                    })
                    .collect(),
            })
            .collect();
        let (end, ids) = eval::write_sessions_ids(&root.join("data"), &clock, &sessions);
        last = end.as_millis();
        ids_by_session = ids;
        std::fs::write(
            root.join("written.json"),
            serde_json::to_string(&serde_json::json!({
                "end_ms": last,
                "ids": ids_by_session.iter().map(|v| v.iter().map(|i| i.to_string()).collect::<Vec<_>>()).collect::<Vec<_>>(),
            }))
            .expect("json"),
        )
        .expect("write marker");
    } else {
        let w: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(root.join("written.json")).expect("marker"),
        )
        .expect("marker json");
        last = w["end_ms"].as_i64().expect("end");
        let _ = &ids_by_session;
    }
    let at = last + 3_600_000;
    let data = root.join("data");
    let mut timing = serde_json::Map::new();
    if std::env::var_os("S18_SKIP_A").is_none() {
        let (ok, secs) = phase(&data, &servers, at, false, limit).await;
        println!("phase A (no titles): settled={ok} in {secs:.0}s");
        timing.insert("phase_a".into(), serde_json::json!({"ok": ok, "seconds": secs}));
    }
    if std::env::var_os("S18_SKIP_B").is_none() {
        let (ok, secs) = phase(&data, &servers, at + 60_000, true, limit).await;
        println!("phase B (titles): settled={ok} in {secs:.0}s");
        timing.insert("phase_b".into(), serde_json::json!({"ok": ok, "seconds": secs}));
    }
    // 書き出し。
    let store = eval::open_store(&data, Arc::new(SystemClock), None);
    let r = store.read().expect("read");
    let mut dump = serde_json::Map::new();
    for kind in [
        evorag_memory::KIND_SESSION,
        evorag_memory::KIND_TURN,
        evorag_memory::KIND_UNIT,
        evorag_memory::KIND_SEGMENT,
        evorag_memory::KIND_TOPIC,
        evorag_memory::KIND_PROPOSAL,
    ] {
        let mut rows = Vec::new();
        r.for_each(kind, |x| {
            if let Read::Ok(e) = x
                && let Ok(b) = e.body_as::<serde_json::Value>()
            {
                rows.push(serde_json::json!({"id": e.id.to_string(), "at": e.created_at.as_millis(), "body": b}));
            }
            true
        })
        .expect("for_each");
        println!("{kind}: {}", rows.len());
        dump.insert(kind.into(), serde_json::Value::Array(rows));
    }
    let mut embs = Vec::new();
    for (id, b) in evorag_memory::embedding_bodies(&r).expect("embeddings") {
        if b.unit != evorag_memory::UNIT_UNIT_INDEX && b.unit != evorag_memory::UNIT_SEGMENT_KEY {
            continue;
        }
        let v = evorag_memory::embedding_vector(&r, id).ok().flatten();
        embs.push(serde_json::json!({
            "id": id.to_string(),
            "target": b.target.to_string(),
            "unit": b.unit,
            "vk": b.vk,
            "model": b.model_key,
            "vector": v,
        }));
    }
    println!("embeddings: {}", embs.len());
    dump.insert("embedding".into(), serde_json::Value::Array(embs));
    dump.insert("timing".into(), serde_json::Value::Object(timing));
    std::fs::write(
        out.join("dump.json"),
        serde_json::to_string(&serde_json::Value::Object(dump)).expect("json"),
    )
    .expect("write dump");
}
