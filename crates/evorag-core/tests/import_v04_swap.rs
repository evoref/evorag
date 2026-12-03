//! `import-v04` の入れ替えと、止まった取り込みの続き・片付け (03 §12.4 の「入れ替え」・「改名の前の比べ」、FR-219)。
//!
//! 見本 `tests/fixtures/db/0.4.0/root` を一時のフォルダの `evorag` に写して使う。強制終了は、止まった後の状態
//! (照合の後・2 つの改名の間・書いている途中) をファイルの操作で作って確かめる (どの段で止まっても、残るのは
//! これらの状態のどれかなので)。
//!
//! verifies: 09 §3.6 (`import-v04` の途中の強制終了)

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use evorag_core::import_v04::{
    Finished, ImportError, ImportOptions, Imported, Plan, Resumed, import_and_swap,
    resume_on_startup, run,
};
use evorag_memory::kinds_v05;
use evorag_store::import_v04::{Refusal, import_dir};
use evorag_store::inspect::inspect_collect;
use evorag_store::location::Verdict;
use evorag_store::lock::DataRootLock;
use evorag_store::root_probe::{MetaRead, Repair, read_meta_probed};
use evorag_store::testutil::{
    TempDir, raw_create_empty_db, raw_hold_db, raw_remove_meta, raw_set_meta,
};
use evorag_store::{DB_FILE, meta};
use evorag_types::{ManualClock, Timestamp, UuidV7Gen};

const NOW: i64 = 1_795_000_000_000;

fn fixture_root() -> PathBuf {
    let dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    dir.join("../../tests/fixtures/db/0.4.0/root")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create the copy");
    for e in std::fs::read_dir(from).expect("read the fixture") {
        let e = e.expect("an entry");
        let target = to.join(e.file_name());
        if e.file_type().expect("a file type").is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            std::fs::copy(e.path(), &target).expect("copy a file");
        }
    }
}

fn copied_fixture(label: &str) -> (TempDir, PathBuf) {
    let tmp = TempDir::new(label);
    let root = tmp.path().join("evorag");
    copy_dir(&fixture_root(), &root);
    (tmp, root)
}

fn options_at(root: &Path, now: i64) -> ImportOptions {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(now)));
    ImportOptions {
        old_root: root.to_path_buf(),
        evorag_version: "0.5.0".into(),
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, 7)),
        location: |_| Verdict::Ok,
        allow_unsafe_location: false,
        before_verify: None,
        swap_hooks: Default::default(),
    }
}

fn options(root: &Path) -> ImportOptions {
    options_at(root, NOW)
}

/// データ根のファイルの (大きさ・更新時刻・中身)。ロックのファイルは除く (03 §12.4 の「読み方」)。
fn files(root: &Path) -> BTreeMap<String, (u64, std::time::SystemTime, Vec<u8>)> {
    files_except(root, &[])
}

/// [`files`] の、`skip` に挙げた相対パスのファイルも除くもの。
fn files_except(
    root: &Path,
    skip: &[&str],
) -> BTreeMap<String, (u64, std::time::SystemTime, Vec<u8>)> {
    fn walk(
        base: &Path,
        dir: &Path,
        skip: &[&str],
        out: &mut BTreeMap<String, (u64, std::time::SystemTime, Vec<u8>)>,
    ) {
        for e in std::fs::read_dir(dir).expect("read a directory") {
            let path = e.expect("an entry").path();
            if path.is_dir() {
                walk(base, &path, skip, out);
                continue;
            }
            let rel = path
                .strip_prefix(base)
                .expect("under the base")
                .to_string_lossy()
                .replace('\\', "/");
            if ["lock", "lock.pid", "lock.pid.tmp"].contains(&rel.as_str())
                || skip.contains(&rel.as_str())
            {
                continue;
            }
            let m = std::fs::metadata(&path).expect("metadata");
            out.insert(
                rel,
                (
                    m.len(),
                    m.modified().expect("a modified time"),
                    std::fs::read(&path).expect("read"),
                ),
            );
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, skip, &mut out);
    out
}

fn meta_of(root: &Path) -> BTreeMap<String, String> {
    inspect_collect(root, kinds_v05(), None, &[])
        .expect("inspect")
        .meta
}

/// 照合まで済ませて止まった (1 つ目の改名の前に強制終了した) 状態を作る。改名の後の古い根のパスを返す。
fn stop_after_verification(old: &Path) -> PathBuf {
    let Imported {
        renamed_old_root,
        old_root_lock,
        new_root_lock,
        ..
    } = run(&options(old)).unwrap_or_else(|e| panic!("import failed: {e}"));
    drop((old_root_lock, new_root_lock));
    renamed_old_root
}

/// 何でも y と答え、問いを記録する。
fn yes(asked: &mut Vec<String>) -> impl FnMut(&Plan<'_>) -> bool + '_ {
    |p| {
        asked.push(match p {
            Plan::Import { redo, .. } => format!("import redo={redo}"),
            Plan::Continue { .. } => "continue".to_owned(),
            _ => "other".to_owned(),
        });
        true
    }
}

fn import_yes(old: &Path) -> (Finished, Vec<String>) {
    let mut asked = Vec::new();
    let done = import_and_swap(&options(old), &mut yes(&mut asked))
        .unwrap_or_else(|e| panic!("import-v04 failed: {e}"));
    (done, asked)
}

/// 入れ替えた後の形: 元の名前に新しい根 (形式の版 0.5、照合の結果あり)、改名した古い根は無傷、`.v05-import` は無い。
fn assert_swapped(
    root: &Path,
    renamed: &Path,
    before: &BTreeMap<String, (u64, std::time::SystemTime, Vec<u8>)>,
) {
    let m = meta_of(root);
    assert_eq!(m.get(meta::FORMAT_VERSION).map(String::as_str), Some("0.5"));
    assert!(m.contains_key(meta::IMPORT_REPORT));
    let source: serde_json::Value =
        serde_json::from_str(&m[meta::IMPORT_SOURCE]).expect("import.source");
    assert_eq!(
        source["path"].as_str().map(PathBuf::from).as_deref(),
        Some(renamed),
        "import.source names the renamed old root"
    );
    assert_eq!(&files(renamed), before, "the old root is intact");
    assert!(!import_dir(root).expect("a named root").exists());
}

/// 取り込みが通ると、古い根を `<名前>-v0.4-<UTC>` に、新しい根を元の名前に改名する。問いは 1 度だけ。
///
/// verifies: AC-FR-219-3
#[test]
fn the_import_swaps_the_new_root_into_the_original_name() {
    let (_tmp, old) = copied_fixture("swap-ok");
    let before = files(&old);
    let (done, asked) = import_yes(&old);
    assert_eq!(asked, vec!["import redo=false"]);
    assert_eq!(done.root, std::path::absolute(&old).expect("absolute"));
    assert!(
        done.renamed_old_root
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("evorag-v0.4-")),
        "{}",
        done.renamed_old_root.display()
    );
    assert!(done.report.is_some());
    assert!(!done.redone);
    // 新しい根のロックを返す (TUI がそのまま続けるため)。
    assert!(matches!(
        DataRootLock::acquire(&old),
        Err(evorag_store::lock::LockError::InUse { .. })
    ));
    let renamed = done.renamed_old_root.clone();
    drop(done);
    assert_swapped(&old, &renamed, &before);
    // 入れ替えた後の根は、もう取り込まない (取り込みは要らないと示して 1)。
    let err =
        import_and_swap(&options(&old), &mut |_: &Plan<'_>| true).expect_err("already imported");
    assert!(
        matches!(err, ImportError::Refused(Refusal::NewerFormat { .. })),
        "{err}"
    );
    assert_eq!(err.exit_code(), 1);
    assert!(matches!(resume_on_startup(&old), Ok(Resumed::Nothing)));
}

/// 確認で y 以外を答えると、何も変えずに 1 で終わる。
#[test]
fn declining_changes_nothing() {
    let (_tmp, old) = copied_fixture("swap-declined");
    let before = files(&old);
    let err = import_and_swap(&options(&old), &mut |_: &Plan<'_>| false).expect_err("declined");
    assert!(matches!(err, ImportError::Declined));
    assert_eq!(err.exit_code(), 1);
    assert_eq!(files(&old), before);
    assert!(!import_dir(&old).expect("named").exists());
}

/// 照合の後 (1 つ目の改名の前) に止まったら、次の `import-v04` が比べてから入れ替えを続ける。
///
/// verifies: AC-FR-219-3
#[test]
fn a_swap_stopped_before_the_first_rename_is_continued_by_the_next_import() {
    let (_tmp, old) = copied_fixture("swap-before-first");
    let before = files(&old);
    let renamed = stop_after_verification(&old);
    assert_eq!(files(&old), before);
    let mut asked = Vec::new();
    let done = import_and_swap(&options_at(&old, NOW + 60_000), &mut yes(&mut asked))
        .expect("continue the swap");
    assert_eq!(asked, vec!["continue"]);
    assert!(done.report.is_none());
    // 前の取り込みが決めた名前に改名する (後の時刻の名前にしない)。
    assert_eq!(done.renamed_old_root, renamed);
    drop(done);
    assert_swapped(&old, &renamed, &before);
}

/// 照合の後に止まったら、次の起動も入れ替えを続ける (尋ねない)。
///
/// verifies: AC-FR-219-3
#[test]
fn a_swap_stopped_before_the_first_rename_is_continued_at_startup() {
    let (_tmp, old) = copied_fixture("swap-startup-first");
    let before = files(&old);
    let renamed = stop_after_verification(&old);
    match resume_on_startup(&old).expect("resume") {
        Resumed::Swapped {
            renamed_old_root,
            new_root_lock,
        } => {
            assert_eq!(renamed_old_root, renamed);
            drop(new_root_lock);
        }
        other => panic!("expected a swap, got {other:?}"),
    }
    assert_swapped(&old, &renamed, &before);
}

/// 2 つの改名の間に止まったら (元の名前のフォルダが無く、`.v05-import` に照合の結果がある)、次の起動と次の
/// `import-v04` が 2 つ目の改名を続ける。
///
/// verifies: AC-FR-219-3
#[test]
fn a_swap_stopped_between_the_renames_is_continued() {
    for by_import in [false, true] {
        let (_tmp, old) = copied_fixture("swap-between");
        let before = files(&old);
        let renamed = stop_after_verification(&old);
        std::fs::rename(&old, &renamed).expect("the first rename");
        assert!(!old.exists());
        if by_import {
            let mut asked = Vec::new();
            let done =
                import_and_swap(&options(&old), &mut yes(&mut asked)).expect("continue the swap");
            assert_eq!(asked, vec!["continue"]);
            assert_eq!(done.renamed_old_root, renamed);
        } else {
            assert!(matches!(
                resume_on_startup(&old).expect("resume"),
                Resumed::Swapped { .. }
            ));
        }
        assert_swapped(&old, &renamed, &before);
    }
}

/// 書いている途中で止まった (照合の結果の無い・`import-check` の残る) `.v05-import` は、作りかけとして消す。次の
/// `import-v04` は消してからやり直し、次の起動は消すだけ (古い根はそのまま)。
///
/// verifies: AC-FR-219-3
#[test]
fn an_unfinished_new_root_is_removed_and_the_import_is_redone() {
    let unfinished = [
        |new: &Path| raw_remove_meta(new, meta::IMPORT_REPORT),
        |new: &Path| {
            raw_remove_meta(new, meta::IMPORT_REPORT);
            std::fs::create_dir(new.join("import-check")).expect("a leftover check");
        },
        |new: &Path| std::fs::remove_file(new.join(DB_FILE)).expect("no database yet"),
    ];
    for make in unfinished {
        let (_tmp, old) = copied_fixture("swap-unfinished");
        let before = files(&old);
        let new = import_dir(&old).expect("named");
        stop_after_verification(&old);
        make(&new);
        assert!(matches!(
            resume_on_startup(&old).expect("clean up"),
            Resumed::RemovedUnfinished
        ));
        assert!(!new.exists());
        assert_eq!(files(&old), before, "the old root is untouched");

        stop_after_verification(&old);
        make(&new);
        let mut asked = Vec::new();
        let done = import_and_swap(&options_at(&old, NOW + 1_000), &mut yes(&mut asked))
            .expect("redo the import");
        assert_eq!(asked, vec!["import redo=true"]);
        assert!(done.redone);
        let renamed = done.renamed_old_root.clone();
        drop(done);
        assert_swapped(&old, &renamed, &before);
    }
}

/// 確認で断ったときは、作りかけも消さない (何も変えない)。
#[test]
fn declining_keeps_an_unfinished_new_root() {
    let (_tmp, old) = copied_fixture("swap-unfinished-declined");
    let new = import_dir(&old).expect("named");
    stop_after_verification(&old);
    raw_remove_meta(&new, meta::IMPORT_REPORT);
    let left = files(&new);
    let err = import_and_swap(&options(&old), &mut |_: &Plan<'_>| false).expect_err("declined");
    assert!(matches!(err, ImportError::Declined));
    assert_eq!(files(&new), left);
}

/// 照合の後に古い根を v0.4 で使った (改名の前の比べが合わない) ときは、`.v05-import` を消して作り直す。
///
/// verifies: AC-FR-219-3
#[test]
fn a_changed_old_root_makes_the_import_start_over() {
    let (_tmp, old) = copied_fixture("swap-stale-first");
    let stale = stop_after_verification(&old);
    let f = old.join("index/memory/chunk-lex/CURRENT");
    let mut bytes = std::fs::read(&f).expect("read");
    bytes.push(b'\n');
    std::fs::write(&f, bytes).expect("v0.4 wrote to the old root");
    let before = files(&old);
    let mut asked = Vec::new();
    let done = import_and_swap(&options_at(&old, NOW + 120_000), &mut yes(&mut asked))
        .expect("start over");
    assert_eq!(asked, vec!["import redo=true"]);
    assert!(done.redone);
    assert_ne!(
        done.renamed_old_root, stale,
        "a new import names a new time"
    );
    let renamed = done.renamed_old_root.clone();
    drop(done);
    assert_swapped(&old, &renamed, &before);
}

/// 2 つの改名の間に古い根を使ったときは、次の起動が古い根を元の名前に戻して `.v05-import` を消し、次の
/// `import-v04` は戻してから取り込み直す。
///
/// verifies: AC-FR-219-3
#[test]
fn a_changed_old_root_between_the_renames_is_put_back() {
    for by_import in [false, true] {
        let (_tmp, old) = copied_fixture("swap-stale-between");
        let renamed = stop_after_verification(&old);
        std::fs::rename(&old, &renamed).expect("the first rename");
        let f = renamed.join("index/memory/chunk-lex/CURRENT");
        let mut bytes = std::fs::read(&f).expect("read");
        bytes.push(b'\n');
        std::fs::write(&f, bytes).expect("v0.4 wrote to the renamed old root");
        let before = files(&renamed);
        if by_import {
            let mut asked = Vec::new();
            let done = import_and_swap(&options_at(&old, NOW + 120_000), &mut yes(&mut asked))
                .expect("start over");
            assert_eq!(asked, vec!["import redo=true"]);
            let again = done.renamed_old_root.clone();
            drop(done);
            assert!(!renamed.exists());
            assert_swapped(&old, &again, &before);
        } else {
            assert!(matches!(
                resume_on_startup(&old).expect("clean up"),
                Resumed::RemovedStale
            ));
            assert!(!renamed.exists());
            assert_eq!(files(&old), before, "the old root is back at its name");
            assert!(!import_dir(&old).expect("named").exists());
        }
    }
}

/// どちらかの根をほかのプロセスが使っていれば、触れずに 2 で終わる。
#[test]
fn a_locked_root_is_left_alone_with_exit_code_2() {
    let (_tmp, old) = copied_fixture("swap-locked");
    let new = import_dir(&old).expect("named");
    stop_after_verification(&old);
    let before = (files(&old), files(&new));
    for held_root in [&new, &old] {
        let held = DataRootLock::acquire(held_root).expect("another evorag");
        let err = import_and_swap(&options(&old), &mut |_: &Plan<'_>| true).expect_err("locked");
        assert!(matches!(err, ImportError::Locked(_)), "{err}");
        assert_eq!(err.exit_code(), 2);
        assert!(matches!(
            resume_on_startup(&old),
            Err(ImportError::Locked(_))
        ));
        drop(held);
        assert_eq!((files(&old), files(&new)), before);
    }
}

/// evorag の作らないもののある `.v05-import` には触れない (`import-v04` は 1、起動は無視する)。
#[test]
fn a_foreign_import_folder_is_never_removed() {
    let (_tmp, old) = copied_fixture("swap-foreign");
    let new = import_dir(&old).expect("named");
    std::fs::create_dir(&new).expect("a folder");
    std::fs::write(new.join("notes.txt"), b"mine").expect("write");
    let err = import_and_swap(&options(&old), &mut |_: &Plan<'_>| true).expect_err("foreign");
    assert!(matches!(err, ImportError::Leftover(_)), "{err}");
    assert_eq!(err.exit_code(), 1);
    assert!(matches!(resume_on_startup(&old), Ok(Resumed::Nothing)));
    assert_eq!(std::fs::read(new.join("notes.txt")).expect("kept"), b"mine");
    assert!(!new.join("lock").exists(), "not even locked");
}

/// 照合を終えた `.v05-import` の古い根がどこにも無ければ、何も変えずに断る。
#[test]
fn a_missing_old_root_stops_the_swap() {
    let (tmp, old) = copied_fixture("swap-missing");
    stop_after_verification(&old);
    std::fs::rename(&old, tmp.path().join("moved-away")).expect("move the old root away");
    let err = import_and_swap(&options(&old), &mut |_: &Plan<'_>| true).expect_err("missing");
    assert!(matches!(err, ImportError::OldRootMissing(_)), "{err}");
    assert!(matches!(
        resume_on_startup(&old),
        Err(ImportError::OldRootMissing(_))
    ));
    assert!(import_dir(&old).expect("named").exists());
}

/// 2 つの改名の間の状態 (元の名前が無く、改名した古い根と照合を終えた `.v05-import` がある) を作る。
fn stop_between_renames(old: &Path) -> PathBuf {
    let renamed = stop_after_verification(old);
    std::fs::rename(old, &renamed).expect("the first rename");
    renamed
}

/// 元の名前の根が無いときは、`.v05-import` を作りかけでも消さずに止める (起動は 2)。
///
/// verifies: AC-FR-219-3
#[test]
fn a_new_root_is_never_removed_while_the_original_is_missing() {
    let (_tmp, old) = copied_fixture("swap-no-original");
    let new = import_dir(&old).expect("named");
    let renamed = stop_between_renames(&old);
    // DB を壊す (読めない作りかけに見える)。
    std::fs::write(new.join(DB_FILE), b"not a database").expect("corrupt");
    let left = files(&new);
    let err = resume_on_startup(&old).expect_err("stop");
    assert!(matches!(err, ImportError::DamagedLeftover(_)), "{err}");
    assert_eq!(files(&new), left, "the new root is kept");
    assert!(renamed.join(DB_FILE).is_file());
    assert!(!old.exists(), "no empty root is created");

    // 照合の前の作りかけでも、元の名前が無ければ消さない (2)。
    let (_tmp, old) = copied_fixture("swap-no-original-unfinished");
    let new = import_dir(&old).expect("named");
    stop_after_verification(&old);
    raw_remove_meta(&new, meta::IMPORT_REPORT);
    std::fs::rename(&old, old.with_file_name("moved")).expect("move the old root away");
    let err = resume_on_startup(&old).expect_err("stop");
    assert!(matches!(err, ImportError::OriginalMissing { .. }), "{err}");
    assert_eq!(err.exit_code(), 2);
    assert!(new.join(DB_FILE).is_file());
}

/// 元の名前が無く `.v05-import` がある間は、どの入口もデータ根を作らない (03 §12.4 の (h))。
#[test]
fn no_entry_point_creates_the_original_while_the_swap_is_unfinished() {
    let (_tmp, old) = copied_fixture("swap-no-create");
    stop_between_renames(&old);
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
    let r = evorag_store::Store::open(evorag_store::OpenOptions {
        data_root: old.clone(),
        evorag_version: "0.5.0".into(),
        kinds: kinds_v05(),
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::new(clock)),
        config_file: None,
    });
    assert!(
        matches!(r, Err(evorag_store::OpenError::ImportPending { .. })),
        "{:?}",
        r.err()
    );
    assert!(!old.exists());
}

/// 改名の間に止まった後、`<P>` に別のフォルダができた・別の根がある・読めない根があるときは、それぞれの理由で
/// 何も変えずに止める (03 §12.4 の (g))。
#[test]
fn an_ambiguous_original_stops_with_its_own_reason() {
    // P と R の両方がある。
    let (_tmp, old) = copied_fixture("swap-both");
    let renamed = stop_between_renames(&old);
    std::fs::create_dir(&old).expect("a folder at the original name");
    let err = import_and_swap(&options(&old), &mut |_: &Plan<'_>| true).expect_err("both");
    assert!(matches!(err, ImportError::BothRoots { .. }), "{err}");
    assert_eq!(err.exit_code(), 1);
    assert!(renamed.join(DB_FILE).is_file());
    assert!(import_dir(&old).expect("named").exists());

    // P が別の根。
    let (tmp, old) = copied_fixture("swap-other");
    let new = import_dir(&old).expect("named");
    let renamed = stop_between_renames(&old);
    let other = tmp.path().join("other");
    copy_dir(&renamed, &other);
    raw_set_meta(
        &other,
        meta::DATA_ROOT_ID,
        "01a1dd30-0000-7000-8000-00000000abcd",
    );
    std::fs::rename(&renamed, tmp.path().join("aside")).expect("move the old root aside");
    std::fs::rename(&other, &old).expect("another root at the original name");
    let err = import_and_swap(&options(&old), &mut |_: &Plan<'_>| true).expect_err("other");
    assert!(
        matches!(err, ImportError::OtherRootAtOriginal { .. }),
        "{err}"
    );
    assert!(new.exists());

    // P が読めない (1 つ目の改名の前)。
    let (_tmp, old) = copied_fixture("swap-unreadable");
    stop_after_verification(&old);
    let db = old.join(DB_FILE);
    let mut bytes = std::fs::read(&db).expect("read");
    bytes.truncate(64);
    std::fs::write(&db, bytes).expect("break the old database");
    let err = resume_on_startup(&old).expect_err("unreadable");
    assert!(
        matches!(err, ImportError::OriginalUnreadable { .. }),
        "{err}"
    );
    assert!(import_dir(&old).expect("named").exists());
}

/// 照合の後に新しい根へ書いていれば、古い根が変わっていても新しい根を消さない。
#[test]
fn a_new_root_written_after_verification_is_never_removed() {
    let (_tmp, old) = copied_fixture("swap-used");
    let new = import_dir(&old).expect("named");
    stop_after_verification(&old);
    let f = old.join("index/memory/chunk-lex/CURRENT");
    let mut bytes = std::fs::read(&f).expect("read");
    bytes.push(b'\n');
    std::fs::write(&f, bytes).expect("v0.4 wrote to the old root");
    let seq: u64 = meta_of(&new)[meta::JOURNAL_LAST_SEQ]
        .parse()
        .expect("a number");
    raw_set_meta(&new, meta::JOURNAL_LAST_SEQ, &(seq + 1).to_string());
    for err in [
        resume_on_startup(&old).expect_err("used"),
        import_and_swap(&options(&old), &mut |_: &Plan<'_>| true).expect_err("used"),
    ] {
        assert!(matches!(err, ImportError::NewRootUsed { .. }), "{err}");
    }
    assert!(new.join(DB_FILE).is_file());
}

/// 消している途中で止まった `.v05-import` (DB だけ消えた) は作りかけとして消す。照合の結果があるのにジャーナルが
/// 無い (DB だけ残った) ものは、入れ替えずに止める。
#[test]
fn a_half_removed_new_root_is_never_swapped_in() {
    let (_tmp, old) = copied_fixture("swap-half-removed");
    let new = import_dir(&old).expect("named");
    stop_after_verification(&old);
    std::fs::remove_dir_all(new.join("journal")).expect("only the database is left");
    let err = resume_on_startup(&old).expect_err("damaged");
    assert!(matches!(err, ImportError::DamagedLeftover(_)), "{err}");
    assert_eq!(
        meta_of(&old).get(meta::FORMAT_VERSION).map(String::as_str),
        Some("0.3")
    );

    let (_tmp, old) = copied_fixture("swap-half-removed-db");
    let new = import_dir(&old).expect("named");
    let before = files(&old);
    stop_after_verification(&old);
    std::fs::remove_file(new.join(DB_FILE)).expect("the database was removed first");
    std::fs::write(new.join(".DS_Store"), b"x").expect("an OS file");
    assert!(matches!(
        resume_on_startup(&old).expect("clean up"),
        Resumed::RemovedUnfinished
    ));
    assert!(!new.exists());
    assert_eq!(files(&old), before);
}

/// OS の作るファイルは、古い根の比べに含めない (取り込みの後に増えても、入れ替えを続ける)。
#[test]
fn os_files_do_not_block_the_swap() {
    let (_tmp, old) = copied_fixture("swap-os-files");
    let renamed = stop_after_verification(&old);
    std::fs::write(old.join("Thumbs.db"), b"x").expect("an OS file");
    std::fs::write(old.join("journal").join("._2026-11.jsonl"), b"x").expect("an OS file");
    let mut asked = Vec::new();
    import_and_swap(&options(&old), &mut yes(&mut asked)).expect("continue");
    assert_eq!(asked, vec!["continue"]);
    assert!(renamed.join("Thumbs.db").is_file());
}

/// `import.source` の改名の後の名前が、この根のものでなければ止める。
#[test]
fn a_foreign_import_source_stops_the_swap() {
    let (_tmp, old) = copied_fixture("swap-foreign-source");
    let new = import_dir(&old).expect("named");
    stop_after_verification(&old);
    let mut source: serde_json::Value =
        serde_json::from_str(&meta_of(&new)[meta::IMPORT_SOURCE]).expect("json");
    source["path"] = serde_json::Value::from(
        old.with_file_name("someone-else-v0.4-20261127T000000000Z")
            .to_string_lossy()
            .into_owned(),
    );
    raw_set_meta(&new, meta::IMPORT_SOURCE, &source.to_string());
    let err = resume_on_startup(&old).expect_err("foreign");
    assert!(matches!(err, ImportError::ForeignSource(_)), "{err}");
    assert!(new.exists());
}

/// 2 つ目の改名の先 (元の名前) が改名の間に作られたら、置き換えずに止める。次の実行は両方があると示す。
#[test]
fn the_second_rename_never_replaces_a_new_original() {
    let (_tmp, old) = copied_fixture("swap-second-exists");
    let mut opts = options(&old);
    opts.swap_hooks.between_renames = Some(|renamed, new| {
        let original = new.with_file_name(
            renamed
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.split("-v0.4-").next())
                .expect("a name"),
        );
        std::fs::create_dir(original).expect("someone made the original");
    });
    let err = import_and_swap(&opts, &mut |_: &Plan<'_>| true).expect_err("exists");
    assert!(
        matches!(
            err,
            ImportError::Rename(evorag_store::root_rename::RenameRootError::Exists(_))
        ),
        "{err}"
    );
    assert_eq!(err.exit_code(), 1);
    let err = import_and_swap(&options(&old), &mut |_: &Plan<'_>| true).expect_err("both");
    assert!(matches!(err, ImportError::BothRoots { .. }), "{err}");
}

/// 改名の隙にほかのプロセスがロックを取ったら、ロックの理由 (2) で止め、次の実行が続ける。
#[test]
fn a_process_in_the_rename_gap_stops_the_swap_with_exit_code_2() {
    static HELD: std::sync::Mutex<Vec<DataRootLock>> = std::sync::Mutex::new(Vec::new());
    let (_tmp, old) = copied_fixture("swap-gap");
    let before = files(&old);
    let renamed = stop_after_verification(&old);
    let mut opts = options(&old);
    opts.swap_hooks.patience = Some(std::time::Duration::from_millis(300));
    // 2 つ目の改名 (新しい根を元の名前へ) の直前に、新しい根をほかのプロセスが開く。
    opts.swap_hooks.before_rename = Some(|from| {
        if from.to_string_lossy().ends_with(".v05-import")
            && let Ok(l) = DataRootLock::acquire(from)
        {
            HELD.lock().expect("lock").push(l);
        }
    });
    let r = import_and_swap(&opts, &mut |_: &Plan<'_>| true);
    let held = std::mem::take(&mut *HELD.lock().expect("lock"));
    if cfg!(windows) {
        let err = r.expect_err("in use");
        assert!(matches!(err, ImportError::Rename(_)), "{err}");
        assert_eq!(err.exit_code(), 2, "{err}");
        assert!(!old.exists() && renamed.exists());
        drop(held);
        // 次の起動が続ける。
        assert!(matches!(
            resume_on_startup(&old).expect("resume"),
            Resumed::Swapped { .. }
        ));
    } else {
        // Unix はロックを持ったまま改名するので、隙は無い (ほかのプロセスはロックを取れない)。
        assert!(held.is_empty());
        drop(r.expect("swapped"));
    }
    assert_swapped(&old, &renamed, &before);
}

/// 改名した先でロックを取り直す前に、ほかのプロセスがロックを取ったら (Windows)、元に戻せず残った場所を示す。
#[cfg(windows)]
#[test]
fn a_rename_that_cannot_be_undone_reports_where_the_root_is() {
    static HELD: std::sync::Mutex<Vec<DataRootLock>> = std::sync::Mutex::new(Vec::new());
    let (_tmp, old) = copied_fixture("swap-not-undone");
    let before = files(&old);
    let renamed = stop_between_renames(&old);
    let mut opts = options(&old);
    opts.swap_hooks.patience = Some(std::time::Duration::from_millis(300));
    opts.swap_hooks.after_rename = Some(|to| {
        HELD.lock()
            .expect("lock")
            .push(DataRootLock::acquire(to).expect("another process"));
    });
    let err = import_and_swap(&opts, &mut |_: &Plan<'_>| true).expect_err("not undone");
    assert!(
        matches!(
            &err,
            ImportError::Rename(evorag_store::root_rename::RenameRootError::NotUndone { .. })
        ),
        "{err}"
    );
    assert_eq!(err.exit_code(), 2);
    drop(std::mem::take(&mut *HELD.lock().expect("lock")));
    // 新しい根は元の名前にある (元に戻せなかった)。次の起動は入れ替えを終えたものとして何もしない。
    assert!(matches!(resume_on_startup(&old), Ok(Resumed::Nothing)));
    assert_swapped(&old, &renamed, &before);
}

/// リンクの古い根は、触れる前に断る (03 §12.4 の (8))。
#[cfg(unix)]
#[test]
fn a_linked_old_root_is_refused() {
    let (tmp, old) = copied_fixture("swap-link");
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&old, &link).expect("a symlink");
    let err = import_and_swap(&options(&link), &mut |_: &Plan<'_>| true).expect_err("link");
    assert!(
        matches!(err, ImportError::Refused(Refusal::Link { .. })),
        "{err}"
    );
    assert!(!old.join("lock").exists());
}

/// redb の修復が要る印を付ける (ファイルの頭の god byte、redb 4 の header.rs)。
fn needs_repair(root: &Path) {
    let p = root.join(DB_FILE);
    let mut b = std::fs::read(&p).expect("read");
    b[9] |= 2;
    std::fs::write(&p, b).expect("write");
}

/// 新しい根の書き込みの途中 (DB を書き手が開いたまま) に強制終了した状態を作る: 照合の前の作りかけ (`import.report`
/// が無い) で、DB に修復の要る印がある。古い根は取り込みの前のまま (改名しない)。書き手が開いている DB は、Windows
/// では読めない (redb のロックの範囲が中身に掛かる) ので、その時点の写しは取らずに、終えた根から作る (実際に子の
/// プロセスを止める回は、網羅の事例 FI08 の `import_during_write`)。
fn stop_while_writing(old: &Path) -> PathBuf {
    let new = import_dir(old).expect("named");
    stop_after_verification(old);
    raw_remove_meta(&new, meta::IMPORT_REPORT);
    needs_repair(&new);
    new
}

/// 書き込みの途中で止まった (DB を書き手が開いたまま強制終了した) `.v05-import` は、DB が修復の要る状態でも、外の
/// 写しを修復して読み、作りかけとして消す (03 §12.4 の (d))。次の起動は消すだけ、次の `import-v04` は消してから
/// やり直す。古い根のバイト列と更新時刻は変わらない。2 回当てても同じ所に落ち着く。
///
/// verifies: AC-FR-219-3
#[test]
fn a_new_root_stopped_while_writing_is_removed_and_the_import_is_redone() {
    for by_import in [false, true] {
        let (_tmp, old) = copied_fixture("swap-midway");
        let before = files(&old);
        let new = stop_while_writing(&old);
        assert_eq!(
            read_meta_probed(&new, Repair::No),
            MetaRead::NeedsRepair,
            "the database of the new root needs repair"
        );
        assert_eq!(files(&old), before);
        if by_import {
            let mut asked = Vec::new();
            let done = import_and_swap(&options_at(&old, NOW + 1_000), &mut yes(&mut asked))
                .unwrap_or_else(|e| panic!("redo the import: {e}"));
            assert_eq!(asked, vec!["import redo=true"]);
            assert!(done.redone);
            let renamed = done.renamed_old_root.clone();
            drop(done);
            assert_swapped(&old, &renamed, &before);
            // もう一度当てても、入れ替えた後の根のまま。
            assert!(matches!(resume_on_startup(&old), Ok(Resumed::Nothing)));
            assert_swapped(&old, &renamed, &before);
        } else {
            for round in 0..2 {
                let r = resume_on_startup(&old).unwrap_or_else(|e| panic!("clean up: {e}"));
                if round == 0 {
                    assert!(matches!(r, Resumed::RemovedUnfinished), "{r:?}");
                } else {
                    assert!(matches!(r, Resumed::Nothing), "{r:?}");
                }
                assert!(!new.exists());
                assert_eq!(files(&old), before, "the old root is untouched");
            }
        }
    }
}

/// DB を作ったが表が無い・空の `.v05-import` (DB を作った後・最初のコミットの前に止まった) は、作りかけとして消す。
/// 修復の要る印が付いていても同じ (03 §12.4 の (d))。
///
/// verifies: AC-FR-219-3
#[test]
fn a_new_root_with_an_empty_database_is_removed() {
    type Make = fn(&Path);
    let makes: [(&str, Make); 3] = [
        ("empty file", |new| {
            std::fs::write(new.join(DB_FILE), b"").expect("an empty file");
        }),
        ("no tables", |new| raw_create_empty_db(new)),
        ("no tables, needs repair", |new| {
            raw_create_empty_db(new);
            needs_repair(new);
        }),
    ];
    for (label, make) in makes {
        let (_tmp, old) = copied_fixture("swap-empty-db");
        let before = files(&old);
        let new = import_dir(&old).expect("named");
        std::fs::create_dir(&new).expect("the new root");
        make(&new);
        for round in 0..2 {
            let r = resume_on_startup(&old).unwrap_or_else(|e| panic!("{label}: {e}"));
            if round == 0 {
                assert!(matches!(r, Resumed::RemovedUnfinished), "{label}: {r:?}");
            } else {
                assert!(matches!(r, Resumed::Nothing), "{label}: {r:?}");
            }
            assert!(!new.exists(), "{label}");
            assert_eq!(files(&old), before, "{label}: the old root is untouched");
        }

        std::fs::create_dir(&new).expect("the new root");
        make(&new);
        let mut asked = Vec::new();
        let done = import_and_swap(&options_at(&old, NOW + 1_000), &mut yes(&mut asked))
            .unwrap_or_else(|e| panic!("{label}: {e}"));
        assert_eq!(asked, vec!["import redo=true"], "{label}");
        let renamed = done.renamed_old_root.clone();
        drop(done);
        assert_swapped(&old, &renamed, &before);
    }
}

/// 新しい根のジャーナルのファイル (最後のもの)。
fn journal_file(root: &Path) -> PathBuf {
    let mut files: Vec<PathBuf> = std::fs::read_dir(root.join("journal"))
        .expect("the journal")
        .map(|e| e.expect("an entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .collect();
    files.sort();
    files.pop().expect("a journal file")
}

/// 照合を終えた新しい根に、照合の後の行をジャーナルにだけ書く (DB のコミットの前に止まった、03 §6 の「順序」):
/// 通常の書き込みの入口で 1 行を書いてから、DB の `journal.last_seq` を照合の時点に戻す。
fn write_journal_only(new: &Path) {
    let verified: u64 = meta_of(new)[meta::JOURNAL_LAST_SEQ]
        .parse()
        .expect("a number");
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
    let lock = DataRootLock::acquire(new).expect("the new root lock");
    let (_, plan) = evorag_memory::v05_root();
    let (store, _) = evorag_store::Store::open_for_import(
        evorag_store::OpenOptions {
            data_root: new.to_path_buf(),
            evorag_version: "0.5.0".into(),
            kinds: kinds_v05(),
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::new(clock)),
            config_file: None,
        },
        plan,
        lock,
    )
    .expect("open the new root");
    let store = Arc::new(store);
    let (writer, handle) = evorag_store::Writer::new(store.clone()).expect("a writer");
    let t = std::thread::spawn(move || writer.run());
    handle
        .submit_wait(evorag_store::WriteRequest::conversation(vec![
            evorag_store::WriteOp::SetMetaLatest {
                key: meta::IMPORT_OLD_ROOT.into(),
                value: meta::IMPORT_OLD_ROOT_KEPT.into(),
            },
        ]))
        .expect("write a line");
    handle.shutdown();
    t.join().expect("the writer");
    drop(store);
    raw_set_meta(new, meta::JOURNAL_LAST_SEQ, &verified.to_string());
}

/// 照合を終えた新しい根のジャーナルに、照合の後の行がある (DB にはまだ無い)・読めない末尾の行がある・書き直しの
/// 一時のファイルが残るときは、古い根が変わっていても新しい根を消さず、両方を残して止める (03 §12.4 の (e)・(f))。
/// 2 回当てても同じ所に落ち着く。
///
/// verifies: AC-FR-219-3
#[test]
fn a_new_root_written_only_to_its_journal_after_verification_is_never_removed() {
    type Make = fn(&Path);
    let makes: [(&str, Make); 3] = [
        ("a line only in the journal", write_journal_only),
        ("a torn last line", |new| {
            use std::io::Write as _;
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(journal_file(new))
                .expect("open the journal");
            f.write_all(b"{\"op\":\"meta\",\"seq\":")
                .expect("a torn line");
        }),
        ("a rewrite left over", |new| {
            let tmp = journal_file(new).with_extension("jsonl.tmp");
            std::fs::write(tmp, b"").expect("a rewrite temp file");
        }),
    ];
    for (label, make) in makes {
        for between in [false, true] {
            let (_tmp, old) = copied_fixture("swap-journal-only");
            let new = import_dir(&old).expect("named");
            let renamed = stop_after_verification(&old);
            let at = if between {
                std::fs::rename(&old, &renamed).expect("the first rename");
                renamed.clone()
            } else {
                old.clone()
            };
            let f = at.join("index/memory/chunk-lex/CURRENT");
            let mut bytes = std::fs::read(&f).expect("read");
            bytes.push(b'\n');
            std::fs::write(&f, bytes).expect("v0.4 wrote to the old root");
            make(&new);
            let left = (files(&at), files(&new));
            for _ in 0..2 {
                for err in [
                    resume_on_startup(&old).expect_err("used"),
                    import_and_swap(&options(&old), &mut |_: &Plan<'_>| true).expect_err("used"),
                ] {
                    assert!(
                        matches!(err, ImportError::NewRootUsed { .. }),
                        "{label} (between {between}): {err}"
                    );
                    assert_eq!(err.exit_code(), 1);
                }
                assert_eq!(
                    (files(&at), files(&new)),
                    left,
                    "{label} (between {between}): both roots are kept"
                );
            }
        }
    }
}

/// 照合の結果が DB に無い `.v05-import` (DB を失った・DB のコミットの前に止まった) でも、ジャーナルに結果の行があって、
/// その後へ進んでいれば、使った根なので消さずに止める (03 §12.4 の (d))。結果の行で終わっていれば、作りかけとして
/// 片付ける (ジャーナルに書いた後・DB のコミットの前に止まった根)。
///
/// verifies: AC-FR-219-3
#[test]
fn a_new_root_without_its_database_is_kept_if_it_was_used_after_verification() {
    type Lose = fn(&Path);
    let loses: [(&str, Lose); 3] = [
        ("no database", |new| {
            std::fs::remove_file(new.join(DB_FILE)).expect("lose the database");
        }),
        ("no report in the database", |new| {
            raw_remove_meta(new, meta::IMPORT_REPORT);
        }),
        // ジャーナルに結果の行を書いた後・DB のコミットの前に止まった (行の連番も DB に無い)。
        ("stopped between the line and the commit", |new| {
            let report: serde_json::Value =
                serde_json::from_str(&meta_of(new)[meta::IMPORT_REPORT]).expect("a report");
            let seq = report["journal_last_seq"].as_u64().expect("a number");
            raw_remove_meta(new, meta::IMPORT_REPORT);
            raw_set_meta(new, meta::JOURNAL_LAST_SEQ, &(seq - 1).to_string());
        }),
    ];
    for (label, lose) in loses {
        for used in [false, true] {
            let (_tmp, old) = copied_fixture("swap-lost-db");
            let before = files(&old);
            let new = import_dir(&old).expect("named");
            stop_after_verification(&old);
            if used {
                write_journal_only(&new);
            }
            lose(&new);
            let left = files(&new);
            for round in 0..2 {
                let r = resume_on_startup(&old);
                if used {
                    let err = r.expect_err("used");
                    assert!(
                        matches!(err, ImportError::NewRootUsed { .. }),
                        "{label}: {err}"
                    );
                    assert_eq!(err.exit_code(), 1);
                    assert_eq!(files(&new), left, "{label}: the new root is kept");
                } else if round == 0 {
                    assert!(
                        matches!(r, Ok(Resumed::RemovedUnfinished)),
                        "{label}: {r:?}"
                    );
                    assert!(!new.exists(), "{label}");
                } else {
                    assert!(matches!(r, Ok(Resumed::Nothing)), "{label}: {r:?}");
                }
                assert_eq!(files(&old), before, "{label}: the old root is untouched");
            }
        }
    }
}

/// 照合の結果の行が改行で終わるのに壊れている (チェックサムが合わない) `.v05-import` は、使ったかを確かめられないので、DB が
/// 無くても、DB に照合の結果が無くても、消さずに両方を残して止める (03 §12.4 の (d))。行が途中で切れているだけ (書きかけ) な
/// ら、作りかけとして片付ける。
///
/// verifies: AC-FR-219-3
#[test]
fn a_new_root_with_a_damaged_report_line_is_kept() {
    for lost_db in [false, true] {
        for torn in [false, true] {
            let label = format!("lost database {lost_db}, torn {torn}");
            let (_tmp, old) = copied_fixture("swap-bad-report");
            let before = files(&old);
            let new = import_dir(&old).expect("named");
            stop_after_verification(&old);
            let f = journal_file(&new);
            let text = std::fs::read_to_string(&f).expect("read");
            assert!(
                text.lines()
                    .last()
                    .expect("a line")
                    .contains("import.report")
            );
            let text = if torn {
                text[..text.len() - 20].to_owned()
            } else {
                text.replace("journal_last_seq", "journal_last_seQ")
            };
            std::fs::write(&f, text).expect("damage the line");
            if lost_db {
                std::fs::remove_file(new.join(DB_FILE)).expect("lose the database");
            } else {
                raw_remove_meta(&new, meta::IMPORT_REPORT);
            }
            let left = files(&new);
            if torn {
                let r = resume_on_startup(&old);
                assert!(
                    matches!(r, Ok(Resumed::RemovedUnfinished)),
                    "{label}: {r:?}"
                );
                assert!(!new.exists(), "{label}");
            } else {
                for err in [
                    resume_on_startup(&old).expect_err("unclear"),
                    import_and_swap(&options(&old), &mut |_: &Plan<'_>| true).expect_err("unclear"),
                ] {
                    assert!(
                        matches!(err, ImportError::NewRootUnclear { .. }),
                        "{label}: {err}"
                    );
                    assert_eq!(err.exit_code(), 1, "{label}");
                }
                assert_eq!(files(&new), left, "{label}: the new root is kept");
                // 示す次の手順 (別の場所へ移して、やり直す) が通る。
                std::fs::rename(&new, old.with_file_name("moved")).expect("move it away");
                drop(import_yes(&old));
                continue;
            }
            assert_eq!(files(&old), before, "{label}: the old root is untouched");
        }
    }
}

/// 作りかけの片付けが途中で止まっても、ジャーナルを DB の次に消しているので、照合を終えた根として作り直せる残りを作らない
/// (Windows: 開いているファイルを消せない)。閉じれば、次で片付く。
///
/// verifies: AC-FR-219-3, 03 §12.4 (消す順)
#[cfg(windows)]
#[test]
fn a_stopped_removal_does_not_leave_a_journal_that_looks_verified() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let (_tmp, old) = copied_fixture("swap-remove-order");
    let new = import_dir(&old).expect("named");
    stop_after_verification(&old);
    raw_remove_meta(&new, meta::IMPORT_REPORT);
    // `journal` より先に並ぶ、消せないファイル (OS の作るものは、取り込みの根の中にあってよい)。
    let blocked = new.join("desktop.ini");
    std::fs::write(&blocked, b"").expect("a file");
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&blocked)
        .expect("hold the file");
    let err = resume_on_startup(&old).expect_err("cannot remove");
    assert!(matches!(err, ImportError::CannotRemove { .. }), "{err}");
    assert!(!new.join(DB_FILE).exists() && !new.join("journal").exists());
    drop(held);
    let r = resume_on_startup(&old);
    assert!(matches!(r, Ok(Resumed::RemovedUnfinished)), "{r:?}");
    assert!(!new.exists());
}

/// 取り込んだ後の今のデータ根に `import-v04` を実行しても、DB が無い・壊れている・正しく閉じていないときを含めて、取り
/// 込みは要らないと断り (v0.4 で開く・直すように案内しない)、何も変えない。
///
/// verifies: 03 §12.4 (取り込める根)
#[test]
fn an_imported_root_is_never_imported_again_even_without_its_database() {
    type Damage = fn(&Path);
    let damages: [(&str, Damage); 4] = [
        ("intact", |_| {}),
        ("no database", |r| {
            std::fs::remove_file(r.join(DB_FILE)).expect("remove");
        }),
        ("broken", |r| {
            std::fs::write(r.join(DB_FILE), vec![7u8; 40_000]).expect("damage");
        }),
        ("not closed cleanly", needs_repair),
    ];
    for (label, damage) in damages {
        let (_tmp, root) = copied_fixture("swap-again");
        drop(import_yes(&root));
        damage(&root);
        let before = files(&root);
        let err = import_and_swap(&options(&root), &mut |_: &Plan<'_>| true)
            .expect_err("nothing to import");
        let ImportError::Refused(r) = &err else {
            panic!("{label}: {err}");
        };
        assert_eq!(
            r.next_step(),
            evorag_store::import_v04::NextStep::NothingToImport,
            "{label}: {err}"
        );
        assert_eq!(err.exit_code(), 1, "{label}");
        assert_eq!(files(&root), before, "{label}: nothing changed");
        assert!(!import_dir(&root).expect("named").exists(), "{label}");
    }
}

/// `.v05-import` の DB をほかが開いているときは、壊れたとせずに触れずに止める (2。03 §12.4 の (c))。閉じた後は、
/// 作りかけとして片付く。
///
/// verifies: AC-FR-219-3
#[test]
fn a_new_root_whose_database_is_open_elsewhere_is_left_alone_with_exit_code_2() {
    let (_tmp, old) = copied_fixture("swap-db-open");
    let before = files(&old);
    let new = import_dir(&old).expect("named");
    stop_after_verification(&old);
    raw_remove_meta(&new, meta::IMPORT_REPORT);
    // 開いている DB のファイルは (Windows では) 読めないので、DB のほかを比べる。
    let others_of = |new: &Path| files_except(new, &[DB_FILE]);
    let left = others_of(&new);
    let held = raw_hold_db(&new);
    let db_len = std::fs::metadata(new.join(DB_FILE)).expect("the db").len();
    for _ in 0..2 {
        for err in [
            resume_on_startup(&old).expect_err("in use"),
            import_and_swap(&options(&old), &mut |_: &Plan<'_>| true).expect_err("in use"),
        ] {
            assert!(matches!(err, ImportError::LeftoverInUse(_)), "{err}");
            assert_eq!(err.exit_code(), 2);
        }
        assert!(new.join(DB_FILE).is_file());
        assert_eq!(
            std::fs::metadata(new.join(DB_FILE)).expect("the db").len(),
            db_len
        );
        assert_eq!(others_of(&new), left, "the new root is untouched");
        assert_eq!(files(&old), before);
    }
    drop(held);
    assert!(matches!(
        resume_on_startup(&old).expect("clean up"),
        Resumed::RemovedUnfinished
    ));
    assert!(!new.exists());
    assert_eq!(files(&old), before);
}

/// 外の写しを修復しても読めない (壊れた) DB の `.v05-import` は、元の名前の根があっても触れずに止める (1)。2 回
/// 当てても同じ所に落ち着く。
///
/// verifies: AC-FR-219-3
#[test]
fn a_new_root_whose_database_cannot_be_repaired_is_left_alone() {
    let (_tmp, old) = copied_fixture("swap-db-broken");
    let before = files(&old);
    let new = import_dir(&old).expect("named");
    stop_after_verification(&old);
    std::fs::write(new.join(DB_FILE), b"not a database").expect("break the database");
    let left = files(&new);
    for _ in 0..2 {
        for err in [
            resume_on_startup(&old).expect_err("damaged"),
            import_and_swap(&options(&old), &mut |_: &Plan<'_>| true).expect_err("damaged"),
        ] {
            assert!(matches!(err, ImportError::DamagedLeftover(_)), "{err}");
            assert_eq!(err.exit_code(), 1);
        }
        assert_eq!(files(&new), left, "the new root is untouched");
        assert_eq!(files(&old), before);
    }
}

/// `import.source` を DB の最初のコミットに入れても (03 §12.4 の「書き方」、DB の側は evorag-store の
/// `format_v05` の試験が見る)、ジャーナルの行の順は `format.version` の印 → `import.source` を含む `meta` の行 →
/// 記録の行のままで、照合の結果 (`import.report`) の行は最後。修復の要る作りかけの DB も、外の写しから `import.source` を読める。
#[test]
fn the_journal_keeps_the_meta_lines_first() {
    let (_tmp, old) = copied_fixture("swap-first-commit");
    let new = stop_while_writing(&old);
    let MetaRead::Readable { meta: m, clean } = read_meta_probed(&new, Repair::Copy) else {
        panic!("the unfinished database is readable from a repaired copy");
    };
    assert!(!clean);
    assert!(m.contains_key(meta::IMPORT_SOURCE));
    assert!(!m.contains_key(meta::IMPORT_REPORT));
    let mut lines: Vec<serde_json::Value> = std::fs::read_to_string(journal_file(&new))
        .expect("the journal")
        .lines()
        .map(|l| serde_json::from_str(l).expect("a line"))
        .collect();
    let last = lines.pop().expect("a line");
    assert_eq!(last["env"]["key"], meta::IMPORT_REPORT, "{last}");
    let metas = lines.iter().take_while(|v| v["op"] == "meta").count();
    assert!(
        lines[metas..].iter().all(|v| v["op"] != "meta"),
        "the meta lines come before the records"
    );
    let keys: Vec<&str> = lines[..metas]
        .iter()
        .map(|v| v["env"]["key"].as_str().expect("a key"))
        .collect();
    assert_eq!(keys.first().copied(), Some(meta::FORMAT_VERSION));
    assert!(keys.contains(&meta::IMPORT_SOURCE), "{keys:?}");
    assert!(metas < lines.len(), "records follow");
}
