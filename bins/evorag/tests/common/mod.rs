//! `evorag` の実行ファイルを起動する試験の共通の道具 (docs/11 §5)。
//!
//! 設定ファイル・データ根・状態のフォルダ (ログ・更新の作業場所) の既定は、環境変数
//! (`LOCALAPPDATA` / `HOME` / `XDG_*`) から決まる。試験が利用者の本物のフォルダに触れないように、
//! 実行ファイルを起動する試験は必ずこの `evorag_command` を使う (`isolation_guard.rs` が検査する)。

#![allow(dead_code)]

use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

/// 試験が使う `evorag` の実行ファイルの場所。
///
/// 実行時の値を先に見る (no-network の CI は、試験を別の場所に写して走らせる)。
pub fn evorag_exe() -> OsString {
    std::env::var_os("NEXTEST_BIN_EXE_evorag")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_evorag").into())
}

/// `evorag` を起動する `Command`。場所を決める環境変数をすべて `dir` の下の隠しフォルダに向ける。
///
/// 後から `.env(..)` で同じ変数を上書きしてよい (後の指定が勝つ)。`dir` は試験ごとの一時フォルダを渡す。
pub fn evorag_command(dir: &Path) -> Command {
    let iso = dir.join(".evorag-test-home");
    let mut cmd = Command::new(evorag_exe());
    cmd.env("LOCALAPPDATA", iso.join("local"))
        .env("APPDATA", iso.join("roaming"))
        .env("HOME", iso.join("home"))
        .env("USERPROFILE", iso.join("home"))
        .env("XDG_CONFIG_HOME", iso.join("config"))
        .env("XDG_DATA_HOME", iso.join("share"))
        .env("XDG_STATE_HOME", iso.join("state"));
    cmd
}
