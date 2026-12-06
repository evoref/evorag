//! v0.3 の置き換えの回帰ケース (`tests/memory-cases/consolidation.toml`。v0.4 までは旧エンジンの `fold_cases.rs` が
//! 流した AC-FR-305-1 の事例) を、辞書の属性の `world` の単位に読み替えて、新しい導出 (B4、04 §5.3) で走らせる
//! (09 §3.5.1 の「置き換えと時制」)。
//!
//! 読み替えの規則 (事例の書式は `tests/memory-cases/README.md`):
//! - ターンは、そのまま記録のターンにする (UTC からのずれは `+09:00`)。
//! - 候補・訂正の段は、そのターン 1 つを区切りとする台帳 (B2 の出力) の要素にする (同じターンの段は同じ台帳に
//!   まとめる)。候補の `s` は entity (`e`)、文番号は、根拠 `e` の中の値の位置を含む文 (前のふるいの後の発話を文の
//!   分け方 v1 で分けたもの)。v0.3 の「続いた段を束として並べ直す」は、v0.5 では全件の導出が入力の順に畳むので
//!   要らない。
//! - 訂正の段 (検証済みの訂正) は、台帳の訂正の判定 `accept` と、その時点で `old` の値を持つ単位の (entity, 属性) の
//!   新しい値の候補 (`old` 付き) にする (04 §6 の「単位への効き方」。訂正は単位を作らず、同じ位置の新しい値の候補の
//!   置き換えの条件になる。DR07 と同じ形)。`old` の値の単位が無ければ (C19)、B2 はその発話から属性の値を出さない
//!   ので、候補を足さない。
//! - 操作は指示にする (時点は、その段より前の最後のターンの後)。`forget` は計画を作って当てる (伏せ字・台帳の
//!   掃除・`end`)。`delete_session` は、そのセッションのターンと台帳を除いて導き直し、`end` と「この値だけ」の
//!   private を足す (04 §7.1)。`rebuild_facts` は覚えを捨てて導き直す (v0.5 は全件の導出を定義にするので、それ
//!   だけ)。`shuffle` は、以後の導出で台帳・台帳の中の候補・指示を読む順を逆にする。
//! - 期待の `facts` は、その時点のすべての単位と完全に比べる。`Retracted` の行は比べない (v0.5 は忘れた値の単位を
//!   作らない、04 §7.2。その値の単位が無いことは完全に比べることで確かめる)。`sources` は根拠のターンの集合、`by`・
//!   `against` は相手の単位の値 (`"(deleted)"`・`"(retracted)"` は相手の単位が無い)。`table` はプロファイルの行
//!   (04 §5.4) の並び、`blocked` は印を解いていない忘れるの指示の値、`turns` はターンの本文。
//!
//! - `Contested` で `against = "(retracted)"` の行 (C35) は、`Superseded` (`by` なし) と読む。v0.5 は忘れた値の単位を
//!   作らないので、相手の無い矛盾は残らない。忘れると、導き直して今の値になる値に、忘れた値の根拠の最も新しい
//!   ターンの位置で `end` を足す (04 §7.4 の「`end` を足すとき」)。その位置より前に言った値は、そこで終わる。
//!
//! どの事例も除かない ([`EXCLUDED`] は空)。今の実装で通らない事例は [`KNOWN_GAPS`] に挙げ、通らないことを確かめる
//! (塞いだら一覧から外す)。

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::PathBuf;

use evorag_types::PromptLanguage;
use serde_json::{Value as Json, json};
use toml::{Table, Value};

use super::tests::id_at;
use super::*;
use crate::b3::{Dictionary, Rules};
use crate::corrections::{CORRECTION_V1, find_holes};
use crate::directive::{DirectiveBody, DirectiveOp, DirectiveOrigin, PrivateScope};
use crate::govern::{
    ForgetOptions, ForgetWorld, Planned, PlannedEnd, PlannedPrivate, Settle, TurnView, Unsettled,
    adopt_body, plan_forget, private_body, privates_on, release_body, settle_ends,
};
use crate::ledger::{ByteRange, CALL_SEGMENT, CorrInput, LedgerBody, LedgerOutput, SentenceSpan};
use crate::ledger_select::{Stage, StoredLedger};
use crate::prefilter::{MODE_CHAT, PREFILTER_V2, Screened, prefilter};
use crate::profile::{self, PROFILE_BUDGET};
use crate::sentences::{SPLITTER_V1, split_v1};
use crate::unit::{UnitLayer, UnitState, UnitTense};
use crate::value_key::{ForgetKey, value_key};

const KEY: ForgetKey = ForgetKey::from_bytes_const([7; 32]);

/// 新しい導出で意味を持たないので除く事例 (ID と理由)。v0.3 の事例は、すべて読み替えて通す。
const EXCLUDED: &[(&str, &str)] = &[];

/// 今の実装で通らない事例 (ID と見立て)。C21・C34 (今の値を消すと、より新しい `Contested` の値が `Live` になる) は、
/// 04 §7.4 の「根拠がすべて位置より後の値には `end` を足さない」と止め方 (`govern::settle_ends`) で塞いだ。
const KNOWN_GAPS: &[(&str, &str)] = &[];

fn cases() -> Vec<Table> {
    let dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    let path = dir.join("../../tests/memory-cases/consolidation.toml");
    let text = std::fs::read_to_string(&path).expect("consolidation.toml");
    let doc: Table = toml::from_str(&text).expect("parses");
    doc["case"]
        .as_array()
        .expect("cases")
        .iter()
        .map(|c| c.as_table().expect("a case is a table").clone())
        .collect()
}

fn str_of<'v>(t: &'v Table, k: &str) -> Option<&'v str> {
    t.get(k).and_then(Value::as_str)
}

/// `2026-01-05T10:00:00Z` を UNIX 時刻のミリ秒に。
fn parse_at(s: &str) -> i64 {
    let n = |r: Range<usize>| -> i64 { s[r].parse().expect("a number") };
    let (y, mo, d) = (n(0..4), n(5..7), n(8..10));
    let (h, mi, sec) = (n(11..13), n(14..16), n(17..19));
    // H. Hinnant の days_from_civil。
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    ((days * 24 + h) * 60 + mi) * 60_000 + sec * 1000
}

fn byte_range(r: &Range<usize>) -> ByteRange {
    ByteRange {
        start: u32::try_from(r.start).expect("fits"),
        end: u32::try_from(r.end).expect("fits"),
    }
}

struct Turn {
    id: Id,
    session: Id,
    speaker: Speaker,
    text: String,
    rev: u32,
}

/// 1 つのターンを区切りとする台帳の材料 (B2 の出力)。
#[derive(Default, Clone)]
struct Output {
    units: Vec<Json>,
    /// 訂正の判定 `accept` の数 (訂正の候補の番号は 1 から)。
    accepted: u32,
}

#[derive(Default)]
struct Run {
    case: String,
    language: Option<PromptLanguage>,
    turns: Vec<Turn>,
    names: BTreeMap<String, Id>,
    sessions: BTreeMap<String, Id>,
    outputs: BTreeMap<Id, Output>,
    /// ターンごとの台帳 (ID と本体)。忘れるの掃除の後は、掃除した本体。
    ledgers: BTreeMap<Id, (Id, LedgerBody)>,
    directives: Vec<(Id, DirectiveBody)>,
    /// 忘れるの指示 ((entity, 属性, 値) → 指示の ID)。`unblock` が指す。
    forgets: BTreeMap<(String, String, String), Id>,
    /// `shuffle` の後は、台帳・候補・指示を読む順を逆にする。
    shuffled: bool,
    /// これまでに書いた最後のターン (消したターンを含む。操作の時点はこの後)。
    latest: Option<Id>,
    seq: u16,
    problems: Vec<String>,
}

impl Run {
    fn fail(&mut self, msg: String) {
        let case = self.case.clone();
        self.problems.push(format!("{case}: {msg}"));
    }

    fn turn(&self, id: Id) -> &Turn {
        self.turns.iter().find(|t| t.id == id).expect("a turn")
    }

    fn name_of(&self, id: Id) -> String {
        self.names
            .iter()
            .find(|(_, v)| **v == id)
            .map_or_else(|| id.to_string(), |(k, _)| k.clone())
    }

    /// 操作の時点の ID (それまでに書いた最後のターンの後。消したセッションのターンを含む)。
    fn next_id(&mut self) -> Id {
        let latest = self.latest.expect("turns");
        self.seq += 1;
        id_at(latest.timestamp().as_millis() + 1, self.seq)
    }

    fn add_turn(&mut self, t: &Table) {
        let name = str_of(t, "id").expect("id").to_owned();
        let session = str_of(t, "session").expect("session").to_owned();
        let next = self.sessions.len();
        let session = *self
            .sessions
            .entry(session)
            .or_insert_with(|| id_at(0, u16::try_from(next + 1).expect("fits")));
        self.seq += 1;
        let id = id_at(parse_at(str_of(t, "at").expect("at")), self.seq);
        let speaker = match str_of(t, "role").unwrap_or("user") {
            "assistant" => Speaker::Assistant,
            _ => Speaker::User,
        };
        self.names.insert(name, id);
        self.latest = self.latest.max(Some(id));
        self.turns.push(Turn {
            id,
            session,
            speaker,
            text: str_of(t, "text").expect("text").to_owned(),
            rev: 0,
        });
    }

    /// ターン `turn` の、前のふるいの後の文 (保存した本文の位置)。
    fn sentences(&self, turn: Id) -> Vec<Range<usize>> {
        let text = &self.turn(turn).text;
        let Screened::Send(f) = prefilter(MODE_CHAT, text) else {
            return Vec::new();
        };
        split_v1(f.text())
            .into_iter()
            .map(|r| f.to_stored(r).expect("one piece"))
            .collect()
    }

    /// 本文の位置 `at` を含む文の番号 (1 から)。
    fn sentence_at(&mut self, turn: Id, at: usize) -> u32 {
        let found = self
            .sentences(turn)
            .iter()
            .position(|r| r.start <= at && at < r.end);
        if let Some(i) = found {
            u32::try_from(i + 1).expect("fits")
        } else {
            self.fail(format!("no sentence at {at} in {}", self.name_of(turn)));
            1
        }
    }

    /// ターンの台帳を、今の本文と材料から書き直す。
    fn write_ledger(&mut self, turn: Id) {
        let text = self.turn(turn).text.clone();
        let out = self.outputs.get(&turn).cloned().unwrap_or_default();
        let mut corr = Vec::new();
        if let Some(h) = find_holes(MODE_CHAT, &text) {
            corr.push(CorrInput {
                id: 1,
                turn,
                rev: self.turn(turn).rev,
                pattern: h.pattern.to_owned(),
                new: byte_range(&h.new),
                old: h.old.as_ref().map(byte_range),
                extra: Default::default(),
            });
        }
        let rev = self.turn(turn).rev;
        let sentences = self
            .sentences(turn)
            .iter()
            .enumerate()
            .map(|(i, r)| {
                SentenceSpan::new(
                    u32::try_from(i + 1).expect("fits"),
                    turn,
                    rev,
                    u32::try_from(r.start).expect("fits"),
                    u32::try_from(r.end).expect("fits"),
                )
            })
            .collect();
        let verdicts: Vec<Json> = (1..=out.accepted)
            .map(|id| json!({"id": id, "verdict": "accept"}))
            .collect();
        let mut output = LedgerOutput::default();
        output
            .set_section(LedgerOutput::KEYS, &Vec::<String>::new())
            .expect("keys");
        output
            .set_section(LedgerOutput::UNITS, &out.units)
            .expect("units");
        output
            .set_section(LedgerOutput::CORRECTIONS, &verdicts)
            .expect("corrections");
        let mut body = LedgerBody {
            call: CALL_SEGMENT.to_owned(),
            segment: Some(turn),
            schema: 1,
            variant: "v1".to_owned(),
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
        let id = match self.ledgers.get(&turn) {
            Some((id, _)) => *id,
            None => {
                self.seq += 1;
                id_at(turn.timestamp().as_millis(), 30_000 + self.seq)
            }
        };
        self.ledgers.insert(turn, (id, body));
    }

    /// 候補の段: そのターンの台帳に要素を足す。
    fn add_candidate(&mut self, c: &Table) {
        let turn = self.names[str_of(c, "turn").expect("turn")];
        let value = str_of(c, "v").expect("v");
        let text = self.turn(turn).text.clone();
        let at = str_of(c, "e")
            .and_then(|e| text.find(e).map(|i| i + e.find(value).unwrap_or(0)))
            .or_else(|| text.find(value))
            .unwrap_or(0);
        let s = self.sentence_at(turn, at);
        let unit = json!({
            "s": s,
            "l": "world",
            "e": str_of(c, "s").unwrap_or("self"),
            "a": str_of(c, "a").expect("a"),
            "v": value,
            "m": str_of(c, "m").unwrap_or("fact"),
            "tn": str_of(c, "tn").unwrap_or("current"),
            "old": str_of(c, "old").unwrap_or(""),
            "when": "",
        });
        self.outputs.entry(turn).or_default().units.push(unit);
        self.write_ledger(turn);
    }

    /// 訂正の段: 台帳の訂正の判定 `accept` と、`old` の値の単位の (entity, 属性) の新しい値の候補。
    fn add_correction(&mut self, c: &Table) {
        let turn = self.names[str_of(c, "turn").expect("turn")];
        let old = str_of(c, "old").expect("old");
        let new = str_of(c, "new").expect("new");
        let before = self.derive();
        let group = before
            .units
            .iter()
            .find(|u| u.body.layer == UnitLayer::World && u.body.value == old)
            .map(|u| (u.body.entity.clone(), u.body.aspect.clone()));
        self.outputs.entry(turn).or_default().accepted += 1;
        if let Some((entity, aspect)) = group {
            let text = self.turn(turn).text.clone();
            let at = text.rfind(new).unwrap_or(0);
            let s = self.sentence_at(turn, at);
            self.outputs.entry(turn).or_default().units.push(json!({
                "s": s, "l": "world", "e": entity, "a": aspect, "v": new, "m": "fact",
                "tn": "current", "old": old, "when": "",
            }));
        }
        self.write_ledger(turn);
    }

    fn turn_inputs(&self) -> BTreeMap<Id, TurnInput<'_>> {
        let mut order: Vec<&Turn> = self.turns.iter().collect();
        order.sort_by_key(|t| t.id);
        let mut last: BTreeMap<Id, Id> = BTreeMap::new();
        order
            .into_iter()
            .map(|t| {
                (
                    t.id,
                    TurnInput {
                        session: t.session,
                        prev: last.insert(t.session, t.id),
                        speaker: t.speaker,
                        rev: t.rev,
                        text: &t.text,
                        tz_offset: Some(540),
                        long_inputs: &[],
                    },
                )
            })
            .collect()
    }

    /// 今の入力で全件を導く (覚えは毎回捨てる。`rebuild_facts` と同じ)。
    fn derive(&self) -> Derived {
        let mut ledgers: Vec<(Id, LedgerBody)> = Vec::new();
        for (turn, (id, body)) in &self.ledgers {
            let mut body = body.clone();
            // 候補の順を逆にする (掃除していない台帳だけ。`shuffle` の事例に忘れるは無い)。
            if self.shuffled
                && let Some(out) = self.outputs.get(turn)
            {
                let mut items = out.units.clone();
                items.reverse();
                body.output
                    .set_section(LedgerOutput::UNITS, &items)
                    .expect("units");
            }
            ledgers.push((*id, body));
        }
        let mut listed = self.directives.clone();
        if self.shuffled {
            ledgers.reverse();
            listed.reverse();
        }
        let turns = self.turn_inputs();
        let selected: Vec<Selected<'_>> = ledgers
            .iter()
            .map(|(id, body)| Selected {
                ledger: StoredLedger { id: *id, body },
                stage: Stage::Current,
            })
            .collect();
        let rules = Rules::bundled();
        let directives = DirectiveSet::new(listed, "[伏せ字]", |s| rules.resolve_entity(s));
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
            maps: crate::LearnedMaps::none(),
        };
        super::derive(&inputs, &mut GateCache::new())
    }

    /// 段の `target` の単位 (今の入力で導いた結果から)。
    fn unit_of(&mut self, op: &Table) -> Option<DerivedUnit> {
        let (entity, aspect, value) = target_of(op);
        let found =
            self.derive().units.into_iter().find(|u| {
                u.body.entity == entity && u.body.aspect == aspect && u.body.value == value
            });
        if found.is_none() {
            self.fail(format!("no unit {entity}/{aspect}={value}"));
        }
        found
    }

    fn push_directive(&mut self, b: DirectiveBody) -> Id {
        let id = self.next_id();
        self.directives.push((id, b));
        id
    }

    fn op(&mut self, op: &Table) {
        match str_of(op, "kind").expect("kind") {
            "private" => {
                if let Some(u) = self.unit_of(op) {
                    let scope = match str_of(op, "scope") {
                        Some("value_only") => PrivateScope::ValueOnly,
                        _ => PrivateScope::Successors,
                    };
                    self.push_directive(private_body(&KEY, &u, scope));
                }
            }
            "private_off" => {
                if let Some(u) = self.unit_of(op) {
                    let rules = Rules::bundled();
                    let set =
                        DirectiveSet::new(self.directives.iter().cloned(), "[伏せ字]", |s| {
                            rules.resolve_entity(s)
                        });
                    let targets = privates_on(&set, &KEY, &u);
                    if targets.is_empty() {
                        self.fail("no private directive on the row".to_owned());
                    }
                    for t in targets {
                        self.push_directive(release_body(DirectiveOp::PrivateOff, t));
                    }
                }
            }
            "accept" => {
                if let Some(u) = self.unit_of(op) {
                    self.push_directive(adopt_body(&KEY, &u, DirectiveOp::Accept));
                }
            }
            "revert" => {
                if let Some(u) = self.unit_of(op) {
                    self.push_directive(adopt_body(&KEY, &u, DirectiveOp::Revert));
                }
            }
            "unblock" => {
                let target = target_of(op);
                match self.forgets.get(&target).copied() {
                    Some(f) => {
                        self.push_directive(release_body(DirectiveOp::Unblock, f));
                    }
                    None => self.fail(format!("no forget directive for {target:?}")),
                }
            }
            "delete_session" => self.delete_session(op),
            "forget" => self.forget(op),
            // 全件の導出を定義にするので、作り直しは導き直すことと同じ (期待の段で導く)。
            "rebuild_facts" => {}
            "shuffle" => self.shuffled = true,
            k => self.fail(format!("unknown op {k}")),
        }
    }

    /// `delete_session`: セッションのターンと台帳を除いて導き直し、前の結果と比べた `end` と「この値だけ」の private を
    /// 足す (返るものが無くなるまで、04 §7.1・§7.4・§7.5)。
    fn delete_session(&mut self, op: &Table) {
        let session = self.sessions[str_of(op, "session").expect("session")];
        let before = self.derive();
        let gone: BTreeSet<Id> = self
            .turns
            .iter()
            .filter(|t| t.session == session)
            .map(|t| t.id)
            .collect();
        self.turns.retain(|t| t.session != session);
        self.ledgers.retain(|t, _| !gone.contains(t));
        self.outputs.retain(|t, _| !gone.contains(t));
        let existing = self.directives.clone();
        let settled = settle_ends(
            Settle {
                before: &before,
                key: &KEY,
                origin: DirectiveOrigin::Delete,
                privates: true,
                directives: &existing,
            },
            |ends, privates| {
                for b in ends
                    .iter()
                    .map(PlannedEnd::body)
                    .chain(privates.iter().map(PlannedPrivate::body))
                {
                    self.push_directive(b);
                }
                self.derive()
            },
        );
        self.settled(settled.map(|s| s.fallback), "delete");
    }

    /// 繰り返しの結果を確かめる: 受け皿は想定の外なので、事例では使わない (04 §7.4)。
    fn settled(&mut self, fallback: Result<usize, Unsettled>, op: &str) {
        match fallback {
            Ok(0) => {}
            Ok(n) => self.fail(format!("the {op} ends used the fallback {n} times")),
            Err(_) => self.fail(format!("the {op} ends do not settle")),
        }
    }

    /// `forget`: 計画を作って当て (伏せ字・指示・台帳の掃除)、導き直して `end` を足す (04 §7.1〜§7.4)。
    fn forget(&mut self, op: &Table) {
        let target = target_of(op);
        let options = ForgetOptions {
            redact: op.get("redact").and_then(Value::as_bool).unwrap_or(true),
            history: op.get("history").and_then(Value::as_bool).unwrap_or(false),
            echo: op.get("echo").and_then(Value::as_bool).unwrap_or(true),
            others: op.get("others").and_then(Value::as_bool).unwrap_or(false),
        };
        let before = self.derive();
        let Some(unit) = before
            .units
            .iter()
            .find(|u| {
                u.body.entity == target.0 && u.body.aspect == target.1 && u.body.value == target.2
            })
            .cloned()
        else {
            self.fail(format!("no unit {target:?} to forget"));
            return;
        };
        let id = {
            let latest = self.latest.expect("turns");
            id_at(latest.timestamp().as_millis() + 1, self.seq + 1)
        };
        let planned = {
            let mut order: Vec<&Turn> = self.turns.iter().collect();
            order.sort_by_key(|t| t.id);
            let mut last_user: BTreeMap<Id, Id> = BTreeMap::new();
            let mut views: BTreeMap<Id, TurnView<'_>> = BTreeMap::new();
            for t in order {
                let reply_to = match t.speaker {
                    Speaker::User => {
                        last_user.insert(t.session, t.id);
                        None
                    }
                    Speaker::Assistant => last_user.get(&t.session).copied(),
                };
                views.insert(
                    t.id,
                    TurnView {
                        id: t.id,
                        reply_to,
                        rev: t.rev,
                        text: Some(&t.text),
                    },
                );
            }
            let rules = Rules::bundled();
            let resolve = |s: &str| rules.resolve_entity(s);
            let ledgers: Vec<(Id, LedgerBody)> = self.ledgers.values().cloned().collect();
            let world = ForgetWorld {
                key: &KEY,
                marker: "[伏せ字]",
                before: &before,
                directives: &self.directives,
                ledgers: &ledgers,
                turns: &views,
                resolve: &resolve,
            };
            plan_forget(&world, &unit, options, id)
        };
        let plan = match planned {
            Ok(Planned::Ready(p)) => *p,
            Ok(other) => {
                let what = match other {
                    Planned::Aborted(w) => format!("aborted: {w:?}"),
                    _ => "not a value row".to_owned(),
                };
                self.fail(format!("the forget was not planned: {what}"));
                return;
            }
            Err(e) => {
                self.fail(format!("the forget could not be planned: {e}"));
                return;
            }
        };
        self.seq += 1;
        self.directives.push((id, plan.directive.clone()));
        self.forgets.insert(target, id);
        for t in &plan.turns {
            if let Some(turn) = self.turns.iter_mut().find(|x| x.id == t.id) {
                turn.text.clone_from(&t.text);
                turn.rev = t.rev_after;
            }
        }
        for l in &plan.ledgers {
            if let Some(x) = self.ledgers.values_mut().find(|(i, _)| *i == l.id) {
                x.1 = l.body.clone();
            }
        }
        let existing = self.directives.clone();
        let settled = settle_ends(
            Settle {
                before: &before,
                key: &KEY,
                origin: DirectiveOrigin::User,
                privates: false,
                directives: &existing,
            },
            |ends, _| {
                for e in ends {
                    let mut b = e.body();
                    b.cause = Some(id);
                    self.push_directive(b);
                }
                self.derive()
            },
        );
        self.settled(settled.map(|s| s.fallback), "forget");
    }

    fn expect(&mut self, e: &Table) {
        let d = self.derive();
        if let Some(facts) = e.get("facts").and_then(Value::as_array) {
            self.compare_facts(&d, facts);
        }
        if let Some(table) = e.get("table").and_then(Value::as_array) {
            let want: Vec<String> = table
                .iter()
                .map(|v| v.as_str().expect("a row").to_owned())
                .collect();
            let got = self.profile_rows(&d);
            if got != want {
                self.fail(format!("table {got:?}, want {want:?}"));
            }
        }
        if let Some(blocked) = e.get("blocked").and_then(Value::as_array) {
            let released: BTreeSet<Id> = self
                .directives
                .iter()
                .filter(|(_, b)| b.op() == DirectiveOp::Unblock)
                .filter_map(|(_, b)| b.target)
                .collect();
            let mut got: Vec<(String, String, String)> = self
                .forgets
                .iter()
                .filter(|(_, id)| !released.contains(id))
                .map(|(k, _)| k.clone())
                .collect();
            let mut want: Vec<(String, String, String)> = blocked
                .iter()
                .map(|b| {
                    let b = b.as_table().expect("a mark");
                    (
                        str_of(b, "s").unwrap_or("self").to_owned(),
                        str_of(b, "a").expect("a").to_owned(),
                        str_of(b, "v").expect("v").to_owned(),
                    )
                })
                .collect();
            got.sort();
            want.sort();
            if got != want {
                self.fail(format!("blocked {got:?}, want {want:?}"));
            }
            // 印は、忘れた値の鍵を持つ (印を解いていない忘れるの指示は、その値に当たる)。
            for (entity, aspect, value) in &want {
                let vk = value_key(&KEY, value).to_hex();
                let held = self.directives.iter().any(|(id, b)| {
                    b.op() == DirectiveOp::Forget
                        && !released.contains(id)
                        && b.entity.as_deref() == Some(entity)
                        && b.aspect.as_deref() == Some(aspect)
                        && b.vks.contains(&vk)
                });
                if !held {
                    self.fail(format!("no forget mark for {entity}/{aspect}={value}"));
                }
            }
        }
        if let Some(turns) = e.get("turns").and_then(Value::as_array) {
            for t in turns {
                let t = t.as_table().expect("a turn");
                let id = self.names[str_of(t, "id").expect("id")];
                let want = str_of(t, "text").expect("text");
                let got = self.turn(id).text.clone();
                if got != want {
                    self.fail(format!(
                        "turn {} is {got:?}, want {want:?}",
                        self.name_of(id)
                    ));
                }
            }
        }
    }

    fn compare_facts(&mut self, d: &Derived, facts: &[Value]) {
        let want: Vec<&Table> = facts
            .iter()
            .map(|f| f.as_table().expect("a fact"))
            .filter(|f| str_of(f, "state") != Some("Retracted"))
            .collect();
        let value_of = |id: Option<Id>| id.and_then(|i| d.get(i)).map(|u| u.body.value.clone());
        let mut matched = BTreeSet::new();
        for w in &want {
            let entity = str_of(w, "s").unwrap_or("self");
            let aspect = str_of(w, "a").expect("a");
            let value = str_of(w, "v").expect("v");
            let Some(u) = d.units.iter().find(|u| {
                u.body.entity == entity && u.body.aspect == aspect && u.body.value == value
            }) else {
                let have = summary(self, d);
                self.fail(format!("no unit {entity}/{aspect}={value} in {have:#?}"));
                continue;
            };
            matched.insert(u.id);
            let b = &u.body;
            let label = format!("{entity}/{aspect}={value}");
            if b.layer != UnitLayer::World || b.free {
                self.fail(format!("{label} is not a dictionary world unit"));
            }
            let state = match b.state {
                Some(UnitState::Live) => "Live",
                Some(UnitState::Contested) => "Contested",
                Some(UnitState::Superseded) => "Superseded",
                None => "(none)",
            };
            let mut want_state = str_of(w, "state").expect("state");
            // 相手の忘れた値の矛盾は、忘れた値の位置の `end` で終わる (上の読み替えの規則)。
            if want_state == "Contested" && str_of(w, "against") == Some("(retracted)") {
                want_state = "Superseded";
                if b.by.is_some() {
                    self.fail(format!("{label} has a by, want none"));
                }
            }
            if state != want_state {
                self.fail(format!("{label} is {state}, want {want_state}"));
            }
            let tense = match b.tense {
                UnitTense::Current => "current",
                UnitTense::Planned => "planned",
                UnitTense::Past => "past",
            };
            let want_tense = str_of(w, "tn").unwrap_or("current");
            if tense != want_tense {
                self.fail(format!("{label} has tense {tense}, want {want_tense}"));
            }
            let private = w.get("private").and_then(Value::as_bool).unwrap_or(false);
            if b.private != private {
                self.fail(format!("{label} private {}, want {private}", b.private));
            }
            let sources: BTreeSet<String> =
                b.anchors.iter().map(|a| self.name_of(a.turn)).collect();
            let want_sources: BTreeSet<String> = w["sources"]
                .as_array()
                .expect("sources")
                .iter()
                .map(|s| s.as_str().expect("a turn").to_owned())
                .collect();
            if sources != want_sources {
                self.fail(format!(
                    "{label} has sources {sources:?}, want {want_sources:?}"
                ));
            }
            for (field, got) in [("by", b.by), ("against", b.against)] {
                let Some(want) = str_of(w, field) else {
                    continue;
                };
                if want_state == "Superseded" && field == "against" {
                    continue;
                }
                let got_value = value_of(got);
                let ok = match want {
                    // 相手の単位が無い (消したセッションの値・忘れた値)。
                    "(deleted)" | "(retracted)" => got_value.is_none(),
                    v => got_value.as_deref() == Some(v),
                };
                if !ok {
                    self.fail(format!("{label} has {field} {got_value:?}, want {want}"));
                }
            }
        }
        for u in &d.units {
            if !matched.contains(&u.id) {
                let b = &u.body;
                self.fail(format!(
                    "an unexpected unit {}/{}={} {:?}",
                    b.entity, b.aspect, b.value, b.state
                ));
            }
        }
    }

    /// プロファイルの行 (`entity/aspect/value`、04 §5.4)。
    fn profile_rows(&self, d: &Derived) -> Vec<String> {
        let language = self.language.unwrap_or(PromptLanguage::Ja);
        let rows = profile::rows(
            d.units.iter().map(|u| (u.id, &u.body)),
            Dictionary::bundled(),
            &Rules::bundled(),
            language,
        );
        profile::render(&rows, language, PROFILE_BUDGET, |s| s.chars().count())
            .map(|p| {
                p.units
                    .iter()
                    .map(|id| {
                        let b = &d.get(*id).expect("a unit").body;
                        format!("{}/{}/{}", b.entity, b.aspect, b.value)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn target_of(op: &Table) -> (String, String, String) {
    let t = op["target"].as_table().expect("target");
    (
        str_of(t, "s").unwrap_or("self").to_owned(),
        str_of(t, "a").expect("a").to_owned(),
        str_of(t, "v").expect("v").to_owned(),
    )
}

fn summary(run: &Run, d: &Derived) -> Vec<String> {
    d.units
        .iter()
        .map(|u| {
            let b = &u.body;
            let anchors: Vec<String> = b.anchors.iter().map(|a| run.name_of(a.turn)).collect();
            format!(
                "{}/{}={} {:?} {:?} p={} by={:?} against={:?} anchors={anchors:?}",
                b.entity,
                b.aspect,
                b.value,
                b.state,
                b.tense,
                b.private,
                b.by.and_then(|i| d.get(i)).map(|x| x.body.value.clone()),
                b.against
                    .and_then(|i| d.get(i))
                    .map(|x| x.body.value.clone()),
            )
        })
        .collect()
}

fn run_case(case: &Table) -> Vec<String> {
    let mut run = Run {
        case: str_of(case, "id").expect("id").to_owned(),
        language: str_of(case, "lang").map(|l| PromptLanguage::parse(l).expect("a language")),
        ..Run::default()
    };
    for step in case["step"].as_array().expect("steps") {
        let step = step.as_table().expect("a step");
        if let Some(t) = step.get("turn").and_then(Value::as_table) {
            run.add_turn(t);
        } else if let Some(c) = step.get("candidate").and_then(Value::as_table) {
            run.add_candidate(c);
        } else if let Some(c) = step.get("correction").and_then(Value::as_table) {
            run.add_correction(c);
        } else if let Some(op) = step.get("op").and_then(Value::as_table) {
            run.op(op);
        } else if let Some(e) = step.get("expect").and_then(Value::as_table) {
            run.expect(e);
        } else {
            run.fail(format!("an unknown step {step:?}"));
        }
    }
    run.problems
}

/// v0.3 の置き換えの回帰ケース (AC-FR-305-1 の事例) を、辞書の属性の `world` の単位に読み替えて全件通す。除く
/// 事例は [`EXCLUDED`] だけ (理由と仕様の節を添える)。
///
/// verifies: AC-FR-315-3, 04 §5.3 (単値・多値・`Contested`・`old`・時制・否定・訂正の向き), 04 §6, 04 §7.4・§7.5
#[test]
fn v03_consolidation_cases_pass_on_dictionary_world_units() {
    let all = cases();
    let mut problems = Vec::new();
    let mut ran = 0;
    for case in &all {
        let id = str_of(case, "id").expect("id");
        if EXCLUDED.iter().any(|(x, _)| *x == id) {
            continue;
        }
        ran += 1;
        let found = run_case(case);
        if KNOWN_GAPS.iter().any(|(x, _)| *x == id) {
            // 通らないことを確かめる (塞いだら一覧から外す)。
            if found.is_empty() || !found.iter().all(|p| p.contains("do not settle")) {
                problems.push(format!(
                    "{id} is listed in KNOWN_GAPS but now gives {found:?}"
                ));
            }
            continue;
        }
        problems.extend(found);
    }
    assert!(
        problems.is_empty(),
        "{} problems:\n{}",
        problems.len(),
        problems.join("\n")
    );
    assert_eq!(ran + EXCLUDED.len(), all.len());
    assert!(ran >= 38, "every v0.3 case runs: {ran}");
}
