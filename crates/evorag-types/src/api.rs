//! コアの API (02 §3): 命令 (画面 → コア)、イベント (コア → 画面)、照会の読み取り用の型。
//!
//! 同じプロセスの中だけで使い、版の間で変えてよい (OQ-25)。値は足すだけで広げる (02 §3 の決めごと 3)。

use crate::{Id, Message, Timestamp};

/// 命令 (画面 → コア)。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Command {
    /// セッションを作って開く。
    NewSession { title: String },
    /// セッションを開く。
    OpenSession { id: Id },
    /// 開いているセッションで発話する。`long_inputs` は、1 回の読み取りで届いた長い一度の入力の範囲 (`text` の
    /// UTF-8 のバイト位置。画面が入力欄で追ったもの、04 §5.2 の「見分け方と記録の細目」・07 §2.1)。無ければ空。
    /// コアは丸めてから発話のターンの観測値に書く。
    Send {
        text: String,
        long_inputs: Vec<std::ops::Range<usize>>,
    },
    /// 生成を中断する。
    Interrupt,
    /// 直前の応答を作り直す (`/retry`。前の応答も残し、再生成の信号を記録する、FR-103)。
    Retry,
    /// 最後の発話を送り直す (失敗の後、FR-106)。
    Resend,
    /// 開いているセッションを改名する (`/rename`)。
    RenameSession { title: String },
    /// 開いているセッションを消す (`/delete`。画面が確認した後に送る、FR-105)。
    DeleteSession,
    /// 直前の応答を評価する (`/good`、`/bad [理由]`、FR-311)。
    Rate { good: bool, reason: Option<String> },
    /// `/model [名前]` (FR-108): 名前が無ければ今のモデルと候補を示し、あれば切り替える。
    Model { name: Option<String> },
    /// `/sources [on|off]` (FR-409): このセッションでメモリを添えるかを示す・変える。
    Sources { memory: Option<bool> },
    /// 応答 `turn` の出典 `n` (セッションの通し番号) の詳細を照会する (FR-110)。
    ShowSource { turn: Id, n: usize },
    /// `/style` (FR-111、07 §3): `set` が無ければ今の答え方の既定を示し、あれば 1 つを変える。
    /// 値は `auto` などの名前で渡し、コアが確かめる。
    Style { set: Option<(StyleItem, String)> },
    /// 応答 `answer` の帯の往復 `target` の詳細を照会する (05 §5.2)。
    ShowBand { answer: Id, target: Id },
    /// 帯の往復 `target` を添えて、最新の応答 `answer` を作り直す (05 §5.2 の「添えて作り直す」)。
    AttachBand { answer: Id, target: Id },
    /// 応答 `answer` の出典・帯の往復 `target` に「無関係」の印を付ける。付いていれば取り消す (05 §5.2)。
    ToggleIrrelevant { answer: Id, target: Id },
    /// 入力欄の文字が約 500 ms 変わらなかった (05 §4.5 の先に済ませる処理の合図)。`text` は、そのまま送ったら
    /// 発話になる本文。コアは想起を先に済ませ、同じ発話が送られたら結果を使う。保存しない。
    InputIdle { text: String },
    /// `/memory` (FR-310、07 §3): 直前の応答に添えたメモリ、候補の帯、リランクの値、縮退の理由と、
    /// このセッションの出典の番号と往復の対応を照会する。
    Memory,
    /// `broken/` に移した壊れた DB のファイルを消す (忘れるの後に尋ねて、利用者が選んだとき、04 §7.2)。
    DiscardBroken,
    /// 単位の一覧を照会する (v0.5 の根の `/memory`、04 §7.1)。答えは [`Event::UnitsInfo`]。
    ShowUnits,
    /// (entity, 辞書の属性) の置き換えの履歴を照会する (`/memory history`)。答えは [`Event::UnitHistoryInfo`]。
    ShowUnitHistory { group: UnitGroupKey },
    /// 忘れた単位の一覧を照会する (`/memory forgotten`)。答えは [`Event::ForgottenUnitsInfo`]。
    ShowForgottenUnits,
    /// 話題の群を開く (`/memory topic`、07 §3、v0.6)。答えは [`Event::TopicInfo`]。
    ShowTopic { topic: Id },
    /// 時系列を照会する (`/memory timeline`、07 §3、v0.6)。答えは [`Event::TimelineInfo`]。
    ShowTimeline { scope: TimelineScope },
    /// 値の行を private にする (`/private`、04 §7.5)。画面が確認した後に送る。
    SetUnitPrivate {
        target: UnitRef,
        scope: PrivateScope,
    },
    /// 行に効いているすべての private の指示を解く (`/private off`、04 §7.5)。`directives` は確認の画面に示した解く
    /// 指示の集合 (今と違えば断り、新しい一覧を返す)。
    UnsetUnitPrivate {
        target: UnitRowRef,
        directives: Vec<Id>,
    },
    /// `Contested` の値を今の値にする (`/memory accept`、04 §7.4)。
    AcceptUnit { target: UnitRef },
    /// 履歴の値を今の値に戻す (`/memory revert`、04 §7.4)。
    RevertUnit { target: UnitRef },
    /// 再び覚えない印を解く (`/memory unblock`、04 §7.5)。
    UnblockUnit { target: ForgottenRef },
    /// 値の行を固定する (`/memory pin`、04 §7.5 の `pin`、§5.8。v0.6)。確認の画面は出さない (07 §3)。
    PinUnit { target: UnitRef },
    /// 値の行に効いているすべての固定の指示を解く (`/memory pin off`、04 §7.5 の `pin_off`。v0.6)。
    UnpinUnit { target: UnitRef },
    /// 単位の忘れるの見本を求める (`/forget` の確認の画面、04 §7.1)。記録は変えない。答えは
    /// [`Event::UnitForgetPreviewInfo`]。
    PreviewUnitForget {
        target: UnitRef,
        options: ForgetOptions,
    },
    /// 単位を忘れる (`/forget`、04 §7.1〜§7.3)。`plan` は見本の計画のハッシュ。古い根が残っている間は断る
    /// (04 §7.1 の「古い根の処分を先に求める」)。答えは [`Event::UnitForgotten`] か [`Event::UnitForgetRejected`]。
    ForgetUnit {
        target: UnitRef,
        options: ForgetOptions,
        plan: ForgetPlanHash,
    },
    /// 取り込んだ古い根の状態を照会する (`/delete` の前の確認、04 §7.1)。答えは [`Event::OldRootInfo`]。
    ShowOldRoot,
    /// 古い根を処分する (03 §10.2 と同じ関数、07 §3)。`missing_ok` は、古い根が見つからないことを利用者が確かめた
    /// とき。`discard_added` は、取り込みの後に古い根へ足した記録 ([`OldRootStatus::Changed`]) も消すことを
    /// 利用者が重ねて確かめたときの、確かめた様子 (処分の直前に調べ直したものと違えば断る)。`seen` は、利用者に示した
    /// もののハッシュ ([`OldRootNotice::seen`]。違えば断って、新しい様子を返す)。答えは [`Event::OldRootDisposed`] か
    /// [`Event::OldRootRejected`]。
    DisposeOldRoot {
        seen: OldRootHash,
        missing_ok: bool,
        discard_added: Option<OldRootAdded>,
    },
    /// 裏の処理を前景で、待機の時間を待たずに残りが無くなるまで流す (`evorag sleep`、07 §5・04 §4 の「手動の
    /// 実行」)。手順・冪等・失敗の扱いは裏の処理と同じ。`memory.sleep_time` と電池の設定には縛られない (尋ねるのは
    /// 画面の側)。進み具合は [`Event::SleepProgress`]、終えたら [`Event::SleepFinished`] が届く。流している間は、
    /// 裏の処理の回は手順を動かさない。
    Sleep,
    /// 前景の実行を止める (利用者の中止の操作。04 §4 の「譲る」と同じく、飛んでいる裏の要求を 1 秒以内に止め、
    /// 書き終えた台帳と結果を残す)。止めると [`Event::SleepFinished`] の結果は [`SleepOutcome::Stopped`]。
    StopSleep,
    /// 学習 (13) の候補と採用の一覧を照会する (`/learned`、13 §6.3、v0.6)。答えは [`Event::LearnedInfo`]。
    ShowLearned,
    /// 承認待ちの候補 (段 1・段 2 は評価の記録 `id`、段 3 は候補 (`learned`) の `id`) を採る (`/learned approve`)。
    /// `canonical` は entity の別名の候補で、まとめた後の呼び名に選ぶ側 (0 は 1 つ目の呼び名、1 は 2 つ目。`None`
    /// は 2 つ目 (言い換えた先の呼び名)、13 §7.3 の作りの細目)。ほかの段では見ない。答えは
    /// [`Event::LearnedUpdated`] か [`Event::LearnedRejected`]。
    ApproveLearned { id: Id, canonical: Option<u8> },
    /// 承認待ちの候補 (`ApproveLearned` と同じ `id`) を捨てる (`/learned reject`)。答えは同じ。
    RejectLearned { id: Id },
    /// 採用 (採用の記録 `id`。`None` は最後の採用) を、下流の採用と一緒に戻す (`/learned rollback`)。
    /// `learning.enabled = false` でも戻せる。答えは同じ。
    RollbackLearned { id: Option<Id> },
    /// 利用者の明示の「まとめる」(`/learned merge`、13 §6.4・07 §3)。`/memory` の 2 つの値の行 `a`・`b` の、
    /// entity が違えば呼び名を (まとめた後は `b` の呼び名)、entity が同じで自由記述の属性と辞書の属性の組なら、
    /// 自由記述の属性を辞書の属性へまとめる。答えは同じ (`LearnedOp::Merged`)。学習のスイッチに依らない。
    MergeLearned { a: Box<UnitRef>, b: Box<UnitRef> },
    /// まとめるを外す (`/learned unmerge`。まとめるの記録 `id`)。答えは同じ (`LearnedOp::Unmerged`)。
    UnmergeLearned { id: Id },
}

/// 前景の実行 (`evorag sleep`) の手順の名前 (進み具合と残りの行に出す、07 §5・04 §4 の手順)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum SleepStep {
    /// モデルの性質の点検 (06 §3.3)。
    Probe,
    /// リランカーのしきい値の較正 (05 §3.7)。
    Calibrate,
    /// 忘れるの当て直しの残り (04 §7.2)。
    Forget,
    /// チャンクの埋め込み (04 §4 の手順 1)。
    Embed,
    /// 区切りを決め、区切りごとの 1 回の呼び出しで台帳を書く (04 §4 の手順 2・3)。
    Ledgers,
    /// 全件の導出 (04 §4 の手順 4)。
    Derive,
    /// 区切りの鍵と単位の鍵を索引に合わせる (04 §4 の手順 5)。
    Index,
    /// プロファイル (04 §4 の手順 6)。
    Profile,
    /// 済まなかった整理の job (03 §7.3)。
    Cleanup,
    /// 自動の退避 (03 §7.1)。
    Backup,
    /// 学習の事例・見張り・評価 (13、v0.6)。
    Learning,
}

/// 前景の実行の終わり方 (07 §5 の終了コードの 0 と 1)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SleepOutcome {
    /// 残りが無くなった。
    Done,
    /// 利用者が止めた (書き終えたものは残っている)。
    Stopped,
    /// 手順の一部が終わらなかった (失敗して、まだ要る手順がある)。
    Failed,
    /// データ根の置き場所の空きが足りないので、手順を始めなかった・止めた (03 §8)。
    LowSpace,
}

/// 前景の実行のまとめ (07 §5: 区切りの数・作った台帳の数・生成トークン数・時間、残り)。件数と時間だけを持ち、
/// 本文と値は持たない (NFR-502)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SleepSummary {
    pub outcome: SleepOutcome,
    /// 区切りの呼び出し (B2) の要求を送った区切りの数。
    pub segments: u64,
    /// 書いた台帳の数 (止めて途中まで書いた `partial` を含む)。
    pub ledgers: u64,
    /// 書いた台帳の生成トークン数の合計。
    pub output_tokens: u64,
    pub elapsed_ms: u64,
    /// まだ要る手順 (終えたときに残っていたもの。区切りの呼び出しは [`Self::remaining_segments`] も見る)。
    pub remaining: Vec<SleepStep>,
    /// 呼び直すかの判定に当たる区切りの残りの数 (区切りの呼び出しを出せないときは `None`)。
    pub remaining_segments: Option<u64>,
    /// 区切りの呼び出しを出す先の状態 (止めている・点検を待っているなら、区切りは呼ばれない、06 §2.1)。
    pub memory: MemoryState,
    /// この実行で `failed` の台帳を書いた区切りの数 (理由の符号 (`unsendable`・`request_rejected`・
    /// `thinking_exhausted`・`server_error`・型が合わない `invalid`) と数の組。符号の順。v0.6、07 §5 の「呼ぶのをやめた
    /// 区切り」)。
    pub failed: Vec<(String, u64)>,
}

impl SleepSummary {
    /// `evorag sleep` の終了コード (07 §5): 残りが無くなったら 0、止めた・手順の一部が失敗したら 1。開くときの
    /// 失敗 (2・3・6) は前景の実行の前に決まるので、ここには無い。
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        match self.outcome {
            SleepOutcome::Done => 0,
            SleepOutcome::Stopped | SleepOutcome::Failed | SleepOutcome::LowSpace => 1,
        }
    }
}

/// 忘れるの選択 (04 §7.1 の確認の画面)。既定は [`ForgetOptions::default`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ForgetOptions {
    /// 出典の発話を伏せ字にする (既定)。偽なら事実だけを消し、選んだ範囲を想起での `[非表示]` にする。
    pub redact: bool,
    /// 同じ (主語, 属性) の置き換えの履歴の値もまとめて忘れる。
    pub history: bool,
    /// 同じ往復の応答の中で値の鍵が一致する範囲も伏せる (既定)。出典の発話の根拠の文の外の一致は `others` で伏せる
    /// (04 §7.3)。
    pub echo: bool,
    /// ほかのターンで値の鍵が一致する範囲も伏せる (出典の発話の根拠の文の外を含む、04 §7.1)。
    pub others: bool,
}

impl Default for ForgetOptions {
    fn default() -> Self {
        Self {
            redact: true,
            history: false,
            echo: true,
            others: false,
        }
    }
}

/// 忘れるの計画のハッシュ (04 §7.1 の「見本と計画」。16 進の文字列)。実行の命令に添える。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ForgetPlanHash(String);

impl ForgetPlanHash {
    pub fn new(hex: String) -> Self {
        Self(hex)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 利用者に示した、処分で消すもの (古い根と消しかけのファイルの一覧・外の退避) のハッシュ (03 §10.2 の「確かめた後の
/// 変化」)。処分の命令に添える。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OldRootHash(String);

impl OldRootHash {
    pub fn new(hex: String) -> Self {
        Self(hex)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 見本の 1 件: 伏せ字 (か `[非表示]`) にする範囲ごとの、前と後の 1 行 (範囲の前後 24 書記素、1 行 120 書記素まで、
/// 04 §7.1 の「見本の行」)。`Debug` は本文を出さない (ログに忘れる値を残さないため)。
#[derive(Clone, PartialEq, Eq)]
pub struct ForgetSample {
    pub turn: Id,
    pub role: Role,
    pub before: String,
    pub after: String,
    /// 「ほかのターン」の行 (`others` で足した範囲。根拠のターンの根拠の文の外を含む)。
    pub other: bool,
}

impl std::fmt::Debug for ForgetSample {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForgetSample")
            .field("turn", &self.turn)
            .field("role", &self.role)
            .field("before_len", &self.before.len())
            .field("after_len", &self.after.len())
            .field("other", &self.other)
            .finish()
    }
}

/// 忘れるの状態 (状態の行、04 §7.2・§7.8)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ForgetState {
    /// 忘れるの指示と合わないターンの数 (想起・裏の処理・書き出しに使わず、画面は本文を出さない)。
    pub mismatched: usize,
    /// ジャーナルに、伏せ字の前の行が残っている (書き直しの入れ替えに失敗した。sleep-time に試し直す)。
    pub journal_pending: bool,
    /// `memory.forget_key` が使えないので、鍵に頼る忘れるの当て直しを保留している。
    pub key_missing: bool,
}

/// 単位の主語 (04 §5.1)。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum UnitSubject {
    /// 利用者本人 (`self`)。
    User,
    /// 発話にある呼び名 (正規化 v1 の後)。
    Named(String),
}

/// 単位の時制 (04 §5.1)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnitTenseKind {
    Current,
    Past,
    Planned,
}

/// 一覧に示した行の状態の種類 (04 §7.1 の行の参照)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnitStatus {
    Live,
    Contested,
    Superseded,
}

/// (主語, 属性) の参照 (今の値が消えた属性・後継まで効く private の指示だけが残る属性の行、履歴の照会)。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct UnitGroupKey {
    pub subject: UnitSubject,
    pub attribute: String,
}

/// 忘れた事実の一覧の行の参照 (忘れるの指示の ID)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ForgottenRef {
    pub directive: Id,
}

/// private の効く範囲 (04 §7.5)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrivateScope {
    /// 指定した値と、同じ (主語, 属性) にあとで入る値 (既定)。
    Successors,
    /// この値だけ。
    ValueOnly,
}

/// 値が private である理由 (04 §7.5 の「private の理由の表示」)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivateCause {
    /// 利用者がこの値を選んだ。
    Chosen { scope: PrivateScope },
    /// 後継まで効く指示の後に言われた値。
    Successor,
    /// セッションの削除で後継でなくなったので、削除のときに足した指示。
    KeptAfterDelete,
}

/// 値の行の private の印。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivateInfo {
    /// 理由 (重ならない。表示の順)。
    pub causes: Vec<PrivateCause>,
    /// 効いている private の指示 (`/private off` で解くもの。ほかの行と共有していれば、確認の画面で示す)。
    pub directives: Vec<Id>,
}

/// private の履歴の値 1 つと、それに効いている private の指示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivateHistoryValue {
    pub value: String,
    pub directives: Vec<Id>,
}

// ---- 単位への統治の操作 (04 §7、07 §3。08 §2.6 の M5.4) ----
//
// v0.4 の事実の型 (`Fact*`) の一覧・操作の型は、旧エンジンと一緒に外した (M5.5)。値の型 (`UnitSubject`・
// `UnitStatus`・`UnitTenseKind`・`UnitGroupKey`・`PrivateInfo` など) は、単位の型が名前のまま使い回す。

/// 単位の層 (04 §5.1)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum UnitLayer {
    /// 置き換えのある事実。
    World,
    /// 出来事 (状態を持たない)。
    Episode,
}

/// 単位の属性 (04 §5.1)。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum UnitAspect {
    /// 辞書の属性の名前 (表示名は画面がカタログの表で引く)。
    Dict(String),
    /// 自由記述の属性 (正規化した名前。そのまま示す)。
    Free(String),
}

/// 単位の行の参照 (04 §7.1 の「番号」): 単位の ID と、指示と同じ鍵 (entity, 属性, 値の鍵) と、表示したときの状態の
/// 種類と時制。等しさは全部の項目で比べる (同じ値の出来事が日付で別の単位になるため)。根拠の増減・`against`・
/// `by`・private の印は持たない (変わったに数えない)。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct UnitRef {
    pub unit: Id,
    pub layer: UnitLayer,
    pub entity: UnitSubject,
    pub aspect: UnitAspect,
    /// 値の鍵 (64 桁の小文字の 16 進)。
    pub vk: String,
    /// 状態の種類 (出来事は `None`)。
    pub state: Option<UnitStatus>,
    pub tense: UnitTenseKind,
}

impl UnitRef {
    /// `/forget` を当てられる値の行か (04 §7.1: 今の値・`Contested` の値・自由記述の属性と出来事の単位。辞書の属性の
    /// 置き換えの履歴は「まとめて忘れる」で選ぶ)。
    #[must_use]
    pub fn forgettable(&self) -> bool {
        !(self.layer == UnitLayer::World
            && matches!(self.aspect, UnitAspect::Dict(_))
            && self.state == Some(UnitStatus::Superseded))
    }

    /// `/memory accept` を当てられるか (`Contested` の値だけ)。
    #[must_use]
    pub fn acceptable(&self) -> bool {
        self.state == Some(UnitStatus::Contested)
    }

    /// 選べる private の効く範囲 (04 §7.5: 「後継まで」は辞書の属性の `world` だけ)。
    #[must_use]
    pub fn private_scopes(&self) -> &'static [PrivateScope] {
        if self.layer == UnitLayer::World && matches!(self.aspect, UnitAspect::Dict(_)) {
            &[PrivateScope::Successors, PrivateScope::ValueOnly]
        } else {
            &[PrivateScope::ValueOnly]
        }
    }

    /// 置き換えの履歴を持ちうるか (辞書の属性の `world` だけ。`/memory history` と「まとめて忘れる」)。
    #[must_use]
    pub fn has_history(&self) -> bool {
        self.layer == UnitLayer::World && matches!(self.aspect, UnitAspect::Dict(_))
    }
}

/// 単位の日付の決め方 (04 §5.1 の `when` の `basis`)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitDateBasis {
    /// 発話に書いた日付。
    Stated,
    /// 相対の日付を発話のときから解いた。
    Relative,
    /// 発話のときの日付。
    Utterance,
    /// UTC からのずれが無いターンの日付 (日付がずれうる)。
    NoOffset,
}

/// 単位の日付 (出来事の行は日付で見分ける、07 §3)。`YYYY-MM-DD` の文字列。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitDate {
    pub from: Option<String>,
    pub to: Option<String>,
    pub basis: UnitDateBasis,
}

/// 単位の一覧の 1 行 (04 §7.1 の「番号を振る行」)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnitRow {
    /// 今の値・予定の値・`Contested` の値、自由記述の属性と出来事の単位。
    Value {
        key: UnitRef,
        value: String,
        when: Option<UnitDate>,
        private: Option<PrivateInfo>,
        /// `/memory pin` で固定した (導出の印 `pinned`、04 §5.8。v0.6)。画面は `[固定]` の印を付ける (07 §3)。
        pinned: bool,
    },
    /// 今の値が消えた属性 (04 §7.4)。履歴に届く。
    Vacant { group: UnitGroupKey },
    /// 値が 1 つも無く、後継まで効く private の指示だけが残る属性。
    RuleOnly {
        group: UnitGroupKey,
        directives: Vec<Id>,
    },
}

/// `/private off` の対象の行。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum UnitRowRef {
    Value(UnitRef),
    RuleOnly(UnitGroupKey),
}

/// (層, entity, 属性) ごとの行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitGroup {
    pub layer: UnitLayer,
    pub entity: UnitSubject,
    pub aspect: UnitAspect,
    /// 辞書の属性が多値か (自由記述の属性と出来事は偽)。
    pub multi: bool,
    pub rows: Vec<UnitRow>,
    /// 置き換えの履歴 (`Superseded`) の値の数 (辞書の属性の `world` だけ)。
    pub history: usize,
    /// 履歴の値のうち private のもの (`/private off` の確認で、一緒に印が外れる値を示す、04 §7.5)。
    pub private_history: Vec<PrivateHistoryValue>,
}

/// 単位の一覧の注記 (07 §3 の `/memory`)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitsNote {
    /// `memory.sleep_time = false`。
    SleepTimeOff,
    /// 点検で区切りの呼び出しを止めた (06 §3.3)。
    StoppedByProbe,
    /// `memory.forget_key` が使えない (03 §3.1.1)。単位への操作もできない。
    KeyUnavailable,
    /// 導出が今の入力で済んでいない (裏の処理で導き直す。行や private の印が変わりうる)。
    Deriving,
    /// `memory.priority = false` で、固定した行がある (固定は記録しているが効かない、07 §4.2。v0.6)。
    PriorityOff,
}

/// 取り込んだ古い根の状態 (04 §7.1 の「古い根の処分を先に求める」、03 §10.2)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OldRootState {
    /// `import-v04` で取り込んだ根ではない。
    NotImported,
    /// 古い根が残っている (最初の忘れると削除の前に処分を求める)。
    Kept(OldRootNotice),
    /// 処分した。
    Disposed,
}

/// 残っている古い根の知らせ (確認の画面に示す)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OldRootNotice {
    /// 古い根の場所。
    pub path: String,
    /// 取り込みで除いたターンの数 (`import.report`)。
    pub excluded_turns: usize,
    pub status: OldRootStatus,
    /// 退避の置き場所の、写しを修復しても読めない退避のパス (処分しても消さない。03 §10.2)。
    pub unreadable_backups: Vec<String>,
    /// [`OldRootStatus::Blocked`] の理由と、次にすること (ほかの状態では空)。
    pub reasons: Vec<Message>,
    /// 示したもののハッシュ ([`Command::DisposeOldRoot`] に添える)。調べていない知らせ (忘れるの見本のもの) と、処分
    /// できないときは `None` (処分を送れない)。
    pub seen: Option<OldRootHash>,
    /// 設定 `storage.backup_dir` (外の退避の置き場所)。
    pub backup_dir: Option<String>,
    /// 外の退避の置き場所の、一緒に消す古い根の退避のパス。
    pub outside_backups: Vec<String>,
    /// 古い根と消しかけの中の DB (退避と `broken/`)。
    pub inside: OldRootInside,
}

/// 古い根と消しかけの中の DB (退避と `broken/`) の数。どの根のものでも、一緒に消える (03 §10.2 の「中の退避」)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OldRootInside {
    pub count: u32,
    /// そのうち、別の ID のものか ID を読めないもの。
    pub others: u32,
    /// 古い根と同じ ID の退避 (外の置き場所のものを含む) のうち、取り込みより新しいもの。
    pub newer: u32,
}

/// 古い根を処分できるか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OldRootStatus {
    /// 取り込んだときのまま。処分できる。
    Disposable,
    /// 途中で止まった処分 (`*.deleting-*`) の続き。
    Resume,
    /// 取り込みの後に v0.4 で記録 (会話・操作・設定など) を足した (03 §10.2 の手順の (0))。その記録は今の根に
    /// 入っていないので、処分で消えることを示し、重ねて確かめてから処分する ([`Command::DisposeOldRoot`] の
    /// `discard_added`)。開いただけ (ジャーナルが同じ) なら [`Self::Disposable`]。
    Changed { added: OldRootAdded },
    /// 古い根が見つからない (処分の確認を言い替えて求め直す)。
    Missing,
    /// 処分できない (別の根・ほかのプログラムが開いているなど)。理由と次にすることは [`OldRootNotice::reasons`]。
    /// 画面は問いを開いたまま、照会し直せるようにする (03 §10.2 の「古い根の読み方」)。
    Blocked,
}

/// 取り込みの後に古い根へ足した記録の数 (03 §10.2 の「足したかの判定」)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OldRootLines {
    /// 増えたジャーナルの行の数 (書きかけの末尾の行と書き直しの一時のファイルは、合わせて 1 と数える)。
    Count(u64),
    /// 古い根の DB の連番が取り込みのときより減っていて、数えられない。
    WentBack,
    /// 古い根の DB が無い・壊れていて、数えられない。
    NoDatabase,
    /// 古い根のジャーナルが無い・読めないので、数えられない。
    NoJournal,
    /// 古い根そのものより新しい (か読めない) 古い根の退避があり、そこにだけある記録を数えられない。
    NewerBackup,
    /// 古い根が見つからず、一緒に消す外の退避に、取り込みより新しいものか読めないものがある。
    MissingRoot,
}

/// 取り込みの後に古い根へ足した記録の様子 (03 §10.2 の「足したかの判定」)。処分の確かめに添え、処分の直前に調べ直した
/// ものと組で比べる (同じ数のまま中身が変わったものを、確かめずに消さないため)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OldRootAdded {
    pub lines: OldRootLines,
    /// 古い根の最も大きい連番 (DB の `journal.last_seq` とジャーナルのファイルの大きい方。読めない方は見ない)。
    pub last_seq: u64,
    /// 書きかけの末尾の行か、書き直しの一時のファイルがある。
    pub unfinished: bool,
    /// 今の根に無く、古い根にだけある会話と操作の記録 (セッション・ターン・指示) の数 (03 §10.2 の「古い根にだけある会話」。
    /// 取り込みの後に足したものは `lines` で数え、ここには入れない)。
    pub only_here: u32,
}

impl OldRootAdded {
    /// 足した記録 (と、古い根にだけある会話) も消すことを確かめるときに打たせる語 (増えた行の数と会話の記録の数の和。行を
    /// 数えられなければ `discard`)。CLI と画面で同じ。
    #[must_use]
    pub fn confirm_word(&self) -> String {
        match self.lines {
            OldRootLines::Count(n) => n.saturating_add(self.only_here.into()).to_string(),
            OldRootLines::WentBack
            | OldRootLines::NoDatabase
            | OldRootLines::NoJournal
            | OldRootLines::NewerBackup
            | OldRootLines::MissingRoot => "discard".to_owned(),
        }
    }

    /// 打った `typed` が [`OldRootAdded::confirm_word`] か (前後の空白を除き、全角の英数字を半角にそろえて比べる)。
    #[must_use]
    pub fn confirmed_by(&self, typed: &str) -> bool {
        let typed: String = typed.trim().chars().map(crate::half_width).collect();
        typed == self.confirm_word()
    }
}

/// 単位の一覧 (`/memory`、04 §7.1)。データ根の全体のもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitList {
    /// 辞書の属性の組 (属性の一覧の順 → entity (`self` が先) の順)、自由記述の属性 (entity → 属性の名前の順)、
    /// 出来事 (日付の新しい順)。
    pub groups: Vec<UnitGroup>,
    pub notes: Vec<UnitsNote>,
    /// まだ台帳の無い区切りの数 (裏の処理で単位が増えうる)。
    pub pending_segments: usize,
    pub old_root: OldRootState,
    /// どの単位にも当たらなかった取り込みの private の指示の数 (04 §7.5 の「取り込んだ指示の位置」。`import-v04` で
    /// 作った根で、取り込みの後の導出を済ませたときだけ数える。ほかは 0)。利用者が `/private` で private にし直す
    /// ための知らせ。
    pub unmatched_imported_privates: usize,
    /// 予定・最近の話題・目次 (07 §3 の「目次と予定と最近の話題」、v0.6 の根だけ。ほかは `None`)。
    pub outline: Option<MemoryOutline>,
}

// ---- 記憶の整理の表示 (04 §5.7、07 §3。08 の M6.5) ----

/// 話題の群の目次の 1 行 (07 §3 の「目次」)。値と本文は持たない (見出しは LLM の選んだ短い名前で、関門と導出の
/// 時点のふるいを通したもの)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicEntry {
    /// 群の ID (`/memory topic` と `/memory timeline` の `T` の番号が指す)。
    pub id: Id,
    /// 見出し。無い・ふるいで落ちた・`memory.topic_titles = false` のときは `None` (「(見出しなし)」と核で示す)。
    pub title: Option<String>,
    /// 群の核の最初の単位の entity と属性 (見出しが無いときに示す)。読めなければ `None`。
    pub core: Option<(UnitSubject, UnitAspect)>,
    /// 群の期間 (`YYYY-MM-DD`。日付のある単位が無ければ `None`)。
    pub from: Option<String>,
    pub to: Option<String>,
    /// 群の単位の数 (今あり private でないもの) と、セッションの数。
    pub units: usize,
    pub sessions: usize,
}

/// 目次と最近の話題 (07 §3)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutlineTopics {
    /// 整理を切っている (`memory.organize = false`)。1 行で示す。
    Off,
    /// 目次 (最後の活動の新しい順、`T1` から) と、そのうち最近の話題の位置 (新しい順、5 件まで)。
    Listed {
        topics: Vec<TopicEntry>,
        recent: Vec<usize>,
    },
}

/// `/memory` の頭の予定・最近の話題・目次 (07 §3、v0.6)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryOutline {
    /// 予定 (private でない、時制が予定の単位のうち、日付が今日以降か日付の無いもの。日付の順で日付なしは後ろ、
    /// 10 件まで)。単位の一覧の行を参照で指す (同じ単位には同じ `F` の番号を振る)。
    pub schedule: Vec<UnitRef>,
    /// 予定のうち示さなかった件数。
    pub schedule_more: usize,
    pub topics: OutlineTopics,
}

/// 時系列と話題の群の窓の、単位の 1 行 (07 §3。単位の一覧と同じ行の形)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitLine {
    pub key: UnitRef,
    pub value: String,
    pub when: Option<UnitDate>,
    pub private: bool,
    /// `/memory pin` の印 (04 §5.8)。
    pub pinned: bool,
    /// `world` の `Superseded` の単位の終わり (単位の `state_at`)。
    pub ended_at: Option<Timestamp>,
    /// 根拠のセッションの題名 (残っているもの、根拠の順に重ねずに)。
    pub sessions: Vec<String>,
}

/// 開いた話題の群 (`/memory topic`、07 §3): 見出しの LLM が選んだ代表の単位を先に、残りを日付の順に。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicView {
    pub entry: TopicEntry,
    pub picks: Vec<UnitLine>,
    pub rest: Vec<UnitLine>,
}

/// 時系列の絞り (`/memory timeline [<entity> | <T番号>]`)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimelineScope {
    All,
    /// 打った entity の名前 (単位の一覧に出る表記。コアが正規化して比べる)。
    Entity(String),
    /// 話題の群の ID (目次の `T` の番号)。
    Topic(Id),
}

/// 時系列の答え (`/memory timeline`、07 §3)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Timeline {
    /// 日付の古い順の行と、日付が無くて並べなかった単位の数、上限 (200 件) を超えて示さなかった数。
    Rows {
        rows: Vec<UnitLine>,
        undated: usize,
        more: usize,
    },
    /// 合う entity が 2 つ以上ある (候補を示して選ばせる)。
    Candidates(Vec<UnitSubject>),
    /// 合う entity が無い。
    NoEntity,
    /// 群が無い (作り直しで変わった。目次を出し直す)。
    NoTopic,
    /// 整理を切っているので、`T` の番号で絞れない。
    OrganizeOff,
    /// 単位を読めない (`memory.forget_key` が使えないなど)。
    Unavailable,
}

/// 置き換えの履歴の 1 件 (`/memory history`)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitHistoryRow {
    /// 状態は `Superseded`。
    pub key: UnitRef,
    pub value: String,
    /// 置き換えた・終えた出来事の時刻 (単位の `state_at`)。
    pub superseded_at: Option<Timestamp>,
    pub private: bool,
}

/// (entity, 辞書の属性) の置き換えの履歴 (新しい順)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitHistory {
    pub group: UnitGroupKey,
    pub multi: bool,
    pub items: Vec<UnitHistoryRow>,
}

/// 忘れた単位の一覧の属性 (自由記述の属性の指示は属性の鍵しか持たないので、名前を示さない、04 §7.5)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForgottenAspect {
    Dict(String),
    Free,
}

/// 忘れた単位の一覧の 1 件 (`/memory forgotten`、値は持たない、04 §7.5)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgottenUnit {
    pub target: ForgottenRef,
    /// 指示の entity (無い指示は `None`)。
    pub entity: Option<UnitSubject>,
    pub aspect: Option<ForgottenAspect>,
    /// 忘れた日時。
    pub at: Timestamp,
    /// 出典の発話を伏せ字にしたか。
    pub redacted: bool,
    /// 根拠のセッションの題名 (残っているもの)。
    pub sessions: Vec<String>,
    /// 消えた根拠のターンの数。
    pub deleted_turns: usize,
}

/// 見本に示す単位 1 つ (忘れる単位・影響するほかの単位)。`Debug` は値を出さない。
#[derive(Clone, PartialEq, Eq)]
pub struct UnitLabel {
    pub key: UnitRef,
    pub value: String,
}

impl std::fmt::Debug for UnitLabel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UnitLabel")
            .field("key", &self.key)
            .field("value_len", &self.value.len())
            .finish()
    }
}

/// 単位の忘れるを中止する理由 (04 §7.1 の「中止」と「計画の細目」。当たったものをすべて決まった順で返す)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitForgetWarning {
    /// 伏せ字にするターンが読めない。
    UnreadableTurn(Id),
    /// 忘れる単位の根拠の改訂の番号が、今のターンと合わない。
    StaleAnchor(Id),
    /// 伏せ字にする範囲の本文が、忘れる値の鍵と合わない。
    ValueMismatch(Id),
    /// 根拠の文に値の跡がまったく無い (F11。伏せ字にするときだけ)。
    NoTrace(Id),
}

/// 単位の忘れるの見本 (04 §7.1 の「見本と計画」)。値は見本の本文と単位の札の中にだけある。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitForgetPreview {
    pub target: UnitRef,
    /// 見本を作った選択 (画面は、今の選択と同じ見本だけを使う)。
    pub options: ForgetOptions,
    /// 伏せ字 (か `[非表示]`) にするターンの見本 (ターンの順)。
    pub samples: Vec<ForgetSample>,
    /// 忘れる単位 (同じ entity の同値類で、値の鍵が当たるもの。まとめる履歴を含む)。
    pub forgotten: Vec<UnitLabel>,
    /// まとめて忘れられる履歴の値の数 (選んでいなくても数える)。
    pub history_values: usize,
    /// 影響するほかの単位 (導き直すと消える、04 §7.1)。
    pub affected: Vec<UnitLabel>,
    /// 繰り上がる行 (忘れると今の値になる単位。v0.6、04 §7.1 の「繰り上がる行」)。
    pub rising: Vec<UnitLabel>,
    /// 「ほかのターン」の範囲の数 (`others` を選んだとき。行は `samples` に最初の 5 行だけを入れる)。
    pub others: ForgetOthers,
    /// 根拠の文を伏せ字にしない出典のターン (書記素の境界で切り出せない・すでに伏せ字の印を含む)。`others` を
    /// 選んだときは、根拠の文の外の一致を伏せることがある (その行は「ほかのターン」の行に入る)。
    pub unredacted_sources: Vec<Id>,
    /// 探さずに飛ばした読めないターンの数 (応答を含む)。
    pub skipped_unreadable: usize,
    /// 古い根が残っていれば、その知らせ (実行の前に処分を求める)。
    pub old_root: Option<OldRootNotice>,
    /// 実行できる計画のハッシュ。中止に当たれば、その理由のすべて (計画は無い)。
    pub plan: Result<ForgetPlanHash, Vec<UnitForgetWarning>>,
}

/// 見本の「ほかのターン」の数 (04 §7.1 の「見本の行」)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ForgetOthers {
    /// 範囲を足したターンの数。
    pub turns: usize,
    /// 範囲 (行) の数。
    pub matches: usize,
    /// 見本に入れなかった行の数 (最初の 5 行の後の残り)。
    pub more: usize,
    /// 値の一致の位置を確かめられず、その一致を伏せないターンの数 (本文に残る。04 §7.1 の作りの細目 (M6.7))。
    pub unplaced: usize,
}

/// 単位への操作 (結果の知らせを選ぶため)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitOp {
    Private,
    PrivateOff,
    Accept,
    Revert,
    Unblock,
    /// `/memory pin` (v0.6)。
    Pin,
    /// `/memory pin off` (v0.6)。
    PinOff,
}

/// 答え方の既定の項目 (07 §3)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StyleItem {
    Language,
    Length,
    Format,
}

impl StyleItem {
    pub const ALL: [StyleItem; 3] = [StyleItem::Language, StyleItem::Length, StyleItem::Format];

    /// `/style <項目>` の名前。
    pub fn as_str(self) -> &'static str {
        match self {
            StyleItem::Language => "language",
            StyleItem::Length => "length",
            StyleItem::Format => "format",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|i| i.as_str() == s)
    }

    /// 選べる値 (先頭が既定の `auto`)。
    pub fn choices(self) -> &'static [&'static str] {
        match self {
            StyleItem::Language => &["auto", "ja", "en"],
            StyleItem::Length => &["auto", "short", "long"],
            StyleItem::Format => &["auto", "plain", "structured"],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    System,
}

/// ターンの状態 (03 §3.3)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnStatus {
    /// 発話: 応答をまだ書いていない (起動したときにこのままなら「応答なし」)。
    Pending,
    /// 発話: 応答を書いた。
    Confirmed,
    Completed,
    Interrupted,
    Failed,
}

/// 1 つの役割の、記録したモデルと繋がっているモデル (ファイル名と model_key、06 §3.1)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRoleInfo {
    /// `chat`・`embed`・`rerank`。
    pub role: String,
    pub recorded: Option<(String, String)>,
    pub connected: Option<(String, String)>,
    pub status: RoleStatus,
}

/// 役割の状態 (06 §3)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleStatus {
    /// 設定していない (その役割は無いものとして縮退する)。
    Unset,
    /// 繋がらない。繋がるまで使わず、ときどき試す (06 §3 の表)。
    Waiting,
    /// 記録と同じモデルで、使える。
    Ready,
    /// 記録と違うモデル。使わない (`evorag setup` で切り替える)。
    Mismatch,
}

/// `memory` の役割で、区切りの呼び出し (B2) をどう行うか (06 §2.1。状態の行と `evorag doctor`)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryState {
    /// `llm.memory` を設定していない: chat のサーバとモデルで呼ぶ (既定)。
    SameAsChat,
    /// 設定した memory のサーバとモデルで呼ぶ。
    Own,
    /// 設定した memory を使えないので、chat のサーバとモデルで呼ぶ (縮退)。
    Fallback(MemoryFallback),
    /// chat でも呼べない (chat の点検に通らない) ので、区切りの呼び出しを止めている。会話は続く。
    Stopped,
}

/// memory の役割を使えない理由 (06 §2.1・§3 の表)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryFallback {
    /// memory のサーバに繋がらない (30 秒ごとに試す)。
    Waiting,
    /// 記録と違うモデル (`evorag setup` で切り替える)。
    Mismatch,
    /// モデルの性質の点検 (06 §3.3) に通らない。
    ProbeFailed,
}

/// 裏の処理の状態 (07 §2.1 の状態の行、04 §4)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundState {
    /// 待機中 (操作の無い時間を待っている、または要る手順が無い)。
    Idle,
    /// 整理中 (手順が動いている)。
    Working,
    /// 電池のため休止 (`memory.on_battery = "stop"`)。
    PausedBattery,
    /// 空きが足りないので休止 (03 §8)。
    PausedLowSpace,
    /// 設定で切っている (`memory.sleep_time = false`)。
    Off,
}

/// 想起の状態 (07 §2.1 の状態の行の「想起」の欄、05 §3.5)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecallState {
    /// リランカーと、合格したしきい値がある。
    Standard,
    /// リランカーが無い・使えない (語彙の規則などで動く)。
    Simple,
    /// 埋め込みを作り直している (進み具合の百分率)。その間は語彙の候補とリランクで答える (FR-410)。
    Rebuilding { percent: u8 },
    /// リランカーはあるが、しきい値が無い (自動では添えず、候補だけを出す)。
    CandidatesOnly {
        /// 較正の途中。
        calibrating: bool,
        /// 較正に落ちた (`evorag setup` で別のリランカーを勧める)。
        failed: bool,
    },
}

/// 読み取り用のセッション。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionView {
    pub id: Id,
    pub title: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// 読み取り用のターン。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnView {
    pub id: Id,
    pub session: Id,
    pub role: Role,
    pub status: TurnStatus,
    pub text: String,
    pub model_key: Option<String>,
    pub reply_to: Option<Id>,
    pub created_at: Timestamp,
    /// 添えた以前の会話の出典の数 (FR-110)。
    pub sources: usize,
    /// 出典の番号の始まり (セッションの通し番号、05 §5.1)。応答の `[source_base]` から
    /// `[source_base + sources - 1]` までが、この応答で添えた出典。
    pub source_base: usize,
    /// 候補の帯 (05 §3.4・§5.2)。同じセッションで「無関係」の印を付けた往復は除く。
    pub band: Vec<BandItem>,
    /// 帯が「近い記録 (自動では添えていません)」(しきい値が無いとき、05 §3.5 の `no_threshold`)。
    pub band_nearby: bool,
    /// この応答で「無関係」の印を付けた往復 (出典・帯の代表のターン)。
    pub irrelevant: Vec<Id>,
    /// 伏せ字と `[非表示]` の印の範囲 (04 §7.3 の「画面への印の範囲」。始まりの順、重ならない)。
    pub marks: Vec<TurnMark>,
    /// 本文が忘れるの指示と合わないので、本文を確かめられない (04 §7.2 の「合わないターン」)。`text` は空。
    /// 画面は本文の代わりに、確かめられないことを示す。
    pub unverified: bool,
}

/// 画面への印 1 つ (04 §7.3)。範囲は今の本文の UTF-8 のバイト位置で、書記素の境界にある。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnMark {
    pub range: std::ops::Range<usize>,
    pub kind: TurnMarkKind,
}

/// 印の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnMarkKind {
    /// 本文のその範囲が、すでに伏せ字の印の文字列。そのまま見分けられる表示で出す。
    Redacted,
    /// 本文には値が残っている。画面は、その範囲を `[非表示]` の印に置き換えて出す。
    Hidden,
}

/// 帯の 1 件 (05 §5.2): セッション名・日時・利用者の発話の冒頭。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BandItem {
    /// 往復を代表するターン。
    pub target: Id,
    pub title: String,
    pub at: Timestamp,
    /// 利用者の発話の冒頭 (1 行、30 文字ほど)。
    pub head: String,
}

/// `/memory` の 1 件の置き場所 (しきい値との関係、07 §3)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryPlace {
    /// 添えた。
    Attached,
    /// 候補の帯 (しきい値の少し下)。
    Band,
    /// 帯より下 (リランクしたが使わなかった)。
    Below,
}

/// `/memory` の、直前の応答の往復 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryItem {
    /// 往復を代表するターン。
    pub target: Id,
    pub place: MemoryPlace,
    /// 添えた往復の出典の番号 (セッションの通し番号)。
    pub n: Option<u32>,
    pub title: String,
    /// 利用者の発話の冒頭 (1 行、30 文字ほど)。
    pub head: String,
    /// リランクの生の値と、しきい値からの差 (どちらも 1000 倍した整数。リランクしていなければ無い。
    /// 差は、応答のときのしきい値の記録が今も使えるときだけ)。
    pub score_milli: Option<i32>,
    pub delta_milli: Option<i32>,
}

/// `/memory` の、このセッションの出典 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemorySource {
    pub n: u32,
    pub title: String,
    pub head: String,
}

/// `/memory` の答え (FR-310、07 §3)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryReport {
    /// 直前の応答 (このセッションにまだ応答が無ければ `None`)。
    pub answer: Option<Id>,
    /// リランクした往復 (値の高い順)。リランクしていなければ、添えた往復と帯。
    pub items: Vec<MemoryItem>,
    /// 縮退の理由 (05 §3.5 の名前)。
    pub degraded: Vec<String>,
    /// 今の想起の状態 (次にすることを示すため)。
    pub recall: RecallState,
    /// このセッションの出典の番号と往復 (番号の順)。
    pub sources: Vec<MemorySource>,
}

/// イベント (コア → 画面)。順序を保つ 1 本の流れで届く (02 §3 の決めごと 4)。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Event {
    /// セッションを開いた (作ったときも)。今までのターンを元の順に持つ。
    SessionOpened {
        session: SessionView,
        turns: Vec<TurnView>,
        /// この版では読めなかったターンの数 (新しい版が書いた記録。消さずに残っている、
        /// 03 §4.2 の規則 11)。`turns` には入らない。
        unreadable: usize,
    },
    /// 発話を保存した (この後で LLM に送る)。
    UserTurnSaved { turn: TurnView },
    /// 発話を保存できなかったので送らなかった。`text` は入力欄に戻す (04 §3 の 1)。`long_inputs` は送られた
    /// 長い一度の入力の範囲 (`Send` のまま)。画面は本文と一緒に入力欄に戻す (04 §5.2 の「入力欄で追う」)。
    SendRejected {
        text: String,
        long_inputs: Vec<std::ops::Range<usize>>,
        error: Message,
    },
    /// 応答の生成を始めた。
    ResponseStarted { reply_to: Id },
    /// 応答の本文の断片。
    Token { reply_to: Id, text: String },
    /// モデルが思考している (本文の前。思考の本文は届けない、07 §2.2)。
    Thinking { reply_to: Id },
    /// 応答が終わった (完了・中断・失敗)。`notice` は中断・失敗の理由。
    ResponseFinished {
        turn: TurnView,
        notice: Option<Message>,
    },
    /// 命令を実行できなかった (状態は変わっていない)。
    Rejected { error: Message },
    /// セッションを改名した。
    SessionRenamed { session: SessionView },
    /// セッションを消した。開いているセッションは無くなる。
    SessionDeleted { id: Id },
    /// 評価を記録した。
    Rated { good: bool },
    /// このセッションでメモリを添えるか (`/sources` の答え)。
    SourcesInfo { memory: bool },
    /// 出典の詳細 (FR-110)。
    SourceDetail {
        /// 出典の番号。帯の往復なら 0。
        n: usize,
        /// 問いの応答のターンと、往復を代表するターン (「無関係」の印の対象)。
        answer: Id,
        target: Id,
        /// 「無関係」の印が付いている。
        irrelevant: bool,
        /// 出典のセッションの名前。
        title: String,
        /// 出典の最初のターンの時刻。
        at: Timestamp,
        /// 出典のターン (役割と本文)。
        lines: Vec<(Role, String)>,
    },
    /// 役割ごとの、記録したモデルと繋がっているモデル (`/model` の答え、v0.2 は表示だけ、FR-108)。
    ModelInfo {
        roles: Vec<ModelRoleInfo>,
        /// 応答のモデルのスロットごとの文脈の長さ。
        n_ctx: u32,
    },
    /// 裏の処理 (退避・退避の整理) を止めた (空きの不足など、03 §8)。会話は続けられる。
    BackgroundPaused { reason: Message },
    /// `/memory` の答え (FR-310)。
    MemoryInfo { report: MemoryReport },
    /// 答え方の既定 (`/style` の答え)。`values` は `StyleItem::ALL` の順の値。`changed` は、
    /// この命令で変えたか (変えたら、次の応答は始まるまで少し長くかかる、07 §3)。
    StyleInfo { values: [String; 3], changed: bool },
    /// 「無関係」の印を付けた・取り消した (05 §5.2)。
    IrrelevantChanged {
        answer: Id,
        target: Id,
        irrelevant: bool,
    },
    /// 裏の処理の状態が変わった (04 §4)。
    BackgroundState { state: BackgroundState },
    /// 残っている裏の処理の手順の数 (状態の行、07 §2.1、v0.4)。変わったときだけ届く。
    ///
    /// `segments` は、区切りの呼び出しの手順が残っているときの、残りの区切りの数 (v0.5。`evorag sleep` の
    /// [`SleepSummary::remaining_segments`] と同じ数え方)。区切りの呼び出しが残っていない・数えられない・呼び出しを
    /// 止めているときは `None` (0 は送らない)。
    BackgroundPending { steps: u32, segments: Option<u32> },
    /// 想起の状態が変わった (較正が終わった、リランカーが繋がった、05 §3.7)。
    RecallStatus { state: RecallState },
    /// モデルの性質の点検が終わり、使えない機能が見つかった (06 §3.3)。
    ProbeIssues {
        role: String,
        /// 思考を切れない。
        thinking_not_off: bool,
        /// 型縛りの出力が空、または型に合わない (型縛りの補助の呼び出しを止める)。
        structured_broken: bool,
    },
    /// 1 回の裏の処理で事実が増えた・置き換わった・矛盾になった (04 §5.2.1・§5.3 の「知らせ」)。
    /// 件数だけを持ち、値は持たない。
    FactsChanged {
        added: usize,
        replaced: usize,
        contested: usize,
    },
    /// embed・rerank の役割の状態が変わった (繋がった、記録と違った、記録した、06 §3)。
    RoleChanged {
        info: ModelRoleInfo,
        /// この変化でモデルを初めて記録した。
        recorded_now: bool,
    },
    /// memory の役割の状態が変わった (縮退に入った・戻った・区切りの呼び出しを止めた、06 §2.1)。
    MemoryRole {
        state: MemoryState,
        /// モデルの点検の結果で変わった (使えない機能は `ProbeIssues` で知らせ済み。画面は知らせを重ねない)。
        by_probe: bool,
    },
    /// 開いているセッションのターンに、伏せ字か `[非表示]` の範囲ができた (04 §7.3)。`turns` は読み直したターン
    /// (印の範囲と帯を持つ。伏せたターンと、帯に伏せたターンを含む応答)。画面は同じ ID のターンを置き換えて
    /// 描き直す。
    TurnsRedacted { session: Id, turns: Vec<TurnView> },
    /// 忘れるの状態が変わった (合わないターン・ジャーナルの書き直しの残り、04 §7.2・§7.8)。
    ForgetState { state: ForgetState },
    /// `broken/` の置き場所 (フォルダ) を消した (`DiscardBroken` の答え)。`failed` は消せなかった数。
    BrokenDiscarded { removed: usize, failed: usize },
    /// 単位の一覧 (`ShowUnits` の答え)。
    UnitsInfo { list: UnitList },
    /// 置き換えの履歴 (`ShowUnitHistory` の答え)。
    UnitHistoryInfo { history: UnitHistory },
    /// 忘れた単位の一覧 (`ShowForgottenUnits` の答え)。
    ForgottenUnitsInfo { items: Vec<ForgottenUnit> },
    /// 話題の群 (`ShowTopic` の答え)。群が無くなっていれば `topic` は `None`。`list` は同じ読み取りで作った単位の
    /// 一覧 (行の `F` の番号は、この一覧に結び付く、07 §3)。
    TopicInfo {
        topic: Option<TopicView>,
        list: Option<UnitList>,
    },
    /// 時系列 (`ShowTimeline` の答え)。`list` は [`Event::TopicInfo`] と同じ。
    TimelineInfo {
        timeline: Timeline,
        list: Option<UnitList>,
    },
    /// 単位への操作をした。`list` は操作の後の一覧 (前の番号は使えなくなる)。`slow_next_turn` は、次の応答の前に
    /// プロファイルを作り直すので、始まるまで少し長くかかるか (04 §5.4)。
    UnitsUpdated {
        op: UnitOp,
        list: UnitList,
        slow_next_turn: bool,
    },
    /// 単位への操作をしなかった。指した行が変わっていたときは、同じ読み取りで作った新しい一覧を持つ (04 §7.1。
    /// 「一覧が更新されました」)。
    UnitOpRejected {
        error: Message,
        list: Option<UnitList>,
    },
    /// 単位の忘れるの見本 (`PreviewUnitForget` の答え)。
    UnitForgetPreviewInfo { preview: UnitForgetPreview },
    /// 単位を忘れた (`ForgetUnit`)。`list` は操作の後の一覧 (前の番号は使えなくなる。読み直せなければ `None`:
    /// 忘れるは済んでいる)。`redacted` は伏せ字か `[非表示]` の範囲を足したターンの数。`journal_pending` は、
    /// ジャーナルの書き直しが済んでいない (sleep-time に試し直す、04 §7.8)。`broken` は `broken/` に残っている
    /// 壊れた DB の置き場所 (`broken/<日時>/` のフォルダ) の数 (消すかを尋ねる、04 §7.2)。`slow_next_turn` は、
    /// 次の応答の前にプロファイルを作り直すので、始まるまで少し長くかかるか (04 §5.4)。
    UnitForgotten {
        list: Option<UnitList>,
        redacted: usize,
        journal_pending: bool,
        broken: usize,
        slow_next_turn: bool,
    },
    /// 単位の忘れるの見本を作れなかった・実行しなかった。計画が変わったときは新しい見本を、指した行が変わって
    /// いたときは新しい一覧を持つ。
    UnitForgetRejected {
        error: Message,
        preview: Option<Box<UnitForgetPreview>>,
        list: Option<UnitList>,
    },
    /// 取り込んだ古い根の状態 (`ShowOldRoot` の答え)。
    OldRootInfo { state: OldRootState },
    /// 古い根を処分した (`DisposeOldRoot` の答え)。`missing` は、古い根も消しかけも見つからなかった (フォルダは消して
    /// いない)。`backups` は一緒に消した古い根の退避の数。`unreadable` は、
    /// 退避の置き場所の、写しを修復しても読めない (どの根のものか分からないので消さなかった) 退避のパス (03 §10.2)。
    OldRootDisposed {
        missing: bool,
        backups: usize,
        unreadable: Vec<String>,
    },
    /// 古い根を処分しなかった (変わっていた・見つからない・消せない)。理由の文は件数や場所を引数に持つ。
    OldRootRejected { error: Message, state: OldRootState },
    /// 前景の実行 (`Command::Sleep`) の進み具合。手順を始めたときと、区切りを 1 つ呼び終えたときに届く。
    /// `remaining` は手順の残りの件数 (区切りの呼び出しは残りの区切りの数、埋め込みは残りのチャンクの数。数えない
    /// 手順は `None`)。`steps` は残っている手順の数、`elapsed_ms` は始めてからの時間。件数だけを持ち、本文と値は
    /// 持たない (NFR-502)。
    SleepProgress {
        step: SleepStep,
        remaining: Option<u64>,
        steps: u32,
        elapsed_ms: u64,
    },
    /// 前景の実行を終えた (残りが無くなった・止めた・一部が失敗した)。
    SleepFinished { summary: SleepSummary },
    /// 学習の一覧 (`ShowLearned` の答え)。
    LearnedInfo { list: LearnedList },
    /// 学習の操作をした (`ApproveLearned`・`RejectLearned`・`RollbackLearned`)。`list` は操作の後の一覧 (前の番号は
    /// 使えなくなる)。
    LearnedUpdated { op: LearnedOp, list: LearnedList },
    /// 学習の操作をしなかった (切っている・見張りの間・候補が古い・番号の指す記録が無い)。`list` は今の一覧。
    LearnedRejected {
        error: Message,
        list: Option<LearnedList>,
    },
    /// 承認待ちの候補の数 (状態の行の `学習: 確認待ち N`、07 §2.1)。起動の後と、数が変わったときに届く。
    /// `learning.enabled = false` のときは 0。
    LearningPending { count: u32 },
    /// 評価を通った候補ができた (通知の欄に 1 行、07 §2.1)。
    LearningCandidate { stage: LearnedStage },
    /// 採用を自動で戻した (見張りの悪化・確かめ直しに落ちた、13 §5.5・§8.3)。`reason` は理由の符号
    /// ([`LearnedRollback::reason`] と同じ)。本文と値は持たない。
    LearningRolledBack {
        stage: LearnedStage,
        reason: Option<String>,
    },
}

// ---- 学習 (13、07 §3 の `/learned`。08 の M6.8) ----

/// 学習の段 (13 §7)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LearnedStage {
    /// 段 1: 想起の数値。
    Recall,
    /// 段 2: 変種。
    Variant,
    /// 段 3: 辞書の写し。
    Dictionary,
    /// 段 3: entity の別名。
    EntityAlias,
    /// 問いの分析の語。
    QueryWords,
    /// 知らない段 (後の版の記録。名前のまま示す)。
    Other(String),
}

/// 変わるもの 1 つ (前 → 後)。段 1 は数値 (`threshold`・`floor`) を、小数 3 桁の文字列で持つ (`Eq` のため)。値は
/// 利用者の本文を含まない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearnedChange {
    /// 名前 (段 1 は `threshold`・`floor`)。
    pub name: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// 評価の根拠 (13 §6.3)。件数と検定の結果だけを持つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearnedEvidence {
    /// 保留の切片の件数。
    pub cases: u32,
    /// 良くなった・悪くなった事例の数。
    pub improved: Option<u32>,
    pub worsened: Option<u32>,
    /// 対の検定の p (小数 3 桁の文字列)。
    pub p: Option<String>,
    /// 誤った採用の率の見積もり (小数 3 桁の文字列)。
    pub false_rate: Option<String>,
}

/// 承認待ちの候補 1 つ (`L` の番号)。段 3 の変わるものは、`name` が `aspect` (自由記述の属性 → 辞書の属性) か
/// `entity` (別名 → まとめた後の呼び名) で、語は鍵に当たる今の単位から引く (当たらなければ `None`。画面は「忘れたか
/// 消えた呼び名」と示す、13 §6.2)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearnedCandidate {
    /// 評価の記録の ID (段 1・段 2) か、候補 (`learned`) の ID (段 3)。`ApproveLearned`・`RejectLearned` に渡す。
    pub id: Id,
    pub stage: LearnedStage,
    pub changes: Vec<LearnedChange>,
    pub evidence: LearnedEvidence,
    /// 作った日時。
    pub at: Timestamp,
}

/// 見張りの進み具合 (13 §5.5)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LearnedWatch {
    /// 期間に入った Fire した応答の数と、要る数。
    pub fires: u32,
    pub need: u32,
    /// 期間の終わり (日数の上限)。
    pub until: Timestamp,
}

/// 採用 1 つ (`A` の番号)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearnedAdoption {
    /// 採用の記録の ID (`RollbackLearned` に渡す)。
    pub id: Id,
    pub at: Timestamp,
    pub stage: LearnedStage,
    pub changes: Vec<LearnedChange>,
    /// 見張りの間なら、その進み具合 (済んだら `None`)。
    pub watch: Option<LearnedWatch>,
    /// 応答の経路で使っている (スイッチを切った・較正の版が変わったときは偽)。
    pub in_use: bool,
    /// 戻すと一緒に戻る下流の採用 (13 §5.4)。
    pub downstream: Vec<Id>,
}

/// 戻したもの 1 つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearnedRollback {
    pub id: Id,
    pub at: Timestamp,
    pub stage: LearnedStage,
    /// 自動で戻した (13 §5.5)。
    pub auto: bool,
    /// 自動のときの理由の符号 (`irrelevant`・`bad_retry`・`tokens`・`ttft`・`recheck`)。
    pub reason: Option<String>,
    /// 一緒に戻した下流の採用の数。
    pub also: u32,
}

/// 学習が止まっている理由 (13 §6.3)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LearningStop {
    /// `learning.enabled = false`。
    Off,
    /// 段のスイッチを切っている。
    StageOff(LearnedStage),
    /// リランカーかしきい値が無い (段 1 は較正の値からの差で持つ)。
    NoCalibration,
    /// 新しい保留の切片の事例が足りない。
    Slice { have: u32, need: u32 },
    /// 材料の事例が足りない。
    Material {
        negative: u32,
        positive: u32,
        need_negative: u32,
        need_positive: u32,
    },
    /// 1 日の評価の回数の上限に達した。
    DailyLimit,
    /// ほかの採用が見張りの間にある (終わりの目安)。
    Watching { until: Timestamp },
    /// 承認待ちの候補がある (新しい評価をしない)。
    Pending,
    /// 段 2: memory の役割のモデルが開発側の表にある (表の変種を使う、13 §7.2)。
    VariantInTable,
    /// 段 2: 同梱の変種が 1 つだけで、選ぶものが無い (v0.6 は `sr3` だけ。同梱の変種が 2 つ以上になるまで)。
    VariantOnlyOne,
    /// 段 2: 同梱の事例が無い (事例を足すまで)。
    VariantNoCases,
}

/// 学習の一覧 (`/learned`、07 §3)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearnedList {
    /// `learning.enabled`。
    pub enabled: bool,
    pub stops: Vec<LearningStop>,
    /// 承認待ち (`L1` から)。
    pub pending: Vec<LearnedCandidate>,
    /// 使っている採用 (`A1` から、古い順)。
    pub adopted: Vec<LearnedAdoption>,
    /// 最近戻したもの (新しい順、10 件まで)。
    pub rolled_back: Vec<LearnedRollback>,
    /// 利用者の明示の「まとめる」(`M1` から、古い順。学習の巻き戻しでは戻らない、13 §6.4)。
    pub merges: Vec<LearnedMerge>,
}

/// 利用者の明示の「まとめる」1 つ (`M` の番号)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearnedMerge {
    /// まとめるの記録の ID (`UnmergeLearned` に渡す)。
    pub id: Id,
    pub at: Timestamp,
    /// `Dictionary` (属性) か `EntityAlias` (呼び名)。
    pub stage: LearnedStage,
    /// まとめたもの (前 → 後)。段 3 の候補と同じ書き方。
    pub changes: Vec<LearnedChange>,
    /// 対応付けの出典の値を忘れたので、導出で使っていない (13 §12)。
    pub unused: bool,
}

/// 学習の操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LearnedOp {
    Approved,
    Rejected,
    RolledBack,
    Merged,
    Unmerged,
}

#[cfg(test)]
mod unit_ref_tests {
    use super::*;

    fn unit_ref(layer: UnitLayer, aspect: UnitAspect, state: Option<UnitStatus>) -> UnitRef {
        UnitRef {
            unit: Id::from_bytes([1; 16]),
            layer,
            entity: UnitSubject::User,
            aspect,
            vk: "ab".repeat(32),
            state,
            tense: UnitTenseKind::Current,
        }
    }

    /// 行で当てられる操作 (04 §7.1 の番号・§7.5 の private の効く範囲): 辞書の属性の置き換えの履歴は `/forget` の値の
    /// 行ではなく、自由記述の属性と出来事は「この値だけ」の private で、履歴を持たない。
    #[test]
    fn row_capabilities_follow_the_layer_and_the_aspect() {
        let dict = || UnitAspect::Dict("residence".into());
        let free = || UnitAspect::Free("通っているジム".into());
        let live = unit_ref(UnitLayer::World, dict(), Some(UnitStatus::Live));
        assert!(live.forgettable() && !live.acceptable() && live.has_history());
        assert_eq!(
            live.private_scopes(),
            [PrivateScope::Successors, PrivateScope::ValueOnly]
        );
        assert!(unit_ref(UnitLayer::World, dict(), Some(UnitStatus::Contested)).acceptable());
        assert!(!unit_ref(UnitLayer::World, dict(), Some(UnitStatus::Superseded)).forgettable());
        let ended_free = unit_ref(UnitLayer::World, free(), Some(UnitStatus::Superseded));
        assert!(
            ended_free.forgettable(),
            "a free unit is a value row even when ended"
        );
        assert!(!ended_free.has_history());
        assert_eq!(ended_free.private_scopes(), [PrivateScope::ValueOnly]);
        let episode = unit_ref(UnitLayer::Episode, dict(), None);
        assert!(episode.forgettable() && !episode.has_history());
        assert_eq!(episode.private_scopes(), [PrivateScope::ValueOnly]);
    }

    /// 行の参照は単位の ID も比べる (同じ値の出来事が日付で別の単位になる)。
    #[test]
    fn unit_refs_compare_every_field() {
        let a = unit_ref(UnitLayer::Episode, UnitAspect::Dict("event".into()), None);
        let mut b = a.clone();
        b.unit = Id::from_bytes([2; 16]);
        assert_ne!(a, b);
    }
}
