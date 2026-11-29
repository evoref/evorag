//! 裏の処理 (04 §4、FR-301・FR-504)。
//!
//! 手順は 2 種類ある。
//! - **起動後の点検** (モデルの点検 06 §3.3、リランカーの較正 05 §3.7): TUI を開いた後に、入力が途切れ
//!   (`CHECK_QUIET`)、応答を作っていない間に流す。`memory.sleep_time` と `idle_seconds` には縛らない。
//! - **sleep-time の手順** (埋め込み、ノート、事実の抽出と統合など。M2.5 から): 操作の無い時間が `idle` を
//!   過ぎてから。
//!
//! どちらも、利用者が操作したら ([`super::Core::touch`]) 動いている手順の future を落とす。LLM の要求は
//! 接続ごと閉じるので、llama-server の処理も止まる (06 §4)。止めたところまでの結果は、作り直せるものだけを
//! 残し、次の機会に続ける。電池で `on_battery = "stop"` のときと、空きが足りないときは、どちらも動かない。
//! 要る手順は状態から求める (記録の有無を見る。job が無いことを「要らない」とみなさない)。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use evorag_types::api::{BackgroundState, Event};

use crate::power::Power;
use crate::{Inner, emit, is_running};

/// 起動後の点検を始めるまでの、入力の途切れ (06 §4 の「入力している間は出さない」)。
const CHECK_QUIET: Duration = Duration::from_secs(2);
/// 終えた直後にまだ要る手順 (結果を保存できなかったなど) を、次に試すまでの間 (要求を送り続けないため)。
const BACKOFF: Duration = Duration::from_secs(300);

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
}

impl Default for SleepConfig {
    /// 仕様の既定 (動かす、60 秒、`reduce`)。
    fn default() -> Self {
        Self {
            enabled: true,
            idle: Duration::from_secs(60),
            on_battery: OnBattery::Reduce,
        }
    }
}

impl SleepConfig {
    /// 試験のため: 操作が無ければすぐに動かす。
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
    /// ノートの検索の鍵を作る (04 §2、04 §4 の手順 2)。sleep-time の手順。
    Notes,
    /// 事実の候補を抽出して統合する (04 §5.2.1、04 §4 の手順 3・5)。訂正の候補もここで見つける (04 §6)。
    /// sleep-time の手順。
    Extract,
    /// 訂正の候補を検証し、検証済みの訂正を統合する (04 §6、04 §4 の手順 4・5)。抽出の後に置く (抽出の呼び出しを
    /// すべて終えてから検証に移る)。sleep-time の手順。
    Verify,
    /// 事実の検索の鍵を索引に合わせ、事実の表を作り直す (04 §5.4・§5.5、04 §4 の手順 6・7)。sleep-time の手順。
    FactTable,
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
    /// 導き終えた後にプロファイルを作り直し、変わっていて差し替えの時機が来ていれば次のターンの分を先に処理させる
    /// (04 §4 の手順 6・§5.4、v0.5 の根)。区切りの鍵の後に置く。LLM の要求は `/tokenize` だけ。
    Profile,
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
    let waiting = |s: Step| skip.get(&s).is_some_and(|t| t.elapsed() < BACKOFF);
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
    if !waiting(Step::Profile) && crate::profile::needed(inner) {
        return Some(Step::Profile);
    }
    if !waiting(Step::Notes) && crate::notes::needed(inner) {
        return Some(Step::Notes);
    }
    if !waiting(Step::Extract) && crate::extraction::needed(inner) {
        return Some(Step::Extract);
    }
    if !waiting(Step::Verify) && crate::correction::needed(inner) {
        return Some(Step::Verify);
    }
    if !waiting(Step::FactTable) && crate::fact_table::needed(inner) {
        return Some(Step::FactTable);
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
    let waiting = |s: Step| skip.get(&s).is_some_and(|t| t.elapsed() < BACKOFF);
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
    if !inner.sleep.enabled {
        return Vec::new();
    }
    [
        (Step::Forget, crate::forgets::needed(inner)),
        (Step::Embed, crate::embedding::needed(inner)),
        (Step::Ledgers, crate::ledgers::needed(inner)),
        (Step::Derive, crate::ledgers::derive::needed(inner)),
        (Step::SegmentKeys, crate::ledgers::keys::needed(inner)),
        (Step::UnitKeys, crate::ledgers::unit_keys::needed(inner)),
        (Step::Profile, crate::profile::needed(inner)),
        (Step::Notes, crate::notes::needed(inner)),
        (Step::Extract, crate::extraction::needed(inner)),
        (Step::Verify, crate::correction::needed(inner)),
        (Step::FactTable, crate::fact_table::needed(inner)),
    ]
    .into_iter()
    .filter(|(_, needed)| *needed)
    .map(|(s, _)| format!("{s:?}"))
    .collect()
}

/// 残っている手順の数が変わっていれば、状態の行に知らせる (07 §2.1)。
pub(crate) fn show_pending(inner: &Inner) {
    let n = u32::try_from(remaining_steps(inner).len()).unwrap_or(u32::MAX);
    if inner.pending_shown.swap(n, Ordering::SeqCst) != n {
        emit(inner, Event::BackgroundPending { steps: n });
    }
}

/// 要る手順があるか (待たせている手順を除く)。
pub(crate) fn pending(inner: &Inner) -> bool {
    !pending_steps(inner).is_empty()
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
        // 待たせている手順 (共有して、待ち合わせの判定でも見る)。
        let backoff = inner
            .backoff
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // 操作の世代を、動かすと決める前に覚える (決めた後の操作を取りこぼさないため)。
        let generation = inner.activity.generation();
        match next(&inner, &backoff) {
            Ok(step) => {
                set_state(&inner, BackgroundState::Working);
                let result = run_step(&inner, step, generation).await;
                tracing::info!(?step, ?result, "background step");
                set_state(&inner, resting(&inner));
                show_pending(&inner);
                if let Some(progressed) = result {
                    // 終えたのに、進まずにまだ要る (保存できなかったなど) なら、しばらく待たせる。
                    // 少しでも進んだ手順は待たせない (残りは次の回で続ける)。
                    if !progressed && next(&inner, &backoff) == Ok(step) {
                        tracing::warn!(?step, "background step still needed; backing off");
                        inner
                            .backoff
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(step, Instant::now());
                    }
                    continue;
                }
            }
            Err(BackgroundState::Idle) => set_state(&inner, resting(&inner)),
            Err(state) => set_state(&inner, state),
        }
        // 1 秒ごとに見直す。利用者の操作と、役割の変化 (`kick`) でも見直す。
        tokio::select! {
            () = tokio::time::sleep(Duration::from_secs(1)) => {}
            () = inner.activity.kicked() => {}
        }
    }
}

/// 手順を 1 つ動かす。利用者が操作したら future を落として止め、`None` を返す。終えたら、進んだか
/// (埋め込みは 1 件でも足せたか飛ばしたか。ほかの手順は「進まなかった」として、まだ要れば待たせる)。
async fn run_step(inner: &Arc<Inner>, step: Step, generation: u64) -> Option<bool> {
    if matches!(step, Step::Ledgers | Step::Derive) {
        // 落とすと止めたところまでを書けない (台帳) か、関門の結果の覚えを失う (導出) ので、手順が自分で操作を
        // 見て止める (04 §5.2.1 の「止められたとき」、04 §4 の「譲る」)。世代は、手順が待つ準備をした後に確かめる。
        inner.working.store(true, Ordering::SeqCst);
        let done = if step == Step::Ledgers {
            crate::ledgers::run(inner, generation).await
        } else {
            crate::ledgers::derive::run(inner, generation).await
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
            Step::Notes => crate::notes::run(inner).await,
            Step::Extract => crate::extraction::run(inner).await,
            Step::Verify => crate::correction::run(inner).await,
            Step::FactTable => crate::fact_table::run(inner).await,
            Step::Cleanup => crate::run_cleanup_jobs(inner).await,
            Step::Forget => {
                crate::forgets::recheck(inner).await;
                false
            }
            Step::Ledgers | Step::Derive => false,
            Step::SegmentKeys => crate::ledgers::keys::sync(inner).await,
            Step::UnitKeys => crate::ledgers::unit_keys::sync(inner).await,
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
        progressed = work => Some(progressed),
        () = touched => None,
    };
    inner.working.store(false, Ordering::SeqCst);
    done
}
