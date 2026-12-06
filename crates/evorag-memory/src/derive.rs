//! 導出 (B4) の純粋な関数 (04 §5.3、§5.1・§5.6・§6・§7.4・§7.5。08 §2.6 の M5.3 の「導出と指紋」)。
//!
//! 使う台帳 (区切りごとに 1 つ、`ledger_select::select_ledger`) の候補に関門 (B3) を当て、通った候補・検証済みの
//! 訂正・採る・戻す・`end` を入力の順に 1 本の列にして先頭から畳み、単位を丸ごと作る (**全件の導出を定義に
//! する**。増分の導出は持たない)。I/O・LLM・時計・乱数を持たず、同じ入力から同じ結果を返す。台帳と指示を読む順に
//! 依らない (09 §3.5.1 の導出の決定性)。
//!
//! - [`derive()`]: 導出の本体。関門 1〜7 の結果は、呼び手が持つ [`GateCache`] に覚える (鍵は
//!   [`b3::CacheKey`](crate::b3::CacheKey)。鍵が同じなら結果は同じ)。関門 8 と private は、指示の集合の引き当てで
//!   毎回当てる。
//! - [`fingerprint()`]: 導出の指紋 (04 §5.3)。[`Components::stamp`] は起動時の軽い検査の成分。
//! - [`unit_id`]: 単位の ID (中身から作る、04 §5.1)。
//! - [`import_ends`]: `import-v04` の表 (`import.v04_ended`) で足す `end` (04 §7.4、03 §12.4)。呼び手は返った `end`
//!   を書いて導き直し、無くなるまで繰り返す。
//! - [`dates`]: 日付の表現を解く (04 §5.1 の「日付」)。
//!
//! 畳みの規則は、旧エンジンの `fold.rs` の純粋な規則を写した (写した元は `fold` の各関数の注)。v0.5 で変えた主な
//! ところ: 同じ中身の単位は 1 件 (ID が中身から決まる) なので、置き換えられた値を後で言い直すと同じ単位が状態を
//! 変えて今の値に戻る / 自由記述の属性 (置き換えない) と出来事 (日付ごとに 1 件) を足した / 今の値が無いときの同じ
//! 値の `Contested` は言い直しで `Live` になる (`end` の後) / 長い一度の入力の候補は置き換えの条件を満たさない /
//! 訂正は単位を作らず、同じ位置の新しい値の候補の置き換えの条件になる / `end` を畳みの列に混ぜる / 忘れる・private
//! は `apply` の指示の当て方の述語で当てる。細目は 04 §5.3 の「導出の細目」。
//!
//! **依存の規則**: このモジュールは、旧エンジンのモジュール (`facts`・`fold`・`correction`・`note`・`extract`・
//! `table`・`forget`・`mask`・`view`・`gates`) に依存しない (旧エンジンは v0.5 の判定の前に外す、08 §2.6)。
//!
//! 旧エンジンの型と取り違えないように、クレートの最上位に型を出さず、`derive::…` で呼ぶ。

mod correct;
pub mod dates;
mod fingerprint;
mod fold;
mod import;

#[cfg(test)]
mod cases;
#[cfg(test)]
mod consolidation_cases;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::ops::Range;

use evorag_types::Id;

pub use correct::CorrectionReason;
pub use fingerprint::{
    Components, DERIVE_VERSION, DirectiveStamp, Fingerprint, LedgerDigest, Stamp, Versions,
    fingerprint, unit_id,
};
pub use import::{NewEnd, import_ends, unmatched_imported_privates};

use crate::apply::{DirectiveSet, PrivateHit, UnitProbe};
use crate::b3::{self, Aspect, CacheKey, Env, Evidence, Note, Outcome, Passed, Reason, Utterance};
use crate::learnmap::LearnedMaps;
use crate::ledger_select::Selected;
use crate::prefilter::Prefiltered;
use crate::rules::Cardinality;
use crate::unit::{Anchor, AnchorKind, UnitBody, UnitLayer, UnitState, UnitWhen};
use crate::value_key::{NORM_V1, name_key};
use dates::{DateRules, Spoken};

/// ターンの話し手。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Speaker {
    /// 利用者の発話 (単位の根拠になる)。
    User,
    /// 応答 (根拠にならない。訂正の関門 4 の「直前の応答」に使う)。
    Assistant,
}

/// 導出に渡すターン 1 つ (今の本文と観測値)。
#[derive(Debug, Clone, Copy)]
pub struct TurnInput<'a> {
    /// セッション (訂正の関門 4 の「同じセッション」)。
    pub session: Id,
    /// 同じセッションの 1 つ前のターン (発話か応答。セッションの最初のターンは `None`)。訂正の関門 4 は、この鎖を
    /// たどって候補の発話より前のターンを集め、鎖の途中のターンが入力に無ければ関門 4 を落とす側に倒す。
    pub prev: Option<Id>,
    pub speaker: Speaker,
    /// 今の改訂の番号。
    pub rev: u32,
    /// 今の保存した本文。
    pub text: &'a str,
    /// 発話のときの UTC からのずれ (分、05 §3.6 の `tz_offset`。記録の無いターンは `None`)。
    pub tz_offset: Option<i32>,
    /// 長い一度の入力の範囲 (保存した本文の位置、04 §5.2 の前のふるい)。値の位置がこの範囲に掛かる候補は、単値の
    /// 辞書の属性の置き換えの条件を満たさない (§5.3)。
    pub long_inputs: &'a [Range<usize>],
}

/// 導出の入力 (04 §5.3 の「全件の導出を定義にする」)。
#[derive(Debug, Clone, Copy)]
pub struct Inputs<'a> {
    /// 区切りごとに使う台帳 (`ledger_select::select_ledger` の結果。順は問わない)。
    pub ledgers: &'a [Selected<'a>],
    /// ターン (ID → 今の本文)。台帳の根拠のターンのセッションの、すべてのターン (応答を含む) を渡す (訂正の関門 4 は
    /// 同じセッションの前のターンを見るので、欠けると関門 4 の結果が呼び手の渡す範囲に依る。欠けていれば
    /// `context_missing` と数えて、その訂正を当てない)。
    pub turns: &'a BTreeMap<Id, TurnInput<'a>>,
    /// 指示の集合 (忘れる・private・採る・戻す・`end`)。
    pub directives: &'a DirectiveSet,
    /// 関門の環境 (辞書・規則・鍵)。
    pub env: Env<'a>,
    /// 日付の規則。
    pub dates: &'a DateRules,
    /// 採った対応付け (学習の段 3 の辞書の写しと entity の別名・利用者の「まとめる」、v0.6)。無ければ
    /// [`LearnedMaps::none`]。忘れるの `vks` に出典が当たるものは使わない (13 §12)。
    pub maps: &'a LearnedMaps,
}

/// 関門 1〜7 の結果の覚え (04 §5.3)。作り直せる派生の値で、呼び手がプロセスの中で持つ (ディスクには置かない)。
/// [`derive()`] は、その回に使った鍵だけを残す (覚えが増え続けないため)。
#[derive(Debug, Clone, Default)]
pub struct GateCache {
    map: HashMap<CacheKey, Outcome>,
}

impl GateCache {
    /// 空の覚え。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 覚えている結果の数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// 何も覚えていないか。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// 忘れる (規則や鍵を替えたとき。鍵に版と鍵の由来が入るので、替えなくても誤らない)。
    pub fn clear(&mut self) {
        self.map.clear();
    }
}

/// 畳みで数える理由 (状態の行の知らせと `doctor` の材料、04 §5.3 の「数えた理由」「知らせ」)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FoldNote {
    /// 新しい単位を作った。
    Added,
    /// 既にある単位に根拠を足した。
    Merged,
    /// 今の値を置き換えた・終えた・今の値にした。
    Replaced,
    /// 矛盾 (`Contested`) として記録した。
    Contested,
    /// 当て済みの候補 (同じ根拠をすでに持つ)。
    Already,
    /// 否定の候補で、今の値を変えなかった。
    NegationDropped,
    /// `end` で今の値を終えた。
    Ended,
    /// 採る・戻すで今の値にした。
    Adopted,
    /// 採る・戻すの当たる単位が無かった。
    AdoptMissed,
    /// 採る・戻すの値が忘れた値だった。
    AdoptForgotten,
}

impl FoldNote {
    /// 数えるときの名前。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Merged => "merged",
            Self::Replaced => "replaced",
            Self::Contested => "contested",
            Self::Already => "already",
            Self::NegationDropped => "negation_dropped",
            Self::Ended => "ended",
            Self::Adopted => "adopted",
            Self::AdoptMissed => "adopt_missed",
            Self::AdoptForgotten => "adopt_forgotten",
        }
    }
}

impl fmt::Display for FoldNote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 導出で数えた件数 (値は持たない、04 §5.3 の「数えた理由」)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counts {
    /// 関門で捨てた候補 (理由ごと。関門 8 を含む。訂正を待つ候補 (04 §5.2 の関門 3a・3b) は、単位にならなかった
    /// ときに畳みの中で最初に外れた理由で数える)。
    pub gates: BTreeMap<Reason, usize>,
    /// 関門を通ったが別に数える候補 (関門 1〜7 を通ったもの。訂正を待つ候補は単位になったときだけ)。
    pub notes: BTreeMap<Note, usize>,
    /// 訂正の関門と効き方。
    pub corrections: BTreeMap<CorrectionReason, usize>,
    /// 畳み。
    pub fold: BTreeMap<FoldNote, usize>,
    /// 読むときの型が合わずに捨てた台帳の要素 (`units`・`corrections` の節)。
    pub mismatched: usize,
}

impl Counts {
    /// 関門の理由の数。
    #[must_use]
    pub fn gate(&self, r: Reason) -> usize {
        self.gates.get(&r).copied().unwrap_or(0)
    }

    /// 別に数える理由の数。
    #[must_use]
    pub fn note(&self, n: Note) -> usize {
        self.notes.get(&n).copied().unwrap_or(0)
    }

    /// 畳みの数。
    #[must_use]
    pub fn folded(&self, n: FoldNote) -> usize {
        self.fold.get(&n).copied().unwrap_or(0)
    }

    /// 訂正の数。
    #[must_use]
    pub fn correction(&self, r: CorrectionReason) -> usize {
        self.corrections.get(&r).copied().unwrap_or(0)
    }
}

/// 関門 1〜7 の結果の覚えの当たり。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// 覚えから採った候補の数。
    pub hits: usize,
    /// 関門を当てた候補の数。
    pub misses: usize,
}

/// 導出した単位 1 つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivedUnit {
    /// 中身から作った ID (04 §5.1)。
    pub id: Id,
    pub body: UnitBody,
    /// private の印を付けた指示 (ID の最も小さいもの) と理由 (`/memory` の private の理由の表示、04 §7.5)。
    pub private_by: Option<(Id, PrivateHit)>,
}

/// 採る・戻すの指示が、畳みで今の値にした単位 1 つ (04 §7.4 の「`end` を足すとき」: 今の結果では当たり、導き直すと
/// 当たらなくなる採る・戻すの指示の ID を、終える位置に含める)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Adopted {
    /// 採る・戻すの指示の ID。
    pub directive: Id,
    /// 今の値にした単位の ID。
    pub unit: Id,
}

/// 根拠の位置 (ターン, 値の始まり, 値の終わり)。
pub type Spot = (Id, u32, u32);

/// 指示 (忘れる・private・`end`・`pin`) ごとの、当たった単位 (と忘れるで捨てた候補) の根拠の位置 (13 §6.5 の「指示が
/// 当たる単位の集合が縮まないことの確かめ」。単位の ID は対応付けで変わるので、根拠で比べる)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reach {
    pub by: BTreeMap<Id, BTreeSet<Spot>>,
}

impl Reach {
    fn add(&mut self, directive: Id, spot: Spot) {
        self.by.entry(directive).or_default().insert(spot);
    }

    /// `before` のどの指示についても、当たる根拠の位置が減っていないか (縮まない)。縮んだ指示の ID を返す
    /// (縮まなければ空)。
    #[must_use]
    pub fn shrunk_from(&self, before: &Reach) -> Vec<Id> {
        before
            .by
            .iter()
            .filter(|(d, spots)| {
                self.by
                    .get(d)
                    .is_none_or(|now| !spots.iter().all(|s| now.contains(s)))
            })
            .map(|(d, _)| *d)
            .collect()
    }
}

/// 導出の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Derived {
    /// 単位 (ID の順)。
    pub units: Vec<DerivedUnit>,
    pub counts: Counts,
    pub cache: CacheStats,
    /// 採る・戻すの指示が当たった単位 (指示の ID の順)。メモリの上の結果だけに持ち、単位の本体と導出の指紋には
    /// 入れない (記録の形を変えない)。
    pub adopted: Vec<Adopted>,
    /// 指示ごとの当たった根拠の位置 (13 §6.5)。メモリの上の結果だけに持つ。
    pub reach: Reach,
    /// 採った entity の別名で写した呼び名: 写した先の呼び名 → 写す前の呼び名 (候補の entity の書き方)。指示の
    /// `aliases` を埋めるのに使う (13 §6.5 の作りの細目 (M6.8)、04 §7.5)。メモリの上の結果だけに持つ。
    pub renamed: BTreeMap<String, BTreeSet<String>>,
}

impl Derived {
    /// ID で引く。
    #[must_use]
    pub fn get(&self, id: Id) -> Option<&DerivedUnit> {
        self.units
            .binary_search_by_key(&id, |u| u.id)
            .ok()
            .map(|i| &self.units[i])
    }
}

/// 単位の組 (層, entity, 属性, 辞書か自由記述かの別)。畳みの中の単位の集合は、この組で引く (04 §5.3)。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct GroupKey {
    pub layer: UnitLayer,
    pub entity: String,
    pub aspect: String,
    pub free: bool,
}

/// 畳みに渡す候補 1 つ (関門 1〜8 を通ったもの)。
#[derive(Debug, Clone)]
struct Cand {
    pub passed: Passed,
    /// 値の位置が長い一度の入力の範囲に掛かる。
    pub long: bool,
    /// 根拠の候補の `when` を解いたもの (出来事で表現が無いか読めなければ発話の日)。
    pub when: Option<UnitWhen>,
    /// 単位の ID。
    pub id: Id,
    /// 出来事の単位の ID の日付 (entity を写して ID を作り直すときに使う)。
    pub date: Option<String>,
    pub group: GroupKey,
    /// 辞書の属性の `world` なら、単値か多値か。
    pub card: Option<Cardinality>,
    /// 辞書の属性に写す前の自由記述の属性の鍵。
    pub was_free: Option<String>,
    /// 入力の順の鍵 (04 §5.3)。
    pub order: fold::Order,
    /// 検証済みの訂正の許しを使うときだけ単位にする候補 (04 §5.2 の関門 3a の「訂正の新しい値」と関門 3b の「訂正の
    /// 型の叙法」) の、最初に外れた関門の理由 (単位にならなければ、その理由で数える)。
    pub awaiting: Option<Reason>,
}

impl Cand {
    fn anchor(&self, kind: AnchorKind) -> fold::FoldAnchor {
        let p = &self.passed;
        fold::FoldAnchor {
            anchor: Anchor {
                turn: p.turn,
                rev: p.rev,
                start: p.value.range.start,
                end: p.value.range.end,
                s_start: p.sentence.start,
                s_end: p.sentence.end,
                kind,
                when: self.when.clone(),
            },
            long: self.long,
        }
    }

    /// 根拠 `a` が、この候補と同じ (ターン, 改訂の番号, 値の範囲) か (04 §5.3 の「済んだ候補」)。
    fn same_place(&self, a: &Anchor) -> bool {
        let p = &self.passed;
        a.turn == p.turn
            && a.rev == p.rev
            && a.start == p.value.range.start
            && a.end == p.value.range.end
    }
}

fn overlaps(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start < b.end && b.start < a.end
}

fn to_usize(p: u32) -> usize {
    usize::try_from(p).unwrap_or(usize::MAX)
}

/// 関門を通った候補を、畳みの候補にする (日付・単位の ID・組)。
fn cand_of(inputs: &Inputs<'_>, passed: Passed) -> Cand {
    let turn = inputs.turns.get(&passed.turn);
    let spoken = Spoken {
        at: passed.turn.timestamp(),
        offset_minutes: turn.and_then(|t| t.tz_offset),
    };
    let value_range = to_usize(passed.value.range.start)..to_usize(passed.value.range.end);
    let long = turn.is_some_and(|t| t.long_inputs.iter().any(|r| overlaps(r, &value_range)));
    let mut when = passed
        .when
        .as_ref()
        .and_then(|w| dates::resolve(inputs.dates, &w.text, spoken));
    let episode = passed.layer == UnitLayer::Episode;
    if episode && when.is_none() {
        when = dates::utterance_day(spoken);
    }
    // 出来事の ID の日付: 解いた日付の始まり、無ければ (ずれの記録の無い相対の表現も) 発話の日 (04 §5.1)。
    let date = episode.then(|| {
        when.as_ref()
            .and_then(|w| w.from.clone())
            .or_else(|| dates::utterance_day(spoken).and_then(|w| w.from))
            .unwrap_or_default()
    });
    let (card, was_free) = match &passed.aspect {
        Aspect::Dict { name, from_free } => (
            (passed.layer == UnitLayer::World)
                .then(|| inputs.env.dictionary.get(name))
                .flatten()
                .map(|d| d.attribute().cardinality),
            from_free.as_ref().map(|f| f.mac.clone()),
        ),
        Aspect::Free(_) => (None, None),
    };
    let group = GroupKey {
        layer: passed.layer,
        entity: passed.entity.clone(),
        aspect: passed.aspect.as_str().to_owned(),
        free: passed.aspect.is_free(),
    };
    let id = unit_id(
        group.layer,
        &group.entity,
        &group.aspect,
        group.free,
        &passed.value.keys.vk.to_hex(),
        date.as_deref(),
    );
    let order = fold::Order::candidate(&passed);
    Cand {
        passed,
        long,
        when,
        id,
        date,
        group,
        card,
        was_free,
        order,
        awaiting: None,
    }
}

/// 訂正の関門 4 で古い値を探す本文のターン: 候補の発話の直前の応答 (同じセッションの、候補の発話より前の最後の
/// 応答) と、同じセッションの候補の発話より前の利用者の発話 (04 §6 の「判定の入力」)。ターンの `prev` の鎖を
/// たどり、本文 (応答は保存した本文、発話は前のふるいの後の本文) を `texts` に 1 回だけ作る。鎖の途中のターンが
/// 入力に無いか、別のセッションなら `None`。
fn correction_context(
    inputs: &Inputs<'_>,
    turn: Id,
    texts: &mut HashMap<Id, fold::ContextText>,
) -> Option<Vec<Id>> {
    let session = inputs.turns.get(&turn)?.session;
    let mut answer: Option<Id> = None;
    let mut out = Vec::new();
    let mut cur = inputs.turns.get(&turn)?.prev;
    while let Some(id) = cur {
        let t = inputs
            .turns
            .get(&id)
            .filter(|t| t.session == session && id < turn)?;
        match t.speaker {
            Speaker::Assistant => {
                if answer.is_none() {
                    answer = Some(id);
                    texts
                        .entry(id)
                        .or_insert_with(|| fold::ContextText::new(t.text.to_owned()));
                }
            }
            Speaker::User => {
                out.push(id);
                texts.entry(id).or_insert_with(|| {
                    fold::ContextText::new(Prefiltered::from_stored(t.text).text().to_owned())
                });
            }
        }
        cur = t.prev;
    }
    out.extend(answer);
    Some(out)
}

/// 全件の導出 (04 §5.3)。
///
/// 流れ: (1) 区切りごとの台帳 (`inputs.ledgers`) の候補に、属性の決め方と関門 1〜7 (覚えを使う) と関門 8 を当てる
/// (関門 3a だけに外れた候補は、手がかりを待つ候補として畳みに渡す)。
/// (2) 訂正の判定に、畳みの前の関門 (§6 の 1〜3・5 と `forgotten`) を当てる (版の不一致の段の台帳の判定は使わない)。
/// (3) 候補・訂正・採る・戻す・`end` を入力の順に畳む。(4) private の印を付け、単位の本体を作って ID の順に並べる。
#[must_use]
pub fn derive(inputs: &Inputs<'_>, cache: &mut GateCache) -> Derived {
    // 採った対応付け (忘れるの `vks` に出典が当たるものを除く、13 §12)。辞書の写しは辞書に足し (関門の結果の覚えの鍵に
    // 要約が入る)、entity の別名は畳みの前に候補の entity を写す (04 §5.10)。
    let maps = inputs.maps.usable(inputs.directives);
    let learned_dictionary;
    let local;
    let inputs = if maps.aspects.is_empty() {
        inputs
    } else {
        learned_dictionary = inputs
            .env
            .dictionary
            .with_learned(&maps.aspect_table(), maps.digest());
        local = Inputs {
            env: Env {
                dictionary: &learned_dictionary,
                ..inputs.env
            },
            ..*inputs
        };
        &local
    };
    let mut reach = Reach::default();
    let mut counts = Counts::default();
    let mut stats = CacheStats::default();
    let mut previous = std::mem::take(&mut cache.map);
    let mut used: HashMap<CacheKey, Outcome> = HashMap::new();
    let mut cands: Vec<Cand> = Vec::new();
    let mut corrections: Vec<correct::Prepared> = Vec::new();
    let mut texts: HashMap<Id, fold::ContextText> = HashMap::new();
    let mut contexts: HashMap<Id, Option<Vec<Id>>> = HashMap::new();
    // 台帳を ID の順に当てる (結果は順に依らないが、数え方と覚えの当たりもそろえる)。
    let mut ledgers: Vec<&Selected<'_>> = inputs.ledgers.iter().collect();
    ledgers.sort_by_key(|s| s.ledger.id);
    for sel in ledgers {
        let body = sel.ledger.body;
        let mut unmatched: Vec<Id> = Vec::new();
        let mut utterances: Vec<Utterance<'_>> = Vec::new();
        let turns: BTreeSet<Id> = body.sentences.iter().map(|s| s.turn).collect();
        for t in turns {
            let Some(turn) = inputs.turns.get(&t).filter(|t| t.speaker == Speaker::User) else {
                continue;
            };
            match Utterance::with_directives(t, turn.rev, turn.text, inputs.directives) {
                Some(u) => utterances.push(u),
                None => unmatched.push(t),
            }
        }
        let evidence = Evidence::new(&body.sentences, utterances).with_unmatched(unmatched);
        let units = body.output.units();
        counts.mismatched += units.mismatched;
        let first = cands.len();
        // 関門 8 で捨てた候補 (訂正の新しい値が忘れた値だったときに `forgotten` と数えるため)。
        let mut dropped: Vec<Cand> = Vec::new();
        for unit in &units.items {
            let key = b3::cache_key(&inputs.env, &evidence, unit);
            let result = if let Some(r) = used.get(&key) {
                stats.hits += 1;
                r.clone()
            } else {
                let r = match previous.remove(&key) {
                    Some(r) => {
                        stats.hits += 1;
                        r
                    }
                    None => {
                        stats.misses += 1;
                        b3::screen_outcome(&inputs.env, &evidence, unit)
                    }
                };
                used.insert(key, r.clone());
                r
            };
            match result {
                Outcome::Dropped(r) => *counts.gates.entry(r).or_default() += 1,
                Outcome::Awaiting(p, reason) => {
                    // 訂正を待つ候補: 忘れた値なら、最初に外れた理由で数えて捨てる (訂正の新しい値の
                    // 照合のために、捨てた候補には入れる)。
                    let forgotten = b3::forgotten(inputs.directives, &p);
                    if let Some(d) = forgotten {
                        reach.add(d, (p.turn, p.value.range.start, p.value.range.end));
                    }
                    let mut c = cand_of(inputs, p);
                    c.awaiting = Some(reason);
                    if forgotten.is_some() {
                        *counts.gates.entry(reason).or_default() += 1;
                        dropped.push(c);
                    } else {
                        cands.push(c);
                    }
                }
                Outcome::Passed(p) => {
                    for n in p.notes() {
                        *counts.notes.entry(n).or_default() += 1;
                    }
                    if let Some(d) = b3::forgotten(inputs.directives, &p) {
                        reach.add(d, (p.turn, p.value.range.start, p.value.range.end));
                        *counts.gates.entry(Reason::Forgotten).or_default() += 1;
                        dropped.push(cand_of(inputs, p));
                    } else {
                        cands.push(cand_of(inputs, p));
                    }
                }
            }
        }
        // 台帳の中の候補を入力の順に並べる (訂正の位置と相手を、台帳の中の候補の順に依らず決めるため)。
        cands[first..].sort_by(|a, b| a.order.cmp(&b.order));
        let verdicts = body.output.corrections();
        counts.mismatched += verdicts.mismatched;
        if !sel.stage.uses_corrections() {
            *counts
                .corrections
                .entry(CorrectionReason::StaleLedger)
                .or_default() += verdicts.items.len();
            continue;
        }
        let ledger_cands: Vec<(usize, &Cand)> = cands.iter().enumerate().skip(first).collect();
        let dropped: Vec<&Cand> = dropped.iter().collect();
        for v in &verdicts.items {
            let Some(corr) = body.inputs.corr.iter().find(|c| c.id == v.id) else {
                *counts
                    .corrections
                    .entry(CorrectionReason::UnknownId)
                    .or_default() += 1;
                continue;
            };
            match correct::prepare(
                inputs,
                corr,
                &body.sentences,
                v.verdict,
                &ledger_cands,
                &dropped,
            ) {
                Ok(Some(mut p)) => {
                    let context = contexts
                        .entry(p.turn)
                        .or_insert_with(|| correction_context(inputs, p.turn, &mut texts));
                    match context {
                        Some(c) => {
                            p.context.clone_from(c);
                            corrections.push(p);
                        }
                        None => {
                            *counts
                                .corrections
                                .entry(CorrectionReason::ContextMissing)
                                .or_default() += 1;
                        }
                    }
                }
                Ok(None) => {
                    *counts
                        .corrections
                        .entry(CorrectionReason::Unanchored)
                        .or_default() += 1;
                }
                Err(r) => *counts.corrections.entry(r).or_default() += 1,
            }
        }
    }
    cache.map = used;

    let names = maps.name_table();
    let renamed = if names.is_empty() {
        BTreeMap::new()
    } else {
        rename_entities(&mut cands, &names, inputs.env.key)
    };

    let (folded, mut adopted, ended) = fold::Folder::new(
        &cands,
        &corrections,
        &texts,
        inputs.directives,
        inputs.env.rules,
        &mut counts,
    )
    .run();
    let mut units: Vec<DerivedUnit> = Vec::with_capacity(folded.len());
    for u in folded {
        let (unit, pin) = finish(inputs.directives, u);
        let said = said_spots(&unit.body);
        for d in unit.private_by.map(|(d, _)| d).into_iter().chain(pin) {
            for s in &said {
                reach.add(d, *s);
            }
        }
        units.push(unit);
    }
    units.sort_by_key(|u| u.id);
    for e in &ended {
        if let Ok(i) = units.binary_search_by_key(&e.unit, |u| u.id) {
            for s in said_spots(&units[i].body) {
                reach.add(e.directive, s);
            }
        }
    }
    adopted.sort_unstable();
    Derived {
        units,
        counts,
        cache: stats,
        adopted,
        reach,
        renamed,
    }
}

/// 単位の、発言の根拠の位置。
fn said_spots(b: &UnitBody) -> Vec<Spot> {
    b.anchors
        .iter()
        .filter(|a| a.kind == AnchorKind::Said)
        .map(|a| (a.turn, a.start, a.end))
        .collect()
}

/// 採った entity の別名 (呼び名の鍵 → まとめた後の呼び名の鍵、`names`) で、候補の entity を写す (04 §5.10)。まとめた
/// 後の呼び名は、その鍵に当たる候補の entity (正規化 v1 の後なので、同じ鍵の候補は同じ書き方) にし、当たる候補が
/// 無ければ写さない。写した候補は組と単位の ID を作り直す。本人 (`self`) は写さない。写した先の呼び名ごとに、写す
/// 前の呼び名を返す。
fn rename_entities(
    cands: &mut [Cand],
    names: &BTreeMap<String, String>,
    key: &crate::value_key::ForgetKey,
) -> BTreeMap<String, BTreeSet<String>> {
    let keys: Vec<Option<String>> = cands
        .iter()
        .map(|c| (c.passed.entity != b3::SELF).then(|| name_key(key, &c.passed.entity).to_hex()))
        .collect();
    let mut present: BTreeMap<&str, String> = BTreeMap::new();
    for (c, k) in cands.iter().zip(&keys) {
        if let Some(k) = k {
            present
                .entry(k.as_str())
                .or_insert_with(|| c.passed.entity.clone());
        }
    }
    let renamed: Vec<Option<String>> = keys
        .iter()
        .map(|k| {
            let canonical = names.get(k.as_deref()?)?;
            present.get(canonical.as_str()).cloned()
        })
        .collect();
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (c, to) in cands.iter_mut().zip(renamed) {
        let Some(to) = to else {
            continue;
        };
        if c.passed.entity != to {
            out.entry(to.clone())
                .or_default()
                .insert(c.passed.entity.clone());
        }
        c.passed.entity.clone_from(&to);
        c.group.entity = to;
        c.id = unit_id(
            c.group.layer,
            &c.group.entity,
            &c.group.aspect,
            c.group.free,
            &c.passed.value.keys.vk.to_hex(),
            c.date.as_deref(),
        );
    }
    out
}

/// 畳んだ単位を本体の形にする: 根拠を (ターン, 値の始まり) の順に並べ、`when` を根拠の順で最初の解けた日付にし
/// (どの根拠でも `from` が無ければ、最初の解いた形)、private の印と固定の印 (`pinned`) を付ける (04 §5.1・§5.8・§7.5)。
fn finish(directives: &DirectiveSet, u: fold::FoldUnit) -> (DerivedUnit, Option<Id>) {
    let (private_by, pinned) = {
        let spans = u.spans();
        let probes = u.probes();
        let probe = UnitProbe {
            probe: &probes[0],
            anchors: &spans,
        };
        // private の後に `pin` の印を付ける (04 §5.3 の流れの (3)、§5.8)。
        (directives.private_hit(&probe), directives.pin_hit(&probe))
    };
    let mut anchors: Vec<Anchor> = u.anchors.into_iter().map(|a| a.anchor).collect();
    anchors.sort_by_key(|a| (a.turn, a.start, a.end, a.rev, kind_rank(a.kind)));
    anchors.dedup();
    let when = anchors
        .iter()
        .filter_map(|a| a.when.as_ref())
        .find(|w| w.from.is_some())
        .or_else(|| anchors.iter().find_map(|a| a.when.as_ref()))
        .cloned();
    let world = u.group.layer == UnitLayer::World;
    let state = if world { u.state } else { None };
    let body = UnitBody {
        layer: u.group.layer,
        entity: u.group.entity,
        aspect: u.group.aspect,
        free: u.group.free,
        value: u.value,
        vk: u.keys.vk.to_hex(),
        norm: NORM_V1,
        when,
        tense: u.tense,
        state,
        against: (state == Some(UnitState::Contested))
            .then_some(u.against)
            .flatten(),
        by: (state == Some(UnitState::Superseded))
            .then_some(u.by)
            .flatten(),
        state_at: (state == Some(UnitState::Superseded))
            .then_some(u.state_at)
            .flatten(),
        private: private_by.is_some(),
        pinned: pinned.is_some(),
        anchors,
    };
    (
        DerivedUnit {
            id: u.id,
            body,
            private_by,
        },
        pinned,
    )
}

fn kind_rank(k: AnchorKind) -> u8 {
    match k {
        AnchorKind::Said => 0,
        AnchorKind::Ended => 1,
        AnchorKind::Corrected => 2,
    }
}
