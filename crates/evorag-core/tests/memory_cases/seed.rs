//! コアを閉じている間に、v0.5 の根へ事例の会話・点検の結果・隔離・退避を書く口と、退避の写しを読む口。取り込みの
//! 前の段 (`import_v04`) では、同じ口で v0.4 の根 (形式の版 `0.3`、v0.4.0 が書いた根) に書く。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use evorag_memory::{
    AssistantTurn, ForgetKey, KIND_SESSION, KIND_TURN, ModelProbeBody, TurnObs, TurnState, Writes,
};
use evorag_store::testutil::TempDir;
use evorag_store::{
    BodyPatch, Envelope, KIND_QUARANTINE, OpenOptions, Read, Store, WriteOp, WriteRequest, Writer,
    WriterHandle,
};
use evorag_types::{Clock, Id, IdGen, ManualClock, Timestamp, UuidV7Gen};
use serde::Serialize;
use sha2::{Digest, Sha256};

/// 書き手を持って開いた v0.5 の根 (か、取り込みの前の v0.4 の根)。
pub struct Seed {
    pub store: Arc<Store>,
    handle: WriterHandle,
    thread: Option<std::thread::JoinHandle<()>>,
    pub clock: Arc<ManualClock>,
    ids: Arc<UuidV7Gen>,
    /// 書く記録の版 (封筒の `writer`)。
    version: &'static str,
}

/// 開く (無ければ作る)。
pub fn open_store(root: &Path, clock: Arc<ManualClock>, seed: u64) -> Store {
    let (kinds, plan) = evorag_memory::v05_root();
    Store::open_with(
        OpenOptions {
            data_root: root.to_path_buf(),
            evorag_version: "0.5.0".into(),
            kinds,
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::with_seed(clock, seed)),
            config_file: None,
        },
        plan,
    )
    .expect("open the v0.5 root")
    .0
}

/// v0.4 の根を v0.4.0 として開く (無ければ作る。`meta` の書いた版が `0.4.0` になり、`import-v04` が取り込める根に
/// なる、03 §12.4 の取り込める根の (1))。
pub fn open_store_v04(root: &Path, clock: Arc<ManualClock>, seed: u64) -> Store {
    Store::open(OpenOptions {
        data_root: root.to_path_buf(),
        evorag_version: "0.4.0".into(),
        kinds: evorag_memory::kinds_v04(),
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, seed)),
        config_file: None,
    })
    .expect("open the v0.4 root")
    .0
}

/// 隔離の記録の本体 (03 §8。`raw` は読めない本体を模した、元の記録の JSON の文字列)。
#[derive(Serialize)]
struct Quarantined {
    kind: String,
    id: String,
    raw: String,
    reason: String,
    at: i64,
}

impl Seed {
    pub fn open(root: &Path, at: i64, seed: u64) -> Self {
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(at)));
        let store = open_store(root, clock.clone(), seed);
        Self::with(store, clock, seed, "0.5.0")
    }

    /// v0.4 の根を開く (取り込みの前の段)。
    pub fn open_v04(root: &Path, at: i64, seed: u64) -> Self {
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(at)));
        let store = open_store_v04(root, clock.clone(), seed);
        Self::with(store, clock, seed, "0.4.0")
    }

    fn with(store: Store, clock: Arc<ManualClock>, seed: u64, version: &'static str) -> Self {
        let store = Arc::new(store);
        let (writer, handle) = Writer::new(store.clone()).expect("a writer");
        let thread = std::thread::spawn(move || writer.run());
        Self {
            store,
            handle,
            thread: Some(thread),
            ids: Arc::new(UuidV7Gen::with_seed(clock.clone(), seed + 100)),
            clock,
            version,
        }
    }

    fn writes(&self) -> Writes<'_> {
        Writes {
            clock: &*self.clock,
            ids: &*self.ids,
        }
    }

    fn write(&self, ops: Vec<WriteOp>) {
        self.handle
            .submit_wait(WriteRequest::conversation(ops))
            .expect("write");
    }

    fn get(&self, kind: &str, id: Id) -> Envelope {
        match self.store.read().expect("read").get(kind, id).expect("get") {
            Some(Read::Ok(e)) => e,
            other => panic!("{kind} {id} is not readable: {other:?}"),
        }
    }

    /// ターンの本文。
    pub fn turn_text(&self, id: Id) -> String {
        self.get(KIND_TURN, id)
            .body_as::<evorag_memory::TurnBody>()
            .expect("a turn")
            .text
    }

    pub fn session(&self, title: &str) -> Id {
        let (id, ops) = self.writes().create_session(title).expect("a session");
        self.write(ops);
        id
    }

    /// 利用者の発話 (応答待ち)。`tz` は UTC からのずれ (分)。
    /// 発話。`long` は長い一度の入力の範囲 (画面が渡す形。コアの送りと同じに丸めて観測値に書く、04 §5.2)。
    pub fn utterance(
        &self,
        session: Id,
        text: &str,
        tz: Option<i32>,
        long: &[std::ops::Range<usize>],
    ) -> Id {
        let s = self.get(KIND_SESSION, session);
        let obs = TurnObs {
            tz_offset: tz,
            long_inputs: evorag_memory::round_long_inputs(text, long),
            ..TurnObs::default()
        };
        let (u, ops) = self
            .writes()
            .user_turn_with(&s, text, Some(obs))
            .expect("an utterance");
        self.write(ops);
        u
    }

    /// 発話 `to` への完了した応答。
    pub fn reply(&self, session: Id, to: Id, text: &str, model_key: &str) -> Id {
        let s = self.get(KIND_SESSION, session);
        let ue = self.get(KIND_TURN, to);
        let (id, ops) = self
            .writes()
            .assistant_turn(
                &s,
                &ue,
                AssistantTurn {
                    state: TurnState::Completed,
                    text: text.into(),
                    model_key: Some(model_key.into()),
                    generation: None,
                    attached: Vec::new(),
                    error: None,
                    recall: None,
                    obs: None,
                },
            )
            .expect("a reply");
        self.write(ops);
        id
    }

    /// 点検の結果 (型縛りと B2 の型の点検に通った)。
    pub fn probe(&self, role: &str, model_key: &str) {
        let ops = self
            .writes()
            .save_probe(
                None,
                &ModelProbeBody {
                    role: role.into(),
                    model_key: model_key.into(),
                    build_info: "b1-test".into(),
                    structured_ok: Some(true),
                    thinking_off: Some(true),
                    b2_ok: Some(true),
                    ..ModelProbeBody::default()
                },
            )
            .expect("a probe");
        self.write(ops);
    }

    /// 忘れるの鍵 (無ければ作る)。
    pub fn forget_key(&self) -> ForgetKey {
        evorag_core::forget_key::ensure(&self.store, Some(&self.handle))
            .expect("a key")
            .key()
            .expect("ready")
            .clone()
    }

    /// 記録を隔離する (03 §8 を模す)。`copy` なら記録を残し、同じ ID の写しだけを隔離に置く。
    pub fn quarantine(&self, kind: &str, id: Id, copy: bool) {
        let original = self.get(kind, id);
        let now = self.clock.now();
        let mut q = Envelope::new(self.ids.next_id(), KIND_QUARANTINE, 1, now, self.version);
        q.set_body(&Quarantined {
            kind: kind.into(),
            id: id.to_string(),
            raw: evorag_store::envelope_to_json(&original).to_string(),
            reason: "the case quarantines it".into(),
            at: now.as_millis(),
        })
        .expect("a body");
        let mut ops = vec![WriteOp::Put(q)];
        if !copy {
            ops.push(WriteOp::Delete {
                kind: kind.into(),
                id,
            });
        }
        self.write(ops);
    }

    /// 新しい記録を書く (規則を通さない種。本体の版 `v`)。
    pub fn put_new<T: Serialize>(&self, kind: &str, v: u32, body: &T) -> Id {
        let id = self.ids.next_id();
        let mut env = Envelope::new(id, kind, v, self.clock.now(), self.version);
        env.set_body(body).expect("a body");
        self.write(vec![WriteOp::Put(env)]);
        id
    }

    /// ターンの本文を、規則を通さずに (改訂の番号を変えずに) 書き換える (README の `tamper`)。
    pub fn tamper(&self, id: Id, text: &str) {
        self.write(vec![WriteOp::Patch {
            kind: KIND_TURN.into(),
            id,
            fields: BodyPatch::new().set("text", &text).expect("a patch"),
            updated_at: None,
        }]);
    }

    /// すべての単位と導出の指紋を消す (導き終える前の状態。障害の注入 `during_unit_write` の段の前に、続く導出が
    /// 単位をすべて書き直すようにする)。導出の結果の書き込みと同じ依頼の種類で書く (ジャーナルに行を残さない)。
    pub fn drop_units(&self) {
        let mut ops = Vec::new();
        self.store
            .read()
            .expect("read")
            .for_each(evorag_memory::KIND_UNIT, |x| {
                if let Read::Ok(e) = x {
                    ops.extend(evorag_memory::unit_delete_ops(&e));
                }
                true
            })
            .expect("for each");
        ops.push(WriteOp::SetDeriveFingerprint(None));
        self.handle
            .submit_wait(evorag_memory::units_request(ops))
            .expect("write");
    }

    /// 操作の前の退避を作る (03 §7.1)。退避の場所。
    pub fn backup(&self) -> PathBuf {
        self.store.pre_op_backup("case", &[]).expect("a backup")
    }
}

impl Drop for Seed {
    fn drop(&mut self) {
        self.handle.shutdown();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// 退避の写しの中身。
pub struct BackupView {
    pub records: Vec<Envelope>,
    pub fingerprint: bool,
    /// すべての記録の中身 (種類・ID・本体) の SHA-256。
    pub digest: [u8; 32],
}

/// 退避 `dir` の DB の写しを開いて読む (退避そのものは変えない)。
pub fn read_backup(dir: &Path) -> BackupView {
    let tmp = TempDir::new("case-backup-copy");
    std::fs::copy(
        dir.join(evorag_store::DB_FILE),
        tmp.path().join(evorag_store::DB_FILE),
    )
    .expect("copy the backup");
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(2_000_000_000_000)));
    let store = open_store(tmp.path(), clock, 999);
    let r = store.read().expect("read");
    let mut records = Vec::new();
    let mut hash = Sha256::new();
    for kind in [
        evorag_memory::KIND_SESSION,
        evorag_memory::KIND_TURN,
        evorag_memory::KIND_SEGMENT,
        evorag_memory::KIND_PROPOSAL,
        evorag_memory::KIND_UNIT,
        evorag_memory::KIND_DIRECTIVE,
        evorag_memory::KIND_CHUNK,
        evorag_memory::KIND_EMBEDDING,
        KIND_QUARANTINE,
    ] {
        r.for_each(kind, |x| {
            if let Read::Ok(e) = x {
                hash.update(kind.as_bytes());
                hash.update(e.id.to_string().as_bytes());
                hash.update(
                    evorag_store::envelope_to_json(&e)["body"]
                        .to_string()
                        .as_bytes(),
                );
                records.push(e);
            }
            true
        })
        .expect("for each");
    }
    let fingerprint = store
        .meta(evorag_store::meta::DERIVE_FINGERPRINT)
        .expect("meta")
        .is_some();
    BackupView {
        records,
        fingerprint,
        digest: hash.finalize().into(),
    }
}
