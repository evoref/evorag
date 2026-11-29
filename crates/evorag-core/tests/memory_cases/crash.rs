//! 障害の注入 (`faults.toml` の `points`、README の「障害の注入」) の強制終了を、子のプロセスで行う口。
//!
//! 親は、自分自身 (試験のプログラム) を子として起動する。子は事例を `crash` の段まで流し、その段の操作の途中の
//! 観測の点 (`Core::record_points`) で止まって [`REACHED`] を標準出力に出す。親はそれを読んで子を強制終了し
//! (Windows は TerminateProcess、Unix は SIGKILL)、子が段の前に書いた状態 ([`super::Resume`]) を読んで、残りの段を
//! 同じデータ根で流す。
//!
//! 1 つの書き込みの依頼の中の点 (ジャーナルの組の行を書いた後・コミットの前など) は、書き手の中に止める口が無いので、
//! 強制終了した後のファイルの形を作って模す: 段の前に閉じて写した DB のファイル (コミットの前の DB) に戻し、
//! ジャーナルの最後の組の行を、その点までに書いた行だけ残す ([`truncate_last_group`])。

use std::io::{BufRead, BufReader, Read as _, Write as _};
use std::path::Path;
use std::process::{Child, Command as Process, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::Value as Json;

/// 子が止める点に着いたときに出す行。
pub const REACHED: &str = "EVORAG_CASE_POINT_REACHED";
/// 子が段を終えても点に着かなかったときに出す行。
pub const NOT_REACHED: &str = "EVORAG_CASE_POINT_NOT_REACHED";
/// 子に渡す環境変数 (中身は [`ChildSpec`] の JSON)。
pub const CHILD_ENV: &str = "EVORAG_MEMORY_CASE_CHILD";
/// 子の試験の関数の名前 (`memory_cases.rs` の `crash_child`)。
const CHILD_TEST: &str = "crash_child";
/// 子が点に着くまでを待つ上限。
const WAIT: Duration = Duration::from_secs(180);

/// 子に渡す事例と点。
#[derive(serde::Serialize, serde::Deserialize)]
pub struct ChildSpec {
    pub file: String,
    pub id: String,
    pub mode: Option<String>,
    pub point: String,
    pub root: std::path::PathBuf,
    /// 状態 (`state.json`) とコミットの前の DB の写し (`pre.redb`) を置くフォルダ。
    pub work: std::path::PathBuf,
}

/// 子の終わり方。
pub enum Ended {
    /// 点に着いて、親が強制終了した。
    Killed,
    /// 点に着かずに終わった。
    NotReached,
    /// 子が失敗した (標準エラーの最後の行)。
    Failed(String),
}

/// 子を起動し、点に着いたら強制終了する。
pub fn run_child(spec: &ChildSpec) -> Ended {
    let exe = std::env::current_exe().expect("the test program");
    let mut child: Child = Process::new(exe)
        .args([CHILD_TEST, "--exact", "--nocapture", "--test-threads", "1"])
        .env(CHILD_ENV, serde_json::to_string(spec).expect("json"))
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
            // 試験の枠の「test crash_child ... 」の後ろに続けて出ることがある。
            for mark in [REACHED, NOT_REACHED] {
                if line.contains(mark) {
                    let _ = tx.send(mark.to_owned());
                    return;
                }
            }
        }
        let _ = tx.send(String::new());
    });
    let got = rx.recv_timeout(WAIT);
    let ended = match got.as_deref() {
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

/// 子の側: 点に着いた (親に知らせて、強制終了を待つ)。
pub fn reached() -> ! {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "\n{REACHED}");
    let _ = out.flush();
    loop {
        std::thread::park();
    }
}

/// 子の側: 点に着かずに段を終えた。
pub fn not_reached() {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "\n{NOT_REACHED}");
    let _ = out.flush();
}

/// ジャーナルの行 (改行を含まないバイト列) を、ファイルごとに読む。
fn journal_files(root: &Path) -> Vec<(std::path::PathBuf, Vec<Vec<u8>>)> {
    let dir = root.join(evorag_store::JOURNAL_DIR);
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
        .into_iter()
        .map(|f| {
            let bytes = std::fs::read(&f).expect("a journal file");
            let lines = bytes
                .split(|b| *b == b'\n')
                .filter(|l| !l.is_empty())
                .map(<[u8]>::to_vec)
                .collect();
            (f, lines)
        })
        .collect()
}

fn write_lines(path: &Path, lines: &[Vec<u8>]) {
    let mut out = Vec::new();
    for l in lines {
        out.extend_from_slice(l);
        out.push(b'\n');
    }
    std::fs::write(path, out).expect("write the journal file");
}

fn parse(line: &[u8]) -> Option<Json> {
    serde_json::from_slice(line).ok()
}

/// 行の組の ID と、組の中の位置。
fn group_of(v: &Json) -> Option<(u64, u64)> {
    let id = v.get("grp")?.get("id")?.as_u64()?;
    let seq = v.get("seq")?.as_u64()?;
    Some((id, seq.checked_sub(id)?))
}

/// 最後の組の ID。
fn last_group(files: &[(std::path::PathBuf, Vec<Vec<u8>>)]) -> Option<u64> {
    files
        .iter()
        .flat_map(|(_, ls)| ls)
        .filter_map(|l| parse(l).and_then(|v| group_of(&v)))
        .map(|(id, _)| id)
        .max()
}

/// ジャーナルの最後の組の行のうち、`keep` (組の中の位置, 行) が偽のものを除く (強制終了で書けなかった行を模す)。
/// 除いた行の数。
pub fn truncate_last_group(root: &Path, keep: &dyn Fn(u64, &Json) -> bool) -> usize {
    let files = journal_files(root);
    let Some(last) = last_group(&files) else {
        return 0;
    };
    let mut removed = 0;
    for (path, lines) in files {
        let before = lines.len();
        let kept: Vec<Vec<u8>> = lines
            .into_iter()
            .filter(|l| match parse(l) {
                Some(v) => match group_of(&v) {
                    Some((id, at)) if id == last => keep(at, &v),
                    _ => true,
                },
                None => true,
            })
            .collect();
        if kept.len() != before {
            removed += before - kept.len();
            write_lines(&path, &kept);
        }
    }
    removed
}

/// 行の名前 (`forget`・`end`・`turn`・`delete`・`private`。README の `journal_drop` の `group_line`)。
pub fn line_name(v: &Json) -> Option<String> {
    if v.get("op")?.as_str()? == "delete" {
        return Some("delete".into());
    }
    let env = v.get("env")?;
    match env.get("kind")?.as_str()? {
        "turn" => Some("turn".into()),
        "directive" => env.get("body")?.get("op")?.as_str().map(str::to_owned),
        other => Some(other.to_owned()),
    }
}

/// 最後の組の行のうち、名前が `name` の行をジャーナルのファイルから除く (`journal_drop`)。除いた行の数。
pub fn drop_group_line(root: &Path, name: &str) -> usize {
    truncate_last_group(root, &|_, v| line_name(v).as_deref() != Some(name))
}

/// compact の途中で止まった形 (`evorag.redb.compacting` の書きかけの写しが残り、`compact.pending` も残る) を作る
/// (03 §8。名前は `evorag-store` の compact.rs の `COMPACTING_FILE`)。
pub fn leave_compacting(root: &Path) {
    let db = std::fs::read(root.join(evorag_store::DB_FILE)).expect("the DB file");
    let half = db.len() / 2;
    std::fs::write(root.join("evorag.redb.compacting"), &db[..half]).expect("the partial copy");
}
