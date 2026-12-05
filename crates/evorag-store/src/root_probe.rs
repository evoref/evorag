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

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use evorag_types::Id;
use redb::{ReadOnlyDatabase, ReadableDatabase};

use crate::fsutil;
pub use crate::journal::JournalMark;
use crate::journal::OLD_ROOT_KINDS;
use crate::meta;
use crate::store::{
    DB_FILE, FORMAT_V05, RECORDS, StoreError, db, kind_prefix, read_meta_rtx, split_record_key,
};
use crate::temp_copy::{CopyKind, TempCopyDir};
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
        if let Attempt::Read(m) = read_only_attempt(&file, &read_meta_rtx)
            && !m.is_empty()
        {
            return Ok(RootProbe::Readable {
                meta: m,
                clean: true,
            });
        }
        if let Copied::Read(m) = repaired_copy(&file, &read_meta_rtx)
            && !m.is_empty()
        {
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
    /// 読むだけでは開けず、写しを作れない・写しが壊れているとは言い切れない (一時のフォルダに空きが無い・書けないなど。
    /// 中身は理由)。壊れたとはみなさない (03 §10.2 の「古い根の読み方」)。
    CannotCopy(String),
    /// 写し終えた写しを、redb が壊れていると判定した。
    Unreadable,
    /// 写し終えた写しを読む redb が panic した (壊れた DB のバイト列で起きる。03 §10.2 の「古い根の読み方」)。
    Crashed,
}

thread_local! {
    /// このスレッドの panic を [`without_panic`] が受け止めている (hook を呼ばない)。
    static CAUGHT: Cell<bool> = const { Cell::new(false) };
}

/// 壊れた DB を読む `f` の panic を受け止める (redb 4.6.0 は、壊れたページで `unreachable!` に当たる)。`f` の間だけ、この
/// スレッドの panic を hook に渡さない (TUI の hook は端末を元に戻し、既定の hook は英語の文を出すため)。ほかの
/// スレッドの panic は、元の hook に渡す。受け止めたら `None` (panic の文はログにだけ書く、03 §8 の「読む途中の redb の
/// panic」)。`f` の中で入れ子に呼んでもよい (内側は hook を替えずに受け止める)。
pub fn without_panic<T>(f: impl FnOnce() -> T) -> Option<T> {
    // 入れ子: 外側が hook を替えて受け止めているので、内側は受け止めるだけ (外側の錠を取り直すと止まるため)。
    if CAUGHT.get() {
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok();
        if out.is_none() {
            tracing::warn!("redb panicked while reading a damaged database; the panic was caught");
        }
        return out;
    }
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let prev = Arc::new(std::panic::take_hook());
    let hook = prev.clone();
    std::panic::set_hook(Box::new(move |info| {
        if !CAUGHT.get() {
            hook(info);
        }
    }));
    CAUGHT.set(true);
    // `f` は読むだけの取っ手か一時の写しだけを触り、panic の後はどちらも捨てる。
    let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok();
    CAUGHT.set(false);
    drop(std::panic::take_hook());
    if let Some(prev) = Arc::into_inner(prev) {
        std::panic::set_hook(prev);
    }
    if out.is_none() {
        // パスと DB の中身は出さない (NFR-502)。
        tracing::warn!("redb panicked while reading a damaged database; the panic was caught");
    }
    out
}

/// [`Repair::Copy`] で、ほかが開いている DB を試し直す間の待ち (合わせて約 1 秒)。
const IN_USE_WAITS: [std::time::Duration; 4] = [
    std::time::Duration::from_millis(100),
    std::time::Duration::from_millis(200),
    std::time::Duration::from_millis(300),
    std::time::Duration::from_millis(400),
];

/// DB から読む関数 (読むだけの取っ手と、修復した写しの両方で使う)。
type ReadFn<'a, T> = dyn Fn(&redb::ReadTransaction) -> Result<T, StoreError> + 'a;

/// 読むだけで開いたときの、1 回の試みの結果。
enum Attempt<T> {
    Read(T),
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

fn read_only_attempt<T>(file: &Path, read: &ReadFn<'_, T>) -> Attempt<T> {
    without_panic(|| match ReadOnlyDatabase::open(file) {
        Ok(ro) => {
            let m = ro.begin_read().map_err(db).and_then(|rtx| read(&rtx));
            // 閉じるときも書かない (読むだけの取っ手)。
            let _ = ro.close();
            m.map_or(Attempt::Failed, Attempt::Read)
        }
        Err(e) if db_in_use(&e) => Attempt::InUse,
        Err(_) => Attempt::Failed,
    })
    // 壊れているかは、写しで決める。
    .unwrap_or(Attempt::Failed)
}

/// データ根 `root` の DB の `meta` を、DB に何も書かずに読む (03 §8 の見分け方の (1)・(2)。`import-v04` の止まった
/// 後の扱いの (b)〜(d)、03 §12.4)。ジャーナルは見ない (DB が無いときの見分けは呼ぶ側が決める)。
///
/// (1) 読むだけで開く。ほかが開いているなら、[`Repair::Copy`] では短く試し直し、それでも開いていれば
/// [`MetaRead::InUse`]。(2) 読むだけでは開けない (修復が要る・壊れている) ときは、[`Repair::Copy`] なら、データ根の
/// 外の一時のフォルダ (所有者だけの権限) に写して写しを修復して読み、写しを消す。
#[must_use]
pub fn read_meta_probed(root: &Path, repair: Repair) -> MetaRead {
    read_meta_file_probed(&root.join(DB_FILE), repair)
}

/// [`read_meta_probed`] の、DB のファイル `file` を名前に関わらず読むもの (`evorag restore` に渡された退避のファイル)。
pub(crate) fn read_meta_file_probed(file: &Path, repair: Repair) -> MetaRead {
    match read_probed(file, repair, &read_meta_rtx) {
        Probed::NoFile => MetaRead::NoDatabase,
        Probed::Read { value, .. } if value.is_empty() => MetaRead::NoDatabase,
        Probed::Read { value: meta, clean } => MetaRead::Readable { meta, clean },
        Probed::InUse => MetaRead::InUse,
        Probed::NeedsRepair => MetaRead::NeedsRepair,
        Probed::CannotCopy(reason) => MetaRead::CannotCopy(reason),
        Probed::Unreadable => MetaRead::Unreadable,
        Probed::Crashed => MetaRead::Crashed,
    }
}

/// [`read_probed`] の結果 (変種は [`MetaRead`] と同じ)。
#[derive(Debug)]
enum Probed<T> {
    /// DB のファイルが無い・空。
    NoFile,
    Read {
        value: T,
        clean: bool,
    },
    InUse,
    NeedsRepair,
    CannotCopy(String),
    Unreadable,
    Crashed,
}

/// DB のファイル `file` から、何も書かずに `read` で読む ([`read_meta_probed`] の (1)・(2))。
fn read_probed<T>(file: &Path, repair: Repair, read: &ReadFn<'_, T>) -> Probed<T> {
    match std::fs::metadata(file) {
        Ok(m) if m.is_file() && m.len() == 0 => return Probed::NoFile,
        Ok(m) if m.is_file() => {}
        Ok(_) => return Probed::Unreadable,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Probed::NoFile,
        Err(e) if io_in_use(&e) => return Probed::InUse,
        // 調べられないだけなので、壊れたとはみなさない。
        Err(e) => return Probed::CannotCopy(e.to_string()),
    }
    let waits: &[std::time::Duration] = match repair {
        Repair::No => &[],
        Repair::Copy => &IN_USE_WAITS,
    };
    let mut waits = waits.iter();
    let attempt = loop {
        match read_only_attempt(file, read) {
            Attempt::InUse => match waits.next() {
                Some(w) => std::thread::sleep(*w),
                None => break Attempt::InUse,
            },
            other => break other,
        }
    };
    match attempt {
        Attempt::Read(value) => Probed::Read { value, clean: true },
        Attempt::InUse => Probed::InUse,
        Attempt::Failed if repair == Repair::No => Probed::NeedsRepair,
        Attempt::Failed => match repaired_copy(file, read) {
            Copied::Read(value) => Probed::Read {
                value,
                clean: false,
            },
            Copied::InUse => Probed::InUse,
            Copied::Failed(reason) => Probed::CannotCopy(reason),
            Copied::Damaged => Probed::Unreadable,
            Copied::Crashed => Probed::Crashed,
        },
    }
}

/// [`old_root_ids`] の結果。
#[derive(Debug)]
pub(crate) enum IdsRead {
    Ids(BTreeSet<(String, Id)>),
    /// ほかが DB を開いている (短く試し直した後)。
    InUse,
    /// 写しを作れない・写しが壊れているとは言い切れない (理由)。
    CannotCopy(String),
    /// DB が無い・記録の表が壊れている。
    Damaged,
}

/// 古い根 `root` の DB の会話と利用者の操作の記録 ([`OLD_ROOT_KINDS`]) の (種類, ID) を、DB に何も書かずに集める (キーだけを使う。
/// 修復が要れば、[`read_meta_probed`] と同じく外の写しから読む)。呼ぶ側はデータ根のロックを持っていること。
pub(crate) fn old_root_ids(root: &Path) -> IdsRead {
    let read = |rtx: &redb::ReadTransaction| {
        let mut out = BTreeSet::new();
        let table = match rtx.open_table(RECORDS) {
            Ok(t) => t,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(out),
            Err(e) => return Err(db(e)),
        };
        for kind in OLD_ROOT_KINDS {
            let start = kind_prefix(kind);
            for item in table.range(start.as_slice()..).map_err(db)? {
                let (k, _) = item.map_err(db)?;
                if !k.value().starts_with(&start) {
                    break;
                }
                out.extend(split_record_key(k.value()));
            }
        }
        Ok(out)
    };
    match read_probed(&root.join(DB_FILE), Repair::Copy, &read) {
        Probed::Read { value, .. } => IdsRead::Ids(value),
        Probed::InUse => IdsRead::InUse,
        Probed::CannotCopy(reason) => IdsRead::CannotCopy(reason),
        // `Repair::Copy` では `NeedsRepair` は返らない。
        Probed::NoFile | Probed::NeedsRepair | Probed::Unreadable | Probed::Crashed => {
            IdsRead::Damaged
        }
    }
}

/// [`repaired_copy`] の結果。
#[derive(Debug)]
enum Copied<T> {
    /// 写しを修復して読めた。
    Read(T),
    /// 写すときに、ほかが掴んでいた。
    InUse,
    /// 写せない (空きが無いなど)・写しが壊れているとは言い切れない (理由)。
    Failed(String),
    /// 写し終えた写しを、redb が壊れていると判定した。
    Damaged,
    /// 写し終えた写しを読む redb が panic した。
    Crashed,
}

/// 写しを開く・読むときの redb の誤りが、写しの中身が壊れていることを示すか。空きが無い・掴まれているなどの I/O の
/// 誤りと、知らない形式 (`UpgradeRequired`) は、壊れているとは言えない。
fn says_damaged(e: &redb::Error) -> bool {
    match e {
        redb::Error::Corrupted(_) | redb::Error::RepairAborted => true,
        // 頭の印が違う (`InvalidData`)・途中で終わる。
        redb::Error::Io(io) => matches!(
            io.kind(),
            std::io::ErrorKind::InvalidData | std::io::ErrorKind::UnexpectedEof
        ),
        _ => false,
    }
}

/// 写しの誤りを、壊れているものとそうでないものに分ける。
fn copy_error<T>(e: redb::Error) -> Copied<T> {
    if says_damaged(&e) {
        Copied::Damaged
    } else {
        Copied::Failed(e.to_string())
    }
}

/// DB のファイル `file` を、データ根の外の一時のフォルダ (所有者だけの権限、[`TempCopyDir`]) に写し、写しを書き込みで開いて修復して
/// から `read` で読む。写しは読んだら消す。
fn repaired_copy<T>(file: &Path, read: &ReadFn<'_, T>) -> Copied<T> {
    // 写しは会話を含むので、ほかの利用者が読めないフォルダに置く (残りの片付けは 03 §2.3)。
    // `file` の親 (データ根・退避のフォルダ) の中には置かない。
    let Some(root) = file.parent() else {
        return Copied::Failed("the database has no folder".into());
    };
    let scratch = match TempCopyDir::create(CopyKind::Probe, root) {
        Ok(dir) => dir,
        Err(e) => return Copied::Failed(e.to_string()),
    };
    let copy = scratch.path().join(DB_FILE);
    if let Err(e) = fsutil::prepare_private_file(&copy) {
        return Copied::Failed(e.to_string());
    }
    // 元を開けないのは「ほかが開いている」、写しの側の失敗は「写せない」。
    if let Err(e) = fsutil::retry_transient(|| std::fs::File::open(file)) {
        return if io_in_use(&e) {
            Copied::InUse
        } else {
            Copied::Failed(e.to_string())
        };
    }
    let written = fsutil::retry_transient(|| std::fs::copy(file, &copy));
    if let Err(failed) = copied_whole(written, std::fs::metadata(file).map(|m| m.len())) {
        return failed;
    }
    let out = without_panic(|| {
        let copied = match redb::Database::open(&copy) {
            Ok(copied) => copied,
            Err(e) => return copy_error(e.into()),
        };
        match copied.begin_read().map_err(db).and_then(|rtx| read(&rtx)) {
            Ok(v) => Copied::Read(v),
            Err(StoreError::Db(e)) => copy_error(e),
            Err(e) => Copied::Failed(e.to_string()),
        }
    });
    drop(scratch);
    out.unwrap_or(Copied::Crashed)
}

/// 写した大きさ `written` が、今の元の大きさ `size` と同じか (短い写しを、壊れた DB とみなさないため)。
fn copied_whole<T>(
    written: std::io::Result<u64>,
    size: std::io::Result<u64>,
) -> Result<(), Copied<T>> {
    match (written, size) {
        (Ok(n), Ok(size)) if n == size => Ok(()),
        // 元の一部をほかがロックしている (Windows)。
        (Err(e), _) if fsutil::is_lock_error(&e) => Err(Copied::InUse),
        (Err(e), _) | (_, Err(e)) => Err(Copied::Failed(e.to_string())),
        (Ok(n), Ok(size)) => Err(Copied::Failed(format!("copied {n} of {size} bytes"))),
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

    /// 短い写しは、壊れた DB とせずに「写せない」とする。
    ///
    /// verifies: AC-FR-220-2 (ストアの層: 写せない DB を壊れたとみなさない), 03 §10.2 (古い根の読み方)
    #[test]
    fn a_short_copy_is_not_a_damaged_database() {
        assert!(copied_whole::<()>(Ok(8192), Ok(8192)).is_ok());
        for (n, size) in [(4096, 8192), (8192, 4096), (0, 8192)] {
            let r = copied_whole::<()>(Ok(n), Ok(size));
            assert!(matches!(r, Err(Copied::Failed(_))), "{n} of {size}: {r:?}");
        }
        let full = || std::io::Error::from(std::io::ErrorKind::StorageFull);
        assert!(matches!(
            copied_whole::<()>(Err(full()), Ok(1)),
            Err(Copied::Failed(_))
        ));
        assert!(matches!(
            copied_whole::<()>(Ok(1), Err(full())),
            Err(Copied::Failed(_))
        ));
    }

    /// 「壊れている」は、redb がそう判定した誤りだけ。I/O の誤りと知らない形式は、壊れているとしない。
    ///
    /// verifies: AC-FR-220-2 (ストアの層: 写せない DB を壊れたとみなさない), 03 §10.2 (古い根の読み方)
    #[test]
    fn only_corruption_counts_as_damage() {
        use std::io::ErrorKind;
        let io = |k: ErrorKind| redb::Error::Io(k.into());
        for e in [
            redb::Error::Corrupted("a page".into()),
            redb::Error::RepairAborted,
            io(ErrorKind::InvalidData),
            io(ErrorKind::UnexpectedEof),
        ] {
            assert!(matches!(copy_error::<()>(e), Copied::Damaged));
        }
        for e in [
            redb::Error::UpgradeRequired(9),
            redb::Error::DatabaseAlreadyOpen,
            io(ErrorKind::StorageFull),
            io(ErrorKind::PermissionDenied),
        ] {
            assert!(matches!(copy_error::<()>(e), Copied::Failed(_)));
        }
    }

    /// 受け止めた panic は hook に渡さず、後の panic とほかのスレッドの panic は元の hook に渡す。入れ子に呼んでも止まらない。
    ///
    /// verifies: AC-FR-220-2 (ストアの層: 壊れた DB で止まらない), 03 §10.2 (古い根の読み方), 03 §8 (読む途中の redb の panic)
    #[test]
    fn a_caught_panic_does_not_reach_the_hook() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        // ほかの試験の panic を数えないように、自分の文だけを数える。
        static SEEN: AtomicUsize = AtomicUsize::new(0);
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|info| {
            if info.payload().downcast_ref::<&str>() == Some(&"probe-panic-test") {
                SEEN.fetch_add(1, Ordering::SeqCst);
            }
        }));
        let caught = without_panic(|| -> u8 { panic!("probe-panic-test") });
        // 入れ子に呼んでも止まらず、内側で受け止める。
        let nested = without_panic(|| without_panic(|| -> u8 { panic!("probe-panic-test") }));
        assert_eq!(nested, Some(None));
        let quiet = SEEN.load(Ordering::SeqCst);
        let other = without_panic(|| {
            std::thread::spawn(|| panic!("probe-panic-test"))
                .join()
                .is_err()
        });
        let heard = SEEN.load(Ordering::SeqCst);
        let after = std::panic::catch_unwind(|| panic!("probe-panic-test"));
        let last = SEEN.load(Ordering::SeqCst);
        std::panic::set_hook(prev);
        assert_eq!((caught, other, after.is_err()), (None, Some(true), true));
        assert_eq!((quiet, heard, last), (0, 1, 2));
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
