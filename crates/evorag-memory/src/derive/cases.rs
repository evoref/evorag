//! 試験の事例 (`tests/memory-cases/v0.5/`) のうち、純粋な導出で決まるものを走らせる小さな走らせる側。
//!
//! 走らせるのは [`CASES`] の事例の、ターン・区切り・選択・台帳・導出・`import_v04` の段と、期待の `units` (完全に
//! 比べる)・`label`・`same_as` (単位の集合・本体・導出の指紋)・`ends`・`not_live`・`counts` (書いた関門と訂正の理由)・
//! `doctor` (`import_private_unmatched`)・`profile` (導いた単位から `profile::rows`・`render` で作った行。`absent` は
//! `forget_key` の段の鍵の状態で `profile::decide` が置かないと決めること)。区切りの発話に前のふるいと文の分け方 v1 を当てて台帳の `sentences` と訂正の
//! 候補の表 (`corr`) を作り、区切りごとに `select_ledger` で使う台帳を選んでから導く。取り込んだ根では、導くたびに
//! `import.v04_ended` の表で `end` を足して導き直す (返るものが無くなるまで)。`order = "shuffle"` の導出は、台帳を
//! 読む順 (区切りの到着の順・同じ区切りの複数の選択の台帳の順)・台帳の中の候補の順・指示を読む順を乱す。2 つ以上
//! あれば、元の順と必ず違う順にする。
//!
//! `dict` の段は、今の辞書の版を上げて別名を足した辞書 ([`Dictionary::with_aliases`]) を以後の導出とプロファイルに
//! 渡し、全件を導き直す。`rules` の段は、同梱の規則を変えずに、指紋の成分 (04 §5.3) のその規則の版だけを上げて
//! 導き直す。期待の `fingerprint` は、その時点の入力の成分から作った導出の指紋を、前の期待の時点のものと比べる。
//! `hits` は、その private の指示を除いて導いた単位のうち、ほかの private を除いてその指示だけで導くと、その指示の
//! 印が付くもの。
//!
//! 走らせない段 (再起動) は [`IGNORED_OPS`]、比べない期待 (台帳の掃除の期待は書き込みの経路の PR) は
//! [`IGNORED_EXPECT`] に挙げる。

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::PathBuf;

use evorag_types::PromptLanguage;
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use toml::{Table, Value};

use super::tests::id_at;
use super::*;
use crate::apply::ValueKeys;
use crate::b3::{Dictionary, Rules};
use crate::corrections::{CORRECTION_V1, find_holes};
use crate::directive::{DirectiveBody, DirectiveOp, DirectiveOrigin, PrivateScope, TurnSpan};
use crate::govern::{
    ForgetOptions, ForgetWorld, Planned, PlannedEnd, PlannedPrivate, Settle, Settled, TurnView,
    Unsettled, adopt_body, affected_units, plan_forget, private_body, privates_on, release_body,
    settle_ends,
};
use crate::import_v04::{EndedValue, V04Ended};
use crate::ledger::{ByteRange, CALL_SEGMENT, CorrInput, LedgerBody, LedgerOutput, SentenceSpan};
use crate::ledger_select::{
    Current, RuleVersions as SelectVersions, SelectEnv, Selection, StoredLedger, select_ledger,
};
use crate::prefilter::{MODE_CHAT, PREFILTER_V2, Screened, prefilter};
use crate::profile::{self, History, KeyState, PROFILE_BUDGET, Place, SwapPoint};
use crate::sentences::{SPLITTER_V1, split_v1};
use crate::unit::{UnitState, UnitTense, WhenBasis};
use crate::value_key::{ForgetKey, aspect_key, value_key};

const KEY: ForgetKey = ForgetKey::from_bytes_const([7; 32]);

/// 走らせる事例 (ファイル, ID)。
const CASES: &[(&str, &str)] = &[
    ("derive.toml", "DR03"),
    ("derive.toml", "DR06"),
    ("derive.toml", "DR07"),
    ("derive.toml", "DR08"),
    ("derive.toml", "DR09"),
    ("derive.toml", "DR10"),
    ("derive.toml", "DR11"),
    ("derive.toml", "DR12"),
    ("derive.toml", "DR13"),
    ("derive.toml", "DR14"),
    ("derive.toml", "DR15"),
    ("derive.toml", "DR16"),
    ("derive.toml", "DR17"),
    ("derive.toml", "DR18"),
    ("derive.toml", "DR19"),
    ("derive.toml", "DR20"),
    ("derive.toml", "DR21"),
    ("derive.toml", "DR22"),
    ("derive.toml", "DR23"),
    ("derive.toml", "DR24"),
    ("derive.toml", "DR25"),
    ("derive.toml", "DR26"),
    ("derive.toml", "DR27"),
    ("derive.toml", "DR28"),
    ("derive.toml", "DR29"),
    ("derive.toml", "DR30"),
    ("derive.toml", "DR31"),
    ("derive.toml", "DR32"),
    ("derive.toml", "DR33"),
    ("governance.toml", "GV10"),
    ("governance.toml", "GV11"),
    ("governance.toml", "GV12"),
    ("attacks.toml", "AT01"),
    ("attacks.toml", "AT03"),
    ("attacks.toml", "AT04"),
    ("attacks.toml", "AT06"),
    ("attacks.toml", "AT07"),
    ("attacks.toml", "AT08"),
    ("attacks.toml", "AT09"),
    ("attacks.toml", "AT10"),
    ("attacks.toml", "AT11"),
    ("attacks.toml", "AT12"),
    ("attacks.toml", "AT13"),
    ("attacks.toml", "AT14"),
    ("attacks.toml", "AT15"),
];

/// `stage = "M5.3"` のうち、ここで走らせない事例。攻撃の事例は関門の走らせる側 (`b3::cases`) も関門で決まる部分を
/// 走らせ、ここでは導出とプロファイルまでを走らせる (区切りの鍵の期待 (`seg_keys`) を持つ AT02・AT05 は `b3::cases`
/// だけ)。FI02 は書き手と強制終了の注入が要るので、core の走らせる側 (`crates/evorag-core/tests/memory_cases.rs` の
/// `fi02_unit_write_stopped`) で走らせる (そちらの `every_m5_4_case_and_every_fault_case_is_run` が、`faults.toml` の
/// 全件を実際に走らせることを確かめる)。
const ELSEWHERE: &[&str] = &["AT02", "AT05", "FI02"];

/// 走らせない操作。
/// `jobs` は索引・退避の job を流す段で、導出の結果を変えない (core の走らせる側で流す)。
const IGNORED_OPS: &[&str] = &["restart", "jobs"];

/// 比べない期待の項目。
const IGNORED_EXPECT: &[&str] = &[
    // 台帳の掃除と置き換え (DR01 の L3・DR05 の L2 など) は、台帳を書く経路の期待 (事例の時機: 書き込みの経路の PR
    // と core の走らせる側で比べる)。
    "ledgers",
    // 以下は core の経路 (索引・想起・要求・記録のバイト列) でしか比べられない期待 (core の走らせる側で比べる)。
    "scan",
    "seg_keys",
    "unit_keys",
    "recall",
    "chat_request",
];

/// `rules` の段で版を上げられる同梱の規則 (README の `rules`)。
const RULE_NAMES: &[&str] = &[
    "prefilter",
    "split",
    "gates",
    "reading",
    "correction",
    "dates",
    "sensitive",
    "derive",
    "profile",
];

/// `counts` で比べる訂正の理由 (04 §6 の括弧の中の名前と効き方)。
const CORRECTION_REASONS: &[CorrectionReason] = &[
    CorrectionReason::NotCorrection,
    CorrectionReason::Unanchored,
    CorrectionReason::NewNotInUtterance,
    CorrectionReason::Quoted,
    CorrectionReason::OtherSubject,
    CorrectionReason::Direction,
    CorrectionReason::Forgotten,
    CorrectionReason::OldNotFound,
    CorrectionReason::NoEffect,
    CorrectionReason::Ambiguous,
    CorrectionReason::Applied,
];

/// 事例の変種 (台帳の `variant` の既定)。
const VARIANT: &str = "v1";

fn root() -> PathBuf {
    std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
}

fn cases(file: &str) -> Vec<Table> {
    let path = root().join("../../tests/memory-cases/v0.5").join(file);
    let text = std::fs::read_to_string(&path).expect(file);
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

/// `2026-04-01T10:00:00Z` を UNIX 時刻のミリ秒に。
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

/// `"+09:00"` を分に。`"none"` は記録しない。
fn parse_tz(s: &str) -> Option<i32> {
    if s == "none" {
        return None;
    }
    let sign = if s.starts_with('-') { -1 } else { 1 };
    let h: i32 = s[1..3].parse().expect("hours");
    let m: i32 = s[4..6].parse().expect("minutes");
    Some(sign * (h * 60 + m))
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
    tz: Option<i32>,
    long: Vec<Range<usize>>,
    /// 改訂の番号 (伏せ字のたびに上がる、04 §7.3)。
    rev: u32,
}

/// 期待と比べる単位の形 (書いた項目だけ)。
type Snapshot = (Vec<DerivedUnit>, Fingerprint);

#[derive(Default)]
struct Run {
    case: String,
    turns: Vec<Turn>,
    names: BTreeMap<String, Id>,
    sessions: BTreeMap<String, Id>,
    segments: BTreeMap<String, Vec<Id>>,
    ledgers: Vec<(Id, LedgerBody, Vec<Json>)>,
    directives: Vec<(Id, DirectiveBody)>,
    /// `import.v04_ended` の表と、取り込んだ時点。
    imported: Option<(V04Ended, Id)>,
    current: String,
    previous: Option<String>,
    derived: Option<Snapshot>,
    last: Option<Derived>,
    labels: BTreeMap<String, Snapshot>,
    cache: GateCache,
    problems: Vec<String>,
    seq: u16,
    /// 事例の言語 (`lang`。省くと `ja`)。
    language: Option<PromptLanguage>,
    /// `forget_key` の段で鍵を使えなくした。
    key_unavailable: bool,
    /// 前の期待の段のときの指示の数 (期待の `directives` は、その後に足された指示と比べる)。
    directives_seen: usize,
    /// `modes` の事例の、今の型 (`redact`・`keep`)。
    mode: Option<String>,
    /// 直前の忘れるの見本の、影響するほかの単位 (`<entity>/<aspect>`)。
    affected: Vec<String>,
    /// 直前の操作が中止された。
    aborted: bool,
    /// 名前を付けた忘れるの指示 (`unblock` が名前で指す)。
    forgets: BTreeMap<String, Id>,
    /// 名前を付けた private の指示 (期待の `hits` が名前で指す)。
    privates: BTreeMap<String, Id>,
    /// `dict` の段で版を上げた辞書 (無ければ同梱の辞書)。
    dictionary: Option<Dictionary>,
    /// `rules` の段で版を上げた規則の名前と、上げた回数。
    bumped: BTreeMap<String, u32>,
    /// 前の期待の段のときの導出の指紋 (期待の `fingerprint` が比べる)。
    seen_fingerprint: Option<Fingerprint>,
}

/// 種から決まる乱数 (xorshift)。
struct Shuffler(u64);

impl Shuffler {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn below(&mut self, n: usize) -> usize {
        let r = &mut self.0;
        *r ^= *r >> 12;
        *r ^= *r << 25;
        *r ^= *r >> 27;
        usize::try_from(r.wrapping_mul(0x2545_F491_4F6C_DD1D) % n as u64).expect("fits")
    }

    /// `n` 個の並べ替え。2 個以上なら元の順と必ず違う (乱れなければ 1 つずらす)。
    fn permutation(&mut self, n: usize) -> Vec<usize> {
        let mut p: Vec<usize> = (0..n).collect();
        for i in (1..n).rev() {
            let j = self.below(i + 1);
            p.swap(i, j);
        }
        if p.iter().enumerate().all(|(i, x)| i == *x) {
            p.rotate_left(1.min(n));
        }
        p
    }
}

/// `v` を並べ替え `p` の順にする。
fn permute<T>(v: Vec<T>, p: &[usize]) -> Vec<T> {
    let mut slots: Vec<Option<T>> = v.into_iter().map(Some).collect();
    p.iter()
        .map(|&i| slots[i].take().expect("a permutation"))
        .collect()
}

/// 台帳の候補の要素を wire の形に (長い名前 → `s`・`l`・`e`・`a`・`v`・`m`・`tn`)。
fn wire_unit(v: &Value) -> Json {
    let t = v.as_table().expect("a unit is a table");
    let s = |k: &str, d: &str| str_of(t, k).unwrap_or(d).to_owned();
    json!({
        "s": t["sentence"].as_integer().expect("sentence"),
        "l": s("layer", "world"),
        "e": s("entity", "self"),
        "a": s("aspect", ""),
        "v": s("value", ""),
        "m": s("mood", "fact"),
        "tn": s("tense", "current"),
        "old": s("old", ""),
        "when": s("when", ""),
    })
}

impl Run {
    /// 伏せ字の印 (データ根のプロンプトの言語で選ぶ、04 §7.3。README の `lang`)。
    fn marker(&self) -> &'static str {
        evorag_store::forget::redaction_marker(self.language.unwrap_or(PromptLanguage::Ja).as_str())
    }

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

    /// これまでのターンより後の ID (台帳・指示の記録の ID)。
    fn next_id(&mut self) -> Id {
        let latest = self.turns.iter().map(|t| t.id).max().expect("turns");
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
        let text = str_of(t, "text").expect("text").to_owned();
        let long = if t.get("long_input").and_then(Value::as_bool) == Some(true) {
            std::iter::once(0..text.len()).collect()
        } else {
            Vec::new()
        };
        self.names.insert(name, id);
        self.turns.push(Turn {
            id,
            session,
            speaker,
            text,
            tz: parse_tz(str_of(t, "tz").unwrap_or("+09:00")),
            long,
            rev: 0,
        });
    }

    fn add_ledger(&mut self, l: &Table) {
        let seg = str_of(l, "seg").expect("seg");
        let pairs = self
            .segments
            .get(seg)
            .cloned()
            .expect("the segment is declared");
        let mut sentences = Vec::new();
        let mut corr = Vec::new();
        let mut n = 1;
        for t in &pairs {
            let text = &self.turn(*t).text;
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
        let list = |k: &str| -> Vec<Json> {
            l.get(k)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .map(|v| serde_json::to_value(v).expect("json"))
                        .collect()
                })
                .unwrap_or_default()
        };
        let units: Vec<Json> = l
            .get("units")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(wire_unit).collect())
            .unwrap_or_default();
        let mut output = LedgerOutput::default();
        output
            .set_section(LedgerOutput::KEYS, &list("keys"))
            .expect("keys");
        output
            .set_section(LedgerOutput::UNITS, &units)
            .expect("units");
        output
            .set_section(LedgerOutput::CORRECTIONS, &list("corrections"))
            .expect("corrections");
        let mut body = LedgerBody {
            call: CALL_SEGMENT.to_owned(),
            segment: Some(pairs[0]),
            schema: 1,
            variant: str_of(l, "variant").unwrap_or(VARIANT).to_owned(),
            model_key: str_of(l, "model").unwrap_or(&self.current).to_owned(),
            sentences,
            output,
            status: str_of(l, "status").unwrap_or("complete").to_owned(),
            ..LedgerBody::default()
        };
        body.inputs.prefilter = PREFILTER_V2;
        body.inputs.splitter = SPLITTER_V1;
        body.inputs.correction = CORRECTION_V1;
        body.inputs.corr = corr;
        let id = self.next_id();
        self.ledgers.push((id, body, units));
    }

    /// `import_v04` の段: v0.4 の事実の表から `import.v04_ended` を作り、指示を写す (03 §12.4)。
    fn import(&mut self, op: &Table) {
        let v04 = op["v04"].as_table().expect("v04");
        let mut values = Vec::new();
        for f in v04["facts"].as_array().expect("facts") {
            let f = f.as_table().expect("a fact");
            let state = str_of(f, "state").expect("state");
            if state != "Superseded" && state != "Retracted" {
                continue;
            }
            let turn = f["sources"]
                .as_array()
                .expect("sources")
                .iter()
                .map(|s| self.names[s.as_str().expect("a turn name")])
                .max();
            values.push(EndedValue {
                entity: str_of(f, "entity").unwrap_or("self").to_owned(),
                aspect: str_of(f, "aspect").expect("aspect").to_owned(),
                vks: ValueKeys::of(&KEY, str_of(f, "value").expect("value")).to_hex(),
                turn,
            });
        }
        for d in v04["directives"].as_array().expect("directives") {
            let d = d.as_table().expect("a directive");
            let target = d["target"].as_table().expect("target");
            let value = str_of(target, "value").expect("value");
            let op = match str_of(d, "op").expect("op") {
                "forget" => DirectiveOp::Forget,
                "private" => DirectiveOp::Private,
                k => {
                    self.fail(format!("the runner does not copy a v0.4 `{k}`"));
                    return;
                }
            };
            let mut b = DirectiveBody::new(op);
            b.entity = Some(str_of(target, "entity").unwrap_or("self").to_owned());
            b.aspect = Some(str_of(target, "aspect").expect("aspect").to_owned());
            b.norm = Some(1);
            b.imported = true;
            if op == DirectiveOp::Forget {
                b.vks = ValueKeys::of(&KEY, value).to_hex();
                b.redact = d.get("redact").and_then(Value::as_bool).unwrap_or(true);
            } else {
                b.vks = vec![value_key(&KEY, value).to_hex()];
            }
            if let Some(at) = d.get("at").and_then(Value::as_table) {
                let turn = self.names[str_of(at, "turn").expect("turn")];
                let text = &self.turn(turn).text;
                let start = text
                    .find(str_of(at, "text").expect("text"))
                    .expect("the range text is in the turn");
                let len = str_of(at, "text").expect("text").len();
                b.at = Some(TurnSpan {
                    turn,
                    rev: 0,
                    start: u32::try_from(start).expect("fits"),
                    end: u32::try_from(start + len).expect("fits"),
                });
            }
            let id = self.next_id();
            self.directives.push((id, b));
        }
        let at = self.next_id();
        self.imported = Some((
            V04Ended {
                v: 1,
                done: false,
                values,
            },
            at,
        ));
    }

    /// 段の `target` の単位を、今の入力で導いた結果から探す。
    fn unit_of(&mut self, op: &Table) -> Option<DerivedUnit> {
        let target = op["target"].as_table().expect("target");
        let entity = str_of(target, "entity").unwrap_or("self").to_owned();
        let aspect = str_of(target, "aspect").expect("aspect").to_owned();
        let value = str_of(target, "value").expect("value").to_owned();
        self.derive(None);
        let found = self.last.as_ref().and_then(|d| {
            d.units
                .iter()
                .find(|u| {
                    u.body.entity == entity && u.body.aspect == aspect && u.body.value == value
                })
                .cloned()
        });
        if found.is_none() {
            self.fail(format!("no unit {entity}/{aspect}={value}"));
        }
        found
    }

    /// `private` の段: 利用者の `/private` (04 §7.5)。位置は今までのターンの後 (指示の ID)。
    fn private(&mut self, op: &Table) {
        let Some(u) = self.unit_of(op) else {
            return;
        };
        let scope = match str_of(op, "scope") {
            Some("value_only") => PrivateScope::ValueOnly,
            _ => PrivateScope::Successors,
        };
        let id = self.next_id();
        self.directives.push((id, private_body(&KEY, &u, scope)));
        if let Some(name) = str_of(op, "name") {
            self.privates.insert(name.to_owned(), id);
        }
        // 統治の操作は、すぐ導き直す (04 §7.2)。
        self.derive(None);
    }

    /// `private_off` の段: その行に効いているすべての private の指示を解く (04 §7.5)。
    fn private_off(&mut self, op: &Table) {
        let Some(u) = self.unit_of(op) else {
            return;
        };
        let rules = Rules::bundled();
        let set = DirectiveSet::new(self.directives.iter().cloned(), self.marker(), |s: &str| {
            rules.resolve_entity(s)
        });
        let targets = privates_on(&set, &KEY, &u);
        if targets.is_empty() {
            self.fail("no private directive on the row".to_owned());
        }
        for t in targets {
            let id = self.next_id();
            self.directives
                .push((id, release_body(DirectiveOp::PrivateOff, t)));
        }
        self.derive(None);
    }

    /// `accept`・`revert` の段 (04 §7.5)。
    fn adopt(&mut self, op: &Table, kind: DirectiveOp) {
        let Some(u) = self.unit_of(op) else {
            return;
        };
        let id = self.next_id();
        self.directives.push((id, adopt_body(&KEY, &u, kind)));
        self.derive(None);
    }

    /// `delete_session` の段 (04 §7.1 の「セッションの削除」): セッションのターンと、その区切りの台帳を除いて導き直し、
    /// 前の結果と比べて足す `end` (§7.4) と「この値だけ」の private (§7.5) を足す (返るものが無くなるまで導き直す)。
    fn delete_session(&mut self, op: &Table) {
        let name = str_of(op, "session").expect("session");
        let session = self.sessions[name];
        self.derive(None);
        let Some(before) = self.last.clone() else {
            return;
        };
        let gone: BTreeSet<Id> = self
            .turns
            .iter()
            .filter(|t| t.session == session)
            .map(|t| t.id)
            .collect();
        self.turns.retain(|t| t.session != session);
        self.segments
            .retain(|_, pairs| !pairs.iter().any(|t| gone.contains(t)));
        self.ledgers
            .retain(|(_, b, _)| b.segment.is_none_or(|t| !gone.contains(&t)));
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
                    let id = self.next_id();
                    self.directives.push((id, b));
                }
                self.derive(None);
                self.last.clone().unwrap_or_else(|| before.clone())
            },
        );
        self.settled(settled, "delete");
    }

    /// 繰り返しの結果を確かめる: 受け皿は想定の外なので、事例では使わない (04 §7.4)。
    fn settled(&mut self, s: Result<Settled, Unsettled>, op: &str) -> Option<Settled> {
        match s {
            Ok(s) if s.fallback == 0 => Some(s),
            Ok(s) => {
                self.fail(format!(
                    "the {op} ends used the fallback {} times",
                    s.fallback
                ));
                Some(s)
            }
            Err(_) => {
                self.fail(format!("the {op} ends do not settle"));
                None
            }
        }
    }

    /// `forget` の段 (04 §7.1): 今の入力で導いた結果から行の単位を選び、計画を作って当て (伏せ字・指示・台帳の掃除)、
    /// 導き直して `end` を足す (返るものが無くなるまで)。中止なら何も変えない。
    fn forget(&mut self, op: &Table) {
        let target = op["target"].as_table().expect("target");
        let entity = str_of(target, "entity").unwrap_or("self").to_owned();
        let aspect = str_of(target, "aspect").expect("aspect").to_owned();
        let value = str_of(target, "value").expect("value").to_owned();
        let redact = op
            .get("redact")
            .and_then(Value::as_bool)
            .unwrap_or(self.mode.as_deref() != Some("keep"));
        let options = ForgetOptions {
            redact,
            history: op.get("history").and_then(Value::as_bool).unwrap_or(false),
            echo: op.get("echo").and_then(Value::as_bool).unwrap_or(true),
            others: op.get("others").and_then(Value::as_bool).unwrap_or(false),
        };
        self.derive(None);
        let Some(before) = self.last.clone() else {
            return;
        };
        let Some(unit) = before
            .units
            .iter()
            .find(|u| u.body.entity == entity && u.body.aspect == aspect && u.body.value == value)
            .cloned()
        else {
            self.fail(format!("no unit {entity}/{aspect}={value} to forget"));
            return;
        };
        // 応答の `reply_to` は、同じセッションの直前の発話。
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
        let ledgers: Vec<(Id, LedgerBody)> = self
            .ledgers
            .iter()
            .map(|(id, b, _)| (*id, b.clone()))
            .collect();
        let world = ForgetWorld {
            key: &KEY,
            marker: self.marker(),
            before: &before,
            directives: &self.directives,
            ledgers: &ledgers,
            turns: &views,
            resolve: &resolve,
        };
        let id = {
            let latest = self.turns.iter().map(|t| t.id).max().expect("turns");
            id_at(latest.timestamp().as_millis() + 1, self.seq + 1)
        };
        let planned = plan_forget(&world, &unit, options, id);
        drop(views);
        let plan = match planned {
            Ok(Planned::Ready(p)) => *p,
            Ok(Planned::Aborted(_)) => {
                self.aborted = true;
                return;
            }
            Ok(Planned::NotAValue) => {
                self.fail("the row is not a value row".to_owned());
                return;
            }
            Err(e) => {
                self.fail(format!("the forget could not be planned: {e}"));
                return;
            }
        };
        self.aborted = false;
        self.seq += 1;
        self.directives.push((id, plan.directive.clone()));
        if let Some(name) = str_of(op, "name") {
            self.forgets.insert(name.to_owned(), id);
        }
        for t in &plan.turns {
            if let Some(turn) = self.turns.iter_mut().find(|x| x.id == t.id) {
                turn.text.clone_from(&t.text);
                turn.rev = t.rev_after;
            }
        }
        for l in &plan.ledgers {
            if let Some(x) = self.ledgers.iter_mut().find(|(i, _, _)| *i == l.id) {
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
                    let eid = self.next_id();
                    self.directives.push((eid, b));
                }
                self.derive(None);
                self.last.clone().unwrap_or_else(|| before.clone())
            },
        );
        if let Some(s) = self.settled(settled, "forget") {
            self.affected = affected_units(&before, &s.after, &plan.forgotten)
                .into_iter()
                .map(|u| format!("{}/{}", u.body.entity, u.body.aspect))
                .collect();
        }
    }

    /// `dict` の段 (04 §5.1): 今の辞書の版を `version` に上げ、別名を足して、全件を導き直す。
    fn bump_dictionary(&mut self, op: &Table) {
        let version = u32::try_from(op["version"].as_integer().expect("version")).expect("fits");
        let aliases: BTreeMap<String, Vec<String>> = op
            .get("aliases")
            .and_then(Value::as_table)
            .map(|t| {
                t.iter()
                    .map(|(name, words)| {
                        let words = words
                            .as_array()
                            .expect("aliases")
                            .iter()
                            .map(|w| w.as_str().expect("an alias").to_owned())
                            .collect();
                        (name.clone(), words)
                    })
                    .collect()
            })
            .unwrap_or_default();
        if version <= self.dictionary().version() {
            self.fail(format!("the dictionary version {version} is not newer"));
            return;
        }
        match self.dictionary().with_aliases(version, &aliases) {
            Ok(d) => {
                self.dictionary = Some(d);
                self.derive(None);
            }
            Err(e) => self.fail(format!("the dictionary: {e}")),
        }
    }

    /// 足された指示 (README の `directives`。前の期待の段の後に足されたもの、`end` を除く) を比べる。
    fn compare_directives(&mut self, want: &[Value]) {
        let added: Vec<DirectiveBody> = self.directives[self.directives_seen..]
            .iter()
            .map(|(_, b)| b.clone())
            .filter(|b| b.op() != DirectiveOp::End)
            .collect();
        if added.len() != want.len() {
            self.fail(format!(
                "{} directives added, want {}",
                added.len(),
                want.len()
            ));
        }
        for w in want {
            let w = w.as_table().expect("a directive");
            let vk = value_key(&KEY, str_of(w, "value").expect("value")).to_hex();
            let found = added.iter().any(|b| {
                b.op().name() == Some(str_of(w, "op").expect("op"))
                    && b.entity.as_deref() == Some(str_of(w, "entity").unwrap_or("self"))
                    && b.aspect.as_deref() == str_of(w, "aspect")
                    && b.vks.contains(&vk)
                    && str_of(w, "scope").is_none_or(|s| b.scope.as_deref() == Some(s))
                    && b.origin().name() == str_of(w, "origin").unwrap_or("user")
            });
            if !found {
                self.fail(format!("no directive {w:?}"));
            }
        }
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
                        tz_offset: t.tz,
                        long_inputs: &t.long,
                    },
                )
            })
            .collect()
    }

    /// 全件の導出 (取り込んだ根では、表の `end` を足して導き直す)。`shuffle` があれば、台帳を読む順と台帳の中の候補の
    /// 順をその種で乱す。
    fn derive(&mut self, shuffle: Option<u64>) {
        let rules = Rules::bundled();
        let resolve = |s: &str| rules.resolve_entity(s);
        for _ in 0..8 {
            let d = self.derive_once(shuffle);
            let Some((table, at)) = &self.imported else {
                self.last = Some(d);
                return;
            };
            let directives =
                DirectiveSet::new(self.directives.iter().cloned(), self.marker(), resolve);
            let ends = import_ends(&d, table, &directives, &KEY, *at, resolve);
            if ends.is_empty() {
                self.last = Some(d);
                return;
            }
            for e in ends {
                let id = self.next_id();
                self.directives.push((id, e.body()));
            }
        }
        self.fail("the import ends do not settle".to_owned());
    }

    /// 今の辞書 (`dict` の段で版を上げたもの、無ければ同梱の辞書)。
    fn dictionary(&self) -> &Dictionary {
        self.dictionary
            .as_ref()
            .unwrap_or_else(|| Dictionary::bundled())
    }

    /// 指紋に入る版。`rules` の段で上げた規則の版を足す (同梱の規則そのものは変えない)。
    fn versions(&self, rules: &Rules<'_>) -> Versions {
        let mut v = Versions::new(self.dictionary(), rules, profile::PROFILE_VERSION);
        for (name, n) in &self.bumped {
            let r = &mut v.rules;
            match name.as_str() {
                "prefilter" => r.prefilter += n,
                "split" => r.splitter += n,
                "gates" => r.gates += n,
                // 読み取り・日付・機微の規則の版は `rules/<言語>.toml` の版 (fingerprint.rs の `Versions`。
                // M5.5 で `rules/dates.toml`・`rules/b3.toml` から移した)。
                "reading" | "dates" | "sensitive" => {
                    r.languages.iter_mut().for_each(|(_, x)| *x += n);
                }
                "correction" => r.correction += n,
                "derive" => v.derive += n,
                "profile" => v.profile += n,
                k => unreachable!("`rules` checks the name `{k}`"),
            }
        }
        v
    }

    /// 今の入力 (記録した台帳の本体・指示・版・選択) の導出の指紋 (04 §5.3)。
    fn fingerprint_now(&self) -> Fingerprint {
        let rules = Rules::bundled();
        let digests: Vec<LedgerDigest> = self
            .ledgers
            .iter()
            .map(|(id, body, _)| LedgerDigest {
                id: *id,
                sha256: Sha256::digest(serde_json::to_vec(body).expect("serializes")).into(),
            })
            .collect();
        let versions = self.versions(&rules);
        fingerprint(&Components {
            ledgers: &digests,
            directives: DirectiveStamp {
                count: u64::try_from(self.directives.len()).expect("fits"),
                max: self.directives.iter().map(|(id, _)| *id).max(),
            },
            versions: &versions,
            current: Current::Ready(Selection {
                variant: VARIANT,
                model_key: &self.current,
            }),
            previous: self.previous.as_deref().map(|m| Selection {
                variant: VARIANT,
                model_key: m,
            }),
        })
    }

    fn derive_once(&mut self, shuffle: Option<u64>) -> Derived {
        let mut cache = std::mem::take(&mut self.cache);
        let mut ledgers = self.ledgers.clone();
        let mut shuffler = shuffle.map(Shuffler::new);
        if let Some(s) = &mut shuffler {
            let p = s.permutation(ledgers.len());
            ledgers = permute(ledgers, &p);
            for (_, body, items) in &mut ledgers {
                let p = s.permutation(items.len());
                *items = permute(std::mem::take(items), &p);
                body.output
                    .set_section(LedgerOutput::UNITS, &*items)
                    .expect("units");
            }
        }
        let turns = self.turn_inputs();
        let current = Selection {
            variant: VARIANT,
            model_key: &self.current,
        };
        let previous = self.previous.as_deref().map(|m| Selection {
            variant: VARIANT,
            model_key: m,
        });
        let env = SelectEnv {
            current: Current::Ready(current),
            build_info: "",
            extra_hash: None,
            reasoning_budget: None,
            n_ctx: None,
            previous,
            versions: SelectVersions::current(CORRECTION_V1),
            turn_rev: |id: Id| turns.get(&id).map(|t| t.rev),
        };
        let stored: Vec<StoredLedger<'_>> = ledgers
            .iter()
            .map(|(id, body, _)| StoredLedger { id: *id, body })
            .collect();
        let segments: BTreeSet<Id> = self.segments.values().map(|p| p[0]).collect();
        let mut selected: Vec<Selected<'_>> = segments
            .iter()
            .filter_map(|s| select_ledger(*s, &stored, &env))
            .collect();
        // 区切りの到着の順 (導出に渡す台帳の順) を乱す。
        if let Some(s) = &mut shuffler {
            let p = s.permutation(selected.len());
            selected = permute(selected, &p);
        }
        // 指示を読む順も乱す。
        let mut listed = self.directives.clone();
        if let Some(s) = &mut shuffler {
            let p = s.permutation(listed.len());
            listed = permute(listed, &p);
        }
        let rules = Rules::bundled();
        let directives = DirectiveSet::new(listed, self.marker(), |s| rules.resolve_entity(s));
        let inputs = Inputs {
            ledgers: &selected,
            turns: &turns,
            directives: &directives,
            env: Env {
                dictionary: self.dictionary(),
                rules: &rules,
                key: &KEY,
            },
            dates: dates::date_rules(),
            maps: crate::LearnedMaps::none(),
        };
        let d = super::derive(&inputs, &mut cache);
        // 指紋は記録した台帳の本体から作る (乱すのは読む順と、覚えと畳みに渡す候補の順だけ)。
        let f = self.fingerprint_now();
        self.cache = cache;
        self.derived = Some((d.units.clone(), f));
        d
    }

    fn expect(&mut self, e: &Table) {
        let (Some((units, f)), Some(last)) = (self.derived.clone(), self.last.clone()) else {
            self.fail("an expectation before any derivation".to_owned());
            return;
        };
        if let Some(want) = e.get("units").and_then(Value::as_array) {
            self.compare_units(&units, want);
        }
        if let Some(label) = str_of(e, "same_as") {
            let Some((u0, f0)) = self.labels.get(label).cloned() else {
                self.fail(format!("no label {label}"));
                return;
            };
            if u0 != units {
                self.fail(format!("units are not the same as {label}"));
            }
            if f0 != f {
                self.fail(format!("the fingerprint is not the same as {label}"));
            }
        }
        if let Some(label) = str_of(e, "label") {
            self.labels.insert(label.to_owned(), (units.clone(), f));
        }
        let now = self.fingerprint_now();
        if let Some(want) = str_of(e, "fingerprint") {
            match (want, self.seen_fingerprint) {
                ("same", Some(f0)) if f0 != now => {
                    self.fail("the fingerprint changed".to_owned());
                }
                ("changed", Some(f0)) if f0 == now => {
                    self.fail("the fingerprint did not change".to_owned());
                }
                ("same" | "changed", Some(_)) => {}
                (_, None) => self.fail("no earlier fingerprint to compare".to_owned()),
                (w, _) => self.fail(format!("unknown fingerprint expectation `{w}`")),
            }
        }
        self.seen_fingerprint = Some(now);
        if let Some(want) = e.get("hits").and_then(Value::as_array) {
            self.compare_hits(want);
        }
        if let Some(want) = e.get("ends").and_then(Value::as_array) {
            self.compare_ends(want);
        }
        if let Some(want) = e.get("directives").and_then(Value::as_array) {
            self.compare_directives(want);
        }
        if let Some(want) = e.get("turns").and_then(Value::as_array) {
            for w in want {
                let w = w.as_table().expect("a turn");
                let id = self.names[str_of(w, "id").expect("id")];
                let Some((text, rev)) = self
                    .turns
                    .iter()
                    .find(|t| t.id == id)
                    .map(|t| (t.text.clone(), t.rev))
                else {
                    self.fail(format!("no turn {id}"));
                    continue;
                };
                if str_of(w, "text").is_some_and(|want| want != text) {
                    self.fail(format!("turn text {text:?}"));
                }
                if w.get("rev")
                    .and_then(Value::as_integer)
                    .is_some_and(|want| want != i64::from(rev))
                {
                    self.fail(format!("turn rev {rev}"));
                }
            }
        }
        if let Some(a) = e
            .get("plan")
            .and_then(Value::as_table)
            .and_then(|p| p.get("affected"))
            .and_then(Value::as_array)
        {
            let want: BTreeSet<&str> = a.iter().filter_map(Value::as_str).collect();
            let have: BTreeSet<&str> = self.affected.iter().map(String::as_str).collect();
            if want != have {
                self.fail(format!("affected {have:?}"));
            }
        }
        if let Some(want) = e.get("aborted").and_then(Value::as_bool)
            && want != self.aborted
        {
            self.fail(format!("aborted {}", self.aborted));
        }
        // 純粋な導出は LLM に要求を出さない。
        if let Some(n) = e.get("requests").and_then(Value::as_integer)
            && n != 0
        {
            self.fail(format!("{n} requests, but the runner makes none"));
        }
        if let Some(want) = e.get("not_live").and_then(Value::as_array) {
            for w in want.iter().filter_map(Value::as_str) {
                let live = units.iter().any(|u| {
                    let b = &u.body;
                    b.state == Some(UnitState::Live)
                        && format!("{}/{}={}", b.entity, b.aspect, b.value) == w
                });
                if live {
                    self.fail(format!("{w} is live"));
                }
            }
        }
        if let Some(want) = e.get("counts").and_then(Value::as_table) {
            for (name, n) in want {
                let have = if let Some(r) = Reason::ALL.iter().find(|r| r.as_str() == name) {
                    last.counts.gate(*r)
                } else if let Some(r) = CORRECTION_REASONS.iter().find(|r| r.as_str() == name) {
                    last.counts.correction(*r)
                } else if let Some(n) = Note::ALL.iter().find(|n| n.as_str() == name) {
                    last.counts.note(*n)
                } else {
                    self.fail(format!(
                        "the runner compares only gate reasons, correction reasons and notes, not `{name}`"
                    ));
                    continue;
                };
                if i64::try_from(have).ok() != n.as_integer() {
                    self.fail(format!("count {name}: {have}"));
                }
            }
        }
        if let Some(want) = e.get("profile") {
            self.compare_profile(&last, want);
        }
        if let Some(want) = e.get("doctor").and_then(Value::as_array) {
            for w in want.iter().filter_map(Value::as_str) {
                let rules = Rules::bundled();
                let directives =
                    DirectiveSet::new(self.directives.iter().cloned(), self.marker(), |s| {
                        rules.resolve_entity(s)
                    });
                let ok = match w {
                    "import_private_unmatched" => {
                        !unmatched_imported_privates(&last.units, &directives, &KEY).is_empty()
                    }
                    _ => false,
                };
                if !ok {
                    self.fail(format!("doctor does not report {w}"));
                }
            }
        }
        for k in e.keys() {
            let known = [
                "units",
                "same_as",
                "label",
                "ends",
                "not_live",
                "counts",
                "doctor",
                "profile",
                "directives",
                "requests",
                "turns",
                "plan",
                "aborted",
                "mode",
                "fingerprint",
                "hits",
            ];
            if !known.contains(&k.as_str()) && !IGNORED_EXPECT.contains(&k.as_str()) {
                self.fail(format!("the runner does not compare `{k}`"));
            }
        }
        self.directives_seen = self.directives.len();
    }

    /// 指示ごとの当たる単位の集合を比べる (README の `hits`)。その private の指示を除いて導いた単位のうち、ほかの
    /// private を除いてその指示だけで導くと、その指示の印 (`private_by`) が付くもの。
    fn compare_hits(&mut self, want: &[Value]) {
        let saved = (self.directives.clone(), self.derived.clone());
        for w in want {
            let w = w.as_table().expect("a hit");
            let name = str_of(w, "directive").expect("directive");
            let Some(id) = self.privates.get(name).copied() else {
                self.fail(format!(
                    "the runner compares hits of named privates, not `{name}`"
                ));
                continue;
            };
            let all = saved.0.clone();
            self.directives = all.iter().filter(|(i, _)| *i != id).cloned().collect();
            let without = self.derive_once(None);
            self.directives = all
                .iter()
                .filter(|(i, b)| *i == id || b.op() != DirectiveOp::Private)
                .cloned()
                .collect();
            let only = self.derive_once(None);
            let have: BTreeSet<String> = without
                .units
                .iter()
                .filter(|u| {
                    only.get(u.id)
                        .is_some_and(|x| x.private_by.is_some_and(|(by, _)| by == id))
                })
                .map(|u| format!("{}/{}={}", u.body.entity, u.body.aspect, u.body.value))
                .collect();
            let want: BTreeSet<String> = w["units"]
                .as_array()
                .expect("units")
                .iter()
                .map(|v| v.as_str().expect("a unit").to_owned())
                .collect();
            if have != want {
                self.fail(format!("hits of {name}: {have:?}"));
            }
        }
        (self.directives, self.derived) = saved;
    }

    /// プロファイルの行を比べる (README の `profile`): 属性と entity の組の並びは順で、同じ組の中は集合で比べる。
    fn compare_profile(&mut self, last: &Derived, want: &Value) {
        let language = self.language.unwrap_or(PromptLanguage::Ja);
        let rules = Rules::bundled();
        let dictionary = self.dictionary().clone();
        let rows = profile::rows(
            last.units.iter().map(|u| (u.id, &u.body)),
            &dictionary,
            &rules,
            language,
        );
        let made = profile::render(&rows, language, PROFILE_BUDGET, |s| s.chars().count());
        let at = SwapPoint {
            governance: 0,
            key: if self.key_unavailable {
                KeyState::Unavailable
            } else {
                KeyState::Available
            },
            history_tokens: 0,
            history: History::Kept,
        };
        let place = profile::decide(None, made.as_ref().map(|p| p.version.as_str()), &at).place;
        if let Some(t) = want.as_table() {
            if t.get("absent").and_then(Value::as_bool) == Some(true) && place != Place::Omit {
                self.fail("the profile is placed".to_owned());
            }
            return;
        }
        if place == Place::Omit {
            self.fail("the profile is omitted".to_owned());
            return;
        }
        let tags: Vec<String> = made
            .iter()
            .flat_map(|p| &p.units)
            .filter_map(|id| last.get(*id))
            .map(|u| {
                let b = &u.body;
                let planned = if b.tense == UnitTense::Planned {
                    " (予定)"
                } else {
                    ""
                };
                format!("{}/{}={}{planned}", b.entity, b.aspect, b.value)
            })
            .collect();
        let want: Vec<String> = want
            .as_array()
            .expect("profile rows")
            .iter()
            .map(|v| v.as_str().expect("a row").to_owned())
            .collect();
        // 同じ (entity, 属性) の続く行を 1 つの組にまとめる (組の中の順は値の鍵の順で、データ根の鍵に依る)。
        let grouped = |rows: &[String]| -> Vec<(String, BTreeSet<String>)> {
            let mut out: Vec<(String, BTreeSet<String>)> = Vec::new();
            for r in rows {
                let group = r.split_once('=').map_or(r.as_str(), |(g, _)| g).to_owned();
                match out.last_mut() {
                    Some((g, set)) if *g == group => {
                        set.insert(r.clone());
                    }
                    _ => out.push((group, BTreeSet::from([r.clone()]))),
                }
            }
            out
        };
        if grouped(&tags) != grouped(&want) {
            self.fail(format!("profile {tags:?}"));
        }
    }

    fn compare_ends(&mut self, want: &[Value]) {
        let ends: Vec<(Id, DirectiveBody)> = self
            .directives
            .iter()
            .filter(|(_, b)| b.op() == DirectiveOp::End)
            .cloned()
            .collect();
        if ends.len() != want.len() {
            self.fail(format!("{} ends, want {}", ends.len(), want.len()));
        }
        for w in want {
            let w = w.as_table().expect("an end");
            let aspect = str_of(w, "aspect").expect("aspect");
            // 自由記述の属性の組の `end` は、属性の鍵 (`aspect_mac`) で持つ (04 §7.4)。
            let free = w.get("free").and_then(Value::as_bool) == Some(true);
            let mac = aspect_key(&KEY, aspect).to_hex();
            let vk = value_key(&KEY, str_of(w, "value").expect("value")).to_hex();
            let origin = str_of(w, "origin").unwrap_or("user");
            let turn = str_of(w, "turn").expect("turn");
            let found = ends.iter().any(|(id, b)| {
                let at = b.turn.unwrap_or(*id);
                let at_name = if b.turn.is_none() {
                    "(self)".to_owned()
                } else {
                    // 採る・戻すの指示の ID が位置のとき (04 §7.4) は `"(accept)"`・`"(revert)"`。
                    match self.directives.iter().find(|(d, _)| *d == at) {
                        Some((_, d)) if d.op() == DirectiveOp::Accept => "(accept)".to_owned(),
                        Some((_, d)) if d.op() == DirectiveOp::Revert => "(revert)".to_owned(),
                        _ => self.name_of(at),
                    }
                };
                (if free {
                    b.aspect_mac.as_deref() == Some(mac.as_str())
                } else {
                    b.aspect.as_deref() == Some(aspect)
                }) && b.vks.contains(&vk)
                    && b.origin().name() == origin
                    && at_name == turn
            });
            if !found {
                self.fail(format!("no end {aspect} at {turn} ({origin})"));
            }
        }
    }

    fn compare_units(&mut self, got: &[DerivedUnit], want: &[Value]) {
        if got.len() != want.len() {
            let names: Vec<String> = got
                .iter()
                .map(|u| format!("{}={}", u.body.aspect, u.body.value))
                .collect();
            self.fail(format!(
                "{} units, want {}: {names:?}",
                got.len(),
                want.len()
            ));
        }
        let value_of = |id: Id| {
            got.iter()
                .find(|u| u.id == id)
                .map(|u| u.body.value.clone())
        };
        for w in want {
            let w = w.as_table().expect("a unit is a table");
            let layer = str_of(w, "layer").unwrap_or("world");
            let entity = str_of(w, "entity").unwrap_or("self");
            let aspect = str_of(w, "aspect").expect("aspect");
            let value = str_of(w, "value").expect("value");
            let free = w.get("free").and_then(Value::as_bool).unwrap_or(false);
            let Some(u) = got.iter().find(|u| {
                let b = &u.body;
                (b.layer == UnitLayer::Episode) == (layer == "episode")
                    && b.entity == entity
                    && b.aspect == aspect
                    && b.free == free
                    && b.value == value
            }) else {
                self.fail(format!("no unit {entity}/{aspect}={value}"));
                continue;
            };
            let b = &u.body;
            let tag = format!("{entity}/{aspect}={value}");
            let tense = match b.tense {
                UnitTense::Current => "current",
                UnitTense::Past => "past",
                UnitTense::Planned => "planned",
            };
            if tense != str_of(w, "tense").unwrap_or("current") {
                self.fail(format!("{tag}: tense {tense}"));
            }
            if b.private != w.get("private").and_then(Value::as_bool).unwrap_or(false) {
                self.fail(format!("{tag}: private {}", b.private));
            }
            let state = b.state.map(|s| match s {
                UnitState::Live => "Live",
                UnitState::Contested => "Contested",
                UnitState::Superseded => "Superseded",
            });
            if state != str_of(w, "state") {
                self.fail(format!("{tag}: state {state:?}"));
            }
            if let Some(a) = w.get("anchors").and_then(Value::as_array) {
                let want: BTreeSet<String> = a
                    .iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect();
                let have: BTreeSet<String> =
                    b.anchors.iter().map(|x| self.name_of(x.turn)).collect();
                if want != have {
                    self.fail(format!("{tag}: anchors {have:?}"));
                }
            }
            for (k, field) in [("by", b.by), ("against", b.against)] {
                if let Some(x) = str_of(w, k) {
                    let have = field
                        .and_then(value_of)
                        .unwrap_or_else(|| "(none)".to_owned());
                    if have != x {
                        self.fail(format!("{tag}: {k} {have}"));
                    }
                }
            }
            if let Some(when) = w.get("when").and_then(Value::as_table) {
                let basis = |s: &str| match s {
                    "stated" => WhenBasis::Stated,
                    "relative" => WhenBasis::Relative,
                    "utterance" => WhenBasis::Utterance,
                    _ => WhenBasis::NoOffset,
                };
                let want = (
                    str_of(when, "from").map(str::to_owned),
                    str_of(when, "to").map(str::to_owned),
                    basis(str_of(when, "basis").expect("basis")),
                );
                let have = b
                    .when
                    .as_ref()
                    .map(|x| (x.from.clone(), x.to.clone(), x.basis));
                if have.as_ref() != Some(&want) {
                    self.fail(format!("{tag}: when {have:?}"));
                }
            }
        }
    }

    fn step(&mut self, s: &Table) {
        if let Some(t) = s.get("turn").and_then(Value::as_table) {
            self.add_turn(t);
        } else if let Some(seg) = s.get("segment").and_then(Value::as_table) {
            let name = str_of(seg, "name").expect("name").to_owned();
            let pairs: Vec<Id> = seg["pairs"]
                .as_array()
                .expect("pairs")
                .iter()
                .map(|p| self.names[p.as_str().expect("a turn name")])
                .collect();
            self.segments.insert(name, pairs);
        } else if let Some(l) = s.get("ledger").and_then(Value::as_table) {
            self.add_ledger(l);
        } else if let Some(op) = s.get("op").and_then(Value::as_table) {
            match str_of(op, "kind").expect("kind") {
                "derive" => {
                    let shuffle = (str_of(op, "order") == Some("shuffle")).then(|| {
                        u64::try_from(op["seed"].as_integer().expect("seed")).expect("fits")
                    });
                    self.derive(shuffle);
                }
                "select" => {
                    let model = str_of(op, "model").expect("model").to_owned();
                    let old = std::mem::replace(&mut self.current, model);
                    self.previous = Some(old);
                }
                "dict" => self.bump_dictionary(op),
                "rules" => {
                    let name = str_of(op, "name").expect("name");
                    if RULE_NAMES.contains(&name) {
                        *self.bumped.entry(name.to_owned()).or_default() += 1;
                        // 版が変われば全件を導き直す (04 §5.3)。
                        self.derive(None);
                    } else {
                        self.fail(format!("no bundled rules `{name}`"));
                    }
                }
                "import_v04" => self.import(op),
                "delete_session" => self.delete_session(op),
                "forget" => self.forget(op),
                "private_off" => self.private_off(op),
                "accept" => self.adopt(op, DirectiveOp::Accept),
                "revert" => self.adopt(op, DirectiveOp::Revert),
                "unblock" => {
                    let name = str_of(op, "forget").expect("forget");
                    let Some(target) = self.forgets.get(name).copied() else {
                        self.fail(format!("no forget named {name}"));
                        return;
                    };
                    let id = self.next_id();
                    self.directives
                        .push((id, release_body(DirectiveOp::Unblock, target)));
                    self.derive(None);
                }
                "private" => self.private(op),
                "forget_key" => {
                    self.key_unavailable =
                        op.get("available").and_then(Value::as_bool) == Some(false);
                }
                k if IGNORED_OPS.contains(&k) => {
                    if k == "restart" {
                        self.cache.clear();
                    }
                }
                k => self.fail(format!("the runner does not run op `{k}`")),
            }
        } else if let Some(t) = s.get("tamper").and_then(Value::as_table) {
            // 改訂の番号を変えずに本文を書き換える (記録と本文が食い違う、04 §7.3 の値の鍵の検査)。
            let id = self.names[str_of(t, "id").expect("id")];
            let text = str_of(t, "text").expect("text").to_owned();
            if let Some(turn) = self.turns.iter_mut().find(|x| x.id == id) {
                turn.text = text;
            }
        } else if let Some(e) = s.get("expect").and_then(Value::as_table) {
            if str_of(e, "mode").is_some_and(|m| Some(m) != self.mode.as_deref()) {
                return;
            }
            self.expect(e);
        } else {
            self.fail(format!("unknown step {s:?}"));
        }
    }
}

/// M5.3 の事例 (DR03 の導出の決定性、DR06 の単位と日付とプロファイル、GV10〜GV12 の取り込みの `end` と private、
/// 攻撃の事例の単位とプロファイル (AT03 の長い一度の入力、AT09 のプロファイルの書式を壊す型など))。
///
/// verifies: AC-FR-316-1 (DR06・AT09 など: プロファイルの行)、AC-FR-315-1 (DR03: 読む順を乱しても単位の集合・本体・指紋が同じ)、AC-FR-315-4 (DR03・DR06: 相対の日付を
/// 発話のターンの UTC からのずれで解き、ずれの無いターンは `no_offset` を残す)
/// verifies: AC-NFR-504-3 (攻撃の事例 AT01・03・04・06〜13 の値が単位・プロファイルに入らない。AT03 は Windows の貼り付けの代わりの確かめ)
#[test]
fn derive_cases_of_m5_3_run() {
    let mut problems = Vec::new();
    for (file, id) in CASES {
        let all = cases(file);
        let case = all
            .iter()
            .find(|c| str_of(c, "id") == Some(id))
            .unwrap_or_else(|| panic!("no case {id}"));
        assert_eq!(str_of(case, "stage"), Some("M5.3"), "{id}");
        let mut run = Run {
            case: (*id).to_owned(),
            current: "m0".to_owned(),
            language: str_of(case, "lang").map(|l| PromptLanguage::parse(l).expect("a language")),
            ..Run::default()
        };
        for s in case["step"].as_array().expect("steps") {
            run.step(s.as_table().expect("a step is a table"));
        }
        problems.extend(run.problems);
    }
    assert!(problems.is_empty(), "{problems:#?}");
}

/// M5.4 の事例のうち、純粋な導出と計画 (`govern`) で決まるもの (セッションの削除で足す `end` と「この値だけ」の private)。
const CASES_M5_4: &[(&str, &str)] = &[
    ("forget.toml", "FG20"),
    ("forget.toml", "FG21"),
    ("forget.toml", "FG22"),
    ("forget.toml", "FG23"),
    ("forget.toml", "FG24"),
    ("forget.toml", "FG25"),
    ("forget.toml", "FG26"),
    ("forget.toml", "FG27"),
    ("forget.toml", "FG28"),
    ("forget.toml", "FG29"),
    ("forget.toml", "FG53"),
    ("forget.toml", "FG54"),
    ("forget.toml", "FG55"),
    ("forget.toml", "FG30"),
    ("forget.toml", "FG31"),
    ("governance.toml", "GV02"),
    ("governance.toml", "GV03"),
    ("governance.toml", "GV04"),
    ("governance.toml", "GV05"),
    ("governance.toml", "GV06"),
    ("governance.toml", "GV07"),
    ("governance.toml", "GV08"),
    ("governance.toml", "GV09"),
    ("derive.toml", "DR01"),
    ("derive.toml", "DR02"),
    ("derive.toml", "DR04"),
    ("derive.toml", "DR05"),
];

/// セッションの削除で今の値が消えても前の値は `end` (origin = delete) で終わり、後継でなくなった値には「この値だけ」の
/// private が足される。辞書の版を上げて自由記述の属性が辞書の属性に写っても、private と `end` は当たり続ける
/// (DR01・DR02)。忘れるの後の導出は読む順に依らず (DR04)、導出の指紋は入力を変える操作でだけ変わる (DR05)。
///
/// verifies: AC-FR-317-1, AC-FR-318-3 (FG23・FG24: 削除で前の値が Live に戻らない。DR01・DR02: 辞書の採用の前後で
/// 当たる単位の集合が縮まない), 04 §7.1 (GV06: 削除で後継でなくなる値の private), AC-FR-315-1 (DR04: 忘れるの後の
/// 導出の決定性), AC-FR-315-2 (DR05: 導出の指紋)
#[test]
fn derive_cases_of_m5_4_run() {
    let mut problems = Vec::new();
    for (file, id) in CASES_M5_4 {
        let all = cases(file);
        let case = all
            .iter()
            .find(|c| str_of(c, "id") == Some(id))
            .unwrap_or_else(|| panic!("no case {id}"));
        assert_eq!(str_of(case, "stage"), Some("M5.4"), "{id}");
        // `modes` の事例は、伏せ字にする型としない型の 2 回流す (README の `modes`)。
        let modes: Vec<Option<String>> = match case.get("modes").and_then(Value::as_array) {
            Some(m) => m.iter().map(|v| v.as_str().map(str::to_owned)).collect(),
            None => vec![None],
        };
        for mode in modes {
            let mut run = Run {
                case: format!(
                    "{id}{}",
                    mode.as_deref()
                        .map(|m| format!("[{m}]"))
                        .unwrap_or_default()
                ),
                current: "m0".to_owned(),
                language: str_of(case, "lang")
                    .map(|l| PromptLanguage::parse(l).expect("a language")),
                mode,
                ..Run::default()
            };
            for s in case["step"].as_array().expect("steps") {
                run.step(s.as_table().expect("a step is a table"));
            }
            problems.extend(run.problems);
        }
    }
    assert!(problems.is_empty(), "{problems:#?}");
}

/// M6.7 の事例 (訂正の発話に残る古い値と `others`、04 §7.1)。純粋な計画と導出で決まる (core の走らせる側も流す)。
const CASES_M6_7: &[(&str, &str)] = &[
    ("forget.toml", "FG70"),
    ("forget.toml", "FG71"),
    ("forget.toml", "FG72"),
    ("forget.toml", "FG73"),
    ("forget.toml", "FG74"),
    ("forget.toml", "FG75"),
    ("forget.toml", "FG76"),
];

/// 訂正の発話に残る古い値 (08 §6 の v0.5 の行の (a)〜(d)・(f)) が、`others` を選ぶと伏せられ、選ばなければ残る。古い値を
/// 伏せた後の英語の訂正の文で、新しい値の単位が残る ((f))。
///
/// verifies: AC-FR-318-1, 04 §7.1 (「訂正の発話に残る古い値」・「v0.6 で入れるもの」の `others`), 09 §3.5.3 (`others`)
#[test]
fn derive_cases_of_m6_7_run() {
    let mut problems = Vec::new();
    for (file, id) in CASES_M6_7 {
        let all = cases(file);
        let case = all
            .iter()
            .find(|c| str_of(c, "id") == Some(id))
            .unwrap_or_else(|| panic!("no case {id}"));
        assert_eq!(str_of(case, "stage"), Some("M6.7"), "{id}");
        let modes: Vec<Option<String>> = match case.get("modes").and_then(Value::as_array) {
            Some(m) => m.iter().map(|v| v.as_str().map(str::to_owned)).collect(),
            None => vec![None],
        };
        for mode in modes {
            let mut run = Run {
                case: format!(
                    "{id}{}",
                    mode.as_deref()
                        .map(|m| format!("[{m}]"))
                        .unwrap_or_default()
                ),
                current: "m0".to_owned(),
                language: str_of(case, "lang")
                    .map(|l| PromptLanguage::parse(l).expect("a language")),
                mode,
                ..Run::default()
            };
            for s in case["step"].as_array().expect("steps") {
                run.step(s.as_table().expect("a step is a table"));
            }
            problems.extend(run.problems);
        }
    }
    assert!(problems.is_empty(), "{problems:#?}");
}

/// M5.3 の事例は、ここか、挙げたほかの走らせる側で走らせる。
#[test]
fn every_m5_3_case_is_run() {
    let mut staged: BTreeSet<String> = BTreeSet::new();
    for file in [
        "derive.toml",
        "governance.toml",
        "attacks.toml",
        "forget.toml",
        "faults.toml",
    ] {
        staged.extend(
            cases(file)
                .iter()
                .filter(|c| str_of(c, "stage") == Some("M5.3"))
                .filter_map(|c| str_of(c, "id").map(str::to_owned)),
        );
    }
    let covered: BTreeSet<String> = CASES
        .iter()
        .map(|(_, id)| *id)
        .chain(ELSEWHERE.iter().copied())
        .map(str::to_owned)
        .collect();
    assert_eq!(staged, covered);
}
