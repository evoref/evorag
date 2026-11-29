//! 統治の操作 (忘れる・削除) の計画のうち、導き直す前と後を比べて足す指示を決める純粋な関数 (04 §7.1・§7.4・§7.5、08 §2.6
//! の M5.4)。
//!
//! - [`plan_ends`]: 対象を除いて導き直した結果 `after` と今の結果 `before` を、自由記述の属性を含むすべての `world` の
//!   (entity, aspect) ごとに比べ、「導き直すと、今 `Live` でない値が `Live` になる」値の `end` を返す (04 §7.4 の
//!   「`end` を足すとき」)。呼び手は返った `end` を書き、指示の集合に足して導き直し、もう一度比べる (返るものが無く
//!   なるまで。組ごとに、除いた候補の数で止まる)。
//! - [`plan_lost_privates`]: セッションの削除で、導き直すと private でなくなる値 (後継でなくなった値など) の「この値
//!   だけ」の private を返す (04 §7.1 の表の「セッションの削除」、§7.5)。
//!
//! 比べる `before` は、同じ読み取りから今の入力で導いたもの (記録した単位ではなく) にする (導出が済んでいない間の
//! 古い単位と比べないため)。I/O・時計・乱数を持たない。
//!
//! **依存の規則**: このモジュールは、旧エンジンのモジュール (`facts`・`fold`・`correction`・`note`・`extract`・
//! `table`・`forget`・`mask`・`view`・`gates`) に依存しない (旧エンジンは v0.5 の判定の前に外す、08 §2.6)。

mod forget;
mod ops;
#[cfg(test)]
mod tests;
mod view;

pub use forget::{
    ForgetError, ForgetOptions, ForgetPlan, ForgetWarning, ForgetWorld, Planned, RedactedTurn,
    ScrubbedLedger, TurnView, affected_units, plan_forget, plan_hash,
};
pub use ops::{adopt_body, private_body, privates_on, release_body};
pub use view::{
    find_unit, private_info, released_with, unit_forgotten_by, unit_groups, unit_history, unit_ref,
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
    /// 終える位置 (その組で除いた候補の根拠のうち最も新しいターン。そのターンが消えていても使う)。`None` は、除いた
    /// 候補の根拠が分からない (`end` の指示の ID を位置にする)。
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

/// 導き直す前 `before` と後 `after` を比べ、今 `Live` でない値が `Live` になる値の `end` を返す (04 §7.4)。
///
/// - 比べるのは `world` の単位 (自由記述の属性を含む)。出来事は状態を持たないので `end` を足さない。
/// - 「今 `Live` でない」は、`before` で同じ単位が `Live` でない (`Superseded`・`Contested`) か、`before` に無いこと。
/// - 位置は、その組で除いた候補の根拠 (`before` の組の根拠のターンのうち、`after` の組に無いもの) の最も新しいターン。
///   そのターンが消えていても使う (ID は時刻の順に並び、消えた発言の位置で終える。後で言い直した値を巻き込まない)。
///   分からなければ `None`。
///
/// 返す順は決まっている (組と値の鍵の順)。
#[must_use]
pub fn plan_ends(
    before: &Derived,
    after: &Derived,
    key: &ForgetKey,
    origin: DirectiveOrigin,
) -> Vec<PlannedEnd> {
    let (was, now) = (anchor_turns(before), anchor_turns(after));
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
        let kept = now.get(&g);
        let turn = was
            .get(&g)
            .into_iter()
            .flatten()
            .filter(|t| kept.is_none_or(|k| !k.contains(*t)))
            .max()
            .copied();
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
