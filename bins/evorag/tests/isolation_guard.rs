//! 実行ファイルを起動する試験が、共通の道具 (`common::evorag_command`) を通らずに、利用者の本物のフォルダに
//! 触れる形で `evorag` を起動していないことの検査 (docs/11 §5、09 §3)。
//!
//! 実行ファイルの場所の環境変数 (`CARGO_BIN_EXE_` / `NEXTEST_BIN_EXE_`) を直に読めるのは `common/mod.rs` だけ。

use std::path::PathBuf;

fn tests_dir() -> PathBuf {
    let manifest =
        std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_else(|| env!("CARGO_MANIFEST_DIR").into());
    PathBuf::from(manifest).join("tests")
}

#[test]
fn tests_spawn_evorag_only_through_the_isolating_helper() {
    let needles = [
        ["CARGO_BIN", "_EXE"].concat(),
        ["NEXTEST_BIN", "_EXE"].concat(),
    ];
    let mut checked = 0;
    let mut bad = Vec::new();
    for entry in std::fs::read_dir(tests_dir())
        .expect("read tests dir")
        .flatten()
    {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name == "isolation_guard.rs" {
            continue;
        }
        let src = std::fs::read_to_string(&path).expect("read a test file");
        checked += 1;
        if needles.iter().any(|n| src.contains(n.as_str())) {
            bad.push(format!("{name}: 実行ファイルを直に探している"));
        }
        if src.contains("Command::new(") && !src.contains("common::") {
            // `kill` など evorag 以外の命令だけの場合も、道具を通さない起動の疑いとして知らせる。
            bad.push(format!("{name}: common::evorag_command を使っていない"));
        }
    }
    assert!(checked >= 7, "tests/*.rs が少なすぎる: {checked}");
    assert!(bad.is_empty(), "試験の隔離を通らない起動: {bad:#?}");
}
