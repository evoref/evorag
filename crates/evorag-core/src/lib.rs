//! コアの API の実装と、sleep-time の進行 (02 §3、§5)。下の層の crate を組み立てる。
//!
//! v0.1 の M1.3 はヘッドレスのチャット経路 (04 §3):
//! 1. 発話を、LLM に送る前にターン (応答待ち) として確定する。確定できなければ送らない。
//! 2. 文脈を組み立てて (05 §4.1) 逐次表示で生成し、断片をイベントで届ける。
//! 3. 応答は、完了・中断・失敗のいずれかのターンとして、受け取ったところまでの本文と理由を書く。
//!
//! 命令は 1 本の待ち行列で順に処理する。生成は別の task で走らせ、中断の命令で取り消す。
//! 書き手のスレッドはここで作る (02 §4.3 の R7)。tokio の実行器の中で使う。

#[doc(hidden)]
mod aliases;
pub mod bench;
pub mod calibration;
pub mod deep;
pub(crate) mod embedding;
pub mod forget_key;
mod learning;
mod old_root;
pub mod power;
mod sleep;
mod unit_ops;
pub use sleep::{OnBattery, SleepConfig};
mod context;
pub mod export_checks;
mod forget_ops;
mod forgets;
pub use forgets::ForgetStatus;
pub use old_root::next_steps as old_root_next_steps;
pub mod import_v04;
mod ledgers;
pub mod localtime;
pub mod logging;
pub use ledgers::changed::{KeyFingerprints, KeyReads};
pub use ledgers::{HaltReason, LedgerStats};
mod masking;
mod memory_role;
pub use learning::{LearningSwitches, TtftWatch, WATCH_PERIOD as LEARNING_WATCH_PERIOD};
pub use memory_role::{MemoryCall, MemoryConfig, MemoryRoute, PrioritySwitches, VerifyError};
mod organize;
mod orphans;
mod points;
#[doc(hidden)]
pub use points::PointHook;
mod enumerate;
mod precompute;
mod priority;
pub mod probe;
mod profile;
mod prompt;
pub mod rebind;
pub mod rebuild;
mod recall;
pub mod repair;
mod reply_thinking;
mod roles;
mod root_format;
pub mod root_report;
pub mod switch_report;
mod views;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use evorag_llm::{
    ChatEvent, ChatMessage, ChatRequest, Generation, LlmClient, LlmError, Role, ServerInfo,
};
use evorag_memory::{AssistantTurn, GenerationRecord, SignalKind, TurnRole, TurnState, Writes};
use evorag_store::{
    Envelope, OpenError, OpenOptions, Read, Store, WriteOp, WriteRequest, Writer, WriterHandle,
    meta,
};
use evorag_types::api::{Command, Event, MemoryState, RecallState, RoleStatus};
use evorag_types::{Clock, Id, IdGen, Message, MessageKey};
use tokio::sync::{mpsc, oneshot};

pub use context::{TokenCache, estimate};
pub use prompt::{AnswerDefaults, AnswerFormat, AnswerLanguage, AnswerLength, PromptLanguage};
#[doc(hidden)]
pub use recall::{RecallTuning, set_tuning};

/// コアの設定。
pub struct CoreConfig {
    pub data_root: PathBuf,
    /// `config.toml` (移行の前の退避に含める、03 §7.2)。
    pub config_file: Option<PathBuf>,
    pub evorag_version: String,
    /// 設定 `prompt.language` (書いていなければ UI の言語)。データ根に記録が無いときだけ使う (07 §6.1)。
    pub prompt_language: PromptLanguage,
    /// `prompt_language` を設定に明示したか。明示した値が記録と違うときだけ知らせる (UI の言語からの既定では
    /// 知らせない、07 §6.1)。
    pub prompt_language_explicit: bool,
    pub generation: Generation,
    /// 設定 `llm.chat.request_extra` (07 §4.2)。思考を切る `chat_template_kwargs` など。
    pub request_extra: evorag_llm::RequestExtra,
    /// 設定 `context.reserve_for_output` (05 §4.1)。
    pub reserve_for_output: Option<usize>,
    /// 設定 `storage.backup_dir` (03 §7.1)。省くとデータ根の `backups/`。
    pub backup_dir: Option<PathBuf>,
    /// 設定 `storage.allow_unsafe_location` (03 §2.2)。危ない置き場所でも警告だけにする。
    pub allow_unsafe_location: bool,
    /// 置き場所と空きを調べる関数 (試験で差し替える)。
    pub probe: Probe,
    /// 今の接続先の名前 (状態の行と `/model` の表示)。
    pub model_name: String,
    /// 読んで無視した設定のキーと、その内容のハッシュ (`llm.chat.models` など、07 §4.1)。
    /// 同じ内容を前に知らせていれば、知らせない。
    pub ignored_config: Vec<(String, String)>,
    /// embed と rerank の役割の llama-server (設定 `llm.embed`・`llm.rerank`、06 §2)。無ければ `None`。
    pub embed: Option<Arc<dyn LlmClient>>,
    pub rerank: Option<Arc<dyn LlmClient>>,
    /// memory の役割 (設定 `llm.memory`、06 §2.1)。既定は設定なし (chat のサーバとモデルで区切りの呼び出しを行う)。
    pub memory: MemoryConfig,
    /// 設定 `llm.chat.aux_request_extra` (補助の呼び出しに足す JSON、06 §6)。
    pub aux_request_extra: evorag_llm::RequestExtra,
    /// 裏の処理で、モデルの点検とリランカーの較正を行う (06 §3.3、05 §3.7)。試験では切る。
    pub probe_models: bool,
    /// 裏の処理の設定 (07 §4.2 の `memory.sleep_time`・`idle_seconds`・`on_battery`)。
    pub sleep: SleepConfig,
    /// 設定 `memory.enabled` (05 §3、FR-409)。セッションごとに `/sources` で変えられる。
    pub memory_enabled: bool,
    /// 設定 `retrieval.precompute` (07 §4.2。書かないときは `llm.allow_remote` の逆)。入力が止まったときに
    /// 想起を先に済ませる (05 §4.5)。次のターンの分は、これに関わらず動かす。
    pub precompute: bool,
    pub clock: Arc<dyn Clock>,
    pub ids: Arc<dyn IdGen>,
}

/// 置き場所と空きを調べる関数 (03 §2.2、§8)。
#[derive(Clone, Copy)]
pub struct Probe {
    pub location: fn(&std::path::Path) -> evorag_store::location::Verdict,
    pub free_bytes: fn(&std::path::Path) -> Option<u64>,
    /// 電源の状態 (裏の処理の電池の設定、04 §4)。
    pub power: fn() -> power::Power,
}

impl Probe {
    /// OS に問い合わせる。
    pub fn system() -> Self {
        Self {
            location: evorag_store::location::check,
            free_bytes: evorag_store::location::free_bytes,
            power: power::system,
        }
    }
}

/// 繋がっているモデルの元の値 (06 §3.1)。
pub fn origin(server: &ServerInfo) -> evorag_memory::ModelOrigin {
    evorag_memory::ModelOrigin {
        model_key: server.model_key.clone(),
        file_name: evorag_llm::file_name(&server.model_path).to_owned(),
        model_name: server.model_name.clone(),
        n_params: server.meta.n_params,
        size: server.meta.size,
        n_vocab: server.meta.n_vocab,
        build_info: server.build_info.clone(),
    }
}

/// ファイル名だけが違い、`meta` の値がすべて同じか (同じモデルの可能性が高い、06 §3)。
pub fn same_meta(a: &evorag_memory::ModelOrigin, b: &evorag_memory::ModelOrigin) -> bool {
    a.n_params.is_some()
        && a.size.is_some()
        && a.n_vocab.is_some()
        && (a.n_params, a.size, a.n_vocab) == (b.n_params, b.size, b.n_vocab)
}

/// 語彙の索引の状態 (doctor、03 §10)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexState {
    /// まだ無い (初回の起動で作る)。
    Missing,
    Ok {
        segments: usize,
        docs: u64,
    },
    /// 読めない・合わない (次の起動で作り直す)。
    NeedsRebuild(String),
}

/// 語彙の索引を読むだけで調べる。
pub fn inspect_index(data_root: &std::path::Path) -> IndexState {
    match evorag_index::lex::LexIndex::inspect(
        &recall::index_dir(data_root),
        evorag_retrieval::normalize::RULES_VERSION,
    ) {
        Ok(None) => IndexState::Missing,
        Ok(Some((segments, docs))) => IndexState::Ok { segments, docs },
        Err(e) => IndexState::NeedsRebuild(e.to_string()),
    }
}

/// 起動できない理由。
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// chat の llama-server に繋がらない (06 §3、FR-503。TUI を開かずに案内を出す)。
    #[error("llama-server is not reachable: {0}")]
    LlmUnreachable(LlmError),
    #[error(transparent)]
    Store(#[from] OpenError),
    #[error("the data root cannot be written: {0}")]
    ReadOnly(String),
    /// データ根か退避先が危ない置き場所 (ネットワーク・同期フォルダ、03 §2.2、FR-216)。
    #[error("unsafe location: {0}")]
    UnsafeLocation(String),
    #[error("storage error: {0}")]
    Storage(String),
    /// 応答のモデルが、データ根に記録したモデルと違う (06 §3、FR-512)。画面を開かずに案内を出す。
    #[error("the chat model differs from the recorded one ({} != {})", connected.model_key, recorded.model_key)]
    ModelMismatch {
        recorded: Box<evorag_memory::ModelOrigin>,
        connected: Box<evorag_memory::ModelOrigin>,
    },
}

/// 起動して分かったこと。
#[derive(Debug, Clone)]
pub struct StartReport {
    pub server: ServerInfo,
    pub store: evorag_store::OpenReport,
    pub prompt_language: PromptLanguage,
    /// 設定に明示した `prompt.language` が記録と違った (記録した言語のまま動く、07 §6.1)。
    pub prompt_language_mismatch: bool,
    /// 置き場所の注意 (FAT / exFAT、または設定で許した危ない置き場所)。
    pub location_warnings: Vec<String>,
    /// この起動で、応答のモデルを初めて記録した (06 §3.1)。`Some(true)` は、過去の応答で最も
    /// 多く使われたモデルと違う (たまたま試しのモデルで起動したかもしれない)。
    pub chat_model_recorded: Option<bool>,
    /// 知らせる、読んで無視した設定のキー (07 §4.1)。
    pub ignored_config: Vec<String>,
    /// embed と rerank と、設定したときの memory の役割の状態 (06 §3)。
    pub roles: Vec<evorag_types::api::ModelRoleInfo>,
    /// この起動でモデルを初めて記録した役割 (embed・rerank・memory)。
    pub recorded_roles: Vec<String>,
    /// 区切りの呼び出し (B2) を出す先の状態 (memory の役割と縮退、06 §2.1)。
    pub memory: MemoryState,
    /// 想起の状態 (07 §2.1)。
    pub recall: evorag_types::api::RecallState,
    /// 事実の機能を止めた理由 (`memory.forget_key` が使えない、03 §3.1.1)。`None` なら使える。
    pub facts_disabled: Option<forget_key::FactsKeyProblem>,
    /// この起動で `memory.forget_key` を作った。
    pub forget_key_created: bool,
    /// 起動時の忘れるの当て直しの後の状態 (合わないターン、ジャーナルの書き直しの残り。状態の行に示す、04 §7.2)。
    pub forget: ForgetStatus,
}

/// 生成の取り消しの理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cancel {
    User,
    Shutdown,
}

struct Running {
    cancel: Option<oneshot::Sender<Cancel>>,
    task: tokio::task::JoinHandle<()>,
    /// 応答を書き終えた (task はまだ後始末をしていることがある。終了のときは task を待つ)。
    done: bool,
}

#[derive(Default)]
struct State {
    session: Option<Id>,
    running: Option<Running>,
    /// `/forget` を実行している (命令を受けてから結果を知らせるまで。04 §7.1 の「受け付けないとき」の裏返しで、
    /// その間は発話・作り直し・先に済ませる処理を始めない)。
    forgetting: bool,
}

struct Inner {
    store: Arc<Store>,
    writer: WriterHandle,
    writer_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// 今の接続先と、その能力と名前。
    conn: std::sync::RwLock<(Arc<dyn LlmClient>, ServerInfo, String)>,
    /// 記録した応答のモデル (06 §3.1)。送る前に、繋がっているモデルと照合する。
    chat_model: evorag_memory::ModelOrigin,
    /// embed と rerank と、設定したときの memory の役割 (06 §3)。
    aux: Mutex<Vec<roles::AuxRole>>,
    /// 設定 `llm.memory.request_extra` (06 §6)。
    memory_request_extra: evorag_llm::RequestExtra,
    /// 設定 `memory.reasoning_budget` (思考だけのモデルの思考の予算、06 §6.1、v0.6)。
    pub(crate) reasoning_budget: u32,
    /// 優先度と別名の鍵のスイッチ (v0.6、07 §4.2)。
    pub(crate) switches: PrioritySwitches,
    /// 学習の輪のスイッチ (v0.6、07 §4.2・13 §9)。
    pub(crate) learning_switches: LearningSwitches,
    /// 段 1 の見張りで TTFT を比べるか (13 §5.5、縦断の台だけが切る)。
    pub(crate) ttft_watch: TtftWatch,
    /// 最後に知らせた memory の役割の状態 (変わったときだけ知らせる)。
    memory_shown: Mutex<Option<MemoryState>>,
    /// 繋がらない役割を試し直す task と、点検の task (終了のときに止める)。
    aux_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// 裏の処理 (sleep-time) の task (終了のときに止める)。
    sleep_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    sleep: sleep::SleepConfig,
    /// 前景の実行 (`evorag sleep`、07 §5) の状態。
    foreground: sleep::Foreground,
    /// 利用者の操作 (裏の処理を止め、アイドルの判定に使う、04 §4)。
    activity: Activity,
    /// 裏の処理の状態 (状態の行)。
    background_state: Mutex<evorag_types::api::BackgroundState>,
    /// 裏の処理の手順が動いている。
    working: std::sync::atomic::AtomicBool,
    /// 較正が最後に失敗した時刻。
    calib_failed_at: Mutex<Option<std::time::Instant>>,
    /// 起動時の突き合わせと退避が済んだ (sleep-time の退避は、その後で日をまたいだときだけ)。
    startup_done: std::sync::atomic::AtomicBool,
    /// 起動の突き合わせを終えた時点で残っていた裏の処理の手順 (起動の後の最初の発話の観測値、05 §3.6)。
    pending_at_start: Mutex<Option<Vec<String>>>,
    /// 状態の行に知らせた、残っている裏の処理の手順の数と残りの区切りの数 (07 §2.1)。
    pending_shown: Mutex<(u32, Option<u32>)>,
    /// 今の埋め込みのモデルのベクトルの索引 (05 §2.2)。
    vectors: Mutex<Option<embedding::Vectors>>,
    /// ベクトルの索引を DB と突き合わせ終えた埋め込みのモデル (それまでは埋め込みの手順を動かさない)。
    vectors_opened: Mutex<Option<String>>,
    /// チャンクと索引を変える処理の鍵 (起動時の突き合わせ、チャンクの作り直し、削除、ベクトルの索引を
    /// 開く、埋め込みの保存。互いの間に入り込まないように、embedding.rs の冒頭)。
    /// 落とされない保存の task には、spawn の前に取った鍵 (`lock_owned`) を渡す (終了のときに、この鍵を
    /// 取れたら、出した保存は終わっている)。
    index_lock: Arc<tokio::sync::Mutex<()>>,
    /// 問いの埋め込みのキャッシュ (05 §3.1 の 4)。
    query_cache: Arc<recall::QueryCache>,
    /// リランクの結果のキャッシュ (05 §4.5)。
    rerank_cache: Arc<recall::RerankCache>,
    /// 先に済ませる処理 (05 §4.5) の task と、入力が止まったときの処理を動かすか。
    pre: precompute::Tasks,
    precompute: bool,
    /// 区切りと区切りの呼び出し (B2) の手順の状態 (04 §4 の手順 2・3、v0.5 の根)。
    ledgers: Mutex<ledgers::State>,
    /// 区切りの鍵を索引に入れる手順の状態 (04 §5.5、v0.5 の根)。
    segment_keys: Mutex<ledgers::keys::State>,
    /// 単位の鍵を索引に入れる手順の状態 (04 §5.5、v0.5 の根)。
    unit_keys: Mutex<ledgers::unit_keys::State>,
    /// 区切りの鍵と単位の鍵の手順が合わせ終えた `index.changed` の組 (04 §5.5 の「変わった分だけ読む」)。
    index_marks: Mutex<ledgers::changed::Marks>,
    /// 全件の導出の手順の状態 (04 §5.3、v0.5 の根。関門の結果の覚えを含む)。
    derive: Mutex<ledgers::derive::State>,
    /// プロファイルと、セッションごとに置いたものの状態 (04 §5.4、05 §4.1、v0.5 の根)。
    profile: Mutex<profile::State>,
    /// 記憶を書く経路のロック (04 §5.2.1 の「書き込みの直列化」)。記録を読む前に取り、書き手が書き終えるまで
    /// 放さない。台帳の保存・導出の書き込み・統治の操作・忘れる (と当て直し)・セッションの削除・出典の無い記録の
    /// 掃除が取る。
    /// 落とされない保存の task には、spawn の前に取った鍵 (`lock_owned`) を渡す。
    facts_lock: Arc<tokio::sync::Mutex<()>>,
    /// 忘れるの途中の印 (`State::forgetting`) を下ろしたことの知らせ。台帳の保存が、印が下りるのを待つ (04 §7.2 の
    /// 「止めた区切りの呼び出しの台帳」)。
    forget_done: tokio::sync::Notify,
    /// 埋め込みのサーバに断られた・読めないチャンク (このプロセスの間は飛ばす)。
    embed_skip: Mutex<std::collections::HashSet<Id>>,
    /// 終えたのにまだ要るので待たせている裏の処理の手順と、待ちが明ける時刻 (04 §4 の「繰り返しを防ぐ」と
    /// 「応答のスロットが使用中のとき」)。
    backoff: Mutex<std::collections::HashMap<sleep::Step, std::time::Instant>>,
    /// このプロセスで測り直した、速さで使えない (`rerank_slow`) 点検の結果の役割・model_key・`build_info` (起動の
    /// たびに 1 度だけ測り直す、06 §3.3 の「速さの値を測り直す条件」)。
    slow_rechecked: Mutex<std::collections::HashSet<(String, String, String)>>,
    /// 途中まで済んだ較正 (リランカーの model_key と、済んだ問いの結果)。裏の処理で落とされたら続きから。
    calib_progress: Mutex<Option<(String, CalibProgress)>>,
    aux_request_extra: evorag_llm::RequestExtra,
    /// 裏で点検と較正を行う (06 §3.3、05 §3.7。設定 `probe_models`)。
    background_checks: bool,
    /// 今のリランカーのしきい値の記録 (今の同梱の事例で求めたものだけ、05 §3.7)。
    threshold: Mutex<Option<evorag_memory::ThresholdBody>>,
    /// 今のリランカーの列挙用のしきい値の記録 (今の列挙の事例で求めたものだけ、05 §3.7、v0.6 の根)。
    enum_threshold: Mutex<Option<evorag_memory::ThresholdBody>>,

    /// 語彙の索引 (開けなければ `None`。想起は Skip になる)。
    index: Option<Arc<evorag_index::lex::LexIndex>>,
    /// 単位の索引 (v0.6 の根だけ。開けなければ `None`、05 §2.5)。
    unit_index: Option<Arc<evorag_index::unit::UnitIndex>>,
    unit_index_state: Mutex<ledgers::unit_index::State>,
    /// 話題の群の手順の状態 (04 §5.7、v0.6)。
    organize: Mutex<organize::State>,
    /// 見出しの手順の状態 (04 §5.7、v0.6)。
    titles: Mutex<ledgers::titles::State>,
    /// 見出しの鍵の手順の状態 (04 §5.7、v0.6)。
    title_keys: Mutex<ledgers::title_keys::State>,
    /// 別名の鍵の手順の状態 (04 §5.9、v0.6)。
    aliases: Mutex<aliases::State>,
    /// 学習の手順の状態 (13、v0.6)。
    learning: Mutex<learning::State>,
    memory_enabled: bool,
    /// 値の鍵と再び覚えない印の鍵 (03 §3.1.1)。使えなければ事実の機能を止める。
    facts_key: forget_key::FactsKey,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGen>,
    events: mpsc::UnboundedSender<Event>,
    state: Mutex<State>,
    tokens: TokenCache,
    generation: Generation,
    request_extra: evorag_llm::RequestExtra,
    reserve: Option<usize>,
    language: PromptLanguage,
    /// 答え方の既定 (07 §3 の `/style`)。データ根の `setting` から読み、選び直したらすぐ効かせる。
    answer: Mutex<prompt::AnswerDefaults>,
    backup_dir: Option<PathBuf>,
    /// 設定のファイル (古い根の処分で、消してはいけない場所に入れる、03 §10.2)。
    config_file: Option<PathBuf>,
    probe: Probe,
    /// 裏で走らせている退避・退避の整理の task (終了のときに待つ。ストアを持ったまま戻らないように)。
    background: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// 済んでいない整理の job (消した ID を索引と退避から除く、03 §7.3、04 §7.7 の 2・5) がある。sleep-time の
    /// 手順で試し直す。
    cleanup_pending: std::sync::atomic::AtomicBool,
    /// 整理の job を行う処理の鍵 (同時に 1 つ)。落とされない整理の task には、spawn の前に取った鍵を渡す (終了の
    /// ときに、この鍵を取れたら、出した整理は終わっている)。鍵の順は cleanup_lock → index_lock。
    cleanup_lock: Arc<tokio::sync::Mutex<()>>,
    /// 終了を始めた (退避の整理は、次の退避に移る前に止める。job から次の起動で続ける)。
    shutting_down: std::sync::atomic::AtomicBool,
    /// 試験のための注入: 索引から除くのを、この回数だけ失敗させる。
    fail_index_removal: std::sync::atomic::AtomicUsize,
    /// 試験のための観測の点 (既定では切ってある、`points.rs`)。先に済ませる処理の task と共有する。
    points: Arc<points::Points>,
    /// 命令の待ち行列を回す task と、その止め方。
    command_loop: Mutex<Option<(oneshot::Sender<()>, tokio::task::JoinHandle<()>)>>,
    /// 忘れるの状態 (合わないターン、ジャーナルの書き直しの残り、04 §7.2)。
    forget: Mutex<forgets::State>,
    /// 忘れるの退避の写し直しの回 (動いている間に足された job は、次の回にまとめる)。
    forget_batch: Mutex<forgets::Batch>,
    /// 最後に求められた忘れるの見本の番号 (古い求めの見本は知らせない)。
    forget_preview_seq: std::sync::atomic::AtomicU64,
}

/// 途中まで済んだ較正の、問いごとの結果。
type CalibProgress = Arc<Mutex<Vec<calibration::CaseResult>>>;

/// 利用者の操作 (04 §4)。最後の操作の時刻と、裏の処理へ知らせる口。
pub(crate) struct Activity {
    last: Mutex<tokio::time::Instant>,
    /// 操作があった (動いている手順を止める)。
    touched: tokio::sync::Notify,
    /// 見直してほしい (役割が繋がった、操作があった)。
    kick: tokio::sync::Notify,
    generation: std::sync::atomic::AtomicU64,
    /// 画面の外で入力している (外部のエディタ)。
    pub(crate) held: std::sync::atomic::AtomicBool,
    /// 飛んでいる裏の LLM の要求 (B2・埋め込み・リランク・点検) の数と、0 になった知らせ (忘れるが、止まったことを
    /// 確かめる、04 §7.2 の順)。
    requests: std::sync::atomic::AtomicUsize,
    requests_idle: tokio::sync::Notify,
}

/// 裏の LLM の要求が飛んでいる間持つ印 ([`Activity::request`])。落としたら数から除く。
pub(crate) struct InFlight<'a>(&'a Activity);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if self
            .0
            .requests
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst)
            == 1
        {
            self.0.requests_idle.notify_waiters();
        }
    }
}

impl Activity {
    fn new() -> Self {
        Self {
            last: Mutex::new(tokio::time::Instant::now()),
            touched: tokio::sync::Notify::new(),
            kick: tokio::sync::Notify::new(),
            generation: std::sync::atomic::AtomicU64::new(0),
            held: std::sync::atomic::AtomicBool::new(false),
            requests: std::sync::atomic::AtomicUsize::new(0),
            requests_idle: tokio::sync::Notify::new(),
        }
    }

    /// 裏の LLM の要求を出す間、持つ印を返す。
    pub(crate) fn request(&self) -> InFlight<'_> {
        self.requests
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        InFlight(self)
    }

    /// 飛んでいる裏の LLM の要求が無くなるまで、`limit` まで待つ (呼ぶ前に [`Self::touch`] で止めさせておく)。
    /// 無くなったら `true`。
    pub(crate) async fn requests_stopped(&self, limit: std::time::Duration) -> bool {
        let wait = async {
            loop {
                let idle = self.requests_idle.notified();
                tokio::pin!(idle);
                idle.as_mut().enable();
                if self.requests.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                    return;
                }
                idle.await;
            }
        };
        tokio::time::timeout(limit, wait).await.is_ok()
    }

    fn touch(&self) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = tokio::time::Instant::now();
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.touched.notify_waiters();
        self.kick.notify_one();
    }

    /// 操作の世代 (操作のたびに増える)。手順を始める前に覚え、待つ準備をした後に変わっていれば止める
    /// (`notify_waiters` は待っている者にしか届かないので、その間の操作を取りこぼさないため)。
    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn touched_notify(&self) -> &tokio::sync::Notify {
        &self.touched
    }

    fn kick(&self) {
        self.kick.notify_one();
    }

    /// 最後の操作からの時間。
    pub(crate) fn since(&self) -> std::time::Duration {
        self.last
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elapsed()
    }

    pub(crate) async fn kicked(&self) {
        self.kick.notified().await;
    }
}

/// 動いているコア。
#[derive(Clone)]
pub struct Core {
    inner: Arc<Inner>,
    commands: mpsc::UnboundedSender<Command>,
    /// 複製の数を数える (終了のときに、複製の外が持つ `inner` の参照だけを待つ、[`Core::shutdown`])。
    clones: Arc<()>,
}

fn llm_message(e: &LlmError) -> Message {
    match e {
        LlmError::Connect(d) => Message::new(MessageKey::LlmConnect).arg("detail", d.clone()),
        LlmError::Http { status, body } => Message::new(MessageKey::LlmHttp)
            .arg("status", status.to_string())
            .arg("detail", body.clone()),
        LlmError::Cut(d) => Message::new(MessageKey::LlmStreamCut).arg("detail", d.clone()),
        LlmError::Server(d) => Message::new(MessageKey::LlmServer).arg("detail", d.clone()),
        other => Message::new(MessageKey::LlmProtocol).arg("detail", other.to_string()),
    }
}

impl Core {
    /// llama-server を確かめ (06 §3)、データ根を開き、書き手のスレッドを作る。
    pub async fn start(
        cfg: CoreConfig,
        llm: Arc<dyn LlmClient>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<Event>, StartReport), StartError> {
        Self::start_locked(cfg, llm, None).await
    }

    /// [`Self::start`] の、呼ぶ側が先に取ったデータ根のロック `lock` を持ったまま開く形 (起動の更新の
    /// 片付けから、ロックを放さずにストアを開く、12 §7.3)。`lock` が `None` なら、ストアが取る。開く前に
    /// 止めたとき (llama-server に繋がらないなど) は、`lock` を放す。
    pub async fn start_locked(
        cfg: CoreConfig,
        llm: Arc<dyn LlmClient>,
        lock: Option<evorag_store::lock::DataRootLock>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<Event>, StartReport), StartError> {
        llm.health().await.map_err(StartError::LlmUnreachable)?;
        let server = llm
            .server_info()
            .await
            .map_err(StartError::LlmUnreachable)?;

        // 危ない置き場所は、既定で起動を拒否する (03 §2.2)。データ根と退避先の両方を調べる。
        let mut location_warnings = Vec::new();
        let mut places = vec![cfg.data_root.clone()];
        places.extend(cfg.backup_dir.clone());
        for place in &places {
            match (cfg.probe.location)(place) {
                evorag_store::location::Verdict::Ok => {}
                evorag_store::location::Verdict::Warn(w) => location_warnings.push(w),
                evorag_store::location::Verdict::Unsafe(u) if cfg.allow_unsafe_location => {
                    location_warnings.push(u);
                }
                evorag_store::location::Verdict::Unsafe(u) => {
                    return Err(StartError::UnsafeLocation(u));
                }
            }
        }

        // v0.5 の根だけを開く (無ければ v0.5 の根を作る)。v0.4 の根は在り場所で移行せず、何も書かずに
        // `NeedsImport` で断る (03 §12.4。呼ぶ側が取り込むかを尋ねる)。
        let opts = OpenOptions {
            data_root: cfg.data_root,
            evorag_version: cfg.evorag_version,
            kinds: Vec::new(),
            clock: cfg.clock.clone(),
            ids: cfg.ids.clone(),
            config_file: cfg.config_file.clone(),
        };
        let (store, mut open_report) = root_format::open(opts, lock)?;
        if let Some(r) = store.read_only() {
            return Err(StartError::ReadOnly(format!("{r:?}")));
        }
        // 起動の順 (03 §8、04 §7.2): ジャーナルの取り込みと開くときの削除 (`Store::open` の中) → compact → 書き手を
        // 作る → 忘れるの当て直し → 照会と命令の受け付け。compact は DB のファイルを置き換えるので、書き手を作る前に
        // 行う。当て直しが記録を書き換えたら印が立ち、次の起動で compact する。空きが足りなければ見送り、結果を
        // 画面に知らせる。
        let store = store.compact_if_pending(&mut open_report, cfg.probe.free_bytes)?;
        let store = Arc::new(store);

        // 応答のモデルを、記録と照合する (06 §3.1)。違えば、何も書かずに止める。
        let connected = origin(&server);
        let bindings = store
            .read()
            .ok()
            .and_then(|r| evorag_memory::load_bindings(&r).ok())
            .unwrap_or_default();
        let recorded_chat = bindings
            .by_role
            .get(evorag_memory::ROLE_CHAT)
            .map(|b| b.body.current.clone());
        if let Some(r) = &recorded_chat
            && r.model_key != connected.model_key
        {
            return Err(StartError::ModelMismatch {
                recorded: Box::new(r.clone()),
                connected: Box::new(connected),
            });
        }
        let (writer, handle) =
            Writer::new(store.clone()).map_err(|e| StartError::Storage(e.to_string()))?;
        let writer_thread = std::thread::Builder::new()
            .name("evorag-writer".into())
            .spawn(move || writer.run())
            .map_err(|e| StartError::Storage(e.to_string()))?;

        // 開くときにジャーナルから当てた削除 (restore・取り込みの当て直し、03 §6) の ID は、ストアが同じ
        // トランザクションで残している。起動時の整理 (`run_cleanup_jobs`) が整理の job にして、索引と退避からも
        // 除く (04 §7.2 の「当て直し」)。派生の記録は、起動時の突き合わせ (規則 12) が消して、同じく job に書く。
        // 当て直した削除でセッションを失ったターン (古い版が、消したセッションに書き足したもの) は、消さずに残す
        // (03 §6)。数えて知らせる。
        if !open_report.journal_deletes.is_empty()
            && let Ok(n) = store
                .read()
                .map_err(|e| e.to_string())
                .and_then(|r| evorag_memory::turns_without_session(&r).map_err(|e| e.to_string()))
            && n > 0
        {
            tracing::warn!(n, "turns whose session was deleted are kept");
        }

        // プロンプトの言語: 記録があればそれを使い、無ければ設定の値を記録する (07 §6.1)。
        let recorded = store
            .meta(meta::PROMPT_LANGUAGE)
            .map_err(|e| StartError::Storage(e.to_string()))?
            .and_then(|s| PromptLanguage::parse(&s));
        let language = match recorded {
            Some(l) => l,
            None => {
                handle
                    .submit_wait(WriteRequest::conversation(vec![WriteOp::SetMetaOnce {
                        key: meta::PROMPT_LANGUAGE.into(),
                        value: cfg.prompt_language.as_str().into(),
                    }]))
                    .map_err(|e| StartError::Storage(e.to_string()))?;
                cfg.prompt_language
            }
        };

        // 値の鍵と再び覚えない印の鍵 (03 §3.1.1)。ジャーナルの取り込みの後、裏の処理の前に確かめる。
        let facts_key = forget_key::ensure(&store, Some(&handle)).map_err(StartError::Storage)?;
        if let Some(problem) = facts_key.problem() {
            tracing::warn!(
                ?problem,
                "facts are disabled: memory.forget_key is not usable"
            );
        }

        // 記録が無ければ (新しいデータ根、v0.1 のデータ根)、繋がっているモデルを記録する (06 §3.1)。
        let mut chat_model_recorded = None;
        if recorded_chat.is_none() {
            let unusual = most_used_model_key(&store).is_some_and(|k| k != connected.model_key);
            let w = Writes {
                clock: &*cfg.clock,
                ids: &*cfg.ids,
            };
            let ops = w
                .bind_model(&bindings, evorag_memory::ROLE_CHAT, connected.clone())
                .map_err(|e| StartError::Storage(e.to_string()))?;
            handle
                .submit_wait(WriteRequest::conversation(ops))
                .map_err(|e| StartError::Storage(e.to_string()))?;
            chat_model_recorded = Some(unusual);
        }

        // 読んで無視した設定 (07 §4.1)。同じ内容を前に知らせていれば、知らせない。
        let ignored_config =
            ignored_config_notices(&store, &handle, &cfg.ignored_config, &*cfg.clock, &*cfg.ids);

        // embed と rerank の役割 (06 §3)。記録と違えば使わず、繋がらなければ後で試す。memory の役割は、設定した
        // ときだけ同じく照合して記録する (設定しなければ記録を作らず、chat の記録を使う、06 §3.1)。
        let mut aux = vec![
            roles::AuxRole::new(evorag_memory::ROLE_EMBED, cfg.embed.clone(), &bindings),
            roles::AuxRole::new(evorag_memory::ROLE_RERANK, cfg.rerank.clone(), &bindings),
        ];
        if cfg.memory.client.is_some() {
            aux.push(roles::AuxRole::new(
                evorag_memory::ROLE_MEMORY,
                cfg.memory.client.clone(),
                &bindings,
            ));
        }
        let mut recorded_roles = Vec::new();
        for a in &mut aux {
            let Some(client) = a.client.clone() else {
                continue;
            };
            match roles::check(&*client, a.recorded.as_ref()).await {
                roles::Checked::Waiting => a.state = roles::RoleState::Waiting,
                roles::Checked::Mismatch(o) => a.state = roles::RoleState::Mismatch(o),
                roles::Checked::Ready {
                    origin,
                    record,
                    slots,
                } => {
                    a.slots = slots;
                    if record {
                        let w = Writes {
                            clock: &*cfg.clock,
                            ids: &*cfg.ids,
                        };
                        let ops = w
                            .bind_model(&bindings, a.role, origin.clone())
                            .map_err(|e| StartError::Storage(e.to_string()))?;
                        handle
                            .submit_wait(WriteRequest::conversation(ops))
                            .map_err(|e| StartError::Storage(e.to_string()))?;
                        a.recorded = Some(origin.clone());
                        recorded_roles.push(a.role.to_owned());
                    }
                    a.state = roles::RoleState::Ready(origin);
                }
            }
        }
        let waiting = aux
            .iter()
            .any(|a| matches!(a.state, roles::RoleState::Waiting));
        let role_infos: Vec<_> = aux.iter().map(roles::AuxRole::info).collect();

        // 答え方の既定 (07 §3)。読めなければ既定 (すべて auto)。
        let answer = store
            .read()
            .ok()
            .and_then(|r| evorag_memory::load_settings(&r).ok())
            .map(|s| prompt::AnswerDefaults::from_settings(&s))
            .unwrap_or_default();

        // 語彙の索引 (05 §2.3)。DB との突き合わせは裏で行う。
        let (index, rebuild_index) = recall::open_index(store.data_root());
        // 単位の索引 (v0.6 の根、05 §2.5)。今の単位との比べは裏で行う。
        let unit_index = ledgers::unit_index::open(&store);

        let (events, rx) = mpsc::unbounded_channel();
        let (commands, mut cmd_rx) = mpsc::unbounded_channel();
        let points = Arc::new(points::Points::default());
        let inner = Arc::new(Inner {
            store,
            writer: handle,
            writer_thread: Mutex::new(Some(writer_thread)),
            conn: std::sync::RwLock::new((llm, server.clone(), cfg.model_name)),
            chat_model: recorded_chat.unwrap_or(connected),
            aux: Mutex::new(aux),
            memory_request_extra: cfg.memory.request_extra,
            reasoning_budget: cfg.memory.reasoning_budget,
            switches: cfg.memory.switches,
            learning_switches: cfg.memory.learning,
            ttft_watch: cfg.memory.ttft_watch,
            memory_shown: Mutex::new(None),
            aux_task: Mutex::new(None),
            sleep_task: Mutex::new(None),
            sleep: cfg.sleep,
            foreground: sleep::Foreground::default(),
            activity: Activity::new(),
            background_state: Mutex::new(evorag_types::api::BackgroundState::Idle),
            working: std::sync::atomic::AtomicBool::new(false),
            calib_failed_at: Mutex::new(None),
            calib_progress: Mutex::new(None),
            vectors: Mutex::new(None),
            vectors_opened: Mutex::new(None),
            index_lock: Arc::new(tokio::sync::Mutex::new(())),
            embed_skip: Mutex::new(std::collections::HashSet::new()),
            query_cache: Arc::new(recall::QueryCache::default()),
            rerank_cache: Arc::new(recall::RerankCache::default()),
            pre: precompute::Tasks::with_points(points.clone()),
            ledgers: Mutex::new(ledgers::State::default()),
            segment_keys: Mutex::new(ledgers::keys::State::default()),
            unit_keys: Mutex::new(ledgers::unit_keys::State::default()),
            index_marks: Mutex::new(ledgers::changed::Marks::default()),
            derive: Mutex::new(ledgers::derive::State::default()),
            profile: Mutex::new(profile::State::default()),
            facts_lock: Arc::new(tokio::sync::Mutex::new(())),
            forget_done: tokio::sync::Notify::new(),
            precompute: cfg.precompute,
            backoff: Mutex::new(std::collections::HashMap::new()),
            slow_rechecked: Mutex::new(std::collections::HashSet::new()),
            startup_done: std::sync::atomic::AtomicBool::new(false),
            pending_at_start: Mutex::new(None),
            pending_shown: Mutex::new((0, None)),
            aux_request_extra: cfg.aux_request_extra,
            background_checks: cfg.probe_models,
            threshold: Mutex::new(None),
            enum_threshold: Mutex::new(None),

            index,
            unit_index,
            unit_index_state: Mutex::new(ledgers::unit_index::State::default()),
            organize: Mutex::new(organize::State::default()),
            titles: Mutex::new(ledgers::titles::State::default()),
            title_keys: Mutex::new(ledgers::title_keys::State::default()),
            aliases: Mutex::new(aliases::State::default()),
            learning: Mutex::new(learning::State::default()),
            memory_enabled: cfg.memory_enabled,
            facts_key,
            clock: cfg.clock,
            ids: cfg.ids,
            events,
            state: Mutex::default(),
            tokens: TokenCache::default(),
            generation: cfg.generation,
            request_extra: cfg.request_extra,
            reserve: cfg.reserve_for_output,
            language,
            answer: Mutex::new(answer),
            backup_dir: cfg.backup_dir,
            config_file: cfg.config_file,
            probe: cfg.probe,
            background: Mutex::new(Vec::new()),
            cleanup_pending: std::sync::atomic::AtomicBool::new(false),
            shutting_down: std::sync::atomic::AtomicBool::new(false),
            cleanup_lock: Arc::new(tokio::sync::Mutex::new(())),
            fail_index_removal: std::sync::atomic::AtomicUsize::new(0),
            points,
            command_loop: Mutex::new(None),
            forget: Mutex::new(forgets::State::default()),
            forget_batch: Mutex::new(forgets::Batch::default()),
            forget_preview_seq: std::sync::atomic::AtomicU64::new(0),
        });
        // 試験のため: 起動の途中 (忘れるの当て直し) から観測の点を記録する (既定では無い)。
        if let Some(hook) = points::take_at_start(inner.store.data_root()) {
            inner.points.start(Some(hook));
        }
        // 忘れるの当て直し (04 §7.2 の「起動の順」): 書き手を作った後、照会と命令を受け付ける前。`Core` を返す
        // のはこの後なので、照会と命令は当て直しを終えてから届く。
        forgets::startup(&inner).await;
        let core = Self {
            inner,
            commands,
            clones: Arc::new(()),
        };
        let worker = core.inner.clone();
        let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut stop_rx => break,
                    cmd = cmd_rx.recv() => match cmd {
                        Some(cmd) => handle_command(&worker, cmd).await,
                        None => break,
                    },
                }
            }
        });
        *core
            .inner
            .command_loop
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((stop_tx, task));
        // 自動の退避: v0.1 は起動時と終了時の空き時間に作る (03 §7.1)。会話の邪魔をしないよう裏で。
        // 前の起動で終わらなかった退避の整理を続けてから、今日の退避を作る (03 §7.3)。
        let worker = core.inner.clone();
        let task = tokio::spawn(async move {
            // チャンクと語彙の索引を DB と突き合わせ、ベクトルの索引を開く (05 §2.2〜§2.4)。
            let gone = sync_chunks(&worker, rebuild_index).await;
            // 古い版で消した会話の派生の記録を、DB・索引・退避から除く (03 §4.2 の規則 12)。
            orphans::reconcile(&worker, gone).await;
            embedding::open(&worker).await;
            // 導出の指紋と一緒に記録した成分を今と比べる (v0.5 の根。合わなければ裏の処理で導き直す、04 §4)。
            let derived = ledgers::derive::check_at_start(&worker).await;
            // 区切りの鍵を索引に合わせる (v0.5 の根。前の起動の後に変わった区切りだけを入れ替える、04 §5.5)。合わ
            // なかったときも突き合わせ、前の起動の鍵を外す (区切りの鍵の手順は、導出が今の入力で済んでいなければ
            // 鍵をすべて外す。古い単位の private の印でふるった鍵を残さないため)。
            ledgers::keys::sync(&worker).await;
            // 単位の鍵も同じく合わせる (導出が今の入力で済んでいなければ、すべて外す、04 §5.5)。
            ledgers::unit_keys::sync(&worker).await;
            // 単位の索引も、世代の導出の指紋を今と比べて合わせる (合っていれば単位を読まない、05 §2.5)。
            ledgers::unit_index::sync(&worker).await;
            tracing::debug!(derived, "segment keys checked at startup");
            // プロファイルを作っておく (最初の応答の経路で数えないように、04 §5.4)。
            profile::prepare(&worker).await;
            // 前の起動で済まなかった整理の job (強制終了・索引や退避を除けなかった分) を続ける (04 §7.7 の 2・5)。
            run_cleanup_jobs(&worker).await;
            let done = worker.clone();
            let _ = tokio::task::spawn_blocking(move || backup_now(&worker)).await;
            done.startup_done
                .store(true, std::sync::atomic::Ordering::SeqCst);
            *done
                .pending_at_start
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(sleep::remaining_steps(&done));
            sleep::show_pending(&done);
            learning::startup(&done);
            done.activity.kick();
        });
        core.inner
            .background
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(task);
        tracing::info!(
            version = %core.inner.store.evorag_version(),
            model_key = %server.model_key,
            n_ctx = server.n_ctx,
            slots = server.total_slots,
            index = core.inner.index.is_some(),
            "core started"
        );
        core.inner.load_threshold();
        let memory = memory_role::resolve(&core.inner).0;
        *core
            .inner
            .memory_shown
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(memory);
        let report = StartReport {
            server,
            store: open_report,
            prompt_language: language,
            prompt_language_mismatch: cfg.prompt_language_explicit
                && language != cfg.prompt_language,
            location_warnings,
            chat_model_recorded,
            ignored_config,
            roles: role_infos,
            recorded_roles,
            memory,
            recall: core.inner.recall_state(),
            facts_disabled: core.inner.facts_key.problem(),
            forget_key_created: matches!(
                core.inner.facts_key,
                forget_key::FactsKey::Ready { created: true, .. }
            ),
            forget: forgets::status(&core.inner),
        };
        // 裏の処理 (04 §4)。利用者が操作していない間に、要る手順を動かす。
        let worker = core.inner.clone();
        let task = tokio::spawn(sleep::run(worker));
        *core
            .inner
            .sleep_task
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(task);
        if waiting {
            ensure_role_retry(&core.inner);
        }
        Ok((core, rx, report))
    }

    /// 命令を送る。結果はイベントで届く。
    pub fn command(&self, cmd: Command) {
        if matches!(cmd, Command::InputIdle { .. }) {
            self.inner
                .pre
                .asked
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let _ = self.commands.send(cmd);
    }

    /// 今の接続先の能力。
    pub fn server(&self) -> ServerInfo {
        self.inner.conn().1
    }

    /// 照会: セッションの一覧 (更新の新しい順)。
    pub fn sessions(&self, limit: usize) -> Vec<evorag_types::api::SessionView> {
        let Ok(rtx) = self.inner.store.read() else {
            return Vec::new();
        };
        evorag_memory::list_sessions(&rtx, limit)
            .unwrap_or_default()
            .iter()
            .map(views::session)
            .collect()
    }

    /// 照会: セッションのターン (元の順)。伏せ字と `[非表示]` の印の範囲を添える (04 §7.3)。
    /// 忘れるの指示と合わないターンは、本文を出さずに「確かめられない」とする (04 §7.2)。
    pub fn turns(&self, session: Id) -> Vec<evorag_types::api::TurnView> {
        let Ok(rtx) = self.inner.store.read() else {
            return Vec::new();
        };
        let hide = masking::Hide::load(&rtx, self.inner.language);
        evorag_memory::session_turns(&rtx, session)
            .unwrap_or_default()
            .iter()
            .map(|t| views::display(hide.as_ref(), t))
            .collect()
    }

    /// 試験のための注入: 全件の導出を、次の `failures` 回失敗させ、1 回の書き込みの依頼の操作の数を `ops_per_write`
    /// にし、次の導出の `stale_batch` 番目の依頼を書き手に前提の外れで断らせる (04 §5.3 の「単位の書き方」)。
    #[doc(hidden)]
    pub fn inject_derive(
        &self,
        failures: usize,
        ops_per_write: Option<usize>,
        stale_batch: Option<usize>,
    ) {
        ledgers::derive::inject(
            &self.inner,
            ledgers::derive::Injected {
                failures,
                ops_per_write,
                stale_batch,
            },
        );
    }

    /// 試験のための注入: 次の `n` 回、消した ID を索引から除くのを失敗させる (04 §7.7 の 2)。
    #[doc(hidden)]
    pub fn inject_index_removal_failure(&self, n: usize) {
        self.inner
            .fail_index_removal
            .store(n, std::sync::atomic::Ordering::SeqCst);
    }

    /// 済んでいない整理の job (索引と退避から消した ID を除く、04 §7.7 の 2・5) の数。`doctor` は `job` の
    /// 記録の数として報告する。
    pub fn pending_cleanup_jobs(&self) -> usize {
        let forget = self
            .inner
            .store
            .read()
            .map_or(0, |r| forgets::pending_backup_jobs(&r));
        pending_cleanup(&self.inner).len() + forget
    }

    /// 試験のため: 済んでいない整理の job と、裏の処理の手順の様子 (試験の失敗の知らせに載せる。待ち合わせ
    /// ([`Core::settle_background`]) は待たせている手順を残りに数えないので、整理の手順が失敗して待たされたのか、
    /// 待ち合わせの後に job が足されたのかを見分ける)。
    #[doc(hidden)]
    pub fn cleanup_report(&self) -> String {
        use std::sync::atomic::Ordering;
        let jobs: Vec<String> = pending_cleanup(&self.inner)
            .iter()
            .map(|j| {
                let kind = if j.backups {
                    "indexes+backups"
                } else {
                    "indexes"
                };
                format!("{kind} ({} ids)", j.ids.len())
            })
            .collect();
        let backup_jobs = self
            .inner
            .store
            .read()
            .map_or(0, |r| forgets::pending_backup_jobs(&r));
        let now = std::time::Instant::now();
        let backoff: Vec<String> = self
            .inner
            .backoff
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, until)| **until > now)
            .map(|(step, until)| format!("{step:?} for {:?}", *until - now))
            .collect();
        format!(
            "cleanup jobs {jobs:?}, forget backup jobs {backup_jobs}, cleanup flag {}, backing off {backoff:?}, \
             pending steps {:?}, working {}, startup done {}",
            cleanup_needed(&self.inner),
            sleep::pending_steps(&self.inner),
            self.inner.working.load(Ordering::SeqCst),
            self.inner.startup_done.load(Ordering::SeqCst),
        )
    }

    /// 忘れるの状態 (忘れるの指示と合わないターン、ジャーナルの書き直しの残り、04 §7.2)。状態の行に示す。
    pub fn forget_status(&self) -> ForgetStatus {
        forgets::status(&self.inner)
    }

    /// 試験のため: 索引を書き換える経路の鍵を取って持つ (落とすまで、忘れる・削除などがロックを待つ。忘れるの
    /// 途中の操作をまねる)。
    #[doc(hidden)]
    pub async fn hold_index_lock(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.inner.index_lock.clone().lock_owned().await
    }

    /// 試験のため: 観測の点 (`prefetch_stopped`・`commit`・`slot_erase:chat` など、`points.rs`) の記録を始める。
    /// `hook` があれば、点を通るたびにその場で呼ぶ (強制終了の注入では、止まって戻らなくてよい)。
    #[doc(hidden)]
    pub fn record_points(&self, hook: Option<PointHook>) {
        self.inner.points.start(hook);
    }

    /// 試験のため: 次にデータ根 `root` を開く起動で、起動の途中 (忘れるの当て直し) から観測の点を記録させる
    /// ([`Self::record_points`] と同じ。起動の後に `record_points` を呼べば、関数を差し替える)。
    #[doc(hidden)]
    pub fn record_points_at_start(root: &std::path::Path, hook: PointHook) {
        points::at_start(root, hook);
    }

    /// 試験のため: これまでに通った観測の点 (起きた順) を取り出して、記録を空にする。
    #[doc(hidden)]
    pub fn take_points(&self) -> Vec<&'static str> {
        self.inner.points.take()
    }

    /// 試験のため: `meta` の値 (導出の指紋など)。無い・読めなければ `None`。
    #[doc(hidden)]
    pub fn meta_value(&self, key: &str) -> Option<String> {
        self.inner.store.meta(key).ok().flatten()
    }

    /// 試験のため: 先読みした枠 (05 §4.5) の本文 (下書きと引用の枠。無ければ空)。
    #[doc(hidden)]
    pub fn prefetched_texts(&self) -> Vec<String> {
        self.inner.pre.texts()
    }

    /// 試験のための注入: 次のジャーナルの書き直しを、決まった点で失敗させる (09 §3.5)。
    #[doc(hidden)]
    pub fn inject_journal_rewrite_fault(&self, fault: evorag_store::RewriteFault) {
        self.inner.store.inject_journal_rewrite_fault(fault);
    }

    /// 試験のための注入: 次のジャーナルの書き込みを失敗させる (AC-FR-202-1)。
    #[doc(hidden)]
    pub fn inject_journal_failure(&self) {
        self.inner.store.fail_next_journal_append();
    }

    /// 試験のため: 裏の処理 (索引の更新・退避) が終わるまで待つ。
    #[doc(hidden)]
    pub async fn settle(&self) {
        loop {
            let tasks: Vec<_> = self
                .inner
                .background
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .drain(..)
                .collect();
            if tasks.is_empty() {
                return;
            }
            for t in tasks {
                let _ = t.await;
            }
        }
    }

    /// 試験のため: ターンの改訂の番号を 1 つ進める (伏せ字 (04 §7.3、M3.4) が本文を書き換えたことをまねる)。
    /// 伏せ字と同じく、事実を書く経路のロックの下で書く。書けたら `true`。
    #[doc(hidden)]
    pub async fn bump_turn_revision(&self, turn: Id) -> bool {
        let _lock = self.inner.facts_lock.lock().await;
        let Some(mut env) = read_env(&self.inner, evorag_memory::KIND_TURN, turn) else {
            return false;
        };
        let rev = evorag_memory::turn_rev(&env) + 1;
        env.updated_at = self.inner.clock.now();
        env.set_body(&serde_json::json!({ "rev": rev })).is_ok()
            && write(&self.inner, vec![WriteOp::Put(env)]).await.is_ok()
    }

    /// `/tokenize` を呼んだ回数 (キャッシュの試験のため)。
    pub fn tokenize_calls(&self) -> usize {
        self.inner.tokens.calls()
    }

    /// 記憶の機能 (区切りの呼び出し・導出・プロファイル) が使えるか。`memory.forget_key` が使えないときは止める
    /// (03 §3.1.1 のフェイルクローズ)。
    pub fn facts_enabled(&self) -> bool {
        self.inner.facts_key.key().is_some()
    }

    /// embed・rerank の役割が使える (記録と同じモデルに繋がっている) か (06 §3)。
    pub fn role_ready(&self, role: &str) -> bool {
        self.inner
            .aux
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|a| a.role == role)
            .and_then(roles::AuxRole::ready_client)
            .is_some()
    }

    /// 区切りの呼び出し (B2) を出す先 (memory の役割と縮退、06 §2.1)。
    pub fn memory_route(&self) -> MemoryRoute {
        memory_role::resolve(&self.inner).1
    }

    /// memory の役割の状態 (状態の行、06 §2.1)。
    pub fn memory_state(&self) -> MemoryState {
        memory_role::resolve(&self.inner).0
    }

    /// 試験のため: 記録した台帳 (区切りの呼び出しのもの。記録の ID と本体、ID の順)。
    #[doc(hidden)]
    pub fn ledger_bodies(&self) -> Vec<(Id, evorag_memory::LedgerBody)> {
        let mut out = Vec::new();
        if let Ok(r) = self.inner.store.read() {
            let _ = r.for_each(evorag_memory::KIND_PROPOSAL, |x| {
                if let Read::Ok(e) = x
                    && let Some(evorag_memory::LedgerRead::Segment(b)) =
                        evorag_memory::read_ledger(&e)
                {
                    out.push((e.id, *b));
                }
                true
            });
        }
        out.sort_by_key(|(id, _)| *id);
        out
    }

    /// 試験のため: 種類 `kind` の読める記録 (ID の順。事例の走らせる側が、置き場所の状態を比べる、09 §3.5.2)。
    #[doc(hidden)]
    pub fn records(&self, kind: &str) -> Vec<evorag_store::Envelope> {
        let mut out = Vec::new();
        if let Ok(r) = self.inner.store.read() {
            let _ = r.for_each(kind, |x| {
                if let Read::Ok(e) = x {
                    out.push(e);
                }
                true
            });
        }
        out.sort_by_key(|e| e.id);
        out
    }

    /// 試験のため: 次のターンに置くプロファイルの単位の ID (行の順、04 §5.4)。置けるものが無ければ `None`、作れたが
    /// 行が無ければ空。
    #[doc(hidden)]
    pub async fn profile_units(&self) -> Option<Vec<Id>> {
        profile::current_units(&self.inner).await
    }

    /// 試験のため: 語彙の索引に入れた単位の鍵の本文 (「属性 値」、単位の ID の順、04 §5.5)。
    #[doc(hidden)]
    pub fn indexed_unit_key_texts(&self) -> Vec<String> {
        self.indexed_unit_keys()
            .into_iter()
            .filter_map(|id| ledgers::unit_keys::indexed_text_all(&self.inner, id))
            .collect()
    }

    /// 試験のため: 呼び直すかの判定 (04 §5.2.1 の `needs_call`) が真の区切りの ID (何も書かない)。
    #[doc(hidden)]
    pub fn segments_to_call(&self) -> Vec<Id> {
        ledgers::segments_to_call(&self.inner)
    }

    /// 終了の通知のため (07 §2.1、v0.5): 残りの区切りの数 (`evorag sleep` の残りの区切りの数と同じ数え方)。区切りの
    /// 呼び出しを出さない (起動時の突き合わせの前・呼ぶ先が無い・`memory.forget_key` が使えない・
    /// 続けての失敗で止めた) とき、呼ぶ区切りが無いときは `None`。状態の行に出した後に会話・指示・呼ぶ先が変わって
    /// いなければ、その数を使い (読み直さない)、変わっていれば全区切りを読んで数え直す (話し終えてすぐ閉じたときに、
    /// 裏の処理がまだ数えていない区切りを落とさないため)。`memory.sleep_time` は見ない (裏の処理を切っていても、
    /// 区切りは `evorag sleep` で済ませられるため)。
    pub fn pending_segments(&self) -> Option<u32> {
        if !self
            .inner
            .startup_done
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return None;
        }
        ledgers::pending_segments(&self.inner)
    }

    /// 試験のため: 語彙の索引に入っている文書の ID (チャンク・鍵の項目)。
    #[doc(hidden)]
    pub fn lexical_ids(&self) -> std::collections::HashSet<Id> {
        self.inner
            .index
            .as_deref()
            .map(|ix| ix.snapshot().ids_where(|_| true))
            .unwrap_or_default()
    }

    /// 試験のため: 記録した区切り (本体、ID の順)。
    #[doc(hidden)]
    pub fn segment_bodies(&self) -> Vec<evorag_memory::SegmentBody> {
        let mut out = Vec::new();
        if let Ok(r) = self.inner.store.read() {
            let _ = r.for_each(evorag_memory::KIND_SEGMENT, |x| {
                if let Read::Ok(e) = x
                    && let Ok(b) = e.body_as::<evorag_memory::SegmentBody>()
                {
                    out.push(b);
                }
                true
            });
        }
        out
    }

    /// 試験のため: 索引に入れた区切りの鍵 (区切りの ID と鍵の文字列。区切りの ID の順、04 §5.5)。語彙の索引にある
    /// 区切りだけ。
    #[doc(hidden)]
    pub fn indexed_segment_keys(&self) -> Vec<(Id, Vec<String>)> {
        let in_lex = self
            .inner
            .index
            .as_deref()
            .map(|ix| ix.snapshot().ids_where(recall::is_segment_key))
            .unwrap_or_default();
        ledgers::keys::snapshot_all(&self.inner)
            .into_iter()
            .filter(|(id, _)| in_lex.contains(id))
            .collect()
    }

    /// 試験のため: 区切りの鍵と単位の鍵の指紋のファイル (04 §5.5 の「変わった分だけ読む」の読む側)。
    #[doc(hidden)]
    pub fn key_fingerprints(&self) -> KeyFingerprints {
        ledgers::changed::fingerprints(self.inner.store.data_root())
    }

    /// 試験のため: 単位の索引の今の世代に入っている単位 (世代が無ければ `None`、05 §2.5)。
    #[doc(hidden)]
    pub fn unit_index_units(&self) -> Option<std::collections::BTreeSet<Id>> {
        let g = self.inner.unit_index.as_ref()?.current()?;
        Some(g.units().into_iter().collect())
    }

    /// 試験のため: 単位の索引の今の世代でベクトルの行を持つ単位と、埋め込みの model_key (世代が無ければ `None`、
    /// 05 §2.5)。
    #[doc(hidden)]
    pub fn unit_index_vectors(&self) -> Option<(std::collections::BTreeSet<Id>, Option<String>)> {
        let g = self.inner.unit_index.as_ref()?.current()?;
        Some((
            g.vector_units().into_iter().collect(),
            g.embed_key().map(str::to_owned),
        ))
    }

    /// 試験のため: 語彙の索引に入れた見出しの鍵 (群の ID と見出し。このプロセスで入れていなければ見出しは空、
    /// 04 §5.7)。
    #[doc(hidden)]
    pub fn indexed_title_keys(&self) -> Vec<(Id, String)> {
        let in_lex = self
            .inner
            .index
            .as_deref()
            .map(|ix| ix.snapshot().ids_where(recall::is_title_key))
            .unwrap_or_default();
        let known = ledgers::title_keys::indexed(&self.inner);
        let mut out: Vec<(Id, String)> = in_lex
            .into_iter()
            .map(|id| (id, known.get(&id).cloned().unwrap_or_default()))
            .collect();
        out.sort();
        out
    }

    /// 試験のため: 語彙の索引に入れた単位の鍵の単位の ID (ID の順、04 §5.5)。
    #[doc(hidden)]
    pub fn indexed_unit_keys(&self) -> Vec<Id> {
        let in_lex = self
            .inner
            .index
            .as_deref()
            .map(|ix| ix.snapshot().ids_where(recall::is_unit_key))
            .unwrap_or_default();
        let mut ids: Vec<Id> = in_lex.into_iter().collect();
        ids.sort();
        ids
    }

    /// 試験のため: 今の埋め込みのモデルのベクトルの索引に行のある単位 (単位の鍵の行、04 §5.5)。
    #[doc(hidden)]
    pub fn vector_unit_keys(&self) -> std::collections::HashSet<Id> {
        embedding::current(&self.inner)
            .map(|(_, ix)| {
                ix.snapshot()
                    .ids_where(|r| r.session == recall::UNIT_KEY_SESSION)
            })
            .unwrap_or_default()
    }

    /// 試験のため: 今の埋め込みのモデルのベクトルの索引に行のある区切り (区切りの鍵の行、04 §5.5)。
    #[doc(hidden)]
    pub fn vector_segment_keys(&self) -> std::collections::HashSet<Id> {
        embedding::current(&self.inner)
            .map(|(_, ix)| {
                ix.snapshot()
                    .ids_where(|r| r.session == recall::SEGMENT_KEY_SESSION)
            })
            .unwrap_or_default()
    }

    /// 試験のため: 問い `text` を埋め込みのモデルで埋め込み、今の世代のベクトルの索引の区切りの鍵の行と比べた値
    /// (区切りの ID と値。値の高い順)。埋め込みのモデルか索引が無ければ空。
    #[doc(hidden)]
    pub async fn segment_key_vector_hits(&self, text: &str) -> Vec<(Id, f32)> {
        let (Some((client, _)), Some((_, ix))) = (
            embedding::embedder(&self.inner),
            embedding::current(&self.inner),
        ) else {
            return Vec::new();
        };
        let Ok(mut out) = client.embed(&[text.to_owned()]).await else {
            return Vec::new();
        };
        let Some(q) = out.pop() else {
            return Vec::new();
        };
        ix.snapshot()
            .search(&q, 50, &|r| r.session != recall::SEGMENT_KEY_SESSION)
            .into_iter()
            .map(|(r, v)| (r.id, v))
            .collect()
    }

    /// 試験のため: 区切りの呼び出し (B2) の手順の数 (このプロセスの間。04 §5.2.1)。
    #[doc(hidden)]
    pub fn ledger_stats(&self) -> LedgerStats {
        ledgers::stats(&self.inner)
    }

    /// B2 の呼ぶ側と試験のため: 設定した memory のサーバに繋がらなかった。繋がるまで chat で代行し、30 秒ごとに
    /// 試し直す (06 §3 の表)。
    #[doc(hidden)]
    pub fn memory_unreachable(&self) {
        memory_role::mark_unreachable(&self.inner);
    }

    /// 利用者が操作した (キー入力、発話の送信)。動いている裏の処理を止め、アイドルの判定を始め直す (04 §4)。
    pub fn touch(&self) {
        self.inner.activity.touch();
    }

    /// 試験のため: ストアを持ったまま `d` の間走り続ける、切り離した仕事を 1 つ出す (落とせない `spawn_blocking` の
    /// 読み取りの代わり。終了のときに、その仕事がストアとデータ根のロックを手放すまで待つことを確かめる)。
    #[doc(hidden)]
    pub fn spawn_detached_reader(&self, d: std::time::Duration) {
        let inner = self.inner.clone();
        drop(tokio::task::spawn_blocking(move || {
            let _read = inner.store.read();
            std::thread::sleep(d);
        }));
    }

    /// 試験のため: [`Self::spawn_detached_reader`] の、`Inner` を持たずにストアの写しだけを持つ形 (ジャーナルの
    /// 書き直しの読み取りなど。終了のときに、この仕事も待つことを確かめる)。
    #[doc(hidden)]
    pub fn spawn_detached_store_reader(&self, d: std::time::Duration) {
        let store = self.inner.store.clone();
        drop(tokio::task::spawn_blocking(move || {
            let _read = store.read();
            std::thread::sleep(d);
        }));
    }

    /// 利用者が画面の外で入力している (外部のエディタ) 間は、裏の処理を出さない (06 §4)。
    pub fn hold(&self, on: bool) {
        self.inner
            .activity
            .held
            .store(on, std::sync::atomic::Ordering::SeqCst);
        self.inner.activity.touch();
    }

    /// 試験のため: 先に済ませる処理 (05 §4.5) が終わるまで待つ (10 秒で終わらなければ panic する)。
    #[doc(hidden)]
    pub async fn settle_precompute(&self) {
        for _ in 0..500 {
            if !self.inner.pre.busy() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("precompute did not settle within 10 seconds");
    }

    /// 評価のため (09 §5.2): セッション `session` で `query` を問うたときの、リランクの前の上位 `limit` 往復
    /// (各往復のターンの ID)。
    #[doc(hidden)]
    pub async fn eval_exchanges(&self, session: Id, query: &str, limit: usize) -> Vec<Vec<Id>> {
        recall::eval_exchanges(
            &self.inner.store,
            self.inner.index.as_deref(),
            session,
            query,
            self.inner.vector_query().as_ref(),
            limit,
            units_check(&self.inner).as_ref(),
        )
        .await
    }

    /// 試験のため: 帯の往復の詳細と同じ経路で読んだ、往復 `target` の本文 (`[非表示]` の置き換えの後、05 §5.2)。
    #[doc(hidden)]
    pub fn masked_exchange(&self, target: Id) -> Option<Vec<String>> {
        recall::exchange_turns(&self.inner.store, target, self.inner.language)
            .map(|ts| ts.into_iter().map(|t| t.body.text).collect())
    }

    /// 試験のため: ターンの本体 (添えたもの・観測値を見る)。
    #[doc(hidden)]
    pub fn turn_body(&self, turn: Id) -> Option<evorag_memory::TurnBody> {
        read_env(&self.inner, evorag_memory::KIND_TURN, turn)
            .and_then(|e| e.body_as::<evorag_memory::TurnBody>().ok())
    }

    /// 試験のため: 待たせている裏の処理の手順 (終えたのにまだ要る手順と、応答のスロットの空きを待つ手順。sleep.rs の
    /// `BACKOFF` と `SLOT_RECHECK`) を、待たずに次の見直しで試し直させる。
    #[doc(hidden)]
    pub fn retry_background_now(&self) {
        self.inner
            .backoff
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.inner.activity.kick();
    }

    /// 試験のため: 裏の処理の要る手順が無くなるまで待つ (60 秒で終わらなければ panic する)。落ち着けばすぐに
    /// 返るので、上限は止まった試験を見つけるためだけのもの。混んだ CI の Windows の実行機では、埋め込み・
    /// 退避・導出の手順が 10 秒を越えて落ちることが続いたので、10 秒から上げた (2026-12-01)。
    #[doc(hidden)]
    pub async fn settle_background(&self) {
        self.settle_background_within(std::time::Duration::from_secs(60))
            .await;
    }

    /// 試験のため: 裏の処理の要る手順が無くなるまで、`limit` まで待つ (実際のサーバを使う試験)。起動の後の
    /// 裏の task (索引の突き合わせ・ベクトルの索引を開く) を終えるまでは、手順が要るかを決められない
    /// (埋め込みなどは、その前は「要らない」と見える) ので、それも待つ。
    #[doc(hidden)]
    pub async fn settle_background_within(&self, limit: std::time::Duration) {
        use std::sync::atomic::Ordering;
        let rounds = (limit.as_millis() / 20).max(1);
        for _ in 0..rounds {
            if self.inner.startup_done.load(Ordering::SeqCst) && sleep::settled(&self.inner) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!(
            "background work did not settle within {limit:?}: startup done {}, {:?}",
            self.inner.startup_done.load(Ordering::SeqCst),
            sleep::pending_steps(&self.inner)
        );
    }

    /// 試験のため: 較正が終わるまで待つ。
    #[doc(hidden)]
    pub async fn settle_calibration(&self) {
        self.settle_background().await;
    }

    /// 今のリランカーのしきい値の記録 (05 §3.7)。
    pub fn threshold(&self) -> Option<evorag_memory::ThresholdBody> {
        self.inner
            .threshold
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 試験のため: 今の列挙用のしきい値の記録 (05 §3.7)。
    #[doc(hidden)]
    pub fn enum_threshold(&self) -> Option<evorag_memory::ThresholdBody> {
        self.inner
            .enum_threshold
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 試験のため: 点検が終わるまで待つ。
    #[doc(hidden)]
    pub async fn settle_probe(&self) {
        self.settle_background().await;
    }

    /// 保存した点検の結果 (今のモデルの分、06 §3.3)。
    pub fn probe_result(&self, role: &str) -> Option<evorag_memory::ModelProbeBody> {
        let (model_key, build_info) = match role {
            evorag_memory::ROLE_CHAT => {
                let s = self.inner.conn().1;
                (s.model_key, s.build_info)
            }
            _ => {
                let aux = self.inner.aux.lock().unwrap_or_else(|e| e.into_inner());
                let a = aux.iter().find(|a| a.role == role)?;
                match &a.state {
                    roles::RoleState::Ready(o) => (o.model_key.clone(), o.build_info.clone()),
                    _ => return None,
                }
            }
        };
        let rtx = self.inner.store.read().ok()?;
        evorag_memory::load_probe(&rtx, role, &model_key, &build_info)
            .ok()
            .flatten()
            .map(|(_, b)| b)
    }

    /// 試験のため: 繋がらない役割を、待たずに今すぐ試し直す (06 §3)。まだ繋がらない役割があれば `true`。
    #[doc(hidden)]
    pub async fn recheck_roles(&self) -> bool {
        recheck_roles(&self.inner).await
    }

    /// 終了する。生成中なら中断として書き、書き手の待ち行列の会話の追記を書き切ってから戻る (02 §5)。
    /// 戻った後、ほかに複製した `Core` が無ければ、データ根のロックも外れている。
    pub async fn shutdown(self) {
        // 退避の整理を、次の退避に移る前に止めさせる (終わるまで待たせない。job から次の起動で続ける)。
        self.inner
            .shutting_down
            .store(true, std::sync::atomic::Ordering::SeqCst);
        // 新しい命令を受け付けない (処理中の命令は終わるまで待つ)。
        let command_loop = self
            .inner
            .command_loop
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some((stop, task)) = command_loop {
            let _ = stop.send(());
            let _ = task.await;
        }
        // 前景の実行は、落とさずに止めさせてから待つ (止めた区切りの呼び出しの台帳を書かせる、04 §5.2.1 の「止められた
        // とき」)。
        if let Some(t) = self.inner.foreground.take_task() {
            self.inner.activity.touch();
            let _ = t.await;
        }
        for slot in [&self.inner.aux_task, &self.inner.sleep_task] {
            let t = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(t) = t {
                t.abort();
                // 落ちるまで待つ (task が持つストアとデータ根のロックを、戻る前に手放すため)。
                let _ = t.await;
            }
        }
        // 落とされない保存 (埋め込み) が終わるのを待つ (書き手を止める前に、ストアを手放させるため)。
        drop(self.inner.index_lock.lock().await);
        // 落とされない書き込みの経路の保存 (台帳・単位) も同じく待つ。
        drop(self.inner.facts_lock.lock().await);
        // 落とされない整理 (索引と退避から消した ID を除く) も待つ。
        drop(self.inner.cleanup_lock.lock().await);
        let running = {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.running.take()
        };
        if let Some(mut r) = running {
            if let Some(c) = r.cancel.take() {
                let _ = c.send(Cancel::Shutdown);
            }
            let _ = r.task.await;
        }
        for t in self.inner.pre.stop() {
            let _ = t.await;
        }
        let background: Vec<_> = self
            .inner
            .background
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect();
        for t in background {
            let _ = t.await;
        }
        // 今日の退避がまだなら作る (読み取りのトランザクションで写すので、書き手と並んでよい)。
        let worker = self.inner.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if enough_space(&worker) {
                let _ = worker.store.daily_backup(worker.backup_dir.as_deref());
            }
        })
        .await;
        self.inner.writer.shutdown();
        let thread = self
            .inner
            .writer_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(t) = thread {
            let _ = tokio::task::spawn_blocking(move || t.join()).await;
        }
        // 止めた手順の中の切り離した仕事 (落とせない `spawn_blocking` の読み取りなど) が `Inner` の写しを持っている
        // 間は、ストアとデータ根のロックが残る。戻る前に手放すため、写しが無くなるまで待つ (待ちすぎないように上限を
        // 置く。上限を過ぎたら、仕事が終わったときに手放される)。呼び手が持つ `Core` の複製の分は待たない (複製を
        // 落とすまでストアは残る)。
        // `Inner` を持たずにストアの写し (`Arc<Store>`) だけを持つ仕事 (ジャーナルの書き直しの読み取りなど) も、
        // ロックを残すので待つ。書き手のスレッドは上で止めてあるので、残るストアの写しは `Inner` の分だけになる。
        let started = std::time::Instant::now();
        let background = |core: &Self| {
            Arc::strong_count(&core.inner).saturating_sub(Arc::strong_count(&core.clones))
                + Arc::strong_count(&core.inner.store).saturating_sub(1)
        };
        while background(&self) > 0 {
            if started.elapsed() >= SHUTDOWN_RELEASE_WAIT {
                tracing::warn!(
                    refs = background(&self),
                    "background work still holds the store; the data root lock is released when it ends"
                );
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
}

/// 終了のときに、切り離した仕事がストアを手放すのを待つ上限 ([`Core::shutdown`])。
const SHUTDOWN_RELEASE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

impl Inner {
    /// 今の接続先と能力と名前の写し。
    fn conn(&self) -> (Arc<dyn LlmClient>, ServerInfo, String) {
        self.conn.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// 過去の応答で最も多く使われたモデル (記録の無いデータ根で、初めて記録するときに比べる、06 §3.1)。
fn most_used_model_key(store: &Store) -> Option<String> {
    let rtx = store.read().ok()?;
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let _ = rtx.for_each(evorag_memory::KIND_TURN, |r| {
        if let Read::Ok(e) = r
            && let Ok(b) = e.body_as::<evorag_memory::TurnBody>()
            && let Some(k) = b.model_key
        {
            *counts.entry(k).or_default() += 1;
        }
        true
    });
    counts.into_iter().max_by_key(|(_, n)| *n).map(|(k, _)| k)
}

/// 読んで無視した設定のうち、前に知らせていない (内容が変わった) キー。知らせたことを記録する。
fn ignored_config_notices(
    store: &Store,
    handle: &evorag_store::WriterHandle,
    ignored: &[(String, String)],
    clock: &dyn Clock,
    ids: &dyn IdGen,
) -> Vec<String> {
    let current = store
        .read()
        .ok()
        .and_then(|r| evorag_memory::load_settings(&r).ok())
        .unwrap_or_default();
    let seen = current
        .by_name
        .get(evorag_memory::SETTING_IGNORED_CONFIG)
        .map(|s| s.body.value.clone())
        .unwrap_or_default();
    let value = ignored
        .iter()
        .map(|(k, h)| format!("{k}={h}"))
        .collect::<Vec<_>>()
        .join(";");
    let fresh: Vec<String> = ignored
        .iter()
        .filter(|(k, h)| !seen.split(';').any(|e| e == format!("{k}={h}")))
        .map(|(k, _)| k.clone())
        .collect();
    if value != seen && !(value.is_empty() && seen.is_empty()) {
        let w = Writes { clock, ids };
        if let Ok(ops) = w.set_setting(&current, evorag_memory::SETTING_IGNORED_CONFIG, &value) {
            let _ = handle.submit_wait(WriteRequest::conversation(ops));
        }
    }
    fresh
}

/// まだ点検していないモデル (役割・model_key・`build_info` ごと) と、点検し直すモデル ([`probe_due`]) を点検して
/// 保存する (06 §3.3、裏の処理の手順)。
/// 使えない機能が見つかれば知らせる。chat の点検は、裏の処理と同じく最後のスロットを使う (06 §4)。
/// 役割ごとに保存するので、途中で落とされても、済んだ役割は次の機会に飛ばす。
pub(crate) async fn probe_unprobed(inner: &Arc<Inner>) {
    for (role, client, key, build, slot) in probe_targets(inner) {
        let old = inner
            .store
            .read()
            .ok()
            .and_then(|r| evorag_memory::load_probe(&r, role, &key, &build).ok())
            .flatten();
        if old.as_ref().is_some_and(|(_, p)| !probe_due(inner, p)) {
            continue;
        }
        // 速さで使えない記録を、起動の後に 1 度だけ測り直す (06 §3.3 の「速さの値を測り直す条件」)。
        let slow_recheck = old
            .as_ref()
            .is_some_and(|(_, p)| probe_fresh(inner, p) && slow_unchecked(inner, p));
        let mut body = match role {
            evorag_memory::ROLE_CHAT => {
                probe::chat(
                    &*client,
                    &key,
                    &build,
                    &inner.aux_request_extra,
                    slot,
                    inner.reasoning_budget,
                )
                .await
            }
            evorag_memory::ROLE_EMBED => probe::embed(&*client, &key, &build).await,
            evorag_memory::ROLE_MEMORY => {
                probe::memory(
                    &*client,
                    &key,
                    &build,
                    &inner.memory_request_extra,
                    slot,
                    inner.reasoning_budget,
                )
                .await
            }
            _ => probe::rerank(&*client, &key, &build).await,
        };
        // v0.5 の根の chat と memory は、B2 の型で小さな固定の区切りを呼ぶ (06 §3.3)。
        if inner.store.is_v05_root() && probes_b2(role) {
            probe::add_b2(
                &mut body,
                &*client,
                inner.probe_extra(role),
                slot,
                inner.language,
                inner.reasoning_budget,
            )
            .await;
        }
        tracing::info!(
            role,
            prompt_tps = body.prompt_tps,
            gen_tps = body.gen_tps,
            structured_ok = body.structured_ok,
            thinking_off = body.thinking_off,
            thinking = ?body.thinking,
            b2_reasoning = body.b2_reasoning,
            dims = body.dims,
            embed_ms = body.embed_ms,
            rerank6_ms = body.rerank6_ms,
            failed = body.error.is_some(),
            "model probed"
        );
        if slow_recheck {
            inner
                .slow_rechecked
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(slow_key(&body));
            // 測れなかった (繋がらない・答えが読めない) ときは、遅さの記録を残す (失敗の記録で置き換えて、遅い
            // リランカーを使い始めないため)。次の起動で測り直す。
            if body.rerank6_ms.is_none() {
                tracing::warn!(role, error = ?body.error, "the slow model could not be measured again; its record is kept");
                continue;
            }
        }
        // 型縛りの確かめが接続の失敗や締切切れで終わったものは保存せず、次の機会に点検し直す (06 §3.3 の例外)。
        if !probe::worth_saving(&body) || b2_unfinished(inner, &body) {
            tracing::warn!(role, "the model probe did not finish; it is retried later");
            continue;
        }
        // 保存と知らせは、落とされない task で行う (記録だけが残って、知らせが出ないことが無いように)。
        let worker = inner.clone();
        let old = old.map(|(e, _)| e);
        let _ =
            tokio::spawn(async move { save_probe_result(&worker, role, old, body).await }).await;
    }
}

/// 保存した点検の結果を、点検し直さずに使えるか (06 §3.3)。v0.3 までの思考を切れなかった chat の結果と、今と
/// 違う要求の付け足し (v0.6 から思考の予算を含む) で点検した chat・memory の結果と、v0.5 までの点検で通らなかった
/// chat・memory の結果 (思考の分け方が無い、06 §3.3 の「v0.5 の点検の結果」) は、点検し直す。
pub(crate) fn probe_fresh(inner: &Inner, p: &evorag_memory::ModelProbeBody) -> bool {
    !probe::needs_retry(p, &inner.aux_request_extra)
        && !probe::unclassified(p)
        && probe::is_current(p, inner.probe_extra(&p.role), inner.reasoning_budget)
        && !b2_unfinished(inner, p)
}

/// 保存した点検の結果を、点検し直すか (06 §3.3)。点検し直す結果 ([`probe_fresh`] でないもの) と、速さで使えない
/// 結果のうち、このプロセスでまだ測り直していないもの (「速さの値を測り直す条件」、OQ-57 の 7)。
fn probe_due(inner: &Inner, p: &evorag_memory::ModelProbeBody) -> bool {
    !probe_fresh(inner, p) || slow_unchecked(inner, p)
}

/// 速さで使えない点検の結果 (rerank の `rerank_slow`) で、このプロセスでまだ測り直していないか (起動のたびに、起動の
/// 後の点検で 1 度だけ測り直す、06 §3.3 の「速さの値を測り直す条件」)。速い記録のまま遅くなったときは測り直さない
/// (応答の経路のリランクの締切が要求ごとに縮退させる)。
fn slow_unchecked(inner: &Inner, p: &evorag_memory::ModelProbeBody) -> bool {
    p.role == evorag_memory::ROLE_RERANK
        && recall_rerank_top(p.rerank6_ms).is_none()
        && !inner
            .slow_rechecked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&slow_key(p))
}

fn slow_key(p: &evorag_memory::ModelProbeBody) -> (String, String, String) {
    (p.role.clone(), p.model_key.clone(), p.build_info.clone())
}

/// 点検で測った往復 6 件のリランクの時間から、応答の経路でリランクする往復の数 (05 §3.4・§3.5)。締切を超えるときは
/// 往復の数を減らし、3 件でも超えるなら `None` (リランクしない、`rerank_slow`)。測っていなければ既定の数。
fn recall_rerank_top(rerank6_ms: Option<u32>) -> Option<usize> {
    let deadline = recall::RERANK_DEADLINE.as_millis() as f64;
    match rerank6_ms {
        Some(ms) if f64::from(ms) > deadline => {
            let n = (deadline / (f64::from(ms) / 6.0)).floor() as usize;
            (n >= 3).then_some(n)
        }
        _ => Some(evorag_retrieval::calibrate::TOP),
    }
}

/// B2 の型で点検する役割か (06 §3.3、v0.5 の根の chat と memory)。
fn probes_b2(role: &str) -> bool {
    role == evorag_memory::ROLE_CHAT || role == evorag_memory::ROLE_MEMORY
}

/// v0.5 の根で、B2 の型の点検の結果が出ていない chat・memory の点検か (保存せず、保存したものは点検し直す。B2 の型の
/// 点検を足す前の結果と、繋がらない・締切切れで終わった点検、06 §3.3)。
fn b2_unfinished(inner: &Inner, p: &evorag_memory::ModelProbeBody) -> bool {
    inner.store.is_v05_root() && probes_b2(&p.role) && p.b2_ok.is_none()
}

impl Inner {
    /// 役割の点検に渡す要求の付け足し (chat は `llm.chat.aux_request_extra`、memory は `llm.memory.request_extra`)。
    pub(crate) fn probe_extra(&self, role: &str) -> &evorag_llm::RequestExtra {
        static NONE: std::sync::OnceLock<evorag_llm::RequestExtra> = std::sync::OnceLock::new();
        match role {
            evorag_memory::ROLE_CHAT => &self.aux_request_extra,
            evorag_memory::ROLE_MEMORY => &self.memory_request_extra,
            _ => NONE.get_or_init(evorag_llm::RequestExtra::new),
        }
    }
}

/// 点検の結果を保存し、使えない機能が見つかれば知らせる。
async fn save_probe_result(
    inner: &Arc<Inner>,
    role: &'static str,
    old: Option<Envelope>,
    body: evorag_memory::ModelProbeBody,
) {
    {
        if let Ok(ops) = writes(inner).save_probe(old.as_ref(), &body) {
            let _ = write_derived(inner, ops).await;
        }
        let found = probe::issues(&body);
        if !found.is_empty() {
            emit(
                inner,
                Event::ProbeIssues {
                    role: role.to_owned(),
                    thinking_not_off: found.contains(&probe::ProbeIssue::ThinkingNotOff),
                    structured_broken: found.contains(&probe::ProbeIssue::StructuredBroken),
                },
            );
        }
        // 点検の結果で、区切りの呼び出しを出す先が変わりうる (縮退・止める、06 §2.1)。点検の知らせを出したときは、
        // 状態の変化の知らせを重ねない。区切りの手順は呼ぶ先を選び直す (導出と区切りの鍵の使う台帳も選び直す)。
        ledgers::touch(inner);
        ledgers::derive::touch(inner);
        ledgers::keys::touch(inner);
        memory_role::refresh_after_probe(inner, !found.is_empty());
    }
}

/// 繋がらない役割を試し直す (06 §3)。繋がったら記録と照合し、記録が無ければ記録する。
/// まだ繋がらない役割があれば `true`。
async fn recheck_roles(inner: &Arc<Inner>) -> bool {
    let waiting: Vec<(
        usize,
        Arc<dyn LlmClient>,
        Option<evorag_memory::ModelOrigin>,
    )> = inner
        .aux
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .enumerate()
        .filter(|(_, a)| matches!(a.state, roles::RoleState::Waiting))
        .filter_map(|(i, a)| Some((i, a.client.clone()?, a.recorded.clone())))
        .collect();
    let mut still = false;
    for (i, client, recorded) in waiting {
        let checked = roles::check(&*client, recorded.as_ref()).await;
        let mut recorded_now = false;
        let state = match checked {
            roles::Checked::Waiting => {
                still = true;
                continue;
            }
            roles::Checked::Mismatch(o) => roles::RoleState::Mismatch(o),
            roles::Checked::Ready {
                origin,
                record,
                slots,
            } => {
                inner.aux.lock().unwrap_or_else(|e| e.into_inner())[i].slots = slots;
                if record {
                    let role = inner.aux.lock().unwrap_or_else(|e| e.into_inner())[i].role;
                    let bindings = inner
                        .store
                        .read()
                        .ok()
                        .and_then(|r| evorag_memory::load_bindings(&r).ok())
                        .unwrap_or_default();
                    let ops = writes(inner).bind_model(&bindings, role, origin.clone());
                    let written = match ops {
                        Ok(ops) => write(inner, ops).await.is_ok(),
                        Err(_) => false,
                    };
                    if !written {
                        // 記録できなければ、使わずに次の機会に試す。
                        still = true;
                        continue;
                    }
                    recorded_now = true;
                }
                roles::RoleState::Ready(origin)
            }
        };
        let info = {
            let mut aux = inner.aux.lock().unwrap_or_else(|e| e.into_inner());
            if let roles::RoleState::Ready(o) = &state
                && recorded_now
            {
                aux[i].recorded = Some(o.clone());
            }
            aux[i].state = state;
            aux[i].info()
        };
        let rerank_ready =
            info.role == evorag_memory::ROLE_RERANK && info.status == RoleStatus::Ready;
        if info.role == evorag_memory::ROLE_EMBED && info.status == RoleStatus::Ready {
            embedding::open(inner).await;
            inner.activity.kick();
        }
        if info.role == evorag_memory::ROLE_MEMORY && info.status == RoleStatus::Ready {
            // 点検と区切りの呼び出しを、次の機会に memory で行う。
            inner.activity.kick();
        }
        emit(inner, Event::RoleChanged { info, recorded_now });
        if rerank_ready {
            inner.load_threshold();
            emit(
                inner,
                Event::RecallStatus {
                    state: inner.recall_state(),
                },
            );
            inner.activity.kick();
        }
    }
    memory_role::refresh(inner);
    still
}

/// 繋がらない役割を 30 秒ごとに試し直す task を、動いていなければ始める (06 §3 の表)。
///
/// task が抜けるかの判定と、ここでの起動の判定は、同じ `aux_task` の鍵の中で行う。役割を接続待ちに戻す側は、
/// 状態を書いてからここを呼ぶ。task は、鍵を取ってから接続待ちの役割が無いことを確かめて `aux_task` を空に
/// して抜けるので、抜けかけの task に頼って再試行の task が無いまま接続待ちになることは無い。
fn ensure_role_retry(inner: &Arc<Inner>) {
    let mut slot = inner.aux_task.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_some() {
        return;
    }
    let worker = inner.clone();
    *slot = Some(tokio::spawn(async move {
        loop {
            tokio::time::sleep(roles::RETRY).await;
            if recheck_roles(&worker).await {
                continue;
            }
            let mut slot = worker.aux_task.lock().unwrap_or_else(|e| e.into_inner());
            let waiting = worker
                .aux
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|a| matches!(a.state, roles::RoleState::Waiting));
            if !waiting {
                // 自分の取っ手を落とす (task は続けて抜ける)。
                *slot = None;
                break;
            }
        }
    }));
}

impl Inner {
    /// 今のリランカー (使えるもの) と、その model_key。
    fn reranker(&self) -> Option<(Arc<dyn LlmClient>, String)> {
        let aux = self.aux.lock().unwrap_or_else(|e| e.into_inner());
        let a = aux.iter().find(|a| a.role == evorag_memory::ROLE_RERANK)?;
        match (&a.state, a.ready_client()) {
            (roles::RoleState::Ready(o), Some(c)) => Some((c, o.model_key.clone())),
            _ => None,
        }
    }

    /// ベクトルの候補を引く用意 (05 §3.2)。埋め込みのモデルが使え、その索引を開いていて、作り直しの途中で
    /// なければ。
    fn vector_query(&self) -> Option<recall::VectorQuery> {
        let (client, key) = embedding::embedder(self)?;
        let (k, index) = embedding::current(self)?;
        if k != key || embedding::rebuilding(self).is_some() {
            return None;
        }
        Some(recall::VectorQuery {
            client,
            key,
            index,
            cache: self.query_cache.clone(),
        })
    }

    /// 応答の経路のリランクの使い方 (05 §3.4・§3.5)。点検で測った往復 6 件の時間が締切を超えるときは
    /// 往復の数を減らし、3 件でも超えるならリランクしない (`rerank_slow`)。
    fn rerank_mode(&self) -> recall::RerankMode {
        let found = {
            let aux = self.aux.lock().unwrap_or_else(|e| e.into_inner());
            aux.iter()
                .find(|a| a.role == evorag_memory::ROLE_RERANK)
                .and_then(|a| match (&a.state, a.ready_client()) {
                    (roles::RoleState::Ready(o), Some(c)) => Some((c, o.clone())),
                    _ => None,
                })
        };
        let Some((client, origin)) = found else {
            return recall::RerankMode::Lexical(evorag_memory::DEGRADED_NO_RERANK);
        };
        let probe = self
            .store
            .read()
            .ok()
            .and_then(|r| {
                evorag_memory::load_probe(
                    &r,
                    evorag_memory::ROLE_RERANK,
                    &origin.model_key,
                    &origin.build_info,
                )
                .ok()
            })
            .flatten()
            .map(|(_, p)| p);
        let ms = probe.as_ref().and_then(|p| p.rerank6_ms);
        let Some(top) = recall_rerank_top(ms) else {
            return recall::RerankMode::Lexical(evorag_memory::DEGRADED_RERANK_SLOW);
        };
        let threshold = self
            .threshold
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|b| calibration::usable(b).map(|(t, band)| (t, band, b.version)));
        let learned = threshold.and_then(|t| learning::recall_values(self, &origin.model_key, t));
        recall::RerankMode::Use(recall::RerankUse {
            client,
            key: origin.model_key,
            threshold,
            top,
            unit_extra: recall::unit_extra(top, ms),
            cache: self.rerank_cache.clone(),
            enumeration: self.enumeration(probe.as_ref()),
            organize: organize::enabled(self),
            learned,
        })
    }

    /// 今のリランカーのしきい値の記録を読み直す (今の同梱の事例で求めたものだけ)。
    fn load_threshold(&self) {
        let lang = self.language.as_str();
        let body = self.reranker().and_then(|(_, key)| {
            let r = self.store.read().ok()?;
            let (_, b) =
                evorag_memory::load_threshold(&r, &key, evorag_memory::TARGET_CONVERSATION)
                    .ok()??;
            calibration::is_current(&b, lang).then_some(b)
        });
        *self.threshold.lock().unwrap_or_else(|e| e.into_inner()) = body;
        // 列挙用のしきい値は v0.6 の根だけ (05 §3.7・§3.9)。
        let enum_body = self
            .reranker()
            .filter(|_| self.store.is_v06_root())
            .and_then(|(_, key)| {
                let r = self.store.read().ok()?;
                let (_, b) =
                    evorag_memory::load_threshold(&r, &key, evorag_memory::TARGET_UNIT).ok()??;
                calibration::is_current_enum(&b, lang).then_some(b)
            });
        *self
            .enum_threshold
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = enum_body;
    }

    /// 列挙の使い方 (05 §3.9 の 1・13): 列挙用のしきい値と、点検で測った時間から決めるリランクの単位の数。
    fn enumeration(&self, probe: Option<&evorag_memory::ModelProbeBody>) -> recall::Enumeration {
        if !self.store.is_v06_root() {
            return recall::Enumeration::Off;
        }
        let Some((threshold, version)) = self
            .enum_threshold
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(calibration::usable_enum)
        else {
            return recall::Enumeration::NoThreshold;
        };
        match recall::enum_units(probe.and_then(|p| p.rerank_enum_ms)) {
            Some(units) => recall::Enumeration::Use {
                threshold,
                version,
                units,
            },
            None => recall::Enumeration::Slow,
        }
    }

    /// 較正を待っているか、している (裏の処理で求める、05 §3.7)。
    fn calibrating(&self) -> bool {
        self.background_checks && sleep::checks_allowed(self) && needs_calibration(self)
    }

    /// 想起の状態 (07 §2.1)。
    fn recall_state(&self) -> RecallState {
        self.recall_state_with(self.calibrating())
    }

    fn recall_state_with(&self, calibrating: bool) -> RecallState {
        if self.reranker().is_none() {
            return RecallState::Simple;
        }
        if let Some(percent) = embedding::rebuilding(self) {
            return RecallState::Rebuilding { percent };
        }
        match &*self.threshold.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(b) if b.passed => RecallState::Standard,
            Some(_) => RecallState::CandidatesOnly {
                calibrating: false,
                failed: true,
            },
            None => RecallState::CandidatesOnly {
                calibrating,
                failed: false,
            },
        }
    }
}

/// リランカーがあって、しきい値の記録が無いか (05 §3.7 の「いつ」、04 §4 の「要る作り直しは状態から求める」)。
/// 失敗した直後 (5 分) は求め直さない (繋がらないリランカーに繰り返し送らないため)。
pub(crate) fn needs_calibration(inner: &Inner) -> bool {
    let failed_recently = inner
        .calib_failed_at
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(300));
    !failed_recently && inner.reranker().is_some() && (needs_threshold(inner) || needs_enum(inner))
}

/// 往復のしきい値の記録が無いか。
fn needs_threshold(inner: &Inner) -> bool {
    inner
        .threshold
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_none()
}

/// 往復のしきい値はあり、列挙用のしきい値の記録が無いか (v0.6 の根だけ、05 §3.7 の「作りの細目」の時機)。
fn needs_enum(inner: &Inner) -> bool {
    inner.store.is_v06_root()
        && !needs_threshold(inner)
        && inner
            .enum_threshold
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none()
}

/// しきい値を求めて記録する (裏の処理の手順、05 §3.7、AC-FR-413-3)。途中で落とされたら、済んだ問いの
/// 結果を覚えておき、次は続きから求める。保存と反映は落とされない task で行う (記録だけが残り、
/// 反映されずに求め直すことが無いように)。
pub(crate) async fn calibrate_now(inner: &Arc<Inner>) {
    let Some((rerank, key)) = inner.reranker() else {
        return;
    };
    if !needs_threshold(inner) {
        if needs_enum(inner) {
            calibrate_enum_now(inner, &*rerank, &key).await;
        }
        return;
    }
    let done = {
        let mut p = inner
            .calib_progress
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match &*p {
            Some((k, d)) if *k == key => d.clone(),
            _ => {
                let d = Arc::new(Mutex::new(Vec::new()));
                *p = Some((key.clone(), d.clone()));
                d
            }
        }
    };
    let version = inner
        .store
        .read()
        .ok()
        .and_then(|r| {
            evorag_memory::load_threshold(&r, &key, evorag_memory::TARGET_CONVERSATION).ok()
        })
        .flatten()
        .map_or(1, |(_, b)| b.version + 1);
    let lang = inner.language.as_str();
    let started = std::time::Instant::now();
    let result = calibration::calibrate(&*rerank, &key, lang, version, &done, &mut |_, _| {}).await;
    *inner
        .calib_progress
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    match result {
        Ok(body) => {
            tracing::info!(
                passed = body.passed,
                threshold = body.threshold,
                band_low = body.band_low,
                version = body.version,
                ms = started.elapsed().as_millis() as u64,
                "reranker calibrated"
            );
            // 先に反映してから、落とされない task で保存する。
            *inner.threshold.lock().unwrap_or_else(|e| e.into_inner()) = Some(body.clone());
            let worker = inner.clone();
            let _ = tokio::spawn(async move {
                if let Ok(ops) = writes(&worker).save_threshold(&body) {
                    let _ = write_derived(&worker, ops).await;
                }
            })
            .await;
        }
        Err(e) => {
            tracing::warn!(error = %e, "reranker calibration failed");
            *inner
                .calib_failed_at
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
        }
    }
    emit(
        inner,
        Event::RecallStatus {
            state: inner.recall_state_with(false),
        },
    );
    // 続けて列挙用のしきい値を求める (v0.6 の根。次の起動まで待たせない)。
    if needs_enum(inner) {
        calibrate_enum_now(inner, &*rerank, &key).await;
    }
}

/// 列挙用のしきい値を求めて記録する (裏の処理の手順、05 §3.7 の「列挙用のしきい値」、v0.6 の根)。事例は短いので、
/// 途中で落とされたら初めから求め直す。保存と反映は落とされない task で行う。
async fn calibrate_enum_now(inner: &Arc<Inner>, rerank: &dyn LlmClient, key: &str) {
    let version = inner
        .store
        .read()
        .ok()
        .and_then(|r| evorag_memory::load_threshold(&r, key, evorag_memory::TARGET_UNIT).ok())
        .flatten()
        .map_or(1, |(_, b)| b.version + 1);
    let lang = inner.language.as_str();
    let started = std::time::Instant::now();
    match calibration::calibrate_enum(rerank, key, lang, version, &mut |_, _| {}).await {
        Ok(body) => {
            tracing::info!(
                passed = body.passed,
                threshold = body.threshold,
                version = body.version,
                ms = started.elapsed().as_millis() as u64,
                "enumeration threshold calibrated"
            );
            *inner
                .enum_threshold
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(body.clone());
            let worker = inner.clone();
            let _ = tokio::spawn(async move {
                if let Ok(ops) = writes(&worker).save_threshold(&body) {
                    let _ = write_derived(&worker, ops).await;
                }
            })
            .await;
        }
        Err(e) => {
            tracing::warn!(error = %e, "enumeration threshold calibration failed");
            *inner
                .calib_failed_at
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
        }
    }
}

/// まだ点検していないモデルか、点検し直すモデル ([`probe_due`]。速さで使えない結果は起動のたびに 1 度) があるか
/// (06 §3.3)。
pub(crate) fn needs_probe(inner: &Inner) -> bool {
    probe_targets(inner).iter().any(|(role, _, key, build, _)| {
        inner
            .store
            .read()
            .ok()
            .and_then(|r| evorag_memory::load_probe(&r, role, key, build).ok())
            .flatten()
            .is_none_or(|(_, p)| probe_due(inner, &p))
    })
}

/// 点検する役割 (chat と、使える embed・rerank・memory) と、その接続・model_key・`build_info`・使うスロット
/// (chat と memory は、スロットが 2 つ以上なら裏の処理と同じく最後のスロット、06 §4)。
type ProbeTarget = (
    &'static str,
    Arc<dyn LlmClient>,
    String,
    String,
    Option<u32>,
);

fn probe_targets(inner: &Inner) -> Vec<ProbeTarget> {
    let (llm, server, _) = inner.conn();
    let last = |slots: u32| (slots > 1).then(|| slots - 1);
    let mut targets: Vec<ProbeTarget> = vec![(
        evorag_memory::ROLE_CHAT,
        llm,
        server.model_key.clone(),
        server.build_info.clone(),
        last(server.total_slots),
    )];
    for a in inner.aux.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        if let (Some(c), roles::RoleState::Ready(o)) = (a.ready_client(), &a.state) {
            targets.push((
                a.role,
                c,
                o.model_key.clone(),
                o.build_info.clone(),
                last(a.slots),
            ));
        }
    }
    targets
}
fn role_info(
    role: &str,
    recorded: Option<&evorag_memory::ModelOrigin>,
    connected: Option<&evorag_memory::ModelOrigin>,
) -> evorag_types::api::ModelRoleInfo {
    evorag_types::api::ModelRoleInfo {
        role: role.to_owned(),
        recorded: recorded.map(|o| (o.file_name.clone(), o.model_key.clone())),
        connected: connected.map(|o| (o.file_name.clone(), o.model_key.clone())),
        status: evorag_types::api::RoleStatus::Ready,
    }
}

/// `/model` (FR-108、v0.2): 役割ごとに、記録したモデルと繋がっているモデルを示すだけ。切り替えは
/// `evorag setup` で行う (ADR-0018)。名前を付けて打たれたら、そのことを示す。
fn show_model(inner: &Inner, name: Option<String>) {
    if name.is_some() {
        reject(inner, MessageKey::ModelSwitchInSetup);
        return;
    }
    let (_, server, _) = inner.conn();
    let connected = origin(&server);
    emit(
        inner,
        Event::ModelInfo {
            roles: std::iter::once(role_info(
                evorag_memory::ROLE_CHAT,
                Some(&inner.chat_model),
                Some(&connected),
            ))
            .chain(aux_infos_with_memory(inner))
            .collect(),
            n_ctx: server.n_ctx,
        },
    );
}

/// embed・rerank・memory の役割の行。memory を設定していなければ、chat と同じモデルを使うことを「未設定」の
/// 行で示す (06 §2.1。画面が「chat と同じ」と示す)。
fn aux_infos_with_memory(inner: &Inner) -> Vec<evorag_types::api::ModelRoleInfo> {
    let mut infos: Vec<_> = inner
        .aux
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(roles::AuxRole::info)
        .collect();
    if !infos.iter().any(|i| i.role == evorag_memory::ROLE_MEMORY) {
        infos.push(evorag_types::api::ModelRoleInfo {
            role: evorag_memory::ROLE_MEMORY.to_owned(),
            recorded: None,
            connected: None,
            status: RoleStatus::Unset,
        });
    }
    infos
}

/// 送る前に、繋がっている応答のモデルが記録と同じかを確かめる (06 §3、AC-FR-512-3)。
/// 起動中に llama-server が別のモデルで起動し直されたときに気づく。繋がらなければ確かめない
/// (送れば、繋がらないことが失敗として記録される)。
async fn check_chat_model(inner: &Inner) -> Result<(), Message> {
    let (llm, _, name) = inner.conn();
    let Ok(server) = llm.server_info().await else {
        return Ok(());
    };
    if server.model_key != inner.chat_model.model_key {
        let connected = origin(&server);
        return Err(Message::new(MessageKey::ModelChanged)
            .arg("recorded", inner.chat_model.file_name.clone())
            .arg("connected", connected.file_name));
    }
    *inner.conn.write().unwrap_or_else(|e| e.into_inner()) = (llm, server, name);
    Ok(())
}

fn emit(inner: &Inner, ev: Event) {
    let _ = inner.events.send(ev);
}

fn reject(inner: &Inner, key: MessageKey) {
    emit(
        inner,
        Event::Rejected {
            error: Message::new(key),
        },
    );
}

/// 想起が、導出が今の入力で済んでいるかを確かめるためのもの (04 §7.5 の「想起での private」)。
pub(crate) fn units_check(inner: &Inner) -> Option<ledgers::derive::UnitsCheck> {
    Some(ledgers::derive::UnitsCheck::of(inner))
}

/// 書き手に送り、結果を待つ。
async fn write(inner: &Inner, ops: Vec<WriteOp>) -> Result<(), String> {
    write_with(inner, WriteRequest::conversation(ops)).await
}

/// 作り直せる派生の記録 (チャンク・埋め込み・点検・しきい値) を書く。書き切りを待たない
/// (落ちても作り直せる。会話の追記を遅らせないため、03 §3.4)。
pub(crate) async fn write_derived(inner: &Inner, ops: Vec<WriteOp>) -> Result<(), String> {
    write_with(inner, WriteRequest::background(ops)).await
}

async fn write_with(inner: &Inner, req: WriteRequest) -> Result<(), String> {
    write_outcome(inner, req).await.map(|_| ())
}

/// 書き手に送り、結果 (ジャーナルの書き直しの成否を含む) を待つ。
pub(crate) async fn write_outcome(
    inner: &Inner,
    req: WriteRequest,
) -> Result<evorag_store::WriteOutcome, String> {
    let (tx, rx) = oneshot::channel();
    inner
        .writer
        .submit(
            req,
            Box::new(move |r| {
                let _ = tx.send(r);
            }),
        )
        .map_err(|e| e.to_string())?;
    match rx.await {
        Ok(Ok(out)) => {
            if let Some(e) = &out.quarantine_failed {
                tracing::warn!(error = %e, "broken records could not be quarantined; the write went ahead");
            }
            Ok(out)
        }
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("the writer stopped".into()),
    }
}

fn read_env(inner: &Inner, kind: &str, id: Id) -> Option<Envelope> {
    match inner.store.read().ok()?.get(kind, id).ok()? {
        Some(Read::Ok(e)) => Some(e),
        _ => None,
    }
}

pub(crate) fn writes(inner: &Inner) -> Writes<'_> {
    Writes {
        clock: &*inner.clock,
        ids: &*inner.ids,
    }
}

fn is_running(inner: &Inner) -> bool {
    inner
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .running
        .as_ref()
        .is_some_and(|r| !r.done && !r.task.is_finished())
}

/// `/forget` を実行しているか (その間は生成を始めない)。
pub(crate) fn forgetting(inner: &Inner) -> bool {
    inner
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .forgetting
}

fn current_session(inner: &Inner) -> Option<Id> {
    inner
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .session
}

async fn handle_command(inner: &Arc<Inner>, cmd: Command) {
    match cmd {
        Command::NewSession { title } => {
            let Ok((id, ops)) = writes(inner).create_session(&title) else {
                return;
            };
            if let Err(e) = write(inner, ops).await {
                emit(
                    inner,
                    Event::Rejected {
                        error: Message::new(MessageKey::ResponseNotSaved).arg("detail", e),
                    },
                );
                return;
            }
            open_session(inner, id);
        }
        Command::OpenSession { id } => {
            open_session(inner, id);
            // 開いたセッションの次のターンの分を、すぐに処理させておく (起動の後の最初の発話で、文脈の全体を
            // 処理し直す待ちを出さない、05 §4.5)。
            if !is_running(inner) && current_session(inner) == Some(id) {
                precompute::warm_next(inner, id);
            }
        }
        Command::Send { text, long_inputs } => {
            inner.activity.touch();
            send(inner, text, long_inputs).await;
        }
        Command::Interrupt => {
            let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(c) = st.running.as_mut().and_then(|r| r.cancel.take()) {
                let _ = c.send(Cancel::User);
            }
        }
        Command::Retry => {
            inner.activity.touch();
            regenerate(inner, true).await;
        }
        Command::Resend => {
            inner.activity.touch();
            regenerate(inner, false).await;
        }
        Command::RenameSession { title } => rename(inner, title).await,
        Command::DeleteSession => delete(inner).await,
        Command::Rate { good, reason } => rate(inner, good, reason).await,
        Command::Model { name } => show_model(inner, name),
        Command::Sources { memory } => sources(inner, memory).await,
        Command::ShowSource { turn, n } => show_source(inner, turn, n),
        Command::ShowBand { answer, target } => show_band(inner, answer, target),
        Command::AttachBand { answer, target } => {
            inner.activity.touch();
            attach_band(inner, answer, target).await;
        }
        Command::ToggleIrrelevant { answer, target } => {
            toggle_irrelevant(inner, answer, target).await;
        }
        Command::Style { set } => style(inner, set).await,
        Command::InputIdle { text } => precompute::input_idle(inner, text),
        Command::Memory => show_memory(inner),
        Command::DiscardBroken => forget_ops::discard_broken(inner),
        // 単位への照会 (07 §3 の `/memory`・`/memory history`・`/memory forgotten`)。
        Command::ShowUnits => unit_ops::show(inner, unit_ops::Query::Units),
        Command::ShowUnitHistory { group } => {
            unit_ops::show(inner, unit_ops::Query::History(group))
        }
        Command::ShowForgottenUnits => unit_ops::show(inner, unit_ops::Query::Forgotten),
        // 記憶の整理の表示 (07 §3 の `/memory topic`・`/memory timeline`、v0.6)。
        Command::ShowTopic { topic } => unit_ops::show(inner, unit_ops::Query::Topic(topic)),
        Command::ShowTimeline { scope } => {
            unit_ops::show(inner, unit_ops::Query::Timeline(scope));
        }
        // 単位への操作 (04 §7、M5.4)。中身はこの後の段で入れる。それまでは開発中の版として断る (v0.5 の根の
        // 事実への操作と同じ文言)。
        Command::SetUnitPrivate { target, scope } => {
            unit_ops::run(inner, unit_ops::OpRequest::Private { target, scope });
        }
        Command::UnsetUnitPrivate { target, directives } => {
            unit_ops::run(
                inner,
                unit_ops::OpRequest::PrivateOff { target, directives },
            );
        }
        Command::AcceptUnit { target } => unit_ops::run(inner, unit_ops::OpRequest::Accept(target)),
        Command::RevertUnit { target } => unit_ops::run(inner, unit_ops::OpRequest::Revert(target)),
        Command::UnblockUnit { target } => {
            unit_ops::run(inner, unit_ops::OpRequest::Unblock(target));
        }
        Command::PinUnit { target } => unit_ops::run(inner, unit_ops::OpRequest::Pin(target)),
        Command::UnpinUnit { target } => unit_ops::run(inner, unit_ops::OpRequest::PinOff(target)),
        Command::PreviewUnitForget { target, options } => {
            unit_ops::preview(inner, target, options);
        }
        Command::ForgetUnit {
            target,
            options,
            plan,
        } => unit_ops::forget(inner, target, options, plan),
        Command::ShowOldRoot => old_root::show(inner),
        Command::DisposeOldRoot {
            seen,
            missing_ok,
            discard_added,
        } => old_root::dispose(inner, seen, missing_ok, discard_added),
        // 前景の実行は task で流す (命令の待ち行列を止めない。止める命令を受けるため)。
        Command::Sleep => sleep::start_foreground(inner),
        // 利用者の中止の操作 (04 §4 の「譲る」): 前景の実行の手順が、飛んでいる要求を止めて書き終えたものを残す。
        Command::StopSleep => inner.activity.touch(),
        // 学習の照会と操作 (13 §6.3、07 §3 の `/learned`、v0.6)。
        Command::ShowLearned => learning::show(inner),
        Command::ApproveLearned { id, canonical } => {
            learning::run(inner, learning::Op::Approve(id, canonical));
        }
        Command::MergeLearned { a, b } => {
            learning::run(inner, learning::Op::Merge(Box::new((*a, *b))));
        }
        Command::UnmergeLearned { id } => learning::run(inner, learning::Op::Unmerge(id)),
        Command::RejectLearned { id } => learning::run(inner, learning::Op::Reject(id)),
        Command::RollbackLearned { id } => learning::run(inner, learning::Op::Rollback(id)),
        _ => {}
    }
}

async fn rename(inner: &Arc<Inner>, title: String) {
    let Some(sid) = current_session(inner) else {
        reject(inner, MessageKey::NoSession);
        return;
    };
    let Some(session) = read_env(inner, evorag_memory::KIND_SESSION, sid) else {
        reject(inner, MessageKey::NoSession);
        return;
    };
    let Ok(ops) = writes(inner).rename_session(&session, &title) else {
        return;
    };
    if let Err(e) = write(inner, ops).await {
        emit(
            inner,
            Event::Rejected {
                error: Message::new(MessageKey::ResponseNotSaved).arg("detail", e),
            },
        );
        return;
    }
    if let Ok(rtx) = inner.store.read()
        && let Ok(s) = evorag_memory::load_session(&rtx, sid)
    {
        emit(
            inner,
            Event::SessionRenamed {
                session: views::session(&s),
            },
        );
    }
}

async fn delete(inner: &Arc<Inner>) {
    if is_running(inner) {
        reject(inner, MessageKey::Busy);
        return;
    }
    let Some(sid) = current_session(inner) else {
        reject(inner, MessageKey::NoSession);
        return;
    };
    // 取り込んだ古い根が残っている間は消さない (古い根に消す会話が残るため、04 §7.1 の「古い根の処分を先に求める」)。
    if inner.store.read().is_ok_and(|r| {
        matches!(
            unit_ops::old_root(&r),
            evorag_types::api::OldRootState::Kept(_)
        )
    }) {
        reject(inner, MessageKey::DeleteOldRootKept);
        return;
    }
    // 利用者の操作として世代を進める (裏の導出が単位を書く経路のロックを持っていれば、段の間で手放させる、04 §4)。
    inner.activity.touch();
    // 関係を読んでから索引から除くまでを、チャンクと索引の鍵の下で行う (保存中の埋め込みや、作り直し中の
    // チャンクが、消した会話に残らないように)。
    let _lock = inner.index_lock.lock().await;
    // 書き込みの経路のロックも取る (台帳の保存が出典の改訂の番号を照合してから書き終えるまでの間に、出典のターンを
    // 消さないように、04 §4)。鍵の順は index_lock → facts_lock (逆の順で取る経路は無い)。
    let facts_guard = inner.facts_lock.lock().await;
    let failed = |detail: String| {
        emit(
            inner,
            Event::Rejected {
                error: Message::new(MessageKey::DeleteFailed).arg("detail", detail),
            },
        );
    };
    // 記録を読んで操作を組み立てるのは、裏のスレッドで行う (事実の全件を読むため)。
    let worker = inner.clone();
    let planned = tokio::task::spawn_blocking(move || {
        let rtx = worker.store.read().map_err(|e| e.to_string())?;
        let s = match evorag_memory::load_session(&rtx, sid) {
            Ok(s) => s,
            Err(evorag_memory::MemoryError::NotFound(_)) => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        let mut ops =
            evorag_memory::delete_session_keyed(&rtx, &s.envelope, worker.facts_key.key())
                .map_err(|e| e.to_string())?;
        // 段 3 の候補 (辞書の写し・entity の別名) は、支えの一部でもそのセッションのターンか消える単位の鍵に当たれば
        // 同じ依頼で消す (13 §12 の作りの細目 (M6.8)。支えがすべて消える候補は上の操作が消す)。
        let turns: std::collections::BTreeSet<Id> = ops
            .iter()
            .filter_map(|op| match op {
                WriteOp::Delete { kind, id } if kind == evorag_memory::KIND_TURN => Some(*id),
                _ => None,
            })
            .collect();
        let vanished = evorag_memory::session_vanished_keys(&rtx, &turns, worker.facts_key.key())
            .map_err(|e| e.to_string())?;
        let stage3 = evorag_learn::purge::stage3_deletes(
            &rtx,
            &evorag_memory::LearningPurge {
                turns: &turns,
                forgets: &[],
                vanished: &vanished,
            },
            &ops,
        )
        .map_err(|e| e.to_string())?;
        ops.extend(stage3);
        // v0.5 の根: そのセッションのターンを根拠に持つ単位を同じ依頼で消し、導出の指紋を消す (次の導出で全件を
        // 導き直す。04 §7.1・§7.2 の表の `evorag.redb` の行)。
        if rtx.is_v05_root() {
            ops.extend(
                ledgers::derive::session_unit_deletes(&rtx, sid).map_err(|e| e.to_string())?,
            );
            // 消した後に前の値が戻らないための `end` と、後継でなくなって private でなくなる値の「この値だけ」の
            // private を、同じ依頼で足す (04 §7.1・§7.5)。ジャーナルは、削除の行の後に指示の行を組で書く (03 §6)。
            let added = ledgers::forget::delete_directives(&worker, sid)?;
            if !added.is_empty() {
                let w = writes(&worker);
                for (id, body) in &added {
                    ops.extend(w.directive_with(*id, body).map_err(|e| e.to_string())?);
                }
                ops.push(WriteOp::GroupJournalLines);
            }
        }
        Ok(Some(ops))
    })
    .await;
    let mut ops = match planned {
        Ok(Ok(Some(ops))) => ops,
        Ok(Ok(None)) => {
            reject(inner, MessageKey::NoSession);
            return;
        }
        Ok(Err(detail)) => {
            failed(detail);
            return;
        }
        Err(e) => {
            failed(e.to_string());
            return;
        }
    };
    // 索引と退避から除く ID を、整理の job に同じ依頼で書く (03 §7.3、04 §7.7 の 2)。途中で止まっても、
    // 次の起動 (と sleep-time) に job から続ける。
    let ids = evorag_memory::deleted_ids(&ops);
    let (job, put) = match evorag_memory::purge_job(&writes(inner), ids.clone()) {
        Ok(x) => x,
        Err(e) => {
            failed(e.to_string());
            return;
        }
    };
    ops.push(put);
    inner.points.mark("delete_before_write");
    if let Err(e) = write(inner, ops).await {
        failed(e);
        return;
    }
    inner.points.mark("commit");
    drop(facts_guard);
    // 以後の想起に出ないよう、知らせる前に、今と前の世代のすべての索引から除く (AC-FR-309-1、04 §7.7 の 2)。
    // 消した事実の検索の鍵もここで除く (04 §5.5)。除けなかった分は job に残る (読み出しでも DB で確かめて除く)。
    let worker = inner.clone();
    let gone: std::collections::HashSet<Id> = ids.iter().copied().collect();
    let indexes_done = tokio::task::spawn_blocking(move || remove_from_indexes(&worker, &gone))
        .await
        .unwrap_or(false);
    drop(_lock);
    inner
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .session = None;
    ledgers::touch(inner);
    // 消したセッションの台帳が無くなったので導き直す (04 §7.1 の表の「単位は全件を導き直す」)。
    ledgers::derive::touch(inner);
    ledgers::keys::touch(inner);
    ledgers::unit_keys::touch(inner);
    // 削除の後は、次のターンの前にプロファイルを作り直す (04 §5.4 の「作り直す時機」)。
    profile::invalidate(inner);
    // 応答のモデルのスロットのキャッシュの消去を求める (06 §4。断られたら無視する)。知らせる前に `background` に
    // 載せる (知らせを受けてから裏の処理を待つ呼び手が、この task を見落とさないため)。
    let worker = inner.clone();
    let erase = tokio::spawn(async move { forget_ops::erase_slots(&worker).await });
    inner
        .background
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(erase);
    emit(inner, Event::SessionDeleted { id: sid });
    // 整理の鍵は task の中で取る (長い整理の後ろで、次の命令を待たせない)。終了の処理は、この task を
    // `background` で待つ。
    let worker = inner.clone();
    let task = tokio::spawn(async move {
        let _guard = worker.cleanup_lock.lock().await;
        let job = evorag_memory::CleanupJob {
            job,
            ids,
            backups: true,
        };
        run_cleanup_job(&worker, &job, indexes_done).await;
    });
    inner
        .background
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(task);
}

/// 消した ID を、語彙の索引と、今と前の世代のすべてのベクトルの索引から除く (04 §7.7 の 2)。呼び手は
/// `index_lock` を持つ。すべて除けたら `true`。v0.1 の索引 (`lex/`) は開くときに消すので、ここでは見ない
/// (`recall::open_index`)。
pub(crate) fn remove_from_indexes(inner: &Inner, gone: &std::collections::HashSet<Id>) -> bool {
    if gone.is_empty() {
        return true;
    }
    let injected = inner
        .fail_index_removal
        .try_update(
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
            |n| n.checked_sub(1),
        )
        .is_ok();
    if injected {
        tracing::warn!("index removal failed (injected)");
        return false;
    }
    let lex = inner.index.as_ref().is_none_or(|ix| match ix.remove(gone) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(error = %e, "deleted entries could not be removed from the lexical index");
            false
        }
    });
    let vectors = embedding::remove_everywhere(inner, gone);
    let units = ledgers::unit_index::remove(inner, gone);
    lex && vectors && units
}

/// 残っている整理の job。
fn pending_cleanup(inner: &Inner) -> Vec<evorag_memory::CleanupJob> {
    inner
        .store
        .read()
        .ok()
        .and_then(|r| evorag_memory::pending_cleanup_jobs(&r).ok())
        .unwrap_or_default()
}

/// 残っている整理の job をすべて行う (起動時と sleep-time)。すべて済んだら `true`。
///
/// 落とされない task で行い、その終わりを待つ (sleep-time の手順は利用者の操作で落とされるが、整理は途中で
/// 止めない。索引の鍵を持ったまま止まる・旗を下ろしたまま job が残る、を防ぐ)。鍵は spawn の前に取る (終了の
/// 処理が鍵を取れたら、出した整理は終わっている)。
pub(crate) async fn run_cleanup_jobs(inner: &Arc<Inner>) -> bool {
    let guard = inner.cleanup_lock.clone().lock_owned().await;
    let worker = inner.clone();
    tokio::spawn(async move {
        let _guard = guard;
        // 一覧を読む前に旗を下ろす (読んだ後に足された job は、その job の整理が旗を立て直す)。
        worker
            .cleanup_pending
            .store(false, std::sync::atomic::Ordering::SeqCst);
        adopt_pending_deletes(&worker).await;
        let reader = worker.clone();
        let jobs = tokio::task::spawn_blocking(move || pending_cleanup(&reader))
            .await
            .unwrap_or_default();
        let mut all = true;
        let ran = !jobs.is_empty();
        for job in jobs {
            all &= run_cleanup_job(&worker, &job, false).await;
        }
        // 整理の job は区切りと単位の ID も索引から除くので、その後に区切りの鍵と単位の鍵を入れ直す (04 §5.5)。
        if ran {
            ledgers::keys::touch(&worker);
            ledgers::unit_keys::touch(&worker);
        }
        // 忘れるの退避の写し直し (03 §7.3)。残っている job をまとめて 1 回の写しにする。
        if !forgets::run_backup_jobs(&worker).await {
            flag_cleanup(&worker);
            all = false;
        }
        all
    })
    .await
    .unwrap_or(false)
}

/// 開くときにストアが残した「索引と退避から除く ID」(ジャーナルから当て直した削除) を、整理の job にする。
/// job を書くのと同じ依頼で、ストアの印を消す (その間に落ちても失わない)。書けなければ旗を立て、sleep-time と
/// 次の起動で試し直す (起動は止めない)。
async fn adopt_pending_deletes(inner: &Arc<Inner>) {
    let ids = match inner.store.pending_deletes() {
        Ok(p) => {
            if p.unreadable > 0 {
                tracing::warn!(
                    n = p.unreadable,
                    "some deletes replayed at open could not be read"
                );
            }
            if p.ids.is_empty() {
                return;
            }
            p.ids
        }
        Err(e) => {
            tracing::warn!(error = %e, "deletes replayed at open could not be read");
            inner
                .cleanup_pending
                .store(true, std::sync::atomic::Ordering::SeqCst);
            return;
        }
    };
    let written = match evorag_memory::purge_job(&writes(inner), ids) {
        Ok((_, job)) => write(inner, vec![job, WriteOp::ClearPendingDeletes]).await,
        Err(e) => Err(e.to_string()),
    };
    if let Err(e) = written {
        tracing::warn!(error = %e, "deletes replayed at open could not be queued for cleanup");
        inner
            .cleanup_pending
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// 整理の job を書いた・残した (sleep-time に試し直す)。
pub(crate) fn flag_cleanup(inner: &Inner) {
    inner
        .cleanup_pending
        .store(true, std::sync::atomic::Ordering::SeqCst);
}

/// sleep-time に試し直す整理の job があるか。
pub(crate) fn cleanup_needed(inner: &Inner) -> bool {
    inner
        .cleanup_pending
        .load(std::sync::atomic::Ordering::SeqCst)
}

/// 整理の job を 1 つ行う: 消した ID を索引から除き (`indexes_done` なら済んでいる)、退避の整理の job なら退避
/// からも除く (03 §7.3)。両方が済んだときだけ job を消す (04 §7.7 の 2・5)。済まなければ job を残し、
/// sleep-time に試し直させる (次の起動でも続ける)。済んだら `true`。呼び手は `cleanup_lock` を持つ。
async fn run_cleanup_job(
    inner: &Arc<Inner>,
    job: &evorag_memory::CleanupJob,
    indexes_done: bool,
) -> bool {
    let indexes = indexes_done || {
        let _lock = inner.index_lock.lock().await;
        let worker = inner.clone();
        let gone: std::collections::HashSet<Id> = job.ids.iter().copied().collect();
        tokio::task::spawn_blocking(move || remove_from_indexes(&worker, &gone))
            .await
            .unwrap_or(false)
    };
    let backups = !job.backups || {
        let worker = inner.clone();
        let list = job.ids.clone();
        tokio::task::spawn_blocking(move || purge(&worker, &list))
            .await
            .unwrap_or(false)
    };
    let done = indexes
        && backups
        && write_derived(
            inner,
            vec![WriteOp::Delete {
                kind: evorag_memory::KIND_JOB.into(),
                id: job.job,
            }],
        )
        .await
        .is_ok();
    if !done {
        tracing::warn!(
            indexes,
            backups,
            "cleanup job kept; it will be retried (doctor counts it as a job record)"
        );
        inner
            .cleanup_pending
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
    done
}

/// 退避と退避の整理の前に、空きが DB の大きさ以上あるかを確かめる (03 §7.1、§8)。足りなければ
/// 裏の処理を止めて知らせる (会話の追記は続ける、FR-217)。
pub(crate) fn enough_space(inner: &Inner) -> bool {
    let (free, need) = space(inner);
    match free {
        Some(free) if free < need => {
            emit(
                inner,
                Event::BackgroundPaused {
                    reason: Message::new(MessageKey::LowSpace)
                        .arg("free", (free / (1024 * 1024)).to_string())
                        .arg("need", need.div_ceil(1024 * 1024).to_string()),
                },
            );
            false
        }
        _ => true,
    }
}

/// 裏の処理に足りる空きがあるか (知らせは出さない。裏の処理の判定で毎秒見る、03 §8)。
pub(crate) fn has_space(inner: &Inner) -> bool {
    let (free, need) = space(inner);
    free.is_none_or(|f| f >= need)
}

/// 退避の置き場所の空きと、要る大きさ (DB の大きさ)。
fn space(inner: &Inner) -> (Option<u64>, u64) {
    let root = inner.store.data_root();
    let need = std::fs::metadata(root.join(evorag_store::DB_FILE)).map_or(0, |m| m.len());
    let place = inner
        .backup_dir
        .clone()
        .unwrap_or_else(|| root.to_path_buf());
    ((inner.probe.free_bytes)(&place), need)
}

/// 消した ID を保持している退避から除く (03 §7.3)。退避を作る処理と同じ順序で通す (`Store::purge_backups`)。
/// 済んだら `true` (空きが足りない・開けない退避があれば `false`。job を残して試し直す)。
fn purge(inner: &Inner, ids: &[Id]) -> bool {
    if !enough_space(inner) {
        return false;
    }
    let stop = || {
        inner
            .shutting_down
            .load(std::sync::atomic::Ordering::SeqCst)
    };
    match inner
        .store
        .purge_backups(inner.backup_dir.as_deref(), ids, &stop)
    {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!(error = %e, "backups could not be purged");
            false
        }
    }
}

async fn rate(inner: &Arc<Inner>, good: bool, reason: Option<String>) {
    let Some(sid) = current_session(inner) else {
        reject(inner, MessageKey::NoSession);
        return;
    };
    let turns = inner
        .store
        .read()
        .ok()
        .and_then(|r| evorag_memory::session_turns(&r, sid).ok())
        .unwrap_or_default();
    let Some(target) = turns
        .iter()
        .rev()
        .find(|t| t.body.role == TurnRole::Assistant)
        .map(|t| t.envelope.id)
    else {
        reject(inner, MessageKey::NothingToRate);
        return;
    };
    let kind = if good {
        SignalKind::Good
    } else {
        SignalKind::Bad
    };
    let Ok((_, ops)) = writes(inner).signal(kind, target, reason) else {
        return;
    };
    if write(inner, ops).await.is_ok() {
        emit(inner, Event::Rated { good });
        learning::mark_watch(inner);
        if !good {
            aliases::after_signal(inner, target).await;
        }
    }
}

fn open_session(inner: &Inner, id: Id) {
    let Ok(rtx) = inner.store.read() else {
        return;
    };
    let Ok(s) = evorag_memory::load_session(&rtx, id) else {
        reject(inner, MessageKey::NoSession);
        return;
    };
    // この版では読めないターンは読み飛ばし、件数を画面に知らせる (03 §4.2 の規則 11)。
    let read = evorag_memory::session_turns_counted(&rtx, id).unwrap_or_default();
    // 印の範囲を添え、忘れるの指示と合わないターンは本文を出さない (04 §7.2・§7.3)。
    let hide = masking::Hide::load(&rtx, inner.language);
    inner
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .session = Some(id);
    emit(
        inner,
        Event::SessionOpened {
            session: views::session(&s),
            turns: {
                let hidden = irrelevant_in_session(inner, &read.turns);
                read.turns
                    .iter()
                    .map(|t| {
                        let mut v = views::display(hide.as_ref(), t);
                        decorate(inner, &mut v, &t.body, &hidden);
                        v
                    })
                    .collect()
            },
            unreadable: read.unreadable,
        },
    );
}

/// 発話を送る。`long_inputs` は画面が渡した長い一度の入力の範囲 (`text` の位置)。丸めて発話のターンの観測値に書き
/// (04 §5.2 の「見分け方と記録の細目」)、送るのを断って本文を入力欄に戻すときは、渡されたまま返す。
async fn send(inner: &Arc<Inner>, text: String, long_inputs: Vec<std::ops::Range<usize>>) {
    if is_running(inner) {
        reject(inner, MessageKey::Busy);
        return;
    }
    // 忘れるの途中は送らない (伏せ字にする往復が生成の途中にならないため)。発話は入力欄に戻す。
    if forgetting(inner) {
        emit(
            inner,
            Event::SendRejected {
                text,
                long_inputs,
                error: Message::new(MessageKey::ForgetInProgress),
            },
        );
        return;
    }
    let Some(sid) = current_session(inner) else {
        reject(inner, MessageKey::NoSession);
        return;
    };
    let Some(session) = read_env(inner, evorag_memory::KIND_SESSION, sid) else {
        reject(inner, MessageKey::NoSession);
        return;
    };
    // 0. 応答のモデルが記録と違えば送らない。発話は入力欄に戻す (06 §3)。
    if let Err(error) = check_chat_model(inner).await {
        emit(
            inner,
            Event::SendRejected {
                text,
                long_inputs,
                error,
            },
        );
        return;
    }
    // 1. 発話を先に確定する (04 §3 の 1、FR-201)。確定できなければ送らない。
    let obs = evorag_memory::TurnObs {
        long_inputs: evorag_memory::round_long_inputs(&text, &long_inputs),
        ..user_obs(inner, sid)
    };
    let (uid, ops) = match writes(inner).user_turn_with(&session, &text, Some(obs)) {
        Ok(v) => v,
        Err(e) => {
            emit(
                inner,
                Event::SendRejected {
                    text,
                    long_inputs,
                    error: Message::new(MessageKey::SendNotSaved).arg("detail", e.to_string()),
                },
            );
            return;
        }
    };
    if let Err(e) = write(inner, ops).await {
        emit(
            inner,
            Event::SendRejected {
                text,
                long_inputs,
                error: Message::new(MessageKey::SendNotSaved).arg("detail", e),
            },
        );
        return;
    }
    let Some(user) = read_env(inner, evorag_memory::KIND_TURN, uid) else {
        return;
    };
    if let Ok(t) = user.body_as::<evorag_memory::TurnBody>() {
        emit(
            inner,
            Event::UserTurnSaved {
                turn: views::turn_of(&user, &t),
            },
        );
    }
    index_turns(inner, Some(sid), vec![uid]);
    // 直前の往復の別名の鍵のきっかけを、発話の確定で足す (04 §5.9 の「足す時機」)。
    aliases::after_utterance(inner, sid, uid);
    start_generation(inner, sid, uid, Vec::new());
}

/// 作り直す (`retry`) か、送り直す (`resend`)。対象は最後の発話。
async fn regenerate(inner: &Arc<Inner>, retry: bool) {
    if is_running(inner) {
        reject(inner, MessageKey::Busy);
        return;
    }
    if forgetting(inner) {
        reject(inner, MessageKey::ForgetInProgress);
        return;
    }
    let Some(sid) = current_session(inner) else {
        reject(inner, MessageKey::NoSession);
        return;
    };
    let turns = inner
        .store
        .read()
        .ok()
        .and_then(|r| evorag_memory::session_turns(&r, sid).ok())
        .unwrap_or_default();
    let Some(last_user) = turns.iter().rev().find(|t| t.body.role == TurnRole::User) else {
        reject(inner, MessageKey::NothingToRetry);
        return;
    };
    let uid = last_user.envelope.id;
    let last_answer = turns
        .iter()
        .rev()
        .find(|t| t.body.reply_to == Some(uid))
        .map(|t| t.envelope.id);
    if retry {
        // 前の応答を残し、再生成の信号を記録する (FR-103、13 §2)。
        let Some(target) = last_answer else {
            reject(inner, MessageKey::NothingToRetry);
            return;
        };
        if let Ok((_, ops)) = writes(inner).signal(SignalKind::Retry, target, None)
            && write(inner, ops).await.is_ok()
        {
            aliases::after_signal(inner, target).await;
            learning::mark_watch(inner);
        }
    }
    start_generation(inner, sid, uid, Vec::new());
}

/// ターンを確定したときに、状態の行の残りの区切りの数を、そのセッションだけで数え直して知らせる (07 §2.1 の
/// 「会話の途中の数え直し」)。記録を読むので、応答の経路を待たせないように裏で動かす。全区切りでは数え直さない
/// ([`ledgers::recount_turns`])。
fn recount_after_turn(inner: &Arc<Inner>) {
    let worker = inner.clone();
    drop(tokio::task::spawn_blocking(move || {
        if ledgers::recount_turns(&worker) {
            sleep::show_pending(&worker);
        }
    }));
}

/// 書いたターンを裏でチャンクに分け、チャンクを記録して語彙の索引に足す (05 §2.3・§2.4)。`session` は、会話の
/// ターンを書いたセッション (書き換えなどの、会話のほかの変化なら `None`)。
fn index_turns(inner: &Arc<Inner>, session: Option<Id>, ids: Vec<Id>) {
    // 区切りが変わったかもしれない (04 §2)。
    match session {
        Some(sid) => ledgers::touch_turns(inner, sid),
        None => ledgers::touch(inner),
    }
    if inner.index.is_none() {
        return;
    }
    let worker = inner.clone();
    let task = tokio::spawn(async move { chunk_turns(&worker, &ids).await });
    let mut bg = inner.background.lock().unwrap_or_else(|e| e.into_inner());
    bg.retain(|t| !t.is_finished());
    bg.push(task);
}

/// ターンのチャンクを作り直して記録し、語彙の索引を入れ替える。前と同じ区切りなら何もしない。
async fn chunk_turns(inner: &Arc<Inner>, ids: &[Id]) {
    let Some(ix) = inner.index.clone() else {
        return;
    };
    for &id in ids {
        let _lock = inner.index_lock.lock().await;
        let Some((body, rev, old)) = inner.store.read().ok().and_then(|r| {
            let e = match r.get(evorag_memory::KIND_TURN, id).ok()?? {
                evorag_store::Read::Ok(e) => e,
                _ => return None,
            };
            let b = e.body_as::<evorag_memory::TurnBody>().ok()?;
            let old = evorag_memory::chunks_of(&r, id).ok()?;
            // 改訂の番号を読めないターンは、書き手の前提が合わないので作らない。
            Some((b, evorag_memory::turn_rev_checked(&e)?, old))
        }) else {
            continue;
        };
        let new = if recall::indexable(&body) {
            recall::chunk_bodies(id, rev, &body)
        } else {
            Vec::new()
        };
        let same = old.len() == new.len() && old.iter().zip(&new).all(|((_, a), b)| a == b);
        if same {
            continue;
        }
        let old_ids: Vec<Id> = old.iter().map(|(i, _)| *i).collect();
        let Ok((made, mut ops)) = writes(inner).chunks(&old_ids, &new) else {
            continue;
        };
        // 前のチャンクの埋め込みも消す (05 §2.2。ベクトルの索引からは下で除く)。
        let embeddings: Vec<Id> = inner
            .store
            .read()
            .ok()
            .map(|r| {
                old_ids
                    .iter()
                    .flat_map(|c| {
                        r.links_to(*c, evorag_memory::REL_EMBEDDING_OF)
                            .unwrap_or_default()
                    })
                    .map(|(e, _)| e)
                    .collect()
            })
            .unwrap_or_default();
        let w = writes(inner);
        ops.extend(embeddings.iter().flat_map(|e| w.delete_embedding(*e)));
        // 読んだ本文が今のまま (ターンが残っていて改訂の番号が合う) のときだけ書く (04 §7.7 の 4)。
        ops.push(evorag_memory::expect_turn(id, rev));
        if write_derived(inner, ops).await.is_err() {
            continue;
        }
        // 書いた後に、前のチャンクの行をベクトルの索引から除く。
        if !old_ids.is_empty() {
            let gone: std::collections::HashSet<Id> = old_ids.iter().copied().collect();
            let worker = inner.clone();
            let _ =
                tokio::task::spawn_blocking(move || embedding::remove_everywhere(&worker, &gone))
                    .await;
        }
        let docs: Vec<_> = made
            .iter()
            .map(|(cid, c)| recall::chunk_doc(*cid, c, &body.text))
            .collect();
        let ix2 = ix.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if !old_ids.is_empty() {
                ix2.remove(&old_ids.into_iter().collect())?;
            }
            ix2.add(docs)
        })
        .await;
    }
}

/// 日次の退避を作る (その日の分が無ければ、03 §7.1)。
pub(crate) fn backup_now(inner: &Inner) {
    if !enough_space(inner) {
        return;
    }
    match inner.store.daily_backup(inner.backup_dir.as_deref()) {
        Ok(Some(_)) => tracing::info!("daily backup written"),
        Ok(None) => {}
        Err(e) => tracing::warn!(error = %e, "daily backup failed"),
    }
}

/// 想起の状態を知らせる (埋め込みの作り直しの進み具合など)。
pub(crate) fn emit_recall_state(inner: &Inner) {
    emit(
        inner,
        Event::RecallStatus {
            state: inner.recall_state(),
        },
    );
}

/// 起動時: チャンクと語彙の索引を DB と突き合わせる。チャンクの無いターンにはチャンクを作り、元の
/// ターンが無いチャンク (古い版が消したターンなど、03 §4.2 の規則 12) は消す。`rebuild` なら索引を作り直す。
/// 消したチャンクの ID を返す (退避からも除くため)。
async fn sync_chunks(inner: &Arc<Inner>, rebuild: bool) -> Vec<Id> {
    let Some(ix) = inner.index.clone() else {
        return Vec::new();
    };
    // 新しいターンのチャンク化と重ならないように、鍵の下で行う。
    let _lock = inner.index_lock.lock().await;
    let started = std::time::Instant::now();
    let store = inner.store.clone();
    let Ok(plan) = tokio::task::spawn_blocking(move || recall::sync_plan(&store)).await else {
        return Vec::new();
    };
    let gone = plan.delete.clone();
    let mut docs = plan.keep;
    let deleted = plan.delete.len();
    let created = plan.create.len();
    if !plan.delete.is_empty() || !plan.create.is_empty() {
        let Ok((made, ops)) = writes(inner).chunks(&plan.delete, &plan.create) else {
            return Vec::new();
        };
        if write_derived(inner, ops).await.is_err() {
            tracing::warn!("chunks not written");
            return Vec::new();
        }
        docs.extend(made.iter().filter_map(|(cid, c)| {
            plan.texts
                .get(&c.turn)
                .map(|t| recall::chunk_doc(*cid, c, t))
        }));
    }
    let result = tokio::task::spawn_blocking(move || -> std::io::Result<usize> {
        if rebuild {
            ix.replace_all(docs)?;
        } else {
            // 区切りの鍵と単位の鍵の項目は、それぞれの入れ替えが指紋で合わせる (ここで除くと、起動のたびにすべての
            // 鍵を入れ替えることになる、04 §5.5)。
            let have = ix.snapshot().ids_where(|d| {
                !recall::is_segment_key(d) && !recall::is_unit_key(d) && !recall::is_title_key(d)
            });
            let want: std::collections::HashSet<Id> = docs.iter().map(|d| d.id).collect();
            let extra: std::collections::HashSet<Id> = have.difference(&want).copied().collect();
            if !extra.is_empty() {
                ix.remove(&extra)?;
            }
            ix.add(docs.into_iter().filter(|d| !have.contains(&d.id)).collect())?;
        }
        Ok(ix.snapshot().len() as usize)
    })
    .await;
    match result {
        Ok(Ok(n)) => tracing::info!(
            docs = n,
            created,
            deleted,
            rebuilt = rebuild,
            ms = started.elapsed().as_millis() as u64,
            "lexical index synced"
        ),
        _ => tracing::warn!("lexical index sync failed"),
    }
    gone
}

/// このセッションでメモリを添えるか。
fn memory_on(inner: &Inner, session: Id) -> bool {
    read_env(inner, evorag_memory::KIND_SESSION, session)
        .and_then(|e| e.body_as::<evorag_memory::SessionBody>().ok())
        .and_then(|b| b.memory)
        .unwrap_or(inner.memory_enabled)
}

/// `/sources [on|off]` (FR-409)。
async fn sources(inner: &Arc<Inner>, memory: Option<bool>) {
    let Some(sid) = current_session(inner) else {
        reject(inner, MessageKey::NoSession);
        return;
    };
    if let Some(on) = memory {
        let Some(session) = read_env(inner, evorag_memory::KIND_SESSION, sid) else {
            reject(inner, MessageKey::NoSession);
            return;
        };
        let Ok(ops) = writes(inner).set_session_memory(&session, on) else {
            return;
        };
        if let Err(e) = write(inner, ops).await {
            emit(
                inner,
                Event::Rejected {
                    error: Message::new(MessageKey::ResponseNotSaved).arg("detail", e),
                },
            );
            return;
        }
    }
    emit(
        inner,
        Event::SourcesInfo {
            memory: memory_on(inner, sid),
        },
    );
}

/// `/style` (FR-111、07 §3)。変えたら、データ根 (とジャーナル) に記録し、次の発話から効かせる。
async fn style(inner: &Arc<Inner>, set: Option<(evorag_types::api::StyleItem, String)>) {
    let mut changed = false;
    if let Some((item, value)) = set {
        let mut next = *inner.answer.lock().unwrap_or_else(|e| e.into_inner());
        if !next.set(item, &value) {
            emit(
                inner,
                Event::Rejected {
                    error: Message::new(MessageKey::StyleUnknownValue)
                        .arg("item", item.as_str())
                        .arg("value", value)
                        .arg("choices", item.choices().join(", ")),
                },
            );
            return;
        }
        let current = inner
            .store
            .read()
            .ok()
            .and_then(|r| evorag_memory::load_settings(&r).ok())
            .unwrap_or_default();
        let ops = match writes(inner).set_setting(&current, prompt::setting_name(item), &value) {
            Ok(ops) => ops,
            Err(e) => {
                emit(
                    inner,
                    Event::Rejected {
                        error: Message::new(MessageKey::ResponseNotSaved)
                            .arg("detail", e.to_string()),
                    },
                );
                return;
            }
        };
        if let Err(e) = write(inner, ops).await {
            emit(
                inner,
                Event::Rejected {
                    error: Message::new(MessageKey::ResponseNotSaved).arg("detail", e),
                },
            );
            return;
        }
        let mut cur = inner.answer.lock().unwrap_or_else(|e| e.into_inner());
        changed = *cur != next;
        *cur = next;
    }
    let values = inner
        .answer
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values();
    emit(inner, Event::StyleInfo { values, changed });
}

/// 伏せる値 (private・忘れた値) を確かめられるか。確かめられなければ、短い知らせを出して `false`
/// (往復の本文を出さない、04 §7.5)。
fn can_hide(inner: &Inner) -> bool {
    let ok = inner
        .store
        .read()
        .ok()
        .and_then(|r| masking::Hide::load(&r, inner.language))
        .is_some();
    if !ok {
        reject(inner, MessageKey::MaskUnavailable);
    }
    ok
}

/// 応答の出典の詳細 (FR-110)。
fn show_source(inner: &Inner, turn: Id, n: usize) {
    if !can_hide(inner) {
        return;
    }
    let marks = irrelevant_marks(inner, turn);
    let found = read_env(inner, evorag_memory::KIND_TURN, turn)
        .and_then(|e| e.body_as::<evorag_memory::TurnBody>().ok())
        .and_then(|b| recall::source_turns(&inner.store, &b, n, inner.language));
    let Some(turns) = found else {
        emit(
            inner,
            Event::Rejected {
                error: Message::new(MessageKey::SourceNotFound).arg("n", n.to_string()),
            },
        );
        return;
    };
    let title = recall::session_title(&inner.store, turns[0].body.session).unwrap_or_default();
    // 往復を代表するターン (利用者の発話) を、「無関係」の印の対象にする。
    let target = turns
        .iter()
        .find(|t| t.body.role == TurnRole::User)
        .unwrap_or(&turns[0])
        .envelope
        .id;
    let lines = turns
        .iter()
        .map(|t| (views::role(t.body.role), t.body.text.clone()))
        .collect();
    emit(
        inner,
        Event::SourceDetail {
            n,
            answer: turn,
            target,
            irrelevant: marks.contains(&target),
            title,
            at: turns[0].envelope.created_at,
            lines,
        },
    );
}

/// 応答 `answer` に付いた「無関係」の印の対象 (05 §5.2)。
fn irrelevant_marks(inner: &Inner, answer: Id) -> Vec<Id> {
    inner
        .store
        .read()
        .ok()
        .and_then(|r| evorag_memory::feedback_for_answer(&r, answer).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, b)| b.op == evorag_memory::FEEDBACK_IRRELEVANT)
        .map(|(_, b)| b.target)
        .collect()
}

/// セッションの中で「無関係」の印を付けた往復 (同じセッションの帯には出さない、05 §5.2)。
fn irrelevant_in_session(
    inner: &Inner,
    turns: &[evorag_memory::Turn],
) -> std::collections::HashSet<Id> {
    turns
        .iter()
        .filter(|t| t.body.role == TurnRole::Assistant)
        .flat_map(|t| irrelevant_marks(inner, t.envelope.id))
        .collect()
}

/// 応答の読み取り用の型に、帯と「無関係」の印を足す (05 §5.2)。
fn decorate(
    inner: &Inner,
    view: &mut evorag_types::api::TurnView,
    body: &evorag_memory::TurnBody,
    hidden: &std::collections::HashSet<Id>,
) {
    if body.role != TurnRole::Assistant {
        return;
    }
    view.irrelevant = irrelevant_marks(inner, view.id);
    let Some(obs) = &body.obs else {
        return;
    };
    view.band_nearby = obs
        .degraded
        .iter()
        .any(|d| d == evorag_memory::DEGRADED_NO_THRESHOLD);
    // 帯の発話の冒頭にも `[非表示]` の置き換えを当てる (05 §3.4)。
    let rtx = (!obs.band.is_empty())
        .then(|| inner.store.read().ok())
        .flatten();
    // 伏せる値を確かめられなければ、冒頭を出さない。
    let hide = rtx
        .as_ref()
        .and_then(|r| masking::Hide::load(r, inner.language));
    view.band = obs
        .band
        .iter()
        // 同じセッションの別の応答で印を付けた往復は出さない。この応答で付けたものは、取り消せるよう残す。
        .filter(|t| !hidden.contains(t) || view.irrelevant.contains(t))
        .filter_map(|&target| {
            let e = read_env(inner, evorag_memory::KIND_TURN, target)?;
            let b = e.body_as::<evorag_memory::TurnBody>().ok()?;
            let mut t = evorag_memory::Turn {
                envelope: e,
                body: b,
            };
            t.body.text = match (rtx.as_ref(), hide.as_ref()) {
                (Some(r), Some(h)) => h.text(r, &t),
                _ => String::new(),
            };
            let (e, b) = (t.envelope, t.body);
            let head: String = b
                .text
                .lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(30)
                .collect();
            Some(evorag_types::api::BandItem {
                target,
                title: recall::session_title(&inner.store, b.session).unwrap_or_default(),
                at: e.created_at,
                head,
            })
        })
        .collect();
}

/// 往復の代表のターンの、セッション名と利用者の発話の冒頭 (1 行、30 文字)。
fn exchange_head(inner: &Inner, turn: &evorag_memory::Turn) -> (String, String) {
    let head = turn
        .body
        .text
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(30)
        .collect();
    (
        recall::session_title(&inner.store, turn.body.session).unwrap_or_default(),
        head,
    )
}

/// `/memory` (FR-310、07 §3)。直前の応答の想起の観測値 (05 §3.6) と、このセッションの出典を示す。
fn show_memory(inner: &Inner) {
    use evorag_types::api::{MemoryItem, MemoryPlace, MemoryReport, MemorySource};
    let Some(sid) = current_session(inner) else {
        reject(inner, MessageKey::NoSession);
        return;
    };
    let turns = inner
        .store
        .read()
        .ok()
        .and_then(|r| evorag_memory::session_turns(&r, sid).ok())
        .unwrap_or_default();
    // このセッションの出典 (番号、応答、往復のターン)。
    let mut sources: Vec<(u32, Id, Vec<Id>, MemorySource)> = Vec::new();
    for t in turns.iter().filter(|t| t.body.role == TurnRole::Assistant) {
        let count = t.body.recall.as_ref().map_or(0, |r| r.sources.len()) as u32;
        let base = recall::source_base(&t.body);
        for n in base..base + count {
            let Some(st) = recall::source_turns(&inner.store, &t.body, n as usize, inner.language)
            else {
                continue;
            };
            let rep = st
                .iter()
                .find(|x| x.body.role == TurnRole::User)
                .unwrap_or(&st[0]);
            let (title, head) = exchange_head(inner, rep);
            let ids = st.iter().map(|x| x.envelope.id).collect();
            sources.push((n, t.envelope.id, ids, MemorySource { n, title, head }));
        }
    }
    sources.sort_by_key(|s| s.0);
    let last = turns
        .iter()
        .rev()
        .find(|t| t.body.role == TurnRole::Assistant);
    let mut items = Vec::new();
    let mut degraded = Vec::new();
    if let Some(t) = last {
        let obs = t.body.obs.clone().unwrap_or_default();
        degraded = obs.degraded.clone();
        // 応答のときのしきい値の記録が今も使えるなら、その値からの差を示す。
        let thr = inner
            .threshold
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|b| Some(b.version) == obs.threshold_version)
            .and_then(|b| calibration::usable(b).map(|(t, _)| t));
        let mine: Vec<&(u32, Id, Vec<Id>, MemorySource)> =
            sources.iter().filter(|s| s.1 == t.envelope.id).collect();
        let source_of = |id: Id| mine.iter().find(|s| s.2.contains(&id)).map(|s| s.0);
        // 帯と下の往復の冒頭にも `[非表示]` の置き換えを当てる (04 §7.5)。
        let rtx = inner.store.read().ok();
        let hide = rtx
            .as_ref()
            .and_then(|r| masking::Hide::load(r, inner.language));
        let head_of = |id: Id| {
            read_env(inner, evorag_memory::KIND_TURN, id)
                .and_then(|e| {
                    let body = e.body_as::<evorag_memory::TurnBody>().ok()?;
                    let mut t = evorag_memory::Turn { envelope: e, body };
                    // 伏せる値を確かめられなければ、冒頭を出さない。
                    t.body.text = match (rtx.as_ref(), hide.as_ref()) {
                        (Some(r), Some(h)) => h.text(r, &t),
                        _ => String::new(),
                    };
                    Some(t)
                })
                .map(|x| exchange_head(inner, &x))
                .unwrap_or_default()
        };
        let milli = |x: f64| (x * 1000.0).round() as i32;
        if obs.reranked.is_empty() {
            for s in &mine {
                items.push(MemoryItem {
                    target: s.2[0],
                    place: MemoryPlace::Attached,
                    n: Some(s.0),
                    title: s.3.title.clone(),
                    head: s.3.head.clone(),
                    score_milli: None,
                    delta_milli: None,
                });
            }
        }
        for r in &obs.reranked {
            let n = source_of(r.id);
            let place = if n.is_some() {
                MemoryPlace::Attached
            } else if obs.band.contains(&r.id) {
                MemoryPlace::Band
            } else {
                MemoryPlace::Below
            };
            let (title, head) = head_of(r.id);
            items.push(MemoryItem {
                target: r.id,
                place,
                n,
                title,
                head,
                score_milli: Some(milli(f64::from(r.score))),
                delta_milli: thr.map(|t| milli(f64::from(r.score) - t)),
            });
        }
        if obs.reranked.is_empty() {
            for b in &obs.band {
                let (title, head) = head_of(*b);
                items.push(MemoryItem {
                    target: *b,
                    place: MemoryPlace::Band,
                    n: None,
                    title,
                    head,
                    score_milli: None,
                    delta_milli: None,
                });
            }
        }
    }
    emit(
        inner,
        Event::MemoryInfo {
            report: MemoryReport {
                answer: last.map(|t| t.envelope.id),
                items,
                degraded,
                recall: inner.recall_state(),
                sources: sources.into_iter().map(|s| s.3).collect(),
            },
        },
    );
}

/// 帯の往復の詳細 (05 §5.2)。
fn show_band(inner: &Inner, answer: Id, target: Id) {
    if !can_hide(inner) {
        return;
    }
    let Some(turns) = recall::exchange_turns(&inner.store, target, inner.language) else {
        reject(inner, MessageKey::BandUnknown);
        return;
    };
    let title = recall::session_title(&inner.store, turns[0].body.session).unwrap_or_default();
    let lines = turns
        .iter()
        .map(|t| (views::role(t.body.role), t.body.text.clone()))
        .collect();
    emit(
        inner,
        Event::SourceDetail {
            n: 0,
            answer,
            target,
            irrelevant: irrelevant_marks(inner, answer).contains(&target),
            title,
            at: turns[0].envelope.created_at,
            lines,
        },
    );
}

/// その時のリランクの値とリランカー (想起への操作の記録に残す、03 §3.3)。
fn feedback_body(
    op: &str,
    answer: Id,
    target: Id,
    body: &evorag_memory::TurnBody,
) -> evorag_memory::RecallFeedbackBody {
    let obs = body.obs.as_ref();
    evorag_memory::RecallFeedbackBody {
        op: op.to_owned(),
        answer,
        target,
        score: obs
            .and_then(|o| o.reranked.iter().find(|r| r.id == target))
            .map(|r| r.score),
        reranker: obs.and_then(|o| o.reranker.clone()),
    }
}

/// 帯の往復を添えて、最新の応答を作り直す (05 §5.2)。再生成の信号は記録しない。
async fn attach_band(inner: &Arc<Inner>, answer: Id, target: Id) {
    if is_running(inner) {
        reject(inner, MessageKey::Busy);
        return;
    }
    if forgetting(inner) {
        reject(inner, MessageKey::ForgetInProgress);
        return;
    }
    let Some(sid) = current_session(inner) else {
        reject(inner, MessageKey::NoSession);
        return;
    };
    let turns = inner
        .store
        .read()
        .ok()
        .and_then(|r| evorag_memory::session_turns(&r, sid).ok())
        .unwrap_or_default();
    let Some(last_user) = turns.iter().rev().find(|t| t.body.role == TurnRole::User) else {
        reject(inner, MessageKey::BandNotLatest);
        return;
    };
    let uid = last_user.envelope.id;
    let latest = turns.iter().rev().find(|t| t.body.reply_to == Some(uid));
    let Some(latest) = latest.filter(|t| t.envelope.id == answer) else {
        reject(inner, MessageKey::BandNotLatest);
        return;
    };
    let obs = latest.body.obs.clone().unwrap_or_default();
    if !obs.band.contains(&target) {
        reject(inner, MessageKey::BandUnknown);
        return;
    }
    let fb = feedback_body(evorag_memory::FEEDBACK_ATTACH, answer, target, &latest.body);
    match writes(inner).recall_feedback(&fb) {
        Ok((_, ops)) => {
            if let Err(e) = write(inner, ops).await {
                tracing::warn!(error = %e, "recall feedback not written");
            } else {
                aliases::note_pending(inner);
                learning::mark_cases(inner);
            }
        }
        Err(e) => tracing::warn!(error = %e, "recall feedback not built"),
    }
    // 前に帯から添えたものに足す (05 §5.2 の「すでに添えた往復に足して」)。
    let mut extra = obs.user_attached;
    if !extra.contains(&target) {
        extra.push(target);
    }
    start_generation(inner, sid, uid, extra);
}

/// 「無関係」の印を付ける・取り消す (05 §5.2)。記録するだけで、判定もしきい値も変えない。
async fn toggle_irrelevant(inner: &Arc<Inner>, answer: Id, target: Id) {
    let Some(body) = read_env(inner, evorag_memory::KIND_TURN, answer)
        .and_then(|e| e.body_as::<evorag_memory::TurnBody>().ok())
    else {
        reject(inner, MessageKey::BandUnknown);
        return;
    };
    let existing = inner
        .store
        .read()
        .ok()
        .and_then(|r| evorag_memory::feedback_for_answer(&r, answer).ok())
        .unwrap_or_default()
        .into_iter()
        .find(|(_, b)| b.op == evorag_memory::FEEDBACK_IRRELEVANT && b.target == target);
    let w = writes(inner);
    let (ops, irrelevant) = match existing {
        // 取り消すときは、その印から導いた学習の事例も同じ書き込みで消す (13 §3.3、AC-FR-601-2)。
        Some((e, _)) => {
            let mut ops = w.delete_feedback(e.id);
            ops.extend(learning::feedback_case_deletes(inner, answer, e.id));
            (Ok(ops), false)
        }
        None => (
            w.recall_feedback(&feedback_body(
                evorag_memory::FEEDBACK_IRRELEVANT,
                answer,
                target,
                &body,
            ))
            .map(|(_, ops)| ops),
            true,
        ),
    };
    let written = match ops {
        Ok(ops) => write(inner, ops).await.is_ok(),
        Err(_) => false,
    };
    if !written {
        reject(inner, MessageKey::FeedbackNotSaved);
        return;
    }
    learning::mark_cases(inner);
    if irrelevant {
        // その往復を別名で候補に足していれば、その別名を外す。「無関係」の付いた応答の往復の別名も求め直す
        // (04 §5.9 の「外すとき」・「足す時機」)。
        aliases::drop_harmful(inner, answer, target).await;
        aliases::after_signal(inner, answer).await;
    }
    emit(
        inner,
        Event::IrrelevantChanged {
            answer,
            target,
            irrelevant,
        },
    );
}

/// 生成を始める。`extra` は利用者が帯から選んで添えた往復 (05 §5.2)。
fn start_generation(inner: &Arc<Inner>, session: Id, user_turn: Id, extra: Vec<Id>) {
    let (cancel_tx, cancel_rx) = oneshot::channel();
    let worker = inner.clone();
    let task = tokio::spawn(async move {
        generate(&worker, session, user_turn, extra, cancel_rx).await;
    });
    let previous = inner
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .running
        .replace(Running {
            cancel: Some(cancel_tx),
            task,
            done: false,
        });
    // 前の生成の task は終わりかけている。終了のときに待てるように残す。
    if let Some(p) = previous {
        inner
            .background
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(p.task);
    }
}

/// 凍結の核・選べる既定・順 4 (`frame`: プロファイルの本文) のシステムプロンプト (05 §4.1 の順 1〜4)。
/// 答え方の既定と順 4 が変わらなければ、ターンをまたいで同じバイト列になる (ADR-0017、AC-FR-304-5・AC-FR-316-1)。
fn system_with(
    inner: &Inner,
    defaults: &prompt::AnswerDefaults,
    frame: Option<&str>,
) -> ChatMessage {
    let mut text = prompt::system_prompt(inner.language, defaults);
    if let Some(t) = frame {
        text = prompt::with_fact_table(text, t);
    }
    ChatMessage::new(Role::System, text)
}

/// 履歴 (前のターンが始めた位置から) のトークン数の見積もり。
fn history_estimate(conv: &Conversation) -> usize {
    let start = conv.from.map_or(0, |f| {
        conv.past
            .iter()
            .position(|p| p.turn >= f)
            .unwrap_or(conv.past.len())
    });
    conv.past[start..]
        .iter()
        .map(|p| context::estimate(&p.message.content))
        .sum()
}

/// 次のターンのシステムプロンプトの順 4 に置くプロファイル (05 §4.1、04 §5.4)。要求を組み立てる前に選び、古い
/// 発言を省いたと分かったら [`Frame::compacted`] で選び直し、応答の要求では [`Frame::commit`] で置いたものを覚える。
pub(crate) struct Frame(profile::Pick);

impl Frame {
    /// セッション `session` の次のターン (会話 `conv`) に置くもの。
    pub(crate) async fn of(inner: &Arc<Inner>, session: Id, conv: &Conversation) -> Self {
        let history = history_estimate(conv);
        Self(profile::Pick::of(inner, session, history).await)
    }

    /// 置く本文。
    pub(crate) fn text(&self) -> Option<&str> {
        self.0.chosen().map(|p| p.text.as_str())
    }

    /// 置くプロファイルの版 (応答のターンの観測値 `profile`、05 §3.6)。
    fn profile_version(&self) -> Option<String> {
        self.0.chosen().map(|p| p.version.clone())
    }

    /// 古い発言をまとめて省いた (どのみち処理し直すので、新しいものに差し替える、05 §4.1)。置くものが変わったら
    /// 真 (呼び手は組み立て直す)。
    fn compacted(&mut self) -> bool {
        self.0.compacted()
    }

    /// 応答の要求に置いたものを覚える。差し替えたら、先読みの世代を上げる (05 §4.5)。
    fn commit(&self, inner: &Inner, session: Id) {
        self.0.commit(inner, session);
    }
}

/// 次のターンのシステムプロンプト (置いているものを変えずに選ぶ。次のターンの分と先読みが使う) と、順 4 を置くか。
pub(crate) async fn system_for_next(
    inner: &Arc<Inner>,
    session: Id,
    defaults: &prompt::AnswerDefaults,
    conv: &Conversation,
) -> (ChatMessage, bool) {
    let frame = Frame::of(inner, session, conv).await;
    let text = frame.text();
    (system_with(inner, defaults, text), text.is_some())
}

/// LLM に送る会話 (05 §4.1)。
pub(crate) struct Conversation {
    /// 発話 `user_turn` より前の発言 (失敗した応答と、この発話への前の応答は除く)。
    pub(crate) past: Vec<context::Past>,
    /// 今の発話の本文と、記録した時刻。
    pub(crate) current: Option<(String, i64)>,
    /// 前のターンが履歴を始めた位置 (05 §4.2)。
    pub(crate) from: Option<Id>,
    /// 次に振る出典の番号 (05 §5.1)。
    pub(crate) next_source: u32,
}

/// 発話の先頭に、記録した時刻から作った日時を付ける (05 §4.1。後のターンでも同じ文字列になる)。
fn stamped(lang: PromptLanguage, at_ms: i64, text: &str) -> String {
    format!("{} {text}", prompt::stamp(lang, at_ms))
}

pub(crate) fn conversation(inner: &Inner, session: Id, user_turn: Id) -> Conversation {
    let rtx = inner.store.read().ok();
    let mut turns = rtx
        .as_ref()
        .and_then(|r| evorag_memory::session_turns(r, session).ok())
        .unwrap_or_default();
    // 忘れるの指示と合わないターンの本文は送らず、伏せ字の印だけにする (04 §7.2)。伏せ字にしないで忘れた範囲は
    // `[非表示]` にする (04 §7.1 の「今のセッションの履歴」。private は残す)。確かめられなければ、忘れるの指示の
    // 掛かるターンを確かめられないので、本文を送らない側に倒す。
    match rtx
        .as_ref()
        .and_then(|r| masking::Hide::load(r, inner.language))
    {
        Some(hide) => {
            for t in &mut turns {
                if !hide.withhold(t) {
                    hide.hide_forgotten(t);
                }
            }
        }
        None => {
            let marker = evorag_memory::redaction_marker(inner.language.as_str());
            for t in &mut turns {
                t.body.text = marker.to_owned();
            }
        }
    }
    let mut c = Conversation {
        past: Vec::new(),
        current: None,
        from: None,
        next_source: recall::next_source_number(&turns),
    };
    for t in &turns {
        let id = t.envelope.id;
        if id > user_turn {
            break;
        }
        if id == user_turn {
            c.current = Some((t.body.text.clone(), t.envelope.created_at.as_millis()));
            continue;
        }
        // 今作り直す発話への前の応答は、履歴にも位置の引き継ぎにも使わない。
        if t.body.reply_to == Some(user_turn) {
            continue;
        }
        if let Some(f) = t.body.obs.as_ref().and_then(|o| o.history_from) {
            c.from = Some(f);
        }
        let (role, exchange, content) = match t.body.role {
            TurnRole::User => (
                Role::User,
                id,
                stamped(
                    inner.language,
                    t.envelope.created_at.as_millis(),
                    &t.body.text,
                ),
            ),
            TurnRole::Assistant => (
                Role::Assistant,
                t.body.reply_to.unwrap_or(id),
                t.body.text.clone(),
            ),
            TurnRole::System => continue,
        };
        // 失敗した応答は送らない。
        if t.body.state == TurnState::Failed {
            continue;
        }
        c.past.push(context::Past {
            turn: id,
            exchange,
            message: ChatMessage::new(role, content),
        });
    }
    c
}

/// ログに出す失敗の分類 (llama-server のエラーの本文は出さない)。
fn outcome_error_kind(o: &Outcome) -> String {
    match o {
        Outcome::Failed(LlmError::Http { status, .. }) => format!("http {status}"),
        Outcome::Failed(LlmError::Connect(_)) => "connect".into(),
        Outcome::Failed(LlmError::Cut(_)) => "cut".into(),
        Outcome::Failed(LlmError::Server(_)) => "server".into(),
        Outcome::Failed(_) => "protocol".into(),
        Outcome::ThinkingExhausted => THINKING_EXHAUSTED.into(),
        Outcome::ThinkingUnclosed => THINKING_UNCLOSED.into(),
        _ => String::new(),
    }
}

enum Outcome {
    Completed,
    Interrupted(Cancel),
    Failed(LlmError),
    /// 本文が空のまま思考で生成の上限を使い切った (06 §6.1)。
    ThinkingExhausted,
    /// 本文の頭の `<think>` が、`</think>` の無いまま終わった (06 §6.1)。
    ThinkingUnclosed,
}

/// 思考で上限を使い切った応答のターンの `error` (06 §6.1)。
const THINKING_EXHAUSTED: &str = "thinking_exhausted";
/// 本文の頭の思考が閉じなかった応答のターンの `error` (06 §6.1)。
const THINKING_UNCLOSED: &str = "thinking_unclosed";

/// 時間をミリ秒の `u32` にする (観測値の形。入らなければ `None`)。
fn as_ms(d: std::time::Duration) -> Option<u32> {
    u32::try_from(d.as_millis()).ok()
}

/// 言い直して引けた問いか (05 §3.6 の `rephrase`、v0.4): 同じセッションの直前の発話の応答の候補 (v0.4 の
/// 観測値) に、今回添えた往復がどれも無ければ、直前の発話のターン。直前の応答に候補の記録が無ければ `None`。
fn rephrased(inner: &Inner, session: Id, user_turn: Id, attached: &[Id]) -> Option<Id> {
    let rtx = inner.store.read().ok()?;
    let turns = evorag_memory::session_turns(&rtx, session).ok()?;
    let prev_user = turns
        .iter()
        .rev()
        .find(|t| t.body.role == TurnRole::User && t.envelope.id < user_turn)?
        .envelope
        .id;
    let prev_answer = turns
        .iter()
        .rev()
        .find(|t| t.body.reply_to == Some(prev_user) && t.body.role == TurnRole::Assistant)?;
    let cands = &prev_answer.body.obs.as_ref()?.candidates;
    if cands.is_empty() {
        return None;
    }
    // 添えた往復の代表のターン (利用者の発話。応答はその発話)。
    let reps: Vec<Id> = attached
        .iter()
        .filter_map(|id| match rtx.get(evorag_memory::KIND_TURN, *id) {
            Ok(Some(evorag_store::Read::Ok(e))) => {
                e.body_as::<evorag_memory::TurnBody>()
                    .ok()
                    .map(|b| match b.role {
                        TurnRole::User => *id,
                        _ => b.reply_to.unwrap_or(*id),
                    })
            }
            _ => None,
        })
        .collect();
    (!reps.is_empty() && reps.iter().all(|r| cands.iter().all(|c| c.id != *r))).then_some(prev_user)
}

/// その時刻 (ms) の UTC からのずれ (分。発話のターンの `tz_offset`、05 §3.6)。分からなければ `None`。
fn tz_offset_minutes(ms: i64) -> Option<i32> {
    localtime::offset(ms).map(|s| s / 60)
}

/// 今の時刻と UTC からのずれ。先読みの問いの日付の範囲を解く (発話のターンの `tz_offset` と同じ求め方、
/// 05 §3.1 の 6 の「先読みでも求める」・§4.5)。
pub(crate) fn spoken_now(inner: &Inner) -> evorag_memory::derive::dates::Spoken {
    let at = inner.clock.now();
    evorag_memory::derive::dates::Spoken {
        at,
        offset_minutes: tz_offset_minutes(at.as_millis()),
    }
}

/// 発話のターンの観測値 (05 §3.6、v0.4): UTC からのずれ、同じセッションの前の発話からの時間、起動の後の最初の
/// 発話なら起動したときに残っていた裏の処理の手順。
fn user_obs(inner: &Inner, session: Id) -> evorag_memory::TurnObs {
    let now = inner.clock.now().as_millis();
    let prev = inner
        .store
        .read()
        .ok()
        .and_then(|r| evorag_memory::session_turns(&r, session).ok())
        .and_then(|ts| {
            ts.iter()
                .rev()
                .find(|t| t.body.role == TurnRole::User)
                .map(|t| t.envelope.created_at.as_millis())
        });
    evorag_memory::TurnObs {
        tz_offset: tz_offset_minutes(now),
        idle: prev.and_then(|p| u64::try_from((now - p) / 1000).ok()),
        pending_at_start: inner
            .pending_at_start
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take(),
        ..Default::default()
    }
}

async fn generate(
    inner: &Arc<Inner>,
    session: Id,
    user_turn: Id,
    extra: Vec<Id>,
    mut cancel: oneshot::Receiver<Cancel>,
) {
    // 先に済ませる処理を止める (応答の経路が先、06 §4)。
    inner.pre.stop();
    emit(
        inner,
        Event::ResponseStarted {
            reply_to: user_turn,
        },
    );
    let started_at = std::time::Instant::now();
    // 応答ごとの短い追跡 ID (発話の ID の末尾、02 §7)。
    let trace = format!("{user_turn}")
        .chars()
        .rev()
        .take(8)
        .collect::<String>();
    let (llm, server, _) = inner.conn();
    let n_ctx = server.n_ctx as usize;
    let reserve = context::reserve_for_output(n_ctx, inner.reserve);
    let conv = conversation(inner, session, user_turn);
    // システムプロンプトは凍結の核・選べる既定・順 4 (プロファイル) だけ。日時と引用は今の発話の側に置く
    // (ADR-0017)。
    let defaults = *inner.answer.lock().unwrap_or_else(|e| e.into_inner());
    // 順 4 は、差し替えの時機が来たときだけ新しいものにする (05 §4.1、FR-419)。
    let mut frame = Frame::of(inner, session, &conv).await;
    let budgets = context::frame_budgets(n_ctx, reserve, frame.text().is_some());
    let (text, at) = conv
        .current
        .clone()
        .unwrap_or_else(|| (String::new(), inner.clock.now().as_millis()));
    // 以前の会話を引く (05 §3)。このセッションでメモリを切っていれば引かない (FR-409)。先読みした枠があれば、
    // 当たりを判定する (05 §4.5): (a) 本文が下書きと同じ、(b) 本文は違うが枠が同じ、(c) 枠が違う。
    let prefetched = inner.pre.take(session).filter(|_| extra.is_empty());
    let (memory, prefetch_kind) = if memory_on(inner, session) {
        // v0.5 の根で、後継の値がまだ単位になっていないかもしれない往復を除くため (04 §7.5)。
        let units_check = units_check(inner);
        let attach = async |large: bool| {
            recall::attach(
                &inner.store,
                inner.index.as_deref(),
                inner.language,
                &*llm,
                &inner.tokens,
                &server.model_key,
                budgets.recall,
                large,
                session,
                user_turn,
                conv.next_source,
                &inner.rerank_mode(),
                inner.vector_query().as_ref(),
                &extra,
                units_check.as_ref(),
            )
            .await
        };
        // 添える直前のふるい分け (05 §3.4): 先読みの枠のターンが今も添えられるか。
        let usable = |p: &precompute::Prefetched| {
            recall::still_attachable(
                &inner.store,
                &p.attached.attached,
                inner.language,
                units_check.as_ref(),
            )
        };
        match prefetched {
            Some(p) if p.draft == text && usable(&p) => (Some(p.attached), "a"),
            Some(p) if usable(&p) => {
                let again = attach(true).await;
                if again.quote.is_some()
                    && again.body == p.attached.body
                    && again.attached == p.attached.attached
                {
                    (Some(p.attached), "b")
                } else {
                    (Some(attach(false).await), "c")
                }
            }
            Some(_) => (Some(attach(false).await), "c"),
            None => (Some(attach(false).await), evorag_memory::PREFETCH_NONE),
        }
    } else {
        (None, evorag_memory::PREFETCH_NONE)
    };
    if matches!(prefetch_kind, "a" | "b") {
        inner.points.mark("prefetch_used");
    }
    let quote = memory.as_ref().and_then(|m| m.quote.clone());
    let current = stamped(inner.language, at, &text);
    let assemble = async |frame: Option<&str>| {
        context::assemble(
            &*llm,
            &inner.tokens,
            &server.model_key,
            n_ctx,
            reserve,
            system_with(inner, &defaults, frame),
            conv.past.clone(),
            quote.clone().map(|q| ChatMessage::new(Role::User, q)),
            (user_turn, ChatMessage::new(Role::User, current.clone())),
            conv.from,
        )
        .await
    };
    let mut assembled = assemble(frame.text()).await;
    // 古い発言をまとめて省いたターンでは、どのみち処理し直すので、新しいものに差し替える (05 §4.1)。
    let compacted = conv.from.is_some_and(|f| assembled.history_from != f);
    if compacted && frame.compacted() {
        assembled = assemble(frame.text()).await;
    }
    // 置いたものを覚える。差し替えたら、先読みの世代を上げる (05 §4.5)。
    frame.commit(inner, session);
    let recall_obs = memory.as_ref().map(|m| m.obs.clone()).unwrap_or_default();
    let obs = evorag_memory::TurnObs {
        source_base: Some(conv.next_source),
        history_from: Some(assembled.history_from),
        recall_position: quote
            .is_some()
            .then(|| evorag_memory::RECALL_SEPARATE_MESSAGE.to_owned()),
        answer: defaults.record(),
        reranked: recall_obs.reranked,
        reranker: recall_obs.reranker,
        threshold_version: recall_obs.threshold_version,
        band: recall_obs.band,
        user_attached: recall_obs.user_attached,
        degraded: recall_obs.degraded,
        fact_table: None,
        profile: frame.profile_version(),
        candidates: recall_obs.candidates,
        query: recall_obs.query,
        packed: recall_obs.packed,
        units: recall_obs.units,
        timing: recall_obs.timing,
        enumerate: recall_obs.enumerate,
        alias_hits: recall_obs.alias_hits,
        recall_params: recall_obs.recall_params,
        rephrase: memory
            .as_ref()
            .filter(|m| m.record.decision == evorag_memory::RecallDecision::Fire)
            .and_then(|m| rephrased(inner, session, user_turn, &m.attached)),
        versions: [
            ("recall".to_owned(), recall::RECALL_VERSION.to_owned()),
            ("context".to_owned(), context::CONTEXT_VERSION.to_owned()),
        ]
        .into_iter()
        .chain(inner.unit_index.is_some().then(|| {
            (
                "unit_index".to_owned(),
                evorag_memory::unit_index::UNIT_INDEX_VERSION.to_string(),
            )
        }))
        .chain(inner.unit_index.is_some().then(|| {
            (
                "enumerate".to_owned(),
                enumerate::ENUMERATE_VERSION.to_string(),
            )
        }))
        .chain(
            (inner.unit_index.is_some() && inner.switches.alias_keys)
                .then(|| ("alias".to_owned(), evorag_memory::ALIAS_VERSION.to_string())),
        )
        // 問いの分析の語の一覧の版と、候補に使った単位の索引の世代の導出の指紋の頭 (05 §3.6、v0.6 の根)。
        .chain(inner.unit_index.is_some().then(|| {
            (
                "query_words".to_owned(),
                evorag_retrieval::window::QUERY_WORDS_VERSION.to_string(),
            )
        }))
        .chain(recall_obs.derive.map(|head| ("derive".to_owned(), head)))
        // 使っている学習の採用の ID (13 §8.3)。
        .chain(
            recall_obs
                .adoption
                .map(|id| ("adoption".to_owned(), id.to_string())),
        )
        .collect(),
        ..Default::default()
    };
    let mut obs = obs;
    if obs.rephrase.is_some() {
        // 言い直して引けた応答: 確定していないきっかけ (長い待機の始めにも足す、04 §5.9)。
        aliases::note_pending(inner);
    }
    let req = ChatRequest {
        messages: assembled.messages,
        generation: inner.generation.clone(),
        // 応答は最初のスロット (06 §4)。
        id_slot: (server.total_slots > 1).then_some(0),
        model: None,
        extra: inner.request_extra.clone(),
    };

    let mut text = String::new();
    // 思考の断片と本文の頭の思考は数えて捨て、TTFT は最初の本文の断片までで数える (06 §6.1 の「応答の経路」)。
    let mut thought = reply_thinking::ReplyThinking::default();
    let mut processed: Option<u64> = None;
    let fed = |inner: &Arc<Inner>, text: &mut String, f: reply_thinking::Fed| {
        if f.thinking {
            // 考えていることだけを 1 回知らせる (07 §2.2)。経過の秒は画面が数える。
            emit(
                inner,
                Event::Thinking {
                    reply_to: user_turn,
                },
            );
        }
        if let Some(d) = f.body {
            text.push_str(&d);
            emit(
                inner,
                Event::Token {
                    reply_to: user_turn,
                    text: d,
                },
            );
        }
    };
    let outcome = tokio::select! {
        c = &mut cancel => Outcome::Interrupted(c.unwrap_or(Cancel::User)),
        started = llm.chat(req) => match started {
            Err(e) => Outcome::Failed(e),
            Ok(mut stream) => loop {
                tokio::select! {
                    c = &mut cancel => {
                        // ストリームを落として接続を閉じる (06 §4)。
                        drop(stream);
                        break Outcome::Interrupted(c.unwrap_or(Cancel::User));
                    }
                    ev = stream.next() => match ev {
                        Some(Ok(ChatEvent::Delta(d))) => {
                            let f = thought.delta(&d, started_at.elapsed());
                            fed(inner, &mut text, f);
                        }
                        Some(Ok(ChatEvent::Reasoning(_))) => {
                            // 思考の本文は見せも保存もしない (数えるだけ)。
                            let f = thought.reasoning(started_at.elapsed());
                            fed(inner, &mut text, f);
                        }
                        Some(Ok(ChatEvent::Done { finish_reason, usage })) => {
                            processed = usage.and_then(|u| u.processed);
                            let length = finish_reason.as_deref() == Some("length");
                            break match thought.finish(&text, length) {
                                reply_thinking::End::Text { rest } => {
                                    if !rest.is_empty() {
                                        fed(inner, &mut text, reply_thinking::Fed {
                                            thinking: false,
                                            body: Some(rest),
                                        });
                                    }
                                    Outcome::Completed
                                }
                                // 思考で上限を使い切った・本文の頭の思考が閉じなかった応答は失敗のターン (06
                                // §6.1)。再試行しない (06 §7)。
                                reply_thinking::End::Exhausted => Outcome::ThinkingExhausted,
                                reply_thinking::End::Unclosed => Outcome::ThinkingUnclosed,
                            };
                        }
                        Some(Err(e)) => break Outcome::Failed(e),
                        None => break Outcome::Failed(LlmError::Cut("the stream ended".into())),
                    }
                }
            },
        },
    };
    let ended_at = started_at.elapsed();

    // 本文は出さない。長さ・件数・時間・分類だけ (NFR-502)。
    tracing::info!(
        trace = %trace,
        outcome = match &outcome {
            Outcome::Completed => "completed",
            Outcome::Interrupted(Cancel::User) => "interrupted",
            Outcome::Interrupted(Cancel::Shutdown) => "shutdown",
            Outcome::Failed(_) | Outcome::ThinkingExhausted | Outcome::ThinkingUnclosed => "failed",
        },
        error = outcome_error_kind(&outcome),
        reasoning_deltas = thought.deltas(),
        decision = memory.as_ref().map_or("off", |m| match m.record.decision {
            evorag_memory::RecallDecision::Fire => "fire",
            evorag_memory::RecallDecision::Abstain => "abstain",
            evorag_memory::RecallDecision::Skip => "skip",
        }),
        attached = memory.as_ref().map_or(0, |m| m.attached.len()),
        reply_chars = text.chars().count(),
        ms = started_at.elapsed().as_millis() as u64,
        "response"
    );
    let (state, notice, error) = match &outcome {
        Outcome::Completed => (TurnState::Completed, None, None),
        Outcome::Interrupted(c) => {
            let key = match c {
                Cancel::User => MessageKey::Interrupted,
                Cancel::Shutdown => MessageKey::InterruptedByShutdown,
            };
            (
                TurnState::Interrupted,
                Some(Message::new(key)),
                Some(format!("interrupted:{c:?}").to_lowercase()),
            )
        }
        Outcome::Failed(e) => (TurnState::Failed, Some(llm_message(e)), Some(e.to_string())),
        Outcome::ThinkingExhausted => (
            TurnState::Failed,
            Some(Message::new(MessageKey::ResponseThinkingExhausted)),
            Some(THINKING_EXHAUSTED.to_owned()),
        ),
        Outcome::ThinkingUnclosed => (
            TurnState::Failed,
            Some(Message::new(MessageKey::ResponseThinkingUnclosed)),
            Some(THINKING_UNCLOSED.to_owned()),
        ),
    };
    // 応答の経路を始めてから最初の本文までの時間と、処理したトークン数 (05 §3.6、v0.4)。
    obs.prefetch = Some(evorag_memory::PrefetchObs {
        kind: prefetch_kind.to_owned(),
        ttft_ms: thought.ttft().and_then(as_ms),
        processed: processed.and_then(|n| u32::try_from(n).ok()),
    });
    // 思考するモデルの、最初の思考の断片までの時間と思考の時間 (05 §3.6、v0.6。思考しなければ書かない)。
    obs.reasoning_first_ms = thought.reasoning_first().and_then(as_ms);
    obs.thinking_ms = thought.thinking(ended_at).and_then(as_ms);
    let g = &inner.generation;
    let turn = AssistantTurn {
        state,
        text,
        model_key: Some(server.model_key.clone()),
        generation: Some(GenerationRecord {
            temperature: g.temperature,
            top_p: g.top_p,
            max_tokens: g.max_tokens,
            seed: g.seed,
        }),
        attached: memory
            .as_ref()
            .map(|m| m.attached.clone())
            .unwrap_or_default(),
        error,
        recall: memory.map(|m| m.record),
        obs: Some(obs),
    };
    // 応答を書く。セッションと発話は読み直した最新のものを使う。
    let session_env = read_env(inner, evorag_memory::KIND_SESSION, session);
    let user_env = read_env(inner, evorag_memory::KIND_TURN, user_turn);
    let written = match (session_env, user_env) {
        (Some(s), Some(u)) => match writes(inner).assistant_turn(&s, &u, turn) {
            Ok((id, ops)) => write(inner, ops).await.map(|()| id),
            Err(e) => Err(e.to_string()),
        },
        _ => Err("the session or the utterance is gone".into()),
    };
    // 次のターンの分を先に処理させる (05 §4.5)。「生成中」を解く前に始める (次の発話の応答の経路が、
    // 始める前に必ず止めるように)。
    if matches!(outcome, Outcome::Completed) && written.is_ok() {
        precompute::warm_next(inner, session);
    }
    // 終わりのイベントを出す前に「生成中」を解く (イベントを受けてすぐ次を送っても断られないように)。
    // task の handle は残し、終了のときに待つ。
    if let Some(r) = inner
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .running
        .as_mut()
    {
        r.done = true;
    }
    match written
        .ok()
        .and_then(|id| read_env(inner, evorag_memory::KIND_TURN, id))
    {
        Some(env) => {
            index_turns(inner, Some(session), vec![env.id]);
            recount_after_turn(inner);
            if let Ok(t) = env.body_as::<evorag_memory::TurnBody>() {
                let session_turns = inner
                    .store
                    .read()
                    .ok()
                    .and_then(|r| evorag_memory::session_turns(&r, t.session).ok())
                    .unwrap_or_default();
                let hidden = irrelevant_in_session(inner, &session_turns);
                let mut view = views::turn_of(&env, &t);
                decorate(inner, &mut view, &t, &hidden);
                learning::mark_watch(inner);
                emit(inner, Event::ResponseFinished { turn: view, notice });
            }
        }
        None => emit(
            inner,
            Event::Rejected {
                error: Message::new(MessageKey::ResponseNotSaved).arg("detail", "write failed"),
            },
        ),
    }
}
