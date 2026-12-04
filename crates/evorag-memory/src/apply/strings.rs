//! 保存した値の中の文字列を集める (台帳の掃除で、型の決まらない値に忘れた値の写しを残さないため、04 §7.2)。

use std::collections::BTreeMap;
use std::fmt;

use evorag_store::RawValue;
use serde::Deserialize;
use serde::de::{
    self, DeserializeSeed, Deserializer, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor,
};

/// 値の中のすべての文字列 (map の項目の名前・値、並びの要素、CBOR の tag の中身を辿る)。
#[derive(Debug, Default)]
pub(crate) struct AllStrings(pub(crate) Vec<String>);

impl<'de> Deserialize<'de> for AllStrings {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(StringsVisitor)
    }
}

struct StringsVisitor;

impl<'de> Visitor<'de> for StringsVisitor {
    type Value = AllStrings;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any value")
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<AllStrings, E> {
        Ok(AllStrings::default())
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<AllStrings, E> {
        Ok(AllStrings::default())
    }

    fn visit_i128<E: de::Error>(self, _: i128) -> Result<AllStrings, E> {
        Ok(AllStrings::default())
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<AllStrings, E> {
        Ok(AllStrings::default())
    }

    fn visit_u128<E: de::Error>(self, _: u128) -> Result<AllStrings, E> {
        Ok(AllStrings::default())
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<AllStrings, E> {
        Ok(AllStrings::default())
    }

    fn visit_char<E: de::Error>(self, v: char) -> Result<AllStrings, E> {
        Ok(AllStrings(vec![v.to_string()]))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<AllStrings, E> {
        Ok(AllStrings(vec![v.to_owned()]))
    }

    fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<AllStrings, E> {
        // 文字列として読めるバイト列は文字列として見る (値の写しを残さない側)。
        Ok(AllStrings(vec![String::from_utf8_lossy(v).into_owned()]))
    }

    fn visit_none<E: de::Error>(self) -> Result<AllStrings, E> {
        Ok(AllStrings::default())
    }

    fn visit_unit<E: de::Error>(self) -> Result<AllStrings, E> {
        Ok(AllStrings::default())
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<AllStrings, D::Error> {
        AllStrings::deserialize(d)
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(self, d: D) -> Result<AllStrings, D::Error> {
        AllStrings::deserialize(d)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<AllStrings, A::Error> {
        let mut out = Vec::new();
        while let Some(AllStrings(x)) = seq.next_element()? {
            out.extend(x);
        }
        Ok(AllStrings(out))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<AllStrings, A::Error> {
        let mut out = Vec::new();
        while let Some((AllStrings(k), AllStrings(v))) = map.next_entry()? {
            out.extend(k);
            out.extend(v);
        }
        Ok(AllStrings(out))
    }

    /// CBOR の tag (ciborium は tag を enum として渡す) と enum の値: 中身の文字列を集める。
    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<AllStrings, A::Error> {
        let (de::IgnoredAny, variant) = data.variant()?;
        variant.newtype_variant::<AllStrings>()
    }
}

/// 要素 `raw` の文字列。map の要素は、`skip` の項目 (列挙・番号・型として読んだ項目) を除いた項目の名前と値の
/// 文字列。集められなければ `None` (呼び手は、当たったとみなして除く)。
pub(crate) fn element_strings(raw: &RawValue, skip: &[&str]) -> Option<Vec<String>> {
    if let Ok(map) = raw.to::<BTreeMap<String, AllStrings>>() {
        return Some(
            map.into_iter()
                .filter(|(k, _)| !skip.contains(&k.as_str()))
                .flat_map(|(k, v)| std::iter::once(k).chain(v.0))
                .collect(),
        );
    }
    raw.to::<AllStrings>().ok().map(|s| s.0)
}

/// 保存した値 `raw` のすべての文字列 (集められなければ `None`)。
pub(crate) fn all_strings(raw: &RawValue) -> Option<Vec<String>> {
    raw.to::<AllStrings>().ok().map(|s| s.0)
}

/// 台帳の本体の形 (生のまま走査するときに、値でない項目を外すため、04 §7.2 の「掃除できない台帳」)。
#[derive(Debug)]
enum Node {
    /// この版の知らない項目: 名前と中のすべての文字列を集める。ID とハッシュの形の文字列は外す ([`is_id_or_hash`])。
    Unknown,
    /// 値を持ちうる項目 (単位の候補の `e`・`a`・`v`・`old`・`when`、`keys` の要素): 中のすべての文字列を、何も
    /// 外さずに集める。知らない項目だけを集めるとき ([`UnknownLedgerStrings`]) は集めない (型どおりの掃除が見る)。
    Value,
    /// `output` の `invalid` の理由: 何も外さずに集める (型どおりの掃除は理由を符号に替えるだけなので、知らない項目
    /// だけを集めるときも集める)。
    Reason,
    /// 値でない固定の項目 (呼び出しの種類・状態・選び方・番号・ID・ハッシュなど)。集めない。
    Skip,
    /// この版の型が知る map。知る項目は名前を集めずに子の形で辿り、知らない項目は [`Node::Unknown`] として集める。
    Map(&'static [(&'static str, Node)]),
    /// 要素がすべて同じ形の並び。
    List(&'static Node),
    /// 名前を集めずに、値を [`Node::Reason`] として集める map (`output` の `invalid`)。
    Reasons,
}

/// 区切りの文 (`sentences` の要素)。
const SENTENCE: Node = Node::Map(&[
    ("s", Node::Skip),
    ("turn", Node::Skip),
    ("rev", Node::Skip),
    ("start", Node::Skip),
    ("end", Node::Skip),
]);
/// 入力の出典 (`refs` の要素)。
const REF: Node = Node::Map(&[("turn", Node::Skip), ("rev", Node::Skip)]);
/// 訂正の候補の表 (`corr` の要素)。
const CORR: Node = Node::Map(&[
    ("id", Node::Skip),
    ("turn", Node::Skip),
    ("rev", Node::Skip),
    ("pattern", Node::Skip),
    ("new", Node::Skip),
    ("old", Node::Skip),
]);
/// 単位の候補 (`units` の要素)。`e`・`a`・`v`・`old`・`when` は値。
const UNIT: Node = Node::Map(&[
    ("s", Node::Skip),
    ("l", Node::Skip),
    ("m", Node::Skip),
    ("tn", Node::Skip),
    ("e", Node::Value),
    ("a", Node::Value),
    ("v", Node::Value),
    ("old", Node::Value),
    ("when", Node::Value),
]);
/// 訂正の判定 (`corrections` の要素)。
const CORRECTION: Node = Node::Map(&[("id", Node::Skip), ("verdict", Node::Skip)]);
/// 出力 (`output`)。知らない節は、名前と中のすべての文字列を集める。
const OUTPUT: Node = Node::Map(&[
    ("keys", Node::List(&Node::Value)),
    ("units", Node::List(&UNIT)),
    ("corrections", Node::List(&CORRECTION)),
    ("invalid", Node::Reasons),
]);
/// 入力 (`inputs`)。
const INPUTS: Node = Node::Map(&[
    ("prefilter", Node::Skip),
    ("splitter", Node::Skip),
    ("correction", Node::Skip),
    ("forgets_seen", Node::Skip),
    ("input_hash", Node::Skip),
    ("role_fallback", Node::Skip),
    ("role_model_key", Node::Skip),
    ("through", Node::Skip),
    ("corr", Node::List(&CORR)),
    ("refs", Node::List(&REF)),
]);
/// 台帳の本体。
const LEDGER: Node = Node::Map(&[
    ("call", Node::Skip),
    ("segment", Node::Skip),
    ("schema", Node::Skip),
    ("variant", Node::Skip),
    ("model_key", Node::Skip),
    ("build_info", Node::Skip),
    ("status", Node::Skip),
    ("attempts", Node::Skip),
    ("tokens", Node::Skip),
    ("scrubbed", Node::Skip),
    ("failed_parts", Node::Skip),
    ("sentences", Node::List(&SENTENCE)),
    ("inputs", INPUTS),
    ("output", OUTPUT),
]);

/// 台帳の本体の、値でありうる文字列 (生のまま走査する、04 §7.2 の「掃除できない台帳」の細目の (2))。
///
/// この版の型が知る項目の名前と、値でない固定の項目 (`call`・`status`・`variant`・`model_key`・`build_info`・
/// `schema`・番号・ID・ハッシュなど) の値は集めない。値を持ちうる項目は、何も外さずに集める (数字だけのカード番号
/// なども値として残す)。知らない項目は名前と中のすべての文字列を集め、そのうち ID とハッシュの形の文字列
/// ([`is_id_or_hash`]) を外す (部分文字列の鍵が短い値に偶然当たるため)。
#[derive(Debug, Default)]
pub(crate) struct LedgerStrings(pub(crate) Vec<String>);

impl<'de> Deserialize<'de> for LedgerStrings {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let AllStrings(all) = NodeSeed {
            node: &LEDGER,
            unknown_only: false,
        }
        .deserialize(d)?;
        Ok(Self(all))
    }
}

/// 台帳の本体の、この版の型が知らない部分 (知らない項目・知らない節) と `invalid` の理由の文字列 (除外は
/// [`LedgerStrings`] と同じ)。`v` がこの版より新しい台帳の試しの掃除で、型どおりの掃除が見ない部分を当てる
/// (04 §7.2 の「掃除できない台帳」の細目の (1) の (b))。
#[derive(Debug, Default)]
pub(crate) struct UnknownLedgerStrings(pub(crate) Vec<String>);

impl<'de> Deserialize<'de> for UnknownLedgerStrings {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let AllStrings(all) = NodeSeed {
            node: &LEDGER,
            unknown_only: true,
        }
        .deserialize(d)?;
        Ok(Self(all))
    }
}

/// 知らない項目の中で外す、ID とハッシュの形の文字列: UUID の形と、32 文字以上の 16 進で a〜f を 1 つ以上含む
/// もの。数字だけの文字列 (カード番号・口座番号の形) は外さない (値でありうるため)。
fn is_id_or_hash(s: &str) -> bool {
    let t = s.trim();
    let uuid = t.len() == 36
        && t.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        });
    let hash = t.len() >= 32
        && t.chars().all(|c| c.is_ascii_hexdigit())
        && t.chars().any(|c| c.is_ascii_alphabetic());
    uuid || hash
}

/// 知らない項目の文字列から、ID とハッシュの形の文字列を外す。
fn unknown(AllStrings(all): AllStrings) -> AllStrings {
    AllStrings(all.into_iter().filter(|s| !is_id_or_hash(s)).collect())
}

/// 形 ([`Node`]) に沿って値を辿る。`unknown_only` なら、値を持ちうる項目 ([`Node::Value`]) を集めない。
#[derive(Clone, Copy)]
struct NodeSeed {
    node: &'static Node,
    unknown_only: bool,
}

impl NodeSeed {
    fn at(self, node: &'static Node) -> Self {
        Self { node, ..self }
    }
}

impl<'de> DeserializeSeed<'de> for NodeSeed {
    type Value = AllStrings;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<AllStrings, D::Error> {
        match self.node {
            Node::Skip => {
                de::IgnoredAny::deserialize(d)?;
                Ok(AllStrings::default())
            }
            Node::Value if self.unknown_only => {
                de::IgnoredAny::deserialize(d)?;
                Ok(AllStrings::default())
            }
            Node::Value | Node::Reason => AllStrings::deserialize(d),
            Node::Unknown => AllStrings::deserialize(d).map(unknown),
            _ => d.deserialize_any(NodeVisitor(self)),
        }
    }
}

/// 形の決まった map・並び (`Map`・`List`・`Reasons`) を辿る。形が合わない値は、知らない項目として集める。
struct NodeVisitor(NodeSeed);

impl NodeVisitor {
    fn scalar<E: de::Error>(s: Result<AllStrings, E>) -> Result<AllStrings, E> {
        s.map(unknown)
    }
}

impl<'de> Visitor<'de> for NodeVisitor {
    type Value = AllStrings;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any value")
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<AllStrings, E> {
        Self::scalar(StringsVisitor.visit_bool(v))
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<AllStrings, E> {
        Self::scalar(StringsVisitor.visit_i64(v))
    }

    fn visit_i128<E: de::Error>(self, v: i128) -> Result<AllStrings, E> {
        Self::scalar(StringsVisitor.visit_i128(v))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<AllStrings, E> {
        Self::scalar(StringsVisitor.visit_u64(v))
    }

    fn visit_u128<E: de::Error>(self, v: u128) -> Result<AllStrings, E> {
        Self::scalar(StringsVisitor.visit_u128(v))
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<AllStrings, E> {
        Self::scalar(StringsVisitor.visit_f64(v))
    }

    fn visit_char<E: de::Error>(self, v: char) -> Result<AllStrings, E> {
        Self::scalar(StringsVisitor.visit_char(v))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<AllStrings, E> {
        Self::scalar(StringsVisitor.visit_str(v))
    }

    fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<AllStrings, E> {
        Self::scalar(StringsVisitor.visit_bytes(v))
    }

    fn visit_none<E: de::Error>(self) -> Result<AllStrings, E> {
        Ok(AllStrings::default())
    }

    fn visit_unit<E: de::Error>(self) -> Result<AllStrings, E> {
        Ok(AllStrings::default())
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<AllStrings, D::Error> {
        self.0.deserialize(d)
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(self, d: D) -> Result<AllStrings, D::Error> {
        self.0.deserialize(d)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<AllStrings, A::Error> {
        let mut out = Vec::new();
        if let Node::List(item) = self.0.node {
            while let Some(AllStrings(x)) = seq.next_element_seed(self.0.at(item))? {
                out.extend(x);
            }
        } else {
            while let Some(AllStrings(x)) = seq.next_element_seed(self.0.at(&Node::Unknown))? {
                out.extend(x);
            }
        }
        Ok(AllStrings(out))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<AllStrings, A::Error> {
        let mut out = Vec::new();
        while let Some(AllStrings(k)) = map.next_key()? {
            let known = match (self.0.node, k.as_slice()) {
                (Node::Map(fields), [name]) => fields
                    .iter()
                    .find(|(f, _)| *f == name.as_str())
                    .map(|(_, n)| n),
                (Node::Reasons, _) => Some(&Node::Reason),
                _ => None,
            };
            if let Some(node) = known {
                let AllStrings(v) = map.next_value_seed(self.0.at(node))?;
                out.extend(v);
            } else {
                let AllStrings(v) = map.next_value_seed(self.0.at(&Node::Unknown))?;
                out.extend(unknown(AllStrings(k)).0);
                out.extend(v);
            }
        }
        Ok(AllStrings(out))
    }

    /// CBOR の tag (ciborium は tag を enum として渡す): 中身を同じ形で辿る。
    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<AllStrings, A::Error> {
        let (de::IgnoredAny, variant) = data.variant()?;
        variant.newtype_variant_seed(self.0)
    }
}
