"""S-18 の 3: 実際の事例の件数での再標本化 (誤った採用の率) と、見張りの検出の力。

LLM を使わない。Python の標準ライブラリだけ。`python resample.py OUT.json` で結果を書き、表を標準出力に出す。

13 §4.3 の改善の条件のうち、保留の切片で決まるもの (片側の McNemar の正確検定 p < 0.05、かつ
(改善 − 悪化) >= 最小の差) と、13 §5.1 の誤った採用の率 (符号の入れ替えを B 回) を、次の 4 つで見る。

1. 切片 1 つの誤った採用の率 (差の無いとき): 食い違いの件数 n_d ごとの厳密な値と、B 回の再標本化の推定の揺れ。
2. 切片の件数 n と食い違いの割合 q を変えたときの、差の無いときの通る率 (size) と、本当に良いときの通る率 (power)。
3. 1 年の運用で、差の無い候補が 1 度でも採られる率 (切片の溜まる速さ・切片を 2 回使う・1 日 3 件の上限)。
4. 見張り (13 §5.5) が、注入した悪化を見つける率 (Poisson の信号の率で)。
"""

import json
import math
import random
import sys

ALPHA = 0.05


def binom_pmf(n, k):
    return math.comb(n, k) / 2.0 ** n


def p_one_sided(b, c):
    """改善の片側の p (c は候補だけ正しい数)。P(X >= c), X ~ Bin(b+c, 1/2)。"""
    n = b + c
    if n == 0:
        return 1.0
    return sum(binom_pmf(n, k) for k in range(c, n + 1))


def passes(b, c, dmin):
    return p_one_sided(b, c) < ALPHA and (c - b) >= dmin


def exact_null_pass(nd, dmin):
    """食い違い nd 件の切片を符号の入れ替えで並べ替えたとき、条件を通る割合 (厳密)。"""
    return sum(binom_pmf(nd, c) for c in range(nd + 1) if passes(nd - c, c, dmin))


def resampled_rate(nd, dmin, B, rng):
    hit = 0
    for _ in range(B):
        c = sum(1 for _ in range(nd) if rng.random() < 0.5)
        if passes(nd - c, c, dmin):
            hit += 1
    return hit / B


def pass_prob(n, q, gain, dmin):
    """n 件の切片で、各事例が食い違う率 q、食い違いのうち候補が勝つ率 (1+gain)/2 のとき、通る率。"""
    pc = (1.0 + gain) / 2.0
    tot = 0.0
    for nd in range(n + 1):
        pnd = math.comb(n, nd) * q ** nd * (1 - q) ** (n - nd)
        if pnd < 1e-12:
            continue
        for c in range(nd + 1):
            if passes(nd - c, c, dmin):
                tot += pnd * math.comb(nd, c) * pc ** c * (1 - pc) ** (nd - c)
    return tot


def yearly_false_adoption(slice_n, signals_per_day, q, dmin, uses=2, rng=None, years=2000):
    """差の無い候補だけが出る 1 年で、1 度でも採られる率 (切片は slice_n 件たまるごとに 1 つ、2 回使う)。"""
    rng = rng or random.Random(1)
    alpha_cache = {}

    def alpha_of(nd):
        if nd not in alpha_cache:
            alpha_cache[nd] = exact_null_pass(nd, dmin)
        return alpha_cache[nd]

    slices = signals_per_day * 365 / slice_n
    hits = 0
    for _ in range(years):
        k = int(slices) + (1 if rng.random() < slices - int(slices) else 0)
        adopted = False
        for _ in range(k * uses):
            nd = sum(1 for _ in range(slice_n) if rng.random() < q)
            if rng.random() < alpha_of(nd):
                adopted = True
                break
        hits += adopted
    return hits / years, slices


def poisson_sample(lam, rng):
    L = math.exp(-lam)
    k, p = 0, 1.0
    while True:
        p *= rng.random()
        if p <= L:
            return k
        k += 1


def watch_detect(fired_per_day, base_rate, factor, days, rng, trials=4000):
    """見張りの期間 days 日で、前の同じ長さと比べて率の悪化を見つける率 (片側の p < 0.05)。

    前と後の「無関係」の件数を Poisson で引き、件数の和を条件にした二項の片側の検定 (前と後の
    応答の数が同じとき、後の件数 ~ Bin(和, 1/2) が帰無仮説)。
    """
    lam0 = fired_per_day * days * base_rate
    lam1 = lam0 * factor
    hit = 0
    for _ in range(trials):
        x0 = poisson_sample(lam0, rng)
        x1 = poisson_sample(lam1, rng)
        if p_one_sided(x0, x1) < ALPHA:
            hit += 1
    return hit / trials


def main(out):
    rng = random.Random(18)
    res = {}
    # 1. 切片 1 つの厳密な率と、再標本化の揺れ。
    rows = []
    for nd in range(0, 41):
        rows.append({"nd": nd, **{f"d{d}": round(exact_null_pass(nd, d), 4) for d in (1, 2, 3, 4, 5)}})
    res["exact_by_nd"] = rows
    print("1. 食い違い nd 件のときの、差の無い切片が通る率 (厳密)。列は最小の差")
    print("nd  " + "  ".join(f"d>={d}" for d in (1, 2, 3, 4, 5)))
    for r in rows:
        if r["nd"] in (3, 4, 5, 6, 8, 10, 12, 15, 20, 25, 30, 40):
            print(f"{r['nd']:>2}  " + "  ".join(f"{r[f'd{d}']:.3f}" for d in (1, 2, 3, 4, 5)))
    # 再標本化の推定の揺れ (B ごと)。最も 5% に近い nd で。
    worst = max(range(1, 41), key=lambda nd: exact_null_pass(nd, 3))
    truth = exact_null_pass(worst, 3)
    var = {}
    for B in (200, 1000, 5000):
        est = [resampled_rate(worst, 3, B, rng) for _ in range(200)]
        over = sum(1 for e in est if e > 0.05) / len(est)
        mean = sum(est) / len(est)
        sd = math.sqrt(sum((e - mean) ** 2 for e in est) / len(est))
        var[B] = {"nd": worst, "truth": round(truth, 4), "sd": round(sd, 4), "over_5pct": over}
    res["resample_noise"] = var
    print(f"\n再標本化の揺れ (nd={worst}, 最小の差 3, 厳密な率 {truth:.4f})")
    for B, v in var.items():
        print(f"B={B:>5}: 推定の標準偏差 {v['sd']:.4f}、5% を超えると推定した割合 {v['over_5pct']:.2f}")
    # 2. 切片の件数と食い違いの割合ごとの size と power。
    grid = []
    print("\n2. 切片の件数 n・食い違いの割合 q・最小の差 d ごとの、差の無いときに通る率 (size) と、")
    print("   食い違いのうち候補が勝つ率が 0.75 (gain 0.5)・0.67 (gain 0.33) のときに通る率 (power)")
    print("  n    q   d   size  pow.50 pow.33")
    for n in (10, 20, 30, 40, 60, 100):
        for q in (0.1, 0.2, 0.3, 0.5):
            for d in (2, 3, 4, 5):
                s = pass_prob(n, q, 0.0, d)
                p5 = pass_prob(n, q, 0.5, d)
                p3 = pass_prob(n, q, 1 / 3, d)
                grid.append({"n": n, "q": q, "dmin": d, "size": round(s, 4),
                             "power_gain50": round(p5, 4), "power_gain33": round(p3, 4)})
                if d in (3, 5):
                    print(f"{n:>3}  {q:.1f}  {d}  {s:.3f}  {p5:.3f}  {p3:.3f}")
    res["size_power"] = grid
    # 3. 1 年の運用での、差の無い候補の採用。
    print("\n3. 差の無い候補だけが出るとき、1 年に 1 度でも通る率 (切片を 2 回使う)")
    print("信号/日 切片  q   d  切片/年  通る率")
    yearly = []
    for spd in (0.3, 0.5, 1.0):
        for n in (20, 30, 40):
            for q in (0.2, 0.3):
                for d in (3, 5):
                    rate, slices = yearly_false_adoption(n, spd, q, d, rng=random.Random(7))
                    yearly.append({"signals_per_day": spd, "slice_n": n, "q": q, "dmin": d,
                                   "slices_per_year": round(slices, 1), "rate": round(rate, 4)})
                    print(f"{spd:>6} {n:>4} {q:.1f} {d}  {slices:6.1f}  {rate:.3f}")
    res["yearly"] = yearly
    # 4. 見張りの検出の力。
    print("\n4. 見張り: 応答に「無関係」が付く率の悪化を見つける率 (Fire した応答/日 × 期間)")
    print("Fire/日 基の率 悪化 日数  検出")
    watch = []
    for fpd in (5, 10, 20):
        for base in (0.02, 0.05):
            for factor in (1.0, 2.0, 3.0):
                for days in (4, 14, 28):
                    det = watch_detect(fpd, base, factor, days, random.Random(3))
                    watch.append({"fired_per_day": fpd, "base_rate": base, "factor": factor,
                                  "days": days, "detect": round(det, 3)})
                    if fpd == 10 or factor == 1.0:
                        print(f"{fpd:>6} {base:.2f} x{factor:.0f} {days:>4}  {det:.3f}")
    res["watch"] = watch
    with open(out, "w", encoding="utf-8", newline="") as f:
        json.dump(res, f, ensure_ascii=False, indent=1)
        f.write("\n")


if __name__ == "__main__":
    main(sys.argv[1])
