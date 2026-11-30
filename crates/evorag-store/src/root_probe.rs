//! データ根を書き込みで開く前の、形式の見分け (03 §8 の「v0.4 のデータ根を v0.5 で開いた」、§12.4)。何も書かない。
//!
//! v0.5 は v0.4 の根を在り場所で移行しない。redb を書き込みで開くと DB のファイルを書き換えうる (正しく閉じていない
//! DB は開くときに修復される) ので、形式は次の順で、データ根に書かずに見分ける。
//!
//! 1. DB のファイルを読むだけで開き (`ReadOnlyDatabase`)、`meta` を読む。
//! 2. 読むだけでは開けない (修復が要る) ときは、DB のファイルを**データ根の外の一時のフォルダ**に写し、その写しを
//!    書き込みで開いて修復してから `meta` を読み、写しを消す (元のファイルには触れない)。
//! 3. DB が無い・空・写しも読めないときは、ジャーナルの `format.version` の `meta` の行 (v0.5 の根が作るときに書く、
//!    03 §6) で見分ける。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use redb::ReadOnlyDatabase;

use crate::fsutil;
pub use crate::journal::JournalMark;
use crate::meta;
use crate::store::{DB_FILE, FORMAT_V05, read_meta_db_any};
use crate::version::Version;

/// 書き込みで開く前に見た、データ根の形式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootProbe {
    /// DB の `meta` を読めた。`clean` は読むだけで開けた (偽なら、修復の要る DB を、データ根の外の写しを直して読んだ)。
    Readable {
        meta: BTreeMap<String, String>,
        clean: bool,
    },
    /// DB のファイルが無い・空・写しを直しても読めない。`journal` はジャーナルから見た形式。
    NoDatabase { journal: JournalMark },
}

/// v0.5 では在り場所で開かない、v0.4 以前の根 ([`RootProbe::v04`])。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V04Root {
    /// DB の形式の版 (分からなければ `None`)。
    pub format: Option<String>,
    /// 前の v0.4 が正しく閉じた (読むだけで開けた) 根。偽なら、v0.4 で一度開いて閉じてから取り込む (03 §12.4 の
    /// 取り込める根の (6))。
    pub clean: bool,
}

impl RootProbe {
    /// DB の `meta` の形式の版。
    #[must_use]
    pub fn format(&self) -> Option<&str> {
        match self {
            RootProbe::Readable { meta: m, .. } => m.get(meta::FORMAT_VERSION).map(String::as_str),
            RootProbe::NoDatabase { .. } => None,
        }
    }

    /// v0.4 以前の根 (か、そうとみなす根) なら、その様子。DB の形式の版が v0.5 より古いか、DB を読めずに、ジャーナルに
    /// 行があるのに v0.5 の根の印が無い (か v0.4 の指示の行がある) とき。
    #[must_use]
    pub fn v04(&self) -> Option<V04Root> {
        match self {
            RootProbe::Readable { clean, .. } => {
                let format = self.format()?;
                older_than_v05(format).then(|| V04Root {
                    format: Some(format.to_owned()),
                    clean: *clean,
                })
            }
            RootProbe::NoDatabase {
                journal: JournalMark::Older,
            } => Some(V04Root {
                format: None,
                clean: false,
            }),
            RootProbe::NoDatabase { .. } => None,
        }
    }
}

/// 形式の版 `format` が v0.5 より古いか (読めない版は古いとみなさない。開く側が断る)。
#[must_use]
pub fn older_than_v05(format: &str) -> bool {
    let v05: Version = FORMAT_V05.parse().expect("FORMAT_V05 is a version");
    format.parse::<Version>().is_ok_and(|v| v < v05)
}

/// データ根 `root` の形式を、何も書かずに見分ける (このモジュールの冒頭の順)。ロックは取らない (呼ぶ側が要れば
/// 先に取る)。
///
/// # Errors
/// ジャーナルのフォルダを読めないとき。
pub fn probe_root(root: &Path) -> std::io::Result<RootProbe> {
    let file = root.join(DB_FILE);
    let has_db = std::fs::metadata(&file).is_ok_and(|m| m.is_file() && m.len() > 0);
    if has_db {
        if let Ok(ro) = ReadOnlyDatabase::open(&file) {
            let m = read_meta_db_any(&ro);
            // 閉じるときも書かない (読むだけの取っ手)。
            let _ = ro.close();
            if let Ok(m) = m
                && !m.is_empty()
            {
                return Ok(RootProbe::Readable {
                    meta: m,
                    clean: true,
                });
            }
        }
        if let Some(m) = meta_of_repaired_copy(&file) {
            return Ok(RootProbe::Readable {
                meta: m,
                clean: false,
            });
        }
    }
    Ok(RootProbe::NoDatabase {
        journal: crate::journal::format_mark(root)?,
    })
}

/// [`read_meta_probed`] で、読むだけでは開けないときに写しを修復して読むか (03 §8 の見分け方の (2))。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repair {
    /// (1) だけで読む (読むだけで開けなければ [`MetaRead::NeedsRepair`])。ロックを取る前に使う。
    No,
    /// 読むだけで開けなければ、データ根の外の写しを修復して読む。呼ぶ側はデータ根のロックを持っていること。
    Copy,
}

/// [`read_meta_probed`] の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetaRead {
    /// DB のファイルが無い・空 (0 バイト)・`meta` の表が無いか空 (書き始める前に止まった)。
    NoDatabase,
    /// `meta` を読めた。`clean` は読むだけで開けた (偽なら、写しを修復して読んだ)。
    Readable {
        meta: BTreeMap<String, String>,
        clean: bool,
    },
    /// ほかが DB を開いている (redb の `DatabaseAlreadyOpen`、Windows の共有・ロックの違反、権限の拒否)。
    /// [`Repair::Copy`] では、短く試し直した後。壊れたとはみなさない。
    InUse,
    /// 読むだけでは開けない (修復が要る・壊れている)。[`Repair::No`] のときだけ返す。
    NeedsRepair,
    /// 写しを修復しても読めない (壊れている)。
    Unreadable,
}

/// [`Repair::Copy`] で、ほかが開いている DB を試し直す間の待ち (合わせて約 1 秒)。
const IN_USE_WAITS: [std::time::Duration; 4] = [
    std::time::Duration::from_millis(100),
    std::time::Duration::from_millis(200),
    std::time::Duration::from_millis(300),
    std::time::Duration::from_millis(400),
];

/// 読むだけで開いたときの、1 回の試みの結果。
enum Attempt {
    Meta(BTreeMap<String, String>),
    InUse,
    Failed,
}

/// ほかが開いている・掴んでいるための失敗か (壊れたのでない)。
fn io_in_use(e: &std::io::Error) -> bool {
    fsutil::is_lock_error(e) || e.kind() == std::io::ErrorKind::PermissionDenied
}

fn db_in_use(e: &redb::DatabaseError) -> bool {
    match e {
        redb::DatabaseError::DatabaseAlreadyOpen | redb::DatabaseError::LockProtocolMismatch => {
            true
        }
        redb::DatabaseError::Storage(redb::StorageError::Io(io)) => io_in_use(io),
        _ => false,
    }
}

fn read_only_attempt(file: &Path) -> Attempt {
    match ReadOnlyDatabase::open(file) {
        Ok(ro) => {
            let m = read_meta_db_any(&ro);
            // 閉じるときも書かない (読むだけの取っ手)。
            let _ = ro.close();
            m.map_or(Attempt::Failed, Attempt::Meta)
        }
        Err(e) if db_in_use(&e) => Attempt::InUse,
        Err(_) => Attempt::Failed,
    }
}

/// データ根 `root` の DB の `meta` を、DB に何も書かずに読む (03 §8 の見分け方の (1)・(2)。`import-v04` の止まった
/// 後の扱いの (b)〜(d)、03 §12.4)。ジャーナルは見ない (DB が無いときの見分けは呼ぶ側が決める)。
///
/// (1) 読むだけで開く。ほかが開いているなら、[`Repair::Copy`] では短く試し直し、それでも開いていれば
/// [`MetaRead::InUse`]。(2) 読むだけでは開けない (修復が要る・壊れている) ときは、[`Repair::Copy`] なら、データ根の
/// 外の一時のフォルダ (所有者だけの権限) に写して写しを修復して読み、写しを消す。
#[must_use]
pub fn read_meta_probed(root: &Path, repair: Repair) -> MetaRead {
    let file = root.join(DB_FILE);
    match std::fs::metadata(&file) {
        Ok(m) if m.is_file() && m.len() == 0 => return MetaRead::NoDatabase,
        Ok(m) if m.is_file() => {}
        Ok(_) => return MetaRead::Unreadable,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return MetaRead::NoDatabase,
        Err(e) if io_in_use(&e) => return MetaRead::InUse,
        Err(_) => return MetaRead::Unreadable,
    }
    let waits: &[std::time::Duration] = match repair {
        Repair::No => &[],
        Repair::Copy => &IN_USE_WAITS,
    };
    let mut waits = waits.iter();
    let attempt = loop {
        match read_only_attempt(&file) {
            Attempt::InUse => match waits.next() {
                Some(w) => std::thread::sleep(*w),
                None => break Attempt::InUse,
            },
            other => break other,
        }
    };
    match attempt {
        Attempt::Meta(m) if m.is_empty() => MetaRead::NoDatabase,
        Attempt::Meta(m) => MetaRead::Readable {
            meta: m,
            clean: true,
        },
        Attempt::InUse => MetaRead::InUse,
        Attempt::Failed if repair == Repair::No => MetaRead::NeedsRepair,
        Attempt::Failed => match repaired_copy(&file) {
            Copied::Meta(m) if m.is_empty() => MetaRead::NoDatabase,
            Copied::Meta(m) => MetaRead::Readable {
                meta: m,
                clean: false,
            },
            Copied::InUse => MetaRead::InUse,
            Copied::Failed => MetaRead::Unreadable,
        },
    }
}

/// 消し忘れない一時のフォルダ。
struct ScratchDir(PathBuf);

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// [`repaired_copy`] の結果。
enum Copied {
    /// 写しを修復して読めた (`meta` の表が無ければ空)。
    Meta(BTreeMap<String, String>),
    /// 写すときに、ほかが掴んでいた。
    InUse,
    /// 写せない (空きが無いなど)・写しも開けない。
    Failed,
}

/// DB のファイル `file` を、データ根の外の一時のフォルダ (所有者だけの権限) に写し、写しを書き込みで開いて修復して
/// から `meta` を読む。写しは読んだら消す。
fn repaired_copy(file: &Path) -> Copied {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "evorag-probe-{}-{nanos}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    // 写しは会話を含むので、ほかの利用者が読めないフォルダに置く。
    if fsutil::create_private_dir_new(&dir).is_err() {
        return Copied::Failed;
    }
    let scratch = ScratchDir(dir);
    let copy = scratch.0.join(DB_FILE);
    if fsutil::prepare_private_file(&copy).is_err() {
        return Copied::Failed;
    }
    match fsutil::retry_transient(|| std::fs::copy(file, &copy)) {
        Ok(_) => {}
        Err(e) if io_in_use(&e) => return Copied::InUse,
        Err(_) => return Copied::Failed,
    }
    let Ok(db) = redb::Database::open(&copy) else {
        return Copied::Failed;
    };
    let m = read_meta_db_any(&db);
    drop(db);
    drop(scratch);
    m.map_or(Copied::Failed, Copied::Meta)
}

/// [`repaired_copy`] で読んだ `meta` (写せない・開けない・`meta` が空なら `None`)。
fn meta_of_repaired_copy(file: &Path) -> Option<BTreeMap<String, String>> {
    match repaired_copy(file) {
        Copied::Meta(m) if !m.is_empty() => Some(m),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 読み方 (03 §8 の (1)・(2)) ごとの結果: 無い・空・表が無いは DB が無い、ほかが開いていれば壊れたとせず、修復の
    /// 要る DB はロックの前は修復が要る・写しを修復すれば読める、壊れた DB は写しでも読めない。どれも元のファイルを
    /// 変えない。
    #[test]
    fn meta_is_read_without_writing_and_an_open_database_is_not_damaged() {
        let dir = crate::testutil::TempDir::new("probe-meta-read");
        let root = dir.path();
        let file = root.join(DB_FILE);
        let read = |r| read_meta_probed(root, r);
        assert_eq!(read(Repair::Copy), MetaRead::NoDatabase);
        std::fs::write(&file, b"").unwrap();
        assert_eq!(read(Repair::Copy), MetaRead::NoDatabase);
        drop(redb::Database::create(&file).unwrap());
        assert_eq!(read(Repair::No), MetaRead::NoDatabase);

        crate::testutil::raw_set_meta(root, meta::FORMAT_VERSION, FORMAT_V05);
        let clean = read(Repair::No);
        assert!(
            matches!(&clean, MetaRead::Readable { meta: m, clean: true } if m[meta::FORMAT_VERSION] == FORMAT_V05),
            "{clean:?}"
        );

        // ほかが開いている。
        let held = redb::Database::open(&file).unwrap();
        assert_eq!(read(Repair::No), MetaRead::InUse);
        assert_eq!(read(Repair::Copy), MetaRead::InUse);
        drop(held);

        // 修復が要る (ファイルの頭の god byte の「修復が要る」の印、redb 4 の header.rs)。
        let mut bytes = std::fs::read(&file).unwrap();
        bytes[9] |= 2;
        std::fs::write(&file, &bytes).unwrap();
        assert_eq!(read(Repair::No), MetaRead::NeedsRepair);
        let repaired = read(Repair::Copy);
        assert!(
            matches!(&repaired, MetaRead::Readable { meta: m, clean: false } if m[meta::FORMAT_VERSION] == FORMAT_V05),
            "{repaired:?}"
        );
        assert_eq!(
            std::fs::read(&file).unwrap(),
            bytes,
            "the original is untouched"
        );

        std::fs::write(&file, b"not a database").unwrap();
        assert_eq!(read(Repair::No), MetaRead::NeedsRepair);
        assert_eq!(read(Repair::Copy), MetaRead::Unreadable);
    }

    #[test]
    fn versions_older_than_v05_are_recognised() {
        assert!(older_than_v05("0.3"));
        assert!(older_than_v05("0.1"));
        assert!(!older_than_v05("0.5"));
        assert!(!older_than_v05("1"));
        assert!(!older_than_v05("not a version"));
    }
}
