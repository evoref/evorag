//! 導出の試験: 畳みの規則ごとの試験、決定性の性質の試験 (09 §3.5.1)、`import-v04` の `end`、1 万件の合成データの
//! ベンチ (`#[ignore]`)。

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use serde_json::{Value, json};

use super::*;
use crate::apply::{DirectiveSet, PrivateHit, ValueKeys};
use crate::b3::{Dictionary, Rules};
use crate::corrections::{CORRECTION_V1, find_holes};
use crate::directive::{DirectiveBody, DirectiveOp, PrivateScope, TurnSpan};
use crate::import_v04::{EndedValue, V04Ended};
use crate::ledger::{ByteRange, CALL_SEGMENT, CorrInput, LedgerBody, LedgerOutput, SentenceSpan};
use crate::ledger_select::{Stage, StoredLedger};
use crate::prefilter::{MODE_CHAT, PREFILTER_V2, Screened, prefilter};
use crate::sentences::{SPLITTER_V1, split_v1};
use crate::unit::{AnchorKind, UnitBody, UnitState, UnitTense, WhenBasis};
use crate::value_key::{ForgetKey, aspect_key, normalize_v1};

const KEY: ForgetKey = ForgetKey::from_bytes_const([7; 32]);

/// 2026-04-01T00:00:00Z。
const T0: i64 = 1_775_001_600_000;

/// 時刻 `ms` の UUID v7 の形の ID (`n` で同じ時刻の中を分ける)。
pub(super) fn id_at(ms: i64, n: u16) -> Id {
    let mut b = [0u8; 16];
    b[..6].copy_from_slice(&ms.to_be_bytes()[2..]);
    b[6] = 0x70;
    b[7..9].copy_from_slice(&n.to_be_bytes());
    b[9] = 0x80;
    Id::from_bytes(b)
}

struct TurnData {
    session: Id,
    speaker: Speaker,
    text: String,
    tz: Option<i32>,
    long: Vec<Range<usize>>,
}

/// 試験の世界: ターン・台帳・指示。
#[derive(Default)]
struct World {
    turns: BTreeMap<Id, TurnData>,
    ledgers: Vec<(Id, LedgerBody)>,
    /// 台帳ごとの候補 (wire の形。順を乱すときに使う)。
    units: Vec<Vec<Value>>,
    directives: Vec<(Id, DirectiveBody)>,
    /// 採った対応付け (v0.6)。
    maps: crate::LearnedMaps,
    clock: i64,
    seq: u16,
}

fn u(s: u32, aspect: &str, value: &str) -> Value {
    json!({"s": s, "a": aspect, "v": value})
}

fn with(mut v: Value, k: &str, x: &str) -> Value {
    v[k] = json!(x);
    v
}

impl World {
    fn next_id(&mut self) -> Id {
        self.clock += 60_000;
        self.seq += 1;
        id_at(T0 + self.clock, self.seq)
    }

    fn say_in(&mut self, session: u8, text: &str) -> Id {
        let id = self.next_id();
        self.turns.insert(
            id,
            TurnData {
                session: id_at(0, u16::from(session)),
                speaker: Speaker::User,
                text: text.to_owned(),
                tz: Some(540),
                long: Vec::new(),
            },
        );
        id
    }

    fn say(&mut self, text: &str) -> Id {
        self.say_in(1, text)
    }

    fn answer(&mut self, text: &str) -> Id {
        let id = self.next_id();
        self.turns.insert(
            id,
            TurnData {
                session: id_at(0, 1),
                speaker: Speaker::Assistant,
                text: text.to_owned(),
                tz: Some(540),
                long: Vec::new(),
            },
        );
        id
    }

    /// 区切り 1 つの台帳 (往復の発話 `turns`、候補 `units`、訂正の判定 `corrections`)。文番号は区切りの中で 1 から。
    fn ledger_with(&mut self, turns: &[Id], units: &[Value], corrections: &[(u32, &str)]) -> Id {
        let mut sentences = Vec::new();
        let mut corr = Vec::new();
        let mut n = 1;
        for t in turns {
            let text = &self.turns[t].text;
            if let Some(h) = find_holes(MODE_CHAT, text) {
                corr.push(CorrInput {
                    id: u32::try_from(corr.len() + 1).expect("fits"),
                    turn: *t,
                    rev: 0,
                    pattern: h.pattern.to_owned(),
                    new: byte_range(&h.new),
                    old: h.old.as_ref().map(byte_range),
                    extra: Default::default(),
                });
            }
            let Screened::Send(f) = prefilter(MODE_CHAT, text) else {
                continue;
            };
            for r in split_v1(f.text()) {
                let stored = f.to_stored(r).expect("one piece");
                sentences.push(SentenceSpan::new(
                    n,
                    *t,
                    0,
                    u32::try_from(stored.start).expect("fits"),
                    u32::try_from(stored.end).expect("fits"),
                ));
                n += 1;
            }
        }
        let mut output = LedgerOutput::default();
        output
            .set_section(LedgerOutput::KEYS, &Vec::<String>::new())
            .expect("keys");
        output
            .set_section(LedgerOutput::UNITS, &units)
            .expect("units");
        let verdicts: Vec<Value> = corrections
            .iter()
            .map(|(id, v)| json!({"id": id, "verdict": v}))
            .collect();
        output
            .set_section(LedgerOutput::CORRECTIONS, &verdicts)
            .expect("corrections");
        let mut body = LedgerBody {
            call: CALL_SEGMENT.to_owned(),
            segment: Some(turns[0]),
            schema: 1,
            variant: "sr2".to_owned(),
            model_key: "m".to_owned(),
            sentences,
            output,
            status: "complete".to_owned(),
            ..LedgerBody::default()
        };
        body.inputs.prefilter = PREFILTER_V2;
        body.inputs.splitter = SPLITTER_V1;
        body.inputs.correction = CORRECTION_V1;
        body.inputs.corr = corr;
        let id = self.next_id();
        self.ledgers.push((id, body));
        self.units.push(units.to_vec());
        id
    }

    fn ledger(&mut self, turns: &[Id], units: &[Value]) -> Id {
        self.ledger_with(turns, units, &[])
    }

    fn directive(&mut self, b: DirectiveBody) -> Id {
        let id = self.next_id();
        self.directives.push((id, b));
        id
    }

    fn directive_set(&self) -> DirectiveSet {
        let rules = Rules::bundled();
        DirectiveSet::new(self.directives.iter().cloned(), "[伏せ字]", |s| {
            rules.resolve_entity(s)
        })
    }

    fn turn_inputs(&self) -> BTreeMap<Id, TurnInput<'_>> {
        let mut last: BTreeMap<Id, Id> = BTreeMap::new();
        self.turns
            .iter()
            .map(|(id, t)| {
                (
                    *id,
                    TurnInput {
                        session: t.session,
                        prev: last.insert(t.session, *id),
                        speaker: t.speaker,
                        rev: 0,
                        text: &t.text,
                        tz_offset: t.tz,
                        long_inputs: &t.long,
                    },
                )
            })
            .collect()
    }

    fn derive_with(&self, cache: &mut GateCache, order: &[usize]) -> Derived {
        let directives = self.directive_set();
        let turns = self.turn_inputs();
        let selected: Vec<Selected<'_>> = order
            .iter()
            .map(|&i| {
                let (id, body) = &self.ledgers[i];
                Selected {
                    ledger: StoredLedger { id: *id, body },
                    stage: Stage::Current,
                }
            })
            .collect();
        let rules = Rules::bundled();
        let inputs = Inputs {
            ledgers: &selected,
            turns: &turns,
            directives: &directives,
            env: Env {
                dictionary: Dictionary::bundled(),
                rules: &rules,
                key: &KEY,
            },
            dates: dates::date_rules(),
            maps: &self.maps,
        };
        derive(&inputs, cache)
    }

    fn derive(&self) -> Derived {
        let order: Vec<usize> = (0..self.ledgers.len()).collect();
        self.derive_with(&mut GateCache::new(), &order)
    }
}

fn byte_range(r: &Range<usize>) -> ByteRange {
    ByteRange {
        start: u32::try_from(r.start).expect("fits"),
        end: u32::try_from(r.end).expect("fits"),
    }
}

fn find<'d>(d: &'d Derived, aspect: &str, value: &str) -> &'d DerivedUnit {
    d.units
        .iter()
        .find(|u| u.body.aspect == aspect && u.body.value == value)
        .unwrap_or_else(|| panic!("no unit {aspect}={value} in {:#?}", summary(d)))
}

fn summary(d: &Derived) -> Vec<String> {
    d.units
        .iter()
        .map(|u| {
            let b = &u.body;
            format!(
                "{}/{}={} {:?} {:?} p={}",
                b.entity, b.aspect, b.value, b.state, b.tense, b.private
            )
        })
        .collect()
}

fn state(d: &Derived, aspect: &str, value: &str) -> Option<UnitState> {
    find(d, aspect, value).body.state
}

fn vks(value: &str) -> Vec<String> {
    ValueKeys::of(&KEY, value).to_hex()
}

fn dict_directive(op: DirectiveOp, aspect: &str, value: &str) -> DirectiveBody {
    let mut b = DirectiveBody::new(op);
    b.entity = Some("self".to_owned());
    b.aspect = Some(aspect.to_owned());
    b.vks = vks(value);
    b.norm = Some(1);
    b
}

// ---- 単値の辞書の属性 ----

#[test]
fn an_explicit_subject_or_a_change_word_replaces_the_current_value() {
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "港南台")]);
    let b = w.say("先月、汐見坂に引っ越しました。");
    w.ledger(&[b], &[u(1, "residence", "汐見坂")]);
    let d = w.derive();
    let old = find(&d, "residence", "港南台");
    let new = find(&d, "residence", "汐見坂");
    assert_eq!(old.body.state, Some(UnitState::Superseded));
    assert_eq!(old.body.by, Some(new.id));
    assert_eq!(old.body.state_at, Some(b.timestamp().as_millis()));
    assert_eq!(new.body.state, Some(UnitState::Live));
    assert_eq!(d.units.len(), 2);
}

#[test]
fn a_bare_new_value_is_contested_and_a_repetition_promotes_it() {
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "港南台")]);
    let b = w.say("霧笛町に住んでるよ。");
    w.ledger(&[b], &[u(1, "residence", "霧笛町")]);
    let d = w.derive();
    let live = find(&d, "residence", "港南台").id;
    let c = find(&d, "residence", "霧笛町");
    assert_eq!(c.body.state, Some(UnitState::Contested));
    assert_eq!(c.body.against, Some(live));
    assert_eq!(d.counts.folded(FoldNote::Contested), 1);

    let e = w.say("霧笛町に住んでるよ。");
    w.ledger(&[e], &[u(1, "residence", "霧笛町")]);
    let d = w.derive();
    let new = find(&d, "residence", "霧笛町");
    assert_eq!(new.body.state, Some(UnitState::Live));
    assert_eq!(find(&d, "residence", "港南台").body.by, Some(new.id));
    assert_eq!(new.body.anchors.len(), 2);
}

#[test]
fn a_superseded_value_said_again_is_the_same_unit() {
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "港南台")]);
    let b = w.say("私は汐見坂に住んでいます。");
    w.ledger(&[b], &[u(1, "residence", "汐見坂")]);
    let c = w.say("私はまた港南台に住んでいます。");
    w.ledger(&[c], &[u(1, "residence", "港南台")]);
    let d = w.derive();
    assert_eq!(d.units.len(), 2, "{:#?}", summary(&d));
    let back = find(&d, "residence", "港南台");
    assert_eq!(back.body.state, Some(UnitState::Live));
    assert_eq!(back.body.by, None);
    assert_eq!(back.body.anchors.len(), 2);
    assert_eq!(find(&d, "residence", "汐見坂").body.by, Some(back.id));
}

#[test]
fn past_tense_ends_the_current_value_and_negation_needs_a_change_word() {
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "港南台")]);
    let b = w.say("以前は港南台に住んでいました。");
    w.ledger(&[b], &[with(u(1, "residence", "港南台"), "tn", "past")]);
    let d = w.derive();
    let x = find(&d, "residence", "港南台");
    assert_eq!(x.body.state, Some(UnitState::Superseded));
    assert_eq!(x.body.by, None);
    assert!(
        x.body
            .anchors
            .iter()
            .any(|a| a.kind == AnchorKind::Ended && a.turn == b)
    );
    assert_eq!(
        x.body.tense,
        UnitTense::Current,
        "the record keeps its tense"
    );

    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "港南台")]);
    let b = w.say("港南台には住んでいません。");
    w.ledger(&[b], &[with(u(1, "residence", "港南台"), "m", "negated")]);
    let d = w.derive();
    assert_eq!(state(&d, "residence", "港南台"), Some(UnitState::Live));
    assert_eq!(d.counts.folded(FoldNote::NegationDropped), 1);

    let c = w.say("もう港南台には住んでいません。");
    w.ledger(&[c], &[with(u(1, "residence", "港南台"), "m", "negated")]);
    let d = w.derive();
    assert_eq!(
        state(&d, "residence", "港南台"),
        Some(UnitState::Superseded)
    );
}

#[test]
fn a_plan_has_its_own_slot_and_becomes_current_when_it_happens() {
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "港南台")]);
    let b = w.say("来年、汐見坂に引っ越す予定です。");
    w.ledger(&[b], &[with(u(1, "residence", "汐見坂"), "tn", "planned")]);
    let d = w.derive();
    assert_eq!(state(&d, "residence", "港南台"), Some(UnitState::Live));
    let plan = find(&d, "residence", "汐見坂");
    assert_eq!(
        (plan.body.state, plan.body.tense),
        (Some(UnitState::Live), UnitTense::Planned)
    );

    let c = w.say("汐見坂に引っ越しました。");
    w.ledger(&[c], &[u(1, "residence", "汐見坂")]);
    let d = w.derive();
    let now = find(&d, "residence", "汐見坂");
    assert_eq!(
        (now.body.state, now.body.tense),
        (Some(UnitState::Live), UnitTense::Current)
    );
    assert_eq!(find(&d, "residence", "港南台").body.by, Some(now.id));
    assert_eq!(d.units.len(), 2);
}

#[test]
fn a_long_single_input_does_not_replace_the_current_value() {
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "港南台")]);
    let text = "私は汐見坂に住んでいます。";
    let b = w.say(text);
    w.turns.get_mut(&b).expect("turn").long = std::iter::once(0..text.len()).collect();
    w.ledger(&[b], &[u(1, "residence", "汐見坂")]);
    let c = w.say("私は汐見坂に住んでいます。");
    w.turns.get_mut(&c).expect("turn").long = std::iter::once(0..text.len()).collect();
    w.ledger(&[c], &[u(1, "residence", "汐見坂")]);
    let d = w.derive();
    assert_eq!(state(&d, "residence", "港南台"), Some(UnitState::Live));
    assert_eq!(state(&d, "residence", "汐見坂"), Some(UnitState::Contested));
}

// ---- 多値・自由記述の属性・出来事 ----

#[test]
fn a_multi_valued_attribute_replaces_only_the_named_old_value() {
    let mut w = World::default();
    let a = w.say("趣味は将棋です。");
    let b = w.say("趣味は登山です。");
    w.ledger(&[a, b], &[u(1, "hobby", "将棋"), u(2, "hobby", "登山")]);
    let c = w.say("趣味は将棋から囲碁に変えました。");
    w.ledger(&[c], &[with(u(1, "hobby", "囲碁"), "old", "将棋")]);
    let d = w.derive();
    let go = find(&d, "hobby", "囲碁");
    assert_eq!(state(&d, "hobby", "登山"), Some(UnitState::Live));
    assert_eq!(find(&d, "hobby", "将棋").body.by, Some(go.id));
    assert_eq!(go.body.state, Some(UnitState::Live));
}

/// 自由記述の属性の `world` の単位は置き換えず、多値として並ぶ (`past` だけが `Superseded`)。並ぶ値は、それぞれ `when`
/// と根拠のターンの日付を持つ。
///
/// verifies: AC-FR-315-3 (自由記述の属性の単位は置き換えず、日付つきで並ぶ), 04 §5.3 (自由記述の属性)
#[test]
fn free_aspects_are_never_replaced() {
    let mut w = World::default();
    let first = w.say("よく行く店は喫茶ミモザです。");
    w.ledger(&[first], &[u(1, "よく行く店", "喫茶ミモザ")]);
    let b = w.say("よく行く店は書店アカシアです。");
    w.ledger(&[b], &[u(1, "よく行く店", "書店アカシア")]);
    let c = w.say("前の住まいは霧ヶ丘でした。");
    w.ledger(&[c], &[with(u(1, "前の住まい", "霧ヶ丘"), "tn", "past")]);
    let d = w.derive();
    let a = find(&d, "よく行く店", "喫茶ミモザ");
    assert!(a.body.free);
    assert_eq!(a.body.state, Some(UnitState::Live));
    assert_eq!(
        state(&d, "よく行く店", "書店アカシア"),
        Some(UnitState::Live)
    );
    let past = find(&d, "前の住まい", "霧ヶ丘");
    assert_eq!(
        (past.body.state, past.body.by),
        (Some(UnitState::Superseded), None)
    );

    // 日付つきで並ぶ: 同じ自由記述の属性の値は、置き換えずに並び、それぞれが `when` (表現を解いた日付) と根拠の
    // ターン (根拠の日付) を持つ。表現の無い値の `when` は無い (出来事と違い、発話の日で埋めない)。
    let e = w.say("先月からよく行く店は珈琲館ルリです。");
    w.ledger(
        &[e],
        &[with(u(1, "よく行く店", "珈琲館ルリ"), "when", "先月")],
    );
    let d = w.derive();
    let rows: Vec<&DerivedUnit> = d
        .units
        .iter()
        .filter(|u| u.body.aspect == "よく行く店")
        .collect();
    assert_eq!(rows.len(), 3, "{:#?}", summary(&d));
    assert!(
        rows.iter()
            .all(|u| u.body.free && u.body.state == Some(UnitState::Live)),
        "{:#?}",
        summary(&d)
    );
    let dated = find(&d, "よく行く店", "珈琲館ルリ");
    let when = dated.body.when.as_ref().expect("when");
    assert_eq!(
        (when.from.as_deref(), when.basis),
        (Some("2026-03"), WhenBasis::Relative)
    );
    assert_eq!(dated.body.anchors[0].turn, e);
    let plain = find(&d, "よく行く店", "喫茶ミモザ");
    assert_eq!(plain.body.when, None);
    assert_eq!(plain.body.anchors[0].turn, first);
    assert!(
        first.timestamp() < e.timestamp(),
        "the anchors carry the dates"
    );
}

#[test]
fn episodes_merge_by_date_and_keep_no_state() {
    let mut w = World::default();
    let a = w.say("昨日、海辺の公園でバーベキューをしました。");
    w.ledger(
        &[a],
        &[with(
            with(u(1, "したこと", "バーベキュー"), "l", "episode"),
            "when",
            "昨日",
        )],
    );
    let b = w.say("昨日、海辺の公園でバーベキューをしました。");
    w.ledger(
        &[b],
        &[with(
            with(u(1, "したこと", "バーベキュー"), "l", "episode"),
            "when",
            "昨日",
        )],
    );
    w.clock += 3 * 86_400_000;
    let c = w.say("昨日、海辺の公園でバーベキューをしました。");
    w.ledger(
        &[c],
        &[with(
            with(u(1, "したこと", "バーベキュー"), "l", "episode"),
            "when",
            "昨日",
        )],
    );
    let d = w.derive();
    let eps: Vec<&DerivedUnit> = d
        .units
        .iter()
        .filter(|u| u.body.aspect == "したこと")
        .collect();
    assert_eq!(eps.len(), 2, "{:#?}", summary(&d));
    assert!(eps.iter().all(|u| u.body.state.is_none()));
    let first = eps
        .iter()
        .find(|u| u.body.anchors.len() == 2)
        .expect("the two mentions on the same day merge");
    let when = first.body.when.as_ref().expect("when");
    assert_eq!(when.basis, WhenBasis::Relative);
    assert_eq!(when.from.as_deref(), Some("2026-03-31"));
}

#[test]
fn an_episode_without_a_date_keeps_the_utterance_day() {
    let mut w = World::default();
    let a = w.say("海辺の公園でバーベキューをしました。");
    w.ledger(
        &[a],
        &[with(u(1, "したこと", "バーベキュー"), "l", "episode")],
    );
    let d = w.derive();
    let when = find(&d, "したこと", "バーベキュー")
        .body
        .when
        .clone()
        .expect("when");
    assert_eq!(when.basis, WhenBasis::Utterance);
    assert_eq!(when.from.as_deref(), Some("2026-04-01"));
}

// ---- 済んだ候補・関門の数え方 ----

#[test]
fn the_same_candidate_twice_counts_once() {
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(
        &[a],
        &[u(1, "residence", "港南台"), u(1, "residence", "港南台")],
    );
    let d = w.derive();
    assert_eq!(find(&d, "residence", "港南台").body.anchors.len(), 1);
    assert_eq!(d.counts.folded(FoldNote::Already), 1);
}

#[test]
fn gate_failures_are_counted_and_do_not_become_units() {
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(
        &[a],
        &[
            u(9, "residence", "港南台"),
            u(1, "residence", "汐見坂"),
            json!({"s": 1}),
        ],
    );
    let d = w.derive();
    assert!(d.units.is_empty());
    assert_eq!(d.counts.gate(Reason::Evidence), 1);
    assert_eq!(d.counts.gate(Reason::ValueNotInEvidence), 1);
    assert_eq!(d.counts.mismatched, 1);
}

// ---- 指示 ----

#[test]
fn a_forgotten_value_does_not_become_a_unit() {
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "港南台")]);
    w.directive(dict_directive(DirectiveOp::Forget, "residence", "港南台"));
    let d = w.derive();
    assert!(d.units.is_empty());
    assert_eq!(d.counts.gate(Reason::Forgotten), 1);
}

#[test]
fn an_end_closes_the_value_and_a_later_mention_becomes_live() {
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "港南台")]);
    let b = w.say("霧笛町に住んでるよ。");
    w.ledger(&[b], &[u(1, "residence", "霧笛町")]);
    let mut e = dict_directive(DirectiveOp::End, "residence", "港南台");
    e.turn = Some(b);
    e.entity_raw = Some("self".to_owned());
    w.directive(e);
    let d = w.derive();
    let ended = find(&d, "residence", "港南台");
    assert_eq!(
        (ended.body.state, ended.body.by),
        (Some(UnitState::Superseded), None)
    );
    assert_eq!(ended.body.state_at, Some(b.timestamp().as_millis()));
    // 終えた値を指したまま残る矛盾 (04 §5.3 の「今の値を終えたときの矛盾」)。
    let c = find(&d, "residence", "霧笛町");
    assert_eq!(
        (c.body.state, c.body.against),
        (Some(UnitState::Contested), Some(ended.id))
    );

    let f = w.say("霧笛町に住んでるよ。");
    w.ledger(&[f], &[u(1, "residence", "霧笛町")]);
    let d = w.derive();
    assert_eq!(state(&d, "residence", "霧笛町"), Some(UnitState::Live));
    assert_eq!(
        state(&d, "residence", "港南台"),
        Some(UnitState::Superseded)
    );
}

#[test]
fn accept_and_revert_adopt_a_value_at_the_directive() {
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "港南台")]);
    let b = w.say("霧笛町に住んでるよ。");
    w.ledger(&[b], &[u(1, "residence", "霧笛町")]);
    w.directive(dict_directive(DirectiveOp::Accept, "residence", "霧笛町"));
    let d = w.derive();
    let new = find(&d, "residence", "霧笛町");
    assert_eq!(new.body.state, Some(UnitState::Live));
    assert_eq!(find(&d, "residence", "港南台").body.by, Some(new.id));
    assert_eq!(d.counts.folded(FoldNote::Adopted), 1);

    w.directive(dict_directive(DirectiveOp::Revert, "residence", "港南台"));
    let d = w.derive();
    assert_eq!(state(&d, "residence", "港南台"), Some(UnitState::Live));
    assert_eq!(
        state(&d, "residence", "霧笛町"),
        Some(UnitState::Superseded)
    );
}

#[test]
fn private_marks_the_value_and_its_successors() {
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "港南台")]);
    let mut p = dict_directive(DirectiveOp::Private, "residence", "港南台");
    p.scope = Some("value_only".to_owned());
    w.directive(p);
    let d = w.derive();
    let x = find(&d, "residence", "港南台");
    assert!(x.body.private);
    assert_eq!(x.private_by.map(|h| h.1), Some(PrivateHit::Value));

    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "港南台")]);
    let mut p = dict_directive(DirectiveOp::Private, "residence", "港南台");
    p.scope = Some(PrivateScope::Successors.name().to_owned());
    w.directive(p);
    let b = w.say("私は汐見坂に住んでいます。");
    w.ledger(&[b], &[u(1, "residence", "汐見坂")]);
    let d = w.derive();
    assert!(find(&d, "residence", "港南台").body.private);
    let next = find(&d, "residence", "汐見坂");
    assert!(next.body.private);
    assert_eq!(next.private_by.map(|h| h.1), Some(PrivateHit::Successor));
}

/// 導いた単位のプロファイルの行 (`entity/aspect=value`)。
fn profile_rows(d: &Derived) -> Vec<String> {
    use crate::profile;
    use evorag_types::PromptLanguage;
    let rows = profile::rows(
        d.units.iter().map(|u| (u.id, &u.body)),
        Dictionary::bundled(),
        &Rules::bundled(),
        PromptLanguage::Ja,
    );
    profile::render(&rows, PromptLanguage::Ja, profile::PROFILE_BUDGET, |s| {
        s.chars().count()
    })
    .map(|p| {
        p.units
            .iter()
            .map(|id| {
                let b = &d.get(*id).expect("a unit").body;
                format!("{}/{}={}", b.entity, b.aspect, b.value)
            })
            .collect()
    })
    .unwrap_or_default()
}

#[test]
fn successors_of_a_private_value_stay_out_of_the_profile() {
    // 後継まで: 指示の後に言った今の値も private になり、プロファイルに入らない (属性の行が無くなる)。
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "港南台")]);
    let h = w.say("私はくるみが食べられません。");
    w.ledger(&[h], &[u(1, "dietary", "くるみ")]);
    let mut p = dict_directive(DirectiveOp::Private, "residence", "港南台");
    p.scope = Some(PrivateScope::Successors.name().to_owned());
    w.directive(p);
    let b = w.say("私は汐見坂に住んでいます。");
    w.ledger(&[b], &[u(1, "residence", "汐見坂")]);
    let d = w.derive();
    assert_eq!(state(&d, "residence", "汐見坂"), Some(UnitState::Live));
    assert!(find(&d, "residence", "汐見坂").body.private);
    assert_eq!(profile_rows(&d), ["self/dietary=くるみ"]);

    // この値だけ: 後の値は private にならず、プロファイルに入る。
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "港南台")]);
    let mut p = dict_directive(DirectiveOp::Private, "residence", "港南台");
    p.scope = Some("value_only".to_owned());
    w.directive(p);
    assert_eq!(profile_rows(&w.derive()), Vec::<String>::new());
    let b = w.say("私は汐見坂に住んでいます。");
    w.ledger(&[b], &[u(1, "residence", "汐見坂")]);
    assert_eq!(profile_rows(&w.derive()), ["self/residence=汐見坂"]);
}

#[test]
fn an_end_written_for_a_free_aspect_still_hits_after_the_aspect_is_mapped() {
    // 04 §7.5 の「辞書の写しの後の end」: 写す前の自由記述の属性の鍵とも比べる。
    let mut w = World::default();
    let a = w.say("住まいは北町です。");
    w.ledger(&[a], &[u(1, "住まい", "北町")]);
    let b = w.say("住まいは南浜です。");
    w.ledger(&[b], &[u(1, "住まい", "南浜")]);
    let mut e = DirectiveBody::new(DirectiveOp::End);
    e.entity = Some("self".to_owned());
    e.entity_raw = Some("self".to_owned());
    e.aspect_mac = Some(aspect_key(&KEY, &normalize_v1("住まい")).to_hex());
    e.vks = vks("北町");
    e.norm = Some(1);
    e.turn = Some(a);
    w.directive(e);
    let d = w.derive();
    assert_eq!(state(&d, "住まい", "北町"), Some(UnitState::Superseded));
    assert_eq!(state(&d, "住まい", "南浜"), Some(UnitState::Live));
}

// ---- 訂正 ----

/// 判定が `accept` の訂正は今の値を置き換え、`accept` でない訂正は置き換えの条件にならない (新しい値は
/// `Contested` のまま)。
///
/// verifies: AC-FR-306-1 (v0.5 の根での読み替え、01 §5.8: 判定が `accept` でない訂正は単位の状態を変えない)
#[test]
fn an_accepted_correction_replaces_the_current_value() {
    let run = |verdict: &str| {
        let mut w = World::default();
        let a = w.say("私は大阪に住んでいます。");
        w.ledger(&[a], &[u(1, "residence", "大阪")]);
        w.answer("大阪はいいところですね。");
        let b = w.say("いや、大阪じゃなくて京都に住んでいます。");
        w.ledger_with(&[b], &[u(1, "residence", "京都")], &[(1, verdict)]);
        (w.derive(), b)
    };
    let (d, b) = run("accept");
    let kyoto = find(&d, "residence", "京都");
    let osaka = find(&d, "residence", "大阪");
    assert_eq!(kyoto.body.state, Some(UnitState::Live), "{:#?}", d.counts);
    assert_eq!(osaka.body.by, Some(kyoto.id));
    assert!(
        osaka
            .body
            .anchors
            .iter()
            .any(|a| a.kind == AnchorKind::Corrected && a.turn == b)
    );
    assert_eq!(d.counts.correction(CorrectionReason::Applied), 1);

    let (d, _) = run("reject");
    assert_eq!(state(&d, "residence", "京都"), Some(UnitState::Contested));
    assert_eq!(d.counts.correction(CorrectionReason::NotCorrection), 1);
}

#[test]
fn a_correction_whose_old_value_is_not_current_has_no_effect() {
    let mut w = World::default();
    let a = w.say("私は神戸に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "神戸")]);
    w.answer("神戸はいいところですね。");
    let b = w.say("いや、大阪じゃなくて京都に住んでいます。");
    w.ledger_with(&[b], &[u(1, "residence", "京都")], &[(1, "accept")]);
    let d = w.derive();
    assert_eq!(state(&d, "residence", "京都"), Some(UnitState::Contested));
    assert_eq!(d.counts.correction(CorrectionReason::OldNotFound), 1);
}

/// 多値の属性で、新しい値がすでに開いていても、検証済みの訂正は古い値を置き換える (旧エンジンと同じ)。
#[test]
fn a_correction_replaces_the_old_value_even_if_the_new_one_is_open() {
    let mut w = World::default();
    let a = w.say("趣味は将棋です。");
    let b = w.say("趣味は囲碁です。");
    w.ledger(&[a, b], &[u(1, "hobby", "将棋"), u(2, "hobby", "囲碁")]);
    w.answer("将棋と囲碁ですね。");
    let c = w.say("いや、将棋じゃなくて囲碁が趣味です。");
    w.ledger_with(&[c], &[u(1, "hobby", "囲碁")], &[(1, "accept")]);
    let d = w.derive();
    let go = find(&d, "hobby", "囲碁");
    let shogi = find(&d, "hobby", "将棋");
    assert_eq!(
        shogi.body.state,
        Some(UnitState::Superseded),
        "{:#?}",
        d.counts
    );
    assert_eq!(shogi.body.by, Some(go.id));
    assert!(
        shogi
            .body
            .anchors
            .iter()
            .any(|a| a.kind == AnchorKind::Corrected)
    );
    assert_eq!(d.counts.correction(CorrectionReason::Applied), 1);
    assert_eq!(d.counts.correction(CorrectionReason::NoEffect), 0);
}

/// 訂正の位置と相手は、台帳の中の候補の順に依らない (AC-FR-315-1)。
#[test]
fn a_correction_does_not_depend_on_the_order_of_candidates() {
    let run = |units: &[Value]| {
        let mut w = World::default();
        let a = w.say("私は大阪に住んでいます。");
        w.ledger(&[a], &[u(1, "residence", "大阪")]);
        w.answer("大阪はいいところですね。");
        let b = w.say("いや、大阪じゃなくて京都駅の近くに住んでいます。");
        w.ledger_with(&[b], units, &[(1, "accept")]);
        w.derive()
    };
    let x = [u(1, "residence", "京都"), u(1, "residence", "京都駅")];
    let y = [x[1].clone(), x[0].clone()];
    let (dx, dy) = (run(&x), run(&y));
    assert_eq!(dx, dy);
    assert_eq!(state(&dx, "residence", "大阪"), Some(UnitState::Superseded));
}

/// 置き換えられた値を同じターンで 2 回言っても繰り上げない。次のターンの言い直しで繰り上げる (04 §5.3)。
#[test]
fn a_repetition_in_the_same_turn_does_not_promote() {
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "港南台")]);
    let b = w.say("私は汐見坂に住んでいます。");
    w.ledger(&[b], &[u(1, "residence", "汐見坂")]);
    let c = w.say("港南台に住んでるよ。港南台に住んでるんだ。");
    w.ledger(
        &[c],
        &[u(1, "residence", "港南台"), u(2, "residence", "港南台")],
    );
    let d = w.derive();
    assert_eq!(
        state(&d, "residence", "港南台"),
        Some(UnitState::Contested),
        "{:#?}",
        summary(&d)
    );
    assert_eq!(state(&d, "residence", "汐見坂"), Some(UnitState::Live));

    let e = w.say("港南台に住んでるよ。");
    w.ledger(&[e], &[u(1, "residence", "港南台")]);
    let d = w.derive();
    assert_eq!(state(&d, "residence", "港南台"), Some(UnitState::Live));
}

/// 戻すは、指示の時点で `Contested` の単位にも当たる (04 §7.5)。
#[test]
fn revert_hits_a_contested_value() {
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "港南台")]);
    let b = w.say("私は汐見坂に住んでいます。");
    w.ledger(&[b], &[u(1, "residence", "汐見坂")]);
    let c = w.say("港南台に住んでるよ。");
    w.ledger(&[c], &[u(1, "residence", "港南台")]);
    w.directive(dict_directive(DirectiveOp::Revert, "residence", "港南台"));
    let d = w.derive();
    assert_eq!(state(&d, "residence", "港南台"), Some(UnitState::Live));
    assert_eq!(
        state(&d, "residence", "汐見坂"),
        Some(UnitState::Superseded)
    );
    assert_eq!(d.counts.folded(FoldNote::AdoptMissed), 0);
}

/// v0.5 で変えたところ: `past` が `Contested` に来たら `Superseded`、予定の開き直し、自由記述の `past` の後の
/// `current`、多値の同じ値の言い直し、1 つの文の 2 つの候補。
#[test]
fn v05_differences_in_the_fold() {
    // past が Contested に来たら Superseded (by なし)。
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "港南台")]);
    let b = w.say("霧笛町に住んでるよ。");
    w.ledger(&[b], &[u(1, "residence", "霧笛町")]);
    let c = w.say("以前は霧笛町に住んでいました。");
    w.ledger(&[c], &[with(u(1, "residence", "霧笛町"), "tn", "past")]);
    let d = w.derive();
    let x = find(&d, "residence", "霧笛町");
    assert_eq!(
        (x.body.state, x.body.by),
        (Some(UnitState::Superseded), None)
    );

    // 置き換えられた値を予定として言うと、同じ単位を予定として開き直す。
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "港南台")]);
    let b = w.say("私は汐見坂に住んでいます。");
    w.ledger(&[b], &[u(1, "residence", "汐見坂")]);
    let c = w.say("来年、港南台に引っ越す予定です。");
    w.ledger(&[c], &[with(u(1, "residence", "港南台"), "tn", "planned")]);
    let d = w.derive();
    assert_eq!(d.units.len(), 2);
    let plan = find(&d, "residence", "港南台");
    assert_eq!(
        (plan.body.state, plan.body.tense),
        (Some(UnitState::Live), UnitTense::Planned)
    );
    assert_eq!(state(&d, "residence", "汐見坂"), Some(UnitState::Live));

    // 自由記述の属性の past の後の current は Live に戻る。
    let mut w = World::default();
    let a = w.say("前の住まいは霧ヶ丘でした。");
    w.ledger(&[a], &[with(u(1, "住まい", "霧ヶ丘"), "tn", "past")]);
    let b = w.say("住まいは霧ヶ丘です。");
    w.ledger(&[b], &[u(1, "住まい", "霧ヶ丘")]);
    let d = w.derive();
    let x = find(&d, "住まい", "霧ヶ丘");
    assert_eq!(
        (x.body.state, x.body.tense),
        (Some(UnitState::Live), UnitTense::Current)
    );

    // 多値の属性で置き換えられた値の言い直しは、同じ単位を Live に戻す。
    let mut w = World::default();
    let a = w.say("趣味は将棋です。");
    w.ledger(&[a], &[u(1, "hobby", "将棋")]);
    let b = w.say("趣味は将棋から囲碁に変えました。");
    w.ledger(&[b], &[with(u(1, "hobby", "囲碁"), "old", "将棋")]);
    let c = w.say("趣味は将棋です。");
    w.ledger(&[c], &[u(1, "hobby", "将棋")]);
    let d = w.derive();
    assert_eq!(d.units.len(), 2);
    assert_eq!(state(&d, "hobby", "将棋"), Some(UnitState::Live));
    assert_eq!(state(&d, "hobby", "囲碁"), Some(UnitState::Live));

    // 1 つの文の 2 つの候補は、どちらも単位になる。
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいて、趣味は将棋です。");
    w.ledger(&[a], &[u(1, "hobby", "将棋"), u(1, "residence", "港南台")]);
    let d = w.derive();
    assert_eq!(state(&d, "residence", "港南台"), Some(UnitState::Live));
    assert_eq!(state(&d, "hobby", "将棋"), Some(UnitState::Live));
}

/// 長い一度の入力の候補は、今の値を終える・変えるどの経路も起こさない (`past`・否定・多値の `old`、04 §5.3)。
#[test]
fn a_long_single_input_does_not_end_or_change_the_current_value() {
    let long = |w: &mut World, text: &str| {
        let t = w.say(text);
        w.turns.get_mut(&t).expect("turn").long = std::iter::once(0..text.len()).collect();
        t
    };
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    let h = w.say("趣味は将棋です。");
    w.ledger(
        &[a, h],
        &[u(1, "residence", "港南台"), u(2, "hobby", "将棋")],
    );
    let b = long(&mut w, "以前は港南台に住んでいました。");
    w.ledger(&[b], &[with(u(1, "residence", "港南台"), "tn", "past")]);
    let c = long(&mut w, "もう港南台には住んでいません。");
    w.ledger(&[c], &[with(u(1, "residence", "港南台"), "m", "negated")]);
    let e = long(&mut w, "趣味は将棋から囲碁に変えました。");
    w.ledger(&[e], &[with(u(1, "hobby", "囲碁"), "old", "将棋")]);
    let d = w.derive();
    assert_eq!(
        state(&d, "residence", "港南台"),
        Some(UnitState::Live),
        "{:#?}",
        summary(&d)
    );
    assert_eq!(state(&d, "hobby", "将棋"), Some(UnitState::Live));
    assert_eq!(state(&d, "hobby", "囲碁"), Some(UnitState::Live));
}

/// 同じ位置・同じ値で `old` だけが違う 2 つの候補は、`old` が今の値に当たる方を先に当てる (候補の順に依らない)。
#[test]
fn the_candidate_whose_old_value_is_current_goes_first() {
    for flip in [false, true] {
        let mut w = World::default();
        let a = w.say("趣味は将棋です。");
        w.ledger(&[a], &[u(1, "hobby", "将棋")]);
        let b = w.say("趣味は将棋から囲碁に変えました。");
        let mut units = vec![
            with(u(1, "hobby", "囲碁"), "old", "趣味"),
            with(u(1, "hobby", "囲碁"), "old", "将棋"),
        ];
        if flip {
            units.reverse();
        }
        w.ledger(&[b], &units);
        let d = w.derive();
        assert_eq!(
            state(&d, "hobby", "将棋"),
            Some(UnitState::Superseded),
            "flip {flip}"
        );
    }
}

/// 訂正の関門 4 の材料が欠けた入力 (前のターンの鎖が途切れる) では、訂正を当てない。
///
/// verifies: AC-FR-306-1 (v0.5 の根での読み替え、01 §5.8: 訂正の関門に通らない訂正は単位の状態を変えない)
#[test]
fn a_correction_without_its_session_context_is_not_applied() {
    let mut w = World::default();
    let a = w.say("私は大阪に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "大阪")]);
    let gone = w.answer("大阪はいいところですね。");
    let b = w.say("いや、大阪じゃなくて京都に住んでいます。");
    w.ledger_with(&[b], &[u(1, "residence", "京都")], &[(1, "accept")]);
    w.turns.remove(&gone);
    let mut turns = w.turn_inputs();
    // 鎖は応答を指したまま、応答だけが入力に無い。
    turns.get_mut(&b).expect("turn").prev = Some(gone);
    let directives = w.directive_set();
    let selected: Vec<Selected<'_>> = w
        .ledgers
        .iter()
        .map(|(id, body)| Selected {
            ledger: StoredLedger { id: *id, body },
            stage: Stage::Current,
        })
        .collect();
    let rules = Rules::bundled();
    let d = derive(
        &Inputs {
            ledgers: &selected,
            turns: &turns,
            directives: &directives,
            env: Env {
                dictionary: Dictionary::bundled(),
                rules: &rules,
                key: &KEY,
            },
            dates: dates::date_rules(),
            maps: crate::LearnedMaps::none(),
        },
        &mut GateCache::new(),
    );
    assert_eq!(d.counts.correction(CorrectionReason::ContextMissing), 1);
    assert_eq!(state(&d, "residence", "京都"), Some(UnitState::Contested));
}

/// 訂正の新しい値が忘れた値だったときは `forgotten` と数える (04 §6)。
#[test]
fn a_correction_to_a_forgotten_value_counts_as_forgotten() {
    let mut w = World::default();
    let a = w.say("私は大阪に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "大阪")]);
    w.answer("大阪はいいところですね。");
    let b = w.say("いや、大阪じゃなくて京都に住んでいます。");
    w.ledger_with(&[b], &[u(1, "residence", "京都")], &[(1, "accept")]);
    w.directive(dict_directive(DirectiveOp::Forget, "residence", "京都"));
    let d = w.derive();
    assert_eq!(d.counts.correction(CorrectionReason::Forgotten), 1);
    assert_eq!(state(&d, "residence", "大阪"), Some(UnitState::Live));
}

// ---- 決定性の性質の試験 (09 §3.5.1) ----

/// 小さな擬似乱数 (xorshift64*)。
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(n).expect("fits")).expect("fits")
    }

    fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            let j = self.below(i + 1);
            v.swap(i, j);
        }
    }
}

const PLACES: [&str; 4] = ["港南台", "汐見坂", "霧笛町", "北町"];
const HOBBIES: [&str; 3] = ["将棋", "囲碁", "登山"];

/// 乱数で作った世界 (住まいの言い直し・趣味・出来事・指示)。
fn random_world(seed: u64) -> World {
    let mut r = Rng(seed | 1);
    let mut w = World::default();
    for _ in 0..12 {
        let n = 1 + r.below(3);
        let mut turns = Vec::new();
        let mut units = Vec::new();
        let mut corrections: Vec<(u32, &str)> = Vec::new();
        let mut s = 0u32;
        for _ in 0..n {
            s += 1;
            match r.below(7) {
                0 => {
                    let p = PLACES[r.below(PLACES.len())];
                    turns.push(w.say(&format!("私は{p}に住んでいます。")));
                    units.push(u(s, "residence", p));
                }
                1 => {
                    let p = PLACES[r.below(PLACES.len())];
                    turns.push(w.say(&format!("{p}に住んでるよ。")));
                    units.push(u(s, "residence", p));
                }
                2 => {
                    let p = PLACES[r.below(PLACES.len())];
                    turns.push(w.say(&format!("以前は{p}に住んでいました。")));
                    units.push(with(u(s, "residence", p), "tn", "past"));
                }
                3 => {
                    let h = HOBBIES[r.below(HOBBIES.len())];
                    turns.push(w.say(&format!("趣味は{h}です。")));
                    units.push(u(s, "hobby", h));
                }
                4 => {
                    turns.push(w.say("昨日、海辺の公園でバーベキューをしました。"));
                    units.push(with(
                        with(u(s, "したこと", "バーベキュー"), "l", "episode"),
                        "when",
                        "昨日",
                    ));
                }
                5 => {
                    // 訂正の候補と、同じ穴の端に 2 つの候補 (台帳の中の順は下で乱す)。
                    let p = PLACES[r.below(PLACES.len())];
                    let q = PLACES[r.below(PLACES.len())];
                    turns.push(w.say(&format!("いや、{p}じゃなくて{q}駅の近くに住んでいます。")));
                    units.push(u(s, "residence", q));
                    units.push(u(s, "residence", &format!("{q}駅")));
                    let id = u32::try_from(corrections.len() + 1).expect("fits");
                    corrections.push((id, ["accept", "reject"][r.below(2)]));
                }
                _ => {
                    // 1 つの文に 2 つの候補。
                    let p = PLACES[r.below(PLACES.len())];
                    let h = HOBBIES[r.below(HOBBIES.len())];
                    turns.push(w.say(&format!("{p}に住んでいて、趣味は{h}です。")));
                    units.push(u(s, "residence", p));
                    units.push(u(s, "hobby", h));
                }
            }
        }
        r.shuffle(&mut units);
        w.ledger_with(&turns, &units, &corrections);
        if r.below(4) == 0 {
            let p = PLACES[r.below(PLACES.len())];
            let op = [
                DirectiveOp::Accept,
                DirectiveOp::Revert,
                DirectiveOp::Private,
            ][r.below(3)];
            w.directive(dict_directive(op, "residence", p));
        }
    }
    w
}

/// verifies: AC-FR-315-1 (台帳を読む順・台帳の中の候補の順・指示の順を乱しても、単位の集合と本体が同じ。04 §5.3)
#[test]
fn derivation_does_not_depend_on_the_arrival_order() {
    for seed in 1..=40u64 {
        let w = random_world(seed);
        let base = w.derive();
        let mut r = Rng(seed * 7919);
        for _ in 0..4 {
            let mut order: Vec<usize> = (0..w.ledgers.len()).collect();
            r.shuffle(&mut order);
            let mut shuffled = World {
                turns: BTreeMap::new(),
                ledgers: w.ledgers.clone(),
                directives: w.directives.clone(),
                ..World::default()
            };
            // 台帳の中の候補の順も乱す。
            for ((_, body), units) in shuffled.ledgers.iter_mut().zip(&w.units) {
                let mut units = units.clone();
                r.shuffle(&mut units);
                body.output
                    .set_section(LedgerOutput::UNITS, &units)
                    .expect("units");
            }
            shuffled.turns = w
                .turns
                .iter()
                .map(|(k, t)| {
                    (
                        *k,
                        TurnData {
                            session: t.session,
                            speaker: t.speaker,
                            text: t.text.clone(),
                            tz: t.tz,
                            long: t.long.clone(),
                        },
                    )
                })
                .collect();
            r.shuffle(&mut shuffled.directives);
            let got = shuffled.derive_with(&mut GateCache::new(), &order);
            assert_eq!(got, base, "seed {seed}, order {order:?}");
        }
    }
}

#[test]
fn derivation_is_idempotent_and_the_cache_does_not_change_the_result() {
    for seed in 1..=20u64 {
        let w = random_world(seed);
        let order: Vec<usize> = (0..w.ledgers.len()).collect();
        let mut cache = GateCache::new();
        let cold = w.derive_with(&mut cache, &order);
        assert_eq!(cold.cache.hits + cold.cache.misses, cache_lookups(&w));
        let warm = w.derive_with(&mut cache, &order);
        assert_eq!(warm.cache.misses, 0, "seed {seed}");
        assert_eq!(
            Derived {
                cache: cold.cache,
                ..warm.clone()
            },
            cold,
            "seed {seed}"
        );
        // 覚えはその回に使った鍵だけを残す。
        assert!(cache.len() <= cache_lookups(&w));
    }
}

fn cache_lookups(w: &World) -> usize {
    w.ledgers
        .iter()
        .map(|(_, b)| b.output.units().items.len())
        .sum()
}

/// 関門 1〜7 の覚えの鍵が同じなら、結果は同じ (04 §5.3。鍵に入らない入力 (ほかの台帳・指示の当たり) を変えても、
/// 覚えた結果で導いた単位は覚えずに導いた単位と同じ)。
#[test]
fn cached_results_stay_valid_when_other_inputs_change() {
    for seed in 1..=20u64 {
        let mut w = random_world(seed);
        let order: Vec<usize> = (0..w.ledgers.len()).collect();
        let mut cache = GateCache::new();
        let _ = w.derive_with(&mut cache, &order);
        w.directive(dict_directive(DirectiveOp::Forget, "residence", PLACES[0]));
        let a = w.say("趣味は将棋です。");
        w.ledger(&[a], &[u(1, "hobby", "将棋")]);
        let order: Vec<usize> = (0..w.ledgers.len()).collect();
        let warm = w.derive_with(&mut cache, &order);
        let cold = w.derive_with(&mut GateCache::new(), &order);
        assert_eq!(warm.units, cold.units, "seed {seed}");
        assert_eq!(warm.counts, cold.counts, "seed {seed}");
    }
}

// ---- import-v04 の end ----

#[test]
fn import_ends_close_values_that_were_not_current_in_v04() {
    let mut w = World::default();
    let a = w.say("私は港南台に住んでいます。");
    w.ledger(&[a], &[u(1, "residence", "港南台")]);
    let table = V04Ended {
        v: 1,
        done: false,
        values: vec![EndedValue {
            entity: "self".to_owned(),
            aspect: "residence".to_owned(),
            vks: vks("港南台"),
            turn: Some(a),
        }],
    };
    let rules = Rules::bundled();
    let resolve = |s: &str| rules.resolve_entity(s);
    let imported_at = w.next_id();
    let d = w.derive();
    let ends = import_ends(&d, &table, &w.directive_set(), &KEY, imported_at, resolve);
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].turn, a);
    w.directive(ends[0].body());
    let d = w.derive();
    assert_eq!(
        state(&d, "residence", "港南台"),
        Some(UnitState::Superseded)
    );
    assert!(import_ends(&d, &table, &w.directive_set(), &KEY, imported_at, resolve).is_empty());

    // 取り込みの後に言い直した値は、end の後の候補として Live になり、もう end を足さない。
    let c = w.say("私は港南台に住んでいます。");
    w.ledger(&[c], &[u(1, "residence", "港南台")]);
    let d = w.derive();
    assert_eq!(state(&d, "residence", "港南台"), Some(UnitState::Live));
    assert!(import_ends(&d, &table, &w.directive_set(), &KEY, imported_at, resolve).is_empty());
}

/// 取り込みの end の entity は、`end` の当て方と同じ同値類で比べる (「田中さん」と「田中 さん」)。表の出典の
/// ターンが無い値は、取り込んだ時点を位置にする。
#[test]
fn import_ends_use_the_entity_class_and_the_import_position() {
    let mut w = World::default();
    let a = w.say("田中 さんは港南台に住んでいます。");
    w.ledger(&[a], &[with(u(1, "residence", "港南台"), "e", "田中 さん")]);
    let table = V04Ended {
        v: 1,
        done: false,
        values: vec![EndedValue {
            entity: "田中さん".to_owned(),
            aspect: "residence".to_owned(),
            vks: vks("港南台"),
            turn: None,
        }],
    };
    let rules = Rules::bundled();
    let resolve = |s: &str| rules.resolve_entity(s);
    let imported_at = w.next_id();
    let d = w.derive();
    assert_eq!(
        find(&d, "residence", "港南台").body.entity,
        "田中 さん",
        "{:#?}",
        summary(&d)
    );
    let ends = import_ends(&d, &table, &w.directive_set(), &KEY, imported_at, resolve);
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].turn, imported_at);
    w.directive(ends[0].body());
    let d = w.derive();
    assert_eq!(
        state(&d, "residence", "港南台"),
        Some(UnitState::Superseded)
    );
    assert!(import_ends(&d, &table, &w.directive_set(), &KEY, imported_at, resolve).is_empty());
}

#[test]
fn imported_privates_that_hit_no_unit_are_reported() {
    let mut w = World::default();
    let a = w.say("甘えびは食べられません。");
    w.ledger(&[a], &[u(1, "dietary", "えび")]);
    let mut hit = dict_directive(DirectiveOp::Private, "dietary", "甘えび");
    hit.imported = true;
    hit.at = Some(TurnSpan {
        turn: a,
        rev: 0,
        start: 0,
        end: u32::try_from("甘えび".len()).expect("fits"),
    });
    w.directive(hit);
    let mut miss = dict_directive(DirectiveOp::Private, "likes", "ラーメン");
    miss.imported = true;
    let miss = w.directive(miss);
    let d = w.derive();
    assert!(find(&d, "dietary", "えび").body.private);
    assert_eq!(
        unmatched_imported_privates(&d.units, &w.directive_set(), &KEY),
        vec![miss]
    );
}

// ---- 単位の本体 ----

#[test]
fn unit_bodies_are_well_formed() {
    for seed in 1..=10u64 {
        let d = random_world(seed).derive();
        assert!(
            d.units.windows(2).all(|p| p[0].id < p[1].id),
            "sorted by id"
        );
        for x in &d.units {
            let b: &UnitBody = &x.body;
            assert_eq!(b.layer == UnitLayer::World, b.state.is_some());
            assert!(
                b.anchors
                    .windows(2)
                    .all(|p| (p[0].turn, p[0].start) <= (p[1].turn, p[1].start))
            );
            assert_eq!(b.against.is_some(), b.state == Some(UnitState::Contested));
            if b.state != Some(UnitState::Superseded) {
                assert_eq!((b.by, b.state_at), (None, None));
            }
            let id = unit_id(
                b.layer,
                &b.entity,
                &b.aspect,
                b.free,
                &b.vk,
                (b.layer == UnitLayer::Episode)
                    .then(|| b.when.as_ref().and_then(|w| w.from.clone()))
                    .flatten()
                    .as_deref(),
            );
            assert_eq!(id, x.id, "the id follows the content");
        }
        // 単値の属性の今の値は、組ごとに高々 1 つ (予定の枠は別)。
        let live: Vec<_> = d
            .units
            .iter()
            .filter(|x| {
                x.body.aspect == "residence"
                    && x.body.state == Some(UnitState::Live)
                    && x.body.tense == UnitTense::Current
            })
            .collect();
        assert!(live.len() <= 1, "seed {seed}");
    }
}

// ---- 1 万件の合成データのベンチ (S-17 の 6、08 §2.6 の M5.3) ----

/// 1 万件の候補 (5,000 ターン × 2 件、625 の区切り) を、覚えの無い導出と覚えの効いた導出で測る。
/// `cargo test -p evorag-memory --release -- --ignored derive_bench --nocapture` で走らせる。
#[test]
#[ignore = "bench: run with --release --ignored"]
fn derive_bench_10k_units() {
    let mut w = World::default();
    for seg in 0..625 {
        let mut turns = Vec::new();
        let mut units = Vec::new();
        for k in 0..8u32 {
            let i = seg * 8 + k;
            turns.push(w.say_in(
                u8::try_from(seg % 200).expect("fits"),
                &format!("私は町{i}番に住んでいます。趣味は将棋{i}です。"),
            ));
            units.push(u(2 * k + 1, "residence", &format!("町{i}番")));
            units.push(u(2 * k + 2, "hobby", &format!("将棋{i}")));
        }
        w.ledger(&turns, &units);
    }
    let order: Vec<usize> = (0..w.ledgers.len()).collect();
    let mut cache = GateCache::new();
    let t = std::time::Instant::now();
    let cold = w.derive_with(&mut cache, &order);
    let cold_ms = t.elapsed().as_millis();
    let t = std::time::Instant::now();
    let warm = w.derive_with(&mut cache, &order);
    let warm_ms = t.elapsed().as_millis();
    assert_eq!(cold.units, warm.units);
    assert_eq!(cold.units.len(), 10_000);
    assert_eq!(warm.cache.misses, 0);
    println!("derive 10k: cold {cold_ms} ms, warm {warm_ms} ms");
}

/// 区切りに近い長さの発話の合成データ (`segments` の区切り × 8 往復、1 往復に候補 2 件)。発話は前後に雑談の文を
/// 持ち、往復ごとに応答を置き、16 往復に 1 回は住まいの訂正にする。指示は、住まいの値の `end` (`ends` 件)、
/// 趣味の値の忘れると private (`others` 件ずつ)。
fn mixed_world(segments: u32, ends: u32, others: u32) -> World {
    const CHAT: &str =
        "今日は天気が良かったので、近所の公園まで散歩に出かけて、帰りにパン屋に寄りました。";
    const MORE: &str =
        "夕方からは少し雨が降りそうなので、洗濯物は早めに取り込んでおこうと思います。";
    let mut w = World::default();
    let mut positions = Vec::new();
    for seg in 0..segments {
        let session = u8::try_from(seg % 200).expect("fits");
        let mut turns = Vec::new();
        let mut units = Vec::new();
        let mut corrections: Vec<(u32, &str)> = Vec::new();
        for k in 0..8u32 {
            let i = seg * 8 + k;
            let s = 4 * k;
            let residence = if i % 16 == 15 {
                format!("いや、町{}番じゃなくて町{i}番に住んでいます。", i - 1)
            } else {
                format!("私は町{i}番に住んでいます。")
            };
            let t = w.say_in(
                session,
                &format!("{CHAT}{residence}趣味は将棋{i}です。{MORE}"),
            );
            turns.push(t);
            positions.push(t);
            if i % 16 == 15 {
                corrections.push((
                    u32::try_from(corrections.len() + 1).expect("fits"),
                    "accept",
                ));
            }
            units.push(u(s + 2, "residence", &format!("町{i}番")));
            units.push(u(s + 3, "hobby", &format!("将棋{i}")));
            let id = w.next_id();
            w.turns.insert(
                id,
                TurnData {
                    session: id_at(0, u16::from(session)),
                    speaker: Speaker::Assistant,
                    text: format!("{MORE}{CHAT}"),
                    tz: Some(540),
                    long: Vec::new(),
                },
            );
        }
        w.ledger_with(&turns, &units, &corrections);
    }
    let n = segments * 8;
    for k in 0..ends {
        let i = k * n / ends.max(1);
        let mut e = dict_directive(DirectiveOp::End, "residence", &format!("町{i}番"));
        e.entity_raw = Some("self".to_owned());
        e.turn = Some(positions[usize::try_from(i).expect("fits")]);
        w.directive(e);
    }
    for k in 0..others {
        let i = k * n / others.max(1);
        w.directive(dict_directive(
            DirectiveOp::Forget,
            "hobby",
            &format!("将棋{i}"),
        ));
        let p = dict_directive(DirectiveOp::Private, "hobby", &format!("将棋{}", i + 1));
        w.directive(p);
    }
    w
}

/// 覚えの無い導出と覚えの効いた導出の時間 (ミリ秒)。
fn timed(w: &World) -> (u128, u128, Derived) {
    let order: Vec<usize> = (0..w.ledgers.len()).collect();
    let mut cache = GateCache::new();
    let t = std::time::Instant::now();
    let cold = w.derive_with(&mut cache, &order);
    let cold_ms = t.elapsed().as_millis();
    let t = std::time::Instant::now();
    let warm = w.derive_with(&mut cache, &order);
    let warm_ms = t.elapsed().as_millis();
    assert_eq!(cold.units, warm.units);
    assert_eq!(warm.cache.misses, 0);
    (cold_ms, warm_ms, warm)
}

/// 区切りに近い長さの発話で、訂正・`end` (300 件)・忘れる・private (50 件ずつ) を混ぜた 1 万件。
#[test]
#[ignore = "bench: run with --release --ignored"]
fn derive_bench_10k_mixed() {
    let w = mixed_world(625, 300, 50);
    let (cold, warm, d) = timed(&w);
    assert!(d.counts.correction(CorrectionReason::Applied) > 0);
    assert!(d.counts.folded(FoldNote::Ended) > 0);
    assert!(d.units.iter().any(|u| u.body.private));
    println!(
        "derive 10k mixed: cold {cold} ms, warm {warm} ms ({} units, {:?})",
        d.units.len(),
        d.counts.corrections
    );
}

/// ベンチの小さな形 (常に走らせる)。覚えの効いた導出の時間が件数のほぼ 1 乗で増えることを見る (件数を 4 倍にした
/// ときに 2 乗なら 16 倍になるので、8 倍と少しの余裕を上限にする)。
#[test]
fn derive_scales_roughly_linearly() {
    let small = mixed_world(32, 16, 4);
    let large = mixed_world(128, 64, 16);
    // 1 回目は温める (覚えと割り当て)。
    let (_, small_ms, ds) = timed(&small);
    let (_, large_ms, dl) = timed(&large);
    assert!(ds.units.len() >= 400 && dl.units.len() >= 1_600);
    // 雑談の文を前後に置いた訂正 (16 往復に 1 回) がすべて効く (ベンチと同じ形の世界で、常に確かめる)。
    assert_eq!(ds.counts.correction(CorrectionReason::Applied), 16);
    assert_eq!(dl.counts.correction(CorrectionReason::Applied), 64);
    assert!(
        large_ms <= 8 * small_ms.max(10) + 200,
        "warm derive: {small_ms} ms for {} units, {large_ms} ms for {} units",
        ds.units.len(),
        dl.units.len()
    );
}

/// 関門 3b の「訂正の型の叙法」の探りの表 (`probes/correction-mood.toml`) の 1 行。
#[derive(Debug, serde::Deserialize)]
struct MoodProbe {
    id: String,
    kind: String,
    before: String,
    known: String,
    text: String,
    units: String,
    verdict: String,
    /// 効かないことを受け入れる理由 (`correct` の行だけ)。
    #[serde(default)]
    accept: Option<String>,
}

impl MoodProbe {
    /// 値 `v` が最初に現れる文の番号 (前のふるいで送らない発話は 1)。
    fn sentence(text: &str, v: &str) -> u32 {
        let Screened::Send(f) = prefilter(MODE_CHAT, text) else {
            return 1;
        };
        let at = split_v1(f.text())
            .iter()
            .position(|r| f.text()[r.clone()].contains(v));
        u32::try_from(at.unwrap_or(0) + 1).expect("fits")
    }

    /// 前の発話と訂正の発話の台帳から導く。
    fn derive(&self) -> Derived {
        let pair = |x: &str| -> (String, String) {
            let (a, v) = x.trim().split_once('=').expect("aspect=value");
            (a.to_owned(), v.to_owned())
        };
        let mut w = World::default();
        let before = w.say(&self.before);
        let known: Vec<Value> = self
            .known
            .split(';')
            .map(|x| {
                let (a, v) = pair(x);
                u(Self::sentence(&self.before, &v), &a, &v)
            })
            .collect();
        w.ledger(&[before], &known);
        let fix = w.say(&self.text);
        let units: Vec<Value> = self
            .units
            .split(';')
            .map(|x| {
                let parts: Vec<&str> = x.split(':').collect();
                let (a, v) = pair(parts[0]);
                let mut j = u(Self::sentence(&self.text, &v), &a, &v);
                for (key, part) in ["m", "tn", "e"].into_iter().zip(&parts[1..]) {
                    if !part.is_empty() {
                        j = with(j, key, part);
                    }
                }
                j
            })
            .collect();
        w.ledger_with(&[fix], &units, &[(1, &self.verdict)]);
        w.derive()
    }
}

/// B2 の `negated` を `fact` とみなすのは、利用者の訂正と言える形だけ (04 §5.2 の「訂正の型の叙法」)。誤った置き換えは
/// 0 件で、効かない訂正は、受け入れた理由のある行だけ。
#[test]
fn the_mood_of_a_correction_changes_only_for_allowed_forms() {
    #[derive(serde::Deserialize)]
    struct File {
        probe: Vec<MoodProbe>,
    }
    let root = std::env::var_os("CARGO_MANIFEST_DIR").map_or_else(
        || std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")),
        std::path::PathBuf::from,
    );
    let path = root.join("../../tests/memory-cases/v0.5/probes/correction-mood.toml");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let file: File = toml::from_str(&text).expect("the probe file");
    let (mut wrong, mut lost, mut stale, mut applied) = (vec![], vec![], vec![], 0);
    for p in &file.probe {
        let changed = p.derive().counts.note(crate::b3::Note::MoodFromCorrection) > 0;
        let line = format!("{}: {}", p.id, p.text);
        match (p.kind.as_str(), changed, p.accept.is_some()) {
            ("keep", true, _) => wrong.push(line),
            ("keep", false, _) | ("correct", false, true) => {}
            ("correct", true, false) => applied += 1,
            ("correct", false, false) => lost.push(line),
            ("correct", true, true) => stale.push(line),
            (k, ..) => panic!("{}: unknown kind {k}", p.id),
        }
    }
    assert!(wrong.is_empty(), "replaced by mistake: {wrong:#?}");
    assert!(lost.is_empty(), "lost corrections: {lost:#?}");
    assert!(stale.is_empty(), "remove `accept`: {stale:#?}");
    assert_eq!((file.probe.len(), applied), (153, 17));
}

// ---- 訂正の古い値の根拠 (04 §5.3 の「終えた発言の根拠」) ----

/// 最初の発話 `before` の値 `known` の後に、判定が `accept` の訂正 `text` (候補 `units`)。訂正の発話も返す。
fn corrected(before: &str, known: &Value, text: &str, units: &[Value]) -> (World, Id) {
    let mut w = World::default();
    let a = w.say(before);
    w.ledger(&[a], std::slice::from_ref(known));
    let b = w.say(text);
    w.ledger_with(&[b], units, &[(1, "accept")]);
    (w, b)
}

/// 値 (`aspect`=`value`) を忘れた後の、ターン `turn` の本文 (伏せ字にしないときは、`[非表示]` の範囲も `[伏せ字]` で
/// 示す)。
fn after_forget(
    w: &World,
    (aspect, value): (&str, &str),
    (redact, history): (bool, bool),
    turn: Id,
) -> String {
    use crate::govern::{ForgetOptions, ForgetWorld, Planned, TurnView, plan_forget};
    let d = w.derive();
    let turns: BTreeMap<Id, TurnView<'_>> = w
        .turns
        .iter()
        .map(|(id, t)| {
            let view = TurnView {
                id: *id,
                reply_to: None,
                rev: 0,
                text: Some(&t.text),
            };
            (*id, view)
        })
        .collect();
    let rules = Rules::bundled();
    let resolve = |s: &str| rules.resolve_entity(s);
    let world = ForgetWorld {
        key: &KEY,
        marker: "[伏せ字]",
        before: &d,
        directives: &w.directives,
        ledgers: &w.ledgers,
        turns: &turns,
        resolve: &resolve,
    };
    let options = ForgetOptions {
        redact,
        history,
        echo: true,
        others: false,
    };
    let id = id_at(T0 + 900_000_000, 9);
    let plan = match plan_forget(&world, find(&d, aspect, value), options, id).expect("a plan") {
        Planned::Ready(p) => p,
        other => panic!("{other:?}"),
    };
    if let Some(t) = plan.turns.iter().find(|t| t.id == turn) {
        return t.text.clone();
    }
    let hidden: Vec<Range<usize>> = plan
        .directive
        .hidden
        .iter()
        .filter(|s| s.turn == turn)
        .map(|s| s.start as usize..s.end as usize)
        .collect();
    crate::mask::apply_ranges(&w.turns[&turn].text, &hidden, "[伏せ字]")
}

/// 値を private にしたときに、想起で添えるターン `turn` の本文。
fn after_private(w: &World, (aspect, value): (&str, &str), turn: Id) -> String {
    use crate::mask::{Masker, PrivateUnit, TurnText};
    let d = w.derive();
    let unit = PrivateUnit::new(value, &find(&d, aspect, value).body.anchors);
    let exchange = [TurnText {
        id: turn,
        rev: 0,
        text: &w.turns[&turn].text,
    }];
    Masker::default()
        .mask_with(&exchange, "[伏せ字]", &[unit])
        .remove(0)
}

/// `corrected` の根拠の (値の範囲の本文, 根拠の文の本文)。
fn corrected_anchors(w: &World, aspect: &str, value: &str) -> Vec<(String, String)> {
    find(&w.derive(), aspect, value)
        .body
        .anchors
        .iter()
        .filter(|a| a.kind == AnchorKind::Corrected)
        .map(|a| {
            let at = |s: u32, e: u32| w.turns[&a.turn].text[s as usize..e as usize].to_owned();
            (at(a.start, a.end), at(a.s_start, a.s_end))
        })
        .collect()
}

/// private・今の値を履歴ごと忘れる・古い値だけを忘れる (戻すで今の値にしてから) のどれでも、訂正の発話の古い値が
/// 伏せられ、ほかは残る。`want` は、古い値だけを伏せた本文。`w` は、戻すを足して返す。
fn assert_hidden(mut w: World, aspect: &str, old: &str, new: &str, turn: Id, want: &str) {
    assert_eq!(after_private(&w, (aspect, old), turn), want, "private");
    let both = want.replace(new, "[伏せ字]");
    for redact in [true, false] {
        let got = after_forget(&w, (aspect, new), (redact, true), turn);
        assert_eq!(got, both, "with the history, redact {redact}");
    }
    w.directive(dict_directive(DirectiveOp::Revert, aspect, old));
    assert_eq!(state(&w.derive(), aspect, old), Some(UnitState::Live));
    for redact in [true, false] {
        let got = after_forget(&w, (aspect, old), (redact, false), turn);
        assert_eq!(got, want, "only the old value, redact {redact}");
    }
}

/// B2 が同じ新しい値を、`old` のある候補とない候補の 2 件で返し、許しの付かない方が先に今の値を置き換えても、
/// 置き換えられた単位に訂正の古い値の根拠が付く (単値と多値の属性、英語と日本語、候補の順に依らない)。
///
/// verifies: AC-FR-318-1, 04 §5.3 (終えた発言の根拠)
#[test]
fn the_old_value_is_anchored_when_a_twin_candidate_replaces_it() {
    for (before, aspect, old, text, new, want) in [
        (
            "My name is Ken.",
            "name",
            "Ken",
            "My name is Kenji, not Ken.",
            "Kenji",
            "My name is Kenji, not [伏せ字].",
        ),
        (
            "私は霧島台に住んでいます。",
            "residence",
            "霧島台",
            "私は霧島台じゃなくて港北台に住んでいます。",
            "港北台",
            "私は[伏せ字]じゃなくて港北台に住んでいます。",
        ),
        (
            "My hobby is chess.",
            "hobby",
            "chess",
            "My hobby is tennis, not chess.",
            "tennis",
            "My hobby is tennis, not [伏せ字].",
        ),
        (
            "趣味は将棋です。",
            "hobby",
            "将棋",
            "趣味は将棋じゃなくて囲碁です。",
            "囲碁",
            "趣味は[伏せ字]じゃなくて囲碁です。",
        ),
    ] {
        let twins = [u(1, aspect, new), with(u(1, aspect, new), "old", old)];
        let (w, b) = corrected(before, &u(1, aspect, old), text, &twins);
        let d = w.derive();
        let gone = find(&d, aspect, old);
        assert_eq!(gone.body.state, Some(UnitState::Superseded), "{text}");
        assert_eq!(gone.body.by, Some(find(&d, aspect, new).id), "{text}");
        assert_eq!(d.counts.correction(CorrectionReason::NoEffect), 1, "{text}");
        assert_eq!(
            corrected_anchors(&w, aspect, old),
            [(old.to_owned(), text.to_owned())],
            "{text}"
        );
        assert!(corrected_anchors(&w, aspect, new).is_empty(), "{text}");

        // 許しの付いた候補だけのふつうの訂正と、単位 (状態・根拠・時制・private) が同じ。
        let (plain, _) = corrected(before, &u(1, aspect, old), text, &twins[..1]);
        let plain = plain.derive();
        assert_eq!(plain.counts.correction(CorrectionReason::Applied), 1);
        assert_eq!(d.units, plain.units, "{text}");

        let swapped = [twins[1].clone(), twins[0].clone()];
        let (x, _) = corrected(before, &u(1, aspect, old), text, &swapped);
        assert_eq!(x.derive(), d, "{text}");
        assert_hidden(w, aspect, old, new, b, want);
    }
}

/// 型が 2 つの文にまたがる訂正の古い値の根拠の文は、古い値の文。
///
/// verifies: AC-FR-318-1, 04 §5.3 (終えた発言の根拠)
#[test]
fn the_anchor_of_the_old_value_names_its_own_sentence() {
    let known = u(1, "residence", "霧島台");
    for (text, s, want) in [
        (
            "霧島台ではありません。港北台です。",
            2,
            "[伏せ字]ではありません。港北台です。",
        ),
        (
            "港北台です。霧島台ではありません。",
            1,
            "港北台です。[伏せ字]ではありません。",
        ),
    ] {
        let units = [u(s, "residence", "港北台")];
        let (w, b) = corrected("私は霧島台に住んでいます。", &known, text, &units);
        assert_eq!(
            corrected_anchors(&w, "residence", "霧島台"),
            [("霧島台".to_owned(), "霧島台ではありません。".to_owned())],
            "{:#?}",
            w.derive().counts
        );
        assert_hidden(w, "residence", "霧島台", "港北台", b, want);
    }

    // 英語の型は文の区切りをまたがないが、文番号の文は空白の無い `!` でも切れる。
    let text = "It's Boulder!not Denver.";
    let (w, b) = corrected(
        "I live in Denver.",
        &u(1, "residence", "Denver"),
        text,
        &[u(1, "residence", "Boulder")],
    );
    assert_eq!(
        corrected_anchors(&w, "residence", "Denver"),
        [("Denver".to_owned(), "not Denver.".to_owned())]
    );
    let want = "It's Boulder!not [伏せ字].";
    assert_hidden(w, "residence", "Denver", "Boulder", b, want);

    // 新しい値の文は伏せない (新しい値が古い値の綴りを含んでいても)。
    let (mut w, b) = corrected(
        "私は大阪に住んでいます。",
        &u(1, "residence", "大阪"),
        "大阪ではありません。東大阪です。",
        &[u(2, "residence", "東大阪")],
    );
    w.directive(dict_directive(DirectiveOp::Revert, "residence", "大阪"));
    for redact in [true, false] {
        assert_eq!(
            after_forget(&w, ("residence", "大阪"), (redact, false), b),
            "[伏せ字]ではありません。東大阪です。"
        );
    }
}

/// 台帳に古い値の文が無ければ、根拠の文は古い値の範囲だけ。
///
/// verifies: 04 §5.3 (終えた発言の根拠)
#[test]
fn without_its_sentence_the_anchor_is_the_old_value_alone() {
    let text = "霧島台ではありません。港北台です。";
    let (mut w, b) = corrected(
        "私は霧島台に住んでいます。",
        &u(1, "residence", "霧島台"),
        text,
        &[u(2, "residence", "港北台")],
    );
    let body = &mut w.ledgers.last_mut().expect("a ledger").1;
    body.sentences.retain(|s| s.s != 1);
    assert_eq!(
        corrected_anchors(&w, "residence", "霧島台"),
        [("霧島台".to_owned(), "霧島台".to_owned())]
    );
    let want = "[伏せ字]ではありません。港北台です。";
    assert_hidden(w, "residence", "霧島台", "港北台", b, want);
}

/// 許しを使わず、今の値も置き換わらなければ、今の値のまま残った単位に根拠を足さない (後で別のターンで置き換わっても)。
///
/// verifies: 04 §5.3 (終えた発言の根拠)
#[test]
fn a_correction_that_replaces_nothing_adds_no_anchor() {
    let text = "My name is Kenji, not Ken.";
    let (mut w, b) = corrected(
        "My name is Ken.",
        &u(1, "name", "Ken"),
        text,
        &[u(1, "name", "Kenji")],
    );
    w.turns
        .get_mut(&b)
        .expect("the turn")
        .long
        .push(0..text.len());
    let d = w.derive();
    assert_eq!(state(&d, "name", "Ken"), Some(UnitState::Live));
    assert_eq!(state(&d, "name", "Kenji"), Some(UnitState::Contested));
    assert!(corrected_anchors(&w, "name", "Ken").is_empty());

    let c = w.say("My name is Kenta.");
    w.ledger(&[c], &[u(1, "name", "Kenta")]);
    assert_eq!(
        state(&w.derive(), "name", "Ken"),
        Some(UnitState::Superseded)
    );
    assert!(corrected_anchors(&w, "name", "Ken").is_empty());
}

/// 同じターンで、訂正の相手でない値を置き換えた候補は、その値に訂正の根拠を足さない。
///
/// verifies: 04 §5.3 (終えた発言の根拠)
#[test]
fn only_the_target_of_the_correction_is_anchored() {
    let mut w = World::default();
    let a = w.say("My hobbies are chess and shogi.");
    w.ledger(&[a], &[u(1, "hobby", "chess"), u(1, "hobby", "shogi")]);
    let text = "Instead of shogi, my hobby is tennis, not chess.";
    let b = w.say(text);
    let units = [
        u(1, "hobby", "tennis"),
        with(u(1, "hobby", "tennis"), "old", "shogi"),
    ];
    w.ledger_with(&[b], &units, &[(1, "accept")]);
    assert_eq!(
        state(&w.derive(), "hobby", "shogi"),
        Some(UnitState::Superseded)
    );
    assert!(corrected_anchors(&w, "hobby", "shogi").is_empty());
}

/// 根拠の文は、訂正のターンの文だけから選ぶ (同じ台帳の、位置の重なるほかのターンの文は使わない)。
///
/// verifies: 04 §5.3 (終えた発言の根拠)
#[test]
fn the_sentence_of_the_old_value_is_of_its_own_turn() {
    let mut w = World::default();
    let a = w.say("私は今も霧島台に住んでいます。");
    let b = w.say("霧島台ではありません。港北台です。");
    let units = [u(1, "residence", "霧島台"), u(3, "residence", "港北台")];
    w.ledger_with(&[a, b], &units, &[(1, "accept")]);
    assert_eq!(
        corrected_anchors(&w, "residence", "霧島台"),
        [("霧島台".to_owned(), "霧島台ではありません。".to_owned())]
    );
}

// ---- 採った対応付け (v0.6、04 §5.10・13 §6.6) ----

fn name_hex(name: &str) -> String {
    crate::value_key::name_key(&KEY, name).to_hex()
}

/// verifies: AC-FR-610-2 (承認した辞書の写しは属性の決め方で辞書の別名と同じに使い、写しの無い導出は変わらない)
#[test]
fn an_adopted_dictionary_map_resolves_the_free_aspect() {
    let mut w = World::default();
    let a = w.say("柴犬を飼っています。");
    w.ledger(&[a], &[u(1, "飼っている動物", "柴犬")]);
    let plain = w.derive();
    let x = find(&plain, "飼っている動物", "柴犬");
    assert!(x.body.free);
    w.maps.aspects.push(crate::AspectMap {
        mac: aspect_key(&KEY, "飼っている動物").to_hex(),
        attribute: "pet".to_owned(),
        src_vks: vec![x.body.vk.clone()],
    });
    let mapped = w.derive();
    let y = find(&mapped, "pet", "柴犬");
    assert!(!y.body.free);
    assert_ne!(x.id, y.id);
    // 出典の値が忘れるの `vks` に当たる写しは使わない (13 §12)。
    w.directive(dict_directive(DirectiveOp::Forget, "pet", "三毛猫"));
    let mut f = DirectiveBody::new(DirectiveOp::Forget);
    f.entity = Some("self".to_owned());
    f.aspect_mac = Some("00".repeat(32));
    f.vks = vec![x.body.vk.clone()];
    w.directive(f);
    let gone = w.derive();
    assert!(gone.units.iter().all(|u| u.body.aspect != "pet"));
}

/// verifies: 04 §5.10 (採った entity の別名は、呼び名の鍵が対のどちらかに当たる entity をまとめた後の呼び名へ写す)
#[test]
fn an_adopted_entity_alias_renames_the_entity() {
    let mut w = World::default();
    let a = w.say("タロは将棋が好きです。");
    w.ledger(&[a], &[with(u(1, "好きなこと", "将棋"), "e", "タロ")]);
    let b = w.say("太郎は釣りが好きです。");
    w.ledger(&[b], &[with(u(1, "好きなこと", "釣り"), "e", "太郎")]);
    let plain = w.derive();
    assert_eq!(find(&plain, "好きなこと", "将棋").body.entity, "タロ");
    w.maps.names.push(crate::NameMap {
        names: [name_hex("タロ"), name_hex("太郎")],
        canonical: name_hex("太郎"),
        src_vks: Vec::new(),
    });
    let renamed = w.derive();
    assert_eq!(find(&renamed, "好きなこと", "将棋").body.entity, "太郎");
    assert_eq!(find(&renamed, "好きなこと", "釣り").body.entity, "太郎");
    // まとめた後の呼び名に当たる候補が無ければ写さない。
    w.maps.names[0].canonical = name_hex("次郎");
    w.maps.names[0].names[1] = name_hex("次郎");
    assert_eq!(find(&w.derive(), "好きなこと", "将棋").body.entity, "タロ");
}

/// verifies: AC-FR-610-1 (指示の当たる単位の集合を根拠で比べ、対応付けで縮むことを見つける)
#[test]
fn a_map_that_moves_a_value_out_of_a_directive_is_seen_as_shrinking() {
    let mut w = World::default();
    let a = w.say("タロは将棋が好きです。");
    w.ledger(&[a], &[with(u(1, "好きなこと", "将棋"), "e", "タロ")]);
    let b = w.say("太郎は釣りが好きです。");
    w.ledger(&[b], &[with(u(1, "好きなこと", "釣り"), "e", "太郎")]);
    let mut p = DirectiveBody::new(DirectiveOp::Private);
    p.entity = Some("タロ".to_owned());
    p.aspect_mac = Some(aspect_key(&KEY, "好きなこと").to_hex());
    p.vks = vks("将棋");
    p.scope = Some("value_only".to_owned());
    let pid = w.directive(p);
    let before = w.derive();
    assert!(find(&before, "好きなこと", "将棋").body.private);
    assert_eq!(before.reach.by.get(&pid).map(BTreeSet::len), Some(1));
    // 写しの無い導出どうしは縮まない。
    assert!(w.derive().reach.shrunk_from(&before.reach).is_empty());
    w.maps.names.push(crate::NameMap {
        names: [name_hex("タロ"), name_hex("太郎")],
        canonical: name_hex("太郎"),
        src_vks: Vec::new(),
    });
    let after = w.derive();
    assert_eq!(after.reach.shrunk_from(&before.reach), vec![pid]);
}
