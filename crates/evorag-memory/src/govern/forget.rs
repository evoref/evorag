//! 単位を忘れるの計画 (04 §7.1・§7.2・§7.3・§7.5) の純粋な関数。
//!
//! [`plan_forget`] は、導き直す前の結果と行の指す単位と選択から、記録を変えずに次を作る。
//!
//! - 忘れる値の鍵 (`vks`。選んだ値と、まとめるときは同じ (entity, 属性) の置き換えの履歴の値) と、忘れる単位 (同じ
//!   entity の単位のうち、値の鍵か照合の鍵が `vks` にあるもの。辞書の属性では同じ属性のもの、自由記述の属性では
//!   属性を問わない。§7.1 の確認の画面の最後の箇条)。
//! - 伏せ字にするとき: 忘れる単位の根拠の発話の、根拠の文の中で値に一致する箇所と、選んだときは同じ往復の応答の
//!   中の一致を伏せ字にした本文と改訂の番号 (§7.3)。伏せ字にしないとき: 同じ範囲を `[非表示]` の範囲 (`hidden`) に
//!   する (根拠の文に一致が無ければ根拠の文の全体、§7.1)。
//! - 忘れるの指示の本体 (§7.5)。
//! - すべての台帳を、新しい忘れるの指示を足した指示の集合で掃除した結果 (§7.2。変わった台帳だけ)。
//!
//! 中止 (§7.1 の「中止」、§7.3 の値の鍵の検査) に当たれば、何も作らずに理由を返す。導き直し・足す `end`
//! ([`super::plan_ends`])・影響するほかの単位 ([`affected_units`])・計画のハッシュ ([`plan_hash`]) は、呼び手が計画を
//! 当てた入力で導き直してから求める (導出は呼び手が持つ。`import_ends` と同じ形)。
//!
//! v0.6 (M6.7) から、ほかのターンの一致もまとめて伏せる選択 (`others`、§7.1 の「v0.6 で入れるもの」) と、見本の行
//! ([`sample_lines`]。前後 24 書記素) を入れた。

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use evorag_store::forget::{Redaction, widen_to_graphemes};
use evorag_types::Id;
use sha2::{Digest, Sha256};

use super::PlannedEnd;
use crate::apply::{
    DirectiveSet, Located, ScrubContext, Scrubbed, TurnTexts, ValueKeys, hidden_in_evidence,
    locate_forgotten, scrub_ledger,
};
use crate::derive::{Derived, DerivedUnit};
use crate::directive::{DirectiveBody, DirectiveOp, DirectiveRedaction, TurnSpan};
use crate::ledger::LedgerBody;
use crate::unit::{UnitLayer, UnitState};
use crate::value_key::{ForgetKey, NORM_V1, ValueKey, aspect_key};

/// 忘れるの選択 (04 §7.1 の確認の画面)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForgetOptions {
    /// 出典の発話を伏せ字にする (既定)。偽なら単位だけを消し、範囲を `[非表示]` にする。
    pub redact: bool,
    /// 同じ (entity, 属性) の置き換えの履歴 (`Superseded` の値) もまとめて忘れる (辞書の属性の `world` だけ)。
    pub history: bool,
    /// 同じ往復の応答の中で、値の鍵が一致する範囲も伏せる (既定)。
    pub echo: bool,
    /// ほかのターン (根拠のターンと同じ往復の応答に入らない、すべてのセッションの発話と応答) と、根拠のターンの根拠の
    /// 文の外で、値の鍵が一致する範囲も伏せる (v0.6、§7.1 の「v0.6 で入れるもの」の `others` と「訂正の発話に残る古い
    /// 値」の (c))。既定は伏せない。
    pub others: bool,
}

impl Default for ForgetOptions {
    fn default() -> Self {
        Self {
            redact: true,
            history: false,
            echo: true,
            others: false,
        }
    }
}

/// 計画に渡すターン (根拠の発話・その応答・台帳の出典のターン)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnView<'a> {
    pub id: Id,
    /// 応答なら、その発話。
    pub reply_to: Option<Id>,
    pub rev: u32,
    /// 本文 (読めない・`v` が新しい記録なら `None`)。
    pub text: Option<&'a str>,
}

/// 計画の入力 (記録の写し)。
#[derive(Clone, Copy)]
pub struct ForgetWorld<'a> {
    pub key: &'a ForgetKey,
    /// 伏せ字の印 (`redaction_marker`)。
    pub marker: &'a str,
    /// 今の入力で導いた結果 (記録した単位ではなく、04 §7.4 の比べ方の細目)。
    pub before: &'a Derived,
    /// 効いている指示 (新しい忘れるの指示を足す前)。
    pub directives: &'a [(Id, DirectiveBody)],
    /// すべての台帳 (すべての選択の台帳。§7.2)。
    pub ledgers: &'a [(Id, LedgerBody)],
    /// ターン (根拠の発話・その応答・台帳の出典のターンをすべて渡す)。
    pub turns: &'a BTreeMap<Id, TurnView<'a>>,
    /// entity を今の規則で解く (`Rules::resolve_entity`)。
    pub resolve: &'a dyn Fn(&str) -> String,
}

/// 伏せ字にしたターン。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactedTurn {
    pub id: Id,
    pub rev_before: u32,
    pub rev_after: u32,
    /// 伏せ字の前の本文の範囲 (まとめたもの、始まりの順)。
    pub ranges: Vec<Range<usize>>,
    /// 伏せ字の後の本文。
    pub text: String,
}

impl RedactedTurn {
    /// この伏せ字の記述 (位置の写し直しに使う、04 §7.3)。範囲が無い・改訂の番号が上がらないときは `None` (計画は
    /// 作らない)。
    #[must_use]
    pub fn redaction(&self) -> Option<Redaction> {
        Redaction::new(
            self.rev_before,
            self.rev_after,
            self.ranges.iter().cloned(),
            evorag_store::forget::TextHash::of(&self.text),
        )
        .ok()
    }
}

/// 掃除で変わった台帳。
#[derive(Debug, Clone, PartialEq)]
pub struct ScrubbedLedger {
    pub id: Id,
    pub body: LedgerBody,
    pub scrubbed: Scrubbed,
}

/// 忘れるの計画。
#[derive(Debug, Clone, PartialEq)]
pub struct ForgetPlan {
    /// 忘れるの指示の本体。
    pub directive: DirectiveBody,
    /// 伏せ字にするターン (ID の順。伏せ字にしないときは空)。
    pub turns: Vec<RedactedTurn>,
    /// 掃除で変わった台帳 (ID の順)。
    pub ledgers: Vec<ScrubbedLedger>,
    /// 忘れる単位 (まとめる履歴を含む。ID の順)。
    pub forgotten: Vec<Id>,
    /// 根拠の文を伏せ字にしない出典のターン (値はあるが書記素の境界で切り出せない・すでに伏せ字の印を含む、§7.1)。
    /// `others` を選んだときは、根拠の文の外の一致を伏せることがある (その範囲は [`Self::others`] に入る)。
    pub unredacted: Vec<Id>,
    /// `others` で足した範囲 (ほかのターンと、根拠のターンの根拠の文の外。伏せ字の前の本文の位置で、書記素の境界に
    /// 広げたもの)。見本で「ほかのターン」の件数と行に入れる (§7.1)。
    pub others: BTreeMap<Id, Vec<Range<usize>>>,
    /// `others` で探したターンのうち、値の一致の位置を確かめられず (書記素の境界で切り出せない・本文が値の鍵と
    /// 食い違う)、その一致を伏せないターン (ターンの順)。同じターンのほかの値の確かめられた一致は伏せる。見本で
    /// 件数を示す (§7.1。本文に残ることを知らせる)。
    pub others_unplaced: Vec<Id>,
}

/// 中止の理由 (04 §7.1 の「中止」、§7.3)。値は持たない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ForgetWarning {
    /// 伏せ字にするターンが読めない (読めない記録・`v` が新しい記録)。
    Unreadable(Id),
    /// 忘れる単位の根拠の改訂の番号が今のターンと合わない。
    StaleAnchor(Id),
    /// 伏せ字にする範囲の本文が、忘れる値の鍵と合わない (本文が記録と食い違う)。
    Mismatch(Id),
    /// 根拠の文に値の跡がまったく無い (値と根拠が食い違う、F11)。
    NoTrace(Id),
}

/// 計画を作れなかった。
#[derive(Debug, Clone, PartialEq)]
pub enum Planned {
    Ready(Box<ForgetPlan>),
    /// 中止 (理由は決まった順、すべて)。
    Aborted(Vec<ForgetWarning>),
    /// 行の単位は値の行ではない (辞書の属性の置き換えの履歴の値)。
    NotAValue,
}

/// 計画を作れない入力の誤り (呼び手の誤り)。
#[derive(Debug, thiserror::Error)]
pub enum ForgetError {
    #[error(transparent)]
    Scrub(#[from] crate::apply::ScrubError),
    #[error("the redaction could not be planned: {0}")]
    Redaction(String),
}

/// 単位の (entity, 属性) の組が忘れるの当て方で同じか (辞書の属性では同じ名前、自由記述の属性では属性を問わない)。
fn same_target(target: &DerivedUnit, u: &DerivedUnit) -> bool {
    target.body.entity == u.body.entity
        && (target.body.free || (!u.body.free && target.body.aspect == u.body.aspect))
}

pub(crate) fn keys_of(key: &ForgetKey, value: &str) -> [ValueKey; 2] {
    let k = ValueKeys::of(key, value);
    [k.vk, k.loose]
}

/// `others` で探すターンの本文 `text` の、忘れる値 `values` の一致 (§7.1 の作りの細目 (M6.7) の (2))。値ごとに
/// 探し、ある値の一致の位置を確かめられなくても (書記素の境界で切り出せない・本文が値の鍵と食い違う)、ほかの値の
/// 確かめた一致は返す。確かめられない一致があったかを 2 つ目に返す (呼び手は見本に件数を示す)。
pub(crate) fn other_matches(
    key: &ForgetKey,
    keys: &BTreeSet<ValueKey>,
    text: &str,
    values: &[&str],
) -> (Vec<Range<usize>>, bool) {
    let mut found: Vec<Range<usize>> = Vec::new();
    let mut unplaced = false;
    for v in values {
        match locate_forgotten(key, keys, text, None, std::slice::from_ref(v)) {
            Located::Ranges(r) => found.extend(r),
            Located::Mismatch | Located::Unplaceable => unplaced = true,
        }
    }
    (evorag_store::forget::merge_ranges(found), unplaced)
}

/// 単位 `target` (導き直す前の結果 `world.before` の単位) を忘れる計画を作る。`id` は足す忘れるの指示の仮の ID (今の
/// 指示より後のもの)。
///
/// # Errors
/// 台帳の出典のターンを `world.turns` に渡していないとき、伏せ字の範囲が本文に合わないとき (呼び手の誤り)。
pub fn plan_forget(
    world: &ForgetWorld<'_>,
    target: &DerivedUnit,
    options: ForgetOptions,
    id: Id,
) -> Result<Planned, ForgetError> {
    // 辞書の属性の置き換えの履歴の行 (`Superseded`) は値の行ではない (§7.1 の番号: `/forget` は今の値・`Contested` の
    // 値・自由記述の属性と出来事の単位にだけ当てる。履歴は「まとめて忘れる」で選ぶ)。自由記述の属性の `world` の単位は
    // 置き換えが無いので、過去形で終えた (`Superseded` の) ものも値の行。
    if target.body.layer == UnitLayer::World
        && !target.body.free
        && target.body.state == Some(UnitState::Superseded)
    {
        return Ok(Planned::NotAValue);
    }
    let key = world.key;
    // 忘れる値: 選んだ値と、まとめるときは同じ組の置き換えの履歴の値 (辞書の属性の `world` だけ)。
    let mut values: Vec<&str> = vec![target.body.value.as_str()];
    if options.history && !target.body.free {
        values.extend(
            world
                .before
                .units
                .iter()
                .filter(|u| same_target(target, u) && u.body.state == Some(UnitState::Superseded))
                .map(|u| u.body.value.as_str()),
        );
    }
    let keys: BTreeSet<ValueKey> = values.iter().flat_map(|v| keys_of(key, v)).collect();
    // 忘れる単位 (導き直すと関門 8 で消えるものと同じ)。
    let forgotten: Vec<&DerivedUnit> = world
        .before
        .units
        .iter()
        .filter(|u| {
            same_target(target, u) && keys_of(key, &u.body.value).iter().any(|k| keys.contains(k))
        })
        .collect();
    let forgotten_values: BTreeSet<&str> =
        forgotten.iter().map(|u| u.body.value.as_str()).collect();
    let values: Vec<&str> = forgotten_values.into_iter().collect();
    // 根拠のターンと根拠の文。
    let mut evidence: BTreeMap<Id, Vec<(u32, Range<usize>)>> = BTreeMap::new();
    for u in &forgotten {
        for a in &u.body.anchors {
            evidence
                .entry(a.turn)
                .or_default()
                .push((a.rev, a.s_start as usize..a.s_end as usize));
        }
    }
    let mut warnings: BTreeSet<ForgetWarning> = BTreeSet::new();
    let mut ranges: BTreeMap<Id, (u32, Vec<Range<usize>>)> = BTreeMap::new();
    let mut unredacted: Vec<Id> = Vec::new();
    for (turn, sentences) in &evidence {
        let Some(view) = world.turns.get(turn).copied() else {
            if options.redact {
                warnings.insert(ForgetWarning::Unreadable(*turn));
            }
            continue;
        };
        let Some(text) = view.text else {
            if options.redact {
                warnings.insert(ForgetWarning::Unreadable(*turn));
            }
            continue;
        };
        if options.redact && sentences.iter().any(|(rev, _)| *rev != view.rev) {
            warnings.insert(ForgetWarning::StaleAnchor(*turn));
            continue;
        }
        let mut found: Vec<Range<usize>> = Vec::new();
        for (_, sentence) in sentences {
            let located = if options.redact {
                locate_forgotten(key, &keys, text, Some(sentence), &values)
            } else {
                hidden_in_evidence(key, &keys, text, sentence.clone(), &values)
            };
            match located {
                Located::Mismatch => {
                    warnings.insert(ForgetWarning::Mismatch(*turn));
                }
                Located::Ranges(r) if r.is_empty() => {
                    warnings.insert(ForgetWarning::NoTrace(*turn));
                }
                Located::Ranges(r) => found.extend(r),
                Located::Unplaceable => unredacted.push(*turn),
            }
        }
        if options.redact && found.iter().any(|r| text[r.clone()].contains(world.marker)) {
            unredacted.push(*turn);
            continue;
        }
        if !found.is_empty() {
            ranges
                .entry(*turn)
                .or_insert((view.rev, Vec::new()))
                .1
                .extend(found);
        }
    }
    if !warnings.is_empty() {
        return Ok(Planned::Aborted(warnings.into_iter().collect()));
    }
    // 同じ往復の応答の中の一致 (根拠の発話を `reply_to` に持つすべての応答、本文の全体)。読めない応答は飛ばす。
    if options.echo {
        for view in world.turns.values() {
            let Some(to) = view.reply_to else {
                continue;
            };
            if !evidence.contains_key(&to) {
                continue;
            }
            let Some(text) = view.text else {
                continue;
            };
            if let Located::Ranges(r) = locate_forgotten(key, &keys, text, None, &values)
                && !r.is_empty()
                && !(options.redact && r.iter().any(|x| text[x.clone()].contains(world.marker)))
            {
                ranges
                    .entry(view.id)
                    .or_insert((view.rev, Vec::new()))
                    .1
                    .extend(r);
            }
        }
    }
    // ほかのターンの一致 (`others`、§7.1 の「v0.6 で入れるもの」): 根拠のターンと同じ往復の応答に入らないすべての
    // ターンの本文の全体と、根拠のターンの根拠の文の外 (「訂正の発話に残る古い値」の (c))。読めないターンは飛ばす (呼び手が
    // 数を示す)。値の一致の無いターン・書記素の境界に合わない一致・本文が値の鍵と食い違う一致 (Mismatch) のあるターンは
    // 変えない (作りの細目 (M6.7): 中止の理由にしない)。伏せ字の印をすでに含む範囲は除く。
    let mut others: BTreeMap<Id, Vec<Range<usize>>> = BTreeMap::new();
    let mut others_unplaced: Vec<Id> = Vec::new();
    if options.others {
        for view in world.turns.values() {
            if view.reply_to.is_some_and(|to| evidence.contains_key(&to)) {
                continue;
            }
            let Some(text) = view.text else {
                continue;
            };
            let (found, unplaced) = other_matches(key, &keys, text, &values);
            if unplaced {
                others_unplaced.push(view.id);
            }
            let sentences = evidence.get(&view.id);
            let found: Vec<Range<usize>> = found
                .into_iter()
                .filter(|r| {
                    sentences.is_none_or(|ss| {
                        !ss.iter().any(|(_, s)| r.start < s.end && s.start < r.end)
                    })
                })
                .filter(|r| !(options.redact && text[r.clone()].contains(world.marker)))
                .collect();
            if found.is_empty() {
                continue;
            }
            ranges
                .entry(view.id)
                .or_insert((view.rev, Vec::new()))
                .1
                .extend(found.iter().cloned());
            others.entry(view.id).or_default().extend(found);
        }
    }
    unredacted.sort();
    unredacted.dedup();
    // 伏せ字 (§7.3) か `[非表示]` の範囲。
    let mut turns: Vec<RedactedTurn> = Vec::new();
    let mut hidden: Vec<TurnSpan> = Vec::new();
    let mut redactions: Vec<DirectiveRedaction> = Vec::new();
    for (turn, (rev, rs)) in &ranges {
        let text = world.turns[turn].text.expect("read above");
        let rs: Vec<Range<usize>> = rs
            .iter()
            .map(|r| widen_to_graphemes(text, r.clone()))
            .collect();
        if options.redact {
            let (r, after) = Redaction::plan(text, *rev, rs, world.marker)
                .map_err(|e| ForgetError::Redaction(e.to_string()))?;
            for x in r.ranges() {
                redactions.push(DirectiveRedaction {
                    turn: *turn,
                    rev_before: r.rev_before(),
                    rev_after: r.rev_after(),
                    start: u32::try_from(x.start).unwrap_or(u32::MAX),
                    end: u32::try_from(x.end).unwrap_or(u32::MAX),
                    hash: r.hash().to_string(),
                });
            }
            turns.push(RedactedTurn {
                id: *turn,
                rev_before: r.rev_before(),
                rev_after: r.rev_after(),
                ranges: r.ranges().to_vec(),
                text: after,
            });
        } else {
            for x in evorag_store::forget::merge_ranges(rs) {
                hidden.push(TurnSpan {
                    turn: *turn,
                    rev: *rev,
                    start: u32::try_from(x.start).unwrap_or(u32::MAX),
                    end: u32::try_from(x.end).unwrap_or(u32::MAX),
                });
            }
        }
    }
    // 忘れるの指示の本体 (§7.5)。
    let mut d = DirectiveBody::new(DirectiveOp::Forget);
    d.entity = Some(target.body.entity.clone());
    if target.body.free {
        d.aspect_mac = Some(aspect_key(key, &target.body.aspect).to_hex());
    } else {
        d.aspect = Some(target.body.aspect.clone());
    }
    let mut vks: Vec<String> = keys.iter().map(ValueKey::to_hex).collect();
    vks.sort();
    vks.dedup();
    d.vks = vks;
    d.norm = Some(NORM_V1);
    d.unit = Some(target.id);
    d.turns = evidence.keys().copied().collect();
    d.redactions = redactions;
    d.hidden = hidden;
    d.history = options.history;
    d.redact = options.redact;
    // すべての台帳を、新しい指示を足した集合で掃除する (§7.2)。
    let set = DirectiveSet::new(
        world
            .directives
            .iter()
            .cloned()
            .chain(std::iter::once((id, d.clone()))),
        world.marker,
        world.resolve,
    );
    let mut texts = TurnTexts::new();
    for v in world.turns.values() {
        match v.text {
            Some(t) => {
                texts.insert(v.id, v.rev, t);
            }
            None => {
                texts.unreadable(v.id);
            }
        }
    }
    for t in &turns {
        texts.insert(t.id, t.rev_after, &t.text);
    }
    let mut ledgers = Vec::new();
    for (lid, body) in world.ledgers {
        let mut b = body.clone();
        let cx = ScrubContext {
            key,
            directives: &set,
            first_turn: body.segment,
            texts: &texts,
        };
        let s = scrub_ledger(&mut b, &cx)?;
        if s.changed() {
            ledgers.push(ScrubbedLedger {
                id: *lid,
                body: b,
                scrubbed: s,
            });
        }
    }
    let mut forgotten: Vec<Id> = forgotten.iter().map(|u| u.id).collect();
    forgotten.sort();
    Ok(Planned::Ready(Box::new(ForgetPlan {
        directive: d,
        turns,
        ledgers,
        forgotten,
        unredacted,
        others,
        others_unplaced,
    })))
}

/// 影響するほかの単位 (04 §7.1): 導き直す前 `before` にあり、計画を当てて導き直した後 `after` に無い単位のうち、
/// 忘れる単位 `forgotten` でないもの (伏せ字の範囲に値が掛かった・掃除で消えた単位)。ID の順。
#[must_use]
pub fn affected_units<'a>(
    before: &'a Derived,
    after: &Derived,
    forgotten: &[Id],
) -> Vec<&'a DerivedUnit> {
    before
        .units
        .iter()
        .filter(|u| after.get(u.id).is_none() && !forgotten.contains(&u.id))
        .collect()
}

/// 繰り上がる行 (04 §7.1 の「v0.6 で入れるもの」): 計画を当てて導き直した結果 `after` で `Live` になり、導き直す
/// 前 `before` では `Live` でなかった (か、無かった) 単位。ID の順。
#[must_use]
pub fn rising_units<'a>(before: &Derived, after: &'a Derived) -> Vec<&'a DerivedUnit> {
    after
        .units
        .iter()
        .filter(|u| {
            u.body.state == Some(UnitState::Live)
                && before
                    .get(u.id)
                    .is_none_or(|b| b.body.state != Some(UnitState::Live))
        })
        .collect()
}

/// 見本の行の前後に添える書記素の数 (04 §7.1 の「見本の行」)。
pub const SAMPLE_CONTEXT: usize = 24;
/// 見本の 1 行の書記素の数の上限。
pub const SAMPLE_MAX: usize = 120;

/// 見本の 1 行 (伏せ字か `[非表示]` にする範囲ごと)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SampleLine {
    /// 範囲 (伏せ字の前の本文の位置)。
    pub range: Range<usize>,
    /// 伏せ字の前の行。
    pub before: String,
    /// 伏せ字の後の行 (範囲を `marker` に置き換えたもの)。
    pub after: String,
}

/// 見本の行 (04 §7.1 の「見本の行」): 本文 `text` の範囲 `ranges` (書記素の境界にあるもの。重なり・接するものは
/// まとめる) ごとに 1 行を作る。範囲の前と後の [`SAMPLE_CONTEXT`] 書記素 (本文の端で切る) を添え、範囲の中と前後の
/// 改行は空白にする。伏せ字の後の行は、同じ本文のすべての範囲を `marker` に置き換えた本文で、同じ範囲の前後を取る
/// (前後の別の範囲も印になる)。1 行は [`SAMPLE_MAX`] 書記素までにし、範囲の側を残して前後を短くする (範囲だけで上限を
/// 超えれば、範囲の頭を上限まで残す)。位置の順。
#[must_use]
pub fn sample_lines(text: &str, ranges: &[Range<usize>], marker: &str) -> Vec<SampleLine> {
    let ranges = evorag_store::forget::merge_ranges(ranges.to_vec());
    let after = crate::mask::apply_ranges(text, &ranges, marker);
    let mut out = Vec::with_capacity(ranges.len());
    let mut shift: isize = 0;
    for r in &ranges {
        let at = r.start.saturating_add_signed(shift);
        let a = at..at + marker.len();
        shift += isize::try_from(marker.len()).unwrap_or(0) - isize::try_from(r.len()).unwrap_or(0);
        out.push(SampleLine {
            range: r.clone(),
            before: window(text, r),
            after: window(&after, &a),
        });
    }
    out
}

/// `text` の範囲 `r` の前後に書記素を添えた 1 行 ([`sample_lines`])。
fn window(text: &str, r: &Range<usize>) -> String {
    let gs = crate::chars::graphemes(text);
    let first = gs
        .iter()
        .position(|g| g.start >= r.start)
        .unwrap_or(gs.len());
    let last = gs.iter().position(|g| g.start >= r.end).unwrap_or(gs.len());
    let middle = last - first;
    let room = SAMPLE_MAX.saturating_sub(middle);
    let side = SAMPLE_CONTEXT.min(room / 2);
    let (from, to) = if middle >= SAMPLE_MAX {
        (first, first + SAMPLE_MAX)
    } else {
        (first.saturating_sub(side), (last + side).min(gs.len()))
    };
    let take = |i: usize| gs.get(i).map_or(text.len(), |g| g.start);
    let s = &text[take(from)..take(to)];
    s.chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect()
}

/// 計画のハッシュ (04 §7.1): 実行で変わるものだけを覆う。伏せ字にするか、ターンごとの伏せ字の範囲と伏せ字の前の
/// 改訂の番号 (伏せ字にしないときは `[非表示]` の範囲。`others` を選んだときは、ほかのターンの範囲も入る)、消える
/// 単位 (まとめる履歴を含む)、影響するほかの単位、繰り上がる行 (v0.6、`rising`)、足す `end` (位置と値の鍵。指示の ID
/// は覆わない)。消す派生の記録・掃除の数・仮の ID は覆わない。
#[must_use]
pub fn plan_hash(plan: &ForgetPlan, affected: &[Id], rising: &[Id], ends: &[PlannedEnd]) -> String {
    let mut h = Sha256::new();
    let mut put = |b: &[u8]| {
        h.update(u32::try_from(b.len()).unwrap_or(u32::MAX).to_be_bytes());
        h.update(b);
    };
    put(b"evorag.forget-plan.2");
    put(&[u8::from(plan.directive.redact)]);
    for t in &plan.turns {
        put(t.id.as_bytes());
        put(&t.rev_before.to_be_bytes());
        for r in &t.ranges {
            put(&(r.start as u64).to_be_bytes());
            put(&(r.end as u64).to_be_bytes());
        }
    }
    for s in &plan.directive.hidden {
        put(s.turn.as_bytes());
        put(&s.rev.to_be_bytes());
        put(&s.start.to_be_bytes());
        put(&s.end.to_be_bytes());
    }
    put(b"forgotten");
    for id in &plan.forgotten {
        put(id.as_bytes());
    }
    put(b"affected");
    let mut affected = affected.to_vec();
    affected.sort();
    for id in &affected {
        put(id.as_bytes());
    }
    put(b"rising");
    let mut rising = rising.to_vec();
    rising.sort();
    for id in &rising {
        put(id.as_bytes());
    }
    put(b"ends");
    for e in ends {
        put(e.entity.as_bytes());
        match &e.aspect {
            super::PlannedAspect::Dict(a) => put(a.as_bytes()),
            super::PlannedAspect::Free(m) => put(m.as_bytes()),
        }
        for v in &e.vks {
            put(v.as_bytes());
        }
        match e.turn {
            Some(t) => put(t.as_bytes()),
            None => put(b"self"),
        }
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}
