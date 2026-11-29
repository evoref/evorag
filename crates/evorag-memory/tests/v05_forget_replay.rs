//! v0.5 の根の忘れるの指示 (`directive`) に、ジャーナルの層の書き直しと起動のときの当て直しが当たる (04 §7.2、03 §6)。
//! 伏せ字を当てていないターンに忘れるの指示だけがある状態は、ジャーナルの組を書いた後・DB に当てる前に落ちたときと
//! 同じ (faults.toml の FI03)。会話の文と値は架空のもの。

use std::path::Path;
use std::sync::Arc;
use std::thread::JoinHandle;

use evorag_memory::*;
use evorag_store::forget::Redaction;
use evorag_store::testutil::TempDir;
use evorag_store::{
    Envelope, JournalCut, OpenOptions, Read, RevSpan, Store, WriteOp, WriteRequest, Writer,
    WriterHandle,
};
use evorag_types::{Id, ManualClock, Timestamp, UuidV7Gen};

const T0: i64 = 1_767_614_400_000;
const M: &str = "[伏せ字]";
fn key() -> ForgetKey {
    ForgetKey::from_bytes([9; 32])
}

struct Env {
    store: Arc<Store>,
    writer: WriterHandle,
    thread: Option<JoinHandle<()>>,
    clock: Arc<ManualClock>,
    ids: Arc<UuidV7Gen>,
}

impl Env {
    fn open(root: &Path) -> Self {
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(T0)));
        let ids = Arc::new(UuidV7Gen::with_seed(clock.clone(), 21));
        let (kinds, plan) = v05_root();
        let (store, _) = Store::open_with(
            OpenOptions {
                data_root: root.to_path_buf(),
                evorag_version: "0.5.0".into(),
                kinds,
                clock: clock.clone(),
                ids: ids.clone(),
                config_file: None,
            },
            plan,
        )
        .unwrap();
        let store = Arc::new(store);
        let (w, writer) = Writer::new(store.clone()).unwrap();
        let thread = Some(std::thread::spawn(move || w.run()));
        Self {
            store,
            writer,
            thread,
            clock,
            ids,
        }
    }

    fn writes(&self) -> Writes<'_> {
        Writes {
            clock: &*self.clock,
            ids: &*self.ids,
        }
    }

    fn write(&self, ops: Vec<WriteOp>) {
        self.writer
            .submit_wait(WriteRequest::conversation(ops))
            .unwrap();
    }

    fn get(&self, kind: &str, id: Id) -> Envelope {
        match self.store.read().unwrap().get(kind, id).unwrap() {
            Some(Read::Ok(e)) => e,
            other => panic!("{kind} {id}: {other:?}"),
        }
    }

    fn replay(&self) -> Replay {
        let key = key();
        let env = ForgetEnv {
            key: &key,
            attributes: attributes(),
            marker: M,
            hidden_marker: "[非表示]",
            ids: &*self.ids,
            now: Timestamp::from_millis(T0 + 60_000),
        };
        let r = {
            let tx = self.store.read().unwrap();
            replay_forgets(&tx, &env).unwrap()
        };
        if r.changed() {
            self.write(r.ops.clone());
        }
        r
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        self.writer.shutdown();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// v0.5 の根の忘れるの指示だけがあって伏せ字を当てていないターンは、起動のときの当て直しで伏せ字になり、2 回目は
/// 何もしない (冪等)。ジャーナルの書き直しの対象 (伏せ字の前の行を除く) にもなる。最新の忘れるの指示も v0.5 の
/// 指示から求める。
///
/// verifies: 04 §7.2 (DB の層の当て直し・ジャーナルの層の見つけ方), 03 §6 (忘れるの書き直し)
#[test]
fn a_v05_forget_directive_is_replayed_and_cuts_the_journal() {
    let dir = TempDir::new("v05-forget-replay");
    let env = Env::open(dir.path());
    let (session, ops) = env.writes().create_session("住まい").unwrap();
    env.write(ops);
    let text = "私は霧ヶ丘に住んでいます。";
    let s = env.get(KIND_SESSION, session);
    let (turn, ops) = env.writes().user_turn(&s, text).unwrap();
    env.write(ops);

    let start = text.find("霧ヶ丘").unwrap();
    let range = start..start + "霧ヶ丘".len();
    let (r, after) = Redaction::plan(text, 0, std::iter::once(range), M).unwrap();
    let mut d = DirectiveBody::new(DirectiveOp::Forget);
    d.entity = Some("self".into());
    d.aspect = Some("residence".into());
    d.vks = vec![value_key(&key(), "霧ヶ丘").to_hex()];
    d.norm = Some(1);
    d.turns = vec![turn];
    d.redact = true;
    d.redactions = r
        .ranges()
        .iter()
        .map(|x| DirectiveRedaction {
            turn,
            rev_before: r.rev_before(),
            rev_after: r.rev_after(),
            start: u32::try_from(x.start).unwrap(),
            end: u32::try_from(x.end).unwrap(),
            hash: r.hash().to_string(),
        })
        .collect();
    let (forget, ops) = env.writes().directive(&d).unwrap();
    env.write(ops);

    let tx = env.store.read().unwrap();
    assert_eq!(latest_forget(&tx).unwrap(), Some(forget));
    let cuts = journal_cuts(&tx, &|t| (t == turn).then_some(RevSpan { min: 0, max: 1 })).unwrap();
    assert_eq!(cuts.get(&turn), Some(&JournalCut::Below(1)));
    drop(tx);

    let first = env.replay();
    assert!(first.changed(), "the turn is redacted by the replay");
    let t = env.get(KIND_TURN, turn);
    assert_eq!(t.body_as::<TurnBody>().unwrap().text, after);
    assert_eq!(turn_rev_checked(&t), Some(1));

    let again = env.replay();
    assert!(!again.changed(), "the replay is idempotent");
}
