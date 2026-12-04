//! 読むだけの点検 (03 §10 の `doctor`、FR-207)。何も書かない (AC-FR-207-1)。

use std::path::{Path, PathBuf};

use redb::ReadOnlyDatabase;

use crate::envelope::Envelope;
use crate::journal;
use crate::lock::DataRootLock;
use crate::meta;
use crate::restore::{self, BROKEN_DIR, BackupInfo};
use crate::store::{
    Census, DB_FILE, KindSpec, OpenError, census_of, classify, kind_map, read_meta_db_any,
    split_record_key,
};

/// DB のファイルの状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbState {
    /// まだ無い (新しいデータ根)。
    Missing,
    Opened,
    /// 前回の終わり方のせいで、読むだけでは開けない (次の起動で修復される)。
    NeedsRepair(String),
    Unreadable(String),
}

/// 点検の結果。
#[derive(Debug, Clone)]
pub struct Inspection {
    pub db: DbState,
    pub meta: std::collections::BTreeMap<String, String>,
    pub census: Census,
    pub journal: journal::Summary,
    pub backups: Vec<BackupInfo>,
    /// `broken/` に残っている壊れた DB のファイル。
    pub broken: Vec<PathBuf>,
    /// 読むよう頼まれた種類の、読めた記録 (種類ごと)。
    pub collected: std::collections::BTreeMap<String, Vec<Envelope>>,
}

impl Inspection {
    /// quarantine に移した記録の数。
    pub fn quarantined(&self) -> u64 {
        self.census
            .known
            .get(crate::store::KIND_QUARANTINE)
            .map_or(0, |c| c.ok)
    }

    /// 次の起動で compact するか (`meta` の `compact.pending`、03 §3.1.1。無い・知らない値は「要らない」)。
    pub fn compact_pending(&self) -> bool {
        self.meta
            .get(meta::COMPACT_PENDING)
            .is_some_and(|v| v == crate::compact::PENDING)
    }
}

/// データ根を、何も書かずに点検する。使っているプロセスがあれば断る (03 §9)。
pub fn inspect(
    root: &Path,
    kinds: Vec<KindSpec>,
    backups: Option<&Path>,
) -> Result<Inspection, OpenError> {
    inspect_collect(root, kinds, backups, &[])
}

/// データ根の DB を、何も書かずに読み取りのトランザクションで開き、`f` に渡す (`doctor` が、ストアの層では
/// 決められない数 (忘れるの指示と合わないターンなど) をメモリの層の判定で数えるため)。DB が無い・読むだけでは
/// 開けなければ `None`。使っているプロセスがあれば断る (03 §9)。
///
/// # Errors
/// データ根のロックを取れないとき。
pub fn with_view<T>(
    root: &Path,
    f: impl FnOnce(&crate::export::ExportView<'_>) -> T,
) -> Result<Option<T>, OpenError> {
    let _lock = DataRootLock::acquire_quiet(root)?;
    let file = root.join(DB_FILE);
    if !file.is_file() {
        return Ok(None);
    }
    let Ok(db) = ReadOnlyDatabase::open(&file) else {
        return Ok(None);
    };
    let Ok(rtx) = redb::ReadableDatabase::begin_read(&db) else {
        return Ok(None);
    };
    Ok(Some(f(&crate::export::ExportView::new(&rtx))))
}

/// [`with_view`] と同じく、データ根 `root` のロックを何も書かずに取り、DB を読むだけで開いて、読み取り
/// ([`crate::ReadTxn`]) を `f` に渡す (`doctor` が、コアやメモリの層の読む関数を、ストアとして開かずに使うため。
/// 03 §10)。種類の定めを持たないので、記録の整合は数えない ([`crate::ReadTxn::integrity`] は
/// [`crate::StoreError::NoKinds`])。壊れた記録を覚えない (書かないので quarantine で扱わない)。DB が無い・読むだけ
/// では開けない (修復が要る) ときは `Ok(None)`。
///
/// # Errors
/// ロックを取れないとき (使っているプロセスがある)。
pub fn with_read<T>(
    root: &Path,
    f: impl FnOnce(&crate::ReadTxn<'_>) -> T,
) -> Result<Option<T>, OpenError> {
    let _lock = DataRootLock::acquire_quiet(root)?;
    let file = root.join(DB_FILE);
    if !file.is_file() {
        return Ok(None);
    }
    let Ok(db) = ReadOnlyDatabase::open(&file) else {
        return Ok(None);
    };
    let Ok(rtx) = redb::ReadableDatabase::begin_read(&db) else {
        return Ok(None);
    };
    Ok(Some(f(&crate::ReadTxn::detached(rtx))))
}

/// DB のファイル `db_file` を、読むだけで開き、読み取りのトランザクションを `f` に渡す (`doctor --deep` が、データ根の
/// 外へ写した退避の DB の忘れた値の残りを調べるため、03 §10.1 の (7))。ロックは取らない (呼び手が、写しの元のデータ根
/// のロックを持つこと)。ファイルが無い・読むだけでは開けない (修復が要る・ほかのプロセスが開いている) ときは `None`。
/// 退避のファイルそのものには使わず、写しに使う (`doctor --deep` は、データ根と退避のファイルの更新時刻も変えない)。
pub fn with_db_view<T>(
    db_file: &Path,
    f: impl FnOnce(&crate::export::ExportView<'_>) -> T,
) -> Option<T> {
    if !db_file.is_file() {
        return None;
    }
    let db = ReadOnlyDatabase::open(db_file).ok()?;
    let out = redb::ReadableDatabase::begin_read(&db)
        .ok()
        .map(|rtx| f(&crate::export::ExportView::new(&rtx)));
    let _ = db.close();
    out
}

/// ジャーナルの、種類 `kind` の `put` の行の単調に増える項目 `field` の値 (ID ごとに、行の数だけ)。何も書かない
/// (`doctor` が、伏せ字の前の行の残りを数えるため、04 §7.2)。
///
/// # Errors
/// ジャーナルのファイルを読めないとき。
pub fn journal_revs(
    root: &Path,
    kind: &'static str,
    field: &'static str,
) -> std::io::Result<std::collections::BTreeMap<evorag_types::Id, Vec<u64>>> {
    journal::put_revs(root, kind, field)
}

/// データ根の外へ写した DB のファイル `copy` の `meta` を読む (`doctor --deep` が、写しをストアとして開く前の
/// `journal.last_seq` を覚えるため。ストアとして開くと、写しの側でジャーナルの印を書いて値が変わる、03 §10.1)。
/// 読むだけで開き、読むだけでは開けない (修復が要る) ときは、写しを書き込みで開いて修復してから読む (ストアとして
/// 開くときも同じ修復をする)。データ根と退避のファイルそのものには使わない (書き込みで開くと書き換わるため)。
/// 開けない・`meta` を読めないときは `None`。
#[must_use]
pub fn copy_meta(copy: &Path) -> Option<std::collections::BTreeMap<String, String>> {
    if !copy.is_file() {
        return None;
    }
    if let Ok(db) = ReadOnlyDatabase::open(copy) {
        let m = read_meta_db_any(&db).ok();
        let _ = db.close();
        return m;
    }
    let db = redb::Database::open(copy).ok()?;
    read_meta_db_any(&db).ok()
}

/// データ根の DB の `meta` を、何も書かずに読むだけで開いて読む (`evorag update rollback` のデータの案内、
/// 12 §7.2 の rollback の 3)。
///
/// 呼ぶ側が、そのデータ根のロック `lock` を取って持っていること (同じプロセスの中でもロックはもう一度
/// 取れないので、取ったロックを受け取る)。DB が無ければ [`DbState::Missing`]、読むだけでは開けなければ
/// [`DbState::NeedsRepair`] か [`DbState::Unreadable`] と空の表を返す。
pub fn read_meta_locked(
    lock: &DataRootLock,
) -> (DbState, std::collections::BTreeMap<String, String>) {
    let Some(root) = lock.path().parent() else {
        return (DbState::Missing, Default::default());
    };
    let file = root.join(DB_FILE);
    if !file.is_file() {
        return (DbState::Missing, Default::default());
    }
    match ReadOnlyDatabase::open(&file) {
        Ok(db) => match read_meta_db_any(&db) {
            Ok(meta) => (DbState::Opened, meta),
            Err(e) => (DbState::Unreadable(e.to_string()), Default::default()),
        },
        Err(redb::DatabaseError::RepairAborted) => (
            DbState::NeedsRepair("repair aborted".into()),
            Default::default(),
        ),
        Err(e) => (DbState::Unreadable(e.to_string()), Default::default()),
    }
}

/// DB のファイル `db_file` (データ根か退避の `evorag.redb`) の形式の版 (`meta` の `format.version`) を、何も書かずに
/// 読むだけで開いて読む。ファイルが無い・読むだけでは開けない (修復が要る・ほかのプロセスが開いている)・`meta` を
/// 読めないときは `None` (v0.5 の CLI が、v0.4 の根に書く前に断るため、03 §12.4)。
#[must_use]
pub fn format_version(db_file: &Path) -> Option<String> {
    if !db_file.is_file() {
        return None;
    }
    let db = ReadOnlyDatabase::open(db_file).ok()?;
    let m = read_meta_db_any(&db).ok();
    // 閉じるときも書かない (読むだけの取っ手)。
    let _ = db.close();
    m?.get(meta::FORMAT_VERSION).cloned()
}

/// [`inspect`] に加えて、`collect` の種類の読める記録を集める (`doctor` が中身を見せるため)。
pub fn inspect_collect(
    root: &Path,
    kinds: Vec<KindSpec>,
    backups: Option<&Path>,
    collect: &[&str],
) -> Result<Inspection, OpenError> {
    let _lock = DataRootLock::acquire_quiet(root)?;
    let kinds = kind_map(kinds);
    let file = root.join(DB_FILE);
    let mut out = Inspection {
        db: DbState::Missing,
        meta: Default::default(),
        census: Census::default(),
        journal: journal::Summary::default(),
        backups: restore::list_backups(root, backups),
        broken: Vec::new(),
        collected: Default::default(),
    };
    if file.is_file() {
        match ReadOnlyDatabase::open(&file) {
            Ok(db) => {
                out.db = DbState::Opened;
                out.meta = read_meta_db_any(&db).unwrap_or_default();
                if let Ok(rtx) = redb::ReadableDatabase::begin_read(&db) {
                    out.census = census_of(&rtx, &kinds).unwrap_or_default();
                    out.collected = collect_of(&rtx, collect);
                }
            }
            Err(redb::DatabaseError::RepairAborted) => {
                out.db = DbState::NeedsRepair("repair aborted".into());
            }
            Err(e) => {
                let s = e.to_string();
                out.db = if s.contains("repair") {
                    DbState::NeedsRepair(s)
                } else {
                    DbState::Unreadable(s)
                };
            }
        }
    }
    let last: u64 = out
        .meta
        .get(meta::JOURNAL_LAST_SEQ)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let tail = journal::Tail::of((!out.meta.is_empty()).then_some(&out.meta));
    out.journal = journal::summarize(root, last, tail)?;
    if let Ok(rd) = std::fs::read_dir(root.join(BROKEN_DIR)) {
        for e in rd.filter_map(Result::ok) {
            let f = e.path().join(DB_FILE);
            if f.is_file() {
                out.broken.push(f);
            }
        }
    }
    Ok(out)
}

fn collect_of(
    rtx: &redb::ReadTransaction,
    collect: &[&str],
) -> std::collections::BTreeMap<String, Vec<Envelope>> {
    let mut out = std::collections::BTreeMap::new();
    if collect.is_empty() {
        return out;
    }
    let Ok(table) = rtx.open_table(crate::store::RECORDS) else {
        return out;
    };
    let Ok(iter) = redb::ReadableTable::iter(&table) else {
        return out;
    };
    for (k, v) in iter.filter_map(Result::ok) {
        let Some((kind, id)) = split_record_key(k.value()) else {
            continue;
        };
        if !collect.contains(&kind.as_str()) {
            continue;
        }
        if let crate::store::Read::Ok(env) = classify(&kind, id, k.value(), v.value()) {
            out.entry(kind).or_insert_with(Vec::new).push(env);
        }
    }
    out
}
