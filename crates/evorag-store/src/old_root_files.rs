//! 古い根 (v0.4 までのデータ根) の中の、evorag の作らないもの (03 §10.2 の「evorag の作らないもの」)。
//!
//! 古い根の処分 (`reset --old`) が、利用者の置いたファイルや中への書き出しを、根と一緒に消さないために使う。作るものは、
//! 置き場所と名前の形で決める。知らないものは作らないものとする (消さない側に倒す)。

use std::io;
use std::path::{Path, PathBuf};

use crate::backup::{BACKUPS_DIR, DAILY_DIR, PRE_OP_DIR, WEEKLY_DIR};
use crate::fsutil;
use crate::import_v04::is_os_file;
use crate::journal::JOURNAL_DIR;
use crate::lock::{LOCK_FILE, PID_FILE};
use crate::reset::DELETING_MARK;
use crate::restore::{BROKEN_DIR, is_leftover};
use crate::store::{DB_FILE, RESERVE_FILE};

/// 項目の種類。リンク (リパースポイント) は evorag が作らないので、ここに無い。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Entry {
    Dir,
    File,
}

/// 直下の DB の一時のファイル (移行・compact・戻す途中、v0.1〜v0.4)。
const DB_TEMPORARY: [&str; 6] = [
    "evorag.partial",
    "evorag.redb.partial",
    "evorag.redb.compacting",
    "evorag.redb.migrating",
    "evorag.redb.pre-migration",
    "evorag.redb.restoring",
];

/// 索引のフォルダ (05 §2.3 の `lex/`・`chunk-lex/`・`vec-*/`) のセグメントのファイル。
const SEGMENT_FILES: [&str; 4] = ["header.json", "ids.bin", "lex.bin", "vec.i8"];

/// 調べられなかったファイルのパスを添えた I/O の誤り (種類は元のまま)。
#[derive(Debug, thiserror::Error)]
#[error("{}: {source}", path.display())]
struct AtPath {
    path: PathBuf,
    source: io::Error,
}

/// `e` に、調べられなかった `path` を添える。
pub(crate) fn at_path(path: &Path, e: io::Error) -> io::Error {
    io::Error::new(
        e.kind(),
        AtPath {
            path: path.to_path_buf(),
            source: e,
        },
    )
}

/// 古い根 `root` の中の、v0.4 までの evorag の作らないもの (`/` で区切った相対パス、名前の順)。作らないフォルダは、
/// 中を見ずにその名前だけを返す。OS の作るファイルは除く ([`is_os_file`]。`._<名前>` は、隣に `<名前>` があるときだけ)。
/// リンクはたどらず、作らないものとする。`configs` は、`pre-op` の退避が持つ設定の写しの名前。
///
/// # Errors
/// フォルダ・項目を調べられないとき (パスを添える)。
pub(crate) fn unknown_entries(root: &Path, configs: &[String]) -> io::Result<Vec<String>> {
    let mut out = Vec::new();
    walk(root, configs, &mut Vec::new(), &mut out)?;
    out.sort();
    Ok(out)
}

/// フォルダ `dir` の `name` が OS の作るファイルか。`._<名前>` は macOS が `<名前>` の属性を置くものなので、`<名前>` が
/// 無ければ利用者のものとする。
fn made_by_os(dir: &Path, name: &str) -> bool {
    is_os_file(name)
        && name
            .strip_prefix("._")
            .is_none_or(|of| !of.is_empty() && std::fs::symlink_metadata(dir.join(of)).is_ok())
}

fn walk(
    dir: &Path,
    configs: &[String],
    at: &mut Vec<String>,
    out: &mut Vec<String>,
) -> io::Result<()> {
    for e in std::fs::read_dir(dir).map_err(|e| at_path(dir, e))? {
        let e = e.map_err(|e| at_path(dir, e))?;
        let name = e.file_name();
        let m = std::fs::symlink_metadata(e.path()).map_err(|x| at_path(&e.path(), x))?;
        let entry = if fsutil::is_link_or_reparse_point(&m) {
            None
        } else if m.is_dir() {
            Some(Entry::Dir)
        } else if m.is_file() {
            Some(Entry::File)
        } else {
            None
        };
        if entry == Some(Entry::File) && made_by_os(dir, &name.to_string_lossy()) {
            continue;
        }
        // 文字にできない名前は evorag が作らない (置き換えた文字で形に合ったものを、作ったものとみなさない)。
        let readable = name.to_str().is_some();
        at.push(name.to_string_lossy().into_owned());
        let parts: Vec<&str> = at.iter().map(String::as_str).collect();
        match entry {
            Some(kind) if readable && made_by_evorag(&parts, kind, configs) => {
                if kind == Entry::Dir {
                    walk(&e.path(), configs, at, out)?;
                }
            }
            _ => out.push(at.join("/")),
        }
        at.pop();
    }
    Ok(())
}

/// 根からの相対パス `parts` が、v0.4 までの evorag の作るものか。
fn made_by_evorag(parts: &[&str], entry: Entry, configs: &[String]) -> bool {
    match (entry, parts) {
        (Entry::File, [name]) => {
            [
                DB_FILE,
                RESERVE_FILE,
                LOCK_FILE,
                PID_FILE,
                "lock.pid.tmp",
                // 前の処分の印 (03 §10.2 の「消しかけの印」)。
                DELETING_MARK,
            ]
            .contains(name)
                || DB_TEMPORARY.contains(name)
        }
        (Entry::Dir, [name]) => {
            [JOURNAL_DIR, "index", BACKUPS_DIR, BROKEN_DIR, "cartridges"].contains(name)
        }
        (Entry::File, [JOURNAL_DIR, name]) => is_journal_file(name),
        (_, ["index", rest @ ..]) => is_index(rest, entry),
        (Entry::Dir, [BACKUPS_DIR, DAILY_DIR | WEEKLY_DIR | PRE_OP_DIR]) => true,
        (Entry::Dir, [BACKUPS_DIR, DAILY_DIR, name]) => is_dated(name),
        // 週次は `w<6 桁の週の番号>-<日付>` (03 §7.1)。
        (Entry::Dir, [BACKUPS_DIR, WEEKLY_DIR, name]) => name
            .strip_prefix('w')
            .and_then(|n| n.split_once('-'))
            .is_some_and(|(week, day)| is_digits(week, 6) && is_dated(day)),
        (Entry::Dir, [BACKUPS_DIR, PRE_OP_DIR, name]) => {
            name.split_once('-').is_some_and(|(s, _)| is_stamp(s))
        }
        (Entry::File, [BACKUPS_DIR, kind, _, name]) => {
            *name == DB_FILE
                || is_leftover(name)
                // 移行・作り直しの前の退避は、設定の写しも持つ (03 §7.2)。
                || (*kind == PRE_OP_DIR && configs.iter().any(|c| c == name))
        }
        (Entry::Dir, [BROKEN_DIR, name]) => is_stamp(name),
        (Entry::File, [BROKEN_DIR, _, DB_FILE]) => true,
        _ => false,
    }
}

/// `index/` の下 (05 §2.3)。v0.5 の根だけが作るもの (`segment-keys.json` など) は入れない。
fn is_index(rest: &[&str], entry: Entry) -> bool {
    match (entry, rest) {
        (Entry::Dir, ["memory"]) => true,
        (Entry::Dir, ["memory", set]) => {
            ["lex", "chunk-lex"].contains(set) || set.starts_with("vec-")
        }
        (Entry::File, ["memory", _, name]) => {
            ["CURRENT", "CURRENT.tmp"].contains(name)
                || name
                    .strip_prefix("manifest-")
                    .and_then(|n| n.strip_suffix(".json"))
                    .is_some_and(is_hex)
        }
        (Entry::Dir, ["memory", _, name]) => name.strip_prefix("seg-").is_some_and(is_hex),
        (Entry::File, ["memory", _, _, name]) => SEGMENT_FILES.contains(name),
        _ => false,
    }
}

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_digits(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit())
}

/// `<8 桁の日付>` か、その後ろに `-<根の ID の始め>`・`-<番号>` が付いたもの (日次の退避の名前、03 §7.1)。
fn is_dated(s: &str) -> bool {
    is_day(s.split_once('-').map_or(s, |(day, _)| day))
}

/// 8 桁の、暦にある日付か。
fn is_day(s: &str) -> bool {
    if !is_digits(s, 8) {
        return false;
    }
    let n = |r: std::ops::Range<usize>| s[r].parse::<u32>().unwrap_or(0);
    let (y, m, d) = (n(0..4), n(4..6), n(6..8));
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    };
    (1..=days).contains(&d)
}

/// `<年>-<月>.jsonl` か、その書き直しの一時のファイル (03 §6)。
fn is_journal_file(name: &str) -> bool {
    name.strip_suffix(".tmp")
        .unwrap_or(name)
        .strip_suffix(".jsonl")
        .and_then(|month| month.split_once('-'))
        .is_some_and(|(y, m)| is_digits(y, 4) && is_digits(m, 2))
}

/// [`crate::backup::stamp`] の形 (`YYYYMMDDTHHMMSSmmmZ`) の、暦にある日付と時刻か。
pub(crate) fn is_stamp(s: &str) -> bool {
    s.strip_suffix('Z')
        .and_then(|s| s.split_once('T'))
        .is_some_and(|(day, time)| {
            is_day(day)
                && is_digits(time, 9)
                && time[..2] < *"24"
                && time[2..4] < *"60"
                && time[4..6] < *"60"
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// v0.1〜v0.4 の作るものは認め、似た名前・深い所の利用者のもの・v0.5 だけが作るものは作らないものとする。
    ///
    /// verifies: 03 §10.2 (evorag の作らないもの)
    #[test]
    fn only_what_old_versions_make_is_known() {
        let dir = crate::testutil::TempDir::new("old-root-files");
        let root = dir.path();
        let put = |rel: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().expect("a parent")).unwrap();
            std::fs::write(p, b"x").unwrap();
        };
        for rel in [
            "evorag.redb",
            "evorag.redb.compacting",
            "reserve.space",
            "lock",
            "lock.pid",
            "journal/2026-11.jsonl",
            "journal/2026-11.jsonl.tmp",
            "index/memory/lex/CURRENT",
            "index/memory/chunk-lex/manifest-000000000000000a.json",
            "index/memory/chunk-lex/seg-0000000000000009/lex.bin",
            "index/memory/vec-abc@8/seg-0000000000000009/vec.i8",
            "backups/daily/20261126/evorag.redb",
            "backups/daily/20261126-0a1b2c3d-1/evorag.partial",
            "backups/weekly/w002969-20261126/evorag.redb",
            "backups/pre-op/20261126T000000000Z-repair-v0.3/evorag.redb",
            "backups/pre-op/20261126T000000000Z-repair-v0.3-1/config.toml",
            "broken/20261126T000000000Z/evorag.redb",
            "evorag.deleting",
            ".DS_Store",
            "journal/Thumbs.db",
            "journal/._2026-11.jsonl",
            "._journal",
        ] {
            put(rel);
        }
        std::fs::create_dir(root.join("cartridges")).unwrap();
        let configs = ["config.toml".to_owned()];
        assert_eq!(
            unknown_entries(root, &configs).unwrap(),
            Vec::<String>::new()
        );

        let mut mine = [
            "memo.txt",
            "evorag.redb.my-copy",
            "journal/diary.md",
            "journal/2026-1.jsonl",
            "index/notes.txt",
            "index/memory/unit-keys.json",
            "index/memory/lex/notes.txt",
            "backups/mine.txt",
            "backups/daily/20261126/config.toml",
            "backups/daily/20261126/memo.txt",
            "broken/20261126T000000000Z/memo.txt",
            "cartridges/a.txt",
            // 隣に元のファイルの無い `._*` と、使っている設定の名前でない TOML。
            "._secret-notes.md",
            "journal/._mine.txt",
            "backups/pre-op/20261126T000000000Z-repair-v0.3/my-settings.toml",
        ]
        .map(str::to_owned)
        .to_vec();
        for rel in &mine {
            put(rel);
        }
        // 作らないフォルダは、中を見ずに名前だけを示す。
        for rel in ["export/turn.jsonl", "backups/daily/mine/evorag.redb"] {
            put(rel);
        }
        mine.extend(["export".to_owned(), "backups/daily/mine".to_owned()]);
        mine.sort();
        assert_eq!(unknown_entries(root, &configs).unwrap(), mine);
    }

    /// 日時の形は、暦にある日付と時刻だけを認める。
    #[test]
    fn a_stamp_is_a_real_date_and_time() {
        for s in ["20261127T000000000Z", "20240229T235959999Z"] {
            assert!(is_stamp(s), "{s}");
        }
        for s in [
            "99999999T999999999Z",
            "20260229T000000000Z",
            "20261301T000000000Z",
            "20261100T000000000Z",
            "20261127T240000000Z",
            "20261127T006000000Z",
            "20261127T000060000Z",
            "20261127T000000000z",
            "20261127T00000000Z",
        ] {
            assert!(!is_stamp(s), "{s}");
        }
    }

    /// 調べられない理由には、そのパスを添える。
    #[test]
    fn an_unreadable_entry_is_named() {
        let dir = crate::testutil::TempDir::new("old-root-unreadable");
        let gone = dir.path().join("gone");
        let e = unknown_entries(&gone, &[]).expect_err("not there");
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        assert!(e.to_string().contains(&gone.display().to_string()), "{e}");
    }
}
