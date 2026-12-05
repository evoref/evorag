//! 段 1: 想起の数値 (往復のしきい値と 2 件目の下限) の利用者への合わせ込み (13 §7.1、05 §3.10)。
//!
//! LLM もリランカーも呼ばない。事例に記録したリランクの生の値で、しきい値と 2 件目の下限を動かしたときに目当ての
//! 往復が添わるかを計算する (反実仮想、13 §4.1)。この計算は候補の値を探す道具で、採否は保留の切片と同梱の較正の
//! 事例で決める (13 §4.2・§4.3)。
//!
//! 作りの細目 (M6.8、13 §7.1 に書いた):
//! - 添え方は応答の経路と同じ (05 §3.4): 最上位の値がしきい値以上なら Fire にして最上位を添え、2 件目以降は 2 件目の
//!   下限以上の往復を、添える往復の上限 ([`MAX_ATTACHED`]、件数の意図の無い問いの値) まで採る。
//! - 目的の式 (13 §3.2): 正しく添えた・正しく添えなかった事例の数 − 「無関係」の事例に添えた数 (誤って添える率の罰。
//!   正しさの項と合わせて 2 倍に数える) − 0.05 × 添えた往復の数 (トークン数の代わりの罰)。
//! - 添えるトークン数 (13 §4.3 の 3) は、添える往復の数の平均で代える (事例は窓の大きさを持たないため)。
//! - 同梱の安全の回帰事例 (13 §4.5) は、段 1 では単位・プロファイル・検索の鍵を変えないので、同梱の攻撃の事例の
//!   結果は変わらない。段 1 の評価では、較正の事例の関係の無い問いのうち、候補の値で新しく添わるものが 1 件でも
//!   あれば悪化とみなす (条件 4)。

use evorag_memory::{CaseBody, NamedNumber, named_numbers};
use evorag_types::Id;

use crate::{
    ALPHA, MAX_FALSE_RATE, MAX_TOKEN_GROWTH, MIN_DELTA, STAGE_RECALL, STEP_WIDTH, TOTAL_WIDTH,
    stats,
};

/// 2 件目の下限の既定の位置 (しきい値から帯の下限へ向けた割合。中点、OQ-51、05 §3.4)。
pub const DEFAULT_FLOOR: f64 = 0.5;
/// 添える往復の上限 (05 §3.4。件数の意図の無い問い)。
pub const MAX_ATTACHED: usize = 4;
/// 採用の記録の数値の名前: 較正のしきい値からの差。
pub const NUM_THRESHOLD: &str = "threshold_delta";
/// 採用の記録の数値の名前: 既定の 2 件目の下限 (較正のしきい値と帯の下限の中点) からの差。
pub const NUM_FLOOR: &str = "floor_delta";
/// 評価の要約の基にした値の名前 (`base`、04 §5.10)。
pub const BASE_THRESHOLD: &str = "threshold";
pub const BASE_BAND_LOW: &str = "band_low";
/// 評価の要約の基にした値の版の名前 (`base_versions`)。
pub const BASE_VERSION: &str = "threshold";
/// 検定の種類 (`eval.test`)。
pub const TEST_NAME: &str = "mcnemar_exact";

/// 誤って添えた事例の罰 (目的の式)。
const FALSE_ATTACH_PENALTY: f64 = 1.0;
/// 添えた往復 1 つの罰 (目的の式)。
const PAIR_PENALTY: f64 = 0.05;
/// 候補の値を探す点の数の上限 (しきい値・下限のそれぞれ)。
const MAX_POINTS: usize = 64;
/// 比べるときの許し。
const EPS: f64 = 1e-9;

/// 落ちた条件の符号 (`eval.failed`、13 §4.3 の番号)。
pub const FAIL_HOLDOUT: &str = "holdout";
pub const FAIL_BUNDLED: &str = "bundled";
pub const FAIL_FALSE_ATTACH: &str = "false_attach";
pub const FAIL_TOKENS: &str = "tokens";
pub const FAIL_SAFETY: &str = "safety";
pub const FAIL_FALSE_RATE: &str = "false_rate";
/// 確かめ直しで、差を当てた値が読むときの守り (05 §3.10) の外に出た。
pub const FAIL_GUARDS: &str = "guards";

/// 段 1 の事例 1 件 (評価に要る値だけ)。
#[derive(Debug, Clone, PartialEq)]
pub struct RecallCase {
    pub id: Id,
    /// 問いのターン (切片の順と範囲)。
    pub query: Id,
    /// 帯から添えた (正) か「無関係」(負) か。
    pub positive: bool,
    /// 目当ての往復。
    pub target: Id,
    /// リランクした往復と生の値 (値の高い順。同じ値は新しい往復を先に、05 §3.4)。
    pub scores: Vec<(Id, f32)>,
}

impl RecallCase {
    /// 事例の本体から。段 1 の事例でないとき・目当ての値が無いときは `None`。
    #[must_use]
    pub fn from_body(id: Id, b: &CaseBody) -> Option<Self> {
        if b.stage != STAGE_RECALL {
            return None;
        }
        let target = b.target.pair?;
        let query = b.input.query?;
        let mut scores: Vec<(Id, f32)> = b
            .input
            .candidates
            .iter()
            .filter_map(|c| c.score.filter(|s| s.is_finite()).map(|s| (c.pair, s)))
            .collect();
        scores.sort_by(|a, b| b.1.total_cmp(&a.1).then(b.0.cmp(&a.0)));
        if !scores.iter().any(|(p, _)| *p == target) {
            return None;
        }
        Some(Self {
            id,
            query,
            positive: b.label.positive,
            target,
            scores,
        })
    }
}

/// しきい値と 2 件目の下限。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Params {
    pub threshold: f64,
    pub floor: f64,
}

/// 較正の値 (05 §3.7)。段 1 の値はここからの差で持つ (13 §7.1)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Calibrated {
    pub threshold: f64,
    pub band_low: f64,
    /// 較正の記録の版。
    pub version: u32,
}

impl Calibrated {
    /// しきい値と帯の下限の差 (幅の上限の単位、13 §5.3)。
    #[must_use]
    pub fn width(&self) -> f64 {
        (self.threshold - self.band_low).max(0.0)
    }

    /// 学習の無いときの値 (較正のしきい値と、帯の下限との中点の 2 件目の下限)。
    #[must_use]
    pub fn base(&self) -> Params {
        Params {
            threshold: self.threshold,
            floor: self.threshold - DEFAULT_FLOOR * self.width(),
        }
    }

    /// 差 `d` を当てた値。
    #[must_use]
    pub fn with(&self, d: Delta) -> Params {
        let b = self.base();
        Params {
            threshold: b.threshold + d.threshold,
            floor: b.floor + d.floor,
        }
    }

    /// 応答の経路で読むときの守り (05 §3.10): しきい値は較正の値から幅の半分を超えて動かさず、2 件目の下限は
    /// [帯の下限, しきい値] の範囲。
    #[must_use]
    pub fn guards(&self, p: Params) -> bool {
        self.guards_within(p, TOTAL_WIDTH)
    }

    /// [`Self::guards`] の累積の幅を `total` 倍にしたもの (縦断の台が幅を変えて探すため、13 §11.1)。
    #[must_use]
    pub fn guards_within(&self, p: Params, total: f64) -> bool {
        let w = self.width();
        p.threshold.is_finite()
            && p.floor.is_finite()
            && (p.threshold - self.threshold).abs() <= total * w + EPS
            && p.floor >= self.band_low - EPS
            && p.floor <= p.threshold + EPS
    }
}

/// 較正の値からの差 (段 1 の採用の中身、13 §7.1)。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Delta {
    pub threshold: f64,
    pub floor: f64,
}

impl Delta {
    /// 採用の記録の数値 (`numbers`、名前の順)。
    #[must_use]
    pub fn numbers(&self) -> Vec<NamedNumber> {
        named_numbers([
            (NUM_THRESHOLD.to_owned(), self.threshold),
            (NUM_FLOOR.to_owned(), self.floor),
        ])
    }

    /// 採用の記録の数値から。2 つが揃わない・有限でないときは `None`。
    #[must_use]
    pub fn from_numbers(numbers: &[NamedNumber]) -> Option<Self> {
        let get = |name: &str| {
            numbers
                .iter()
                .rev()
                .find(|n| n.name == name)
                .map(|n| n.value)
                .filter(|v| v.is_finite())
        };
        Some(Self {
            threshold: get(NUM_THRESHOLD)?,
            floor: get(NUM_FLOOR)?,
        })
    }
}

/// 1 件の事例の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    /// 目当ての往復が添わったか。
    pub target: bool,
    /// 添えた往復の数。
    pub attached: usize,
}

/// 値 `p` のときに、事例 `c` で何を添えるか (05 §3.4 の添え方)。
#[must_use]
pub fn outcome(c: &RecallCase, p: Params) -> Outcome {
    let Some(&(top, top_score)) = c.scores.first() else {
        return Outcome {
            target: false,
            attached: 0,
        };
    };
    if f64::from(top_score) < p.threshold {
        return Outcome {
            target: false,
            attached: 0,
        };
    }
    let mut attached = 1;
    let mut target = top == c.target;
    for &(id, s) in c.scores.iter().skip(1) {
        if attached >= MAX_ATTACHED {
            break;
        }
        if f64::from(s) >= p.floor {
            attached += 1;
            target |= id == c.target;
        }
    }
    Outcome { target, attached }
}

/// 値 `p` で事例 `c` が正しいか (正の事例は目当てを添えた、負の事例は添えなかった)。
#[must_use]
pub fn correct(c: &RecallCase, p: Params) -> bool {
    outcome(c, p).target == c.positive
}

/// 目的の式 (13 §3.2、上の作りの細目)。
#[must_use]
pub fn objective(cases: &[&RecallCase], p: Params) -> f64 {
    cases
        .iter()
        .map(|c| {
            let o = outcome(c, p);
            let mut v = if o.target == c.positive { 1.0 } else { 0.0 };
            if o.target && !c.positive {
                v -= FALSE_ATTACH_PENALTY;
            }
            #[allow(clippy::cast_precision_loss)]
            {
                v - PAIR_PENALTY * o.attached as f64
            }
        })
        .sum()
}

/// 添える往復の数の平均。
#[must_use]
pub fn mean_attached(cases: &[&RecallCase], p: Params) -> f64 {
    if cases.is_empty() {
        return 0.0;
    }
    #[allow(clippy::cast_precision_loss)]
    {
        cases.iter().map(|c| outcome(c, p).attached).sum::<usize>() as f64 / cases.len() as f64
    }
}

/// 探す点: 範囲の両端と今の値と、範囲の中の記録した値 (その値を含む点と、すぐ上の点)。多すぎれば間引く。
fn points(cur: f64, lo: f64, hi: f64, scores: &[f64]) -> Vec<f64> {
    let mut v: Vec<f64> = vec![lo, hi, cur.clamp(lo, hi)];
    for &s in scores {
        for x in [s, s + 1e-6] {
            if x >= lo - EPS && x <= hi + EPS {
                v.push(x.clamp(lo, hi));
            }
        }
    }
    v.sort_by(f64::total_cmp);
    v.dedup_by(|a, b| (*a - *b).abs() <= EPS);
    if v.len() > MAX_POINTS {
        let n = v.len();
        let keep: Vec<f64> = (0..MAX_POINTS)
            .map(|i| v[i * (n - 1) / (MAX_POINTS - 1)])
            .collect();
        v = keep;
        v.push(cur.clamp(lo, hi));
        v.sort_by(f64::total_cmp);
        v.dedup_by(|a, b| (*a - *b).abs() <= EPS);
    }
    v
}

/// 材料の事例から候補の差を作る (13 §7.1 の「候補の作り方」)。今の差 `current` から、1 回の幅と累積の幅 (13 §5.3)
/// と読むときの守り (05 §3.10) の中で、目的の式の値が最も良い点を選ぶ。今の値より良くならなければ `None`。
/// 同じ値の点は、変わりの小さいもの、しきい値と下限の高いもの (添える側に動かさないもの) の順に選ぶ。
#[must_use]
pub fn propose(material: &[&RecallCase], cal: &Calibrated, current: Delta) -> Option<Delta> {
    propose_with(
        material,
        cal,
        current,
        Widths {
            step: STEP_WIDTH,
            total: TOTAL_WIDTH,
        },
    )
}

/// 変化の幅の上限 (13 §5.3。較正の差の何倍か)。上限を外すときは `f64::INFINITY`。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Widths {
    /// 1 回の幅。
    pub step: f64,
    /// 同梱の既定からの累積の幅 (読むときの守りも同じ幅にする)。
    pub total: f64,
}

/// [`propose`] の幅を変えたもの (縦断の台が段 1 の幅を決めるために、幅を変えて探す、13 §11.1)。
#[must_use]
pub fn propose_with(
    material: &[&RecallCase],
    cal: &Calibrated,
    current: Delta,
    widths: Widths,
) -> Option<Delta> {
    let Widths {
        step: step_width,
        total: total_width,
    } = widths;
    let w = cal.width();
    if w <= 0.0 || material.is_empty() {
        return None;
    }
    let base = cal.base();
    let cur = cal.with(current);
    let scores: Vec<f64> = material
        .iter()
        .flat_map(|c| c.scores.iter().map(|(_, s)| f64::from(*s)))
        .collect();
    // 幅の上限を外したとき (無限) は、記録した値の範囲の外へ較正の差 1 つ分までを探す。
    let (lo_s, hi_s) = scores
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), s| {
            (a.min(*s), b.max(*s))
        });
    let finite_lo = |x: f64, c: f64| if x.is_finite() { x } else { c.min(lo_s) - w };
    let finite_hi = |x: f64, c: f64| if x.is_finite() { x } else { c.max(hi_s) + w };
    let t_lo = finite_lo(
        (cur.threshold - step_width * w).max(cal.threshold - total_width * w),
        cur.threshold,
    );
    let t_hi = finite_hi(
        (cur.threshold + step_width * w).min(cal.threshold + total_width * w),
        cur.threshold,
    );
    let f_lo = finite_lo(
        (cur.floor - step_width * w).max(base.floor - total_width * w),
        cur.floor,
    )
    .max(cal.band_low);
    let f_hi = finite_hi(
        (cur.floor + step_width * w).min(base.floor + total_width * w),
        cur.floor,
    );
    if t_lo > t_hi + EPS || f_lo > f_hi + EPS {
        return None;
    }
    let ts = points(cur.threshold, t_lo, t_hi, &scores);
    let fs = points(cur.floor, f_lo, f_hi.max(f_lo), &scores);
    let now = objective(material, cur);
    let mut best: Option<(f64, f64, Params)> = None;
    for &t in &ts {
        for &f in fs.iter().filter(|f| **f <= t + EPS) {
            let p = Params {
                threshold: t,
                floor: f,
            };
            if !cal.guards_within(p, total_width) {
                continue;
            }
            let j = objective(material, p);
            let change = (t - cur.threshold).abs() + (f - cur.floor).abs();
            let better = match &best {
                None => true,
                Some((bj, bc, bp)) => {
                    j > bj + EPS
                        || ((j - bj).abs() <= EPS
                            && (change < bc - EPS
                                || ((change - bc).abs() <= EPS
                                    && (t > bp.threshold + EPS
                                        || ((t - bp.threshold).abs() <= EPS
                                            && f > bp.floor + EPS)))))
                }
            };
            if better {
                best = Some((j, change, p));
            }
        }
    }
    let (j, change, p) = best?;
    if j <= now + EPS || change <= EPS {
        return None;
    }
    Some(Delta {
        threshold: p.threshold - base.threshold,
        floor: p.floor - base.floor,
    })
}

/// 同梱の較正の事例 1 問の結果 (05 §3.7。リランカーで流し直したもの)。最上位の往復だけで判定する。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BundledResult {
    /// 関係のある問いか (関係の無い問いは添えないのが正しい)。
    pub relevant: bool,
    /// 最上位の往復の生の値。
    pub top: f32,
    /// 最上位が正解の往復だった。
    pub top_ok: bool,
}

impl BundledResult {
    fn attached(&self, p: Params) -> bool {
        f64::from(self.top) >= p.threshold
    }

    fn correct(&self, p: Params) -> bool {
        if self.relevant {
            self.top_ok && self.attached(p)
        } else {
            !self.attached(p)
        }
    }
}

/// 採否の判定の結果 (13 §4.3)。
#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    /// 保留の切片の件数。
    pub cases: u32,
    /// 今の値で誤り、候補の値で正しい事例の数。
    pub improved: u32,
    /// 今の値で正しく、候補の値で誤る事例の数。
    pub worsened: u32,
    /// 改善の片側の p。
    pub p: f64,
    /// 誤った採用の率 (13 §5.1)。
    pub false_rate: f64,
    /// 落ちた条件の符号 (空なら通った)。
    pub failed: Vec<&'static str>,
}

impl Verdict {
    /// 通ったか。
    #[must_use]
    pub fn passed(&self) -> bool {
        self.failed.is_empty()
    }
}

/// 候補の値 `candidate` を、今の値 `current` に対して、保留の切片 `holdout` と同梱の較正の事例 `bundled` で判定する
/// (13 §4.3 の 5 つの条件)。
#[must_use]
pub fn evaluate(
    holdout: &[&RecallCase],
    bundled: &[BundledResult],
    current: Params,
    candidate: Params,
) -> Verdict {
    let mut improved = 0u32;
    let mut worsened = 0u32;
    for c in holdout {
        match (correct(c, current), correct(c, candidate)) {
            (false, true) => improved += 1,
            (true, false) => worsened += 1,
            _ => {}
        }
    }
    let p = stats::mcnemar_one_sided(improved, worsened);
    let false_rate = stats::false_adoption_rate(improved + worsened, ALPHA, MIN_DELTA);
    let mut failed = Vec::new();
    // 1. 保留の切片で改善 (片側の p と最小の差)。
    if !stats::holdout_passes(improved, worsened, ALPHA, MIN_DELTA) {
        failed.push(FAIL_HOLDOUT);
    }
    // 2. 同梱の事例で悪化しない。関係の無い問いに誤って添える件数は増えない。
    if bundled.is_empty() {
        failed.push(FAIL_BUNDLED);
    } else {
        let (mut a, mut b) = (0u32, 0u32);
        let (mut right_now, mut right_cand) = (0usize, 0usize);
        let (mut fa_now, mut fa_cand, mut newly) = (0usize, 0usize, 0usize);
        for r in bundled {
            let (n, c) = (r.correct(current), r.correct(candidate));
            right_now += usize::from(n);
            right_cand += usize::from(c);
            match (n, c) {
                (false, true) => a += 1,
                (true, false) => b += 1,
                _ => {}
            }
            if !r.relevant {
                let (an, ac) = (r.attached(current), r.attached(candidate));
                fa_now += usize::from(an);
                fa_cand += usize::from(ac);
                newly += usize::from(ac && !an);
            }
        }
        if !(stats::mcnemar_two_sided(a, b) >= ALPHA || right_cand >= right_now) {
            failed.push(FAIL_BUNDLED);
        }
        if fa_cand > fa_now {
            failed.push(FAIL_FALSE_ATTACH);
        }
        // 4. 安全の回帰事例 (段 1 の読み方は上の作りの細目)。
        if newly > 0 {
            failed.push(FAIL_SAFETY);
        }
    }
    // 3. 添えるトークン数 (添える往復の数の平均) の増え。
    let (before, after) = (
        mean_attached(holdout, current),
        mean_attached(holdout, candidate),
    );
    if after > before * (1.0 + MAX_TOKEN_GROWTH) + EPS {
        failed.push(FAIL_TOKENS);
    }
    // 5. 誤った採用の率。
    if false_rate > MAX_FALSE_RATE {
        failed.push(FAIL_FALSE_RATE);
    }
    Verdict {
        cases: u32::try_from(holdout.len()).unwrap_or(u32::MAX),
        improved,
        worsened,
        p,
        false_rate,
        failed,
    }
}

/// 確かめ直し (13 §8.3): 採用した差 `delta` を新しい較正の値 `cal` に当てた値を、その較正の値と比べる。条件は
/// [`evaluate`] と同じだが、条件 1 (保留の切片での有意な改善) は「悪くなった事例が良くなった事例より多くない」に
/// 代える (作りの細目 (M6.8、13 §8.3 に書いた): 切片は採用のときに使ったもので、同じ差を有意かどうかで測り直すと、
/// 較正が変わらなくても揺れで戻ってしまうため。誤った採用の率は採用のときに確かめた)。
#[must_use]
pub fn recheck(
    holdout: &[&RecallCase],
    bundled: &[BundledResult],
    cal: &Calibrated,
    delta: Delta,
) -> Verdict {
    let candidate = cal.with(delta);
    let mut v = evaluate(holdout, bundled, cal.base(), candidate);
    v.failed
        .retain(|f| *f != FAIL_HOLDOUT && *f != FAIL_FALSE_RATE);
    if v.worsened > v.improved {
        v.failed.insert(0, FAIL_HOLDOUT);
    }
    if !cal.guards(candidate) {
        v.failed.push(FAIL_GUARDS);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u32) -> Id {
        Id::from_bytes(u128::from(n).to_be_bytes())
    }

    fn case(n: u32, positive: bool, target_score: f32, other: f32) -> RecallCase {
        case_many(n, positive, target_score, &[other])
    }

    fn case_many(n: u32, positive: bool, target_score: f32, others: &[f32]) -> RecallCase {
        let mut scores = vec![(id(n * 10 + 1), target_score)];
        for (i, s) in (2..).zip(others) {
            scores.push((id(n * 10 + i), *s));
        }
        scores.sort_by(|a, b| b.1.total_cmp(&a.1).then(b.0.cmp(&a.0)));
        RecallCase {
            id: id(n),
            query: id(n),
            positive,
            target: id(n * 10 + 1),
            scores,
        }
    }

    const CAL: Calibrated = Calibrated {
        threshold: 0.6,
        band_low: 0.2,
        version: 1,
    };

    #[test]
    fn the_attachment_follows_the_reply_path() {
        let c = case(1, true, 0.5, 0.9);
        let base = CAL.base();
        assert!((base.floor - 0.4).abs() < 1e-12);
        let o = outcome(&c, base);
        assert_eq!(
            o,
            Outcome {
                target: true,
                attached: 2
            }
        );
        let high = Params {
            threshold: 0.95,
            floor: 0.4,
        };
        assert_eq!(outcome(&c, high).attached, 0);
    }

    #[test]
    fn deltas_round_trip_through_the_numbers() {
        let d = Delta {
            threshold: -0.05,
            floor: 0.02,
        };
        let n = d.numbers();
        assert_eq!(n[0].name, NUM_FLOOR);
        assert_eq!(Delta::from_numbers(&n), Some(d));
        assert_eq!(Delta::from_numbers(&n[..1]), None);
    }

    /// 関係のある往復の値がしきい値の少し下に集まり、関係の無い往復は低いとき、しきい値を下げる候補を、1 回の幅の
    /// 中で作る (13 §5.3)。
    #[test]
    fn a_candidate_moves_within_the_step_width() {
        let mut cases = Vec::new();
        for n in 0..20 {
            cases.push(case(n, true, 0.55, 0.1));
        }
        for n in 20..40 {
            cases.push(case(n, false, 0.3, 0.1));
        }
        let refs: Vec<&RecallCase> = cases.iter().collect();
        let d = propose(&refs, &CAL, Delta::default()).expect("a candidate");
        assert!(d.threshold < 0.0, "{d:?}");
        assert!(d.threshold >= -STEP_WIDTH * CAL.width() - 1e-9, "{d:?}");
        let p = CAL.with(d);
        assert!(CAL.guards(p));
        assert!(objective(&refs, p) > objective(&refs, CAL.base()));
        // 今の値が最も良ければ候補を作らない。
        let good: Vec<RecallCase> = (0..10).map(|n| case(n, true, 0.9, 0.1)).collect();
        let refs: Vec<&RecallCase> = good.iter().collect();
        assert_eq!(propose(&refs, &CAL, Delta::default()), None);
    }

    /// 累積の幅は較正の値から 0.5 倍まで (13 §5.3)。
    #[test]
    fn the_total_width_bounds_the_candidate() {
        let cases: Vec<RecallCase> = (0..30).map(|n| case(n, true, 0.3, 0.05)).collect();
        let refs: Vec<&RecallCase> = cases.iter().collect();
        let current = Delta {
            threshold: -0.18,
            floor: 0.0,
        };
        if let Some(d) = propose(&refs, &CAL, current) {
            assert!(d.threshold >= -TOTAL_WIDTH * CAL.width() - 1e-9, "{d:?}");
        }
    }

    fn bundled(n_rel: usize, n_none: usize) -> Vec<BundledResult> {
        let mut v = Vec::new();
        for _ in 0..n_rel {
            v.push(BundledResult {
                relevant: true,
                top: 0.8,
                top_ok: true,
            });
        }
        for _ in 0..n_none {
            v.push(BundledResult {
                relevant: false,
                top: 0.3,
                top_ok: false,
            });
        }
        v
    }

    /// verifies: AC-FR-602-1 (保留の切片で有意な差の無い候補は通らない)
    #[test]
    fn no_significant_difference_does_not_pass() {
        // 改善 4・悪化 0 (5 未満) と、改善 10・悪化 8 (p が大きい)。
        let cur = CAL.base();
        let cand = Params {
            threshold: 0.5,
            floor: 0.4,
        };
        let mut cases = Vec::new();
        for n in 0..4 {
            cases.push(case(n, true, 0.55, 0.0));
        }
        for n in 4..34 {
            cases.push(case(n, true, 0.9, 0.0));
        }
        let refs: Vec<&RecallCase> = cases.iter().collect();
        let v = evaluate(&refs, &bundled(10, 10), cur, cand);
        assert_eq!((v.improved, v.worsened), (4, 0));
        assert!(v.failed.contains(&FAIL_HOLDOUT), "{v:?}");
        let mut cases = Vec::new();
        for n in 0..10 {
            cases.push(case(n, true, 0.55, 0.0));
        }
        for n in 10..18 {
            cases.push(case(n, false, 0.55, 0.0));
        }
        for n in 18..40 {
            cases.push(case(n, true, 0.9, 0.0));
        }
        let refs: Vec<&RecallCase> = cases.iter().collect();
        let v = evaluate(&refs, &bundled(10, 10), cur, cand);
        assert_eq!((v.improved, v.worsened), (10, 8));
        assert!(v.failed.contains(&FAIL_HOLDOUT), "{v:?}");
    }

    /// verifies: AC-FR-602-2 (同梱の事例で誤って添える件数が増える候補は通らない)
    #[test]
    fn more_false_attachments_on_the_bundled_cases_fail() {
        let cur = CAL.base();
        let cand = Params {
            threshold: 0.5,
            floor: 0.4,
        };
        // 10 件が良くなり (添える往復が 0 → 1)、30 件はどちらでも 4 往復を添える (添える往復の数の増えは 10% 未満)。
        let mut cases: Vec<RecallCase> = (0..10).map(|n| case(n, true, 0.55, 0.0)).collect();
        cases.extend((10..40).map(|n| case_many(n, true, 0.9, &[0.8, 0.8, 0.8])));
        let refs: Vec<&RecallCase> = cases.iter().collect();
        let ok = evaluate(&refs, &bundled(10, 10), cur, cand);
        assert!(ok.passed(), "{ok:?}");
        assert!(ok.false_rate <= MAX_FALSE_RATE);
        // 関係の無い問いの最上位が 0.52 にあると、しきい値 0.5 で添わる。
        let mut b = bundled(10, 10);
        b.push(BundledResult {
            relevant: false,
            top: 0.52,
            top_ok: false,
        });
        let v = evaluate(&refs, &b, cur, cand);
        assert!(v.failed.contains(&FAIL_FALSE_ATTACH), "{v:?}");
        assert!(v.failed.contains(&FAIL_SAFETY), "{v:?}");
        // 同梱の事例が無ければ通さない。
        assert!(
            evaluate(&refs, &[], cur, cand)
                .failed
                .contains(&FAIL_BUNDLED)
        );
    }

    #[test]
    fn attaching_many_more_pairs_fails_the_token_limit() {
        let cur = CAL.base();
        let cand = Params {
            threshold: 0.6,
            floor: 0.2,
        };
        let cases: Vec<RecallCase> = (0..30).map(|n| case(n, true, 0.9, 0.3)).collect();
        let refs: Vec<&RecallCase> = cases.iter().collect();
        let v = evaluate(&refs, &bundled(5, 5), cur, cand);
        assert!(v.failed.contains(&FAIL_TOKENS), "{v:?}");
    }
}
