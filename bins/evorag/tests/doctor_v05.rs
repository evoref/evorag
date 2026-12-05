//! `evorag doctor` (読むだけの点検) の v0.5 の根の項目 (03 §10 の `doctor` の行の「v0.5 から」)。実行ファイルを起動して
//! 確かめる。見本 `tests/fixtures/db/0.4.0/root` を一時のフォルダの `data` に写し、`evorag import-v04` で取り込んで使う。
//! 数え方そのものは evorag-core の試験 (`crates/evorag-core/tests/doctor_deep.rs`・`v05_root.rs`) で確かめる。会話は
//! すべて架空 (11 §9.7)。

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::Arc;

mod common;

use evorag_core::{Core, CoreConfig, PromptLanguage};
use evorag_llm::replay::ReplayClient;
use evorag_store::meta;
use evorag_store::testutil::{TempDir, raw_set_meta};
use evorag_types::{ManualClock, Timestamp, UuidV7Gen};

/// 繋がらない llama-server (読むだけの点検の接続の行が、すぐに失敗する)。
const CONFIG: &str = "[llm.chat]\nurl = \"http://127.0.0.1:9\"\n";

/// v0.5 から示す行の頭 (v0.4 の根・DB の無い根では出さない)。
const V05_LINES: &[&str] = &[
    "取り込みの記録",
    "古い根:",
    "導出の指紋",
    "最後の導出で数えた理由",
    "台帳:",
    "会話の区切り",
    "残っている区切り",
    "どの単位にも当たらなかった取り込みの private",
    "ジャーナルの行の欠けた組",
];

/// 見本の会話の値 (`tests/fixtures/db/0.4.0/README.md`)。`doctor` の出力に出てはならない (NFR-502)。
const VALUES: &[&str] = &[
    "かに",
    "将棋",
    "猫",
    "えび",
    "東京",
    "大阪",
    "パン屋",
    "花屋",
    "チョコレート",
    "5月3日",
    "暮らしの話",
    "観葉植物",
];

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

fn evorag(dir: &Path, args: &[&str], stdin: &str) -> Output {
    let cfg = dir.join("config.toml");
    std::fs::write(&cfg, CONFIG).expect("write the config");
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
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    child.wait_with_output().expect("wait")
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// `evorag doctor` を走らせ、0 で終わったことを確かめて出力を返す。
fn doctor(dir: &Path) -> String {
    let out = evorag(dir, &["doctor"], "");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{t}");
    t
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

/// 出力に会話の値と記録の ID が無い (NFR-502)。
fn assert_no_values(t: &str) {
    for v in VALUES {
        assert!(!t.contains(v), "the output shows a value {v}: {t}");
    }
    // 見本の ID はどれも同じ時期の UUID v7 (`01a1…`)。データ根のパスには無い。
    assert!(!t.contains("01a1"), "the output shows a record ID: {t}");
}

/// 見本の chat のモデルと同じモデルの llama-server の再生 (区切りの呼び出しの答えは無い)。
fn cassette() -> ReplayClient {
    ReplayClient::from_json(
        r#"{
          "props": {"build_info": "b1-test", "model_path": "/m/chat.gguf", "total_slots": 1,
                    "default_generation_settings": {"n_ctx": 8192}},
          "models": {"data": [{"id": "test", "meta": {"n_params": 1, "size": 2, "n_vocab": 3}}]},
          "chats": []
        }"#,
    )
    .expect("a cassette")
}

fn core_config(root: &Path) -> CoreConfig {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(1_795_000_000_000)));
    CoreConfig {
        data_root: root.to_path_buf(),
        config_file: None,
        evorag_version: "0.5.0".into(),
        prompt_language: PromptLanguage::Ja,
        prompt_language_explicit: true,
        generation: evorag_llm::Generation::default(),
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

/// 取り込んだ根で、`doctor` が取り込みの記録の要約と古い根の状態、導出の指紋と数えた理由の件数、台帳と区切りの数を
/// 示す。取り込みの後の導出の前は、どの単位にも当たらなかった取り込みの private を「まだ導いていない」と示し (数えた
/// 理由は示さない)、導出の後は数 (見本では、解かずに残る private の 1 件) を示す。`journal.partial_groups` があれば、その数と、忘れる・削除のやり直しを勧める。
/// 出力に会話の値と記録の ID は出ず、データ根のファイルは変わらない。
///
/// verifies: 03 §10 (`evorag doctor` の v0.5 の項目・v0.6 の `index.changed` と単位の索引の行), 04 §5.3 (数えた理由を `doctor` が報告する), AC-FR-219-4 (どの単位にも当たらなかった取り込みの private が `doctor` に示される), AC-FR-207-1 (書き込みをしない)
#[test]
fn doctor_shows_the_v05_items_of_an_imported_root_without_values() {
    let tmp = TempDir::new("doctor-v05-imported");
    let data = tmp.path().join("data");
    copy_dir(&fixture_root(), &data);
    let out = evorag(tmp.path(), &["import-v04"], "y\n");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));

    // (a) 取り込んだだけ (導出の前)。
    let before = files(&data);
    let t = doctor(tmp.path());
    assert_eq!(files(&data), before, "doctor must not change the data root");
    for want in [
        "取り込みの記録 (evorag import-v04): 写した記録 47 件 (うち指示 10 件、",
        "除いた記録 2 件",
        "  写した turn: 24 件",
        "  写した session: 5 件",
        "  除いた記録 (セッションの無いターン): 1 件",
        "  除いた記録 (忘れた内容と本文が合わないターン): 1 件",
        "  古い根: ",
        "data-v0.4-",
        "導出の指紋: 記録がありません",
        "台帳: 0 件 (有効でない 0 件、partial 0 件、failed 0 件)",
        "会話の区切り: 5 個。",
        "残っている区切り: 5 個 (呼び直すかの判定に当たる 5 個、evorag rebuild --ledgers で頼んだ呼び直し 0 個)",
        "どの単位にも当たらなかった取り込みの private: まだ導いていないので数えられません",
    ] {
        assert!(t.contains(want), "{want}\n{t}");
    }
    assert!(!t.contains("ジャーナルの行の欠けた組"), "{t}");
    // 導出の記録が無いので、数えた理由は示さない。
    assert!(!t.contains("最後の導出で数えた理由"), "{t}");
    assert_no_values(&t);

    // (b) 起動の後の導出 (llama-server は区切りの呼び出しに答えないので、台帳は無く、単位も無い)。
    let rt = tokio::runtime::Runtime::new().expect("a runtime");
    rt.block_on(async {
        let (core, _rx, _) = Core::start(core_config(&data), Arc::new(cassette()))
            .await
            .expect("start");
        core.settle().await;
        core.settle_background().await;
        core.shutdown().await;
    });
    let before = files(&data);
    let t = doctor(tmp.path());
    assert_eq!(files(&data), before, "doctor must not change the data root");
    for want in [
        "導出の指紋: 今の台帳と指示と合います",
        "どの単位にも当たらなかった取り込みの private: 1 件。TUI の /memory で一覧を確かめ、その値を /private で private にし直してください",
        "  (段と残りは、最後の導出に使った選択で数えました。",
        // 数えた理由の件数 (04 §5.3。導出の記録から読む。台帳が無いので単位は無く、取り込んだ採るの指示 2 件が当たらない)。
        "最後の導出で数えた理由 (書いた単位 0 件。理由の名前と件数だけを示し、値は示しません):",
        "  関門で捨てた候補: なし",
        "  関門を通って別に数えた候補: なし",
        "  訂正: なし",
        "  畳み: adopt_missed 2",
        // `index.changed` と単位の索引 (v0.6、03 §10。起動で v0.6 の形式に移した根)。
        "index.changed: 並びの区切り 0 件、単位 0 件。全件で読む側: なし",
        "  区切りの鍵の次の突き合わせ: 合っています (何も読みません)",
        "  単位の鍵の次の突き合わせ: 合っています (何も読みません)",
        "単位の索引: 世代 gen-",
        "単位 0 件、ベクトル 0 件 (埋め込みのモデル なし)",
        "  導出の指紋: 記録と合っています",
    ] {
        assert!(t.contains(want), "{want}\n{t}");
    }
    assert_no_values(&t);

    // (c) 行の欠けた組の記録 (03 §6 の「そろわない組」)。
    raw_set_meta(
        &data,
        meta::JOURNAL_PARTIAL_GROUPS,
        "01a1dd27-9040-7000-bdd7-32262feb6e95 01a1dd27-9040-7000-bdd7-32262feb6e96",
    );
    let t = doctor(tmp.path());
    assert!(
        t.contains("ジャーナルの行の欠けた組: 読める行だけを当てた記録 2 件。その組の忘れる・削除は一部しか当たっていないことがあるので、同じ忘れる・削除をもう一度してください"),
        "{t}"
    );
    assert_no_values(&t);
}

/// v0.4 の根 (取り込む前) と、データベースの無い根では、v0.5 の項目を示さない (`journal.partial_groups` を植えた
/// v0.4 の根でも示さない)。
///
/// verifies: 03 §10 (`evorag doctor` の v0.5 の項目は v0.5 の根だけ)
#[test]
fn doctor_shows_no_v05_items_for_a_v04_root_or_a_missing_database() {
    let tmp = TempDir::new("doctor-v05-v04");
    let data = tmp.path().join("data");
    copy_dir(&fixture_root(), &data);
    raw_set_meta(
        &data,
        meta::JOURNAL_PARTIAL_GROUPS,
        "01a1dd27-9040-7000-bdd7-32262feb6e95",
    );
    let t = doctor(tmp.path());
    assert!(t.contains("evorag import-v04"), "{t}");
    for line in V05_LINES {
        assert!(!t.contains(line), "{line}\n{t}");
    }

    let tmp = TempDir::new("doctor-v05-missing");
    std::fs::create_dir_all(tmp.path().join("data")).expect("an empty data root");
    let t = doctor(tmp.path());
    assert!(t.contains("データベース: まだありません"), "{t}");
    for line in V05_LINES {
        assert!(!t.contains(line), "{line}\n{t}");
    }
}
