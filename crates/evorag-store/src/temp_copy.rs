//! データ根の外の一時の写し (03 §2.3): 作り方と、異常終了で残った写しの片付け。
//!
//! 写しは会話を含む DB のファイルなので、OS の一時のフォルダの直下に、所有者だけの権限のフォルダ
//! `evorag-<種類>-<PID>-<時刻>-<連番>` を作って置く ([`TempCopyDir`])。作ったらすぐに、中に印のファイル
//! ([`IN_USE_FILE`]) を作って OS のロックを持ち、写しを消すまで放さない (ロックを持ったまま印の名前に改名するので、
//! 印があってロックの無い隙が無い)。正しく終われば写しのフォルダを消す。
//!
//! 強制終了・電源断で残ったフォルダは、次の起動と `reset` が [`remove_leftovers`] で消す。消すのは、名前が上の形に
//! 正確に合い、リンク・リパースポイントでない今の利用者のフォルダで、使われていないものだけ: 印があればそのロックが
//! 取れる (作ったプロセスが終わった) もの、印が無ければ (印を作る前に止まった・印を作らない前の版が作った) 名前の
//! PID のプロセスが無いか、名前の時刻とフォルダの更新時刻から [`STALE_AFTER`] を過ぎたもの。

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
    /// OS の一時のフォルダ ([`std::env::temp_dir`]) の直下に作る。
    ///
    /// # Errors
    /// フォルダを作れないとき (既にある・権限を付けられないを含む)。
    pub fn create(kind: CopyKind) -> io::Result<Self> {
        Self::create_in(&std::env::temp_dir(), kind)
    }

    /// `base` の直下に、所有者だけの権限のフォルダを新しく作り、印のロックを取る。
    ///
    /// # Errors
    /// フォルダを作れないとき (既にある・権限を付けられないを含む)。
    pub fn create_in(base: &Path, kind: CopyKind) -> io::Result<Self> {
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
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// 印のファイルを途中の名前で作ってロックを取り、印の名前に改名する。できなければ印を残さない。
fn lock_marker(dir: &Path) -> Option<File> {
    let tmp = dir.join(IN_USE_TMP);
    let file = fsutil::create_new_file(&tmp, 0o600).ok()?;
    if file.try_lock().is_ok() && std::fs::rename(&tmp, dir.join(IN_USE_FILE)).is_ok() {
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
        if !unused(&path, &name, &meta, now) {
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

/// 使われていない残りか。印があれば、そのロックが取れるか (取れたらすぐ放す)。印が無い・ロックを確かめられない
/// ときは、PID のプロセスが無いか、古いか。
fn unused(dir: &Path, name: &Name, meta: &std::fs::Metadata, now: SystemTime) -> bool {
    if let Ok(marker) = fsutil::open_nofollow(&dir.join(IN_USE_FILE)) {
        match marker.try_lock() {
            Ok(()) => return true,
            Err(TryLockError::WouldBlock) => return false,
            Err(TryLockError::Error(_)) => {}
        }
    }
    if name.pid != std::process::id() && pid::gone(name.pid) {
        return true;
    }
    stale(name.created, meta.modified().ok(), now)
}

/// 名前の時刻と更新時刻のどちらからも [`STALE_AFTER`] を過ぎたか (未来の時刻は過ぎていないとみなす)。
fn stale(created: SystemTime, modified: Option<SystemTime>, now: SystemTime) -> bool {
    let newest = modified.map_or(created, |m| m.max(created));
    now.duration_since(newest).is_ok_and(|d| d > STALE_AFTER)
}

#[cfg(unix)]
fn owned_by_current_user(_path: &Path, meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.uid() == fsutil::effective_uid()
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

    /// 写しの残りのフォルダを、印なしで作る (中に DB の代わりのファイルを置く)。
    fn leftover(base: &Path, kind: CopyKind, pid: u32, created: SystemTime) -> PathBuf {
        let nanos = created.duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = base.join(format!("{}{pid}-{nanos}-0", kind.prefix()));
        fsutil::create_private_dir_new(&path).unwrap();
        std::fs::write(path.join("evorag.redb"), b"conversation").unwrap();
        path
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
    fn the_current_process_is_alive_and_a_finished_child_is_gone() {
        assert!(!pid::gone(std::process::id()));
        assert!(pid::gone(dead_pid()));
    }

    /// 写しのフォルダは所有者だけの権限で、作るとすぐに印のロックを持つ。使っている間は片付けで消えず、落とすと消える。
    ///
    /// verifies: 03 §2.3 (作り方と使っている写しの見分け), AC-NFR-503-1 (所有者だけの権限)
    #[test]
    fn a_copy_in_use_is_kept_and_removed_when_dropped() {
        let base = crate::testutil::TempDir::new("temp-copy-in-use");
        let copy = TempCopyDir::create_in(base.path(), CopyKind::Probe).unwrap();
        let path = copy.path().to_path_buf();
        assert!(fsutil::is_private(&path).unwrap());
        assert!(path.join(IN_USE_FILE).is_file());
        assert!(!path.join(IN_USE_TMP).exists());
        std::fs::write(path.join("evorag.redb"), b"conversation").unwrap();

        // 一日後とみなしても、ロックを持つ間は使っている。
        let later = SystemTime::now() + 2 * DAY;
        let out = remove_leftovers_at(base.path(), later);
        assert_eq!(out.in_use, 1, "{out:?}");
        assert_eq!(out.removed, 0);
        assert!(path.join("evorag.redb").is_file());

        drop(copy);
        assert!(!path.exists());
    }

    /// 印のロックが外れた写し (作ったプロセスが終わった) は、名前の PID に関わらず消す。
    ///
    /// verifies: 03 §2.3 (残りの片付け)
    #[test]
    fn a_copy_whose_marker_is_not_locked_is_removed() {
        let base = crate::testutil::TempDir::new("temp-copy-unlocked");
        let path = leftover(
            base.path(),
            CopyKind::Deep,
            std::process::id(),
            SystemTime::now(),
        );
        std::fs::write(path.join(IN_USE_FILE), b"").unwrap();
        let out = remove_leftovers_in(base.path());
        assert_eq!(out.removed, 1, "{out:?}");
        assert!(!path.exists());
    }

    /// 印の無い残りは、PID のプロセスが無ければ消し、動いていれば一日を過ぎるまで残す。
    ///
    /// verifies: 03 §2.3 (残りの片付け)
    #[test]
    fn a_copy_without_a_marker_is_judged_by_its_process_and_age() {
        let base = crate::testutil::TempDir::new("temp-copy-unmarked");
        let now = SystemTime::now();
        let dead = leftover(base.path(), CopyKind::Probe, dead_pid(), now);
        let live = leftover(base.path(), CopyKind::Deep, std::process::id(), now);

        let out = remove_leftovers_at(base.path(), now);
        assert_eq!((out.removed, out.in_use), (1, 1), "{out:?}");
        assert!(!dead.exists());
        assert!(live.join("evorag.redb").is_file());

        let out = remove_leftovers_at(base.path(), now + 2 * DAY);
        assert_eq!(out.removed, 1, "{out:?}");
        assert!(!live.exists());
    }

    /// 名前が合わないもの・フォルダでないもの・リンクには触れない (リンクの先もたどらない)。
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
            std::fs::create_dir(base.path().join(name)).unwrap();
        }
        let file = base.path().join(format!("evorag-probe-{dead}-{nanos}-1"));
        std::fs::write(&file, b"x").unwrap();

        // リンクの先は、ほかの場所の大事なフォルダ。
        let target_parent = crate::testutil::TempDir::new("temp-copy-link-target");
        let target = target_parent.path().join("keep");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("data"), b"keep").unwrap();
        let link = base.path().join(format!("evorag-deep-{dead}-{nanos}-2"));
        let linked = make_dir_link(&target, &link);

        let out = remove_leftovers_at(base.path(), now + 2 * DAY);
        assert_eq!(out, Cleanup::default());
        for name in &others {
            assert!(base.path().join(name).is_dir(), "{name}");
        }
        assert!(file.is_file());
        assert_eq!(std::fs::read(target.join("data")).unwrap(), b"keep");
        if linked {
            assert!(std::fs::symlink_metadata(&link).is_ok(), "the link is kept");
        }
    }

    /// フォルダへのリンクを作る (Unix はシンボリックリンク、Windows は権限の要らないジャンクション)。作れなければ偽。
    fn make_dir_link(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).unwrap();
            true
        }
        #[cfg(windows)]
        {
            std::process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(link)
                .arg(target)
                .output()
                .is_ok_and(|o| o.status.success())
                && link.exists()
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
}
