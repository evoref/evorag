//! ベンチマーク (09 §5.1): BM-110 (想起の候補の収集、NFR-109)。
//!
//! 単位 1 万件・チャンク 10 万件 (ターン 1 万件 × 10) の合成のデータ根で、応答の経路と同じ収集の部品 (語彙の候補を
//! ターンに直す・単位の索引の候補・列挙の集め方と前順位) を問いの組で流し、時間の p95 を測る。時間がかかるので
//! `#[ignore]` にし、`cargo xtask bench` (release で、基準機で流す) で動かす。`EVORAG_BENCH_OUT` があれば、結果を
//! `<そこ>/BM-110.json` に書く (docs/perf/<版>/、09 §5.1)。
//!
//! verifies: AC-NFR-109-1

use std::path::Path;
use std::time::Duration;

use evorag_core::bench::CollectFixture;
use evorag_store::testutil::TempDir;

const TURNS: usize = 10_000;
const CHUNKS_PER_TURN: usize = 10;
const UNITS: usize = 10_000;
/// 問いの組を流す回数。
const ROUNDS: usize = 10;

/// 問い 1 つ (本文、日付の範囲、名前の entity)。
type Query = (
    &'static str,
    Option<(&'static str, &'static str)>,
    Option<&'static str>,
);

/// 問いの組 (件数・一覧の問い、日付の範囲、名前の entity の組み合わせ)。
const QUERIES: &[Query] = &[
    ("京都の紅葉の話は何回した？", None, None),
    (
        "2026年3月にしたことの一覧",
        Some(("2026-03", "2026-03")),
        None,
    ),
    ("ミケのワクチンについて全部", None, Some("ミケ")),
    ("カレーの玉葱を炒める時間は？", None, None),
    ("去年に読んだ本は何冊？", Some(("2025", "2025")), None),
    ("佐藤さんと会った回数は？", None, Some("佐藤さん")),
    ("観葉植物の水やりの頻度", None, None),
    (
        "2025年の秋に行った場所を一覧で",
        Some(("2025-09", "2025-11")),
        Some("叔父"),
    ),
    ("確定申告の医療費控除の計算を合計で", None, None),
    ("ランニングの膝の痛みの話", None, None),
];

fn percentile(sorted: &[Duration], q: f64) -> f64 {
    let i = ((q * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len()) - 1;
    sorted[i].as_secs_f64() * 1000.0
}

fn record(id: &str, value: serde_json::Value) {
    println!("{id}: {value}");
    if let Some(dir) = std::env::var_os("EVORAG_BENCH_OUT") {
        let dir = Path::new(&dir);
        std::fs::create_dir_all(dir).expect("the output folder");
        let mut v = value;
        v["id"] = id.into();
        v["evorag"] = env!("CARGO_PKG_VERSION").into();
        v["target"] = std::env::consts::ARCH.into();
        v["os"] = std::env::consts::OS.into();
        std::fs::write(
            dir.join(format!("{id}.json")),
            serde_json::to_string_pretty(&v).expect("json") + "\n",
        )
        .expect("write the result");
    }
}

/// BM-110 / NFR-109: 候補の収集の p95 が 250 ms 以内、v0.6 で足す分 (単位の索引と列挙) が 30 ms 以内。
#[ignore = "benchmark: run with cargo xtask bench"]
#[test]
fn bm_110_collect() {
    let dir = TempDir::new("bm110");
    let built = std::time::Instant::now();
    let f = CollectFixture::build(dir.path(), TURNS, CHUNKS_PER_TURN, UNITS);
    println!("BM-110: built in {:?}", built.elapsed());
    // 1 回流して温める (OS のファイルのキャッシュ)。
    for (q, d, e) in QUERIES {
        let _ = f.collect(q, *d, *e);
    }
    let mut total: Vec<Duration> = Vec::new();
    let mut added: Vec<Duration> = Vec::new();
    let mut pools: Vec<usize> = Vec::new();
    for _ in 0..ROUNDS {
        for (q, d, e) in QUERIES {
            let t = f.collect(q, *d, *e);
            total.push(t.total);
            added.push(t.added);
            pools.push(t.pool);
        }
    }
    total.sort();
    added.sort();
    let p95 = percentile(&total, 0.95);
    let added95 = percentile(&added, 0.95);
    let pass = p95 <= 250.0 && added95 <= 30.0;
    record(
        "BM-110",
        serde_json::json!({
            "units": UNITS,
            "chunks": TURNS * CHUNKS_PER_TURN,
            "samples": total.len(),
            "p50_ms": percentile(&total, 0.5),
            "p95_ms": p95,
            "added_p50_ms": percentile(&added, 0.5),
            "added_p95_ms": added95,
            "pool_max": pools.iter().max().copied().unwrap_or(0),
            "pass": pass,
        }),
    );
    assert!(
        pass,
        "p95 {p95:.1} ms (limit 250), added {added95:.1} ms (limit 30)"
    );
}
