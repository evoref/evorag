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
    /// 事実の一覧を照会する (04 §7.1、07 §3 の `/memory`)。データ根の全体のものなので、セッションを開いて
    /// いなくてよい。答えは [`Event::FactsInfo`]。
    ShowFacts,
    /// (主語, 属性) の置き換えの履歴を照会する (`/memory history`、04 §7.4)。答えは [`Event::FactHistoryInfo`]。
    ShowFactHistory { group: FactGroupKey },
    /// 忘れた事実の一覧を照会する (`/memory forgotten`、04 §7.6)。答えは [`Event::ForgottenInfo`]。
    ShowForgotten,
    /// 値の行を private にする (`/private`、04 §7.5)。画面が確認した後に送る。
    SetFactPrivate {
        target: FactKey,
        scope: PrivateScope,
    },
    /// 行に効いているすべての private の指示を解く (`/private off`、04 §7.5)。画面が確認した後に送る。
    UnsetFactPrivate { target: FactRowRef },
    /// `Contested` の値を今の値にする (`/memory accept`、04 §7.4)。
    AcceptFact { target: FactKey },
    /// 履歴の値を今の値に戻す (`/memory revert`、04 §7.4)。
    RevertFact { target: FactKey },
    /// 再び覚えない印を解く (`/memory unblock`、04 §7.6)。
    UnblockFact { target: ForgottenRef },
    /// 忘れるの見本を求める (`/forget` の確認の画面、04 §7.1)。記録は変えない。答えは
    /// [`Event::ForgetPreviewInfo`]。画面は選択を変えるたびに求め直す。
    PreviewForget {
        target: FactKey,
        options: ForgetOptions,
    },
    /// 値の行を忘れる (`/forget`、04 §7.1〜§7.3)。`plan` は見本の計画のハッシュ。コアは書く直前に計画を作り
    /// 直し、違えば実行せずに新しい見本を返す。答えは [`Event::FactForgotten`] か [`Event::ForgetRejected`]。
    ForgetFact {
        target: FactKey,
        options: ForgetOptions,
        plan: ForgetPlanHash,
    },
    /// `broken/` に移した壊れた DB のファイルを消す (忘れるの後に尋ねて、利用者が選んだとき、04 §7.2)。
    DiscardBroken,
    /// 単位の一覧を照会する (v0.5 の根の `/memory`、04 §7.1)。答えは [`Event::UnitsInfo`]。
    ShowUnits,
    /// (entity, 辞書の属性) の置き換えの履歴を照会する (`/memory history`)。答えは [`Event::UnitHistoryInfo`]。
    ShowUnitHistory { group: FactGroupKey },
    /// 忘れた単位の一覧を照会する (`/memory forgotten`)。答えは [`Event::ForgottenUnitsInfo`]。
    ShowForgottenUnits,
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
    /// とき。答えは [`Event::OldRootDisposed`] か [`Event::OldRootRejected`]。
    DisposeOldRoot { missing_ok: bool },
    /// 裏の処理を前景で、待機の時間を待たずに残りが無くなるまで流す (`evorag sleep`、07 §5・04 §4 の「手動の
    /// 実行」)。手順・冪等・失敗の扱いは裏の処理と同じ。`memory.sleep_time` と電池の設定には縛られない (尋ねるのは
    /// 画面の側)。進み具合は [`Event::SleepProgress`]、終えたら [`Event::SleepFinished`] が届く。流している間は、
    /// 裏の処理の回は手順を動かさない。
    Sleep,
    /// 前景の実行を止める (利用者の中止の操作。04 §4 の「譲る」と同じく、飛んでいる裏の要求を 1 秒以内に止め、
    /// 書き終えた台帳と結果を残す)。止めると [`Event::SleepFinished`] の結果は [`SleepOutcome::Stopped`]。
    StopSleep,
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
    /// 旧エンジンの根 (v0.4 の比べる台) だけの手順 (ノート・抽出・訂正の検証・事実の表)。
    Legacy,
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
    /// 同じ往復の応答の中で値の鍵が一致する範囲も伏せる (既定)。出典の発話の根拠の外の一致も含む。
    pub echo: bool,
    /// ほかのターンで値の鍵が一致する範囲も伏せる。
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

/// 見本の 1 件: 伏せ字 (か `[非表示]`) にするターンの、前と後の本文を 1 行ずつ (変わる箇所の周り)。`Debug` は
/// 本文を出さない (ログに忘れる値を残さないため)。
#[derive(Clone, PartialEq, Eq)]
pub struct ForgetSample {
    pub turn: Id,
    pub role: Role,
    pub before: String,
    pub after: String,
}

impl std::fmt::Debug for ForgetSample {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForgetSample")
            .field("turn", &self.turn)
            .field("role", &self.role)
            .field("before_len", &self.before.len())
            .field("after_len", &self.after.len())
            .finish()
    }
}

/// 伏せ字にできない理由 (04 §7.1 の「中止」、§7.3)。見本では警告に示し、伏せ字にしないで忘れることを勧める。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForgetWarning {
    /// 伏せ字にするターンが読めない (読めない記録・新しい版の記録)。
    UnreadableTurn,
    /// 取り消す事実の出典の改訂の番号が、今のターンと合わない。
    StaleSource,
    /// 伏せ字にする範囲の本文が、忘れる値と合わない (本文が記録と食い違う)。
    ValueMismatch,
    /// 伏せ字にするターンが、前の忘れるの指示と合わない。
    MismatchedTurn,
}

/// 忘れるの見本 (04 §7.1 の「見本と計画」)。値は見本の本文の中にだけある。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgetPreview {
    pub target: FactKey,
    /// 見本を作った選択 (画面は、今の選択と同じ見本だけを使う)。
    pub options: ForgetOptions,
    /// 伏せ字 (か `[非表示]`) にするターンの見本 (ターンの順)。
    pub samples: Vec<ForgetSample>,
    /// ほかのターンで値の鍵が一致したターンの数と、範囲の数 (選んでいなくても数える)。
    pub other_turns: usize,
    pub other_matches: usize,
    /// まとめて忘れられる履歴の値の数 (選んでいなくても数える)。
    pub history_values: usize,
    /// 伏せ字の範囲に span が重なる、ほかの事実の行 (自動では忘れない、04 §7.1 の「影響するほかの事実」)。
    pub affected: Vec<FactKey>,
    /// 根拠の範囲に値の一致が無いので伏せ字にしない出典のターンの数。
    pub unredacted_sources: usize,
    /// 出典の発話の、根拠の範囲の外で値の鍵が一致した範囲の数 (`echo` と同じ選択で伏せる)。
    pub source_outside: usize,
    /// 位置を戻せないので全体を `[非表示]` にするターンの数 (伏せ字にしないとき)。
    pub whole_turns: usize,
    /// 前の忘れるの指示と合わないので飛ばしたターンの数 (伏せ字にしないとき)。
    pub mismatched_turns: usize,
    /// 探さずに飛ばした読めないターンの数。
    pub skipped_unreadable: usize,
    /// 実行できる計画のハッシュ。伏せ字にできなければ、その理由 (計画は無い)。
    pub plan: Result<ForgetPlanHash, ForgetWarning>,
}

/// 忘れるの状態 (状態の行、04 §7.2・§7.8)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ForgetState {
    /// 忘れるの指示と合わないターンの数 (想起・裏の処理・書き出しに使わず、画面は本文を出さない)。
    pub mismatched: usize,
    /// ジャーナルに、伏せ字の前の行が残っている (書き直しの入れ替えに失敗した。sleep-time に試し直す)。
    pub journal_pending: bool,
    /// `memory.forget_key` が使えないので、忘れた値に当たる事実の取り消しを保留している。
    pub key_missing: bool,
}

/// 事実の主語 (04 §5.1)。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FactSubject {
    /// 利用者本人 (`self`)。
    User,
    /// 発話にある呼び名 (正規化 v1 の後)。
    Named(String),
}

/// 事実の時制 (04 §5.1)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FactTense {
    Current,
    Past,
    Planned,
}

/// 一覧に示した行の状態の種類 (04 §7.1 の行の参照)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FactStatus {
    Live,
    Contested,
    Superseded,
}

/// 値の行の参照 (04 §7.1): 事実への指示と同じ鍵 (主語, 属性, 値の鍵) と、表示したときの状態の種類と時制。
///
/// 等しさとハッシュは `fact` を見ない (事実の ID は作り直すと変わるので照合に使わない。参考として持つ)。
#[derive(Debug, Clone)]
pub struct FactKey {
    pub subject: FactSubject,
    pub attribute: String,
    /// 値の鍵 (64 桁の小文字の 16 進)。
    pub vk: String,
    pub status: FactStatus,
    pub tense: FactTense,
    /// 表示したときの事実の ID (参考)。
    pub fact: Option<Id>,
}

impl FactKey {
    fn parts(&self) -> (&FactSubject, &str, &str, FactStatus, FactTense) {
        (
            &self.subject,
            &self.attribute,
            &self.vk,
            self.status,
            self.tense,
        )
    }

    /// 行が属する (主語, 属性)。
    pub fn group(&self) -> FactGroupKey {
        FactGroupKey {
            subject: self.subject.clone(),
            attribute: self.attribute.clone(),
        }
    }
}

impl PartialEq for FactKey {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for FactKey {}

impl std::hash::Hash for FactKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

/// (主語, 属性) の参照 (今の値が消えた属性・後継まで効く private の指示だけが残る属性の行、履歴の照会)。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FactGroupKey {
    pub subject: FactSubject,
    pub attribute: String,
}

/// `/private off` の対象の行。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FactRowRef {
    /// 値の行。
    Value(FactKey),
    /// 値が 1 つも無く、後継まで効く private の指示だけが残る属性の行。
    RuleOnly(FactGroupKey),
}

/// 忘れた事実の一覧の行の参照 (忘れるの指示の ID)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ForgottenRef {
    pub directive: Id,
}

/// 属性の名前と、多値か (表示名は画面がカタログの表で引く。知らない属性は名前のまま出す)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttrInfo {
    pub name: String,
    pub multi: bool,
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

/// 事実の一覧の 1 行 (04 §7.1 の「番号を振る行」)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FactRow {
    /// 今の値・予定の値・`Contested` の値。
    Value {
        key: FactKey,
        value: String,
        private: Option<PrivateInfo>,
    },
    /// 今の値が消えた属性 (04 §7.4)。履歴に届く。
    Vacant { group: FactGroupKey },
    /// 値が 1 つも無く、後継まで効く private の指示だけが残る属性。
    RuleOnly {
        group: FactGroupKey,
        directives: Vec<Id>,
    },
}

/// (主語, 属性) ごとの行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactGroup {
    pub group: FactGroupKey,
    pub attr: AttrInfo,
    pub rows: Vec<FactRow>,
    /// 履歴 (`Superseded`) の値の数。
    pub history: usize,
    /// 履歴の値のうち private のもの (`/private off` の確認で、一緒に印が外れる履歴の値を示すため、04 §7.5)。
    pub private_history: Vec<PrivateHistoryValue>,
}

/// private の履歴の値 1 つと、それに効いている private の指示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivateHistoryValue {
    pub value: String,
    pub directives: Vec<Id>,
}

/// 事実を作っていない・止めている理由 (07 §3 の `/memory`)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactsUnavailable {
    /// `memory.sleep_time = false`。
    SleepTimeOff,
    /// 点検で型縛りの補助の呼び出しを止めた (06 §3.3)。
    StoppedByProbe,
    /// `memory.forget_key` が使えない (03 §3.1.1)。事実への操作もできない。
    KeyUnavailable,
    /// v0.5 の根を開いた開発中の版で、新しいエンジンの単位をまだ作らない (08 §2.6 の M5.1〜M5.3。旧エンジンの事実は
    /// v0.5 の根では作らない)。事実への操作もできない。
    DevelopmentBuild,
}

/// 事実の一覧 (`/memory`、04 §7.1)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactList {
    /// 属性の一覧の順 → 主語 (`self` が先) の順。
    pub groups: Vec<FactGroup>,
    pub note: Option<FactsUnavailable>,
}

/// 置き換えの履歴の 1 件 (`/memory history`)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactHistoryRow {
    /// 状態は `Superseded`。
    pub key: FactKey,
    pub value: String,
    /// 置き換えた・終えた出来事の時刻。
    pub superseded_at: Timestamp,
    pub private: bool,
}

/// (主語, 属性) の置き換えの履歴 (新しい順)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactHistory {
    pub group: FactGroupKey,
    pub attr: AttrInfo,
    pub items: Vec<FactHistoryRow>,
}

/// 忘れた事実の一覧の 1 件 (`/memory forgotten`、値は持たない、04 §7.6)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgottenFact {
    pub target: ForgottenRef,
    pub subject: FactSubject,
    pub attr: AttrInfo,
    /// 忘れた日時。
    pub at: Timestamp,
    /// 忘れた値の数 (再び覚えない印の数)。
    pub values: usize,
    /// 出典の発話を伏せ字にしたか。
    pub redacted: bool,
    /// 出典のセッションの題名 (残っているもの)。
    pub sessions: Vec<String>,
    /// 消えた出典のターンの数 (消えたターンからはセッションが分からないので、ターンで数える)。
    pub deleted_turns: usize,
}

/// 事実への操作 (結果の知らせを選ぶため)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactOp {
    Private,
    PrivateOff,
    Accept,
    Revert,
    Unblock,
}

// ---- v0.5 の根の単位への統治の操作 (04 §7、07 §3。08 §2.6 の M5.4) ----
//
// v0.4 の事実の型 (`Fact*`) とは別に並べる (事実の型は v0.4 の比べる台の根の旧エンジンが使い、M5.5 で旧エンジンと
// 一緒に消す)。画面は v0.5 の根では単位の型だけを使う。値の型 (`FactSubject`・`FactStatus`・`FactTense`・
// `FactGroupKey`・`PrivateInfo` など) は中身が同じなので使い回し、名前は M5.5 で付け替える。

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
    pub entity: FactSubject,
    pub aspect: UnitAspect,
    /// 値の鍵 (64 桁の小文字の 16 進)。
    pub vk: String,
    /// 状態の種類 (出来事は `None`)。
    pub state: Option<FactStatus>,
    pub tense: FactTense,
}

impl UnitRef {
    /// `/forget` を当てられる値の行か (04 §7.1: 今の値・`Contested` の値・自由記述の属性と出来事の単位。辞書の属性の
    /// 置き換えの履歴は「まとめて忘れる」で選ぶ)。
    #[must_use]
    pub fn forgettable(&self) -> bool {
        !(self.layer == UnitLayer::World
            && matches!(self.aspect, UnitAspect::Dict(_))
            && self.state == Some(FactStatus::Superseded))
    }

    /// `/memory accept` を当てられるか (`Contested` の値だけ)。
    #[must_use]
    pub fn acceptable(&self) -> bool {
        self.state == Some(FactStatus::Contested)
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
    },
    /// 今の値が消えた属性 (04 §7.4)。履歴に届く。
    Vacant { group: FactGroupKey },
    /// 値が 1 つも無く、後継まで効く private の指示だけが残る属性。
    RuleOnly {
        group: FactGroupKey,
        directives: Vec<Id>,
    },
}

/// `/private off` の対象の行。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum UnitRowRef {
    Value(UnitRef),
    RuleOnly(FactGroupKey),
}

/// (層, entity, 属性) ごとの行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitGroup {
    pub layer: UnitLayer,
    pub entity: FactSubject,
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
}

/// 古い根を処分できるか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OldRootStatus {
    /// 取り込んだときのまま。処分できる。
    Disposable,
    /// 途中で止まった処分 (`*.deleting-*`) の続き。
    Resume,
    /// 取り込みの後に v0.4 で使った (要約が変わった)。処分を断り、取り込み直しを案内する。
    Changed { changed: usize },
    /// 古い根が見つからない (処分の確認を言い替えて求め直す)。
    Missing,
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
    pub group: FactGroupKey,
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
    pub entity: Option<FactSubject>,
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
    /// 伏せ字にしない出典のターン (書記素の境界で切り出せない・すでに伏せ字の印を含む)。
    pub unredacted_sources: Vec<Id>,
    /// 探さずに飛ばした読めないターンの数 (応答を含む)。
    pub skipped_unreadable: usize,
    /// 古い根が残っていれば、その知らせ (実行の前に処分を求める)。
    pub old_root: Option<OldRootNotice>,
    /// 実行できる計画のハッシュ。中止に当たれば、その理由のすべて (計画は無い)。
    pub plan: Result<ForgetPlanHash, Vec<UnitForgetWarning>>,
}

/// 単位への操作 (結果の知らせを選ぶため)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitOp {
    Private,
    PrivateOff,
    Accept,
    Revert,
    Unblock,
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
    /// 事実の一覧 (`ShowFacts` の答え)。
    FactsInfo { list: FactList },
    /// 置き換えの履歴 (`ShowFactHistory` の答え)。
    FactHistoryInfo { history: FactHistory },
    /// 忘れた事実の一覧 (`ShowForgotten` の答え)。
    ForgottenInfo { items: Vec<ForgottenFact> },
    /// 事実への操作をした。`list` は操作の後の一覧 (前の番号は使えなくなる)。`slow_next_turn` は、次の応答の前に
    /// 事実の表を作り直すので、始まるまで少し長くかかるか (04 §5.4)。
    FactsUpdated {
        op: FactOp,
        list: FactList,
        slow_next_turn: bool,
    },
    /// 事実への操作をしなかった。指した行が変わっていたときは、同じ読み取りで作った新しい一覧を持つ
    /// (04 §7.1。「一覧が更新されました」)。
    FactOpRejected {
        error: Message,
        list: Option<FactList>,
    },
    /// 忘れるの見本 (`PreviewForget` の答え)。
    ForgetPreviewInfo { preview: ForgetPreview },
    /// 事実を忘れた (`ForgetFact`)。`list` は操作の後の一覧 (前の番号は使えなくなる。読み直せなければ `None`:
    /// 忘れるは済んでいる)。`redacted` は伏せ字か `[非表示]` の範囲を足したターンの数。`journal_pending` は、
    /// ジャーナルの書き直しが済んでいない (sleep-time に試し直す、04 §7.8)。`broken` は `broken/` に残っている
    /// 壊れた DB の置き場所 (`broken/<日時>/` のフォルダ) の数 (消すかを尋ねる、04 §7.2)。`slow_next_turn` は、
    /// 次の応答の前に事実の表を作り直すので、始まるまで少し長くかかるか (04 §5.4)。
    FactForgotten {
        list: Option<FactList>,
        redacted: usize,
        journal_pending: bool,
        broken: usize,
        slow_next_turn: bool,
    },
    /// 忘れるの見本を作れなかった・実行しなかった。見本の後に計画が変わったときは、新しい見本を持つ (04 §7.1。
    /// 利用者が見ていない範囲を伏せないため)。指した行が変わっていたときは、新しい一覧を持つ。
    ForgetRejected {
        error: Message,
        preview: Option<ForgetPreview>,
        list: Option<FactList>,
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
    /// 単位を忘れた (`ForgetUnit`)。項目は [`Event::FactForgotten`] と同じ。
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
        preview: Option<UnitForgetPreview>,
        list: Option<UnitList>,
    },
    /// 取り込んだ古い根の状態 (`ShowOldRoot` の答え)。
    OldRootInfo { state: OldRootState },
    /// 古い根を処分した (`DisposeOldRoot` の答え)。`backups` は一緒に消した古い根の退避の数。`unreadable` は、
    /// 退避の置き場所の、写しを修復しても読めない (どの根のものか分からないので消さなかった) 退避のパス (03 §10.2)。
    OldRootDisposed {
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
}

#[cfg(test)]
mod unit_ref_tests {
    use super::*;

    fn unit_ref(layer: UnitLayer, aspect: UnitAspect, state: Option<FactStatus>) -> UnitRef {
        UnitRef {
            unit: Id::from_bytes([1; 16]),
            layer,
            entity: FactSubject::User,
            aspect,
            vk: "ab".repeat(32),
            state,
            tense: FactTense::Current,
        }
    }

    /// 行で当てられる操作 (04 §7.1 の番号・§7.5 の private の効く範囲): 辞書の属性の置き換えの履歴は `/forget` の値の
    /// 行ではなく、自由記述の属性と出来事は「この値だけ」の private で、履歴を持たない。
    #[test]
    fn row_capabilities_follow_the_layer_and_the_aspect() {
        let dict = || UnitAspect::Dict("residence".into());
        let free = || UnitAspect::Free("通っているジム".into());
        let live = unit_ref(UnitLayer::World, dict(), Some(FactStatus::Live));
        assert!(live.forgettable() && !live.acceptable() && live.has_history());
        assert_eq!(
            live.private_scopes(),
            [PrivateScope::Successors, PrivateScope::ValueOnly]
        );
        assert!(unit_ref(UnitLayer::World, dict(), Some(FactStatus::Contested)).acceptable());
        assert!(!unit_ref(UnitLayer::World, dict(), Some(FactStatus::Superseded)).forgettable());
        let ended_free = unit_ref(UnitLayer::World, free(), Some(FactStatus::Superseded));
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
