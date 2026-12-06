//! 採用の後の見張りと自動の巻き戻しの判定 (13 §5.5)。
//!
//! 見張りの期間は、採用 (か、通った確かめ直し) の後の Fire した応答 [`WATCH_FIRES`] 件か [`WATCH_DAYS`] 日の早い方。
//! 期間の率を、採用の前の同じ数の Fire した応答と比べる。
//!
//! 作りの細目 (M6.8、13 §5.5 に書いた):
//! - 段 1 の見張りの標本は、その範囲のリランカーで判定して Fire した応答。率は「無関係」の印が付いた応答の割合と、
//!   `/bad`・`/retry` が付いた応答の割合。比べる前の期間は、採用の前の Fire した応答のうち、後の期間と同じ数の
//!   最も新しいもの。
//! - 率は、2 つの期間の和で条件を付けた二項分布の片側の正確検定で、p が 0.05 未満で後の率が高いときに悪化とする。
//! - 添えたトークン数の平均と TTFT の中央値は、両方の期間に 10 件以上の値があるときだけ比べ、20% を超えて増えたら
//!   悪化とする (少ない件数では揺れで戻さないため)。
//! - 判定は見張りの間、裏の処理の短い待機のたびに、そこまでの標本で行う (悪化に早く気付くため。戻すのは前の採用済み
//!   の状態へ戻すだけなので、承認を求めない)。期間を終えた後は判定しない。

use evorag_types::Timestamp;

use crate::{ALPHA, DAY_MS, WATCH_DAYS, WATCH_FIRES, WATCH_GROWTH, stats};

/// TTFT とトークン数を比べるのに要る、各期間の値の数。
pub const MIN_VALUES: usize = 10;

/// 悪化の理由の符号 (`adoption` の `reason.code`)。
pub const REASON_IRRELEVANT: &str = "irrelevant";
pub const REASON_BAD_RETRY: &str = "bad_retry";
pub const REASON_TOKENS: &str = "tokens";
pub const REASON_TTFT: &str = "ttft";
/// 確かめ直し (13 §8.3) に落ちた。
pub const REASON_RECHECK: &str = "recheck";

/// 見張りの標本 1 つ (Fire した応答 1 つ)。値と本文は持たない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    pub at: Timestamp,
    /// 「無関係」の印が付いた。
    pub irrelevant: bool,
    /// `/bad` か `/retry` が付いた。
    pub bad_or_retry: bool,
    /// 引用の枠のトークン数。
    pub tokens: Option<u32>,
    /// TTFT (ms)。
    pub ttft: Option<u32>,
}

/// 見張りの進み具合。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    /// 期間に入った Fire した応答の数 (上限まで)。
    pub fires: usize,
    /// 期間の終わりの時刻 (日数の上限)。
    pub until: Timestamp,
    /// 期間を終えた。
    pub done: bool,
}

/// 見張りの進み具合: `start` に始めて、今 `now`、期間の Fire した応答が `fires` 件。
#[must_use]
pub fn progress(start: Timestamp, now: Timestamp, fires: usize) -> Progress {
    let until = Timestamp::from_millis(start.as_millis().saturating_add(WATCH_DAYS * DAY_MS));
    Progress {
        fires: fires.min(WATCH_FIRES),
        until,
        done: fires >= WATCH_FIRES || now >= until,
    }
}

/// 見張りの期間に入る標本 (時刻の順の `samples` のうち、`start` 以後の最初の [`WATCH_FIRES`] 件で、期間の終わりより
/// 前のもの)。
#[must_use]
pub fn in_period(samples: &[Sample], start: Timestamp) -> Vec<Sample> {
    let until = start.as_millis().saturating_add(WATCH_DAYS * DAY_MS);
    samples
        .iter()
        .filter(|s| s.at >= start && s.at.as_millis() < until)
        .take(WATCH_FIRES)
        .copied()
        .collect()
}

/// 比べる前の期間 (`start` より前の、最も新しい `n` 件)。
#[must_use]
pub fn before_period(samples: &[Sample], start: Timestamp, n: usize) -> Vec<Sample> {
    let before: Vec<Sample> = samples.iter().filter(|s| s.at < start).copied().collect();
    before[before.len().saturating_sub(n)..].to_vec()
}

/// 判定の結果。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Verdict {
    /// 悪くなっていない。
    Fine,
    /// 悪くなった (理由の符号と、後の期間の率か増えの比)。
    Worse { code: &'static str, rate: f64 },
}

#[allow(clippy::cast_precision_loss)]
fn rate_worse(after: &[Sample], before: &[Sample], f: fn(&Sample) -> bool) -> Option<f64> {
    let count = |s: &[Sample]| u32::try_from(s.iter().filter(|x| f(x)).count()).unwrap_or(u32::MAX);
    let len = |s: &[Sample]| u32::try_from(s.len()).unwrap_or(u32::MAX);
    let (xa, na, xb, nb) = (count(after), len(after), count(before), len(before));
    if na == 0 || nb == 0 {
        return None;
    }
    let (ra, rb) = (f64::from(xa) / f64::from(na), f64::from(xb) / f64::from(nb));
    (ra > rb && stats::rate_increase_p(xa, na, xb, nb) < ALPHA).then_some(ra)
}

#[allow(clippy::cast_precision_loss)]
fn mean(v: &[u32]) -> f64 {
    v.iter().map(|x| f64::from(*x)).sum::<f64>() / v.len() as f64
}

fn median(v: &mut [u32]) -> f64 {
    v.sort_unstable();
    let n = v.len();
    if n % 2 == 1 {
        f64::from(v[n / 2])
    } else {
        f64::midpoint(f64::from(v[n / 2 - 1]), f64::from(v[n / 2]))
    }
}

fn grew(after: f64, before: f64) -> Option<f64> {
    (before > 0.0 && after > before * (1.0 + WATCH_GROWTH)).then(|| after / before - 1.0)
}

/// 後の期間 `after` を前の期間 `before` と比べる (段 1 の見る率、13 §5.5 の表)。
#[must_use]
pub fn judge(after: &[Sample], before: &[Sample]) -> Verdict {
    if let Some(rate) = rate_worse(after, before, |s| s.irrelevant) {
        return Verdict::Worse {
            code: REASON_IRRELEVANT,
            rate,
        };
    }
    if let Some(rate) = rate_worse(after, before, |s| s.bad_or_retry) {
        return Verdict::Worse {
            code: REASON_BAD_RETRY,
            rate,
        };
    }
    let values = |s: &[Sample], f: fn(&Sample) -> Option<u32>| -> Vec<u32> {
        s.iter().filter_map(f).collect()
    };
    let (ta, tb) = (values(after, |s| s.tokens), values(before, |s| s.tokens));
    if ta.len() >= MIN_VALUES
        && tb.len() >= MIN_VALUES
        && let Some(rate) = grew(mean(&ta), mean(&tb))
    {
        return Verdict::Worse {
            code: REASON_TOKENS,
            rate,
        };
    }
    let (mut fa, mut fb) = (values(after, |s| s.ttft), values(before, |s| s.ttft));
    if fa.len() >= MIN_VALUES
        && fb.len() >= MIN_VALUES
        && let Some(rate) = grew(median(&mut fa), median(&mut fb))
    {
        return Verdict::Worse {
            code: REASON_TTFT,
            rate,
        };
    }
    Verdict::Fine
}

/// 段 2・段 3 の見張りの悪化の符号: `/memory revert`・忘れるの操作の率 (13 §5.5 の表)。
pub const REASON_GOVERNANCE: &str = "governance";

/// 段 2・段 3 の見張りの悪化の符号: 関門で捨てた候補の数 (13 §5.5 の表と作りの細目 (M6.8))。
pub const REASON_GATE: &str = "gate";

/// 段 3 の見張りの関門で捨てた数の比べ (13 §5.5 の作りの細目 (M6.8)): 見張りの期間に始まった区切りの台帳を、見張る
/// 採用の対応付けを入れて導いたときに関門で捨てた候補の数 `with` と、その対応付けだけを除いて導いたときの数
/// `without` を比べる。同じ候補の組を 2 回導くので、増えた数 `with − without` を「悪くなった候補」、減った候補は
/// 無いとみなした符号検定 (片側の正確検定) で、p が 0.05 未満 (5 件以上の増え) なら悪化とする (少なくとも増えた数の
/// 候補が悪くなっているので、悪化を見落とさない側に倒す)。率は捨てた数の比 (`with ÷ without`。`without` が 0 なら
/// `with`)。
#[must_use]
pub fn judge_gates(with: usize, without: usize) -> Verdict {
    let d = u32::try_from(with.saturating_sub(without)).unwrap_or(u32::MAX);
    if d == 0 || stats::mcnemar_one_sided(d, 0) >= ALPHA {
        return Verdict::Fine;
    }
    #[allow(clippy::cast_precision_loss)]
    let rate = if without == 0 {
        with as f64
    } else {
        with as f64 / without as f64
    };
    Verdict::Worse {
        code: REASON_GATE,
        rate,
    }
}

/// 段 2・段 3 の見張りの標本 1 つ (応答 1 つ。値と本文は持たない、13 §5.5)。
///
/// 作りの細目 (M6.8、13 §5.5 に書いた): 標本は Fire したかに依らないすべての応答。`governed` は、その応答の後 (次の
/// 応答まで) に利用者が忘れるか `/memory revert` の指示を書いたこと。関門で捨てた率は、応答の標本ではなく、見張りの
/// 期間の区切りを対応付けの有無で 2 回導いて比べる ([`judge_gates`])。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpstreamSample {
    pub at: Timestamp,
    pub governed: bool,
    pub bad_or_retry: bool,
}

fn as_sample(u: &UpstreamSample) -> Sample {
    Sample {
        at: u.at,
        irrelevant: u.governed,
        bad_or_retry: u.bad_or_retry,
        tokens: None,
        ttft: None,
    }
}

/// 段 2・段 3 の見張りの期間の標本 ([`in_period`] と同じ数え方。応答 [`WATCH_FIRES`] 件か [`WATCH_DAYS`] 日)。
#[must_use]
pub fn upstream_in_period(samples: &[UpstreamSample], start: Timestamp) -> Vec<UpstreamSample> {
    let until = start.as_millis().saturating_add(WATCH_DAYS * DAY_MS);
    samples
        .iter()
        .filter(|s| s.at >= start && s.at.as_millis() < until)
        .take(WATCH_FIRES)
        .copied()
        .collect()
}

/// 段 2・段 3 の比べる前の期間 ([`before_period`] と同じ)。
#[must_use]
pub fn upstream_before(
    samples: &[UpstreamSample],
    start: Timestamp,
    n: usize,
) -> Vec<UpstreamSample> {
    let before: Vec<UpstreamSample> = samples.iter().filter(|s| s.at < start).copied().collect();
    before[before.len().saturating_sub(n)..].to_vec()
}

/// 段 2・段 3 の後の期間 `after` を前の期間 `before` と比べる (13 §5.5 の表: 忘れる・`/memory revert` の率、
/// `/bad`・`/retry` の率)。
#[must_use]
pub fn judge_upstream(after: &[UpstreamSample], before: &[UpstreamSample]) -> Verdict {
    let a: Vec<Sample> = after.iter().map(as_sample).collect();
    let b: Vec<Sample> = before.iter().map(as_sample).collect();
    if let Some(rate) = rate_worse(&a, &b, |s| s.irrelevant) {
        return Verdict::Worse {
            code: REASON_GOVERNANCE,
            rate,
        };
    }
    if let Some(rate) = rate_worse(&a, &b, |s| s.bad_or_retry) {
        return Verdict::Worse {
            code: REASON_BAD_RETRY,
            rate,
        };
    }
    Verdict::Fine
}

#[cfg(test)]
mod tests {
    use super::*;

    /// verifies: 13 §5.5 (段 3 の見張りの関門で捨てた数: 5 件以上増えたら悪化)
    #[test]
    fn more_gate_discards_with_the_mapping_are_worse() {
        assert_eq!(judge_gates(4, 0), Verdict::Fine);
        assert_eq!(judge_gates(10, 6), Verdict::Fine);
        assert_eq!(judge_gates(3, 9), Verdict::Fine);
        assert_eq!(
            judge_gates(5, 0),
            Verdict::Worse {
                code: REASON_GATE,
                rate: 5.0
            }
        );
        assert!(matches!(
            judge_gates(12, 6),
            Verdict::Worse {
                code: REASON_GATE,
                ..
            }
        ));
    }

    /// 段 3 の採用の後に忘れるの操作が増えたら、悪化と判定する (13 §5.5 の表の段 2・段 3)。
    #[test]
    fn more_forgets_after_an_upstream_adoption_are_worse() {
        let s = |at: i64, governed: bool| UpstreamSample {
            at: Timestamp::from_millis(at),
            governed,
            bad_or_retry: false,
        };
        let before: Vec<UpstreamSample> = (0..100).map(|i| s(i, i % 25 == 0)).collect();
        let after: Vec<UpstreamSample> = (100..200).map(|i| s(i, i % 4 == 0)).collect();
        assert!(matches!(
            judge_upstream(&after, &before),
            Verdict::Worse {
                code: REASON_GOVERNANCE,
                ..
            }
        ));
        assert_eq!(judge_upstream(&before, &before), Verdict::Fine);
        assert_eq!(
            upstream_in_period(&after, Timestamp::from_millis(150)).len(),
            50
        );
        assert_eq!(
            upstream_before(&after, Timestamp::from_millis(150), 10).len(),
            10
        );
    }

    fn sample(at: i64, irrelevant: bool) -> Sample {
        Sample {
            at: Timestamp::from_millis(at),
            irrelevant,
            bad_or_retry: false,
            tokens: Some(500),
            ttft: Some(800),
        }
    }

    #[test]
    fn the_period_ends_at_300_fires_or_28_days() {
        let start = Timestamp::from_millis(0);
        assert!(!progress(start, Timestamp::from_millis(DAY_MS), 299).done);
        assert!(progress(start, Timestamp::from_millis(DAY_MS), 300).done);
        assert!(progress(start, Timestamp::from_millis(28 * DAY_MS), 3).done);
        let s: Vec<Sample> = (0..400).map(|i| sample(i, false)).collect();
        assert_eq!(in_period(&s, Timestamp::from_millis(10)).len(), 300);
        assert_eq!(before_period(&s, Timestamp::from_millis(10), 50).len(), 10);
    }

    /// 悪化を注入する (「無関係」の率を 5% から 20% にする) と、悪化と判定する (13 §5.5 の終わり)。
    #[test]
    fn a_worse_irrelevant_rate_is_detected() {
        let before: Vec<Sample> = (0..100).map(|i| sample(i, i % 20 == 0)).collect();
        let after: Vec<Sample> = (100..200).map(|i| sample(i, i % 5 == 0)).collect();
        assert!(matches!(
            judge(&after, &before),
            Verdict::Worse {
                code: REASON_IRRELEVANT,
                ..
            }
        ));
        let same: Vec<Sample> = (100..200).map(|i| sample(i, i % 20 == 0)).collect();
        assert_eq!(judge(&same, &before), Verdict::Fine);
        assert_eq!(judge(&after, &[]), Verdict::Fine);
    }

    #[test]
    fn slower_answers_are_detected_with_enough_values() {
        let before: Vec<Sample> = (0..20).map(|i| sample(i, false)).collect();
        let mut after: Vec<Sample> = (20..40).map(|i| sample(i, false)).collect();
        for s in &mut after {
            s.ttft = Some(1_000);
        }
        assert!(matches!(
            judge(&after, &before),
            Verdict::Worse {
                code: REASON_TTFT,
                ..
            }
        ));
        assert_eq!(judge(&after[..5], &before), Verdict::Fine);
    }
}
