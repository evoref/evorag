//! 誤った採用の率 (13 §5.1): 差の無い合成の事例で、採否の条件 (13 §4.3) を通る率が 5% 以下であることを、決定論の
//! 乱数で多数の保留の切片を作って確かめる。事例は合成した数値だけで、利用者のデータは使わない。

use evorag_learn::recall::{self, BundledResult, FAIL_HOLDOUT, Params, RecallCase};
use evorag_learn::{MIN_SLICE, stats};
use evorag_types::Id;

/// 決定論の乱数 (線形合同法)。
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    /// [0, 1) の一様な値。
    #[allow(clippy::cast_precision_loss)]
    fn unit(&mut self) -> f64 {
        self.next() as f64 / (1u64 << 31) as f64
    }
}

fn id(n: u64) -> Id {
    Id::from_bytes(u128::from(n).to_be_bytes())
}

/// 差の無い保留の切片: 目当ての往復の値は一様に散らばり、印 (正・負) は値と関係なく半々に付く。今の値と候補の
/// 値で結果の変わる事例は、良くなる向きと悪くなる向きが同じ確率になる。
#[allow(clippy::cast_possible_truncation)]
fn null_slice(rng: &mut Lcg, n: usize) -> Vec<RecallCase> {
    (0..n as u64)
        .map(|i| {
            let s = (rng.unit() * 100.0) as f32;
            RecallCase {
                id: id(i),
                query: id(i),
                positive: rng.next().is_multiple_of(2),
                target: id(1000),
                scores: vec![
                    (id(2000), 120.0),
                    (id(2001), 70.0),
                    (id(2002), 70.0),
                    (id(1000), s),
                ],
            }
        })
        .collect()
}

/// verifies: AC-FR-603-1
#[test]
fn candidates_without_a_real_difference_pass_at_most_five_percent_of_the_time() {
    let mut rng = Lcg(20_261_206);
    // 同梱の事例は、どちらの値でも結果が同じ (最上位の値が高い関係のある問い)。
    let bundled: Vec<BundledResult> = (0..20)
        .map(|_| BundledResult {
            relevant: true,
            top: 130.0,
            top_ok: true,
        })
        .collect();
    let current = Params {
        threshold: 100.0,
        floor: 50.0,
    };
    let trials = 4_000;
    let (mut passed, mut holdout_passed) = (0u32, 0u32);
    for _ in 0..trials {
        // 候補の下限は、今の値の周りで毎回変える (検定の前に値を選ぶのと同じく、切片と独立)。
        let floor = 20.0 + rng.unit() * 60.0;
        let candidate = Params {
            threshold: 100.0,
            floor,
        };
        let slice = null_slice(&mut rng, MIN_SLICE * 2);
        let holdout: Vec<&RecallCase> = slice.iter().collect();
        let v = recall::evaluate(&holdout, &bundled, current, candidate);
        passed += u32::from(v.passed());
        holdout_passed += u32::from(!v.failed.contains(&FAIL_HOLDOUT));
    }
    let rate = f64::from(passed) / f64::from(trials);
    let holdout_rate = f64::from(holdout_passed) / f64::from(trials);
    assert!(rate <= 0.05, "false adoption rate {rate}");
    assert!(holdout_rate <= 0.05, "holdout pass rate {holdout_rate}");
    // 正確に求めた率の上限も 5% 以下 (13 §5.1)。
    for n in 0..=200 {
        assert!(
            stats::false_adoption_rate(n, evorag_learn::ALPHA, evorag_learn::MIN_DELTA) <= 0.05
        );
    }
}
