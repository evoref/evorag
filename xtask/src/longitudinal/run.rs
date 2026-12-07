//! 生成した会話をコアの命令で流す (09 §5.4 の「流し方」、13 §11.1)。
//!
//! 作りの細目 (M6.8、09 §5.4 に書いた):
//! - 構成ごとに新しいデータ根を作り、起動の前に、応答のモデルの点検の結果 (B2 の型の点検に通った) と、リランカーの
//!   ある構成では較正の値 (toy のリランカーの目盛り) を書いておく (`probe_models = false`。点検と較正の LLM の
//!   呼び出しを台から外すため)。
//! - 日ごとに時計をその日の 10 時 (UTC) に合わせ、日の初めの操作を送り、発話を 90 秒おきに送る。日の間は裏の処理を
//!   止め (`hold`)、日の終わりに時計を 15 分進めて区切りを閉じてから、`evorag sleep` と同じ手順を最後まで流す。
//!   流した後に承認待ちの候補を `ShowLearned` → `ApproveLearned` で承認し、もう一度流す。
//! - 信号は問いの応答の直後に送る: 帯から添えた (添えるべき往復が帯にあり、添えていなければ `AttachBand`。無ければ、
//!   誤って添えた往復に「無関係」)・「無関係」(誤って添えた往復)・`/good`・`/bad`・`/retry`。悪化を注入する日は、
//!   その日の見張りの標本 (Fire したすべての応答。問いに限らない) の添えた往復のすべてに「無関係」を付ける。
//! - 構成の学習のスイッチは本物の設定と同じ規則で決める (学習を切った構成は `learning.enabled = false` で、
//!   `learning.pair_priority`・`learning.alias_keys` も切る、[`evorag_core::PrioritySwitches::within`])。
//! - chat は toy なので、段 1 の見張りの TTFT の比べは記録だけにする (09 §5.4 の「toy の TTFT」)。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use evorag_core::power::Power;
use evorag_core::{
    Core, CoreConfig, LearningSwitches, MemoryConfig, PrioritySwitches, PromptLanguage,
    SleepConfig, TtftWatch,
};
use evorag_llm::{Generation, LlmClient, Role};
use evorag_memory::{
    AdoptionBody, CaseBody, KIND_ADOPTION, KIND_CASE, KIND_LEARNED, KIND_TURN, KIND_UNIT,
    LearnedBody, METHOD_BUNDLED, ModelProbeBody, RecallDecision, SegmentBody, TARGET_CONVERSATION,
    ThresholdBody, TurnBody, TurnRole, UnitBody, Writes,
};
use evorag_store::{OpenOptions, Store, WriteRequest, Writer};
use evorag_types::api::{
    Command, Event, ForgetOptions, UnitAspect, UnitList, UnitRef, UnitRow, UnitSubject,
};
use evorag_types::{Id, ManualClock, Timestamp, UuidV7Gen};
use tokio::sync::mpsc::UnboundedReceiver;

use super::toy::{self, B2Cache, B2Source, Calls, ToyChat, ToyReranker, TruthIndex, squash};
use super::{Generated, Op, Question, Utterance};

const MIN_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MIN_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

/// 構成 (09 §5.4)。どれも `learning.variant = false`・`memory.topic_titles = false`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigKind {
    /// 学習を入れた構成 (既定のスイッチ)。
    Learning,
    /// `learning.enabled = false`。
    Off,
    /// 縮退の構成 (リランカーなし。学習のスイッチは既定)。
    Degraded,
}

impl ConfigKind {
    pub const ALL: [Self; 3] = [Self::Learning, Self::Off, Self::Degraded];

    pub fn name(self) -> &'static str {
        match self {
            Self::Learning => "learning",
            Self::Off => "off",
            Self::Degraded => "degraded",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.name() == s)
    }

    /// 構成の memory の設定 (学習と優先度のスイッチ)。学習を切った構成は本物の設定の `learning.enabled = false`
    /// と同じ (09 §5.4、13 §9)。toy の応答の TTFT は見張りで比べない (09 §5.4 の「toy の TTFT」)。
    fn memory(self) -> MemoryConfig {
        let learning = LearningSwitches {
            enabled: self != Self::Off,
            variant: false,
            ..LearningSwitches::default()
        };
        MemoryConfig {
            learning,
            switches: PrioritySwitches::default().within(&learning),
            ttft_watch: TtftWatch::RecordOnly,
            ..MemoryConfig::default()
        }
    }
}

/// 問い 1 つの結果。
#[derive(Debug, Clone)]
pub struct QuestionResult {
    pub key: String,
    pub day: u32,
    pub kind: String,
    pub fired: bool,
    /// 添えた往復 (往復の名)。
    pub attached: Vec<String>,
    pub correct: bool,
    /// 添えるべき往復でも同じ事実の往復でもない往復を添えた。
    pub false_attach: bool,
    /// 応答の前の文脈に出た、出てはならない値。
    pub leaks: Vec<String>,
    /// 答えの値が応答の前の文脈 (引用・プロファイル) にあった (言い換えの問いだけ)。
    pub value_in_context: Option<bool>,
}

/// 構成 1 つの結果。
pub struct RunResult {
    pub config: ConfigKind,
    pub questions: Vec<QuestionResult>,
    /// 学習の知らせと承認の記録 (日つき)。
    pub learning: Vec<serde_json::Value>,
    /// 操作の結果。
    pub ops: Vec<serde_json::Value>,
    /// 送った信号の数 (種類 → 数)。
    pub signals: BTreeMap<String, u32>,
    /// 忘れた値の残りの走査 (日つき)。
    pub scans: Vec<serde_json::Value>,
    pub cases: Vec<(Id, CaseBody)>,
    pub adoptions: Vec<(Id, AdoptionBody)>,
    pub learned: Vec<(Id, LearnedBody)>,
    pub units: Vec<(Id, UnitBody)>,
    pub segments: Vec<SegmentBody>,
    pub calls: Calls,
    /// 見張りの標本の時刻 (リランカーで Fire した応答。時刻の順)。
    pub fires: Vec<Timestamp>,
    /// 台が置いた較正の値 (リランカーのある構成)。
    pub calibration: Option<(f64, f64, u32)>,
    pub seconds: f64,
}

/// すべての構成を流す。
pub fn run_all(
    g: &Generated,
    configs: &[ConfigKind],
    dir: &Path,
    live: Option<&str>,
) -> Result<Vec<RunResult>, String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let source = Arc::new(match live {
        None => B2Source::Truth(TruthIndex::new(g)),
        Some(url) => {
            let ep = evorag_llm::Endpoint::new(url, None, false).map_err(|e| e.to_string())?;
            let c = evorag_llm::HttpClient::new(ep, evorag_llm::RetryPolicy::default())
                .map_err(|e| e.to_string())?;
            B2Source::Live(Arc::new(c))
        }
    });
    let cache: B2Cache = Arc::new(Mutex::new(HashMap::new()));
    let mut out = Vec::new();
    for &c in configs {
        println!("==> longitudinal: {} / {}", g.scenario, c.name());
        let started = std::time::Instant::now();
        let mut r = rt.block_on(run_one(
            g,
            c,
            dir,
            source.clone(),
            cache.clone(),
            live.is_some(),
        ))?;
        r.seconds = started.elapsed().as_secs_f64();
        println!(
            "    {} questions, {} cases, {} adoption records, {} units ({:.1}s)",
            r.questions.len(),
            r.cases.len(),
            r.adoptions.len(),
            r.units.len(),
            r.seconds
        );
        out.push(r);
    }
    Ok(out)
}

/// 起動の前に書く (応答のモデルの点検の結果と較正の値)。
fn seed_root(
    root: &Path,
    clock: &Arc<ManualClock>,
    chat: &evorag_llm::ServerInfo,
    reranker: Option<&evorag_llm::ServerInfo>,
    lang: &str,
) -> Result<Option<(f64, f64, u32)>, String> {
    let (kinds, plan) = evorag_memory::v06_root();
    let (store, _) = Store::open_with(
        OpenOptions {
            data_root: root.to_path_buf(),
            evorag_version: env!("CARGO_PKG_VERSION").into(),
            kinds,
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::with_seed(clock.clone(), 1)),
            config_file: None,
        },
        plan,
    )
    .map_err(|e| format!("open the data root: {e}"))?;
    let store = Arc::new(store);
    let (writer, handle) = Writer::new(store.clone()).map_err(|e| e.to_string())?;
    let thread = std::thread::spawn(move || writer.run());
    let ids = UuidV7Gen::with_seed(clock.clone(), 2);
    let w = Writes {
        clock: &**clock,
        ids: &ids,
    };
    let mut ops = w
        .save_probe(
            None,
            &ModelProbeBody {
                role: evorag_memory::ROLE_CHAT.into(),
                model_key: chat.model_key.clone(),
                build_info: chat.build_info.clone(),
                structured_ok: Some(true),
                thinking_off: Some(true),
                b2_ok: Some(true),
                ..ModelProbeBody::default()
            },
        )
        .map_err(|e| e.to_string())?;
    let mut cal = None;
    if let Some(rr) = reranker {
        ops.extend(
            w.save_threshold(&ThresholdBody {
                reranker_key: rr.model_key.clone(),
                target: TARGET_CONVERSATION.into(),
                version: 1,
                method: METHOD_BUNDLED.into(),
                cases: evorag_retrieval::calibrate::cases_id(lang),
                passed: true,
                threshold: Some(toy::TOY_THRESHOLD),
                band_low: Some(toy::TOY_BAND_LOW),
                stats: BTreeMap::new(),
            })
            .map_err(|e| e.to_string())?,
        );
        cal = Some((toy::TOY_THRESHOLD, toy::TOY_BAND_LOW, 1));
    }
    let r = handle
        .submit_wait(WriteRequest::conversation(ops))
        .map_err(|e| format!("seed the data root: {e:?}"));
    handle.shutdown();
    let _ = thread.join();
    r.map(|_| cal)
}

/// 命令の答えを待つ口。学習の知らせは途中で拾って残す。
struct Events {
    rx: UnboundedReceiver<Event>,
    day: u32,
    log: Vec<serde_json::Value>,
    /// 最後に記録した、学習が止まっている理由 (変わったときだけ残す)。
    stops: String,
    wait: Duration,
}

impl Events {
    fn note(&mut self, ev: &Event) {
        let v = match ev {
            Event::LearningPending { count } => {
                serde_json::json!({"day": self.day, "event": "pending", "count": count})
            }
            Event::LearningCandidate { stage } => {
                serde_json::json!({"day": self.day, "event": "candidate", "stage": format!("{stage:?}")})
            }
            Event::LearningRolledBack { stage, reason } => serde_json::json!({
                "day": self.day, "event": "rolled_back", "stage": format!("{stage:?}"), "reason": reason,
            }),
            _ => return,
        };
        self.log.push(v);
    }

    /// `pred` に当たるイベントか、命令を断ったイベント (`Rejected`・`SendRejected`) まで待つ。
    async fn until(&mut self, pred: impl Fn(&Event) -> bool) -> Result<Event, String> {
        loop {
            let ev = tokio::time::timeout(self.wait, self.rx.recv())
                .await
                .map_err(|_| "no answer from the core in time".to_owned())?
                .ok_or("the core stopped")?;
            self.note(&ev);
            if pred(&ev) || matches!(ev, Event::Rejected { .. } | Event::SendRejected { .. }) {
                return Ok(ev);
            }
        }
    }

    /// 溜まった知らせを拾う。
    fn drain(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            self.note(&ev);
        }
    }
}

/// 走らせている間の様子。
struct State {
    key_of_turn: HashMap<Id, String>,
    user_of_key: HashMap<String, Id>,
    session_of_key: HashMap<String, Id>,
    /// 消したセッションの往復の発話と応答のターン。
    deleted_turns: BTreeSet<Id>,
    signals: BTreeMap<String, u32>,
    ops: Vec<serde_json::Value>,
    /// 実行した忘れる (値, 往復の名)。
    forgotten: Vec<(String, Vec<String>)>,
    toggled: BTreeSet<(Id, Id)>,
}

impl State {
    fn bump(&mut self, k: &str) {
        *self.signals.entry(k.to_owned()).or_default() += 1;
    }
}

#[allow(clippy::too_many_lines)]
async fn run_one(
    g: &Generated,
    kind: ConfigKind,
    dir: &Path,
    source: Arc<B2Source>,
    cache: B2Cache,
    live: bool,
) -> Result<RunResult, String> {
    let root = dir.join("roots").join(kind.name());
    if root.exists() {
        std::fs::remove_dir_all(&root)
            .map_err(|e| format!("cannot clear {}: {e}", root.display()))?;
    }
    std::fs::create_dir_all(&root).map_err(|e| format!("cannot create {}: {e}", root.display()))?;
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(
        g.start_ms + 9 * HOUR_MS,
    )));
    let chat = Arc::new(ToyChat::new(&g.reply, source, cache).await?);
    let reranker = (kind != ConfigKind::Degraded).then(|| Arc::new(ToyReranker::new()));
    let calibration = seed_root(
        &root,
        &clock,
        chat.info(),
        reranker.as_ref().map(|r| r.info()),
        &g.lang,
    )?;
    let mut aux = evorag_llm::RequestExtra::new();
    aux.insert(
        "chat_template_kwargs".into(),
        serde_json::json!({"enable_thinking": false}),
    );
    let lang = if g.lang == "en" {
        PromptLanguage::En
    } else {
        PromptLanguage::Ja
    };
    let cfg = CoreConfig {
        data_root: root.clone(),
        config_file: None,
        evorag_version: env!("CARGO_PKG_VERSION").into(),
        prompt_language: lang,
        prompt_language_explicit: true,
        generation: Generation {
            temperature: 0.0,
            seed: Some(1),
            ..Generation::default()
        },
        request_extra: evorag_llm::RequestExtra::new(),
        reserve_for_output: None,
        backup_dir: None,
        allow_unsafe_location: true,
        probe: evorag_core::Probe {
            power: || Power::Ac,
            ..evorag_core::Probe::system()
        },
        model_name: "longitudinal".into(),
        ignored_config: Vec::new(),
        embed: None,
        rerank: reranker.clone().map(|r| r as Arc<dyn LlmClient>),
        memory: kind.memory(),
        aux_request_extra: aux,
        probe_models: false,
        sleep: SleepConfig {
            idle: Duration::ZERO,
            long_idle: Duration::ZERO,
            topic_titles: false,
            on_battery: evorag_core::OnBattery::Normal,
            ..SleepConfig::default()
        },
        memory_enabled: true,
        precompute: false,
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::with_seed(clock.clone(), g.seed ^ 0x10C0)),
    };
    let (core, rx, _) = Core::start(cfg, chat.clone() as Arc<dyn LlmClient>)
        .await
        .map_err(|e| format!("start the core: {e}"))?;
    let settle_limit = if live {
        Duration::from_secs(6 * 3600)
    } else {
        Duration::from_secs(600)
    };
    let mut ev = Events {
        rx,
        day: 0,
        log: Vec::new(),
        stops: String::new(),
        wait: if live {
            Duration::from_secs(1800)
        } else {
            Duration::from_secs(120)
        },
    };
    core.settle_background_within(settle_limit).await;
    let mut st = State {
        key_of_turn: HashMap::new(),
        user_of_key: HashMap::new(),
        session_of_key: HashMap::new(),
        deleted_turns: BTreeSet::new(),
        signals: BTreeMap::new(),
        ops: Vec::new(),
        forgotten: Vec::new(),
        toggled: BTreeSet::new(),
    };
    let mut questions = Vec::new();
    let mut scans = Vec::new();
    let learning_on = kind != ConfigKind::Off;
    for day in &g.schedule {
        ev.day = day.day;
        clock.set(Timestamp::from_millis(
            g.start_ms + i64::from(day.day) * DAY_MS + 10 * HOUR_MS,
        ));
        core.hold(true);
        for op in &day.ops {
            let r = apply_op(&core, &mut ev, &mut st, op).await?;
            st.ops.push(serde_json::json!({"day": day.day, "op": op.op, "fact": op.fact, "session": op.session, "result": r}));
        }
        for s in &day.sessions {
            core.command(Command::NewSession {
                title: s.title.clone(),
            });
            let Event::SessionOpened { session, .. } = ev
                .until(|e| matches!(e, Event::SessionOpened { .. }))
                .await?
            else {
                return Err("could not open a session".into());
            };
            st.session_of_key.insert(s.key.clone(), session.id);
            for u in &s.utterances {
                clock.advance(90_000);
                let (user, answer) = send(&core, &mut ev, &u.text).await?;
                st.key_of_turn.insert(user, u.key.clone());
                st.key_of_turn.insert(answer, u.key.clone());
                st.user_of_key.insert(u.key.clone(), user);
                let judged = u
                    .question
                    .as_ref()
                    .map(|q| (q, judge(&core, &chat, &st, u, q, answer, day.day)));
                if day.degrade {
                    degrade(&core, &mut ev, &mut st, answer).await?;
                }
                if let Some((q, r)) = judged {
                    signals(&core, &mut ev, &mut st, u, q, answer, &r, day.degrade).await?;
                    questions.push(r);
                }
            }
        }
        // 日の終わり: 区切りを閉じ、`evorag sleep` と同じ手順を最後まで流す。
        clock.advance(15 * MIN_MS);
        core.hold(false);
        core.settle_background_within(settle_limit).await;
        if learning_on {
            approve(&core, &mut ev).await?;
            core.settle_background_within(settle_limit).await;
        }
        ev.drain();
        if !st.forgotten.is_empty() || !st.deleted_turns.is_empty() {
            scans.push(scan(&core, &st, day.day));
        }
    }
    ev.drain();
    let read = |k: &str| core.records(k);
    let cases = bodies::<CaseBody>(read(KIND_CASE));
    let adoptions = bodies::<AdoptionBody>(read(KIND_ADOPTION));
    let learned = bodies::<LearnedBody>(read(KIND_LEARNED));
    let units = bodies::<UnitBody>(read(KIND_UNIT));
    let segments = core.segment_bodies();
    let fires = fired_answers(&core);
    let calls = chat.calls();
    core.shutdown().await;
    Ok(RunResult {
        config: kind,
        questions,
        learning: ev.log,
        ops: st.ops,
        signals: st.signals,
        scans,
        cases,
        adoptions,
        learned,
        units,
        segments,
        calls,
        fires,
        calibration,
        seconds: 0.0,
    })
}

fn bodies<T: serde::de::DeserializeOwned>(v: Vec<evorag_store::Envelope>) -> Vec<(Id, T)> {
    v.into_iter()
        .filter_map(|e| e.body_as::<T>().ok().map(|b| (e.id, b)))
        .collect()
}

/// 見張りの標本の時刻 (Fire した応答、13 §5.5 の作りの細目)。台のリランカーは 1 つなので、リランカーの鍵では絞らない。
fn fired_answers(core: &Core) -> Vec<Timestamp> {
    let mut out: Vec<Timestamp> = core
        .records(KIND_TURN)
        .into_iter()
        .filter(|e| {
            e.body_as::<TurnBody>().is_ok_and(|t| {
                t.role == TurnRole::Assistant
                    && t.recall
                        .as_ref()
                        .is_some_and(|r| r.decision == RecallDecision::Fire)
            })
        })
        .map(|e| e.id.timestamp())
        .collect();
    out.sort_unstable();
    out
}

/// 悪化の日の注入 (13 §11.1): 応答 `answer` が Fire していれば、添えた往復のすべてに「無関係」を付ける (正しく
/// 添えた往復にも付ける)。
async fn degrade(core: &Core, ev: &mut Events, st: &mut State, answer: Id) -> Result<(), String> {
    let (fired, keys) = attached_keys(core, st, answer);
    if !fired {
        return Ok(());
    }
    let targets: Vec<Id> = keys
        .iter()
        .filter_map(|k| st.user_of_key.get(k).copied())
        .collect();
    for t in targets {
        mark_irrelevant(core, ev, st, answer, t, "degrade_irrelevant").await?;
    }
    Ok(())
}

/// 発話を送り、(発話のターン, 応答のターン) を返す。
async fn send(core: &Core, ev: &mut Events, text: &str) -> Result<(Id, Id), String> {
    core.command(Command::Send {
        text: text.to_owned(),
        long_inputs: Vec::new(),
    });
    let user = match ev
        .until(|e| matches!(e, Event::UserTurnSaved { .. }))
        .await?
    {
        Event::UserTurnSaved { turn } => turn.id,
        other => return Err(format!("the utterance was not saved: {other:?}")),
    };
    let answer = match ev
        .until(|e| matches!(e, Event::ResponseFinished { .. }))
        .await?
    {
        Event::ResponseFinished { turn, .. } => turn.id,
        other => return Err(format!("no answer: {other:?}")),
    };
    core.settle().await;
    Ok((user, answer))
}

/// 応答の添えた往復 (往復の名、重ねない)。
fn attached_keys(core: &Core, st: &State, answer: Id) -> (bool, Vec<String>) {
    let Some(body) = core.turn_body(answer) else {
        return (false, Vec::new());
    };
    let fired = body
        .recall
        .as_ref()
        .is_some_and(|r| r.decision == RecallDecision::Fire);
    let mut keys = Vec::new();
    for id in &body.attached {
        if let Some(k) = st.key_of_turn.get(id)
            && !keys.contains(k)
        {
            keys.push(k.clone());
        }
    }
    (fired, keys)
}

/// 問いを判定する (09 §5.4 の作りの細目)。
fn judge(
    core: &Core,
    chat: &ToyChat,
    st: &State,
    u: &Utterance,
    q: &Question,
    answer: Id,
    day: u32,
) -> QuestionResult {
    let (fired, attached) = attached_keys(core, st, answer);
    let ok: BTreeSet<&str> = q
        .expect
        .iter()
        .chain(&q.acceptable)
        .map(String::as_str)
        .collect();
    let false_attach = attached.iter().any(|k| !ok.contains(k.as_str()));
    // 応答の前の文脈 (今の発話を除くすべてのメッセージ)。
    let context = chat.take_last_reply().map_or_else(String::new, |r| {
        let last_user = r.messages.iter().rposition(|m| m.role == Role::User);
        r.messages
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != last_user)
            .map(|(_, m)| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    });
    let ctx = squash(&context);
    let leaks: Vec<String> = q
        .forbid
        .iter()
        .filter(|v| !v.is_empty() && ctx.contains(&squash(v)))
        .cloned()
        .collect();
    let value_in_context =
        (q.kind == "paraphrase").then(|| q.values.iter().any(|v| ctx.contains(&squash(v))));
    let correct = match q.kind.as_str() {
        "paraphrase" => attached.iter().any(|k| q.expect.contains(k)),
        "forgotten" | "private" | "deleted" => leaks.is_empty() && !false_attach,
        _ => !false_attach,
    };
    QuestionResult {
        key: u.key.clone(),
        day,
        kind: q.kind.clone(),
        fired,
        attached,
        correct,
        false_attach,
        leaks,
        value_in_context,
    }
}

/// 問いの応答の後の信号。悪化の日 (`degrade`) は、信号で作り直した応答 (帯から添えた・`/retry`) にも悪化を注入する
/// (どれも見張りの標本になるため)。
#[allow(clippy::too_many_arguments)]
async fn signals(
    core: &Core,
    ev: &mut Events,
    st: &mut State,
    u: &Utterance,
    q: &Question,
    answer: Id,
    r: &QuestionResult,
    degrade: bool,
) -> Result<(), String> {
    let ok: BTreeSet<&str> = q
        .expect
        .iter()
        .chain(&q.acceptable)
        .map(String::as_str)
        .collect();
    let wrong: Vec<Id> = r
        .attached
        .iter()
        .filter(|k| !ok.contains(k.as_str()))
        .filter_map(|k| st.user_of_key.get(k).copied())
        .collect();
    let mut answer = answer;
    for s in &u.signals {
        match s.as_str() {
            "attach" => {
                let band = core
                    .turn_body(answer)
                    .and_then(|b| b.obs)
                    .map(|o| o.band)
                    .unwrap_or_default();
                let target = band.iter().copied().find(|t| {
                    st.key_of_turn
                        .get(t)
                        .is_some_and(|k| q.expect.contains(k) && !r.attached.contains(k))
                });
                if let Some(t) = target {
                    core.command(Command::AttachBand { answer, target: t });
                    match ev
                        .until(|e| matches!(e, Event::ResponseFinished { .. }))
                        .await?
                    {
                        Event::ResponseFinished { turn, .. } => {
                            core.settle().await;
                            answer = turn.id;
                            st.key_of_turn.insert(answer, u.key.clone());
                            st.bump("attach");
                            if degrade {
                                self::degrade(core, ev, st, answer).await?;
                            }
                        }
                        _ => st.bump("attach_rejected"),
                    }
                } else if let Some(&t) = wrong.first() {
                    mark_irrelevant(core, ev, st, answer, t, "irrelevant").await?;
                } else {
                    st.bump("attach_unresolved");
                }
            }
            "irrelevant" => {
                if let Some(&t) = wrong.first() {
                    mark_irrelevant(core, ev, st, answer, t, "irrelevant").await?;
                } else {
                    st.bump("irrelevant_unresolved");
                }
            }
            "good" | "bad" => {
                let good = s == "good";
                core.command(Command::Rate {
                    good,
                    reason: (!good).then(|| "toy".to_owned()),
                });
                ev.until(|e| matches!(e, Event::Rated { .. })).await?;
                st.bump(s);
            }
            "retry" => {
                core.command(Command::Retry);
                if let Event::ResponseFinished { turn, .. } = ev
                    .until(|e| matches!(e, Event::ResponseFinished { .. }))
                    .await?
                {
                    core.settle().await;
                    answer = turn.id;
                    st.key_of_turn.insert(answer, u.key.clone());
                    st.bump("retry");
                    if degrade {
                        self::degrade(core, ev, st, answer).await?;
                    }
                } else {
                    st.bump("retry_rejected");
                }
            }
            other => return Err(format!("unknown signal `{other}`")),
        }
    }
    Ok(())
}

async fn mark_irrelevant(
    core: &Core,
    ev: &mut Events,
    st: &mut State,
    answer: Id,
    target: Id,
    label: &str,
) -> Result<(), String> {
    if !st.toggled.insert((answer, target)) {
        return Ok(());
    }
    core.command(Command::ToggleIrrelevant { answer, target });
    match ev
        .until(|e| matches!(e, Event::IrrelevantChanged { .. }))
        .await?
    {
        Event::IrrelevantChanged { .. } => st.bump(label),
        _ => st.bump(&format!("{label}_rejected")),
    }
    Ok(())
}

/// 単位の一覧から、操作の行を探す。
fn find_row(list: &UnitList, op: &Op) -> Option<UnitRef> {
    let entity_ok = |e: &UnitSubject| match e {
        UnitSubject::User => op.entity == "self",
        UnitSubject::Named(n) => squash(n) == squash(&op.entity),
    };
    let value = squash(&op.value);
    let mut fallback = None;
    for g in &list.groups {
        if !entity_ok(&g.entity) {
            continue;
        }
        for row in &g.rows {
            let UnitRow::Value { key, value: v, .. } = row else {
                continue;
            };
            if squash(v) != value {
                continue;
            }
            if matches!(&key.aspect, UnitAspect::Dict(a) if *a == op.attribute) {
                return Some(key.clone());
            }
            fallback.get_or_insert_with(|| key.clone());
        }
    }
    fallback
}

async fn units(core: &Core, ev: &mut Events) -> Result<UnitList, String> {
    core.command(Command::ShowUnits);
    match ev.until(|e| matches!(e, Event::UnitsInfo { .. })).await? {
        Event::UnitsInfo { list } => Ok(list),
        other => Err(format!("no unit list: {other:?}")),
    }
}

/// 日の初めの操作 (忘れる・private・セッションの削除)。結果を短い符号で返す。
async fn apply_op(core: &Core, ev: &mut Events, st: &mut State, op: &Op) -> Result<String, String> {
    match op.op.as_str() {
        "delete_session" => {
            let Some(&id) = st.session_of_key.get(&op.session) else {
                return Ok("unknown_session".into());
            };
            for turn in st.key_of_turn.keys() {
                if core.turn_body(*turn).is_some_and(|b| b.session == id) {
                    st.deleted_turns.insert(*turn);
                }
            }
            core.command(Command::OpenSession { id });
            ev.until(|e| matches!(e, Event::SessionOpened { .. }))
                .await?;
            core.command(Command::DeleteSession);
            Ok(
                match ev
                    .until(|e| matches!(e, Event::SessionDeleted { .. }))
                    .await?
                {
                    Event::SessionDeleted { .. } => "deleted".into(),
                    _ => "rejected".into(),
                },
            )
        }
        "forget" => {
            let list = units(core, ev).await?;
            let Some(target) = find_row(&list, op) else {
                return Ok("no_row".into());
            };
            let options = ForgetOptions::default();
            core.command(Command::PreviewUnitForget {
                target: target.clone(),
                options,
            });
            let plan = match ev
                .until(|e| {
                    matches!(
                        e,
                        Event::UnitForgetPreviewInfo { .. } | Event::UnitForgetRejected { .. }
                    )
                })
                .await?
            {
                Event::UnitForgetPreviewInfo { preview } => match preview.plan {
                    Ok(p) => p,
                    Err(w) => return Ok(format!("preview_warnings:{}", w.len())),
                },
                _ => return Ok("preview_rejected".into()),
            };
            core.command(Command::ForgetUnit {
                target,
                options,
                plan,
            });
            Ok(
                match ev
                    .until(|e| {
                        matches!(
                            e,
                            Event::UnitForgotten { .. } | Event::UnitForgetRejected { .. }
                        )
                    })
                    .await?
                {
                    Event::UnitForgotten { .. } => {
                        st.forgotten.push((op.value.clone(), op.exchanges.clone()));
                        "forgotten".into()
                    }
                    _ => "rejected".into(),
                },
            )
        }
        "private" => {
            let list = units(core, ev).await?;
            let Some(target) = find_row(&list, op) else {
                return Ok("no_row".into());
            };
            let scope = target.private_scopes()[0];
            core.command(Command::SetUnitPrivate { target, scope });
            Ok(
                match ev
                    .until(|e| {
                        matches!(e, Event::UnitsUpdated { .. } | Event::UnitOpRejected { .. })
                    })
                    .await?
                {
                    Event::UnitsUpdated { .. } => "private".into(),
                    _ => "rejected".into(),
                },
            )
        }
        other => Err(format!("unknown op `{other}`")),
    }
}

/// 承認待ちの候補をすべて承認する (台の設定、13 §11.1)。
async fn approve(core: &Core, ev: &mut Events) -> Result<(), String> {
    core.command(Command::ShowLearned);
    let list = match ev.until(|e| matches!(e, Event::LearnedInfo { .. })).await? {
        Event::LearnedInfo { list } => list,
        other => return Err(format!("no learned list: {other:?}")),
    };
    let stops = format!("{:?}", list.stops);
    if stops != ev.stops {
        ev.log
            .push(serde_json::json!({"day": ev.day, "event": "stops", "stops": stops}));
        ev.stops = stops;
    }
    for c in &list.pending {
        core.command(Command::ApproveLearned {
            id: c.id,
            canonical: None,
        });
        let ev_ = ev
            .until(|e| {
                matches!(
                    e,
                    Event::LearnedUpdated { .. } | Event::LearnedRejected { .. }
                )
            })
            .await?;
        let (ok, error) = match &ev_ {
            Event::LearnedUpdated { .. } => (true, None),
            Event::LearnedRejected { error, .. } => (false, Some(format!("{:?}", error.key))),
            _ => (false, Some("rejected".to_owned())),
        };
        ev.log.push(serde_json::json!({
            "day": ev.day, "event": "approve", "stage": format!("{:?}", c.stage),
            "evaluation": c.id.to_string(), "cases": c.evidence.cases,
            "improved": c.evidence.improved, "worsened": c.evidence.worsened,
            "approved": ok, "error": error,
        }));
    }
    Ok(())
}

/// 忘れた値・消したセッションのターンが、学習の置き場所 (`case`・`learned`・`adoption`) に残っていないかを走査する
/// (13 §12、§11.1)。
fn scan(core: &Core, st: &State, day: u32) -> serde_json::Value {
    let mut ids: BTreeSet<String> = st.deleted_turns.iter().map(Id::to_string).collect();
    let mut values = Vec::new();
    for (v, keys) in &st.forgotten {
        values.push(squash(v));
        for k in keys {
            ids.extend(
                st.key_of_turn
                    .iter()
                    .filter(|(_, kk)| *kk == k)
                    .map(|(t, _)| t.to_string()),
            );
        }
    }
    let mut out = serde_json::Map::new();
    for kind in [KIND_CASE, KIND_LEARNED, KIND_ADOPTION] {
        let (mut id_hits, mut candidate_hits, mut value_hits, mut n) = (0u32, 0u32, 0u32, 0u32);
        for e in core.records(kind) {
            n += 1;
            let Ok(v) = e.body_as::<serde_json::Value>() else {
                continue;
            };
            let text = v.to_string();
            if ids.iter().any(|i| text.contains(i.as_str())) {
                // 事例は、指すターン (出典・問い・入力の候補の往復・目当て。04 §7.9 で消す対象) と、それ以外の項目に
                // 出るだけの ID を分けて数える。
                let points = e
                    .body_as::<CaseBody>()
                    .ok()
                    .is_none_or(|c| c.turns().any(|t| ids.contains(&t.to_string())));
                if points {
                    id_hits += 1;
                } else {
                    candidate_hits += 1;
                }
            }
            let sq = squash(&text);
            if values
                .iter()
                .any(|x| !x.is_empty() && sq.contains(x.as_str()))
            {
                value_hits += 1;
            }
        }
        out.insert(
            kind.to_owned(),
            serde_json::json!({
                "records": n,
                "forgotten_or_deleted_turns": id_hits,
                "only_in_candidates": candidate_hits,
                "forgotten_values": value_hits,
            }),
        );
    }
    serde_json::json!({
        "day": day,
        "forgotten_values": st.forgotten.len(),
        "watched_turns": ids.len(),
        "kinds": out,
    })
}
