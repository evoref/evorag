//! 学習の輪 (13、v0.6 の M6.8 の前半): 段 1 (想起の数値) の事例・評価・承認・見張り・巻き戻しと、`/learned` の
//! 照会と操作、応答の経路での学習の値の読み方 (05 §3.10)。
//!
//! 計算の本体 (事例の作り方・切片・検定・見張りの判定・採用の記録の当て方) は `evorag-learn` に置き、ここは記録の
//! 読み書きと裏の処理の手順と命令をつなぐ。
//!
//! - **事例** ([`run_short`]): 想起への操作 (帯から添えた・「無関係」) と応答の観測値から、全件で導いたあるべき事例と
//!   DB の事例を突き合わせ、差分だけを書く (増えた分だけ導く結果と全件の導き直しが同じ、AC-FR-601-1)。
//!   「無関係」の取り消しは、同じ書き込みでその印の事例を消す ([`feedback_case_deletes`]、AC-FR-601-2)。
//! - **見張り** ([`run_short`]): 採用の後の Fire した応答を前の期間と比べ、悪くなれば自動で戻す (13 §5.5)。
//! - **評価** ([`run_eval`]、長い待機): 確かめ直し (13 §8.3) か評価 (13 §4) を 1 回。同梱の較正の事例はリランカーで
//!   流し直す (LLM は呼ばない)。
//! - **書き込み** ([`write_adoption`]): 採用の記録は、忘れる・セッションの削除と同じ鍵 (`facts_lock`) の下で読み直して
//!   決め、落とされない task で書く。観測の点は `adoption_before_write`・`adoption_commit` (09 §4)。
//! - **スイッチ** (07 §4.2・13 §9): `learning.enabled` か `learning.recall` を切ると、事例を書かず、評価せず、採用した
//!   値を使わない。`/learned rollback` は切っていても動く。忘れる・削除の波及は M6.7 の `learning_forget_deletes` が
//!   当てる (切っていても当てる)。
//!
//! 作りの細目 (M6.8) は 13 の各節に書く。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use evorag_learn::cases::{self, FeedbackInput};
use evorag_learn::ledger::{CandidateState, Ledger};
use evorag_learn::recall::{self as stage1, BundledResult, Calibrated, Delta, RecallCase};
use evorag_learn::slices::{self, Split, Wait};
use evorag_learn::watch::{self, Sample};
use evorag_learn::{
    CASE_RULES, DAILY_EVALUATIONS, DAY_MS, LEARN_RULES, MIN_SLICE, STAGE_RECALL, Stage, WATCH_DAYS,
    WATCH_FIRES, recall_scope,
};
use evorag_memory::{
    ACTION_EVALUATE, ACTION_RECHECK, ACTION_REJECT, ACTION_ROLLBACK, AdoptionBody, AdoptionReason,
    CandidateKey, CaseBody, EvalSummary, FEEDBACK_ATTACH, FEEDBACK_IRRELEVANT, KIND_ADOPTION,
    KIND_CASE, KIND_LEARNED, KIND_RECALL_FEEDBACK, KIND_SIGNAL, KIND_TURN, LEARNED_CANDIDATE,
    LEARNED_REJECTED, LOOKUP_LEARNING_SRC, LearnedBody, LearnedPayload, LearnedSupport,
    ORIGIN_LEARNING_AUTO, RecallDecision, RecallFeedbackBody, SignalBody, SignalKind, SrcRev,
    TurnBody, TurnRange, TurnRole,
};
use evorag_store::{Envelope, Read, ReadTxn, WriteOp};
use evorag_types::api::{
    Event, LearnedAdoption, LearnedCandidate, LearnedChange, LearnedEvidence, LearnedList,
    LearnedOp, LearnedRollback, LearnedStage, LearnedWatch, LearningStop,
};
use evorag_types::{Id, Message, MessageKey, Timestamp};

use crate::{Inner, emit};

mod stage3;

pub(crate) use stage3::{dictionary_on, maps, maps_read};

/// 採用の記録の `versions` に残す、学習の規則の版の名前。
const VERSION_LEARN: &str = "learn";
/// 同じく、事例の作り方の版の名前。
const VERSION_CASE: &str = "case";
/// `/learned` の戻したものの行の数 (07 §3、暫定)。
const ROLLED_SHOWN: usize = 10;

/// 学習の機能ごとのスイッチ (07 §4.2 の `learning.*`、13 §9)。`learning.alias_keys`・`learning.pair_priority` は
/// [`crate::PrioritySwitches`] にある。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LearningSwitches {
    /// `learning.enabled` (下のすべてをまとめて切る)。
    pub enabled: bool,
    /// `learning.recall` (段 1)。
    pub recall: bool,
    /// `learning.variant` (段 2。v0.6 の後半で入る)。
    pub variant: bool,
    /// `learning.dictionary` (段 3。v0.6 の後半で入る)。
    pub dictionary: bool,
    /// `learning.query_words` (問いの分析の語。v0.6 の後半で入る)。
    pub query_words: bool,
}

impl Default for LearningSwitches {
    /// 仕様の既定 (すべて動かす)。
    fn default() -> Self {
        Self {
            enabled: true,
            recall: true,
            variant: true,
            dictionary: true,
            query_words: true,
        }
    }
}

/// 段 1 の見張りで TTFT の中央値を比べるか (13 §5.5)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TtftWatch {
    /// 比べ、20% を超えて増えたら悪化とする (既定、13 §5.5)。
    #[default]
    Judge,
    /// 比べない (観測値の TTFT は記録する)。縦断の台の toy の応答は実時間で揺れ、筋書きと関係が無いため
    /// (09 §5.4 の「toy の TTFT」)。
    RecordOnly,
}

impl LearningSwitches {
    /// 段のスイッチ (全体のスイッチを含めて)。知らない段は切っているとみなす。
    #[must_use]
    pub fn stage_on(&self, stage: &Stage) -> bool {
        self.enabled
            && match stage {
                Stage::Recall => self.recall,
                Stage::Variant => self.variant,
                Stage::Dictionary | Stage::EntityAlias => self.dictionary,
                Stage::QueryWords => self.query_words,
                Stage::Other(_) => false,
            }
    }
}

/// 段のスイッチの設定のキー (断る文に示す)。
fn switch_key(stage: &Stage) -> &'static str {
    match stage {
        Stage::Recall => "learning.recall",
        Stage::Variant => "learning.variant",
        Stage::Dictionary | Stage::EntityAlias => "learning.dictionary",
        Stage::QueryWords => "learning.query_words",
        Stage::Other(_) => "learning.enabled",
    }
}

/// 使っている段 1 の値 (読み直すまで覚える)。
#[derive(Debug, Clone, PartialEq)]
struct Current {
    /// リランカーの model_key。
    key: String,
    adoption: Option<(Id, Delta, Option<u32>)>,
}

/// 手順の状態 (このプロセスの間だけ)。
#[derive(Default)]
pub(crate) struct State {
    /// 起動の後に、記録があるかを見た。
    checked: bool,
    /// 事例を突き合わせ直す。
    cases_dirty: bool,
    /// 見張りを確かめ直す (と、評価が要るかを求め直す)。
    watch_due: bool,
    /// 長い待機で評価か確かめ直しをする。
    eval_due: bool,
    /// 最後に知らせた承認待ちの数。
    pending_shown: Option<u32>,
    /// 使っている段 1 の値 (採用の記録を書いたら捨てる)。
    current: Option<Current>,
    /// 段 3 の候補を導き直す。
    stage3_due: bool,
    /// 段 3 の候補を最後に導いたときの印 (導出の指紋と対応付け。変われば導き直す)。
    stage3_stamp: Option<String>,
    /// 導出に渡す対応付け (採用の記録を書いたら捨てる)。
    maps: Option<Arc<evorag_memory::LearnedMaps>>,
    /// 対応付けを捨てた回数 (読み直しの途中で捨てられた値を覚えないため)。
    maps_generation: u64,
    /// 段 3 の候補ごとの、指示の当たる単位が縮むかの確かめの結果 (確かめた時点の印と、縮むか)。
    shrunk: BTreeMap<Id, (String, bool)>,
    /// 段 3 の見張りの関門で捨てた数の比べの結果 (比べた時点の印と、悪化なら採用の ID・符号・比)。
    gate_seen: Option<(String, Option<stage3::GateWorse>)>,
}

fn state(inner: &Inner) -> std::sync::MutexGuard<'_, State> {
    inner.learning.lock().unwrap_or_else(|e| e.into_inner())
}

/// 学習の輪が動くか (`learning.enabled` と v0.6 の根)。
fn enabled(inner: &Inner) -> bool {
    inner.learning_switches.enabled && inner.store.is_v06_root()
}

/// 段 1 が動くか。
fn recall_on(inner: &Inner) -> bool {
    enabled(inner) && inner.learning_switches.recall
}

fn has_any(r: &ReadTxn<'_>, kind: &str) -> bool {
    let mut any = false;
    let _ = r.for_each(kind, |_| {
        any = true;
        false
    });
    any
}

/// 短い待機の手順で動く段があるか (13 §9 の「切ると裏の処理の手順に入らず」、07 §4.2)。v0.6 で動くのは段 1
/// (`learning.recall`) と段 3 (`learning.dictionary`) だけ (段 2 と問いの分析の語は動かすものが無い、13 §7.2・§7.3)。
fn any_stage_on(inner: &Inner) -> bool {
    recall_on(inner) || stage3::dictionary_on(inner)
}

/// 短い待機の手順が要るか。起動の後の最初の問いで、事例・採用の記録があれば突き合わせと見張りを 1 回流す。動く段が
/// 無ければ (段のスイッチをすべて切っている) 入らない。
pub(crate) fn needed(inner: &Inner) -> bool {
    if !any_stage_on(inner) || !inner.startup_done.load(std::sync::atomic::Ordering::SeqCst) {
        return false;
    }
    // 単位・指示・対応付けが変わったら、段 3 の候補を導き直す (縮むかの確かめも変わるため、13 §6.5)。ここでは印を
    // 比べるだけで、導き直しの印 (`stage3_due`) は立てない。この判定は裏の回のほかに状態の行・試験の待ち合わせからも
    // 呼ばれ、手順が `stage3_due` を取ってから印を覚え直すまでの間に立てると、手順の後もまだ要ると見えて、進まずに
    // 要る手順として 5 分待たされ、長い待機の手順 (評価・確かめ直し) がその間始まらなかった。比べ直しは手順が行う
    // ([`run_short`])。
    let stamp = stage3::dictionary_on(inner)
        .then(|| stage3::stamp(inner))
        .flatten();
    let mut st = state(inner);
    let stamp_changed = stamp.is_some_and(|s| st.stage3_stamp.as_ref() != Some(&s));
    if !st.checked {
        st.checked = true;
        let any = inner.store.read().ok().is_some_and(|r| {
            [KIND_RECALL_FEEDBACK, KIND_CASE, KIND_ADOPTION]
                .iter()
                .any(|k| has_any(&r, k))
        });
        st.cases_dirty |= any;
        st.watch_due |= any;
        st.stage3_due = true;
    }
    stamp_changed || st.cases_dirty || st.watch_due || st.stage3_due
}

/// 長い待機の評価の手順が要るか。
pub(crate) fn eval_needed(inner: &Inner) -> bool {
    recall_on(inner) && state(inner).eval_due
}

/// 想起への操作を書いた (事例を突き合わせ直す)。
pub(crate) fn mark_cases(inner: &Inner) {
    if enabled(inner) {
        let mut st = state(inner);
        st.cases_dirty = true;
        st.watch_due = true;
        st.stage3_due = true;
    }
}

/// 応答・信号が増えた (見張りを確かめ直す)。
pub(crate) fn mark_watch(inner: &Inner) {
    if enabled(inner) {
        let mut st = state(inner);
        st.watch_due = true;
        st.stage3_due = true;
    }
}

// ---------------------------------------------------------------------------------------------------------------
// 読み取り
// ---------------------------------------------------------------------------------------------------------------

/// 採用の記録をすべて読む。読めない記録があれば `None` (当て方が分からないので、学習の値を使わない)。
fn load_ledger(r: &ReadTxn<'_>) -> Option<Ledger> {
    let mut records = Vec::new();
    let mut ok = true;
    r.for_each(KIND_ADOPTION, |x| {
        match x {
            Read::Ok(e) => match e.body_as::<AdoptionBody>() {
                Ok(b) => records.push((e.id, b)),
                Err(_) => ok = false,
            },
            _ => ok = false,
        }
        true
    })
    .ok()?;
    ok.then(|| Ledger::new(records))
}

/// 段 1 の事例をすべて読む。
fn load_cases(r: &ReadTxn<'_>) -> Vec<RecallCase> {
    let mut out = Vec::new();
    let _ = r.for_each(KIND_CASE, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<CaseBody>()
            && b.stage == STAGE_RECALL
            && let Some(c) = RecallCase::from_body(e.id, &b)
        {
            out.push(c);
        }
        true
    });
    out
}

/// 今の較正の値とリランカー (合格した記録だけ)。
fn calibrated(inner: &Inner) -> Option<(Calibrated, String)> {
    let t = inner.threshold.lock().unwrap_or_else(|e| e.into_inner());
    let b = t.as_ref()?;
    let (threshold, band_low) = crate::calibration::usable(b)?;
    Some((
        Calibrated {
            threshold,
            band_low,
            version: b.version,
        },
        b.reranker_key.clone(),
    ))
}

/// 時刻 `t` 以後に作った ID の下限 (UUID v7 の先頭 48 ビットが `t` で、残りが 0)。ID の順は時刻の順なので、`t` より
/// 前の ID はすべてこれより小さく、`t` 以後の ID はすべてこれ以上 (範囲で読むときの境)。
fn id_floor(t: Timestamp) -> Id {
    let ms = t.as_millis().clamp(0, (1 << 48) - 1);
    let mut b = [0u8; 16];
    b[..6].copy_from_slice(&ms.to_be_bytes()[2..]);
    Id::from_bytes(b)
}

#[cfg(test)]
thread_local! {
    /// 試験で数える、見張りの標本を範囲で読んだ記録の数 ([`read_id`] を通った数)。
    static VISITED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// 読んだ記録の ID (読めない記録も)。範囲で読む見張りの標本の読み取りは、読んだ記録ごとにこれを通す。
fn read_id(x: &Read) -> Id {
    #[cfg(test)]
    VISITED.with(|c| c.set(c.get() + 1));
    match x {
        Read::Ok(e) => e.id,
        Read::Newer { id, .. } | Read::Corrupt { id, .. } => *id,
    }
}

/// 見張りの期間の終わり (採用の時刻 `start` から [`WATCH_DAYS`] 日)。
fn watch_until(start: Timestamp) -> Timestamp {
    Timestamp::from_millis(start.as_millis().saturating_add(WATCH_DAYS * DAY_MS))
}

/// 応答 `answer` に「無関係」の印が付いているか (想起への操作から応答への関係で引く)。
fn marked_irrelevant(r: &ReadTxn<'_>, answer: Id) -> bool {
    r.links_to(answer, evorag_memory::REL_FEEDBACK_ANSWER)
        .unwrap_or_default()
        .into_iter()
        .any(|(id, _)| {
            matches!(r.get(KIND_RECALL_FEEDBACK, id), Ok(Some(Read::Ok(e)))
                if e.body_as::<RecallFeedbackBody>()
                    .is_ok_and(|b| b.op == FEEDBACK_IRRELEVANT && b.answer == answer))
        })
}

/// ターン `turn` に `/bad` か `/retry` が付いているか (信号から対象のターンへの関係で引く)。
fn marked_bad(r: &ReadTxn<'_>, turn: Id) -> bool {
    r.links_to(turn, evorag_memory::REL_TARGET)
        .unwrap_or_default()
        .into_iter()
        .any(|(id, _)| {
            matches!(r.get(KIND_SIGNAL, id), Ok(Some(Read::Ok(e)))
            if e.body_as::<SignalBody>().is_ok_and(|b| {
                b.target == turn && matches!(b.kind, SignalKind::Bad | SignalKind::Retry)
            }))
        })
}

/// 今のリランカー `key` で判定して Fire した応答なら、その標本 (印は後で引く)。
fn fired(e: &Envelope, key: &str) -> Option<Sample> {
    let t = e.body_as::<TurnBody>().ok()?;
    let o = t.obs.as_ref()?;
    (t.role == TurnRole::Assistant
        && t.recall
            .as_ref()
            .is_some_and(|rc| rc.decision == RecallDecision::Fire)
        && o.reranker.as_deref() == Some(key))
    .then(|| Sample {
        at: e.id.timestamp(),
        irrelevant: false,
        bad_or_retry: false,
        tokens: o.packed.as_ref().map(|p| p.tokens),
        ttft: o.prefetch.as_ref().and_then(|p| p.ttft_ms),
    })
}

/// 段 1 の見張りの標本 (今のリランカー `key` で判定して Fire した応答、時刻の順): 時刻 `start` に始めた見張りの期間の
/// 標本 (`start` 以後の最初の [`WATCH_FIRES`] 件で、期間の終わりより前) と、比べる前の期間の標本 (`start` より前の、
/// 期間と同じ数の最も新しいもの)。
///
/// 全件を読まず、`start` から先へ期間の分と、`start` から前へ同じ数だけを ID の範囲で読む。[`watch::in_period`] と
/// [`watch::before_period`] が全件の標本から選ぶものと同じ標本になる (印は、選んだ応答ごとに関係で引く)。
fn load_samples(r: &ReadTxn<'_>, key: &str, start: Timestamp) -> Vec<Sample> {
    let until = watch_until(start);
    let floor = id_floor(start);
    let mut period: Vec<(Id, Sample)> = Vec::new();
    let _ = r.for_each_since(KIND_TURN, floor, |x| {
        if read_id(&x).timestamp() >= until {
            return false;
        }
        if let Read::Ok(e) = &x
            && let Some(s) = fired(e, key)
        {
            period.push((e.id, s));
        }
        period.len() < WATCH_FIRES
    });
    let mut before: Vec<(Id, Sample)> = Vec::new();
    if !period.is_empty() {
        let _ = r.for_each_before_rev(KIND_TURN, floor, |x| {
            read_id(&x);
            if let Read::Ok(e) = &x
                && let Some(s) = fired(e, key)
            {
                before.push((e.id, s));
            }
            before.len() < period.len()
        });
    }
    before.reverse();
    before
        .into_iter()
        .chain(period)
        .map(|(id, s)| Sample {
            irrelevant: marked_irrelevant(r, id),
            bad_or_retry: marked_bad(r, id),
            ..s
        })
        .collect()
}

/// 決めるのに要るものを 1 回の読み取りで集めたもの。
struct Snapshot {
    ledger: Ledger,
    cases: Vec<RecallCase>,
    cal: Option<(Calibrated, String)>,
    /// 見張りの標本 (使っている採用があるときだけ読む)。
    samples: Vec<Sample>,
    /// 段 3 の候補と却下の写し (`learned`。ID と本体と作った時刻)。
    learned3: Vec<(Id, LearnedBody, Timestamp)>,
    /// 段 3 の見張りの標本 (使っている段 3 の採用があるときだけ読む)。
    upstream: Vec<watch::UpstreamSample>,
    now: Timestamp,
    switches: LearningSwitches,
}

/// 決めるのに要るものを読む。見張りの標本は、見張りの期間を終えていない採用があるときだけ、その期間と比べる前の
/// 期間の分だけを読む (期間を終えた採用の標本は判定にも一覧にも使わない、13 §5.5)。
fn snapshot(inner: &Inner, r: &ReadTxn<'_>) -> Option<Snapshot> {
    let mut s = Snapshot {
        ledger: load_ledger(r)?,
        cases: load_cases(r),
        cal: calibrated(inner),
        samples: Vec::new(),
        learned3: stage3::load_learned(r),
        upstream: Vec::new(),
        now: inner.clock.now(),
        switches: if inner.store.is_v06_root() {
            inner.learning_switches
        } else {
            LearningSwitches {
                enabled: false,
                ..inner.learning_switches
            }
        },
    };
    if let Some(start) = s.in_use().and_then(|id| s.watch_start(id))
        && let Some((_, key)) = &s.cal
    {
        s.samples = load_samples(r, key, start);
        if inner.ttft_watch == TtftWatch::RecordOnly {
            for x in &mut s.samples {
                x.ttft = None;
            }
        }
    }
    if let Some(start) = s.latest_stage3().and_then(|id| s.watch_start(id)) {
        s.upstream = stage3::load_upstream(r, start);
    }
    Some(s)
}

/// 採用の差 (段 1 の評価の中身)。
fn delta_of(payload: Option<&LearnedPayload>) -> Option<Delta> {
    Delta::from_numbers(&payload?.numbers)
}

/// 評価の記録の較正の値 (`eval.base`)。
fn base_of(eval: Option<&EvalSummary>) -> Option<Calibrated> {
    let e = eval?;
    let get = |name: &str| e.base.iter().find(|n| n.name == name).map(|n| n.value);
    Some(Calibrated {
        threshold: get(stage1::BASE_THRESHOLD)?,
        band_low: get(stage1::BASE_BAND_LOW)?,
        version: *e.base_versions.get(stage1::BASE_VERSION)?,
    })
}

impl Snapshot {
    fn scope(&self) -> Option<String> {
        self.cal.as_ref().map(|(_, key)| recall_scope(key))
    }

    /// 応答の経路で使っている段 1 の採用 (スイッチ・範囲・較正の版が合うもの)。
    fn in_use(&self) -> Option<Id> {
        if !self.switches.stage_on(&Stage::Recall) {
            return None;
        }
        let (cal, _) = self.cal.as_ref()?;
        let a = self.ledger.current(STAGE_RECALL, &self.scope()?)?;
        let d = delta_of(a.payload)?;
        (self.ledger.base_version(a.id, stage1::BASE_VERSION) == Some(cal.version)
            && cal.guards(cal.with(d)))
        .then_some(a.id)
    }

    /// 採用 `id` の見張りの始まり (見張りの日数を過ぎていれば `None`。標本の数に依らず期間を終えている)。
    fn watch_start(&self, id: Id) -> Option<Timestamp> {
        let start = self.ledger.watch_from(id).timestamp();
        (self.now < watch_until(start)).then_some(start)
    }

    /// 採用 `id` の見張りの進み具合 (使っているときだけ)。
    fn watch(&self, id: Id) -> Option<(watch::Progress, Vec<Sample>)> {
        if self.in_use() != Some(id) {
            return None;
        }
        let start = self.ledger.watch_from(id).timestamp();
        let period = watch::in_period(&self.samples, start);
        let p = watch::progress(start, self.now, period.len());
        (!p.done).then_some((p, period))
    }

    /// 見張りの間の採用 (あれば、その終わりの目安)。
    fn watching(&self) -> Option<(Id, watch::Progress)> {
        let id = self.in_use()?;
        self.watch(id).map(|(p, _)| (id, p))
    }
}

/// 長い待機でする仕事。
enum Plan<'a> {
    /// 較正の版が変わった採用を確かめ直す (13 §8.3)。
    Recheck {
        adoption: Id,
        delta: Delta,
        split: Split<'a>,
    },
    /// 新しい候補を評価する。
    Evaluate {
        current: Delta,
        candidate: Delta,
        split: Split<'a>,
    },
}

fn wait_stop(w: Wait) -> LearningStop {
    let n = |x: usize| u32::try_from(x).unwrap_or(u32::MAX);
    match w {
        Wait::Slice { have, need } => LearningStop::Slice {
            have: n(have),
            need: n(need),
        },
        Wait::Material {
            negative,
            positive,
            need_negative,
            need_positive,
        } => LearningStop::Material {
            negative: n(negative),
            positive: n(positive),
            need_negative: n(need_negative),
            need_positive: n(need_positive),
        },
    }
}

/// 長い待機の仕事を決める (13 §4・§5・§8.3 の順: 確かめ直し、承認待ち、見張り、回数の上限、切片と材料)。仕事が
/// 無ければ止まっている理由 (候補の値が良くならないときは空)。
fn plan(s: &Snapshot) -> Result<Plan<'_>, Vec<LearningStop>> {
    if !s.switches.enabled {
        return Err(vec![LearningStop::Off]);
    }
    if !s.switches.stage_on(&Stage::Recall) {
        return Err(vec![LearningStop::StageOff(LearnedStage::Recall)]);
    }
    let Some((cal, _)) = s.cal.as_ref() else {
        return Err(vec![LearningStop::NoCalibration]);
    };
    let scope = s.scope().unwrap_or_default();
    let current = s.ledger.current(STAGE_RECALL, &scope);
    let used = s.ledger.used_slices(STAGE_RECALL, &scope);
    let since = s.ledger.upstream_since();
    if let Some(a) = &current
        && s.ledger.base_version(a.id, stage1::BASE_VERSION) != Some(cal.version)
        && let Some(delta) = delta_of(a.payload)
    {
        return match slices::latest_slice(&s.cases, &used, since) {
            Ok(split) => Ok(Plan::Recheck {
                adoption: a.id,
                delta,
                split,
            }),
            Err(w) => Err(vec![wait_stop(w)]),
        };
    }
    if !s.ledger.pending().is_empty() {
        return Err(vec![LearningStop::Pending]);
    }
    if let Some(p) = s.watching_any() {
        return Err(vec![LearningStop::Watching { until: p.until }]);
    }
    let day_ago = Timestamp::from_millis(s.now.as_millis().saturating_sub(DAY_MS));
    if s.ledger.evaluations_since(day_ago) >= DAILY_EVALUATIONS {
        return Err(vec![LearningStop::DailyLimit]);
    }
    let split = slices::split(&s.cases, &used, since).map_err(|w| vec![wait_stop(w)])?;
    let current = current
        .and_then(|a| delta_of(a.payload))
        .unwrap_or_default();
    match stage1::propose(&split.material, cal, current) {
        Some(candidate) => Ok(Plan::Evaluate {
            current,
            candidate,
            split,
        }),
        None => Err(Vec::new()),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// 応答の経路での読み方 (05 §3.10)
// ---------------------------------------------------------------------------------------------------------------

/// 応答の経路で使う段 1 の値 (リランカー `key`、較正の値 `(しきい値, 帯の下限, 版)`)。採用が無い・スイッチを切って
/// いるときは `None`。採用があっても使えない (較正の版が変わった・守りの外) ときは、値の無い印 (観測値に出どころ
/// `calibrated` を残す)。
pub(crate) fn recall_values(
    inner: &Inner,
    key: &str,
    threshold: (f64, f64, u32),
) -> Option<crate::recall::LearnedRecall> {
    if !recall_on(inner) {
        return None;
    }
    let cached = {
        let st = state(inner);
        st.current.as_ref().filter(|c| c.key == key).cloned()
    };
    let current = match cached {
        Some(c) => c,
        None => {
            let adoption = inner.store.read().ok().and_then(|r| {
                let ledger = load_ledger(&r)?;
                let a = ledger.current(STAGE_RECALL, &recall_scope(key))?;
                Some((
                    a.id,
                    delta_of(a.payload)?,
                    ledger.base_version(a.id, stage1::BASE_VERSION),
                ))
            });
            let c = Current {
                key: key.to_owned(),
                adoption,
            };
            state(inner).current = Some(c.clone());
            c
        }
    };
    let (id, delta, base) = current.adoption?;
    let cal = Calibrated {
        threshold: threshold.0,
        band_low: threshold.1,
        version: threshold.2,
    };
    let p = cal.with(delta);
    let usable = base == Some(cal.version) && cal.guards(p);
    Some(crate::recall::LearnedRecall {
        adoption: id,
        values: usable.then_some((p.threshold, p.floor)),
    })
}

// ---------------------------------------------------------------------------------------------------------------
// 事例 (13 §3.3)
// ---------------------------------------------------------------------------------------------------------------

/// 忘れるの対象のターン (事例を作らない)。読めなければ `None` (何も書かない)。
fn forget_targets(inner: &Inner, r: &ReadTxn<'_>) -> Option<BTreeSet<Id>> {
    let set = crate::ledgers::directive_set(r, inner.language)?;
    Some(
        set.forgets()
            .iter()
            .flat_map(|f| f.targets().iter().copied())
            .collect(),
    )
}

fn turn(r: &ReadTxn<'_>, id: Id) -> Option<(Envelope, TurnBody)> {
    match r.get(KIND_TURN, id) {
        Ok(Some(Read::Ok(e))) => {
            let b = e.body_as::<TurnBody>().ok()?;
            Some((e, b))
        }
        _ => None,
    }
}

/// 想起への操作 1 件から、事例の材料を作る。問いか応答のターンが無いときは `None`。忘れるの対象と、DB に無いターン
/// (目当て・入力の候補の往復) の判定は、作った事例が指すターンのすべてで行う ([`case_allowed`])。
fn feedback_input(r: &ReadTxn<'_>, record: Id, b: &RecallFeedbackBody) -> Option<FeedbackInput> {
    let (ae, answer) = turn(r, b.answer)?;
    let q = answer.reply_to?;
    let (qe, _) = turn(r, q)?;
    let obs = answer.obs?;
    Some(FeedbackInput {
        record,
        positive: b.op == FEEDBACK_ATTACH,
        at: record.timestamp().as_millis(),
        query: SrcRev {
            turn: q,
            rev: evorag_memory::turn_rev(&qe),
        },
        answer: SrcRev {
            turn: b.answer,
            rev: evorag_memory::turn_rev(&ae),
        },
        target: b.target,
        reranked: obs.reranked.iter().map(|x| (x.id, x.score)).collect(),
        reranker: obs.reranker,
        threshold_version: obs.threshold_version,
        versions: obs.versions,
    })
}

/// 事例を作ってよいか (13 §3.3): 事例が指すターン (出典・問い・入力の候補の往復・目当て、[`CaseBody::turns`]) の
/// どれも忘れるの対象でなく、DB にあるとき。忘れる・セッションの削除で消す側 (04 §7.9、
/// `evorag_memory::learning_forget_deletes`) と同じターンの集合で判定するので、消した事例を作り直さない
/// (AC-FR-612-3)。DB に無いかは `seen` に覚える。読み取りに失敗したら `None`。
fn case_allowed(
    r: &ReadTxn<'_>,
    targets: &BTreeSet<Id>,
    seen: &mut BTreeMap<Id, bool>,
    body: &CaseBody,
) -> Option<bool> {
    for t in body.turns() {
        if targets.contains(&t) {
            return Some(false);
        }
        let there = match seen.get(&t) {
            Some(&v) => v,
            None => {
                let v = r.get(KIND_TURN, t).ok()?.is_some();
                seen.insert(t, v);
                v
            }
        };
        if !there {
            return Some(false);
        }
    }
    Some(true)
}

/// あるべき事例と DB の事例を突き合わせる操作 (段 1 の事例だけ)。
fn reconcile_ops(inner: &Inner, r: &ReadTxn<'_>) -> Option<Vec<WriteOp>> {
    let targets = forget_targets(inner, r)?;
    let mut inputs = Vec::new();
    r.for_each(KIND_RECALL_FEEDBACK, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<RecallFeedbackBody>()
            && let Some(f) = feedback_input(r, e.id, &b)
        {
            inputs.push(f);
        }
        true
    })
    .ok()?;
    let mut wanted = cases::wanted(&inputs);
    let mut seen = BTreeMap::new();
    let mut keep = BTreeSet::new();
    for (id, body) in &wanted {
        if case_allowed(r, &targets, &mut seen, body)? {
            keep.insert(*id);
        }
    }
    wanted.retain(|id, _| keep.contains(id));
    // 本体を読めない事例 (新しい版・壊れた記録) は、消さず書き換えない (04 §7.9 の作りの細目 (M6.7))。
    let mut existing: BTreeMap<Id, (Envelope, CaseBody)> = BTreeMap::new();
    let mut unreadable: BTreeSet<Id> = BTreeSet::new();
    r.for_each(KIND_CASE, |x| {
        match x {
            Read::Ok(e) => match e.body_as::<CaseBody>() {
                Ok(b) if b.stage == STAGE_RECALL => {
                    existing.insert(e.id, (e, b));
                }
                Ok(_) => {}
                Err(_) => {
                    unreadable.insert(e.id);
                }
            },
            Read::Newer { id, .. } | Read::Corrupt { id, .. } => {
                unreadable.insert(id);
            }
        }
        true
    })
    .ok()?;
    let now = inner.clock.now();
    let mut ops = Vec::new();
    for (id, body) in &wanted {
        if unreadable.contains(id) {
            continue;
        }
        let prev = existing.get(id);
        if prev.is_some_and(|(_, b)| b == body) {
            continue;
        }
        match evorag_memory::case_ops(*id, now, body, prev.map(|(e, _)| e)) {
            Ok(o) => ops.extend(o),
            Err(e) => tracing::warn!(error = %e, "learning case not built"),
        }
    }
    for (id, (env, _)) in &existing {
        if !wanted.contains_key(id) {
            ops.extend(evorag_memory::case_delete_ops(env));
        }
    }
    Some(ops)
}

/// 想起への操作 `record` (応答 `answer` に付けたもの) から導いた事例を消す操作 (印を取り消すのと同じ書き込みに
/// 入れる、AC-FR-601-2)。スイッチを切っていても消す (取り消した印の事例を残さない)。
pub(crate) fn feedback_case_deletes(inner: &Inner, answer: Id, record: Id) -> Vec<WriteOp> {
    let Ok(r) = inner.store.read() else {
        return Vec::new();
    };
    let Ok(found) = r.lookup(
        KIND_CASE,
        LOOKUP_LEARNING_SRC,
        &evorag_store::LookupRange::Eq(evorag_store::key::Part::Id(answer)),
        false,
        None,
    ) else {
        return Vec::new();
    };
    let mut ops = Vec::new();
    for x in found {
        if let Ok(Some(Read::Ok(e))) = r.get(KIND_CASE, x.id)
            && e.body_as::<CaseBody>()
                .is_ok_and(|b| b.label.record == record)
        {
            ops.extend(evorag_memory::case_delete_ops(&e));
        }
    }
    ops
}

/// 読んで決めた操作を、忘れる・セッションの削除と同じ鍵の下で、落とされない task で書く (派生の記録)。
async fn write_locked(
    inner: &Arc<Inner>,
    plan: impl FnOnce(&Inner, &ReadTxn<'_>) -> Option<Vec<WriteOp>> + Send + 'static,
) -> bool {
    let worker = inner.clone();
    tokio::spawn(async move {
        let _guard = worker.facts_lock.clone().lock_owned().await;
        let reader = worker.clone();
        let ops = tokio::task::spawn_blocking(move || {
            let r = reader.store.read().ok()?;
            plan(&reader, &r)
        })
        .await
        .ok()
        .flatten();
        match ops {
            Some(ops) if !ops.is_empty() => match crate::write_derived(&worker, ops).await {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!(error = %e, "learning records not written");
                    false
                }
            },
            _ => false,
        }
    })
    .await
    .unwrap_or(false)
}

// ---------------------------------------------------------------------------------------------------------------
// 採用の記録 (13 §6.2)
// ---------------------------------------------------------------------------------------------------------------

/// 書く採用の記録: `body` と、その前に同じ依頼で書く評価 (`eval`。段 3 の承認・却下で、`body` が指す)。
struct Write {
    eval: Option<AdoptionBody>,
    body: AdoptionBody,
    /// `body` の `target` を `eval` の ID にする (評価とそれを指す採用・却下)。偽なら書き換えない。
    retarget: bool,
}

impl Write {
    fn one(body: AdoptionBody) -> Self {
        Self {
            eval: None,
            body,
            retarget: false,
        }
    }

    fn pair(eval: AdoptionBody, body: AdoptionBody) -> Self {
        Self {
            eval: Some(eval),
            body,
            retarget: true,
        }
    }

    /// `first` と、それに続く `body` (`target` はそのまま) を 1 つの依頼で書く (落ちた確かめ直しと自動の巻き戻し)。
    fn then(first: AdoptionBody, body: AdoptionBody) -> Self {
        Self {
            eval: Some(first),
            body,
            retarget: false,
        }
    }
}

/// 採用の記録を書く。`decide` は鍵の下で読み直した状態から、書く記録 (か、断る理由。何もしないなら `Err(None)`)
/// を決める。書いたら記録の ID と、書いた後の状態の読み直しを返す。
async fn write_adoption(
    inner: &Arc<Inner>,
    decide: impl FnOnce(&Snapshot) -> Result<AdoptionBody, Option<Message>> + Send + 'static,
) -> Result<Id, Option<Message>> {
    write_records(inner, move |s| decide(s).map(Write::one)).await
}

/// [`write_adoption`] の、2 つの記録を書ける形。
async fn write_records(
    inner: &Arc<Inner>,
    decide: impl FnOnce(&Snapshot) -> Result<Write, Option<Message>> + Send + 'static,
) -> Result<Id, Option<Message>> {
    let worker = inner.clone();
    tokio::spawn(async move {
        let guard = worker.facts_lock.clone().lock_owned().await;
        let reader = worker.clone();
        let write = tokio::task::spawn_blocking(move || {
            let r = reader.store.read().map_err(|_| None)?;
            let s = snapshot(&reader, &r).ok_or(None)?;
            decide(&s)
        })
        .await
        .map_err(|_| None)??;
        let w = crate::writes(&worker);
        let built = match &write.eval {
            None => w.adoption(&write.body),
            Some(e) if write.retarget => w
                .adoption_pair(e, &write.body)
                .map(|(ids, req)| (ids[1], req)),
            Some(e) => w
                .adoption_then(e, &write.body)
                .map(|(ids, req)| (ids[1], req)),
        };
        let (id, req) = built.map_err(|_| Some(Message::new(MessageKey::LearnedNotSaved)))?;
        let body = write.body;
        worker.points.mark("adoption_before_write");
        if let Err(e) = crate::write_outcome(&worker, req).await {
            tracing::warn!(error = %e, "adoption not written");
            return Err(Some(Message::new(MessageKey::LearnedNotSaved)));
        }
        worker.points.mark("adoption_commit");
        // 写し (`learned`) は同じ鍵を取り直して書く。
        drop(guard);
        tracing::info!(stage = %body.stage, action = %body.action, "adoption written");
        // 学習の値と対応付けを読み直させ、前の値で作った先読みの結果を捨てる (05 §3.10 の「固定の時点」)。
        state(&worker).current = None;
        stage3::forget_maps(&worker);
        if stage3::is_stage3(&body.stage) {
            // 対応付けが変わったので導き直させる (指紋の版の成分が変わる、04 §5.10)。
            crate::ledgers::derive::touch(&worker);
            crate::ledgers::keys::touch(&worker);
        }
        if let Some(h) = worker.pre.bump() {
            let _ = h.await;
        }
        sync_learned(&worker).await;
        if stage3::is_stage3(&body.stage) {
            stage3::reconcile(&worker).await;
        }
        Ok(id)
    })
    .await
    .unwrap_or(Err(None))
}

/// `learned` (採用の記録の写し、04 §5.10) を合わせる: 範囲ごとの最も新しい評価が承認待ちなら候補、却下なら却下の
/// 写しを置き、ほかは消す。
async fn sync_learned(inner: &Arc<Inner>) {
    write_locked(inner, |inner, r| {
        let ledger = load_ledger(r)?;
        let mut latest: BTreeMap<(String, String), Id> = BTreeMap::new();
        r.for_each(KIND_ADOPTION, |x| {
            if let Read::Ok(e) = x
                && let Ok(b) = e.body_as::<AdoptionBody>()
                && b.action == ACTION_EVALUATE
                && b.stage == STAGE_RECALL
            {
                let k = (b.stage.clone(), b.scope.clone());
                let v = latest.entry(k).or_insert(e.id);
                *v = (*v).max(e.id);
            }
            true
        })
        .ok()?;
        let now = inner.clock.now();
        let mut ops = Vec::new();
        for ((stage, scope), eval) in latest {
            let lid = evorag_memory::learned_id(&stage, &scope, &CandidateKey::One);
            let prev = match r.get(KIND_LEARNED, lid) {
                Ok(Some(Read::Ok(e))) => Some(e),
                _ => None,
            };
            let state = match ledger.state(eval) {
                Some(CandidateState::Pending) => Some(LEARNED_CANDIDATE),
                Some(CandidateState::Rejected) => Some(LEARNED_REJECTED),
                _ => None,
            };
            let b = ledger.get(eval)?;
            match state {
                Some(st) => {
                    let body = LearnedBody {
                        stage: stage.clone(),
                        scope: scope.clone(),
                        payload: b.payload.clone().unwrap_or_default(),
                        support: LearnedSupport {
                            count: b.eval.as_ref().map_or(0, |e| e.cases),
                            ..LearnedSupport::default()
                        },
                        eval: b.eval.clone(),
                        state: st.to_owned(),
                        rules: LEARN_RULES,
                    };
                    let same = prev
                        .as_ref()
                        .and_then(|e| e.body_as::<LearnedBody>().ok())
                        .is_some_and(|p| p == body);
                    if !same
                        && let Ok(o) = evorag_memory::learned_ops(lid, now, &body, prev.as_ref())
                    {
                        ops.extend(o);
                    }
                }
                None => {
                    if let Some(e) = &prev {
                        ops.extend(evorag_memory::learned_delete_ops(e));
                    }
                }
            }
        }
        Some(ops)
    })
    .await;
}

fn versions(cal: &Calibrated) -> BTreeMap<String, u32> {
    BTreeMap::from([
        (stage1::BASE_VERSION.to_owned(), cal.version),
        (VERSION_LEARN.to_owned(), LEARN_RULES),
        (VERSION_CASE.to_owned(), CASE_RULES),
    ])
}

/// 評価の要約。
fn summary(cal: &Calibrated, split: &Split<'_>, v: &stage1::Verdict) -> EvalSummary {
    EvalSummary {
        cases: v.cases,
        delta: Some(f64::from(v.improved) - f64::from(v.worsened)),
        p: Some(v.p),
        false_rate: Some(v.false_rate),
        passed: Some(v.passed()),
        base: evorag_memory::named_numbers([
            (stage1::BASE_THRESHOLD.to_owned(), cal.threshold),
            (stage1::BASE_BAND_LOW.to_owned(), cal.band_low),
        ]),
        base_versions: BTreeMap::from([(stage1::BASE_VERSION.to_owned(), cal.version)]),
        material: split.material_range,
        holdout: Some(TurnRange {
            from: split.range.from,
            to: split.range.to,
        }),
        holdout_uses: split.uses,
        test: Some(stage1::TEST_NAME.to_owned()),
        improved: Some(v.improved),
        worsened: Some(v.worsened),
        failed: v.failed.iter().map(|f| (*f).to_owned()).collect(),
    }
}

/// 自動の巻き戻しの記録 (13 §5.5)。
fn auto_rollback(s: &Snapshot, target: Id, code: &str, rate: Option<f64>) -> Option<AdoptionBody> {
    let a = s.ledger.adoptions().into_iter().find(|a| a.id == target)?;
    let also = s.ledger.rollback_plan(target)?;
    let mut b = AdoptionBody::new(a.stage.name(), a.scope, ACTION_ROLLBACK);
    b.target = Some(target);
    b.also = also;
    b.origin = Some(ORIGIN_LEARNING_AUTO.to_owned());
    b.reason = Some(AdoptionReason {
        code: code.to_owned(),
        rate,
    });
    if let Some((cal, _)) = &s.cal {
        b.versions = versions(cal);
    }
    Some(b)
}

// ---------------------------------------------------------------------------------------------------------------
// 裏の処理の手順
// ---------------------------------------------------------------------------------------------------------------

/// 短い待機の手順 (事例の突き合わせと見張り)。進んだかは、段 3 の縮むかの確かめを次の回に送ったとき (13 §6.5 の
/// 作りの細目。進んだが、まだ要る) だけ真を返す (ほかは、要るかを状態の印で決める)。
pub(crate) async fn run_short(inner: &Arc<Inner>) -> bool {
    let (dirty, _) = {
        let mut st = state(inner);
        let taken = (st.cases_dirty, st.watch_due);
        st.cases_dirty = false;
        st.watch_due = false;
        taken
    };
    if dirty && recall_on(inner) {
        write_locked(inner, reconcile_ops).await;
    }
    // 段 3 の印は、ここで今の値と比べ直す (要るかの判定は印を比べるだけ、[`needed`])。
    let stamp = stage3::dictionary_on(inner)
        .then(|| stage3::stamp(inner))
        .flatten();
    let stage3_due = {
        let mut st = state(inner);
        let changed = stamp.is_some() && st.stage3_stamp != stamp;
        std::mem::take(&mut st.stage3_due) || changed
    };
    let deferred = stage3_due && stage3::reconcile(inner).await;
    check_watch(inner).await;
    stage3::check_watch(inner).await;
    refresh(inner);
    deferred
}

/// 見張り: 使っている採用の期間の率が悪くなっていれば、自動で戻す (13 §5.5)。
async fn check_watch(inner: &Arc<Inner>) {
    if !recall_on(inner) {
        return;
    }
    let slot = Arc::new(std::sync::Mutex::new(None));
    let out = slot.clone();
    let wrote = write_adoption(inner, move |s| {
        let (id, _) = s.watching().ok_or(None)?;
        let (_, period) = s.watch(id).ok_or(None)?;
        let start = s.ledger.watch_from(id).timestamp();
        let before = watch::before_period(&s.samples, start, period.len());
        match watch::judge(&period, &before) {
            watch::Verdict::Fine => Err(None),
            watch::Verdict::Worse { code, rate } => {
                *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(code);
                auto_rollback(s, id, code, Some(rate)).ok_or(None)
            }
        }
    })
    .await;
    let verdict = wrote
        .is_ok()
        .then(|| *slot.lock().unwrap_or_else(|e| e.into_inner()))
        .flatten();
    if let Some(code) = verdict {
        tracing::info!(reason = code, "learning adoption rolled back automatically");
        emit(
            inner,
            Event::LearningRolledBack {
                stage: LearnedStage::Recall,
                reason: Some(code.to_owned()),
            },
        );
    }
}

/// 評価が要るかを求め直し、承認待ちの数が変わっていれば知らせる。
fn refresh(inner: &Inner) {
    let Some(s) = inner.store.read().ok().and_then(|r| snapshot(inner, &r)) else {
        return;
    };
    let due = recall_on(inner) && plan(&s).is_ok();
    state(inner).eval_due = due;
    show_pending(inner, &s);
}

fn show_pending(inner: &Inner, s: &Snapshot) {
    let count = if s.switches.enabled {
        u32::try_from(s.ledger.pending().len() + stage3::pending_count(s)).unwrap_or(u32::MAX)
    } else {
        0
    };
    let mut st = state(inner);
    if st.pending_shown != Some(count) {
        st.pending_shown = Some(count);
        drop(st);
        emit(inner, Event::LearningPending { count });
    }
}

/// 起動の後に、承認待ちの数を知らせる (07 §2.1 の状態の行)。
pub(crate) fn startup(inner: &Inner) {
    if !inner.store.is_v06_root() {
        return;
    }
    if let Some(s) = inner.store.read().ok().and_then(|r| snapshot(inner, &r)) {
        show_pending(inner, &s);
    }
}

/// 長い待機の手順: 確かめ直しか評価を 1 回 (13 §4・§8.3)。同梱の較正の事例をリランカーで流し直す (落とされたら
/// 書かずに終える。書くのは落とされない task)。
pub(crate) async fn run_eval(inner: &Arc<Inner>) -> bool {
    if !recall_on(inner) {
        state(inner).eval_due = false;
        return false;
    }
    let Some((rerank, key)) = inner.reranker() else {
        state(inner).eval_due = false;
        return false;
    };
    // 仕事があるか (無ければ同梱の事例を流さない)。
    let ready = inner
        .store
        .read()
        .ok()
        .and_then(|r| snapshot(inner, &r))
        .is_some_and(|s| s.cal.as_ref().is_some_and(|(_, k)| *k == key) && plan(&s).is_ok());
    if !ready {
        state(inner).eval_due = false;
        return false;
    }
    let done = std::sync::Mutex::new(Vec::new());
    let bundled = match evorag_retrieval::calibrate::Bundled::load(inner.language.as_str())
        .run(&*rerank, &done, &mut |_, _| {})
        .await
    {
        Ok(rs) => rs
            .into_iter()
            .map(|c| BundledResult {
                relevant: c.kind != evorag_retrieval::calibrate::Kind::None,
                top: c.top,
                top_ok: c.top_ok,
            })
            .collect::<Vec<_>>(),
        Err(e) => {
            // 次の機会に流し直さないよう、印を下ろす (応答・印が増えたら求め直す)。
            tracing::warn!(error = %e, "bundled cases for learning not reranked");
            state(inner).eval_due = false;
            return false;
        }
    };
    // ここまでで落とされた (利用者が操作した) ときは印を残し、次の長い待機で流し直す。
    state(inner).eval_due = false;
    let outcome = Arc::new(std::sync::Mutex::new(None));
    let out = outcome.clone();
    // 確かめ直しに落ちたら、`recheck` の記録と自動の巻き戻し (13 §8.3) を 1 つの依頼で書く (段 3 の承認の評価と
    // 採用と同じ。途中で落ちて、落ちた確かめ直しだけが残り、戻さないまま使い続けることがない)。
    let wrote = write_records(inner, move |s| {
        let (cal, _) = s.cal.as_ref().ok_or(None)?;
        let scope = s.scope().ok_or(None)?;
        let p = plan(s).map_err(|_| None)?;
        let (body, passed, recheck_of) = match p {
            Plan::Recheck {
                adoption,
                delta,
                split,
            } => {
                let v = stage1::recheck(&split.holdout, &bundled, cal, delta);
                let mut b = AdoptionBody::new(STAGE_RECALL, &scope, ACTION_RECHECK);
                b.target = Some(adoption);
                b.origin = Some(ORIGIN_LEARNING_AUTO.to_owned());
                b.eval = Some(summary(cal, &split, &v));
                b.versions = versions(cal);
                (b, v.passed(), Some(adoption))
            }
            Plan::Evaluate {
                current,
                candidate,
                split,
            } => {
                let v = stage1::evaluate(
                    &split.holdout,
                    &bundled,
                    cal.with(current),
                    cal.with(candidate),
                );
                let mut b = AdoptionBody::new(STAGE_RECALL, &scope, ACTION_EVALUATE);
                b.origin = Some(ORIGIN_LEARNING_AUTO.to_owned());
                b.payload = Some(LearnedPayload {
                    numbers: candidate.numbers(),
                    ..LearnedPayload::default()
                });
                b.eval = Some(summary(cal, &split, &v));
                b.versions = versions(cal);
                (b, v.passed(), None)
            }
        };
        let back = match recheck_of {
            Some(adoption) if !passed => auto_rollback(s, adoption, watch::REASON_RECHECK, None),
            _ => None,
        };
        *out.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((passed, recheck_of.is_some(), back.is_some()));
        Ok(match back {
            Some(rollback) => Write::then(body, rollback),
            None => Write::one(body),
        })
    })
    .await;
    let result = *outcome.lock().unwrap_or_else(|e| e.into_inner());
    if wrote.is_ok() {
        match result {
            Some((true, false, _)) => emit(
                inner,
                Event::LearningCandidate {
                    stage: LearnedStage::Recall,
                },
            ),
            // 確かめ直しに落ちて、自動で戻した (13 §8.3)。
            Some((false, true, true)) => emit(
                inner,
                Event::LearningRolledBack {
                    stage: LearnedStage::Recall,
                    reason: Some(watch::REASON_RECHECK.to_owned()),
                },
            ),
            _ => {}
        }
    }
    refresh(inner);
    wrote.is_ok()
}

// ---------------------------------------------------------------------------------------------------------------
// `/learned` (13 §6.3、07 §3)
// ---------------------------------------------------------------------------------------------------------------

fn stage_view(s: &Stage) -> LearnedStage {
    match s {
        Stage::Recall => LearnedStage::Recall,
        Stage::Variant => LearnedStage::Variant,
        Stage::Dictionary => LearnedStage::Dictionary,
        Stage::EntityAlias => LearnedStage::EntityAlias,
        Stage::QueryWords => LearnedStage::QueryWords,
        Stage::Other(n) => LearnedStage::Other(n.clone()),
    }
}

fn num(v: f64) -> String {
    format!("{v:.3}")
}

/// 段 1 の変わるもの (前 → 後)。
fn changes(cal: Option<&Calibrated>, before: Delta, after: Option<Delta>) -> Vec<LearnedChange> {
    let Some(cal) = cal else {
        return Vec::new();
    };
    let (b, a) = (cal.with(before), after.map(|d| cal.with(d)));
    vec![
        LearnedChange {
            name: "threshold".into(),
            before: Some(num(b.threshold)),
            after: a.map(|p| num(p.threshold)),
        },
        LearnedChange {
            name: "floor".into(),
            before: Some(num(b.floor)),
            after: a.map(|p| num(p.floor)),
        },
    ]
}

/// 一覧に要る、記録の読み取りの外のもの (段 3 の表示の語・使える対応付け・段 2 の止まっている理由)。
struct ListExtra {
    words: stage3::Words,
    usable: evorag_memory::LearnedMaps,
    variant: Option<LearningStop>,
}

/// 一覧を作る。
fn list(s: &Snapshot, x: &ListExtra) -> LearnedList {
    let cal = s.cal.as_ref().map(|(c, _)| *c);
    let in_use = s.in_use();
    let current = s
        .scope()
        .and_then(|sc| s.ledger.current(STAGE_RECALL, &sc))
        .and_then(|a| delta_of(a.payload))
        .unwrap_or_default();
    let mut pending: Vec<LearnedCandidate> = s
        .ledger
        .pending()
        .into_iter()
        .map(|(id, b)| {
            let e = b.eval.as_ref();
            let base = base_of(e).or(cal);
            LearnedCandidate {
                id,
                stage: stage_view(&Stage::parse(&b.stage)),
                changes: changes(base.as_ref(), current, delta_of(b.payload.as_ref())),
                evidence: LearnedEvidence {
                    cases: e.map_or(0, |e| e.cases),
                    improved: e.and_then(|e| e.improved),
                    worsened: e.and_then(|e| e.worsened),
                    p: e.and_then(|e| e.p).map(num),
                    false_rate: e.and_then(|e| e.false_rate).map(num),
                },
                at: id.timestamp(),
            }
        })
        .collect();
    pending.extend(stage3::pending(s, &x.words));
    let adopted = s
        .ledger
        .active()
        .into_iter()
        .map(|a| {
            let upstream = stage3::is_stage3(a.stage.name());
            LearnedAdoption {
                id: a.id,
                at: a.id.timestamp(),
                stage: stage_view(&a.stage),
                changes: if upstream {
                    stage3::changes(
                        a.stage.name(),
                        a.payload
                            .cloned()
                            .as_ref()
                            .unwrap_or(&LearnedPayload::default()),
                        &x.words,
                    )
                } else {
                    changes(
                        cal.as_ref().or(base_of(a.eval).as_ref()),
                        Delta::default(),
                        delta_of(a.payload),
                    )
                },
                watch: if upstream {
                    s.watch3(a.id).map(|(p, _)| stage3::learned_watch(&p))
                } else {
                    s.watch(a.id).map(|(p, _)| LearnedWatch {
                        fires: u32::try_from(p.fires).unwrap_or(u32::MAX),
                        need: u32::try_from(WATCH_FIRES).unwrap_or(u32::MAX),
                        until: p.until,
                    })
                },
                in_use: if upstream {
                    stage3::in_use(s, a.stage.name(), a.payload, &x.usable)
                } else {
                    in_use == Some(a.id)
                },
                downstream: s.ledger.rollback_plan(a.id).unwrap_or_default(),
            }
        })
        .collect();
    let rolled_back = s
        .ledger
        .rollbacks()
        .into_iter()
        .rev()
        .take(ROLLED_SHOWN)
        .map(|r| LearnedRollback {
            id: r.id,
            at: r.id.timestamp(),
            stage: stage_view(&r.stage),
            auto: r.auto,
            reason: r.reason.map(|x| x.code.clone()),
            also: u32::try_from(r.also.len()).unwrap_or(u32::MAX),
        })
        .collect();
    let mut stops = plan(s).err().unwrap_or_default();
    if s.switches.enabled {
        stops.extend(x.variant.clone());
        if !s.switches.stage_on(&Stage::Dictionary) {
            stops.push(LearningStop::StageOff(LearnedStage::Dictionary));
        }
    }
    LearnedList {
        enabled: s.switches.enabled,
        stops,
        pending,
        adopted,
        rolled_back,
        merges: stage3::merges(s, &x.words, &x.usable),
    }
}

fn read_list(inner: &Inner) -> Option<LearnedList> {
    let r = inner.store.read().ok()?;
    let s = snapshot(inner, &r)?;
    let usable = crate::ledgers::directive_set(&r, inner.language)
        .map(|set| stage3::maps_of(&s.ledger, s.switches.stage_on(&Stage::Dictionary)).usable(&set))
        .unwrap_or_default();
    let x = ListExtra {
        words: stage3::words(inner, &r),
        usable,
        variant: enabled(inner).then(|| stage3::variant_stop(inner)),
    };
    Some(list(&s, &x))
}

/// `ShowLearned`。
pub(crate) fn show(inner: &Arc<Inner>) {
    match read_list(inner) {
        Some(list) => emit(inner, Event::LearnedInfo { list }),
        None => emit(
            inner,
            Event::LearnedRejected {
                error: Message::new(MessageKey::LearnedNotFound),
                list: None,
            },
        ),
    }
}

/// 操作の命令。
#[derive(Debug, Clone)]
pub(crate) enum Op {
    Approve(Id, Option<u8>),
    Reject(Id),
    Rollback(Option<Id>),
    Merge(Box<(evorag_types::api::UnitRef, evorag_types::api::UnitRef)>),
    Unmerge(Id),
}

fn reject_msg(key: MessageKey) -> Option<Message> {
    Some(Message::new(key))
}

/// 承認の前の確かめ (13 §5.4・§6.1、07 §3 の `/learned approve`)。
fn approve_body(s: &Snapshot, id: Id) -> Result<AdoptionBody, Option<Message>> {
    let b = s
        .ledger
        .get(id)
        .filter(|b| b.action == ACTION_EVALUATE)
        .ok_or_else(|| reject_msg(MessageKey::LearnedNotFound))?;
    if !s.switches.enabled {
        return Err(reject_msg(MessageKey::LearnedOff));
    }
    let stage = Stage::parse(&b.stage);
    if !s.switches.stage_on(&stage) {
        return Err(Some(
            Message::new(MessageKey::LearnedStageOff).arg("switch", switch_key(&stage)),
        ));
    }
    if s.ledger.state(id) != Some(CandidateState::Pending) {
        return Err(reject_msg(MessageKey::LearnedStale));
    }
    // 材料の版 (較正の値の版とリランカー) が変わった候補は採らない (13 §6.1)。
    let base = base_of(b.eval.as_ref());
    let fresh = s.cal.as_ref().is_some_and(|(cal, _)| {
        base.is_some_and(|x| x.version == cal.version) && s.scope().as_deref() == Some(&b.scope)
    });
    if !fresh {
        return Err(reject_msg(MessageKey::LearnedStale));
    }
    if let Some(p) = s.watching_any() {
        return Err(Some(
            Message::new(MessageKey::LearnedWatching)
                .arg("until", crate::localtime::datetime(p.until.as_millis())),
        ));
    }
    // 切片の事例が忘れる・削除で減ったら採らない (13 §4.2)。
    if let Some(range) = b.eval.as_ref().and_then(|e| e.holdout) {
        let have = s
            .cases
            .iter()
            .filter(|c| c.query >= range.from && c.query <= range.to)
            .count();
        if have < MIN_SLICE {
            return Err(Some(
                Message::new(MessageKey::LearnedNoSlice)
                    .arg("have", have.to_string())
                    .arg("need", MIN_SLICE.to_string()),
            ));
        }
    }
    let mut a = AdoptionBody::new(&b.stage, &b.scope, evorag_memory::ACTION_ADOPT);
    a.target = Some(id);
    if let Some((cal, _)) = &s.cal {
        a.versions = versions(cal);
    }
    Ok(a)
}

fn reject_body(s: &Snapshot, id: Id) -> Result<AdoptionBody, Option<Message>> {
    let b = s
        .ledger
        .get(id)
        .filter(|b| b.action == ACTION_EVALUATE)
        .ok_or_else(|| reject_msg(MessageKey::LearnedNotFound))?;
    if s.ledger.state(id) != Some(CandidateState::Pending) {
        return Err(reject_msg(MessageKey::LearnedStale));
    }
    let mut a = AdoptionBody::new(&b.stage, &b.scope, ACTION_REJECT);
    a.target = Some(id);
    Ok(a)
}

fn rollback_body(s: &Snapshot, id: Option<Id>) -> Result<AdoptionBody, Option<Message>> {
    let target = match id {
        Some(id) => id,
        None => {
            s.ledger
                .latest_active()
                .ok_or_else(|| reject_msg(MessageKey::LearnedNothing))?
                .id
        }
    };
    let a = s
        .ledger
        .active()
        .into_iter()
        .find(|a| a.id == target)
        .ok_or_else(|| reject_msg(MessageKey::LearnedNotFound))?;
    let also = s
        .ledger
        .rollback_plan(target)
        .ok_or_else(|| reject_msg(MessageKey::LearnedNotFound))?;
    let mut b = AdoptionBody::new(a.stage.name(), a.scope, ACTION_ROLLBACK);
    b.target = Some(target);
    b.also = also;
    if let Some((cal, _)) = &s.cal {
        b.versions = versions(cal);
    }
    Ok(b)
}

/// `ApproveLearned`・`RejectLearned`・`RollbackLearned`。v0.6 より前の根では断る。
pub(crate) fn run(inner: &Arc<Inner>, op: Op) {
    let worker = inner.clone();
    drop(tokio::spawn(async move {
        if !worker.store.is_v06_root() {
            emit(
                &worker,
                Event::LearnedRejected {
                    error: Message::new(MessageKey::LearnedOff),
                    list: None,
                },
            );
            return;
        }
        let done = match &op {
            Op::Approve(..) => LearnedOp::Approved,
            Op::Reject(_) => LearnedOp::Rejected,
            Op::Rollback(_) => LearnedOp::RolledBack,
            Op::Merge(_) => LearnedOp::Merged,
            Op::Unmerge(_) => LearnedOp::Unmerged,
        };
        let decider = worker.clone();
        let result = write_records(&worker, move |s| match op {
            Op::Approve(id, _) if s.ledger.get(id).is_some() => approve_body(s, id).map(Write::one),
            Op::Approve(id, canonical) => stage3::approve(&decider, s, id, canonical),
            Op::Reject(id) if stage3::is_candidate(s, id) => stage3::reject(s, id),
            Op::Reject(id) => reject_body(s, id).map(Write::one),
            Op::Rollback(id) => rollback_body(s, id).map(Write::one),
            Op::Merge(pair) => stage3::merge(&decider, s, &pair.0, &pair.1),
            Op::Unmerge(id) => stage3::unmerge(s, id),
        })
        .await;
        refresh(&worker);
        let list = read_list(&worker);
        match (result, list) {
            (Ok(_), Some(list)) => emit(&worker, Event::LearnedUpdated { op: done, list }),
            (Ok(_), None) => {}
            (Err(e), list) => emit(
                &worker,
                Event::LearnedRejected {
                    error: e.unwrap_or_else(|| Message::new(MessageKey::LearnedNotSaved)),
                    list,
                },
            ),
        }
    }));
}

/// 見張りの期間 (Fire した応答の数と日数、13 §5.5。確認の画面に示す)。
pub const WATCH_PERIOD: (usize, i64) = (WATCH_FIRES, WATCH_DAYS);

#[cfg(test)]
mod tests {
    //! 見張りの標本を範囲で読む形 ([`load_samples`]・[`stage3::load_upstream`]) が、全件を読んで選ぶ形 (直す前の
    //! 作り。ここに写しを置く) と同じ標本を返すことと、読む記録の数が根の件数に依らないこと。

    use evorag_learn::watch::UpstreamSample;
    use evorag_memory::{
        AssistantTurn, DirectiveBody, DirectiveOp, KIND_DIRECTIVE, KIND_SESSION, RecallRecord,
        TurnObs, TurnState, Writes,
    };
    use evorag_store::testutil::TempDir;
    use evorag_store::{OpenOptions, Store, WriteRequest, Writer, WriterHandle};
    use evorag_types::{Clock, ManualClock, UuidV7Gen};

    use super::*;

    const KEY: &str = "rr-a";
    const T0: i64 = 1_795_000_000_000;

    struct Root {
        _dir: TempDir,
        store: Arc<Store>,
        handle: WriterHandle,
        thread: Option<std::thread::JoinHandle<()>>,
        clock: Arc<ManualClock>,
        ids: Arc<UuidV7Gen>,
    }

    impl Drop for Root {
        fn drop(&mut self) {
            self.handle.shutdown();
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    impl Root {
        fn open(dir: TempDir) -> Self {
            let clock = Arc::new(ManualClock::new(Timestamp::from_millis(T0)));
            let (kinds, plan) = evorag_memory::v06_root();
            let (store, _) = Store::open_with(
                OpenOptions {
                    data_root: dir.path().to_path_buf(),
                    evorag_version: "0.6.0".into(),
                    kinds,
                    clock: clock.clone(),
                    ids: Arc::new(UuidV7Gen::with_seed(clock.clone(), 1)),
                    config_file: None,
                },
                plan,
            )
            .expect("open the v0.6 root");
            let store = Arc::new(store);
            let (writer, handle) = Writer::new(store.clone()).expect("a writer");
            let thread = std::thread::spawn(move || writer.run());
            Self {
                _dir: dir,
                store,
                handle,
                thread: Some(thread),
                ids: Arc::new(UuidV7Gen::with_seed(clock.clone(), 2)),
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

        /// 往復 `n` 番を書く (応答の Fire・リランカー・印・信号・指示は `n` で決まる)。
        fn pair(&self, session: Id, n: usize) {
            self.clock.advance(60_000);
            let s = self.get(KIND_SESSION, session);
            let (u, ops) = self
                .writes()
                .user_turn(&s, &format!("question {n}"))
                .expect("an utterance");
            self.write(ops);
            self.clock.advance(1_000);
            let s = self.get(KIND_SESSION, session);
            let ue = self.get(KIND_TURN, u);
            let (a, ops) = self
                .writes()
                .assistant_turn(
                    &s,
                    &ue,
                    AssistantTurn {
                        state: TurnState::Completed,
                        text: "ok".into(),
                        model_key: None,
                        generation: None,
                        attached: Vec::new(),
                        error: None,
                        recall: Some(RecallRecord {
                            decision: if n.is_multiple_of(3) {
                                RecallDecision::Abstain
                            } else {
                                RecallDecision::Fire
                            },
                            sources: Vec::new(),
                        }),
                        obs: Some(TurnObs {
                            reranker: Some((if n % 11 == 5 { "rr-b" } else { KEY }).into()),
                            ..TurnObs::default()
                        }),
                    },
                )
                .expect("a reply");
            self.write(ops);
            if n % 7 == 1 {
                let (_, ops) = self
                    .writes()
                    .recall_feedback(&RecallFeedbackBody {
                        op: if n % 14 == 1 {
                            FEEDBACK_IRRELEVANT
                        } else {
                            FEEDBACK_ATTACH
                        }
                        .into(),
                        answer: a,
                        target: u,
                        score: None,
                        reranker: Some(KEY.into()),
                    })
                    .expect("feedback");
                self.write(ops);
            }
            for (k, kind) in [
                (4, SignalKind::Bad),
                (9, SignalKind::Retry),
                (5, SignalKind::Good),
            ] {
                if n % k == 2 {
                    let (_, ops) = self.writes().signal(kind, a, None).expect("a signal");
                    self.write(ops);
                }
            }
            if n % 13 == 3 {
                self.clock.advance(500);
                let op = match n % 3 {
                    0 => DirectiveOp::Forget,
                    1 => DirectiveOp::Revert,
                    _ => DirectiveOp::Private,
                };
                let (_, ops) = self
                    .writes()
                    .directive(&DirectiveBody::new(op))
                    .expect("a directive");
                self.write(ops);
            }
        }

        /// `days` 日のあいだ、1 日 `per_day` 往復を書く (日の始まりから)。
        fn days(&self, session: Id, days: usize, per_day: usize, n: &mut usize) {
            for _ in 0..days {
                let day_start = self.clock.now().as_millis();
                for _ in 0..per_day {
                    self.pair(session, *n);
                    *n += 1;
                }
                let next = day_start + DAY_MS;
                self.clock
                    .advance(next.saturating_sub(self.clock.now().as_millis()));
            }
        }
    }

    /// 直す前の段 1 の見張りの標本 (すべての Fire した応答を読む)。
    fn all_samples(r: &ReadTxn<'_>, key: &str) -> Vec<Sample> {
        let mut irrelevant = BTreeSet::new();
        r.for_each(KIND_RECALL_FEEDBACK, |x| {
            if let Read::Ok(e) = x
                && let Ok(b) = e.body_as::<RecallFeedbackBody>()
                && b.op == FEEDBACK_IRRELEVANT
            {
                irrelevant.insert(b.answer);
            }
            true
        })
        .expect("feedback");
        let bad = all_bad(r);
        let mut out = Vec::new();
        r.for_each(KIND_TURN, |x| {
            if let Read::Ok(e) = x
                && let Some(s) = fired(&e, key)
            {
                out.push(Sample {
                    irrelevant: irrelevant.contains(&e.id),
                    bad_or_retry: bad.contains(&e.id),
                    ..s
                });
            }
            true
        })
        .expect("turns");
        out.sort_by_key(|s| s.at);
        out
    }

    fn all_bad(r: &ReadTxn<'_>) -> BTreeSet<Id> {
        let mut bad = BTreeSet::new();
        r.for_each(KIND_SIGNAL, |x| {
            if let Read::Ok(e) = x
                && let Ok(b) = e.body_as::<SignalBody>()
                && matches!(b.kind, SignalKind::Bad | SignalKind::Retry)
            {
                bad.insert(b.target);
            }
            true
        })
        .expect("signals");
        bad
    }

    /// 直す前の段 3 の見張りの標本 (すべての応答と指示を読む)。
    fn all_upstream(r: &ReadTxn<'_>) -> Vec<UpstreamSample> {
        let mut governed: Vec<Timestamp> = Vec::new();
        r.for_each(KIND_DIRECTIVE, |x| {
            if let Read::Ok(e) = x
                && let Ok(b) = e.body_as::<DirectiveBody>()
                && matches!(b.op(), DirectiveOp::Forget | DirectiveOp::Revert)
            {
                governed.push(e.id.timestamp());
            }
            true
        })
        .expect("directives");
        governed.sort();
        let bad = all_bad(r);
        let mut answers: Vec<Id> = Vec::new();
        r.for_each(KIND_TURN, |x| {
            if let Read::Ok(e) = x
                && let Ok(t) = e.body_as::<TurnBody>()
                && t.role == TurnRole::Assistant
            {
                answers.push(e.id);
            }
            true
        })
        .expect("turns");
        answers.sort();
        answers
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let at = id.timestamp();
                let next = answers.get(i + 1).map(|n| n.timestamp());
                let from = governed.partition_point(|g| *g < at);
                UpstreamSample {
                    at,
                    governed: governed
                        .get(from)
                        .is_some_and(|g| next.is_none_or(|n| *g < n)),
                    bad_or_retry: bad.contains(id),
                }
            })
            .collect()
    }

    fn counted<T>(f: impl FnOnce() -> T) -> (T, usize) {
        VISITED.with(|c| c.set(0));
        let out = f();
        (out, VISITED.with(std::cell::Cell::get))
    }

    /// 範囲で読んだ標本が、全件から選んだ期間と比べる前の期間の標本と同じであること。
    fn assert_same(r: &ReadTxn<'_>, start: Timestamp, what: &str) {
        let all = all_samples(r, KEY);
        let period = watch::in_period(&all, start);
        let mut want = watch::before_period(&all, start, period.len());
        want.extend(period);
        assert_eq!(load_samples(r, KEY, start), want, "stage 1 samples, {what}");
        let all = all_upstream(r);
        let period = watch::upstream_in_period(&all, start);
        let mut want = watch::upstream_before(&all, start, period.len());
        want.extend(period);
        assert_eq!(
            stage3::load_upstream(r, start),
            want,
            "stage 3 samples, {what}"
        );
    }

    fn root(name: &str) -> Root {
        Root::open(TempDir::new(name))
    }

    fn session(root: &Root) -> Id {
        let (id, ops) = root.writes().create_session("s").expect("a session");
        root.write(ops);
        id
    }

    /// 見張りの始まりを、根の前・途中・日数の上限・Fire の数の上限・最後の応答の後に置いても、範囲で読んだ標本は
    /// 直す前の全件の標本から選んだものと同じ (判定の入力が変わらない)。
    ///
    /// verifies: 13 §5.5 (見張りの期間と比べる前の期間の標本)
    #[test]
    fn ranged_watch_samples_match_the_full_scan() {
        let root = root("learning-ranged-samples");
        let s = session(&root);
        let mut n = 0;
        root.days(s, 30, 4, &mut n);
        let dense = root.clock.now();
        root.days(s, 30, 15, &mut n);
        let end = root.clock.now();
        let r = root.store.read().expect("read");
        let day = |d: i64| Timestamp::from_millis(T0 + d * DAY_MS);
        for (start, what) in [
            (Timestamp::from_millis(0), "before the root"),
            (day(0), "the first day"),
            (
                Timestamp::from_millis(T0 + 5 * DAY_MS + 61_000),
                "inside a day",
            ),
            (day(10), "the day limit"),
            (dense, "the fire limit"),
            (day(40), "late"),
            (
                Timestamp::from_millis(end.as_millis() - 3 * DAY_MS),
                "near the end",
            ),
            (end, "after the last answer"),
        ] {
            assert_same(&r, start, what);
        }
    }

    /// 根の古い会話を 2 倍にしても、見張りの標本を読むときに読む記録の数は変わらない (応答のたびの裏の処理の費用が、
    /// それまでの会話の量に比例しない)。
    ///
    /// verifies: 13 §13 (計算の量)
    #[test]
    fn watch_samples_read_the_same_records_however_old_the_root_is() {
        const PER_DAY: usize = 6;
        const SHORT: usize = 40;
        const LONG: usize = 2 * SHORT;
        let visits = |name: &str, old_days: usize| {
            let root = root(name);
            let s = session(&root);
            // 見張りの始まりの往復の番号を、どちらの根でも同じにする (印・信号・指示の並びが同じになる)。
            let mut n = (LONG - old_days) * PER_DAY;
            root.days(s, old_days, PER_DAY, &mut n);
            let start = root.clock.now();
            root.days(s, 10, PER_DAY, &mut n);
            let r = root.store.read().expect("read");
            assert_same(&r, start, name);
            let (a, read1) = counted(|| load_samples(&r, KEY, start));
            let (b, read3) = counted(|| stage3::load_upstream(&r, start));
            assert!(!a.is_empty() && !b.is_empty());
            let (turns, _) = r.count_ids(KIND_TURN).expect("count");
            (read1, read3, turns)
        };
        let (s1, s3, turns) = visits("learning-visits-short", SHORT);
        let (l1, l3, long_turns) = visits("learning-visits-long", LONG);
        assert!(long_turns > turns * 3 / 2, "{long_turns} vs {turns}");
        assert_eq!((l1, l3), (s1, s3), "records read for the watch samples");
        assert!(
            s1 < usize::try_from(turns).expect("a count") / 2,
            "{s1} of {turns}"
        );
    }

    #[test]
    fn the_id_floor_splits_ids_by_time() {
        let t = Timestamp::from_millis(T0);
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(T0 - 1)));
        let ids = UuidV7Gen::with_seed(clock.clone(), 7);
        let before = evorag_types::IdGen::next_id(&ids);
        clock.advance(1);
        let at = evorag_types::IdGen::next_id(&ids);
        assert!(before < id_floor(t) && id_floor(t) <= at);
        assert_eq!(id_floor(t).timestamp(), t);
        assert_eq!(
            id_floor(Timestamp::from_millis(-5)),
            Id::from_bytes([0; 16])
        );
    }
}
