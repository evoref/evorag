//! v0.6 の形式 (`0.6`) の試験: v0.5 の根の在り場所の移行 (03 §12.1)、v0.5 が書いた v0.6 の根の規則 12 (03 §4.2 の
//! 「v0.6 の根」、09 §3.5.3 の「版を戻した根」、AC-FR-223-2)、ジャーナルの `data_root.id` の行 (03 §3.1.1)、
//! `backups.dirs` (03 §7.1 の「前の置き場所」、OQ-58)、退避の範囲 (03 §7.1)。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use evorag_store::key::OwnedPart;
use evorag_store::meta_values::{
    AliasState, BackupsDirs, DerivedMeta, IndexChanged, OrganizeFingerprint,
};
use evorag_store::migrate::FormatPlan;
use evorag_store::testutil::{TempDir, raw_set_meta};
use evorag_store::{
    DB_FILE, Envelope, FORMAT_V05, FORMAT_V06, JOURNAL_DIR, KindSpec, OpenOptions, OpenReport,
    Read, ReadOnlyReason, RecordIds, Store, WriteOp, WriteRequest, Writer, meta,
};
use evorag_types::{Id, ManualClock, Timestamp, UuidV7Gen};
use serde::Serialize;

const T0: i64 = 1_767_614_400_000;

/// 会話の追記に倣う、ジャーナルに書く種類。
const SAMPLE: KindSpec = KindSpec {
    journaled: true,
    create_when_newer_present: true,
    ..KindSpec::new("sample", 1)
};
/// v0.6 の正本 (採用の記録) に倣う種類。副索引 `stage` を導出で作る (規則 12 の「v0.6 の根」で作り直す)。
const ADOPTION: KindSpec = KindSpec {
    journaled: true,
    create_when_newer_present: true,
    derive: Some(adoption_lookups),
    derived_lookups: &["stage"],
    ..KindSpec::new("adoption", 1)
};

fn adoption_lookups(e: &Envelope) -> Vec<WriteOp> {
    vec![WriteOp::PutLookup {
        kind: "adoption".into(),
        field: "stage".into(),
        value: OwnedPart::Str("recall".into()),
        id: e.id,
    }]
}

/// 採用の記録の副索引 `stage` に当たる ID。
fn adoption_stage(store: &Store) -> Vec<Id> {
    store
        .read()
        .unwrap()
        .lookup(
            "adoption",
            "stage",
            &evorag_store::LookupRange::Eq(evorag_store::key::Part::Str("recall")),
            false,
            None,
        )
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect()
}

/// v0.6 の派生の種類に倣う種類 (中身から ID を作り、ジャーナルに書かない)。
fn derived(name: &'static str) -> KindSpec {
    KindSpec {
        create_when_newer_present: true,
        ids: RecordIds::Content,
        ..KindSpec::new(name, 1)
    }
}

fn kinds_v06() -> Vec<KindSpec> {
    vec![
        SAMPLE,
        ADOPTION,
        derived("topic"),
        derived("alias"),
        derived("case"),
        derived("learned"),
    ]
}

#[derive(Serialize)]
struct Body {
    text: String,
}

fn options(root: &Path, version: &str, kinds: Vec<KindSpec>, seed: u64) -> OpenOptions {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(T0)));
    OpenOptions {
        data_root: root.to_path_buf(),
        evorag_version: version.into(),
        kinds,
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, seed)),
        config_file: None,
    }
}

/// v0.5 の版が開く (v0.5 の種類だけを知る)。
fn open_v05(root: &Path) -> (Arc<Store>, OpenReport) {
    let (s, r) =
        Store::open_with(options(root, "0.5.0", vec![SAMPLE], 5), FormatPlan::v05()).unwrap();
    (Arc::new(s), r)
}

/// v0.6 の版が開く。
fn open_v06(root: &Path) -> (Arc<Store>, OpenReport) {
    open_v06_seeded(root, 6)
}

/// v0.6 の版が、ID の種 `seed` で開く (別の根を作るとき)。
fn open_v06_seeded(root: &Path, seed: u64) -> (Arc<Store>, OpenReport) {
    let (s, r) =
        Store::open_with(options(root, "0.6.0", kinds_v06(), seed), FormatPlan::v06()).unwrap();
    (Arc::new(s), r)
}

fn record(store: &Store, kind: &str, id: Id, text: &str) -> Envelope {
    let mut e = Envelope::new(id, kind, 1, store.clock().now(), "");
    e.set_body(&Body { text: text.into() }).unwrap();
    e
}

fn write_all(store: &Arc<Store>, reqs: Vec<WriteRequest>) {
    let (writer, handle) = Writer::new(store.clone()).unwrap();
    let t = std::thread::spawn(move || writer.run());
    for req in reqs {
        handle.submit_wait(req).unwrap();
    }
    handle.shutdown();
    t.join().unwrap();
}

fn id(n: u8) -> Id {
    Id::from_bytes([n; 16])
}

fn has(store: &Store, kind: &str, id: Id) -> bool {
    matches!(
        store.read().unwrap().get(kind, id).unwrap(),
        Some(Read::Ok(_))
    )
}

fn meta_of(store: &Store, key: &str) -> Option<String> {
    store.meta(key).unwrap()
}

/// ジャーナルの `meta` の行のうち、キー `key` の値 (連番の順)。
fn journal_metas(root: &Path, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut files: Vec<_> = std::fs::read_dir(root.join(JOURNAL_DIR))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    for f in files {
        for line in std::fs::read_to_string(f).unwrap().lines() {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            if v["op"] == "meta" && v["env"]["key"] == key {
                out.push(v["env"]["value"].as_str().unwrap().to_owned());
            }
        }
    }
    out
}

/// 正本 (ジャーナルに書く種類) の記録を 1 つ書いた v0.5 の根を作る。
fn v05_root_with_a_record(root: &Path) -> Id {
    let (store, _) = open_v05(root);
    let rid = store.ids().next_id();
    let e = record(&store, "sample", rid, "見本の会話");
    write_all(
        &store,
        vec![WriteRequest::conversation(vec![WriteOp::Put(e)])],
    );
    rid
}

#[test]
fn a_v05_root_is_migrated_in_place() {
    // verifies: AC-FR-214-1, AC-FR-223-1
    let dir = TempDir::new("v06-migrate");
    let rid = v05_root_with_a_record(dir.path());
    // 単位の導出の指紋が残っている根 (v0.6 では単位を `v` 2 で導き直す)。
    raw_set_meta(dir.path(), meta::DERIVE_FINGERPRINT, "{\"v\":1}");
    let id_before = {
        let (store, _) = open_v05(dir.path());
        meta_of(&store, meta::DATA_ROOT_ID).unwrap()
    };

    let (store, report) = open_v06(dir.path());
    assert_eq!(report.migrated_from.as_deref(), Some(FORMAT_V05));
    assert!(report.read_only.is_none());
    let backup = report.pre_op_backup.expect("a pre-op backup");
    assert!(backup.join(DB_FILE).is_file());
    assert!(
        backup
            .file_name()
            .unwrap()
            .to_string_lossy()
            .contains("-migrate-v0.6.0")
    );
    assert_eq!(meta_of(&store, meta::FORMAT_VERSION).unwrap(), FORMAT_V06);
    assert_eq!(meta_of(&store, meta::FORMAT_MIN_READ).unwrap(), FORMAT_V05);
    assert_eq!(meta_of(&store, meta::FORMAT_MIN_WRITE).unwrap(), FORMAT_V05);
    assert_eq!(meta_of(&store, meta::MIGRATION_STATE).unwrap(), "none");
    assert!(meta_of(&store, meta::DERIVE_FINGERPRINT).is_none());
    let changed = store.index_changed().unwrap();
    assert!(changed.all_segments && changed.all_units);
    // 正本は書き換えない。根の ID も変えず、ジャーナルにも一度だけ書く。
    assert!(has(&store, "sample", rid));
    assert_eq!(meta_of(&store, meta::DATA_ROOT_ID).unwrap(), id_before);
    assert_eq!(
        journal_metas(dir.path(), meta::DATA_ROOT_ID),
        vec![id_before.clone()]
    );
    drop(store);

    // 開き直しても移行もジャーナルの行も重ねない。
    let (store, report) = open_v06(dir.path());
    assert!(report.migrated_from.is_none());
    assert_eq!(journal_metas(dir.path(), meta::DATA_ROOT_ID).len(), 1);
    drop(store);
}

#[test]
fn a_migration_that_cannot_back_up_opens_read_only_and_is_retried() {
    // verifies: AC-FR-214-1, AC-FR-223-1
    let dir = TempDir::new("v06-migrate-fail");
    let rid = v05_root_with_a_record(dir.path());
    // 移行の前の退避を作れない (置き場所がファイル)。
    let pre_op = dir.path().join("backups").join("pre-op");
    std::fs::create_dir_all(pre_op.parent().unwrap()).unwrap();
    std::fs::write(&pre_op, b"not a folder").unwrap();

    let (store, report) = open_v06(dir.path());
    assert!(matches!(
        report.read_only,
        Some(ReadOnlyReason::MigrationFailed { .. })
    ));
    assert_eq!(meta_of(&store, meta::FORMAT_VERSION).unwrap(), FORMAT_V05);
    assert!(has(&store, "sample", rid));
    drop(store);

    // 置き場所を直せば、次の起動で移す (途中で止まった移行と同じく、元から当て直す)。
    std::fs::remove_file(&pre_op).unwrap();
    let (store, report) = open_v06(dir.path());
    assert_eq!(report.migrated_from.as_deref(), Some(FORMAT_V05));
    assert_eq!(meta_of(&store, meta::FORMAT_VERSION).unwrap(), FORMAT_V06);
    assert!(has(&store, "sample", rid));
    drop(store);
}

#[test]
fn a_v06_root_written_by_v05_rebuilds_the_v06_derived_records() {
    // verifies: AC-FR-223-2
    let dir = TempDir::new("v06-rollback");
    let root = dir.path();
    let (topic, alias, adoption) = (id(0x31), id(0x32), id(0x33));
    {
        let (store, _) = open_v06(root);
        let mut ops = vec![
            WriteOp::Put(record(&store, "topic", topic, "群")),
            WriteOp::PutLookup {
                kind: "topic".into(),
                field: "unit".into(),
                value: OwnedPart::Id(id(0x41)),
                id: topic,
            },
            WriteOp::Put(record(&store, "alias", alias, "鍵")),
            WriteOp::SetDerivedMeta(DerivedMeta::OrganizeFingerprint(Some(
                OrganizeFingerprint::new(&"ab".repeat(32), 1),
            ))),
            WriteOp::SetDerivedMeta(DerivedMeta::AliasState(Some(AliasState::new(1, 1)))),
            WriteOp::SetDeriveFingerprint(Some("{\"v\":1}".into())),
        ];
        let c = store.index_changed().unwrap();
        ops.push(WriteOp::IndexSynced {
            generation: c.generation,
            epoch: c.epoch,
        });
        write_all(
            &store,
            vec![
                WriteRequest::background(ops),
                WriteRequest::conversation({
                    // 書き手は記録と一緒に導出の副索引を書く。
                    let e = record(&store, "adoption", adoption, "採用");
                    let mut ops = adoption_lookups(&e);
                    ops.insert(0, WriteOp::Put(e));
                    ops
                }),
            ],
        );
        assert!(!store.index_changed().unwrap().all_units);
        assert!(meta_of(&store, meta::FORGET_RECHECK).is_none());
        assert_eq!(adoption_stage(&store), vec![adoption]);
    }

    // v0.5 に戻して書く (`format.min_write` が 0.5 なので書ける)。v0.6 の種類は知らない種類として残す。
    {
        let (store, report) = open_v05(root);
        assert!(report.read_only.is_none());
        let rid = store.ids().next_id();
        let e = record(&store, "sample", rid, "v0.5 で足した会話");
        write_all(
            &store,
            vec![WriteRequest::conversation(vec![WriteOp::Put(e)])],
        );
        assert_eq!(meta_of(&store, meta::FORMAT_VERSION).unwrap(), FORMAT_V06);
    }
    // v0.5 が DB を作り直すと、v0.6 の正本の副索引は付かない (v0.5 は種類を知らない)。
    assert_eq!(
        evorag_store::testutil::raw_remove_lookups(root, "adoption"),
        1
    );

    // v0.6 で開き直すと、規則 12 の「v0.6 の根」を当てる。
    let (store, report) = open_v06(root);
    assert!(report.migrated_from.is_none());
    assert_eq!(meta_of(&store, meta::FORGET_RECHECK).as_deref(), Some("1"));
    assert!(!has(&store, "topic", topic));
    assert!(!has(&store, "alias", alias));
    assert!(
        store
            .read()
            .unwrap()
            .lookup(
                "topic",
                "unit",
                &evorag_store::LookupRange::Eq(evorag_store::key::Part::Id(id(0x41))),
                false,
                None,
            )
            .unwrap()
            .is_empty()
    );
    // 正本は残し、その副索引を作り直す。
    assert!(has(&store, "adoption", adoption));
    assert_eq!(adoption_stage(&store), vec![adoption]);
    for k in [
        meta::ORGANIZE_FINGERPRINT,
        meta::ALIAS_STATE,
        meta::DERIVE_FINGERPRINT,
    ] {
        assert!(meta_of(&store, k).is_none(), "{k}");
    }
    let changed = store.index_changed().unwrap();
    assert!(changed.all_segments && changed.all_units);
    assert!(store.compact_pending().unwrap());
    assert_eq!(meta_of(&store, meta::LAST_WRITER).unwrap(), "0.6.0");
    drop(store);

    // 0.6.0 が続けて開いても、もう当てない。
    raw_set_meta(root, meta::FORGET_RECHECK, "0");
    let (store, _) = open_v06(root);
    assert_eq!(meta_of(&store, meta::FORGET_RECHECK).as_deref(), Some("0"));
}

/// DB を消してジャーナルから作り直すと、根の ID が前と同じ (ジャーナルの行も重ねない)。
///
/// verifies: AC-FR-222-1
#[test]
fn a_rebuilt_db_keeps_the_data_root_id_from_the_journal() {
    let dir = TempDir::new("v06-root-id");
    let root = dir.path();
    let before = {
        let (store, report) = open_v06(root);
        assert!(report.created);
        meta_of(&store, meta::DATA_ROOT_ID).unwrap()
    };
    assert_eq!(
        journal_metas(root, meta::DATA_ROOT_ID),
        vec![before.clone()]
    );
    // DB を失い、ジャーナルだけから作り直す。
    std::fs::remove_file(root.join(DB_FILE)).unwrap();
    let (store, report) = open_v06(root);
    assert!(report.created);
    assert_eq!(meta_of(&store, meta::DATA_ROOT_ID).unwrap(), before);
    assert!(report.data_root_id_mismatch.is_none());
    // 行を重ねない。
    assert_eq!(journal_metas(root, meta::DATA_ROOT_ID).len(), 1);
}

#[test]
fn an_outside_backup_place_is_recorded_before_the_backup_and_kept_after_the_setting_changes() {
    let dir = TempDir::new("v06-backup-dirs");
    let root = dir.path().join("root");
    let first = dir.path().join("outside-a");
    let second = dir.path().join("outside-b");
    {
        let (store, _) = open_v06(&root);
        let made = store.daily_backup(Some(&first)).unwrap();
        assert!(made.is_some());
        // 同じ置き場所は重ねない。
        store.note_backup_dir(&first).unwrap();
        let dirs = store.backups_dirs().unwrap();
        assert_eq!(dirs, vec![std::path::absolute(&first).unwrap()]);
        // データ根の `backups/` は一覧に入れない。
        store.note_backup_dir(&root.join("backups")).unwrap();
        assert_eq!(store.backups_dirs().unwrap().len(), 1);
    }
    assert_eq!(journal_metas(&root, meta::BACKUPS_DIRS).len(), 1);

    // 置き場所を変えた後も、前の置き場所の退避を一覧・整理の相手にする。
    let listed = evorag_store::restore::list_backups(&root, Some(&second));
    // 日次と、週の最初の日次を残した週次。
    assert!(!listed.is_empty());
    assert!(
        listed.iter().all(|b| b.dir.starts_with(&first)),
        "{listed:?}"
    );

    // 2 つ目の置き場所を足した後に DB を失っても、ジャーナルの行の和から戻る。
    {
        let (store, _) = open_v06(&root);
        store.note_backup_dir(&second).unwrap();
    }
    std::fs::remove_file(root.join(DB_FILE)).unwrap();
    let (store, _) = open_v06(&root);
    let stored = BackupsDirs::parse(&meta_of(&store, meta::BACKUPS_DIRS).unwrap()).unwrap();
    assert_eq!(stored.dirs.len(), 2);
}

#[test]
fn backups_leave_out_the_v06_derived_records_and_meta() {
    let dir = TempDir::new("v06-backup-range");
    let root = dir.path().join("root");
    let (topic, adoption) = (id(0x51), id(0x52));
    let (store, _) = open_v06(&root);
    let mut changed = IndexChanged::default();
    changed.note(&[id(1)], &[]);
    write_all(
        &store,
        vec![
            WriteRequest::background(vec![
                WriteOp::Put(record(&store, "topic", topic, "群")),
                WriteOp::Put(record(&store, "learned", id(0x53), "候補")),
                WriteOp::SetDerivedMeta(DerivedMeta::OrganizeFingerprint(Some(
                    OrganizeFingerprint::new(&"cd".repeat(32), 2),
                ))),
                WriteOp::NoteIndexChanged {
                    segments: vec![id(1)],
                    units: vec![],
                },
            ]),
            WriteRequest::conversation(vec![WriteOp::Put(record(
                &store, "adoption", adoption, "採用",
            ))]),
        ],
    );
    let backup = store.daily_backup(None).unwrap().unwrap();
    let seen = evorag_store::inspect::with_db_view(&backup.join(DB_FILE), |v| {
        (
            matches!(v.get("topic", topic), Ok(Some(_))),
            matches!(v.get("learned", id(0x53)), Ok(Some(_))),
            matches!(v.get("adoption", adoption), Ok(Some(_))),
            v.meta(meta::ORGANIZE_FINGERPRINT).unwrap(),
            v.meta(meta::INDEX_CHANGED).unwrap(),
        )
    })
    .unwrap();
    assert_eq!(seen, (false, false, true, None, None));
    assert_eq!(
        IndexChanged::parse(&meta_of(&store, meta::INDEX_CHANGED).unwrap())
            .unwrap()
            .segments
            .len(),
        changed.segments.len()
    );
}

#[test]
fn the_same_migration_reuses_its_pre_op_backup() {
    let dir = TempDir::new("v06-migrate-reuse");
    let root = dir.path();
    v05_root_with_a_record(root);
    // 前の起動が退避を作った後に、移行のコミットが失敗した (同じ移行の退避が残っている)。
    let earlier = root
        .join("backups")
        .join("pre-op")
        .join("20260105T000000Z-migrate-v0.6.0");
    std::fs::create_dir_all(&earlier).unwrap();
    std::fs::copy(root.join(DB_FILE), earlier.join(DB_FILE)).unwrap();

    let (store, report) = open_v06(root);
    assert_eq!(report.migrated_from.as_deref(), Some(FORMAT_V05));
    assert_eq!(report.pre_op_backup.as_deref(), Some(earlier.as_path()));
    assert_eq!(
        std::fs::read_dir(root.join("backups").join("pre-op"))
            .unwrap()
            .count(),
        1,
        "no new pre-op backup"
    );
    drop(store);
}

#[test]
fn a_corrupt_derived_record_clears_the_meta_that_rebuilds_its_kind() {
    let dir = TempDir::new("v06-derived-corrupt");
    let root = dir.path();
    let topic = id(0x61);
    let kinds = || {
        let mut k = kinds_v06();
        for spec in &mut k {
            if spec.name == "topic" {
                spec.rebuild_meta = &[meta::ORGANIZE_FINGERPRINT];
            }
        }
        k
    };
    let open = || {
        let (s, _) =
            Store::open_with(options(root, "0.6.0", kinds(), 6), FormatPlan::v06()).unwrap();
        Arc::new(s)
    };
    {
        let store = open();
        write_all(
            &store,
            vec![WriteRequest::background(vec![
                WriteOp::Put(record(&store, "topic", topic, "群")),
                WriteOp::SetDerivedMeta(DerivedMeta::OrganizeFingerprint(Some(
                    OrganizeFingerprint::new(&"ab".repeat(32), 1),
                ))),
            ])],
        );
        assert!(meta_of(&store, meta::ORGANIZE_FINGERPRINT).is_some());
    }
    evorag_store::testutil::raw_corrupt_record(root, "topic", topic);
    let store = open();
    assert!(matches!(
        store.read().unwrap().get("topic", topic).unwrap(),
        Some(Read::Corrupt { .. })
    ));
    // 次の書き込みで隔離し、同じコミットで指紋を消す (群を作り直させる、03 §8)。
    let e = record(&store, "sample", id(0x62), "会話");
    write_all(
        &store,
        vec![WriteRequest::conversation(vec![WriteOp::Put(e)])],
    );
    assert!(store.read().unwrap().get("topic", topic).unwrap().is_none());
    assert!(meta_of(&store, meta::ORGANIZE_FINGERPRINT).is_none());
}

#[test]
fn repair_marks_the_whole_index_changed_and_drops_the_alias_state() {
    let dir = TempDir::new("v06-repair-index");
    let root = dir.path();
    let (store, _) = open_v06(root);
    let synced = store.index_changed().unwrap();
    write_all(
        &store,
        vec![WriteRequest::background(vec![
            WriteOp::IndexSynced {
                generation: synced.generation,
                epoch: synced.epoch,
            },
            WriteOp::SetDerivedMeta(DerivedMeta::AliasState(Some(AliasState::new(1, 1)))),
        ])],
    );
    let before = store.index_changed().unwrap();
    assert!(!before.all_units && !before.all_segments);
    drop(store);
    let store = Store::open_with(options(root, "0.6.0", kinds_v06(), 6), FormatPlan::v06())
        .unwrap()
        .0;
    store.repair(|_| false).unwrap();
    let after = store.index_changed().unwrap();
    assert!(after.all_units && after.all_segments);
    // 作り直したので、系の印も変わる (索引の側は (`epoch`, `gen`) で比べる、04 §5.5)。
    assert_ne!(after.generation, before.generation);
    assert!(meta_of(&store, meta::ALIAS_STATE).is_none());
}

#[test]
fn a_previous_place_is_seen_from_the_db_when_its_journal_line_is_broken() {
    let dir = TempDir::new("v06-dirs-broken-line");
    let root = dir.path().join("root");
    let first = dir.path().join("outside-a");
    let second = dir.path().join("outside-b");
    {
        let (store, _) = open_v06(&root);
        store.daily_backup(Some(&first)).unwrap().unwrap();
    }
    // `backups.dirs` の行を壊す (チェックサムが合わない行は読まない)。
    let mut broken = 0;
    for f in std::fs::read_dir(root.join(JOURNAL_DIR)).unwrap() {
        let f = f.unwrap().path();
        let text = std::fs::read_to_string(&f).unwrap();
        if text.contains("outside-a") {
            std::fs::write(&f, text.replace("outside-a", "outside-z")).unwrap();
            broken += 1;
        }
    }
    assert_eq!(broken, 1);
    let recorded = evorag_store::restore::recorded_backup_dirs(&root);
    assert_eq!(recorded, vec![std::path::absolute(&first).unwrap()]);
    let listed = evorag_store::restore::list_backups(&root, Some(&second));
    assert!(!listed.is_empty());
    assert!(
        listed.iter().all(|b| b.dir.starts_with(&first)),
        "{listed:?}"
    );
}

#[test]
fn purge_keeps_other_roots_backups_in_a_previous_place() {
    let dir = TempDir::new("v06-purge-previous");
    let root = dir.path().join("root");
    let other = dir.path().join("other");
    let shared = dir.path().join("shared");
    let now_place = dir.path().join("now");
    for (r, seed) in [(&root, 6), (&other, 7)] {
        let (store, _) = open_v06_seeded(r, seed);
        store.daily_backup(Some(&shared)).unwrap().unwrap();
    }
    let own = |r: &Path| {
        let (store, _) = open_v06_seeded(r, 0);
        meta_of(&store, meta::DATA_ROOT_ID).unwrap()
    };
    let (root_id, other_id) = (own(&root), own(&other));
    assert_ne!(root_id, other_id);
    // 置き場所を変えた後 (`shared` は前の置き場所) に、この根の退避を消す。
    let purged = evorag_store::restore::purge_all_backups(&root, Some(&now_place));
    assert_eq!(purged.removed, 2, "daily and weekly: {purged:?}");
    assert_eq!(purged.failed.len(), 2, "{purged:?}");
    let left: Vec<Option<String>> = ["daily", "weekly"]
        .iter()
        .flat_map(|k| std::fs::read_dir(shared.join(k)).unwrap())
        .map(|e| evorag_store::backup::backup_root_id(&e.unwrap().path()))
        .collect();
    assert_eq!(left, vec![Some(other_id.clone()), Some(other_id)]);
}

#[test]
fn reset_removes_this_roots_backups_in_a_previous_place() {
    use evorag_store::reset::{ResetOptions, Target};
    let dir = TempDir::new("v06-reset-previous");
    let root = dir.path().join("root");
    let other = dir.path().join("other");
    let shared = dir.path().join("shared");
    let now_place = dir.path().join("now");
    for (r, seed) in [(&root, 6), (&other, 7)] {
        let (store, _) = open_v06_seeded(r, seed);
        store.daily_backup(Some(&shared)).unwrap().unwrap();
    }
    let none = dir.path().join("no-temp-copies");
    let p = evorag_store::reset::prepare(&ResetOptions {
        target: Target::Current(&root),
        backup_dir: Some(&now_place),
        keep: &[],
        now_ms: T0,
    })
    .unwrap()
    .temp_copies_in(&none);
    assert_eq!(
        p.outside_backups(),
        2,
        "daily and weekly in the previous place"
    );
    let done = p.run(&mut |v| panic!("no mark, got {v}")).unwrap();
    assert!(done.left.is_empty(), "{done:?}");
    assert!(!root.exists());
    let left: Vec<PathBuf> = ["daily", "weekly"]
        .iter()
        .flat_map(|k| std::fs::read_dir(shared.join(k)).unwrap())
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(left.len(), 2, "the other root's backups are kept");
    let other_id = {
        let (store, _) = open_v06_seeded(&other, 0);
        meta_of(&store, meta::DATA_ROOT_ID).unwrap()
    };
    for b in left {
        assert_eq!(
            evorag_store::backup::backup_root_id(&b).as_deref(),
            Some(other_id.as_str())
        );
    }
}

#[test]
fn a_forget_recopy_waits_for_a_detached_previous_place() {
    use evorag_store::recopy::ForgetRecopy;
    use std::collections::{BTreeMap, BTreeSet};
    let dir = TempDir::new("v06-forget-detached");
    let root = dir.path().join("root");
    let drive = dir.path().join("drive");
    let place = drive.join("backups");
    let now_place = dir.path().join("now");
    let (store, _) = open_v06(&root);
    store.daily_backup(Some(&place)).unwrap().unwrap();
    let drop_none = |_: &Envelope, _: &evorag_store::recopy::RecopyView<'_>| false;
    let plan = ForgetRecopy {
        scan_from: None,
        remove: BTreeSet::from([id(0x71)]),
        turns: BTreeMap::new(),
        drop_turns: BTreeSet::new(),
        marker: "[redacted]".into(),
        candidates: Vec::new(),
        drop: &drop_none,
        rewrite: None,
        drop_quarantined: BTreeSet::new(),
        current_kinds: BTreeSet::new(),
    };
    // 置き場所のディスクを外した (置き場所も親も無い): 写し直しは失敗し、job を残す。
    let detached = dir.path().join("drive-off");
    std::fs::rename(&drive, &detached).unwrap();
    assert!(
        store
            .forget_backups(Some(&now_place), &plan, &|| false)
            .is_err()
    );
    let unreachable = evorag_store::restore::unreachable_backup_places(
        &root,
        Some(&now_place),
        &store.backups_dirs().unwrap(),
    );
    assert_eq!(unreachable.len(), 1, "{unreachable:?}");
    // 付け直せば、次の試しで済む。
    std::fs::rename(&detached, &drive).unwrap();
    let n = store
        .forget_backups(Some(&now_place), &plan, &|| false)
        .unwrap();
    assert_eq!(n.rewritten + n.skipped, 2, "daily and weekly: {n:?}");
}

/// 区切りの鍵と単位の鍵に効く種類に倣う種類 (記録の ID を単位として足す。読めない前の記録や本文の `all` で「全部」)。
const NOTED: KindSpec = KindSpec {
    index_note: Some(note_noted),
    ..KindSpec::new("noted", 1)
};

fn note_noted(
    id: Id,
    before: evorag_store::Before<'_>,
    after: Option<&Envelope>,
    note: &mut evorag_store::meta_values::IndexNote,
) {
    note.units.insert(id);
    let all = |e: &Envelope| e.body_as::<Body2>().is_ok_and(|b| b.text == "all");
    if matches!(before, evorag_store::Before::Unreadable)
        || matches!(before, evorag_store::Before::Ok(e) if all(e))
        || after.is_some_and(all)
    {
        note.all_segments = true;
    }
}

#[derive(serde::Deserialize)]
struct Body2 {
    text: String,
}

/// 書き手は、種類の定めの関数で、記録を書く・消すのと同じコミットで `index.changed` に ID を足す (どの経路で書いても
/// 落とさない、04 §5.5 の「守り」)。1 つの依頼で `epoch` を 1 つ上げ、足す変化の無い依頼では上げない。
///
/// verifies: 03 §3.1.1 (`index.changed` の書き手), 04 §5.5 (変わった分だけ読む「書く側」)
#[test]
fn writes_of_a_noted_kind_add_their_ids_to_index_changed() {
    let dir = TempDir::new("v06-index-note");
    let root = dir.path();
    let mut kinds = kinds_v06();
    kinds.push(NOTED);
    let store = Arc::new(
        Store::open_with(options(root, "0.6.0", kinds, 6), FormatPlan::v06())
            .unwrap()
            .0,
    );
    let (writer, handle) = Writer::new(store.clone()).unwrap();
    let t = std::thread::spawn(move || writer.run());
    let write_all = |_: &Arc<Store>, reqs: Vec<WriteRequest>| {
        for req in reqs {
            handle.submit_wait(req).unwrap();
        }
    };
    let start = store.index_changed().unwrap();
    assert!(!start.all_units && !start.all_segments, "a new root");
    write_all(
        &store,
        vec![
            WriteRequest::background(vec![
                WriteOp::Put(record(&store, "noted", id(1), "a")),
                WriteOp::Put(record(&store, "noted", id(2), "b")),
            ]),
            // 足す変化の無い種類だけの依頼。
            WriteRequest::conversation(vec![WriteOp::Put(record(&store, "sample", id(9), "c"))]),
        ],
    );
    let c = store.index_changed().unwrap();
    assert_eq!(c.epoch, start.epoch + 1, "one request, one epoch");
    assert_eq!(
        c.units.iter().copied().collect::<Vec<_>>(),
        vec![id(1), id(2)]
    );
    assert!(!c.all_segments);

    // 消す・書き換える (前の記録が「全部」に効く) と、その分を足す。合わせ終えた組は並びを空にする。
    write_all(
        &store,
        vec![WriteRequest::background(vec![WriteOp::IndexSynced {
            generation: c.generation,
            epoch: c.epoch,
        }])],
    );
    write_all(
        &store,
        vec![
            WriteRequest::background(vec![WriteOp::Put(record(&store, "noted", id(1), "all"))]),
            WriteRequest::background(vec![WriteOp::Delete {
                kind: "noted".into(),
                id: id(2),
            }]),
        ],
    );
    let c2 = store.index_changed().unwrap();
    assert_eq!(c2.since, c.epoch);
    assert_eq!(c2.epoch, c.epoch + 2);
    assert!(c2.all_segments);
    assert_eq!(
        c2.units.iter().copied().collect::<Vec<_>>(),
        vec![id(1), id(2)]
    );
    // 無い記録を消しても足さない。
    write_all(
        &store,
        vec![WriteRequest::background(vec![WriteOp::Delete {
            kind: "noted".into(),
            id: id(3),
        }])],
    );
    assert_eq!(store.index_changed().unwrap().epoch, c2.epoch);
    handle.shutdown();
    t.join().unwrap();
}

/// v0.5 の根 (形式 `0.5`) では `index.changed` を書かない (v0.6 の根だけの値、03 §3.1.1)。
#[test]
fn a_v05_root_does_not_note_index_changes() {
    let dir = TempDir::new("v05-index-note");
    let store = Arc::new(
        Store::open_with(
            options(dir.path(), "0.5.0", vec![SAMPLE, NOTED], 5),
            FormatPlan::v05(),
        )
        .unwrap()
        .0,
    );
    write_all(
        &store,
        vec![WriteRequest::background(vec![WriteOp::Put(record(
            &store,
            "noted",
            id(1),
            "a",
        ))])],
    );
    assert!(meta_of(&store, meta::INDEX_CHANGED).is_none());
}

/// v0.6 の注入の点 (形式 `0.6` への移行のコミット、09 §4): 移行の途中で強制終了した後のファイルの形 (移行の処理の中に
/// 止める口が無いので、`migration.rs` の v0.2 の試験と同じく、止まった後の形を作って模す) から開き直すと、v0.5 の根の
/// 正本を失わずに `0.6` へ移し、移行の跡を残さない。`0.5` から `0.6` は在り場所で 1 つのコミットにする (03 §12.1) ので、
/// その途中で止まった形は 0 の 1 つ (コミットの後なら移った根)。1〜3 は、写して入れ替える移行 (前の版の形式から) の
/// 途中の跡が残る根を、v0.6 の版が開くときの形。
///
/// 0. 移行の前の退避を作った後、コミットの前 (v0.5 の根のままで、退避が 1 つある)。
/// 1. 移行先を書いている途中 (`evorag.redb.migrating` が書きかけ、本体は v0.5 のまま)。
/// 2. 元を退けた後、移行先を置く前 (本体が無く、`pre-migration` と書きかけの移行先がある)。
/// 3. 移行先を書き終えて (`migration.state` が `none`)、置く前 (本体が無く、`pre-migration` と書き終えた移行先がある)。
///
/// verifies: 09 §4 (v0.6 の注入の点の移行), AC-FR-214-1, AC-FR-223-1, 03 §12.1
#[test]
fn an_interrupted_v06_migration_recovers_without_losing_records() {
    let leftovers = |root: &Path| {
        for f in ["evorag.redb.migrating", "evorag.redb.pre-migration"] {
            assert!(!root.join(f).exists(), "{f} is left");
        }
    };
    let check = |root: &Path, rid: Id, case: &str| {
        let (store, _) = open_v06(root);
        assert_eq!(
            meta_of(&store, meta::FORMAT_VERSION).as_deref(),
            Some(FORMAT_V06),
            "{case}"
        );
        assert_eq!(
            meta_of(&store, meta::MIGRATION_STATE).as_deref(),
            Some("none"),
            "{case}"
        );
        assert!(has(&store, "sample", rid), "{case}");
        let changed = store.index_changed().unwrap();
        assert!(changed.all_segments && changed.all_units, "{case}");
        drop(store);
        leftovers(root);
    };

    // 0. 移行の前の退避だけがある。
    let dir = TempDir::new("v06-migrate-crash-before-commit");
    let rid = v05_root_with_a_record(dir.path());
    {
        let (store, _) = open_v05(dir.path());
        store.pre_op_backup("migrate", &[]).unwrap();
    }
    // コミットの前に止まった根は v0.5 の形のまま (v0.5 の版が移行なしで書き込みで開ける) で、正本も残る。
    {
        let (store, report) = open_v05(dir.path());
        assert!(report.read_only.is_none() && report.migrated_from.is_none());
        assert_eq!(
            meta_of(&store, meta::FORMAT_VERSION).as_deref(),
            Some(FORMAT_V05)
        );
        assert!(has(&store, "sample", rid));
    }
    check(dir.path(), rid, "before-commit");
    // 移した根は、すべての忘れるの指示の退避の写し直しを作り直させる印を持つ (03 §7.3 の作りの細目 (M6.7))。
    {
        let (store, _) = open_v06(dir.path());
        assert_eq!(
            meta_of(&store, meta::FORGET_RECHECK).as_deref(),
            Some(meta::FORGET_RECHECK_SET)
        );
    }

    // 1. 移行先の書きかけ。
    let dir = TempDir::new("v06-migrate-crash-writing");
    let rid = v05_root_with_a_record(dir.path());
    std::fs::write(dir.path().join("evorag.redb.migrating"), b"half written").unwrap();
    check(dir.path(), rid, "writing");

    // 2. 元を退けた後、移行先を置く前 (移行先は書きかけ): 元に戻してから移す。
    let dir = TempDir::new("v06-migrate-crash-mid-swap");
    let rid = v05_root_with_a_record(dir.path());
    std::fs::rename(
        dir.path().join(DB_FILE),
        dir.path().join("evorag.redb.pre-migration"),
    )
    .unwrap();
    std::fs::write(dir.path().join("evorag.redb.migrating"), b"half written").unwrap();
    check(dir.path(), rid, "mid-swap");

    // 3. 移行先を書き終えた後、置く前: 書き終えた移行先を置く。書き終えた移行先は、同じ根の写しを移して作る。
    let dir = TempDir::new("v06-migrate-crash-done");
    let rid = v05_root_with_a_record(dir.path());
    let twin = TempDir::new("v06-migrate-crash-twin");
    std::fs::copy(dir.path().join(DB_FILE), twin.path().join(DB_FILE)).unwrap();
    let journal = twin.path().join(JOURNAL_DIR);
    std::fs::create_dir_all(&journal).unwrap();
    for e in std::fs::read_dir(dir.path().join(JOURNAL_DIR))
        .unwrap()
        .flatten()
    {
        std::fs::copy(e.path(), journal.join(e.file_name())).unwrap();
    }
    drop(open_v06(twin.path()));
    std::fs::rename(
        dir.path().join(DB_FILE),
        dir.path().join("evorag.redb.pre-migration"),
    )
    .unwrap();
    std::fs::copy(
        twin.path().join(DB_FILE),
        dir.path().join("evorag.redb.migrating"),
    )
    .unwrap();
    check(dir.path(), rid, "done");
}
