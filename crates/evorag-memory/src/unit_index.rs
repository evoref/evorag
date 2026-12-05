//! 単位の索引 (05 §2.5、v0.6) の純粋な関数。
//!
//! 単位の索引は、単位を想起の候補の由来にする索引 (単位の鍵とは別の `index/memory/unit/`)。単位の鍵 (辞書の属性の
//! `world` の `Live`・`Superseded` だけ) で引けない、自由記述の属性と出来事 (`episode`) の単位も引けるようにする。
//!
//! - [`entry_text`]: 単位 1 つの項目の本文。`world` (状態を問わない) と `episode` の単位のうち、private でないものだけ。
//!   本文は「entity (`self` のときは書かない)・自由記述の属性 (辞書の属性のときは書かない)・値」を半角の空白で
//!   つないだもの (それぞれ、改行と表の区切りを空白にして両端の空白を除く。プロファイルと同じ、04 §5.4)。
//! - [`anchor_turns`]: 当たった単位が指すターン (根拠のターンを新しい順に重複を除いて並べたもの。数は呼び手が絞る)。
//! - [`date_heading`]: 単位の根拠の文を中心にした窓の見出しの日付と印 (05 §3.8 の 7)。
//! - [`query_entity`]・[`query_date_range`]: 問いの分析の足し (05 §3.1 の 6)。
//!
//! I/O・時計・乱数を持たない。

use evorag_types::Id;

use crate::derive::dates::{self, Spoken};
use crate::profile::cell;
use crate::unit::{UnitBody, UnitLayer, UnitState, UnitTense, UnitWhen, WhenBasis};
use crate::value_key::normalize_v1;

/// 単位の索引の作り方の版 (05 §2.5 の「版」)。入れる単位・本文の形・正規化を変えたら上げる。
pub const UNIT_INDEX_VERSION: u32 = 1;

/// 当たった単位 1 つが指すターンの数の上限 (05 §3.2)。
pub const ANCHOR_TURNS: usize = 3;

const SELF: &str = "self";

/// 単位 `body` の索引の項目の本文。索引に入れない単位 (private・本文が空) は `None`。
#[must_use]
pub fn entry_text(body: &UnitBody) -> Option<String> {
    if body.private || !matches!(body.layer, UnitLayer::World | UnitLayer::Episode) {
        return None;
    }
    let mut parts: Vec<String> = Vec::with_capacity(3);
    if body.entity != SELF {
        parts.push(cell(&body.entity));
    }
    if body.free {
        parts.push(cell(&body.aspect));
    }
    parts.push(cell(&body.value));
    let text = parts
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!text.is_empty()).then_some(text)
}

/// 単位 `body` の根拠のターン (新しい順、重複なし)。
#[must_use]
pub fn anchor_turns(body: &UnitBody) -> Vec<Id> {
    let mut turns: Vec<Id> = body.anchors.iter().map(|a| a.turn).collect();
    turns.sort_unstable_by(|a, b| b.cmp(a));
    turns.dedup();
    turns
}

/// 窓の見出しに付ける日付と印 (05 §3.8 の 7)。`when` は根拠の日付 (無ければ単位の日付を渡す)、`until` は `Superseded`
/// のときの置き換わった日 (`state_at` を発話の暦で日付にしたもの)。付けるものが無ければ `None`。返す組の 2 つ目は、
/// 日付を付けたか (観測値の `when`)。
#[must_use]
pub fn date_heading(
    body: &UnitBody,
    when: Option<&UnitWhen>,
    until: Option<&str>,
    ja: bool,
) -> Option<(String, bool)> {
    let date = when
        .filter(|w| matches!(w.basis, WhenBasis::Stated | WhenBasis::Relative))
        .and_then(|w| {
            let from = w.from.as_deref().or(w.to.as_deref())?;
            let to = w.to.as_deref().unwrap_or(from);
            Some(if from == to {
                from.to_owned()
            } else {
                format!("{from}〜{to}")
            })
        });
    let mut notes: Vec<String> = Vec::new();
    match body.state {
        Some(UnitState::Superseded) => {
            if let Some(u) = until {
                notes.push(if ja {
                    format!("({u}まで)")
                } else {
                    format!("(until {u})")
                });
            }
        }
        Some(UnitState::Contested) => notes.push(
            if ja {
                "(食い違う値あり)"
            } else {
                "(conflicting value)"
            }
            .to_owned(),
        ),
        _ => {}
    }
    if body.tense == UnitTense::Planned {
        notes.push(if ja { "(予定)" } else { "(planned)" }.to_owned());
    }
    if date.is_none() && notes.is_empty() {
        return None;
    }
    let mut out = String::new();
    if let Some(d) = &date {
        out.push_str(if ja { "日付: " } else { "date: " });
        out.push_str(d);
    }
    for n in notes {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&n);
    }
    Some((out, date.is_some()))
}

/// 問いの entity が決まったか (05 §3.1 の 6)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryEntity {
    /// 問いの本文に単位の entity の名前がある (長い順に 3 つまで)。
    Named(Vec<String>),
    /// 名前の entity は無く、主語を明示する語 (`subject_self`) がある。
    User,
}

/// 問いに当てる entity の数の上限 (05 §3.1 の 6)。
const QUERY_ENTITIES: usize = 3;

/// 単位 `body` の entity を、問いの entity の集合 ([`query_entity`]) に入れるなら、その正規化 v1 の呼び名: private
/// でなく、`self` でなく、2 文字以上。
#[must_use]
pub fn query_entity_of(body: &UnitBody) -> Option<String> {
    if body.private || body.entity == SELF {
        return None;
    }
    let e = normalize_v1(&body.entity);
    (e != SELF && e.chars().count() >= 2).then_some(e)
}

/// 問い `query` の entity が決まるか (05 §3.1 の 6、決定論)。`entities` は private でない単位の entity (正規化 v1 の
/// 呼び名。[`query_entity_of`] で集めたもの)。
#[must_use]
pub fn query_entity(
    query: &str,
    entities: &std::collections::BTreeSet<String>,
) -> Option<QueryEntity> {
    let q = normalize_v1(query);
    let mut named: Vec<&String> = entities
        .iter()
        .filter(|e| e.as_str() != SELF && e.chars().count() >= 2 && q.contains(e.as_str()))
        .collect();
    if !named.is_empty() {
        named.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()).then(a.cmp(b)));
        named.truncate(QUERY_ENTITIES);
        return Some(QueryEntity::Named(named.into_iter().cloned().collect()));
    }
    crate::lexical::signals(query, SELF)
        .explicit_subject
        .then_some(QueryEntity::User)
}

/// 問い `query` の日付・時期の表現を、発話の時点 `spoken` で `{from, to}` に解く (05 §3.1 の 6。単位の日付と同じ規則、
/// 04 §5.1)。解けなければ (表現が無い・相対の表現でずれの記録が無い) `None`。
#[must_use]
pub fn query_date_range(query: &str, spoken: Spoken) -> Option<(String, String)> {
    let w = dates::resolve(dates::date_rules(), query, spoken)?;
    if !matches!(w.basis, WhenBasis::Stated | WhenBasis::Relative) {
        return None;
    }
    let from = w.from?;
    let to = w.to.unwrap_or_else(|| from.clone());
    Some((from, to))
}

#[cfg(test)]
mod tests;
