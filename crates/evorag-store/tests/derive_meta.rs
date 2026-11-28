//! 導出 (04 §5.3) のための店の口: 記録のキーの範囲を数える `count_ids` と、それを前提にする `ExpectIds`、
//! 導出の指紋 (`memory.derive_fingerprint`、03 §3.1.1) を書く `SetDeriveFingerprint`、本体を読めない記録の副索引を
//! 消す `DeleteLookupsOf`、導出で作り直す種類の壊れた記録の扱い (03 §8)。

use std::path::Path;
use std::sync::Arc;

use evorag_store::key::OwnedPart;
use evorag_store::migrate::FormatPlan;
use evorag_store::testutil::{TempDir, raw_corrupt_record};
use evorag_store::{
    Envelope, JOURNAL_DIR, KindSpec, LookupRange, OpenOptions, Read, RecordIds, Store, StoreError,
    WriteError, WriteOp, WriteRequest, Writer, WriterHandle, meta,
};
use evorag_types::{Id, ManualClock, Timestamp, UuidV7Gen};
use serde::Serialize;

/// 導出で作り直す派生の種類 (v0.5 の単位に倣う)。
const UNIT: KindSpec = KindSpec {
    ids: RecordIds::Content,
    fingerprinted: true,
    create_when_newer_present: true,
    derived_lookups: &["vk", "src"],
    ..KindSpec::new("unit", 1)
};
/// 種類の名前が `unit` を接頭辞に持つ別の種類 (キーの範囲の境)。
const UNITS: KindSpec = KindSpec::new("units", 1);
/// ジャーナルに書く種類。
const SAMPLE: KindSpec = KindSpec {
    journaled: true,
    create_when_newer_present: true,
    ..KindSpec::new("sample", 1)
};

const T0: i64 = 1_767_614_400_000;

#[derive(Serialize)]
struct Body {
    text: String,
}

fn open(root: &Path) -> Arc<Store> {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(T0)));
    let (store, _) = Store::open_with(
        OpenOptions {
            data_root: root.to_path_buf(),
            evorag_version: "0.5.0".into(),
            kinds: vec![SAMPLE, UNIT, UNITS],
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::with_seed(clock, 3)),
            config_file: None,
        },
        FormatPlan::v05(),
    )
    .expect("open");
    Arc::new(store)
}

struct Running {
    handle: WriterHandle,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Running {
    fn new(store: &Arc<Store>) -> Self {
        let (writer, handle) = Writer::new(store.clone()).expect("a writer");
        let thread = std::thread::spawn(move || writer.run());
        Self {
            handle,
            thread: Some(thread),
        }
    }

    fn write(&self, ops: Vec<WriteOp>) -> Result<(), WriteError> {
        self.handle
            .submit_wait(WriteRequest::background(ops))
            .map(|_| ())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.handle.shutdown();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn id(n: u8) -> Id {
    let mut b = [0u8; 16];
    b[5] = n;
    b[6] = 0x70;
    b[8] = 0x80;
    Id::from_bytes(b)
}

fn put(store: &Store, kind: &str, id: Id) -> WriteOp {
    let mut e = Envelope::new(id, kind, 1, store.clock().now(), "");
    e.set_body(&Body { text: "x".into() }).expect("a body");
    WriteOp::Put(e)
}

fn lookup(kind: &str, field: &str, value: OwnedPart, id: Id) -> WriteOp {
    WriteOp::PutLookup {
        kind: kind.into(),
        field: field.into(),
        value,
        id,
    }
}

fn lookups(store: &Store, kind: &str, field: &str) -> Vec<Id> {
    store
        .read()
        .expect("read")
        .lookup(
            kind,
            field,
            &LookupRange::Between {
                from: None,
                to: None,
            },
            false,
            None,
        )
        .expect("lookup")
        .into_iter()
        .map(|e| e.id)
        .collect()
}

fn journal_text(root: &Path) -> String {
    let mut out = String::new();
    for e in std::fs::read_dir(root.join(JOURNAL_DIR)).expect("journal dir") {
        let p = e.expect("entry").path();
        if p.is_file() {
            out.push_str(&String::from_utf8_lossy(&std::fs::read(p).expect("read")));
        }
    }
    out
}

/// 件数と最大の ID は、読めない記録を含み、接頭辞の同じ別の種類を含まない。前提 `ExpectIds` は、件数か最大の ID が
/// 読んだときと違えば依頼を断る。
///
/// verifies: 04 §5.3 (起動時の軽い検査の数え方・単位の書き方の前提)
#[test]
fn ids_are_counted_by_key_and_guard_a_request() {
    let dir = TempDir::new("derive-count-ids");
    let store = open(dir.path());
    {
        let w = Running::new(&store);
        w.write(vec![
            put(&store, "unit", id(1)),
            put(&store, "unit", id(3)),
            put(&store, "unit", id(2)),
            put(&store, "units", id(9)),
        ])
        .expect("write");
    }
    drop(store);
    raw_corrupt_record(dir.path(), "unit", id(3));
    let store = open(dir.path());
    assert_eq!(
        store
            .read()
            .expect("read")
            .count_ids("unit")
            .expect("count"),
        (3, Some(id(3))),
        "the corrupt record is counted; `units` is another kind"
    );
    assert_eq!(
        store
            .read()
            .expect("read")
            .count_ids("units")
            .expect("count"),
        (1, Some(id(9)))
    );
    assert_eq!(
        store
            .read()
            .expect("read")
            .count_ids("sample")
            .expect("count"),
        (0, None)
    );
    let w = Running::new(&store);
    let guard = |count, max| WriteOp::ExpectIds {
        kind: "units".into(),
        count,
        max,
    };
    w.write(vec![guard(1, Some(id(9)))]).expect("the same ids");
    for wrong in [guard(2, Some(id(9))), guard(1, Some(id(8))), guard(1, None)] {
        assert!(matches!(
            w.write(vec![wrong, put(&store, "units", id(10))]),
            Err(WriteError::Store(StoreError::Stale { .. }))
        ));
    }
    assert_eq!(
        store
            .read()
            .expect("read")
            .count_ids("units")
            .expect("count"),
        (1, Some(id(9))),
        "nothing was written by the refused requests"
    );
}

/// 導出の指紋は上書きして消せ、ジャーナルには書かない (派生の値)。
///
/// verifies: 03 §3.1.1 (`memory.derive_fingerprint` はジャーナルに書かない)
#[test]
fn the_derive_fingerprint_is_not_journaled() {
    let dir = TempDir::new("derive-fingerprint-meta");
    let store = open(dir.path());
    let w = Running::new(&store);
    w.write(vec![WriteOp::SetDeriveFingerprint(Some("one".into()))])
        .expect("write");
    w.write(vec![
        WriteOp::SetDeriveFingerprint(Some("two".into())),
        put(&store, "sample", id(1)),
    ])
    .expect("write");
    assert_eq!(
        store
            .meta(meta::DERIVE_FINGERPRINT)
            .expect("meta")
            .as_deref(),
        Some("two")
    );
    w.write(vec![WriteOp::SetDeriveFingerprint(None)])
        .expect("write");
    assert_eq!(store.meta(meta::DERIVE_FINGERPRINT).expect("meta"), None);
    drop(w);
    let journal = journal_text(dir.path());
    assert!(!journal.is_empty(), "the sample record is journaled");
    assert!(!journal.contains(meta::DERIVE_FINGERPRINT), "{journal}");
}

/// 本体を読めない記録の副索引は、副索引を走査して消せる。導出で作り直す種類の壊れた記録は、書き手が quarantine へ
/// 移さずに関係と副索引ごと消し、同じコミットで導出の指紋を消す。
///
/// verifies: 03 §8 (`unit` の壊れた記録は消して導出の指紋を消す), 03 §4.2 の規則 6 (派生の種類の置き換え)
#[test]
fn a_broken_fingerprinted_record_is_removed_with_its_lookups_and_the_fingerprint() {
    let dir = TempDir::new("derive-quarantine-unit");
    let store = open(dir.path());
    {
        let w = Running::new(&store);
        w.write(vec![
            put(&store, "unit", id(1)),
            put(&store, "unit", id(2)),
            lookup("unit", "vk", OwnedPart::Str("ab".into()), id(1)),
            lookup("unit", "src", OwnedPart::Id(id(7)), id(1)),
            lookup("unit", "vk", OwnedPart::Str("ab".into()), id(2)),
            WriteOp::PutLink {
                from: id(1),
                rel: "unit_anchor".into(),
                to: id(7),
                attrs: Vec::new(),
            },
            WriteOp::SetDeriveFingerprint(Some("fp".into())),
        ])
        .expect("write");
        // 副索引を走査して消す (本体を読まずに)。
        w.write(vec![WriteOp::DeleteLookupsOf {
            kind: "unit".into(),
            id: id(2),
        }])
        .expect("write");
    }
    assert_eq!(lookups(&store, "unit", "vk"), [id(1)]);
    drop(store);
    raw_corrupt_record(dir.path(), "unit", id(1));
    let store = open(dir.path());
    assert!(matches!(
        store.read().expect("read").get("unit", id(1)).expect("get"),
        Some(Read::Corrupt { .. })
    ));
    let w = Running::new(&store);
    w.write(vec![put(&store, "sample", id(5))]).expect("write");
    let r = store.read().expect("read");
    assert!(r.get("unit", id(1)).expect("get").is_none());
    assert!(
        r.links_from(id(1), "unit_anchor")
            .expect("links")
            .is_empty()
    );
    assert!(r.links_to(id(7), "unit_anchor").expect("links").is_empty());
    drop(r);
    assert!(lookups(&store, "unit", "vk").is_empty());
    assert!(lookups(&store, "unit", "src").is_empty());
    assert_eq!(store.meta(meta::DERIVE_FINGERPRINT).expect("meta"), None);
    assert_eq!(
        store
            .read()
            .expect("read")
            .count_ids("quarantine")
            .expect("count")
            .0,
        0,
        "the derived record is not kept in quarantine"
    );
    // 同じ ID で作り直せる。
    w.write(vec![put(&store, "unit", id(1))]).expect("write");
}
