//! データ根の外の一時の写し (03 §2.3): 作り方と、異常終了で残った写しの片付け。
//!
//! 写しは会話を含む DB のファイルなので、OS の一時のフォルダの直下に、所有者だけの権限のフォルダ
//! `evorag-<種類>-<PID>-<時刻>-<連番>` を作って置く ([`TempCopyDir`])。作ったらすぐに、中に印のファイル
//! ([`IN_USE_FILE`]) を作って OS のロックを持ち、写しを消すまで放さない (ロックを持ったまま印の名前に改名するので、
//! 印があってロックの無い隙が無い)。正しく終われば写しのフォルダを消す。
//!
//! 強制終了・電源断で残ったフォルダは、次の起動と `reset` が [`remove_leftovers`] で消す。消すのは、名前が上の形に
//! 正確に合い、リンク・リパースポイントでない今の利用者だけのフォルダで、名前の PID が自分でなく、使われていない
//! ものだけ: 印があればそのロックが取れる (作ったプロセスが終わった) もの (ロックを確かめられなければ時刻だけで
//! 見る)、印が無ければ (印を作る前に止まった・印を作らない前の版が作った) 名前の PID のプロセスが無いもの。どちらも、
//! 名前の時刻とフォルダの更新時刻から [`STALE_AFTER`] を過ぎたものは消す。

use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::fsutil;

/// 写しの種類 (フォルダの名前の頭)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyKind {
    /// 修復の要る DB の `meta` を読むための写し (03 §8 の見分け方の (2))。
    Probe,
    /// `doctor --deep` の写し (03 §10.1)。
    Deep,
}

impl CopyKind {
    const ALL: [CopyKind; 2] = [CopyKind::Probe, CopyKind::Deep];

    fn prefix(self) -> &'static str {
        match self {
            CopyKind::Probe => "evorag-probe-",
            CopyKind::Deep => "evorag-deep-",
        }
    }
}

/// 写しを使っている間、作ったプロセスが OS のロックを持つ印のファイル。
pub const IN_USE_FILE: &str = "in-use";

/// 印を作る途中の名前 (ロックを取ってから [`IN_USE_FILE`] に改名する)。
const IN_USE_TMP: &str = "in-use.tmp";

/// 印の無い残りを、名前の PID のプロセスが動いていても消すまでの時間 (PID の使い回しで残り続けないため)。写しを
/// 作ってから印を作るまでは一瞬なので、使っている写しを消すことは無い。
pub const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// データ根の外の一時の写しのフォルダ。落とすと印のロックを放してフォルダを消す。
#[derive(Debug)]
pub struct TempCopyDir {
    path: PathBuf,
    /// 印のファイル (ロックを持つ)。ファイルシステムがロックに対応しなければ `None` (片付けは PID で見分ける)。
    marker: Option<File>,
}

impl TempCopyDir {
    /// OS の一時のフォルダ ([`std::env::temp_dir`]) の直下に、データ根 `data_root` の写しのフォルダを作る
    /// ([`TempCopyDir::create_in`])。
    ///
    /// # Errors
    /// [`TempCopyDir::create_in`] と同じ。
    pub fn create(kind: CopyKind, data_root: &Path) -> io::Result<Self> {
        Self::create_in(&std::env::temp_dir(), kind, data_root)
    }

    /// `base` の直下に、所有者だけの権限のフォルダを新しく作り、印のロックを取る。`base` がデータ根 `data_root`
    /// の中 (同じを含む) なら作らない (データ根に書かないため)。
    ///
    /// # Errors
    /// `base` がデータ根の中にある・どちらかの正規の経路を求められない (確かめられないので写さない)・フォルダを
    /// 作れない (既にある・権限を付けられないを含む) とき。
    pub fn create_in(base: &Path, kind: CopyKind, data_root: &Path) -> io::Result<Self> {
        if inside(base, data_root)? {
            return Err(io::Error::other(
                "the temporary folder is inside the data root",
            ));
        }
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path = base.join(format!(
            "{}{}-{nanos}-{}",
            kind.prefix(),
            std::process::id(),
            SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        // 写しは会話を含むので、ほかの利用者が読めないフォルダに置く。既にあれば使わない。
        fsutil::create_private_dir_new(&path)?;
        let mut dir = Self { path, marker: None };
        dir.marker = lock_marker(&dir.path);
        Ok(dir)
    }

    /// フォルダのパス。
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempCopyDir {
    fn drop(&mut self) {
        drop(self.marker.take());
        // ほかのプロセス (ウイルス対策のソフトや、同時に片付けている evorag) が一瞬掴んでいても、会話を含む写しを次の
        // 起動まで残さないように、短く試し直す。
        let _ = crate::import_v04::remove_dir_retry(&self.path);
    }
}

/// `base` がフォルダ `root` の中 (同じを含む) か。正規の経路 (Windows の大文字と小文字・8.3 の短い名前・
/// ジャンクション、Unix のシンボリックリンクを解いたもの) で比べる。
fn inside(base: &Path, root: &Path) -> io::Result<bool> {
    let base = std::fs::canonicalize(base)?;
    let root = std::fs::canonicalize(root)?;
    Ok(base.starts_with(&root))
}

/// 印のファイルを途中の名前で作ってロックを取り、印の名前に改名する。できなければ印を残さない。
fn lock_marker(dir: &Path) -> Option<File> {
    let tmp = dir.join(IN_USE_TMP);
    let file = fsutil::create_new_file(&tmp, 0o600).ok()?;
    if file.try_lock().is_ok()
        && fsutil::retry_transient(|| std::fs::rename(&tmp, dir.join(IN_USE_FILE))).is_ok()
    {
        return Some(file);
    }
    drop(file);
    let _ = std::fs::remove_file(&tmp);
    None
}

/// [`remove_leftovers`] の結果の件数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Cleanup {
    /// 消した残り。
    pub removed: usize,
    /// ほかの evorag が使っている (か、使っていないと言い切れない) ので残した写し。
    pub in_use: usize,
    /// 消そうとして消せなかった残り。
    pub failed: usize,
}

/// OS の一時のフォルダ ([`std::env::temp_dir`]) の直下の、残った写しを消す (03 §2.3)。失敗しても止めない
/// (件数をログに書く。パスは書かない)。
pub fn remove_leftovers() -> Cleanup {
    remove_leftovers_in(&std::env::temp_dir())
}

/// `base` の直下の、残った写しを消す ([`remove_leftovers`])。
pub fn remove_leftovers_in(base: &Path) -> Cleanup {
    let out = remove_leftovers_at(base, SystemTime::now());
    if out.failed > 0 {
        // パスは利用者の名前を含みうるので、ログには出さない (NFR-502)。
        tracing::warn!(
            removed = out.removed,
            failed = out.failed,
            "some leftover temporary copies could not be removed"
        );
    } else if out.removed > 0 {
        tracing::info!(removed = out.removed, "removed leftover temporary copies");
    }
    out
}

fn remove_leftovers_at(base: &Path, now: SystemTime) -> Cleanup {
    let mut out = Cleanup::default();
    let Ok(entries) = std::fs::read_dir(base) else {
        return out;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str().and_then(parse_name) else {
            continue;
        };
        let path = entry.path();
        // リンク・リパースポイントはたどらず、触れない。
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if fsutil::is_link_or_reparse_point(&meta)
            || !meta.is_dir()
            || !owned_by_current_user(&path, &meta)
        {
            continue;
        }
        // 自分のプロセスの写しには触れない (落とすときに自分で消す)。
        if name.pid == std::process::id() || !unused(&path, &name, &meta, now) {
            out.in_use += 1;
            continue;
        }
        // std の remove_dir_all は、中のリンクの先をたどらない (リンクそのものを消す)。
        match std::fs::remove_dir_all(&path) {
            Ok(()) => out.removed += 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => out.failed += 1,
        }
    }
    out
}

/// 名前から読んだ、写しを作ったプロセスと時刻。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Name {
    pid: u32,
    created: SystemTime,
}

/// `evorag-<種類>-<PID>-<時刻>-<連番>` (どれも 10 進の数字だけ。PID は 0 でない) に正確に合えば、その中身。
fn parse_name(name: &str) -> Option<Name> {
    let rest = CopyKind::ALL
        .iter()
        .find_map(|k| name.strip_prefix(k.prefix()))?;
    let mut fields = rest.split('-');
    let (pid, nanos, seq) = (fields.next()?, fields.next()?, fields.next()?);
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if fields.next().is_some() || ![pid, nanos, seq].into_iter().all(digits) {
        return None;
    }
    seq.parse::<u64>().ok()?;
    let pid: u32 = pid.parse().ok().filter(|&p| p != 0)?;
    let nanos: u64 = nanos.parse().ok()?;
    Some(Name {
        pid,
        created: UNIX_EPOCH + Duration::from_nanos(nanos),
    })
}

/// 使われていない残りか。
///
/// - 印があれば、ロックが取れたら残り、ほかが持っていれば使っている (取れたロックはすぐ放す)。印はあるのに開けない・
///   ロックを確かめられない (ロックに対応しないネットワークのファイルシステムなど) ときは、PID を使わずに時刻だけで
///   見る (一時のフォルダを共有する別の機械のプロセスの PID は、この機械では無いと見えるため)。
/// - 印が無ければ、PID のプロセスが無いか、時刻が古いか。
fn unused(dir: &Path, name: &Name, meta: &std::fs::Metadata, now: SystemTime) -> bool {
    match open_marker(&dir.join(IN_USE_FILE)) {
        Ok(marker) => match marker.try_lock() {
            Ok(()) => return true,
            Err(TryLockError::WouldBlock) => return false,
            Err(TryLockError::Error(_)) => {}
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if pid::gone(name.pid) {
                return true;
            }
        }
        Err(_) => {}
    }
    stale(name.created, meta.modified().ok(), now)
}

/// 片付けで印を開く。読み書きで開く (NFS の `flock` の代わりの `fcntl` の書き込みのロックは、読むだけの取っ手では
/// 取れないため)。Unix ではリンクをたどらず (`O_NOFOLLOW`)、FIFO などで止まらない (`O_NONBLOCK`)。
fn open_marker(path: &Path) -> io::Result<File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    o.open(path)
}

/// 名前の時刻と更新時刻のどちらからも [`STALE_AFTER`] を過ぎたか (未来の時刻は過ぎていないとみなす)。
fn stale(created: SystemTime, modified: Option<SystemTime>, now: SystemTime) -> bool {
    let newest = modified.map_or(created, |m| m.max(created));
    now.duration_since(newest).is_ok_and(|d| d > STALE_AFTER)
}

/// Unix: 持ち主が実効の利用者で、ほかに権限を許していない (写しのフォルダは 0700 で作る)。
#[cfg(unix)]
fn owned_by_current_user(_path: &Path, meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    meta.uid() == fsutil::effective_uid() && meta.permissions().mode() & 0o077 == 0
}

/// Windows: 持ち主の SID ではなく DACL で見る (写しのフォルダには、今の利用者だけを許す DACL を付けている。管理者
/// として動いたときの持ち主は Administrators になりうる)。ACL を持たない置き場所では確かめられないので、消さない。
#[cfg(windows)]
fn owned_by_current_user(path: &Path, _meta: &std::fs::Metadata) -> bool {
    fsutil::acl_applicable(path).unwrap_or(false) && fsutil::is_private(path).unwrap_or(false)
}

/// プロセスが無いことの確かめ。
mod pid {
    /// PID `pid` のプロセスが無いと言い切れるか (権限が無く確かめられないときは偽)。
    #[cfg(unix)]
    pub fn gone(pid: u32) -> bool {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        if pid <= 0 {
            return false;
        }
        // SAFETY: シグナル 0 はシグナルを送らず、プロセスがあるかと権限だけを確かめる (POSIX の kill)。
        let rc = unsafe { libc::kill(pid, 0) };
        rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    }

    #[cfg(windows)]
    pub fn gone(pid: u32) -> bool {
        use std::ffi::c_void;

        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const STILL_ACTIVE: u32 = 259;
        const ERROR_INVALID_PARAMETER: i32 = 87;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
            fn GetExitCodeProcess(process: *mut c_void, code: *mut u32) -> i32;
            fn CloseHandle(handle: *mut c_void) -> i32;
        }

        // SAFETY: 引数はどれも値で、失敗すれば NULL を返すだけ。
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            // その PID のプロセスが無いときは ERROR_INVALID_PARAMETER。権限の拒否はプロセスがある。
            return std::io::Error::last_os_error().raw_os_error() == Some(ERROR_INVALID_PARAMETER);
        }
        let mut code = 0u32;
        // SAFETY: handle は OpenProcess が返した有効なハンドルで、code は書ける u32 を指す。
        let ok = unsafe { GetExitCodeProcess(handle, &raw mut code) };
        // SAFETY: OpenProcess が返したハンドルを 1 回だけ閉じる。
        unsafe { CloseHandle(handle) };
        // 終わったプロセス (ほかがハンドルを持っていて残っている) は、終了コードが STILL_ACTIVE でない。
        ok != 0 && code != STILL_ACTIVE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    /// 終わったプロセスの PID (子のプロセスを動かして待つ)。
    fn dead_pid() -> u32 {
        #[cfg(windows)]
        let mut cmd = std::process::Command::new("cmd");
        #[cfg(windows)]
        cmd.args(["/C", "exit 0"]);
        #[cfg(unix)]
        let mut cmd = std::process::Command::new("true");
        let mut child = cmd.spawn().expect("spawn a child process");
        let pid = child.id();
        child.wait().expect("wait for the child");
        drop(child);
        pid
    }

    /// 動いている、ほかのプロセス (標準入力を待つ子のプロセス)。落とすと止める。
    struct LiveChild(std::process::Child);

    impl LiveChild {
        fn spawn() -> Self {
            #[cfg(windows)]
            let mut cmd = std::process::Command::new("cmd");
            #[cfg(windows)]
            cmd.args(["/C", "pause"]);
            #[cfg(unix)]
            let mut cmd = std::process::Command::new("cat");
            cmd.stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null());
            Self(cmd.spawn().expect("spawn a child process"))
        }

        fn pid(&self) -> u32 {
            self.0.id()
        }
    }

    impl Drop for LiveChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// 写しの残りのフォルダを、印なしで作る (中に DB の代わりのファイルを置く)。
    fn leftover(base: &Path, kind: CopyKind, pid: u32, created: SystemTime) -> PathBuf {
        let nanos = created.duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = base.join(format!("{}{pid}-{nanos}-0", kind.prefix()));
        fsutil::create_private_dir_new(&path).unwrap();
        std::fs::write(path.join("evorag.redb"), b"conversation").unwrap();
        path
    }

    /// 写しの元のデータ根の代わり (一時のフォルダの外)。
    fn data_root() -> crate::testutil::TempDir {
        crate::testutil::TempDir::new("temp-copy-root")
    }

    #[test]
    fn only_the_exact_name_pattern_is_recognised() {
        let ok = parse_name("evorag-probe-12-1700000000000000000-3").unwrap();
        assert_eq!(ok.pid, 12);
        assert_eq!(
            ok.created,
            UNIX_EPOCH + Duration::from_nanos(1_700_000_000_000_000_000)
        );
        assert!(parse_name("evorag-deep-1-2-3").is_some());
        for bad in [
            "evorag-probe-1-2",
            "evorag-probe-1-2-3-4",
            "evorag-probe-+1-2-3",
            "evorag-probe-0-2-3",
            "evorag-probe-1--3",
            "evorag-probe-1-2-3.tmp",
            "evorag-probe-99999999999-2-3",
            "evorag-test-probe-1-2-3",
            "evorag-logs-1",
            "Evorag-probe-1-2-3",
            "evorag-probe-１-2-3",
        ] {
            assert_eq!(parse_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn staleness_counts_from_the_newer_of_the_name_and_the_folder_times() {
        let now = UNIX_EPOCH + 100 * DAY;
        let old = now - 2 * DAY;
        assert!(stale(old, Some(old), now));
        assert!(stale(old, None, now));
        assert!(!stale(old, Some(now), now), "touched recently");
        assert!(!stale(now, Some(old), now), "named recently");
        assert!(!stale(now + DAY, None, now), "a time in the future");
    }

    #[test]
    fn live_processes_are_alive_and_a_finished_child_is_gone() {
        assert!(!pid::gone(std::process::id()));
        let child = LiveChild::spawn();
        assert!(!pid::gone(child.pid()));
        assert!(pid::gone(dead_pid()));
    }

    /// 写しのフォルダは所有者だけの権限で、作るとすぐに印のロックを持つ。ロックを持つ間は、名前の PID が無くても
    /// 古くても使っているとみなす。自分のプロセスの写しは片付けで見ない。落とすと消える。
    ///
    /// verifies: 03 §2.3 (作り方と使っている写しの見分け), AC-NFR-503-1 (所有者だけの権限)
    #[test]
    fn a_copy_in_use_is_kept_and_removed_when_dropped() {
        let base = crate::testutil::TempDir::new("temp-copy-in-use");
        let root = data_root();
        let copy = TempCopyDir::create_in(base.path(), CopyKind::Probe, root.path()).unwrap();
        let path = copy.path().to_path_buf();
        assert!(fsutil::is_private(&path).unwrap());
        assert!(path.join(IN_USE_FILE).is_file());
        assert!(!path.join(IN_USE_TMP).exists());
        std::fs::write(path.join("evorag.redb"), b"conversation").unwrap();

        let later = SystemTime::now() + 2 * DAY;
        let meta = std::fs::symlink_metadata(&path).unwrap();
        let as_if_dead = Name {
            pid: dead_pid(),
            created: UNIX_EPOCH,
        };
        assert!(!unused(&path, &as_if_dead, &meta, later), "the lock wins");
        let out = remove_leftovers_at(base.path(), later);
        assert_eq!((out.in_use, out.removed), (1, 0), "{out:?}");
        assert!(path.join("evorag.redb").is_file());

        drop(copy);
        assert!(!path.exists());
    }

    /// 写しは、データ根の中 (同じを含む) や、確かめられない置き場所には作らない。
    ///
    /// verifies: 03 §2.3 (置き場所)
    #[test]
    fn a_copy_is_never_made_inside_the_data_root() {
        let root = data_root();
        let sub = root.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        for base in [root.path(), sub.as_path()] {
            let err = TempCopyDir::create_in(base, CopyKind::Deep, root.path()).unwrap_err();
            assert_eq!(
                err.to_string(),
                "the temporary folder is inside the data root"
            );
        }
        let absent = root.path().join("absent");
        assert!(TempCopyDir::create_in(&absent, CopyKind::Deep, root.path()).is_err());
        assert_eq!(std::fs::read_dir(&sub).unwrap().count(), 0);
        let elsewhere = crate::testutil::TempDir::new("temp-copy-elsewhere");
        assert!(TempCopyDir::create_in(elsewhere.path(), CopyKind::Deep, root.path()).is_ok());
    }

    /// 印のロックが外れた写し (作ったプロセスが終わった) は、名前の PID のプロセスが動いていても消す。
    ///
    /// verifies: 03 §2.3 (残りの片付け)
    #[test]
    fn a_copy_whose_marker_is_not_locked_is_removed() {
        let base = crate::testutil::TempDir::new("temp-copy-unlocked");
        let child = LiveChild::spawn();
        let path = leftover(base.path(), CopyKind::Deep, child.pid(), SystemTime::now());
        std::fs::write(path.join(IN_USE_FILE), b"").unwrap();
        let out = remove_leftovers_in(base.path());
        assert_eq!(out.removed, 1, "{out:?}");
        assert!(!path.exists());
    }

    /// 印はあるのにロックを確かめられない (ここでは開けない) ときは、PID を見ずに時刻だけで見る (一時のフォルダを
    /// 共有する別の機械の写しを消さないため)。
    ///
    /// verifies: 03 §2.3 (残りの片付け)
    #[test]
    fn a_copy_whose_marker_cannot_be_checked_is_judged_by_age_only() {
        let base = crate::testutil::TempDir::new("temp-copy-unchecked");
        let now = SystemTime::now();
        let path = leftover(base.path(), CopyKind::Probe, dead_pid(), now);
        std::fs::create_dir(path.join(IN_USE_FILE)).unwrap();
        let out = remove_leftovers_at(base.path(), now);
        assert_eq!((out.in_use, out.removed), (1, 0), "{out:?}");
        let out = remove_leftovers_at(base.path(), now + 2 * DAY);
        assert_eq!(out.removed, 1, "{out:?}");
        assert!(!path.exists());
    }

    /// 印の無い残りは、PID のプロセスが無ければ消し、動いていれば一日を過ぎるまで残す。自分の PID の写しには、
    /// 古くても触れない。
    ///
    /// verifies: 03 §2.3 (残りの片付け)
    #[test]
    fn a_copy_without_a_marker_is_judged_by_its_process_and_age() {
        let base = crate::testutil::TempDir::new("temp-copy-unmarked");
        let now = SystemTime::now();
        let child = LiveChild::spawn();
        let dead = leftover(base.path(), CopyKind::Probe, dead_pid(), now);
        let live = leftover(base.path(), CopyKind::Deep, child.pid(), now);
        let own = leftover(base.path(), CopyKind::Deep, std::process::id(), UNIX_EPOCH);

        let out = remove_leftovers_at(base.path(), now);
        assert_eq!((out.removed, out.in_use), (1, 2), "{out:?}");
        assert!(!dead.exists());
        assert!(live.join("evorag.redb").is_file());

        let out = remove_leftovers_at(base.path(), now + 2 * DAY);
        assert_eq!((out.removed, out.in_use), (1, 1), "{out:?}");
        assert!(!live.exists());
        assert!(
            own.join("evorag.redb").is_file(),
            "our own copy is ours to remove"
        );
    }

    /// 消す写しの中のリンク (ジャンクション・シンボリックリンク) の先と、ハードリンクの相方は残る。
    ///
    /// verifies: 03 §2.3 (消すもの: 中のリンクの先をたどらない)
    #[test]
    fn links_inside_a_leftover_are_not_followed() {
        let base = crate::testutil::TempDir::new("temp-copy-inner-links");
        let outside = crate::testutil::TempDir::new("temp-copy-inner-links-outside");
        let target = outside.path().join("keep");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("data"), b"keep").unwrap();
        let partner = outside.path().join("partner");
        std::fs::write(&partner, b"partner").unwrap();

        let path = leftover(base.path(), CopyKind::Deep, dead_pid(), SystemTime::now());
        assert!(
            make_dir_link(&target, &path.join("link")),
            "a link was made"
        );
        std::fs::hard_link(&partner, path.join("hard")).unwrap();

        let out = remove_leftovers_in(base.path());
        assert_eq!(out.removed, 1, "{out:?}");
        assert!(!path.exists());
        assert_eq!(std::fs::read(target.join("data")).unwrap(), b"keep");
        assert_eq!(std::fs::read(&partner).unwrap(), b"partner");
    }

    /// 所有者だけの権限でないフォルダ (ほかの利用者が作った・権限を広げた) は、名前が合い PID が無くても消さない。
    ///
    /// verifies: 03 §2.3 (消すもの: 今の利用者のもの)
    #[test]
    fn a_folder_that_others_may_use_is_left_alone() {
        let base = crate::testutil::TempDir::new("temp-copy-shared");
        let path = leftover(base.path(), CopyKind::Probe, dead_pid(), SystemTime::now());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(windows)]
        {
            // Users (S-1-5-32-545) に読む権限を足す。
            let ok = std::process::Command::new("icacls")
                .arg(&path)
                .args(["/grant", "*S-1-5-32-545:(OI)(CI)R"])
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(ok.success());
        }
        let out = remove_leftovers_at(base.path(), SystemTime::now() + 2 * DAY);
        assert_eq!(out, Cleanup::default());
        assert!(path.join("evorag.redb").is_file());
    }

    /// 名前が合わないもの・フォルダでないもの・名前の合うリンクには触れない。リンクの先は、たどれば消す条件に
    /// 当たるフォルダ (所有者だけの権限・印なし・PID が無い) にしてある。
    ///
    /// verifies: 03 §2.3 (消さないもの)
    #[test]
    fn other_names_files_and_links_are_left_alone() {
        let base = crate::testutil::TempDir::new("temp-copy-others");
        let dead = dead_pid();
        let now = SystemTime::now();
        let nanos = now.duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let others = [
            format!("evorag-probe-{dead}-{nanos}"),
            format!("evorag-probe-{dead}-{nanos}-0-x"),
            format!("evorag-other-{dead}-{nanos}-0"),
        ];
        for name in &others {
            fsutil::create_private_dir_new(&base.path().join(name)).unwrap();
        }
        let file = base.path().join(format!("evorag-probe-{dead}-{nanos}-1"));
        std::fs::write(&file, b"x").unwrap();

        let target_parent = crate::testutil::TempDir::new("temp-copy-link-target");
        let target = leftover(target_parent.path(), CopyKind::Deep, dead, now);
        let link = base.path().join(format!("evorag-deep-{dead}-{nanos}-2"));
        assert!(make_dir_link(&target, &link), "a link was made");

        let out = remove_leftovers_at(base.path(), now + 2 * DAY);
        assert_eq!(out, Cleanup::default());
        for name in &others {
            assert!(base.path().join(name).is_dir(), "{name}");
        }
        assert!(file.is_file());
        assert!(std::fs::symlink_metadata(&link).is_ok(), "the link is kept");
        assert_eq!(
            std::fs::read(target.join("evorag.redb")).unwrap(),
            b"conversation"
        );
    }

    /// フォルダへのリンクを作る (Unix はシンボリックリンク、Windows は権限の要らないジャンクション)。作れなければ偽。
    fn make_dir_link(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(windows)]
        {
            std::process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(link)
                .arg(target)
                .stdout(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
                && std::fs::symlink_metadata(link).is_ok()
        }
    }

    #[test]
    fn a_missing_base_folder_is_not_an_error() {
        let base = crate::testutil::TempDir::new("temp-copy-missing");
        assert_eq!(
            remove_leftovers_in(&base.path().join("absent")),
            Cleanup::default()
        );
    }

    /// 写しのファイルをほかが一瞬掴んでいても (Windows の共有の違反)、落とすときに試し直して消す。
    #[cfg(windows)]
    #[test]
    fn dropping_a_copy_waits_for_a_file_held_for_a_moment() {
        use std::os::windows::fs::OpenOptionsExt;

        let base = crate::testutil::TempDir::new("temp-copy-held");
        let root = crate::testutil::TempDir::new("temp-copy-held-root");
        let dir = TempCopyDir::create_in(base.path(), CopyKind::Deep, root.path()).expect("a copy");
        let path = dir.path().to_path_buf();
        let file = path.join("evorag.redb");
        std::fs::write(&file, b"x").expect("write");
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&file)
            .expect("hold the file");
        let holder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(held);
        });
        drop(dir);
        holder.join().expect("the holder");
        assert!(!path.exists());
    }
}
