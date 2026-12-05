//! 単位の一覧・履歴 (04 §7.1 の「番号」、07 §3 の `/memory`・`/memory history`) の純粋な関数。
//!
//! 今の入力で導いた単位 ([`DerivedUnit`]) と指示の集合から、画面に示す行 (`evorag_types::api` の単位の型) を作る。
//! 番号と行の対応は画面が持ち、コアには行の参照 ([`UnitRef`]) が渡る。[`find_unit`] は、参照の指す単位が今も同じか
//! (同じ ID の単位が、表示したときの状態の種類と時制で今もあるか) を確かめる。

use std::collections::{BTreeMap, BTreeSet};

use evorag_types::Id;
use evorag_types::Timestamp;
use evorag_types::api::{
    PrivateCause, PrivateHistoryValue, PrivateInfo, PrivateScope, UnitAspect, UnitDate,
    UnitDateBasis, UnitGroup, UnitGroupKey, UnitHistoryRow, UnitLayer as ApiLayer, UnitRef,
    UnitRow, UnitStatus, UnitSubject, UnitTenseKind,
};

use crate::apply::{
    DirectiveAspect, DirectiveSet, PrivateHit, Probe, ProbeAspect, ResolvedEntity, UnitProbe,
    ValueKeys,
};
use crate::b3::Dictionary;
use crate::derive::DerivedUnit;
use crate::directive::{DirectiveOrigin, PrivateScope as Scope, TurnSpan};
use crate::unit::{UnitLayer, UnitState, UnitTense, WhenBasis};
use crate::value_key::{ForgetKey, aspect_key};

const SELF: &str = "self";

fn subject(entity: &str) -> UnitSubject {
    if entity == SELF {
        UnitSubject::User
    } else {
        UnitSubject::Named(entity.to_owned())
    }
}

fn subject_name(s: &UnitSubject) -> &str {
    match s {
        UnitSubject::User => SELF,
        UnitSubject::Named(n) => n,
    }
}

/// 単位の行の参照 (04 §7.1 の「番号」)。
#[must_use]
pub fn unit_ref(u: &DerivedUnit) -> UnitRef {
    let b = &u.body;
    UnitRef {
        unit: u.id,
        layer: match b.layer {
            UnitLayer::World => ApiLayer::World,
            UnitLayer::Episode => ApiLayer::Episode,
        },
        entity: subject(&b.entity),
        aspect: if b.free {
            UnitAspect::Free(b.aspect.clone())
        } else {
            UnitAspect::Dict(b.aspect.clone())
        },
        vk: b.vk.clone(),
        state: b.state.map(|s| match s {
            UnitState::Live => UnitStatus::Live,
            UnitState::Contested => UnitStatus::Contested,
            UnitState::Superseded => UnitStatus::Superseded,
        }),
        tense: match b.tense {
            UnitTense::Current => UnitTenseKind::Current,
            UnitTense::Past => UnitTenseKind::Past,
            UnitTense::Planned => UnitTenseKind::Planned,
        },
    }
}

/// 参照 `r` の指す単位 (同じ ID の単位が、表示したときと同じ鍵・状態の種類・時制で今もある)。無ければ `None`
/// (「一覧が更新されました」、04 §7.1。根拠の増減・`against`・`by`・private の印は変わったに数えない)。
#[must_use]
pub fn find_unit<'a>(units: &'a [DerivedUnit], r: &UnitRef) -> Option<&'a DerivedUnit> {
    units.iter().find(|u| unit_ref(u) == *r)
}

/// 単位の日付の表示の形 (`/memory` の行と時系列の行、07 §3)。
#[must_use]
pub fn unit_date(b: &crate::unit::UnitBody) -> Option<UnitDate> {
    b.when.as_ref().map(|w| UnitDate {
        from: w.from.clone(),
        to: w.to.clone(),
        basis: match w.basis {
            WhenBasis::Stated => UnitDateBasis::Stated,
            WhenBasis::Relative => UnitDateBasis::Relative,
            WhenBasis::Utterance => UnitDateBasis::Utterance,
            WhenBasis::NoOffset => UnitDateBasis::NoOffset,
        },
    })
}

/// 記録した単位の本体 `b` に当たる忘れるの指示のうち、ID の最も小さいもの (当たらなければ `None`)。関門 8 と同じ
/// 当て方の述語 ([`DirectiveSet::forgotten_by`]、04 §7.5) で、相手の値の値の鍵と照合の鍵、entity、属性 (自由記述の
/// 属性は属性の鍵) と、根拠の最も新しいターン (印を解いた指示の比べ) で当てる。`doctor --deep` の単位の残りの走査
/// (03 §10.1 の (4)) が、生きている導出と同じ関数で判定するため。
#[must_use]
pub fn unit_forgotten_by(
    directives: &DirectiveSet,
    key: &ForgetKey,
    b: &crate::unit::UnitBody,
) -> Option<Id> {
    let mac = if b.free {
        aspect_key(key, &b.aspect).to_hex()
    } else {
        String::new()
    };
    let aspect = if b.free {
        ProbeAspect::Free { mac: &mac }
    } else {
        ProbeAspect::Dict {
            name: &b.aspect,
            was_free: None,
        }
    };
    let latest = b
        .anchors
        .iter()
        .map(|a| a.turn)
        .max()
        .unwrap_or(Id::from_bytes([0; 16]));
    let probe = Probe::new(
        ResolvedEntity::new(&b.entity, str::to_owned),
        aspect,
        ValueKeys::of(key, &b.value),
        latest,
    );
    directives.forgotten_by(&probe)
}

/// 単位に効いている private の指示と、それぞれの当たり方 (ID の順)。
fn private_hits(
    directives: &DirectiveSet,
    key: &ForgetKey,
    u: &DerivedUnit,
) -> Vec<(Id, PrivateHit, Scope, DirectiveOrigin)> {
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
    let red = directives.redactions();
    let mut out: Vec<(Id, PrivateHit, Scope, DirectiveOrigin)> = directives
        .privates()
        .iter()
        .filter_map(|p| {
            p.hits(&unit, red)
                .map(|h| (p.id(), h, p.scope(), p.origin()))
        })
        .collect();
    out.sort_by_key(|x| x.0);
    out
}

/// 単位の private の印と理由 (04 §7.5 の「private の理由の表示」)。private でなければ `None`。理由は、後継の規則で
/// private になった値、削除で足した指示 (`origin` が `delete`) で private の値、利用者が選んだ値 (取り込んだ指示を
/// 含む) を見分ける。
#[must_use]
pub fn private_info(
    directives: &DirectiveSet,
    key: &ForgetKey,
    u: &DerivedUnit,
) -> Option<PrivateInfo> {
    let hits = private_hits(directives, key, u);
    if hits.is_empty() {
        return None;
    }
    let mut causes = Vec::new();
    for (_, hit, scope, origin) in &hits {
        let cause = match (hit, origin) {
            (PrivateHit::Successor, _) => PrivateCause::Successor,
            (_, DirectiveOrigin::Delete) => PrivateCause::KeptAfterDelete,
            (_, _) => PrivateCause::Chosen {
                scope: match scope {
                    Scope::Successors => PrivateScope::Successors,
                    Scope::ValueOnly => PrivateScope::ValueOnly,
                },
            },
        };
        if !causes.contains(&cause) {
            causes.push(cause);
        }
    }
    Some(PrivateInfo {
        causes,
        directives: hits.into_iter().map(|h| h.0).collect(),
    })
}

/// (entity, 辞書の属性) に後継まで効く private の指示 (ID の順)。
fn successor_rules(directives: &DirectiveSet, entity: &str, aspect: &str) -> Vec<Id> {
    let mut out: Vec<Id> = directives
        .privates()
        .iter()
        .filter(|p| p.scope() == Scope::Successors)
        .filter(|p| p.entity().is_none_or(|e| e == entity))
        .filter(|p| match p.aspect() {
            DirectiveAspect::Dict(a) => a == aspect,
            DirectiveAspect::Missing => true,
            DirectiveAspect::Free(_) => false,
        })
        .map(crate::apply::Private::id)
        .collect();
    out.sort();
    out
}

/// 値の行の並び (今の値 → 予定の値 → `Contested`。同じ中では固定した値が先、04 §5.8 の「単位の優先度」の
/// `pinned` だけを使う。言及の数と根拠のターンは使わない (言い直すたびに行の番号が動かないように、作りの細目))。
fn open_rank(u: &DerivedUnit, pinned_first: bool) -> (u8, bool) {
    let rank = match (u.body.state, u.body.tense) {
        (Some(UnitState::Live), UnitTense::Current) => 0,
        (Some(UnitState::Live), _) => 1,
        _ => 2,
    };
    (rank, pinned_first && !u.body.pinned)
}

fn value_row(directives: &DirectiveSet, key: &ForgetKey, u: &DerivedUnit) -> UnitRow {
    UnitRow::Value {
        key: unit_ref(u),
        value: u.body.value.clone(),
        when: unit_date(&u.body),
        private: private_info(directives, key, u),
        pinned: u.body.pinned,
    }
}

/// 単位の一覧の組 (04 §7.1 の「番号を振る行」、07 §3 の `/memory`)。並びは、辞書の属性の組 (属性の優先の順 →
/// entity (`self` が先、残りは呼び名の順))、自由記述の属性の組 (entity → 属性の名前の順)、出来事の組 (最も新しい
/// 日付の新しい順)。
#[must_use]
pub fn unit_groups(
    units: &[DerivedUnit],
    directives: &DirectiveSet,
    dictionary: &Dictionary,
    key: &ForgetKey,
) -> Vec<UnitGroup> {
    unit_groups_ranked(units, directives, dictionary, key, true)
}

/// [`unit_groups`] の、固定した値を同じ並びの中で先にするかを選べる形 (`memory.priority = false` なら偽、07 §4.2 の
/// 「機能ごとのスイッチの約束」。印 `pinned` は行に残す)。
#[must_use]
pub fn unit_groups_ranked(
    units: &[DerivedUnit],
    directives: &DirectiveSet,
    dictionary: &Dictionary,
    key: &ForgetKey,
    pinned_first: bool,
) -> Vec<UnitGroup> {
    let priority = |aspect: &str| {
        dictionary
            .get(aspect)
            .map_or(u32::MAX, |a| a.attribute().priority)
    };
    let multi = |aspect: &str| {
        dictionary
            .get(aspect)
            .is_some_and(|a| a.attribute().cardinality == crate::rules::Cardinality::Multi)
    };
    // 辞書の属性の `world` の組 (単位のある組と、後継まで効く private の指示だけが残る組)。
    let mut dict: BTreeMap<(u32, bool, String, String), (String, String)> = BTreeMap::new();
    let mut free: BTreeMap<(String, String), Vec<&DerivedUnit>> = BTreeMap::new();
    let mut episodes: BTreeMap<(String, String), Vec<&DerivedUnit>> = BTreeMap::new();
    for u in units {
        let b = &u.body;
        match (b.layer, b.free) {
            (UnitLayer::World, false) => {
                dict.insert(
                    (
                        priority(&b.aspect),
                        b.entity != SELF,
                        b.entity.clone(),
                        b.aspect.clone(),
                    ),
                    (b.entity.clone(), b.aspect.clone()),
                );
            }
            (UnitLayer::World, true) => free
                .entry((b.entity.clone(), b.aspect.clone()))
                .or_default()
                .push(u),
            (UnitLayer::Episode, _) => episodes
                .entry((b.entity.clone(), b.aspect.clone()))
                .or_default()
                .push(u),
        }
    }
    for p in directives.privates() {
        if p.scope() != Scope::Successors {
            continue;
        }
        if let (Some(e), DirectiveAspect::Dict(a)) = (p.entity(), p.aspect()) {
            dict.insert(
                (priority(a), e != SELF, e.to_owned(), a.clone()),
                (e.to_owned(), a.clone()),
            );
        }
    }
    let mut out = Vec::new();
    for (entity, aspect) in dict.into_values() {
        let members: Vec<&DerivedUnit> = units
            .iter()
            .filter(|u| {
                u.body.layer == UnitLayer::World
                    && !u.body.free
                    && u.body.entity == entity
                    && u.body.aspect == aspect
            })
            .collect();
        let group = UnitGroupKey {
            subject: subject(&entity),
            attribute: aspect.clone(),
        };
        let history: Vec<&DerivedUnit> = members
            .iter()
            .copied()
            .filter(|u| u.body.state == Some(UnitState::Superseded))
            .collect();
        let mut open: Vec<&DerivedUnit> = members
            .iter()
            .copied()
            .filter(|u| matches!(u.body.state, Some(UnitState::Live | UnitState::Contested)))
            .collect();
        open.sort_by_key(|u| (open_rank(u, pinned_first), u.id));
        let mut rows: Vec<UnitRow> = open.iter().map(|u| value_row(directives, key, u)).collect();
        let has_current = open
            .iter()
            .any(|u| u.body.state == Some(UnitState::Live) && u.body.tense == UnitTense::Current);
        let contested = open
            .iter()
            .any(|u| u.body.state == Some(UnitState::Contested));
        if rows.is_empty() {
            let rules = successor_rules(directives, &entity, &aspect);
            if !rules.is_empty() {
                rows.push(UnitRow::RuleOnly {
                    group: group.clone(),
                    directives: rules,
                });
            } else if !history.is_empty() {
                rows.push(UnitRow::Vacant {
                    group: group.clone(),
                });
            }
        } else if !has_current && (!history.is_empty() || contested) {
            // 予定の値だけがある属性には、今の値が消えた行を振らない (04 §7.1)。
            let only_planned = !contested && history.is_empty();
            if !only_planned {
                rows.push(UnitRow::Vacant {
                    group: group.clone(),
                });
            }
        }
        if rows.is_empty() {
            continue;
        }
        let mut hist = history.clone();
        hist.sort_by_key(|u| u.id);
        let private_history = hist
            .into_iter()
            .filter_map(|u| {
                let p = private_info(directives, key, u)?;
                Some(PrivateHistoryValue {
                    value: u.body.value.clone(),
                    directives: p.directives,
                })
            })
            .collect();
        out.push(UnitGroup {
            layer: ApiLayer::World,
            entity: subject(&entity),
            aspect: UnitAspect::Dict(aspect.clone()),
            multi: multi(&aspect),
            rows,
            history: history.len(),
            private_history,
        });
    }
    // 自由記述の属性の `world` の単位は、置き換えが無いので単位ごとに値の行 (今の値が消えた行と履歴は作らない)。
    let mut free: Vec<((String, String), Vec<&DerivedUnit>)> = free.into_iter().collect();
    free.sort_by(|a, b| ((a.0.0 != SELF), &a.0.0, &a.0.1).cmp(&((b.0.0 != SELF), &b.0.0, &b.0.1)));
    for ((entity, aspect), mut members) in free {
        members.sort_by_key(|u| (open_rank(u, pinned_first), u.id));
        out.push(UnitGroup {
            layer: ApiLayer::World,
            entity: subject(&entity),
            aspect: UnitAspect::Free(aspect),
            multi: false,
            rows: members
                .iter()
                .map(|u| value_row(directives, key, u))
                .collect(),
            history: 0,
            private_history: Vec::new(),
        });
    }
    // 出来事は日付の新しい順 (日付の無いものは後)。
    let newest = |us: &[&DerivedUnit]| {
        us.iter()
            .filter_map(|u| u.body.when.as_ref().and_then(|w| w.from.clone()))
            .max()
    };
    let mut episodes: Vec<((String, String), Vec<&DerivedUnit>)> = episodes.into_iter().collect();
    episodes.sort_by(|a, b| newest(&b.1).cmp(&newest(&a.1)).then_with(|| a.0.cmp(&b.0)));
    for ((entity, aspect), mut members) in episodes {
        members.sort_by(|a, b| {
            let d = |u: &DerivedUnit| u.body.when.as_ref().and_then(|w| w.from.clone());
            d(b).cmp(&d(a)).then_with(|| a.id.cmp(&b.id))
        });
        let free = members.first().is_some_and(|u| u.body.free);
        out.push(UnitGroup {
            layer: ApiLayer::Episode,
            entity: subject(&entity),
            aspect: if free {
                UnitAspect::Free(aspect)
            } else {
                UnitAspect::Dict(aspect)
            },
            multi: false,
            rows: members
                .iter()
                .map(|u| value_row(directives, key, u))
                .collect(),
            history: 0,
            private_history: Vec::new(),
        });
    }
    out
}

/// (entity, 辞書の属性) の置き換えの履歴 (`Superseded` の値。置き換えた時刻の新しい順、04 §7.4)。
#[must_use]
pub fn unit_history(
    units: &[DerivedUnit],
    directives: &DirectiveSet,
    key: &ForgetKey,
    group: &UnitGroupKey,
) -> Vec<UnitHistoryRow> {
    let entity = subject_name(&group.subject);
    let mut items: Vec<&DerivedUnit> = units
        .iter()
        .filter(|u| {
            u.body.layer == UnitLayer::World
                && !u.body.free
                && u.body.entity == entity
                && u.body.aspect == group.attribute
                && u.body.state == Some(UnitState::Superseded)
        })
        .collect();
    items.sort_by(|a, b| {
        b.body
            .state_at
            .cmp(&a.body.state_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    items
        .into_iter()
        .map(|u| UnitHistoryRow {
            key: unit_ref(u),
            value: u.body.value.clone(),
            superseded_at: u.body.state_at.map(Timestamp::from_millis),
            private: private_info(directives, key, u).is_some(),
        })
        .collect()
}

/// 行の単位の集合で、同じ private の指示が効いているほかの単位 (`/private off` の確認で一緒に印が外れる行、04 §7.5)。
#[must_use]
pub fn released_with(
    units: &[DerivedUnit],
    directives: &DirectiveSet,
    key: &ForgetKey,
    released: &BTreeSet<Id>,
) -> Vec<UnitRef> {
    units
        .iter()
        .filter(|u| {
            private_hits(directives, key, u)
                .iter()
                .any(|h| released.contains(&h.0))
        })
        .map(unit_ref)
        .collect()
}
