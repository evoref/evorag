//! 単位の鍵 (04 §5.5) の純粋な関数 (08 §2.6 の M5.3 の「単位の鍵」)。
//!
//! 単位の鍵は、単位から作る短い語句の検索の鍵 (v0.3〜v0.4 の事実から作った検索の鍵の後継)。文脈には入れず、索引で
//! 当たったら、単位の根拠のターンの往復をリランクして原文を添える (05 §3.2・§3.4)。
//!
//! - [`unit_key`]・[`unit_keys`]: 単位から鍵を作る。範囲は辞書の属性の `world` の `Live`・`Superseded` で、private で
//!   ないものだけ (04 §5.5 の「単位の鍵の範囲」)。自由記述の属性・出来事 (`episode`)・`Contested`・辞書に無い属性の
//!   単位からは作らない。
//! - 鍵の本文は「属性 値」(属性の名前と値を半角の空白でつなぐ。値は改行と表の区切りを除いたもの)。主語は入れない
//!   (旧エンジンの `table::fact_key` を写した。読み出しを v0.4 から変えないため)。
//! - 鍵が指すのは、単位の根拠 (`anchors`。種類を問わない) のターン (新しい順、重複なし)。
//!
//! 関門 6 は当てない (鍵は文脈に入れない。単位の値は導出のときに関門を通っている)。I/O・時計・乱数を持たない。
//!
//! **依存の規則**: このモジュールは、旧エンジンのモジュールに依存しない (旧エンジンは v0.5 の判定の前に外す、08 §2.6)。
//! 旧エンジンの型 (`FactKey`) と取り違えないように、クレートの最上位に型を出さず、`unit_keys::…` で呼ぶ。

use evorag_types::Id;

use crate::b3::Dictionary;
use crate::profile::cell;
use crate::unit::{UnitBody, UnitLayer, UnitState};

/// 単位の鍵の作り方の版。範囲・本文の形・指すターンを変えたら上げる (索引に入れた鍵の指紋に入れる)。
pub const UNIT_KEYS_VERSION: u32 = 1;

/// 単位の鍵 1 つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitKey {
    /// 単位の ID (索引の項目の ID と、鍵の埋め込みの記録の指す先、04 §5.5)。
    pub unit: Id,
    /// 「属性 値」の短い文。
    pub text: String,
    /// 鍵が指す根拠のターン (新しい順、重複なし)。
    pub turns: Vec<Id>,
}

/// 単位 `body` (ID `id`) の鍵。範囲の外の単位と、改行と表の区切りを除くと値が空になる単位は `None`。
#[must_use]
pub fn unit_key(id: Id, body: &UnitBody, dictionary: &Dictionary) -> Option<UnitKey> {
    if body.free
        || body.layer != UnitLayer::World
        || !matches!(body.state, Some(UnitState::Live | UnitState::Superseded))
        || body.private
    {
        return None;
    }
    // 辞書に無い属性 (新しい版の辞書が作った単位) は使わない (04 §5.1 の「知らない値」)。
    let attribute = dictionary.get(&body.aspect)?;
    if attribute.layer() != UnitLayer::World {
        return None;
    }
    let value = cell(&body.value);
    if value.is_empty() {
        return None;
    }
    let mut turns: Vec<Id> = body.anchors.iter().map(|a| a.turn).collect();
    turns.sort_unstable_by(|a, b| b.cmp(a));
    turns.dedup();
    Some(UnitKey {
        unit: id,
        text: format!("{} {value}", body.aspect),
        turns,
    })
}

/// 単位 `units` の鍵 (単位の ID の順。渡す順に依らない)。
#[must_use]
pub fn unit_keys<'a>(
    units: impl IntoIterator<Item = (Id, &'a UnitBody)>,
    dictionary: &Dictionary,
) -> Vec<UnitKey> {
    let mut out: Vec<UnitKey> = units
        .into_iter()
        .filter_map(|(id, body)| unit_key(id, body, dictionary))
        .collect();
    out.sort_by_key(|k| k.unit);
    out.dedup_by_key(|k| k.unit);
    out
}

#[cfg(test)]
mod tests;
