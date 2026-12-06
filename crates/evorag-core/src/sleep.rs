//! 裏の処理 (04 §4、FR-301・FR-504)。
//!
//! 手順は 2 種類ある。
//! - **起動後の点検** (モデルの点検 06 §3.3、リランカーの較正 05 §3.7): TUI を開いた後に、入力が途切れ
//!   (`CHECK_QUIET`)、応答を作っていない間に流す。`memory.sleep_time` と `idle_seconds` には縛らない。
//! - **sleep-time の手順** (忘れるの当て直し、埋め込み、区切りの呼び出し、導出、鍵、プロファイルなど): 操作の無い
//!   時間が `idle` を過ぎてから。
//!
//! どちらも、利用者が操作したら ([`super::Core::touch`]) 動いている手順の future を落とす。LLM の要求は
//! 接続ごと閉じるので、llama-server の処理も止まる (06 §4)。止めたところまでの結果は、作り直せるものだけを
//! 残し、次の機会に続ける。電池で `on_battery = "stop"` のときと、空きが足りないときは、どちらも動かない。
//! 要る手順は状態から求める (記録の有無を見る。job が無いことを「要らない」とみなさない)。
//!
//! **前景の実行** (`evorag sleep`、07 §5・04 §4 の「手動の実行」、[`start_foreground`]): 同じ手順を同じ関数
//! ([`run_step`]) で、待機の時間・`memory.sleep_time`・電池の設定を見ずに、残りが無くなるまで続けて流す。「譲る」の
//! 相手は利用者の中止の操作 (`Command::StopSleep` と、ほかの操作) で、止めたら手順が裏の処理と同じく飛んでいる
//! 要求を落とし、止めたところまでを書いて終える。流している間は、裏の回 ([`run`]) は手順を動かさない (手順の鍵
//! `Foreground::steps` を前景の実行が持つ)。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use evorag_types::api::{BackgroundState, Event, SleepOutcome, SleepStep, SleepSummary};

use crate::power::Power;
use crate::{Inner, emit, is_running};

/// 起動後の点検を始めるまでの、入力の途切れ (06 §4 の「入力している間は出さない」)。
const CHECK_QUIET: Duration = Duration::from_secs(2);
/// 終えた直後にまだ要る手順 (結果を保存できなかったなど) を、次に試すまでの間 (要求を送り続けないため)。
const BACKOFF: Duration = Duration::from_secs(300);
/// 応答のスロットが処理中で、LLM の要求を出さずに終えた手順を、確かめ直すまでの間 (暫定。ほかのクライアントが長く
/// 生成している間に `/slots` を問い続けないため、04 §4 の「応答のスロットが使用中のとき」)。
const SLOT_RECHECK: Duration = Duration::from_secs(5);

/// 手順を終えた結果 ([`run_step`])。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ran {
    /// 終えた。進んだか (進まずにまだ要るなら、[`BACKOFF`] の間待たせる)。
    Finished(bool),
    /// 応答のスロットが処理中で、LLM の要求を出さずに終えた。失敗ではないので、[`SLOT_RECHECK`] の後に確かめ直す
    /// (04 §4 の「応答のスロットが使用中のとき」、06 §4)。
    SlotBusy,
}

/// 待たせている手順の、待ちが明ける時刻 (`skip` の値) を過ぎていないか。
fn waiting_in(skip: &HashMap<Step, Instant>, step: Step) -> bool {
    skip.get(&step).is_some_and(|until| Instant::now() < *until)
}

/// 電池で動いている間の扱い (07 §4.2 の `memory.on_battery`)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnBattery {
    /// 裏の処理は、操作の無い時間が `idle` の 5 倍になってから始める。
    Reduce,
    /// 電池でも変えない。
    Normal,
    /// 裏の処理を止める。
    Stop,
}

impl OnBattery {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "reduce" => Some(Self::Reduce),
            "normal" => Some(Self::Normal),
            "stop" => Some(Self::Stop),
            _ => None,
        }
    }
}

/// 裏の処理の設定 (07 §4.2 の `memory.sleep_time`・`idle_seconds`・`on_battery`)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SleepConfig {
    pub enabled: bool,
    pub idle: Duration,
    pub on_battery: OnBattery,
    /// 設定 `memory.organize` (記憶の整理、04 §5.7、07 §4.2、v0.6)。
    pub organize: bool,
    /// 設定 `memory.topic_titles` (話題の見出しの呼び出し、04 §5.7、v0.6)。`organize` が偽なら効かない。
    pub topic_titles: bool,
    /// 設定 `memory.long_idle_seconds` (長い待機の階層を始める入力の無い時間、04 §4、v0.6)。
    pub long_idle: Duration,
}

impl Default for SleepConfig {
    /// 仕様の既定 (動かす、60 秒、`reduce`、整理と見出しを動かす、長い待機は 600 秒)。
    fn default() -> Self {
        Self {
            enabled: true,
            idle: Duration::from_secs(60),
            on_battery: OnBattery::Reduce,
            organize: true,
            topic_titles: true,
            long_idle: Duration::from_secs(600),
        }
    }
}

impl SleepConfig {
    /// 試験のため: 操作が無ければすぐに動かす (長い待機の階層は既定の 600 秒のまま。試験が明示して縮める)。
    pub fn immediate() -> Self {
        Self {
            idle: Duration::ZERO,
            on_battery: OnBattery::Normal,
            ..Self::default()
        }
    }
}

/// 手順 (04 §4 の手順の一覧のうち、この版にあるもの)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Step {
    /// モデルの性質の点検 (06 §3.3)。起動後の点検。
    Probe,
    /// リランクのしきい値の較正 (05 §3.7)。起動後の点検。
    Calibrate,
    /// チャンクの埋め込みを作る (04 §4 の手順 1)。sleep-time の手順。
    Embed,
    /// 自動の退避 (03 §7.1、04 §4 の手順 7)。日をまたいで動いているとき。sleep-time の手順。
    Backup,
    /// 済まなかった整理の job (消した ID を索引と退避から除く、03 §7.3、04 §7.7 の 2・5) を試し直す。
    /// sleep-time の手順。
    Cleanup,
    /// 忘れるの当て直しの残り (DB の層と、入れ替えに失敗したジャーナルの書き直し) を確かめ直す (04 §7.2)。
    /// sleep-time のほかの手順の前に置く。
    Forget,
    /// 区切りを決め、区切りごとの 1 回の呼び出し (B2) で台帳を書く (04 §4 の手順 2・3、v0.5 の根)。埋め込みの後に
    /// 置く。利用者が操作したら、この手順は自分で要求を止め、止めたところまでを書く (`ledgers.rs`)。
    Ledgers,
    /// 台帳・指示・選択が変わったか、導出の指紋が合わないときに、全件の導出 (B3 → B4) で単位と指紋を書く (04 §4 の
    /// 手順 4・§5.3、v0.5 の根)。台帳の後、区切りの鍵の前に置く。LLM を使わない。利用者が操作したら、この手順は
    /// 段の間で自分で止める (`ledgers/derive.rs`)。
    Derive,
    /// 使う台帳の `keys` から区切りの鍵を作り、索引に合わせる (04 §5.5、04 §4 の手順 5、v0.5 の根)。導出の後に
    /// 置く (導出で private の印を付けた単位の値をふるう)。鍵の埋め込みは、次の回の埋め込みの手順が作る。
    SegmentKeys,
    /// 記録した単位から単位の鍵を作り、語彙の索引に合わせる (04 §5.5、04 §4 の手順 5、v0.5 の根)。区切りの鍵の後に
    /// 置く。
    UnitKeys,
    /// 単位の索引を今の単位に合わせる (05 §2.5、v0.6 の根)。単位の鍵の後に置く。
    UnitIndex,
    /// 話題の群を作り直す (04 §4 の短い待機の手順 4a・§5.7、v0.6 の根)。単位の索引の後に置く (埋め込み・区切りの
    /// 鍵・単位の索引が揃ってから)。LLM を使わない。
    Organize,
    /// 話題の見出しを呼ぶ (04 §4 の長い待機の手順 2・§5.7、v0.6 の根)。短い待機の手順をすべて終え、無操作が
    /// `memory.long_idle_seconds` を超え、AC 電源のときだけ動かす (前景の実行では条件を見ない)。利用者が操作したら、
    /// この手順は自分で要求を止める (`ledgers/titles.rs`)。
    Titles,
    /// 導き終えた後にプロファイルを作り直し、変わっていて差し替えの時機が来ていれば次のターンの分を先に処理させる
    /// (04 §4 の手順 6・§5.4、v0.5 の根)。区切りの鍵の後に置く。LLM の要求は `/tokenize` だけ。
    Profile,
    /// 別名の鍵を全件で求め直す (04 §5.9 の「導出として作り直す」、v0.6 の根)。`memory.alias_state` が今の版と
    /// 違う・無いときは短い待機で、確定していないきっかけがあるときは長い待機の始めに動かす。LLM を使わない。
    Aliases,
    /// 学習の事例を突き合わせ、採用の後の見張りを確かめる (13 §3.3・§5.5、v0.6 の根)。想起への操作・応答・信号が
    /// 増えたときの短い待機。LLM もリランカーも呼ばない。
    Learning,
    /// 学習の評価か確かめ直しを 1 回 (13 §4・§8.3、04 §4 の長い待機の手順 3、v0.6 の根)。同梱の較正の事例を
    /// リランカーで流し直す。1 日の評価の回数の上限 (13 §5.2) に達したら要らない。
    LearningEval,
}

impl Step {
    /// すべての手順。
    const ALL: [Self; 17] = [
        Self::Probe,
        Self::Calibrate,
        Self::Embed,
        Self::Backup,
        Self::Cleanup,
        Self::Forget,
        Self::Ledgers,
        Self::Derive,
        Self::SegmentKeys,
        Self::UnitKeys,
        Self::UnitIndex,
        Self::Organize,
        Self::Profile,
        Self::Titles,
        Self::Aliases,
        Self::Learning,
        Self::LearningEval,
    ];

    /// [`Self::ALL`] での位置 (手順を足したときに `ALL` へ入れ忘れないよう、試験が突き合わせる)。
    #[cfg(test)]
    const fn position(self) -> usize {
        match self {
            Self::Probe => 0,
            Self::Calibrate => 1,
            Self::Embed => 2,
            Self::Backup => 3,
            Self::Cleanup => 4,
            Self::Forget => 5,
            Self::Ledgers => 6,
            Self::Derive => 7,
            Self::SegmentKeys => 8,
            Self::UnitKeys => 9,
            Self::UnitIndex => 10,
            Self::Organize => 11,
            Self::Profile => 12,
            Self::Titles => 13,
            Self::Aliases => 14,
            Self::Learning => 15,
            Self::LearningEval => 16,
        }
    }
}

/// `step` だけを見るための待たせ方 (ほかの手順をすべて待たせる)。終えた手順が進まずにまだ要るかを確かめるときに、
/// その手順が終えたことで要るようになったほかの手順 (整理の後の区切りの鍵など) に隠されないようにする。隠されると
/// 待たせずにすぐ試し直し、済まない整理と鍵の手順を休みなく繰り返していた (08 §6)。
fn only(step: Step) -> HashMap<Step, Instant> {
    let far = Instant::now() + BACKOFF;
    Step::ALL
        .into_iter()
        .filter(|s| *s != step)
        .map(|s| (s, far))
        .collect()
}

/// sleep-time の手順を動かせる状態か。
fn sleep_ready(inner: &Inner) -> Result<(), BackgroundState> {
    let cfg = &inner.sleep;
    if !cfg.enabled {
        return Err(BackgroundState::Off);
    }
    let mut idle = cfg.idle;
    if (inner.probe.power)() == Power::Battery {
        match cfg.on_battery {
            OnBattery::Stop => return Err(BackgroundState::PausedBattery),
            OnBattery::Reduce => idle *= 5,
            OnBattery::Normal => {}
        }
    }
    if !crate::has_space(inner) {
        return Err(BackgroundState::PausedLowSpace);
    }
    // 次のターンの分の先の処理 (05 §4.5) が終わってから。
    if is_running(inner)
        || inner.pre.warming()
        || inner.activity.held.load(Ordering::SeqCst)
        || inner.activity.since() < idle
    {
        return Err(BackgroundState::Idle);
    }
    Ok(())
}

/// 要る sleep-time の手順 (状態から求める)。
fn next_sleep(inner: &Inner, skip: &HashMap<Step, Instant>) -> Option<Step> {
    let waiting = |s: Step| waiting_in(skip, s);
    if !waiting(Step::Forget) && crate::forgets::needed(inner) {
        return Some(Step::Forget);
    }
    if !waiting(Step::Embed) && crate::embedding::needed(inner) {
        return Some(Step::Embed);
    }
    if !waiting(Step::Ledgers) && crate::ledgers::needed(inner) {
        return Some(Step::Ledgers);
    }
    if !waiting(Step::Derive) && crate::ledgers::derive::needed(inner) {
        return Some(Step::Derive);
    }
    if !waiting(Step::SegmentKeys) && crate::ledgers::keys::needed(inner) {
        return Some(Step::SegmentKeys);
    }
    if !waiting(Step::UnitKeys) && crate::ledgers::unit_keys::needed(inner) {
        return Some(Step::UnitKeys);
    }
    if !waiting(Step::UnitIndex) && crate::ledgers::unit_index::needed(inner) {
        return Some(Step::UnitIndex);
    }
    if !waiting(Step::Organize) && crate::organize::step_needed(inner) {
        return Some(Step::Organize);
    }
    if !waiting(Step::Aliases) && crate::aliases::needed(inner) {
        return Some(Step::Aliases);
    }
    if !waiting(Step::Profile) && crate::profile::needed(inner) {
        return Some(Step::Profile);
    }
    if !waiting(Step::Learning) && crate::learning::needed(inner) {
        return Some(Step::Learning);
    }
    if !waiting(Step::Titles) && crate::ledgers::titles::needed(inner) && long_idle_ready(inner) {
        return Some(Step::Titles);
    }
    if !waiting(Step::Aliases) && crate::aliases::pending(inner) && long_idle_ready(inner) {
        return Some(Step::Aliases);
    }
    if !waiting(Step::LearningEval) && crate::learning::eval_needed(inner) && long_idle_ready(inner)
    {
        return Some(Step::LearningEval);
    }
    if !waiting(Step::Cleanup)
        && inner.startup_done.load(Ordering::SeqCst)
        && crate::cleanup_needed(inner)
    {
        return Some(Step::Cleanup);
    }
    if !waiting(Step::Backup)
        && inner.startup_done.load(Ordering::SeqCst)
        && inner.store.daily_backup_due(inner.backup_dir.as_deref())
    {
        return Some(Step::Backup);
    }
    None
}

/// 長い待機の手順を動かせるか (04 §4 の「長い待機の段取り」のきっかけ): 短い待機の手順が残っておらず、無操作が
/// `memory.long_idle_seconds` を超え、AC 電源で動いている (電池・分からないときは始めない)。前景の実行
/// (`evorag sleep`) では、電源と無操作の時間を見ない。
fn long_idle_ready(inner: &Inner) -> bool {
    let short_done = needed_steps(inner)
        .into_iter()
        .all(|s| matches!(s, Step::Titles | Step::LearningEval));
    if !short_done {
        return false;
    }
    inner.foreground.running.load(Ordering::SeqCst)
        || ((inner.probe.power)() == Power::Ac && inner.activity.since() >= inner.sleep.long_idle)
}

/// 次に動かす手順。動かせないときは、その理由の状態。
fn next(inner: &Inner, skip: &HashMap<Step, Instant>) -> Result<Step, BackgroundState> {
    let check =
        check_ready(inner).and_then(|()| next_check(inner, skip).ok_or(BackgroundState::Idle));
    if let Ok(step) = check {
        return Ok(step);
    }
    match sleep_ready(inner) {
        Ok(()) => next_sleep(inner, skip).ok_or(BackgroundState::Idle),
        // 点検を止めている理由 (電池・空き) を先に出す。
        Err(BackgroundState::Off | BackgroundState::Idle) => match check {
            Err(state @ (BackgroundState::PausedBattery | BackgroundState::PausedLowSpace)) => {
                Err(state)
            }
            _ => Err(sleep_ready(inner).err().unwrap_or(BackgroundState::Idle)),
        },
        Err(state) => Err(state),
    }
}

/// 起動後の点検を動かせる状態か。動かせないときは、その理由の状態。
fn check_ready(inner: &Inner) -> Result<(), BackgroundState> {
    if (inner.probe.power)() == Power::Battery && inner.sleep.on_battery == OnBattery::Stop {
        return Err(BackgroundState::PausedBattery);
    }
    if !crate::has_space(inner) {
        return Err(BackgroundState::PausedLowSpace);
    }
    if is_running(inner)
        || inner.activity.held.load(Ordering::SeqCst)
        || inner.activity.since() < CHECK_QUIET.min(inner.sleep.idle)
    {
        return Err(BackgroundState::Idle);
    }
    Ok(())
}

/// 要る起動後の点検 (状態から求める)。`skip` は、待たせている手順。
fn next_check(inner: &Inner, skip: &HashMap<Step, Instant>) -> Option<Step> {
    if !inner.background_checks {
        return None;
    }
    let waiting = |s: Step| waiting_in(skip, s);
    if !waiting(Step::Probe) && crate::needs_probe(inner) {
        return Some(Step::Probe);
    }
    if !waiting(Step::Calibrate) && crate::needs_calibration(inner) {
        return Some(Step::Calibrate);
    }
    None
}

/// 要る手順 (待たせている手順を除く。試験の待ち合わせと、時間切れのときの知らせ)。
pub(crate) fn pending_steps(inner: &Inner) -> Vec<String> {
    let backoff = inner
        .backoff
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mut out = Vec::new();
    if let Some(s) = next_check(inner, &backoff) {
        out.push(format!("{s:?}"));
    }
    if inner.sleep.enabled
        && let Some(s) = next_sleep(inner, &backoff)
    {
        out.push(format!("{s:?}"));
    }
    out
}

/// 残っている裏の処理の手順 (待たせているものも含む。起動の後の点検と退避は数えない。状態の行と観測値、
/// 07 §2.1・05 §3.6)。
pub(crate) fn remaining_steps(inner: &Inner) -> Vec<String> {
    remaining(inner)
        .into_iter()
        .map(|s| format!("{s:?}"))
        .collect()
}

/// [`remaining_steps`] の手順 (`memory.sleep_time = false` なら空)。
fn remaining(inner: &Inner) -> Vec<Step> {
    if inner.sleep.enabled {
        needed_steps(inner)
    } else {
        Vec::new()
    }
}

/// 要る sleep-time の手順 (待たせているものも含む。起動の後の点検と退避は数えない。`memory.sleep_time` を見ない)。
fn needed_steps(inner: &Inner) -> Vec<Step> {
    [
        (Step::Forget, crate::forgets::needed(inner)),
        (Step::Embed, crate::embedding::needed(inner)),
        (Step::Ledgers, crate::ledgers::needed(inner)),
        (Step::Derive, crate::ledgers::derive::needed(inner)),
        (Step::SegmentKeys, crate::ledgers::keys::needed(inner)),
        (Step::UnitKeys, crate::ledgers::unit_keys::needed(inner)),
        (Step::UnitIndex, crate::ledgers::unit_index::needed(inner)),
        (Step::Organize, crate::organize::step_needed(inner)),
        (Step::Profile, crate::profile::needed(inner)),
        (Step::Titles, crate::ledgers::titles::needed(inner)),
        (Step::Aliases, crate::aliases::needed(inner)),
        (Step::Learning, crate::learning::needed(inner)),
        (Step::LearningEval, crate::learning::eval_needed(inner)),
    ]
    .into_iter()
    .filter(|(_, needed)| *needed)
    .map(|(s, _)| s)
    .collect()
}

/// 残っている手順の数と残りの区切りの数が変わっていれば、状態の行に知らせる (07 §2.1)。残りの区切りの数は全区切りを
/// 読んで数えるので、区切りの呼び出しの手順が残っているときだけ数える ([`crate::ledgers::pending_segments`])。
pub(crate) fn show_pending(inner: &Inner) {
    let steps = remaining(inner);
    let segments = if steps.contains(&Step::Ledgers) {
        crate::ledgers::pending_segments(inner)
    } else {
        None
    };
    let shown = (u32::try_from(steps.len()).unwrap_or(u32::MAX), segments);
    let mut last = inner
        .pending_shown
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if *last != shown {
        *last = shown;
        drop(last);
        emit(
            inner,
            Event::BackgroundPending {
                steps: shown.0,
                segments,
            },
        );
    }
}

/// 要る手順があるか (待たせている手順を除く)。
pub(crate) fn pending(inner: &Inner) -> bool {
    !pending_steps(inner).is_empty()
}

/// 試験の待ち合わせ ([`crate::Core::settle_background`]): 手順を動かしておらず、要る手順も無いか。手順を動かす間は
/// 手順の鍵を持つので、鍵を取ってから要る手順を求める。鍵を取らずに求めると、手順が要る印を取った後・次の手順の印
/// (評価が要るなど) を立てる前に「要る手順が無い」と見て、その手順が終わった直後に返ることがあった。鍵を取った
/// ために裏の回が手順を動かせなかったかもしれないので、まだ要るなら見直させる。
pub(crate) fn settled(inner: &Inner) -> bool {
    let Ok(steps) = inner.foreground.steps.try_lock() else {
        return false;
    };
    let idle = !pending(inner) && !inner.working.load(Ordering::SeqCst);
    drop(steps);
    if !idle {
        inner.activity.kick();
    }
    idle
}

/// 起動後の点検が止められていないか (電池で `stop`)。
pub(crate) fn checks_allowed(inner: &Inner) -> bool {
    !((inner.probe.power)() == Power::Battery && inner.sleep.on_battery == OnBattery::Stop)
}

fn set_state(inner: &Inner, state: BackgroundState) {
    let mut cur = inner
        .background_state
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if *cur != state {
        *cur = state;
        drop(cur);
        emit(inner, Event::BackgroundState { state });
    }
}

/// 待っているときの状態 (設定で切っていれば「切っている」)。
fn resting(inner: &Inner) -> BackgroundState {
    if inner.sleep.enabled {
        BackgroundState::Idle
    } else {
        BackgroundState::Off
    }
}

/// 裏の処理を回す。終了のときに止める (task を abort して待つ)。
pub(crate) async fn run(inner: Arc<Inner>) {
    loop {
        if round(&inner).await {
            continue;
        }
        // 1 秒ごとに見直す。利用者の操作と、役割の変化 (`kick`) でも見直す。
        tokio::select! {
            () = tokio::time::sleep(Duration::from_secs(1)) => {}
            () = inner.activity.kicked() => {}
        }
    }
}

/// 裏の処理の 1 回り。手順を動かし終えて、すぐに見直すなら真。前景の実行を始めたコアでは動かさない。
async fn round(inner: &Arc<Inner>) -> bool {
    if inner.foreground.active.load(Ordering::SeqCst) {
        return false;
    }
    // 手順を動かす間は手順の鍵を持つ (前景の実行と同時に手順を動かさない)。
    let Ok(_steps) = inner.foreground.steps.try_lock() else {
        return false;
    };
    // 待たせている手順 (共有して、待ち合わせの判定でも見る)。
    let backoff = inner
        .backoff
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    // 操作の世代を、動かすと決める前に覚える (決めた後の操作を取りこぼさないため)。
    let generation = inner.activity.generation();
    match next(inner, &backoff) {
        Ok(step) => {
            set_state(inner, BackgroundState::Working);
            let result = run_step(inner, step, generation).await;
            tracing::info!(?step, ?result, "background step");
            set_state(inner, resting(inner));
            show_pending(inner);
            match result {
                // 応答のスロットが処理中: 失敗ではないので 5 分待たせず、数秒あけて確かめ直す (その間の状態は
                // 「待機中」、04 §4 の「応答のスロットが使用中のとき」)。
                Some(Ran::SlotBusy) => {
                    tracing::info!(
                        ?step,
                        "the reply slot is busy; the step is checked again soon"
                    );
                    inner
                        .backoff
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(step, Instant::now() + SLOT_RECHECK);
                    return true;
                }
                Some(Ran::Finished(progressed)) => {
                    // 終えたのに、進まずにまだ要る (保存できなかったなど) なら、しばらく待たせる。
                    // 少しでも進んだ手順は待たせない (残りは次の回で続ける)。
                    if !progressed && next(inner, &only(step)) == Ok(step) {
                        tracing::warn!(?step, "background step still needed; backing off");
                        inner
                            .backoff
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(step, Instant::now() + BACKOFF);
                    }
                    return true;
                }
                None => {}
            }
        }
        Err(BackgroundState::Idle) => set_state(inner, resting(inner)),
        Err(state) => set_state(inner, state),
    }
    false
}

// ---------------------------------------------------------------------------------------------------------------
// 前景の実行 (`evorag sleep`、07 §5)
// ---------------------------------------------------------------------------------------------------------------

/// 前景の実行の状態。
#[derive(Default)]
pub(crate) struct Foreground {
    /// 前景の実行を始めた (このコアでは、裏の回は手順を動かさない。`evorag sleep` は終えたら閉じる)。
    active: std::sync::atomic::AtomicBool,
    /// 流している (2 つ目の命令は受け付けない)。
    running: std::sync::atomic::AtomicBool,
    /// 手順を動かす間に持つ鍵 (裏の回と前景の実行が、同時に手順を動かさないため)。
    steps: tokio::sync::Mutex<()>,
    /// 始めた時刻 (進み具合の経過の時間)。
    started: std::sync::Mutex<Option<Instant>>,
    /// 流している task (終了のときに、止めさせてから待つ)。
    task: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Foreground {
    /// 流している task を取り出す (終了のとき)。
    pub(crate) fn take_task(&self) -> Option<tokio::task::JoinHandle<()>> {
        self.task.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

/// 前景の実行を始める (`Command::Sleep`)。終えたら [`Event::SleepFinished`] を知らせる。流している間の 2 つ目の
/// 命令は受け付けない (終えたときの知らせは 1 つ)。
pub(crate) fn start_foreground(inner: &Arc<Inner>) {
    if inner.foreground.running.swap(true, Ordering::SeqCst) {
        tracing::warn!("a foreground sleep is already running");
        return;
    }
    let worker = inner.clone();
    let task = tokio::spawn(async move {
        let summary = foreground(&worker).await;
        tracing::info!(
            outcome = ?summary.outcome,
            segments = summary.segments,
            ledgers = summary.ledgers,
            output_tokens = summary.output_tokens,
            elapsed_ms = summary.elapsed_ms,
            remaining = ?summary.remaining,
            remaining_segments = ?summary.remaining_segments,
            "foreground sleep finished"
        );
        worker.foreground.running.store(false, Ordering::SeqCst);
        emit(&worker, Event::SleepFinished { summary });
    });
    *inner
        .foreground
        .task
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(task);
}

/// 前景の実行の手順の名前。
fn step_name(step: Step) -> SleepStep {
    match step {
        Step::Probe => SleepStep::Probe,
        Step::Calibrate => SleepStep::Calibrate,
        Step::Forget => SleepStep::Forget,
        Step::Embed => SleepStep::Embed,
        // 見出しは台帳を書く LLM の呼び出しなので、台帳の手順として示す (作りの細目 (M6.5)、07 §5)。
        Step::Ledgers | Step::Titles => SleepStep::Ledgers,
        Step::Derive => SleepStep::Derive,
        Step::SegmentKeys | Step::UnitKeys | Step::UnitIndex | Step::Organize | Step::Aliases => {
            SleepStep::Index
        }
        Step::Profile => SleepStep::Profile,
        Step::Cleanup => SleepStep::Cleanup,
        Step::Backup => SleepStep::Backup,
        Step::Learning | Step::LearningEval => SleepStep::Learning,
    }
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// 前景の実行の進み具合を知らせる (流している間だけ)。
fn progress(inner: &Inner, step: SleepStep, remaining: Option<usize>) {
    if !inner.foreground.running.load(Ordering::SeqCst) {
        return;
    }
    let Some(started) = *inner
        .foreground
        .started
        .lock()
        .unwrap_or_else(|e| e.into_inner())
    else {
        return;
    };
    let steps = u32::try_from(foreground_remaining(inner).len()).unwrap_or(u32::MAX);
    emit(
        inner,
        Event::SleepProgress {
            step,
            remaining: remaining.map(|n| u64::try_from(n).unwrap_or(u64::MAX)),
            steps,
            elapsed_ms: millis(started.elapsed()),
        },
    );
}

/// 区切りの呼び出しの手順の進み具合 (残りの区切りの数。区切りを読んだ後と、区切りを 1 つ終えるたび)。
pub(crate) fn ledger_progress(inner: &Inner, remaining: usize) {
    progress(inner, SleepStep::Ledgers, Some(remaining));
}

/// まだ要る手順 (起動の後の点検と、退避・整理も含む。待たせているものも含む。`memory.sleep_time` を見ない)。
fn foreground_remaining(inner: &Inner) -> Vec<SleepStep> {
    let started = inner.startup_done.load(Ordering::SeqCst);
    let checks = [
        (
            Step::Probe,
            inner.background_checks && crate::needs_probe(inner),
        ),
        (
            Step::Calibrate,
            inner.background_checks && crate::needs_calibration(inner),
        ),
    ];
    let tail = [
        (Step::Cleanup, started && crate::cleanup_needed(inner)),
        (
            Step::Backup,
            started && inner.store.daily_backup_due(inner.backup_dir.as_deref()),
        ),
    ];
    let mut out: Vec<SleepStep> = Vec::new();
    let needed = checks
        .into_iter()
        .filter(|(_, n)| *n)
        .map(|(s, _)| s)
        .chain(needed_steps(inner))
        .chain(tail.into_iter().filter(|(_, n)| *n).map(|(s, _)| s));
    for s in needed {
        let name = step_name(s);
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// 次に動かす手順 (起動の後の点検を先に。待たせている手順を除く)。
fn next_foreground(inner: &Inner, skip: &HashMap<Step, Instant>) -> Option<Step> {
    next_check(inner, skip).or_else(|| next_sleep(inner, skip))
}

/// 前景の実行の本体。終わり方とまとめを返す。
async fn foreground(inner: &Arc<Inner>) -> SleepSummary {
    let started = Instant::now();
    // 利用者の中止の操作で止める (始める前の世代を覚え、変わったら止める。手順にも同じ世代を渡す)。
    let generation = inner.activity.generation();
    *inner
        .foreground
        .started
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(started);
    inner.foreground.active.store(true, Ordering::SeqCst);
    let stopped = || inner.activity.generation() != generation;
    // 裏の回が動かしている手順と、起動の後の突き合わせ (索引・ベクトルの索引を開く・退避) を終えるまで待つ (落とすと
    // 途中の結果を失うので、譲らせずに待つ)。待つ間も中止の操作で止める。
    let mut steps_lock = None;
    while !stopped() {
        if steps_lock.is_none() {
            steps_lock = inner.foreground.steps.try_lock().ok();
        }
        if steps_lock.is_some() && inner.startup_done.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let base = crate::ledgers::counters(inner);
    let mut skip: HashMap<Step, Instant> = HashMap::new();
    // 応答のスロットが処理中で待たせている手順 (失敗で待たせた手順と違い、待ちが明けたら確かめ直す)。
    let mut slot_waits: HashSet<Step> = HashSet::new();
    let mut outcome = None;
    loop {
        if stopped() || steps_lock.is_none() {
            outcome = Some(SleepOutcome::Stopped);
            break;
        }
        // 空きが足りないときは、裏の処理と同じく動かさない (03 §8)。
        if !crate::has_space(inner) {
            tracing::warn!("the foreground sleep stops: low disk space");
            outcome = Some(SleepOutcome::LowSpace);
            break;
        }
        let Some(step) = next_foreground(inner, &skip) else {
            // ほかに動かす手順が無くても、応答のスロットの空きを待っている手順があれば、待ちが明けるまで待って確かめ
            // 直す (04 §4 の「応答のスロットが使用中のとき」。待つ間も中止の操作で止める)。
            let now = Instant::now();
            let wake = slot_waits
                .iter()
                .filter_map(|s| skip.get(s).copied())
                .filter(|until| *until > now)
                .min();
            let Some(wake) = wake else {
                break;
            };
            while !stopped() && Instant::now() < wake {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            continue;
        };
        if step != Step::Ledgers {
            // 区切りの呼び出しは、区切りを読んだ後に手順が残りの数を知らせる。
            let items = if step == Step::Embed {
                crate::embedding::remaining(inner)
            } else {
                None
            };
            progress(inner, step_name(step), items);
        }
        set_state(inner, BackgroundState::Working);
        let result = run_step(inner, step, generation).await;
        tracing::info!(?step, ?result, "foreground step");
        set_state(inner, BackgroundState::Idle);
        show_pending(inner);
        match result {
            None => {
                outcome = Some(SleepOutcome::Stopped);
                break;
            }
            // 応答のスロットが処理中: 失敗ではないので、裏の処理と同じく数秒あけて確かめ直す (空けば続ける)。
            Some(Ran::SlotBusy) => {
                tracing::info!(
                    ?step,
                    "the reply slot is busy; the step is checked again soon"
                );
                skip.insert(step, Instant::now() + SLOT_RECHECK);
                slot_waits.insert(step);
            }
            // 終えたのに、進まずにまだ要る (失敗した・繋がらない) 手順は、裏の処理と同じく待たせる (同じ失敗を
            // 繰り返さない)。待たせた手順が残れば、手順の一部が失敗したとして終える。
            Some(Ran::Finished(false)) if next_foreground(inner, &only(step)) == Some(step) => {
                tracing::warn!(?step, "foreground step still needed; it is left for later");
                skip.insert(step, Instant::now() + BACKOFF);
                slot_waits.remove(&step);
            }
            Some(Ran::Finished(_)) => {
                slot_waits.remove(&step);
            }
        }
    }
    drop(steps_lock);
    let remaining = foreground_remaining(inner);
    let (memory, route) = crate::memory_role::resolve(inner);
    let remaining_segments = matches!(route, crate::MemoryRoute::Call(_))
        .then(|| u64::try_from(crate::ledgers::segments_to_call(inner).len()).unwrap_or(u64::MAX));
    // 区切りの呼び出しを出せない (memory の役割を止めている・点検に通らない) ときは、呼ぶ区切りが残っているかも
    // 判定できないので、片付け終えたとは言わない (07 §5 の 1。まとめに memory の状態を示す)。
    // 続けての失敗で区切りの呼び出しを止めたときは、残りが無くても 1 で終える (07 §5 の「呼ぶのをやめた区切り」)。
    // 呼ぶのをやめた区切り (`failed` の台帳を書いた区切り) は残りに数えない。
    let halted = crate::ledgers::halted(inner);
    let outcome = outcome.unwrap_or(
        if remaining.is_empty() && remaining_segments == Some(0) && !halted {
            SleepOutcome::Done
        } else {
            SleepOutcome::Failed
        },
    );
    let now = crate::ledgers::counters(inner);
    let failed = now
        .failed
        .iter()
        .filter_map(|(reason, n)| {
            let d = n.saturating_sub(base.failed.get(reason).copied().unwrap_or(0));
            (d > 0).then(|| ((*reason).to_owned(), d))
        })
        .collect();
    SleepSummary {
        failed,
        outcome,
        segments: now.called.saturating_sub(base.called),
        ledgers: now.written.saturating_sub(base.written),
        output_tokens: now.output_tokens.saturating_sub(base.output_tokens),
        elapsed_ms: millis(started.elapsed()),
        remaining,
        remaining_segments,
        memory,
    }
}

/// 手順を 1 つ動かす。利用者が操作したら future を落として止め、`None` を返す。終えたら、進んだか
/// (埋め込みは 1 件でも足せたか飛ばしたか。ほかの手順は「進まなかった」として、まだ要れば待たせる)。区切りの呼び出しが
/// 応答のスロットの処理中で呼ばずに終えたら [`Ran::SlotBusy`]。
async fn run_step(inner: &Arc<Inner>, step: Step, generation: u64) -> Option<Ran> {
    if step == Step::Titles {
        // 流れている要求を手順が自分で止める (`ledgers/titles.rs`)。
        inner.working.store(true, Ordering::SeqCst);
        let done = crate::ledgers::titles::run(inner, generation).await;
        inner.working.store(false, Ordering::SeqCst);
        return done;
    }
    if matches!(step, Step::Ledgers | Step::Derive) {
        // 落とすと止めたところまでを書けない (台帳) か、関門の結果の覚えを失う (導出) ので、手順が自分で操作を
        // 見て止める (04 §5.2.1 の「止められたとき」、04 §4 の「譲る」)。世代は、手順が待つ準備をした後に確かめる。
        inner.working.store(true, Ordering::SeqCst);
        let done = if step == Step::Ledgers {
            crate::ledgers::run(inner, generation).await
        } else {
            crate::ledgers::derive::run(inner, generation)
                .await
                .map(Ran::Finished)
        };
        inner.working.store(false, Ordering::SeqCst);
        return done;
    }
    let touched = inner.activity.touched_notify().notified();
    tokio::pin!(touched);
    // 待つ準備をしてから、世代が変わっていないかを確かめる (その間の操作を取りこぼさない)。
    touched.as_mut().enable();
    if inner.activity.generation() != generation {
        return None;
    }
    inner.working.store(true, Ordering::SeqCst);
    let work = async {
        // 手順の要求が飛んでいる間の印 (落とすと外れる。忘れるが、止まったことを確かめる、04 §7.2)。
        let _in_flight = inner.activity.request();
        match step {
            Step::Probe => {
                crate::probe_unprobed(inner).await;
                false
            }
            Step::Calibrate => {
                crate::calibrate_now(inner).await;
                false
            }
            Step::Embed => crate::embedding::run(inner).await,
            Step::Cleanup => crate::run_cleanup_jobs(inner).await,
            Step::Forget => {
                crate::forgets::recheck(inner).await;
                false
            }
            Step::Ledgers | Step::Derive | Step::Titles => false,
            Step::SegmentKeys => crate::ledgers::keys::sync(inner).await,
            Step::UnitKeys => crate::ledgers::unit_keys::sync(inner).await,
            Step::UnitIndex => crate::ledgers::unit_index::sync(inner).await,
            Step::Organize => crate::organize::run_step(inner).await,
            Step::Aliases => crate::aliases::run_step(inner, long_idle_ready(inner)).await,
            Step::Learning => crate::learning::run_short(inner).await,
            Step::LearningEval => crate::learning::run_eval(inner).await,
            Step::Profile => crate::profile::run(inner).await,
            Step::Backup => {
                // ファイルの写しは落とせないので、待つ (LLM の要求は出さない)。
                let worker = inner.clone();
                let _ = tokio::task::spawn_blocking(move || crate::backup_now(&worker)).await;
                false
            }
        }
    };
    let done = tokio::select! {
        progressed = work => Some(Ran::Finished(progressed)),
        () = touched => None,
    };
    // 埋め込み・区切りの鍵・単位の索引が進んだら、話題の群を確かめ直す (04 §5.7 の「作り直し」)。
    if matches!(done, Some(Ran::Finished(true)))
        && matches!(step, Step::Embed | Step::SegmentKeys | Step::UnitIndex)
    {
        crate::organize::touch(inner);
    }
    inner.working.store(false, Ordering::SeqCst);
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ALL` はすべての手順を 1 度ずつ持つ。抜けると、進まずに終えた手順を待たせる判定 ([`only`]) が抜けた手順に
    /// 隠され、済まない整理と鍵の手順を休みなく繰り返す (08 §6)。手順を足して [`Step::position`] の `match` が
    /// 通らなくなったら、`ALL` にも足す。
    #[test]
    fn all_lists_every_step_once() {
        for (i, step) in Step::ALL.into_iter().enumerate() {
            assert_eq!(step.position(), i, "{step:?} is out of place in Step::ALL");
        }
    }
}
