//! 統治の操作 (忘れる・削除) の計画のうち、導き直す前と後を比べて足す指示を決める純粋な関数 (04 §7.1・§7.4・§7.5、08 §2.6
//! の M5.4)。
//!
//! - [`plan_ends`]・[`plan_ends_at`]: 対象を除いて導き直した結果 `after` と今の結果 `before` を、自由記述の属性を
//!   含むすべての `world` の (entity, aspect) ごとに比べ、「導き直すと、今 `Live` でない値が `Live` になる」値の
//!   `end` を返す (04 §7.4 の「`end` を足すとき」)。終える位置は [`EndPositions`] (組ごとに最初の比べで 1 回だけ
//!   決める)。根拠がすべて位置より後の値には足さない。
//! - [`plan_lost_privates`]: セッションの削除で、導き直すと private でなくなる値 (後継でなくなった値など) の「この値
//!   だけ」の private を返す (04 §7.1 の表の「セッションの削除」、§7.5)。
//! - [`settle_ends`]: 上の 2 つを、足して導き直すことを新しく足すものが無くなるまで繰り返す (止め方と受け皿も、
//!   04 §7.4)。忘れる・削除の core の経路と試験の事例の走らせる側は、どれもこの関数で繰り返す (試験が本番と違う
//!   算法を確かめないため)。導き直しは呼び手の関数で行う。
//!
//! 比べる `before` は、同じ読み取りから今の入力で導いたもの (記録した単位ではなく) にする (導出が済んでいない間の
//! 古い単位と比べないため)。I/O・時計・乱数を持たない。
//!
//! **依存の規則**: このモジュールは、旧エンジンのモジュール (`facts`・`fold`・`correction`・`note`・`extract`・
//! `table`・`forget`・`mask`・`view`・`gates`) に依存しない (旧エンジンは v0.5 の判定の前に外す、08 §2.6)。

mod forget;
mod ops;
mod settle;
#[cfg(test)]
mod tests;
mod view;

pub use forget::{
    ForgetError, ForgetOptions, ForgetPlan, ForgetWarning, ForgetWorld, Planned, RedactedTurn,
    SAMPLE_CONTEXT, SAMPLE_MAX, SampleLine, ScrubbedLedger, TurnView, affected_units, plan_forget,
    plan_hash, rising_units, sample_lines,
};
pub use ops::{adopt_body, pin_body, pins_on, private_body, privates_on, release_body};
pub use settle::{Settle, Settled, Unsettled, settle_ends};
pub use view::{
    find_unit, private_info, released_with, unit_date, unit_forgotten_by, unit_groups,
    unit_groups_ranked, unit_history, unit_ref,
};

use std::collections::{BTreeMap, BTreeSet};

use evorag_types::Id;

use crate::apply::ValueKeys;
use crate::derive::{Derived, DerivedUnit};
use crate::directive::{DirectiveBody, DirectiveOp, DirectiveOrigin, PrivateScope};
use crate::unit::{UnitLayer, UnitState};
use crate::value_key::{ForgetKey, NORM_V1, aspect_key};

/// 指示の属性 (辞書の属性の名前か、自由記述の属性の鍵の 16 進)。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PlannedAspect {
    Dict(String),
    /// 自由記述の属性の鍵 (`aspect_mac`、04 §7.5)。
    Free(String),
}

impl PlannedAspect {
    fn of(key: &ForgetKey, u: &DerivedUnit) -> Self {
        if u.body.free {
            Self::Free(aspect_key(key, &u.body.aspect).to_hex())
        } else {
            Self::Dict(u.body.aspect.clone())
        }
    }

    fn write(&self, b: &mut DirectiveBody) {
        match self {
            Self::Dict(a) => b.aspect = Some(a.clone()),
            Self::Free(m) => b.aspect_mac = Some(m.clone()),
        }
    }
}

/// 足す `end` (04 §7.4 の「`end` の形」)。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PlannedEnd {
    /// 正規化した entity (単位の `entity`。生の文字列にも同じものを書く)。
    pub entity: String,
    pub aspect: PlannedAspect,
    /// 終える値の値の鍵と照合の鍵 (16 進)。
    pub vks: Vec<String>,
    /// 終える位置 ([`EndPositions`]: その組で除いた候補の根拠のうち最も新しいターンか、導き直すと当たらなくなる採る・
    /// 戻すの指示の ID の新しい方)。`None` は、位置が決まらない (`end` の指示の ID を位置にする。受け皿の `end` も)。
    pub turn: Option<Id>,
    pub origin: DirectiveOrigin,
}

impl PlannedEnd {
    /// `end` の指示の本体。
    #[must_use]
    pub fn body(&self) -> DirectiveBody {
        let mut b = DirectiveBody::new(DirectiveOp::End);
        b.entity = Some(self.entity.clone());
        b.entity_raw = Some(self.entity.clone());
        self.aspect.write(&mut b);
        b.vks = self.vks.clone();
        b.norm = Some(NORM_V1);
        b.turn = self.turn;
        b.origin = self.origin.name().to_owned();
        b
    }
}

/// 足す「この値だけ」の private (04 §7.5)。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PlannedPrivate {
    pub entity: String,
    pub aspect: PlannedAspect,
    /// 値の値の鍵と照合の鍵 (16 進)。
    pub vks: Vec<String>,
    pub origin: DirectiveOrigin,
}

impl PlannedPrivate {
    /// private の指示の本体 (範囲は「この値だけ」)。
    #[must_use]
    pub fn body(&self) -> DirectiveBody {
        let mut b = DirectiveBody::new(DirectiveOp::Private);
        b.entity = Some(self.entity.clone());
        b.entity_raw = Some(self.entity.clone());
        self.aspect.write(&mut b);
        b.vks = self.vks.clone();
        b.norm = Some(NORM_V1);
        b.scope = Some(PrivateScope::ValueOnly.name().to_owned());
        b.origin = self.origin.name().to_owned();
        b
    }
}

/// `world` の組の鍵 (entity, 属性, 自由記述か)。
type Group = (String, String, bool);

fn group_of(u: &DerivedUnit) -> Option<Group> {
    (u.body.layer == UnitLayer::World)
        .then(|| (u.body.entity.clone(), u.body.aspect.clone(), u.body.free))
}

/// 組ごとの根拠のターンの集合。
fn anchor_turns(d: &Derived) -> BTreeMap<Group, BTreeSet<Id>> {
    let mut out: BTreeMap<Group, BTreeSet<Id>> = BTreeMap::new();
    for u in &d.units {
        if let Some(g) = group_of(u) {
            out.entry(g)
                .or_default()
                .extend(u.body.anchors.iter().map(|a| a.turn));
        }
    }
    out
}

/// 組ごとの、`end` の終える位置を決める材料 (04 §7.4 の「`end` を足すとき」の「値ごとの位置」、v0.6)。忘れる・削除の
/// 最初の比べ (今の結果と、`end` を足す前に導き直した結果) で組ごとに 1 回だけ作り、繰り返しの間は変えない。値ごとの
/// 位置は、この材料と値の根拠の最も新しいターン (台帳から決まり、繰り返しの間に変わらない) から決まるので、値ごとに
/// 1 回だけ決まる。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EndPositions(BTreeMap<Group, GroupEnds>);

/// 1 つの組の材料。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct GroupEnds {
    /// その組で除いた候補の根拠 (`before` の組の根拠のターンのうち、`after` の組に無いもの)。消えたターンも含む。
    removed: BTreeSet<Id>,
    /// `before` では当たり (単位を今の値にし)、`after` では当たらない採る・戻すの指示のうち、最も新しい指示の ID。
    adopted: Option<Id>,
}

/// 値の位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ValueEnd {
    /// この位置で終える (`None` は `end` の指示自身の ID)。
    At(Option<Id>),
    /// 足さない (値が除いた候補の根拠より後に言われた。OQ-49 の「消えた値より新しい `Contested` を `Live` にする」)。
    Skip,
}

impl EndPositions {
    /// 今の結果 `before` と、対象を除いて導き直した結果 `after` から材料を作る。
    #[must_use]
    pub fn of(before: &Derived, after: &Derived) -> Self {
        let (was, now) = (anchor_turns(before), anchor_turns(after));
        let mut out: BTreeMap<Group, GroupEnds> = BTreeMap::new();
        for (g, turns) in &was {
            let kept = now.get(g);
            let removed: BTreeSet<Id> = turns
                .iter()
                .filter(|t| kept.is_none_or(|k| !k.contains(*t)))
                .copied()
                .collect();
            if !removed.is_empty() {
                out.entry(g.clone()).or_default().removed = removed;
            }
        }
        let still: BTreeSet<Id> = after.adopted.iter().map(|a| a.directive).collect();
        for a in &before.adopted {
            if still.contains(&a.directive) {
                continue;
            }
            let Some(g) = before.get(a.unit).and_then(group_of) else {
                continue;
            };
            let e = out.entry(g).or_default();
            e.adopted = e.adopted.max(Some(a.directive));
        }
        Self(out)
    }

    /// 組 `g` の値 (根拠の最も新しいターンが `newest`。根拠が分からなければ `None`) の位置 (04 §7.4 の「値ごとの
    /// 位置」)。
    ///
    /// - 根拠の分かる値: 除いた候補の根拠のうち、`newest` より後で最も古いターン (その値を今の値から外していた、除いた
    ///   発言)。採る・戻すの指示の ID が `newest` より後なら、それと比べて新しい方にする。どちらも無ければ足さない (値は
    ///   除いた値より後に言った値)。
    /// - 根拠の分からない値: 組の全体の位置 (除いた根拠の最も新しいターンと、採る・戻すの指示の ID の新しい方)。
    /// - 組に材料が無い (除いた候補の根拠が 1 つも分からない): `end` の指示自身の ID。
    fn value(&self, g: &Group, newest: Option<Id>) -> ValueEnd {
        let Some(e) = self.0.get(g) else {
            return ValueEnd::At(None);
        };
        let Some(newest) = newest else {
            return ValueEnd::At(e.removed.iter().next_back().copied().max(e.adopted));
        };
        let after = |t: &Id| *t > newest;
        let anchor = e.removed.iter().find(|t| after(t)).copied();
        let adopted = e.adopted.filter(after);
        match anchor.max(adopted) {
            Some(at) => ValueEnd::At(Some(at)),
            None => ValueEnd::Skip,
        }
    }
}

/// 導き直す前 `before` と後 `after` を比べ、今 `Live` でない値が `Live` になる値の `end` を返す (04 §7.4)。位置は
/// この 2 つの比べで決める ([`EndPositions::of`])。繰り返しの 2 回目からは、最初の比べの位置で [`plan_ends_at`] を
/// 呼ぶ (位置を変えないため。[`settle_ends`] がそうする)。
#[must_use]
pub fn plan_ends(
    before: &Derived,
    after: &Derived,
    key: &ForgetKey,
    origin: DirectiveOrigin,
) -> Vec<PlannedEnd> {
    plan_ends_at(before, after, &EndPositions::of(before, after), key, origin)
}

/// 導き直す前 `before` と後 `after` を比べ、今 `Live` でない値が `Live` になる値の `end` を、組の位置 `positions` で
/// 返す (04 §7.4)。
///
/// - 比べるのは `world` の単位 (自由記述の属性を含む)。出来事は状態を持たないので `end` を足さない。
/// - 「今 `Live` でない」は、`before` で同じ単位が `Live` でない (`Superseded`・`Contested`) か、`before` に無いこと。
/// - 位置は値ごとに決める ([`EndPositions`] の「値ごとの位置」、v0.6)。除いた候補の根拠より後に言った値には足さない
///   (その値は OQ-49 の「消えた値より新しい `Contested` を `Live` にする」に当たる)。
///
/// 返す順は決まっている (組と値の鍵の順)。同じ `end` が指示の集合にすでにあるかは見ない ([`settle_ends`] が見る)。
#[must_use]
pub fn plan_ends_at(
    before: &Derived,
    after: &Derived,
    positions: &EndPositions,
    key: &ForgetKey,
    origin: DirectiveOrigin,
) -> Vec<PlannedEnd> {
    let mut out: BTreeSet<PlannedEnd> = BTreeSet::new();
    for u in &after.units {
        let Some(g) = group_of(u) else {
            continue;
        };
        if u.body.state != Some(UnitState::Live) {
            continue;
        }
        let was_live = before
            .get(u.id)
            .is_some_and(|b| b.body.state == Some(UnitState::Live));
        if was_live {
            continue;
        }
        let newest = u.body.anchors.iter().map(|a| a.turn).max();
        let ValueEnd::At(turn) = positions.value(&g, newest) else {
            continue;
        };
        out.insert(PlannedEnd {
            entity: u.body.entity.clone(),
            aspect: PlannedAspect::of(key, u),
            vks: ValueKeys::of(key, &u.body.value).to_hex(),
            turn,
            origin,
        });
    }
    out.into_iter().collect()
}

/// 導き直す前 `before` と後 `after` を比べ、private だったのに private でなくなる値の「この値だけ」の private を返す
/// (04 §7.1 の「セッションの削除」: 後継でなくなって private でなくなる値)。消えた値には足さない。
#[must_use]
pub fn plan_lost_privates(
    before: &Derived,
    after: &Derived,
    key: &ForgetKey,
    origin: DirectiveOrigin,
) -> Vec<PlannedPrivate> {
    let mut out: BTreeSet<PlannedPrivate> = BTreeSet::new();
    for u in &after.units {
        if u.body.private || !before.get(u.id).is_some_and(|b| b.body.private) {
            continue;
        }
        out.insert(PlannedPrivate {
            entity: u.body.entity.clone(),
            aspect: PlannedAspect::of(key, u),
            vks: ValueKeys::of(key, &u.body.value).to_hex(),
            origin,
        });
    }
    out.into_iter().collect()
}
