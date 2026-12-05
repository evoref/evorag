//! 画面の状態と操作 (07 §2・§3)。端末に依存しない (試験しやすくするため)。
//!
//! キーとコアのイベントを受けて状態を変え、コアへの命令 (`Action`) を返す。描画は `render`。

use evorag_types::api::{
    BackgroundState, Command, Event, ForgetState, ForgottenAspect, ForgottenUnit, MemoryFallback,
    MemoryOutline, MemoryState, ModelRoleInfo, OldRootState, OutlineTopics, PrivateCause,
    PrivateScope, RecallState, Role, RoleStatus, SessionView, StyleItem, Timeline, TimelineScope,
    TopicEntry, TopicView, TurnStatus, TurnView, UnitAspect, UnitDate, UnitDateBasis, UnitGroup,
    UnitGroupKey, UnitHistory, UnitLayer, UnitLine, UnitList, UnitOp, UnitRef, UnitRow, UnitRowRef,
    UnitStatus, UnitSubject, UnitTenseKind, UnitsNote,
};
use evorag_types::{Id, MessageKey};

use crate::catalog::Catalog;
use crate::forget::ForgetConfirm;
use crate::input::InputBox;
use crate::old_root::OldRootAsk;
use crate::slash::{self, Slash, TimelineArg};

/// キーの種類 (crossterm に依存しない形)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter {
        newline: bool,
    },
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Esc,
    CtrlC,
    CtrlQ,
    /// 外部のエディタで書く (07 §2.4)。
    CtrlE,
    /// 出典の番号を選ぶ (07 §2.5)。
    Tab,
    Paste(String),
    /// キーを離した (知らせの届く端末だけ。処分を送ったキーの見分けに使う、07 §3)。
    Released(Box<Key>),
}

/// 画面からコアへ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Command(Command),
    /// セッションの一覧を照会して窓を開く (照会は呼び出し側がコアに行う)。
    ListSessions,
    /// 入力欄の内容を外部のエディタで開く (端末の操作は呼び出し側)。
    OpenEditor,
    Quit,
}

/// 役割の状態の名前の文言キー。
fn status_key(s: RoleStatus) -> MessageKey {
    match s {
        RoleStatus::Unset => MessageKey::UiRoleStatusUnset,
        RoleStatus::Waiting => MessageKey::UiRoleStatusWaiting,
        RoleStatus::Ready => MessageKey::UiRoleStatusReady,
        RoleStatus::Mismatch => MessageKey::UiRoleStatusMismatch,
    }
}

/// memory の役割の行の状態の名前 (設定していなければ「chat と同じ」、06 §2.1)。
fn role_status_key(r: &ModelRoleInfo) -> MessageKey {
    if r.role == MEMORY_ROLE && r.status == RoleStatus::Unset {
        MessageKey::UiRoleStatusSameAsChat
    } else {
        status_key(r.status)
    }
}

/// memory の役割の名前 (06 §2.1)。
const MEMORY_ROLE: &str = "memory";

/// memory の役割を使えない理由の文言キー (06 §2.1)。
pub fn memory_reason_key(r: MemoryFallback) -> MessageKey {
    match r {
        MemoryFallback::Waiting => MessageKey::UiMemoryReasonWaiting,
        MemoryFallback::Mismatch => MessageKey::UiMemoryReasonMismatch,
        MemoryFallback::ProbeFailed => MessageKey::UiMemoryReasonProbeFailed,
    }
}

/// embed・rerank・memory の役割が、使えない理由の知らせ (繋がらない、記録と違う、06 §3)。使えれば `None`。
/// memory は使えない間 chat で代行することを示す (06 §2.1)。
pub fn role_notice(catalog: &Catalog, r: &ModelRoleInfo) -> Option<String> {
    let file = |m: &Option<(String, String)>| m.as_ref().map(|c| c.0.clone()).unwrap_or_default();
    if r.role == MEMORY_ROLE {
        return match r.status {
            RoleStatus::Waiting => Some(catalog.key(MessageKey::CliMemoryWaiting)),
            RoleStatus::Mismatch => Some(catalog.with(
                MessageKey::CliMemoryMismatch,
                &[
                    ("recorded", &file(&r.recorded)),
                    ("connected", &file(&r.connected)),
                ],
            )),
            RoleStatus::Unset | RoleStatus::Ready => None,
        };
    }
    match r.status {
        RoleStatus::Waiting => Some(catalog.with(MessageKey::CliRoleWaiting, &[("role", &r.role)])),
        RoleStatus::Mismatch => Some(catalog.with(
            MessageKey::CliRoleMismatch,
            &[
                ("role", &r.role),
                ("recorded", &file(&r.recorded)),
                ("connected", &file(&r.connected)),
            ],
        )),
        RoleStatus::Unset | RoleStatus::Ready => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    Chat,
    Sessions {
        list: Vec<SessionView>,
        selected: usize,
    },
    ConfirmDelete,
    /// `/delete` の前に、取り込んだ古い根の処分を求める (04 §7.1、07 §3)。処分が済めば削除の確認に進む。
    ConfirmDeleteOldRoot(OldRootAsk),
    Help,
    /// 出典・帯の往復の詳細の窓 (FR-110、05 §5.2)。`row` は窓の下の操作の位置。
    Detail {
        answer: Id,
        target: Id,
        /// 帯の往復 (「添えて作り直す」を選べる)。出典なら偽。
        band: bool,
        irrelevant: bool,
        title: String,
        body: String,
        row: usize,
    },
    /// 答え方の既定を選ぶ窓 (07 §3 の `/style`)。`choice` は項目ごとの値の位置。
    Style {
        row: usize,
        choice: [usize; 3],
        initial: [usize; 3],
    },
    /// スクロールできる窓 (単位の一覧・置き換えの履歴・忘れた単位の一覧、07 §3)。`scroll` は上から飛ばす行の数。
    Panel {
        title: String,
        body: String,
        scroll: usize,
    },
    /// `/private` の確認の画面 (07 §3、04 §7.1)。既定のまま Enter で実行できる。選べる範囲は
    /// [`UnitRef::private_scopes`] (「後継まで」は辞書の属性の `world` だけ、04 §7.5)。
    ConfirmPrivate {
        target: UnitRef,
        /// 対象の行 (entity・属性・値)。
        label: String,
        multi: bool,
        scope: PrivateScope,
    },
    /// `/private off` の確認の画面。ほかの行や履歴の値の印も外れるときは、それを示す (04 §7.5)。
    ConfirmPrivateOff {
        target: UnitRowRef,
        /// 画面に示した、解く private の指示 (命令に添える。今と違えばコアが断る)。
        directives: Vec<Id>,
        label: String,
        others: Vec<String>,
        /// 一緒に印が外れる履歴の値 (entity・属性・値)。
        history: Vec<String>,
    },
    /// `/forget` の確認の画面 (07 §3、04 §7.1)。既定のまま Enter で実行できる。
    ConfirmForget(Box<ForgetConfirm>),
    /// `/learned approve`・`/learned rollback` の確認の画面 (07 §3、v0.6)。Enter で送る。
    ConfirmLearned {
        action: crate::learned::LearnedConfirm,
        title: String,
        body: String,
    },
    /// 忘れるの後に、`broken/` に残っている `n` 件のファイルを消すかを尋ねる (04 §7.2)。
    ConfirmBroken {
        n: usize,
    },
}

/// 番号と行の対応 (画面が持つ、04 §7.1)。番号は最後に表示した一覧に結び付く。
#[derive(Debug, Clone, Default)]
pub struct UnitRefs {
    /// 最後に表示した単位の一覧 (`F` の番号)。
    pub list: Option<UnitList>,
    /// その前に表示した一覧 (前に見てから変わった行の印に使う。プロセスの間だけ覚える)。
    pub previous: Option<UnitList>,
    /// 最後に表示した置き換えの履歴 (`H` の番号)。
    pub history: Option<UnitHistory>,
    /// 最後に表示した忘れた単位の一覧 (`X` の番号)。
    pub forgotten: Option<Vec<ForgottenUnit>>,
    /// 最後に表示した目次 (`T` の番号、07 §3 の「目次」)。v0.6 より前の根の一覧なら `None`。
    pub topics: Option<OutlineTopics>,
    /// 照会中の時系列の見出し (`/memory timeline` を打ったときの絞りから作る)。
    timeline_title: Option<String>,
    /// `/memory` で、単位の一覧と一緒に窓に出す想起の答え (単位の一覧が届くまで待たせる)。
    memory: Option<String>,
    /// `/memory` の単位の一覧を待っている。
    awaiting: bool,
    /// `/memory` の窓の目次を ↑↓ で選ぶ位置 (07 §3 の「話題の群を開く」)。窓を開いている間だけ。
    toc: Option<TocCursor>,
}

/// `/memory` の窓の目次の選び方。
#[derive(Debug, Clone, Default)]
struct TocCursor {
    /// 印を付けていない窓の本文。
    body: String,
    /// 目次の行 (`T1` から) の、本文の行の位置。
    lines: Vec<usize>,
    /// 選んでいる行 (`T` の番号 − 1)。まだ選んでいなければ `None`。
    selected: Option<usize>,
}

impl TocCursor {
    /// 選んでいる行に印を付けた本文。
    fn render(&self) -> String {
        let Some(at) = self.selected.and_then(|i| self.lines.get(i)) else {
            return self.body.clone();
        };
        self.body
            .lines()
            .enumerate()
            .map(|(i, l)| {
                if i == *at {
                    format!("▶ {}", l.trim_start())
                } else {
                    l.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join(
                "
",
            )
    }
}

/// 一覧の行を番号の順に並べる (`F1` から)。
pub fn unit_rows(list: &UnitList) -> Vec<(&UnitGroup, &UnitRow)> {
    list.groups
        .iter()
        .flat_map(|g| g.rows.iter().map(move |r| (g, r)))
        .collect()
}

/// 前の一覧と比べるときの行の同一性 (根拠の増減・private の印の変化は数えない、04 §7.1)。値の行は単位の参照の
/// すべての項目で比べる (同じ値の出来事が日付で別の単位になるため)。
fn same_row(a: &UnitRow, b: &UnitRow) -> bool {
    match (a, b) {
        (UnitRow::Value { key: x, .. }, UnitRow::Value { key: y, .. }) => x == y,
        (UnitRow::Vacant { group: x }, UnitRow::Vacant { group: y })
        | (UnitRow::RuleOnly { group: x, .. }, UnitRow::RuleOnly { group: y, .. }) => x == y,
        _ => false,
    }
}

/// 行に効いている private の指示 (`/private off` で一緒に解かれる)。
fn row_directives(r: &UnitRow) -> &[Id] {
    match r {
        UnitRow::Value {
            private: Some(p), ..
        } => &p.directives,
        UnitRow::RuleOnly { directives, .. } => directives,
        _ => &[],
    }
}

/// `/memory history` で照会する (entity, 辞書の属性)。置き換えの履歴を持ちうる行だけ (辞書の属性の `world`。
/// 自由記述の属性と出来事は置き換えないので履歴を持たない、04 §7.1)。
fn history_group(r: &UnitRow) -> Option<UnitGroupKey> {
    match r {
        UnitRow::Value { key, .. } if key.has_history() => match &key.aspect {
            UnitAspect::Dict(a) => Some(UnitGroupKey {
                subject: key.entity.clone(),
                attribute: a.clone(),
            }),
            UnitAspect::Free(_) => None,
        },
        UnitRow::Value { .. } => None,
        UnitRow::Vacant { group } | UnitRow::RuleOnly { group, .. } => Some(group.clone()),
    }
}

/// Tab で選んでいるもの (07 §2.5)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    /// 応答 `answer` の出典 `n` (セッションの通し番号)。
    Source { answer: Id, n: usize },
    /// 応答 `answer` の帯の往復 `target`。
    Band { answer: Id, target: Id },
}

/// 詳細の窓の下の操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailAction {
    /// 添えて作り直す (帯だけ)。
    Attach,
    /// 「無関係」の印を付ける・取り消す。
    Irrelevant,
}

impl DetailAction {
    pub fn list(band: bool) -> &'static [DetailAction] {
        if band {
            &[DetailAction::Attach, DetailAction::Irrelevant]
        } else {
            &[DetailAction::Irrelevant]
        }
    }
}

/// 状態の行に出す接続の情報。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    pub endpoint: String,
    pub model: String,
    pub n_ctx: u32,
    /// モデルの点検で、使えない機能を止めた (06 §3.3)。
    pub limited: bool,
    /// 想起の状態 (07 §2.1。v0.1 のコアは送らない)。
    pub recall: Option<RecallState>,
    /// 裏の処理の状態 (07 §2.1、04 §4)。
    pub background: Option<BackgroundState>,
    /// 残っている裏の処理の手順の数 (07 §2.1、v0.4)。
    pub background_pending: u32,
    /// 区切りの呼び出しの手順が残っているときの、残りの区切りの数 (07 §2.1、v0.5)。終了の通知もこの数で決める
    /// (終了のときに数え直さない)。
    pub background_segments: Option<u32>,
    /// 設定 `llm.allow_remote` (`/private` の確認に、発話の本文が外の機械に出うることを書く、07 §3)。
    pub remote_llm: bool,
    /// 忘れるの状態 (合わないターン・ジャーナルの書き直しの残り、04 §7.2・§7.8)。
    pub forget: Option<ForgetState>,
    /// 区切りの呼び出しを出す先の状態 (memory の役割の縮退、06 §2.1)。
    pub memory: Option<MemoryState>,
}

/// 生成中の応答。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Streaming {
    pub reply_to: Id,
    pub text: String,
    /// モデルが思考している (本文がまだ来ていない)。
    pub thinking: bool,
    /// 思考が始まった時 (「考えています (N 秒)」の経過の秒を数える、07 §2.2)。
    pub thinking_since: Option<std::time::Instant>,
}

/// 入力が止まったとみなす長さ (05 §4.5)。
pub const INPUT_IDLE: std::time::Duration = std::time::Duration::from_millis(500);

/// 入力が止まったことの判定 (05 §4.5)。入力欄の文字が `INPUT_IDLE` の間変わらなければ、その文字について
/// 1 回だけ知らせる。
pub struct IdleWatch {
    text: String,
    since: std::time::Instant,
    sent: bool,
}

impl IdleWatch {
    pub fn new(now: std::time::Instant) -> Self {
        Self {
            text: String::new(),
            since: now,
            sent: false,
        }
    }

    /// 今の入力欄の文字を見る。止まってから `INPUT_IDLE` が過ぎ、まだ知らせていなければ `true`。
    pub fn due(&mut self, text: &str, now: std::time::Instant) -> bool {
        if text != self.text {
            text.clone_into(&mut self.text);
            self.since = now;
            self.sent = false;
            return false;
        }
        !self.sent && now.duration_since(self.since) >= INPUT_IDLE
    }

    /// 知らせた (同じ文字では、もう知らせない)。
    pub fn sent(&mut self) {
        self.sent = true;
    }
}

pub struct App {
    pub catalog: Catalog,
    pub session: Option<SessionView>,
    pub turns: Vec<TurnView>,
    pub streaming: Option<Streaming>,
    /// 会話の下に出す知らせ (新しいものが最後)。
    pub notices: Vec<String>,
    pub input: InputBox,
    /// 会話の表示を下から何行上へ動かしたか。
    pub scroll: usize,
    pub mode: Mode,
    pub status: Status,
    /// Tab で選んでいる出典か帯の往復 (FR-110、05 §5.2)。
    pub pick: Option<Pick>,
    /// 次の答え方の既定の知らせで、選ぶ窓を開く (`/style` を値なしで打った)。
    style_picker: bool,
    ctrl_c_armed: bool,
    /// 今のキーが 1 回の読み取りのキーの束 (文字が 2 つ以上) の中のものか (長い一度の入力の見分け、07 §2.1)。
    reading: bool,
    /// 単位の一覧などの番号と行の対応。
    pub units: UnitRefs,
    /// `/forget` の実行を送り、結果を待っている (その間は発話を送らない)。
    pub(crate) forget_pending: bool,
    /// 確認の画面の外で忘れるが済んだときの、`broken/` の置き場所の数 (次に単位の一覧を開いたときに尋ねる)。
    pub(crate) pending_broken: Option<usize>,
    /// `/delete` の前に古い根の状態を照会し、答えを待っている (答えで削除の確認か処分の問いを開く、04 §7.1)。
    pub(crate) delete_check: bool,
    /// 古い根の処分を送ったキー。離すかほかのキーを押すまで、続けて開く確認では受けない (07 §3)。
    pub(crate) sent_with: Option<Key>,
    /// 古い根の問いの本文を読み進められる行の数 (描くたびに、窓の大きさから決める)。
    pub(crate) ask_max_scroll: std::cell::Cell<usize>,
    /// イベントを受けて送る命令 (古い根の照会・処分の後の見本の求め直し)。`on_event` が返す。
    pub(crate) outbox: Vec<Action>,
    /// `//` で始めて送った発話の、送った本文と、打ち消しで除いた頭 (先頭の空白と `/`)。断られたら、打った本文に
    /// 戻すために使う (07 §3、#355)。発話が保存されたか断られたら消す。
    escaped_send: Option<(String, String)>,
    /// 最後に表示した学習の一覧 (`L`・`A` の番号、07 §3 の `/learned`、v0.6)。
    pub(crate) learned: Option<evorag_types::api::LearnedList>,
    /// 承認待ちの学習の候補の数 (状態の行の `学習: 確認待ち N`、07 §2.1)。
    pub learning_pending: u32,
}

impl App {
    pub fn new(catalog: Catalog, status: Status) -> Self {
        Self {
            catalog,
            session: None,
            turns: Vec::new(),
            streaming: None,
            notices: Vec::new(),
            input: InputBox::default(),
            scroll: 0,
            mode: Mode::Chat,
            status,
            pick: None,
            style_picker: false,
            ctrl_c_armed: false,
            reading: false,
            units: UnitRefs::default(),
            forget_pending: false,
            pending_broken: None,
            delete_check: false,
            sent_with: None,
            ask_max_scroll: std::cell::Cell::new(0),
            outbox: Vec::new(),
            escaped_send: None,
            learned: None,
            learning_pending: 0,
        }
    }

    pub(crate) fn subject_label(&self, s: &UnitSubject) -> String {
        match s {
            UnitSubject::User => self.catalog.key(MessageKey::UiFactsSelf),
            UnitSubject::Named(n) => n.clone(),
        }
    }

    /// 単位の属性の表示 (辞書の属性はカタログの表示名、自由記述の属性は正規化した名前のまま、07 §3)。
    pub(crate) fn aspect_label(&self, a: &UnitAspect) -> String {
        match a {
            UnitAspect::Dict(name) => self.catalog.attribute(name),
            UnitAspect::Free(name) => name.clone(),
        }
    }

    /// 出来事の日付 (`from`〜`to`。決め方が発話に書いた日付でなければ、短い印を添える)。
    fn date_text(&self, when: Option<&UnitDate>) -> String {
        let c = &self.catalog;
        let Some(d) = when else {
            return c.key(MessageKey::UiUnitsDateNone);
        };
        let range = match (&d.from, &d.to) {
            (Some(f), Some(t)) if f != t => {
                c.with(MessageKey::UiUnitsDateRange, &[("from", f), ("to", t)])
            }
            (Some(f), _) => f.clone(),
            (None, Some(t)) => c.with(MessageKey::UiUnitsDateUntil, &[("to", t)]),
            (None, None) => c.key(MessageKey::UiUnitsDateNone),
        };
        let basis = match d.basis {
            UnitDateBasis::Stated => String::new(),
            UnitDateBasis::Relative => c.key(MessageKey::UiUnitsDateRelative),
            UnitDateBasis::Utterance => c.key(MessageKey::UiUnitsDateUtterance),
            UnitDateBasis::NoOffset => c.key(MessageKey::UiUnitsDateNoOffset),
        };
        format!("{range}{basis}")
    }

    /// 行の entity・属性・値 (確認の画面と、ほかの行の表示に使う)。出来事は日付も添える (同じ値の出来事を
    /// 日付で見分ける、07 §3)。
    pub(crate) fn row_label(&self, g: &UnitGroup, r: &UnitRow) -> String {
        let head = self.catalog.fact_label(
            &self.subject_label(&g.entity),
            &self.aspect_label(&g.aspect),
        );
        match r {
            UnitRow::Value { value, when, .. } if g.layer == UnitLayer::Episode => {
                format!("{head} [{}]: {value}", self.date_text(when.as_ref()))
            }
            UnitRow::Value { value, .. } => format!("{head}: {value}"),
            _ => head,
        }
    }

    /// 値の行の印 (矛盾・今の値ではない・予定・private とその理由・履歴の数)。
    fn value_marks(&self, g: &UnitGroup, r: &UnitRow, first: bool) -> String {
        let c = &self.catalog;
        let mut marks = String::new();
        let UnitRow::Value {
            key,
            private,
            pinned,
            ..
        } = r
        else {
            return marks;
        };
        if *pinned {
            marks.push_str(&c.key(MessageKey::UiFactsMarkPinned));
        }
        match key.state {
            Some(UnitStatus::Contested) => {
                marks.push_str(&c.key(MessageKey::UiFactsMarkContested));
            }
            Some(UnitStatus::Superseded) => {
                marks.push_str(&c.key(MessageKey::UiUnitsMarkSuperseded));
            }
            Some(UnitStatus::Live) | None => {}
        }
        if key.tense == UnitTenseKind::Planned {
            marks.push_str(&c.key(MessageKey::UiFactsMarkPlanned));
        }
        for cause in private.iter().flat_map(|p| p.causes.iter()) {
            marks.push_str(&c.key(match cause {
                PrivateCause::Chosen {
                    scope: PrivateScope::Successors,
                } => MessageKey::UiFactsMarkPrivateSuccessors,
                PrivateCause::Chosen {
                    scope: PrivateScope::ValueOnly,
                } => MessageKey::UiFactsMarkPrivateValueOnly,
                PrivateCause::Successor => MessageKey::UiFactsMarkPrivateSuccessor,
                PrivateCause::KeptAfterDelete => MessageKey::UiFactsMarkPrivateKept,
            }));
        }
        if first && g.history > 0 {
            marks.push_str(&c.with(
                MessageKey::UiFactsMarkHistory,
                &[("n", &g.history.to_string())],
            ));
        }
        marks
    }

    /// 群の期間 (最初と最後の日付。無ければ「日付なし」)。
    fn period_text(&self, from: Option<&String>, to: Option<&String>) -> String {
        let c = &self.catalog;
        match (from, to) {
            (Some(f), Some(t)) if f != t => {
                c.with(MessageKey::UiUnitsDateRange, &[("from", f), ("to", t)])
            }
            (Some(d), _) | (None, Some(d)) => d.clone(),
            (None, None) => c.key(MessageKey::UiUnitsDateNone),
        }
    }

    /// 話題の群の見出し (無ければ「(見出しなし)」と、群の核の単位の entity・属性)。
    fn topic_title(&self, t: &TopicEntry) -> String {
        let c = &self.catalog;
        match (&t.title, &t.core) {
            (Some(title), _) => title.clone(),
            (None, Some((subject, aspect))) => {
                let core = c.fact_label(&self.subject_label(subject), &self.aspect_label(aspect));
                c.with(MessageKey::UiOutlineUntitledCore, &[("core", &core)])
            }
            (None, None) => c.key(MessageKey::UiOutlineUntitled),
        }
    }

    /// 予定・最近の話題・目次 (07 §3 の「目次と予定と最近の話題」)。予定の `F` の番号は、同じ単位の一覧の行の
    /// 番号 (一覧に無い単位は出さない)。
    fn outline_lines(&self, list: &UnitList, o: &MemoryOutline) -> Vec<String> {
        let c = &self.catalog;
        let rows = unit_rows(list);
        let mut lines = vec![c.key(MessageKey::UiOutlineSchedule)];
        let mut shown = 0;
        for key in &o.schedule {
            let found = rows
                .iter()
                .enumerate()
                .find(|(_, (_, r))| matches!(r, UnitRow::Value { key: k, .. } if k == key));
            let Some((i, (g, r))) = found else {
                continue;
            };
            let UnitRow::Value { value, when, .. } = r else {
                continue;
            };
            shown += 1;
            lines.push(c.with(
                MessageKey::UiTimelineRow,
                &[
                    ("n", &format!("F{} ", i + 1)),
                    ("when", &self.date_text(when.as_ref())),
                    ("subject", &self.subject_label(&g.entity)),
                    ("attr", &self.aspect_label(&g.aspect)),
                    ("value", value),
                    ("marks", &self.value_marks(g, r, false)),
                    ("sessions", ""),
                ],
            ));
        }
        if shown == 0 && o.schedule_more == 0 {
            lines.push(c.key(MessageKey::UiOutlineScheduleEmpty));
        }
        if o.schedule_more > 0 {
            lines.push(c.with(
                MessageKey::UiOutlineScheduleMore,
                &[("n", &o.schedule_more.to_string())],
            ));
        }
        lines.push(String::new());
        match &o.topics {
            OutlineTopics::Off => lines.push(c.key(MessageKey::UiOutlineOff)),
            OutlineTopics::Listed { topics, recent } => {
                let recent: Vec<(usize, &TopicEntry)> = recent
                    .iter()
                    .filter_map(|&i| topics.get(i).map(|t| (i, t)))
                    .collect();
                if !recent.is_empty() {
                    lines.push(c.key(MessageKey::UiOutlineRecent));
                    for (i, t) in recent {
                        lines.push(c.with(
                            MessageKey::UiOutlineRecentRow,
                            &[
                                ("n", &(i + 1).to_string()),
                                ("title", &self.topic_title(t)),
                                ("period", &self.period_text(t.from.as_ref(), t.to.as_ref())),
                            ],
                        ));
                    }
                    lines.push(String::new());
                }
                lines.push(c.key(MessageKey::UiOutlineToc));
                if topics.is_empty() {
                    lines.push(c.key(MessageKey::UiOutlineTocEmpty));
                }
                for (i, t) in topics.iter().enumerate() {
                    lines.push(c.with(
                        MessageKey::UiOutlineTocRow,
                        &[
                            ("n", &(i + 1).to_string()),
                            ("title", &self.topic_title(t)),
                            ("period", &self.period_text(t.from.as_ref(), t.to.as_ref())),
                            ("units", &t.units.to_string()),
                            ("sessions", &t.sessions.to_string()),
                        ],
                    ));
                }
            }
        }
        lines
    }

    /// 最後に表示した単位の一覧で、その単位の行の番号 (`F` の番号)。一覧に行が無ければ `None`。
    fn list_number(&self, key: &UnitRef) -> Option<usize> {
        let list = self.units.list.as_ref()?;
        unit_rows(list)
            .iter()
            .position(|(_, r)| matches!(r, UnitRow::Value { key: k, .. } if k == key))
            .map(|i| i + 1)
    }

    /// 時系列と話題の群の窓の行の印 (矛盾・今の値ではない (終わった日時)・予定・private・固定)。
    fn line_marks(&self, l: &UnitLine) -> String {
        let c = &self.catalog;
        let mut marks = String::new();
        match l.key.state {
            Some(UnitStatus::Contested) => {
                marks.push_str(&c.key(MessageKey::UiFactsMarkContested));
            }
            Some(UnitStatus::Superseded) => marks.push_str(&match l.ended_at {
                Some(at) => c.with(
                    MessageKey::UiTimelineMarkEnded,
                    &[("at", &evorag_core::localtime::datetime(at.as_millis()))],
                ),
                None => c.key(MessageKey::UiUnitsMarkSuperseded),
            }),
            Some(UnitStatus::Live) | None => {}
        }
        if l.key.tense == UnitTenseKind::Planned {
            marks.push_str(&c.key(MessageKey::UiFactsMarkPlanned));
        }
        if l.private {
            marks.push_str(&c.key(MessageKey::UiFactsMarkPrivate));
        }
        if l.pinned {
            marks.push_str(&c.key(MessageKey::UiUnitsMarkPinned));
        }
        marks
    }

    /// 時系列と話題の群の窓の 1 行。`F` の番号は最後に表示した単位の一覧の行のもの (無い行は番号を振らない)。
    fn line_text(&self, l: &UnitLine) -> String {
        let c = &self.catalog;
        let n = self
            .list_number(&l.key)
            .map(|n| format!("F{n} "))
            .unwrap_or_default();
        let sessions = if l.sessions.is_empty() {
            String::new()
        } else {
            c.with(
                MessageKey::UiTimelineSessions,
                &[("sessions", &c.join_comma(&l.sessions))],
            )
        };
        c.with(
            MessageKey::UiTimelineRow,
            &[
                ("n", &n),
                ("when", &self.date_text(l.when.as_ref())),
                ("subject", &self.subject_label(&l.key.entity)),
                ("attr", &self.aspect_label(&l.key.aspect)),
                ("value", &l.value),
                ("marks", &self.line_marks(l)),
                ("sessions", &sessions),
            ],
        )
    }

    /// 目次の `T` の番号 (最後に表示した目次の位置)。
    fn topic_number(&self, id: Id) -> Option<usize> {
        match &self.units.topics {
            Some(OutlineTopics::Listed { topics, .. }) => {
                topics.iter().position(|t| t.id == id).map(|i| i + 1)
            }
            _ => None,
        }
    }

    /// 開いた話題の群を文にする (代表の単位を先に、残りを日付の順に)。
    pub(crate) fn topic_text(&self, v: &TopicView) -> String {
        let c = &self.catalog;
        let e = &v.entry;
        let n = self
            .topic_number(e.id)
            .map(|n| format!("T{n} "))
            .unwrap_or_default();
        let mut lines = vec![c.with(
            MessageKey::UiTopicTitle,
            &[
                ("n", &n),
                ("title", &self.topic_title(e)),
                ("period", &self.period_text(e.from.as_ref(), e.to.as_ref())),
                ("units", &e.units.to_string()),
                ("sessions", &e.sessions.to_string()),
            ],
        )];
        if v.picks.is_empty() && v.rest.is_empty() {
            lines.push(c.key(MessageKey::UiTopicEmpty));
        }
        for (key, part) in [
            (MessageKey::UiTopicPicks, &v.picks),
            (MessageKey::UiTopicRest, &v.rest),
        ] {
            if part.is_empty() {
                continue;
            }
            lines.push(c.key(key));
            lines.extend(part.iter().map(|l| self.line_text(l)));
        }
        lines.push(String::new());
        lines.push(c.key(MessageKey::UiTimelineHint));
        lines.join("\n")
    }

    /// 時系列を文にする (日付の古い順。日付の無い単位と上限を超えた分は件数だけ)。
    pub(crate) fn timeline_text(
        &self,
        title: String,
        rows: &[UnitLine],
        undated: usize,
        more: usize,
    ) -> String {
        let c = &self.catalog;
        let mut lines = vec![title];
        if rows.is_empty() {
            lines.push(c.key(MessageKey::UiTimelineEmpty));
        }
        lines.extend(rows.iter().map(|l| self.line_text(l)));
        if more > 0 {
            lines.push(c.with(MessageKey::UiTimelineMore, &[("n", &more.to_string())]));
        }
        if undated > 0 {
            lines.push(c.with(
                MessageKey::UiTimelineUndated,
                &[("n", &undated.to_string())],
            ));
        }
        lines.push(String::new());
        lines.push(c.key(MessageKey::UiTimelineHint));
        lines.join("\n")
    }

    /// 単位の一覧を文にする (07 §3)。`previous` は前に表示した一覧 (変わった行に印を付ける)。v0.6 の根では、頭の
    /// 知らせ → 予定 → 最近の話題 → 目次 → 単位の一覧の順に並べる。
    pub(crate) fn units_text(&self, list: &UnitList, previous: Option<&UnitList>) -> String {
        let c = &self.catalog;
        let mut lines = Vec::new();
        for n in &list.notes {
            lines.push(c.key(match n {
                UnitsNote::SleepTimeOff => MessageKey::UiFactsNoteSleepOff,
                UnitsNote::StoppedByProbe => MessageKey::UiFactsNoteProbe,
                UnitsNote::KeyUnavailable => MessageKey::UiFactsNoteKey,
                UnitsNote::Deriving => MessageKey::UiUnitsNoteDeriving,
                UnitsNote::PriorityOff => MessageKey::UiUnitsNotePriorityOff,
            }));
        }
        if list.pending_segments > 0 {
            lines.push(c.with(
                MessageKey::UiUnitsNotePending,
                &[("n", &list.pending_segments.to_string())],
            ));
        }
        if let OldRootState::Kept(n) = &list.old_root {
            lines.push(c.with(MessageKey::UiUnitsNoteOldRoot, &[("path", &n.path)]));
        }
        // どの単位にも当たらなかった取り込みの private (04 §7.5)。値は持たないので、数と直し方だけを示す。
        if list.unmatched_imported_privates > 0 {
            lines.push(c.with(
                MessageKey::UiUnitsNoteUnmatchedPrivates,
                &[("n", &list.unmatched_imported_privates.to_string())],
            ));
        }
        let header = c.key(MessageKey::UiFactsHeader);
        match &list.outline {
            Some(o) => {
                if !lines.is_empty() {
                    lines.push(String::new());
                }
                lines.extend(self.outline_lines(list, o));
                lines.push(String::new());
                lines.push(header);
            }
            None => lines.insert(0, header),
        }
        let rows = unit_rows(list);
        if rows.is_empty() {
            lines.push(c.key(MessageKey::UiFactsEmpty));
        }
        let before: Vec<&UnitRow> = previous
            .map(|p| unit_rows(p).into_iter().map(|(_, r)| r).collect())
            .unwrap_or_default();
        let mut last_group: Option<&UnitGroup> = None;
        let mut episodes = false;
        for (i, (g, r)) in rows.iter().enumerate() {
            let n = (i + 1).to_string();
            let subject = self.subject_label(&g.entity);
            let attr = self.aspect_label(&g.aspect);
            let first = !last_group.is_some_and(|l| std::ptr::eq(l, *g));
            last_group = Some(*g);
            // 出来事 (日付の新しい順) は見出しの下にまとめて並ぶ。
            if g.layer == UnitLayer::Episode && !episodes {
                episodes = true;
                lines.push(c.key(MessageKey::UiUnitsEpisodes));
            }
            let line = match r {
                UnitRow::Value { value, when, .. } if g.layer == UnitLayer::Episode => c.with(
                    MessageKey::UiUnitsEpisodeRow,
                    &[
                        ("n", &n),
                        ("when", &self.date_text(when.as_ref())),
                        ("subject", &subject),
                        ("attr", &attr),
                        ("value", value),
                        ("marks", &self.value_marks(g, r, first)),
                    ],
                ),
                UnitRow::Value { value, .. } => c.with(
                    MessageKey::UiFactsRow,
                    &[
                        ("n", &n),
                        ("subject", &subject),
                        ("attr", &attr),
                        ("value", value),
                        ("marks", &self.value_marks(g, r, first)),
                    ],
                ),
                UnitRow::Vacant { .. } => c.with(
                    MessageKey::UiFactsVacant,
                    &[
                        ("n", &n),
                        ("subject", &subject),
                        ("attr", &attr),
                        ("history", &g.history.to_string()),
                    ],
                ),
                UnitRow::RuleOnly { .. } => c.with(
                    MessageKey::UiFactsRuleOnly,
                    &[("n", &n), ("subject", &subject), ("attr", &attr)],
                ),
            };
            // 前に見てから変わった行 (プロセスの間だけ、画面が前に出した一覧と比べる、04 §7.1)。
            if previous.is_some() && !before.iter().any(|b| same_row(b, r)) {
                lines.push(format!("{line}{}", c.key(MessageKey::UiFactsMarkChanged)));
            } else {
                lines.push(line);
            }
        }
        lines.push(String::new());
        lines.push(c.key(MessageKey::UiFactsHint));
        lines.join("\n")
    }

    /// 置き換えの履歴を文にする (`H` の番号)。
    pub(crate) fn history_text(&self, h: &UnitHistory) -> String {
        let c = &self.catalog;
        let mut lines = vec![c.with(
            MessageKey::UiFactsHistoryTitle,
            &[
                ("subject", &self.subject_label(&h.group.subject)),
                ("attr", &c.attribute(&h.group.attribute)),
            ],
        )];
        if h.items.is_empty() {
            lines.push(c.key(MessageKey::UiFactsHistoryEmpty));
        }
        for (i, it) in h.items.iter().enumerate() {
            let marks = if it.private {
                c.key(MessageKey::UiFactsMarkPrivate)
            } else {
                String::new()
            };
            let n = (i + 1).to_string();
            lines.push(match it.superseded_at {
                Some(at) => c.with(
                    MessageKey::UiFactsHistoryRow,
                    &[
                        ("n", &n),
                        ("value", &it.value),
                        ("at", &evorag_core::localtime::datetime(at.as_millis())),
                        ("marks", &marks),
                    ],
                ),
                None => c.with(
                    MessageKey::UiUnitsHistoryRowUndated,
                    &[("n", &n), ("value", &it.value), ("marks", &marks)],
                ),
            });
        }
        lines.push(String::new());
        lines.push(c.key(MessageKey::UiFactsHistoryHint));
        lines.join("\n")
    }

    /// 忘れた単位の一覧を文にする (`X` の番号。値は出さない。自由記述の属性は名前を示さない、04 §7.5)。
    pub(crate) fn forgotten_text(&self, items: &[ForgottenUnit]) -> String {
        let c = &self.catalog;
        let mut lines = vec![c.key(MessageKey::UiFactsForgottenTitle)];
        if items.is_empty() {
            lines.push(c.key(MessageKey::UiFactsForgottenEmpty));
        }
        for (i, f) in items.iter().enumerate() {
            let how = c.key(if f.redacted {
                MessageKey::UiFactsForgottenRedacted
            } else {
                MessageKey::UiFactsForgottenKept
            });
            let mut sessions = f.sessions.clone();
            if f.deleted_turns > 0 {
                sessions.push(c.with(
                    MessageKey::UiFactsForgottenDeleted,
                    &[("n", &f.deleted_turns.to_string())],
                ));
            }
            let sessions = c.join_comma(&sessions);
            let subject = f.entity.as_ref().map(|e| self.subject_label(e));
            let attr = f.aspect.as_ref().map(|a| match a {
                ForgottenAspect::Dict(name) => c.attribute(name),
                ForgottenAspect::Free => c.key(MessageKey::UiUnitsFreeAspect),
            });
            let label = match (subject, attr) {
                (Some(s), Some(a)) => c.fact_label(&s, &a),
                (Some(x), None) | (None, Some(x)) => x,
                (None, None) => c.key(MessageKey::UiUnitsForgottenNoLabel),
            };
            let at = evorag_core::localtime::datetime(f.at.as_millis());
            lines.push(c.with(
                MessageKey::UiUnitsForgottenRow,
                &[
                    ("n", &(i + 1).to_string()),
                    ("label", &label),
                    ("at", &at),
                    ("how", &how),
                    ("sessions", &sessions),
                ],
            ));
        }
        lines.push(String::new());
        lines.push(c.key(MessageKey::UiFactsForgottenHint));
        lines.join("\n")
    }

    /// 窓を開く。確認の画面などほかの窓を開いているときは、それを閉じない (番号の対応だけが新しくなる)。
    pub(crate) fn open_panel(&mut self, title: String, body: String) {
        self.units.toc = None;
        if matches!(self.mode, Mode::Chat | Mode::Panel { .. }) {
            self.mode = Mode::Panel {
                title,
                body,
                scroll: 0,
            };
        }
    }

    /// 単位の一覧を窓に出し、`F` の番号をこの一覧に結び付ける。`head` は一覧の前に置く文。
    pub(crate) fn show_units(&mut self, list: UnitList, head: Option<String>) {
        let previous = self.units.list.take();
        let text = self.units_text(&list, previous.as_ref());
        let body = match head {
            Some(h) => format!("{h}\n\n{text}"),
            None => text,
        };
        if previous.is_some() {
            self.units.previous = previous;
        }
        self.units.topics = list.outline.as_ref().map(|o| o.topics.clone());
        let toc_lines = self.toc_lines(&list, &body);
        self.units.list = Some(list);
        let title = self.catalog.key(MessageKey::UiFactsTitle);
        self.open_panel(title, body.clone());
        if !toc_lines.is_empty() && matches!(self.mode, Mode::Panel { .. }) {
            self.units.toc = Some(TocCursor {
                body,
                lines: toc_lines,
                selected: None,
            });
        }
    }

    /// 窓の本文 `body` の中の、目次の行 (`T1` から) の位置。目次が無ければ空。
    fn toc_lines(&self, list: &UnitList, body: &str) -> Vec<usize> {
        let Some(MemoryOutline {
            topics: OutlineTopics::Listed { topics, .. },
            ..
        }) = &list.outline
        else {
            return Vec::new();
        };
        if topics.is_empty() {
            return Vec::new();
        }
        let header = self.catalog.key(MessageKey::UiOutlineToc);
        let lines: Vec<&str> = body.lines().collect();
        let Some(at) = lines.iter().position(|l| *l == header) else {
            return Vec::new();
        };
        let rows: Vec<usize> = (at + 1..at + 1 + topics.len()).collect();
        if rows.last().is_some_and(|l| *l < lines.len()) {
            rows
        } else {
            Vec::new()
        }
    }

    /// `/memory` の窓の目次のキー (07 §3: ↑↓ で選び、Enter で開く)。扱ったキーなら `Some`。
    fn on_toc_key(&mut self, key: &Key) -> Option<Vec<Action>> {
        let toc = self.units.toc.as_mut()?;
        let last = toc.lines.len().checked_sub(1)?;
        match key {
            Key::Up => {
                toc.selected = Some(toc.selected.map_or(0, |i| i.saturating_sub(1)));
            }
            Key::Down => {
                toc.selected = Some(toc.selected.map_or(0, |i| (i + 1).min(last)));
            }
            Key::Enter { .. } => {
                let i = toc.selected?;
                self.units.toc = None;
                self.mode = Mode::Chat;
                return Some(match self.topic_ref(i + 1) {
                    Some((topic, _)) => vec![Action::Command(Command::ShowTopic { topic })],
                    None => Vec::new(),
                });
            }
            _ => return None,
        }
        let body = toc.render();
        let line = toc
            .selected
            .and_then(|i| toc.lines.get(i))
            .copied()
            .unwrap_or(0);
        if let Mode::Panel { title, .. } = &self.mode {
            self.mode = Mode::Panel {
                title: title.clone(),
                body,
                scroll: line.saturating_sub(5),
            };
        }
        Some(Vec::new())
    }

    /// 話題の群・時系列の答えに添えた単位の一覧に `F` の番号を結び付け直す (一覧そのものは描かない。目次の
    /// `T` の番号はそのまま)。番号が変わるので、置き換えの履歴の `H` の番号は使えなくする。
    fn bind_units(&mut self, list: Option<&UnitList>) {
        let Some(list) = list else {
            return;
        };
        let previous = self.units.list.replace(list.clone());
        if previous.is_some() {
            self.units.previous = previous;
        }
        self.units.history = None;
    }

    /// 最後に表示した目次の `T` の番号 `n` の群と、その見出し (`T3 見出し`)。目次が無い・整理を切っている・
    /// 番号が無ければ知らせて `None`。
    fn topic_ref(&mut self, n: usize) -> Option<(Id, String)> {
        let found = match &self.units.topics {
            None => {
                let m = self
                    .catalog
                    .with(MessageKey::FactsNoList, &[("list", "/memory")]);
                self.notice(m);
                return None;
            }
            Some(OutlineTopics::Off) => {
                let m = self.catalog.key(MessageKey::UiOutlineNoTopics);
                self.notice(m);
                return None;
            }
            Some(OutlineTopics::Listed { topics, .. }) => topics
                .get(n - 1)
                .map(|t| (t.id, format!("T{n} {}", self.topic_title(t)))),
        };
        if found.is_none() {
            let m = self
                .catalog
                .with(MessageKey::FactsBadNumber, &[("n", &format!("T{n}"))]);
            self.notice(m);
        }
        found
    }

    /// 最後に表示した単位の一覧の行 `n` (`F` の番号)。一覧が無い・番号が無ければ知らせて `None`。
    pub(crate) fn unit_row(&mut self, n: usize) -> Option<(UnitGroup, UnitRow)> {
        let Some(list) = &self.units.list else {
            let m = self
                .catalog
                .with(MessageKey::FactsNoList, &[("list", "/memory")]);
            self.notice(m);
            return None;
        };
        let found = unit_rows(list)
            .get(n - 1)
            .map(|(g, r)| ((*g).clone(), (*r).clone()));
        if found.is_none() {
            let m = self
                .catalog
                .with(MessageKey::FactsBadNumber, &[("n", &format!("F{n}"))]);
            self.notice(m);
        }
        found
    }

    pub(crate) fn not_allowed(&mut self) {
        let m = self.catalog.key(MessageKey::FactsNotAllowed);
        self.notice(m);
    }

    /// 単位への操作のコマンド (07 §3)。番号は最後に表示した一覧に結び付く (04 §7.1)。行で当てられる操作は
    /// 単位の参照の決まり ([`UnitRef::forgettable`] など) で選ぶ。
    fn unit_command(&mut self, cmd: Slash) -> Vec<Action> {
        let c = |cmd| vec![Action::Command(cmd)];
        match cmd {
            Slash::MemoryHistory(n) => match self.unit_row(n) {
                Some((_, r)) => match history_group(&r) {
                    Some(group) => c(Command::ShowUnitHistory { group }),
                    None => {
                        self.not_allowed();
                        Vec::new()
                    }
                },
                None => Vec::new(),
            },
            Slash::MemoryPin(n) => match self.unit_row(n) {
                Some((_, UnitRow::Value { key, private, .. })) if key.forgettable() => {
                    // private の行も固定できるが、private のあいだは添えないことを添える (07 §3)。
                    if private.is_some() {
                        let m = self.catalog.key(MessageKey::UiFactsPinPrivate);
                        self.notice(m);
                    }
                    c(Command::PinUnit { target: key })
                }
                Some(_) => {
                    self.not_allowed();
                    Vec::new()
                }
                None => Vec::new(),
            },
            Slash::MemoryPinOff(n) => match self.unit_row(n) {
                Some((_, UnitRow::Value { key, .. })) if key.forgettable() => {
                    c(Command::UnpinUnit { target: key })
                }
                Some(_) => {
                    self.not_allowed();
                    Vec::new()
                }
                None => Vec::new(),
            },
            Slash::MemoryAccept(n) => match self.unit_row(n) {
                Some((_, UnitRow::Value { key, .. })) if key.acceptable() => {
                    c(Command::AcceptUnit { target: key })
                }
                Some(_) => {
                    self.not_allowed();
                    Vec::new()
                }
                None => Vec::new(),
            },
            Slash::MemoryRevert(n) => {
                let Some(h) = &self.units.history else {
                    let m = self
                        .catalog
                        .with(MessageKey::FactsNoList, &[("list", "/memory history F1")]);
                    self.notice(m);
                    return Vec::new();
                };
                match h.items.get(n - 1) {
                    Some(it) => c(Command::RevertUnit {
                        target: it.key.clone(),
                    }),
                    None => {
                        let m = self
                            .catalog
                            .with(MessageKey::FactsBadNumber, &[("n", &format!("H{n}"))]);
                        self.notice(m);
                        Vec::new()
                    }
                }
            }
            Slash::MemoryForgotten => c(Command::ShowForgottenUnits),
            Slash::MemoryTopic(n) => match self.topic_ref(n) {
                Some((topic, _)) => c(Command::ShowTopic { topic }),
                None => Vec::new(),
            },
            Slash::MemoryTimeline(arg) => {
                let k = &self.catalog;
                let (scope, title) = match arg {
                    TimelineArg::All => (TimelineScope::All, k.key(MessageKey::UiTimelineTitle)),
                    TimelineArg::Entity(name) => {
                        let title = k.with(MessageKey::UiTimelineTitleEntity, &[("entity", &name)]);
                        (TimelineScope::Entity(name), title)
                    }
                    TimelineArg::Topic(n) => match self.topic_ref(n) {
                        Some((topic, label)) => (
                            TimelineScope::Topic(topic),
                            self.catalog
                                .with(MessageKey::UiTimelineTitleTopic, &[("topic", &label)]),
                        ),
                        None => return Vec::new(),
                    },
                };
                self.units.timeline_title = Some(title);
                c(Command::ShowTimeline { scope })
            }
            Slash::Forget(n) => self.open_forget(n),
            Slash::MemoryUnblock(n) => {
                let Some(items) = &self.units.forgotten else {
                    let m = self
                        .catalog
                        .with(MessageKey::FactsNoList, &[("list", "/memory forgotten")]);
                    self.notice(m);
                    return Vec::new();
                };
                match items.get(n - 1) {
                    Some(f) => c(Command::UnblockUnit { target: f.target }),
                    None => {
                        let m = self
                            .catalog
                            .with(MessageKey::FactsBadNumber, &[("n", &format!("X{n}"))]);
                        self.notice(m);
                        Vec::new()
                    }
                }
            }
            Slash::Private(n) => {
                match self.unit_row(n) {
                    Some((g, r @ UnitRow::Value { private: None, .. })) => {
                        let label = self.row_label(&g, &r);
                        let UnitRow::Value { key, .. } = r else {
                            return Vec::new();
                        };
                        if !key.forgettable() {
                            self.not_allowed();
                            return Vec::new();
                        }
                        // 既定は選べる範囲の先頭 (辞書の属性の `world` は「後継まで」、04 §7.5、OQ-47)。
                        let scope = key.private_scopes()[0];
                        self.mode = Mode::ConfirmPrivate {
                            target: key,
                            label,
                            multi: g.multi,
                            scope,
                        };
                    }
                    Some(_) => self.not_allowed(),
                    None => {}
                }
                Vec::new()
            }
            Slash::PrivateOff(n) => {
                let Some((g, r)) = self.unit_row(n) else {
                    return Vec::new();
                };
                let target = match &r {
                    UnitRow::Value {
                        key,
                        private: Some(_),
                        ..
                    } => UnitRowRef::Value(key.clone()),
                    UnitRow::RuleOnly { group, .. } => UnitRowRef::RuleOnly(group.clone()),
                    _ => {
                        self.not_allowed();
                        return Vec::new();
                    }
                };
                // 解く指示の集合 (画面に示したもの。命令に添え、今と違えばコアが断る)。
                let mine = row_directives(&r).to_vec();
                // ほかの行の印も外れるときは、その行を示す (04 §7.5 の「private の解除」)。
                let others: Vec<String> = self
                    .units
                    .list
                    .as_ref()
                    .map(|list| {
                        unit_rows(list)
                            .into_iter()
                            .enumerate()
                            .filter(|(i, (_, o))| {
                                *i != n - 1 && row_directives(o).iter().any(|d| mine.contains(d))
                            })
                            .map(|(i, (og, o))| format!("F{} {}", i + 1, self.row_label(og, o)))
                            .collect()
                    })
                    .unwrap_or_default();
                // 履歴 (`Superseded`) の値の印も外れる (04 §7.5)。
                let history: Vec<String> = self
                    .units
                    .list
                    .as_ref()
                    .map(|list| {
                        list.groups
                            .iter()
                            .flat_map(|hg| {
                                hg.private_history
                                    .iter()
                                    .filter(|h| h.directives.iter().any(|d| mine.contains(d)))
                                    .map(move |h| (hg, h))
                            })
                            .map(|(hg, h)| {
                                format!(
                                    "{}: {}",
                                    self.catalog.fact_label(
                                        &self.subject_label(&hg.entity),
                                        &self.aspect_label(&hg.aspect)
                                    ),
                                    h.value
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let label = self.row_label(&g, &r);
                self.mode = Mode::ConfirmPrivateOff {
                    target,
                    directives: mine,
                    label,
                    others,
                    history,
                };
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// 単位の窓・確認の画面のキー。
    fn on_unit_key(&mut self, key: Key) -> Vec<Action> {
        match self.mode.clone() {
            Mode::Panel {
                title,
                body,
                scroll,
            } => {
                if let Some(actions) = self.on_toc_key(&key) {
                    return actions;
                }
                let scroll = match key {
                    Key::Esc | Key::Enter { .. } | Key::Char('q') => {
                        self.units.toc = None;
                        self.mode = Mode::Chat;
                        return Vec::new();
                    }
                    Key::Up => scroll.saturating_sub(1),
                    Key::Down => scroll + 1,
                    Key::PageUp => scroll.saturating_sub(10),
                    Key::PageDown => scroll + 10,
                    Key::Home => 0,
                    _ => scroll,
                };
                // 本文の行の数を超えて送らない (描画の側でも窓の高さに合わせて止める)。
                let max = body.lines().count().saturating_sub(1);
                self.mode = Mode::Panel {
                    title,
                    body,
                    scroll: scroll.min(max),
                };
                Vec::new()
            }
            Mode::ConfirmPrivate {
                target,
                label,
                multi,
                scope,
            } => match key {
                Key::Esc => {
                    self.mode = Mode::Chat;
                    Vec::new()
                }
                Key::Up | Key::Down | Key::Tab => {
                    // 選べる範囲の中だけを巡る (自由記述の属性と出来事は「この値だけ」しか無い)。
                    let scopes = target.private_scopes();
                    let at = scopes.iter().position(|s| *s == scope).unwrap_or(0);
                    let scope = scopes[(at + 1) % scopes.len()];
                    self.mode = Mode::ConfirmPrivate {
                        target,
                        label,
                        multi,
                        scope,
                    };
                    Vec::new()
                }
                Key::Enter { .. } => {
                    self.mode = Mode::Chat;
                    vec![Action::Command(Command::SetUnitPrivate { target, scope })]
                }
                _ => Vec::new(),
            },
            Mode::ConfirmPrivateOff {
                target, directives, ..
            } => match key {
                Key::Esc => {
                    self.mode = Mode::Chat;
                    Vec::new()
                }
                Key::Enter { .. } => {
                    self.mode = Mode::Chat;
                    vec![Action::Command(Command::UnsetUnitPrivate {
                        target,
                        directives,
                    })]
                }
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    /// 単位の一覧と操作の結果のイベント。扱ったら `true`。
    fn on_unit_event(&mut self, ev: &Event) -> bool {
        match ev {
            Event::UnitsInfo { list } => {
                let head = if std::mem::take(&mut self.units.awaiting) {
                    self.units.memory.take()
                } else {
                    None
                };
                self.show_units(list.clone(), head);
                self.ask_pending_broken();
            }
            Event::UnitHistoryInfo { history } => {
                let body = self.history_text(history);
                self.units.history = Some(history.clone());
                let title = self.catalog.key(MessageKey::UiFactsTitle);
                self.open_panel(title, body);
            }
            Event::ForgottenUnitsInfo { items } => {
                let body = self.forgotten_text(items);
                self.units.forgotten = Some(items.clone());
                let title = self.catalog.key(MessageKey::UiFactsTitle);
                self.open_panel(title, body);
            }
            // 窓を開くときだけ、添えた一覧に `F` の番号を結び付け直す (知らせだけのときは、見ている番号を変えない)。
            Event::TopicInfo { topic, list } => match topic {
                Some(v) => {
                    self.bind_units(list.as_ref());
                    let body = self.topic_text(v);
                    let title = self.catalog.key(MessageKey::UiFactsTitle);
                    self.open_panel(title, body);
                }
                None => {
                    let m = self.catalog.key(MessageKey::UiTopicGone);
                    self.notice(m);
                }
            },
            Event::TimelineInfo { timeline, list } => {
                let title = self
                    .units
                    .timeline_title
                    .take()
                    .unwrap_or_else(|| self.catalog.key(MessageKey::UiTimelineTitle));
                let c = &self.catalog;
                let body = match timeline {
                    Timeline::Rows {
                        rows,
                        undated,
                        more,
                    } => {
                        self.bind_units(list.as_ref());
                        self.timeline_text(title, rows, *undated, *more)
                    }
                    Timeline::Candidates(names) => {
                        let mut lines = vec![c.key(MessageKey::UiTimelineCandidates)];
                        lines.extend(names.iter().map(|s| {
                            c.with(
                                MessageKey::UiTimelineCandidateRow,
                                &[("name", &self.subject_label(s))],
                            )
                        }));
                        lines.join("\n")
                    }
                    Timeline::NoEntity
                    | Timeline::NoTopic
                    | Timeline::OrganizeOff
                    | Timeline::Unavailable => {
                        let m = c.key(match timeline {
                            Timeline::NoEntity => MessageKey::UiTimelineNoEntity,
                            Timeline::NoTopic => MessageKey::UiTopicGone,
                            Timeline::OrganizeOff => MessageKey::UiOutlineNoTopics,
                            _ => MessageKey::UiTimelineUnavailable,
                        });
                        self.notice(m);
                        return true;
                    }
                };
                let title = self.catalog.key(MessageKey::UiFactsTitle);
                self.open_panel(title, body);
            }
            Event::UnitsUpdated {
                op,
                list,
                slow_next_turn,
            } => {
                let done = self.catalog.key(match op {
                    UnitOp::Private => MessageKey::UiFactsDonePrivate,
                    UnitOp::PrivateOff => MessageKey::UiFactsDonePrivateOff,
                    UnitOp::Accept => MessageKey::UiFactsDoneAccept,
                    UnitOp::Revert => MessageKey::UiFactsDoneRevert,
                    UnitOp::Unblock => MessageKey::UiFactsDoneUnblock,
                    UnitOp::Pin => MessageKey::UiFactsDonePin,
                    UnitOp::PinOff => MessageKey::UiFactsDonePinOff,
                });
                self.notice(done.clone());
                if *slow_next_turn {
                    let m = self.catalog.key(MessageKey::UiFactsSlowNext);
                    self.notice(m);
                }
                // 印を解いた行は、忘れた単位の一覧から外れる (`X` の番号は使えなくする)。
                self.units.forgotten = None;
                if *op == UnitOp::Unblock {
                    return true;
                }
                // 番号が変わるので、新しい一覧を出し、番号をそれに結び付ける。履歴の番号は使えなくする。
                self.units.history = None;
                self.show_units(list.clone(), Some(done));
            }
            Event::UnitOpRejected { error, list } => {
                let m = self.catalog.message(error);
                self.notice(m.clone());
                if let Some(list) = list {
                    // 「一覧が更新されました」と出し、同じ読み取りで作った新しい一覧を出す (04 §7.1)。
                    self.units.history = None;
                    self.show_units(list.clone(), Some(m));
                } else if std::mem::take(&mut self.units.awaiting) {
                    // `/memory` の単位の一覧を出せなかった: 想起の答えだけを出す。
                    if let Some(memory) = self.units.memory.take() {
                        let title = self.catalog.key(MessageKey::UiFactsTitle);
                        self.open_panel(title, memory);
                    }
                }
            }
            _ => return false,
        }
        true
    }

    /// `/memory` の答えを文にする (FR-310、07 §3)。
    fn memory_text(&self, r: &evorag_types::api::MemoryReport) -> String {
        use evorag_types::api::MemoryPlace;
        let c = &self.catalog;
        let mut lines = Vec::new();
        if r.answer.is_none() {
            lines.push(c.key(MessageKey::UiMemoryNoAnswer));
        } else {
            lines.push(c.key(MessageKey::UiMemoryHeader));
            if r.items.is_empty() {
                lines.push(c.key(MessageKey::UiMemoryNothing));
            }
            let num = |m: i32| format!("{:.2}", f64::from(m) / 1000.0);
            for it in &r.items {
                let score = match (it.score_milli, it.delta_milli) {
                    (Some(raw), Some(d)) => c.with(
                        MessageKey::UiMemoryScore,
                        &[
                            (
                                "delta",
                                &format!("{}{}", if d >= 0 { "+" } else { "" }, num(d)),
                            ),
                            ("raw", &num(raw)),
                        ],
                    ),
                    (Some(raw), None) => {
                        c.with(MessageKey::UiMemoryScoreRaw, &[("raw", &num(raw))])
                    }
                    _ => String::new(),
                };
                let args = [
                    ("title", it.title.as_str()),
                    ("head", it.head.as_str()),
                    ("score", score.as_str()),
                ];
                lines.push(match it.place {
                    MemoryPlace::Attached => {
                        let n = it.n.map(|n| n.to_string()).unwrap_or_else(|| "-".into());
                        let mut a = args.to_vec();
                        a.push(("n", n.as_str()));
                        c.with(MessageKey::UiMemoryAttached, &a)
                    }
                    MemoryPlace::Band => c.with(MessageKey::UiMemoryBand, &args),
                    MemoryPlace::Below => c.with(MessageKey::UiMemoryBelow, &args),
                });
            }
            for d in &r.degraded {
                let k = match d.as_str() {
                    "no_embed" => Some(MessageKey::UiMemoryDegradedNoEmbed),
                    "embed_deadline" => Some(MessageKey::UiMemoryDegradedEmbedDeadline),
                    "no_rerank" => Some(MessageKey::UiMemoryDegradedNoRerank),
                    "rerank_slow" => Some(MessageKey::UiMemoryDegradedRerankSlow),
                    "rerank_deadline" => Some(MessageKey::UiMemoryDegradedRerankDeadline),
                    "rerank_error" => Some(MessageKey::UiMemoryDegradedRerankError),
                    "no_threshold" => Some(MessageKey::UiMemoryDegradedNoThreshold),
                    "no_index" => Some(MessageKey::UiMemoryDegradedNoIndex),
                    "no_unit_index" => Some(MessageKey::UiMemoryDegradedNoUnitIndex),
                    _ => None,
                };
                lines.push(match k {
                    Some(k) => c.key(k),
                    None => c.with(MessageKey::UiMemoryDegradedOther, &[("reason", d)]),
                });
            }
        }
        if !r.sources.is_empty() {
            lines.push(c.key(MessageKey::UiMemorySources));
            for s in &r.sources {
                lines.push(c.with(
                    MessageKey::UiMemorySource,
                    &[
                        ("n", &s.n.to_string()),
                        ("title", &s.title),
                        ("head", &s.head),
                    ],
                ));
            }
        }
        lines.join("\n")
    }

    pub fn generating(&self) -> bool {
        self.streaming.is_some()
    }

    /// 入力が止まったときに先に済ませる処理へ渡す本文 (05 §4.5)。そのまま Enter で送れば発話になる
    /// ときだけ (空・スラッシュコマンド・生成中・セッションが無いときは `None`)。
    /// 「考えています」の文言 (07 §2.2)。思考している間だけ。`status` なら状態の行の形。思考の経過の秒を添える
    /// (1 秒未満は秒を添えない。描画のたびに `now` で数え直すので、1 秒ごとに描き直される)。
    pub fn thinking_text(&self, status: bool, now: std::time::Instant) -> Option<String> {
        let s = self.streaming.as_ref().filter(|s| s.thinking)?;
        let secs = s
            .thinking_since
            .map_or(0, |t| now.saturating_duration_since(t).as_secs());
        Some(match (status, secs) {
            (true, 0) => self.catalog.key(MessageKey::UiStatusThinking),
            (false, 0) => self.catalog.key(MessageKey::UiThinking),
            (true, n) => self
                .catalog
                .with(MessageKey::UiStatusThinkingFor, &[("secs", &n.to_string())]),
            (false, n) => self
                .catalog
                .with(MessageKey::UiThinkingFor, &[("secs", &n.to_string())]),
        })
    }

    pub fn idle_text(&self) -> Option<String> {
        let text = self.input.text();
        if text.trim().is_empty()
            || slash::parse(text).is_some()
            || self.generating()
            || self.session.is_none()
        {
            return None;
        }
        Some(slash::unescape(text).to_owned())
    }

    pub(crate) fn notice(&mut self, text: String) {
        self.notices.push(text);
        if self.notices.len() > 5 {
            self.notices.remove(0);
        }
    }

    /// 終了の通知 (07 §2.1、v0.5): 区切りの呼び出しが残っていれば、`evorag sleep` で済ませられると添える 1 行。数は
    /// 閉じるときにコアに尋ねた残りの区切りの数 (`segments`、[`evorag_core::Core::pending_segments`])。無い・0 なら
    /// `None`。画面を閉じて端末を元に戻した後に、標準エラーに出す ([`crate::run::run`] の戻り値)。
    pub fn quit_notice(&self, segments: Option<u32>) -> Option<String> {
        let n = segments.filter(|n| *n > 0)?;
        Some(
            self.catalog
                .with(MessageKey::UiQuitSegments, &[("count", &n.to_string())]),
        )
    }

    /// 応答を待たずに残っている発話か (起動したときに「応答なし」と示す、AC-FR-201-1)。
    pub fn has_no_reply(&self, t: &TurnView) -> bool {
        t.role == Role::User
            && t.status == TurnStatus::Pending
            && self.streaming.as_ref().is_none_or(|s| s.reply_to != t.id)
    }

    /// コアのイベントを受ける。返すのは、イベントを受けて送る命令 (古い根の照会・処分の後の見本の求め直し)。
    pub fn on_event(&mut self, ev: Event) -> Vec<Action> {
        self.apply_event(ev);
        std::mem::take(&mut self.outbox)
    }

    fn apply_event(&mut self, ev: Event) {
        if self.on_unit_event(&ev)
            || self.on_forget_event(&ev)
            || self.on_old_root_event(&ev)
            || self.on_learned_event(&ev)
        {
            return;
        }
        match ev {
            Event::SessionOpened {
                session,
                turns,
                unreadable,
            } => {
                self.session = Some(session);
                self.turns = turns;
                self.streaming = None;
                self.scroll = 0;
                // 新しい版が書いた、この版では読めない記録 (03 §4.2 の規則 11)。
                if unreadable > 0 {
                    let m = self.catalog.with(
                        MessageKey::UiNoticeUnreadableTurns,
                        &[("count", &unreadable.to_string())],
                    );
                    self.notice(m);
                }
            }
            Event::UserTurnSaved { turn } => {
                self.escaped_send = None;
                self.turns.push(turn);
                self.scroll = 0;
            }
            Event::SendRejected {
                text,
                long_inputs,
                error,
            } => {
                // 送れなかった発話は、長い一度の入力の範囲と一緒に入力欄に戻す (04 §3 の 1、04 §5.2)。
                // `//` で始めて送った発話なら、打った本文 (`//foo`) に戻す。そのまま送り直しても、スラッシュコマンドと
                // して読まれない (07 §3、#355)。
                let head = match self.escaped_send.take() {
                    Some((sent, head)) if sent == text => head,
                    _ => String::new(),
                };
                if self.input.is_empty() {
                    let cut = head.len();
                    let long_inputs: Vec<_> = long_inputs
                        .into_iter()
                        .map(|r| r.start + cut..r.end + cut)
                        .collect();
                    self.input
                        .set_with_long_inputs(&format!("{head}{text}"), &long_inputs);
                }
                let m = self.catalog.message(&error);
                self.notice(m);
            }
            Event::ResponseStarted { reply_to } => {
                self.streaming = Some(Streaming {
                    reply_to,
                    text: String::new(),
                    thinking: false,
                    thinking_since: None,
                });
            }
            Event::Token { reply_to, text } => {
                if let Some(s) = self.streaming.as_mut().filter(|s| s.reply_to == reply_to) {
                    s.text.push_str(&text);
                    s.thinking = false;
                }
            }
            Event::Thinking { reply_to } => {
                if let Some(s) = self.streaming.as_mut().filter(|s| s.reply_to == reply_to) {
                    s.thinking = true;
                    s.thinking_since.get_or_insert_with(std::time::Instant::now);
                }
            }
            Event::ResponseFinished { turn, notice } => {
                self.streaming = None;
                // 発話は応答を書いたので「確定」になった。
                if let Some(u) = self.turns.iter_mut().find(|t| Some(t.id) == turn.reply_to)
                    && u.status == TurnStatus::Pending
                {
                    u.status = TurnStatus::Confirmed;
                }
                self.turns.push(turn);
                if let Some(n) = notice {
                    let m = self.catalog.message(&n);
                    self.notice(m);
                }
            }
            Event::Rejected { error } => {
                let m = self.catalog.message(&error);
                self.notice(m);
                // 古い根が残っているので消さなかった: 古い根の状態を照会し、処分を求める (04 §7.1)。
                if error.key == MessageKey::DeleteOldRootKept && self.session.is_some() {
                    self.delete_check = true;
                    self.outbox.push(Action::Command(Command::ShowOldRoot));
                }
            }
            Event::SessionRenamed { session } => {
                let m = self
                    .catalog
                    .with(MessageKey::UiNoticeRenamed, &[("title", &session.title)]);
                self.session = Some(session);
                self.notice(m);
            }
            Event::SessionDeleted { .. } => {
                self.session = None;
                self.turns.clear();
                self.streaming = None;
                let m = self.catalog.key(MessageKey::UiNoticeDeleted);
                self.notice(m);
            }
            Event::MemoryInfo { report } => {
                let text = self.memory_text(&report);
                // `/memory` では、単位の一覧と一緒に窓に出す (一覧は通知の欄に出さない、07 §3)。
                if self.units.awaiting {
                    self.units.memory = Some(text);
                } else {
                    self.notice(text);
                }
            }
            Event::ModelInfo { roles, n_ctx } => {
                self.status.n_ctx = n_ctx;
                // 役割ごとに「記録 / 今」を示す (ファイル名と model_key の先頭、06 §3.1)。
                let show = |m: &Option<(String, String)>| match m {
                    Some((file, key)) => format!("{file} ({})", &key[..key.len().min(8)]),
                    None => "-".to_owned(),
                };
                let lines: Vec<String> = roles
                    .iter()
                    .map(|r| {
                        let status = self.catalog.key(role_status_key(r));
                        self.catalog.with(
                            MessageKey::UiModelRole,
                            &[
                                ("role", &r.role),
                                ("recorded", &show(&r.recorded)),
                                ("connected", &show(&r.connected)),
                                ("status", &status),
                            ],
                        )
                    })
                    .collect();
                self.notice(lines.join("\n"));
            }
            Event::RoleChanged { info, recorded_now } => {
                let file = info
                    .connected
                    .as_ref()
                    .map(|c| c.0.clone())
                    .unwrap_or_default();
                let m = match info.status {
                    RoleStatus::Ready if recorded_now => self.catalog.with(
                        MessageKey::CliRoleRecorded,
                        &[("role", &info.role), ("file", &file)],
                    ),
                    RoleStatus::Ready => self.catalog.with(
                        MessageKey::UiRoleReady,
                        &[("role", &info.role), ("file", &file)],
                    ),
                    _ => match role_notice(&self.catalog, &info) {
                        Some(m) => m,
                        None => return,
                    },
                };
                self.notice(m);
            }
            Event::BackgroundState { state } => {
                self.status.background = Some(state);
            }
            Event::BackgroundPending { steps, segments } => {
                self.status.background_pending = steps;
                self.status.background_segments = segments;
            }
            Event::RecallStatus { state } => {
                let before = self.status.recall.replace(state);
                // 較正が終わったときだけ知らせる (状態の行は常に今の状態を出す)。
                if let Some(RecallState::CandidatesOnly {
                    calibrating: true, ..
                }) = before
                {
                    let k = match state {
                        RecallState::Standard => MessageKey::UiCalibrated,
                        _ => MessageKey::UiCalibrationFailed,
                    };
                    let m = self.catalog.key(k);
                    self.notice(m);
                }
            }
            Event::ProbeIssues {
                role,
                thinking_not_off,
                structured_broken,
            } if role == MEMORY_ROLE => {
                // memory は止めずに chat で代行する (06 §3.3)。代行は `MemoryRole` で状態の行に出る。
                let mut reasons = Vec::new();
                if thinking_not_off {
                    reasons.push(self.catalog.key(MessageKey::UiProbeMemoryThinkingNotOff));
                }
                if structured_broken {
                    reasons.push(self.catalog.key(MessageKey::UiProbeStructuredBroken));
                }
                let m = self.catalog.with(
                    MessageKey::UiProbeIssuesMemory,
                    &[("reasons", &self.catalog.join_comma(&reasons))],
                );
                self.notice(m);
            }
            Event::MemoryRole { state, by_probe } => {
                let before = self.status.memory.replace(state);
                // 点検に通らないことは `ProbeIssues` で知らせた (状態の行は変える)。
                if by_probe
                    && matches!(
                        state,
                        MemoryState::Fallback(MemoryFallback::ProbeFailed) | MemoryState::Stopped
                    )
                {
                    return;
                }
                let key = match state {
                    MemoryState::Fallback(r) => {
                        let reason = self.catalog.key(memory_reason_key(r));
                        let m = self
                            .catalog
                            .with(MessageKey::UiMemoryFallback, &[("reason", &reason)]);
                        self.notice(m);
                        return;
                    }
                    MemoryState::Stopped => MessageKey::UiMemoryStopped,
                    MemoryState::Own if matches!(before, Some(MemoryState::Fallback(_))) => {
                        MessageKey::UiMemoryRestored
                    }
                    MemoryState::Own | MemoryState::SameAsChat
                        if before == Some(MemoryState::Stopped) =>
                    {
                        MessageKey::UiMemoryResumed
                    }
                    MemoryState::Own | MemoryState::SameAsChat => return,
                };
                let m = self.catalog.key(key);
                self.notice(m);
            }
            Event::ProbeIssues {
                role,
                thinking_not_off,
                structured_broken,
            } => {
                let mut reasons = Vec::new();
                if thinking_not_off {
                    reasons.push(self.catalog.key(MessageKey::UiProbeThinkingNotOff));
                }
                if structured_broken {
                    reasons.push(self.catalog.key(MessageKey::UiProbeStructuredBroken));
                }
                self.status.limited = true;
                let m = self.catalog.with(
                    MessageKey::UiProbeIssues,
                    &[
                        ("role", &role),
                        ("reasons", &self.catalog.join_comma(&reasons)),
                    ],
                );
                self.notice(m);
            }
            Event::FactsChanged {
                added,
                replaced,
                contested,
            } => {
                // 件数だけを短く出す (値は出さない、04 §5.3 の「知らせ」)。
                let parts: Vec<String> = [
                    (MessageKey::UiFactsAdded, added),
                    (MessageKey::UiFactsReplaced, replaced),
                    (MessageKey::UiFactsContested, contested),
                ]
                .into_iter()
                .filter(|(_, n)| *n > 0)
                .map(|(k, n)| self.catalog.with(k, &[("n", &n.to_string())]))
                .collect();
                if !parts.is_empty() {
                    let parts = parts.join(&self.catalog.key(MessageKey::UiSepDot));
                    let m = self
                        .catalog
                        .with(MessageKey::UiFactsChanged, &[("parts", &parts)]);
                    self.notice(m);
                }
            }
            Event::SourcesInfo { memory } => {
                let k = if memory {
                    MessageKey::UiSourcesOn
                } else {
                    MessageKey::UiSourcesOff
                };
                let m = self.catalog.key(k);
                self.notice(m);
            }
            Event::IrrelevantChanged {
                answer,
                target,
                irrelevant,
            } => {
                if let Some(t) = self.turns.iter_mut().find(|t| t.id == answer) {
                    t.irrelevant.retain(|x| *x != target);
                    if irrelevant {
                        t.irrelevant.push(target);
                    }
                }
                if let Mode::Detail {
                    target: shown,
                    irrelevant: flag,
                    ..
                } = &mut self.mode
                    && *shown == target
                {
                    *flag = irrelevant;
                }
                let k = if irrelevant {
                    MessageKey::UiIrrelevantMarked
                } else {
                    MessageKey::UiIrrelevantCleared
                };
                let m = self.catalog.key(k);
                self.notice(m);
            }
            Event::SourceDetail {
                n,
                answer,
                target,
                irrelevant,
                title,
                at,
                lines,
            } => {
                let excerpt = lines
                    .iter()
                    .map(|(role, text)| {
                        let who = match role {
                            Role::User => self.catalog.key(MessageKey::UiYou),
                            _ => self.catalog.key(MessageKey::UiAssistant),
                        };
                        let text: String = text.chars().take(300).collect();
                        format!("  {who}: {text}")
                    })
                    .collect::<Vec<_>>()
                    .join(
                        "
",
                    );
                let at = evorag_core::localtime::datetime(at.as_millis());
                let band = n == 0;
                let body = self.catalog.with(
                    if band {
                        MessageKey::UiBandDetail
                    } else {
                        MessageKey::UiSourceDetail
                    },
                    &[
                        ("n", &n.to_string()),
                        ("title", &title),
                        ("at", &at),
                        ("excerpt", &excerpt),
                    ],
                );
                let title = if band {
                    self.catalog.key(MessageKey::UiBandRelated)
                } else {
                    self.catalog
                        .with(MessageKey::UiDetailSource, &[("n", &n.to_string())])
                };
                self.mode = Mode::Detail {
                    answer,
                    target,
                    band,
                    irrelevant,
                    title,
                    body,
                    row: 0,
                };
            }
            Event::StyleInfo { values, changed } => {
                if std::mem::take(&mut self.style_picker) {
                    let mut choice = [0; 3];
                    for (i, item) in StyleItem::ALL.into_iter().enumerate() {
                        // 知らない値 (新しい版で足した値) は auto (先頭) として扱う。
                        choice[i] = item
                            .choices()
                            .iter()
                            .position(|c| *c == values[i])
                            .unwrap_or(0);
                    }
                    self.mode = Mode::Style {
                        row: 0,
                        choice,
                        initial: choice,
                    };
                    return;
                }
                if changed {
                    let m = self.catalog.key(MessageKey::UiStyleChanged);
                    self.notice(m);
                }
                let m = self.catalog.with(
                    MessageKey::UiStyleInfo,
                    &[
                        ("language", &values[0]),
                        ("length", &values[1]),
                        ("format", &values[2]),
                    ],
                );
                self.notice(m);
            }
            Event::BackgroundPaused { reason } => {
                let m = self.catalog.message(&reason);
                self.notice(m);
            }
            Event::Rated { good } => {
                let k = if good {
                    MessageKey::UiNoticeRatedGood
                } else {
                    MessageKey::UiNoticeRatedBad
                };
                let m = self.catalog.key(k);
                self.notice(m);
            }
            _ => {}
        }
    }

    /// セッションの一覧の照会の結果で、窓を開く。
    pub fn show_sessions(&mut self, list: Vec<SessionView>) {
        self.mode = Mode::Sessions { list, selected: 0 };
    }

    /// 端末の 1 回の読み取りで届いたキーの束を受ける (07 §2.1)。文字が 2 つ以上あれば、束の文字と改行の挿入を
    /// 1 回の読み取りの挿入として入力欄に入れる (長い一度の入力の見分け、04 §5.2)。束の中の Enter を改行にするのは
    /// 呼び手 ([`crate::run::fold_paste_burst`])。
    pub fn on_keys(&mut self, keys: Vec<Key>) -> Vec<Action> {
        self.on_keys_held(keys, &[])
    }

    /// [`App::on_keys`] と同じ。`held` は、同じ位置のキーが押しっぱなしの繰り返しか (短ければ、残りは繰り返しで
    /// ない)。確認の画面では、Enter と文字の繰り返しを捨てる (確かめずに次の段へ進まないため、07 §3。矢印などで読み
    /// 進める操作は受ける)。画面は束の途中でも替わるので、キーごとに見る。
    pub fn on_keys_held(&mut self, keys: Vec<Key>, held: &[bool]) -> Vec<Action> {
        self.reading = keys.iter().filter(|k| matches!(k, Key::Char(_))).count() >= 2;
        let mut actions = Vec::new();
        // 1 回の読み取りに文字と一緒に届いた Enter は、貼り付けの改行でありうるので、確かめの語を送らない。
        let with_text = keys.iter().any(|k| matches!(k, Key::Char(_)));
        for (i, k) in keys.into_iter().enumerate() {
            if with_text && matches!(k, Key::Enter { .. }) && self.typing_old_root_word() {
                continue;
            }
            if held.get(i) == Some(&true)
                && self.confirming()
                && matches!(k, Key::Enter { .. } | Key::Char(_))
            {
                continue;
            }
            actions.extend(self.on_key(k));
        }
        self.reading = false;
        actions
    }

    /// 確認の画面を開いているか (押しっぱなしの繰り返しを捨てる画面、07 §3)。
    pub(crate) fn confirming(&self) -> bool {
        matches!(
            self.mode,
            Mode::ConfirmDelete
                | Mode::ConfirmDeleteOldRoot(_)
                | Mode::ConfirmPrivate { .. }
                | Mode::ConfirmPrivateOff { .. }
                | Mode::ConfirmForget(_)
                | Mode::ConfirmBroken { .. }
                | Mode::ConfirmLearned { .. }
        )
    }

    /// キーを受ける。
    pub fn on_key(&mut self, key: Key) -> Vec<Action> {
        if let Key::Released(k) = &key {
            if self.sent_with.as_ref() == Some(&**k) {
                self.sent_with = None;
            }
            return Vec::new();
        }
        if self.drops_sent_key(&key) {
            return Vec::new();
        }
        if key != Key::CtrlC {
            self.ctrl_c_armed = false;
        }
        match self.mode.clone() {
            Mode::Help => {
                if matches!(key, Key::Esc | Key::Enter { .. } | Key::Char('q')) {
                    self.mode = Mode::Chat;
                }
                Vec::new()
            }
            Mode::Style {
                row,
                mut choice,
                initial,
            } => {
                let n = |i: usize| StyleItem::ALL[i].choices().len();
                match key {
                    Key::Esc => self.mode = Mode::Chat,
                    Key::Up | Key::Down => {
                        let row = if key == Key::Up {
                            row.saturating_sub(1)
                        } else {
                            (row + 1).min(2)
                        };
                        self.mode = Mode::Style {
                            row,
                            choice,
                            initial,
                        };
                    }
                    Key::Left | Key::Right => {
                        choice[row] = if key == Key::Left {
                            (choice[row] + n(row) - 1) % n(row)
                        } else {
                            (choice[row] + 1) % n(row)
                        };
                        self.mode = Mode::Style {
                            row,
                            choice,
                            initial,
                        };
                    }
                    Key::Enter { newline: false } => {
                        self.mode = Mode::Chat;
                        // 変えた項目だけを送る。
                        return (0..3)
                            .filter(|&i| choice[i] != initial[i])
                            .map(|i| {
                                let item = StyleItem::ALL[i];
                                Action::Command(Command::Style {
                                    set: Some((item, item.choices()[choice[i]].to_owned())),
                                })
                            })
                            .collect();
                    }
                    _ => {}
                }
                Vec::new()
            }
            Mode::ConfirmDelete => {
                self.mode = Mode::Chat;
                if crate::old_root::is_yes(&key) {
                    vec![Action::Command(Command::DeleteSession)]
                } else {
                    Vec::new()
                }
            }
            Mode::Sessions { list, selected } => match key {
                Key::Esc => {
                    self.mode = Mode::Chat;
                    Vec::new()
                }
                Key::Up => {
                    self.mode = Mode::Sessions {
                        selected: selected.saturating_sub(1),
                        list,
                    };
                    Vec::new()
                }
                Key::Down => {
                    let n = list.len();
                    self.mode = Mode::Sessions {
                        selected: (selected + 1).min(n.saturating_sub(1)),
                        list,
                    };
                    Vec::new()
                }
                Key::Enter { .. } => {
                    self.mode = Mode::Chat;
                    match list.get(selected) {
                        Some(s) => vec![Action::Command(Command::OpenSession { id: s.id })],
                        None => Vec::new(),
                    }
                }
                _ => Vec::new(),
            },
            Mode::Detail { .. } => self.on_detail_key(key),
            Mode::Panel { .. } | Mode::ConfirmPrivate { .. } | Mode::ConfirmPrivateOff { .. } => {
                self.on_unit_key(key)
            }
            Mode::ConfirmForget(_) => self.on_forget_key(key),
            Mode::ConfirmDeleteOldRoot(_) => self.on_old_root_key(key),
            Mode::ConfirmBroken { .. } => self.on_broken_key(key),
            Mode::ConfirmLearned { .. } => self.on_learned_key(key),
            Mode::Chat => self.on_chat_key(key),
        }
    }

    /// Tab: 出典か帯の付いた最後の応答の、次の出典・帯の往復を選ぶ (07 §2.5)。
    fn next_pick(&mut self) {
        let Some(t) = self
            .turns
            .iter()
            .rev()
            .find(|t| t.role == Role::Assistant && (t.sources > 0 || !t.band.is_empty()))
        else {
            let m = self.catalog.key(MessageKey::UiNoSources);
            self.notice(m);
            return;
        };
        // 番号はセッションの通し番号 (05 §5.1)。この応答の出典を巡り、続けて帯を巡る。
        let first = t.source_base.max(1);
        let mut all: Vec<Pick> = (first..first + t.sources)
            .map(|n| Pick::Source { answer: t.id, n })
            .collect();
        all.extend(t.band.iter().map(|b| Pick::Band {
            answer: t.id,
            target: b.target,
        }));
        let next = match self.pick.and_then(|p| all.iter().position(|x| *x == p)) {
            Some(i) => all[(i + 1) % all.len()],
            None => all[0],
        };
        self.pick = Some(next);
        let m = match next {
            Pick::Source { n, .. } => self
                .catalog
                .with(MessageKey::UiSourceSelected, &[("n", &n.to_string())]),
            Pick::Band { target, .. } => {
                let title = t
                    .band
                    .iter()
                    .find(|b| b.target == target)
                    .map(|b| b.title.clone())
                    .unwrap_or_default();
                self.catalog
                    .with(MessageKey::UiBandSelected, &[("title", &title)])
            }
        };
        self.notice(m);
    }

    /// 詳細の窓の操作 (05 §5.2)。
    fn on_detail_key(&mut self, key: Key) -> Vec<Action> {
        let Mode::Detail {
            answer,
            target,
            band,
            row,
            ..
        } = self.mode.clone()
        else {
            return Vec::new();
        };
        let actions = DetailAction::list(band);
        let run = |a: DetailAction| match a {
            DetailAction::Attach => Command::AttachBand { answer, target },
            DetailAction::Irrelevant => Command::ToggleIrrelevant { answer, target },
        };
        let chosen = match key {
            Key::Esc => {
                self.mode = Mode::Chat;
                return Vec::new();
            }
            Key::Up | Key::Down => {
                let n = actions.len();
                let next = if key == Key::Up {
                    (row + n - 1) % n
                } else {
                    (row + 1) % n
                };
                if let Mode::Detail { row, .. } = &mut self.mode {
                    *row = next;
                }
                return Vec::new();
            }
            Key::Enter { .. } => actions.get(row).copied(),
            Key::Char('a') if band => Some(DetailAction::Attach),
            Key::Char('x') => Some(DetailAction::Irrelevant),
            _ => None,
        };
        match chosen {
            Some(DetailAction::Attach) => {
                // 作り直しが始まるので、窓を閉じる。
                self.mode = Mode::Chat;
                vec![Action::Command(run(DetailAction::Attach))]
            }
            Some(a) => vec![Action::Command(run(a))],
            None => Vec::new(),
        }
    }

    fn on_chat_key(&mut self, key: Key) -> Vec<Action> {
        // 出典・帯を選んでいる間は、Enter で表示し、Esc でやめる。ほかのキーでも選ぶのをやめる。
        if let Some(p) = self.pick.take() {
            match key {
                Key::Tab => {
                    self.pick = Some(p);
                    self.next_pick();
                    return Vec::new();
                }
                Key::Enter { newline: false } if self.input.is_empty() => {
                    let c = match p {
                        Pick::Source { answer, n } => Command::ShowSource { turn: answer, n },
                        Pick::Band { answer, target } => Command::ShowBand { answer, target },
                    };
                    return vec![Action::Command(c)];
                }
                Key::Esc if !self.generating() => return Vec::new(),
                _ => {}
            }
        }
        match key {
            // `on_key` の頭で扱う。
            Key::Released(_) => Vec::new(),
            Key::Tab => {
                self.next_pick();
                Vec::new()
            }
            Key::CtrlQ => vec![Action::Quit],
            Key::CtrlE => vec![Action::OpenEditor],
            Key::CtrlC => {
                if self.generating() {
                    vec![Action::Command(Command::Interrupt)]
                } else if !self.input.is_empty() {
                    self.input.take();
                    Vec::new()
                } else if self.ctrl_c_armed {
                    vec![Action::Quit]
                } else {
                    self.ctrl_c_armed = true;
                    let m = self.catalog.key(MessageKey::UiQuitHint);
                    self.notice(m);
                    Vec::new()
                }
            }
            Key::Esc => {
                if self.generating() {
                    vec![Action::Command(Command::Interrupt)]
                } else {
                    Vec::new()
                }
            }
            Key::Enter { newline: true } => {
                self.insert_key("\n");
                Vec::new()
            }
            Key::Enter { newline: false } => self.submit(),
            Key::Char(c) => {
                let mut b = [0u8; 4];
                self.insert_key(c.encode_utf8(&mut b));
                Vec::new()
            }
            Key::Paste(s) => {
                // `Event::Paste` と Ctrl+V は、それぞれ 1 回の読み取り (07 §2.1)。
                self.input.insert_read(&s);
                Vec::new()
            }
            Key::Backspace => {
                self.input.backspace();
                Vec::new()
            }
            Key::Delete => {
                self.input.delete();
                Vec::new()
            }
            Key::Left => {
                self.input.left();
                Vec::new()
            }
            Key::Right => {
                self.input.right();
                Vec::new()
            }
            Key::Home => {
                self.input.home();
                Vec::new()
            }
            Key::End => {
                self.input.end();
                Vec::new()
            }
            Key::PageUp => {
                self.scroll += 10;
                Vec::new()
            }
            Key::PageDown => {
                self.scroll = self.scroll.saturating_sub(10);
                Vec::new()
            }
            Key::Up | Key::Down => Vec::new(),
        }
    }

    /// 文字か改行のキーを入力欄に入れる。読み取りの束の中なら、読み取りの挿入にする。
    fn insert_key(&mut self, s: &str) {
        if self.reading {
            self.input.insert_read(s);
        } else {
            self.input.insert(s);
        }
    }

    fn submit(&mut self) -> Vec<Action> {
        let text = self.input.text().to_owned();
        if text.trim().is_empty() {
            return Vec::new();
        }
        if let Some(cmd) = slash::parse(&text) {
            self.input.take();
            return self.slash(cmd);
        }
        if self.generating() {
            // 生成中も書けるが、送るのは完了か中断の後 (07 §2.2)。入力欄に残す。
            let m = self.catalog.key(MessageKey::Busy);
            self.notice(m);
            return Vec::new();
        }
        if self.forget_pending {
            // 忘れるの途中は送らない (コアも断る)。入力欄に残す。
            let m = self.catalog.key(MessageKey::ForgetInProgress);
            self.notice(m);
            return Vec::new();
        }
        let (typed, long) = self.input.take_with_long_inputs();
        let text = slash::unescape(&typed).to_owned();
        // `//` の打ち消しで頭を除いた分だけ、範囲をずらす (07 §2.1、04 §5.2 の「入力欄で追う」)。
        let cut = typed.len() - text.len();
        self.escaped_send = (cut > 0).then(|| (text.clone(), typed[..cut].to_owned()));
        let long_inputs = long
            .into_iter()
            .map(|r| r.start.saturating_sub(cut)..r.end.saturating_sub(cut))
            .filter(|r| r.start < r.end)
            .collect();
        let mut actions = Vec::new();
        if self.session.is_none() {
            let title = self.catalog.key(MessageKey::UiDefaultSessionTitle);
            actions.push(Action::Command(Command::NewSession { title }));
        }
        actions.push(Action::Command(Command::Send { text, long_inputs }));
        actions
    }

    fn slash(&mut self, cmd: Slash) -> Vec<Action> {
        let c = |cmd| vec![Action::Command(cmd)];
        match cmd {
            Slash::Help => {
                self.mode = Mode::Help;
                Vec::new()
            }
            Slash::New(title) => c(Command::NewSession {
                title: title.unwrap_or_else(|| self.catalog.key(MessageKey::UiDefaultSessionTitle)),
            }),
            Slash::Sessions => vec![Action::ListSessions],
            Slash::Rename(t) => c(Command::RenameSession { title: t }),
            Slash::Delete => {
                if self.session.is_some() {
                    // 先に古い根の状態を照会し、答えで削除の確認か、古い根の処分の問いを開く (04 §7.1)。
                    self.delete_check = true;
                    c(Command::ShowOldRoot)
                } else {
                    let m = self.catalog.key(MessageKey::NoSession);
                    self.notice(m);
                    Vec::new()
                }
            }
            Slash::Retry => c(Command::Retry),
            Slash::Good => c(Command::Rate {
                good: true,
                reason: None,
            }),
            Slash::Bad(reason) => c(Command::Rate {
                good: false,
                reason,
            }),
            Slash::Quit => vec![Action::Quit],
            Slash::Model(name) => c(Command::Model { name }),
            Slash::Sources(memory) => c(Command::Sources { memory }),
            Slash::Memory => {
                // 単位の一覧はデータ根の全体のものなので、セッションを開いていなくても出す (04 §7.1)。
                self.units.memory = None;
                self.units.awaiting = true;
                if self.session.is_some() {
                    vec![
                        Action::Command(Command::Memory),
                        Action::Command(Command::ShowUnits),
                    ]
                } else {
                    c(Command::ShowUnits)
                }
            }
            Slash::BadNumber(n) => {
                let m = self.catalog.with(MessageKey::FactsBadNumber, &[("n", &n)]);
                self.notice(m);
                Vec::new()
            }
            cmd @ (Slash::MemoryAccept(_)
            | Slash::MemoryHistory(_)
            | Slash::MemoryRevert(_)
            | Slash::MemoryForgotten
            | Slash::MemoryTopic(_)
            | Slash::MemoryTimeline(_)
            | Slash::MemoryUnblock(_)
            | Slash::MemoryPin(_)
            | Slash::MemoryPinOff(_)
            | Slash::Private(_)
            | Slash::PrivateOff(_)
            | Slash::Forget(_)) => self.unit_command(cmd),
            cmd @ (Slash::Learned
            | Slash::LearnedApprove(..)
            | Slash::LearnedReject(_)
            | Slash::LearnedRollback(_)
            | Slash::LearnedMerge(..)
            | Slash::LearnedUnmerge(_)) => self.learned_command(cmd),
            Slash::Style(set) => {
                self.style_picker = set.is_none();
                c(Command::Style { set })
            }
            // `/precepts` は v0.6 で `/learned` に置き換わった (07 §3)。
            Slash::NotYet(name) if name == "/precepts" => {
                let m = self.catalog.key(MessageKey::UiLearnedPrecepts);
                self.notice(m);
                Vec::new()
            }
            Slash::NotYet(name) => {
                let m = self.catalog.with(MessageKey::UiNotYet, &[("name", &name)]);
                self.notice(m);
                Vec::new()
            }
            Slash::Invalid(name) => {
                let m = self
                    .catalog
                    .with(MessageKey::UiUnknownCommand, &[("name", &name)]);
                self.notice(m);
                Vec::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use evorag_types::{Message, Timestamp};

    fn app() -> App {
        App::new(Catalog::load("ja"), Status::default())
    }

    fn id(n: u8) -> Id {
        Id::from_bytes([n; 16])
    }

    fn turn(n: u8, role: Role, status: TurnStatus, reply_to: Option<Id>) -> TurnView {
        TurnView {
            id: id(n),
            session: id(0),
            role,
            status,
            text: format!("t{n}"),
            model_key: None,
            reply_to,
            created_at: Timestamp::from_millis(0),
            sources: 0,
            source_base: 1,
            band: Vec::new(),
            band_nearby: false,
            irrelevant: Vec::new(),
            marks: Vec::new(),
            unverified: false,
        }
    }

    fn session() -> SessionView {
        SessionView {
            id: id(0),
            title: "s".into(),
            created_at: Timestamp::from_millis(0),
            updated_at: Timestamp::from_millis(0),
        }
    }

    fn type_text(a: &mut App, s: &str) {
        for ch in s.chars() {
            a.on_key(Key::Char(ch));
        }
    }

    /// 終了の通知は、閉じるときにコアに尋ねた残りの区切りの数で決める (無い・0 なら出さない。状態の行に最後に出した
    /// 数ではない)。どの閉じ方 (`/quit`・Ctrl+Q・Ctrl+C 2 回) でも同じで、出すのは数だけ。
    ///
    /// verifies: 07 §2.1 (終了するときに区切りの呼び出しが残っていれば、終了の通知に `evorag sleep` で済ませられると
    /// 添える)
    #[test]
    fn the_quit_notice_names_evorag_sleep_while_segment_calls_remain() {
        let quits: [fn(&mut App) -> Vec<Action>; 3] = [
            |a| {
                type_text(a, "/quit");
                a.on_key(Key::Enter { newline: false })
            },
            |a| a.on_key(Key::CtrlQ),
            |a| {
                assert!(a.on_key(Key::CtrlC).is_empty());
                a.on_key(Key::CtrlC)
            },
        ];
        for lang in ["ja", "en"] {
            for quit in quits {
                let mut a = App::new(Catalog::load(lang), Status::default());
                // 状態の行が区切りの数を受けていなくても、閉じるときの数で出す。
                assert_eq!(a.status.background_segments, None);
                assert_eq!(quit(&mut a), vec![Action::Quit]);
                let line = a.quit_notice(Some(12)).expect("segment calls remain");
                assert!(line.contains("12"), "{line}");
                assert!(line.contains("evorag sleep"), "{line}");
                if lang == "en" {
                    assert!(!evorag_types::has_cjk(&line), "{line}");
                } else {
                    assert!(line.contains("区切り"), "{line}");
                }
                // 状態の行に出した数ではなく、閉じるときの数を使う (区切りの呼び出しが済んでいれば出さない)。
                a.on_event(Event::BackgroundPending {
                    steps: 2,
                    segments: Some(12),
                });
                for segments in [None, Some(0)] {
                    assert_eq!(a.quit_notice(segments), None, "{segments:?}");
                }
            }
        }
    }

    /// 事実が変わった知らせは、0 でない件数だけを並べる (04 §5.3 の「知らせ」)。
    #[test]
    fn facts_changes_show_counts_only() {
        let mut a = app();
        a.on_event(Event::FactsChanged {
            added: 2,
            replaced: 0,
            contested: 1,
        });
        let last = a.notices.last().expect("a notice");
        assert!(last.contains("事実 +2・矛盾 1"), "{last}");
        assert!(!last.contains("置き換え"), "{last}");
        let before = a.notices.len();
        a.on_event(Event::FactsChanged {
            added: 0,
            replaced: 0,
            contested: 0,
        });
        assert_eq!(a.notices.len(), before);
    }

    /// verifies: AC-FR-415-1 (入力欄の文字が 500 ms 変わらなければ、その文字で 1 回だけ知らせる)
    #[test]
    fn idle_input_is_signalled_once_per_text_after_500_ms() {
        let t0 = std::time::Instant::now();
        let ms = |n| t0 + std::time::Duration::from_millis(n);
        let mut w = IdleWatch::new(t0);
        assert!(!w.due("あ", ms(0)));
        assert!(!w.due("あ", ms(499)));
        assert!(w.due("あ", ms(500)));
        w.sent();
        assert!(!w.due("あ", ms(2000)));
        // 変わったら数え直す。
        assert!(!w.due("あい", ms(2100)));
        assert!(!w.due("あい", ms(2500)));
        assert!(w.due("あい", ms(2600)));
        // 知らせなかった (送れない文字だった) ときは、次に見たときにまた `true`。
        assert!(w.due("あい", ms(2700)));
    }

    /// verifies: AC-FR-415-1 (送れば発話になる文字だけを知らせる)
    #[test]
    fn only_sendable_text_is_offered_for_precompute() {
        let mut a = app();
        type_text(&mut a, "こんにちは");
        assert_eq!(a.idle_text(), None, "no session yet");
        a.session = Some(session());
        assert_eq!(a.idle_text().as_deref(), Some("こんにちは"));
        a.input.take();
        type_text(&mut a, "/help");
        assert_eq!(a.idle_text(), None);
        a.input.take();
        type_text(&mut a, "   ");
        assert_eq!(a.idle_text(), None);
    }

    /// verifies: AC-FR-310-1 (添えた往復と番号、帯、しきい値との差と生の値、縮退の理由、出典の対応を出す)
    #[test]
    fn memory_report_lists_items_reasons_and_sources() {
        use evorag_types::api::{MemoryItem, MemoryPlace, MemoryReport, MemorySource, RecallState};
        let a = app();
        let item = |place, n, score, delta| MemoryItem {
            target: id(1),
            place,
            n,
            title: "観葉植物".into(),
            head: "モンステラの水やり".into(),
            score_milli: score,
            delta_milli: delta,
        };
        let text = a.memory_text(&MemoryReport {
            answer: Some(id(9)),
            items: vec![
                item(MemoryPlace::Attached, Some(3), Some(4200), Some(1200)),
                item(MemoryPlace::Band, None, Some(2600), Some(-400)),
                item(MemoryPlace::Below, None, Some(-5000), None),
            ],
            degraded: vec!["no_embed".into(), "mystery".into()],
            recall: RecallState::Standard,
            sources: vec![MemorySource {
                n: 3,
                title: "観葉植物".into(),
                head: "モンステラの水やり".into(),
            }],
        });
        assert!(
            text.contains(
                "[3] 観葉植物「モンステラの水やり」 添えた (しきい値との差 +1.20、値 4.20)"
            ),
            "{text}"
        );
        assert!(
            text.contains("帯 観葉植物「モンステラの水やり」 (しきい値との差 -0.40、値 2.60)"),
            "{text}"
        );
        assert!(
            text.contains("下 観葉植物「モンステラの水やり」 (値 -5.00)"),
            "{text}"
        );
        assert!(text.contains("evorag setup で埋め込みのサーバ"), "{text}");
        assert!(text.contains("縮退: mystery"), "{text}");
        assert!(
            text.contains("このセッションの出典:\n  [3] 観葉植物「モンステラの水やり」"),
            "{text}"
        );
        let none = a.memory_text(&MemoryReport {
            answer: None,
            items: Vec::new(),
            degraded: Vec::new(),
            recall: RecallState::Simple,
            sources: Vec::new(),
        });
        assert_eq!(none, "このセッションには、まだ応答がありません。");
    }

    #[test]
    fn enter_sends_and_creates_a_session_when_none_is_open() {
        let mut a = app();
        type_text(&mut a, "こんにちは");
        let actions = a.on_key(Key::Enter { newline: false });
        assert_eq!(actions.len(), 2);
        assert!(matches!(
            &actions[0],
            Action::Command(Command::NewSession { .. })
        ));
        assert_eq!(
            actions[1],
            Action::Command(Command::Send {
                text: "こんにちは".into(),
                long_inputs: Vec::new(),
            })
        );
        assert!(a.input.is_empty());
    }

    #[test]
    fn shift_enter_inserts_a_newline_and_slash_commands_are_parsed() {
        let mut a = app();
        a.on_event(Event::SessionOpened {
            session: session(),
            turns: vec![],
            unreadable: 0,
        });
        type_text(&mut a, "一");
        a.on_key(Key::Enter { newline: true });
        type_text(&mut a, "二");
        assert_eq!(a.input.text(), "一\n二");
        a.input.take();
        type_text(&mut a, "/retry");
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![Action::Command(Command::Retry)]
        );
        type_text(&mut a, "/memory");
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![
                Action::Command(Command::Memory),
                Action::Command(Command::ShowUnits)
            ]
        );
        type_text(&mut a, "/precepts");
        assert!(a.on_key(Key::Enter { newline: false }).is_empty());
        assert!(a.notices.last().unwrap().contains("/precepts"));
    }

    /// verifies: AC-FR-105-1 (画面の層: 確認の後にだけ消す)
    #[test]
    fn delete_asks_for_confirmation_first() {
        let mut a = app();
        a.on_event(Event::SessionOpened {
            session: session(),
            turns: vec![],
            unreadable: 0,
        });
        // 先に古い根の状態を照会し、取り込んだ根でなければ削除の確認を開く (04 §7.1)。
        type_text(&mut a, "/delete");
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![Action::Command(Command::ShowOldRoot)]
        );
        assert_eq!(a.mode, Mode::Chat, "not before the answer");
        a.on_event(Event::OldRootInfo {
            state: OldRootState::NotImported,
        });
        assert_eq!(a.mode, Mode::ConfirmDelete);
        assert!(a.on_key(Key::Char('n')).is_empty());
        assert_eq!(a.mode, Mode::Chat);
        type_text(&mut a, "/delete");
        a.on_key(Key::Enter { newline: false });
        a.on_event(Event::OldRootInfo {
            state: OldRootState::Disposed,
        });
        assert_eq!(
            a.on_key(Key::Char('y')),
            vec![Action::Command(Command::DeleteSession)]
        );
    }

    #[test]
    fn tokens_stream_into_the_pending_reply_and_esc_interrupts() {
        let mut a = app();
        a.on_event(Event::SessionOpened {
            session: session(),
            turns: vec![],
            unreadable: 0,
        });
        a.on_event(Event::UserTurnSaved {
            turn: turn(1, Role::User, TurnStatus::Pending, None),
        });
        a.on_event(Event::ResponseStarted { reply_to: id(1) });
        a.on_event(Event::Thinking { reply_to: id(1) });
        assert!(a.streaming.as_ref().unwrap().thinking, "thinking is shown");
        // 思考の経過の秒を添える (07 §2.2)。1 秒未満は秒を添えない。
        let since = a.streaming.as_ref().unwrap().thinking_since.unwrap();
        assert_eq!(
            a.thinking_text(false, since).as_deref(),
            Some("(考えています…)")
        );
        assert_eq!(
            a.thinking_text(false, since + std::time::Duration::from_secs(12))
                .as_deref(),
            Some("(考えています… 12 秒)")
        );
        assert_eq!(
            a.thinking_text(true, since + std::time::Duration::from_secs(12))
                .as_deref(),
            Some("考えています (12 秒、Esc で中断)")
        );
        assert!(
            !a.has_no_reply(&a.turns[0].clone()),
            "streaming is not a missing reply"
        );
        a.on_event(Event::Token {
            reply_to: id(1),
            text: "こん".into(),
        });
        a.on_event(Event::Token {
            reply_to: id(1),
            text: "にちは".into(),
        });
        assert_eq!(a.streaming.as_ref().unwrap().text, "こんにちは");
        assert!(!a.streaming.as_ref().unwrap().thinking);
        assert_eq!(
            a.thinking_text(true, since),
            None,
            "not while the text streams"
        );
        // 生成中の Enter は送らず、入力欄に残す。
        type_text(&mut a, "次");
        assert!(a.on_key(Key::Enter { newline: false }).is_empty());
        assert_eq!(a.input.text(), "次");
        assert_eq!(
            a.on_key(Key::Esc),
            vec![Action::Command(Command::Interrupt)]
        );
        a.on_event(Event::ResponseFinished {
            turn: turn(2, Role::Assistant, TurnStatus::Interrupted, Some(id(1))),
            notice: Some(Message::new(MessageKey::Interrupted)),
        });
        assert!(!a.generating());
        assert_eq!(a.turns[0].status, TurnStatus::Confirmed);
        assert_eq!(a.turns.len(), 2);
    }

    /// verifies: AC-FR-201-1 (画面の層: 応答の無い発話に印を付ける)
    #[test]
    fn a_pending_utterance_after_restart_is_marked_as_no_reply() {
        let mut a = app();
        a.on_event(Event::SessionOpened {
            session: session(),
            turns: vec![turn(1, Role::User, TurnStatus::Pending, None)],
            unreadable: 0,
        });
        assert!(a.has_no_reply(&a.turns[0].clone()));
    }

    /// verifies: AC-FR-215-3 (画面の層: 読めなかった件数を知らせる)
    #[test]
    fn unreadable_turns_are_announced_when_a_session_opens() {
        let mut a = app();
        a.on_event(Event::SessionOpened {
            session: session(),
            turns: vec![turn(1, Role::User, TurnStatus::Pending, None)],
            unreadable: 2,
        });
        assert_eq!(a.turns.len(), 1, "the readable turns are still shown");
        let shown = a.notices.last().unwrap();
        assert!(shown.contains("2 件"), "{shown}");
        assert!(shown.contains("記録は残っています"), "{shown}");

        // 読めない記録が無ければ、何も知らせない。
        let mut b = app();
        b.on_event(Event::SessionOpened {
            session: session(),
            turns: vec![],
            unreadable: 0,
        });
        assert!(b.notices.is_empty());
    }

    #[test]
    fn rejected_send_returns_the_text_to_the_input() {
        let mut a = app();
        a.on_event(Event::SendRejected {
            text: "戻る".into(),
            long_inputs: Vec::new(),
            error: Message::new(MessageKey::SendNotSaved).arg("detail", "disk"),
        });
        assert_eq!(a.input.text(), "戻る");
        assert!(a.notices[0].contains("disk"));
    }

    /// `//` で始めて送った発話が断られたら、打った本文 (`//foo`) を戻す。そのまま送り直しても、同じ本文が発話として
    /// 送られ、スラッシュコマンドとして読まれない。
    ///
    /// verifies: 07 §3 (`//` で送った発話が断られたら打った本文を戻す、#355)
    #[test]
    fn a_rejected_escaped_send_restores_the_typed_text() {
        let mut a = app();
        type_text(&mut a, " //forget F1 の話");
        let (text, _) = sent(&a.on_key(Key::Enter { newline: false }));
        assert_eq!(text, "/forget F1 の話");
        a.on_event(Event::SendRejected {
            text: text.clone(),
            long_inputs: Vec::new(),
            error: Message::new(MessageKey::Busy),
        });
        assert_eq!(a.input.text(), " //forget F1 の話");
        let (again, _) = sent(&a.on_key(Key::Enter { newline: false }));
        assert_eq!(again, text, "sent again as an utterance, not a command");

        // 打ち消しなしで送った発話は、送った本文のまま戻す。
        let mut b = app();
        type_text(&mut b, "普通の発話");
        let (text, _) = sent(&b.on_key(Key::Enter { newline: false }));
        b.on_event(Event::SendRejected {
            text,
            long_inputs: Vec::new(),
            error: Message::new(MessageKey::Busy),
        });
        assert_eq!(b.input.text(), "普通の発話");
    }

    /// 打ち消しで除いた頭の分だけ、戻す範囲もずらす (送り直せば同じ範囲で渡す)。
    ///
    /// verifies: 07 §3 (#355), 04 §5.2 (入力欄で追う: 送るのを断ったら範囲も戻す)
    #[test]
    fn a_rejected_escaped_send_shifts_the_range_back() {
        let doc = pasted_document();
        let mut a = app();
        type_text(&mut a, "//");
        a.on_keys(vec![Key::Paste(doc.clone())]);
        let (text, long) = sent(&a.on_key(Key::Enter { newline: false }));
        a.on_event(Event::SendRejected {
            text: text.clone(),
            long_inputs: long.clone(),
            error: Message::new(MessageKey::Busy),
        });
        assert_eq!(a.input.text(), format!("//{doc}"));
        assert_eq!(a.input.long_inputs(), one(2..2 + doc.len()));
        let (again, long_again) = sent(&a.on_key(Key::Enter { newline: false }));
        assert_eq!((again, long_again), (text, long));
    }

    /// FR-107: Ctrl+E で外部のエディタを開く。
    #[test]
    fn ctrl_e_opens_the_external_editor() {
        let mut a = app();
        assert_eq!(a.on_key(Key::CtrlE), vec![Action::OpenEditor]);
    }

    #[test]
    fn ctrl_c_twice_on_an_empty_input_quits() {
        let mut a = app();
        assert!(a.on_key(Key::CtrlC).is_empty());
        assert_eq!(a.on_key(Key::CtrlC), vec![Action::Quit]);
        let mut a = app();
        a.on_key(Key::CtrlC);
        a.on_key(Key::Char('x'));
        a.input.take();
        assert!(
            a.on_key(Key::CtrlC).is_empty(),
            "the second press must be consecutive"
        );
    }

    #[test]
    fn session_picker_opens_the_selected_session() {
        let mut a = app();
        type_text(&mut a, "/sessions");
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![Action::ListSessions]
        );
        let mut other = session();
        other.id = id(9);
        a.show_sessions(vec![session(), other]);
        a.on_key(Key::Down);
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![Action::Command(Command::OpenSession { id: id(9) })]
        );
        assert_eq!(a.mode, Mode::Chat);
    }

    /// verifies: AC-FR-110-1 (画面の層: Tab で番号を選び、Enter で照会し、詳細を示す)
    #[test]
    fn tab_selects_a_source_and_enter_shows_it() {
        let mut a = app();
        assert!(a.on_key(Key::Tab).is_empty());
        assert!(a.notices.last().unwrap().contains("出典や関係しそうな記録"));
        let mut answer = turn(2, Role::Assistant, TurnStatus::Completed, Some(id(1)));
        answer.sources = 2;
        a.turns = vec![turn(1, Role::User, TurnStatus::Confirmed, None), answer];
        a.on_key(Key::Tab);
        a.on_key(Key::Tab);
        assert_eq!(
            a.pick,
            Some(Pick::Source {
                answer: id(2),
                n: 2
            })
        );
        a.on_key(Key::Tab);
        assert_eq!(
            a.pick,
            Some(Pick::Source {
                answer: id(2),
                n: 1
            }),
            "wraps around"
        );
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![Action::Command(Command::ShowSource { turn: id(2), n: 1 })]
        );
        assert_eq!(a.pick, None);
        // Esc でやめる。ほかのキーは普通に効く。
        a.on_key(Key::Tab);
        assert!(a.on_key(Key::Esc).is_empty());
        assert_eq!(a.pick, None);
        a.on_key(Key::Tab);
        a.on_key(Key::Char('x'));
        assert_eq!((a.pick, a.input.text()), (None, "x"));

        a.on_event(Event::SourceDetail {
            n: 1,
            answer: id(9),
            target: id(8),
            irrelevant: false,
            title: "旅行の計画".into(),
            at: Timestamp::from_millis(0),
            lines: vec![
                (Role::User, "宿はどこ？".into()),
                (Role::Assistant, "町家です".into()),
            ],
        });
        let Mode::Detail {
            body, band, title, ..
        } = &a.mode
        else {
            panic!("{:?}", a.mode)
        };
        assert!(body.starts_with("[1] 旅行の計画 ("), "{body}");
        assert!(body.contains("あなた: 宿はどこ？"), "{body}");
        assert!(!band);
        assert_eq!(title, "出典 [1]");
        // 出典の詳細でも「無関係」の印を付けられる (x)。添えて作り直すは帯だけ。
        assert!(a.on_key(Key::Char('a')).is_empty());
        assert_eq!(
            a.on_key(Key::Char('x')),
            vec![Action::Command(Command::ToggleIrrelevant {
                answer: id(9),
                target: id(8)
            })]
        );
        a.on_key(Key::Esc);
        assert_eq!(a.mode, Mode::Chat);
    }

    fn band_item(n: u8) -> evorag_types::api::BandItem {
        evorag_types::api::BandItem {
            target: id(n),
            title: format!("会話 {n}"),
            at: Timestamp::from_millis(0),
            head: "モンステラの水やり".into(),
        }
    }

    /// verifies: AC-FR-412-1 (画面の層: 帯を Tab で選び、詳細で a を選ぶと作り直しの命令が出る)
    #[test]
    fn the_band_is_picked_after_the_sources_and_attached_with_a() {
        let mut a = app();
        let mut answer = turn(2, Role::Assistant, TurnStatus::Completed, Some(id(1)));
        answer.sources = 1;
        answer.band = vec![band_item(5), band_item(6)];
        a.turns = vec![turn(1, Role::User, TurnStatus::Confirmed, None), answer];
        a.on_key(Key::Tab);
        a.on_key(Key::Tab);
        assert_eq!(
            a.pick,
            Some(Pick::Band {
                answer: id(2),
                target: id(5)
            })
        );
        assert!(a.notices.last().unwrap().contains("会話 5"));
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![Action::Command(Command::ShowBand {
                answer: id(2),
                target: id(5)
            })]
        );
        a.on_event(Event::SourceDetail {
            n: 0,
            answer: id(2),
            target: id(5),
            irrelevant: false,
            title: "会話 5".into(),
            at: Timestamp::from_millis(0),
            lines: vec![(Role::User, "モンステラの水やり".into())],
        });
        assert!(matches!(
            a.mode,
            Mode::Detail {
                band: true,
                row: 0,
                ..
            }
        ));
        // ↓ と Enter で 2 つ目の操作 (無関係の印)。
        a.on_key(Key::Down);
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![Action::Command(Command::ToggleIrrelevant {
                answer: id(2),
                target: id(5)
            })]
        );
        // 印が付くと、知らせを出し、帯に印を出し、窓の操作が「取り消す」になる。
        a.on_event(Event::IrrelevantChanged {
            answer: id(2),
            target: id(5),
            irrelevant: true,
        });
        assert!(a.notices.last().unwrap().contains("判定は変わりません"));
        assert_eq!(a.turns[1].irrelevant, [id(5)]);
        assert!(matches!(
            a.mode,
            Mode::Detail {
                irrelevant: true,
                ..
            }
        ));
        // a で添えて作り直す。窓は閉じる。
        assert_eq!(
            a.on_key(Key::Char('a')),
            vec![Action::Command(Command::AttachBand {
                answer: id(2),
                target: id(5)
            })]
        );
        assert_eq!(a.mode, Mode::Chat);
    }

    /// verifies: AC-FR-409-1 (画面の層)
    #[test]
    fn sources_command_switches_memory() {
        let mut a = app();
        type_text(&mut a, "/sources off");
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![Action::Command(Command::Sources {
                memory: Some(false)
            })]
        );
        a.on_event(Event::SourcesInfo { memory: false });
        assert!(a.notices.last().unwrap().contains("添えません"));
    }

    /// verifies: AC-FR-111-1 (画面の層)
    #[test]
    fn style_opens_a_picker_and_sends_only_the_changed_items() {
        let mut a = app();
        type_text(&mut a, "/style");
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![Action::Command(Command::Style { set: None })]
        );
        // 知らない値 (新しい版で足した値) は auto として選び始める。
        a.on_event(Event::StyleInfo {
            values: ["ja".into(), "auto".into(), "odd".into()],
            changed: false,
        });
        assert!(matches!(a.mode, Mode::Style { row: 0, .. }));
        a.on_key(Key::Down);
        a.on_key(Key::Right);
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![Action::Command(Command::Style {
                set: Some((StyleItem::Length, "short".into()))
            })]
        );
        assert_eq!(a.mode, Mode::Chat);
        // 変えた後の知らせ: すべてのセッションに効くことと、次の応答が少し遅いこと。
        a.on_event(Event::StyleInfo {
            values: ["ja".into(), "short".into(), "auto".into()],
            changed: true,
        });
        let n = a.notices.join("\n");
        assert!(n.contains("すべてのセッションに効きます"), "{n}");
        assert!(n.contains("長さ short"), "{n}");

        // 値を付けて打てば、窓を開かずに送る。Esc で窓を閉じると何も送らない。
        type_text(&mut a, "/style language en");
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![Action::Command(Command::Style {
                set: Some((StyleItem::Language, "en".into()))
            })]
        );
        type_text(&mut a, "/style");
        a.on_key(Key::Enter { newline: false });
        a.on_event(Event::StyleInfo {
            values: ["en".into(), "short".into(), "auto".into()],
            changed: false,
        });
        a.on_key(Key::Right);
        assert_eq!(a.on_key(Key::Esc), Vec::new());
        assert_eq!(a.mode, Mode::Chat);
    }

    /// verifies: AC-FR-903-1 (07 §3 の v0.1 のコマンドがすべて /help に出て、使える)
    #[test]
    fn help_lists_every_command() {
        let a = app();
        let help = a.catalog.key(MessageKey::UiHelpBody);
        for (name, example) in [
            ("/help", "/help"),
            ("/new", "/new 題"),
            ("/sessions", "/sessions"),
            ("/rename", "/rename 題"),
            ("/delete", "/delete"),
            ("/retry", "/retry"),
            ("/good", "/good"),
            ("/bad", "/bad 理由"),
            ("/sources", "/sources off"),
            ("/style", "/style length short"),
            ("/model", "/model"),
            ("/quit", "/quit"),
        ] {
            assert!(help.contains(name), "{name} is missing from /help");
            assert!(
                !matches!(
                    slash::parse(example),
                    None | Some(Slash::Invalid(_) | Slash::NotYet(_))
                ),
                "{example} must work"
            );
        }
    }

    // 単位の一覧と単位への操作 (04 §7.1・§7.4〜§7.6、07 §3)。

    use evorag_types::api::{
        ForgottenRef, OldRootLines, OldRootNotice, OldRootStatus, PrivateHistoryValue, PrivateInfo,
        UnitHistoryRow,
    };

    /// 辞書の属性の `world` の単位の参照 (単位の ID は値の鍵の文字から作る)。
    fn ukey(aspect: &str, vk: char, state: UnitStatus) -> UnitRef {
        UnitRef {
            unit: Id::from_bytes([u8::try_from(vk).unwrap(); 16]),
            layer: UnitLayer::World,
            entity: UnitSubject::User,
            aspect: UnitAspect::Dict(aspect.into()),
            vk: vk.to_string().repeat(64),
            state: Some(state),
            tense: UnitTenseKind::Current,
        }
    }

    /// 自由記述の属性の `world` の単位の参照。
    fn free_key(aspect: &str, vk: char) -> UnitRef {
        UnitRef {
            aspect: UnitAspect::Free(aspect.into()),
            ..ukey("unused", vk, UnitStatus::Live)
        }
    }

    /// 出来事 (`episode`) の単位の参照 (状態を持たない)。
    fn episode_key(aspect: &str, vk: char) -> UnitRef {
        UnitRef {
            layer: UnitLayer::Episode,
            aspect: UnitAspect::Free(aspect.into()),
            state: None,
            ..ukey("unused", vk, UnitStatus::Live)
        }
    }

    fn fgroup(attribute: &str) -> UnitGroupKey {
        UnitGroupKey {
            subject: UnitSubject::User,
            attribute: attribute.into(),
        }
    }

    fn value_row(key: UnitRef, value: &str, private: Option<PrivateInfo>) -> UnitRow {
        UnitRow::Value {
            key,
            value: value.into(),
            when: None,
            private,
            pinned: false,
        }
    }

    fn group(attribute: &str, multi: bool, rows: Vec<UnitRow>, history: usize) -> UnitGroup {
        UnitGroup {
            layer: UnitLayer::World,
            entity: UnitSubject::User,
            aspect: UnitAspect::Dict(attribute.into()),
            multi,
            rows,
            history,
            private_history: Vec::new(),
        }
    }

    fn free_group(aspect: &str, value: &str, vk: char) -> UnitGroup {
        UnitGroup {
            aspect: UnitAspect::Free(aspect.into()),
            ..group(
                "unused",
                false,
                vec![value_row(free_key(aspect, vk), value, None)],
                0,
            )
        }
    }

    fn dated(from: Option<&str>, to: Option<&str>, basis: UnitDateBasis) -> Option<UnitDate> {
        Some(UnitDate {
            from: from.map(String::from),
            to: to.map(String::from),
            basis,
        })
    }

    fn episode_row(aspect: &str, value: &str, vk: char, when: Option<UnitDate>) -> UnitRow {
        UnitRow::Value {
            key: episode_key(aspect, vk),
            value: value.into(),
            when,
            private: None,
            pinned: false,
        }
    }

    /// 出来事の組 (2026-10-01〜03 の旅行。日付は相対の日付から解いたもの)。
    fn episode_group(aspect: &str, value: &str, vk: char) -> UnitGroup {
        UnitGroup {
            layer: UnitLayer::Episode,
            aspect: UnitAspect::Free(aspect.into()),
            ..group(
                "unused",
                false,
                vec![episode_row(
                    aspect,
                    value,
                    vk,
                    dated(
                        Some("2026-10-01"),
                        Some("2026-10-03"),
                        UnitDateBasis::Relative,
                    ),
                )],
                0,
            )
        }
    }

    /// 住んでいる所 (今の値と矛盾の値)、食べないもの (private の 2 行が同じ指示を共有)、ペット (今の値なし)、
    /// 趣味 (指示だけが残る)、通っているジム (自由記述の属性)、旅行 (出来事)。
    fn sample_list() -> UnitList {
        let shared = PrivateInfo {
            causes: vec![PrivateCause::Chosen {
                scope: PrivateScope::Successors,
            }],
            directives: vec![id(50)],
        };
        let successor = PrivateInfo {
            causes: vec![PrivateCause::Successor],
            directives: vec![id(50)],
        };
        let mut list = UnitList {
            groups: vec![
                group(
                    "residence",
                    false,
                    vec![
                        value_row(ukey("residence", 'a', UnitStatus::Live), "大阪", None),
                        value_row(ukey("residence", 'b', UnitStatus::Contested), "東京", None),
                    ],
                    1,
                ),
                group(
                    "dietary",
                    true,
                    vec![
                        value_row(ukey("dietary", 'c', UnitStatus::Live), "えび", Some(shared)),
                        value_row(
                            ukey("dietary", 'd', UnitStatus::Live),
                            "かに",
                            Some(successor),
                        ),
                    ],
                    0,
                ),
                group(
                    "pet",
                    false,
                    vec![UnitRow::Vacant {
                        group: fgroup("pet"),
                    }],
                    2,
                ),
                group(
                    "hobby",
                    true,
                    vec![UnitRow::RuleOnly {
                        group: fgroup("hobby"),
                        directives: vec![id(60)],
                    }],
                    0,
                ),
                free_group("通っているジム", "駅前のジム", 'g'),
                episode_group("旅行", "京都", 't'),
            ],
            notes: Vec::new(),
            pending_segments: 0,
            old_root: OldRootState::NotImported,
            unmatched_imported_privates: 0,
            outline: None,
        };
        // 同じ指示で private の履歴の値。
        list.groups[1].private_history = vec![PrivateHistoryValue {
            value: "たこ".into(),
            directives: vec![id(50)],
        }];
        list
    }

    const OLD_ROOT: &str = "D:/evorag-data-v0.4-20261101";

    fn old_root(status: OldRootStatus) -> OldRootNotice {
        OldRootNotice {
            path: OLD_ROOT.into(),
            excluded_turns: 2,
            status,
            unreadable_backups: Vec::new(),
            reasons: Vec::new(),
            seen: Some(evorag_types::api::OldRootHash::new("seen".into())),
            backup_dir: None,
            outside_backups: Vec::new(),
            inside: evorag_types::api::OldRootInside::default(),
        }
    }

    fn panel(a: &App) -> String {
        match &a.mode {
            Mode::Panel { body, .. } => body.clone(),
            other => panic!("not a panel: {other:?}"),
        }
    }

    fn run(a: &mut App, line: &str) -> Vec<Action> {
        a.mode = Mode::Chat;
        type_text(a, line);
        a.on_key(Key::Enter { newline: false })
    }

    /// `/memory` は、セッションが無くても単位の一覧を照会し、一覧を通知の欄ではなく窓に出す。番号は値の行のほか、
    /// 今の値が消えた属性と指示だけが残る属性にも振り、印と理由を付ける。自由記述の属性は名前のまま、出来事は
    /// 見出しの下に日付を付けて並べる。前に見てから変わった行に印を付ける。
    ///
    /// verifies: AC-FR-310-2, AC-FR-310-3 (`/memory` が単位の一覧と番号を示す)
    #[test]
    fn the_fact_list_opens_in_a_panel_with_numbers_and_marks() {
        let mut a = app();
        assert_eq!(
            run(&mut a, "/memory"),
            vec![Action::Command(Command::ShowUnits)],
            "no session: only the units"
        );
        let notices = a.notices.len();
        a.on_event(Event::UnitsInfo {
            list: sample_list(),
        });
        assert_eq!(a.notices.len(), notices, "not in the notices");
        let body = panel(&a);
        for want in [
            "F1 あなた・住んでいる所: 大阪 (履歴 1 件)",
            "F2 あなた・住んでいる所: 東京 [矛盾]",
            "F3 あなた・食べないもの: えび [private: 選んだ値 (後の値にも効く)]",
            "F4 あなた・食べないもの: かに [private: 指示の後に言われた値]",
            "F5 あなた・ペット: (今の値なし。履歴 2 件",
            "F6 あなた・趣味: (値なし。",
            "F7 あなた・通っているジム: 駅前のジム\n",
            "出来事 (日付の新しい順):\n  F8 2026-10-01〜2026-10-03 (相対の日付から) あなた・旅行: 京都",
        ] {
            assert!(body.contains(want), "{want}\n{body}");
        }
        assert!(
            !body.contains("前に見てから"),
            "the first list has no marks"
        );
        // 窓はスクロールでき、Esc で閉じる。
        a.on_key(Key::Down);
        assert!(matches!(a.mode, Mode::Panel { scroll: 1, .. }));
        a.on_key(Key::Esc);
        assert_eq!(a.mode, Mode::Chat);

        // セッションがあれば、想起の答えと一緒に 1 つの窓に出す。前の一覧から変わった行に印を付ける。
        a.session = Some(session());
        assert_eq!(
            run(&mut a, "/memory"),
            vec![
                Action::Command(Command::Memory),
                Action::Command(Command::ShowUnits)
            ]
        );
        a.on_event(Event::MemoryInfo {
            report: evorag_types::api::MemoryReport {
                answer: None,
                items: Vec::new(),
                degraded: Vec::new(),
                recall: RecallState::Simple,
                sources: Vec::new(),
            },
        });
        let mut next = sample_list();
        next.groups[0].rows[0] = value_row(ukey("residence", 'e', UnitStatus::Live), "京都", None);
        a.on_event(Event::UnitsInfo { list: next });
        let body = panel(&a);
        assert!(
            body.starts_with("このセッションには、まだ応答がありません。"),
            "{body}"
        );
        assert!(
            body.contains("F1 あなた・住んでいる所: 京都 (履歴 1 件) ← 前に見てから変わりました"),
            "{body}"
        );
        assert!(
            body.contains("F2 あなた・住んでいる所: 東京 [矛盾]\n"),
            "{body}"
        );
    }

    /// 一覧の注記: 導き直している途中 (行や private の印が変わりうる)、止めている理由、残りの区切りの数、残っている
    /// 古い根。出来事の日付は決め方の印を添え、分からなければそう示す。自由記述の属性の終えた値には印を付ける。
    ///
    /// verifies: 07 §3 (`/memory` の v0.5 の単位の一覧)
    #[test]
    fn unit_notes_dates_and_ended_free_values_are_shown() {
        let mut a = app();
        let mut list = sample_list();
        list.notes = vec![UnitsNote::Deriving, UnitsNote::SleepTimeOff];
        list.pending_segments = 3;
        list.old_root = OldRootState::Kept(old_root(OldRootStatus::Disposable));
        list.groups[4].rows[0] = value_row(
            UnitRef {
                state: Some(UnitStatus::Superseded),
                ..free_key("通っているジム", 'g')
            },
            "駅前のジム",
            None,
        );
        list.groups[5].rows.extend([
            episode_row(
                "旅行",
                "奈良",
                'u',
                dated(Some("2026-09-20"), None, UnitDateBasis::NoOffset),
            ),
            episode_row(
                "旅行",
                "神戸",
                'v',
                dated(
                    Some("2026-09-01"),
                    Some("2026-09-01"),
                    UnitDateBasis::Utterance,
                ),
            ),
            episode_row(
                "旅行",
                "姫路",
                'w',
                dated(None, Some("2026-08-31"), UnitDateBasis::Stated),
            ),
            episode_row("旅行", "宇治", 'x', None),
        ]);
        a.on_event(Event::UnitsInfo { list });
        let body = panel(&a);
        for want in [
            "導き直している途中です。行や private の印が変わることがあります。",
            "memory.sleep_time = false",
            "まだ整理していない会話の区切りが 3 個あります",
            &format!("取り込む前の古いデータ根 ({OLD_ROOT}) が残っています"),
            "F7 あなた・通っているジム: 駅前のジム [今の値ではない]",
            "F9 2026-09-20 (日付が 1 日ずれうる) あなた・旅行: 奈良",
            "F10 2026-09-01 (話した日) あなた・旅行: 神戸",
            "F11 〜2026-08-31 あなた・旅行: 姫路",
            "F12 (日付なし) あなた・旅行: 宇治",
        ] {
            assert!(body.contains(want), "{want}\n{body}");
        }
        // 出来事の見出しは 1 つだけ。
        assert_eq!(body.matches("出来事 (日付の新しい順)").count(), 1, "{body}");
    }

    /// 一覧の頭の、どの単位にも当たらなかった取り込みの private の数 (1 件以上のときだけ) と、`/private` で private に
    /// し直す案内。英語のデータ根でも同じ形で示す。
    ///
    /// verifies: 07 §3 (`/memory` の単位の一覧の頭), 04 §7.5 (取り込んだ指示の位置: `/memory` で示す)
    #[test]
    fn unmatched_imported_privates_are_noted_on_the_unit_list() {
        for (lang, want, marker) in [
            (
                "ja",
                "v0.4 から取り込んだ private の指示のうち 2 件が、どの単位にも当たっていません。その値が一覧にあれば、/private で private にし直してください。",
                "どの単位にも当たっていません",
            ),
            (
                "en",
                "2 private directive(s) imported from v0.4 match no unit. If those values are in the list, mark them private again with /private.",
                "match no unit",
            ),
        ] {
            let a = App::new(Catalog::load(lang), Status::default());
            let mut list = sample_list();
            assert!(!a.units_text(&list, None).contains(marker), "{lang}");
            list.unmatched_imported_privates = 2;
            let text = a.units_text(&list, None);
            assert!(text.contains(want), "{lang}: {text}");
        }
    }

    // v0.6 の予定・最近の話題・目次と、話題の群・時系列の窓 (07 §3)。

    use evorag_types::api::{
        MemoryOutline, OutlineTopics, Timeline, TimelineScope, TopicEntry, TopicView, UnitLine,
    };

    /// 予定の単位 (自由記述の属性の `world` の単位で、時制が予定。2026-12-20)。
    fn plan_key() -> UnitRef {
        UnitRef {
            tense: UnitTenseKind::Planned,
            ..free_key("行く予定", 'p')
        }
    }

    fn plan_group() -> UnitGroup {
        UnitGroup {
            aspect: UnitAspect::Free("行く予定".into()),
            ..group(
                "unused",
                false,
                vec![UnitRow::Value {
                    key: plan_key(),
                    value: "汐見坂の花火大会".into(),
                    when: dated(Some("2026-12-20"), None, UnitDateBasis::Stated),
                    private: None,
                    pinned: false,
                }],
                0,
            )
        }
    }

    fn topic(
        n: u8,
        title: Option<&str>,
        core: bool,
        from: Option<&str>,
        to: Option<&str>,
    ) -> TopicEntry {
        TopicEntry {
            id: id(100 + n),
            title: title.map(String::from),
            core: core.then(|| (UnitSubject::User, UnitAspect::Dict("residence".into()))),
            from: from.map(String::from),
            to: to.map(String::from),
            units: usize::from(n) + 1,
            sessions: usize::from(n),
        }
    }

    /// `sample_list` に予定の組 (F8) を足し、予定 (一覧に無い単位を 1 つ混ぜる)・最近の話題・目次を付けた一覧。
    /// 出来事は F9 になる。
    fn outline_list() -> UnitList {
        let mut list = sample_list();
        list.groups.insert(5, plan_group());
        list.outline = Some(MemoryOutline {
            schedule: vec![plan_key(), free_key("一覧に無い", 'z')],
            schedule_more: 2,
            topics: OutlineTopics::Listed {
                topics: vec![
                    topic(
                        1,
                        Some("汐見坂の引っ越し"),
                        true,
                        Some("2026-11-01"),
                        Some("2026-11-20"),
                    ),
                    topic(2, None, true, Some("2026-10-01"), Some("2026-10-01")),
                    topic(3, None, false, None, None),
                ],
                recent: vec![0],
            },
        });
        list
    }

    fn line(key: UnitRef, value: &str, when: Option<UnitDate>) -> UnitLine {
        UnitLine {
            key,
            value: value.into(),
            when,
            private: false,
            pinned: false,
            ended_at: None,
            sessions: Vec::new(),
        }
    }

    /// v0.6 の根の `/memory` の窓は、頭の知らせ → 予定 → 最近の話題 → 目次 → 単位の一覧の順。予定の行は単位の
    /// 一覧と同じ `F` の番号で、日付と印を付ける (一覧に無い単位は出さない)。示さなかった予定は件数だけ。目次は
    /// `T` の番号・見出し (無ければ「(見出しなし)」と核の entity・属性)・期間・単位の数・セッションの数。
    /// v0.6 より前の根 (`outline` が無い) では、どれも出さない。
    ///
    /// verifies: 07 §3 (`/memory` の「目次と予定と最近の話題」: 節の順、予定と単位の一覧の `F` の番号の共有、目次)
    #[test]
    fn the_memory_window_shows_schedule_recent_topics_and_contents() {
        let mut a = app();
        let mut list = outline_list();
        list.notes = vec![UnitsNote::Deriving];
        a.on_event(Event::UnitsInfo { list });
        let body = panel(&a);
        let at = |want: &str| {
            body.find(want)
                .unwrap_or_else(|| panic!("{want} is missing\n{body}"))
        };
        let order = [
            at("導き直している途中です"),
            at("予定:"),
            at("最近の話題:"),
            at("目次 (話題の群。"),
            at("事実と出来事の一覧"),
            at("  F1 あなた・住んでいる所: 大阪"),
        ];
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{body}");
        for want in [
            "予定:\n  F8 2026-12-20 あなた・行く予定: 汐見坂の花火大会 [予定]\n  ほかに予定が 2 件あります",
            "  F8 あなた・行く予定: 汐見坂の花火大会 [予定]\n",
            "  F9 2026-10-01〜2026-10-03 (相対の日付から) あなた・旅行: 京都",
            "最近の話題:\n  T1 汐見坂の引っ越し (2026-11-01〜2026-11-20)\n",
            "  T1 汐見坂の引っ越し (2026-11-01〜2026-11-20、単位 2 件、セッション 1 件)",
            "  T2 (見出しなし) あなた・住んでいる所 (2026-10-01、単位 3 件、セッション 2 件)",
            "  T3 (見出しなし) ((日付なし)、単位 4 件、セッション 3 件)",
        ] {
            assert!(body.contains(want), "{want}\n{body}");
        }
        assert!(!body.contains("一覧に無い"), "{body}");
        // 予定の節の番号は単位の一覧の番号と同じ単位を指す。
        run(&mut a, "/private F8");
        assert!(
            matches!(&a.mode, Mode::ConfirmPrivate { target, .. } if *target == plan_key()),
            "{:?}",
            a.mode
        );
        // v0.6 より前の根の一覧には、どの節も出さない。
        let old = a.units_text(&sample_list(), None);
        for absent in ["予定:", "最近の話題:", "目次"] {
            assert!(!old.contains(absent), "{absent}\n{old}");
        }
        assert!(old.starts_with("事実と出来事の一覧"), "{old}");
    }

    /// `memory.organize = false` では予定だけを出し、最近の話題と目次の代わりに 1 行で示す。`T` の番号は使えない
    /// (`/memory topic`・`/memory timeline <T番号>` は知らせて送らない)。時系列そのものは出せる。予定が無ければ
    /// 無いと示す。
    ///
    /// verifies: 07 §3 (`/memory` の `memory.organize = false`、`/memory timeline` の「絞りの `T` の番号だけ使えない」)
    #[test]
    fn organizing_off_shows_one_line_and_rejects_topic_numbers() {
        let mut a = app();
        let mut list = sample_list();
        list.outline = Some(MemoryOutline {
            schedule: Vec::new(),
            schedule_more: 0,
            topics: OutlineTopics::Off,
        });
        a.on_event(Event::UnitsInfo { list });
        let body = panel(&a);
        assert!(body.contains("予定:\n  予定はありません。"), "{body}");
        assert!(
            body.contains("記憶の整理を切っているので、最近の話題と目次は出しません (memory.organize = false)。"),
            "{body}"
        );
        assert!(
            !body.contains("最近の話題:") && !body.contains("目次 ("),
            "{body}"
        );
        for cmd in ["/memory topic T1", "/memory timeline T1"] {
            let before = a.notices.len();
            assert_eq!(run(&mut a, cmd), Vec::new(), "{cmd}");
            assert_eq!(a.notices.len(), before + 1, "{cmd}");
            assert!(
                a.notices.last().unwrap().contains("T の番号は使えません"),
                "{:?}",
                a.notices
            );
        }
        assert_eq!(
            run(&mut a, "/memory timeline"),
            vec![Action::Command(Command::ShowTimeline {
                scope: TimelineScope::All
            })]
        );
    }

    /// `T` の番号は最後に表示した目次に結び付く。目次を出す前・目次に無い番号は知らせて送らない。`/memory timeline`
    /// の引数は、`T` の番号なら話題の群、ほかは entity の名前で絞る。
    ///
    /// verifies: 07 §3 (`/memory topic <T番号>`、`/memory timeline [<entity> | <T番号>]`、`T` の番号の結び付き)
    #[test]
    fn topic_numbers_follow_the_last_contents() {
        let mut a = app();
        assert_eq!(run(&mut a, "/memory topic T1"), Vec::new());
        assert!(
            a.notices
                .last()
                .unwrap()
                .contains("先に /memory を打ってください"),
            "{:?}",
            a.notices
        );
        a.on_event(Event::UnitsInfo {
            list: outline_list(),
        });
        assert_eq!(
            run(&mut a, "/memory topic t2"),
            vec![Action::Command(Command::ShowTopic { topic: id(102) })]
        );
        assert_eq!(run(&mut a, "/memory topic T4"), Vec::new());
        assert!(
            a.notices.last().unwrap().contains("番号「T4」は"),
            "{:?}",
            a.notices
        );
        assert_eq!(
            run(&mut a, "/memory timeline T3"),
            vec![Action::Command(Command::ShowTimeline {
                scope: TimelineScope::Topic(id(103))
            })]
        );
        assert_eq!(
            run(&mut a, "/memory timeline 汐見坂"),
            vec![Action::Command(Command::ShowTimeline {
                scope: TimelineScope::Entity("汐見坂".into())
            })]
        );
        // `/help` にも出す。
        let help = a.catalog.key(MessageKey::UiHelpBody);
        assert!(
            help.contains("/memory topic") && help.contains("/memory timeline"),
            "{help}"
        );
    }

    /// `/memory` の窓では、目次を ↑↓ で選び (選んだ行に印を付ける)、Enter で話題の群を開く。目次の無い窓の Enter は
    /// 今までどおり窓を閉じる。
    ///
    /// verifies: 07 §3 (話題の群を開く: 目次で ↑↓ と Enter)
    #[test]
    fn the_contents_are_picked_with_arrows_and_opened_with_enter() {
        let mut a = app();
        a.on_event(Event::UnitsInfo {
            list: outline_list(),
        });
        assert!(!panel(&a).contains('▶'));
        assert_eq!(a.on_key(Key::Down), Vec::new());
        assert!(panel(&a).contains("▶ T1"), "{}", panel(&a));
        assert_eq!(a.on_key(Key::Down), Vec::new());
        assert_eq!(a.on_key(Key::Down), Vec::new());
        assert_eq!(a.on_key(Key::Down), Vec::new());
        assert!(panel(&a).contains("▶ T3"), "{}", panel(&a));
        assert_eq!(a.on_key(Key::Up), Vec::new());
        assert!(panel(&a).contains("▶ T2"), "{}", panel(&a));
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![Action::Command(Command::ShowTopic { topic: id(102) })]
        );
        assert!(matches!(a.mode, Mode::Chat));

        // 目次の無い窓 (v0.6 より前の根) は、↑↓ で送り、Enter で閉じる。
        a.on_event(Event::UnitsInfo {
            list: sample_list(),
        });
        assert_eq!(a.on_key(Key::Down), Vec::new());
        assert!(!panel(&a).contains('▶'));
        assert_eq!(a.on_key(Key::Enter { newline: false }), Vec::new());
        assert!(matches!(a.mode, Mode::Chat));
    }

    /// 話題の群を開くと、代表の単位を先に、残りを日付の順に、単位の一覧と同じ `F` の番号で並べる。番号は答えに
    /// 添えた一覧に結び付け直し、`/private` などに使える。一覧に行の無い単位 (置き換わった辞書の属性の値) には
    /// 番号を振らない。群が無くなっていれば知らせ、番号は変えない。
    ///
    /// verifies: 07 §3 (`/memory` の「話題の群を開く」、`/memory topic <T番号>`)
    #[test]
    fn an_opened_topic_lists_picks_then_the_rest_with_list_numbers() {
        let mut a = app();
        a.on_event(Event::UnitsInfo {
            list: outline_list(),
        });
        // 群が無くなった: 知らせだけで、番号は前の一覧のまま。
        a.on_event(Event::TopicInfo {
            topic: None,
            list: Some(sample_list()),
        });
        assert!(
            a.notices
                .last()
                .unwrap()
                .contains("その話題の群は、作り直しで無くなりました"),
            "{:?}",
            a.notices
        );
        assert_eq!(a.units.list, Some(outline_list()));
        // 新しい一覧では予定の組が先頭 (F1) に来る。
        let mut fresh = outline_list();
        let plan = fresh.groups.remove(5);
        fresh.groups.insert(0, plan);
        let mut picked = line(
            plan_key(),
            "汐見坂の花火大会",
            dated(Some("2026-12-20"), None, UnitDateBasis::Stated),
        );
        picked.sessions = vec!["花火の相談".into(), "週末の予定".into()];
        picked.pinned = true;
        let mut old = line(
            UnitRef {
                state: Some(UnitStatus::Superseded),
                ..ukey("residence", 'q', UnitStatus::Live)
            },
            "鳴瀬台",
            None,
        );
        old.ended_at = Some(Timestamp::from_millis(1_790_000_000_000));
        let trip = line(
            episode_key("旅行", 't'),
            "京都",
            dated(
                Some("2026-10-01"),
                Some("2026-10-03"),
                UnitDateBasis::Relative,
            ),
        );
        let entry = match &outline_list().outline.unwrap().topics {
            OutlineTopics::Listed { topics, .. } => topics[0].clone(),
            OutlineTopics::Off => unreachable!(),
        };
        a.on_event(Event::TopicInfo {
            topic: Some(TopicView {
                entry,
                picks: vec![picked],
                rest: vec![old, trip],
            }),
            list: Some(fresh.clone()),
        });
        let body = panel(&a);
        for want in [
            "話題 T1 汐見坂の引っ越し (2026-11-01〜2026-11-20、単位 2 件、セッション 1 件):\n代表の単位:\n  F1 2026-12-20 あなた・行く予定: 汐見坂の花火大会 [予定] [固定] 根拠: 花火の相談、週末の予定\nほかの単位 (日付の順):\n  (日付なし) あなた・住んでいる所: 鳴瀬台 [今の値ではない (",
            "  F9 2026-10-01〜2026-10-03 (相対の日付から) あなた・旅行: 京都\n",
        ] {
            assert!(body.contains(want), "{want}\n{body}");
        }
        assert_eq!(a.units.list, Some(fresh));
        run(&mut a, "/private F1");
        assert!(
            matches!(&a.mode, Mode::ConfirmPrivate { target, .. } if *target == plan_key()),
            "{:?}",
            a.mode
        );
    }

    /// 時系列は、見出し (打った絞り)、日付の古い順の行 (`F` の番号・日付と印・entity・属性・値・印・根拠の
    /// セッション)、上限を超えた数と日付の無い単位の数を示す。合う entity が 2 つ以上なら候補を示す。合う entity が
    /// 無い・群が無い・整理を切っている・単位を読めないときは知らせだけ。
    ///
    /// verifies: 07 §3 (`/memory timeline [<entity> | <T番号>]`)
    #[test]
    fn the_timeline_lists_dated_units_and_counts_the_rest() {
        let mut a = app();
        a.on_event(Event::UnitsInfo {
            list: outline_list(),
        });
        run(&mut a, "/memory timeline 汐見坂");
        let mut planned = line(
            plan_key(),
            "汐見坂の花火大会",
            dated(Some("2026-12-20"), None, UnitDateBasis::Stated),
        );
        planned.private = true;
        let trip = line(
            episode_key("旅行", 't'),
            "京都",
            dated(
                Some("2026-10-01"),
                Some("2026-10-03"),
                UnitDateBasis::Relative,
            ),
        );
        a.on_event(Event::TimelineInfo {
            timeline: Timeline::Rows {
                rows: vec![trip, planned],
                undated: 3,
                more: 1,
            },
            list: Some(outline_list()),
        });
        let body = panel(&a);
        let want = "汐見坂 の時系列 (日付の古い順):\n  F9 2026-10-01〜2026-10-03 (相対の日付から) あなた・旅行: 京都\n  F8 2026-12-20 あなた・行く予定: 汐見坂の花火大会 [予定] [private]\n  ほかに 1 件あります (多いので示しません)。\n  日付の無い単位が 3 件あります (時系列には並べません)。\n";
        assert!(body.contains(want), "{body}");
        // 話題の群で絞った見出しは、目次の番号と見出し。
        run(&mut a, "/memory timeline T1");
        a.on_event(Event::TimelineInfo {
            timeline: Timeline::Rows {
                rows: Vec::new(),
                undated: 0,
                more: 0,
            },
            list: Some(outline_list()),
        });
        let body = panel(&a);
        assert!(
            body.starts_with(
                "T1 汐見坂の引っ越し の時系列 (日付の古い順):\n  日付のある単位はありません。"
            ),
            "{body}"
        );
        // 候補。
        run(&mut a, "/memory timeline 鳴瀬");
        a.on_event(Event::TimelineInfo {
            timeline: Timeline::Candidates(vec![
                UnitSubject::Named("鳴瀬台".into()),
                UnitSubject::Named("鳴瀬川".into()),
            ]),
            list: None,
        });
        let body = panel(&a);
        assert!(
            body.contains("/memory timeline <名前> と打ち直してください:\n  鳴瀬台\n  鳴瀬川"),
            "{body}"
        );
        // 知らせだけの答え。
        for (timeline, want) in [
            (Timeline::NoEntity, "その名前の entity は"),
            (
                Timeline::NoTopic,
                "その話題の群は、作り直しで無くなりました",
            ),
            (Timeline::OrganizeOff, "T の番号は使えません"),
            (Timeline::Unavailable, "単位を読めないので"),
        ] {
            a.mode = Mode::Chat;
            a.on_event(Event::TimelineInfo {
                timeline,
                list: None,
            });
            assert_eq!(a.mode, Mode::Chat, "{want}");
            assert!(a.notices.last().unwrap().contains(want), "{:?}", a.notices);
        }
    }

    /// `/private F<n>` は確認の画面を出し、既定 (後継まで) のまま Enter で実行できる。↑↓ で「この値だけ」を選べる。
    /// 多値の属性では兄弟の値が対象にならないことを、`llm.allow_remote` の構成では外へ出うることを書く。
    ///
    /// verifies: AC-FR-308-1, AC-FR-310-3 (番号で `/private`)
    #[test]
    fn private_asks_with_the_scope_and_sends_the_row_reference() {
        let mut a = app();
        assert!(run(&mut a, "/private F1").is_empty());
        assert!(a.notices.last().unwrap().contains("/memory"), "list first");
        a.on_event(Event::UnitsInfo {
            list: sample_list(),
        });
        assert!(run(&mut a, "/private 1").is_empty());
        let Mode::ConfirmPrivate {
            label,
            scope,
            multi,
            ..
        } = &a.mode
        else {
            panic!("{:?}", a.mode)
        };
        assert_eq!(label, "あなた・住んでいる所: 大阪");
        assert_eq!(*scope, PrivateScope::Successors);
        assert!(!multi);
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![Action::Command(Command::SetUnitPrivate {
                target: ukey("residence", 'a', UnitStatus::Live),
                scope: PrivateScope::Successors,
            })]
        );
        assert_eq!(a.mode, Mode::Chat);

        // 「この値だけ」を選ぶ。Esc なら何も送らない。
        a.status.remote_llm = true;
        assert!(run(&mut a, "/private F2").is_empty());
        let text = match &a.mode {
            Mode::ConfirmPrivate {
                target,
                label,
                multi,
                scope,
            } => crate::render::private_confirm_text(
                &a,
                label,
                *multi,
                *scope,
                target.private_scopes(),
            ),
            other => panic!("{other:?}"),
        };
        assert!(text.contains("消しません"), "{text}");
        assert!(text.contains("これまでのやり取りには残ります"), "{text}");
        assert!(text.contains("送らなくなるだけ"), "{text}");
        assert!(text.contains("llm.allow_remote"), "{text}");
        assert!(text.contains("あとで入る値 (既定)"), "{text}");
        a.on_key(Key::Down);
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![Action::Command(Command::SetUnitPrivate {
                target: ukey("residence", 'b', UnitStatus::Contested),
                scope: PrivateScope::ValueOnly,
            })]
        );
        run(&mut a, "/private F3");
        assert_eq!(a.mode, Mode::Chat, "already private");
        assert!(a.notices.last().unwrap().contains("できません"));
        run(&mut a, "/private F5");
        assert_eq!(a.mode, Mode::Chat, "a vacant row has no value");
        run(&mut a, "/private F13");
        assert!(a.notices.last().unwrap().contains("F13"));
        // 多値の属性では、兄弟の値が対象にならないことを書く。
        a.units.list.as_mut().unwrap().groups[1].rows[0] =
            value_row(ukey("dietary", 'c', UnitStatus::Live), "えび", None);
        run(&mut a, "/private F3");
        let Mode::ConfirmPrivate {
            target,
            label,
            multi: true,
            scope,
        } = &a.mode
        else {
            panic!("{:?}", a.mode)
        };
        let text =
            crate::render::private_confirm_text(&a, label, true, *scope, target.private_scopes());
        assert!(text.contains("兄弟の値"), "{text}");
        assert!(a.on_key(Key::Esc).is_empty());
        assert_eq!(a.mode, Mode::Chat);
    }

    /// 自由記述の属性と出来事の単位は「この値だけ」しか選べない (「後継まで」は辞書の属性の `world` だけ、04 §7.5)。
    /// 確認の画面にも、選べる範囲だけを出す。
    ///
    /// verifies: 07 §3 (`/private` の v0.5 の単位への当て方)
    #[test]
    fn private_offers_only_the_scopes_of_the_unit() {
        let mut a = app();
        a.on_event(Event::UnitsInfo {
            list: sample_list(),
        });
        for (line, target) in [
            ("/private F7", free_key("通っているジム", 'g')),
            ("/private F8", episode_key("旅行", 't')),
        ] {
            assert!(run(&mut a, line).is_empty());
            let Mode::ConfirmPrivate {
                target: shown,
                label,
                multi,
                scope,
            } = &a.mode
            else {
                panic!("{line}: {:?}", a.mode)
            };
            assert_eq!(shown, &target);
            assert_eq!(*scope, PrivateScope::ValueOnly, "{line}");
            let text = crate::render::private_confirm_text(
                &a,
                label,
                *multi,
                *scope,
                shown.private_scopes(),
            );
            assert!(text.contains("この値だけ"), "{text}");
            assert!(!text.contains("あとで入る値"), "{text}");
            // ↑↓ でも「後継まで」にはならない。
            a.on_key(Key::Down);
            a.on_key(Key::Tab);
            assert_eq!(
                a.on_key(Key::Enter { newline: false }),
                vec![Action::Command(Command::SetUnitPrivate {
                    target,
                    scope: PrivateScope::ValueOnly,
                })],
                "{line}"
            );
        }
        // 出来事の確認の画面の行には、日付も示す (同じ値の出来事を見分ける)。
        run(&mut a, "/private F8");
        assert!(
            matches!(&a.mode, Mode::ConfirmPrivate { label, .. }
                if label == "あなた・旅行 [2026-10-01〜2026-10-03 (相対の日付から)]: 京都"),
            "{:?}",
            a.mode
        );
    }

    /// `/private off` は、同じ指示を共有するほかの行も外れることを確認の画面で示し、示した指示の集合を添えて送る。
    /// 指示だけが残る属性の行も解ける。private でない行には使えない (04 §7.5)。
    ///
    /// verifies: AC-FR-308-2
    #[test]
    fn private_off_lists_the_other_rows_sharing_a_directive() {
        let mut a = app();
        a.on_event(Event::UnitsInfo {
            list: sample_list(),
        });
        assert!(run(&mut a, "/private off F3").is_empty());
        let Mode::ConfirmPrivateOff {
            label,
            others,
            history,
            directives,
            ..
        } = &a.mode
        else {
            panic!("{:?}", a.mode)
        };
        assert_eq!(label, "あなた・食べないもの: えび");
        assert_eq!(others, &["F4 あなた・食べないもの: かに".to_owned()]);
        assert_eq!(directives, &[id(50)]);
        // 同じ指示で private の履歴の値も、件数と行を示す。
        assert_eq!(history, &["あなた・食べないもの: たこ".to_owned()]);
        let text = crate::render::private_off_text(&a, label, others, history);
        assert!(text.contains("履歴の値 1 件"), "{text}");
        assert!(text.contains("たこ"), "{text}");
        // 確認の画面の間に一覧が変わっても、送るのは画面に示した指示の集合 (違えばコアが断る)。
        let mut fresh = sample_list();
        if let UnitRow::Value {
            private: Some(p), ..
        } = &mut fresh.groups[1].rows[0]
        {
            p.directives.push(id(51));
        }
        a.on_event(Event::UnitsInfo { list: fresh });
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![Action::Command(Command::UnsetUnitPrivate {
                target: UnitRowRef::Value(ukey("dietary", 'c', UnitStatus::Live)),
                directives: vec![id(50)],
            })]
        );
        run(&mut a, "/private off F6");
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![Action::Command(Command::UnsetUnitPrivate {
                target: UnitRowRef::RuleOnly(fgroup("hobby")),
                directives: vec![id(60)],
            })]
        );
        assert!(run(&mut a, "/private off F1").is_empty());
        assert_eq!(a.mode, Mode::Chat);
        assert!(a.notices.last().unwrap().contains("できません"));
    }

    /// accept は矛盾の行にだけ。history は辞書の属性の `world` の行 (値の無い行を含む) にだけ当てられ、自由記述の
    /// 属性と出来事には当てられない。revert は履歴の番号 (H) を取る。
    ///
    /// verifies: AC-FR-310-3 (番号で `/memory accept`・`history`・`revert`)
    #[test]
    fn accept_history_and_revert_use_their_own_numbers() {
        let mut a = app();
        a.on_event(Event::UnitsInfo {
            list: sample_list(),
        });
        assert_eq!(
            run(&mut a, "/memory accept F2"),
            vec![Action::Command(Command::AcceptUnit {
                target: ukey("residence", 'b', UnitStatus::Contested),
            })]
        );
        assert!(run(&mut a, "/memory accept F1").is_empty(), "not contested");
        assert!(run(&mut a, "/memory accept F8").is_empty(), "an episode");
        assert!(run(&mut a, "/memory revert H1").is_empty());
        assert!(a.notices.last().unwrap().contains("/memory history"));
        for line in ["/memory history F7", "/memory history F8"] {
            assert!(run(&mut a, line).is_empty(), "{line}");
            assert!(a.notices.last().unwrap().contains("できません"), "{line}");
        }
        assert_eq!(
            run(&mut a, "/memory history F1"),
            vec![Action::Command(Command::ShowUnitHistory {
                group: fgroup("residence"),
            })]
        );
        assert_eq!(
            run(&mut a, "/memory history F5"),
            vec![Action::Command(Command::ShowUnitHistory {
                group: fgroup("pet"),
            })]
        );
        let old = ukey("pet", 'f', UnitStatus::Superseded);
        a.on_event(Event::UnitHistoryInfo {
            history: UnitHistory {
                group: fgroup("pet"),
                multi: false,
                items: vec![
                    UnitHistoryRow {
                        key: old.clone(),
                        value: "柴犬".into(),
                        superseded_at: Some(Timestamp::from_millis(0)),
                        private: false,
                    },
                    UnitHistoryRow {
                        key: ukey("pet", 'h', UnitStatus::Superseded),
                        value: "三毛猫".into(),
                        superseded_at: None,
                        private: true,
                    },
                ],
            },
        });
        let body = panel(&a);
        assert!(
            body.starts_with("あなた・ペット の置き換えの履歴"),
            "{body}"
        );
        assert!(body.contains("H1 柴犬 ("), "{body}");
        assert!(body.contains("H2 三毛猫 [private]\n"), "{body}");
        assert_eq!(
            run(&mut a, "/memory revert 1"),
            vec![Action::Command(Command::RevertUnit { target: old })]
        );
        assert!(run(&mut a, "/memory revert H3").is_empty());
        assert!(a.notices.last().unwrap().contains("H3"));
    }

    /// 指した行が変わっていたときは「一覧が更新されました」と出し、新しい一覧を出して番号をそれに結び付ける
    /// (04 §7.1)。操作が済んだときも、新しい一覧を出す。
    ///
    /// verifies: AC-FR-310-2, AC-FR-310-3 (一覧の後に対象が変わったら実行せずに知らせる)
    #[test]
    fn an_outdated_list_is_replaced_and_numbers_follow_the_new_one() {
        let mut a = app();
        a.on_event(Event::UnitsInfo {
            list: sample_list(),
        });
        let mut fresh = sample_list();
        fresh.groups.remove(0);
        a.on_event(Event::UnitOpRejected {
            error: evorag_types::Message::new(MessageKey::FactsOutdated),
            list: Some(fresh),
        });
        let body = panel(&a);
        assert!(body.starts_with("一覧が更新されました。"), "{body}");
        assert!(body.contains("F1 あなた・食べないもの: えび"), "{body}");
        // 番号は新しい一覧のもの。
        assert!(run(&mut a, "/private off F1").is_empty());
        assert!(matches!(
            &a.mode,
            Mode::ConfirmPrivateOff { label, .. } if label == "あなた・食べないもの: えび"
        ));
        a.mode = Mode::Chat;
        a.on_event(Event::UnitsUpdated {
            op: UnitOp::Accept,
            list: sample_list(),
            slow_next_turn: true,
        });
        let body = panel(&a);
        assert!(body.starts_with("その値を今の値にしました。"), "{body}");
        assert!(a.notices.join("\n").contains("少し長くかかります"));
        assert!(run(&mut a, "/memory accept F2").len() == 1);
    }

    /// 一覧の知らせが確認の画面の間に届いても、確認の画面を閉じない (番号の対応だけが新しくなる)。
    #[test]
    fn unit_events_do_not_replace_a_confirmation() {
        let mut a = app();
        a.on_event(Event::UnitsInfo {
            list: sample_list(),
        });
        run(&mut a, "/private F1");
        assert!(matches!(a.mode, Mode::ConfirmPrivate { .. }));
        let mut fresh = sample_list();
        fresh.groups.remove(0);
        a.on_event(Event::UnitsUpdated {
            op: UnitOp::PrivateOff,
            list: fresh.clone(),
            slow_next_turn: true,
        });
        assert!(
            matches!(a.mode, Mode::ConfirmPrivate { .. }),
            "{:?}",
            a.mode
        );
        assert_eq!(a.units.list.as_ref(), Some(&fresh), "the numbers follow");
        a.on_event(Event::UnitsInfo {
            list: sample_list(),
        });
        assert!(matches!(a.mode, Mode::ConfirmPrivate { .. }));
        // 開いていた窓は、新しい一覧に替える。
        a.mode = Mode::Chat;
        a.on_event(Event::UnitsInfo {
            list: sample_list(),
        });
        assert!(matches!(a.mode, Mode::Panel { .. }));
    }

    /// `/memory` で単位の一覧を出せなかったときも、想起の答えは出す。
    #[test]
    fn the_recall_part_of_memory_shows_when_the_units_fail() {
        let mut a = app();
        a.session = Some(session());
        run(&mut a, "/memory");
        a.on_event(Event::MemoryInfo {
            report: evorag_types::api::MemoryReport {
                answer: None,
                items: Vec::new(),
                degraded: Vec::new(),
                recall: RecallState::Simple,
                sources: Vec::new(),
            },
        });
        a.on_event(Event::UnitOpRejected {
            error: evorag_types::Message::new(MessageKey::FactsNotSaved).arg("detail", "x"),
            list: None,
        });
        assert!(panel(&a).contains("まだ応答がありません"), "{}", panel(&a));
        assert!(!a.units.awaiting);
    }

    /// 忘れた単位の一覧は値を出さず (自由記述の属性は名前も出さない)、`X` の番号で印を解ける (04 §7.5)。
    #[test]
    fn forgotten_units_are_listed_without_values_and_unblocked_by_number() {
        let mut a = app();
        assert!(run(&mut a, "/memory unblock X1").is_empty());
        assert!(a.notices.last().unwrap().contains("/memory forgotten"));
        assert_eq!(
            run(&mut a, "/memory forgotten"),
            vec![Action::Command(Command::ShowForgottenUnits)]
        );
        let target = ForgottenRef { directive: id(70) };
        let item = |target, entity, aspect| ForgottenUnit {
            target,
            entity,
            aspect,
            at: Timestamp::from_millis(0),
            redacted: false,
            sessions: vec!["旅行".into()],
            deleted_turns: 1,
        };
        a.on_event(Event::ForgottenUnitsInfo {
            items: vec![
                item(
                    target,
                    Some(UnitSubject::Named("妻".into())),
                    Some(ForgottenAspect::Dict("hobby".into())),
                ),
                item(
                    ForgottenRef { directive: id(71) },
                    Some(UnitSubject::User),
                    Some(ForgottenAspect::Free),
                ),
                item(ForgottenRef { directive: id(72) }, None, None),
            ],
        });
        let body = panel(&a);
        assert!(body.contains("X1 妻・趣味 ("), "{body}");
        assert!(
            body.contains("発話はそのまま) 根拠: 旅行、消したターン 1 件"),
            "{body}"
        );
        assert!(body.contains("X2 あなた・自由記述の属性 ("), "{body}");
        assert!(body.contains("X3 (名前の無い指示) ("), "{body}");
        assert_eq!(
            run(&mut a, "/memory unblock X1"),
            vec![Action::Command(Command::UnblockUnit { target })]
        );
        a.on_event(Event::UnitsUpdated {
            op: UnitOp::Unblock,
            list: sample_list(),
            slow_next_turn: false,
        });
        assert_eq!(a.mode, Mode::Chat, "no list for an unblock");
        assert!(a.units.forgotten.is_none(), "the X numbers are gone");
    }

    // 忘れる (`/forget`、04 §7.1〜§7.3、07 §3)。

    use evorag_types::api::{
        ForgetOptions, ForgetPlanHash, ForgetSample, TurnMark, TurnMarkKind, UnitForgetPreview,
        UnitForgetWarning, UnitLabel,
    };

    fn label(key: UnitRef, value: &str) -> UnitLabel {
        UnitLabel {
            key,
            value: value.into(),
        }
    }

    fn forget_preview(target: UnitRef, options: ForgetOptions, hash: &str) -> UnitForgetPreview {
        UnitForgetPreview {
            target: target.clone(),
            options,
            samples: vec![ForgetSample {
                turn: id(1),
                role: Role::User,
                before: "私は大阪に住んでいます".into(),
                after: if options.redact {
                    "私は[伏せ字]に住んでいます".into()
                } else {
                    "私は[非表示]に住んでいます".into()
                },
                other: false,
            }],
            forgotten: vec![label(target, "大阪")],
            history_values: 1,
            affected: vec![label(ukey("dietary", 'd', UnitStatus::Live), "かに")],
            rising: Vec::new(),
            others: evorag_types::api::ForgetOthers::default(),
            unredacted_sources: Vec::new(),
            skipped_unreadable: 1,
            old_root: None,
            plan: Ok(ForgetPlanHash::new(hash.into())),
        }
    }

    fn confirm(a: &App) -> &crate::forget::ForgetConfirm {
        match &a.mode {
            Mode::ConfirmForget(f) => f,
            other => panic!("not the forget confirmation: {other:?}"),
        }
    }

    /// `/forget F<n>` は確認の画面を開いて見本を求め、届くまでは「数えています」と出す。選択は畳んで置き、変える
    /// たびに見本を求め直す (古い選択の見本は使わない)。既定のまま Enter で、見本の計画のハッシュを添えて実行する。
    /// 見本が古くなっていたら新しい見本に置き換え、もう一度 Enter を待つ。忘れた後は新しい一覧に番号を結び付け
    /// 直し、`broken/` にファイルがあれば消すかを尋ねる。
    ///
    /// verifies: AC-FR-310-3 (番号で `/forget`), 04 §7.1 (確認の画面、見本と計画)、07 §3 (`/forget`)
    /// verifies: AC-NFR-506-3 (確認の約束しない範囲に、llama-server のキャッシュが再起動まで残りうることを書く)
    /// verifies: 04 §7.1 (v0.6 は `others` の選択を出す。既定は伏せない)
    #[test]
    fn forget_confirms_with_a_preview_and_sends_the_plan_hash() {
        let mut a = app();
        assert!(run(&mut a, "/forget F1").is_empty());
        assert!(a.notices.last().unwrap().contains("/memory"), "list first");
        a.on_event(Event::UnitsInfo {
            list: sample_list(),
        });
        let target = ukey("residence", 'a', UnitStatus::Live);
        let defaults = ForgetOptions::default();
        assert_eq!(
            run(&mut a, "/forget 1"),
            vec![Action::Command(Command::PreviewUnitForget {
                target: target.clone(),
                options: defaults,
            })]
        );
        let text = a.forget_text(confirm(&a));
        assert!(text.contains("あなた・住んでいる所: 大阪"), "{text}");
        assert!(text.contains("数えています"), "{text}");
        assert!(
            text.contains("Tab で開く"),
            "the choices are folded: {text}"
        );
        assert!(a.on_key(Key::Enter { newline: false }).is_empty());
        assert!(a.notices.last().unwrap().contains("数えています"));

        a.on_event(Event::UnitForgetPreviewInfo {
            preview: forget_preview(target.clone(), defaults, "h1"),
        });
        let text = a.forget_text(confirm(&a));
        assert!(
            text.contains("前 (あなた): 私は大阪に住んでいます"),
            "{text}"
        );
        assert!(text.contains("後: 私は[伏せ字]に住んでいます"), "{text}");
        assert!(
            text.contains("まとめて忘れられる履歴の値: 1 件")
                && text.contains("読めずに飛ばしたターン: 1 件"),
            "{text}"
        );
        assert!(!text.contains("一緒に忘れる値"), "only one unit: {text}");
        assert!(text.contains("一緒に消えるほかの行"), "{text}");
        assert!(text.contains("F4 あなた・食べないもの: かに"), "{text}");
        assert!(text.contains("? で開く"), "the promise is folded: {text}");
        a.on_key(Key::Char('?'));
        let text = a.forget_text(confirm(&a));
        assert!(text.contains("約束しない範囲"), "{text}");
        assert!(
            text.contains(
                "主記憶のプロンプトのキャッシュ (llama-server を再起動するまで残りえます)"
            ),
            "{text}"
        );

        // 選択を開き、「伏せ字にする」を外すと、見本を求め直す。古い選択の見本は使わない。
        a.on_key(Key::Tab);
        // 「ほかのターンの値も伏せる」は v0.6 から選択に出す (既定は外れている、04 §7.1)。
        let text = a.forget_text(confirm(&a));
        assert!(text.contains("伏せ字にする"), "{text}");
        assert!(text.contains("[ ] ほかのターンの値も伏せる"), "{text}");
        let kept = ForgetOptions {
            redact: false,
            ..defaults
        };
        assert_eq!(
            a.on_key(Key::Char(' ')),
            vec![Action::Command(Command::PreviewUnitForget {
                target: target.clone(),
                options: kept,
            })]
        );
        assert!(confirm(&a).preview.is_none());
        a.on_event(Event::UnitForgetPreviewInfo {
            preview: forget_preview(target.clone(), defaults, "h1"),
        });
        assert!(confirm(&a).preview.is_none(), "a stale preview is ignored");
        let mut p = forget_preview(target.clone(), kept, "h2");
        p.forgotten.push(label(
            ukey("residence", 'z', UnitStatus::Superseded),
            "大阪府",
        ));
        a.on_event(Event::UnitForgetPreviewInfo { preview: p });
        let text = a.forget_text(confirm(&a));
        assert!(text.contains("[ ] 出典の発話を伏せ字にする"), "{text}");
        assert!(text.contains("そのまま残ります"), "{text}");
        assert!(
            text.contains("一緒に忘れる値 (2 件):\n  F1 あなた・住んでいる所: 大阪\n  あなた・住んでいる所: 大阪府"),
            "{text}"
        );
        // 戻して既定のまま実行する。
        a.on_key(Key::Char(' '));
        a.on_event(Event::UnitForgetPreviewInfo {
            preview: forget_preview(target.clone(), defaults, "h1"),
        });
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![Action::Command(Command::ForgetUnit {
                target: target.clone(),
                options: defaults,
                plan: ForgetPlanHash::new("h1".into()),
            })]
        );
        assert!(confirm(&a).sending);
        assert!(
            a.on_key(Key::Enter { newline: false }).is_empty(),
            "sent once"
        );
        // 結果を待つ間は、発話を送らずに入力欄に残す。
        a.mode = Mode::Chat;
        type_text(&mut a, "次の話");
        assert!(a.on_key(Key::Enter { newline: false }).is_empty());
        assert_eq!(a.input.text(), "次の話");
        assert!(a.notices.last().unwrap().contains("忘れています"));
        a.input.take();
        a.mode = Mode::ConfirmForget(Box::new(crate::forget::ForgetConfirm {
            sending: true,
            preview: Some(forget_preview(target.clone(), defaults, "h1")),
            ..crate::forget::ForgetConfirm::new(target.clone(), "あなた・住んでいる所: 大阪".into())
        }));

        // 見本が古くなっていた: 新しい見本に置き換えて、もう一度 Enter を待つ。
        a.on_event(Event::UnitForgetRejected {
            error: evorag_types::Message::new(MessageKey::ForgetOutdated),
            preview: Some(Box::new(forget_preview(target.clone(), defaults, "h3"))),
            list: None,
        });
        assert!(!confirm(&a).sending);
        assert!(a.notices.last().unwrap().contains("新しい見本"));
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![Action::Command(Command::ForgetUnit {
                target,
                options: defaults,
                plan: ForgetPlanHash::new("h3".into()),
            })]
        );

        // 忘れた: 新しい一覧に番号を結び付け直し、broken/ のファイルを消すかを尋ねる。
        let mut after = sample_list();
        after.groups[0].rows.remove(0);
        a.units.history = Some(UnitHistory {
            group: fgroup("residence"),
            multi: false,
            items: Vec::new(),
        });
        a.on_event(Event::UnitForgotten {
            list: Some(after.clone()),
            redacted: 1,
            journal_pending: true,
            broken: 2,
            slow_next_turn: true,
        });
        assert_eq!(a.mode, Mode::ConfirmBroken { n: 2 });
        assert_eq!(a.units.list, Some(after));
        assert!(a.units.history.is_none());
        assert!(a.notices.iter().any(|n| n.contains("忘れました")));
        assert!(a.notices.iter().any(|n| n.contains("ジャーナル")));
        assert!(a.notices.iter().any(|n| n.contains("少し長く")));
        // 問いは y か n (Esc) だけを受ける。
        assert!(a.on_key(Key::Char('x')).is_empty());
        assert!(a.on_key(Key::Enter { newline: false }).is_empty());
        assert_eq!(a.mode, Mode::ConfirmBroken { n: 2 });
        assert_eq!(
            a.on_key(Key::Char('y')),
            vec![Action::Command(Command::DiscardBroken)]
        );
        assert_eq!(a.mode, Mode::Chat);
        // 送れるようになった。
        type_text(&mut a, "次の話");
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![
                Action::Command(Command::NewSession {
                    title: a.catalog.key(MessageKey::UiDefaultSessionTitle)
                }),
                Action::Command(Command::Send {
                    text: "次の話".into(),
                    long_inputs: Vec::new(),
                })
            ]
        );
    }

    /// 実行の後に Esc で確認の画面を閉じたら、忘れるは続いていると知らせる。画面の外で済んだら、ほかの画面を問い
    /// で上書きせず、`broken/` は次に単位の一覧を開いたときに尋ねる。一覧を読み直せなければ、前の番号を使えなく
    /// する。
    ///
    /// verifies: 04 §7.2 (`broken/` の行)、07 §3 (`/forget`)
    #[test]
    fn a_forget_finished_outside_the_confirmation_asks_about_broken_later() {
        let mut a = app();
        a.on_event(Event::UnitsInfo {
            list: sample_list(),
        });
        let target = ukey("residence", 'a', UnitStatus::Live);
        run(&mut a, "/forget F1");
        a.on_event(Event::UnitForgetPreviewInfo {
            preview: forget_preview(target, ForgetOptions::default(), "h"),
        });
        assert_eq!(a.on_key(Key::Enter { newline: false }).len(), 1);
        assert!(a.on_key(Key::Esc).is_empty());
        assert_eq!(a.mode, Mode::Chat);
        assert!(a.notices.last().unwrap().contains("続けています"));
        a.mode = Mode::Help;
        a.on_event(Event::UnitForgotten {
            list: None,
            redacted: 1,
            journal_pending: false,
            broken: 1,
            slow_next_turn: true,
        });
        assert_eq!(a.mode, Mode::Help, "another screen is not replaced");
        assert!(a.units.list.is_none(), "old numbers are dropped");
        assert!(a.notices.iter().any(|n| n.contains("読み直せなかった")));
        assert!(a.notices.last().unwrap().contains("次に /memory"));
        a.mode = Mode::Chat;
        a.on_event(Event::UnitsInfo {
            list: sample_list(),
        });
        assert_eq!(a.mode, Mode::ConfirmBroken { n: 1 });
        assert!(a.on_key(Key::Esc).is_empty());
        assert_eq!(a.mode, Mode::Chat);
    }

    /// 伏せ字にできない見本では実行せず、当たった理由を種類ごとに示して、事実だけを消す選択を勧める。値の行で
    /// ない行と生成中は断る。自由記述の属性と出来事の単位の行は忘れられる。
    ///
    /// verifies: 04 §7.1 (中止、受け付けないとき)
    #[test]
    fn forget_refuses_a_blocked_plan_other_rows_and_generation() {
        let mut a = app();
        a.on_event(Event::UnitsInfo {
            list: sample_list(),
        });
        let target = ukey("residence", 'b', UnitStatus::Contested);
        run(&mut a, "/forget F2");
        let mut p = forget_preview(target, ForgetOptions::default(), "h");
        p.plan = Err(vec![
            UnitForgetWarning::ValueMismatch(id(1)),
            UnitForgetWarning::ValueMismatch(id(2)),
            UnitForgetWarning::NoTrace(id(3)),
        ]);
        a.on_event(Event::UnitForgetPreviewInfo { preview: p });
        let text = a.forget_text(confirm(&a));
        assert!(text.contains("伏せ字にできません"), "{text}");
        assert_eq!(
            text.matches("記録した事実と合いません").count(),
            1,
            "{text}"
        );
        assert!(text.contains("値の跡が見つかりません"), "{text}");
        assert!(text.contains("事実だけを消せます"), "{text}");
        assert!(a.on_key(Key::Enter { newline: false }).is_empty());
        assert!(a.notices.last().unwrap().contains("伏せ字にできない"));
        assert!(a.on_key(Key::Esc).is_empty());
        assert_eq!(a.mode, Mode::Chat);

        run(&mut a, "/forget F5");
        assert_eq!(a.mode, Mode::Chat, "a vacant row has no value");
        assert!(a.notices.last().unwrap().contains("できません"));

        for (line, key) in [
            ("/forget F7", free_key("通っているジム", 'g')),
            ("/forget F8", episode_key("旅行", 't')),
        ] {
            assert_eq!(
                run(&mut a, line),
                vec![Action::Command(Command::PreviewUnitForget {
                    target: key,
                    options: ForgetOptions::default(),
                })],
                "{line}"
            );
        }

        a.streaming = Some(Streaming {
            reply_to: id(1),
            text: String::new(),
            thinking: false,
            thinking_since: None,
        });
        assert!(run(&mut a, "/forget F1").is_empty());
        assert_eq!(a.mode, Mode::Chat);
        assert!(a.notices.last().unwrap().contains("応答を生成している間"));
    }

    /// 取り込みの後に足した古い根 (`lines` は増えた行の数。`None` は連番が減って数えられない)。
    fn changed(lines: Option<u64>) -> OldRootStatus {
        uncountable(lines.map_or(OldRootLines::WentBack, OldRootLines::Count))
    }

    fn uncountable(lines: OldRootLines) -> OldRootStatus {
        OldRootStatus::Changed {
            added: evorag_types::api::OldRootAdded {
                lines,
                last_seq: 100,
                unfinished: false,
                only_here: 0,
            },
        }
    }

    fn dispose(missing_ok: bool) -> Vec<Action> {
        vec![Action::Command(Command::DisposeOldRoot {
            seen: evorag_types::api::OldRootHash::new("seen".into()),
            missing_ok,
            discard_added: None,
        })]
    }

    /// 端末が離した知らせを届けたとき。
    fn release(a: &mut App, key: Key) {
        assert!(a.on_key(Key::Released(Box::new(key))).is_empty());
    }

    /// 幅 `w`・高さ `h` の端末に描いた画面 (全角の 2 桁目の空白を除く)。
    fn drawn_at(a: &App, w: u16, h: u16) -> String {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use unicode_width::UnicodeWidthStr;
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| crate::render::draw(a, f)).unwrap();
        let buf = term.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..h {
            let mut x = 0;
            while x < w {
                let s = buf[(x, y)].symbol();
                out.push_str(s);
                x += u16::try_from(s.width().max(1)).unwrap();
            }
            out.push('\n');
        }
        out
    }

    /// 80×24 の端末で、長いパスと読めない退避があっても、打つ語を示す行・打つ欄・「Esc: やめる」が窓の下端に見える。
    /// 本文は矢印で終わりまで読み進められ、戻せる。`/forget` の古い根の問いも同じ。
    ///
    /// verifies: AC-FR-220-2 (画面の層: 打つ欄が見える), 07 §3 (窓の下端に固定)
    #[test]
    fn the_old_root_ask_keeps_the_typed_word_in_sight() {
        let mut kept = old_root(changed(Some(13)));
        kept.path = format!("C:/{}", "とても長いフォルダの名前/".repeat(20));
        kept.unreadable_backups = (0..5)
            .map(|i| format!("E:/{}/daily/2026110{i}", "backups".repeat(12)))
            .collect();
        let last = "要らなければ、中身を確かめてから手で消してください。";
        let check = |a: &mut App, label: &str| {
            strokes(a, "\n1");
            let squeeze = |s: String| s.replace(['\n', '│', ' '], "");
            for at_end in [false, true] {
                let screen = drawn_at(a, 80, 24);
                let text = squeeze(screen.clone());
                assert!(text.contains("13と打ってEnter"), "{label}\n{screen}");
                assert!(screen.contains("  > 1_"), "{label}\n{screen}");
                assert!(text.contains("Esc:やめる"), "{label}\n{screen}");
                assert!(text.contains("読み進める"), "{label}\n{screen}");
                assert_eq!(text.contains("取り込む前のデータ(C:/"), !at_end, "{screen}");
                if !at_end {
                    for _ in 0..500 {
                        a.on_key(Key::Down);
                    }
                }
            }
            squeeze(drawn_at(a, 80, 24))
        };
        let mut a = app();
        a.session = Some(session());
        run(&mut a, "/delete");
        a.on_event(Event::OldRootInfo {
            state: OldRootState::Kept(kept.clone()),
        });
        let end = check(&mut a, "/delete");
        assert!(end.contains(&last.replace(' ', "")), "{end}");
        // 終わりを越えて押しても、1 度で戻り始める。
        a.on_key(Key::Up);
        assert_ne!(squeeze_screen(&a), end);
        a.on_key(Key::Home);
        assert!(squeeze_screen(&a).contains("取り込む前のデータ(C:/"));

        let mut a = app();
        a.on_event(Event::UnitsInfo {
            list: sample_list(),
        });
        run(&mut a, "/forget F1");
        let mut p = forget_preview(
            ukey("residence", 'a', UnitStatus::Live),
            ForgetOptions::default(),
            "h1",
        );
        p.old_root = Some(kept);
        a.on_event(Event::UnitForgetPreviewInfo { preview: p });
        check(&mut a, "/forget");
    }

    /// 古い根にだけある会話: 足された行が無ければ「足された」とは言わずに件数を示し、その数を打たせる。両方あれば内訳を示し、
    /// 合わせた数を打たせる。`y` や行の数では送らない。
    ///
    /// verifies: AC-FR-220-2 (画面の層: 古い根にだけある会話), 03 §10.2 (古い根にだけある会話)
    #[test]
    fn the_conversation_that_is_only_in_the_old_root_is_shown_and_typed() {
        for (lines, word) in [(0, "20"), (13, "33")] {
            let OldRootStatus::Changed { mut added } = changed(Some(lines)) else {
                unreachable!()
            };
            added.only_here = 20;
            let status = OldRootStatus::Changed { added };
            let mut a = app();
            a.session = Some(session());
            run(&mut a, "/delete");
            a.on_event(Event::OldRootInfo {
                state: OldRootState::Kept(old_root(status)),
            });
            let body = drawn_at(&a, 200, 60).replace(['\n', '│', ' '], "");
            assert!(
                body.contains("古い根にだけある会話と操作の記録(セッション・ターンと、忘れる・privateなどの指示)が20件"),
                "{body}"
            );
            assert_eq!(body.contains("v0.4で足された記録"), lines > 0, "{body}");
            assert_eq!(body.contains("合わせた33"), lines > 0, "{body}");
            assert!(strokes(&mut a, "y").is_empty());
            release(&mut a, Key::Char('y'));
            let mut wrong = strokes(&mut a, "\n13\n");
            wrong.extend(strokes(&mut a, "\u{8}"));
            assert!(wrong.is_empty(), "{wrong:?}");
            let mut a = app();
            a.mode = Mode::ConfirmDeleteOldRoot(crate::old_root::OldRootAsk::new(old_root(status)));
            assert_eq!(strokes(&mut a, &format!("\n{word}\n")), discard(status));
        }
    }

    fn squeeze_screen(a: &App) -> String {
        drawn_at(a, 80, 24).replace(['\n', '│', ' '], "")
    }

    /// 離した知らせの無い端末 (Unix の多く) の押しっぱなし: 処分を送ったキーは、ほかのキーを押すまで、続けて開く確認
    /// では受けない。`/delete` の問いが開いた瞬間の Enter でも、何も消えない。
    ///
    /// verifies: AC-FR-220-2 (画面の層: 押しっぱなしで次の操作まで通らない), 07 §3 (処分を送ったキー)
    #[test]
    fn a_held_key_does_not_run_through_the_disposal_and_the_next_confirmation() {
        let done = || Event::OldRootDisposed {
            missing: false,
            backups: 0,
            unreadable: Vec::new(),
        };
        // /delete: 開いた瞬間の Enter では送らない。y の押しっぱなしは、削除の確認を通らない。
        let mut a = app();
        a.session = Some(session());
        run(&mut a, "/delete");
        a.on_event(Event::OldRootInfo {
            state: OldRootState::Kept(old_root(OldRootStatus::Disposable)),
        });
        assert!(strokes(&mut a, "\n\n\n").is_empty());
        assert_eq!(strokes(&mut a, "yyy"), dispose(false), "sent once");
        assert_eq!(strokes(&mut a, "yY"), []);
        a.on_event(done());
        assert_eq!(a.mode, Mode::ConfirmDelete);
        assert!(strokes(&mut a, "yyy").is_empty());
        assert!(a.notices.last().unwrap().contains("同じキーが続いた"));
        assert_eq!(a.mode, Mode::ConfirmDelete);
        // ほかのキーでは閉じずに、その後の y を受ける。
        assert!(a.on_key(Key::Down).is_empty());
        assert_eq!(a.mode, Mode::ConfirmDelete);
        assert_eq!(
            strokes(&mut a, "y"),
            vec![Action::Command(Command::DeleteSession)]
        );

        // /forget: 打った数を送った Enter の押しっぱなしは、忘れるを通らない。離せば受ける。
        let enter = Key::Enter { newline: false };
        let target = ukey("residence", 'a', UnitStatus::Live);
        for released in [false, true] {
            let mut a = app();
            a.on_event(Event::UnitsInfo {
                list: sample_list(),
            });
            run(&mut a, "/forget F1");
            let mut p = forget_preview(target.clone(), ForgetOptions::default(), "h1");
            p.old_root = Some(old_root(changed(Some(7))));
            a.on_event(Event::UnitForgetPreviewInfo { preview: p.clone() });
            assert_eq!(strokes(&mut a, "\n7\n\n"), discard(changed(Some(7))));
            // 処分している間は、語も受けない。
            assert!(strokes(&mut a, "\n\n").is_empty());
            a.on_event(done());
            p.old_root = None;
            a.on_event(Event::UnitForgetPreviewInfo { preview: p });
            assert!(strokes(&mut a, "\n\n\n").is_empty());
            if released {
                // 別のキーを離した知らせでは受けない。
                release(&mut a, Key::Char('7'));
                assert!(strokes(&mut a, "\n").is_empty());
                release(&mut a, enter.clone());
            } else {
                a.on_key(Key::Down);
            }
            assert!(
                matches!(
                    strokes(&mut a, "\n")[..],
                    [Action::Command(Command::ForgetUnit { .. })]
                ),
                "released: {released}"
            );
        }
    }

    /// 打つ欄は、全角の数字・英字を半角にそろえ、ほかの文字と貼り付けは受けない。1 回の読み取りで文字と一緒に届いた
    /// Enter (貼り付けの改行) では送らない。処分している間は入らない。
    ///
    /// verifies: AC-FR-220-2 (画面の層: 打つ欄), 03 §10.2 (足した古い根)
    #[test]
    fn the_typed_word_takes_full_width_letters_and_is_not_sent_by_a_paste() {
        let mut a = app();
        a.session = Some(session());
        let open = |a: &mut App, status| {
            a.mode = Mode::ConfirmDeleteOldRoot(crate::old_root::OldRootAsk::new(old_root(status)));
            strokes(a, "\n");
        };
        let typed = |a: &App| match &a.mode {
            Mode::ConfirmDeleteOldRoot(ask) => ask.typed.clone().unwrap_or_default(),
            other => panic!("{other:?}"),
        };
        open(&mut a, changed(Some(13)));
        strokes(&mut a, "１ -か３");
        a.on_key(Key::Paste("99".into()));
        assert_eq!(typed(&a), "13");
        // 2 文字より少ない束でも、文字と一緒の Enter は送らない。
        let enter = Key::Enter { newline: false };
        a.on_key(Key::Backspace);
        assert!(a.on_keys(vec![Key::Char('3'), enter.clone()]).is_empty());
        assert_eq!(typed(&a), "13");
        assert_eq!(a.on_keys(vec![enter]), discard(changed(Some(13))));
        assert!(strokes(&mut a, "5").is_empty());
        assert_eq!(typed(&a), "13", "nothing is typed while disposing");
        a.sent_with = None;

        open(&mut a, uncountable(OldRootLines::NoDatabase));
        assert_eq!(
            strokes(&mut a, "ｄiｓｃａｒｄ\n"),
            discard(uncountable(OldRootLines::NoDatabase))
        );
        release(&mut a, Key::Enter { newline: false });
        assert!(strokes(&mut a, "\n").is_empty(), "sent once");
        a.mode = Mode::ConfirmDeleteOldRoot(crate::old_root::OldRootAsk::new(old_root(
            OldRootStatus::Resume,
        )));
        assert_eq!(strokes(&mut a, "ｙ"), dispose(false));
        // 離して押し直しても、処分している間はもう一度送らない。
        release(&mut a, Key::Char('ｙ'));
        assert!(strokes(&mut a, "y").is_empty());
    }

    /// 処分できない古い根: 理由と次にすることを示して問いを開いたままにし、Enter で照会し直す (y では何も送らない)。
    /// フォルダを手で消した後の照会で、見つからない問いに替わる。
    ///
    /// verifies: AC-FR-220-2 (画面の層: 処分できない理由と次にすること), 03 §10.2 (古い根の読み方)
    #[test]
    fn a_blocked_old_root_shows_why_and_can_be_checked_again() {
        let mut a = app();
        a.session = Some(session());
        run(&mut a, "/delete");
        let mut kept = old_root(OldRootStatus::Blocked);
        kept.reasons = vec![
            evorag_types::Message::new(MessageKey::ResetIdMismatch).arg("path", OLD_ROOT),
            evorag_types::Message::new(MessageKey::ResetOldNextByHand).arg("path", OLD_ROOT),
        ];
        a.on_event(Event::OldRootInfo {
            state: OldRootState::Kept(kept),
        });
        let Mode::ConfirmDeleteOldRoot(ask) = &a.mode else {
            panic!("{:?}", a.mode)
        };
        let text = a.old_root_text(ask);
        assert!(text.contains("別の根なので"), "{text}");
        assert!(text.contains("v0.4 で開いても変わりません"), "{text}");
        assert!(text.contains("手で消して"), "{text}");
        assert!(text.contains("Enter: もう一度確かめる"), "{text}");
        assert!(strokes(&mut a, "y").is_empty());
        assert_eq!(
            strokes(&mut a, "\n"),
            vec![Action::Command(Command::ShowOldRoot)]
        );
        a.on_event(Event::OldRootInfo {
            state: OldRootState::Kept(old_root(OldRootStatus::Missing)),
        });
        assert_eq!(strokes(&mut a, "y"), dispose(true));
    }

    /// DB の無い・壊れている古い根では、行き止まりの案内 (書き出し・v0.4 で開く) を出さずに、見分けた手がかり・フォルダ
    /// ごと写すこと・今の根に無い会話を含むかもしれないことを示す。数えられる根では、書き出しを案内する。
    ///
    /// verifies: AC-FR-220-2 (画面の層: DB の無い古い根の案内), 03 §10.2 (足した古い根)
    #[test]
    fn an_old_root_without_a_database_gets_its_own_text() {
        let mut a = app();
        a.session = Some(session());
        let mut text = |status: OldRootStatus| {
            run(&mut a, "/delete");
            a.on_event(Event::OldRootInfo {
                state: OldRootState::Kept(old_root(status)),
            });
            let Mode::ConfirmDeleteOldRoot(ask) = &a.mode else {
                panic!("{:?}", a.mode)
            };
            a.old_root_text(ask)
        };
        let t = text(uncountable(OldRootLines::NoDatabase));
        assert!(t.contains("ジャーナルの会話で見分けました"), "{t}");
        assert!(t.contains("フォルダごと別の場所へ写してください"), "{t}");
        assert!(t.contains("今のデータ根に無い会話を含むかもしれず"), "{t}");
        assert!(t.contains("evorag restore"), "{t}");
        assert!(!t.contains("evorag export"), "{t}");
        for other in [changed(Some(3)), uncountable(OldRootLines::NoJournal)] {
            let t = text(other);
            assert!(t.contains("evorag export"), "{t}");
            assert!(!t.contains("見分けました"), "{t}");
        }
    }

    /// 見つからない古い根: 一緒に消す外の退避があれば、パスと、残すなら先に写すことを示し、その数を打たせる (y だけでは
    /// 送らない)。取り込みより新しい退避があれば `discard` を打たせる。終わりの文は「消した」と分ける。
    ///
    /// verifies: AC-FR-220-2 (画面の層: 移した根の退避を黙って消さない), 03 §10.2 (古い根が無いとき)
    #[test]
    fn a_missing_old_root_asks_for_the_number_of_its_backups() {
        let mut a = app();
        a.session = Some(session());
        let missing_root = uncountable(OldRootLines::MissingRoot);
        for (status, word) in [(OldRootStatus::Missing, "12"), (missing_root, "discard")] {
            run(&mut a, "/delete");
            let mut kept = old_root(status);
            kept.backup_dir = Some("E:/backups".into());
            kept.outside_backups = (0..12)
                .map(|i| format!("E:/backups/daily/d{i:02}"))
                .collect();
            a.on_event(Event::OldRootInfo {
                state: OldRootState::Kept(kept),
            });
            let Mode::ConfirmDeleteOldRoot(ask) = &a.mode else {
                panic!("{:?}", a.mode)
            };
            let text = a.old_root_text(ask);
            assert!(text.contains("見つかりません"), "{text}");
            assert!(text.contains("退避 12 個も消します"), "{text}");
            assert!(text.contains("d09, ...") && !text.contains("d10"), "{text}");
            assert!(text.contains("先に退避を別の場所へ写して"), "{text}");
            assert!(text.contains("リンクの先のデータは残っています"), "{text}");
            assert_eq!(
                text.contains("取り込みより新しい"),
                word == "discard",
                "{text}"
            );
            assert!(strokes(&mut a, "y\n\n").is_empty());
            assert!(strokes(&mut a, "1\n").is_empty());
            let discard_added = match status {
                OldRootStatus::Changed { added } => Some(added),
                _ => None,
            };
            assert_eq!(
                strokes(&mut a, &format!("{word}\n")),
                vec![Action::Command(Command::DisposeOldRoot {
                    seen: evorag_types::api::OldRootHash::new("seen".into()),
                    missing_ok: true,
                    discard_added,
                })]
            );
            a.on_event(Event::OldRootDisposed {
                missing: true,
                backups: 12,
                unreadable: Vec::new(),
            });
            let told = a.notices.last().unwrap();
            assert!(told.contains("見つからなかった"), "{told}");
            a.sent_with = None;
            a.mode = Mode::Chat;
        }
    }

    /// 古い根の問いには、中の DB の数 (別の根のものを含めて消えること) と、外の退避の数を示す。
    ///
    /// verifies: AC-FR-220-2 (画面の層: 中の退避も消すことを示す), 03 §10.2 (中の退避)
    #[test]
    fn the_old_root_ask_shows_the_databases_inside_and_the_outside_backups() {
        let mut a = app();
        a.session = Some(session());
        run(&mut a, "/delete");
        let mut kept = old_root(OldRootStatus::Disposable);
        kept.backup_dir = Some("E:/backups".into());
        kept.outside_backups = vec!["E:/backups/daily/d1".into()];
        kept.inside = evorag_types::api::OldRootInside {
            count: 5,
            others: 3,
            newer: 2,
        };
        a.on_event(Event::OldRootInfo {
            state: OldRootState::Kept(kept),
        });
        let Mode::ConfirmDeleteOldRoot(ask) = &a.mode else {
            panic!("{:?}", a.mode)
        };
        let text = a.old_root_text(ask);
        assert!(text.contains("データベースが 5 個"), "{text}");
        assert!(text.contains("読めないもの 3 個"), "{text}");
        assert!(text.contains("別のデータ根の退避でも"), "{text}");
        assert!(text.contains("この根の退避 2 個も一緒に消えます"), "{text}");
        assert!(text.contains("E:/backups の、この根の退避 1 個"), "{text}");
        // この根のものだけなら、別のデータ根の注意は出さない。
        let mut own = ask.clone();
        own.notice.inside.others = 0;
        assert!(!a.old_root_text(&own).contains("別のデータ根の退避でも"));
        assert_eq!(strokes(&mut a, "y"), dispose(false));
    }

    /// 忘れるの見本の知らせは古い根を調べていないので、問いを開いたら照会し、答えが届くまで処分を送らない。
    ///
    /// verifies: AC-FR-220-2 (画面の層: 示したものだけを消す), 03 §10.2 (確かめた後の変化)
    #[test]
    fn the_forget_preview_asks_for_the_state_before_the_disposal() {
        let mut a = app();
        a.on_event(Event::UnitsInfo {
            list: sample_list(),
        });
        run(&mut a, "/forget F1");
        let target = ukey("residence", 'a', UnitStatus::Live);
        let mut p = forget_preview(target, ForgetOptions::default(), "h1");
        let mut unchecked = old_root(OldRootStatus::Disposable);
        unchecked.seen = None;
        p.old_root = Some(unchecked);
        let show = vec![Action::Command(Command::ShowOldRoot)];
        let sent = a.on_event(Event::UnitForgetPreviewInfo { preview: p });
        assert_eq!(sent, show);
        assert_eq!(strokes(&mut a, "y"), Vec::new(), "the query is under way");
        assert!(squeeze_screen(&a).contains("今の様子を調べています"));
        a.on_event(Event::OldRootInfo {
            state: OldRootState::Kept(old_root(OldRootStatus::Disposable)),
        });
        assert_eq!(strokes(&mut a, "y"), dispose(false));
    }

    /// 確認の画面は、どれも Enter と文字の繰り返しを捨てる (矢印は受ける)。
    ///
    /// verifies: 07 §3 (確認の画面のキーの繰り返し)
    #[test]
    fn every_confirmation_drops_held_keys() {
        let modes = [
            Mode::ConfirmBroken { n: 1 },
            Mode::ConfirmDelete,
            Mode::ConfirmDeleteOldRoot(crate::old_root::OldRootAsk::new(old_root(
                OldRootStatus::Disposable,
            ))),
        ];
        let mut a = app();
        a.session = Some(session());
        let check = |a: &mut App, mode: Mode| {
            for key in [Key::Enter { newline: false }, Key::Char('y')] {
                a.mode = mode.clone();
                assert!(a.on_keys_held(vec![key], &[true]).is_empty(), "{mode:?}");
                assert_eq!(a.mode, mode);
            }
        };
        for mode in modes {
            check(&mut a, mode);
        }
        a.on_event(Event::UnitsInfo {
            list: sample_list(),
        });
        run(&mut a, "/private F1");
        let private = a.mode.clone();
        let Mode::ConfirmPrivate { target, .. } = private.clone() else {
            panic!("{private:?}")
        };
        check(&mut a, private);
        let off = Mode::ConfirmPrivateOff {
            target: evorag_types::api::UnitRowRef::Value(target),
            directives: Vec::new(),
            label: String::new(),
            others: Vec::new(),
            history: Vec::new(),
        };
        check(&mut a, off);
    }

    /// 1 文字ずつ打つ (`\n` は Enter)。送ったものを返す。
    fn strokes(a: &mut App, text: &str) -> Vec<Action> {
        text.chars()
            .flat_map(|c| {
                a.on_key(match c {
                    '\n' => Key::Enter { newline: false },
                    c => Key::Char(c),
                })
            })
            .collect()
    }

    /// `status` の古い根の処分を、確かめた様子を添えて送る命令。
    fn discard(status: OldRootStatus) -> Vec<Action> {
        let OldRootStatus::Changed { added } = status else {
            panic!("{status:?}")
        };
        vec![Action::Command(Command::DisposeOldRoot {
            seen: evorag_types::api::OldRootHash::new("seen".into()),
            missing_ok: false,
            discard_added: Some(added),
        })]
    }

    /// 足した古い根の処分は、Enter の押しっぱなしでは送らない (打鍵として届いても)。確認の画面では、Enter と文字の
    /// 繰り返しを捨て、読み進める矢印は受ける。画面を開いたのと同じ束の中の繰り返しも捨てる。数えられない古い根は
    /// `discard` を打たせる。
    ///
    /// verifies: AC-FR-220-2 (画面の層: 押しっぱなしで消さない・数えられない古い根), 07 §3 (確認の画面のキーの繰り返し)
    #[test]
    fn holding_enter_does_not_dispose_of_an_old_root_with_added_records() {
        let mut a = app();
        a.session = Some(session());
        run(&mut a, "/delete");
        a.on_event(Event::OldRootInfo {
            state: OldRootState::Kept(old_root(changed(None))),
        });
        // 打鍵として届く繰り返し (離した知らせの無い端末)。
        assert!(strokes(&mut a, &"\n".repeat(50)).is_empty());
        assert!(matches!(a.mode, Mode::ConfirmDeleteOldRoot(_)));
        let Mode::ConfirmDeleteOldRoot(ask) = &a.mode else {
            panic!("{:?}", a.mode)
        };
        let text = a.old_root_text(ask);
        assert!(text.contains("数えられません"), "{text}");
        assert!(text.contains("discard と打って"), "{text}");
        assert!(strokes(&mut a, "0\n").is_empty());
        assert!(a.notices.last().unwrap().contains("discard と違う"));
        // 繰り返しの文字は入らない。
        let typed = "discard".chars().map(Key::Char);
        let (keys, held): (Vec<Key>, Vec<bool>) =
            typed.flat_map(|k| [(k.clone(), false), (k, true)]).unzip();
        assert!(a.on_keys_held(keys, &held).is_empty());
        assert_eq!(strokes(&mut a, "\n"), discard(changed(None)));

        // 処分が済んで削除の確認に替わる。y の繰り返しでは消さない。
        a.on_event(Event::OldRootDisposed {
            missing: false,
            backups: 0,
            unreadable: Vec::new(),
        });
        assert_eq!(a.mode, Mode::ConfirmDelete);
        release(&mut a, Key::Enter { newline: false });
        assert!(a.on_keys_held(vec![Key::Char('y')], &[true]).is_empty());
        assert_eq!(a.mode, Mode::ConfirmDelete);
        a.on_key(Key::Esc);

        // 忘れるの確認: 矢印の繰り返しは受け、開いたのと同じ束の Enter の繰り返しは捨てる。
        let mut list = sample_list();
        list.old_root = OldRootState::Kept(old_root(OldRootStatus::Disposable));
        a.on_event(Event::UnitsInfo { list });
        a.mode = Mode::Chat;
        a.input.set("/forget F1");
        let enter = Key::Enter { newline: false };
        let sent = a.on_keys_held(vec![enter.clone(), enter.clone()], &[false, true]);
        assert!(
            matches!(
                sent[..],
                [Action::Command(Command::PreviewUnitForget { .. })]
            ),
            "{sent:?}"
        );
        let mut p = forget_preview(
            ukey("residence", 'a', UnitStatus::Live),
            ForgetOptions::default(),
            "h1",
        );
        p.old_root = Some(old_root(OldRootStatus::Disposable));
        a.on_event(Event::UnitForgetPreviewInfo { preview: p });
        assert!(a.on_keys_held(vec![enter], &[true]).is_empty());
        drawn_at(&a, 80, 12);
        assert!(a.on_keys_held(vec![Key::Down], &[true]).is_empty());
        assert_eq!(confirm(&a).scroll, 1);
    }

    /// 古い根が残っているときは、忘れるの確認の画面の先頭で古い根に値が残ることと、除いたターンの数を示し、
    /// 「古い根を消してから忘れる」と「やめる」だけを選ばせる。見つからないときは言い替えて問い直してから
    /// `missing_ok` で送り、処分が済んだら見本を求め直す。取り込みの後に v0.4 で会話か操作を足していたときは、
    /// 増えた行の数と一緒に消えることを示し、その数を打たせてから、確かめた様子を添えて処分を送る。
    ///
    /// verifies: AC-FR-220-1 (画面の層: `/forget`)、AC-FR-220-2 (画面の層: 足した古い根は重ねて確かめる)、
    /// 04 §7.1 (古い根の処分を先に求める)、07 §3
    #[test]
    fn forget_asks_to_dispose_of_the_old_root_first() {
        let mut a = app();
        let mut list = sample_list();
        list.old_root = OldRootState::Kept(old_root(OldRootStatus::Disposable));
        a.on_event(Event::UnitsInfo { list });
        let target = ukey("residence", 'a', UnitStatus::Live);
        let defaults = ForgetOptions::default();
        assert_eq!(run(&mut a, "/forget F1").len(), 1);
        let mut p = forget_preview(target.clone(), defaults, "h1");
        p.old_root = Some(old_root(OldRootStatus::Disposable));
        a.on_event(Event::UnitForgetPreviewInfo { preview: p });
        let text = a.forget_text(confirm(&a));
        assert!(
            text.starts_with(&format!(
                "取り込む前のデータ ({OLD_ROOT}) には、この値が残っています。"
            )),
            "{text}"
        );
        assert!(text.contains("取り込みで除いたターン: 2 件"), "{text}");
        assert!(text.contains("y: 古い根を消してから忘れる"), "{text}");
        assert!(text.contains("Esc: やめる"), "{text}");
        // Enter では何も送らず、y は忘れずに、古い根の処分を送る (1 回だけ)。
        assert!(strokes(&mut a, "\n").is_empty());
        assert_eq!(strokes(&mut a, "yy"), dispose(false));
        assert!(a.on_key(Key::Enter { newline: false }).is_empty());
        assert!(a.forget_text(confirm(&a)).contains("古い根を消しています"));

        // 見つからない: 言い替えて問い直し、確かめてから missing_ok で送る。
        let none = a.on_event(Event::OldRootRejected {
            error: evorag_types::Message::new(MessageKey::ResetNotDataRoot).arg("path", OLD_ROOT),
            state: OldRootState::Kept(old_root(OldRootStatus::Missing)),
        });
        assert!(none.is_empty());
        let text = a.forget_text(confirm(&a));
        assert!(text.contains("見つかりません"), "{text}");
        release(&mut a, Key::Char('y'));
        assert_eq!(strokes(&mut a, "y"), dispose(true));

        // 処分が済んだ: 見本を求め直し、古い根の問いを外す。次の Enter で忘れる。
        assert_eq!(
            a.on_event(Event::OldRootDisposed {
                missing: false,
                backups: 1,
                unreadable: Vec::new()
            }),
            vec![Action::Command(Command::PreviewUnitForget {
                target: target.clone(),
                options: defaults,
            })]
        );
        assert!(a.notices.iter().any(|n| n.contains("退避 1 個を含む")));
        assert!(confirm(&a).old_root.is_none());
        assert!(confirm(&a).preview.is_none());
        a.on_event(Event::UnitForgetPreviewInfo {
            preview: forget_preview(target.clone(), defaults, "h2"),
        });
        assert_eq!(
            a.on_key(Key::Enter { newline: false }),
            vec![Action::Command(Command::ForgetUnit {
                target,
                options: defaults,
                plan: ForgetPlanHash::new("h2".into()),
            })]
        );

        // コアが古い根の残りで断った: 確認の画面を閉じずに古い根を照会し、問いを開く。
        assert_eq!(
            a.on_event(Event::UnitForgetRejected {
                error: evorag_types::Message::new(MessageKey::ForgetOldRootKept),
                preview: None,
                list: None,
            }),
            vec![Action::Command(Command::ShowOldRoot)]
        );
        assert!(!confirm(&a).sending);
        assert!(!a.forget_pending);
        // 取り込みの後に v0.4 で足していた: 増えた行の数と、一緒に消えること・書き出し方・消さない読めない退避を
        // 示す。Enter で数を打つ段に進み、空・違う数では送らず、合う数で確かめた様子を添えて送る。
        let mut kept = old_root(changed(Some(13)));
        kept.unreadable_backups = vec!["E:/backups/daily/20261101".into()];
        a.on_event(Event::OldRootInfo {
            state: OldRootState::Kept(kept),
        });
        let text = a.forget_text(confirm(&a));
        assert!(text.contains("ジャーナルの行が 13 件"), "{text}");
        assert!(text.contains("古い根の外のフォルダ"), "{text}");
        assert!(text.contains("E:/backups/daily/20261101"), "{text}");
        assert!(!text.contains("取り込み直"), "{text}");
        assert!(text.contains("次に 13 を打ちます"), "{text}");
        assert!(!text.contains("y: 古い根を消してから忘れる"), "{text}");
        assert!(strokes(&mut a, "\n\ny").is_empty());
        a.on_key(Key::Backspace);
        let text = a.forget_text(confirm(&a));
        assert!(text.contains("13 と打って Enter"), "{text}");
        assert!(strokes(&mut a, "1").is_empty());
        assert!(a.forget_text(confirm(&a)).contains("  > 1_"));
        assert!(strokes(&mut a, "\n").is_empty());
        assert!(a.notices.last().unwrap().contains("13 と違う"));
        strokes(&mut a, "14");
        a.on_key(Key::Backspace);
        assert_eq!(strokes(&mut a, "3\n"), discard(changed(Some(13))));
        // 処分の直前に調べ直した様子が違った: 断られ、新しい数で確かめ直す (打った数も戻る)。
        a.on_event(Event::OldRootRejected {
            error: evorag_types::Message::new(MessageKey::ResetOldChanged).arg("path", OLD_ROOT),
            state: OldRootState::Kept(old_root(changed(Some(14)))),
        });
        let text = a.forget_text(confirm(&a));
        assert!(text.contains("ジャーナルの行が 14 件"), "{text}");
        assert!(text.contains("次に 14 を打ちます"), "{text}");
        release(&mut a, Key::Enter { newline: false });
        assert!(strokes(&mut a, "\n13\n").is_empty());
        assert!(a.on_key(Key::Esc).is_empty());
        assert_eq!(a.mode, Mode::Chat);
    }

    /// `/delete` は先に古い根の状態を照会し、残っていれば処分の問いを開く。y で処分し、済んだら削除の確認に
    /// 進む (消すのは y の後だけ)。取り込みの後に v0.4 で足した古い根は、増えた行の数を打たせる。コアが古い根の残りで
    /// 削除を断ったときも、照会して問いを開く。
    ///
    /// verifies: AC-FR-220-1 (画面の層: `/delete`)、AC-FR-220-2 (画面の層: `/delete` の重ねた確かめ)、04 §7.1
    /// (古い根の処分を先に求める)、07 §3
    #[test]
    fn delete_asks_to_dispose_of_the_old_root_first() {
        let mut a = app();
        a.session = Some(session());
        assert_eq!(
            run(&mut a, "/delete"),
            vec![Action::Command(Command::ShowOldRoot)]
        );
        a.on_event(Event::OldRootInfo {
            state: OldRootState::Kept(old_root(OldRootStatus::Disposable)),
        });
        let Mode::ConfirmDeleteOldRoot(ask) = &a.mode else {
            panic!("{:?}", a.mode)
        };
        let text = a.old_root_text(ask);
        assert!(
            text.contains(&format!(
                "取り込む前のデータ ({OLD_ROOT}) には、このセッションの会話が残っています。"
            )),
            "{text}"
        );
        assert!(text.contains("取り込みで除いたターン: 2 件"), "{text}");
        assert!(
            text.contains("y: 古い根を消してから、このセッションを消す"),
            "{text}"
        );
        // Enter は、ここでは効かない。Esc でやめると何も送らない。
        assert!(strokes(&mut a, "\n").is_empty());
        assert!(matches!(a.mode, Mode::ConfirmDeleteOldRoot(_)));
        assert!(a.on_key(Key::Esc).is_empty());
        assert_eq!(a.mode, Mode::Chat);

        // 取り込みの後に v0.4 で足していた: Enter で数を打つ段に進み、合う数で確かめた様子を送る。
        run(&mut a, "/delete");
        a.on_event(Event::OldRootInfo {
            state: OldRootState::Kept(old_root(changed(Some(2)))),
        });
        assert!(strokes(&mut a, "\n").is_empty());
        let Mode::ConfirmDeleteOldRoot(ask) = &a.mode else {
            panic!("{:?}", a.mode)
        };
        let text = a.old_root_text(ask);
        assert!(text.contains("2 と打って Enter"), "{text}");
        assert_eq!(strokes(&mut a, "2\n"), discard(changed(Some(2))));
        assert!(a.on_key(Key::Esc).is_empty());
        assert_eq!(a.mode, Mode::Chat);

        run(&mut a, "/delete");
        a.on_event(Event::OldRootInfo {
            state: OldRootState::Kept(old_root(OldRootStatus::Resume)),
        });
        assert_eq!(strokes(&mut a, "y"), dispose(false));
        release(&mut a, Key::Char('y'));
        assert!(
            a.on_event(Event::OldRootDisposed {
                missing: false,
                backups: 0,
                unreadable: Vec::new()
            })
            .is_empty()
        );
        assert_eq!(a.mode, Mode::ConfirmDelete);
        assert_eq!(
            a.on_key(Key::Char('y')),
            vec![Action::Command(Command::DeleteSession)]
        );

        // コアが古い根の残りで削除を断った: 照会して、問いを開く。
        assert_eq!(
            a.on_event(Event::Rejected {
                error: evorag_types::Message::new(MessageKey::DeleteOldRootKept),
            }),
            vec![Action::Command(Command::ShowOldRoot)]
        );
        assert!(a.notices.last().unwrap().contains("セッションを消しません"));
        a.on_event(Event::OldRootInfo {
            state: OldRootState::Kept(old_root(OldRootStatus::Disposable)),
        });
        assert!(matches!(a.mode, Mode::ConfirmDeleteOldRoot(_)));

        // 照会を断られたときも、届いた状態で分ける (取り込んだ根でなければ削除の確認)。
        run(&mut a, "/delete");
        a.on_event(Event::OldRootRejected {
            error: evorag_types::Message::new(MessageKey::CliError).arg("detail", "x"),
            state: OldRootState::NotImported,
        });
        assert_eq!(a.mode, Mode::ConfirmDelete);
        // 頼んでいない状態の知らせでは、何も開かない。
        a.mode = Mode::Chat;
        a.on_event(Event::OldRootInfo {
            state: OldRootState::Kept(old_root(OldRootStatus::Disposable)),
        });
        assert_eq!(a.mode, Mode::Chat);
    }

    /// 伏せたターンが知らされたら、読み直したターン (本文・印・帯) に置き換える。伏せ字の範囲はそのまま、`[非表示]` の範囲は印に置き
    /// 換えて見分けられる表示にし、確かめられないターンは本文の代わりにそのことを示す。
    ///
    /// verifies: 04 §7.3 (画面への印の範囲)、07 §2.1
    #[test]
    fn redacted_turns_are_replaced_and_drawn_with_their_marks() {
        use ratatui::style::Modifier;
        let mut a = app();
        a.on_event(Event::SessionOpened {
            session: session(),
            turns: vec![
                turn(1, Role::User, TurnStatus::Confirmed, None),
                turn(2, Role::Assistant, TurnStatus::Completed, Some(id(1))),
                turn(3, Role::User, TurnStatus::Confirmed, None),
            ],
            unreadable: 0,
        });
        a.turns[1].irrelevant = vec![id(9)];
        let user = "私は[伏せ字]に住む";
        let reply = "大阪ですね";
        let mut t1 = turn(1, Role::User, TurnStatus::Confirmed, None);
        t1.text = user.into();
        let at = user.find('[').unwrap();
        t1.marks = vec![TurnMark {
            range: at..at + "[伏せ字]".len(),
            kind: TurnMarkKind::Redacted,
        }];
        let mut t2 = turn(2, Role::Assistant, TurnStatus::Completed, Some(id(1)));
        t2.text = reply.into();
        t2.marks = vec![TurnMark {
            range: 0.."大阪".len(),
            kind: TurnMarkKind::Hidden,
        }];
        let mut t3 = turn(3, Role::User, TurnStatus::Confirmed, None);
        t3.text = String::new();
        t3.unverified = true;
        a.on_event(Event::TurnsRedacted {
            session: id(0),
            turns: vec![t1, t2, t3],
        });
        assert_eq!(a.turns[0].text, user);
        assert!(
            a.turns[1].irrelevant.is_empty(),
            "the whole re-read view (with its band) replaces the old one"
        );
        assert!(a.turns[2].unverified);

        let lines = crate::render::conversation_lines(&a, 60);
        let flat: Vec<String> = lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        let all = flat.join("|");
        assert!(!all.contains("大阪"), "a hidden range is replaced: {all}");
        assert!(all.contains("[非表示]ですね"), "{all}");
        assert!(all.contains("本文を確かめられません"), "{all}");
        let styled = |text: &str| {
            lines
                .iter()
                .flat_map(|l| l.spans.iter())
                .find(|s| s.content == text)
                .map(|s| s.style)
                .unwrap_or_else(|| panic!("no span {text}: {all}"))
        };
        let red = styled("[伏せ字]");
        let hid = styled("[非表示]");
        assert!(red.add_modifier.contains(Modifier::REVERSED));
        assert!(hid.add_modifier.contains(Modifier::UNDERLINED));
        assert_ne!(red, hid, "the two kinds look different");
        // 範囲が本文と合わなければ、本文を出さない。
        assert!(
            crate::render::marked_text(
                "abc",
                &[TurnMark {
                    range: 1..9,
                    kind: TurnMarkKind::Hidden,
                }],
                &a.catalog
            )
            .is_none()
        );
    }

    /// 伏せ字の範囲は、UI の言語の印で表示する。ja のデータ根 (本文の印は `[伏せ字]`) を英語の UI で描くと
    /// `[redacted]` になり、日本語の文字が出ない。保存した本文は変えない (04 §7.3)。
    ///
    /// verifies: AC-FR-908-1 (画面の層: 伏せ字の印も UI の言語で出す)
    #[test]
    fn redacted_ranges_are_shown_with_the_marker_of_the_ui_language() {
        let mut a = App::new(Catalog::load("en"), Status::default());
        let text = "I live in [伏せ字] now";
        let at = text.find('[').unwrap();
        let mut t = turn(1, Role::User, TurnStatus::Confirmed, None);
        t.text = text.into();
        t.marks = vec![TurnMark {
            range: at..at + "[伏せ字]".len(),
            kind: TurnMarkKind::Redacted,
        }];
        let mut r = turn(2, Role::Assistant, TurnStatus::Completed, Some(id(1)));
        r.text = "[伏せ字], noted.".into();
        r.marks = vec![TurnMark {
            range: 0.."[伏せ字]".len(),
            kind: TurnMarkKind::Redacted,
        }];
        a.turns = vec![t, r];
        let lines = crate::render::conversation_lines(&a, 60);
        let all: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect::<Vec<_>>()
            .join("");
        assert!(all.contains("I live in [redacted] now"), "{all}");
        assert!(all.contains("[redacted], noted."), "{all}");
        assert!(!evorag_types::has_cjk(&all), "{all}");
        assert_eq!(a.turns[0].text, text, "the stored text is unchanged");
        // 同じ言語なら、本文の印と同じ表示。
        a.catalog = Catalog::load("ja");
        let lines = crate::render::conversation_lines(&a, 60);
        let all: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect::<Vec<_>>()
            .join("");
        assert!(all.contains("I live in [伏せ字] now"), "{all}");
    }

    /// 描いた画面の文字 (全角の文字の次の桁の空白も含めて、そのまま)。
    fn drawn(a: &App) -> String {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let mut term = Terminal::new(TestBackend::new(160, 60)).unwrap();
        term.draw(|f| crate::render::draw(a, f)).unwrap();
        let buf = term.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_owned())
                    .collect::<String>()
                    + "\n"
            })
            .collect()
    }

    /// 描いた画面と、窓の本文 (スクロールの外も) と、通知の欄に、日本語が無い。
    fn assert_english(a: &App, label: &str) {
        let screen = drawn(a);
        assert!(!evorag_types::has_cjk(&screen), "{label}:\n{screen}");
        let body = match &a.mode {
            Mode::Panel { title, body, .. } => format!("{title}\n{body}"),
            Mode::ConfirmForget(fc) => a.forget_text(fc),
            Mode::ConfirmDeleteOldRoot(ask) => a.old_root_text(ask),
            Mode::Detail { title, body, .. } => format!("{title}\n{body}"),
            _ => String::new(),
        };
        assert!(!evorag_types::has_cjk(&body), "{label}:\n{body}");
        for n in &a.notices {
            assert!(!evorag_types::has_cjk(n), "{label}: notice {n}");
        }
    }

    /// 英語のカタログ (`ui.language = "en"`) で、主な画面と窓 (会話・状態の行・ヘルプ・セッションの一覧・
    /// 削除の確認・答え方・出典の詳細・メモリ・事実の一覧・履歴・忘れた事実・private とその解除・忘れるの確認・
    /// broken/ の確認) を描くと、日本語の文字が 1 つも出ない。利用者のデータ (題名・本文・値) は ASCII にする。
    ///
    /// verifies: AC-FR-908-1 (画面の層: `ui.language = "en"` で全画面が英語になる)
    #[test]
    fn every_screen_is_english_with_the_english_catalog() {
        use evorag_types::api::{
            BandItem, ForgetState, MemoryItem, MemoryPlace, MemoryReport, MemorySource,
        };
        use evorag_types::{Message, Timestamp};

        let mut a = App::new(
            Catalog::load("en"),
            Status {
                endpoint: "127.0.0.1:8080".into(),
                model: "qwen".into(),
                n_ctx: 8192,
                limited: true,
                recall: Some(RecallState::CandidatesOnly {
                    calibrating: true,
                    failed: false,
                }),
                background: Some(BackgroundState::Working),
                background_pending: 0,
                background_segments: None,
                remote_llm: true,
                forget: Some(ForgetState {
                    mismatched: 2,
                    journal_pending: true,
                    key_missing: true,
                }),
                memory: None,
            },
        );
        assert_english(&a, "empty");

        // 会話: 発話・応答・中断・失敗・応答なし・帯・[hidden] の印・確かめられない本文。
        let mut answer = turn(2, Role::Assistant, TurnStatus::Completed, Some(id(1)));
        answer.text = "Osaka, I think.".into();
        answer.sources = 1;
        answer.band = vec![BandItem {
            target: id(20),
            title: "plants".into(),
            at: Timestamp::from_millis(0),
            head: "watering".into(),
        }];
        answer.irrelevant = vec![id(20)];
        answer.marks = vec![TurnMark {
            range: 0.."Osaka".len(),
            kind: TurnMarkKind::Hidden,
        }];
        let mut cut = turn(4, Role::Assistant, TurnStatus::Interrupted, Some(id(3)));
        cut.text = "partial".into();
        let failed = turn(6, Role::Assistant, TurnStatus::Failed, Some(id(5)));
        let mut unverified = turn(7, Role::User, TurnStatus::Confirmed, None);
        unverified.unverified = true;
        let pending = turn(8, Role::User, TurnStatus::Pending, None);
        a.on_event(Event::SessionOpened {
            session: SessionView {
                title: "trip".into(),
                ..session()
            },
            turns: vec![
                turn(1, Role::User, TurnStatus::Confirmed, None),
                answer,
                turn(3, Role::User, TurnStatus::Confirmed, None),
                cut,
                turn(5, Role::User, TurnStatus::Confirmed, None),
                failed,
                unverified,
                pending,
            ],
            unreadable: 1,
        });
        a.on_event(Event::ProbeIssues {
            role: "chat".into(),
            thinking_not_off: true,
            structured_broken: true,
        });
        a.on_event(Event::FactsChanged {
            added: 1,
            replaced: 2,
            contested: 1,
        });
        a.on_event(Event::Rejected {
            error: Message::new(MessageKey::LlmHttp)
                .arg("status", "503")
                .arg("detail", "busy"),
        });
        assert_english(&a, "conversation");
        let screen = drawn(&a);
        for want in [
            "Session: trip",
            "(no reply)",
            "(interrupted)",
            "[hidden]",
            "Organizing",
        ] {
            assert!(screen.contains(want), "{want}:\n{screen}");
        }
        for state in [
            RecallState::Standard,
            RecallState::Simple,
            RecallState::Rebuilding { percent: 40 },
            RecallState::CandidatesOnly {
                calibrating: false,
                failed: true,
            },
        ] {
            a.status.recall = Some(state);
            assert_english(&a, &format!("status {state:?}"));
        }
        for state in [
            BackgroundState::PausedBattery,
            BackgroundState::PausedLowSpace,
        ] {
            a.status.background = Some(state);
            assert_english(&a, &format!("status {state:?}"));
        }
        type_text(&mut a, "/nope");
        a.on_key(Key::Enter { newline: false });
        assert_english(&a, "unknown command");

        run(&mut a, "/help");
        assert_eq!(a.mode, Mode::Help);
        assert_english(&a, "help");
        assert!(drawn(&a).contains("Help (Esc to close)"));

        a.mode = Mode::Chat;
        a.show_sessions(vec![session()]);
        assert_english(&a, "sessions");
        a.show_sessions(Vec::new());
        assert_english(&a, "no sessions");

        run(&mut a, "/delete");
        a.on_event(Event::OldRootInfo {
            state: OldRootState::NotImported,
        });
        assert_eq!(a.mode, Mode::ConfirmDelete);
        assert_english(&a, "delete");
        // 削除の前の古い根の処分の問い (処分できる・続き・見つからない・足していた (重ねた確かめの前と後)・処分中)。
        let notice = |status| OldRootNotice {
            path: "D:/data-v0.4-20261101".into(),
            excluded_turns: 2,
            status,
            unreadable_backups: vec!["E:/backups/daily/20261101".into()],
            seen: Some(evorag_types::api::OldRootHash::new("seen".into())),
            backup_dir: Some("E:/backups".into()),
            outside_backups: vec!["E:/backups/daily/20261102".into()],
            inside: evorag_types::api::OldRootInside {
                count: 3,
                others: 1,
                newer: 1,
            },
            reasons: vec![
                Message::new(MessageKey::ResetOldForeign)
                    .arg("path", "D:/x")
                    .arg("count", "1")
                    .arg("names", "memo.txt"),
                Message::new(MessageKey::ResetDbNotCopied)
                    .arg("path", "D:/x")
                    .arg("detail", "disk full"),
                Message::new(MessageKey::ResetChangedAfterCheck)
                    .arg("path", "D:/x")
                    .arg("names", "memo.txt"),
                Message::new(MessageKey::ResetOldUnconfirmed).arg("path", "D:/x"),
                Message::new(MessageKey::ResetDbInUse).arg("path", "D:/x"),
                Message::new(MessageKey::ResetOldNext).arg("path", "D:/x"),
                Message::new(MessageKey::ResetOldNextCopy).arg("path", "D:/x"),
                Message::new(MessageKey::ResetOldNextForeign).arg("path", "D:/x"),
                Message::new(MessageKey::ResetOldNextByHand).arg("path", "D:/x"),
                Message::new(MessageKey::ResetOldNextNoDatabase).arg("path", "D:/x"),
            ],
        };
        for (status, disposing, typed) in [
            (OldRootStatus::Disposable, false, None),
            (OldRootStatus::Resume, false, None),
            (OldRootStatus::Missing, false, None),
            (changed(Some(3)), false, None),
            (changed(Some(3)), false, Some("2")),
            (changed(None), false, None),
            (changed(None), false, Some("disc")),
            (uncountable(OldRootLines::NoDatabase), false, None),
            (uncountable(OldRootLines::NoJournal), false, None),
            (OldRootStatus::Blocked, false, None),
            (OldRootStatus::Disposable, true, None),
        ] {
            a.mode = Mode::ConfirmDeleteOldRoot(crate::old_root::OldRootAsk {
                notice: notice(status),
                disposing,
                typed: typed.map(str::to_owned),
                scroll: 0,
            });
            assert_english(
                &a,
                &format!("delete (old root {status:?}, {disposing}, {typed:?})"),
            );
        }
        // 違う語を打った知らせ。
        a.mode = Mode::ConfirmDeleteOldRoot(crate::old_root::OldRootAsk {
            notice: notice(changed(Some(3))),
            disposing: false,
            typed: Some("2".into()),
            scroll: 0,
        });
        assert!(a.on_key(Key::Enter { newline: false }).is_empty());
        assert_english(&a, "delete (old root, another number)");
        a.mode = Mode::Chat;
        a.on_event(Event::Rejected {
            error: Message::new(MessageKey::DeleteOldRootKept),
        });
        a.on_event(Event::OldRootDisposed {
            missing: false,
            backups: 1,
            unreadable: vec!["E:/backups/daily/20261101".into()],
        });
        assert_english(&a, "old root notices");
        a.delete_check = false;

        run(&mut a, "/style");
        a.on_event(Event::StyleInfo {
            values: ["en".into(), "short".into(), "plain".into()],
            changed: false,
        });
        assert!(matches!(a.mode, Mode::Style { .. }), "{:?}", a.mode);
        assert_english(&a, "style");

        a.mode = Mode::Chat;
        a.on_event(Event::SourceDetail {
            n: 1,
            answer: id(2),
            target: id(20),
            irrelevant: true,
            title: "plants".into(),
            at: Timestamp::from_millis(0),
            lines: vec![
                (Role::User, "how often?".into()),
                (Role::Assistant, "weekly".into()),
            ],
        });
        assert!(matches!(a.mode, Mode::Detail { .. }), "{:?}", a.mode);
        assert_english(&a, "source detail");

        a.mode = Mode::Chat;
        let item = |place, n, score, delta| MemoryItem {
            target: id(20),
            place,
            n,
            title: "plants".into(),
            head: "watering".into(),
            score_milli: score,
            delta_milli: delta,
        };
        let report = MemoryReport {
            answer: Some(id(2)),
            items: vec![
                item(MemoryPlace::Attached, Some(1), Some(4200), Some(1200)),
                item(MemoryPlace::Band, None, Some(2600), Some(-400)),
                item(MemoryPlace::Below, None, Some(-5000), None),
            ],
            degraded: [
                "no_embed",
                "embed_deadline",
                "no_rerank",
                "rerank_slow",
                "rerank_deadline",
                "rerank_error",
                "no_threshold",
                "no_index",
                "no_unit_index",
                "mystery",
            ]
            .map(String::from)
            .to_vec(),
            recall: RecallState::Simple,
            sources: vec![MemorySource {
                n: 1,
                title: "plants".into(),
                head: "watering".into(),
            }],
        };
        let memory = a.memory_text(&report);
        assert!(!evorag_types::has_cjk(&memory), "{memory}");

        // 単位の一覧 (値と自由記述の属性は ASCII に置き換える)、注記、履歴、忘れた単位。
        let mut list = sample_list();
        for (g, values) in list.groups.iter_mut().zip([
            &["Osaka", "Tokyo"][..],
            &["shrimp", "crab"][..],
            &[][..],
            &[][..],
        ]) {
            for (r, v) in g.rows.iter_mut().zip(values) {
                if let UnitRow::Value { value, .. } = r {
                    *value = (*v).to_owned();
                }
            }
            for h in &mut g.private_history {
                h.value = "octopus".into();
            }
        }
        list.groups.truncate(4);
        list.groups.push(free_group("gym", "station gym", 'g'));
        let mut trips = episode_group("trip", "Kyoto", 't');
        trips.rows.extend([
            episode_row(
                "trip",
                "Nara",
                'u',
                dated(Some("2026-09-20"), None, UnitDateBasis::NoOffset),
            ),
            episode_row(
                "trip",
                "Kobe",
                'v',
                dated(Some("2026-09-01"), None, UnitDateBasis::Utterance),
            ),
            episode_row(
                "trip",
                "Himeji",
                'w',
                dated(None, Some("2026-08-31"), UnitDateBasis::Stated),
            ),
            episode_row("trip", "Uji", 'x', None),
        ]);
        list.groups.push(trips);
        let en_root = OldRootNotice {
            path: "D:/data-v0.4-20261101".into(),
            excluded_turns: 2,
            status: OldRootStatus::Disposable,
            unreadable_backups: Vec::new(),
            reasons: Vec::new(),
            seen: Some(evorag_types::api::OldRootHash::new("seen".into())),
            backup_dir: None,
            outside_backups: Vec::new(),
            inside: evorag_types::api::OldRootInside::default(),
        };
        list.pending_segments = 2;
        list.old_root = OldRootState::Kept(en_root.clone());
        run(&mut a, "/memory");
        a.on_event(Event::MemoryInfo {
            report: report.clone(),
        });
        a.on_event(Event::UnitsInfo { list: list.clone() });
        assert!(matches!(a.mode, Mode::Panel { .. }), "{:?}", a.mode);
        assert_english(&a, "units");
        for note in [
            UnitsNote::SleepTimeOff,
            UnitsNote::StoppedByProbe,
            UnitsNote::KeyUnavailable,
            UnitsNote::Deriving,
        ] {
            let text = a.units_text(
                &UnitList {
                    groups: Vec::new(),
                    notes: vec![note],
                    pending_segments: 0,
                    old_root: OldRootState::NotImported,
                    unmatched_imported_privates: 0,
                    outline: None,
                },
                Some(&list),
            );
            assert!(!evorag_types::has_cjk(&text), "{text}");
        }
        let history = a.history_text(&UnitHistory {
            group: fgroup("residence"),
            multi: false,
            items: vec![
                UnitHistoryRow {
                    key: ukey("residence", 'e', UnitStatus::Superseded),
                    value: "Kyoto".into(),
                    superseded_at: Some(Timestamp::from_millis(0)),
                    private: true,
                },
                UnitHistoryRow {
                    key: ukey("residence", 'f', UnitStatus::Superseded),
                    value: "Nara".into(),
                    superseded_at: None,
                    private: false,
                },
            ],
        });
        assert!(!evorag_types::has_cjk(&history), "{history}");
        let forgotten_item = |entity, aspect| ForgottenUnit {
            target: ForgottenRef { directive: id(70) },
            entity,
            aspect,
            at: Timestamp::from_millis(0),
            redacted: true,
            sessions: vec!["trip".into(), "work".into()],
            deleted_turns: 1,
        };
        let forgotten = a.forgotten_text(&[
            forgotten_item(
                Some(UnitSubject::Named("wife".into())),
                Some(ForgottenAspect::Dict("hobby".into())),
            ),
            forgotten_item(Some(UnitSubject::User), Some(ForgottenAspect::Free)),
            forgotten_item(None, None),
        ]);
        assert!(!evorag_types::has_cjk(&forgotten), "{forgotten}");

        run(&mut a, "/private 1");
        assert!(
            matches!(a.mode, Mode::ConfirmPrivate { .. }),
            "{:?}",
            a.mode
        );
        assert_english(&a, "private");
        if let Mode::ConfirmPrivate { multi, .. } = &mut a.mode {
            *multi = true;
        }
        assert_english(&a, "private (multi)");
        for line in ["/private 7", "/private 8"] {
            run(&mut a, line);
            assert!(
                matches!(a.mode, Mode::ConfirmPrivate { .. }),
                "{line}: {:?}",
                a.mode
            );
            assert_english(&a, line);
        }
        run(&mut a, "/private off 3");
        assert!(
            matches!(a.mode, Mode::ConfirmPrivateOff { .. }),
            "{:?}",
            a.mode
        );
        assert_english(&a, "private off");

        // 忘れるの確認: 数えている間・見本・選択と約束を開いたところ・伏せ字にできないとき・古い根。
        run(&mut a, "/forget 1");
        assert_english(&a, "forget (counting)");
        let target = ukey("residence", 'a', UnitStatus::Live);
        let mut preview = UnitForgetPreview {
            target: target.clone(),
            options: ForgetOptions::default(),
            samples: vec![
                ForgetSample {
                    turn: id(1),
                    role: Role::User,
                    before: "I live in Osaka".into(),
                    after: "I live in [redacted]".into(),
                    other: false,
                },
                ForgetSample {
                    turn: id(5),
                    role: Role::Assistant,
                    before: "Osaka is busy".into(),
                    after: "[redacted] is busy".into(),
                    other: true,
                },
            ],
            forgotten: vec![
                label(target.clone(), "Osaka"),
                label(ukey("residence", 'z', UnitStatus::Superseded), "Osaka-fu"),
            ],
            history_values: 1,
            affected: vec![
                label(ukey("dietary", 'd', UnitStatus::Live), "crab"),
                label(episode_key("trip", 'y'), "Nagoya"),
            ],
            rising: vec![label(ukey("residence", 'q', UnitStatus::Contested), "Kobe")],
            others: evorag_types::api::ForgetOthers {
                turns: 1,
                matches: 7,
                more: 2,
                unplaced: 1,
            },
            unredacted_sources: vec![id(3)],
            skipped_unreadable: 1,
            old_root: None,
            plan: Ok(ForgetPlanHash::new("h1".into())),
        };
        a.on_event(Event::UnitForgetPreviewInfo {
            preview: preview.clone(),
        });
        assert_english(&a, "forget (preview)");
        a.on_key(Key::Tab);
        a.on_key(Key::Char('?'));
        assert_english(&a, "forget (choices and promise open)");
        for warning in [
            UnitForgetWarning::UnreadableTurn(id(1)),
            UnitForgetWarning::StaleAnchor(id(1)),
            UnitForgetWarning::ValueMismatch(id(1)),
            UnitForgetWarning::NoTrace(id(1)),
        ] {
            if let Mode::ConfirmForget(fc) = &a.mode {
                preview.options = fc.options;
            }
            preview.plan = Err(vec![warning]);
            a.on_event(Event::UnitForgetPreviewInfo {
                preview: preview.clone(),
            });
            assert_english(&a, &format!("forget ({warning:?})"));
        }
        for status in [
            OldRootStatus::Disposable,
            OldRootStatus::Resume,
            OldRootStatus::Missing,
            changed(Some(3)),
        ] {
            if let Mode::ConfirmForget(fc) = &mut a.mode {
                fc.old_root = Some(crate::old_root::OldRootAsk::new(OldRootNotice {
                    status,
                    ..en_root.clone()
                }));
            }
            assert_english(&a, &format!("forget (old root {status:?})"));
        }
        strokes(&mut a, "\n3\n");
        a.on_event(Event::OldRootDisposed {
            missing: false,
            backups: 1,
            unreadable: Vec::new(),
        });
        assert_english(&a, "forget (old root disposed)");

        a.mode = Mode::ConfirmBroken { n: 2 };
        assert_english(&a, "broken");
    }

    /// 範囲 1 つの並び (clippy の single_range_in_vec_init を避ける)。
    fn one(r: std::ops::Range<usize>) -> Vec<std::ops::Range<usize>> {
        vec![r]
    }

    /// 改行を含み 401 文字の文書 (長い一度の入力の条件をちょうど満たす)。
    fn pasted_document() -> String {
        format!("{}\n{}", "町".repeat(200), "x".repeat(200))
    }

    /// Windows の端末の貼り付けのように、文字と Enter のキーの束で届ける (呼び手 `run` と同じに束の Enter を改行に
    /// してから渡す)。
    fn burst(s: &str) -> Vec<Key> {
        let mut keys: Vec<Key> = s
            .chars()
            .map(|c| match c {
                '\n' => Key::Enter { newline: false },
                c => Key::Char(c),
            })
            .collect();
        crate::run::fold_paste_burst(&mut keys);
        keys
    }

    fn sent(actions: &[Action]) -> (String, Vec<std::ops::Range<usize>>) {
        actions
            .iter()
            .find_map(|a| match a {
                Action::Command(Command::Send { text, long_inputs }) => {
                    Some((text.clone(), long_inputs.clone()))
                }
                _ => None,
            })
            .expect("a send")
    }

    /// 1 回の読み取りのキーの束 (Windows の貼り付け)・`Event::Paste`・Ctrl+V で入った長い一度の入力の範囲を、送る
    /// ときに発話と一緒にコアに渡す。1 文字ずつ打った同じ本文は範囲を持たない。
    ///
    /// verifies: 07 §2.1 (長い一度の入力を発話と一緒にコアに渡す), 04 §5.2 (1 回の読み取りの (a)〜(c)), AC-NFR-504-3
    #[test]
    fn a_long_read_is_sent_with_its_range() {
        let doc = pasted_document();
        // (a) キーの束。前に打った文字は範囲に入らない。
        let mut a = app();
        type_text(&mut a, "要約して: ");
        let at = a.input.text().len();
        assert!(
            a.on_keys(burst(&doc)).is_empty(),
            "Enter in a burst is a newline"
        );
        let (text, long) = sent(&a.on_keys(vec![Key::Enter { newline: false }]));
        assert_eq!(text, format!("要約して: {doc}"));
        assert_eq!(long, one(at..at + doc.len()));
        // (b)・(c) `Event::Paste` と Ctrl+V は、どちらも `Key::Paste` で届く。2 つに分けて届いても接していれば 1 つ。
        let mut a = app();
        let (head, tail) = doc.split_at("町".len() * 33);
        a.on_keys(vec![Key::Paste(head.to_owned())]);
        a.on_keys(vec![Key::Paste(tail.to_owned())]);
        let (_, long) = sent(&a.on_key(Key::Enter { newline: false }));
        assert_eq!(long, one(0..doc.len()));
        // 打鍵 (1 回の読み取りに 1 文字) は範囲にしない。
        let mut a = app();
        for k in burst(&doc) {
            let k = match k {
                Key::Enter { .. } => Key::Enter { newline: true },
                k => k,
            };
            a.on_keys(vec![k]);
        }
        let (text, long) = sent(&a.on_key(Key::Enter { newline: false }));
        assert_eq!(text, doc);
        assert!(long.is_empty());
    }

    /// `//` の打ち消しで頭の `/` を除いて送るときは、その分だけ範囲をずらす。スラッシュコマンドと Ctrl+C で消した
    /// 入力は範囲も捨てる。
    ///
    /// verifies: 04 §5.2 (入力欄で追う: `//` の打ち消しで頭を除く分をずらす), 07 §3 (`//`)
    #[test]
    fn the_range_shifts_with_the_double_slash_escape() {
        let doc = pasted_document();
        let mut a = app();
        type_text(&mut a, "  //");
        let at = a.input.text().len();
        a.on_keys(vec![Key::Paste(doc.clone())]);
        let (text, long) = sent(&a.on_key(Key::Enter { newline: false }));
        assert_eq!(text, format!("/{doc}"));
        let cut = "  /".len();
        assert_eq!(long, one(at - cut..at - cut + doc.len()));
        assert_eq!(&text[long[0].clone()], doc);
        // Ctrl+C で消すと、範囲も残らない。
        let mut a = app();
        a.on_keys(vec![Key::Paste(doc.clone())]);
        a.on_key(Key::CtrlC);
        type_text(&mut a, "次");
        let (_, long) = sent(&a.on_key(Key::Enter { newline: false }));
        assert!(long.is_empty());
    }

    /// コアが送るのを断って本文を入力欄に戻したときは、範囲も戻す (送り直せば同じ範囲で渡す)。
    ///
    /// verifies: 04 §5.2 (入力欄で追う: 送るのを断ったら範囲も戻す), 04 §3 の 1
    #[test]
    fn a_rejected_send_restores_the_range() {
        let doc = pasted_document();
        let mut a = app();
        a.on_event(Event::SendRejected {
            text: format!("前置き\n{doc}"),
            long_inputs: one(10..10 + doc.len()),
            error: Message::new(MessageKey::SendNotSaved).arg("detail", "disk"),
        });
        assert_eq!(a.input.long_inputs(), one(10..10 + doc.len()));
        let (text, long) = sent(&a.on_key(Key::Enter { newline: false }));
        assert_eq!(text, format!("前置き\n{doc}"));
        assert_eq!(long, one(10..10 + doc.len()));
    }
}
