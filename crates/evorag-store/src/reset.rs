//! データ根を丸ごと消す (`evorag reset [--old]`、03 §10.2、FR-218)。
//!
//! 今のデータ根を消すことと、`import-v04` の後の古い根の処分 (`--old`) を、同じ手順で行う (ADR-0021 の決定 4)。
//! CLI (`evorag reset`) と、TUI の処分の操作 (07 §3 の `/forget`・`/delete`) が、どちらも [`prepare`] と
//! [`Prepared::run`] を使う。
//!
//! 1. [`prepare`]: 確かめる (何も消さない)。対象がリンク・マウントポイントでない、今の根・設定・状態のフォルダと
//!    重ならない、evorag のデータ根である (`data_root.id` が読め、`--old` では `import.source` の ID と同じ)、
//!    ロックが取れる。`--old` では、取り込みの後に古い根へ会話と操作を足していない (手順の (0)。足していれば、
//!    利用者が増えた行の数を確かめたときだけ続ける。今の根に無い会話が古い根にだけあるときも同じ)。
//!    前の `reset` が止まって残した `<名前>.deleting-<日時>` のフォルダも見つけ、続きとして消すものに入れる。
//!    消すフォルダのファイルの一覧を取り、消す直前に比べる (確認を待つ間に置かれたファイルを消さないため)。
//!    `--old` では、古い根だと積極的に示せないものは断る (03 §10.2 の「古い根の読み方」)。消しかけのフォルダは、根の
//!    ID を読める DB か消しかけの印 ([`DELETING_MARK`]) で見分ける (「消しかけの見分け」)。
//! 2. [`Prepared::run`]: (1) 対象を `<名前>.deleting-<日時>` に改名する (改名の隙の規則、
//!    [`crate::root_rename::rename_locked_root`]) と、消しかけの印を書く。(2) `storage.backup_dir` の中の、対象の根の退避を消す
//!    (1 つの退避の中は、DB の写しのほかを先に、DB の写しを最後に消す。退避の ID は書かずに読み、置き場所や退避を
//!    調べられないときは (3) に進まない。03 §10.2 の「(2) の消す順と見分け」)。
//!    (3) 改名したフォルダの中身を消し (DB を最初に、印を最後に)、フォルダを消す。(4) `--old` では、呼び手の関数で今の根の
//!    `import.old_root` を `disposed:<時刻>` にする (呼び手が DB とジャーナルに書く)。
//!
//! どこで止まっても、次の [`prepare`] が残った `*.deleting-*` を見つけて続きを消す (中身を消すだけなので、何度
//! 当てても同じ)。シンボリックリンク・リパースポイントはたどらない (リンクそのものだけを消す)。

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use evorag_types::Id;
use evorag_types::api::{OldRootAdded, OldRootHash, OldRootInside, OldRootLines};
use redb::{ReadOnlyDatabase, ReadableDatabase, ReadableTable};
use sha2::{Digest, Sha256};

use crate::backup::{self, BACKUPS_DIR, DAILY_DIR, PRE_OP_DIR, WEEKLY_DIR};
use crate::envelope::Envelope;
use crate::fsutil;
use crate::import_v04::{FileSnapshot, hex, is_os_file};
use crate::journal::{self, JOURNAL_DIR};
use crate::lock::{DataRootLock, LOCK_FILE, LockError, PID_FILE};
use crate::meta;
use crate::old_root_files::{at_path, is_stamp, unknown_entries};
use crate::restore::{BROKEN_DIR, is_leftover};
use crate::root_probe::{IdsRead, MetaRead, Repair, old_root_ids, read_meta_probed, without_panic};
use crate::root_rename::{RenameHooks, RenameRootError, Summary, rename_summarized};
use crate::store::{
    DB_FILE, FORMAT_V05, RECORDS, RESERVE_FILE, Read, Store, classify, record_key, split_record_key,
};
use crate::version::Version;

/// 消しかけのフォルダの名前の中ほど (`<名前>.deleting-<UTC の日時>`、03 §10.2 の手順の (1))。
pub const DELETING_INFIX: &str = ".deleting-";

/// 消しかけの印 (改名したフォルダの直下に作り、最後に消すファイル。中身は `{"v":1,"data_root_id":"<根の ID>"}`。
/// 03 §10.2)。名前の形だけで、消しかけとみなさないため。
pub const DELETING_MARK: &str = "evorag.deleting";

/// evorag がデータ根の直下に作りうるもの。DB の無い `*.deleting-*` のフォルダは、これと OS の作るファイル
/// ([`is_os_file`]) と `evorag.redb.` で始まる名前 (移行と compact の一時のファイル) だけから成るときに限り、
/// 消しかけとして続きを消す (利用者のフォルダを、名前が似ているだけで消さないため)。
const MADE_BY_EVORAG: [&str; 12] = [
    DB_FILE,
    JOURNAL_DIR,
    "index",
    BACKUPS_DIR,
    "broken",
    "cartridges",
    RESERVE_FILE,
    LOCK_FILE,
    PID_FILE,
    "lock.pid.tmp",
    "import-check",
    DELETING_MARK,
];

/// `import.source` (03 §3.1.1) のうち、古い根の処分に使うもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportSource {
    /// 取り込み元の古い根の `data_root.id`。
    pub data_root_id: String,
    /// 記録した、改名の後の古い根のパス (表示と、[`ImportSource::old_root`] の手がかり)。
    pub path: PathBuf,
    /// 取り込んだときの古い根の `journal.last_seq`。
    pub journal_last_seq: u64,
    /// 取り込みを始めた時刻 (UTC、ミリ秒)。これより後の時刻の行は、取り込みの後に足した行とみなす。
    pub imported_at: Option<i64>,
    /// 取り込んだときの古い根のファイルの数 ([`crate::import_v04::FileSnapshot::len`])。処分の比べには使わない
    /// (03 §10.2 の手順の (0))。
    pub files: usize,
    /// 取り込んだときの古い根のファイルの要約 ([`crate::import_v04::FileSnapshot::digest`])。処分の比べには使わない。
    pub files_sha256: String,
}

impl ImportSource {
    /// `import.source` の値 (JSON の文字列) を読む。形が合わなければ `None`。
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_str(s).ok()?;
        Some(Self {
            data_root_id: v.get("data_root_id")?.as_str()?.to_owned(),
            path: PathBuf::from(v.get("path")?.as_str()?),
            journal_last_seq: v.get("journal_last_seq")?.as_u64()?,
            imported_at: v.get("imported_at").and_then(serde_json::Value::as_i64),
            files: usize::try_from(v.get("files")?.as_u64()?).ok()?,
            files_sha256: v.get("files_sha256")?.as_str()?.to_owned(),
        })
    }

    /// 古い根の今の場所。`import-v04` の続きの手順と同じく、今の根 `current_root` の親のフォルダと、記録した
    /// パスの名前から求める (ドライブの文字やマウントの先が変わっても見つかるように、03 §12.4 の「入れ替え」)。
    /// 名前が `<今の根の名前>-v0.4-` で始まらない、またはそこに無くて記録したパスにあれば、記録したパスを使う。
    #[must_use]
    pub fn old_root(&self, current_root: &Path) -> PathBuf {
        let derived = (|| {
            let current = std::path::absolute(current_root).ok()?;
            let own = current.file_name()?.to_str()?;
            let name = self.path.file_name()?.to_str()?;
            name.starts_with(&format!("{own}-v0.4-"))
                .then(|| current.parent().map(|p| p.join(name)))
                .flatten()
        })();
        match derived {
            Some(d) if exists(&d) || !exists(&self.path) => d,
            _ => self.path.clone(),
        }
    }
}

/// 記録の (種類, ID) の集まり。
pub type RecordIds = BTreeSet<(String, Id)>;

/// 今の根に、会話の記録 (種類, ID) のどれか 1 つでもあるかを答える関数 (読めなければ偽)。DB の無い・壊れている古い根を、
/// ジャーナルの会話の ID で見分けるのに使う (03 §10.2 の「古い根の読み方」)。要るときだけ呼ぶ。
#[derive(Clone, Copy)]
pub struct HasAnyRecord<'a>(pub &'a dyn Fn(&RecordIds) -> bool);

impl std::fmt::Debug for HasAnyRecord<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HasAnyRecord(..)")
    }
}

/// 会話と操作の記録 (種類, ID) のうち、今の根の DB で読めないものを答える関数 (読めなければ誤り。無いとはみなさない)。古い根にだけ
/// ある会話を見つけるのに使う (03 §10.2)。
#[derive(Clone, Copy)]
pub struct LackedRecords<'a>(pub &'a dyn Fn(&RecordIds) -> io::Result<RecordIds>);

impl std::fmt::Debug for LackedRecords<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LackedRecords(..)")
    }
}

/// `import.report` の値の `excluded` (取り込みで除いた記録) の (種類, ID)。読めないものは入れない (古い根にだけある会話として
/// 数える側に倒れる)。
#[must_use]
pub fn excluded_records(report: &str) -> RecordIds {
    let v: serde_json::Value = serde_json::from_str(report).unwrap_or_default();
    let excluded = v.get("excluded").and_then(|a| a.as_array());
    excluded
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let kind = e.get("kind")?.as_str()?;
            Some((kind.to_owned(), e.get("id")?.as_str()?.parse().ok()?))
        })
        .collect()
}

/// 消す対象。
#[derive(Debug, Clone, Copy)]
pub enum Target<'a> {
    /// 今のデータ根 (`evorag reset`)。
    Current(&'a Path),
    /// `import-v04` の後の古い根 (`evorag reset --old`)。`current_root` は今の根 (取り込みで作った根)、`source`
    /// は今の根の `import.source`。呼び手は今の根のロックを持っていること。
    Old {
        current_root: &'a Path,
        source: &'a ImportSource,
        /// 今の根の記録。
        current_has: HasAnyRecord<'a>,
        /// 今の根に無い会話と操作の記録。
        current_lacks: LackedRecords<'a>,
        /// 取り込みで除いた記録 ([`excluded_records`])。
        excluded: &'a RecordIds,
        /// 取り込みの後に古い根へ足した記録 (と、古い根にだけある会話) を消すことを、利用者が確かめた様子。`None` なら、
        /// あれば断る ([`ResetError::OldRootChanged`])。調べ直したものがこれと違うときも断る (確かめた後に増えた・変わった
        /// 行を、黙って消さないため。03 §10.2 の手順の (0))。
        discard_added: Option<OldRootAdded>,
    },
}

/// [`prepare`] に渡すもの。
#[derive(Debug, Clone, Copy)]
pub struct ResetOptions<'a> {
    pub target: Target<'a>,
    /// 設定 `storage.backup_dir` (無ければ `None`。退避はデータ根の中だけ)。
    pub backup_dir: Option<&'a Path>,
    /// 消してはいけない場所 (設定のファイル・状態のフォルダなど)。対象がこれらと同じか、その祖先なら断る。
    pub keep: &'a [&'a Path],
    /// 今の時刻 (UTC、ミリ秒)。改名の先の名前と `disposed:<時刻>` に使う。
    pub now_ms: i64,
}

/// [`prepare`] と [`Prepared::run`] が断った・止まった理由。
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ResetError {
    /// 対象が evorag のデータ根でない (`evorag.redb` が無い・`meta` の `data_root.id` を読めない)。何も変えていない。
    #[error("{} is not an evorag data root", path.display())]
    NotDataRoot { path: PathBuf },
    /// 古い根の `data_root.id` が `import.source` と違う。何も変えていない。
    #[error("{} is not the data root that was imported", path.display())]
    IdMismatch { path: PathBuf },
    /// 対象の DB をほかが開いている・権限が無い (短く試し直した後)。壊れたとはみなさない。何も変えていない。
    #[error("the database of {} is in use or cannot be accessed", path.display())]
    DbInUse { path: PathBuf },
    /// DB を読むための写しを作れない・写しが壊れているとは言い切れない (一時のフォルダに空きが無いなど)。壊れたとは
    /// みなさない。何も変えていない。
    #[error("the database of {} could not be copied to read it: {reason}", path.display())]
    DbNotCopied { path: PathBuf, reason: String },
    /// 今の根の DB を読む redb が panic した (壊れている)。ほかの手がかりで確かめる道が無い。何も変えていない。
    #[error("the database of {} could not be read", path.display())]
    DbUnreadable { path: PathBuf },
    /// 古い根の中に、v0.4 までの evorag の作らないもの (`names`) がある。一緒に消さないために断る。何も変えていない。
    #[error("{} holds {} item(s) that evorag did not make ({})", path.display(), names.len(), shown_names(names))]
    OldRootForeign { path: PathBuf, names: Vec<String> },
    /// DB が無いか壊れていて、古い根だと示す手がかり (中の退避か `broken/` の ID・ジャーナルの会話の ID) も無い。何も
    /// 変えていない。
    #[error("{} has no readable database and nothing shows that it is the imported data root", path.display())]
    OldRootUnconfirmed { path: PathBuf },
    /// 確かめた後に、消すフォルダのファイルが足された・変わった (`names`)。何も変えていない。
    #[error("files in {} changed after they were checked ({})", path.display(), shown_names(names))]
    ChangedAfterCheck { path: PathBuf, names: Vec<String> },
    /// 対象が `other` と同じか、その祖先か子孫 (`--old` の今の根、設定・状態のフォルダ)。何も変えていない。
    #[error("{} overlaps {}", path.display(), other.display())]
    Overlaps { path: PathBuf, other: PathBuf },
    /// 対象がリンク (シンボリックリンク・ジャンクション)。たどらずに断る。何も変えていない。
    /// `to` は、読めたときのリンクの先。
    #[error("{} is a link", path.display())]
    Link { path: PathBuf, to: Option<PathBuf> },
    /// 対象がマウントポイント (Unix で、親のフォルダとファイルシステムが違う。改名できない)。何も変えていない。
    #[error("{} is a mount point", path.display())]
    MountPoint { path: PathBuf },
    /// 取り込みの後に、古い根へ記録 (会話・操作・設定など) を足した (v0.4 で使った、手順の (0)) か、今の根に無い会話が
    /// 古い根にだけある (03 §10.2 の「古い根にだけある会話」)。利用者がこれを確かめていない ([`Target::Old`] の
    /// `discard_added` が違う) ので、何も変えていない。`unreadable_backups` は、処分しても消さない、
    /// 写しを修復しても読めない外の退避 (確認の画面に示す)。
    #[error("{} holds records that are not in the current data root", path.display())]
    OldRootChanged {
        path: PathBuf,
        added: OldRootAdded,
        unreadable_backups: Vec<PathBuf>,
    },
    /// 今の根の取り込みが途中 (同じ親に `<名前>.v05-import` がある)。`import-v04` で続けるか片付けるまで消さない
    /// (03 §12.4 の (h))。何も変えていない。
    #[error("an import-v04 of {} is unfinished ({} exists)", path.display(), new_root.display())]
    ImportPending { path: PathBuf, new_root: PathBuf },
    /// 古い根の親のフォルダが無い (ドライブが外れているなど)。古い根が無いとはみなさない。何も変えていない。
    #[error("the folder of the old data root {} is not there", path.display())]
    OldRootParentMissing { path: PathBuf },
    /// 対象の中に `storage.backup_dir` があり、ほかの根の退避か ID の分からない退避 (`backup`) を含む。`backup` が
    /// `None` なら、古い根の中の `backups` のほかの場所にある (中身に依らず断る)。何も変えていない。
    #[error("{} holds the backup folder {}", path.display(), dir.display())]
    BackupDirInside {
        path: PathBuf,
        dir: PathBuf,
        backup: Option<PathBuf>,
    },
    /// `*.deleting-*` のフォルダがあるが、消しかけの根に見えない (evorag の作らないものがある・別の根のもの・
    /// DB を読めない)。触れていない。
    #[error("{} does not look like a data root left by a reset", path.display())]
    UnknownLeftover { path: PathBuf },
    /// ほかの evorag がロックを持っている (分かれば PID)。何も変えていない。
    #[error("{} is in use by another evorag process", path.display())]
    Locked { path: PathBuf, pid: Option<u32> },
    /// ロックを取れない (ロックのファイルの I/O の失敗)。
    #[error("failed to lock {}: {error}", path.display())]
    Lock {
        path: PathBuf,
        #[source]
        error: LockError,
    },
    /// (1) の改名ができなかった。根は元の名前のまま ([`RenameRootError::NotUndone`] なら残った場所)。
    #[error(transparent)]
    Rename(#[from] RenameRootError),
    /// 古い根を消し終えたが、(4) の `import.old_root` を書けなかった。もう一度行えば、書くところから続く。
    #[error("the old data root was deleted, but it could not be recorded: {0}")]
    Mark(String),
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
}

/// 名前を並べて示す数の上限。
const SHOWN_NAMES: usize = 10;

/// 示す名前 (始めの 10 個。残りがあれば `...` を添える)。
#[must_use]
pub fn shown_names(names: &[String]) -> String {
    let mut s = names[..names.len().min(SHOWN_NAMES)].join(", ");
    if names.len() > SHOWN_NAMES {
        s.push_str(", ...");
    }
    s
}

/// 古い根を処分できないときに示す「次にすること」の種類 (03 §10.2)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextStep {
    /// ほかのプログラムを閉じ、読み書きできることを確かめてやり直す。
    Retry,
    /// 一時のフォルダに空きを作ってやり直す。
    MakeRoomForCopy,
    /// evorag の作らないものを、古い根の外へ移してやり直す。
    MoveFilesOut,
    /// v0.4 で開いても変わらない (別の根・マウントポイント・消しかけに見えないフォルダ)。中身を確かめて、手で消すか
    /// 移す。
    ByHand,
    /// DB が無いか壊れている。v0.4 で開かず、残すならフォルダごと写す。
    NoDatabase,
    /// リンク。先のフォルダをその場所へ移すか、先を手で消してからリンクを消す。
    Link,
    /// 中にある退避の置き場所の中身を外へ移してから、設定を直す。
    MoveBackupDir,
    /// 重なるもの (設定・状態のフォルダ・今の根) があるので、手で消さない。
    Overlap,
    /// 確かめた後に変わった。確かめ直す。
    CheckAgain,
}

impl NextStep {
    /// 手で消して続けることを示してよい種類か (やり直しのときに起きることを添える)。
    #[must_use]
    pub fn deletes_by_hand(self) -> bool {
        match self {
            Self::Retry
            | Self::MakeRoomForCopy
            | Self::MoveFilesOut
            | Self::ByHand
            | Self::NoDatabase
            | Self::Link => true,
            Self::MoveBackupDir | Self::Overlap | Self::CheckAgain => false,
        }
    }
}

impl ResetError {
    /// CLI の終了コード (03 §10.2): ロックの理由 (改名の隙にほかのプロセスが開いたときを含む) は 2、ほかは 1。
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Locked { .. } | Self::Lock { .. } | Self::DbInUse { .. } => 2,
            Self::Rename(r) if r.is_lock() => 2,
            _ => 1,
        }
    }

    /// 古い根を処分できない理由が根の側にあるとき、示す「次にすること」(03 §10.2)。ほかの理由なら `None`。
    #[must_use]
    pub fn next_step(&self) -> Option<NextStep> {
        Some(match self {
            Self::NotDataRoot { .. }
            | Self::DbInUse { .. }
            | Self::Lock { .. }
            | Self::Io(_)
            | Self::Rename(RenameRootError::Summary(_) | RenameRootError::Rename(_)) => {
                NextStep::Retry
            }
            Self::DbNotCopied { .. } => NextStep::MakeRoomForCopy,
            Self::OldRootForeign { .. } => NextStep::MoveFilesOut,
            Self::IdMismatch { .. } | Self::MountPoint { .. } | Self::UnknownLeftover { .. } => {
                NextStep::ByHand
            }
            Self::OldRootUnconfirmed { .. } => NextStep::NoDatabase,
            Self::Link { .. } => NextStep::Link,
            Self::BackupDirInside { .. } => NextStep::MoveBackupDir,
            Self::Overlaps { .. } => NextStep::Overlap,
            Self::ChangedAfterCheck { .. } => NextStep::CheckAgain,
            _ => return None,
        })
    }

    /// 「次にすること」で、手で消す・移すと示すフォルダ: 断った理由が古い根の隣の消しかけ (かその中) ならその消しかけ、
    /// ほかは古い根 `old_root`。
    #[must_use]
    pub fn next_step_folder(&self, old_root: &Path) -> PathBuf {
        let at = match self {
            Self::NotDataRoot { path }
            | Self::IdMismatch { path }
            | Self::DbInUse { path }
            | Self::DbNotCopied { path, .. }
            | Self::OldRootForeign { path, .. }
            | Self::OldRootUnconfirmed { path }
            | Self::UnknownLeftover { path }
            | Self::Overlaps { path, .. }
            | Self::Lock { path, .. } => path,
            _ => return old_root.to_path_buf(),
        };
        deleting_leftovers_of(old_root)
            .unwrap_or_default()
            .into_iter()
            .find(|l| at.starts_with(l))
            .unwrap_or_else(|| old_root.to_path_buf())
    }

    /// [`ResetError::next_step_folder`] を手で消した後も残る、古い根と消しかけのフォルダ。空なら、やり直しは古い根が
    /// 見つからないものとして続く。
    #[must_use]
    pub fn rest_after_next_step(&self, old_root: &Path) -> Vec<PathBuf> {
        let gone = self.next_step_folder(old_root);
        std::iter::once(old_root.to_path_buf())
            .filter(|p| presence(p).unwrap_or(true))
            .chain(deleting_leftovers_of(old_root).unwrap_or_default())
            .filter(|p| *p != gone)
            .collect()
    }
}

/// [`Prepared::run`] の (4) で、呼び手が今の根の `import.old_root` を書けなかった理由。
pub type MarkError = Box<dyn std::error::Error + Send + Sync>;

/// [`Prepared::run`] の (4) を行う呼び手の関数 (`disposed:<時刻>` を受け取り、今の根に書く)。
pub type MarkFn<'a> = dyn FnMut(&str) -> Result<(), MarkError> + 'a;

/// 消しかけのフォルダ (前の `reset` が止まって残した `*.deleting-*`)。
#[derive(Debug)]
struct Leftover {
    path: PathBuf,
    /// ロックのファイルがあれば、そのロック。
    lock: Option<DataRootLock>,
    /// DB か印の `data_root.id` (その根の外の退避を消すため)。空のフォルダでは `None`。
    id: Option<String>,
    /// 確かめたときのフォルダ ([`Ident`])。
    ident: Ident,
    /// 確かめたときのファイルの一覧。
    listing: FileSnapshot,
    /// 古い根の消しかけの、足した記録と中の DB を調べるのに使うもの。
    old: Option<OldDb>,
}

/// 確かめたときのフォルダの見分け (Unix はデバイスと i-node)。消す直前に、リンクに差し替えられていないことを
/// 確かめ直す (03 §10.2 の細目)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ident(Option<(u64, u64)>);

impl Ident {
    fn of(m: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self(Some((m.dev(), m.ino())))
        }
        #[cfg(not(unix))]
        {
            let _ = m;
            Self(None)
        }
    }

    /// `path` が、リンクでないフォルダで、確かめたときと同じもの (Unix) か。
    fn still(self, path: &Path) -> io::Result<()> {
        let m = std::fs::symlink_metadata(path)?;
        if fsutil::is_link_or_reparse_point(&m)
            || !m.is_dir()
            || (self.0.is_some() && Ident::of(&m) != self)
        {
            return Err(io::Error::other(
                "the folder was replaced after it was checked; it was not deleted",
            ));
        }
        Ok(())
    }
}

/// 消しかけのフォルダがどの根のものか ([`deleting_leftovers`])。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LeftoverOf {
    /// 今の根の消しかけ (`<名前>.deleting-<日時>`)。続きは `evorag reset` (今の根も一緒に消える)。
    Current,
    /// 古い根の消しかけ (`<名前>-v0.4-<日時>.deleting-<日時>`)。続きは `evorag reset --old`。
    Old,
}

/// 試験だけ: (2) で外の退避を 1 つ消す途中に、その退避のフォルダを渡して呼ぶ関数 ([`RunHooks`])。誤りを返すと、
/// その退避を消せなかったとする。
#[doc(hidden)]
pub type BackupHook<'a> = dyn FnMut(&Path) -> io::Result<()> + 'a;

/// 試験だけ: [`Prepared::run_with`] の途中の動きを作る関数。
#[doc(hidden)]
#[derive(Default)]
pub struct RunHooks<'a> {
    /// (2) で、外の退避の 1 つに触れる前に呼ぶ。
    pub before_backup: Option<&'a mut BackupHook<'a>>,
    /// (2) で、退避のフォルダの DB の写しのほか (作りかけのファイルと OS の作るファイル) を消した後・DB の写しを
    /// 消す前に呼ぶ。
    pub before_backup_db: Option<&'a mut BackupHook<'a>>,
    /// (2) で、退避の DB の写しを消した後・フォルダを消す前に呼ぶ。
    pub after_backup_db: Option<&'a mut dyn FnMut(&Path)>,
    /// (3) でフォルダを確かめ直す直前に、そのフォルダを渡して呼ぶ。
    pub before_remove: Option<&'a mut dyn FnMut(&Path)>,
}

/// 確かめ終えた、消すもの ([`prepare`])。対象と消しかけのフォルダのロックを持つ。落とすと何も消さずに放す。
#[derive(Debug)]
pub struct Prepared {
    /// `--old` なら、取り込み元の根の ID。
    old: Option<String>,
    /// `pre-op` の退避が持つ設定の写しの名前 ([`unknown_entries`])。
    configs: Vec<String>,
    target: PathBuf,
    /// 対象があれば、そのロックと `data_root.id`。
    found: Option<Found>,
    leftovers: Vec<Leftover>,
    backup_dir: Option<PathBuf>,
    /// (2) で見る外の置き場所 (`storage.backup_dir` と、対象と消しかけの `backups.dirs` のうち対象の外のもの、
    /// 03 §7.1 の「前の置き場所」)。
    places: Vec<PathBuf>,
    /// 外の退避を消さない場所 (今の根・設定・状態のフォルダ)。
    protect: Vec<PathBuf>,
    /// 確かめたときの、対象の根の外の退避 (これだけを消す)。
    outside: Vec<OwnBackup>,
    inside: usize,
    inside_dbs: OldRootInside,
    /// 確かめたときの、写しを修復しても読めない外の退避。
    unreadable: Vec<PathBuf>,
    /// 古い根と消しかけの DB の会話の記録と、そのうち今の根に無かったもの (利用者が数を確かめた)。
    conversation: OldConversation,
    now_ms: i64,
    /// 残った一時の写しを探す置き場所 (`None` なら OS の一時のフォルダ、03 §2.3)。
    temp_copies: Option<PathBuf>,
}

impl Prepared {
    /// 試験だけ: 残った一時の写し (03 §2.3) を、OS の一時のフォルダの代わりに `base` で探す。
    #[doc(hidden)]
    #[must_use]
    pub fn temp_copies_in(mut self, base: &Path) -> Self {
        self.temp_copies = Some(base.to_path_buf());
        self
    }

    /// 消す対象 (今の根か、古い根の今の場所)。[`Prepared::target_exists`] が偽なら、もう無い。
    #[must_use]
    pub fn target(&self) -> &Path {
        &self.target
    }

    /// 対象のフォルダがある (偽なら、消しかけのフォルダの続きと外の退避だけを消す)。
    #[must_use]
    pub fn target_exists(&self) -> bool {
        self.found.is_some()
    }

    /// 対象も消しかけも見つからない (中身の無い消しかけは、根の ID が分からないので数えない)。
    #[must_use]
    pub fn nothing_found(&self) -> bool {
        self.found.is_none() && self.leftovers.iter().all(|l| l.id.is_none())
    }

    /// 続きを消す、前の `reset` の消しかけのフォルダ。
    pub fn leftovers(&self) -> impl Iterator<Item = &Path> {
        self.leftovers.iter().map(|l| l.path.as_path())
    }

    /// 読んだ対象の `meta` (正しく閉じていなければ写しから読んだもの)。対象が無い・DB を読めない古い根では `None`。
    #[must_use]
    pub fn target_meta(&self) -> Option<&BTreeMap<String, String>> {
        self.found
            .as_ref()
            .map(|f| &f.meta)
            .filter(|m| !m.is_empty())
    }

    /// 対象の DB が正しく閉じていない (写しを修復して読んだ)。
    #[must_use]
    pub fn target_unclean(&self) -> bool {
        self.found.as_ref().is_some_and(|f| f.unclean)
    }

    /// 対象のフォルダの中の退避 (日次・週次・移行と作り直しの前) の数。
    #[must_use]
    pub fn inside_backups(&self) -> usize {
        self.inside
    }

    /// `storage.backup_dir` の中の、対象の根の退避の数 (退避の `meta` の `data_root.id` が合うもの)。
    #[must_use]
    pub fn outside_backups(&self) -> usize {
        self.outside.len()
    }

    /// [`Prepared::outside_backups`] のパス。
    pub fn outside_backup_paths(&self) -> impl Iterator<Item = &Path> {
        self.outside.iter().map(|b| b.path.as_path())
    }

    /// `--old` の、古い根と消しかけの中の DB (退避と `broken/`) の数。どの根のものでも一緒に消える (03 §10.2 の「中の
    /// 退避」)。
    #[must_use]
    pub fn inside_dbs(&self) -> OldRootInside {
        self.inside_dbs
    }

    /// 消すもの (対象と消しかけのファイルの一覧、消す外の退避) をまとめたハッシュ。画面に示したものと、処分の直前に
    /// 調べたものが同じかを比べる (03 §10.2 の「確かめた後の変化」)。
    #[must_use]
    pub fn seen(&self) -> OldRootHash {
        let mut h = Sha256::new();
        let mut add = |tag: &str, path: &Path, rest: &str| {
            for s in [tag, &path.to_string_lossy(), rest] {
                h.update((s.len() as u64).to_be_bytes());
                h.update(s.as_bytes());
            }
        };
        if let Some(f) = &self.found {
            add("root", &self.target, &f.listing.digest());
        }
        for l in &self.leftovers {
            add("leftover", &l.path, &l.listing.digest());
        }
        for b in &self.outside {
            add("backup", &b.path, &format!("{} {:?}", b.size, b.modified));
        }
        OldRootHash::new(hex(&h.finalize()))
    }

    /// 設定 `storage.backup_dir`。
    #[must_use]
    pub fn backup_dir(&self) -> Option<&Path> {
        self.backup_dir.as_deref()
    }

    /// `storage.backup_dir` の中の、写しを修復しても読めない (壊れた) 退避。どの根の退避か分からないので消さない
    /// (確認に、パスと件数を示す。03 §10.2 の「(2) の消す順と見分け」)。
    #[must_use]
    pub fn unreadable_backups(&self) -> &[PathBuf] {
        &self.unreadable
    }

    /// 今の根を開いた後に、古い根の会話の記録が、確かめたとき (利用者が数を確かめた) より今の根から失われていないかを
    /// 調べ直す (開くとジャーナルを取り込むため。03 §10.2 の「古い根にだけある会話」)。
    ///
    /// # Errors
    /// 今の根を読めないとき、失われていたとき ([`ResetError::OldRootChanged`])。どちらも何も変えていない。
    pub fn recheck_current(&self, current: &Store) -> Result<(), ResetError> {
        let known = &self.conversation;
        let lacks = |wanted: &RecordIds| lacked_in_store(current, wanted);
        let mut lost = only_in_old(&known.copied, current.data_root(), LackedRecords(&lacks))?;
        lost.retain(|id| !known.only_here.contains(id));
        if lost.is_empty() {
            return Ok(());
        }
        Err(ResetError::OldRootChanged {
            path: self.target.clone(),
            added: OldRootAdded {
                lines: OldRootLines::Count(0),
                last_seq: 0,
                unfinished: false,
                only_here: count(known.only_here.len() + lost.len()),
            },
            unreadable_backups: self.unreadable.clone(),
        })
    }

    /// 消す (03 §10.2 の手順の (1)〜(4))。`--old` では、消し残しが無いときだけ、最後に `mark` に
    /// `disposed:<時刻>` を渡して呼ぶ (呼び手が今の根の `import.old_root` に、DB とジャーナルの両方で書く)。
    ///
    /// # Errors
    /// 確かめた後にファイルが足された・変わった・無かった古い根か消しかけが現れた ([`ResetError::ChangedAfterCheck`]。
    /// 何も変えない)、(1) の改名ができない
    /// ([`ResetError::Rename`]。ロックの理由なら終了コード 2)、`mark` が失敗した
    /// ([`ResetError::Mark`])。消せないファイルが残ったときは失敗にせず、[`Done::left`] に示す。(2) で外の退避が
    /// 残ったとき・置き場所や退避の ID を調べられないときは (3) を行わず、改名したフォルダを DB ごと残す (次の
    /// `reset` が根の ID を読んで続ける)。写しを修復しても読めない退避は、消さずに [`Done::unreadable`] に示し、
    /// (3) は止めない。
    pub fn run(self, mark: &mut MarkFn<'_>) -> Result<Done, ResetError> {
        self.run_with(mark, RunHooks::default())
    }

    /// [`Prepared::run`] の本体。試験が [`RunHooks`] で途中の動きを作る。
    #[doc(hidden)]
    pub fn run_with(
        self,
        mark: &mut MarkFn<'_>,
        mut hooks: RunHooks<'_>,
    ) -> Result<Done, ResetError> {
        // 異常終了で OS の一時のフォルダに残った、データ根の写しを消す (03 §2.3。消せなくても止めない)。
        match &self.temp_copies {
            Some(base) => crate::temp_copy::remove_leftovers_in(base),
            None => crate::temp_copy::remove_leftovers(),
        };
        self.refuse_changes()?;
        let Self {
            old,
            configs,
            target,
            found,
            leftovers,
            places,
            protect,
            outside,
            now_ms,
            ..
        } = self;
        let foreign_names = old.as_ref().map(|_| configs.as_slice());
        let mut out = Done::default();
        let mut ids = BTreeSet::new();
        let mut folders: Vec<(PathBuf, Option<DataRootLock>, Ident, FileSnapshot)> = Vec::new();
        if let Some(Found {
            lock,
            id,
            ident,
            listing,
            summary,
            ..
        }) = found
        {
            ids.insert(id.clone());
            let to = deleting_path(&target, now_ms)?;
            let done = rename_summarized(lock, &target, &to, summary, RenameHooks::default())?;
            if done.sync_error.is_some() {
                // パスは利用者の名前を含みうるので、ログには出さない (NFR-502)。
                tracing::warn!(
                    "a data root was renamed, but its parent folder could not be flushed"
                );
            }
            if let Err(e) = write_mark(&to, &id) {
                out.left.push(left_without_mark(&to, &e));
            }
            folders.push((to, Some(done.lock), ident, listing));
        }
        if let Some(id) = &old {
            // 古い根がもう無くても (消し終えた後に (4) を書けなかったときなど)、外の退避は消す。
            ids.insert(id.clone());
        }
        for l in leftovers {
            if let Some(id) = &l.id
                && let Err(e) = write_mark(&l.path, id)
            {
                out.left.push(left_without_mark(&l.path, &e));
            }
            ids.extend(l.id);
            folders.push((l.path, l.lock, l.ident, l.listing));
        }
        if !out.left.is_empty() {
            // 印を書けなければ、DB と退避に触れない (次の `reset` が根の ID を DB で読めるように)。
            return Ok(out);
        }
        if !places.is_empty() {
            let scan = scan_places(&places, &ids, &protect);
            out.left.extend(scan.blocked);
            out.unreadable = scan.unreadable;
            // 確かめた後に足された・変わった退避は示していないので、1 つも消さずに確かめ直させる。
            out.left
                .extend(scan.own.iter().filter(|b| !outside.contains(b)).map(|b| {
                format!(
                    "{}: the backup was added or changed after the check, so no backup was deleted",
                    b.path.display()
                )
            }));
            if !out.left.is_empty() {
                return Ok(out);
            }
            for b in scan.own {
                match remove_backup(&b.path, &mut hooks) {
                    Ok(()) => out.backups_removed += 1,
                    Err(e) => out.left.push(format!("{}: {e}", b.path.display())),
                }
            }
            for d in scan.empty {
                // 中身のあるフォルダは消えない (`remove_dir`)。消せなくても失うものは無い。
                let _ = std::fs::remove_dir(&d);
            }
        }
        if !out.left.is_empty() {
            // 外の退避が残った・調べられない: フォルダを DB ごと残す (次の `reset` が根の ID を読んで、(2) から
            // やり直す)。
            return Ok(out);
        }
        for (dir, lock, ident, listing) in folders {
            if let Some(f) = hooks.before_remove.as_mut() {
                f(&dir);
            }
            let checked = ident.still(&dir).and_then(|()| {
                let names = changed_files(&dir, &listing, foreign_names)?;
                if names.is_empty() {
                    return Ok(());
                }
                Err(io::Error::other(format!(
                    "files changed after they were checked, so the folder was not deleted ({})",
                    shown_names(&names)
                )))
            });
            match checked.and_then(|()| remove_folder(lock, &dir)) {
                Ok(()) => out.removed.push(dir),
                Err(e) => out.left.push(format!("{}: {e}", dir.display())),
            }
        }
        if old.is_some() && out.left.is_empty() {
            // 退避はもう消したので、「何も消していない」とは示さない。
            let back = appeared(&target, &BTreeSet::new())?;
            out.left.extend(back.map(|p| {
                format!(
                    "{}: it appeared while the old data root was being deleted, so the disposal was not recorded",
                    p.display()
                )
            }));
        }
        if old.is_some() && out.left.is_empty() {
            let value = format!("{}{now_ms}", meta::IMPORT_OLD_ROOT_DISPOSED);
            mark(&value).map_err(|e| ResetError::Mark(e.to_string()))?;
            out.disposed = Some(value);
        }
        Ok(out)
    }

    /// 確かめた後 (確認を待つ間) に、消すフォルダが変わった・差し替わった・消えた、無かった対象か消しかけが現れたなら、
    /// 断る (03 §10.2 の「確かめた後の変化」・「古い根が無いとき」)。
    fn refuse_changes(&self) -> Result<(), ResetError> {
        let changed = |path: &Path, names| ResetError::ChangedAfterCheck {
            path: path.to_path_buf(),
            names,
        };
        // フォルダそのものが変わったときは、親のフォルダの中の名前で示す。
        let whole = |p: &Path| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            changed(p.parent().unwrap_or(p), vec![name.into_owned()])
        };
        let known: BTreeSet<&Path> = self
            .found
            .iter()
            .map(|_| self.target.as_path())
            .chain(self.leftovers())
            .collect();
        if let Some(p) = appeared(&self.target, &known)? {
            return Err(whole(&p));
        }
        let configs = self.old.as_ref().map(|_| self.configs.as_slice());
        for (dir, ident, listing) in self
            .found
            .iter()
            .map(|f| (&self.target, f.ident, &f.listing))
            .chain(
                self.leftovers
                    .iter()
                    .map(|l| (&l.path, l.ident, &l.listing)),
            )
        {
            if ident.still(dir).is_err() {
                return Err(whole(dir));
            }
            let names = changed_files(dir, listing, configs)?;
            if !names.is_empty() {
                return Err(changed(dir, names));
            }
        }
        Ok(())
    }
}

/// 対象 `target` と隣の消しかけのうち、確かめたときに無かった (`known` に無い) もの。
fn appeared(target: &Path, known: &BTreeSet<&Path>) -> io::Result<Option<PathBuf>> {
    let found = presence(target)?.then(|| target.to_path_buf());
    Ok(found
        .into_iter()
        .chain(deleting_leftovers_of(target)?)
        .find(|p| !known.contains(p.as_path())))
}

fn left_without_mark(dir: &Path, e: &io::Error) -> String {
    format!(
        "{}: the mark of the deletion could not be written, so nothing in it was deleted: {e}",
        dir.display()
    )
}

/// [`Prepared::run`] の結果。
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct Done {
    /// 消したフォルダ (改名の後の名前)。
    pub removed: Vec<PathBuf>,
    /// 消した、`storage.backup_dir` の中の退避の数。
    pub backups_removed: usize,
    /// 消せなかったもの (パスと理由)。空でなければ、次の `reset` が続きを消す (終了コード 1)。
    pub left: Vec<String>,
    /// `storage.backup_dir` の中の、写しを修復しても読めない (壊れた) 退避。どの根の退避か分からないので消して
    /// いない (消し残しには数えない)。
    pub unreadable: Vec<PathBuf>,
    /// `--old` で、今の根の `import.old_root` に書いた値 (`disposed:<時刻>`)。
    pub disposed: Option<String>,
}

/// 消す前に確かめる (03 §10.2 の「確かめること」と手順の (0))。何も消さない。書くのは、対象のロックのファイル
/// (`lock`・`lock.pid`) だけ (DB の無いフォルダには、ロックのファイルも作らない)。
///
/// 今のデータ根 ([`Target::Current`]) が無くても、前の `reset` の消しかけのフォルダがあれば、その続きを消す
/// ものとして返す。古い根 ([`Target::Old`]) も消しかけのフォルダも無ければ、外の退避を消して処分を記録する
/// だけのものとして返す (消し終えた後に (4) を書けなかったときの続き)。
///
/// # Errors
/// [`ResetError`] の通り (どれも何も変えていない)。
pub fn prepare(opts: &ResetOptions<'_>) -> Result<Prepared, ResetError> {
    let (target, old, current) = match opts.target {
        Target::Current(root) => (std::path::absolute(root)?, None, None),
        Target::Old {
            current_root,
            source,
            ..
        } => (
            std::path::absolute(source.old_root(current_root))?,
            Some(source.data_root_id.clone()),
            Some(real(current_root)),
        ),
    };
    let mut configs = vec!["config.toml".to_owned()];
    configs.extend(
        opts.keep
            .iter()
            .filter_map(|p| p.file_name()?.to_str())
            .filter(|n| n.ends_with(".toml"))
            .map(str::to_owned),
    );
    // 今の根の取り込みが途中なら消さない (今の根を消すと起動が止まり、会話の写しが `.v05-import` に残る)。
    if old.is_none()
        && let Some(new_root) = crate::import_v04::import_dir(&target)
        && presence(&new_root)?
    {
        return Err(ResetError::ImportPending {
            path: target,
            new_root,
        });
    }
    let keep: Vec<PathBuf> = opts.keep.iter().map(|p| real(p)).collect();
    let mut protect = keep.clone();
    protect.extend(current.clone());
    let evidence = match opts.target {
        Target::Current(_) => None,
        Target::Old {
            source,
            current_has,
            ..
        } => Some(Evidence {
            source,
            current_has,
            configs: &configs,
            backup_dir: opts.backup_dir,
        }),
    };
    let found = if presence(&target)? {
        let found = check_target(&target, evidence, current.as_deref(), &keep)?;
        if let Some(dir) = opts.backup_dir {
            refuse_foreign_backups_inside(&target, dir, &found.id)?;
        }
        Some(found)
    } else {
        // 古い根が無いとみなすのは、親のフォルダがあって、その中に無いと分かったときだけ。
        if old.is_some()
            && let Some(parent) = target.parent()
            && !presence(parent)?
        {
            return Err(ResetError::OldRootParentMissing { path: target });
        }
        None
    };
    // `--old` なしで今の根があるとき、消しかけが同じ根のものかを確かめる。
    let current_id = found
        .as_ref()
        .filter(|_| old.is_none())
        .map(|f| f.id.as_str());
    let mut leftovers = Vec::new();
    for path in deleting_leftovers_of(&target)? {
        leftovers.push(check_leftover(path, evidence, current_id, &protect)?);
    }
    if found.is_none() && leftovers.is_empty() && old.is_none() {
        return Err(ResetError::NotDataRoot { path: target });
    }
    let mut ids: BTreeSet<String> = leftovers.iter().filter_map(|l| l.id.clone()).collect();
    ids.extend(found.as_ref().map(|f| f.id.clone()));
    ids.extend(old.clone());
    let real_target = real(&target);
    // 対象の中の置き場所の退避は、(3) で対象と一緒に消える (対象を改名した後は、元の名前の下に無い)。
    let backup_dir_inside = opts
        .backup_dir
        .is_some_and(|d| real(d).starts_with(&real_target));
    // (2) で見る置き場所: `storage.backup_dir` と、対象と消しかけが退避を書いたことのある外の置き場所 (`backups.dirs`、
    // DB の値とジャーナルの行の和。03 §7.1 の「前の置き場所」)。対象の中の置き場所は (3) で消える。
    let mut places: Vec<PathBuf> = Vec::new();
    let mut add_place = |dir: &Path| {
        let r = real(dir);
        if !r.starts_with(&real_target) && !places.iter().any(|p| real(p) == r) {
            places.push(dir.to_path_buf());
        }
    };
    if let Some(dir) = opts.backup_dir.filter(|_| !backup_dir_inside) {
        add_place(dir);
    }
    let recorded_of = |root: &Path| crate::restore::recorded_backup_dirs(root);
    if found.is_some() {
        for d in recorded_of(&target) {
            add_place(&d);
        }
    }
    for l in &leftovers {
        for d in recorded_of(&l.path) {
            add_place(&d);
        }
    }
    let scan = scan_places(&places, &ids, &protect);
    let outside: Vec<OwnBackup> = scan
        .own
        .into_iter()
        .filter(|b| !real(&b.path).starts_with(&real_target))
        .collect();
    let mut inside_dbs = OldRootInside::default();
    let mut conversation = OldConversation::default();
    // 古い根: 取り込みの後に記録を足していないか (手順の (0))。ロックを持ったまま、古い根と消しかけと退避を合わせて調べ、
    // 確かめたものと違えば断る。
    if let Target::Old {
        current_root,
        source,
        current_lacks,
        excluded,
        discard_added,
        ..
    } = opts.target
    {
        let parts: Vec<(&Path, &OldDb)> = found
            .iter()
            .filter_map(|f| Some((target.as_path(), f.old.as_ref()?)))
            .chain(
                leftovers
                    .iter()
                    .filter_map(|l| Some((l.path.as_path(), l.old.as_ref()?))),
            )
            .collect();
        for (_, db) in &parts {
            inside_dbs.count += db.inner.count();
            inside_dbs.others += db.inner.others + db.inner.unreadable;
        }
        // 中身の無い消しかけは、移した根の代わりにならない。
        let nothing_found = found.is_none() && parts.is_empty();
        if !nothing_found {
            inside_dbs.newer = parts.iter().map(|(_, db)| db.inner.newer).sum::<u32>()
                + outside
                    .iter()
                    .map(|b| u32::from(newer_than_import(b.seq, source)))
                    .sum::<u32>();
        }
        let unreadable = !scan.unreadable.is_empty() || !scan.blocked.is_empty();
        let added = if nothing_found {
            added_in_backups(&outside, source, unreadable)
        } else {
            added_after_import(&parts, &outside, source)
        };
        let damaged;
        (conversation, damaged) =
            OldConversation::read(&parts, source, current_root, current_lacks, excluded)?;
        let added = with_conversation(added, &conversation, damaged);
        if let Some((path, added)) = added
            && discard_added != Some(added)
        {
            return Err(ResetError::OldRootChanged {
                path: path.map_or_else(|| target.clone(), Path::to_path_buf),
                added,
                unreadable_backups: scan.unreadable,
            });
        }
    }
    let inside = if found.is_some() {
        count_backups_in(&target.join(BACKUPS_DIR))
    } else {
        0
    };
    Ok(Prepared {
        old,
        configs,
        target,
        found,
        leftovers,
        backup_dir: opts.backup_dir.map(Path::to_path_buf),
        places,
        protect,
        outside,
        inside,
        inside_dbs,
        unreadable: scan.unreadable,
        conversation,
        now_ms: opts.now_ms,
        temp_copies: None,
    })
}

/// データ根 `root` の隣に残っている、`reset` の消しかけのフォルダ (今の根の `<名前>.deleting-<日時>` と、古い根の
/// `<名前>-v0.4-<日時>.deleting-<日時>`)。`evorag doctor` が、どちらの根のものかを分けて示す (続きを消すコマンドが
/// 違うため、03 §10.2)。読むだけ。
#[must_use]
pub fn deleting_leftovers(root: &Path) -> Vec<(PathBuf, LeftoverOf)> {
    let Some((parent, name)) = split(root) else {
        return Vec::new();
    };
    let own = format!("{name}{DELETING_INFIX}");
    let old = format!("{name}-v0.4-");
    let Ok(rd) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut out: Vec<(PathBuf, LeftoverOf)> = rd
        .filter_map(Result::ok)
        .filter_map(|e| {
            let n = e.file_name().to_str()?.to_owned();
            let of = if n.strip_prefix(&own).is_some_and(is_stamp_suffix) {
                LeftoverOf::Current
            } else if n.starts_with(&old)
                && n.rsplit_once(DELETING_INFIX)
                    .is_some_and(|(_, s)| is_stamp_suffix(s))
            {
                LeftoverOf::Old
            } else {
                return None;
            };
            Some((e.path(), of))
        })
        .collect();
    out.sort();
    out
}

/// 消しかけのフォルダの名前の後ろ (`<日時>` か `<日時>-<番号>`、日時は [`backup::stamp`] の形) か。
fn is_stamp_suffix(s: &str) -> bool {
    let (stamp, n) = s.split_once('-').map_or((s, None), |(a, b)| (a, Some(b)));
    is_stamp(stamp) && n.is_none_or(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
}

/// 根 `root` の種類 `kind` の、読める記録 (読むだけで開く。読めない記録は飛ばす)。呼び手は `root` のロックを持って
/// いること。`evorag reset --old` の確認で、取り込みの後の忘れるの数を数えるために使う。
///
/// # Errors
/// DB を開けない・読めないとき。
pub fn read_records(root: &Path, kind: &str) -> io::Result<Vec<Envelope>> {
    let read = || {
        let db = ReadOnlyDatabase::open(root.join(DB_FILE)).map_err(io::Error::other)?;
        let rtx = db.begin_read().map_err(io::Error::other)?;
        let table = rtx.open_table(RECORDS).map_err(io::Error::other)?;
        let mut out = Vec::new();
        for item in table.iter().map_err(io::Error::other)? {
            let (k, v) = item.map_err(io::Error::other)?;
            if split_record_key(k.value()).is_some_and(|(kd, _)| kd == kind)
                && let Ok(env) = Envelope::decode(k.value(), v.value())
            {
                out.push(env);
            }
        }
        Ok(out)
    };
    without_panic(read).unwrap_or_else(|| Err(io::Error::other("the database is damaged")))
}

/// 根 `root` の DB に、記録 (種類, ID) の `wanted` のどれか 1 つでもあるか (読むだけで開く。読めなければ偽)。呼び手は
/// `root` のロックを持っていること。`evorag reset --old` の [`HasAnyRecord`] に使う。
#[must_use]
pub fn has_any_record(root: &Path, wanted: &RecordIds) -> bool {
    has_any_record_in(&root.join(DB_FILE), wanted)
}

/// [`has_any_record`] の、DB のファイル `file` を名前に関わらず読むもの。
pub(crate) fn has_any_record_in(file: &Path, wanted: &RecordIds) -> bool {
    let read = || {
        let db = ReadOnlyDatabase::open(file).ok()?;
        let table = db.begin_read().ok()?.open_table(RECORDS).ok()?;
        Some(wanted.iter().any(|(kind, id)| {
            table
                .get(record_key(kind, *id).as_slice())
                .is_ok_and(|v| v.is_some())
        }))
    };
    without_panic(read).flatten().unwrap_or(false)
}

/// 根 `root` の DB に、読める形では無い会話と操作の記録 (`wanted` のうちの。読むだけで開く)。呼び手は `root` のロックを持っている
/// こと。`evorag reset --old` の [`LackedRecords`] に使う。
///
/// # Errors
/// DB を開けない・読めないとき。
pub fn lacked_records(root: &Path, wanted: &RecordIds) -> io::Result<RecordIds> {
    let read = || {
        let db = ReadOnlyDatabase::open(root.join(DB_FILE)).map_err(io::Error::other)?;
        let rtx = db.begin_read().map_err(io::Error::other)?;
        let table = rtx.open_table(RECORDS).map_err(io::Error::other)?;
        let mut out = RecordIds::new();
        for (kind, id) in wanted {
            let k = record_key(kind, *id);
            let found = table.get(k.as_slice()).map_err(io::Error::other)?;
            if !found.is_some_and(|v| matches!(classify(kind, *id, &k, v.value()), Read::Ok(_))) {
                out.insert((kind.clone(), *id));
            }
        }
        Ok(out)
    };
    without_panic(read).unwrap_or_else(|| Err(io::Error::other("the database is damaged")))
}

/// 開いている今の根 `store` に、読める形では無い会話と操作の記録 (`wanted` のうちの)。
///
/// # Errors
/// DB を読めないとき (壊れたページで redb が panic したときを含む)。
pub fn lacked_in_store(store: &Store, wanted: &RecordIds) -> io::Result<RecordIds> {
    let read = || {
        let r = store.read().map_err(io::Error::other)?;
        let mut out = RecordIds::new();
        for (kind, id) in wanted {
            let found = r.get(kind, *id).map_err(io::Error::other)?;
            if !matches!(found, Some(Read::Ok(_))) {
                out.insert((kind.clone(), *id));
            }
        }
        Ok(out)
    };
    without_panic(read).unwrap_or_else(|| Err(io::Error::other("the database is damaged")))
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// 古い根と消しかけの DB にある会話と操作の記録 (03 §10.2 の「古い根にだけある会話」)。
#[derive(Debug, Default)]
struct OldConversation {
    /// 取り込んだ会話と操作の記録 (種類は今の根のもの。取り込みで除いたものと、取り込みの後に足したものを除く)。
    copied: RecordIds,
    /// そのうち、今の根に無いもの。
    only_here: RecordIds,
}

impl OldConversation {
    /// DB を読めた古い根と消しかけ `parts` から読む。DB は読めたのに記録の表が壊れているフォルダがあれば、それも返す。
    fn read<'a>(
        parts: &[(&'a Path, &OldDb)],
        source: &ImportSource,
        current_root: &Path,
        current_lacks: LackedRecords<'_>,
        excluded: &RecordIds,
    ) -> Result<(Self, Option<&'a Path>), ResetError> {
        let mut damaged = None;
        let mut copied = RecordIds::new();
        for (path, db) in parts {
            if !matches!(db.read, OldDbRead::Read(_)) {
                continue;
            }
            let mut ids = match old_root_ids(path) {
                IdsRead::Ids(ids) => ids,
                IdsRead::InUse => {
                    return Err(ResetError::DbInUse {
                        path: path.to_path_buf(),
                    });
                }
                IdsRead::CannotCopy(reason) => {
                    return Err(ResetError::DbNotCopied {
                        path: path.to_path_buf(),
                        reason,
                    });
                }
                IdsRead::Damaged => {
                    damaged = Some(*path);
                    continue;
                }
            };
            // 取り込みの後に足した記録は、増えた行として数えている (ジャーナルを読めなければ、除かずに数える)。
            if let Some(at) = source.imported_at
                && ids.iter().any(|(_, id)| id.timestamp().as_millis() > at)
            {
                let added = journal::old_root_put_since(path, at).unwrap_or_default();
                ids.retain(|x| x.1.timestamp().as_millis() <= at || !added.contains(x));
            }
            copied.extend(ids);
        }
        copied.retain(|id| !excluded.contains(id));
        // 取り込みは、`fact_directive` を同じ ID の `directive` に写す (照合で ID の集合が一致している、03 §12.4)。
        let copied = copied
            .into_iter()
            .map(|(kind, id)| match kind.as_str() {
                journal::FACT_DIRECTIVE_KIND => (journal::V05_DIRECTIVE_KIND.to_owned(), id),
                _ => (kind, id),
            })
            .collect();
        let only_here = only_in_old(&copied, current_root, current_lacks)?;
        Ok((Self { copied, only_here }, damaged))
    }
}

/// 古い根の会話と操作の記録 `copied` のうち、今の根 `current_root` に無く、今の根で消した (ジャーナルに削除の行がある) のでもない
/// もの。
fn only_in_old(
    copied: &RecordIds,
    current_root: &Path,
    current_lacks: LackedRecords<'_>,
) -> io::Result<RecordIds> {
    if copied.is_empty() {
        return Ok(RecordIds::new());
    }
    let mut out = (current_lacks.0)(copied)?;
    if !out.is_empty() {
        let deleted = journal::scan_deleted(current_root)?;
        out.retain(|(_, id)| !deleted.contains_key(id));
    }
    Ok(out)
}

/// 取り込みの後に足した記録の様子 `added` に、古い根にだけある会話の数を加える。会話の記録が壊れているフォルダ `damaged` が
/// あれば、DB が壊れている古い根と同じに、数えられないものとする。
fn with_conversation<'a>(
    added: Option<(Option<&'a Path>, OldRootAdded)>,
    conversation: &OldConversation,
    damaged: Option<&'a Path>,
) -> Option<(Option<&'a Path>, OldRootAdded)> {
    let only_here = count(conversation.only_here.len());
    if only_here == 0 && damaged.is_none() {
        return added;
    }
    let more = OldRootAdded {
        lines: if damaged.is_some() {
            OldRootLines::NoDatabase
        } else {
            OldRootLines::Count(0)
        },
        last_seq: 0,
        unfinished: false,
        only_here,
    };
    Some(match added {
        None => (damaged, more),
        Some((at, a)) => (at, both(a, more)),
    })
}

fn exists(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/// `p` があるか。無いとみなすのは、調べて「無い」(NotFound) と分かったときだけ (調べられないときは誤り)。
fn presence(p: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(p) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(at_path(p, e)),
    }
}

/// (親のフォルダ, 名前)。名前を持たないパス (ドライブの根など) なら `None`。
fn split(root: &Path) -> Option<(PathBuf, String)> {
    let abs = std::path::absolute(root).ok()?;
    let name = abs.file_name()?.to_str()?.to_owned();
    Some((abs.parent()?.to_path_buf(), name))
}

/// 実際のパス (リンクを解いた形)。無ければ、ある所までを解いて残りを足す (比べるため)。
fn real(p: &Path) -> PathBuf {
    if let Ok(r) = std::fs::canonicalize(p) {
        return r;
    }
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let mut rest = Vec::new();
    let mut at = abs.as_path();
    while let Some(parent) = at.parent() {
        if let Some(name) = at.file_name() {
            rest.push(name.to_owned());
        }
        if let Ok(r) = std::fs::canonicalize(parent) {
            return rest.iter().rev().fold(r, |acc, n| acc.join(n));
        }
        at = parent;
    }
    abs
}

/// `a` と `b` の一方が他方と同じか、その祖先か。
fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// 確かめたときの一覧 `before` の後に、フォルダ `dir` で足された・消えた・変わったファイルの相対パス (消しかけの印を
/// 除く)。古い根 (`configs` が `Some`) では、一覧に入らない evorag の作らないもの (`._*`・空のフォルダ) も。
fn changed_files(
    dir: &Path,
    before: &FileSnapshot,
    configs: Option<&[String]>,
) -> io::Result<Vec<String>> {
    let mut names = before.changed(&FileSnapshot::take_listing(dir)?);
    names.retain(|n| n != DELETING_MARK);
    if let Some(configs) = configs {
        for n in unknown_entries(dir, configs)? {
            if !names.contains(&n) {
                names.push(n);
            }
        }
    }
    Ok(names)
}

/// フォルダ `dir` の消しかけの印の根の ID。印が無いか、印として読めなければ `None`。
///
/// # Errors
/// 印を調べられない・読めないとき (無いとはみなさない)。
fn read_mark(dir: &Path) -> io::Result<Option<String>> {
    /// 印の大きさの上限 (これより大きいものは印でない)。
    const MAX: u64 = 1024;
    let path = dir.join(DELETING_MARK);
    match std::fs::symlink_metadata(&path) {
        Ok(m) if m.is_file() && !fsutil::is_link_or_reparse_point(&m) && m.len() <= MAX => {}
        Ok(_) => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(at_path(&path, e)),
    }
    let bytes = std::fs::read(&path).map_err(|e| at_path(&path, e))?;
    let v: Option<serde_json::Value> = serde_json::from_slice(&bytes).ok();
    Ok(
        v.filter(|v| v.get("v").and_then(serde_json::Value::as_u64) == Some(1))
            .and_then(|v| Some(v.get("data_root_id")?.as_str()?.to_owned())),
    )
}

/// フォルダ `dir` に、根 `id` の消しかけの印を書いて書き切る (同じ印があれば何もしない)。
fn write_mark(dir: &Path, id: &str) -> io::Result<()> {
    use std::io::Write;
    if read_mark(dir)?.as_deref() == Some(id) {
        return Ok(());
    }
    let path = dir.join(DELETING_MARK);
    // 書きかけの印。
    remove_file_retry(&path)?;
    let mut f = fsutil::create_new_file(&path, 0o600)?;
    let body = serde_json::json!({"v": 1, "data_root_id": id}).to_string();
    f.write_all(body.as_bytes())?;
    f.sync_all()?;
    fsutil::sync_dir(dir)
}

/// 古い根を見分けるのに使うもの。
#[derive(Debug, Clone, Copy)]
struct Evidence<'a> {
    source: &'a ImportSource,
    current_has: HasAnyRecord<'a>,
    /// [`unknown_entries`] に渡す、設定の写しの名前。
    configs: &'a [String],
    /// 設定 `storage.backup_dir`。
    backup_dir: Option<&'a Path>,
}

impl<'a> Evidence<'a> {
    /// `import.source` の ID。
    fn expected(&self) -> &'a str {
        &self.source.data_root_id
    }
}

/// 古い根 (か、その消しかけ) の DB の様子。
#[derive(Debug)]
enum OldDbRead {
    /// 読めて、ID が合う。
    Read(ReadDb),
    /// 無いか壊れている (ほかの手がかりか印で確かめた)。
    Lost,
    /// 処分の (3) で消した後 (印のある消しかけで、DB が無い)。
    Deleted,
}

/// 確かめた古い根 (か、その消しかけ) の DB と、中の DB。
#[derive(Debug)]
struct OldDb {
    read: OldDbRead,
    inner: InnerDbs,
}

/// 古い根の中の DB (退避と `broken/`) を見分けた結果 ([`inner_dbs`])。
#[derive(Debug, Default, Clone, Copy)]
struct InnerDbs {
    /// 古い根と同じ ID。
    own: u32,
    /// 別の ID。
    others: u32,
    /// 壊れているか、ID が無い。
    unreadable: u32,
    /// 同じ ID で、取り込みより新しい (か、連番を読めない) ものの数。
    newer: u32,
    /// 読めない退避 (`broken/` の DB を除く) か、同じ ID で連番を読めないものがある。
    unknown: bool,
    /// 同じ ID のものの、最も大きい連番。
    last_seq: u64,
    /// `format.version` が 0.5 以上のものがある。
    v05: bool,
}

impl InnerDbs {
    fn count(&self) -> u32 {
        self.own + self.others + self.unreadable
    }
}

/// `meta` の `journal.last_seq` (無いか読めなければ `None`)。
fn last_seq(m: &BTreeMap<String, String>) -> Option<u64> {
    m.get(meta::JOURNAL_LAST_SEQ)?.parse().ok()
}

/// 連番 `seq` の退避が、取り込みより新しいか (読めなければ、新しいとみなす)。
fn newer_than_import(seq: Option<u64>, source: &ImportSource) -> bool {
    seq.is_none_or(|s| s > source.journal_last_seq)
}

/// 古い根 (か、その消しかけ) `root` の中の、退避と `broken/` の DB を、書かずに見分ける (03 §10.2 の「中の退避」)。
///
/// # Errors
/// 調べられないフォルダがある、DB をほかが開いている・写しを作れないとき。
fn inner_dbs(root: &Path, source: &ImportSource) -> Result<InnerDbs, ResetError> {
    let v05: Version = FORMAT_V05.parse().expect("FORMAT_V05 is a version");
    let backups = root.join(BACKUPS_DIR);
    let mut out = InnerDbs::default();
    for dir in [
        backups.join(DAILY_DIR),
        backups.join(WEEKLY_DIR),
        backups.join(PRE_OP_DIR),
        root.join(BROKEN_DIR),
    ] {
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(at_path(&dir, e).into()),
        };
        for e in rd {
            let at = e.map_err(|e| at_path(&dir, e))?.path();
            if !at.is_dir() || !presence(&at.join(DB_FILE))? {
                continue;
            }
            let Some(m) = read_or_refuse(&at)?.map(|r| r.meta) else {
                out.unreadable += 1;
                out.unknown |= dir.starts_with(&backups);
                continue;
            };
            out.v05 |= m
                .get(meta::FORMAT_VERSION)
                .and_then(|s| s.parse::<Version>().ok())
                .is_some_and(|v| v >= v05);
            match m.get(meta::DATA_ROOT_ID) {
                Some(id) if *id == source.data_root_id => {
                    let seq = last_seq(&m);
                    out.own += 1;
                    out.newer += u32::from(newer_than_import(seq, source));
                    out.unknown |= seq.is_none();
                    out.last_seq = out.last_seq.max(seq.unwrap_or(0));
                }
                Some(_) => out.others += 1,
                None => out.unreadable += 1,
            }
        }
    }
    Ok(out)
}

/// 読んだ DB の `meta` と、DB が正しく閉じていたか (偽なら、写しを修復して読んだ)。
#[derive(Debug)]
struct ReadDb {
    meta: BTreeMap<String, String>,
    clean: bool,
}

/// 確かめ終えた対象のフォルダ。
#[derive(Debug)]
struct Found {
    lock: DataRootLock,
    /// 根の ID (DB が無い・壊れている古い根では、`import.source` の ID)。
    id: String,
    ident: Ident,
    /// 確かめたときのファイルの一覧。
    listing: FileSnapshot,
    /// DB が正しく閉じていない (写しを修復して読んだ)。
    unclean: bool,
    /// 改名の前後で比べる要約 ([`Summary::Listing`] は、DB が無い・壊れている古い根だけ)。
    summary: Summary,
    /// 読んだ `meta` (DB が無い・壊れている古い根では空)。
    meta: BTreeMap<String, String>,
    /// 古い根の、足した記録と中の DB を調べるのに使うもの。
    old: Option<OldDb>,
}

/// 対象のフォルダの置き場所・重なり・データ根であること・ロックを確かめる。今の根 (`old` が `None`) では
/// `journal/` があることも求める (退避のフォルダを `--data-root` で指したときに、データ根として消さないため)。
fn check_target(
    target: &Path,
    old: Option<Evidence<'_>>,
    current: Option<&Path>,
    keep: &[PathBuf],
) -> Result<Found, ResetError> {
    let m = std::fs::symlink_metadata(target)?;
    if fsutil::is_link_or_reparse_point(&m) {
        return Err(ResetError::Link {
            path: target.to_path_buf(),
            to: std::fs::read_link(target)
                .or_else(|_| std::fs::canonicalize(target))
                .ok(),
        });
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Some(parent) = target.parent()
            && let Ok(p) = std::fs::metadata(parent)
            && p.dev() != m.dev()
        {
            return Err(ResetError::MountPoint {
                path: target.to_path_buf(),
            });
        }
    }
    let real_target = real(target);
    // 古い根は今の根と、どちらの向きにも重ならない。設定・状態のフォルダは、対象の中に無い。
    let hit = current.filter(|c| overlap(&real_target, c)).or_else(|| {
        keep.iter()
            .map(PathBuf::as_path)
            .find(|p| p.starts_with(&real_target))
    });
    if let Some(other) = hit {
        return Err(ResetError::Overlaps {
            path: target.to_path_buf(),
            other: other.to_path_buf(),
        });
    }
    let not_root = || ResetError::NotDataRoot {
        path: target.to_path_buf(),
    };
    if !m.is_dir() {
        return Err(not_root());
    }
    if let Some(old) = old {
        // 中の置き場所の中身だけを外へ移すと、外へ移した古い根の退避を処分が見つけられないので、中身に依らず断る
        // (`<古い根>/backups` は、中身を見て決める。[`refuse_foreign_backups_inside`])。
        if let Some(dir) = old.backup_dir
            && presence(dir)?
            && real(dir).starts_with(&real_target)
            && real(dir) != real(&target.join(BACKUPS_DIR))
        {
            return Err(ResetError::BackupDirInside {
                path: target.to_path_buf(),
                dir: dir.to_path_buf(),
                backup: None,
            });
        }
        // DB の無い古い根 (`broken/` へ移ったなど) は、古い根と確かめられたときだけロックのファイルを作る。
        if !presence(&target.join(DB_FILE))? {
            check_without_db(target, old)?;
        }
        let lock = lock(target)?;
        let listing = FileSnapshot::take_listing(target)?;
        let db = identify_old(target, old, Marked::No)?;
        let read = match &db.read {
            OldDbRead::Read(r) => Some(r),
            OldDbRead::Lost | OldDbRead::Deleted => None,
        };
        return Ok(Found {
            lock,
            id: old.expected().to_owned(),
            ident: Ident::of(&m),
            listing,
            unclean: read.is_some_and(|r| !r.clean),
            summary: if read.is_some() {
                Summary::Database
            } else {
                Summary::Listing
            },
            meta: read.map(|r| r.meta.clone()).unwrap_or_default(),
            old: Some(db),
        });
    }
    // DB の無いフォルダには、ロックのファイルも作らない。
    if !std::fs::symlink_metadata(target.join(DB_FILE)).is_ok_and(|d| d.is_file())
        || !std::fs::symlink_metadata(target.join(JOURNAL_DIR)).is_ok_and(|d| d.is_dir())
    {
        return Err(not_root());
    }
    let lock = lock(target)?;
    let listing = FileSnapshot::take_listing(target)?;
    let read = read_meta_probed(target, Repair::Copy);
    if matches!(read, MetaRead::Crashed) {
        // ほかの手がかりで確かめる道が無いので、データ根でないとも言わない。
        return Err(ResetError::DbUnreadable {
            path: target.to_path_buf(),
        });
    }
    let ReadDb { meta, clean } = or_refuse(target, read)?.ok_or_else(not_root)?;
    let id = meta.get(meta::DATA_ROOT_ID).cloned().ok_or_else(not_root)?;
    Ok(Found {
        lock,
        id,
        ident: Ident::of(&m),
        listing,
        unclean: !clean,
        summary: Summary::Database,
        meta,
        old: None,
    })
}

/// `root` の DB を、その場で修復せずに読む。DB が無い・空・壊れていれば `None`。
///
/// # Errors
/// ほかが開いている・読むための写しを作れないとき (壊れたとはみなさない)。
fn read_or_refuse(root: &Path) -> Result<Option<ReadDb>, ResetError> {
    or_refuse(root, read_meta_probed(root, Repair::Copy))
}

/// [`read_or_refuse`] の、読んだ結果 `read` の見分け。
fn or_refuse(root: &Path, read: MetaRead) -> Result<Option<ReadDb>, ResetError> {
    let not_copied = |reason| ResetError::DbNotCopied {
        path: root.to_path_buf(),
        reason,
    };
    match read {
        MetaRead::Readable { meta, clean } => Ok(Some(ReadDb { meta, clean })),
        MetaRead::InUse => Err(ResetError::DbInUse {
            path: root.to_path_buf(),
        }),
        MetaRead::CannotCopy(reason) => Err(not_copied(reason)),
        // `Repair::Copy` では返らないが、壊れたとは言えないので断る。
        MetaRead::NeedsRepair => Err(not_copied("the database needs a repair".into())),
        // 大きさを確かめた写しで redb が panic したものは、壊れているとみなす。`None` を受けた側は、ほかの手がかりを
        // 求めるか、根とみなさない。
        MetaRead::NoDatabase | MetaRead::Unreadable | MetaRead::Crashed => Ok(None),
    }
}

/// 消しかけのフォルダに、古い根の ID の印があるか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Marked {
    Yes,
    No,
}

/// 古い根 (か、その消しかけ) `root` の DB を、その場で修復せずに読み、取り込み元と同じ根かを確かめる (03 §10.2 の「古い
/// 根の読み方」)。DB が無い・壊れていれば、ほかの手がかりで確かめる (印のある消しかけ `marked` では、v0.5 の跡が無い
/// ことだけを求める)。evorag の作らないものがあれば断る。呼び手は `root` のロックを持っていること。
fn identify_old(root: &Path, old: Evidence<'_>, marked: Marked) -> Result<OldDb, ResetError> {
    if let Some(read) = read_or_refuse(root)?
        && let Some(id) = read.meta.get(meta::DATA_ROOT_ID)
    {
        if id != old.expected() {
            return Err(ResetError::IdMismatch {
                path: root.to_path_buf(),
            });
        }
        refuse_unknown_entries(root, old.configs)?;
        return Ok(OldDb {
            inner: inner_dbs(root, old.source)?,
            read: OldDbRead::Read(read),
        });
    }
    let (read, inner) = match marked {
        Marked::No => (OldDbRead::Lost, check_without_db(root, old)?),
        Marked::Yes => {
            refuse_unknown_entries(root, old.configs)?;
            if journal::old_root_traces(root)?.v05 {
                return Err(ResetError::UnknownLeftover {
                    path: root.to_path_buf(),
                });
            }
            let read = if presence(&root.join(DB_FILE))? {
                OldDbRead::Lost
            } else {
                OldDbRead::Deleted
            };
            (read, inner_dbs(root, old.source)?)
        }
    };
    Ok(OldDb { read, inner })
}

/// 古い根の中に、v0.4 までの evorag の作らないものがあれば断る (利用者のファイルを一緒に消さないため)。
fn refuse_unknown_entries(root: &Path, configs: &[String]) -> Result<(), ResetError> {
    let names = unknown_entries(root, configs)?;
    if names.is_empty() {
        return Ok(());
    }
    Err(ResetError::OldRootForeign {
        path: root.to_path_buf(),
        names,
    })
}

/// DB の無い・壊れているフォルダ `root` が、取り込み元の古い根だと積極的に示せるかを確かめる (03 §10.2 の「古い根の
/// 読み方」)。場所と直下の名前だけでは、古い根とみなさない。何も書かない。
fn check_without_db(root: &Path, old: Evidence<'_>) -> Result<InnerDbs, ResetError> {
    refuse_unknown_entries(root, old.configs)?;
    let another = || ResetError::IdMismatch {
        path: root.to_path_buf(),
    };
    let traces = journal::old_root_traces(root)?;
    if traces.v05 {
        return Err(another());
    }
    let inner = inner_dbs(root, old.source)?;
    if inner.others > 0 {
        return Err(another());
    }
    // チェックサムの合わない行があれば、v0.5 の跡が無いと言い切れないので、会話を手がかりにしない。
    let by_conversation =
        !traces.bad && !traces.conversation.is_empty() && (old.current_has.0)(&traces.conversation);
    if inner.own > 0 || by_conversation {
        return Ok(inner);
    }
    Err(ResetError::OldRootUnconfirmed {
        path: root.to_path_buf(),
    })
}

/// フォルダ `dir` の直下の、evorag の作らないもの (最初の 1 つの名前。OS の作るファイルは除く)。
fn foreign_entry(dir: &Path) -> io::Result<Option<String>> {
    for e in std::fs::read_dir(dir).map_err(|e| at_path(dir, e))? {
        let name = e.map_err(|e| at_path(dir, e))?.file_name();
        let name = name.to_string_lossy();
        if !MADE_BY_EVORAG.contains(&name.as_ref())
            && !name.starts_with("evorag.redb.")
            && !is_os_file(&name)
        {
            return Ok(Some(name.into_owned()));
        }
    }
    Ok(None)
}

/// 対象 `target` の中に退避の置き場所 `dir` があり、根 `id` のほかの退避 (ほかの根のもの・ID の分からないもの) を
/// 含むなら断る (対象を消すと、ほかの根の退避まで消えるため)。
fn refuse_foreign_backups_inside(target: &Path, dir: &Path, id: &str) -> Result<(), ResetError> {
    if !real(dir).starts_with(real(target)) {
        return Ok(());
    }
    for base in [DAILY_DIR, WEEKLY_DIR, PRE_OP_DIR] {
        let Ok(rd) = std::fs::read_dir(dir.join(base)) else {
            continue;
        };
        for e in rd.filter_map(Result::ok) {
            let path = e.path();
            if std::fs::symlink_metadata(path.join(DB_FILE)).is_ok_and(|m| m.is_file())
                && backup_id(&path)?.as_deref() != Some(id)
            {
                return Err(ResetError::BackupDirInside {
                    path: target.to_path_buf(),
                    dir: dir.to_path_buf(),
                    backup: Some(path),
                });
            }
        }
    }
    Ok(())
}

fn lock(root: &Path) -> Result<DataRootLock, ResetError> {
    DataRootLock::acquire(root).map_err(|e| lock_error(root, e))
}

fn lock_error(root: &Path, e: LockError) -> ResetError {
    match e {
        LockError::InUse { pid } => ResetError::Locked {
            path: root.to_path_buf(),
            pid,
        },
        error => ResetError::Lock {
            path: root.to_path_buf(),
            error,
        },
    }
}

/// 古い根と消しかけ `parts` (ロックを持っている) と、その外の退避 `outside` に、取り込みの後に足した記録の様子 (03 §10.2
/// の「足したかの判定」) と、足した記録のあるフォルダ (退避だけなら `None`)。足していなければ `None`。
fn added_after_import<'a>(
    parts: &[(&'a Path, &OldDb)],
    outside: &[OwnBackup],
    source: &ImportSource,
) -> Option<(Option<&'a Path>, OldRootAdded)> {
    let mut out: Option<(Option<&Path>, OldRootAdded)> = None;
    let mut root_seq = source.journal_last_seq;
    for (path, db) in parts {
        let (seq, added) = added_to(path, db, source);
        root_seq = root_seq.max(seq);
        let Some(added) = added else {
            continue;
        };
        out = Some(match out {
            None => (Some(path), added),
            Some((at, a)) => (at, both(a, added)),
        });
    }
    // 根の持つ連番までの退避は、足した行の数に入っている。
    if outside.iter().any(|b| b.seq.is_none_or(|s| s > root_seq)) {
        let last_seq = outside.iter().filter_map(|b| b.seq).max().unwrap_or(0);
        let added = newer_backup(last_seq);
        out = Some(match out {
            None => (None, added),
            Some((at, a)) => (at, both(a, added)),
        });
    }
    out
}

/// 古い根も消しかけも無いとき、消す外の退避 `outside` に、取り込みより新しいものか読めないものがあれば、その様子 (03
/// §10.2 の「古い根が無いとき」)。`unreadable` は、置き場所に読めない・調べられないものがある。
fn added_in_backups<'a>(
    outside: &[OwnBackup],
    source: &ImportSource,
    unreadable: bool,
) -> Option<(Option<&'a Path>, OldRootAdded)> {
    let ask = !outside.is_empty()
        && (unreadable || outside.iter().any(|b| newer_than_import(b.seq, source)));
    ask.then(|| {
        let added = OldRootAdded {
            lines: OldRootLines::MissingRoot,
            last_seq: outside.iter().filter_map(|b| b.seq).max().unwrap_or(0),
            unfinished: false,
            only_here: 0,
        };
        (None, added)
    })
}

fn newer_backup(last_seq: u64) -> OldRootAdded {
    OldRootAdded {
        lines: OldRootLines::NewerBackup,
        last_seq,
        unfinished: false,
        only_here: 0,
    }
}

/// 2 つの様子を、1 度で確かめるために合わせる (数は足す。数えられないものがあれば、重い理由を採る)。
fn both(a: OldRootAdded, b: OldRootAdded) -> OldRootAdded {
    let weight = |l: OldRootLines| match l {
        OldRootLines::Count(_) => 0,
        OldRootLines::MissingRoot => 1,
        OldRootLines::NewerBackup => 2,
        OldRootLines::WentBack => 3,
        OldRootLines::NoJournal => 4,
        OldRootLines::NoDatabase => 5,
    };
    OldRootAdded {
        lines: match (a.lines, b.lines) {
            (OldRootLines::Count(x), OldRootLines::Count(y)) => {
                OldRootLines::Count(x.saturating_add(y))
            }
            (x, y) if weight(x) >= weight(y) => x,
            (_, y) => y,
        },
        last_seq: a.last_seq.max(b.last_seq),
        unfinished: a.unfinished || b.unfinished,
        only_here: a.only_here.saturating_add(b.only_here),
    }
}

/// 古い根 (か、その消しかけ) `root` の持つ最も大きい連番 (DB とジャーナル) と、取り込みの後に足した記録の様子 (足して
/// いなければ `None`)。
///
/// v0.4 は記録をジャーナルに書いてから DB にコミットし、次の連番を DB とファイルの大きい方 + 1 にするので、DB の連番が
/// 取り込みのときのままなら、足した行の連番は必ず取り込みのときを超える (ファイルだけが短いのは、足していない)。DB の
/// 連番が減っていれば、古い根が前の写しに置き換わっていて、足した行が取り込みのとき以下の連番を持ちうるので、数え
/// られないものとして必ず確かめさせる。置き換わった後に連番が追い付いた根は、行の時刻で捕まえる。根だけを前の写しに
/// 戻すと、取り込みの後の記録が中の退避にだけ残るので、根より新しい退避は数えられないものとする (戻した後に退避の連番を
/// 超えて使った根では、数が少なくなる)。
fn added_to(root: &Path, db: &OldDb, source: &ImportSource) -> (u64, Option<OldRootAdded>) {
    // ジャーナルが無い・読めないのを、空とみなさない。
    let tail = journal::tail_state(root, source.imported_at).ok();
    let at_import = source.journal_last_seq;
    // 読めない値は 0 とみなし、減ったもの (数えられない) として扱う。
    let db_seq = match &db.read {
        OldDbRead::Read(r) => last_seq(&r.meta).unwrap_or(0),
        OldDbRead::Lost | OldDbRead::Deleted => 0,
    };
    let max_seq = db_seq.max(tail.map_or(0, |t| t.max_seq));
    let unfinished = tail.is_some_and(|t| t.unfinished);
    let newer = tail.map_or(0, |t| t.newer);
    let lines = match (&db.read, tail) {
        (OldDbRead::Lost, _) => OldRootLines::NoDatabase,
        // 確かめて始めた処分の続き: 残っているものに、取り込みより新しいものが見えるときだけ確かめる。
        (OldDbRead::Deleted, _) => {
            if max_seq <= at_import && !unfinished && newer == 0 && db.inner.newer == 0 {
                return (max_seq, None);
            }
            OldRootLines::NoDatabase
        }
        (OldDbRead::Read(_), None) => OldRootLines::NoJournal,
        (OldDbRead::Read(_), Some(_)) if db_seq < at_import => OldRootLines::WentBack,
        (OldDbRead::Read(_), Some(_)) if db.inner.unknown || db.inner.last_seq > max_seq => {
            OldRootLines::NewerBackup
        }
        (OldDbRead::Read(_), Some(_)) => {
            let by_seq = (max_seq - at_import).saturating_add(u64::from(unfinished));
            match by_seq.max(newer) {
                0 => return (max_seq, None),
                n => OldRootLines::Count(n),
            }
        }
    };
    let added = OldRootAdded {
        lines,
        last_seq: max_seq.max(db.inner.last_seq),
        unfinished,
        only_here: 0,
    };
    (max_seq, Some(added))
}

/// 対象 `target` の隣の、`<名前>.deleting-<日時>` (名前の順。日時の形でない名前は、消しかけとして扱わない)。
fn deleting_leftovers_of(target: &Path) -> io::Result<Vec<PathBuf>> {
    let Some((parent, name)) = split(target) else {
        return Ok(Vec::new());
    };
    let prefix = format!("{name}{DELETING_INFIX}");
    let rd = match std::fs::read_dir(&parent) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for e in rd {
        let e = e?;
        if e.file_name()
            .to_str()
            .and_then(|n| n.strip_prefix(&prefix))
            .is_some_and(is_stamp_suffix)
        {
            out.push(e.path());
        }
    }
    out.sort();
    Ok(out)
}

/// フォルダ `dir` に、失うものが無いか (空か、OS の作るファイルだけ。`._*` は利用者のものでありうるので数えない)。
fn holds_nothing(dir: &Path) -> io::Result<bool> {
    for e in std::fs::read_dir(dir).map_err(|e| at_path(dir, e))? {
        let e = e.map_err(|e| at_path(dir, e))?;
        let name = e.file_name();
        let name = name.to_string_lossy();
        if !e.file_type().is_ok_and(|t| t.is_file()) || !is_os_file(&name) || name.starts_with("._")
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// 消しかけのフォルダ `path` を、続きを消してよいか確かめる (03 §10.2 の「消しかけの見分け」・「途中で止まった後の続き」)。
/// リンクでなく、ほかの evorag が使っておらず、根の ID を読める DB か消しかけの印を持つこと (古い根では、印を書く前に
/// 止まったものを、古い根と同じ手がかりでも認める)。今の根 (ID は `current_id`) があるときは、同じ根のものか、印の
/// あるものだけ。
fn check_leftover(
    path: PathBuf,
    old: Option<Evidence<'_>>,
    current_id: Option<&str>,
    protect: &[PathBuf],
) -> Result<Leftover, ResetError> {
    let unknown = |path: &Path| ResetError::UnknownLeftover {
        path: path.to_path_buf(),
    };
    let m = std::fs::symlink_metadata(&path).map_err(|e| at_path(&path, e))?;
    if fsutil::is_link_or_reparse_point(&m) || !m.is_dir() {
        return Err(unknown(&path));
    }
    let real_path = real(&path);
    if let Some(p) = protect.iter().find(|p| p.starts_with(&real_path)) {
        return Err(ResetError::Overlaps {
            path,
            other: p.clone(),
        });
    }
    let lock = DataRootLock::acquire_quiet(&path).map_err(|e| lock_error(&path, e))?;
    let listing = FileSnapshot::take_listing(&path)?;
    let mark = read_mark(&path)?;
    let (id, old_db) = if holds_nothing(&path)? {
        (None, None)
    } else if let Some(old) = old {
        let marked = match mark.as_deref() {
            Some(id) if id != old.expected() => {
                return Err(ResetError::IdMismatch { path });
            }
            Some(_) => Marked::Yes,
            None => Marked::No,
        };
        let db = identify_old(&path, old, marked)?;
        // v0.5 のデータを、名前の形だけで巻き込まない。
        if db.inner.v05 {
            return Err(unknown(&path));
        }
        (Some(old.expected().to_owned()), Some(db))
    } else {
        // 調べられないのを、DB が無いとみなさない。
        let in_db = if presence(&path.join(DB_FILE))? {
            read_or_refuse(&path)?.and_then(|r| r.meta.get(meta::DATA_ROOT_ID).cloned())
        } else {
            None
        };
        let id = match (in_db, &mark) {
            (Some(id), Some(mark)) if id != *mark => return Err(unknown(&path)),
            (Some(id), _) => id,
            (None, Some(mark)) if foreign_entry(&path)?.is_none() => mark.clone(),
            (None, _) => return Err(unknown(&path)),
        };
        // 止まった後に evorag を起動すると、今の根は新しい ID になる。印は、この名前で処分を始めた証拠になる。
        if mark.is_none() && current_id.is_some_and(|c| c != id) {
            return Err(unknown(&path));
        }
        (Some(id), None)
    };
    Ok(Leftover {
        path,
        lock,
        id,
        ident: Ident::of(&m),
        listing,
        old: old_db,
    })
}

/// 改名の先 `<名前>.deleting-<UTC の日時>` (同じ名前があれば番号を足す)。
fn deleting_path(target: &Path, now_ms: i64) -> io::Result<PathBuf> {
    let (parent, name) = split(target).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} has no folder name", target.display()),
        )
    })?;
    let base = format!("{name}{DELETING_INFIX}{}", backup::stamp(now_ms));
    let mut to = parent.join(&base);
    let mut n = 1;
    while exists(&to) {
        to = parent.join(format!("{base}-{n}"));
        n += 1;
    }
    Ok(to)
}

/// 退避 `dir` の `meta` の `data_root.id` (03 §8 の見分け方の (1)・(2) で、退避に書かずに読む)。DB が無い・壊れて
/// いる・ID が無ければ `None`。
///
/// # Errors
/// [`read_or_refuse`] の通り (どの根の退避か確かめられない)。
fn backup_id(dir: &Path) -> Result<Option<String>, ResetError> {
    Ok(read_or_refuse(dir)?.and_then(|r| r.meta.get(meta::DATA_ROOT_ID).cloned()))
}

/// 対象の根の外の退避。確かめたときのものと同じかを、DB の写しの大きさと更新時刻で比べる。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct OwnBackup {
    path: PathBuf,
    size: u64,
    modified: Option<std::time::SystemTime>,
    /// 退避の `journal.last_seq`。
    seq: Option<u64>,
}

/// 外の退避の置き場所を調べた結果 ([`scan_backups`]、03 §10.2 の「(2) の消す順と見分け」)。
#[derive(Debug, Default)]
struct BackupScan {
    /// 対象の根 (`ids` のどれか) の退避。
    own: Vec<OwnBackup>,
    /// DB の写しの無い空のフォルダ (前の `reset` が DB の写しを消した後に止まった残りなど)。
    empty: Vec<PathBuf>,
    /// 写しを修復しても読めない (壊れた) 退避。ID が分からないので消さない。(3) は止めない。
    unreadable: Vec<PathBuf>,
    /// 調べられなかったもの (パスと理由)。あれば (3) を行わない (根の ID を失わないため)。
    blocked: Vec<String>,
}

impl BackupScan {
    /// 置き場所の `daily/`・`weekly/`・`pre-op/` の中の項目 `path` を見分ける。リンクはたどらず、データ根に見える
    /// フォルダ (ジャーナルのフォルダかロックのファイルを持つ) と、`protect` そのものかその祖先のフォルダは入れない。
    /// ID の分からない退避も消すものに入れない (03 §7.1 の「退避と根の ID」。ほかの根の退避と利用者の置いたものに
    /// 触れないため)。
    fn classify(&mut self, path: PathBuf, ids: &BTreeSet<String>, protect: &[PathBuf]) {
        let m = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return,
            Err(e) => return self.blocked.push(format!("{}: {e}", path.display())),
        };
        if fsutil::is_link_or_reparse_point(&m)
            || !m.is_dir()
            || exists(&path.join(JOURNAL_DIR))
            || exists(&path.join(LOCK_FILE))
        {
            return;
        }
        // 今の根・設定・状態のフォルダそのものか、その祖先は消さない (中にある退避は消してよい)。
        let real_path = real(&path);
        if protect.iter().any(|p| p.starts_with(&real_path)) {
            return;
        }
        let db = match std::fs::symlink_metadata(path.join(DB_FILE)) {
            Ok(d) if d.is_file() => d,
            Ok(_) => return,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if std::fs::read_dir(&path).is_ok_and(|mut rd| rd.next().is_none()) {
                    self.empty.push(path);
                }
                return;
            }
            Err(e) => return self.blocked.push(format!("{}: {e}", path.display())),
        };
        match read_meta_probed(&path, Repair::Copy) {
            MetaRead::Readable { meta: m, .. } => {
                if m.get(meta::DATA_ROOT_ID).is_some_and(|id| ids.contains(id)) {
                    self.own.push(OwnBackup {
                        path,
                        size: db.len(),
                        modified: db.modified().ok(),
                        seq: last_seq(&m),
                    });
                }
            }
            MetaRead::NoDatabase | MetaRead::Unreadable | MetaRead::Crashed => {
                self.unreadable.push(path);
            }
            MetaRead::CannotCopy(reason) => self.blocked.push(format!(
                "{}: the backup could not be copied to read which data root it belongs to: {reason}",
                path.display()
            )),
            MetaRead::InUse | MetaRead::NeedsRepair => self.blocked.push(format!(
                "{}: another program has the backup open, so the data root it belongs to could not be read",
                path.display()
            )),
        }
    }
}

/// 退避の置き場所 `dir` の中を、根 `ids` のどれかの退避 (日次・週次・移行と作り直しの前) と、空のフォルダと、
/// 読めない退避と、調べられないものに分ける ([`BackupScan`])。置き場所が無いとみなすのは、調べて「無い」(NotFound)
/// と分かり、その親のフォルダがあるときだけ (親も無い・調べられないときは、ドライブが外れているなどとして調べ
/// られないものにする)。`ids` が空なら何も見ない (見分ける根が無い)。
fn scan_backups(dir: &Path, ids: &BTreeSet<String>, protect: &[PathBuf]) -> BackupScan {
    let mut out = BackupScan::default();
    if ids.is_empty() {
        return out;
    }
    let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    match presence(&dir) {
        Ok(true) => {}
        Ok(false) => {
            match dir.parent().map(presence) {
                Some(Ok(true)) => {}
                Some(Ok(false)) | None => out.blocked.push(format!(
                    "{}: neither the backup folder nor its parent folder is there (is the drive unplugged?)",
                    dir.display()
                )),
                Some(Err(e)) => out.blocked.push(format!("{}: {e}", dir.display())),
            }
            return out;
        }
        Err(e) => {
            out.blocked.push(format!("{}: {e}", dir.display()));
            return out;
        }
    }
    for base in [DAILY_DIR, WEEKLY_DIR, PRE_OP_DIR] {
        let base = dir.join(base);
        let rd = match std::fs::read_dir(&base) {
            Ok(rd) => rd,
            // 無い (NotFound) と分かったときだけ飛ばす (フォルダでない名前があるなら調べられない)。
            Err(e) if e.kind() == io::ErrorKind::NotFound && !presence(&base).unwrap_or(true) => {
                continue;
            }
            Err(e) => {
                out.blocked.push(format!("{}: {e}", base.display()));
                continue;
            }
        };
        for e in rd {
            match e {
                Ok(e) => out.classify(e.path(), ids, protect),
                Err(e) => out.blocked.push(format!("{}: {e}", base.display())),
            }
        }
    }
    out.own.sort();
    out.empty.sort();
    out.unreadable.sort();
    out
}

/// 置き場所ごとに [`scan_backups`] で調べて合わせる (退避は置き場所をまたいで重ならない)。
fn scan_places(places: &[PathBuf], ids: &BTreeSet<String>, protect: &[PathBuf]) -> BackupScan {
    let mut out = BackupScan::default();
    for dir in places {
        let one = scan_backups(dir, ids, protect);
        out.own.extend(one.own);
        out.empty.extend(one.empty);
        out.unreadable.extend(one.unreadable);
        out.blocked.extend(one.blocked);
    }
    out.own.sort();
    out.own.dedup();
    out.empty.sort();
    out.empty.dedup();
    out.unreadable.sort();
    out.unreadable.dedup();
    out
}

/// ファイル `path` を消す (無ければ何もしない)。一時の掴みの間は短く試し直す。
fn remove_file_retry(path: &Path) -> io::Result<()> {
    fsutil::retry_transient(|| match std::fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    })
}

/// 対象の根の退避のフォルダ `dir` を消す (手順の (2)、03 §10.2 の「(2) の消す順と見分け」)。DB の写しのほか
/// (作りかけのファイルと OS の作るファイル) を先に消し、DB の写しを最後に消してから、フォルダを消す (途中で止まって
/// も、DB の写しが残る間は、次の `reset` が根の ID で見分けて続きを消せる)。evorag と OS の作るもののほかがあれば、
/// DB の写しを消さずに誤りを返す (消し残し)。DB の写しを消した後にフォルダを消せなくても、消し残しにはしない (空の
/// フォルダは次の `reset` が消す)。
fn remove_backup(dir: &Path, hooks: &mut RunHooks<'_>) -> io::Result<()> {
    if let Some(f) = hooks.before_backup.as_mut() {
        f(dir)?;
    }
    let mut foreign = None;
    let mut removed = false;
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name();
        if name == DB_FILE {
            continue;
        }
        let text = name.to_string_lossy();
        // `._<名前>` は、退避の中の evorag の作るファイルのものだけを OS の作るファイルとする。
        let by_os = match text.strip_prefix("._") {
            Some(of) => of == DB_FILE || is_leftover(of),
            None => is_os_file(&text),
        };
        if e.file_type()?.is_file() && (is_leftover(&text) || by_os) {
            remove_file_retry(&e.path())?;
            removed = true;
        } else if foreign.is_none() {
            foreign = Some(text.into_owned());
        }
    }
    if let Some(name) = foreign {
        return Err(io::Error::other(format!(
            "it holds {name}, which evorag did not make, so the backup was not deleted"
        )));
    }
    if removed {
        // 作りかけのファイルを消したことを、DB の写しを消す前に書き切る。
        let _ = fsutil::sync_dir(dir);
    }
    if let Some(f) = hooks.before_backup_db.as_mut() {
        f(dir)?;
    }
    remove_file_retry(&dir.join(DB_FILE))?;
    if let Some(f) = hooks.after_backup_db.as_mut() {
        f(dir);
    }
    let _ = fsutil::retry_transient(|| std::fs::remove_dir(dir));
    if let Some(parent) = dir.parent() {
        // 書き切れなくても、消したことは変わらない (次の `reset` が見分ける)。
        let _ = fsutil::sync_dir(parent);
    }
    Ok(())
}

/// データ根の中の退避の数 (`backups/` の下の、DB の写しを持つフォルダ)。
fn count_backups_in(backups: &Path) -> usize {
    [DAILY_DIR, WEEKLY_DIR, PRE_OP_DIR]
        .iter()
        .filter_map(|b| std::fs::read_dir(backups.join(b)).ok())
        .flat_map(|rd| rd.filter_map(Result::ok))
        .filter(|e| std::fs::symlink_metadata(e.path().join(DB_FILE)).is_ok_and(|m| m.is_file()))
        .count()
}

/// 1 つの項目を消す。リンクは、その先をたどらずにリンクだけを消す (Windows のフォルダへのリンクはフォルダの
/// 削除で消す)。
fn remove_entry(path: &Path) -> io::Result<()> {
    let m = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    fsutil::retry_transient(|| {
        let r = if fsutil::is_link_or_reparse_point(&m) {
            std::fs::remove_file(path).or_else(|e| std::fs::remove_dir(path).map_err(|_| e))
        } else if m.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        };
        match r {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            r => r,
        }
    })
}

/// 改名したフォルダ `dir` を消す (手順の (3))。DB を最初に消し (途中で止まっても、開ける根に見える残りを作らない)、
/// ロックのファイルと消しかけの印のほかを消してからロックを放し、印を最後に消す (その後に残りうるのは、空のフォルダだけ)。
/// ロックを放した後に現れたファイルがあれば、印を残して止める。
fn remove_folder(lock: Option<DataRootLock>, dir: &Path) -> io::Result<()> {
    remove_entry(&dir.join(DB_FILE))?;
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        if e.file_name() != LOCK_FILE && e.file_name() != DELETING_MARK {
            remove_entry(&e.path())?;
        }
    }
    drop(lock);
    remove_entry(&dir.join(LOCK_FILE))?;
    for e in std::fs::read_dir(dir)? {
        let name = e?.file_name();
        let name = name.to_string_lossy();
        if name != DELETING_MARK && !is_os_file(&name) {
            return Err(io::Error::other(format!(
                "{name} appeared while the folder was being deleted"
            )));
        }
    }
    let _ = fsutil::sync_dir(dir);
    remove_entry(&dir.join(DELETING_MARK))?;
    remove_emptied(dir)?;
    if let Some(parent) = dir.parent() {
        // 書き切れなくても、消したことは変わらない (次の `reset` が見分ける)。
        let _ = fsutil::sync_dir(parent);
    }
    Ok(())
}

/// 中身を消し終えたフォルダ `dir` を消す。OS の作るファイルは、その間に作られても消す。Windows では、消したファイルの
/// 名前がしばらく残るので、短く試し直す。
fn remove_emptied(dir: &Path) -> io::Result<()> {
    let mut wait = std::time::Duration::from_millis(20);
    for attempt in 0.. {
        for e in std::fs::read_dir(dir)?.filter_map(Result::ok) {
            if is_os_file(&e.file_name().to_string_lossy()) {
                let _ = remove_entry(&e.path());
            }
        }
        match fsutil::retry_transient(|| std::fs::remove_dir(dir)) {
            Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty && attempt < 6 => {
                std::thread::sleep(wait);
                wait *= 2;
            }
            r => return r,
        }
    }
    Ok(())
}
