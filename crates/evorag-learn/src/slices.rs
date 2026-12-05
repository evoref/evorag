//! 材料と保留の切片 (13 §4.2)。
//!
//! 事例を問いのターンの順 (同じなら事例の ID の順) に並べる。切片の範囲は、最初に判定に使ったときの採用の記録に
//! 残した問いのターンの ID の `{from, to}` (後から事例が消えても動かない)。
//!
//! 作りの細目 (M6.8、13 §4.2 に書いた):
//! - **新しい切片**: 使った切片のうち最も新しいものの終わりより後の事例を、古い順に [`MIN_SLICE`] 件ずつに区切り、
//!   最後の揃った区切りを新しい切片にする (その前の区切りは材料、後の揃わない残りは次の切片を待つ)。
//! - **使った切片の使い直し**: 新しい切片が無ければ、最も新しい使った切片を、使った回数が [`SLICE_USES`] 未満で、
//!   今もその範囲に [`MIN_SLICE`] 件以上の事例があり、却下・巻き戻しした候補の判定に使っていないときだけ使う。
//! - **材料**: 切片の始まりより前の事例 (上流の採用があれば、その後の問いに限る、13 §5.4)。
//! - 印を後から付けた古い問いの事例は、問いのターンの順で前の範囲に入る (材料か使った切片に足される)。

use evorag_memory::TurnRange;
use evorag_types::Id;

use crate::recall::RecallCase;
use crate::{MIN_NEGATIVE, MIN_POSITIVE, MIN_SLICE, SLICE_USES};

/// 使った切片 1 つ (採用の記録から数えたもの)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsedSlice {
    pub range: TurnRange,
    /// 判定 (評価と確かめ直し) に使った回数。
    pub uses: u32,
    /// 却下・巻き戻しした候補の判定に使った (同じ材料では作り直さない、13 §5.5・§6.3)。
    pub blocked: bool,
}

/// 分けた結果。
#[derive(Debug, Clone, PartialEq)]
pub struct Split<'a> {
    pub material: Vec<&'a RecallCase>,
    pub holdout: Vec<&'a RecallCase>,
    /// 保留の切片の範囲。
    pub range: TurnRange,
    /// この判定を含めた、その切片を使った回数。
    pub uses: u32,
    /// 材料の範囲 (材料が無ければ `None`)。
    pub material_range: Option<TurnRange>,
}

/// 分けられない理由 (`/learned` に示す、13 §6.3)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wait {
    /// 新しい切片の事例が足りない (`have` 件、要るのは `need` 件)。
    Slice { have: usize, need: usize },
    /// 材料の事例が足りない (13 §7.1 の最小の件数)。
    Material {
        negative: usize,
        positive: usize,
        need_negative: usize,
        need_positive: usize,
    },
}

fn range_of(cases: &[&RecallCase]) -> Option<TurnRange> {
    Some(TurnRange {
        from: cases.first()?.query,
        to: cases.last()?.query,
    })
}

/// 事例を並べる (問いのターンの順、同じなら事例の ID の順)。
#[must_use]
pub fn ordered(cases: &[RecallCase], since: Option<Id>) -> Vec<&RecallCase> {
    let mut v: Vec<&RecallCase> = cases
        .iter()
        .filter(|c| since.is_none_or(|s| c.query > s))
        .collect();
    v.sort_by(|a, b| a.query.cmp(&b.query).then(a.id.cmp(&b.id)));
    v
}

/// 保留の切片を選ぶ ([`split`] の作りの細目)。選べなければ、新しい切片にたまった件数。
fn pick<'a>(
    all: &[&'a RecallCase],
    used: &[UsedSlice],
) -> Result<(Vec<&'a RecallCase>, TurnRange, u32), usize> {
    let latest = used.iter().max_by_key(|u| u.range.to);
    let fresh: Vec<&RecallCase> = all
        .iter()
        .copied()
        .filter(|c| latest.is_none_or(|u| c.query > u.range.to))
        .collect();
    let chunks = fresh.len() / MIN_SLICE;
    if chunks >= 1 {
        let start = (chunks - 1) * MIN_SLICE;
        let holdout = fresh[start..start + MIN_SLICE].to_vec();
        if let Some(range) = range_of(&holdout) {
            return Ok((holdout, range, 1));
        }
    }
    let have = fresh.len() % MIN_SLICE;
    let u = latest.ok_or(have)?;
    if u.uses >= SLICE_USES || u.blocked {
        return Err(have);
    }
    let inside: Vec<&RecallCase> = all
        .iter()
        .copied()
        .filter(|c| c.query >= u.range.from && c.query <= u.range.to)
        .collect();
    if inside.len() < MIN_SLICE {
        return Err(have);
    }
    Ok((inside, u.range, u.uses + 1))
}

/// 材料と保留の切片に分ける。`since` は上流の採用の ID (その後の問いに限る)。`used` は使った切片 (どの順でも)。
///
/// # Errors
/// 切片か材料が足りないとき。
pub fn split<'a>(
    cases: &'a [RecallCase],
    used: &[UsedSlice],
    since: Option<Id>,
) -> Result<Split<'a>, Wait> {
    let all = ordered(cases, since);
    let (holdout, range, uses) = pick(&all, used).map_err(|have| Wait::Slice {
        have,
        need: MIN_SLICE,
    })?;
    let material: Vec<&RecallCase> = all
        .iter()
        .copied()
        .filter(|c| c.query < range.from)
        .collect();
    let negative = material.iter().filter(|c| !c.positive).count();
    let positive = material.len() - negative;
    if negative < MIN_NEGATIVE || positive < MIN_POSITIVE {
        return Err(Wait::Material {
            negative,
            positive,
            need_negative: MIN_NEGATIVE,
            need_positive: MIN_POSITIVE,
        });
    }
    Ok(Split {
        material_range: range_of(&material),
        material,
        holdout,
        range,
        uses,
    })
}

/// 確かめ直し (13 §8.3) に使う切片: 最も新しい切片 ([`split`] と同じ選び方。材料の件数は問わない)。
///
/// # Errors
/// 使える切片が無いとき。
pub fn latest_slice<'a>(
    cases: &'a [RecallCase],
    used: &[UsedSlice],
    since: Option<Id>,
) -> Result<Split<'a>, Wait> {
    let all = ordered(cases, since);
    let (holdout, range, uses) = pick(&all, used).map_err(|have| Wait::Slice {
        have,
        need: MIN_SLICE,
    })?;
    Ok(Split {
        material: Vec::new(),
        holdout,
        range,
        uses,
        material_range: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u32) -> Id {
        Id::from_bytes(u128::from(n).to_be_bytes())
    }

    fn cases(n: u32, positive_every: u32) -> Vec<RecallCase> {
        (1..=n)
            .map(|i| RecallCase {
                id: id(i),
                query: id(i),
                positive: i % positive_every == 0,
                target: id(1000 + i),
                scores: vec![(id(1000 + i), 0.5)],
            })
            .collect()
    }

    #[test]
    fn the_latest_full_slice_is_the_holdout_and_earlier_cases_the_material() {
        let all = cases(70, 3);
        let s = split(&all, &[], None).unwrap();
        // 30 件ずつ区切り (1〜30・31〜60)、残りの 10 件は次の切片を待つ。
        assert_eq!(s.holdout.len(), 30);
        assert_eq!(s.range.from, id(31));
        assert_eq!(s.range.to, id(60));
        assert_eq!(s.material.len(), 30);
        assert_eq!(s.uses, 1);
        let used = [UsedSlice {
            range: TurnRange {
                from: id(1),
                to: id(40),
            },
            uses: 2,
            blocked: false,
        }];
        let s = split(&all, &used, None).unwrap();
        assert_eq!(s.holdout.len(), 30);
        assert_eq!(s.range.from, id(41));
        assert_eq!(s.material.len(), 40);
        assert_eq!(s.uses, 1);
    }

    #[test]
    fn a_used_slice_is_reused_at_most_twice() {
        let all = cases(80, 3);
        let mut used = [UsedSlice {
            range: TurnRange {
                from: id(51),
                to: id(80),
            },
            uses: 1,
            blocked: false,
        }];
        let s = split(&all, &used, None).unwrap();
        assert_eq!(s.uses, 2);
        assert_eq!(s.holdout.len(), 30);
        used[0].uses = 2;
        assert_eq!(
            split(&all, &used, None),
            Err(Wait::Slice {
                have: 0,
                need: MIN_SLICE
            })
        );
        used[0].uses = 1;
        used[0].blocked = true;
        assert!(split(&all, &used, None).is_err());
    }

    #[test]
    fn too_little_material_waits() {
        let all = cases(45, 3);
        let used = [UsedSlice {
            range: TurnRange {
                from: id(1),
                to: id(10),
            },
            uses: 2,
            blocked: false,
        }];
        // 新しい切片は 11〜40 の 30 件、材料は 10 件しかない。
        assert!(matches!(
            split(&all, &used, None),
            Err(Wait::Material { .. })
        ));
        let s = latest_slice(&all, &used, None).unwrap();
        assert_eq!(s.holdout.len(), 30);
        assert_eq!(s.range.from, id(11));
    }

    #[test]
    fn an_upstream_adoption_narrows_the_cases() {
        let all = cases(100, 3);
        let s = ordered(&all, Some(id(60)));
        assert_eq!(s.len(), 40);
        assert_eq!(s[0].query, id(61));
    }
}
