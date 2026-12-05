//! 検定と誤った採用の率 (13 §4.3・§5.1・§5.5)。乱数を使わず、二項分布を厳密に数える (S-18 で決めた、2026-12-06)。
//!
//! 確率は対数で足し合わせる (件数は数百までなので、`f64` で十分な精度になる)。同じ入力でいつも同じ値を返す。

/// `ln n!` の表 (`0..=n`)。
fn ln_factorials(n: u32) -> Vec<f64> {
    let mut out = Vec::with_capacity(n as usize + 1);
    let mut acc = 0.0_f64;
    out.push(acc);
    for i in 1..=n {
        acc += f64::from(i).ln();
        out.push(acc);
    }
    out
}

/// 二項分布 Bin(n, p) の確率の並び (`0..=n`)。
#[must_use]
pub fn binomial_pmf(n: u32, p: f64) -> Vec<f64> {
    let p = p.clamp(0.0, 1.0);
    let lf = ln_factorials(n);
    (0..=n)
        .map(|k| {
            let (k_us, n_us) = (k as usize, n as usize);
            let ln_c = lf[n_us] - lf[k_us] - lf[n_us - k_us];
            let a = if k == 0 {
                0.0
            } else if p == 0.0 {
                return 0.0;
            } else {
                f64::from(k) * p.ln()
            };
            let b = if k == n {
                0.0
            } else if p == 1.0 {
                return 0.0;
            } else {
                f64::from(n - k) * (1.0 - p).ln()
            };
            (ln_c + a + b).exp()
        })
        .collect()
}

/// P(X ≥ k)、X ~ Bin(n, p)。`k > n` は 0、`k == 0` は 1。
#[must_use]
pub fn binomial_upper(n: u32, k: u32, p: f64) -> f64 {
    if k == 0 {
        return 1.0;
    }
    if k > n {
        return 0.0;
    }
    let pmf = binomial_pmf(n, p);
    pmf[k as usize..].iter().sum::<f64>().min(1.0)
}

/// McNemar の正確検定の片側の p 値 (13 §4.3 の 1): 食い違いのうち改善が `improved`、悪化が `worsened` のとき、
/// 差の無い仮説 (改善の数 ~ Bin(n_d, 1/2)) で改善が `improved` 以上になる確率。食い違いが無ければ 1。
#[must_use]
pub fn mcnemar_one_sided(improved: u32, worsened: u32) -> f64 {
    binomial_upper(improved + worsened, improved, 0.5)
}

/// McNemar の正確検定の両側の p 値 (13 §4.3 の 2)。片側の小さい方の 2 倍 (1 を超えない)。
#[must_use]
pub fn mcnemar_two_sided(a: u32, b: u32) -> f64 {
    let n = a + b;
    (2.0 * binomial_upper(n, a, 0.5).min(binomial_upper(n, b, 0.5))).min(1.0)
}

/// 保留の切片の条件 (13 §4.3 の 1) が、改善 `improved`・悪化 `worsened` で満たされるか: 片側の p が `alpha` 未満で、
/// (改善 − 悪化) が `min_delta` 以上。
#[must_use]
pub fn holdout_passes(improved: u32, worsened: u32, alpha: f64, min_delta: i64) -> bool {
    i64::from(improved) - i64::from(worsened) >= min_delta
        && mcnemar_one_sided(improved, worsened) < alpha
}

/// 誤った採用の率 (13 §5.1): 食い違いの件数が `n_d` で差の無いとき (改善の数 ~ Bin(n_d, 1/2)、符号の入れ替えの
/// 再標本化の分布を厳密に数えたもの)、保留の切片の条件 ([`holdout_passes`]) が偶然に通る確率。
#[must_use]
pub fn false_adoption_rate(n_d: u32, alpha: f64, min_delta: i64) -> f64 {
    let pmf = binomial_pmf(n_d, 0.5);
    (0..=n_d)
        .filter(|&k| holdout_passes(k, n_d - k, alpha, min_delta))
        .map(|k| pmf[k as usize])
        .sum::<f64>()
        .min(1.0)
}

/// 2 つの期間の率の片側の正確検定 (13 §5.5 の見張りの率): 後の期間 `n_after` 件のうち `x_after` 件、前の期間
/// `n_before` 件のうち `x_before` 件で印が付いたとき、率が同じという仮説で、後の期間の数が `x_after` 以上になる確率
/// (和で条件を付けた二項分布、X_after | x_after + x_before ~ Bin(x_after + x_before, n_after / (n_after + n_before)))。
/// どちらかの期間が空なら 1。
#[must_use]
pub fn rate_increase_p(x_after: u32, n_after: u32, x_before: u32, n_before: u32) -> f64 {
    if n_after == 0 || n_before == 0 {
        return 1.0;
    }
    let share = f64::from(n_after) / (f64::from(n_after) + f64::from(n_before));
    binomial_upper(x_after + x_before, x_after, share)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-12
    }

    #[test]
    fn the_pmf_sums_to_one_and_matches_small_cases() {
        let pmf = binomial_pmf(4, 0.5);
        assert!(close(pmf.iter().sum::<f64>(), 1.0));
        assert!(close(pmf[2], 6.0 / 16.0));
        let pmf = binomial_pmf(3, 0.25);
        assert!(close(pmf[0], 0.75_f64.powi(3)));
        assert!(close(pmf[3], 0.25_f64.powi(3)));
        assert!(close(binomial_pmf(5, 0.0)[0], 1.0));
        assert!(close(binomial_pmf(5, 1.0)[5], 1.0));
    }

    /// 5 対 0 の片側の p は 1/32 (0.05 未満になる最小の食い違い、13 §4.3 の 1)。4 対 0 は 1/16。
    #[test]
    fn the_smallest_significant_split_is_five_to_zero() {
        assert!(close(mcnemar_one_sided(5, 0), 1.0 / 32.0));
        assert!(close(mcnemar_one_sided(4, 0), 1.0 / 16.0));
        assert!(holdout_passes(5, 0, 0.05, 5));
        assert!(!holdout_passes(4, 0, 0.05, 5));
        assert!(close(mcnemar_one_sided(0, 0), 1.0));
        assert!(close(mcnemar_two_sided(0, 0), 1.0));
        assert!(close(mcnemar_two_sided(5, 0), 2.0 / 32.0));
    }

    /// 誤った採用の率は、片側の正確検定なので、切片 1 つではどの件数でも 5% 以下 (13 §5.1 の S-18 の見積もり。最大は
    /// n_d = 30 の 4.9%)。
    #[test]
    fn the_false_adoption_rate_stays_under_five_percent() {
        let mut worst = (0, 0.0);
        for n in 0..=200 {
            let r = false_adoption_rate(n, 0.05, 5);
            assert!(r <= 0.05, "n_d = {n}: {r}");
            if r > worst.1 {
                worst = (n, r);
            }
        }
        assert!(worst.1 > 0.04, "{worst:?}");
    }

    #[test]
    fn a_doubled_rate_is_significant_with_enough_samples() {
        assert!(rate_increase_p(30, 300, 15, 300) < 0.05);
        assert!(rate_increase_p(16, 300, 15, 300) > 0.05);
        assert!(close(rate_increase_p(1, 0, 1, 10), 1.0));
    }
}
