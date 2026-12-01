//! 忘れる・削除の `end` (と削除の「この値だけ」の private) を、足して導き直すことを新しく足すものが無くなるまで
//! 繰り返して求める (04 §7.4 の「`end` を足すとき」の止め方と受け皿、§7.1 の「セッションの削除」、§7.5)。
//!
//! core の忘れる・削除と、試験の事例の走らせる側は、どれもこの関数で繰り返す (試験が本番と違う算法を確かめない
//! ため)。導き直しは呼び手の関数 (`rederive`) で行う: 呼び手は渡された `end` と private に ID を付けて指示の集合に
//! 足し、導き直した結果を返す。I/O・時計・乱数を持たない。

use std::collections::BTreeSet;

use evorag_types::Id;

use super::{
    EndPositions, PlannedAspect, PlannedEnd, PlannedPrivate, plan_ends_at, plan_lost_privates,
};
use crate::derive::Derived;
use crate::directive::{DirectiveBody, DirectiveOp, DirectiveOrigin};
use crate::unit::UnitLayer;
use crate::value_key::ForgetKey;

/// 繰り返しの入力。
#[derive(Debug, Clone, Copy)]
pub struct Settle<'a> {
    /// 今の入力で導いた結果 (04 §7.4 の「比べ方の細目」)。
    pub before: &'a Derived,
    pub key: &'a ForgetKey,
    /// 足す指示の経路 (忘れるは `user`、削除は `delete`)。
    pub origin: DirectiveOrigin,
    /// 「この値だけ」の private も求めるか (セッションの削除、04 §7.5)。
    pub privates: bool,
    /// 操作の前からある指示。同じ組・同じ値・同じ位置の `end` がすでにあれば足し直さない。
    pub directives: &'a [(Id, DirectiveBody)],
}

/// 繰り返しの結果。
#[derive(Debug, Clone)]
pub struct Settled {
    /// 足した `end` (足した順)。受け皿の `end` は位置を持たない (`turn` が `None`、`end` の指示自身の ID)。
    pub ends: Vec<PlannedEnd>,
    /// 足した「この値だけ」の private (足した順)。
    pub privates: Vec<PlannedPrivate>,
    /// 受け皿で足した `end` の数 (想定の外。呼び手はログに件数だけを残す、NFR-502)。
    pub fallback: usize,
    /// 最後に導き直した結果。
    pub after: Derived,
}

/// 受け皿でも収まらなかった (何も書かずに断る、04 §7.4)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the ends do not settle")]
pub struct Unsettled;

/// `end` の同じさ: (entity, 属性, `vks`, 位置)。位置の無い `end` (`None`) どうしは同じ位置とみなす。
type EndKey = (String, PlannedAspect, BTreeSet<String>, Option<Id>);

fn key_of(e: &PlannedEnd) -> EndKey {
    (
        e.entity.clone(),
        e.aspect.clone(),
        e.vks.iter().cloned().collect(),
        e.turn,
    )
}

/// 指示の集合にある `end` の同じさ。位置の無い `end` の位置は、その指示自身の ID。
fn existing_key(id: Id, b: &DirectiveBody) -> Option<EndKey> {
    if b.op() != DirectiveOp::End {
        return None;
    }
    let entity = b.entity.clone().or_else(|| b.entity_raw.clone())?;
    let aspect = match (&b.aspect, &b.aspect_mac) {
        (Some(a), _) => PlannedAspect::Dict(a.clone()),
        (None, Some(m)) => PlannedAspect::Free(m.clone()),
        (None, None) => return None,
    };
    Some((
        entity,
        aspect,
        b.vks.iter().cloned().collect(),
        Some(b.turn.unwrap_or(id)),
    ))
}

/// 忘れる・削除の `end` と private を、足して導き直すことを繰り返して求める (04 §7.4)。
///
/// 1. `rederive(&[], &[])` で対象を除いて導き直し、今の結果と比べて組ごとの位置を 1 回だけ決める
///    ([`EndPositions::of`])。
/// 2. その位置で足す `end` ([`plan_ends_at`]。同じ組・同じ値・同じ位置の `end` が指示の集合 (この操作で足したものを
///    含む) にある値は除く) と、`privates` なら「この値だけ」の private ([`plan_lost_privates`]) を求め、無ければ
///    終える。あれば `rederive` で足して導き直し、繰り返す。上限は、1 の結果の `world` の単位の数 + 1 回。
/// 3. 上限で止まらなければ (想定の外)、残った値を位置なし (`end` の指示自身の ID) で終える受け皿に回し、もう一度
///    導き直して比べる。まだ足すものがあれば [`Unsettled`] (呼び手は何も書かずに断る)。
///
/// # Errors
///
/// 受け皿でも収まらないとき [`Unsettled`]。
pub fn settle_ends(
    s: Settle<'_>,
    mut rederive: impl FnMut(&[PlannedEnd], &[PlannedPrivate]) -> Derived,
) -> Result<Settled, Unsettled> {
    let mut after = rederive(&[], &[]);
    let positions = EndPositions::of(s.before, &after);
    let rounds = after
        .units
        .iter()
        .filter(|u| u.body.layer == UnitLayer::World)
        .count()
        + 1;
    let mut seen: BTreeSet<EndKey> = s
        .directives
        .iter()
        .filter_map(|(id, b)| existing_key(*id, b))
        .collect();
    let next = |after: &Derived, seen: &BTreeSet<EndKey>| {
        let ends: Vec<PlannedEnd> = plan_ends_at(s.before, after, &positions, s.key, s.origin)
            .into_iter()
            .filter(|e| !seen.contains(&key_of(e)))
            .collect();
        let privates = if s.privates {
            plan_lost_privates(s.before, after, s.key, s.origin)
        } else {
            Vec::new()
        };
        (ends, privates)
    };
    let mut ends: Vec<PlannedEnd> = Vec::new();
    let mut privates: Vec<PlannedPrivate> = Vec::new();
    for _ in 0..rounds {
        let (e, p) = next(&after, &seen);
        if e.is_empty() && p.is_empty() {
            return Ok(Settled {
                ends,
                privates,
                fallback: 0,
                after,
            });
        }
        seen.extend(e.iter().map(key_of));
        after = rederive(&e, &p);
        ends.extend(e);
        privates.extend(p);
    }
    let (e, p) = next(&after, &seen);
    if e.is_empty() && p.is_empty() {
        return Ok(Settled {
            ends,
            privates,
            fallback: 0,
            after,
        });
    }
    // 受け皿: 残った値を位置なしで終える (同じ値の位置なしの `end` がすでにあれば、受け皿でも収まらない)。
    let fallback: Vec<PlannedEnd> = e
        .into_iter()
        .map(|e| PlannedEnd { turn: None, ..e })
        .filter(|e| seen.insert(key_of(e)))
        .collect();
    let n = fallback.len();
    after = rederive(&fallback, &p);
    ends.extend(fallback);
    privates.extend(p);
    let (e, p) = next(&after, &seen);
    if e.is_empty() && p.is_empty() {
        Ok(Settled {
            ends,
            privates,
            fallback: n,
            after,
        })
    } else {
        Err(Unsettled)
    }
}
