//! 掃除できない台帳 (04 §7.2 の「掃除の補い」の「掃除できない台帳」): 型として読めない台帳・新しい版 (`v`) の台帳・
//! `call` が `segment` 以外の台帳は、本体を生のまま走査し、忘れた値に当たれば、忘れるの実行・起動のときの当て直し・
//! 退避の写し直しで消す。llama-server は記録の再生で置き換える (09 §3.3)。会話の文と値は架空のもの。

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use evorag_core::deep::{ForgetScan, Leftovers, RootCopy, forget_scan};
use evorag_core::{Core, CoreConfig, MemoryConfig, PromptLanguage};
use evorag_llm::Generation;
use evorag_llm::replay::ReplayClient;
use evorag_memory::{
    AssistantTurn, DirectiveBody, DirectiveOp, EmbeddingBody, KIND_EMBEDDING, KIND_PROPOSAL,
    KIND_SESSION, KIND_TURN, LedgerBody, ModelProbeBody, REL_EMBEDDING_OF, TurnState, Writes,
};
use evorag_store::testutil::{
    TempDir, raw_put_envelope, raw_put_link, raw_remove_record, raw_set_meta,
};
use evorag_store::{
    Envelope, OpenOptions, Read, Store, WriteOp, WriteRequest, Writer, WriterHandle, meta,
};
use evorag_types::api::{Command, Event, UnitAspect, UnitRef, UnitRow};
use evorag_types::{Id, IdGen, ManualClock, Timestamp, UuidV7Gen};
use tokio::sync::mpsc::UnboundedReceiver;

const NOW: i64 = 1_795_000_000_000;
const MIN: i64 = 60_000;

/// warn 以上のログを試験の出力に出す (落ちたときに、整理の手順が何で失敗したかを残す。nextest は落ちた試験の
/// 出力だけを示す)。2 回目からの呼び出しは何もしない。
fn show_warnings() {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_test_writer()
        .try_init();
}

fn chat_key() -> String {
    let meta = evorag_llm::ModelMeta {
        n_params: Some(1),
        size: Some(2),
        n_vocab: Some(3),
        n_ctx_train: None,
    };
    evorag_llm::model_key("/m/chat.gguf", &meta, "chat.gguf")
}

/// 応答のモデル (記録の再生の llama-server)。`chats` は順に使う答え (B2 の呼び出しと応答の両方)。
fn chat(chats: &[String]) -> ReplayClient {
    ReplayClient::from_json(&format!(
        r#"{{
          "props": {{"build_info": "b1-test", "model_path": "/m/chat.gguf", "total_slots": 1,
                     "default_generation_settings": {{"n_ctx": 8192}}}},
          "models": {{"data": [{{"id": "chat.gguf", "meta": {{"n_params": 1, "size": 2, "n_vocab": 3}}}}]}},
          "health": true,
          "chats": [{}]
        }}"#,
        chats.join(", ")
    ))
    .expect("a cassette")
}

/// 生成を終えた答え。
fn out(text: &str) -> String {
    format!(
        r#"{{"events": [{{"delta": {}}}, {{"done": {{"prompt_tokens": 120, "completion_tokens": 30}}}}]}}"#,
        serde_json::to_string(text).expect("a string")
    )
}

/// 単位の候補 1 つ (wire の形)。
fn unit(s: u32, a: &str, v: &str) -> String {
    format!(
        r#"{{"s": {s}, "l": "world", "e": "self", "a": "{a}", "v": "{v}", "m": "fact", "tn": "current", "old": "", "when": ""}}"#
    )
}

/// B2 の出力。
fn output(keys: &[&str], units: &[String]) -> String {
    out(&format!(
        r#"{{"keys": {}, "units": [{}], "corrections": []}}"#,
        serde_json::to_string(keys).expect("keys"),
        units.join(", ")
    ))
}

/// コアを起動する前に、v0.5 の根に会話・点検の結果・指示を書く口。
struct Seed {
    store: Arc<Store>,
    handle: WriterHandle,
    thread: Option<std::thread::JoinHandle<()>>,
    clock: Arc<ManualClock>,
    ids: Arc<UuidV7Gen>,
}

impl Seed {
    fn open(root: &Path, at: i64, seed: u64) -> Self {
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(at)));
        let (kinds, plan) = evorag_memory::v05_root();
        let (store, _) = Store::open_with(
            OpenOptions {
                data_root: root.to_path_buf(),
                evorag_version: "0.5.0".into(),
                kinds,
                clock: clock.clone(),
                ids: Arc::new(UuidV7Gen::with_seed(clock.clone(), seed)),
                config_file: None,
            },
            plan,
        )
        .expect("open the v0.5 root");
        let store = Arc::new(store);
        let (writer, handle) = Writer::new(store.clone()).expect("a writer");
        let thread = std::thread::spawn(move || writer.run());
        Self {
            store,
            handle,
            thread: Some(thread),
            ids: Arc::new(UuidV7Gen::with_seed(clock.clone(), seed + 100)),
            clock,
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

    fn session(&self, title: &str) -> Id {
        let (id, ops) = self.writes().create_session(title).expect("a session");
        self.write(ops);
        id
    }

    /// 往復 1 つ (発話と完了した応答)。1 秒ずつ時計を進める。
    fn pair(&self, session: Id, user: &str, reply: &str) -> Id {
        self.clock.advance(1_000);
        let s = self.get(KIND_SESSION, session);
        let (u, ops) = self.writes().user_turn(&s, user).expect("an utterance");
        self.write(ops);
        self.clock.advance(1_000);
        let s = self.get(KIND_SESSION, session);
        let ue = self.get(KIND_TURN, u);
        let (_, ops) = self
            .writes()
            .assistant_turn(
                &s,
                &ue,
                AssistantTurn {
                    state: TurnState::Completed,
                    text: reply.into(),
                    model_key: Some(chat_key()),
                    generation: None,
                    attached: Vec::new(),
                    error: None,
                    recall: None,
                    obs: None,
                },
            )
            .expect("a reply");
        self.write(ops);
        u
    }

    /// 点検の結果 (型縛りと B2 の型の点検に通った)。
    fn probe(&self) {
        let ops = self
            .writes()
            .save_probe(
                None,
                &ModelProbeBody {
                    role: "chat".into(),
                    model_key: chat_key(),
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

    /// 値の鍵 (04 §5.6) の 16 進 (忘れるの鍵が無ければ作る)。
    fn vk(&self, value: &str) -> String {
        let key = evorag_core::forget_key::ensure(&self.store, Some(&self.handle)).expect("a key");
        evorag_memory::value_key(key.key().expect("ready"), value).to_hex()
    }

    /// 台帳の ID と、その区切り (型として読める区切りの呼び出しの台帳)。
    fn segment_ledgers(&self) -> Vec<(Id, LedgerBody)> {
        let r = self.store.read().expect("read");
        let mut out = Vec::new();
        r.for_each(KIND_PROPOSAL, |x| {
            if let Read::Ok(e) = x
                && let Ok(b) = e.body_as::<LedgerBody>()
                && b.is_segment_call()
            {
                out.push((e.id, b));
            }
            true
        })
        .expect("for each");
        out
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

fn config(root: &Path, at: i64) -> CoreConfig {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(at)));
    let mut aux = evorag_llm::RequestExtra::new();
    aux.insert(
        "chat_template_kwargs".into(),
        serde_json::json!({"enable_thinking": false}),
    );
    CoreConfig {
        data_root: root.to_path_buf(),
        config_file: None,
        evorag_version: "0.5.0".into(),
        prompt_language: PromptLanguage::Ja,
        prompt_language_explicit: true,
        generation: Generation::default(),
        request_extra: Default::default(),
        reserve_for_output: None,
        backup_dir: None,
        allow_unsafe_location: false,
        probe: evorag_core::Probe::system(),
        model_name: "test".into(),
        ignored_config: Vec::new(),
        embed: None,
        rerank: None,
        memory: MemoryConfig::default(),
        aux_request_extra: aux,
        probe_models: false,
        sleep: evorag_core::SleepConfig::immediate(),
        memory_enabled: true,
        precompute: false,
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, (at / 1_000) as u64)),
    }
}

/// 止めを解き、台帳・導出・プロファイルの手順が終わるまで待ってから、また止める。
async fn run_background(core: &Core) {
    core.hold(false);
    core.settle().await;
    core.settle_background().await;
    core.hold(true);
}

async fn event_of(rx: &mut UnboundedReceiver<Event>, pred: impl Fn(&Event) -> bool) -> Event {
    loop {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
            .await
            .expect("an event in time")
            .expect("open");
        if pred(&ev) {
            return ev;
        }
    }
}

/// 辞書の属性 `aspect` の値の行 (行の参照と値)。
fn value_rows(list: &evorag_types::api::UnitList, aspect: &str) -> Vec<(UnitRef, String)> {
    list.groups
        .iter()
        .filter(|g| g.aspect == UnitAspect::Dict(aspect.into()))
        .flat_map(|g| &g.rows)
        .filter_map(|r| match r {
            UnitRow::Value { key, value, .. } => Some((key.clone(), value.clone())),
            _ => None,
        })
        .collect()
}

/// 写しを作って、忘れた値の残りを走査する (写しは落とすと消える)。
fn scan(root: &Path) -> ForgetScan {
    let copy = RootCopy::open(root).expect("a copy");
    forget_scan(&copy, None, PromptLanguage::Ja).expect("scanned")
}

/// 植えた掃除できない台帳と、その区切りの鍵の埋め込み。
struct Planted {
    /// 新しい版 (`v` = 2) の台帳 (本体は今の型でも読めるが、書き換えられない。忘れる値を持つ)。
    newer: Id,
    /// 区切りの呼び出しの台帳だが、本体を型として読めない (忘れる値を map の項目の名前に持つ)。
    unreadable: Id,
    /// `call` が `segment` 以外の台帳 (忘れる値を部分文字列に持つ)。
    other_call: Id,
    /// `call` が `segment` 以外の台帳 (忘れる値を持たない。残る)。
    unrelated: Id,
    /// 退避にだけ残る、`call` が `segment` 以外の台帳 (忘れる値を持つ)。
    backup_only: Id,
    /// `other_call` を指す区切りの鍵の埋め込み。
    embedding: Id,
    /// 型として読めない台帳で、忘れる値を値でない固定の項目 (`variant`・`model_key`・`build_info`) と ID の形の
    /// 知らない項目にだけ持つ (値を持たないので残る)。
    fixed_only: Id,
}

impl Planted {
    fn forgotten(&self) -> [Id; 4] {
        [
            self.newer,
            self.unreadable,
            self.other_call,
            self.backup_only,
        ]
    }
}

/// 台帳の封筒 (`v` と本体の JSON)。
fn ledger(id: Id, v: u32, body: &serde_json::Value) -> Envelope {
    let mut e = Envelope::new(id, KIND_PROPOSAL, v, Timestamp::from_millis(NOW), "0.6.0");
    e.set_body(body).expect("a body");
    e
}

/// 閉じた根に、掃除できない台帳と区切りの鍵の埋め込みを書き、退避を作る。退避に書いた後、`backup_only` は生きて
/// いる DB から消す (退避にだけ残る)。
fn plant(root: &Path, at: i64) -> Planted {
    let (segment, session, ids) = {
        let seed = Seed::open(root, at, 7);
        let ledgers = seed.segment_ledgers();
        let (_, l) = ledgers
            .iter()
            .find(|(_, b)| {
                serde_json::to_string(&b.output)
                    .expect("json")
                    .contains("汐見坂")
            })
            .expect("the ledger of the later value");
        let segment = l.segment.expect("a segment");
        let session = seed
            .get(KIND_TURN, l.sentences[0].turn)
            .body_as::<evorag_memory::TurnBody>()
            .expect("a turn")
            .session;
        let ids: Vec<Id> = (0..7).map(|_| seed.ids.next_id()).collect();
        (segment, session, ids)
    };
    let p = Planted {
        newer: ids[0],
        unreadable: ids[1],
        other_call: ids[2],
        unrelated: ids[3],
        backup_only: ids[4],
        embedding: ids[5],
        fixed_only: ids[6],
    };
    let seg = segment.to_string();
    raw_put_envelope(
        root,
        &ledger(
            p.newer,
            2,
            &serde_json::json!({
                "call": "segment", "segment": seg, "schema": 2, "status": "complete",
                "model_key": "m", "variant": "v2",
                "output": {"keys": ["汐見坂の家"]},
            }),
        ),
    );
    raw_put_envelope(
        root,
        &ledger(
            p.unreadable,
            1,
            &serde_json::json!({
                "call": "segment", "segment": seg, "schema": 1, "status": "complete",
                "inputs": {"refs": "packed"},
                "novel": {"汐見坂": 1},
            }),
        ),
    );
    raw_put_envelope(
        root,
        &ledger(
            p.fixed_only,
            1,
            &serde_json::json!({
                "call": "segment", "segment": seg, "schema": 1, "status": "complete",
                "variant": "汐見坂", "model_key": "汐見坂-8b", "build_info": "汐見坂 build",
                "sentences": "packed", "topic": seg,
            }),
        ),
    );
    for (id, title) in [
        (p.other_call, "汐見坂の新しい暮らし"),
        (p.unrelated, "京都の暮らし"),
        (p.backup_only, "汐見坂"),
    ] {
        raw_put_envelope(
            root,
            &ledger(
                id,
                1,
                &serde_json::json!({"call": "topic_title", "segment": seg, "title": title}),
            ),
        );
    }
    let mut emb = Envelope::new(
        p.embedding,
        KIND_EMBEDDING,
        1,
        Timestamp::from_millis(NOW),
        "0.5.0",
    );
    emb.set_body(&EmbeddingBody {
        target: p.other_call,
        unit: "segment_key".into(),
        session,
        model_key: "emb".into(),
        dim: 2,
        key: None,
        src_rev: None,
        vk: Some("00".repeat(32)),
    })
    .expect("an embedding");
    raw_put_envelope(root, &emb);
    raw_put_link(root, p.embedding, REL_EMBEDDING_OF, p.other_call);
    {
        let seed = Seed::open(root, at + MIN / 4, 8);
        seed.store.pre_op_backup("test", &[]).expect("a backup");
    }
    raw_remove_record(root, KIND_PROPOSAL, p.backup_only);
    p
}

/// 記録の ID (生きている DB)。
fn ids_in_root(root: &Path, at: i64, kind: &str) -> BTreeSet<Id> {
    let seed = Seed::open(root, at, 11);
    let r = seed.store.read().expect("read");
    let mut out = BTreeSet::new();
    r.for_each(kind, |x| {
        match x {
            Read::Ok(e) => out.insert(e.id),
            Read::Newer { id, .. } | Read::Corrupt { id, .. } => out.insert(id),
        };
        true
    })
    .expect("for each");
    out
}

/// 退避ごとの台帳の ID (退避は写しを読む)。
fn ledger_ids_in_backups(root: &Path) -> Vec<BTreeSet<Id>> {
    let mut all = Vec::new();
    for b in evorag_store::restore::list_backups(root, None) {
        let tmp = TempDir::new("unscrubbable-copy");
        let file = tmp.path().join(evorag_store::DB_FILE);
        std::fs::copy(b.dir.join(evorag_store::DB_FILE), &file).expect("copy the backup");
        let mut out = BTreeSet::new();
        evorag_store::inspect::with_db_view(&file, |v| {
            v.for_each(KIND_PROPOSAL, |x| {
                match x {
                    Read::Ok(e) => out.insert(e.id),
                    Read::Newer { id, .. } | Read::Corrupt { id, .. } => out.insert(id),
                };
                true
            })
            .expect("for each");
        })
        .expect("the backup opens");
        all.push(out);
    }
    all
}

/// 2 つのセッションの会話 (京都 → 汐見坂) を書き、台帳と単位を作る。
async fn seeded_root(root: &Path) -> Id {
    let later = {
        let seed = Seed::open(root, NOW - 90 * MIN, 1);
        seed.probe();
        let a = seed.session("住まい");
        seed.pair(a, "私は京都に住んでいます。", "いい街ですね。");
        seed.clock.advance(20 * MIN);
        let b = seed.session("引っ越し");
        seed.pair(b, "先月、汐見坂に引っ越しました。", "新しい街ですね。")
    };
    let llm = chat(&[
        output(&["京都"], &[unit(1, "residence", "京都")]),
        output(&["汐見坂の家"], &[unit(1, "residence", "汐見坂")]),
    ]);
    let (core, _rx, _) = Core::start(config(root, NOW), Arc::new(llm))
        .await
        .expect("start");
    run_background(&core).await;
    core.shutdown().await;
    later
}

/// 植えた台帳が、生きている DB と退避の両方から消え、関係の無い台帳は残り、`doctor --deep` が何も数えず、単位を
/// 導き直したこと。
fn assert_purged(root: &Path, p: &Planted, at: i64) {
    let live = ids_in_root(root, at, KIND_PROPOSAL);
    for id in p.forgotten() {
        assert!(
            !live.contains(&id),
            "{id} is left in the database: {live:?}"
        );
    }
    assert!(live.contains(&p.unrelated), "the unrelated ledger stays");
    assert!(
        live.contains(&p.fixed_only),
        "a ledger with the value only in fixed fields stays"
    );
    assert!(
        !ids_in_root(root, at, KIND_EMBEDDING).contains(&p.embedding),
        "the segment key embedding of a deleted ledger is deleted"
    );
    let backups = ledger_ids_in_backups(root);
    assert!(!backups.is_empty());
    for b in &backups {
        for id in p.forgotten() {
            assert!(!b.contains(&id), "{id} is left in a backup: {b:?}");
        }
    }
    assert!(
        backups.iter().any(|b| b.contains(&p.unrelated)),
        "the unrelated ledger stays in the backup: {backups:?}"
    );
    assert!(
        backups.iter().any(|b| b.contains(&p.fixed_only)),
        "the ledger with the value only in fixed fields stays in the backup: {backups:?}"
    );
    let clean = scan(root);
    assert!(!clean.found(), "{clean:?}");
    assert_eq!(clean.ledgers, Leftovers::default(), "{clean:?}");
    assert!(!clean.backups.any(), "{clean:?}");
    let seed = Seed::open(root, at, 12);
    assert!(
        seed.store
            .meta(meta::DERIVE_FINGERPRINT)
            .expect("meta")
            .is_some(),
        "the units are derived again"
    );
}

/// 動いているコアで、値 `value` の住まいの単位を忘れる (見本を見てから実行する)。
async fn forget_through_core(
    core: &Core,
    rx: &mut UnboundedReceiver<Event>,
    value: &str,
    redact: bool,
) {
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } = event_of(rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    let target = value_rows(&list, "residence")
        .into_iter()
        .find(|(_, v)| v == value)
        .unwrap_or_else(|| panic!("the value {value} is a unit: {list:?}"))
        .0;
    let options = evorag_types::api::ForgetOptions {
        redact,
        history: false,
        echo: true,
        others: false,
    };
    core.command(Command::PreviewUnitForget {
        target: target.clone(),
        options,
    });
    let Event::UnitForgetPreviewInfo { preview } =
        event_of(rx, |e| matches!(e, Event::UnitForgetPreviewInfo { .. })).await
    else {
        unreachable!()
    };
    core.command(Command::ForgetUnit {
        target,
        options,
        plan: preview.plan.expect("a plan"),
    });
    let ev = event_of(rx, |e| {
        matches!(
            e,
            Event::UnitForgotten { .. } | Event::UnitForgetRejected { .. }
        )
    })
    .await;
    assert!(matches!(ev, Event::UnitForgotten { .. }), "{ev:?}");
}

/// 「汐見坂」を忘れる指示 (伏せ字にしない) を、コアを通さずに書く (当て直しの試験)。
fn write_forget(root: &Path, at: i64, later: Id) {
    let seed = Seed::open(root, at, 9);
    let mut d = DirectiveBody::new(DirectiveOp::Forget);
    d.entity = Some("self".into());
    d.aspect = Some("residence".into());
    d.vks = vec![seed.vk("汐見坂")];
    d.norm = Some(1);
    d.turns = vec![later];
    d.redact = false;
    let (_, ops) = seed.writes().directive(&d).expect("a directive");
    seed.write(ops);
}

/// コアで単位を忘れると、掃除できない台帳 (新しい版の台帳・型として読めない台帳・`call` が `segment` 以外の台帳) の
/// うち、本体の値でありうる文字列 (知らない項目の名前を含む) の語句か部分文字列が忘れた値に当たるものを、同じ依頼で
/// 消し (区切りの鍵の埋め込みも)、退避の写し直しでも退避から消す (生きている DB に無く退避にだけ残る台帳も)。当たらない
/// 台帳は残る。`doctor --deep` は残りを数えない。
///
/// verifies: 04 §7.2 (掃除できない台帳), 03 §7.3 (退避の写しの台帳), 03 §4.2 の規則 6 (新しい版の記録の削除), AC-FR-318-3
#[tokio::test(flavor = "multi_thread")]
async fn a_forget_deletes_unscrubbable_ledgers_that_hold_the_value() {
    show_warnings();
    let dir = TempDir::new("unscrubbable-forget");
    let root = dir.path().to_path_buf();
    seeded_root(&root).await;
    let p = plant(&root, NOW + MIN);
    let (core, mut rx, _) = Core::start(config(&root, NOW + 2 * MIN), Arc::new(chat(&[])))
        .await
        .expect("start again");
    core.hold(true);
    forget_through_core(&core, &mut rx, "汐見坂", false).await;
    run_background(&core).await;
    let pending = core.pending_cleanup_jobs();
    // CI で 1 件残ったことが 2 度あった (08 §6 の v0.5.0 の行。日次の退避の要否の確かめが、写し直しと順序を取らずに
    // 退避を開いていた。M6.1 で直した)。次に落ちたら原因を見分けられるように、様子を載せる。
    let report = core.cleanup_report();
    core.shutdown().await;
    assert_eq!(pending, 0, "the cleanup jobs are done: {report}");
    assert_purged(&root, &p, NOW + 3 * MIN);
}

/// 忘れるの指示があるのに掃除できない台帳が残った根 (忘れるの後に新しい版が書いた台帳・忘れるの途中の強制終了の後に
/// 戻した退避など) を開くと、起動のときの忘れるの当て直しが、忘れた値に当たる掃除できない台帳を消し、退避の写し直しの
/// job を書いて退避からも消す。当たらない台帳は残る。消した台帳の区切りには有効な台帳が残っているので、次に開いても
/// 区切りを呼び直さない (LLM の要求が出ない)。
///
/// verifies: 04 §7.2 (当て直しの一覧の 2、掃除できない台帳), 03 §7.3, 03 §8 (起動の順の忘れるの当て直し), AC-FR-318-2
#[tokio::test(flavor = "multi_thread")]
async fn the_startup_replay_deletes_unscrubbable_ledgers_that_hold_the_value() {
    let dir = TempDir::new("unscrubbable-replay");
    let root = dir.path().to_path_buf();
    let later = seeded_root(&root).await;
    let p = plant(&root, NOW + MIN);
    write_forget(&root, NOW + 2 * MIN, later);
    // 当て直しの前は、`doctor --deep` が植えた台帳 (生きている DB の 3 つと、退避の 4 つ) と、まだ掃除していない
    // 区切りの呼び出しの台帳を残りに数える。
    let before = scan(&root);
    assert_eq!(
        before.ledgers,
        Leftovers {
            left: 3 + 1,
            unknown: 0
        },
        "{before:?}"
    );
    assert!(before.backups.ledgers.left > 4, "{before:?}");
    let (core, _rx, _) = Core::start(config(&root, NOW + 3 * MIN), Arc::new(chat(&[])))
        .await
        .expect("start");
    core.hold(true);
    run_background(&core).await;
    let pending = core.pending_cleanup_jobs();
    core.shutdown().await;
    assert_eq!(pending, 0, "the cleanup jobs are done");
    assert_purged(&root, &p, NOW + 4 * MIN);
    // 開き直しても、有効な台帳の残る区切りは呼び直さない。
    let llm = chat(&[]);
    let (core, _rx, _) = Core::start(config(&root, NOW + 5 * MIN), Arc::new(llm.clone()))
        .await
        .expect("start again");
    run_background(&core).await;
    core.shutdown().await;
    assert!(llm.requests().is_empty(), "{:?}", llm.requests().len());
}

/// 退避ごとの、元の種類が台帳の隔離の記録の数。
fn quarantined_ledgers_in_backups(root: &Path) -> usize {
    #[derive(serde::Deserialize)]
    struct Orig {
        kind: String,
    }
    let mut n = 0;
    for b in evorag_store::restore::list_backups(root, None) {
        let tmp = TempDir::new("unscrubbable-quarantine-copy");
        let file = tmp.path().join(evorag_store::DB_FILE);
        std::fs::copy(b.dir.join(evorag_store::DB_FILE), &file).expect("copy the backup");
        evorag_store::inspect::with_db_view(&file, |v| {
            v.for_each(evorag_store::KIND_QUARANTINE, |x| {
                if let Read::Ok(e) = x
                    && e.body_as::<Orig>().is_ok_and(|o| o.kind == KIND_PROPOSAL)
                {
                    n += 1;
                }
                true
            })
            .expect("for each");
        })
        .expect("the backup opens");
    }
    n
}

/// 生きている DB の、元の種類が台帳の隔離の記録の数。
fn quarantined_ledgers_in_root(root: &Path, at: i64) -> usize {
    #[derive(serde::Deserialize)]
    struct Orig {
        kind: String,
    }
    let seed = Seed::open(root, at, 13);
    let r = seed.store.read().expect("read");
    let mut n = 0;
    r.for_each(evorag_store::KIND_QUARANTINE, |x| {
        if let Read::Ok(e) = x
            && e.body_as::<Orig>().is_ok_and(|o| o.kind == KIND_PROPOSAL)
        {
            n += 1;
        }
        true
    })
    .expect("for each");
    n
}

/// 封筒を読めない台帳 (配置の byte が知らない値の新しい形と、チェックサムが合わない壊れた記録。どちらも忘れる値を
/// 平文で持つ) を、生きている DB と退避の両方に植える。伏せ字にして忘れた後は、DB・`quarantine`・退避のどこにも
/// 残らない (書き手が壊れた台帳を依頼の前に隔離しても、その隔離の記録をコミットの後に消す)。
///
/// verifies: 04 §7.2 (掃除できない台帳の細目の (4)), 03 §8 (記録 1 件の破損), 03 §7.3, AC-FR-318-1
#[tokio::test(flavor = "multi_thread")]
async fn a_forget_deletes_ledgers_whose_envelope_cannot_be_read() {
    let dir = TempDir::new("unscrubbable-envelope");
    let root = dir.path().to_path_buf();
    seeded_root(&root).await;
    let (layout, corrupt) = {
        let seed = Seed::open(&root, NOW + MIN, 7);
        (seed.ids.next_id(), seed.ids.next_id())
    };
    let body = serde_json::json!({"call": "segment", "status": "complete", "output": {"keys": ["汐見坂の家"]}});
    evorag_store::testutil::raw_put_envelope_layout(&root, &ledger(layout, 1, &body), 9);
    raw_put_envelope(&root, &ledger(corrupt, 1, &body));
    evorag_store::testutil::raw_corrupt_record(&root, KIND_PROPOSAL, corrupt);
    {
        let seed = Seed::open(&root, NOW + MIN + MIN / 4, 8);
        seed.store.pre_op_backup("test", &[]).expect("a backup");
    }
    let (core, mut rx, _) = Core::start(config(&root, NOW + 2 * MIN), Arc::new(chat(&[])))
        .await
        .expect("start again");
    core.hold(true);
    forget_through_core(&core, &mut rx, "汐見坂", true).await;
    run_background(&core).await;
    let pending = core.pending_cleanup_jobs();
    core.shutdown().await;
    assert_eq!(pending, 0, "the cleanup jobs are done");
    let live = ids_in_root(&root, NOW + 3 * MIN, KIND_PROPOSAL);
    assert!(
        !live.contains(&layout) && !live.contains(&corrupt),
        "{live:?}"
    );
    assert_eq!(quarantined_ledgers_in_root(&root, NOW + 3 * MIN), 0);
    for b in ledger_ids_in_backups(&root) {
        assert!(!b.contains(&layout) && !b.contains(&corrupt), "{b:?}");
    }
    assert_eq!(quarantined_ledgers_in_backups(&root), 0);
    let clean = scan(&root);
    assert!(!clean.found(), "{clean:?}");

    // 忘れるの後に壊れた台帳が増えた根を開くと、当て直しが消す (書き手が当て直しの依頼の前に隔離しても、その隔離の
    // 記録を消す)。
    let later = {
        let seed = Seed::open(&root, NOW + 4 * MIN, 19);
        seed.ids.next_id()
    };
    raw_put_envelope(&root, &ledger(later, 1, &body));
    evorag_store::testutil::raw_corrupt_record(&root, KIND_PROPOSAL, later);
    let before = scan(&root);
    assert_eq!(before.ledgers.left, 1, "{before:?}");
    let (core, _rx, _) = Core::start(config(&root, NOW + 5 * MIN), Arc::new(chat(&[])))
        .await
        .expect("start after the corruption");
    core.hold(true);
    run_background(&core).await;
    core.shutdown().await;
    assert!(!ids_in_root(&root, NOW + 6 * MIN, KIND_PROPOSAL).contains(&later));
    assert_eq!(quarantined_ledgers_in_root(&root, NOW + 6 * MIN), 0);
    let clean = scan(&root);
    assert!(!clean.found(), "{clean:?}");
}

/// 忘れるの鍵が使えない起動の当て直しは、値の鍵で当てる判定 (生の走査・新しい版の台帳の試しの掃除) を飛ばして、
/// 掃除できない台帳を残し、鍵の要らない、封筒を読めない台帳は消す。
///
/// verifies: 04 §7.2 (掃除できない台帳の細目の (5)), 03 §3.1.1 (`memory.forget_key` が使えないとき)
#[tokio::test(flavor = "multi_thread")]
async fn without_the_forget_key_the_replay_keeps_scannable_ledgers() {
    let dir = TempDir::new("unscrubbable-no-key");
    let root = dir.path().to_path_buf();
    let later = seeded_root(&root).await;
    let p = plant(&root, NOW + MIN);
    let layout = {
        let seed = Seed::open(&root, NOW + MIN + MIN / 2, 17);
        seed.ids.next_id()
    };
    let body = serde_json::json!({"call": "topic_title", "title": "汐見坂"});
    evorag_store::testutil::raw_put_envelope_layout(&root, &ledger(layout, 1, &body), 9);
    write_forget(&root, NOW + 2 * MIN, later);
    raw_set_meta(&root, meta::FORGET_KEY, &"0".repeat(64));
    let (core, _rx, _) = Core::start(config(&root, NOW + 3 * MIN), Arc::new(chat(&[])))
        .await
        .expect("start");
    core.hold(true);
    run_background(&core).await;
    core.shutdown().await;
    let live = ids_in_root(&root, NOW + 4 * MIN, KIND_PROPOSAL);
    for id in [p.newer, p.unreadable, p.other_call, p.unrelated] {
        assert!(live.contains(&id), "{id} is kept without the key: {live:?}");
    }
    assert!(!live.contains(&layout), "{live:?}");
}

/// 巻き戻した根 (台帳に新しい版の記録がある) では台帳を新しく書けないので、忘れるで区切りの唯一の台帳 (新しい版) を
/// 消しても、その区切りを呼び直さない (呼んでも書けずに、呼び出しを繰り返すため)。新しい版の台帳が無くなって開き
/// 直すと、その区切りを 1 回呼び直して台帳を書く。
///
/// verifies: 04 §5.2.1 (新しい版の台帳があるとき), 04 §7.2 (掃除できない台帳の細目の (7)), 03 §4.2 の規則 6
#[tokio::test(flavor = "multi_thread")]
async fn a_rolled_back_root_does_not_call_again_until_newer_ledgers_are_gone() {
    let dir = TempDir::new("unscrubbable-rollback");
    let root = dir.path().to_path_buf();
    seeded_root(&root).await;
    // 汐見坂の区切りの台帳を、新しい版 (`v` = 2) の台帳に書き換える。値を持たない、ほかの新しい版の台帳も置く。
    let (later_ledger, other) = {
        let seed = Seed::open(&root, NOW + MIN, 7);
        let (lid, _) = seed
            .segment_ledgers()
            .into_iter()
            .find(|(_, b)| {
                serde_json::to_string(&b.output)
                    .expect("json")
                    .contains("汐見坂")
            })
            .expect("the ledger of the later value");
        (seed.get(KIND_PROPOSAL, lid), seed.ids.next_id())
    };
    let mut newer = later_ledger.clone();
    newer.v = 2;
    raw_put_envelope(&root, &newer);
    raw_put_envelope(
        &root,
        &ledger(
            other,
            2,
            &serde_json::json!({
                "call": "segment", "segment": "0193a8c2-7f10-7000-8000-000000009999",
                "status": "complete", "variant": "default", "output": {"keys": ["読書の習慣"]},
            }),
        ),
    );
    let llm = chat(&[]);
    let (core, mut rx, _) = Core::start(config(&root, NOW + 2 * MIN), Arc::new(llm.clone()))
        .await
        .expect("start");
    core.hold(true);
    forget_through_core(&core, &mut rx, "汐見坂", false).await;
    run_background(&core).await;
    core.shutdown().await;
    let live = ids_in_root(&root, NOW + 3 * MIN, KIND_PROPOSAL);
    assert!(!live.contains(&newer.id), "the newer ledger is deleted");
    assert!(
        live.contains(&other),
        "the newer ledger without the value stays"
    );
    assert!(
        llm.requests().is_empty(),
        "no segment call while ledgers cannot be written"
    );
    // 開き直しても、新しい版の台帳が残る間は呼ばない。
    let (core, _rx, _) = Core::start(config(&root, NOW + 4 * MIN), Arc::new(llm.clone()))
        .await
        .expect("start again");
    run_background(&core).await;
    core.shutdown().await;
    assert!(
        llm.requests().is_empty(),
        "no segment call in a rolled-back root"
    );
    // `doctor` は、新しい版の台帳の件数を示す (呼び出しを止めている理由)。
    assert_eq!(newer_ledgers_in_report(&root, NOW + 4 * MIN), 1);
    // 新しい版の台帳が無くなれば、消した台帳の区切りを 1 回呼び直す。
    raw_remove_record(&root, KIND_PROPOSAL, other);
    let llm = chat(&[output(&["引っ越し"], &[])]);
    let (core, _rx, _) = Core::start(config(&root, NOW + 5 * MIN), Arc::new(llm.clone()))
        .await
        .expect("start after the newer ledgers are gone");
    run_background(&core).await;
    core.shutdown().await;
    assert_eq!(llm.requests().len(), 1, "the segment is called again once");
    assert_eq!(newer_ledgers_in_report(&root, NOW + 6 * MIN), 0);
    let live = ids_in_root(&root, NOW + 6 * MIN, KIND_PROPOSAL);
    assert_eq!(live.len(), 2, "{live:?}");
}

/// 動いているコアの、元の種類が台帳の隔離の記録の数。
fn quarantined_ledgers_of(core: &Core) -> usize {
    #[derive(serde::Deserialize)]
    struct Orig {
        kind: String,
    }
    core.records(evorag_store::KIND_QUARANTINE)
        .iter()
        .filter(|e| e.body_as::<Orig>().is_ok_and(|o| o.kind == KIND_PROPOSAL))
        .count()
}

/// 起動の後に初めて読んだ壊れた台帳は、書き手が次の書き込みの依頼の直前に隔離する。忘れると知らせた時点で (裏の
/// 処理の当て直しを待たずに)、その隔離の記録も台帳も残らない。依頼の直前に隔離されて依頼の中の削除が空振りする
/// 場合は、evorag-memory の試験 (`v05_forget_replay`) で確かめる (コアの忘れるでは、見本と実行の間に単位の書き込み
/// があり、そこで隔離されるため、忘れるの依頼の直前には起きにくい)。
///
/// verifies: 04 §7.2 (掃除できない台帳の細目の (4)), 03 §8 (記録 1 件の破損), AC-FR-318-1
#[tokio::test(flavor = "multi_thread")]
async fn a_ledger_quarantined_just_before_the_forget_is_deleted_after_the_commit() {
    let dir = TempDir::new("unscrubbable-quarantine-race");
    let root = dir.path().to_path_buf();
    seeded_root(&root).await;
    let corrupt = {
        let seed = Seed::open(&root, NOW + MIN, 7);
        seed.ids.next_id()
    };
    let body = serde_json::json!({"call": "segment", "status": "complete", "output": {"keys": ["汐見坂の家"]}});
    raw_put_envelope(&root, &ledger(corrupt, 1, &body));
    evorag_store::testutil::raw_corrupt_record(&root, KIND_PROPOSAL, corrupt);
    let (core, mut rx, _) = Core::start(config(&root, NOW + 2 * MIN), Arc::new(chat(&[])))
        .await
        .expect("start again");
    core.hold(true);
    assert_eq!(quarantined_ledgers_of(&core), 0, "not quarantined yet");
    forget_through_core(&core, &mut rx, "汐見坂", false).await;
    // 裏の処理 (当て直し) を流す前に確かめる。
    let left = quarantined_ledgers_of(&core);
    let live: Vec<Id> = core.records(KIND_PROPOSAL).iter().map(|e| e.id).collect();
    core.shutdown().await;
    assert_eq!(
        left, 0,
        "the quarantined ledger is deleted after the commit"
    );
    assert!(!live.contains(&corrupt), "{live:?}");
}

/// 読むだけの `doctor` が数えた、新しい版の台帳の数。
fn newer_ledgers_in_report(root: &Path, at: i64) -> usize {
    evorag_store::inspect::with_read(root, |r| {
        evorag_core::root_report::report(r, PromptLanguage::Ja, false, at)
    })
    .expect("not in use")
    .expect("a database")
    .ledgers
    .expect("the ledgers are counted")
    .newer
}
