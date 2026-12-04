//! `evorag reset [--old]` の消し方 (03 §10.2、FR-218): 対象の根とその退避だけを消し、ほかの根の退避・利用者の
//! ファイル・設定には触れない。リンクはたどらない。途中で止まっても、次の `reset` が続きを消す。

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use evorag_store::import_v04::FileSnapshot;
use evorag_store::lock::{DataRootLock, LOCK_FILE};
use evorag_store::reset::{
    DELETING_MARK, Done, HasAnyRecord, ImportSource, LackedRecords, LeftoverOf, NextStep, Prepared,
    RecordIds, ResetError, ResetOptions, RunHooks, Target, deleting_leftovers, excluded_records,
    has_any_record, lacked_records, read_records,
};
use evorag_store::root_rename::read_meta;
use evorag_store::testutil::{
    TempDir, raw_corrupt_record, raw_hold_db, raw_mark_deleting, raw_put_envelope, raw_remove_meta,
    raw_remove_record, raw_set_meta,
};
use evorag_store::{
    DB_FILE, Envelope, JOURNAL_DIR, KindSpec, OpenOptions, Store, WriteOp, WriteRequest, Writer,
    meta,
};
use evorag_types::api::{OldRootAdded, OldRootInside, OldRootLines};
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
        evorag_version: "0.4.0".into(),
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

/// 根 `root` を開いて、DB とジャーナルの両方に書く `meta` の行を `n` 行足して閉じる (古い根に記録を足した)。
fn write_lines(root: &Path, n: usize) {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
    let (store, _) = Store::open(OpenOptions {
        data_root: root.to_path_buf(),
        evorag_version: "0.4.0".into(),
        kinds: Vec::new(),
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, 9)),
        config_file: None,
    })
    .expect("open the data root");
    let (writer, handle) = Writer::new(Arc::new(store)).expect("a writer");
    let thread = std::thread::spawn(move || writer.run());
    for i in 0..n {
        handle
            .submit_wait(WriteRequest::conversation(vec![WriteOp::SetMetaLatest {
                key: meta::IMPORT_OLD_ROOT.into(),
                value: format!("line {i}"),
            }]))
            .expect("write a line");
    }
    handle.shutdown();
    thread.join().expect("the writer stops");
}

fn last_seq(root: &Path) -> u64 {
    read_meta(root).expect("meta")[meta::JOURNAL_LAST_SEQ]
        .parse()
        .expect("a number")
}

/// ジャーナルのファイル (1 つ)。
fn journal_file(root: &Path) -> PathBuf {
    let mut v: Vec<PathBuf> = std::fs::read_dir(root.join(JOURNAL_DIR))
        .expect("the journal")
        .map(|e| e.expect("an entry").path())
        .collect();
    assert_eq!(v.len(), 1, "{v:?}");
    v.remove(0)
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
    let id = make_root(&root, 1, Some(&shared));
    let other_id = make_root(&other, 2, Some(&shared));
    // (1) の後: 改名しただけ。
    let renamed = tmp.path().join("data.deleting-20261127T000000000Z");
    std::fs::rename(&root, &renamed).unwrap();
    // (3) の途中: DB は消え、ジャーナルと索引と印が残る。
    let half = tmp.path().join("data.deleting-20261126T000000000Z");
    std::fs::create_dir_all(half.join(JOURNAL_DIR)).unwrap();
    std::fs::write(half.join(JOURNAL_DIR).join("0001.jsonl"), b"{}\n").unwrap();
    std::fs::create_dir_all(half.join("index")).unwrap();
    std::fs::write(half.join(LOCK_FILE), b"").unwrap();
    raw_mark_deleting(&half, &id);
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

type Lacks = Box<dyn Fn(&RecordIds) -> std::io::Result<RecordIds>>;

/// 古い根の試験の場所: `<一時>/data` (今の根) と、`<一時>/data-v0.4-<日時>` (取り込み元の古い根)。外の退避は
/// `<一時>/shared` に共有する。
struct Imported {
    tmp: TempDir,
    current: PathBuf,
    old: PathBuf,
    shared: PathBuf,
    source: ImportSource,
    current_id: String,
    /// 今の根にその会話の記録があるか。
    has: Box<dyn Fn(&RecordIds) -> bool>,
    /// 今の根に無い会話の記録 (既定は、すべてある)。
    lacks: Lacks,
    /// 取り込みで除いた記録。
    excluded: RecordIds,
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
        imported_at: Some(NOW),
        files: files.len(),
        files_sha256: files.digest(),
    };
    let root = current.clone();
    Imported {
        has: Box::new(move |wanted| has_any_record(&root, wanted)),
        lacks: Box::new(|_| Ok(RecordIds::new())),
        excluded: RecordIds::new(),
        tmp,
        current,
        old,
        shared,
        source,
        current_id,
    }
}

impl Imported {
    /// 今の古い根を、取り込んだ時点のものとする。
    fn import_again(&mut self) {
        self.source.journal_last_seq = last_seq(&self.old);
    }

    /// 古い根だと示す手がかりを残す: 中の退避 (`backup`)、`broken/` の DB (`broken`)、今の根へ写した会話 (`turn`)。
    fn leave_evidence(&self, how: &str) {
        let dir = match how {
            "backup" => self.old.join("backups").join("daily").join("20261126"),
            "broken" => self.old.join("broken").join("20261128T000000000Z"),
            "turn" => {
                open_and_put(&self.old, NOW - 5_000, 2, drop);
                let turns = read_records(&self.old, "turn").unwrap();
                raw_put_envelope(&self.current, &turns[0]);
                return;
            }
            other => panic!("{other}"),
        };
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(self.old.join(DB_FILE), dir.join(DB_FILE)).unwrap();
    }

    /// 足した記録があって断られたときの、その様子。
    fn added(&self) -> OldRootAdded {
        match prepare(&self.opts()) {
            Err(ResetError::OldRootChanged { added, .. }) => added,
            other => panic!("not refused: {other:?}"),
        }
    }

    /// 足した様子 `discard_added` を確かめたとする指定。
    fn confirmed(&self, discard_added: OldRootAdded) -> ResetOptions<'_> {
        ResetOptions {
            target: Target::Old {
                current_root: &self.current,
                source: &self.source,
                current_has: HasAnyRecord(&*self.has),
                current_lacks: LackedRecords(&*self.lacks),
                excluded: &self.excluded,
                discard_added: Some(discard_added),
            },
            ..self.opts()
        }
    }

    fn opts(&self) -> ResetOptions<'_> {
        ResetOptions {
            target: Target::Old {
                current_root: &self.current,
                source: &self.source,
                current_has: HasAnyRecord(&*self.has),
                current_lacks: LackedRecords(&*self.lacks),
                excluded: &self.excluded,
                discard_added: None,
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

/// `--old`: 取り込みの後に古い根へ記録を足していれば (ジャーナルの行が増えた)、利用者がその様子を確かめていない
/// うちは、消さずに断る。確かめた様子が調べ直したものと違うとき (数が同じでも) も断り、同じなら消す。断るときも、
/// 処分しても消えない読めない退避を返す (手順の (0))。
///
/// verifies: AC-FR-220-2 (ストアの層: 足した記録は確かめた様子でだけ消す)
#[test]
fn reset_old_deletes_added_records_only_as_confirmed() {
    let mut t = imported("reset-old-changed");
    t.import_again();
    write_lines(&t.old, 3);
    let broken = t.shared.join("daily").join("20200101");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join(DB_FILE), b"not a database").unwrap();
    let err = prepare(&t.opts()).expect_err("changed");
    assert_eq!(err.exit_code(), 1);
    let ResetError::OldRootChanged {
        added,
        unreadable_backups,
        ..
    } = err
    else {
        panic!("{err}")
    };
    assert_eq!(
        added,
        OldRootAdded {
            lines: OldRootLines::Count(3),
            last_seq: t.source.journal_last_seq + 3,
            unfinished: false,
            only_here: 0,
        }
    );
    assert_eq!(unreadable_backups, std::slice::from_ref(&broken));
    for other in [
        OldRootAdded {
            lines: OldRootLines::Count(2),
            ..added
        },
        OldRootAdded {
            last_seq: added.last_seq - 1,
            ..added
        },
        OldRootAdded {
            unfinished: true,
            only_here: 0,
            ..added
        },
    ] {
        let err = prepare(&t.confirmed(other)).expect_err("not what was confirmed");
        assert!(
            matches!(&err, ResetError::OldRootChanged { added: a, .. } if *a == added),
            "{err}"
        );
    }
    assert!(t.old.join(DB_FILE).is_file());
    let p = prepare(&t.confirmed(added)).expect("as confirmed");
    let (done, marks) = t.run(p);
    assert!(done.left.is_empty(), "{done:?}");
    assert_eq!(marks.len(), 1);
    assert!(!t.old.exists());
}

/// `--old`: ジャーナルに書いて DB にコミットする前に止まった行 (DB の連番は取り込みのときのまま) も、足した行に
/// 数える。書きかけの末尾と書き直しの一時のファイルは、合わせて 1 と数える。
///
/// verifies: AC-FR-220-2 (ストアの層: コミットの前の行を黙って消さない), 03 §10.2 (足したかの判定)
#[test]
fn reset_old_counts_journal_lines_that_were_not_committed() {
    let mut t = imported("reset-old-uncommitted");
    t.import_again();
    let at_import = t.source.journal_last_seq;
    write_lines(&t.old, 1);
    raw_set_meta(&t.old, meta::JOURNAL_LAST_SEQ, &at_import.to_string());
    assert_eq!(
        t.added(),
        OldRootAdded {
            lines: OldRootLines::Count(1),
            last_seq: at_import + 1,
            unfinished: false,
            only_here: 0,
        }
    );

    t.import_again();
    t.source.journal_last_seq = at_import + 1;
    raw_set_meta(&t.old, meta::JOURNAL_LAST_SEQ, &(at_import + 1).to_string());
    drop(prepare(&t.opts()).expect("nothing was added"));
    let journal = journal_file(&t.old);
    let tmp = journal.with_extension("jsonl.tmp");
    std::fs::write(&tmp, b"").unwrap();
    assert_eq!(
        t.added().lines,
        OldRootLines::Count(1),
        "a rewrite leftover"
    );
    let mut bytes = std::fs::read(&journal).unwrap();
    bytes.extend_from_slice(b"{\"seq\":");
    std::fs::write(&journal, &bytes).unwrap();
    assert_eq!(t.added().lines, OldRootLines::Count(1), "both count as one");
    std::fs::remove_file(&tmp).unwrap();
    let added = t.added();
    assert_eq!(
        (added.lines, added.unfinished),
        (OldRootLines::Count(1), true),
        "a partial tail"
    );
    assert!(t.old.join(DB_FILE).is_file());
}

/// `--old`: 取り込みのときからあるチェックサムの合わない行 (途中でも最後でも) と、ジャーナルのファイルだけが短い
/// ことは、足した行にしない (DB の連番が同じなので)。行を足せば、それだけを数える。
///
/// verifies: AC-FR-220-2 (ストアの層: 開いていない古い根は確かめた内容のまま消せる), 03 §10.2 (足したかの判定)
#[test]
fn reset_old_ignores_bad_lines_from_before_the_import() {
    for last in [false, true] {
        let mut t = imported("reset-old-bad-line");
        write_lines(&t.old, 3);
        t.import_again();
        let journal = journal_file(&t.old);
        let text = std::fs::read_to_string(&journal).unwrap();
        let (from, to) = if last {
            ("line 2", "line X")
        } else {
            ("line 1", "line X")
        };
        assert_eq!(text.matches(from).count(), 1, "{text}");
        std::fs::write(&journal, text.replace(from, to)).unwrap();
        drop(prepare(&t.opts()).expect("nothing was added"));
        write_lines(&t.old, 1);
        assert_eq!(t.added().lines, OldRootLines::Count(1), "last: {last}");
    }

    // ジャーナルの行を失った。
    let mut t = imported("reset-old-short-journal");
    write_lines(&t.old, 3);
    t.import_again();
    std::fs::write(journal_file(&t.old), b"").unwrap();
    drop(prepare(&t.opts()).expect("nothing was added"));
    write_lines(&t.old, 2);
    assert_eq!(t.added().lines, OldRootLines::Count(2));
    // 足した行もジャーナルから失われていても、DB の連番で数える。
    std::fs::write(journal_file(&t.old), b"").unwrap();
    assert_eq!(t.added().lines, OldRootLines::Count(2), "only the database");
}

/// `--old`: 古い根の DB の連番が取り込みのときより減っていれば (前の写しに置き換わった)、足した行の連番が取り込みの
/// とき以下のことがあるので、0 件とせず、数えられないものとして確かめさせる。
///
/// verifies: AC-FR-220-2 (ストアの層: 数えられない古い根を黙って消さない), 03 §10.2 (足したかの判定)
#[test]
fn reset_old_cannot_count_when_the_sequence_went_back() {
    let mut t = imported("reset-old-back");
    write_lines(&t.old, 1);
    t.import_again();
    // 取り込みの後に 5 行多かった根が、前の写しに置き換わってから 2 行足された。
    t.source.journal_last_seq += 5;
    write_lines(&t.old, 2);
    let added = t.added();
    assert_eq!(added.lines, OldRootLines::WentBack);
    assert_eq!(added.confirm_word(), "discard");
    // ジャーナルだけが取り込みのときを超えていても (DB だけを前の写しに戻した)、数えられない。
    let at_import = std::mem::replace(&mut t.source.journal_last_seq, last_seq(&t.old) - 1);
    raw_set_meta(&t.old, meta::JOURNAL_LAST_SEQ, "0");
    assert_eq!(
        t.added().lines,
        OldRootLines::WentBack,
        "only the journal is ahead"
    );
    raw_set_meta(&t.old, meta::JOURNAL_LAST_SEQ, "not a number");
    assert_eq!(t.added().lines, OldRootLines::WentBack, "unreadable");
    raw_set_meta(&t.old, meta::JOURNAL_LAST_SEQ, &added.last_seq.to_string());
    t.source.journal_last_seq = at_import;
    drop(prepare(&t.confirmed(added)).expect("as confirmed"));
    write_lines(&t.old, 1);
    prepare(&t.confirmed(added)).expect_err("a line was added after it was confirmed");
}

/// `--old`: 取り込みの後に v0.4 で開いて閉じただけ (DB・退避・予備の領域のファイルの中身と更新時刻が変わるが、
/// ジャーナルは同じ) なら、取り込んだときの要約と違っても消せる (手順の (0))。
///
/// verifies: AC-FR-220-2 (ストアの層: 開いただけの古い根は確かめた内容のまま消せる)
#[test]
fn reset_old_deletes_an_old_root_only_opened_after_the_import() {
    let t = imported("reset-old-opened");
    // v0.4.0 で開いて閉じたときと同じ変わり方 (v0.4.0 と同じエンジン 03ad9ac で見た): DB を書き換え、退避の
    // DB を書き換え、日をまたげば日次の退避を足す。
    raw_set_meta(&t.old, "last_opened_by_v04", "1");
    let day = t.old.join("backups").join("daily").join("20991231");
    std::fs::create_dir_all(&day).unwrap();
    std::fs::copy(t.old.join(DB_FILE), day.join(DB_FILE)).unwrap();
    std::fs::write(t.old.join("reserve.space"), vec![0u8; 16]).unwrap();
    assert_ne!(
        FileSnapshot::take(&t.old).unwrap().digest(),
        t.source.files_sha256
    );
    let p = prepare(&t.opts()).expect("only opened");
    let (done, marks) = t.run(p);
    assert!(done.left.is_empty(), "{done:?}");
    assert_eq!(marks.len(), 1);
    assert!(!t.old.exists());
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
                current_has: HasAnyRecord(&*t.has),
                current_lacks: LackedRecords(&*t.lacks),
                excluded: &t.excluded,
                discard_added: None,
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
    assert!(matches!(err, ResetError::IdMismatch { .. }), "{err}");
    assert_eq!(err.next_step(), Some(NextStep::ByHand));
    assert_eq!(err.next_step_folder(&t.old), foreign);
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
            current_has: HasAnyRecord(&*t.has),
            current_lacks: LackedRecords(&*t.lacks),
            excluded: &t.excluded,
            discard_added: None,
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
    let journal = leftover.join(JOURNAL_DIR);
    std::fs::create_dir_all(&journal).unwrap();
    std::fs::write(
        journal.join("2026-11.jsonl"),
        b"{}
",
    )
    .unwrap();
    raw_mark_deleting(&leftover, "an-id");
    // リンクの先は、確かめたときと同じ一覧のフォルダ (一覧の比べでは見分けられない)。
    let moved = tmp.path().join("moved");
    let mut linked = false;

    // 確認を待つ間の差し替え。
    let p = prepare(&current(&root, None, &[])).expect("prepare");
    std::fs::rename(&leftover, &moved).unwrap();
    if make_dir_link(&moved, &leftover) {
        let err = p
            .run(&mut |v| panic!("no mark, got {v}"))
            .expect_err("replaced while waiting");
        assert!(matches!(err, ResetError::ChangedAfterCheck { .. }), "{err}");
        assert!(moved.join(JOURNAL_DIR).join("2026-11.jsonl").is_file());
        std::fs::remove_dir(&leftover)
            .or_else(|_| std::fs::remove_file(&leftover))
            .unwrap();
    }
    std::fs::rename(&moved, &leftover).unwrap();

    let p = prepare(&current(&root, None, &[])).expect("prepare");
    let mut swap = |dir: &Path| {
        std::fs::rename(dir, &moved).unwrap();
        linked = make_dir_link(&moved, dir);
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
    assert!(moved.join(JOURNAL_DIR).join("2026-11.jsonl").is_file());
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
    std::fs::write(own[0].join("evorag.partial"), "会話の写し").unwrap();
    // `._<名前>` は、evorag の作るファイルのもののほかは利用者のもの。
    for name in ["memo.txt", "._memo.txt"] {
        let mine = own[0].join(name);
        std::fs::write(&mine, b"mine").unwrap();
        for _ in 0..2 {
            let done = run_current(s.prepare().expect("prepare"));
            assert_eq!(done.left.len(), 1, "{done:?}");
            s.assert_kept_with_database();
            assert!(own[0].join(DB_FILE).is_file(), "the database copy is kept");
            assert!(mine.is_file());
            assert_eq!(siblings(&partial_only), ["evorag.partial", "memo.txt"]);
        }
        std::fs::rename(&mine, s.tmp.path().join(name)).unwrap();
    }
    std::fs::write(own[0].join("._evorag.redb"), b"os").unwrap();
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

/// 書き手の種類 (時刻を持つ記録を書くため)。
const TURN: KindSpec = KindSpec {
    journaled: true,
    ..KindSpec::new("turn", 1)
};

#[derive(serde::Serialize)]
struct Body {
    text: String,
}

/// 時刻 `at` に、記録を `n` 件書く (閉じるのは `close`)。
fn open_and_put(root: &Path, at: i64, n: usize, close: impl FnOnce(Arc<Store>)) {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(at)));
    let (store, _) = Store::open(OpenOptions {
        data_root: root.to_path_buf(),
        evorag_version: "0.4.0".into(),
        kinds: vec![TURN],
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, u64::try_from(at).unwrap())),
        config_file: None,
    })
    .expect("open the data root");
    let store = Arc::new(store);
    let (writer, handle) = Writer::new(store.clone()).expect("a writer");
    let thread = std::thread::spawn(move || writer.run());
    for i in 0..n {
        let mut e = Envelope::new(store.ids().next_id(), "turn", 1, store.clock().now(), "");
        e.set_body(&Body {
            text: format!("架空の発話 {i}"),
        })
        .unwrap();
        handle
            .submit_wait(WriteRequest::conversation(vec![WriteOp::Put(e)]))
            .expect("write a turn");
    }
    close(store);
    handle.shutdown();
    thread.join().expect("the writer stops");
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let target = to.join(e.file_name());
        if e.path().is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            std::fs::copy(e.path(), target).unwrap();
        }
    }
}

/// 古い根を取り込みの前の写しに置き換えてから使い、連番が取り込みのときとちょうど同じ (か少し多い) になっても、取り
/// 込みより後の時刻の行で「足した」と分かり、実際の数を示す。取り込みの前の時刻の行だけなら、足していない。
///
/// verifies: AC-FR-220-2 (ストアの層: 置き換えた根を黙って消さない), 03 §10.2 (足したかの判定)
#[test]
fn reset_old_sees_records_added_to_a_replaced_copy_by_their_time() {
    for more in [0, 1] {
        let mut t = imported("reset-old-replaced");
        let copy = t.tmp.path().join("copy");
        open_and_put(&t.old, NOW - 5_000, 2, drop);
        copy_dir(&t.old, &copy);
        open_and_put(&t.old, NOW - 4_000, 3, drop);
        t.import_again();
        drop(prepare(&t.opts()).expect("nothing was added"));
        std::fs::remove_dir_all(&t.old).unwrap();
        std::fs::rename(&copy, &t.old).unwrap();
        open_and_put(&t.old, NOW + 1, 3 + more, drop);
        assert_eq!(
            last_seq(&t.old),
            t.source.journal_last_seq + u64::try_from(more).unwrap()
        );
        let lines = u64::try_from(3 + more).unwrap();
        assert_eq!(t.added().lines, OldRootLines::Count(lines));
        // 時刻の無い `import.source` でも、連番では見る。
        t.source.imported_at = None;
        match more {
            0 => drop(prepare(&t.opts()).expect("not seen by the sequence")),
            n => {
                let n = u64::try_from(n).unwrap();
                assert_eq!(t.added().lines, OldRootLines::Count(n));
            }
        }
    }
}

/// [`old_root_crash_child`] に渡す古い根 (と、書いてから落ちるか)。
const CRASH_ROOT: &str = "EVORAG_TEST_OLD_ROOT_CRASH";
const CRASH_WRITE: &str = "EVORAG_TEST_OLD_ROOT_CRASH_WRITE";

/// 子のプロセス: 古い根を書き込みで開き、閉じずに落ちる (親が渡したときだけ)。
#[test]
fn old_root_crash_child() {
    let Some(root) = std::env::var_os(CRASH_ROOT) else {
        return;
    };
    let n = usize::from(std::env::var_os(CRASH_WRITE).is_some());
    open_and_put(Path::new(&root), NOW + 1, n, |_store| std::process::abort());
}

fn crash_in(root: &Path, write: bool) {
    let mut c = std::process::Command::new(std::env::current_exe().unwrap());
    c.args(["--exact", "old_root_crash_child"])
        .env(CRASH_ROOT, root);
    if write {
        c.env(CRASH_WRITE, "1");
    }
    let out = c.output().expect("start the child");
    assert!(!out.status.success(), "the child did not crash");
    read_meta(root).expect_err("the database needs a repair");
}

/// v0.4 が正しく閉じずに終わった古い根 (修復の要る DB) も、その場で修復せずに読み、開いただけなら消せ、足していれば
/// その数で確かめて消せる。今の根を消すときも同じ。
///
/// verifies: AC-FR-220-2 (ストアの層: 正しく閉じていない古い根), 03 §10.2 (古い根の読み方)
#[test]
fn reset_works_on_a_root_that_was_not_closed_properly() {
    for write in [false, true] {
        let mut t = imported("reset-old-crashed");
        open_and_put(&t.old, NOW - 5_000, 2, drop);
        t.import_again();
        crash_in(&t.old, write);
        let before = std::fs::read(t.old.join(DB_FILE)).unwrap();
        let p = if write {
            let added = t.added();
            assert_eq!(added.lines, OldRootLines::Count(1));
            prepare(&t.confirmed(added)).expect("as confirmed")
        } else {
            prepare(&t.opts()).expect("only opened")
        };
        assert!(
            std::fs::read(t.old.join(DB_FILE)).unwrap() == before,
            "the old root is not repaired in place"
        );
        let (done, marks) = t.run(p);
        assert!(done.left.is_empty(), "{done:?}");
        assert_eq!(marks.len(), 1);
        assert!(!t.old.exists());
    }

    let t = imported("reset-current-crashed");
    crash_in(&t.current, false);
    let p = prepare(&current(&t.current, None, &[])).expect("the current root");
    assert!(run_current(p).left.is_empty());
    assert!(!t.current.exists());
}

/// DB が壊れている・空・無い古い根は、0 件とせず、中の退避か `broken/` の DB の ID・今の根に写した会話の ID の
/// どれかで古い根と示せるときだけ、数えられないものとして確かめてから消せる。途中で止まった処分も続けられる。今の根
/// (`--old` なし) では、今までどおり断る。
///
/// verifies: AC-FR-220-2 (ストアの層: 壊れた古い根のために忘れるが止まり続けない), 03 §10.2 (古い根の読み方)
#[test]
fn reset_old_deletes_a_root_whose_database_is_broken_only_when_confirmed() {
    for evidence in ["backup", "broken", "turn"] {
        for how in ["damaged", "empty", "none"] {
            let t = imported("reset-old-broken");
            t.leave_evidence(evidence);
            break_db(&t.old, how);
            let label = format!("{evidence}, {how}");
            let added = t.added();
            assert_eq!(added.lines, OldRootLines::NoDatabase, "{label}");
            assert_eq!(added.confirm_word(), "discard");
            let p = prepare(&t.confirmed(added)).unwrap_or_else(|e| panic!("{label}: {e}"));
            let (done, marks) = t.run(p);
            assert!(done.left.is_empty(), "{label}: {done:?}");
            assert_eq!((marks.len(), t.old.exists()), (1, false), "{label}");
            assert_eq!(ids_of(&daily(&t.shared)), [Some(t.current_id.clone())]);
        }
    }

    // 途中で止まった処分の続きは、印があれば手がかりを求めない。印を書く前に止まったものは、手がかりを求める。DB が
    // 壊れたままのものは、数えられないものとして確かめる (DB を消した後の続きは、確かめて始めたものなので確かめない)。
    for (how, evidence, marked) in [
        ("damaged", true, false),
        ("damaged", false, true),
        ("damaged", false, false),
        ("none", true, false),
        ("none", false, true),
        ("none", false, false),
    ] {
        let label = format!("{how}, evidence: {evidence}, marked: {marked}");
        let t = imported("reset-old-broken-leftover");
        if evidence {
            t.leave_evidence("backup");
        }
        break_db(&t.old, how);
        let left = t.tmp.path().join(LEFT_NAME);
        std::fs::rename(&t.old, &left).unwrap();
        if marked {
            raw_mark_deleting(&left, &t.source.data_root_id);
        }
        if !marked && !evidence {
            let err = prepare(&t.opts()).expect_err("no evidence");
            assert!(
                matches!(&err, ResetError::OldRootUnconfirmed { path } if *path == left),
                "{err}"
            );
            assert_eq!(err.next_step_folder(&t.old), left);
            assert!(left.exists());
            continue;
        }
        let p = if (how, marked) == ("none", true) {
            prepare(&t.opts())
        } else {
            let added = t.added();
            assert_eq!(added.lines, OldRootLines::NoDatabase, "{label}");
            prepare(&t.confirmed(added))
        };
        let (done, marks) = t.run(p.unwrap_or_else(|e| panic!("{label}: {e}")));
        assert!(done.left.is_empty(), "{label}: {done:?}");
        assert_eq!((marks.len(), left.exists()), (1, false), "{label}");
    }

    let t = imported("reset-current-broken");
    std::fs::write(t.current.join(DB_FILE), b"not a database").unwrap();
    let err = prepare(&current(&t.current, None, &[])).expect_err("not a data root");
    assert!(matches!(err, ResetError::NotDataRoot { .. }), "{err}");
}

/// 古い根の消しかけのフォルダの名前。
const LEFT_NAME: &str = "data-v0.4-20261126T000000000Z.deleting-20261127T000000000Z";

/// 根 `root` の DB を、壊す・空にする・消す。
fn break_db(root: &Path, how: &str) {
    let db = root.join(DB_FILE);
    match how {
        "damaged" => std::fs::write(&db, b"not a database").unwrap(),
        "empty" => std::fs::write(&db, b"").unwrap(),
        "none" => std::fs::remove_file(&db).unwrap(),
        other => panic!("{other}"),
    }
}

/// 正しく閉じていない DB にする (redb の頭の、修復の要る印を立てる)。
fn unclean(root: &Path) {
    let db = root.join(DB_FILE);
    let mut b = std::fs::read(&db).unwrap();
    b[9] |= 2;
    std::fs::write(&db, &b).unwrap();
    read_meta(root).expect_err("the database needs a repair");
}

/// `discard` を打って確かめた様子 (連番などは、根により違う)。
const NO_DATABASE: OldRootAdded = OldRootAdded {
    lines: OldRootLines::NoDatabase,
    last_seq: 0,
    unfinished: false,
    only_here: 0,
};

/// 古い根と示せないので、確かめの語を求めずに (語があっても) 断る。フォルダ `root` には何も書かない。
fn refused_without_a_word(label: &str, t: &Imported, root: &Path) -> ResetError {
    let before = tree(root);
    let err = prepare(&t.opts()).expect_err(label);
    assert!(
        !matches!(err, ResetError::OldRootChanged { .. }),
        "{label}: a word would delete it ({err})"
    );
    assert!(err.next_step().is_some(), "{label}: {err}");
    prepare(&t.confirmed(NO_DATABASE)).expect_err(label);
    assert_eq!(tree(root), before, "{label}");
    err
}

/// DB が無いか壊れていて、古い根だと積極的に示せないフォルダは消さない: 空のフォルダ・今の根と重ならない会話だけを持つ
/// 根・別の v0.5 の根 (今の根と同じ会話を持っていても)・記録したパスだけが頼りの別の場所の根・親がジャンクションの根。
///
/// verifies: AC-FR-220-2 (ストアの層: 場所と名前だけでは消さない), 03 §10.2 (古い根の読み方)
#[test]
fn reset_old_refuses_a_root_without_a_database_unless_something_shows_it_is_the_old_one() {
    let unconfirmed = |e: &ResetError| {
        matches!(e, ResetError::OldRootUnconfirmed { .. })
            && e.next_step() == Some(NextStep::NoDatabase)
    };

    let t = imported("no-evidence-empty");
    std::fs::remove_dir_all(&t.old).unwrap();
    std::fs::create_dir(&t.old).unwrap();
    let err = refused_without_a_word("an empty folder", &t, &t.old);
    assert!(unconfirmed(&err), "{err}");

    for how in ["damaged", "empty", "none"] {
        let t = imported("no-evidence-v04");
        open_and_put(&t.old, NOW - 5_000, 2, drop);
        break_db(&t.old, how);
        let err = refused_without_a_word(how, &t, &t.old);
        assert!(unconfirmed(&err), "{how}: {err}");
    }

    for how in ["damaged", "none"] {
        let t = imported("no-evidence-v05");
        t.leave_evidence("turn");
        // `import.` で始まる `meta` の行は、`import-v04` で作った根だけが持つ。
        write_lines(&t.old, 1);
        break_db(&t.old, how);
        let err = refused_without_a_word(how, &t, &t.old);
        assert!(matches!(err, ResetError::IdMismatch { .. }), "{how}: {err}");
        assert_eq!(err.next_step(), Some(NextStep::ByHand));
    }
    let t = imported("no-evidence-v05-new");
    std::fs::remove_dir_all(&t.old).unwrap();
    make_v05_root(&t.old);
    break_db(&t.old, "none");
    refused_without_a_word("a new v0.5 root", &t, &t.old);

    let mut t = imported("no-evidence-elsewhere");
    std::fs::remove_dir_all(&t.old).unwrap();
    let name = t.old.file_name().unwrap().to_owned();
    let elsewhere = t.tmp.path().join("other-drive").join(&name);
    make_root(&elsewhere, 55, Some(&t.tmp.path().join("bk")));
    break_db(&elsewhere, "damaged");
    t.source.path = elsewhere.clone();
    let err = refused_without_a_word("elsewhere", &t, &elsewhere);
    assert!(unconfirmed(&err), "{err}");
    let link = t.tmp.path().join("link-parent");
    if make_dir_link(elsewhere.parent().unwrap(), &link) {
        t.source.path = link.join(&name);
        let err = refused_without_a_word("a parent junction", &t, &elsewhere);
        assert!(unconfirmed(&err), "{err}");
    }
}

/// 自分の ID の手がかりがあっても、中に別の ID の退避が混ざる・中の退避をほかが開いていれば、古い根と確かめられない。
///
/// verifies: AC-FR-220-2 (ストアの層: 別の根の退避を道連れにしない), 03 §10.2 (古い根の読み方)
#[test]
fn reset_old_refuses_a_root_without_a_database_when_its_backups_cannot_be_vouched_for() {
    let t = imported("mixed-backups");
    t.leave_evidence("broken");
    t.leave_evidence("turn");
    make_root(&t.tmp.path().join("other"), 7, Some(&t.old.join("backups")));
    break_db(&t.old, "damaged");
    let err = refused_without_a_word("mixed", &t, &t.old);
    assert!(matches!(err, ResetError::IdMismatch { .. }), "{err}");

    let t = imported("held-backup");
    t.leave_evidence("backup");
    t.leave_evidence("turn");
    break_db(&t.old, "none");
    let held = raw_hold_db(&daily(&t.old.join("backups"))[0]);
    let err = refused_without_a_word("held", &t, &t.old);
    assert!(matches!(err, ResetError::DbInUse { .. }), "{err}");
    drop(held);
    assert_eq!(t.added().lines, OldRootLines::NoDatabase);
}

/// `root` に v0.5 の根を作る (閉じる)。
fn make_v05_root(root: &Path) {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
    let (store, _) = Store::open_with(
        OpenOptions {
            data_root: root.to_path_buf(),
            evorag_version: "0.5.0".into(),
            kinds: Vec::new(),
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::with_seed(clock, 77)),
            config_file: None,
        },
        evorag_store::migrate::FormatPlan::v05(),
    )
    .expect("a v0.5 root");
    drop(store);
}

/// DB を読める古い根でも、evorag の作らないもの (利用者のファイル・中への書き出し・リンク) が、どの深さにあっても、
/// 消さずにその名前を示す。外へ移せば処分できる。
///
/// verifies: AC-FR-220-2 (ストアの層: 利用者のファイルを黙って消さない), 03 §10.2 (evorag の作らないもの)
#[test]
fn reset_old_refuses_files_that_evorag_did_not_make_at_any_depth() {
    for rel in [
        "memo.txt",
        "export/turn.jsonl",
        "backups/export/turn.jsonl",
        "backups/daily/20261126/memo.txt",
        "journal/memo.txt",
        "index/memo.txt",
        "broken/memo.txt",
        "evorag.redb.my-copy",
    ] {
        for (leftover, db) in [(false, true), (true, true), (true, false)] {
            let t = imported("foreign-files");
            if !db {
                // DB を消した後に止まった処分の続き。
                break_db(&t.old, "none");
            }
            let root = if leftover {
                let left = t.tmp.path().join(LEFT_NAME);
                std::fs::rename(&t.old, &left).unwrap();
                if !db {
                    raw_mark_deleting(&left, &t.source.data_root_id);
                }
                left
            } else {
                t.old.clone()
            };
            let mine = root.join(rel);
            std::fs::create_dir_all(mine.parent().unwrap()).unwrap();
            std::fs::write(&mine, b"mine").unwrap();
            let err = prepare(&t.opts()).expect_err(rel);
            let ResetError::OldRootForeign { path, names } = &err else {
                panic!("{rel}: {err}")
            };
            assert_eq!(*path, root);
            assert_eq!(names.len(), 1, "{names:?}");
            assert!(rel.starts_with(names[0].as_str()), "{rel}: {names:?}");
            assert_eq!(err.next_step(), Some(NextStep::MoveFilesOut));
            assert_eq!(err.next_step_folder(&t.old), root);
            assert!(mine.is_file());

            std::fs::rename(root.join(&names[0]), t.tmp.path().join("kept")).unwrap();
            let (done, _) = t.run(prepare(&t.opts()).unwrap_or_else(|e| panic!("{rel}: {e}")));
            assert!(done.left.is_empty(), "{rel}: {done:?}");
            assert!(!root.exists());
        }
    }

    let t = imported("foreign-link");
    let keep = TempDir::new("foreign-link-outside");
    let outside = keep.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    if make_dir_link(&outside, &t.old.join(JOURNAL_DIR).join("link")) {
        let err = prepare(&t.opts()).expect_err("a link");
        assert!(
            matches!(&err, ResetError::OldRootForeign { names, .. } if names == &["journal/link"]),
            "{err}"
        );
    }
    // evorag の作るフォルダの名前でも、リンクなら作らないもの。
    let t = imported("foreign-link-named");
    if make_dir_link(&outside, &t.old.join("cartridges")) {
        let err = prepare(&t.opts()).expect_err("a link");
        assert!(
            matches!(&err, ResetError::OldRootForeign { names, .. } if names == &["cartridges"]),
            "{err}"
        );
    }
}

/// 確認を待つ間に足されたファイルは消さない。(1) の前なら、何も変えずに断る。改名の後なら、そのフォルダを残して示す。
/// 古い根 (DB あり・なし)・消しかけ・今の根で同じ。
///
/// verifies: AC-FR-220-2 (ストアの層: 確かめた後に足したものを消さない), 03 §10.2 (確かめた後の変化)
#[test]
fn files_added_after_the_check_are_not_deleted() {
    for case in ["old", "old without a database", "leftover", "current"] {
        for renamed in [false, true] {
            let label = format!("{case}, renamed: {renamed}");
            let t = imported("added-after-check");
            let mut root = t.old.clone();
            let p = match case {
                "old" => prepare(&t.opts()),
                "old without a database" => {
                    t.leave_evidence("backup");
                    break_db(&t.old, "none");
                    prepare(&t.confirmed(t.added()))
                }
                "leftover" => {
                    root = t.tmp.path().join(LEFT_NAME);
                    std::fs::rename(&t.old, &root).unwrap();
                    prepare(&t.opts())
                }
                _ => {
                    root = t.current.clone();
                    prepare(&current(&t.current, None, &[]))
                }
            }
            .unwrap_or_else(|e| panic!("{label}: {e}"));
            let put = |dir: &Path| {
                std::fs::create_dir_all(dir.join("export")).unwrap();
                std::fs::write(dir.join("export").join("turn.jsonl"), b"mine").unwrap();
            };
            let mut marks = 0;
            let mut mark = |_: &str| {
                marks += 1;
                Ok(())
            };
            if renamed {
                let mut at = PathBuf::new();
                let mut add = |dir: &Path| {
                    at = dir.to_path_buf();
                    put(dir);
                };
                let hooks = RunHooks {
                    before_remove: Some(&mut add),
                    ..RunHooks::default()
                };
                let done = p
                    .run_with(&mut mark, hooks)
                    .unwrap_or_else(|e| panic!("{label}: {e}"));
                assert!(done.removed.is_empty(), "{label}: {done:?}");
                assert_eq!(done.left.len(), 1, "{label}: {done:?}");
                assert!(done.left[0].contains("turn.jsonl"), "{label}: {done:?}");
                assert!(at.join("export/turn.jsonl").is_file(), "{label}");
            } else {
                put(&root);
                let err = p.run(&mut mark).expect_err(&label);
                assert!(
                    matches!(&err, ResetError::ChangedAfterCheck { path, names }
                        if *path == root && names.iter().any(|n| n.ends_with("turn.jsonl"))),
                    "{label}: {err}"
                );
                assert!(root.join("export/turn.jsonl").is_file(), "{label}");
                assert_eq!(daily(&t.shared).len(), 2, "{label}");
            }
            assert_eq!(marks, 0, "{label}: not disposed");
        }
    }
}

/// [`copy_fails_child`] に渡す試験の場所。
const COPY_FAILS: &str = "EVORAG_TEST_COPY_FAILS";

/// 子のプロセス: 一時のフォルダを使えないまま、古い根と今の根の消す前の確かめをして、結果を書く。
#[test]
fn copy_fails_child() {
    let Some(base) = std::env::var_os(COPY_FAILS).map(PathBuf::from) else {
        return;
    };
    let source = std::fs::read_to_string(base.join("source.json")).unwrap();
    let source = ImportSource::parse(&source).unwrap();
    let root = base.join("data");
    let shared = base.join("shared");
    for discard_added in [None, Some(NO_DATABASE)] {
        let r = prepare(&ResetOptions {
            target: Target::Old {
                current_root: &root,
                source: &source,
                current_has: HasAnyRecord(&|_| true),
                current_lacks: LackedRecords(&|_| Ok(RecordIds::new())),
                excluded: &RecordIds::new(),
                discard_added,
            },
            backup_dir: Some(&shared),
            keep: &[],
            now_ms: NOW,
        });
        println!("OLD {:?}", r.map(|_| ()));
    }
    let r = prepare(&current(&root, Some(&shared), &[]));
    println!("CURRENT {:?}", r.map(|_| ()));
}

/// DB を読むための写しを作れない (一時のフォルダが無い・空きが無い) のは、DB が壊れているのとは違う: 正しく閉じて
/// いない健全な古い根・別の根・消しかけ・中の退避を、`discard` を確かめた後でも消さず、今の根もデータ根でないとは
/// 言わない。
///
/// verifies: AC-FR-220-2 (ストアの層: 写せない DB を壊れたとみなさない), 03 §10.2 (古い根の読み方)
#[test]
fn a_database_that_cannot_be_copied_is_not_taken_for_a_broken_one() {
    for case in ["old", "another root", "leftover", "inner backup", "current"] {
        let t = imported("copy-fails");
        // 手がかりがあっても (壊れた DB なら処分できる形でも)、写せなければ消さない。
        t.leave_evidence("turn");
        t.leave_evidence("backup");
        let mut which = "OLD";
        match case {
            "old" => unclean(&t.old),
            "another root" => {
                raw_set_meta(&t.old, meta::DATA_ROOT_ID, "another");
                unclean(&t.old);
            }
            "leftover" => {
                unclean(&t.old);
                std::fs::rename(&t.old, t.tmp.path().join(LEFT_NAME)).unwrap();
            }
            "inner backup" => {
                unclean(&daily(&t.old.join("backups"))[0]);
                break_db(&t.old, "none");
            }
            _ => {
                which = "CURRENT";
                unclean(&t.current);
            }
        }
        let source = serde_json::json!({
            "data_root_id": t.source.data_root_id,
            "path": t.source.path,
            "journal_last_seq": t.source.journal_last_seq,
            "imported_at": t.source.imported_at,
            "files": t.source.files,
            "files_sha256": t.source.files_sha256,
        });
        std::fs::write(t.tmp.path().join("source.json"), source.to_string()).unwrap();
        let gone = t.tmp.path().join("no-such-temp");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "copy_fails_child", "--nocapture"])
            .env(COPY_FAILS, t.tmp.path())
            .env("TMP", &gone)
            .env("TEMP", &gone)
            .env("TMPDIR", &gone)
            .output()
            .expect("start the child");
        assert!(out.status.success(), "{case}: {out:?}");
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let results: Vec<&str> = text.lines().filter(|l| l.contains(which)).collect();
        assert_eq!(results.len(), if which == "OLD" { 2 } else { 1 }, "{text}");
        for r in results {
            assert!(r.contains("Err(DbNotCopied"), "{case}: {r}");
        }
    }
}

/// 古い根と確かめられないものは、確かめの語があっても消さない: ID の違う根 (ジャーナルから DB を作り直した根を含む)・
/// DB が壊れていて evorag の作らないものを持つフォルダ・中の退避が別の根のものだけのフォルダ。どれも次にすることを
/// 示す。フォルダを手で消した後は、見つからない古い根として処分を記録できる。
///
/// verifies: AC-FR-220-2 (ストアの層: 別の根は消さない・次にすること), 03 §10.2 (古い根の読み方)
#[test]
fn reset_old_never_deletes_what_it_cannot_tell_to_be_the_old_root() {
    let any = NO_DATABASE;
    // v0.4 が壊れた DB を移し、ジャーナルから作り直した根 (ID が新しい)。
    let mut t = imported("reset-old-rebuilt");
    open_and_put(&t.old, NOW - 5_000, 2, drop);
    t.import_again();
    let dir = t.old.join("broken").join("20261128T000000000Z");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::rename(t.old.join(DB_FILE), dir.join(DB_FILE)).unwrap();
    open_and_put(&t.old, NOW + 1, 0, drop);
    assert_ne!(root_id(&t.old), t.source.data_root_id);
    let err = prepare(&t.confirmed(any)).expect_err("another ID");
    assert!(matches!(err, ResetError::IdMismatch { .. }), "{err}");
    assert_eq!(err.next_step(), Some(NextStep::ByHand));

    // 手で消した後の続け方。
    std::fs::remove_dir_all(&t.old).unwrap();
    let p = prepare(&t.opts()).expect("the folder is gone");
    assert!(!p.target_exists());
    let (done, marks) = t.run(p);
    assert!(done.left.is_empty(), "{done:?}");
    assert_eq!(marks.len(), 1);

    for with_db in [true, false] {
        let t = imported("reset-old-foreign");
        std::fs::remove_file(t.old.join(DB_FILE)).unwrap();
        std::fs::remove_file(t.old.join(LOCK_FILE)).unwrap();
        if with_db {
            std::fs::write(t.old.join(DB_FILE), b"not a database").unwrap();
        }
        std::fs::write(t.old.join("memo.txt"), b"mine").unwrap();
        let err = prepare(&t.confirmed(any)).expect_err("foreign");
        assert!(
            matches!(&err, ResetError::OldRootForeign { names, .. } if names == &["memo.txt"]),
            "{err}"
        );
        assert_eq!(err.next_step(), Some(NextStep::MoveFilesOut));
        assert!(t.old.join("memo.txt").is_file());
        assert_eq!(t.old.join(LOCK_FILE).exists(), with_db);
    }

    // 中の退避が別の根のものだけ。
    let t = imported("reset-old-other-inside");
    std::fs::write(t.old.join(DB_FILE), b"not a database").unwrap();
    make_root(&t.tmp.path().join("other"), 7, Some(&t.old.join("backups")));
    let err = prepare(&t.confirmed(any)).expect_err("another root");
    assert!(matches!(err, ResetError::IdMismatch { .. }), "{err}");
    assert!(t.old.exists());
}

/// 古い根の DB をほかが開いていれば、壊れたとせずに 2 で断り、次にすることを示す。
///
/// verifies: AC-FR-220-2 (ストアの層: 使用中の古い根), 03 §10.2 (古い根の読み方)
#[test]
fn reset_old_tells_a_database_in_use_from_a_broken_one() {
    let t = imported("reset-old-db-in-use");
    let held = raw_hold_db(&t.old);
    let err = prepare(&t.opts()).expect_err("in use");
    assert!(matches!(err, ResetError::DbInUse { .. }), "{err}");
    assert_eq!(
        (err.exit_code(), err.next_step()),
        (2, Some(NextStep::Retry))
    );
    drop(held);
    drop(prepare(&t.opts()).expect("after it was closed"));
}

/// 古い根のジャーナルのフォルダが無いのは、空とみなさずに、数えられないものとする。ジャーナルの場所やファイルの名前に
/// 別の種類のものがあれば、evorag の作らないものとして断る。
///
/// verifies: AC-FR-220-2 (ストアの層: 読めないジャーナル), 03 §10.2 (足したかの判定)
#[test]
fn reset_old_does_not_take_an_unreadable_journal_for_an_empty_one() {
    for how in ["none", "not a folder", "a folder for a file"] {
        let t = imported("reset-old-journal");
        let dir = t.old.join(JOURNAL_DIR);
        match how {
            "a folder for a file" => std::fs::create_dir(dir.join("2026-12.jsonl")).unwrap(),
            _ => {
                std::fs::remove_dir_all(&dir).unwrap();
                if how == "not a folder" {
                    std::fs::write(&dir, b"").unwrap();
                }
            }
        }
        if how == "none" {
            let added = t.added();
            assert_eq!(added.lines, OldRootLines::NoJournal);
            drop(prepare(&t.confirmed(added)).expect("as confirmed"));
            continue;
        }
        let err = prepare(&t.opts()).expect_err(how);
        assert!(matches!(err, ResetError::OldRootForeign { .. }), "{err}");
    }
}

// ---- 2026-12-03 の見直し: 消しかけの印・足した記録・無い古い根・壊れた DB の panic ----

/// 消しかけに DB があり、取り込みの後の記録を足していれば、古い根と同じく確かめる。古い根と消しかけの両方にあれば、数を
/// 足して 1 度で確かめる。DB を消した後の続きは、残ったジャーナルに新しいものが見えるときだけ確かめる。
///
/// verifies: AC-FR-220-2 (ストアの層: 消しかけの足した記録も黙って消さない), 03 §10.2 (途中で止まった後の続き)
#[test]
fn records_added_to_a_leftover_are_confirmed_too() {
    for marked in [false, true] {
        let mut t = imported("leftover-added");
        t.import_again();
        let copy = t.tmp.path().join("copy");
        copy_dir(&t.old, &copy);
        write_lines(&t.old, 3);
        let left = t.tmp.path().join(LEFT_NAME);
        std::fs::rename(&t.old, &left).unwrap();
        if marked {
            raw_mark_deleting(&left, &t.source.data_root_id);
        }
        let err = prepare(&t.opts()).expect_err("added");
        let ResetError::OldRootChanged { path, added, .. } = &err else {
            panic!("{err}")
        };
        assert_eq!((path, added.lines), (&left, OldRootLines::Count(3)));

        // 元の名前の場所にも古い根がある。
        std::fs::rename(&copy, &t.old).unwrap();
        assert_eq!(t.added().lines, OldRootLines::Count(3));
        write_lines(&t.old, 2);
        let both = t.added();
        assert_eq!(both.lines, OldRootLines::Count(5));
        assert_eq!(both.last_seq, t.source.journal_last_seq + 3);
        let (done, marks) = t.run(prepare(&t.confirmed(both)).expect("as confirmed"));
        assert!(done.left.is_empty(), "{done:?}");
        assert_eq!(
            (marks.len(), left.exists(), t.old.exists()),
            (1, false, false)
        );
    }

    let mut t = imported("leftover-added-no-db");
    t.import_again();
    write_lines(&t.old, 1);
    break_db(&t.old, "none");
    let left = t.tmp.path().join(LEFT_NAME);
    std::fs::rename(&t.old, &left).unwrap();
    raw_mark_deleting(&left, &t.source.data_root_id);
    // `import.` の行は v0.5 の跡なので、ここでは別の `meta` の行に見立てて消す。
    let journal = journal_file(&left);
    std::fs::remove_file(&journal).unwrap();
    drop(prepare(&t.opts()).expect("nothing newer is left"));
    let tmp = journal.with_extension("jsonl.tmp");
    std::fs::write(&tmp, b"").unwrap();
    assert_eq!(t.added().lines, OldRootLines::NoDatabase);
    std::fs::remove_file(&tmp).unwrap();
    // 残っている中の退避が新しい。
    let inner = left.join("backups").join("daily").join("20261128");
    copy_dir(&daily(&t.shared)[0], &inner);
    raw_set_meta(&inner, meta::DATA_ROOT_ID, &t.source.data_root_id);
    raw_set_meta(&inner, meta::JOURNAL_LAST_SEQ, "99");
    assert_eq!(t.added().lines, OldRootLines::NoDatabase);

    // 残っているジャーナルの連番だけが新しい (時計が戻っていた)。
    let mut t = imported("leftover-added-seq");
    t.import_again();
    open_and_put(&t.old, NOW - 5_000, 1, drop);
    break_db(&t.old, "none");
    let left = t.tmp.path().join(LEFT_NAME);
    std::fs::rename(&t.old, &left).unwrap();
    raw_mark_deleting(&left, &t.source.data_root_id);
    assert_eq!(t.added().lines, OldRootLines::NoDatabase);
}

/// 確かめたときに無かった古い根・消しかけが、確認を待つ間に現れたら、何も変えずに断る。外の退避を消している間に現れたら、
/// 処分したと記録しない。確かめた後に足された退避があれば、退避を 1 つも消さない。
///
/// verifies: AC-FR-220-2 (ストアの層: 戻した古い根を処分したと記録しない), 03 §10.2 (古い根が無いとき)
#[test]
fn an_old_root_that_comes_back_while_waiting_is_not_recorded_as_disposed() {
    for leftover in [false, true] {
        for during in [false, true] {
            let label = format!("leftover: {leftover}, during the deletion: {during}");
            let t = imported("comes-back");
            let away = t.tmp.path().join("away");
            std::fs::rename(&t.old, &away).unwrap();
            let back = if leftover {
                t.tmp.path().join(LEFT_NAME)
            } else {
                t.old.clone()
            };
            let p = prepare(&t.opts()).expect("the old root is missing");
            assert!(!p.target_exists());
            let mut mark = |v: &str| panic!("{label}: recorded {v}");
            if during {
                let mut put_back = |_: &Path| {
                    if away.exists() {
                        std::fs::rename(&away, &back)?;
                    }
                    Ok(())
                };
                let hooks = RunHooks {
                    before_backup: Some(&mut put_back),
                    ..RunHooks::default()
                };
                let done = p.run_with(&mut mark, hooks).expect("run");
                assert_eq!(done.left.len(), 1, "{label}: {done:?}");
                assert_eq!(done.disposed, None, "{label}");
            } else {
                std::fs::rename(&away, &back).unwrap();
                let err = p.run(&mut mark).expect_err(&label);
                assert!(
                    matches!(&err, ResetError::ChangedAfterCheck { .. }),
                    "{label}: {err}"
                );
                assert_eq!(err.next_step(), Some(NextStep::CheckAgain));
                assert_eq!(daily(&t.shared).len(), 2, "{label}");
            }
            assert!(back.join(DB_FILE).is_file(), "{label}");
        }
    }

    for missing in [false, true] {
        let t = imported("backup-after-check");
        if missing {
            std::fs::rename(&t.old, t.tmp.path().join("away")).unwrap();
        }
        let p = prepare(&t.opts()).expect("prepare");
        let seen = p.seen();
        let own = daily(&t.shared)
            .into_iter()
            .find(|b| backup_root_id(b).as_ref() == Some(&t.source.data_root_id))
            .expect("a backup of the old root");
        copy_dir(&own, &t.shared.join("daily").join("20250101"));
        let (done, marks) = t.run(p);
        assert_eq!(done.left.len(), 1, "{done:?}");
        assert!(done.left[0].contains("20250101"), "{done:?}");
        assert_eq!((done.backups_removed, marks.len()), (0, 0));
        assert_eq!(daily(&t.shared).len(), 3);
        // 次は、足された退避も示して続けられる。
        let p = prepare(&t.opts()).expect("again");
        assert_ne!(p.seen(), seen);
        assert_eq!(p.outside_backups(), 3);
        assert!(t.run(p).0.left.is_empty());
    }
}

/// 古い根が見つからないとき、消す外の退避に取り込みより新しいもの (か連番を読めないもの) があるか、置き場所に読めない
/// 退避があれば、`discard` で確かめる。古い根の退避が無ければ、読めない退避だけでは求めない。
///
/// verifies: AC-FR-220-2 (ストアの層: 移した根の退避を黙って消さない), 03 §10.2 (古い根が無いとき)
#[test]
fn a_missing_old_root_with_newer_or_unreadable_backups_needs_the_word() {
    for case in [
        "newer",
        "no sequence",
        "unreadable",
        "only unreadable",
        "as imported",
    ] {
        let t = imported("missing-root-backups");
        std::fs::rename(&t.old, t.tmp.path().join("away")).unwrap();
        let id = t.source.data_root_id.clone();
        let own: Vec<PathBuf> = ["daily", "weekly"]
            .iter()
            .flat_map(|k| std::fs::read_dir(t.shared.join(k)).unwrap())
            .map(|e| e.unwrap().path())
            .filter(|b| backup_root_id(b).as_ref() == Some(&id))
            .collect();
        assert_eq!(own.len(), 2);
        let broken = t.shared.join("daily").join("20200101");
        match case {
            "newer" => {
                let seq = (t.source.journal_last_seq + 1).to_string();
                raw_set_meta(&own[0], meta::JOURNAL_LAST_SEQ, &seq);
            }
            "no sequence" => raw_set_meta(&own[0], meta::JOURNAL_LAST_SEQ, "?"),
            "as imported" => {}
            _ => {
                std::fs::create_dir_all(&broken).unwrap();
                std::fs::write(broken.join(DB_FILE), b"not a database").unwrap();
                if case == "only unreadable" {
                    own.iter().for_each(|b| std::fs::remove_dir_all(b).unwrap());
                }
            }
        }
        let p = if matches!(case, "only unreadable" | "as imported") {
            prepare(&t.opts()).unwrap_or_else(|e| panic!("{case}: {e}"))
        } else {
            let added = t.added();
            assert_eq!(added.lines, OldRootLines::MissingRoot, "{case}");
            assert_eq!(added.confirm_word(), "discard");
            prepare(&t.confirmed(added)).unwrap_or_else(|e| panic!("{case}: {e}"))
        };
        let (done, marks) = t.run(p);
        assert!(done.left.is_empty(), "{case}: {done:?}");
        assert_eq!(marks.len(), 1, "{case}");
        assert_eq!(broken.exists(), case.contains("unreadable"), "{case}");
    }
}

/// 壊れた DB のバイト列で redb が panic しても、止まらずに、確かめた写しが壊れているものとして扱う (外の退避は、消さずに
/// 示す。今の根は、手がかりで確かめる道が無いので断る)。
///
/// verifies: AC-FR-220-2 (ストアの層: 壊れた DB で止まらない), 03 §10.2 (古い根の読み方)
#[test]
fn a_database_that_crashes_redb_is_handled_without_a_panic() {
    let mut t = imported("crashing-db");
    open_and_put(&t.old, NOW - 5_000, 20, drop);
    t.import_again();
    t.leave_evidence("backup");
    let db = t.old.join(DB_FILE);
    let good = std::fs::read(&db).unwrap();
    let backup = t.shared.join("daily").join("20200101");
    std::fs::create_dir_all(&backup).unwrap();
    let (mut asked, mut kept, mut refused) = (0, 0, 0);
    for page in (0..good.len()).step_by(4096) {
        let mut b = good.clone();
        let end = (page + 4096).min(b.len());
        b[page..end].fill(0);
        std::fs::write(&db, &b).unwrap();
        std::fs::write(backup.join(DB_FILE), &b).unwrap();
        match prepare(&t.opts()) {
            Ok(p) => kept += usize::from(!p.unreadable_backups().is_empty()),
            Err(ResetError::OldRootChanged { added, .. }) => {
                assert_eq!(added.lines, OldRootLines::NoDatabase, "page {page}");
                asked += 1;
            }
            Err(e) => panic!("page {page}: {e}"),
        }
        match prepare(&current(&t.old, None, &[])) {
            Ok(_) | Err(ResetError::NotDataRoot { .. }) => {}
            Err(ResetError::DbUnreadable { .. }) => refused += 1,
            Err(e) => panic!("page {page}: {e}"),
        }
    }
    assert_eq!(kept, 0, "the same bytes are read in the same way");
    assert!(asked > 0 && refused > 0, "asked {asked}, refused {refused}");

    // 外の退避だけが壊れている。
    std::fs::write(&db, &good).unwrap();
    let mut unreadable = 0;
    for page in (0..good.len()).step_by(4096) {
        let mut b = good.clone();
        let end = (page + 4096).min(b.len());
        b[page..end].fill(0);
        std::fs::write(backup.join(DB_FILE), &b).unwrap();
        let p = prepare(&t.opts()).unwrap_or_else(|e| panic!("page {page}: {e}"));
        unreadable += p.unreadable_backups().len();
    }
    // 古い根は、`meta` を読めても会話の記録を読めなければ、数えられないものとして確かめる (退避は `meta` だけで見分ける)。
    assert!(
        0 < unreadable && unreadable < asked,
        "unreadable {unreadable}, asked {asked}"
    );
}

/// 消しかけとみなすのは、印か、ID の合う DB を持つものだけ。名前の日時は、暦にあるものだけ。中に v0.5 の DB があれば断る。
///
/// verifies: AC-FR-218-1 (似た名前の別のフォルダを消さない), AC-FR-220-2, 03 §10.2 (消しかけの見分け)
#[test]
fn a_leftover_needs_a_mark_or_its_own_database() {
    let left_like = |t: &Imported, name: &str| {
        let left = t.tmp.path().join(name);
        std::fs::create_dir_all(left.join(JOURNAL_DIR)).unwrap();
        std::fs::write(left.join(JOURNAL_DIR).join("2026-11.jsonl"), b"").unwrap();
        left
    };

    let t = imported("leftover-no-mark");
    let left = left_like(&t, LEFT_NAME);
    let err = prepare(&t.opts()).expect_err("no mark");
    assert!(
        matches!(err, ResetError::OldRootUnconfirmed { .. }),
        "{err}"
    );
    assert_eq!(err.next_step_folder(&t.old), left);
    assert_eq!(
        err.rest_after_next_step(&t.old),
        std::slice::from_ref(&t.old)
    );
    raw_mark_deleting(&left, "another");
    let err = prepare(&t.opts()).expect_err("the mark of another root");
    assert!(matches!(err, ResetError::IdMismatch { .. }), "{err}");
    let id = &t.source.data_root_id;
    for not_a_mark in [
        "{}".to_owned(),
        format!("{{\"v\":2,\"data_root_id\":\"{id}\"}}"),
        format!("{{\"v\":1,\"data_root_id\":\"{id}\"}}{}", " ".repeat(1024)),
    ] {
        std::fs::write(left.join(DELETING_MARK), &not_a_mark).unwrap();
        prepare(&t.opts()).expect_err(&not_a_mark);
    }
    raw_mark_deleting(&left, &t.source.data_root_id);
    drop(prepare(&t.opts()).expect("marked"));
    // 印があっても、evorag の作らないものと、中の v0.5 の DB は消さない。
    std::fs::write(left.join("memo.txt"), b"mine").unwrap();
    let err = prepare(&t.opts()).expect_err("foreign");
    assert!(matches!(err, ResetError::OldRootForeign { .. }), "{err}");
    std::fs::remove_file(left.join("memo.txt")).unwrap();
    let v05 = t.tmp.path().join("v05");
    make_v05_root(&v05);
    let inner = left.join("backups").join("daily").join("20261126");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::copy(v05.join(DB_FILE), inner.join(DB_FILE)).unwrap();
    let err = prepare(&t.opts()).expect_err("a v0.5 database inside");
    assert!(matches!(err, ResetError::UnknownLeftover { .. }), "{err}");
    assert_eq!(err.next_step(), Some(NextStep::ByHand));
    assert_eq!(err.next_step_folder(&t.old), left);
    // DB を読めて ID が合う消しかけでも同じ。
    std::fs::remove_file(left.join(DELETING_MARK)).unwrap();
    std::fs::copy(t.old.join(DB_FILE), left.join(DB_FILE)).unwrap();
    let err = prepare(&t.opts()).expect_err("a v0.5 database inside");
    assert!(matches!(err, ResetError::UnknownLeftover { .. }), "{err}");

    // ジャーナルに v0.5 の跡がある (DB を消した後の、今の根の消しかけに見えるもの)。
    let t = imported("leftover-v05-journal");
    let left = t.tmp.path().join(LEFT_NAME);
    make_v05_root(&left);
    write_lines_v05(&left);
    break_db(&left, "none");
    raw_mark_deleting(&left, &t.source.data_root_id);
    let err = prepare(&t.opts()).expect_err("a v0.5 journal");
    assert!(matches!(err, ResetError::UnknownLeftover { .. }), "{err}");

    // 暦に無い日時の名前は、消しかけとして扱わない。
    let t = imported("leftover-no-date");
    let left = left_like(
        &t,
        &format!("{}.deleting-99999999T999999999Z", old_name(&t)),
    );
    let p = prepare(&t.opts()).expect("only the old root");
    assert_eq!(p.leftovers().count(), 0);
    assert!(t.run(p).0.left.is_empty());
    assert!(left.exists());

    // `--old` なし。
    let t = imported("leftover-current");
    let left = left_like(&t, "data.deleting-20261127T000000000Z");
    let err = prepare(&current(&t.current, None, &[])).expect_err("no mark");
    assert!(matches!(err, ResetError::UnknownLeftover { .. }), "{err}");
    raw_mark_deleting(&left, "an-id");
    std::fs::write(left.join("memo.txt"), b"mine").unwrap();
    let err = prepare(&current(&t.current, None, &[])).expect_err("foreign");
    assert!(matches!(err, ResetError::UnknownLeftover { .. }), "{err}");
    std::fs::remove_file(left.join("memo.txt")).unwrap();
    drop(prepare(&current(&t.current, None, &[])).expect("marked"));
    // 空のフォルダ (印を消した後に止まった) は、確かめずに消せる。
    std::fs::remove_dir_all(&left).unwrap();
    std::fs::create_dir(&left).unwrap();
    std::fs::write(left.join(".DS_Store"), b"").unwrap();
    drop(prepare(&current(&t.current, None, &[])).expect("empty"));
    std::fs::write(left.join("._mine"), b"").unwrap();
    prepare(&current(&t.current, None, &[])).expect_err("a file of the user");
}

/// v0.5 の根のジャーナルに、v0.5 の跡になる行を足す。
fn write_lines_v05(root: &Path) {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
    let (store, _) = Store::open_with(
        OpenOptions {
            data_root: root.to_path_buf(),
            evorag_version: "0.5.0".into(),
            kinds: vec![TURN],
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::with_seed(clock, 78)),
            config_file: None,
        },
        evorag_store::migrate::FormatPlan::v05(),
    )
    .expect("open the v0.5 root");
    let (writer, handle) = Writer::new(Arc::new(store)).expect("a writer");
    let thread = std::thread::spawn(move || writer.run());
    handle
        .submit_wait(WriteRequest::conversation(vec![WriteOp::SetMetaLatest {
            key: meta::IMPORT_OLD_ROOT.into(),
            value: "kept".into(),
        }]))
        .expect("write a line");
    handle.shutdown();
    thread.join().expect("the writer stops");
}

fn old_name(t: &Imported) -> String {
    t.old.file_name().unwrap().to_str().unwrap().to_owned()
}

/// 改名のすぐ後に印を書き、外の退避に触れる前にある。中身を消し切れずに止まっても、印は残り、次の `reset` が続ける。
///
/// verifies: AC-FR-218-1 (途中で止まっても、次の reset で続きが終わる), 03 §10.2 (消しかけの印)
#[test]
fn the_mark_is_written_before_anything_is_deleted_and_removed_last() {
    for old in [false, true] {
        let mut t = imported("mark-order");
        // v0.4 の書く行 (`import.` の `meta` の行は、v0.5 の跡になる)。
        open_and_put(&t.old, NOW - 1000, 1, |_| {});
        write_lines(&t.current, 1);
        t.import_again();
        let p = if old {
            prepare(&t.opts())
        } else {
            prepare(&current(&t.current, Some(&t.shared), &[]))
        }
        .expect("prepare");
        let id = if old {
            t.source.data_root_id.clone()
        } else {
            t.current_id.clone()
        };
        let parent = t.tmp.path().to_path_buf();
        let left = || {
            std::fs::read_dir(&parent)
                .unwrap()
                .map(|e| e.unwrap().path())
                .find(|p| p.to_string_lossy().contains(".deleting-"))
                .expect("the renamed folder")
        };
        let seen = std::cell::Cell::new(0);
        let mut before_backup = |_: &Path| {
            let mark = std::fs::read_to_string(left().join(DELETING_MARK))?;
            assert!(mark.contains(&id), "{mark}");
            assert!(left().join(DB_FILE).is_file());
            seen.set(seen.get() + 1);
            Ok(())
        };
        let hold = std::cell::RefCell::new(None);
        let mut before_remove = |dir: &Path| {
            hold.replace(Some(hold_file(&journal_file(dir))));
        };
        let hooks = RunHooks {
            before_backup: Some(&mut before_backup),
            before_remove: Some(&mut before_remove),
            ..RunHooks::default()
        };
        let done = p
            .run_with(&mut |v| panic!("recorded {v}"), hooks)
            .expect("run");
        assert!(seen.get() > 0);
        assert_eq!(done.left.len(), 1, "{done:?}");
        let half = left();
        assert!(!half.join(DB_FILE).exists());
        assert!(half.join(DELETING_MARK).is_file());
        drop(hold.take());
        let p = if old {
            prepare(&t.opts())
        } else {
            prepare(&current(&t.current, Some(&t.shared), &[]))
        }
        .expect("the rest");
        let done = p.run(&mut |_| Ok(())).expect("run");
        assert!(done.left.is_empty(), "{done:?}");
        assert!(!half.exists());
    }
}

/// `file` を、ほかが消せないように持つ (落とすと放す)。
#[cfg(windows)]
fn hold_file(file: &Path) -> impl Drop + use<> {
    use std::os::windows::fs::OpenOptionsExt;
    struct Held {
        _file: std::fs::File,
    }
    impl Drop for Held {
        fn drop(&mut self) {}
    }
    Held {
        _file: std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(file)
            .unwrap(),
    }
}

/// `file` を、ほかが消せないように持つ (落とすと放す)。
#[cfg(unix)]
fn hold_file(file: &Path) -> impl Drop + use<> {
    use std::os::unix::fs::PermissionsExt;
    struct Held(PathBuf);
    impl Drop for Held {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
    }
    let dir = file.parent().unwrap().to_path_buf();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    Held(dir)
}

/// 同じ ID の退避 (中の `backups/`・`broken/`・外の置き場所) に取り込みより新しいものがあれば、根が取り込みのときのまま
/// でも、数えられないものとして確かめる。取り込みのときと同じ連番なら、足していない。
///
/// verifies: AC-FR-220-2 (ストアの層: 退避にだけある記録を黙って消さない), 03 §10.2 (足したかの判定)
#[test]
fn a_backup_newer_than_the_import_cannot_be_counted() {
    for place in ["daily", "broken", "outside"] {
        let mut t = imported("newer-backup");
        t.import_again();
        let copy = t.tmp.path().join("copy");
        copy_dir(&t.old, &copy);
        let dir = match place {
            "daily" => t.old.join("backups").join("daily").join("20261128"),
            "broken" => t.old.join("broken").join("20261128T000000000Z"),
            _ => t.shared.join("daily").join("20261128"),
        };
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(t.old.join(DB_FILE), dir.join(DB_FILE)).unwrap();
        drop(prepare(&t.opts()).unwrap_or_else(|e| panic!("{place}: {e}")));
        write_lines(&copy, 1);
        std::fs::copy(copy.join(DB_FILE), dir.join(DB_FILE)).unwrap();
        let added = t.added();
        assert_eq!(added.lines, OldRootLines::NewerBackup, "{place}");
        assert_eq!(added.last_seq, t.source.journal_last_seq + 1, "{place}");
        assert_eq!(added.confirm_word(), "discard");
        drop(prepare(&t.confirmed(added)).unwrap_or_else(|e| panic!("{place}: {e}")));
        // 根がその連番まで持っていれば (v0.4 で使い続けた)、数で確かめ、新しい退避の数を添える。
        write_lines(&t.old, 1);
        let added = t.added();
        assert_eq!(added.lines, OldRootLines::Count(1), "{place}");
        let p = prepare(&t.confirmed(added)).unwrap_or_else(|e| panic!("{place}: {e}"));
        assert_eq!(p.inside_dbs().newer, 1, "{place}");
        drop(p);
        raw_remove_meta(&dir, meta::JOURNAL_LAST_SEQ);
        assert_eq!(t.added().lines, OldRootLines::NewerBackup, "{place}");
        // 中の読めない退避は、根より新しくないと言えない (`broken/` と、消さない外のものは別)。
        std::fs::write(dir.join(DB_FILE), b"not a database").unwrap();
        let expected = match place {
            "daily" => OldRootLines::NewerBackup,
            _ => OldRootLines::Count(1),
        };
        assert_eq!(t.added().lines, expected, "{place}");
    }
}

/// 消しかけの印を書けなければ、何も消さない。印の無い・書きかけの印の消しかけは、退避に触れる前に印を書き直す。
///
/// verifies: AC-FR-218-1 (途中で止まっても続けられる), 03 §10.2 (消しかけの印)
#[test]
fn nothing_is_deleted_without_the_mark() {
    let t = imported("mark-fails");
    std::fs::create_dir(t.current.join(DELETING_MARK)).unwrap();
    let done = run_current(prepare(&current(&t.current, Some(&t.shared), &[])).expect("prepare"));
    assert_eq!(done.left.len(), 1, "{done:?}");
    assert!(done.left[0].contains("the mark"), "{done:?}");
    let left = t.tmp.path().join("data.deleting-20261127T000000000Z");
    assert!(left.join(DB_FILE).is_file());
    assert_eq!((done.removed.len(), daily(&t.shared).len()), (0, 2));

    for mark in [None, Some("{\"v\":1,\"data_ro")] {
        let t = imported("mark-again");
        let left = t.tmp.path().join(LEFT_NAME);
        std::fs::rename(&t.old, &left).unwrap();
        if let Some(mark) = mark {
            std::fs::write(left.join(DELETING_MARK), mark).unwrap();
        }
        let mut seen = 0;
        let mut before_backup = |_: &Path| {
            let mark = std::fs::read_to_string(left.join(DELETING_MARK))?;
            assert!(mark.contains(&t.source.data_root_id), "{mark}");
            seen += 1;
            Ok(())
        };
        let hooks = RunHooks {
            before_backup: Some(&mut before_backup),
            ..RunHooks::default()
        };
        let p = prepare(&t.opts()).expect("prepare");
        let done = p.run_with(&mut |_| Ok(()), hooks).expect("run");
        assert!(done.left.is_empty() && !left.exists(), "{done:?}");
        assert_eq!(seen, 2);
    }
}

/// 示したもののハッシュは、消しかけのファイルと、外の退避の大きさ・更新時刻でも変わる。待つ間に置かれた `._*` は消さない。
///
/// verifies: AC-FR-220-2 (示したものだけを消す), 03 §10.2 (確かめた後の変化)
#[test]
fn the_shown_state_covers_leftovers_and_backups() {
    let t = imported("seen");
    let left = t.tmp.path().join(LEFT_NAME);
    copy_dir(&t.old, &left);
    let seen = || prepare(&t.opts()).expect("prepare").seen();
    let first = seen();
    assert_eq!(seen(), first);
    std::fs::write(left.join("reserve.space"), b"x").unwrap();
    let second = seen();
    assert_ne!(second, first, "a file in the leftover");
    let own = daily(&t.shared)
        .into_iter()
        .find(|b| backup_root_id(b).as_ref() == Some(&t.source.data_root_id))
        .expect("a backup of the old root");
    raw_set_meta(&own, "test.note", "changed");
    let third = seen();
    assert_ne!(third, second, "the same path, another content");
    let db = std::fs::File::options().write(true).open(own.join(DB_FILE));
    db.unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
    assert_ne!(seen(), third, "the same size, another time");

    let p = prepare(&t.opts()).expect("prepare");
    std::fs::write(t.old.join("._mine"), b"mine").unwrap();
    let err = p.run(&mut |_| Ok(())).expect_err("a file of the user");
    assert!(matches!(err, ResetError::ChangedAfterCheck { .. }), "{err}");
}

/// 中身の無い消しかけは、移した古い根の代わりにならない (外の退避は、見つからないときと同じに確かめる)。
///
/// verifies: AC-FR-220-2 (ストアの層: 移した根の退避を黙って消さない), 03 §10.2 (古い根が無いとき)
#[test]
fn an_empty_leftover_does_not_stand_for_a_moved_old_root() {
    let t = imported("empty-leftover");
    std::fs::rename(&t.old, t.tmp.path().join("away")).unwrap();
    std::fs::create_dir(t.tmp.path().join(LEFT_NAME)).unwrap();
    let p = prepare(&t.opts()).expect("prepare");
    assert!(p.nothing_found() && p.leftovers().count() == 1);
    drop(p);
    let broken = t.shared.join("daily").join("20200101");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join(DB_FILE), b"not a database").unwrap();
    assert_eq!(t.added().lines, OldRootLines::MissingRoot);
}

/// `--old` なし: 今の根があるとき、別の ID の根 (正しく閉じていてもいなくても) を、消しかけの名前だけで消さない。同じ ID
/// の根と、印のあるもの (止まった後に evorag を起動して、今の根が新しい ID になった) は続ける。
///
/// verifies: AC-FR-218-1 (別の根を道連れにしない), 03 §10.2 (消しかけの見分け)
#[test]
fn reset_does_not_take_another_root_for_its_leftover() {
    for closed in [true, false] {
        let t = imported("leftover-other-root");
        let left = t.tmp.path().join("data.deleting-20261127T000000000Z");
        let id = make_root(&left, 42, None);
        if !closed {
            unclean(&left);
        }
        let err = prepare(&current(&t.current, None, &[])).expect_err("another root");
        assert!(matches!(err, ResetError::UnknownLeftover { .. }), "{err}");
        raw_mark_deleting(&left, "another");
        let err = prepare(&current(&t.current, None, &[])).expect_err("the mark of another");
        assert!(matches!(err, ResetError::UnknownLeftover { .. }), "{err}");
        raw_mark_deleting(&left, &id);
        drop(prepare(&current(&t.current, None, &[])).expect("marked"));
        std::fs::remove_dir_all(&left).unwrap();
        copy_dir(&t.current, &left);
        drop(prepare(&current(&t.current, None, &[])).expect("the same ID"));
    }
    // 今の根が無ければ、どの根のものでも続きを消す。
    let t = imported("leftover-no-current");
    make_root(
        &t.tmp.path().join("data.deleting-20261127T000000000Z"),
        42,
        None,
    );
    std::fs::remove_dir_all(&t.current).unwrap();
    drop(prepare(&current(&t.current, None, &[])).expect("no current root"));
}

/// 読める古い根の中の DB (退避と `broken/`) の数と、そのうち別の ID か ID を読めないものの数を返す。中の DB をほかが
/// 開いていれば、どの根のものか確かめられないので断る。
///
/// verifies: AC-FR-220-2 (ストアの層: 中の退避も消すことを示す), 03 §10.2 (中の退避)
#[test]
fn the_databases_inside_the_old_root_are_counted() {
    let t = imported("inside-dbs");
    assert_eq!(
        prepare(&t.opts()).unwrap().inside_dbs(),
        OldRootInside::default()
    );
    t.leave_evidence("backup");
    t.leave_evidence("broken");
    let damaged = t.old.join("broken").join("20261129T000000000Z");
    std::fs::create_dir_all(&damaged).unwrap();
    std::fs::write(damaged.join(DB_FILE), b"not a database").unwrap();
    make_root(&t.tmp.path().join("other"), 7, Some(&t.old.join("backups")));
    let p = prepare(&t.opts()).unwrap();
    // 別の根の日次と週次。
    assert_eq!(
        p.inside_dbs(),
        OldRootInside {
            count: 5,
            others: 3,
            newer: 0
        }
    );
    drop(p);
    let held = raw_hold_db(&daily(&t.old.join("backups"))[0]);
    let err = prepare(&t.opts()).expect_err("in use");
    assert!(matches!(err, ResetError::DbInUse { .. }), "{err}");
    drop(held);
}

/// 古い根の中に `storage.backup_dir` があるとき: `<古い根>/backups` は中身を見て、ほかの場所は中身に依らず断り、中身を
/// 移してから設定を直すことを示す。今の根・状態のフォルダとの重なりも、手で消すことは示さない。
///
/// verifies: AC-FR-220-2 (ストアの層: 次にすること), 03 §10.2 (次にすること)
#[test]
fn a_backup_dir_inside_the_old_root_is_refused_with_its_own_next_step() {
    for (name, other, refused) in [
        ("backups", false, false),
        ("backups", true, true),
        ("my-backups", false, true),
    ] {
        let mut t = imported("backup-dir-inside-old");
        let dir = t.old.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        if other {
            make_root(&t.tmp.path().join("other"), 7, Some(&dir));
        }
        t.shared = dir.clone();
        match prepare(&t.opts()) {
            Ok(_) => assert!(!refused, "{name}"),
            Err(e) => {
                assert!(refused, "{name}: {e}");
                let ResetError::BackupDirInside { dir: d, backup, .. } = &e else {
                    panic!("{name}: {e}")
                };
                assert_eq!((d, backup.is_some()), (&dir, other));
                assert_eq!(e.next_step(), Some(NextStep::MoveBackupDir));
                assert!(!NextStep::MoveBackupDir.deletes_by_hand());
            }
        }
    }
    let t = imported("overlap-next");
    let state = t.old.join("state");
    std::fs::create_dir(&state).unwrap();
    let err = prepare(&ResetOptions {
        keep: &[&state],
        ..t.opts()
    })
    .expect_err("the state folder is inside");
    assert_eq!(err.next_step(), Some(NextStep::Overlap));
    assert!(!NextStep::Overlap.deletes_by_hand());
}

/// `pre-op` の中の TOML は、使っている設定の名前のものだけを設定の写しとする。チェックサムの合わない行のあるジャーナルの
/// 会話は、DB の無い根の手がかりにしない。
///
/// verifies: AC-FR-220-2 (ストアの層: 利用者のファイルを黙って消さない), 03 §10.2 (evorag の作らないもの・古い根の読み方)
#[test]
fn other_toml_files_and_damaged_journals_are_not_evidence() {
    let t = imported("pre-op-toml");
    let dir = t
        .old
        .join("backups")
        .join("pre-op")
        .join("20261126T000000000Z-repair-v0.4");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.toml"), b"").unwrap();
    std::fs::write(dir.join("mine.toml"), b"").unwrap();
    let err = prepare(&t.opts()).expect_err("a file of the user");
    assert!(
        matches!(&err, ResetError::OldRootForeign { names, .. }
            if names == &["backups/pre-op/20261126T000000000Z-repair-v0.4/mine.toml"]),
        "{err}"
    );
    let config = t.tmp.path().join("config").join("mine.toml");
    drop(
        prepare(&ResetOptions {
            keep: &[&config],
            ..t.opts()
        })
        .expect("the name of the config in use"),
    );

    let t = imported("bad-line-evidence");
    t.leave_evidence("turn");
    break_db(&t.old, "none");
    drop(prepare(&t.confirmed(t.added())).expect("the conversation shows it"));
    let journal = journal_file(&t.old);
    let mut text = std::fs::read_to_string(&journal).unwrap();
    text.insert_str(
        0,
        "{\"seq\":1,\"op\":\"meta\",\"sum\":\"0000000000000000\"}\n",
    );
    std::fs::write(&journal, text).unwrap();
    let err = prepare(&t.opts()).expect_err("a damaged line");
    assert!(
        matches!(err, ResetError::OldRootUnconfirmed { .. }),
        "{err}"
    );
}

/// リンクの古い根は、リンクの先を示して断り、次にすることもリンクのもの。
///
/// verifies: AC-FR-220-2 (ストアの層: 次にすること), 03 §10.2 (次にすること)
#[test]
fn a_linked_old_root_is_refused_with_its_target() {
    let t = imported("linked-old");
    let real = t.tmp.path().join("real-old");
    std::fs::rename(&t.old, &real).unwrap();
    if !make_dir_link(&real, &t.old) {
        eprintln!("skipped: this system cannot make a directory link here");
        return;
    }
    let err = prepare(&t.opts()).expect_err("a link");
    let ResetError::Link { to: Some(to), .. } = &err else {
        panic!("{err:?}")
    };
    assert!(to.ends_with("real-old"), "{}", to.display());
    assert_eq!(err.next_step(), Some(NextStep::Link));
}

/// 取り込みの前に `n` 件のターンを古い根に書き、先頭の `copied` 件だけが今の根にある取り込み (今の根を本当に読む)。
fn imported_with_turns(label: &str, n: usize, copied: usize) -> (Imported, Vec<Envelope>) {
    let mut t = imported(label);
    open_and_put(&t.old, NOW - 5_000, n, drop);
    t.import_again();
    let turns = read_records(&t.old, "turn").unwrap();
    assert_eq!(turns.len(), n);
    for e in &turns[..copied] {
        raw_put_envelope(&t.current, e);
    }
    let root = t.current.clone();
    t.lacks = Box::new(move |wanted| lacked_records(&root, wanted));
    (t, turns)
}

/// 古い根にだけある会話だけがあるときの様子。
fn only_here(n: u32) -> OldRootAdded {
    OldRootAdded {
        lines: OldRootLines::Count(0),
        last_seq: 0,
        unfinished: false,
        only_here: n,
    }
}

/// 今の根に無い会話が古い根にあれば、その数を確かめるまで消さない (今の根が DB を失い、欠けたジャーナルから作り直された)。
/// 今の根にある・取り込みで除いた・今の根で消した会話は数えず、今の根で壊れている記録は数える。正しく閉じていない古い
/// 根でも同じ。取り込みの後に足した会話は、増えた行だけで数える。
///
/// verifies: AC-FR-220-2 (ストアの層: 古い根にだけある会話), 03 §10.2 (古い根にだけある会話)
#[test]
fn reset_old_counts_the_conversation_that_is_only_in_the_old_root() {
    let (t, _) = imported_with_turns("reset-only-none", 3, 3);
    let (done, _) = t.run(prepare(&t.opts()).expect("nothing is missing"));
    assert!(done.left.is_empty() && !t.old.exists());

    for unclean in [false, true] {
        let (t, _) = imported_with_turns("reset-only-here", 5, 3);
        if unclean {
            crash_in(&t.old, false);
        }
        let added = t.added();
        assert_eq!(added, only_here(2), "unclean {unclean}");
        assert_eq!(added.confirm_word(), "2");
        for other in [only_here(1), only_here(3)] {
            prepare(&t.confirmed(other)).expect_err("not what was confirmed");
        }
        assert!(t.old.join(DB_FILE).is_file());
        let p = prepare(&t.confirmed(added)).expect("as confirmed");
        let (done, marks) = t.run(p);
        assert!(done.left.is_empty(), "{done:?}");
        assert_eq!((marks.len(), t.old.exists()), (1, false));
    }

    // 取り込みで除いた記録。
    let (mut t, turns) = imported_with_turns("reset-only-excluded", 5, 3);
    let report = format!(
        "{{\"v\":1,\"excluded\":[{{\"kind\":\"turn\",\"id\":\"{}\",\"reason\":\"broken\"}}]}}",
        turns[3].id
    );
    t.excluded = excluded_records(&report);
    assert_eq!(t.added(), only_here(1));

    // 今の根で消した会話 (ジャーナルの削除の行) と、今の根で壊れている会話。
    let (t, turns) = imported_with_turns("reset-only-deleted", 5, 5);
    open_and_put(&t.current, NOW - 1_000, 0, drop);
    delete_turn(&t.current, &turns[0]);
    drop(prepare(&t.opts()).expect("deleted by the user"));
    raw_corrupt_record(&t.current, "turn", turns[1].id);
    assert_eq!(t.added(), only_here(1));

    // 取り込みの後に足した 3 件は、増えた行としてだけ数える。打つ数は合わせたもの。
    let (t, _) = imported_with_turns("reset-only-both", 5, 3);
    open_and_put(&t.old, NOW + 1, 3, drop);
    let added = t.added();
    assert_eq!(
        (added.lines, added.only_here, added.confirm_word().as_str()),
        (OldRootLines::Count(3), 2, "5")
    );
    let (done, _) = t.run(prepare(&t.confirmed(added)).expect("as confirmed"));
    assert!(done.left.is_empty() && !t.old.exists());
}

/// 根 `root` のターンを書き手で消す (ジャーナルに削除の行が残る)。
fn delete_turn(root: &Path, e: &Envelope) {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
    let (store, _) = Store::open(OpenOptions {
        data_root: root.to_path_buf(),
        evorag_version: "0.4.0".into(),
        kinds: vec![TURN],
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, 77)),
        config_file: None,
    })
    .expect("open the data root");
    let store = Arc::new(store);
    let (writer, handle) = Writer::new(store).expect("a writer");
    let thread = std::thread::spawn(move || writer.run());
    handle
        .submit_wait(WriteRequest::conversation(vec![WriteOp::Delete {
            kind: "turn".into(),
            id: e.id,
        }]))
        .expect("delete a turn");
    handle.shutdown();
    thread.join().expect("the writer stops");
}

/// 今の根の会話を読めなければ、無いとも有るともみなさず、確かめた様子を渡しても消さない。
///
/// verifies: AC-FR-220-2 (ストアの層: 数えられないものを 0 とみなさない), 03 §10.2 (古い根にだけある会話)
#[test]
fn reset_old_stops_when_the_current_conversation_cannot_be_read() {
    let (mut t, _) = imported_with_turns("reset-only-unreadable", 2, 0);
    t.lacks = Box::new(|_| Err(std::io::Error::other("cannot read")));
    for opts in [
        t.opts(),
        t.confirmed(only_here(2)),
        t.confirmed(only_here(0)),
    ] {
        let err = prepare(&opts).expect_err("not counted");
        assert!(matches!(err, ResetError::Io(_)), "{err:?}");
    }
    assert!(t.old.join(DB_FILE).is_file());
}

/// 消す直前の調べ直し: 今の根を開いた後に、確かめたときより会話が失われていれば断る。同じなら続ける。
///
/// verifies: AC-FR-220-2 (ストアの層: 確かめた後の変化), 03 §10.2 (古い根にだけある会話)
#[test]
fn reset_old_rechecks_the_current_root_before_deleting() {
    let (t, turns) = imported_with_turns("reset-only-recheck", 4, 3);
    let p = prepare(&t.confirmed(only_here(1))).expect("as confirmed");
    let open = || {
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
        Store::open(OpenOptions {
            data_root: t.current.clone(),
            evorag_version: "0.4.0".into(),
            kinds: vec![TURN],
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::with_seed(clock, 78)),
            config_file: None,
        })
        .expect("open the data root")
        .0
    };
    p.recheck_current(&open()).expect("as confirmed");
    raw_remove_record(&t.current, "turn", turns[0].id);
    let err = p.recheck_current(&open()).expect_err("one more is lost");
    assert!(
        matches!(&err, ResetError::OldRootChanged { added, .. } if added.only_here == 2),
        "{err:?}"
    );
    assert!(t.old.join(DB_FILE).is_file());
}

/// v0.4 の指示 (`fact_directive`) は、同じ ID の `directive` が今の根にあれば、写したものとして数えない。取り込みで除いたもの・
/// 取り込みの後に足したもの (増えた行で数える) も除く。
///
/// verifies: AC-FR-220-2 (ストアの層: 古い根にだけある操作), 03 §10.2 (古い根にだけある会話)
#[test]
fn reset_old_counts_the_directives_that_are_only_in_the_old_root() {
    let (mut t, turns) = imported_with_turns("reset-only-directives", 4, 4);
    for (i, e) in turns[..3].iter().enumerate() {
        let mut d = e.clone();
        d.kind = "fact_directive".into();
        raw_put_envelope(&t.old, &d);
        if i == 0 {
            d.kind = "directive".into();
            raw_put_envelope(&t.current, &d);
        }
    }
    assert_eq!(t.added(), only_here(2));
    t.excluded
        .insert(("fact_directive".to_owned(), turns[1].id));
    assert_eq!(t.added(), only_here(1));
}
