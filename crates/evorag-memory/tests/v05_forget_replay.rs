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
            key: Some(&key),
            marker: M,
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
/// AC-FR-307-4 (v0.5 の根の忘れるの当て直しを 2 回当てた結果が 1 回と同じ)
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

/// 1 つのターン `turn` (改訂の番号 0) の本文 `text` を 1 文にし、値 `value` の単位の候補と検索の鍵 `key` を持つ
/// 区切りの呼び出しの台帳。
fn ledger(turn: Id, text: &str, aspect: &str, value: &str, key: &str) -> LedgerBody {
    let mut b = LedgerBody {
        call: CALL_SEGMENT.to_owned(),
        segment: Some(turn),
        status: "complete".to_owned(),
        ..LedgerBody::default()
    };
    b.sentences.push(SentenceSpan::new(
        1,
        turn,
        0,
        0,
        u32::try_from(text.len()).unwrap(),
    ));
    b.inputs.input_hash = Some("ab".repeat(32));
    b.output
        .set_section(LedgerOutput::KEYS, &vec![key.to_owned()])
        .unwrap();
    b.output
        .set_section(
            LedgerOutput::UNITS,
            &vec![LedgerUnitOut {
                sentence: 1,
                layer: LedgerLayer::World,
                entity: "self".into(),
                aspect: aspect.into(),
                value: value.into(),
                mood: LedgerMood::Fact,
                tense: LedgerTense::Current,
                old: String::new(),
                when: String::new(),
            }],
        )
        .unwrap();
    b
}

/// 忘れるの組をジャーナルから取り込んだ後 (ターンはもう伏せ字で、指示もある) に止めた状態からでも、起動のときの
/// 当て直しが v0.5 の根の台帳を掃除し、同じ依頼で索引の掃除と退避の写し直しの job・`compact.pending` を書き、
/// 導出の指紋を消す。ほかの区切りの台帳は変えない。2 回目は何もしない (faults.toml の FI03 の
/// `after_journal_group`・`before_txn_commit`)。
///
/// verifies: 04 §7.2 (当て直しの一覧の 2・4、記録を変えたとき)
/// AC-FR-307-4 (台帳の掃除を含む当て直しを 2 回当てた結果が 1 回と同じ)
#[test]
fn the_replay_scrubs_v05_ledgers_after_the_journal_group_was_imported() {
    let dir = TempDir::new("v05-forget-replay-ledgers");
    let env = Env::open(dir.path());
    let (session, ops) = env.writes().create_session("住まい").unwrap();
    env.write(ops);
    let s = env.get(KIND_SESSION, session);
    let other_text = "趣味は将棋です。";
    let (other, ops) = env.writes().user_turn(&s, other_text).unwrap();
    env.write(ops);
    let text = "私は霧ヶ丘に住んでいます。";
    let s = env.get(KIND_SESSION, session);
    let (turn, ops) = env.writes().user_turn(&s, text).unwrap();
    env.write(ops);

    let (kept, req) = env
        .writes()
        .ledger(
            &ledger(other, other_text, "hobby", "将棋", "趣味"),
            None,
            &[],
        )
        .unwrap();
    env.writer.submit_wait(req).unwrap();
    let (scrubbed, req) = env
        .writes()
        .ledger(
            &ledger(turn, text, "residence", "霧ヶ丘", "霧ヶ丘の暮らし"),
            None,
            &[],
        )
        .unwrap();
    env.writer.submit_wait(req).unwrap();
    env.write(vec![WriteOp::SetDeriveFingerprint(Some("f1".into()))]);
    let kept_before = env.get(KIND_PROPOSAL, kept);

    // ジャーナルの組 (忘れるの指示と伏せ字の後のターン) を取り込んだのと同じ状態にする。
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
    let (forget, mut ops) = env.writes().directive(&d).unwrap();
    ops.push(WriteOp::Patch {
        kind: KIND_TURN.into(),
        id: turn,
        fields: evorag_store::forget::turn_patch(&after, 1).unwrap(),
        updated_at: None,
    });
    env.write(ops);

    let first = env.replay();
    assert!(first.patched.is_empty(), "the turn is already redacted");
    assert_eq!(first.ledgers, vec![scrubbed]);
    assert_eq!(first.segment_keys, vec![turn]);
    let body = env
        .get(KIND_PROPOSAL, scrubbed)
        .body_as::<LedgerBody>()
        .unwrap();
    assert!(
        body.output.units().items.is_empty(),
        "the forgotten unit is removed"
    );
    assert!(
        body.output.keys().items.is_empty(),
        "the keys of the ledger are removed"
    );
    assert!(body.scrubbed > 0);
    assert_eq!(
        env.get(KIND_PROPOSAL, kept).body_digest(),
        kept_before.body_digest(),
        "the ledger of another segment is unchanged"
    );

    let mut jobs: Vec<JobBody> = Vec::new();
    env.store
        .read()
        .unwrap()
        .for_each(KIND_JOB, |x| {
            if let Read::Ok(e) = x {
                jobs.push(e.body_as::<JobBody>().unwrap());
            }
            true
        })
        .unwrap();
    assert!(
        jobs.iter()
            .any(|j| j.task == JOB_PURGE_INDEXES && j.ids.contains(&turn)),
        "the segment keys are purged from the indexes: {jobs:?}"
    );
    assert!(
        jobs.iter()
            .any(|j| j.task == JOB_FORGET_BACKUPS && j.directive == Some(forget)),
        "the backups are copied again: {jobs:?}"
    );
    assert!(env.store.compact_pending().unwrap());
    assert_eq!(
        env.store
            .meta(evorag_store::meta::DERIVE_FINGERPRINT)
            .unwrap(),
        None,
        "the units are derived again"
    );

    let again = env.replay();
    assert!(
        !again.changed(),
        "the replay is idempotent: {:?}",
        again.ops
    );
}

/// 長い一度の入力の範囲を持つ発話 (範囲は値より後ろの貼った文書)。返すのはターンの ID・本文・値の範囲・範囲。
fn long_input_turn(
    env: &Env,
) -> (
    Id,
    &'static str,
    std::ops::Range<usize>,
    std::ops::Range<usize>,
) {
    let (session, ops) = env.writes().create_session("住まい").unwrap();
    env.write(ops);
    let s = env.get(KIND_SESSION, session);
    let text = "私は霧ヶ丘に住んでいます。\n以下は貼った町内会だよりです。";
    let long = text.find('\n').unwrap()..text.len();
    let obs = TurnObs {
        long_inputs: round_long_inputs(text, std::slice::from_ref(&long)),
        ..TurnObs::default()
    };
    let (turn, ops) = env.writes().user_turn_with(&s, text, Some(obs)).unwrap();
    env.write(ops);
    let start = text.find("霧ヶ丘").unwrap();
    (turn, text, start..start + "霧ヶ丘".len(), long)
}

/// 記録した長い一度の入力の範囲 (導出に渡す形)。
fn long_inputs(env: &Env, turn: Id) -> Vec<std::ops::Range<usize>> {
    env.get(KIND_TURN, turn)
        .body_as::<TurnBody>()
        .unwrap()
        .obs
        .unwrap()
        .long_input_ranges()
}

/// 伏せ字の後の本文で、範囲が元と同じ文字列を指す (値より後ろの範囲は、印と値の長さの差だけずれる)。
fn assert_remapped(env: &Env, turn: Id, text: &str, long: &std::ops::Range<usize>) {
    let t = env.get(KIND_TURN, turn);
    let after = t.body_as::<TurnBody>().unwrap().text;
    let moved = long_inputs(env, turn);
    assert_eq!(moved.len(), 1, "{moved:?}");
    assert_eq!(&after[moved[0].clone()], &text[long.clone()]);
    assert_ne!(moved[0], *long, "the range moves with the redaction");
}

/// v0.5 の根の忘れるの書き込み (`unit_forget_ops`) は、伏せ字にしたターンの長い一度の入力の範囲を同じ依頼で写し
/// 直す。
///
/// verifies: 04 §7.3 (伏せ字で長い一度の入力の範囲を写し直す), 04 §5.2 (伏せ字: 同じトランザクションで写す)
#[test]
fn the_unit_forget_remaps_the_long_input_ranges() {
    use evorag_types::IdGen;
    let dir = TempDir::new("v05-forget-long-inputs");
    let env = Env::open(dir.path());
    let (turn, text, value, long) = long_input_turn(&env);
    let (r, after) = Redaction::plan(text, 0, std::iter::once(value.clone()), M).unwrap();
    let mut d = DirectiveBody::new(DirectiveOp::Forget);
    d.entity = Some("self".into());
    d.aspect = Some("residence".into());
    d.vks = vec![value_key(&key(), "霧ヶ丘").to_hex()];
    d.norm = Some(1);
    d.turns = vec![turn];
    d.redact = true;
    let red = govern::RedactedTurn {
        id: turn,
        rev_before: r.rev_before(),
        rev_after: r.rev_after(),
        ranges: r.ranges().to_vec(),
        text: after.clone(),
    };
    let fid = env.ids.next_id();
    let writes = env.writes();
    let forget_key = key();
    let made = {
        let tx = env.store.read().unwrap();
        unit_forget_ops(
            &tx,
            &UnitForgetWrite {
                writes: &writes,
                key: &forget_key,
                forget: (fid, &d),
                ends: &[],
                turns: std::slice::from_ref(&red),
                hidden: &[],
                ledgers: &[],
                index_ids: &[],
                marker: M,
            },
        )
        .unwrap()
    };
    env.write(made.ops);
    assert_eq!(
        env.get(KIND_TURN, turn).body_as::<TurnBody>().unwrap().text,
        after
    );
    assert_remapped(&env, turn, text, &long);
}

/// 起動のときの当て直し (DB の層) で伏せ字にしたターンも、長い一度の入力の範囲を写し直す。2 回目は変えない。
///
/// verifies: 04 §7.3 (伏せ字で長い一度の入力の範囲を写し直す), 04 §7.2 (DB の層の当て直し)
#[test]
fn the_replay_remaps_the_long_input_ranges() {
    let dir = TempDir::new("v05-forget-replay-long-inputs");
    let env = Env::open(dir.path());
    let (turn, text, value, long) = long_input_turn(&env);
    let (r, after) = Redaction::plan(text, 0, std::iter::once(value), M).unwrap();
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
    let (_, ops) = env.writes().directive(&d).unwrap();
    env.write(ops);
    assert_eq!(long_inputs(&env, turn), std::slice::from_ref(&long));

    assert!(env.replay().changed());
    assert_eq!(
        env.get(KIND_TURN, turn).body_as::<TurnBody>().unwrap().text,
        after
    );
    assert_remapped(&env, turn, text, &long);
    let moved = long_inputs(&env, turn);
    assert!(!env.replay().changed());
    assert_eq!(long_inputs(&env, turn), moved);
}

/// 元の種類が台帳の隔離の記録の数。
fn quarantined_ledgers(env: &Env) -> usize {
    #[derive(serde::Deserialize)]
    struct Orig {
        kind: String,
    }
    let mut n = 0;
    env.store
        .read()
        .unwrap()
        .for_each(evorag_store::KIND_QUARANTINE, |x| {
            if let Read::Ok(e) = x
                && e.body_as::<Orig>().is_ok_and(|o| o.kind == KIND_PROPOSAL)
            {
                n += 1;
            }
            true
        })
        .unwrap();
    n
}

/// 当て直しが読んだ壊れた台帳は、書き手が当て直しの依頼の直前に隔離するので、依頼の中の削除は空振りし、隔離の記録
/// (忘れた値を平文で持ちうる) が残る。コミットの後に [`quarantined_ledger_deletes`] を書くと消える (コアは、依頼の
/// 結果の `quarantined` が 1 以上なら、忘れると当て直しのコミットの後にこれを書く)。
///
/// verifies: 04 §7.2 (掃除できない台帳の細目の (4)), 03 §8 (記録 1 件の破損)
#[test]
fn a_ledger_quarantined_by_the_replay_write_is_deleted_after_the_commit() {
    let dir = TempDir::new("v05-forget-quarantine");
    let ledger_id = {
        let env = Env::open(dir.path());
        let mut d = DirectiveBody::new(DirectiveOp::Forget);
        d.entity = Some("self".into());
        d.aspect = Some("residence".into());
        d.vks = vec![value_key(&key(), "汐見坂").to_hex()];
        d.norm = Some(1);
        let (_, ops) = env.writes().directive(&d).unwrap();
        env.write(ops);
        let id = evorag_types::IdGen::next_id(&*env.ids);
        let mut e = Envelope::new(id, KIND_PROPOSAL, 1, Timestamp::from_millis(T0), "0.5.0");
        e.set_body(&serde_json::json!({"call": "topic_title", "title": "汐見坂の暮らし"}))
            .unwrap();
        env.write(vec![WriteOp::Put(e)]);
        id
    };
    evorag_store::testutil::raw_corrupt_record(dir.path(), KIND_PROPOSAL, ledger_id);
    let env = Env::open(dir.path());
    let key = key();
    let fenv = ForgetEnv {
        key: Some(&key),
        marker: M,
        ids: &*env.ids,
        now: Timestamp::from_millis(T0 + 60_000),
    };
    let replay = {
        let tx = env.store.read().unwrap();
        replay_forgets(&tx, &fenv).unwrap()
    };
    assert!(replay.deleted.contains(&ledger_id), "{:?}", replay.deleted);
    let outcome = env
        .writer
        .submit_wait(WriteRequest::conversation(replay.ops))
        .unwrap();
    assert_eq!(outcome.quarantined, 1, "the writer quarantined it first");
    assert_eq!(
        quarantined_ledgers(&env),
        1,
        "the delete in the request missed it"
    );
    let ops = {
        let tx = env.store.read().unwrap();
        quarantined_ledger_deletes(&tx, M).unwrap()
    };
    assert!(!ops.is_empty());
    env.write(ops);
    assert_eq!(quarantined_ledgers(&env), 0);
}
