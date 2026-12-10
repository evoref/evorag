//! BM-107: 発話を送ってから最初のトークンまで (TTFT) を、投機的な先読みの当たりの種類ごとに測る
//! (09 §5.1、NFR-107、05 §4.5)。実際の llama-server (応答・埋め込み・リランカー) が要る。`cargo xtask live-llm`
//! で流す。
//!
//! - 作った英語の会話 (以前のセッション 6 つと、今のセッションの履歴 約 2k トークン) をデータ根に書き、
//!   裏の処理 (点検・較正・埋め込みなど) を済ませてから、今のセッションで問う。
//! - 種類: `none` (入力が止まったことを知らせずに送る)、`a` (下書きと同じ本文を送る)、`b` (句読点だけ違う
//!   本文を送る。添えるものは同じ)、`c` (別の話題の下書きの後に送る)。各 `ROUNDS` 回。
//! - 記録: 種類ごとの TTFT (応答の経路を始めてから最初の本文まで) の p50・p95、llama-server が処理した
//!   トークン数、添えた引用のトークン数。結果は `BM-107.json` (`EVORAG_BENCH_OUT`)。
//! - NFR-110 (v0.6): 学習を切った構成・入れた構成・切った構成の順に同じ手順を流し、TTFT の中央値の差を測りの揺れの
//!   幅と比べる (09 §5.1 の「NFR-110 の流し方」)。結果は `BM-107-learning.json`。

mod eval;

use std::sync::Arc;
use std::time::Duration;

use eval::{Servers, Session, Speaker};
use evorag_core::{Core, LearningSwitches, PromptLanguage, SleepConfig};
use evorag_memory::TurnBody;
use evorag_store::testutil::TempDir;
use evorag_types::api::{Command, Event};
use evorag_types::{Clock, ManualClock, SystemClock, Timestamp};

/// 種類ごとの回数。
const ROUNDS: usize = 5;
const SETTLE: Duration = Duration::from_secs(1800);
const ANSWER: Duration = Duration::from_secs(300);

/// 以前のセッションの話題 (題名, 利用者の発話, 応答の後ろにある細部, 問い)。
const TOPICS: &[(&str, &str, &str, &str)] = &[
    (
        "sourdough",
        "My sourdough starter smells like acetone. What should I do?",
        "Feed it twice a day at a 1:1:1 ratio and keep it near 24 degrees for a week",
        "What feeding ratio did you suggest for my sourdough starter?",
    ),
    (
        "bike",
        "The rear derailleur on my old road bike keeps skipping gears.",
        "turn the barrel adjuster a quarter turn counterclockwise until the chain climbs smoothly",
        "How far did you tell me to turn the barrel adjuster on my bike?",
    ),
    (
        "cello",
        "I just started learning the cello. My bow keeps sliding toward the fingerboard.",
        "keep the bow halfway between the bridge and the fingerboard and tilt it slightly toward the scroll",
        "Where did you say I should keep my cello bow?",
    ),
    (
        "fig",
        "My fiddle leaf fig is dropping leaves after I repotted it.",
        "water it only when the top five centimeters of soil are dry and keep it out of drafts",
        "When should I water my fiddle leaf fig again?",
    ),
    (
        "laptop",
        "I'm choosing a laptop for photo editing on a budget.",
        "prioritize 32 gigabytes of memory over a faster processor for large photo libraries",
        "How much memory did you recommend for my photo editing laptop?",
    ),
    (
        "running",
        "I'm training for my first 10k run in two months.",
        "do one interval session of six 400 meter repeats each week and keep the other runs easy",
        "What interval session did you suggest for my 10k training?",
    ),
];

/// 長い応答 (細部を後ろに置く)。
fn long_answer(detail: &str) -> String {
    let filler = "Start slowly, write down what you observe each day, and change only one thing at a time so you can tell what made the difference.";
    format!("{filler} {filler} {filler} The most useful step is this: {detail}. {filler}")
}

fn sessions(start: Timestamp) -> Vec<Session> {
    let mut out: Vec<Session> = TOPICS
        .iter()
        .enumerate()
        .map(|(i, (title, user, detail, _))| Session {
            title: (*title).into(),
            start: Timestamp::from_millis(start.as_millis() + i as i64 * 3_600_000),
            turns: vec![
                (Speaker::User, (*user).into()),
                (Speaker::Assistant, long_answer(detail)),
            ],
        })
        .collect();
    // 今のセッション: 履歴 約 2k トークン (話題と関係の無いやり取り)。
    let chat_turns = (0..8)
        .flat_map(|k| {
            [
                (
                    Speaker::User,
                    format!("Let's plan day {k} of my week. What should I cook for dinner?"),
                ),
                (
                    Speaker::Assistant,
                    format!(
                        "For day {k}, a simple plan works best. {} {}",
                        "Pick one vegetable, one protein and one grain, cook the grain first, and keep leftovers for lunch.",
                        "Shopping once for three days saves time and reduces waste."
                    ),
                ),
            ]
        })
        .collect();
    out.push(Session {
        title: "today".into(),
        start: Timestamp::from_millis(start.as_millis() + 10 * 3_600_000),
        turns: chat_turns,
    });
    out
}

fn quantile(mut v: Vec<f64>, q: f64) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    Some(v[((v.len() as f64 - 1.0) * q).round() as usize])
}

async fn until(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<Event>,
    pred: impl Fn(&Event) -> bool,
) -> Option<Event> {
    eval::until(rx, ANSWER, pred).await
}

/// 1 つの構成で BM-107 を流した結果。
struct Measured {
    /// 種類ごとの集計 (`BM-107.json` の `by_kind`)。
    by_kind: serde_json::Map<String, serde_json::Value>,
    /// 問いごとの行。
    rows: Vec<serde_json::Value>,
    /// 種類ごとの TTFT の中央値 (秒。記録が無ければ `None`)。
    p50: std::collections::BTreeMap<String, Option<f64>>,
}

/// 新しいデータ根に会話を書き、BM-107 の手順を流す。`learning` が偽なら、設定の `learning.enabled = false` と
/// 同じく、学習のスイッチ (`learning.*`。`learning.pair_priority`・`learning.alias_keys` を含む) をまとめて切る
/// (07 §4.2)。
async fn run_bm107(servers: &Servers, learning: bool) -> Measured {
    let dir = TempDir::new("bm-107");
    let day_ago = SystemClock.now().as_millis() - 24 * 3_600_000;
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(day_ago)));
    eval::write_sessions(
        dir.path(),
        &clock,
        &sessions(Timestamp::from_millis(day_ago)),
    );
    let config = |sleep: SleepConfig| {
        let system: Arc<dyn Clock> = Arc::new(SystemClock);
        let mut cfg = eval::config(dir.path(), PromptLanguage::En, servers, system);
        cfg.sleep = sleep;
        cfg.precompute = true;
        cfg.generation.max_tokens = Some(48);
        if !learning {
            cfg.memory.learning = LearningSwitches {
                enabled: false,
                recall: false,
                variant: false,
                dictionary: false,
                query_words: false,
            };
            cfg.memory.switches.pair_priority = false;
            cfg.memory.switches.alias_keys = false;
        }
        cfg
    };
    let chat = servers.chat_client();
    // 裏の処理 (点検・較正・埋め込み・台帳など) を、入力を待たずに動かして済ませる。
    let (core, _rx, _) = Core::start(config(SleepConfig::immediate()), chat.clone())
        .await
        .expect("the core starts");
    core.settle().await;
    assert!(
        eval::settle(&core, SETTLE).await,
        "background steps did not settle"
    );
    core.shutdown().await;
    // 測る間は、画面と同じく、入力の無い時間が既定 (60 秒) 続くまで裏の処理を動かさない (04 §4)。待ちを 0 にした
    // ままだと、発話のたびに裏の台帳の呼び出しが始まり、スロットが 1 つのサーバでは先読みの要求がその後ろで待たされる
    // (台帳の呼び出しで長く生成するモデルで `settle_precompute` の 10 秒を超えた、2026-12-10)。
    let (core, mut rx, _) = Core::start(config(SleepConfig::default()), chat.clone())
        .await
        .expect("the core starts again");
    core.settle().await;
    // 今のセッション (最後に書いたもの) を開く。次のターンの分が先に処理される。
    let today = core
        .sessions(100)
        .into_iter()
        .find(|s| s.title == "today")
        .expect("the current session")
        .id;
    core.touch();
    core.command(Command::OpenSession { id: today });
    until(&mut rx, |e| matches!(e, Event::SessionOpened { .. })).await;
    core.settle_precompute().await;

    let mut rows = Vec::new();
    for round in 0..ROUNDS {
        for kind in KINDS {
            let (_, _, _, question) = TOPICS[(round + rows.len()) % TOPICS.len()];
            let other = TOPICS[(round + rows.len() + 3) % TOPICS.len()].3;
            // 次の発話を打ち始めた (キー入力が裏の処理を止める、04 §4)。
            core.touch();
            match kind {
                "a" => core.command(Command::InputIdle {
                    text: question.into(),
                }),
                "b" => core.command(Command::InputIdle {
                    text: question.trim_end_matches('?').to_owned(),
                }),
                "c" => core.command(Command::InputIdle { text: other.into() }),
                _ => {}
            }
            core.settle_precompute().await;
            core.command(Command::Send {
                text: question.into(),
                long_inputs: Vec::new(),
            });
            let Some(Event::ResponseFinished { turn, .. }) =
                until(&mut rx, |e| matches!(e, Event::ResponseFinished { .. })).await
            else {
                panic!("no answer");
            };
            core.settle().await;
            core.settle_precompute().await;
            rows.push((kind, turn.id));
        }
    }
    core.shutdown().await;

    let body = |id| -> TurnBody { eval::turn_body(dir.path(), id) };
    let mut by_kind = serde_json::Map::new();
    let mut per_row = Vec::new();
    let mut p50 = std::collections::BTreeMap::new();
    for kind in KINDS {
        let mut ttft = Vec::new();
        let mut processed = Vec::new();
        let mut quoted = Vec::new();
        let mut got = std::collections::BTreeMap::<String, usize>::new();
        for (k, id) in rows.iter().filter(|(k, _)| *k == kind) {
            let obs = body(*id).obs.unwrap_or_default();
            let p = obs.prefetch.unwrap_or_default();
            *got.entry(p.kind.clone()).or_default() += 1;
            if let Some(t) = p.ttft_ms {
                ttft.push(f64::from(t) / 1000.0);
            }
            if let Some(n) = p.processed {
                processed.push(f64::from(n));
            }
            let tokens = obs.packed.map_or(0, |pk| pk.tokens);
            quoted.push(f64::from(tokens));
            per_row.push(serde_json::json!({
                "asked_as": k, "kind": p.kind, "ttft_ms": p.ttft_ms, "processed": p.processed,
                "quote_tokens": tokens,
            }));
        }
        println!(
            "BM-107 {kind}: ttft p50 {:?} s, processed p50 {:?}, quote tokens mean {:.0}, kinds {got:?}",
            quantile(ttft.clone(), 0.5),
            quantile(processed.clone(), 0.5),
            quoted.iter().sum::<f64>() / quoted.len().max(1) as f64
        );
        p50.insert(kind.to_owned(), quantile(ttft.clone(), 0.5));
        by_kind.insert(
            kind.to_owned(),
            serde_json::json!({
                "rounds": ttft.len(),
                "observed_kinds": got,
                "ttft_p50_s": quantile(ttft.clone(), 0.5),
                "ttft_p95_s": quantile(ttft, 0.95),
                "processed_p50": quantile(processed, 0.5),
                "quote_tokens_mean": quoted.iter().sum::<f64>() / quoted.len().max(1) as f64,
            }),
        );
    }
    Measured {
        by_kind,
        rows: per_row,
        p50,
    }
}

/// 先読みの種類 (09 §5.1 の BM-107)。
const KINDS: [&str; 4] = ["none", "a", "b", "c"];

const METHOD: &str = "synthetic English history of about 2k tokens; each kind asked ROUNDS times in the same session; TTFT from the start of the response path to the first content token (obs.prefetch.ttft_ms)";

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs chat, embedding and reranking llama-servers (cargo xtask live-llm)"]
async fn bm_107_ttft_by_prefetch_kind() {
    let Some(servers) = Servers::from_env().filter(|s| s.aux.is_some()) else {
        eprintln!(
            "BM-107: set EVORAG_LIVE_LLM_URL, EVORAG_LIVE_EMBED_URL and EVORAG_LIVE_RERANK_URL (skipped)"
        );
        return;
    };
    eval::init_log();
    let m = run_bm107(&servers, true).await;
    let v = serde_json::json!({
        "id": "BM-107",
        "evorag": env!("CARGO_PKG_VERSION"),
        "date": eval::today(),
        "setup": servers.setup(),
        "models": eval::models(&servers).await,
        "method": METHOD,
        "by_kind": m.by_kind,
        "rows": m.rows,
    });
    eval::write_json(&eval::out_dir().join("BM-107.json"), &v);
}

/// 測りの揺れの幅の下限 (秒、09 §5.1 の「NFR-110 の流し方」)。
const JITTER_FLOOR_S: f64 = 0.05;

/// NFR-110 の判定 (09 §5.1 の「NFR-110 の流し方」、AC-NFR-110-1)。`off_1`・`on`・`off_2` は、学習を切った構成・
/// 入れた構成・切った構成の順に流した、種類ごとの TTFT の中央値 (秒)。種類ごとに、揺れの幅を切った構成の 2 回の
/// 中央値の差の絶対値 (下限 [`JITTER_FLOOR_S`]) とし、入れた構成の中央値と切った構成の 2 回の平均との差の絶対値が
/// 揺れの幅以下なら通る。どれかの値が無い種類は `not_measured` で、通らない。
fn nfr_110_judgement(
    off_1: &std::collections::BTreeMap<String, Option<f64>>,
    on: &std::collections::BTreeMap<String, Option<f64>>,
    off_2: &std::collections::BTreeMap<String, Option<f64>>,
) -> serde_json::Value {
    let mut by_kind = serde_json::Map::new();
    let mut pass = true;
    for kind in KINDS {
        let get =
            |m: &std::collections::BTreeMap<String, Option<f64>>| m.get(kind).copied().flatten();
        let row = match (get(off_1), get(on), get(off_2)) {
            (Some(a), Some(x), Some(b)) => {
                let jitter = (a - b).abs().max(JITTER_FLOOR_S);
                let diff = (x - (a + b) / 2.0).abs();
                let ok = diff <= jitter;
                pass &= ok;
                serde_json::json!({
                    "off_1_p50_s": a, "on_p50_s": x, "off_2_p50_s": b,
                    "jitter_s": jitter, "diff_s": diff, "pass": ok,
                })
            }
            _ => {
                pass = false;
                serde_json::json!({ "not_measured": true, "pass": false })
            }
        };
        by_kind.insert(kind.to_owned(), row);
    }
    serde_json::json!({ "pass": pass, "jitter_floor_s": JITTER_FLOOR_S, "by_kind": by_kind })
}

/// NFR-110 (09 §5.1 の「NFR-110 の流し方」): 学習を切った構成・入れた構成・切った構成の順に BM-107 を流し、種類ごとの
/// TTFT の中央値の差を、切った構成の 2 回の差 (測りの揺れの幅) と比べる。結果は `BM-107-learning.json`。
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs chat, embedding and reranking llama-servers (cargo xtask live-llm)"]
async fn bm_107_ttft_with_and_without_learning() {
    let Some(servers) = Servers::from_env().filter(|s| s.aux.is_some()) else {
        eprintln!(
            "BM-107 (NFR-110): set EVORAG_LIVE_LLM_URL, EVORAG_LIVE_EMBED_URL and EVORAG_LIVE_RERANK_URL (skipped)"
        );
        return;
    };
    eval::init_log();
    let off_1 = run_bm107(&servers, false).await;
    let on = run_bm107(&servers, true).await;
    let off_2 = run_bm107(&servers, false).await;
    let judgement = nfr_110_judgement(&off_1.p50, &on.p50, &off_2.p50);
    println!("BM-107 (NFR-110): {judgement}");
    let v = serde_json::json!({
        "id": "BM-107-learning",
        "requirement": "NFR-110",
        "evorag": env!("CARGO_PKG_VERSION"),
        "date": eval::today(),
        "setup": servers.setup(),
        "models": eval::models(&servers).await,
        "method": format!("{METHOD}; run in the order learning off, learning on (default), learning off, each from a new data root"),
        "runs": [
            {"learning": "off", "by_kind": off_1.by_kind, "rows": off_1.rows},
            {"learning": "on", "by_kind": on.by_kind, "rows": on.rows},
            {"learning": "off", "by_kind": off_2.by_kind, "rows": off_2.rows},
        ],
        "judgement": judgement,
    });
    eval::write_json(&eval::out_dir().join("BM-107-learning.json"), &v);
}

/// NFR-110 の判定: 揺れの幅は切った構成の 2 回の差 (下限 0.05 秒) で、入れた構成と切った構成の平均の差がその中なら
/// 通る。値の無い種類は測れていないとして通らない。
///
/// verifies: 09 §5.1 (NFR-110 の流し方の判定)
#[test]
fn nfr_110_compares_the_difference_with_the_jitter_of_the_two_runs_without_learning() {
    let m = |v: [Option<f64>; 4]| -> std::collections::BTreeMap<String, Option<f64>> {
        KINDS.iter().map(|k| (*k).to_owned()).zip(v).collect()
    };
    let off_1 = m([Some(1.80), Some(0.34), Some(0.38), Some(2.00)]);
    let off_2 = m([Some(1.90), Some(0.35), Some(0.40), Some(2.10)]);
    // none: 揺れ 0.10、差 |1.93 − 1.85| = 0.08 で通る。a: 揺れは下限 0.05、差 0.045 で通る。
    let on = m([Some(1.93), Some(0.39), Some(0.39), Some(2.05)]);
    let j = nfr_110_judgement(&off_1, &on, &off_2);
    assert_eq!(j["pass"], true, "{j}");
    assert_eq!(j["by_kind"]["a"]["jitter_s"], JITTER_FLOOR_S);
    // c: 差 |2.30 − 2.05| = 0.25 が揺れ 0.10 を超える。
    let slow = m([Some(1.95), Some(0.39), Some(0.39), Some(2.30)]);
    let j = nfr_110_judgement(&off_1, &slow, &off_2);
    assert_eq!(j["pass"], false, "{j}");
    assert_eq!(j["by_kind"]["c"]["pass"], false);
    assert_eq!(j["by_kind"]["none"]["pass"], true);
    // 記録の無い種類は測れていない。
    let missing = m([Some(1.95), None, Some(0.39), Some(2.05)]);
    let j = nfr_110_judgement(&off_1, &missing, &off_2);
    assert_eq!(j["pass"], false, "{j}");
    assert_eq!(j["by_kind"]["a"]["not_measured"], true);
}
