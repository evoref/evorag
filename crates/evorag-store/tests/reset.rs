//! `evorag reset [--old]` の消し方 (03 §10.2、FR-218): 対象の根とその退避だけを消し、ほかの根の退避・利用者の
//! ファイル・設定には触れない。リンクはたどらない。途中で止まっても、次の `reset` が続きを消す。

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use evorag_store::import_v04::FileSnapshot;
use evorag_store::lock::{DataRootLock, LOCK_FILE};
use evorag_store::reset::{
    Done, ImportSource, LeftoverOf, Prepared, ResetError, ResetOptions, RunHooks, Target,
    deleting_leftovers,
};
use evorag_store::root_rename::read_meta;
use evorag_store::testutil::{TempDir, raw_hold_db, raw_set_meta};
use evorag_store::{DB_FILE, JOURNAL_DIR, OpenOptions, Store, meta};
use evorag_types::{ManualClock, Timestamp, UuidV7Gen};

/// 2026-11-27 00:00 UTC。
const NOW: i64 = 1_795_737_600_000;

/// [`evorag_store::reset::prepare`] の、残った一時の写し (03 §2.3) を本物の OS の一時のフォルダで探さないもの
/// (試験は、ほかの試験のプロセスの写しや利用者の写しに触れない)。無いフォルダを渡す。
fn prepare(opts: &ResetOptions<'_>) -> Result<Prepared, ResetError> {
    let none = Path::new(env!("CARGO_TARGET_TMPDIR")).join("reset-no-temp-copies");
    evorag_store::reset::prepare(opts).map(|p| p.temp_copies_in(&none))
}

/// データ根 `root` を作り (閉じる)、`backups` に日次の退避を 1 つ作る (`backups` が `None` なら根の中)。
fn make_root(root: &Path, seed: u64, backups: Option<&Path>) -> String {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
    let (store, _) = Store::open(OpenOptions {
        data_root: root.to_path_buf(),
        evorag_version: "0.5.0".into(),
        kinds: Vec::new(),
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, seed)),
        config_file: None,
    })
    .expect("create a data root");
    store
        .daily_backup(backups)
        .expect("a daily backup")
        .expect("made today");
    drop(store);
    root_id(root)
}

fn root_id(root: &Path) -> String {
    read_meta(root).expect("meta")[meta::DATA_ROOT_ID].clone()
}

/// `dir` の日次の退避のフォルダ (名前の順)。
fn daily(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir.join("daily"))
        .map(|rd| rd.filter_map(Result::ok).map(|e| e.path()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

fn ids_of(backups: &[PathBuf]) -> Vec<Option<String>> {
    backups
        .iter()
        .map(|b| evorag_store::backup::backup_root_id(b))
        .collect()
}

fn current<'a>(
    root: &'a Path,
    backups: Option<&'a Path>,
    keep: &'a [&'a Path],
) -> ResetOptions<'a> {
    ResetOptions {
        target: Target::Current(root),
        backup_dir: backups,
        keep,
        now_ms: NOW,
    }
}

/// 処分の印を書かない (`--old` でない)。
fn run_current(p: Prepared) -> Done {
    p.run(&mut |v| panic!("no mark for the current root, got {v}"))
        .expect("reset")
}

fn siblings(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .expect("read")
        .map(|e| e.expect("entry").file_name().into_string().expect("utf-8"))
        .collect();
    v.sort();
    v
}

/// 今の根を消す。DB・ジャーナル・中の退避と、外の退避の置き場所のこの根の退避が消え、ほかの根の退避と、利用者の
/// 置いたもの・設定は残る。消した後に開くと、新しいデータ根として始まる。
///
/// verifies: AC-FR-218-1 (設定・ほかの根の退避は残る)
#[test]
fn reset_removes_the_root_and_only_its_own_backups() {
    let tmp = TempDir::new("reset-current");
    let shared = tmp.path().join("shared");
    let root = tmp.path().join("data");
    let other = tmp.path().join("other");
    let id = make_root(&root, 1, Some(&shared));
    let other_id = make_root(&other, 2, Some(&shared));
    assert_ne!(id, other_id);
    // 根の中にも退避を 1 つ (別の日)。
    {
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW + 86_400_000)));
        let (store, _) = Store::open(OpenOptions {
            data_root: root.clone(),
            evorag_version: "0.5.0".into(),
            kinds: Vec::new(),
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::with_seed(clock, 3)),
            config_file: None,
        })
        .expect("open");
        store.daily_backup(None).expect("backup").expect("made");
    }
    let notes = shared.join("daily").join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::write(notes.join("memo.txt"), b"mine").unwrap();
    let config = tmp.path().join("config").join("config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, b"").unwrap();

    let keep = [config.as_path()];
    let p = prepare(&current(&root, Some(&shared), &keep)).expect("prepare");
    assert!(p.target_exists());
    assert_eq!(p.inside_backups(), 2, "daily and weekly");
    assert_eq!(p.outside_backups(), 2, "daily and weekly");
    assert_eq!(p.leftovers().count(), 0);
    let done = run_current(p);
    assert!(done.left.is_empty(), "{done:?}");
    assert_eq!(done.backups_removed, 2);
    assert_eq!(done.disposed, None);
    assert!(!root.exists());
    assert_eq!(siblings(tmp.path()), ["config", "other", "shared"]);
    assert_eq!(ids_of(&daily(&shared)), [Some(other_id.clone()), None]);
    assert!(notes.join("memo.txt").is_file(), "a user's folder is left");
    assert!(config.is_file(), "the config is kept");
    assert_eq!(root_id(&other), other_id);

    // 次に開くと、新しいデータ根 (別の ID) として始まる。
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
    let (store, _) = Store::open(OpenOptions {
        data_root: root.clone(),
        evorag_version: "0.5.0".into(),
        kinds: Vec::new(),
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, 9)),
        config_file: None,
    })
    .expect("a new data root");
    assert_eq!(store.meta(meta::PROMPT_LANGUAGE).unwrap(), None);
    drop(store);
    assert_ne!(root_id(&root), id);
}

/// ほかの evorag がロックを持っていれば、何も消さずに 2 で断る。
#[test]
fn a_locked_root_is_refused_with_exit_code_2() {
    let tmp = TempDir::new("reset-locked");
    let root = tmp.path().join("data");
    make_root(&root, 1, None);
    let held = DataRootLock::acquire(&root).unwrap();
    let err = prepare(&current(&root, None, &[])).expect_err("locked");
    assert!(
        matches!(&err, ResetError::Locked { pid: Some(p), .. } if *p == std::process::id()),
        "{err}"
    );
    assert_eq!(err.exit_code(), 2);
    drop(held);
    assert!(root.join(DB_FILE).is_file());
}

/// DB の無いフォルダ・無いパスは、データ根でないとして 1 で断り、ロックのファイルも作らない。
///
/// verifies: AC-FR-218-1 (データ根でないものを消さない)
#[test]
fn a_folder_without_a_database_is_not_a_data_root() {
    let tmp = TempDir::new("reset-not-root");
    let dir = tmp.path().join("mine");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("memo.txt"), b"mine").unwrap();
    for p in [dir.clone(), tmp.path().join("missing")] {
        let err = prepare(&current(&p, None, &[])).expect_err("not a data root");
        assert!(matches!(err, ResetError::NotDataRoot { .. }), "{err}");
        assert_eq!(err.exit_code(), 1);
    }
    assert_eq!(siblings(&dir), ["memo.txt"]);
}

/// 設定のファイル (や状態のフォルダ) を中に持つ根は消さない (設定は残す)。
#[test]
fn a_root_holding_the_config_is_refused() {
    let tmp = TempDir::new("reset-keep");
    let root = tmp.path().join("data");
    make_root(&root, 1, None);
    let config = root.join("config").join("config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, b"").unwrap();
    let keep = [config.as_path()];
    let err = prepare(&current(&root, None, &keep)).expect_err("holds the config");
    assert!(matches!(err, ResetError::Overlaps { .. }), "{err}");
    assert!(root.join(DB_FILE).is_file());
    // 根の祖先を指す設定のフォルダは、根の中に無いので妨げない。
    let keep = [tmp.path()];
    prepare(&current(&root, None, &keep)).expect("the config is outside the root");
}

/// 根の中のリンク (シンボリックリンク・ジャンクション) は、その先をたどらずにリンクだけを消す。根そのものが
/// リンクなら、何も消さずに断る。
///
/// verifies: AC-FR-218-1 (リンクの先を消さない)
#[test]
fn links_are_not_followed() {
    let tmp = TempDir::new("reset-links");
    let root = tmp.path().join("data");
    make_root(&root, 1, None);
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("keep.txt"), b"keep").unwrap();
    if !make_dir_link(&outside, &root.join("link")) {
        eprintln!("skipped: this system cannot make a directory link here");
        return;
    }
    make_dir_link(&outside, &root.join(JOURNAL_DIR).join("link"));
    let linked_root = tmp.path().join("linked-root");
    assert!(make_dir_link(&root, &linked_root));
    let err = prepare(&current(&linked_root, None, &[])).expect_err("a link");
    assert!(matches!(err, ResetError::Link { .. }), "{err}");
    std::fs::remove_dir(&linked_root)
        .or_else(|_| std::fs::remove_file(&linked_root))
        .unwrap();

    let done = run_current(prepare(&current(&root, None, &[])).expect("prepare"));
    assert!(done.left.is_empty(), "{done:?}");
    assert!(!root.exists());
    assert!(
        outside.join("keep.txt").is_file(),
        "the link target is left"
    );
}

/// (1) の改名の後に止まった・(3) の途中で止まったフォルダは、次の `reset` が続きを消す (今の根がもう無くても)。
/// evorag の作らないものを持つ消しかけのフォルダには触れない。
///
/// verifies: AC-FR-218-1 (途中で強制終了しても、次の reset で続きが終わる)
#[test]
fn an_interrupted_reset_is_finished_by_the_next_one() {
    let tmp = TempDir::new("reset-resume");
    let shared = tmp.path().join("shared");
    let root = tmp.path().join("data");
    let other = tmp.path().join("other");
    make_root(&root, 1, Some(&shared));
    let other_id = make_root(&other, 2, Some(&shared));
    // (1) の後: 改名しただけ。
    let renamed = tmp.path().join("data.deleting-20261127T000000000Z");
    std::fs::rename(&root, &renamed).unwrap();
    // (3) の途中: DB は消え、ジャーナルと索引が残る。
    let half = tmp.path().join("data.deleting-20261126T000000000Z");
    std::fs::create_dir_all(half.join(JOURNAL_DIR)).unwrap();
    std::fs::write(half.join(JOURNAL_DIR).join("0001.jsonl"), b"{}\n").unwrap();
    std::fs::create_dir_all(half.join("index")).unwrap();
    std::fs::write(half.join(LOCK_FILE), b"").unwrap();
    // 日時の形でない名前は、消しかけとして扱わない。
    let mine = tmp.path().join("data.deleting-mine");
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::write(mine.join("memo.txt"), b"mine").unwrap();
    assert_eq!(
        deleting_leftovers(&root),
        [
            (half.clone(), LeftoverOf::Current),
            (renamed.clone(), LeftoverOf::Current)
        ]
    );

    let p = prepare(&current(&root, Some(&shared), &[])).expect("prepare");
    assert!(!p.target_exists());
    assert_eq!(
        p.leftovers().collect::<Vec<_>>(),
        [half.as_path(), renamed.as_path()]
    );
    assert_eq!(p.outside_backups(), 2, "daily and weekly");
    let done = run_current(p);
    assert!(done.left.is_empty(), "{done:?}");
    assert_eq!(done.removed, [half.clone(), renamed.clone()]);
    assert_eq!(ids_of(&daily(&shared)), [Some(other_id)]);
    assert_eq!(
        siblings(tmp.path()),
        ["data.deleting-mine", "other", "shared"]
    );

    // 2 回目: もう何も無い (日時の形でない名前のフォルダは数えない)。
    let err = prepare(&current(&root, Some(&shared), &[])).expect_err("nothing left");
    assert!(matches!(err, ResetError::NotDataRoot { .. }), "{err}");

    // evorag の作らないものを持つ消しかけのフォルダには触れない。
    let foreign = tmp.path().join("data.deleting-20261125T000000000Z-1");
    std::fs::create_dir_all(&foreign).unwrap();
    std::fs::write(foreign.join("memo.txt"), b"mine").unwrap();
    let err = prepare(&current(&root, None, &[])).expect_err("foreign");
    assert!(matches!(err, ResetError::UnknownLeftover { .. }), "{err}");
    assert!(foreign.join("memo.txt").is_file());
    assert!(mine.join("memo.txt").is_file());
}

/// 古い根の試験の場所: `<一時>/data` (今の根) と、`<一時>/data-v0.4-<日時>` (取り込み元の古い根)。外の退避は
/// `<一時>/shared` に共有する。
struct Imported {
    tmp: TempDir,
    current: PathBuf,
    old: PathBuf,
    shared: PathBuf,
    source: ImportSource,
    current_id: String,
}

fn imported(label: &str) -> Imported {
    let tmp = TempDir::new(label);
    let shared = tmp.path().join("shared");
    let current = tmp.path().join("data");
    let old = tmp.path().join("data-v0.4-20261126T000000000Z");
    let old_id = make_root(&old, 1, Some(&shared));
    let current_id = make_root(&current, 2, Some(&shared));
    let files = FileSnapshot::take(&old).unwrap();
    let seq = read_meta(&old).unwrap()[meta::JOURNAL_LAST_SEQ]
        .parse()
        .unwrap();
    let source = ImportSource {
        data_root_id: old_id,
        // 記録したパスはドライブの文字が変わったなどで古くても、今の根の親と名前で見つかる。
        path: PathBuf::from("Z:/moved").join(old.file_name().unwrap()),
        journal_last_seq: seq,
        files: files.len(),
        files_sha256: files.digest(),
    };
    Imported {
        tmp,
        current,
        old,
        shared,
        source,
        current_id,
    }
}

impl Imported {
    fn opts(&self) -> ResetOptions<'_> {
        ResetOptions {
            target: Target::Old {
                current_root: &self.current,
                source: &self.source,
            },
            backup_dir: Some(&self.shared),
            keep: &[],
            now_ms: NOW,
        }
    }

    /// 消して、処分の印の値を返す。
    fn run(&self, p: Prepared) -> (Done, Vec<String>) {
        let marks = RefCell::new(Vec::new());
        let done = p
            .run(&mut |v| {
                marks.borrow_mut().push(v.to_owned());
                Ok(())
            })
            .expect("reset --old");
        (done, marks.into_inner())
    }
}

/// `--old`: 古い根と、共有した外の退避のうち古い根の退避を消し、最後に処分の印を書かせる。今の根とその退避は
/// 残る。
///
/// verifies: AC-FR-218-1 (`--old` は import.source の ID の根を消す), AC-FR-220-1 (ストアの層: 古い根と外の
/// 退避の置き場所の古い根の退避が消え、処分の印を書く)
#[test]
fn reset_old_removes_the_old_root_and_its_backups_then_marks_it_disposed() {
    let t = imported("reset-old");
    let p = prepare(&t.opts()).expect("prepare");
    assert_eq!(p.target(), t.old);
    assert_eq!(p.outside_backups(), 2, "daily and weekly");
    let (done, marks) = t.run(p);
    assert!(done.left.is_empty(), "{done:?}");
    let disposed = format!("{}{NOW}", meta::IMPORT_OLD_ROOT_DISPOSED);
    assert_eq!(marks, std::slice::from_ref(&disposed));
    assert_eq!(done.disposed.as_deref(), Some(disposed.as_str()));
    assert!(!t.old.exists());
    assert_eq!(siblings(t.tmp.path()), ["data", "shared"]);
    assert_eq!(ids_of(&daily(&t.shared)), [Some(t.current_id.clone())]);
    assert_eq!(root_id(&t.current), t.current_id);
}

/// `--old`: 取り込んだときから古い根が変わっていれば (取り込みの後に v0.4 で使った)、消さずに、増えたジャーナルの
/// 行の数を示して断る (手順の (0))。
#[test]
fn reset_old_refuses_an_old_root_used_after_the_import() {
    let t = imported("reset-old-changed");
    raw_set_meta(
        &t.old,
        meta::JOURNAL_LAST_SEQ,
        &(t.source.journal_last_seq + 3).to_string(),
    );
    let err = prepare(&t.opts()).expect_err("changed");
    assert!(
        matches!(err, ResetError::OldRootChanged { lines: 3, .. }),
        "{err}"
    );
    assert_eq!(err.exit_code(), 1);

    // 連番が同じでも、ファイルが変わっていれば断る。
    let t = imported("reset-old-changed-files");
    std::fs::write(t.old.join(JOURNAL_DIR).join("extra.jsonl"), b"{}\n").unwrap();
    let err = prepare(&t.opts()).expect_err("changed");
    assert!(
        matches!(err, ResetError::OldRootChanged { lines: 0, .. }),
        "{err}"
    );
    assert!(t.old.join(DB_FILE).is_file());
    assert_eq!(daily(&t.shared).len(), 2);
}

/// `--old`: `import.source` の ID と合わない根、今の根そのもの・その祖先は消さない。古い根のロックが取れなければ 2。
///
/// verifies: AC-FR-218-1 (今の根の祖先・子孫を消さない。import.source の ID と合わない根を消さない)
#[test]
fn reset_old_refuses_other_roots_the_current_root_and_its_ancestors() {
    let t = imported("reset-old-refused");
    let mut source = t.source.clone();
    source.data_root_id = "another".into();
    let opts = |source: &ImportSource| {
        prepare(&ResetOptions {
            target: Target::Old {
                current_root: &t.current,
                source,
            },
            backup_dir: Some(&t.shared),
            keep: &[],
            now_ms: NOW,
        })
    };
    let err = opts(&source).expect_err("another root");
    assert!(matches!(err, ResetError::IdMismatch { .. }), "{err}");

    // 記録したパスが今の根・その親 (名前が `data-v0.4-` で始まらないので、記録のパスをそのまま使う)。
    for path in [t.current.clone(), t.tmp.path().to_path_buf()] {
        let mut source = t.source.clone();
        source.path = path;
        let err = opts(&source).expect_err("overlaps the current root");
        assert!(matches!(err, ResetError::Overlaps { .. }), "{err}");
    }
    // 今の根の中の根 (子孫)。
    let inner = t.current.join("inner");
    make_root(&inner, 5, None);
    let mut source = t.source.clone();
    source.path = inner.clone();
    source.data_root_id = root_id(&inner);
    let err = opts(&source).expect_err("inside the current root");
    assert!(matches!(err, ResetError::Overlaps { .. }), "{err}");

    let held = DataRootLock::acquire(&t.old).unwrap();
    let err = opts(&t.source).expect_err("v0.4 uses the old root");
    assert_eq!(err.exit_code(), 2, "{err}");
    drop(held);
    assert!(t.old.join(DB_FILE).is_file());
    assert!(t.current.join(DB_FILE).is_file());
    assert_eq!(daily(&t.shared).len(), 2);
}

/// `--old` が改名の後に止まったら、次の `--old` が消しかけのフォルダを消し、処分の印を書かせる。古い根も消しかけも
/// 無ければ (消し終えた後に印を書けなかった)、外の退避を消して印を書かせる。別の根の消しかけには触れない。
///
/// verifies: AC-FR-218-1 (`--old` の途中の強制終了)
#[test]
fn reset_old_finishes_an_interrupted_disposal() {
    let t = imported("reset-old-resume");
    let renamed = t
        .tmp
        .path()
        .join("data-v0.4-20261126T000000000Z.deleting-20261127T000000000Z");
    std::fs::rename(&t.old, &renamed).unwrap();
    let p = prepare(&t.opts()).expect("prepare");
    assert!(!p.target_exists());
    assert_eq!(p.leftovers().collect::<Vec<_>>(), [renamed.as_path()]);
    let (done, marks) = t.run(p);
    assert!(done.left.is_empty(), "{done:?}");
    assert_eq!(marks.len(), 1);
    assert_eq!(siblings(t.tmp.path()), ["data", "shared"]);
    assert_eq!(ids_of(&daily(&t.shared)), [Some(t.current_id.clone())]);

    // 古い根も消しかけも無い: 印を書くだけ。
    let p = prepare(&t.opts()).expect("prepare");
    assert!(!p.target_exists());
    let (done, marks) = t.run(p);
    assert!(done.removed.is_empty() && done.left.is_empty(), "{done:?}");
    assert_eq!(marks.len(), 1);

    // 別の根 (ID が違う) の消しかけには触れない。
    let foreign = t
        .tmp
        .path()
        .join("data-v0.4-20261126T000000000Z.deleting-20261127T000000001Z");
    make_root(&foreign, 7, None);
    let err = prepare(&t.opts()).expect_err("foreign leftover");
    assert!(matches!(err, ResetError::UnknownLeftover { .. }), "{err}");
    assert!(foreign.join(DB_FILE).is_file());
    // doctor は今の根の隣の消しかけを示す (古い根の名前のものも)。
    assert_eq!(deleting_leftovers(&t.current), [(foreign, LeftoverOf::Old)]);
}

#[cfg(unix)]
fn make_dir_link(target: &Path, link: &Path) -> bool {
    std::os::unix::fs::symlink(target, link).is_ok()
}

/// Windows ではジャンクション (管理者の権限が要らない) を作る。
#[cfg(windows)]
fn make_dir_link(target: &Path, link: &Path) -> bool {
    std::process::Command::new("cmd")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(link)
        .arg(target)
        .output()
        .is_ok_and(|o| o.status.success())
}

/// (2) で外の退避を消せなければ、(3) を行わずに、改名したフォルダを DB ごと残す。次の `reset` は、その DB から
/// 根の ID を読んで、外の退避とフォルダを消し終える。
///
/// verifies: AC-FR-218-1 (途中で止まっても、次の reset で続きが終わる)
#[test]
fn a_backup_that_cannot_be_deleted_keeps_the_database_for_the_next_reset() {
    let tmp = TempDir::new("reset-backup-left");
    let shared = tmp.path().join("shared");
    let root = tmp.path().join("data");
    make_root(&root, 1, Some(&shared));
    let p = prepare(&current(&root, Some(&shared), &[])).expect("prepare");
    let mut fail = |_: &Path| -> std::io::Result<()> { Err(std::io::Error::other("held")) };
    let done = p
        .run_with(
            &mut |v| panic!("no mark, got {v}"),
            RunHooks {
                before_backup: Some(&mut fail),
                ..RunHooks::default()
            },
        )
        .expect("run");
    assert_eq!(done.left.len(), 2, "{done:?}");
    assert!(done.removed.is_empty(), "{done:?}");
    let left = deleting_leftovers(&root);
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(left[0].0.join(DB_FILE).is_file(), "the database is kept");
    assert_eq!(daily(&shared).len(), 1);

    let p = prepare(&current(&root, Some(&shared), &[])).expect("prepare again");
    assert_eq!(
        p.outside_backups(),
        2,
        "the id is read from the kept database"
    );
    let done = run_current(p);
    assert!(done.left.is_empty(), "{done:?}");
    assert!(daily(&shared).is_empty());
    assert_eq!(siblings(tmp.path()), ["shared"]);
}

/// 今の根の `import-v04` が途中 (`<名前>.v05-import` がある) なら、何もせずに 1 で断る。
#[test]
fn reset_refuses_while_an_import_is_unfinished() {
    let tmp = TempDir::new("reset-import-pending");
    let root = tmp.path().join("data");
    make_root(&root, 1, None);
    let pending = tmp.path().join("data.v05-import");
    std::fs::create_dir_all(&pending).unwrap();
    let err = prepare(&current(&root, None, &[])).expect_err("import pending");
    assert!(matches!(err, ResetError::ImportPending { .. }), "{err}");
    assert_eq!(err.exit_code(), 1);
    assert!(root.join(DB_FILE).is_file());
    assert!(pending.is_dir());
}

/// `journal/` の無いフォルダ (退避のフォルダなど) は、DB があっても今のデータ根として消さない。
#[test]
fn a_folder_without_a_journal_is_not_the_current_data_root() {
    let tmp = TempDir::new("reset-no-journal");
    let root = tmp.path().join("data");
    make_root(&root, 1, None);
    let backup = daily(&root.join("backups")).remove(0);
    let err = prepare(&current(&backup, None, &[])).expect_err("a backup");
    assert!(matches!(err, ResetError::NotDataRoot { .. }), "{err}");
    assert!(backup.join(DB_FILE).is_file());
}

/// 対象の中の退避の置き場所に、ほかの根の退避があれば断る。この根の退避だけなら消してよい。
#[test]
fn a_backup_dir_inside_the_root_with_other_backups_is_refused() {
    let tmp = TempDir::new("reset-backup-inside");
    let root = tmp.path().join("data");
    let inside = root.join("shared-backups");
    make_root(&root, 1, Some(&inside));
    let p = prepare(&current(&root, Some(&inside), &[])).expect("only its own backups");
    drop(p);
    make_root(&tmp.path().join("other"), 2, Some(&inside));
    let err = prepare(&current(&root, Some(&inside), &[])).expect_err("other backups inside");
    assert!(matches!(err, ResetError::BackupDirInside { .. }), "{err}");
    assert_eq!(daily(&inside).len(), 2);
}

/// `--old`: 古い根の親のフォルダが無い (ドライブが外れているなど) ときは、古い根が無いとみなさずに断る。
#[test]
fn reset_old_refuses_when_the_folder_of_the_old_root_is_missing() {
    let t = imported("reset-old-parent");
    let mut source = t.source.clone();
    // 名前が `data-v0.4-` で始まらないので、記録したパスをそのまま使う。
    source.path = t.tmp.path().join("unplugged").join("old");
    let err = prepare(&ResetOptions {
        target: Target::Old {
            current_root: &t.current,
            source: &source,
        },
        backup_dir: Some(&t.shared),
        keep: &[],
        now_ms: NOW,
    })
    .expect_err("the folder is missing");
    assert!(
        matches!(err, ResetError::OldRootParentMissing { .. }),
        "{err}"
    );
    assert_eq!(daily(&t.shared).len(), 2);
}

/// 確かめた後に、消すフォルダがリンクに差し替えられたら、消さずに残す (リンクの先にも触れない)。
#[test]
fn a_folder_replaced_by_a_link_is_not_deleted() {
    let tmp = TempDir::new("reset-replaced");
    let root = tmp.path().join("data");
    let leftover = tmp.path().join("data.deleting-20261127T000000000Z");
    std::fs::create_dir_all(leftover.join(JOURNAL_DIR)).unwrap();
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("keep.txt"), b"keep").unwrap();
    let moved = tmp.path().join("moved");
    let p = prepare(&current(&root, None, &[])).expect("prepare");
    let mut linked = false;
    let mut swap = |dir: &Path| {
        std::fs::rename(dir, &moved).unwrap();
        linked = make_dir_link(&outside, dir);
    };
    let done = p
        .run_with(
            &mut |v| panic!("no mark, got {v}"),
            RunHooks {
                before_remove: Some(&mut swap),
                ..RunHooks::default()
            },
        )
        .expect("run");
    if !linked {
        eprintln!("skipped: this system cannot make a directory link here");
        return;
    }
    assert_eq!(done.left.len(), 1, "{done:?}");
    assert!(done.removed.is_empty(), "{done:?}");
    assert!(outside.join("keep.txt").is_file());
    assert!(moved.join(JOURNAL_DIR).is_dir());
}

// ---- (2) の消す順と見分け (03 §10.2、2026-11-30) ----

/// 外の退避の置き場所 (`shared`) を共有する、今の根 (`data`) とほかの根 (`other`)。置き場所には利用者のメモもある。
struct Shared {
    tmp: TempDir,
    shared: PathBuf,
    root: PathBuf,
    id: String,
}

fn shared_roots(label: &str) -> Shared {
    let tmp = TempDir::new(label);
    let shared = tmp.path().join("shared");
    let root = tmp.path().join("data");
    let id = make_root(&root, 1, Some(&shared));
    make_root(&tmp.path().join("other"), 2, Some(&shared));
    let notes = shared.join("daily").join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::write(notes.join("memo.txt"), b"mine").unwrap();
    Shared {
        tmp,
        shared,
        root,
        id,
    }
}

impl Shared {
    fn prepare(&self) -> Result<Prepared, ResetError> {
        prepare(&current(&self.root, Some(&self.shared), &[]))
    }

    /// 置き場所の、この根の退避 (日次と週次。名前の順)。
    fn own(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = ["daily", "weekly"]
            .iter()
            .filter_map(|b| std::fs::read_dir(self.shared.join(b)).ok())
            .flat_map(|rd| rd.filter_map(Result::ok).map(|e| e.path()))
            .filter(|p| backup_root_id(p).as_deref() == Some(self.id.as_str()))
            .collect();
        v.sort();
        v
    }

    /// 置き場所の下の項目のうち、この根の退避 `own` の中でないもの (消し終えた後に残るはずのもの)。
    fn others(&self, own: &[PathBuf]) -> Vec<String> {
        let prefixes: Vec<String> = own
            .iter()
            .map(|o| format!("{}/", rel(&self.shared, o)))
            .collect();
        tree(&self.shared)
            .into_iter()
            .filter(|e| !prefixes.iter().any(|p| e.starts_with(p)))
            .collect()
    }

    /// 前の `reset` の消しかけのフォルダ。
    fn deleting(&self) -> Vec<PathBuf> {
        deleting_leftovers(&self.root)
            .into_iter()
            .map(|(p, _)| p)
            .collect()
    }

    /// 消しかけのフォルダが 1 つ、DB ごと残っている ((3) を行っていない)。
    fn assert_kept_with_database(&self) {
        let left = self.deleting();
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(left[0].join(DB_FILE).is_file(), "the database is kept");
    }

    /// 消し終えた後の `reset`: 消すものが無く (1 で断る)、置き場所も変わらない。
    fn assert_nothing_left(&self, others: &[String]) {
        assert!(!self.root.exists());
        assert!(self.deleting().is_empty());
        assert_eq!(tree(&self.shared), others);
        let err = self.prepare().expect_err("nothing left");
        assert!(matches!(err, ResetError::NotDataRoot { .. }), "{err}");
        assert_eq!(tree(&self.shared), others);
    }
}

fn backup_root_id(dir: &Path) -> Option<String> {
    evorag_store::backup::backup_root_id(dir)
}

fn rel(base: &Path, p: &Path) -> String {
    p.strip_prefix(base)
        .expect("under the base")
        .to_string_lossy()
        .replace('\\', "/")
}

/// `dir` の下のすべての項目 (相対パス。フォルダは `/` で終える。名前の順)。
fn tree(dir: &Path) -> Vec<String> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                out.push(format!("{}/", rel(base, &p)));
                walk(base, &p, out);
            } else {
                out.push(rel(base, &p));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// `reset` を、試験の口の中の panic で途中で止める (強制終了と同じく、ロックは放され、そこまでの変更が残る)。
fn run_stopped(p: Prepared, hooks: RunHooks<'_>) {
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _ = p.run_with(&mut |v| panic!("no mark, got {v}"), hooks);
    }));
    assert!(stopped.is_err(), "the hook stops the reset");
}

/// (2) は、1 つの退避の中を、作りかけのファイルと OS の作るファイル → DB の写し → フォルダの順に消す。DB の写しを
/// 消す直前に止めても、次の `reset` が DB の写しから根の ID を読んで残りを消し終え、会話の写しを持つファイルは 1 つも
/// 残らない。DB の写しを消した直後に止めても、残った空のフォルダを次の `reset` が消す。
///
/// verifies: AC-FR-218-1 (途中で強制終了しても、次の reset で続きが終わる)
#[test]
fn a_reset_stopped_inside_a_backup_is_finished_by_the_next_one() {
    for (label, before_db) in [
        ("reset-stop-before-db", true),
        ("reset-stop-after-db", false),
    ] {
        let s = shared_roots(label);
        let own = s.own();
        assert_eq!(own.len(), 2, "daily and weekly");
        let others = s.others(&own);
        // 写し直しと退避の作成の途中で止まった作りかけのファイル (会話の写しを持つ) と、OS の作るファイル。
        for b in &own {
            std::fs::write(b.join("evorag.partial"), "会話の写し").unwrap();
            std::fs::write(b.join("evorag.redb.purging"), "会話の写し").unwrap();
            std::fs::write(b.join("Thumbs.db"), b"").unwrap();
        }
        let p = s.prepare().expect("prepare");
        assert_eq!(p.outside_backups(), 2);
        let mut stop_before = |_: &Path| -> std::io::Result<()> { panic!("stopped") };
        let mut stop_after = |_: &Path| panic!("stopped");
        let hooks = if before_db {
            RunHooks {
                before_backup_db: Some(&mut stop_before),
                ..RunHooks::default()
            }
        } else {
            RunHooks {
                after_backup_db: Some(&mut stop_after),
                ..RunHooks::default()
            }
        };
        run_stopped(p, hooks);
        s.assert_kept_with_database();
        if before_db {
            assert_eq!(siblings(&own[0]), [DB_FILE], "the database copy goes last");
        } else {
            assert!(siblings(&own[0]).is_empty(), "an empty folder is left");
        }

        let p = s.prepare().expect("prepare again");
        assert_eq!(p.outside_backups(), if before_db { 2 } else { 1 });
        let done = run_current(p);
        assert!(
            done.left.is_empty() && done.unreadable.is_empty(),
            "{done:?}"
        );
        s.assert_nothing_left(&others);
    }
}

/// 一時名のファイルだけのフォルダに利用者のファイルを足したものと、ほかの根の退避には触れない。この根の退避に
/// 利用者のファイルがあれば、DB の写しを消さずに消し残しにして (3) を行わない (何度当てても同じ)。利用者がその
/// ファイルを移した後の `reset` が消し終える。
#[test]
fn folders_holding_other_things_are_not_deleted() {
    let s = shared_roots("reset-foreign");
    let partial_only = s.shared.join("daily").join("20261120");
    std::fs::create_dir_all(&partial_only).unwrap();
    std::fs::write(partial_only.join("evorag.partial"), "会話の写し").unwrap();
    std::fs::write(partial_only.join("memo.txt"), b"mine").unwrap();
    let own = s.own();
    let others = s.others(&own);
    let mine = own[0].join("memo.txt");
    std::fs::write(&mine, b"mine").unwrap();
    std::fs::write(own[0].join("evorag.partial"), "会話の写し").unwrap();
    for _ in 0..2 {
        let done = run_current(s.prepare().expect("prepare"));
        assert_eq!(done.left.len(), 1, "{done:?}");
        s.assert_kept_with_database();
        assert!(own[0].join(DB_FILE).is_file(), "the database copy is kept");
        assert!(mine.is_file());
        assert_eq!(siblings(&partial_only), ["evorag.partial", "memo.txt"]);
    }
    std::fs::rename(&mine, s.tmp.path().join("memo.txt")).unwrap();
    let done = run_current(s.prepare().expect("prepare"));
    assert!(done.left.is_empty(), "{done:?}");
    s.assert_nothing_left(&others);
}

/// 外の退避の置き場所を調べられない (置き場所もその親も無い・`daily/` を読めない) ときは、(3) を行わずに、改名した
/// フォルダを DB ごと残す (何度当てても同じ)。調べられるようになった後の `reset` が消し終える。
///
/// verifies: AC-FR-218-1 (根の ID を失わない)
#[test]
fn a_backup_folder_that_cannot_be_looked_at_keeps_the_database() {
    // 置き場所とその親が無い (ドライブが外れているなど)。
    let tmp = TempDir::new("reset-unplugged");
    let root = tmp.path().join("data");
    make_root(&root, 1, None);
    let drive = tmp.path().join("drive");
    let backups = drive.join("backups");
    for _ in 0..2 {
        let done = run_current(prepare(&current(&root, Some(&backups), &[])).expect("prepare"));
        assert_eq!(done.left.len(), 1, "{done:?}");
        assert!(done.removed.is_empty(), "{done:?}");
        let left = deleting_leftovers(&root);
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(left[0].0.join(DB_FILE).is_file(), "the database is kept");
    }
    // 親があって置き場所が無い: 退避は無いとして消し終える。
    std::fs::create_dir_all(&drive).unwrap();
    let done = run_current(prepare(&current(&root, Some(&backups), &[])).expect("prepare"));
    assert!(done.left.is_empty(), "{done:?}");
    assert_eq!(siblings(tmp.path()), ["drive"]);

    // `daily/` を読めない (同じ名前のファイルがある)。
    let s = shared_roots("reset-daily-not-a-folder");
    let own = s.own();
    let others = s.others(&own);
    let daily_dir = s.shared.join("daily");
    let moved = s.tmp.path().join("daily-moved");
    std::fs::rename(&daily_dir, &moved).unwrap();
    std::fs::write(&daily_dir, b"not a folder").unwrap();
    for _ in 0..2 {
        let done = run_current(s.prepare().expect("prepare"));
        assert_eq!(done.left.len(), 1, "{done:?}");
        s.assert_kept_with_database();
    }
    std::fs::remove_file(&daily_dir).unwrap();
    std::fs::rename(&moved, &daily_dir).unwrap();
    let done = run_current(s.prepare().expect("prepare"));
    assert!(done.left.is_empty(), "{done:?}");
    s.assert_nothing_left(&others);
}

/// `daily/` を権限のために読めないときも、(3) を行わない (Unix だけ。root で動くと読めてしまうので飛ばす)。
#[cfg(unix)]
#[test]
fn a_backup_folder_without_permission_keeps_the_database() {
    use std::os::unix::fs::PermissionsExt;
    let s = shared_roots("reset-denied");
    let own = s.own();
    let others = s.others(&own);
    let daily_dir = s.shared.join("daily");
    let set = |mode| std::fs::set_permissions(&daily_dir, std::fs::Permissions::from_mode(mode));
    set(0o000).unwrap();
    if std::fs::read_dir(&daily_dir).is_ok() {
        set(0o700).unwrap();
        eprintln!("skipped: permissions are not enforced for this user");
        return;
    }
    let done = run_current(s.prepare().expect("prepare"));
    set(0o700).unwrap();
    assert_eq!(done.left.len(), 1, "{done:?}");
    s.assert_kept_with_database();
    let done = run_current(s.prepare().expect("prepare"));
    assert!(done.left.is_empty(), "{done:?}");
    s.assert_nothing_left(&others);
}

/// 写し直しの最中に止まった (修復の要る) 退避は、退避に書かずに外の写しを修復して根の ID を読み、消す。
#[test]
fn a_backup_that_needs_repair_is_identified_and_deleted() {
    let s = shared_roots("reset-needs-repair");
    let own = s.own();
    let others = s.others(&own);
    // ファイルの頭の god byte の「修復が要る」の印 (redb 4 の header.rs。root_probe の試験と同じ)。
    let file = own[0].join(DB_FILE);
    let mut bytes = std::fs::read(&file).unwrap();
    bytes[9] |= 2;
    std::fs::write(&file, &bytes).unwrap();
    assert_eq!(
        backup_root_id(&own[0]),
        None,
        "a read-only open cannot read it"
    );
    let p = s.prepare().expect("prepare");
    assert_eq!(p.outside_backups(), 2);
    assert!(p.unreadable_backups().is_empty());
    let done = run_current(p);
    assert!(
        done.left.is_empty() && done.unreadable.is_empty(),
        "{done:?}"
    );
    assert_eq!(done.backups_removed, 2);
    s.assert_nothing_left(&others);
}

/// ほかが開いている退避は、ID を読めないので (3) を行わずに DB ごと残す (何度当てても同じ)。閉じた後の `reset` が
/// 消し終える。
///
/// verifies: AC-FR-218-1 (根の ID を失わない)
#[test]
fn a_backup_held_open_keeps_the_database_until_it_is_closed() {
    let s = shared_roots("reset-in-use");
    let own = s.own();
    let others = s.others(&own);
    let held = raw_hold_db(&own[0]);
    for _ in 0..2 {
        let done = run_current(s.prepare().expect("prepare"));
        assert_eq!(done.left.len(), 1, "{done:?}");
        s.assert_kept_with_database();
        assert!(own[0].join(DB_FILE).is_file());
    }
    drop(held);
    let done = run_current(s.prepare().expect("prepare"));
    assert!(done.left.is_empty(), "{done:?}");
    s.assert_nothing_left(&others);
}

/// 写しを修復しても読めない (壊れた) 退避は、どの根のものか分からないので消さず、(3) は止めない。確認と結果に、その
/// パスを示す (何度当てても同じ)。
#[test]
fn a_broken_backup_is_kept_and_shown_without_stopping_the_reset() {
    let s = shared_roots("reset-broken");
    let broken = s.shared.join("daily").join("20261101");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join(DB_FILE), b"not a database").unwrap();
    let own = s.own();
    let others = s.others(&own);
    let p = s.prepare().expect("prepare");
    assert_eq!(p.unreadable_backups(), std::slice::from_ref(&broken));
    assert_eq!(p.outside_backups(), 2);
    let done = run_current(p);
    assert!(done.left.is_empty(), "{done:?}");
    assert_eq!(done.unreadable, std::slice::from_ref(&broken));
    assert_eq!(done.backups_removed, 2);
    assert!(broken.join(DB_FILE).is_file());
    s.assert_nothing_left(&others);
}

/// `reset` は手順の初めに、異常終了で一時のフォルダに残った写し (名前の PID のプロセスが無いもの) を消し、使って
/// いる写しには触れない。
///
/// verifies: 03 §10.2 (手順の (1) の前に残った写しを消す), 03 §2.3 (残りの片付け)
#[test]
fn reset_removes_leftover_temporary_copies() {
    use evorag_store::temp_copy::{CopyKind, TempCopyDir};

    let dir = TempDir::new("reset-temp-copies");
    let root = dir.path().join("data");
    make_root(&root, 7, None);
    let temp = dir.path().join("temp");
    std::fs::create_dir(&temp).unwrap();
    let leftover = temp.join(format!("evorag-probe-{}-1-0", dead_pid()));
    evorag_store::fsutil::create_private_dir_new(&leftover).unwrap();
    std::fs::write(leftover.join(DB_FILE), b"conversation").unwrap();
    let in_use = TempCopyDir::create_in(&temp, CopyKind::Deep, &root).unwrap();

    let p = evorag_store::reset::prepare(&current(&root, None, &[])).expect("prepare");
    run_current(p.temp_copies_in(&temp));
    assert!(!leftover.exists());
    assert!(!root.exists());
    assert!(
        in_use.path().join("in-use").is_file(),
        "a copy in use is kept"
    );
}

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
    pid
}
