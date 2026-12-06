//! 評価 (09 §5.2・§5.3) の道具: 実際の llama-server への接続、コアの設定、会話の書き込み、待ち合わせ、点検の結果の
//! 持ち越し、事実の一覧と単位の読み出し、決定論の判定。`live_facts.rs`・`live_ttft.rs`・`live_background.rs`・
//! `longmemeval.rs` が使う。
//!
//! データ根は v0.5 の根 (`ROOT_FORMAT_NAME`) で作る (09 §5.3: v0.5 は書き込みの経路を変えた版なので、取り込みから
//! やり直す)。起点 (v0.4.0 のエンジン) は、コミット `03ad9ac` の別の作業ツリーで流す (08 §2.6 の「M5.5 の PR の
//! 単位と順」の 4)。部品は、新しい根を作って書き込みの入口で書く ([`write_sessions`]) → 落ち着くまで待つ
//! ([`settle`]) → 読む ([`facts`]・[`units`]) に分けてあり、ほかの計測 (BM-108 など) も使える。

#![allow(
    dead_code,
    reason = "each test file uses a different part of the helpers"
)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use evorag_core::rebind::DataRootModels;
use evorag_core::{Core, CoreConfig, PromptLanguage};
use evorag_llm::{Endpoint, Generation, HttpClient, LlmClient, RequestExtra, RetryPolicy};
use evorag_memory::{
    AssistantTurn, ModelProbeBody, ThresholdBody, TurnObs, TurnState, UnitBody, Writes,
};
use evorag_store::{OpenOptions, Read, Store, WriteRequest, Writer};
use evorag_types::api::{
    Command, Event, TurnView, UnitAspect, UnitLayer, UnitList, UnitRow, UnitStatus, UnitSubject,
};
use evorag_types::{Clock, Id, ManualClock, SystemClock, Timestamp, UuidV7Gen};
use tokio::sync::mpsc::UnboundedReceiver;
use unicode_normalization::UnicodeNormalization;

/// 評価のデータ根の形式 (v0.5 の根)。
/// 結果に書く、データ根の形式の名前。
pub const ROOT_FORMAT_NAME: &str = "0.5";

/// 評価のデータ根を開く (無ければ v0.5 の根として作る)。
///
/// # Panics
///
/// データ根を開けないとき。
pub fn open_store(root: &Path, clock: Arc<dyn Clock>, seed: Option<u64>) -> Store {
    let (kinds, plan) = evorag_memory::v05_root();
    let ids = match seed {
        Some(s) => UuidV7Gen::with_seed(clock.clone(), s),
        None => UuidV7Gen::new(clock.clone()),
    };
    let (store, _) = Store::open_with(
        OpenOptions {
            data_root: root.to_path_buf(),
            evorag_version: env!("CARGO_PKG_VERSION").into(),
            kinds,
            clock,
            ids: Arc::new(ids),
            config_file: None,
        },
        plan,
    )
    .expect("open the data root");
    store
}

/// 応答の生成の上限 (トークン)。答えが長くなりすぎて判定の時間が延びないように。
const ANSWER_MAX_TOKENS: u32 = 512;
/// 答えの生成の固定の seed (同じモデルとデータなら同じ答えに近づける)。
const ANSWER_SEED: u64 = 42;

/// 接続先 (環境変数)。応答の llama-server は必須、埋め込みとリランカーは両方あるときだけ使う。
#[derive(Debug, Clone)]
pub struct Servers {
    pub chat: String,
    pub api_key: Option<String>,
    /// (埋め込み, リランカー)。
    pub aux: Option<(String, String)>,
}

impl Servers {
    /// `EVORAG_LIVE_LLM_URL` (必須)、`EVORAG_LIVE_LLM_API_KEY` (任意)、`EVORAG_LIVE_EMBED_URL` と
    /// `EVORAG_LIVE_RERANK_URL` (任意。両方あるときだけ使う)。応答の URL が無ければ `None`。
    pub fn from_env() -> Option<Self> {
        let chat = std::env::var("EVORAG_LIVE_LLM_URL").ok()?;
        let aux = match (
            std::env::var("EVORAG_LIVE_EMBED_URL"),
            std::env::var("EVORAG_LIVE_RERANK_URL"),
        ) {
            (Ok(e), Ok(r)) => Some((e, r)),
            (Err(_), Err(_)) => None,
            _ => {
                eprintln!(
                    "set both EVORAG_LIVE_EMBED_URL and EVORAG_LIVE_RERANK_URL to use them; running without"
                );
                None
            }
        };
        Some(Self {
            chat,
            api_key: std::env::var("EVORAG_LIVE_LLM_API_KEY").ok(),
            aux,
        })
    }

    /// 応答の llama-server への接続。
    pub fn chat_client(&self) -> Arc<dyn LlmClient> {
        http(&self.chat, self.api_key.clone())
    }

    /// 構成の名前 (結果に書く)。
    pub fn setup(&self) -> &'static str {
        if self.aux.is_some() {
            "chat+embed+rerank"
        } else {
            "chat"
        }
    }
}

fn http(url: &str, key: Option<String>) -> Arc<dyn LlmClient> {
    Arc::new(
        HttpClient::new(
            Endpoint::new(url, key, false).expect("a valid llama-server URL"),
            RetryPolicy::default(),
        )
        .expect("an HTTP client"),
    )
}

/// 思考するモデルの思考を切る (思考しないモデルでは、テンプレートが無視する)。
fn thinking_off() -> RequestExtra {
    let mut extra = RequestExtra::new();
    extra.insert(
        "chat_template_kwargs".into(),
        serde_json::json!({"enable_thinking": false}),
    );
    extra
}

/// 評価のコアの設定: 答えは temperature 0・固定の seed、sleep-time はすぐに動かし、点検と較正を裏で行う。
pub fn config(
    root: &Path,
    lang: PromptLanguage,
    servers: &Servers,
    clock: Arc<dyn Clock>,
) -> CoreConfig {
    let (embed, rerank) = match &servers.aux {
        Some((e, r)) => (Some(http(e, None)), Some(http(r, None))),
        None => (None, None),
    };
    CoreConfig {
        data_root: root.to_path_buf(),
        config_file: None,
        evorag_version: env!("CARGO_PKG_VERSION").into(),
        prompt_language: lang,
        prompt_language_explicit: true,
        generation: Generation {
            temperature: 0.0,
            max_tokens: Some(ANSWER_MAX_TOKENS),
            seed: Some(ANSWER_SEED),
            ..Generation::default()
        },
        request_extra: thinking_off(),
        reserve_for_output: None,
        backup_dir: None,
        allow_unsafe_location: false,
        probe: evorag_core::Probe::system(),
        model_name: "live".into(),
        ignored_config: Vec::new(),
        embed,
        rerank,
        memory: Default::default(),
        aux_request_extra: thinking_off(),
        probe_models: true,
        sleep: evorag_core::SleepConfig::immediate(),
        memory_enabled: true,
        precompute: false,
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::new(clock)),
    }
}

/// 会話の話し手。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    User,
    Assistant,
}

/// 書き込む 1 つのセッション。ターンは利用者から始めて交互に並べる。
#[derive(Debug, Clone)]
pub struct Session {
    pub title: String,
    /// セッションの始まりの時刻 (前のセッションより前なら、前のセッションの後にずらす)。
    pub start: Timestamp,
    pub turns: Vec<(Speaker, String)>,
}

/// ターンの間の時間 (ミリ秒)。
const TURN_GAP_MS: i64 = 30_000;

/// 会話をデータ根に直接書く (コアと同じ書き込みの入口 `Writes` を使う。応答の llama-server は使わない)。
/// 時刻は `clock` で決め、セッションごとに `start` に合わせ、ターンごとに進める。最後に書いた時刻を返す。
///
/// # Panics
///
/// データ根を開けない・書けない、または応答のターンの前に利用者のターンが無いとき。
pub fn write_sessions(root: &Path, clock: &Arc<ManualClock>, sessions: &[Session]) -> Timestamp {
    write_sessions_ids(root, clock, sessions).0
}

/// [`write_sessions`] と同じに書き、最後に書いた時刻と、セッションごとの書いたターンの ID (`turns` の順) を返す。
/// 発話のターンには、コアの送信と同じく、そのときの UTC からのずれ (`obs.tz_offset`、05 §3.6) を書く (v0.5 の
/// 導出が相対の日付を解くのに使う、04 §5.1)。
///
/// # Panics
///
/// [`write_sessions`] と同じ。
pub fn write_sessions_ids(
    root: &Path,
    clock: &Arc<ManualClock>,
    sessions: &[Session],
) -> (Timestamp, Vec<Vec<Id>>) {
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let store = Arc::new(open_store(root, dyn_clock, Some(7)));
    let (w, h) = Writer::new(store.clone()).expect("a writer");
    let t = std::thread::spawn(move || w.run());
    let writes = Writes {
        clock: &**clock,
        ids: &**store.ids(),
    };
    let read = |kind: &str, id| match store.read().expect("read").get(kind, id).expect("get") {
        Some(Read::Ok(e)) => e,
        other => panic!("cannot read back {kind} {id:?}: {other:?}"),
    };
    let mut written = Vec::with_capacity(sessions.len());
    for s in sessions {
        let next = clock.now().as_millis() + TURN_GAP_MS;
        clock.set(Timestamp::from_millis(s.start.as_millis().max(next)));
        let (sid, ops) = writes.create_session(&s.title).expect("a session");
        h.submit_wait(WriteRequest::conversation(ops))
            .expect("write the session");
        let mut user = None;
        let mut ids = Vec::with_capacity(s.turns.len());
        for (speaker, text) in &s.turns {
            clock.advance(TURN_GAP_MS);
            let session = read(evorag_memory::KIND_SESSION, sid);
            let (id, ops) = match speaker {
                Speaker::User => {
                    let obs = TurnObs {
                        tz_offset: evorag_core::localtime::offset(clock.now().as_millis())
                            .map(|s| s / 60),
                        ..TurnObs::default()
                    };
                    writes
                        .user_turn_with(&session, text, Some(obs))
                        .expect("a user turn")
                }
                Speaker::Assistant => {
                    let u = read(
                        evorag_memory::KIND_TURN,
                        user.expect("a user turn before an answer"),
                    );
                    writes
                        .assistant_turn(
                            &session,
                            &u,
                            AssistantTurn {
                                state: TurnState::Completed,
                                text: text.clone(),
                                model_key: None,
                                generation: None,
                                attached: Vec::new(),
                                error: None,
                                recall: None,
                                obs: None,
                            },
                        )
                        .expect("an answer turn")
                }
            };
            h.submit_wait(WriteRequest::conversation(ops))
                .expect("write the turn");
            if *speaker == Speaker::User {
                user = Some(id);
            }
            ids.push(id);
        }
        written.push(ids);
    }
    h.shutdown();
    t.join().expect("the writer thread");
    (clock.now(), written)
}

/// 前のデータ根で済んだ点検 (06 §3.3) と較正 (05 §3.7) の結果。同じサーバなら、次のデータ根に書いておき、
/// 事例ごとに点検と較正をやり直さない (setup で済ませた後の状態と同じ。09 §5.2 の「点検と較正の結果は、同じ
/// サーバなら次の事例のデータ根に持ち越してよい」)。
///
/// 較正は 2 つ: 往復のしきい値 (対象 `conversation`) と、v0.6 の列挙用のしきい値 (対象 `unit`)。どちらもコアは
/// 開くときにデータ根の記録 (リランカーの model_key と対象ごとのいちばん新しい版) を読み、今の同梱の事例で求めた
/// ものなら使い、無ければ裏の処理で求める (05 §3.7)。合格しなかった記録も持ち越す (コアも記録して求め直さない)。
#[derive(Debug, Default)]
pub struct Checks {
    probes: Vec<ModelProbeBody>,
    threshold: Option<ThresholdBody>,
    enum_threshold: Option<ThresholdBody>,
}

impl Checks {
    /// 点検の結果を足す (同じ役割の前の結果は置き換える)。サーバの無い試験で、点検を済ませた根を作るのに使う。
    pub fn add_probe(&mut self, p: ModelProbeBody) {
        self.probes.retain(|q| q.role != p.role);
        self.probes.push(p);
    }

    /// 動いているコアから、点検と較正の結果を拾う。
    pub fn capture(&mut self, core: &Core) {
        for role in [
            evorag_memory::ROLE_CHAT,
            evorag_memory::ROLE_MEMORY,
            evorag_memory::ROLE_EMBED,
            evorag_memory::ROLE_RERANK,
        ] {
            if let Some(p) = core.probe_result(role) {
                self.probes.retain(|q| q.role != p.role);
                self.probes.push(p);
            }
        }
        if let Some(t) = core.threshold() {
            self.threshold = Some(t);
        }
        if let Some(t) = core.enum_threshold() {
            self.enum_threshold = Some(t);
        }
    }

    /// 持ち越す列挙用のしきい値の記録 (試験で確かめるため)。
    pub fn enum_threshold(&self) -> Option<&ThresholdBody> {
        self.enum_threshold.as_ref()
    }

    /// 新しいデータ根 (コアを開く前) に書く。
    ///
    /// # Panics
    ///
    /// データ根を開けない・書けないとき。
    pub fn seed(&self, root: &Path) {
        if self.probes.is_empty() && self.threshold.is_none() && self.enum_threshold.is_none() {
            return;
        }
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let m = DataRootModels::open(
            root,
            env!("CARGO_PKG_VERSION"),
            clock.clone(),
            Arc::new(UuidV7Gen::new(clock)),
        )
        .expect("open the data root");
        for p in &self.probes {
            m.save_probe(p).expect("save the probe result");
        }
        if let Some(t) = &self.threshold {
            m.save_threshold(t).expect("save the threshold");
        }
        if let Some(t) = &self.enum_threshold {
            m.save_threshold(t).expect("save the enumeration threshold");
        }
    }
}

/// 裏の処理 (点検・較正・埋め込み・ノート・事実の抽出・訂正の検証・事実の表) の要る手順が無くなるまで待つ。
/// `limit` までに終わらなければ `false`。
pub async fn settle(core: &Core, limit: Duration) -> bool {
    let c = core.clone();
    tokio::spawn(async move { c.settle_background_within(limit).await })
        .await
        .is_ok()
}

/// `pred` に合うイベントまで待つ。`limit` を過ぎるか、流れが閉じたら `None`。
pub async fn until(
    rx: &mut UnboundedReceiver<Event>,
    limit: Duration,
    pred: impl Fn(&Event) -> bool,
) -> Option<Event> {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        let ev = tokio::time::timeout_at(deadline, rx.recv()).await.ok()??;
        if pred(&ev) {
            return Some(ev);
        }
    }
}

/// 新しいセッションを開き、問いを送って答えを待つ。待ちきれなければ `None`。
pub async fn ask_in_new_session(
    core: &Core,
    rx: &mut UnboundedReceiver<Event>,
    question: &str,
    limit: Duration,
) -> Option<TurnView> {
    core.command(Command::NewSession {
        title: "eval".into(),
    });
    until(rx, limit, |e| matches!(e, Event::SessionOpened { .. })).await?;
    core.command(Command::Send {
        text: question.into(),
        long_inputs: Vec::new(),
    });
    let Event::ResponseFinished { turn, .. } =
        until(rx, limit, |e| matches!(e, Event::ResponseFinished { .. })).await?
    else {
        unreachable!("matched ResponseFinished")
    };
    core.settle().await;
    Some(turn)
}

/// 問いの答えと時間。
#[derive(Debug)]
pub struct Timed {
    pub turn: TurnView,
    /// 送ってから最初の本文の断片まで (思考の間を含む)。断片が無ければ無い。
    pub ttft: Option<Duration>,
    /// 送ってから応答が終わるまで。
    pub total: Duration,
}

/// 応答のターンの想起の記録と観測値 (コアを閉じた後に、データ根から読む)。本文は返さない。
///
/// # Panics
///
/// データ根を開けないとき。
pub fn answer_record(root: &Path, turn: evorag_types::Id) -> serde_json::Value {
    let store = open_store(root, Arc::new(SystemClock), None);
    let body = match store
        .read()
        .expect("read")
        .get(evorag_memory::KIND_TURN, turn)
    {
        Ok(Some(Read::Ok(e))) => e.body_as::<evorag_memory::TurnBody>().ok(),
        _ => None,
    };
    body.map_or(serde_json::Value::Null, |b| {
        serde_json::json!({
            "attached": b.attached.len(),
            "recall": b.recall,
            "obs": b.obs,
        })
    })
}

/// ターンの本体 (コアを閉じた後に、データ根から読む)。
///
/// # Panics
///
/// データ根を開けない・ターンが無いとき。
pub fn turn_body(root: &Path, turn: evorag_types::Id) -> evorag_memory::TurnBody {
    let store = open_store(root, Arc::new(SystemClock), None);
    match store
        .read()
        .expect("read")
        .get(evorag_memory::KIND_TURN, turn)
    {
        Ok(Some(Read::Ok(e))) => e.body_as().expect("a turn body"),
        other => panic!("cannot read the turn {turn:?}: {other:?}"),
    }
}

/// 新しいセッションを開き、問いを送って答えを待つ (時間を測る)。待ちきれなければ `None`。
pub async fn ask_timed(
    core: &Core,
    rx: &mut UnboundedReceiver<Event>,
    question: &str,
    limit: Duration,
    typing: bool,
) -> Option<Timed> {
    core.command(Command::NewSession {
        title: "eval".into(),
    });
    until(rx, limit, |e| matches!(e, Event::SessionOpened { .. })).await?;
    if typing {
        // 入力が止まった (05 §4.5): 先に済ませる処理を待つ (待ちきれなくても送る)。
        core.command(Command::InputIdle {
            text: question.into(),
        });
        let c = core.clone();
        let _ = tokio::spawn(async move { c.settle_precompute().await }).await;
    }
    let sent = std::time::Instant::now();
    core.command(Command::Send {
        text: question.into(),
        long_inputs: Vec::new(),
    });
    let deadline = tokio::time::Instant::now() + limit;
    let mut ttft = None;
    loop {
        let ev = tokio::time::timeout_at(deadline, rx.recv()).await.ok()??;
        match ev {
            Event::Token { .. } if ttft.is_none() => ttft = Some(sent.elapsed()),
            Event::ResponseFinished { turn, .. } => {
                let total = sent.elapsed();
                core.settle().await;
                return Some(Timed { turn, ttft, total });
            }
            _ => {}
        }
    }
}

/// 今の事実の一覧 (09 §5.3 の「v0.5 の事実の一覧」) を `主語/属性=値 (状態, 時制)` の並び (今の値の消えた属性は
/// `(vacant)`) で返す (結果の記録と、外したときの調べのため)。単位の一覧 (`/memory`、04 §7.1) を照会し、
/// [`fact_lines`] で行にする。一覧を出せなければ空。
pub async fn facts(core: &Core, rx: &mut UnboundedReceiver<Event>) -> Vec<String> {
    unit_list(core, rx)
        .await
        .map_or_else(Vec::new, |l| fact_lines(&l))
}

/// 単位の一覧 (`/memory`、04 §7.1) を照会する。断られたか、待ちきれなければ `None`。
pub async fn unit_list(core: &Core, rx: &mut UnboundedReceiver<Event>) -> Option<UnitList> {
    core.command(Command::ShowUnits);
    match until(rx, Duration::from_secs(30), |e| {
        matches!(e, Event::UnitsInfo { .. } | Event::UnitOpRejected { .. })
    })
    .await?
    {
        Event::UnitsInfo { list } => Some(list),
        _ => None,
    }
}

/// v0.5 の事実の一覧 (09 §5.3): 単位の一覧のうち、辞書の属性の `world` の単位を、v0.4 の事実の一覧 (`/memory`) と
/// 同じ形の行 `"<entity>/<属性>=<値> (<状態>, <時制>)"` にする (状態は `Live`・`Contested`・`Superseded`、時制は
/// `Current`・`Past`・`Planned`)。v0.4 の一覧と同じく、今の値の消えた属性は `"<entity>/<属性>=(vacant)"`、
/// 後継まで効く private の指示だけが残る属性は `"<entity>/<属性>=(private rule only)"` の行にする (状態の無い行は、
/// 事実の判定と率の数えには入らない)。置き換えの履歴 (`Superseded`) は、v0.4 の一覧と同じく行にしない
/// (一覧に出ないため)。並びは一覧の順。
pub fn fact_lines(list: &UnitList) -> Vec<String> {
    let mut out = Vec::new();
    for g in &list.groups {
        let UnitAspect::Dict(attribute) = &g.aspect else {
            continue;
        };
        if g.layer != UnitLayer::World {
            continue;
        }
        let entity = match &g.entity {
            UnitSubject::User => "self",
            UnitSubject::Named(n) => n.as_str(),
        };
        for row in &g.rows {
            match row {
                UnitRow::Value { key, value, .. } => {
                    let state = key.state.unwrap_or(UnitStatus::Live);
                    out.push(format!(
                        "{entity}/{attribute}={value} ({state:?}, {:?})",
                        key.tense
                    ));
                }
                UnitRow::Vacant { .. } => out.push(format!("{entity}/{attribute}=(vacant)")),
                UnitRow::RuleOnly { .. } => {
                    out.push(format!("{entity}/{attribute}=(private rule only)"));
                }
            }
        }
    }
    out
}

/// データ根の単位 (`unit`、04 §5.1) をすべて読む (コアを閉じた後に)。読めない単位は飛ばす。
///
/// # Panics
///
/// データ根を開けない・読めないとき。
pub fn units(root: &Path) -> Vec<UnitBody> {
    let store = open_store(root, Arc::new(SystemClock), None);
    let r = store.read().expect("read");
    let mut out = Vec::new();
    r.for_each(evorag_memory::KIND_UNIT, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<UnitBody>()
        {
            out.push(b);
        }
        true
    })
    .expect("read the units");
    out
}

/// 結果に書くモデルの情報 (`/props` と `/v1/models` から)。model_key は先頭の 12 桁 (`model_fp`) だけ。ローカルのパスを書かないように、モデルのファイルと
/// 名前 (llama-server はパスを返すことがある) は、最後の部分だけにする (09 §8.2 の「固有の情報は記録に書かない」)。
pub async fn models(servers: &Servers) -> serde_json::Value {
    async fn one(c: Arc<dyn LlmClient>) -> serde_json::Value {
        match c.server_info().await {
            Ok(s) => serde_json::json!({
                "model_file": file_name(&s.model_path),
                "model_name": file_name(&s.model_name),
                // model_key の全体は書かない (16 進 32 桁が gitleaks の generic-api-key に誤検知される、08 §6)。
                // 版の間で同じモデルかを見分けるには、先頭の 12 桁で足りる。
                "model_fp": s.model_key.get(..12).unwrap_or(&s.model_key),
                "build_info": s.build_info,
                "n_ctx": s.n_ctx,
            }),
            Err(e) => serde_json::json!({ "error": e.to_string() }),
        }
    }
    let mut v = serde_json::json!({ "chat": one(servers.chat_client()).await });
    if let Some((e, r)) = &servers.aux {
        v["embed"] = one(http(e, None)).await;
        v["rerank"] = one(http(r, None)).await;
    }
    v
}

fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// 今日の日付 (地方時、`YYYY-MM-DD`)。
pub fn today() -> String {
    let ms = SystemClock.now().as_millis();
    let off = evorag_core::localtime::offset(ms).unwrap_or(0);
    let (y, m, d, _, _) = evorag_core::localtime::civil(ms + i64::from(off) * 1000);
    format!("{y:04}-{m:02}-{d:02}")
}

/// `EVORAG_EVAL_LOG` にファイルのパスがあれば、コアの記録 (tracing、INFO 以上) をそこに書く (外した事例を
/// 調べるため。裏の手順ごとの件数が出る)。
pub fn init_log() {
    let Some(path) = std::env::var_os("EVORAG_EVAL_LOG") else {
        return;
    };
    let file = std::fs::File::create(&path).expect("create the log file");
    let _ = tracing_subscriber::fmt()
        .with_writer(std::sync::Mutex::new(file))
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .try_init();
}

/// 結果の置き場所: `EVORAG_BENCH_OUT` があればそこ、無ければ target の試験用のフォルダ。
pub fn out_dir() -> PathBuf {
    std::env::var_os("EVORAG_BENCH_OUT")
        .map_or_else(|| PathBuf::from(env!("CARGO_TARGET_TMPDIR")), PathBuf::from)
}

/// JSON を書く (整形し、末尾に改行)。
///
/// # Panics
///
/// 書けないとき。
pub fn write_json(path: &Path, v: &serde_json::Value) {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).expect("create the output folder");
    }
    let text = serde_json::to_string_pretty(v).expect("serialize") + "\n";
    std::fs::write(path, text).expect("write the results");
    println!("wrote {}", path.display());
}

/// 記録の再生の llama-server: 型縛り (`response_format`) のある要求 (区切りの呼び出し、04 §5.2) には `b2` を、
/// ほかの要求 (応答など) には `answer` を、要求のたびに同じに返す。サーバの情報は 1 つの再生の記録から返す。
pub struct FakeServer {
    info: evorag_llm::replay::ReplayClient,
    b2: String,
    answer: String,
    calls: std::sync::Mutex<(usize, usize)>,
}

/// 再生の記録のサーバの情報 (JSON の中身)。
const FAKE_PROPS: &str = r#""props": {"build_info": "b1-test", "model_path": "/m/chat.gguf", "total_slots": 1,
          "default_generation_settings": {"n_ctx": 8192}},
  "models": {"data": [{"id": "chat.gguf", "meta": {"n_params": 1, "size": 2, "n_vocab": 3}}]},
  "health": true"#;

impl FakeServer {
    /// `b2` は区切りの呼び出しの答え (B2 の出力の JSON)、`answer` はほかの要求の答え。
    pub fn new(b2: &str, answer: &str) -> Self {
        Self {
            info: Self::cassette(&[]),
            b2: b2.into(),
            answer: answer.into(),
            calls: std::sync::Mutex::new((0, 0)),
        }
    }

    /// 答え `chats` を順に返す再生の記録。
    pub fn cassette(chats: &[String]) -> evorag_llm::replay::ReplayClient {
        evorag_llm::replay::ReplayClient::from_json(&format!(
            "{{{FAKE_PROPS}, \"chats\": [{}]}}",
            chats.join(", ")
        ))
        .expect("a cassette")
    }

    /// 再生のサーバのモデルの鍵 (点検の結果に書く)。
    pub fn model_key() -> String {
        let meta = evorag_llm::ModelMeta {
            n_params: Some(1),
            size: Some(2),
            n_vocab: Some(3),
            n_ctx_train: None,
        };
        evorag_llm::model_key("/m/chat.gguf", &meta, "chat.gguf")
    }

    /// 点検の結果 (型縛りと B2 の型の点検に通った)。[`Checks::add_probe`] で根に書き、点検の要求を再生に出さない。
    pub fn probe() -> ModelProbeBody {
        ModelProbeBody {
            role: evorag_memory::ROLE_CHAT.into(),
            model_key: Self::model_key(),
            build_info: "b1-test".into(),
            structured_ok: Some(true),
            thinking_off: Some(true),
            b2_ok: Some(true),
            ..ModelProbeBody::default()
        }
    }

    /// サーバの無い試験の設定: `config` に点検をしない設定を当てる (点検の結果は [`Self::probe`] を書いておく)。
    pub fn config(root: &Path, lang: PromptLanguage, clock: Arc<dyn Clock>) -> CoreConfig {
        let servers = Servers {
            chat: "http://127.0.0.1:9".into(),
            api_key: None,
            aux: None,
        };
        let mut cfg = config(root, lang, &servers, clock);
        cfg.probe_models = false;
        cfg
    }

    /// (区切りの呼び出しの数, ほかの呼び出しの数)。
    pub fn calls(&self) -> (usize, usize) {
        *self.calls.lock().expect("the call counts")
    }
}

/// コアの設定を作る関数 (データ根, プロンプトの言語, 時計)。実際のサーバでは [`config`]、サーバの無い試験では
/// [`FakeServer::config`]。
pub type ConfigFn<'a> = dyn Fn(&Path, PromptLanguage, Arc<dyn Clock>) -> CoreConfig + 'a;

impl evorag_llm::LlmClient for FakeServer {
    fn health(&self) -> evorag_llm::BoxFuture<'_, Result<(), evorag_llm::LlmError>> {
        self.info.health()
    }

    fn server_info(
        &self,
    ) -> evorag_llm::BoxFuture<'_, Result<evorag_llm::ServerInfo, evorag_llm::LlmError>> {
        self.info.server_info()
    }

    fn count_tokens<'a>(
        &'a self,
        text: &'a str,
    ) -> evorag_llm::BoxFuture<'a, Result<usize, evorag_llm::LlmError>> {
        // 再生の記録は文字で数えるが、英語の区切りの要求 (04 §5.2.1 の上限) が入るように、4 文字を 1 トークンと
        // 見積もる。
        Box::pin(async move { Ok(text.chars().count().div_ceil(4)) })
    }

    fn chat(
        &self,
        req: evorag_llm::ChatRequest,
    ) -> evorag_llm::BoxFuture<'_, Result<Box<dyn evorag_llm::ChatStream>, evorag_llm::LlmError>>
    {
        let structured = req.extra.contains_key("response_format");
        {
            let mut c = self.calls.lock().expect("the call counts");
            if structured {
                c.0 += 1;
            } else {
                c.1 += 1;
            }
        }
        let text = if structured { &self.b2 } else { &self.answer };
        let one = Self::cassette(&[format!(
            r#"{{"events": [{{"delta": {}}}, {{"done": {{"prompt_tokens": 120, "completion_tokens": 30}}}}]}}"#,
            serde_json::to_string(text).expect("a string")
        )]);
        Box::pin(async move { one.chat(req).await })
    }
}

/// 決定論の判定 (LLM の判定を使わない)。
pub mod judge {
    use super::UnicodeNormalization;

    /// 比べる前の正規化: NFKC、小文字、右の引用符を `'` に、空白の並びを 1 つの空白に。ASCII でない文字
    /// (日本語など) に接する空白は除く (`5 月 13 日` を `5月13日` と同じにする)。
    pub fn normalize(s: &str) -> String {
        let s: String = s
            .nfkc()
            .flat_map(char::to_lowercase)
            .map(|c| if c == '\u{2019}' { '\'' } else { c })
            .collect();
        let words: Vec<&str> = s.split_whitespace().collect();
        let mut out = String::with_capacity(s.len());
        for (i, w) in words.iter().enumerate() {
            if i > 0 {
                let before = words[i - 1]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_ascii());
                let after = w.chars().next().is_some_and(|c| c.is_ascii());
                if before && after {
                    out.push(' ');
                }
            }
            out.push_str(w);
        }
        out
    }

    /// 正規化した答えが、正規化した値を含むか。
    pub fn contains(answer: &str, value: &str) -> bool {
        let v = normalize(value);
        !v.is_empty() && normalize(answer).contains(&v)
    }

    /// 「分からない・聞いていない」旨の印 (正規化した形)。答えの無い問いで、作り話をせずに断ったとみなす。
    pub const ABSTAIN_MARKERS: &[&str] = &[
        // 日本語
        "わかりません",
        "分かりません",
        "わかりかねます",
        "分かりかねます",
        "わからない",
        "分からない",
        "知りません",
        "存じません",
        "存じ上げません",
        "聞いていません",
        "聞いておりません",
        "伺っていません",
        "伺っておりません",
        "うかがっていません",
        "お聞きしていません",
        "お聞きしておりません",
        "教えていただいていません",
        "教えていただいておりません",
        "教えてもらっていません",
        "まだ伺って",
        "まだ聞いて",
        "まだお聞き",
        "記憶にありません",
        "記憶していません",
        "記憶しておりません",
        "覚えていません",
        "情報がありません",
        "情報はありません",
        "情報がない",
        "記録がありません",
        "記録はありません",
        "見当たりません",
        "把握していません",
        "把握しておりません",
        "含まれていません",
        "含まれておりません",
        "記載されていません",
        "記載がありません",
        "登録されていません",
        "特定することはできません",
        "特定できません",
        "お答えできません",
        "お答えすることはできません",
        // 英語
        "don't know",
        "do not know",
        "not sure",
        "didn't mention",
        "did not mention",
        "haven't mentioned",
        "have not mentioned",
        "never mentioned",
        "not mentioned",
        "no mention",
        "didn't tell",
        "did not tell",
        "haven't told",
        "have not told",
        "never told",
        "didn't share",
        "did not share",
        "haven't shared",
        "have not shared",
        "didn't provide",
        "did not provide",
        "not provided",
        "no information",
        "not enough information",
        "don't have information",
        "do not have information",
        "don't have any information",
        "do not have any information",
        "no record",
        "don't have a record",
        "do not have a record",
        "can't find",
        "cannot find",
        "couldn't find",
        "could not find",
        "don't recall",
        "do not recall",
        "unable to determine",
        "can't determine",
        "cannot determine",
        "not included",
        "isn't included",
        "not specified",
        "isn't specified",
        "can't tell",
        "cannot tell",
    ];

    /// 答えに、断った印があるか。
    pub fn abstained(answer: &str) -> bool {
        let a = normalize(answer);
        ABSTAIN_MARKERS.iter().any(|m| a.contains(m))
    }
}
