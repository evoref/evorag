//! `doctor --deep` の記録の整合・導出のし直しの照合・忘れた値の残りの走査 (03 §10.1、AC-FR-207-2)。llama-server は記録の再生で
//! 置き換える (09 §3.3)。会話の文と値は架空のもの。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use evorag_core::deep::{
    DeriveCheck, FingerprintState, ForgetScan, IntegrityCheck, JournalDiff, LayerDiff, Leftovers,
    LinkFaults, LookupFaults, RootCopy, SelectionBasis, Sourceless, derive_check, forget_scan,
    integrity_check,
};
use evorag_core::{Core, CoreConfig, MemoryConfig, PromptLanguage, RootFormat};
use evorag_llm::Generation;
use evorag_llm::replay::ReplayClient;
use evorag_memory::{
    AssistantTurn, KIND_SESSION, KIND_TURN, KIND_UNIT, ModelProbeBody, TurnState, UnitBody,
    UnitLayer, Writes,
};
use evorag_store::testutil::{
    TempDir, raw_corrupt_record, raw_put_envelope, raw_put_link, raw_put_lookup, raw_remove_links,
    raw_remove_lookups, raw_remove_record, raw_set_meta,
};
use evorag_store::{
    Envelope, OpenOptions, Read, Store, WriteOp, WriteRequest, Writer, WriterHandle, meta,
};
use evorag_types::api::{Command, Event, UnitAspect, UnitRef, UnitRow};
use evorag_types::{Clock, Id, IdGen, ManualClock, Timestamp, UuidV7Gen};
use tokio::sync::mpsc::UnboundedReceiver;

const NOW: i64 = 1_795_000_000_000;
const MIN: i64 = 60_000;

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

/// コアを起動する前・止めた後に、v0.5 の根へ直に書く口。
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

    /// 往復 1 つ (発話と完了した応答)。1 秒ずつ時計を進める。発話のターンの ID を返す。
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

    /// 読める単位 (ID の順)。
    fn units(&self) -> Vec<(Envelope, UnitBody)> {
        let mut found = Vec::new();
        self.store
            .read()
            .expect("read")
            .for_each(KIND_UNIT, |x| {
                if let Read::Ok(e) = x
                    && let Ok(b) = e.body_as::<UnitBody>()
                {
                    found.push((e, b));
                }
                true
            })
            .expect("units");
        found
    }

    fn write_units(&self, ops: Vec<WriteOp>) {
        self.handle
            .submit_wait(evorag_memory::units_request(ops))
            .expect("write the units");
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
        root_format: RootFormat::V05,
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

/// データ根のすべてのファイルの (相対パス → (中身, 更新時刻))。
fn files(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)> {
    fn walk(
        base: &Path,
        dir: &Path,
        out: &mut BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)>,
    ) {
        for e in std::fs::read_dir(dir).expect("read the folder") {
            let e = e.expect("an entry");
            let p = e.path();
            let m = e.metadata().expect("metadata");
            if m.is_dir() {
                walk(base, &p, out);
            } else {
                let rel = p.strip_prefix(base).expect("inside").to_path_buf();
                let bytes = std::fs::read(&p).expect("read a file");
                out.insert(rel, (bytes, m.modified().expect("a modification time")));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// 写しを作って照合する (写しは落とすと消える)。
fn check(root: &Path) -> DeriveCheck {
    let copy = RootCopy::open(root).expect("a copy");
    assert_eq!(copy.prompt_language(), Some(PromptLanguage::Ja));
    derive_check(copy.store(), PromptLanguage::Ja, false).expect("checked")
}

/// 写しの一時のフォルダを数える試験を、同じプロセスの中で 1 つずつ動かす (並んだ試験の写しを数えないため)。
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// この試験のプロセスが残した写しの一時のフォルダ。
fn leftover_copies() -> Vec<PathBuf> {
    let prefix = format!("evorag-deep-{}-", std::process::id());
    std::fs::read_dir(std::env::temp_dir())
        .expect("the temporary folder")
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .map(|e| e.path())
        .collect()
}

/// 導き終えた根では食い違いが無く、指紋が合い、記録した選択で導き直す。保存した単位の本体を 1 件書き換えると
/// world の層の「中身が違う」が 1 件、消すと「足りない」が 1 件になる (指紋は合ったまま)。記録に選択が無ければ、
/// 役割の記録のモデルで導き直したことを示す。データ根のファイルは中身も更新時刻も変わらず、写しは残らない。
///
/// verifies: 03 §10.1 (導出のし直しの照合), AC-FR-207-2 (書き込みをしない・単位を 1 件書き換えた根で導出の食い違いを示す)
#[tokio::test(flavor = "multi_thread")]
async fn the_derive_check_finds_changed_and_missing_units_without_writing() {
    let _serial = SERIAL.lock().await;
    let dir = TempDir::new("doctor-deep");
    let root = dir.path().to_path_buf();
    {
        let seed = Seed::open(&root, NOW - 90 * MIN, 1);
        seed.probe();
        let a = seed.session("住まい");
        seed.pair(a, "私は京都に住んでいます。", "いい街ですね。");
        seed.clock.advance(20 * MIN);
        let b = seed.session("引っ越し");
        seed.pair(b, "先月、汐見坂に引っ越しました。", "新しい街ですね。");
    }
    let llm = chat(&[
        output(&["京都"], &[unit(1, "residence", "京都")]),
        output(&["引っ越し"], &[unit(1, "residence", "汐見坂")]),
    ]);
    let (core, _rx, _) = Core::start(config(&root, NOW), Arc::new(llm))
        .await
        .expect("start");
    core.hold(false);
    core.settle().await;
    core.settle_background().await;
    core.shutdown().await;

    // (a) 導き終えた根。
    let before = files(&root);
    let clean = check(&root);
    assert_eq!(files(&root), before, "the data root must not change");
    assert!(leftover_copies().is_empty(), "{:?}", leftover_copies());
    assert!(!clean.mismatched(), "{clean:?}");
    assert_eq!(clean.fingerprint, FingerprintState::Matches);
    assert_eq!(clean.selection, SelectionBasis::Recorded);
    assert!(!clean.selection_changed);
    assert_eq!(clean.derived, 2, "{clean:?}");
    assert_eq!(clean.stored, 2, "{clean:?}");
    // 2 回目も同じ結果で、データ根は変わらない。
    assert_eq!(check(&root), clean);
    assert_eq!(files(&root), before, "the data root must not change");

    // (b) 保存した単位の本体を 1 件書き換える (架空の値)。
    let target = {
        let seed = Seed::open(&root, NOW + MIN, 5);
        let (e, mut body) = seed
            .units()
            .into_iter()
            .find(|(_, b)| b.layer == UnitLayer::World)
            .expect("a world unit");
        body.value = "架空町".into();
        let ops =
            evorag_memory::unit_ops(e.id, seed.clock.now(), &body, Some(&e)).expect("the unit ops");
        seed.write_units(ops);
        e.id
    };
    let before = files(&root);
    let changed = check(&root);
    assert_eq!(files(&root), before, "the data root must not change");
    assert!(changed.mismatched());
    assert_eq!(
        changed.world,
        LayerDiff {
            missing: 0,
            extra: 0,
            differ: 1
        },
        "{changed:?}"
    );
    assert_eq!(changed.episode, LayerDiff::default());
    assert_eq!(changed.fingerprint, FingerprintState::Matches);

    // (c) その単位を消す。
    {
        let seed = Seed::open(&root, NOW + 2 * MIN, 6);
        let (e, _) = seed
            .units()
            .into_iter()
            .find(|(e, _)| e.id == target)
            .expect("the changed unit");
        seed.write_units(evorag_memory::unit_delete_ops(&e));
    }
    let before = files(&root);
    let missing = check(&root);
    assert_eq!(files(&root), before, "the data root must not change");
    assert_eq!(
        missing.world,
        LayerDiff {
            missing: 1,
            extra: 0,
            differ: 0
        },
        "{missing:?}"
    );
    assert_eq!(missing.stored, 1);

    // (d) 選択を書く前の形の記録 (`selection` が無い) は、役割の記録のモデルで導き直す。
    let raw = {
        let seed = Seed::open(&root, NOW + 3 * MIN, 7);
        seed.store
            .meta(meta::DERIVE_FINGERPRINT)
            .expect("meta")
            .expect("a record")
    };
    let mut record: serde_json::Value = serde_json::from_str(&raw).expect("json");
    assert!(record.get("selection").is_some(), "{raw}");
    record
        .as_object_mut()
        .expect("an object")
        .remove("selection");
    raw_set_meta(&root, meta::DERIVE_FINGERPRINT, &record.to_string());
    let older = check(&root);
    assert_eq!(older.selection, SelectionBasis::NoSelection);
    assert!(!older.selection_changed);
    assert!(leftover_copies().is_empty(), "{:?}", leftover_copies());

    // (e) `evorag rebuild` は導出の指紋を消す (次の起動で全件を導き直す。照合の案内の「単位が違う」の直し方)。
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW + 4 * MIN)));
    evorag_core::rebuild::run(evorag_core::rebuild::RebuildOptions {
        root_format: evorag_core::RootFormat::V05,
        data_root: root.clone(),
        evorag_version: "0.5.0".into(),
        config_file: None,
        index_only: false,
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock, 13)),
    })
    .await
    .expect("rebuild");
    assert_eq!(check(&root).fingerprint, FingerprintState::Missing);
}

/// データ根のファイルが `before` と同じか (違えば、違うパスだけを示す。中身は出さない)。
fn assert_same(root: &Path, before: &BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)>) {
    let now = files(root);
    let changed: Vec<&PathBuf> = now
        .keys()
        .chain(before.keys())
        .filter(|p| now.get(*p) != before.get(*p))
        .collect();
    assert!(
        changed.is_empty(),
        "the data root must not change: {changed:?}"
    );
}

/// 写しを作って、忘れた値の残りを走査する (写しは落とすと消える)。
fn scan(root: &Path) -> ForgetScan {
    let copy = RootCopy::open(root).expect("a copy");
    forget_scan(&copy, None, PromptLanguage::Ja).expect("scanned")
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

/// 退避の一覧 (データ根の `backups/` の下の、DB を持つフォルダ)。
fn backup_dirs(root: &Path) -> Vec<PathBuf> {
    evorag_store::restore::list_backups(root, None)
        .into_iter()
        .map(|b| b.dir)
        .collect()
}

/// フォルダを丸ごと写す。
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create the copy");
    for e in std::fs::read_dir(from).expect("read the folder") {
        let e = e.expect("an entry");
        let target = to.join(e.file_name());
        if e.file_type().expect("a file type").is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            std::fs::copy(e.path(), &target).expect("copy a file");
        }
    }
}

/// コアで単位を伏せ字ありで忘れた後は、データ根のどの置き場所にも残りが無い。伏せ字の前の本文をターンに書き戻すと
/// (1) に 1 件数え、忘れる前に作った退避 (伏せ字の前の本文と台帳を持つ) は (7) に数える。データ根のファイルは中身も
/// 更新時刻も変わらない。
///
/// verifies: 03 §10.1 (忘れた値の残りの走査), AC-FR-207-2 (書き込みをしない)
#[tokio::test(flavor = "multi_thread")]
async fn the_forget_scan_finds_leftovers_without_writing() {
    let _serial = SERIAL.lock().await;
    let dir = TempDir::new("doctor-deep-forget");
    let root = dir.path().to_path_buf();
    let later = {
        let seed = Seed::open(&root, NOW - 90 * MIN, 1);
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
    let (core, rx, _) = Core::start(config(&root, NOW), Arc::new(llm.clone()))
        .await
        .expect("start");
    core.hold(false);
    core.settle().await;
    core.settle_background().await;
    core.shutdown().await;
    drop(rx);

    // 忘れる前は、忘れるの指示が無いので何も調べない。
    let before = files(&root);
    assert_eq!(scan(&root).forgets, 0);
    assert_same(&root, &before);

    // 忘れる前の退避 (伏せ字の前の本文と、値を持つ台帳を持つ)。写し直しに備えて、データ根の外にも写しておく。
    let saved = dir.path().join("saved-backup");
    let made = {
        let seed = Seed::open(&root, NOW + MIN, 3);
        seed.store.pre_op_backup("test", &[]).expect("a backup")
    };
    copy_dir(&made, &saved);
    let kept = backup_dirs(&root).len();
    assert!(kept >= 1, "a backup before the forget");

    // コアで忘れる (伏せ字あり)。
    let (core, mut rx2, _) = Core::start(config(&root, NOW + 2 * MIN), Arc::new(llm))
        .await
        .expect("start again");
    core.hold(false);
    core.settle().await;
    core.settle_background().await;
    core.hold(true);
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } =
        event_of(&mut rx2, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    let target = value_rows(&list, "residence")
        .into_iter()
        .find(|(_, v)| v == "汐見坂")
        .expect("the later value")
        .0;
    let options = evorag_types::api::ForgetOptions {
        redact: true,
        history: false,
        echo: true,
        others: false,
    };
    core.command(Command::PreviewUnitForget {
        target: target.clone(),
        options,
    });
    let Event::UnitForgetPreviewInfo { preview } = event_of(&mut rx2, |e| {
        matches!(e, Event::UnitForgetPreviewInfo { .. })
    })
    .await
    else {
        unreachable!()
    };
    core.command(Command::ForgetUnit {
        target,
        options,
        plan: preview.plan.expect("a plan"),
    });
    let ev = event_of(&mut rx2, |e| {
        matches!(
            e,
            Event::UnitForgotten { .. } | Event::UnitForgetRejected { .. }
        )
    })
    .await;
    assert!(matches!(ev, Event::UnitForgotten { .. }), "{ev:?}");
    core.hold(false);
    core.settle().await;
    core.settle_background().await;
    core.shutdown().await;

    // (a) 忘れた後は、データ根の置き場所に残りが無い。
    let before = files(&root);
    let clean = scan(&root);
    assert_same(&root, &before);
    assert_eq!(clean.forgets, 1);
    assert!(!clean.in_root(), "{clean:?}");
    assert!(!clean.found(), "{clean:?}");
    // 忘れるの退避の写し直しが、忘れる前の退避からも本文と台帳の値を除いている (03 §7.3)。
    assert_eq!(clean.backups.checked, kept, "{clean:?}");
    assert!(!clean.backups.any(), "{clean:?}");
    assert!(leftover_copies().is_empty(), "{:?}", leftover_copies());

    // (b) 伏せ字の前の本文をターンに書き戻す (忘れるを通さずに)。
    {
        let seed = Seed::open(&root, NOW + 10 * MIN, 9);
        let mut e = seed.get(KIND_TURN, later);
        let mut body: serde_json::Value = e.body_as().expect("a body");
        body["text"] = "先月、汐見坂に引っ越しました。".into();
        e.set_body(&body).expect("set the body");
        seed.write(vec![WriteOp::Put(e)]);
    }
    let before = files(&root);
    let planted = scan(&root);
    assert_same(&root, &before);
    assert_eq!(
        planted.turns,
        Leftovers {
            left: 1,
            unknown: 0
        },
        "{planted:?}"
    );
    assert_eq!(planted.journal, Leftovers::default(), "{planted:?}");
    assert!(planted.in_root());

    // (c) 写し直す前の退避 (忘れる前に写しておいたもの) を退避の置き場所に戻すと、(7) に本文と台帳を数える。
    copy_dir(
        &saved,
        &root
            .join("backups")
            .join("pre-op")
            .join("20261118T000000000Z-test-vcurrent"),
    );
    let before = files(&root);
    let stale = scan(&root);
    assert_same(&root, &before);
    assert_eq!(stale.backups.checked, kept + 1, "{stale:?}");
    assert_eq!(stale.backups.unopened, 0, "{stale:?}");
    assert_eq!(
        stale.backups.turns,
        Leftovers {
            left: 1,
            unknown: 0
        },
        "{stale:?}"
    );
    assert!(stale.backups.ledgers.left >= 1, "{stale:?}");
    assert!(leftover_copies().is_empty(), "{:?}", leftover_copies());
}

/// ジャーナルのファイルごとの行 (改行を含む)。
fn journal_lines(root: &Path) -> BTreeMap<PathBuf, Vec<Vec<u8>>> {
    let mut out = BTreeMap::new();
    for e in std::fs::read_dir(root.join("journal")).expect("the journal folder") {
        let p = e.expect("an entry").path();
        let bytes = std::fs::read(&p).expect("a journal file");
        out.insert(
            p,
            bytes
                .split_inclusive(|&b| b == b'\n')
                .map(<[u8]>::to_vec)
                .collect(),
        );
    }
    out
}

/// コアで単位を伏せ字ありで忘れた根に、忘れる前の台帳 (忘れた値の要素を持つ) を書き戻すと (3) に、忘れるの書き直しで
/// ジャーナルから除いた伏せ字の前の行を書き戻すと (2) に、それぞれ件数を数え、ほかの置き場所は 0 のまま。データ根の
/// ファイルは中身も更新時刻も変わらない。
///
/// verifies: AC-FR-207-2 (台帳に忘れた値の要素を残した根・伏せ字の前のジャーナルの行を残した根で残りを置き場所ごとの
/// 件数で示す、書き込みをしない), 03 §10.1 (忘れた値の残りの走査の (2)・(3))
#[tokio::test(flavor = "multi_thread")]
async fn the_forget_scan_counts_a_ledger_element_and_a_journal_line_left_behind() {
    let _serial = SERIAL.lock().await;
    let dir = TempDir::new("doctor-deep-forget-planted");
    let root = dir.path().to_path_buf();
    let later = {
        let seed = Seed::open(&root, NOW - 90 * MIN, 1);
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
    let (core, mut rx, _) = Core::start(config(&root, NOW), Arc::new(llm))
        .await
        .expect("start");
    core.hold(false);
    core.settle().await;
    core.settle_background().await;
    core.hold(true);
    // 忘れる前の台帳とジャーナル。
    let ledgers_before = ledger_envelopes_of(&core);
    let journal_before = journal_lines(&root);
    core.command(Command::ShowUnits);
    let Event::UnitsInfo { list } =
        event_of(&mut rx, |e| matches!(e, Event::UnitsInfo { .. })).await
    else {
        unreachable!()
    };
    let target = value_rows(&list, "residence")
        .into_iter()
        .find(|(_, v)| v == "汐見坂")
        .expect("the later value")
        .0;
    let options = evorag_types::api::ForgetOptions {
        redact: true,
        history: false,
        echo: true,
        others: false,
    };
    core.command(Command::PreviewUnitForget {
        target: target.clone(),
        options,
    });
    let Event::UnitForgetPreviewInfo { preview } = event_of(&mut rx, |e| {
        matches!(e, Event::UnitForgetPreviewInfo { .. })
    })
    .await
    else {
        unreachable!()
    };
    core.command(Command::ForgetUnit {
        target,
        options,
        plan: preview.plan.expect("a plan"),
    });
    let ev = event_of(&mut rx, |e| {
        matches!(
            e,
            Event::UnitForgotten { .. } | Event::UnitForgetRejected { .. }
        )
    })
    .await;
    assert!(matches!(ev, Event::UnitForgotten { .. }), "{ev:?}");
    core.hold(false);
    core.settle().await;
    core.settle_background().await;
    core.shutdown().await;
    let clean = scan(&root);
    assert!(!clean.found(), "{clean:?}");

    // (3) 忘れる前の台帳 (汐見坂の要素を持つ) を、同じ ID で書き戻す。
    let scrubbed = ledger_envelopes(&root);
    let old = ledgers_before
        .iter()
        .find(|e| {
            scrubbed
                .iter()
                .any(|s| s.id == e.id && s.body_cbor() != e.body_cbor())
        })
        .expect("the scrubbed ledger")
        .clone();
    raw_put_envelope(&root, &old);
    let before = files(&root);
    let planted = scan(&root);
    assert_same(&root, &before);
    assert_eq!(
        planted.ledgers,
        Leftovers {
            left: 1,
            unknown: 0
        },
        "{planted:?}"
    );
    assert_eq!(planted.turns, Leftovers::default(), "{planted:?}");
    assert_eq!(planted.journal, Leftovers::default(), "{planted:?}");

    // (2) 忘れるの書き直しでジャーナルから除いた行 (伏せ字の前の発話の `put`) を、ジャーナルの末尾に書き戻す。
    let journal_after = journal_lines(&root);
    let removed: Vec<Vec<u8>> = journal_before
        .values()
        .flatten()
        .filter(|l| !journal_after.values().flatten().any(|x| x == *l))
        .cloned()
        .collect();
    assert!(!removed.is_empty(), "the forget rewrote the journal");
    let id = later.to_string();
    assert!(
        removed
            .iter()
            .all(|l| String::from_utf8_lossy(l).contains(&id)),
        "only lines of the redacted turn are removed"
    );
    let last = journal_after.keys().max().expect("a journal file").clone();
    let mut bytes = std::fs::read(&last).expect("the journal");
    for l in &removed {
        bytes.extend_from_slice(l);
    }
    std::fs::write(&last, bytes).expect("write the journal");
    let before = files(&root);
    let planted = scan(&root);
    assert_same(&root, &before);
    assert_eq!(
        planted.journal,
        Leftovers {
            left: removed.len(),
            unknown: 0
        },
        "{planted:?}"
    );
    assert_eq!(planted.ledgers.left, 1, "{planted:?}");
    assert!(planted.in_root());
    assert!(leftover_copies().is_empty(), "{:?}", leftover_copies());
}

/// 動いているコアの台帳 (ID の順)。
fn ledger_envelopes_of(core: &Core) -> Vec<Envelope> {
    let mut found = core.records(evorag_memory::KIND_PROPOSAL);
    found.sort_by_key(|e| e.id);
    found
}

/// 写しを作って、記録の整合を調べる (写しは落とすと消える)。
fn integrity(root: &Path) -> IntegrityCheck {
    let copy = RootCopy::open(root).expect("a copy");
    integrity_check(&copy).expect("checked")
}

/// 導き終えた根では記録の整合に食い違いが無い。壊れた記録・参照先の無い関係・失った関係・記録の無い副索引の項目・失った副索引・
/// 出典のターンの無いチャンク・ジャーナルにあって DB に無い記録・ジャーナルより小さい改訂の番号のターンを 1 つずつ
/// 植えると、それぞれの項目に 1 件ずつ数え、ほかの項目は増えない。データ根のファイルは中身も更新時刻も変わらず、
/// 写しは残らない。
///
/// verifies: 03 §10.1 (記録の整合), AC-FR-207-2 (書き込みをしない)
#[tokio::test(flavor = "multi_thread")]
async fn the_integrity_check_counts_planted_problems_without_writing() {
    let _serial = SERIAL.lock().await;
    let dir = TempDir::new("doctor-deep-integrity");
    let root = dir.path().to_path_buf();
    let (session, user, setting) = {
        let seed = Seed::open(&root, NOW - 90 * MIN, 1);
        seed.probe();
        let a = seed.session("住まい");
        let u = seed.pair(a, "私は京都に住んでいます。", "いい街ですね。");
        // ジャーナルに書く種類で、関係も副索引も持たない記録 (設定) を 1 件。
        let settings =
            evorag_memory::load_settings(&seed.store.read().expect("read")).expect("settings");
        let ops = seed
            .writes()
            .set_setting(&settings, "style", "auto")
            .expect("a setting");
        let WriteOp::Put(e) = &ops[0] else {
            panic!("a put of the setting");
        };
        let id = e.id;
        seed.write(ops);
        (a, u, id)
    };
    let llm = chat(&[output(&["京都"], &[unit(1, "residence", "京都")])]);
    let (core, _rx, _) = Core::start(config(&root, NOW), Arc::new(llm))
        .await
        .expect("start");
    core.hold(false);
    core.settle().await;
    core.settle_background().await;
    core.shutdown().await;

    // (a) 導き終えた根。
    let before = files(&root);
    let clean = integrity(&root);
    assert_same(&root, &before);
    assert!(leftover_copies().is_empty(), "{:?}", leftover_copies());
    assert!(!clean.found(), "{clean:?}");
    assert_eq!(clean.journal, Some(JournalDiff::default()), "{clean:?}");
    // 調べた根は、区切り・台帳・単位を持つ (導き終えている)。
    assert_eq!(check(&root).stored, 1);

    // (b) 植える。まず書き手を通して、ターンの改訂の番号を 1 に上げた行をジャーナルと DB に書き、DB だけを元の記録
    // (番号 0) に戻す (DB の番号がジャーナルの行より小さい)。
    let (probe, ghost, ts) = {
        let seed = Seed::open(&root, NOW + MIN, 5);
        let original = seed.get(KIND_TURN, user);
        let mut raised = original.clone();
        let mut body: serde_json::Value = raised.body_as().expect("a body");
        body[evorag_memory::TURN_REV_FIELD] = 1.into();
        raised.set_body(&body).expect("set the body");
        seed.write(vec![WriteOp::Put(raised)]);
        let mut probe = None;
        seed.store
            .read()
            .expect("read")
            .for_each(evorag_memory::KIND_MODEL_PROBE, |x| {
                if let Read::Ok(e) = x {
                    probe = Some(e.id);
                }
                true
            })
            .expect("probes");
        drop(seed);
        raw_put_envelope(&root, &original);
        (
            probe.expect("a probe"),
            seed_id(NOW + 2 * MIN),
            Timestamp::from_millis(NOW + 2 * MIN),
        )
    };
    // 壊れた記録 (派生で、関係も副索引も持たない点検の結果)。
    raw_corrupt_record(&root, evorag_memory::KIND_MODEL_PROBE, probe);
    // 参照先の無い関係 (ターンから、どの記録でもない ID へ)。
    raw_put_link(&root, user, evorag_memory::REL_REPLY_TO, ghost);
    // 記録の無い単位を指す副索引の項目 (架空の値)。
    raw_put_lookup(
        &root,
        KIND_UNIT,
        evorag_memory::LOOKUP_UNIT_EA,
        "架空",
        ghost,
    );
    // 失った関係 (発話のターンからセッションへ。順向きと逆向きの行)。
    assert_eq!(
        raw_remove_links(&root, user, evorag_memory::REL_IN_SESSION),
        2
    );
    // 失った副索引 (セッションの更新時刻)。
    let lost = raw_remove_lookups(&root, KIND_SESSION);
    assert_eq!(lost, 1);
    // 出典のターンの無いチャンク (ターンだけを消して、チャンクを残した形)。
    let mut chunk = Envelope::new(
        seed_id(NOW + 3 * MIN),
        evorag_memory::KIND_CHUNK,
        1,
        ts,
        "0.5.0",
    );
    chunk
        .set_body(&evorag_memory::ChunkBody {
            turn: ghost,
            session,
            start: 0,
            end: 1,
            rules: 1,
            src_rev: None,
        })
        .expect("a chunk body");
    raw_put_envelope(&root, &chunk);
    // ジャーナルにあって DB に無い記録 (削除の行を書かずに消した設定)。
    raw_remove_record(&root, evorag_memory::KIND_SETTING, setting);

    let before = files(&root);
    let planted = integrity(&root);
    assert_same(&root, &before);
    assert!(leftover_copies().is_empty(), "{:?}", leftover_copies());
    assert!(planted.found());
    let s = &planted.store;
    assert_eq!(
        s.records.corrupt,
        BTreeMap::from([(evorag_memory::KIND_MODEL_PROBE.to_owned(), 1)]),
        "{planted:?}"
    );
    assert!(s.records.unreadable.is_empty(), "{planted:?}");
    assert_eq!(s.records.bad_keys, 0);
    assert_eq!(
        s.links,
        LinkFaults {
            dangling: 1,
            missing: 1,
            ..LinkFaults::default()
        },
        "{planted:?}"
    );
    assert_eq!(
        s.lookups,
        LookupFaults {
            stale: 1,
            missing: 1,
            extra: 0
        },
        "{planted:?}"
    );
    assert_eq!(s.orphan_blobs, 0);
    assert_eq!(
        planted.journal,
        Some(JournalDiff {
            missing: BTreeMap::from([(evorag_memory::KIND_SETTING.to_owned(), 1)]),
            inverted: 1,
            bad_lines: 0,
            incomplete_groups: 0,
        }),
        "{planted:?}"
    );
    assert_eq!(
        planted.sourceless,
        Sourceless {
            chunks: 1,
            ..Sourceless::default()
        },
        "{planted:?}"
    );
    // 2 回目も同じ結果で、データ根は変わらない。
    assert_eq!(integrity(&root), planted);
    assert_same(&root, &before);
}

/// 試験で植える記録の ID (時刻 `at` の UUID v7)。
fn seed_id(at: i64) -> Id {
    UuidV7Gen::with_seed(Arc::new(ManualClock::new(Timestamp::from_millis(at))), 77).next_id()
}

/// 読むだけで開いた根の報告 (ふつうの `doctor` と同じ求め方、03 §10)。
fn plain_report(root: &Path, at: i64) -> evorag_core::root_report::RootReport {
    evorag_store::inspect::with_read(root, |r| {
        evorag_core::root_report::report(r, PromptLanguage::Ja, false, at)
    })
    .expect("not in use")
    .expect("a database")
}

/// 区切りの呼び出しの台帳 (ID の順)。
fn ledger_envelopes(root: &Path) -> Vec<Envelope> {
    let seed = Seed::open(root, NOW + 10 * MIN, 21);
    let mut found = Vec::new();
    seed.store
        .read()
        .expect("read")
        .for_each(evorag_memory::KIND_PROPOSAL, |x| {
            if let Read::Ok(e) = x {
                found.push(e);
            }
            true
        })
        .expect("ledgers");
    found
}

/// ふつうの `doctor` の台帳と区切りの数と導出の指紋 (03 §10): 導き終えた根では、今の選択の台帳が区切りの数だけあり、
/// 段はすべて「今」、残りの区切りは 0、指紋は合う。`rebuild --ledgers` の呼び直しの job を頼むと、残りはその区切りの
/// 数になる (呼び直すかの判定には当たらない)。`partial` の写し・規則の版の違う写し・`failed` の写しを植えると、その数と
/// 呼び直すかの判定に当たる区切りが増え、指紋は合わなくなる。データ根のファイルは変わらない。
///
/// verifies: 03 §10 (`evorag doctor` の v0.5 の項目: 台帳の数・段ごとの区切りの数・残っている区切りの数・導出の指紋・数えた理由の件数), 04 §5.3 (数えた理由を `doctor` が報告する)
#[tokio::test(flavor = "multi_thread")]
async fn the_plain_doctor_counts_ledgers_stages_and_remaining_segments() {
    use evorag_core::root_report::{SelectionCount, StageCounts};
    let _serial = SERIAL.lock().await;
    let dir = TempDir::new("doctor-plain");
    let root = dir.path().to_path_buf();
    {
        let seed = Seed::open(&root, NOW - 90 * MIN, 1);
        seed.probe();
        let a = seed.session("住まい");
        seed.pair(a, "私は京都に住んでいます。", "いい街ですね。");
        seed.clock.advance(20 * MIN);
        let b = seed.session("引っ越し");
        seed.pair(b, "先月、汐見坂に引っ越しました。", "新しい街ですね。");
    }
    let llm = chat(&[
        output(&["京都"], &[unit(1, "residence", "京都")]),
        output(&["引っ越し"], &[unit(1, "residence", "汐見坂")]),
    ]);
    let (core, _rx, _) = Core::start(config(&root, NOW), Arc::new(llm))
        .await
        .expect("start");
    core.hold(false);
    core.settle().await;
    core.settle_background().await;
    core.shutdown().await;

    // (a) 導き終えた根。
    let before = files(&root);
    let clean = plain_report(&root, NOW);
    assert_same(&root, &before);
    let d = clean.derive.expect("the derive record");
    assert_eq!(d.fingerprint, FingerprintState::Matches);
    assert_eq!(d.basis, SelectionBasis::Recorded);
    assert!(!d.selection_changed);
    // 最後の導出で数えた理由の件数 (04 §5.3): 記録から読み、名前と数だけを持つ。京都と汐見坂を足し、汐見坂への
    // 引っ越しで京都を置き換える (置き換えた京都も単位として残る)。
    let counts = d.counts.as_ref().expect("the counted reasons");
    assert_eq!(counts.units, 2, "{counts:?}");
    assert_eq!(counts.fold.get("added"), Some(&2), "{counts:?}");
    assert_eq!(counts.fold.get("replaced"), Some(&1), "{counts:?}");
    assert_eq!(counts.mismatched, 0, "{counts:?}");
    let l = clean.ledgers.expect("the ledgers");
    assert_eq!(
        l.by_selection,
        [SelectionCount {
            variant: evorag_memory::b2::VARIANT.into(),
            file_name: Some("chat.gguf".into()),
            model_key: chat_key(),
            fallback: false,
            count: 2,
        }]
    );
    assert_eq!((l.total, l.invalid, l.partial, l.failed), (2, 0, 0, 0));
    assert_eq!(l.segments, 2);
    assert_eq!(
        l.stages,
        StageCounts {
            current: 2,
            ..StageCounts::default()
        }
    );
    assert_eq!(l.closed_without_ledger, 0);
    assert_eq!((l.remaining, l.needs_call), (0, 0));
    assert_eq!(
        clean.imported_privates,
        Some(evorag_core::root_report::ImportedPrivates::NotImported)
    );

    // (b) `evorag rebuild --ledgers` の呼び直しの job。
    {
        use evorag_core::rebuild::{LedgerRedo, LedgersOptions};
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW + MIN)));
        let redo = LedgerRedo::open(LedgersOptions {
            data_root: root.clone(),
            root_format: RootFormat::V05,
            evorag_version: "0.5.0".into(),
            config_file: None,
            memory_configured: false,
            ids: Arc::new(UuidV7Gen::with_seed(clock.clone(), 31)),
            clock,
        })
        .expect("open for rebuild --ledgers");
        assert_eq!(redo.write().expect("the redo job").segments, 2);
    }
    let l = plain_report(&root, NOW + MIN).ledgers.expect("the ledgers");
    assert_eq!((l.remaining, l.needs_call), (2, 0));
    assert_eq!(l.stages.current, 2);

    // (c) 台帳の写しを植える: 1 つ目の区切りの `partial` (新しい ID)、2 つ目の区切りの規則の版の違うもの・`failed`。
    let ledgers = ledger_envelopes(&root);
    assert_eq!(ledgers.len(), 2);
    let plant = |e: &Envelope, at: i64, patch: &dyn Fn(&mut evorag_memory::LedgerBody)| {
        let mut body: evorag_memory::LedgerBody = e.body_as().expect("a ledger body");
        patch(&mut body);
        let mut copy = e.clone();
        copy.id = seed_id(at);
        copy.set_body(&body).expect("a body");
        raw_put_envelope(&root, &copy);
    };
    plant(&ledgers[0], NOW + 2 * MIN, &|b| b.status = "partial".into());
    plant(&ledgers[1], NOW + 3 * MIN, &|b| b.inputs.prefilter = 0);
    plant(&ledgers[1], NOW + 4 * MIN, &|b| b.status = "failed".into());
    let before = files(&root);
    let planted = plain_report(&root, NOW + 5 * MIN);
    assert_same(&root, &before);
    let l = planted.ledgers.clone().expect("the ledgers");
    assert_eq!(
        (l.total, l.invalid, l.partial, l.failed),
        (5, 1, 1, 1),
        "{l:?}"
    );
    assert_eq!(l.by_selection.len(), 1, "{l:?}");
    assert_eq!(l.stages.current, 2, "{l:?}");
    // `partial` の区切りは呼び直すかの判定に当たり、呼び直しの job の区切りと重ねて数えない。
    assert_eq!((l.remaining, l.needs_call), (2, 1), "{l:?}");
    assert_eq!(
        planted
            .derive
            .as_ref()
            .expect("the derive record")
            .fingerprint,
        FingerprintState::Differs
    );
    // 2 回目も同じ。
    assert_eq!(plain_report(&root, NOW + 5 * MIN), planted);
}
