//! 破損への対策と復元 (03 §7.3、§8、§10)。
//!
//! - 開けない DB のファイルは `broken/<日時>/` へ移す (消さない)。
//! - `restore`: 今の DB を退避してから、退避の写しを据える。今の DB の残っている整理の job と
//!   `compact.pending` を引き継ぐ。次に開いたときに、退避の後のジャーナルの行 (削除の行を含む) が取り込まれる。
//! - `purge_backups`: 削除した記録を、保持している退避から除いて写し直す。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use evorag_types::Id;
use redb::{Database, ReadableDatabase, ReadableTable};

use crate::backup::{self, BACKUPS_DIR, DAILY_DIR, PRE_OP_DIR, WEEKLY_DIR};
use crate::envelope::Envelope;
use crate::fsutil;
use crate::lock::DataRootLock;
use crate::reset::{RecordIds, has_any_record_in};
use crate::root_probe::{MetaRead, Repair, read_meta_file_probed, read_meta_probed};
use crate::store::{DB_FILE, META, OpenError, StoreError};

pub const BROKEN_DIR: &str = "broken";

/// 退避の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupKind {
    Daily,
    Weekly,
    PreOp,
}

/// 1 つの退避。
#[derive(Debug, Clone)]
pub struct BackupInfo {
    /// 退避のフォルダ (中に `evorag.redb`)。
    pub dir: PathBuf,
    pub kind: BackupKind,
    pub modified: SystemTime,
    /// 退避に含まれる最後のジャーナルの連番。
    pub journal_seq: Option<u64>,
    /// 退避の `meta` の `data_root.id` (どの根の退避か)。読めなければ `None` (ID の分からない退避)。
    pub data_root_id: Option<String>,
    /// 退避の `meta` の `import.source` (`import-v04` で作った根の退避だけが持つ)。
    pub import_source: Option<String>,
}

fn io(e: std::io::Error) -> StoreError {
    StoreError::Io(e.to_string())
}

/// 開けない DB のファイルを `broken/<日時>/` へ移す。移した先を返す。
pub fn move_broken(root: &Path, now_ms: i64) -> std::io::Result<PathBuf> {
    let dir = root.join(BROKEN_DIR).join(backup::stamp(now_ms));
    fsutil::create_private_dir(&dir)?;
    let to = dir.join(DB_FILE);
    fsutil::rename_durable(&root.join(DB_FILE), &to)?;
    fsutil::sync_dir(root)?;
    Ok(to)
}

/// 退避の DB の `meta`。読めなければ空。
fn backup_meta_of(file: &Path) -> BTreeMap<String, String> {
    // 読むだけで開く (書き込みのできる開き方は、開くときと閉じるときにファイルの頭を書くので、`doctor` と
    // `backups list` が退避を書き換えてしまう。AC-FR-207-1)。読むだけで開けない (修復が要る) 退避は、版と根の ID を
    // 示さない。
    // 壊れた退避で redb が panic しても落ちない (読めない退避として示す、03 §8 の「読む途中の redb の panic」)。
    crate::root_probe::without_panic(|| {
        redb::ReadOnlyDatabase::open(file)
            .ok()
            .and_then(|db| crate::store::read_meta_db_any(&db).ok())
    })
    .flatten()
    .unwrap_or_default()
}

/// 退避がどの根のものか ([`BackupOwner::judge`]、03 §7.1 の「退避と根の ID」)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupOf {
    /// 今の根。
    ThisRoot,
    /// ほかの根。
    AnotherRoot,
    /// 分からない。
    Unproven,
}

/// 戻す候補を見分ける、今の根の手がかり (03 §7.1 の「退避と根の ID」)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupOwner {
    /// 今の根の `data_root.id`。
    Id(String),
    /// 今の根の ID が分からない (DB を開けない・取り込みの照合の結果が無い)。
    Unknown(RootTraces),
}

/// ID の分からない根の、退避を見分ける手がかり。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RootTraces {
    /// 根の `import.source` の値 (`import-v04` で作った根だけ。ジャーナルの行と DB)。
    pub import_sources: Vec<String>,
    /// ジャーナルの `put` の行にある会話の記録の (種類, ID)。
    pub conversation: RecordIds,
}

impl RootTraces {
    /// 根 `root` のジャーナルと DB の `meta` `in_db` から集める。
    fn of(root: &Path, in_db: Option<&BTreeMap<String, String>>) -> Self {
        let mut import_sources: Vec<String> = crate::journal::scan_metas(root)
            .unwrap_or_default()
            .into_iter()
            .filter(|(k, _)| k == crate::meta::IMPORT_SOURCE)
            .map(|(_, v)| v)
            .collect();
        import_sources.extend(
            in_db
                .and_then(|m| m.get(crate::meta::IMPORT_SOURCE))
                .cloned(),
        );
        Self {
            import_sources,
            conversation: crate::journal::old_root_traces(root)
                .map(|t| t.conversation)
                .unwrap_or_default(),
        }
    }

    /// 退避 `b` (DB の写しは `file`) がこの根のものか。`import.source` は根を作る最初のコミットで書いて書き換えないので、それが違えばほかの根。
    /// どちらにも無ければ、会話の記録の ID (時刻と乱数で作る) が重なるかで見る。
    fn judge(&self, b: &BackupInfo, file: &Path) -> BackupOf {
        // `meta` を読めない退避。
        if b.data_root_id.is_none() {
            return BackupOf::Unproven;
        }
        if !self.import_sources.is_empty() {
            return match &b.import_source {
                Some(s) if self.import_sources.contains(s) => BackupOf::ThisRoot,
                _ => BackupOf::AnotherRoot,
            };
        }
        // 同じ v0.4 の根を 2 度取り込んだ根は、会話の ID が同じなので、取り込みで作った根の退避は見分けられない。
        if b.import_source.is_none() && has_any_record_in(file, &self.conversation) {
            return BackupOf::ThisRoot;
        }
        BackupOf::Unproven
    }
}

impl BackupOwner {
    /// 根 `root` の ID を、DB (読めなければ、移した壊れた DB `broken_db`) から読む。どちらも読めなければ、ジャーナルの
    /// `meta` の行の `import.source` から、ほかの根の ID を集める。
    #[must_use]
    pub fn of(root: &Path, broken_db: Option<&Path>) -> Self {
        let id_in = |file: &Path| {
            // 壊れた DB で redb が panic したら、読めない DB と同じに扱う (03 §8 の「読む途中の redb の panic」)。
            let mut m = crate::root_probe::without_panic(|| {
                let db = redb::ReadOnlyDatabase::open(file).ok()?;
                let m = crate::store::read_meta_db_any(&db).ok();
                let _ = db.close();
                m
            })
            .flatten()?;
            // 取り込みの照合の結果の無い根 (断る前にジャーナルから作った DB) の ID は、作り直したときの新しい ID で、
            // 失った DB の退避の ID と合わない。案内した `backups list` に退避が出るように、分からないとみなす。
            if m.contains_key(crate::meta::IMPORT_SOURCE)
                && !m.contains_key(crate::meta::IMPORT_REPORT)
            {
                return None;
            }
            m.remove(crate::meta::DATA_ROOT_ID)
        };
        let found = id_in(&root.join(DB_FILE)).or_else(|| broken_db.and_then(id_in));
        if let Some(id) = found {
            return Self::Id(id);
        }
        Self::Unknown(RootTraces::of(root, None))
    }

    /// 退避 `b` がどの根のものか。
    #[must_use]
    pub fn judge(&self, b: &BackupInfo) -> BackupOf {
        match (self, &b.data_root_id) {
            (_, None) => BackupOf::Unproven,
            (Self::Id(id), Some(x)) if id == x => BackupOf::ThisRoot,
            (Self::Id(_), Some(_)) => BackupOf::AnotherRoot,
            (Self::Unknown(traces), Some(_)) => traces.judge(b, &b.dir.join(DB_FILE)),
        }
    }
}

/// 利用者の指した退避の DB の写し (フォルダなら中の `evorag.redb`、ファイルなら名前に関わらずそれ)。
fn backup_db(backup: &Path) -> PathBuf {
    if backup.is_dir() {
        backup.join(DB_FILE)
    } else {
        backup.to_path_buf()
    }
}

/// `evorag restore` の前に、利用者の指した退避 `backup` (フォルダか DB の写し) が根 `root` のものかを、何も書かずに
/// 確かめる (03 §7.1 の「退避と根の ID」)。あるのに `meta` を読めない退避は、どの根のものか分からないとする。戻しても混ざる会話の無い根 (ジャーナルに会話が無い) では、確かめない。
///
/// DB を失って作り直した根は ID が新しいので、ID が違うだけではほかの根の退避とみなさない。
#[must_use]
pub fn restores_into(root: &Path, backup: &Path) -> BackupOf {
    let file = backup_db(backup);
    if !file.exists() {
        // 無い退避は、戻すときに断る。
        return BackupOf::ThisRoot;
    }
    let current = match read_meta_probed(root, Repair::Copy) {
        MetaRead::Readable { meta, .. } => Some(meta),
        _ => None,
    };
    let traces = RootTraces::of(root, current.as_ref());
    let mut m = match read_meta_file_probed(&file, Repair::Copy) {
        MetaRead::Readable { meta, .. } => meta,
        _ => BTreeMap::new(),
    };
    let info = BackupInfo {
        dir: backup.to_path_buf(),
        kind: BackupKind::PreOp,
        modified: SystemTime::UNIX_EPOCH,
        journal_seq: None,
        data_root_id: m.remove(crate::meta::DATA_ROOT_ID),
        import_source: m.remove(crate::meta::IMPORT_SOURCE),
    };
    let judged = traces.judge(&info, &file);
    let same_id = info.data_root_id.is_some()
        && current.and_then(|mut m| m.remove(crate::meta::DATA_ROOT_ID)) == info.data_root_id;
    match judged {
        BackupOf::Unproven if same_id || traces.conversation.is_empty() => BackupOf::ThisRoot,
        other => other,
    }
}

/// 戻す候補の退避 (03 §7.1 の「退避と根の ID」・§8): 今の根の退避を新しい順に先に、続けて ID の分からない退避
/// (と、今の根の ID が分からないときの、ほかの根と分からない退避) を新しい順に。ほかの根の退避は出さない
/// (`storage.backup_dir` を `import-v04` の古い根と共有しているときに、古い根の退避を戻さないため)。
#[must_use]
pub fn restore_candidates(
    root: &Path,
    backups: Option<&Path>,
    owner: &BackupOwner,
) -> Vec<(BackupOf, BackupInfo)> {
    let (mut own, rest): (Vec<_>, Vec<_>) = list_backups(root, backups)
        .into_iter()
        .map(|b| (owner.judge(&b), b))
        .filter(|(of, _)| *of != BackupOf::AnotherRoot)
        .partition(|(of, _)| *of == BackupOf::ThisRoot);
    own.extend(rest);
    own
}

/// DB のファイルを失った根で戻せる、この根の退避 (03 §8 の「DB のファイルが無いとき」、v0.6): DB のファイルが無く
/// (移行や compact の跡も無く)、ジャーナルに行があれば、この根のものと確かめられた退避 ([`BackupOf::ThisRoot`]) を新しい
/// 順に返す。どれかが欠ければ空 (今までどおりジャーナルだけから作り直す)。何も書かない。呼ぶ側はデータ根のロックを
/// 持っていること。
///
/// 根の ID は DB に無いので、ジャーナルの `import.source` と会話の記録の ID で見分ける (§7.1 の「ID が分からない根の
/// 退避の見分け」)。どの根のものか分からない退避は数えない (尋ねずに作り直す今までの形に倒す)。
#[must_use]
pub fn lost_database_backups(root: &Path, backups: Option<&Path>) -> Vec<BackupInfo> {
    if std::fs::symlink_metadata(root.join(DB_FILE)).is_ok()
        || crate::migrate::leftover(root).is_some()
    {
        return Vec::new();
    }
    let lines =
        crate::journal::summarize(root, 0, crate::journal::Tail::Unknown).map_or(0, |s| s.lines);
    if lines == 0 {
        return Vec::new();
    }
    let owner = BackupOwner::of(root, None);
    restore_candidates(root, backups, &owner)
        .into_iter()
        .filter(|(of, _)| *of == BackupOf::ThisRoot)
        .map(|(_, b)| b)
        .collect()
}

/// 退避を置くフォルダ (種類ごと)。日次と週次は `backups` (省くとデータ根の `backups/`) の下。移行と作り直しの
/// 前の退避は、`storage.backup_dir` に関わらずデータ根の `backups/pre-op/` に作る (03 §7.2) ので、そこも必ず
/// 含める (`backups` の下の `pre-op/` も、同じフォルダでなければ含める)。
fn backup_bases(root: &Path, backups: Option<&Path>) -> Vec<(PathBuf, BackupKind)> {
    let base = backups.map_or_else(|| root.join(BACKUPS_DIR), Path::to_path_buf);
    let mut out = vec![
        (base.join(DAILY_DIR), BackupKind::Daily),
        (base.join(WEEKLY_DIR), BackupKind::Weekly),
        (root.join(BACKUPS_DIR).join(PRE_OP_DIR), BackupKind::PreOp),
    ];
    let other = base.join(PRE_OP_DIR);
    let same = |a: &Path, b: &Path| {
        a == b
            || matches!(
                (std::fs::canonicalize(a), std::fs::canonicalize(b)),
                (Ok(x), Ok(y)) if x == y
            )
    };
    if !same(&other, &out[2].0) {
        out.push((other, BackupKind::PreOp));
    }
    out
}

/// 保持している退避の一覧 (新しい順)。`backups` を省くとデータ根の `backups/`。移行と作り直しの前の退避は、
/// データ根の `backups/pre-op/` からも読む ([`backup_bases`])。
///
/// リンク (シンボリックリンク・Windows のリパースポイント) と、データ根に見えるフォルダは退避に数えない
/// ([`purge_all_backups`] と同じ規則。消せない理由は `purge_all_backups` が返す)。
pub fn list_backups(root: &Path, backups: Option<&Path>) -> Vec<BackupInfo> {
    let guard = RootGuard::new(root);
    let mut out = Vec::new();
    for (dir, kind) in backup_bases(root, backups) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            continue;
        };
        for e in rd.filter_map(Result::ok) {
            let path = e.path();
            if !matches!(guard.classify(&path), Candidate::Backup) {
                continue;
            }
            let file = path.join(DB_FILE);
            let Ok(meta) = std::fs::metadata(&file) else {
                continue;
            };
            let mut m = backup_meta_of(&file);
            out.push(BackupInfo {
                dir: path,
                kind,
                modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                journal_seq: m
                    .get(crate::meta::JOURNAL_LAST_SEQ)
                    .and_then(|s| s.parse().ok()),
                data_root_id: m.remove(crate::meta::DATA_ROOT_ID),
                import_source: m.remove(crate::meta::IMPORT_SOURCE),
            });
        }
    }
    out.sort_by(|a, b| b.modified.cmp(&a.modified).then(b.dir.cmp(&a.dir)));
    out
}

/// 保持している退避のフォルダ (中に `evorag.redb` があるもの) を、[`list_backups`] と同じ規則で、退避の DB を開かずに
/// 挙げる (パスの順)。`doctor --deep` が、退避のファイルを書き換えずに (DB を開くと閉じるときに書くことがあるため)
/// データ根の外へ写してから読むために使う (03 §10.1 の (7))。
pub fn backup_dirs(root: &Path, backups: Option<&Path>) -> Vec<(PathBuf, BackupKind)> {
    let guard = RootGuard::new(root);
    let mut out = Vec::new();
    for (dir, kind) in backup_bases(root, backups) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            continue;
        };
        for e in rd.filter_map(Result::ok) {
            let path = e.path();
            if matches!(guard.classify(&path), Candidate::Backup) && path.join(DB_FILE).is_file() {
                out.push((path, kind));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// 退避のフォルダの候補の見分け ([`list_backups`] と [`purge_all_backups`] が同じ規則を使う、FR-213)。
enum Candidate {
    /// 退避 (DB の写しを持つ、ふつうのフォルダ)。
    Backup,
    /// 退避でない (ファイル・DB の写しの無いフォルダ・調べられないもの)。触れない。
    Other,
    /// 退避の置き場所にあるが、消してはいけない (理由つき)。
    Refused(String),
}

/// データ根と、退避に見えて消してはいけないフォルダを見分ける。
struct RootGuard {
    /// データ根 (実際のパス。調べられなければ指定のまま)。
    root: PathBuf,
    /// データ根の `backups/` (実際のパス。調べられなければ指定のまま)。
    root_backups: PathBuf,
}

impl RootGuard {
    fn new(root: &Path) -> Self {
        let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        Self {
            root: real(root),
            root_backups: real(&root.join(BACKUPS_DIR)),
        }
    }

    /// 退避の置き場所の 1 項目を見分ける。リンクはたどらない。
    fn classify(&self, path: &Path) -> Candidate {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return Candidate::Other;
        };
        if is_link(&meta) {
            return Candidate::Refused(format!("link, not deleted: {}", path.display()));
        }
        if !meta.is_dir() {
            return Candidate::Other;
        }
        if std::fs::symlink_metadata(path.join(DB_FILE)).is_err() {
            return Candidate::Other;
        }
        let refused = || Candidate::Refused(format!("data root, not deleted: {}", path.display()));
        // データ根の印 (ジャーナルのフォルダかロックのファイル) を持つフォルダは消さない。
        if path.join(crate::journal::JOURNAL_DIR).exists()
            || path.join(crate::lock::LOCK_FILE).exists()
        {
            return refused();
        }
        // データ根そのもの・その上のフォルダと、データ根の中で `backups/` の外のフォルダは消さない。
        let Ok(real) = std::fs::canonicalize(path) else {
            return Candidate::Other;
        };
        if real == self.root
            || self.root.starts_with(&real)
            || (real.starts_with(&self.root) && !real.starts_with(&self.root_backups))
        {
            return refused();
        }
        Candidate::Backup
    }
}

/// シンボリックリンクか、Windows のリパースポイント (ジャンクションなど) か。
fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        /// `FILE_ATTRIBUTE_REPARSE_POINT` (winnt.h)。
        const REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// 退避のフォルダに残った作りかけのファイルか。
///
/// 名前は、退避を作る処理が使う一時の名前と同じにする: 写しの一時名 (`evorag.partial`、
/// `backup::logical_copy_excluding` と週次の写し) と、整理の一時名 (`evorag.redb.purging` と、その写しの一時名
/// `evorag.redb.partial`)。ほかの名前には触れない。`reset` の (2) も、退避のフォルダの中で DB の写しより先に
/// 消すものの見分けに使う (03 §10.2)。
pub(crate) fn is_leftover(name: &str) -> bool {
    let purging = format!("{DB_FILE}.purging");
    [
        Path::new(DB_FILE).with_extension("partial"),
        Path::new(&purging).with_extension("partial"),
        PathBuf::from(&purging),
    ]
    .iter()
    .any(|p| p.as_os_str() == name)
}

/// 強制終了で残った作りかけの退避を消す (03 §7.3、04 §7.7 の 5)。作りかけのファイル (下の `is_leftover` の名前)
/// と、作りかけで止まった退避のフォルダ (DB の写しが無く、作りかけのファイルだけを持つもの) は、世代の数え方にも
/// 整理にも入らないまま、消した記録の本文を持ち続けうるため。利用者が置いたほかのファイルとフォルダには触れない
/// (中へ再帰しない)。移行と作り直しの前の退避は、データ根の `backups/pre-op/` だけを見る (そこにしか作らない)。
/// 退避を作る処理と同じ順序で通すこと (`Store` の退避の鍵の下で呼ぶ)。消せなかったものを返す。
pub fn sweep_leftovers(root: &Path, backups: Option<&Path>) -> Vec<String> {
    let base = backups.map_or_else(|| root.join(BACKUPS_DIR), Path::to_path_buf);
    let mut failed = Vec::new();
    let mut remove = |path: &Path, r: std::io::Result<()>| {
        if let Err(e) = r
            && e.kind() != std::io::ErrorKind::NotFound
        {
            failed.push(format!("{}: {e}", path.display()));
        }
    };
    for parent in [
        base.join(DAILY_DIR),
        base.join(WEEKLY_DIR),
        root.join(BACKUPS_DIR).join(PRE_OP_DIR),
    ] {
        let Ok(rd) = std::fs::read_dir(&parent) else {
            continue;
        };
        for e in rd.filter_map(Result::ok) {
            let dir = e.path();
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let has_db = match std::fs::metadata(dir.join(DB_FILE)) {
                Ok(_) => true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                // 調べられないフォルダには触れない。
                Err(_) => continue,
            };
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut leftovers = Vec::new();
            let mut other = false;
            for f in entries.filter_map(Result::ok) {
                let is_file = f.file_type().is_ok_and(|t| t.is_file());
                if is_file && is_leftover(&f.file_name().to_string_lossy()) {
                    leftovers.push(f.path());
                } else if !(has_db && f.file_name() == DB_FILE) {
                    other = true;
                }
            }
            for f in &leftovers {
                remove(f, std::fs::remove_file(f));
            }
            // 作りかけのファイルだけを持っていたフォルダ (DB の写しが無い) は、空にしてから消す。
            if !has_db && !other {
                remove(&dir, std::fs::remove_dir(&dir));
            }
        }
    }
    failed
}

/// すべての退避を消した結果 ([`purge_all_backups`])。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PurgedAll {
    /// 消した退避の数。
    pub removed: usize,
    /// 消せなかった退避と作りかけのファイル (理由つき)。
    pub failed: Vec<String>,
}

/// 保持しているすべての退避 (日次・週次・移行と作り直しの前の退避。`storage.backup_dir` を指定していれば、
/// そことデータ根の `backups/pre-op/` の両方) と、作りかけの退避を消す (`evorag backups purge`、03 §7.3・§10)。
///
/// 呼び手は、データ根のロック ([`DataRootLock`]) を持ってから呼ぶ (TUI など、ほかの evorag が使っていれば断る、
/// 03 §9。データ根がまだ無ければ、使っているプロセスも無い)。退避のフォルダは、DB の写しを持つものだけを消す
/// (利用者が置いたほかのフォルダには触れない)。リンク (シンボリックリンク・リパースポイント) はたどらずに残し、
/// データ根に見えるフォルダ (ジャーナルのフォルダかロックのファイルを持つ・データ根そのものかその上・データ根の中の
/// `backups/` の外) も残して、`failed` に理由を返す。消す退避が 0 個でも、作りかけの退避は消す。1 つの退避を
/// 消せなくても、残りを消してから、消せなかったものを返す。
pub fn purge_all_backups(root: &Path, backups: Option<&Path>) -> PurgedAll {
    let mut out = PurgedAll {
        failed: sweep_leftovers(root, backups),
        ..PurgedAll::default()
    };
    let guard = RootGuard::new(root);
    for (dir, _) in backup_bases(root, backups) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            continue;
        };
        for e in rd.filter_map(Result::ok) {
            let path = e.path();
            match guard.classify(&path) {
                Candidate::Backup => match std::fs::remove_dir_all(&path) {
                    Ok(()) => out.removed += 1,
                    Err(e) => out.failed.push(format!("{}: {e}", path.display())),
                },
                Candidate::Refused(why) => out.failed.push(why),
                Candidate::Other => {}
            }
        }
    }
    out
}

/// 置き換える DB から、戻した DB へ引き継ぐもの (03 §10)。
#[derive(Debug, Default)]
struct Carried {
    /// 記録の表の行 (キーと値をそのまま。チェックサムはキーと値だけで決まるので、そのまま写せる)。
    records: Vec<(Vec<u8>, Vec<u8>)>,
    compact_pending: Option<Vec<u8>>,
}

/// 置き換える DB から、`carry` が真を返す記録 (読めるもの) と `compact.pending` を読む。
fn read_carried(db: &Database, carry: &dyn Fn(&Envelope) -> bool) -> Result<Carried, StoreError> {
    let rtx = db.begin_read().map_err(crate::store::db)?;
    let mut out = Carried::default();
    let records = rtx
        .open_table(crate::store::RECORDS)
        .map_err(crate::store::db)?;
    for item in records.iter().map_err(crate::store::db)? {
        let (k, v) = item.map_err(crate::store::db)?;
        if let Ok(env) = Envelope::decode(k.value(), v.value())
            && carry(&env)
        {
            out.records.push((k.value().to_vec(), v.value().to_vec()));
        }
    }
    let m = rtx.open_table(META).map_err(crate::store::db)?;
    out.compact_pending = m
        .get(crate::meta::COMPACT_PENDING.as_bytes())
        .map_err(crate::store::db)?
        .map(|v| v.value().to_vec());
    Ok(out)
}

/// 戻す DB の写し `file` に、引き継ぐものを書く。
fn write_carried(file: &Path, carried: &Carried) -> Result<(), StoreError> {
    let db = Database::open(file).map_err(crate::store::db)?;
    let tx = db.begin_write().map_err(crate::store::db)?;
    {
        let mut records = tx
            .open_table(crate::store::RECORDS)
            .map_err(crate::store::db)?;
        for (k, v) in &carried.records {
            records
                .insert(k.as_slice(), v.as_slice())
                .map_err(crate::store::db)?;
        }
        let mut m = tx.open_table(META).map_err(crate::store::db)?;
        if let Some(v) = &carried.compact_pending {
            m.insert(crate::meta::COMPACT_PENDING.as_bytes(), v.as_slice())
                .map_err(crate::store::db)?;
        }
        // 戻した後の起動で、すべての忘れるの指示の退避の写し直しの job を作り直させる (03 §10)。
        m.insert(
            crate::meta::FORGET_RECHECK.as_bytes(),
            crate::meta::FORGET_RECHECK_SET.as_bytes(),
        )
        .map_err(crate::store::db)?;
        // 戻した DB は、ジャーナルの末尾の組をコミットしたか分からない (切り詰めずに読める行を当てる、03 §6)。
        m.insert(
            crate::meta::JOURNAL_TAIL_UNKNOWN.as_bytes(),
            b"1".as_slice(),
        )
        .map_err(crate::store::db)?;
    }
    tx.commit().map_err(crate::store::db)
}

/// 退避 `backup` (フォルダか、`evorag.redb` のファイル) から戻す (03 §10)。
///
/// 今の DB が開ければ、先に退避する (03 §7.2)。置き換える DB の、`carry` が真を返す記録 (残っている整理の job:
/// `purge_backups`・`purge_indexes`・`forget_backups`) と `meta` の `compact.pending` は、戻した DB に引き継ぐ
/// (同じ ID の記録は置き換える DB の方を採る)。`carry` は関係も副索引も持たない種類の記録だけを選ぶこと (記録の行
/// だけを写す)。戻した後に `Store::open` すると、退避の後のジャーナルの行が取り込まれる。データ根を使っている
/// プロセスがあれば断る。
///
/// # Errors
/// 退避が開けないとき、データ根を使っているプロセスがあるとき、今の DB を退避できない・引き継ぐものを読めない
/// とき (引き継げないまま戻すと、退避の整理と compact が抜けるため)、ファイルを書けないとき。
pub fn restore(
    root: &Path,
    backup: &Path,
    now_ms: i64,
    config_file: Option<&Path>,
    carry: &dyn Fn(&Envelope) -> bool,
) -> Result<Option<PathBuf>, OpenError> {
    let src = backup_db(backup);
    // 退避の写しが開けることを先に確かめる (壊れた退避で redb が panic しても落ちない、03 §8)。
    match crate::root_probe::without_panic(|| Database::open(&src).map(drop)) {
        Some(Ok(())) => {}
        Some(Err(e)) => return Err(OpenError::Unreadable(format!("{}: {e}", src.display()))),
        None => {
            return Err(OpenError::Unreadable(format!(
                "{}: {}",
                src.display(),
                crate::inspect::CRASHED
            )));
        }
    }
    let _lock = DataRootLock::acquire(root)?;
    let main = root.join(DB_FILE);
    let mut pre_op = None;
    let mut carried = Carried::default();
    if main.exists() {
        // 今の DB を退避して、引き継ぐものを読む。開けない DB と、読む途中で redb が panic した DB は、broken/ へ移して
        // 指した退避から戻す (03 §8 の「読む途中の redb の panic」)。
        let current = crate::root_probe::without_panic(|| match Database::open(&main) {
            Ok(db) => {
                let extra: Vec<&Path> = config_file.into_iter().collect();
                let fmt = String::from("current");
                let unreadable = |e: StoreError| OpenError::Unreadable(e.to_string());
                let made = backup::pre_op(&db, root, now_ms, "restore", &fmt, &extra)
                    .map_err(unreadable)?;
                let carried = read_carried(&db, carry).map_err(unreadable)?;
                Ok(Some((made, carried)))
            }
            Err(_) => Ok(None),
        });
        match current {
            Some(Ok(Some((made, c)))) => {
                pre_op = Some(made);
                carried = c;
            }
            Some(Ok(None)) | None => {
                move_broken(root, now_ms)?;
            }
            Some(Err(e)) => return Err(e),
        }
    }
    let tmp = root.join(format!("{DB_FILE}.restoring"));
    fsutil::prepare_private_file(&tmp)?;
    std::fs::copy(&src, &tmp)?;
    if let Err(e) = write_carried(&tmp, &carried) {
        let _ = std::fs::remove_file(&tmp);
        return Err(OpenError::Unreadable(e.to_string()));
    }
    fsutil::sync_file(&tmp)?;
    fsutil::rename_durable(&tmp, &main)?;
    Ok(pre_op)
}

/// キーが、消した記録の ID を含むか (ID の要素は `0x04` + 16 バイト、03 §3.3)。
pub(crate) fn mentions(key: &[u8], ids: &BTreeSet<[u8; 16]>) -> bool {
    key.windows(17).any(|w| {
        w[0] == 0x04
            && w[1..]
                .try_into()
                .is_ok_and(|id: [u8; 16]| ids.contains(&id))
    })
}

/// 削除した記録を、保持している退避から除いて写し直す (03 §7.3)。写し直した退避の数を返す。
///
/// 1 つの退避で失敗しても (開けない・読めない・写せない・入れ替えられない)、ほかの退避は写し直してから失敗を
/// 返す (呼び手は job を残して再試行する、04 §7.7 の 5)。データ根を開いているプロセスからは
/// [`crate::Store::purge_backups`] を使う (退避を作る処理と同じ順序で通し、作りかけの退避も片付けるため)。
///
/// # Errors
/// 写し直せなかった退避があるとき。
pub fn purge_backups(root: &Path, backups: Option<&Path>, ids: &[Id]) -> Result<usize, StoreError> {
    purge_backups_until(root, backups, ids, &|| false)
}

/// [`purge_backups`] を、`stop` が真を返したら次の退避に移る前に止めて行う (止めたら失敗を返す)。
///
/// # Errors
/// 写し直せなかった退避があるとき、または止めたとき。
pub fn purge_backups_until(
    root: &Path,
    backups: Option<&Path>,
    ids: &[Id],
    stop: &dyn Fn() -> bool,
) -> Result<usize, StoreError> {
    if ids.is_empty() {
        return Ok(0);
    }
    let set: BTreeSet<[u8; 16]> = ids.iter().map(|i| *i.as_bytes()).collect();
    let mut n = 0;
    let mut failed = Vec::new();
    for b in list_backups(root, backups) {
        if stop() {
            return Err(StoreError::Io(
                "the purge was stopped before it finished".into(),
            ));
        }
        let file = b.dir.join(DB_FILE);
        match purge_one(&file, &set) {
            Ok(true) => n += 1,
            Ok(false) => {}
            Err(e) => failed.push(format!("{}: {e}", file.display())),
        }
    }
    if !failed.is_empty() {
        return Err(StoreError::Io(format!(
            "backups could not be purged: {}",
            failed.join("; ")
        )));
    }
    Ok(n)
}

/// 1 つの退避から `set` の記録を除いて写し直す。写し直したら `true` (含んでいなければ `false`)。
fn purge_one(file: &Path, set: &BTreeSet<[u8; 16]>) -> Result<bool, StoreError> {
    let db = Database::open(file).map_err(crate::store::db)?;
    // 対象を含むかを、記録の表のキーで調べる。
    let hit = {
        let rtx = db.begin_read().map_err(crate::store::db)?;
        let t = rtx
            .open_table(crate::store::RECORDS)
            .map_err(crate::store::db)?;
        let mut hit = false;
        for item in t.iter().map_err(crate::store::db)? {
            let (k, _) = item.map_err(crate::store::db)?;
            if mentions(k.value(), set) {
                hit = true;
                break;
            }
        }
        hit
    };
    if !hit {
        return Ok(false);
    }
    let tmp = file.with_file_name(format!("{DB_FILE}.purging"));
    backup::logical_copy_excluding(&db, &tmp, &|k| mentions(k, set))?;
    drop(db);
    fsutil::rename_durable(&tmp, file).map_err(io)?;
    Ok(true)
}
