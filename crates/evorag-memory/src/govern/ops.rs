//! 忘れる以外の統治の操作 (private・private の解除・採る・戻す・印を解く・固定・固定の解除) の指示の本体を作る純粋な関数 (04 §7.5、
//! 07 §3 の `/private`・`/private off`・`/memory accept`・`/memory revert`・`/memory unblock`)。
//!
//! 単位から指示の鍵 (entity・属性・値の鍵と照合の鍵) と根拠の位置を取り、指示の本体にする。当てるのは導出 (§5.3) が
//! 指示の集合 ([`DirectiveSet`]) で行う。指示は追記だけで、解くときは解く指示を足す (§7.5 の「追記だけ」)。

use evorag_types::Id;

use crate::apply::{DirectiveSet, Probe, ProbeAspect, ResolvedEntity, UnitProbe, ValueKeys};
use crate::derive::DerivedUnit;
use crate::directive::{DirectiveBody, DirectiveOp, PrivateScope, TurnSpan};
use crate::unit::UnitLayer;
use crate::value_key::{ForgetKey, NORM_V1, aspect_key};

/// 単位の鍵と根拠の位置を、指示の本体に書く。根拠の位置は、根拠のうち最も新しいターンのもの。
fn keyed(op: DirectiveOp, key: &ForgetKey, u: &DerivedUnit) -> DirectiveBody {
    let mut b = DirectiveBody::new(op);
    b.entity = Some(u.body.entity.clone());
    if u.body.free {
        b.aspect_mac = Some(aspect_key(key, &u.body.aspect).to_hex());
    } else {
        b.aspect = Some(u.body.aspect.clone());
    }
    b.vks = ValueKeys::of(key, &u.body.value).to_hex();
    b.norm = Some(NORM_V1);
    b.unit = Some(u.id);
    b.at = u
        .body
        .anchors
        .iter()
        .max_by_key(|a| a.turn)
        .map(|a| TurnSpan {
            turn: a.turn,
            rev: a.rev,
            start: a.start,
            end: a.end,
        });
    b
}

/// 単位 `u` を private にする指示 (`/private`、04 §7.5)。`scope` が後継までのときも、自由記述の属性と出来事は
/// 「この値だけ」にする (「後継まで」は辞書の属性だけ)。
#[must_use]
pub fn private_body(key: &ForgetKey, u: &DerivedUnit, scope: PrivateScope) -> DirectiveBody {
    let scope = if u.body.free || u.body.layer == UnitLayer::Episode {
        PrivateScope::ValueOnly
    } else {
        scope
    };
    let mut b = keyed(DirectiveOp::Private, key, u);
    b.scope = Some(scope.name().to_owned());
    b
}

/// 単位 `u` を固定する指示 (`/memory pin`、04 §7.5 の `pin`、§5.8)。private と同じ形 (値の鍵と照合の鍵・entity・
/// 属性・根拠の位置) で、効く範囲は持たない (いつも「この値だけ」)。
#[must_use]
pub fn pin_body(key: &ForgetKey, u: &DerivedUnit) -> DirectiveBody {
    keyed(DirectiveOp::Pin, key, u)
}

/// 単位 `u` の値を今の値にする指示 (`/memory accept` は `Contested` の値を、`/memory revert` は履歴の値を。
/// 04 §7.5 の `accept`・`revert`)。
///
/// # Panics
/// `op` が [`DirectiveOp::Accept`]・[`DirectiveOp::Revert`] でないとき。
#[must_use]
pub fn adopt_body(key: &ForgetKey, u: &DerivedUnit, op: DirectiveOp) -> DirectiveBody {
    assert!(
        matches!(op, DirectiveOp::Accept | DirectiveOp::Revert),
        "adopt_body takes accept or revert"
    );
    keyed(op, key, u)
}

/// 解く指示 (`private_off`・`unblock`・`pin_off`) の本体。相手 `target` は、それぞれ private の指示・忘れるの指示・
/// 固定の指示。
///
/// # Panics
/// `op` が [`DirectiveOp::PrivateOff`]・[`DirectiveOp::Unblock`]・[`DirectiveOp::PinOff`] でないとき。
#[must_use]
pub fn release_body(op: DirectiveOp, target: Id) -> DirectiveBody {
    assert!(
        matches!(
            op,
            DirectiveOp::PrivateOff | DirectiveOp::Unblock | DirectiveOp::PinOff
        ),
        "release_body takes private_off, unblock or pin_off"
    );
    let mut b = DirectiveBody::new(op);
    b.target = Some(target);
    b
}

/// 単位 `u` に効いているすべての private の指示の ID (`/private off <番号>` が解く相手、04 §7.5 の `private_off`:
/// 後継まで効くもの、その値だけのもの、削除で足したもの)。ID の順。
#[must_use]
pub fn privates_on(directives: &DirectiveSet, key: &ForgetKey, u: &DerivedUnit) -> Vec<Id> {
    on_unit(key, u, |unit| {
        let red = directives.redactions();
        directives
            .privates()
            .iter()
            .filter(|p| p.hits(unit, red).is_some())
            .map(crate::apply::Private::id)
            .collect()
    })
}

/// 単位 `u` に効いているすべての固定の指示の ID (`/memory pin off <番号>` が解く相手、04 §7.5 の `pin_off`。
/// 後の忘れるで当てなくなった `pin` も含む)。ID の順。
#[must_use]
pub fn pins_on(directives: &DirectiveSet, key: &ForgetKey, u: &DerivedUnit) -> Vec<Id> {
    on_unit(key, u, |unit| {
        let red = directives.redactions();
        directives
            .pins()
            .iter()
            .filter(|p| p.hits(unit, red))
            .map(crate::apply::Pin::id)
            .collect()
    })
}

/// 単位 `u` を指示の当てる相手にして `f` を呼び、結果を ID の順に並べて重複を除く。
fn on_unit(
    key: &ForgetKey,
    u: &DerivedUnit,
    f: impl FnOnce(&UnitProbe<'_, '_>) -> Vec<Id>,
) -> Vec<Id> {
    let mac = if u.body.free {
        aspect_key(key, &u.body.aspect).to_hex()
    } else {
        String::new()
    };
    let aspect = if u.body.free {
        ProbeAspect::Free { mac: &mac }
    } else {
        ProbeAspect::Dict {
            name: &u.body.aspect,
            was_free: None,
        }
    };
    let latest = u
        .body
        .anchors
        .iter()
        .map(|a| a.turn)
        .max()
        .unwrap_or(Id::from_bytes([0; 16]));
    let probe = Probe::new(
        ResolvedEntity::new(&u.body.entity, str::to_owned),
        aspect,
        ValueKeys::of(key, &u.body.value),
        latest,
    );
    let spans: Vec<TurnSpan> = u
        .body
        .anchors
        .iter()
        .map(|a| TurnSpan {
            turn: a.turn,
            rev: a.rev,
            start: a.start,
            end: a.end,
        })
        .collect();
    let unit = UnitProbe {
        probe: &probe,
        anchors: &spans,
    };
    let mut out = f(&unit);
    out.sort();
    out.dedup();
    out
}
