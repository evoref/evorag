//! v0.6 の注入の点 (09 §4 の「v0.6 の注入の点」) の強制終了の口。
//!
//! 親は、自分自身 (試験のプログラム) を子として起動する。子は、データ根を開いて裏の処理を流し、観測の点
//! (`Core::record_points`) が名前の点に着いたら [`REACHED`] を標準出力に出して止まる。親はそれを読んで子を強制終了する
//! (Windows は TerminateProcess、Unix は SIGKILL)。点を通らずに裏の処理を終えたら、子は [`NOT_REACHED`] を出す。
//! `memory_cases/crash.rs` (v0.5 の事例の注入) と同じやり方を、事例の書式の外の試験で使えるようにしたもの。

#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use evorag_core::PointHook;

/// 子が点に着いたときに出す行。
pub const REACHED: &str = "EVORAG_V06_POINT_REACHED";
/// 子が点に着かずに終えたときに出す行。
pub const NOT_REACHED: &str = "EVORAG_V06_POINT_NOT_REACHED";
/// 子に渡す環境変数 (中身は `<点>\n<データ根>`)。
const CHILD_ENV: &str = "EVORAG_V06_FAULT_CHILD";
/// 子が点に着くまでを待つ上限。
const WAIT: Duration = Duration::from_secs(120);

/// 子の終わり方。
#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    /// 点に着いて、親が強制終了した。
    Killed,
    /// 点に着かずに終わった。
    NotReached,
    /// 子が失敗した (標準エラーの最後の行)。
    Failed(String),
}

/// 子の側: この試験の関数が子として呼ばれたなら、(止める点, データ根) を返す。
pub fn child() -> Option<(String, PathBuf)> {
    let v = std::env::var(CHILD_ENV).ok()?;
    let (point, root) = v.split_once('\n')?;
    Some((point.to_owned(), PathBuf::from(root)))
}

/// 子の側: 点 `point` に着いたら親に知らせて止まる関数。
pub fn stop_at(point: &str) -> PointHook {
    let point = point.to_owned();
    Arc::new(move |name: &'static str| {
        if name == point {
            let mut out = std::io::stdout();
            let _ = writeln!(out, "\n{REACHED}");
            let _ = out.flush();
            loop {
                std::thread::park();
            }
        }
    })
}

/// 子の側: 点に着かずに終えた。
pub fn not_reached() {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "\n{NOT_REACHED}");
    let _ = out.flush();
}

/// 親の側: 試験の関数 `test` を子として起動し、点 `point` に着いたら強制終了する。
pub fn run_child(test: &str, point: &str, root: &Path) -> Ended {
    let exe = std::env::current_exe().expect("the test program");
    let mut child = Process::new(exe)
        .args([test, "--exact", "--nocapture", "--test-threads", "1"])
        .env(CHILD_ENV, format!("{point}\n{}", root.display()))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the child");
    let stdout = child.stdout.take().expect("stdout");
    let mut stderr = child.stderr.take().expect("stderr");
    let err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            for mark in [REACHED, NOT_REACHED] {
                if line.contains(mark) {
                    let _ = tx.send(mark.to_owned());
                    return;
                }
            }
        }
        let _ = tx.send(String::new());
    });
    let ended = match rx.recv_timeout(WAIT).as_deref() {
        Ok(REACHED) => {
            let _ = child.kill();
            Ended::Killed
        }
        Ok(NOT_REACHED) => Ended::NotReached,
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            let text = err.join().unwrap_or_default();
            let tail: Vec<&str> = text.lines().rev().take(15).collect();
            return Ended::Failed(tail.into_iter().rev().collect::<Vec<_>>().join("\n"));
        }
    };
    let _ = child.wait();
    ended
}
