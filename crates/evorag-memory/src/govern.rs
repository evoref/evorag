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
    ScrubbedLedger, TurnView, affected_units, plan_forget, plan_hash,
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

/// 組ごとの `end` の終える位置 (04 §7.4 の「`end` を足すとき」)。忘れる・削除の最初の比べ (今の結果と、`end` を
/// 足す前に導き直した結果) で組ごとに 1 回だけ決め、繰り返しの間は変えない。位置の無い組は `end` の指示自身の ID
/// (`None`) で終える。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EndPositions(BTreeMap<Group, Id>);

impl EndPositions {
    /// 今の結果 `before` と、対象を除いて導き直した結果 `after` から決める。組の位置は、次の新しい方:
    ///
    /// - その組で除いた候補の根拠 (`before` の組の根拠のターンのうち、`after` の組に無いもの) の最も新しいターン
    ///   (そのターンが消えていても使う。ID は時刻の順に並び、消えた発言の位置で終える)。
    /// - `before` では当たり (単位を今の値にし)、`after` では当たらない採る・戻すの指示のうち、最も新しい指示の ID
    ///   (組は `before` でその指示が今の値にした単位の組)。利用者が採る・戻すで退けた値や、採らなかった `Contested`
    ///   の値を、忘れる・削除で今の値にしないため。
    #[must_use]
    pub fn of(before: &Derived, after: &Derived) -> Self {
        let (was, now) = (anchor_turns(before), anchor_turns(after));
        let mut out: BTreeMap<Group, Id> = BTreeMap::new();
        for (g, turns) in &was {
            let kept = now.get(g);
            if let Some(t) = turns
                .iter()
                .filter(|t| kept.is_none_or(|k| !k.contains(*t)))
                .max()
            {
                out.insert(g.clone(), *t);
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
            let at = out.entry(g).or_insert(a.directive);
            if a.directive > *at {
                *at = a.directive;
            }
        }
        Self(out)
    }

    /// 組 `g` の位置 (無ければ `None`: `end` の指示自身の ID)。
    fn get(&self, g: &Group) -> Option<Id> {
        self.0.get(g).copied()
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
/// - 根拠がすべて位置より後の値 (除いた値より後に言った値) には足さない。その位置の `end` は効かず、その値は
///   OQ-49 の「消えた値より新しい `Contested` を `Live` にする」に当たるため。位置の無い組 (`end` の指示自身の ID、
///   操作の時点) では、どの値も位置より前に根拠を持つ。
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
        let turn = positions.get(&g);
        if let Some(at) = turn
            && !u.body.anchors.is_empty()
            && u.body.anchors.iter().all(|a| a.turn > at)
        {
            continue;
        }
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
