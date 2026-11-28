//! 全件の導出 (B4) の sleep-time の手順 (04 §4 の手順 4、§5.3、v0.5 の根)。
//!
//! 台帳 (手順 3) の後、区切りの鍵 (手順 5) の前に置く。台帳か指示か選択が変わった ([`touch`]) か、起動時の軽い
//! 検査で記録した成分が今と合わなかった ([`check_at_start`]) ときだけ動く。
//!
//! 1. 単位を書く経路のロック (04 §5.2.1) を取り、記録を読む: すべての台帳 (指紋の成分)・区切りごとに使う台帳
//!    ([`evorag_memory::select_ledger`])・指示・台帳の根拠のターンのセッションのすべてのターン (04 §5.3 の
//!    「導出に渡すターン」)。
//! 2. 今の入力の指紋が記録した指紋と同じなら、導き直さない (単位と指紋は同じトランザクションで書くので、単位は
//!    その入力から作ったもの)。
//! 3. 導く ([`evorag_memory::derive::derive`]。関門の結果の覚えはこのプロセスの中だけに持つ)。`import-v04` の根では、
//!    `import.v04_ended` の表で足す `end` を書いて導き直し、無くなるまで繰り返す (04 §7.4)。
//! 4. 単位の集合を丸ごと置き換える (足す・変わったものを書き直す・無くなったものを消す) と、指紋・軽い検査の成分・
//!    数えた理由の件数を、1 つの依頼で書く (04 §5.3)。操作が多いときは単位の境で分け、最初の依頼で指紋を消し、
//!    最後の依頼で書く (間で止まっても、指紋が無いので次の機会に導き直す)。最後の依頼は、使った台帳があることと、
//!    単位の根拠のターンの改訂の番号が読んだときと合うことを、書き手のトランザクションの中で確かめる (合わなければ
//!    捨てて、次の機会に導き直す)。
//!
//! 導出は LLM を使わない。利用者が操作したら、段の間 (読む前・導いた後・書く依頼の間) で止め、書かずに終える
//! (関門の結果の覚えは残るので、次の機会の導出は速い)。進み具合は指紋から分かるので job を書かない (04 §4)。
//! `memory.forget_key` が使えない・指示を読めないときは導かない (03 §3.1.1 のフェイルクローズ)。旧エンジンの根
//! ([`crate::RootFormat::V04Bench`]) では動かさない。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use evorag_memory::b3::{Dictionary, Env, Rules};
use evorag_memory::corrections::CORRECTION_V1;
use evorag_memory::derive::{
    self, Components, Counts, DerivedUnit, DirectiveStamp, GateCache, Inputs, LedgerDigest,
    Speaker, Stamp, TurnInput, Versions,
};
use evorag_memory::{
    DirectiveBody, DirectiveSet, KIND_DIRECTIVE, KIND_PROPOSAL, KIND_SEGMENT, KIND_TURN, KIND_UNIT,
    LedgerBody, LedgerRead, RuleVersions, SegmentBody, SelectEnv, Selected, StoredLedger,
    TURN_REV_FIELD, Turn, TurnRole, UnitBody, UnitState, V04Ended, read_ledger, select_ledger,
    turn_rev_checked,
};
use evorag_store::{Envelope, Read, ReadTxn, Store, WriteOp, WriteRequest, meta};
use evorag_types::Id;
use evorag_types::api::Event;
use serde::{Deserialize, Serialize};

use super::keys::Choice;
use crate::Inner;

/// 1 回の書き込みの依頼に入れる操作の数の目安 (`evorag rebuild` と同じ。書き手を長く塞がないため)。単位の操作は
/// 単位の境で分けるので、1 つの依頼はこれを少し超えうる。
const OPS_PER_WRITE: usize = 2_000;

/// 記録する指紋の形の版 (`memory.derive_fingerprint` の JSON の `v`)。
const RECORD_V: u32 = 1;

/// 手順の状態 (このプロセスの間だけ)。
#[derive(Default)]
pub(crate) struct State {
    /// 台帳・指示・選択が変わるたびに増える。導き終えた版と違えば、もう一度確かめる。
    version: u64,
    clean: Option<u64>,
    /// 関門 1〜7 の結果の覚え (プロセスの中だけ、04 §5.3)。導いている間は取り出している。
    cache: GateCache,
    /// このプロセスの間に導いて単位を書いた回数。
    runs: usize,
    /// このプロセスの間に、指紋が記録と同じで導かなかった回数 (起動時の軽い検査で済んだ回を含む)。
    skipped: usize,
    /// 最後に導いたときの単位の数 (数えた理由の件数は指紋と一緒に記録する、`doctor` が読む)。
    last_units: Option<usize>,
    /// このプロセスの間に `import.v04_ended` で足した `end` の数。
    import_ends: usize,
}

fn state(inner: &Inner) -> std::sync::MutexGuard<'_, State> {
    inner.derive.lock().unwrap_or_else(|e| e.into_inner())
}

/// 導出の入力 (台帳・指示・選択) が変わったかもしれない。
pub(crate) fn touch(inner: &Inner) {
    state(inner).version += 1;
}

/// 要るか (v0.5 の根で、起動時の突き合わせが済み、鍵が使え、確かめていない変更があるとき)。
pub(crate) fn needed(inner: &Inner) -> bool {
    if crate::old_engine(inner)
        || inner.facts_key.key().is_none()
        || !inner.startup_done.load(std::sync::atomic::Ordering::SeqCst)
    {
        return false;
    }
    let st = state(inner);
    st.clean != Some(st.version)
}

/// 試験と `doctor` のための数 ([`super::LedgerStats`] に入れる)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Stats {
    pub(crate) runs: usize,
    pub(crate) skipped: usize,
    pub(crate) units: Option<usize>,
    pub(crate) import_ends: usize,
}

pub(crate) fn stats(inner: &Inner) -> Stats {
    let st = state(inner);
    Stats {
        runs: st.runs,
        skipped: st.skipped,
        units: st.last_units,
        import_ends: st.import_ends,
    }
}

/// 記録する指紋 (`meta` の `memory.derive_fingerprint` の値。JSON)。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Recorded {
    v: u32,
    /// 導出の指紋 (64 桁の小文字の 16 進)。
    fingerprint: String,
    /// 起動時の軽い検査の成分 (04 §5.3)。
    stamp: Stamp,
    /// 書いた単位の数。
    units: usize,
    /// 数えた理由の件数 (理由の名前 → 数。値は持たない、04 §5.3 の「数えた理由」)。
    counts: RecordedCounts,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RecordedCounts {
    gates: BTreeMap<String, usize>,
    notes: BTreeMap<String, usize>,
    corrections: BTreeMap<String, usize>,
    fold: BTreeMap<String, usize>,
    mismatched: usize,
}

impl RecordedCounts {
    fn of(c: &Counts) -> Self {
        Self {
            gates: c
                .gates
                .iter()
                .map(|(k, v)| (k.as_str().to_owned(), *v))
                .collect(),
            notes: c
                .notes
                .iter()
                .map(|(k, v)| (k.as_str().to_owned(), *v))
                .collect(),
            corrections: c
                .corrections
                .iter()
                .map(|(k, v)| (k.as_str().to_owned(), *v))
                .collect(),
            fold: c
                .fold
                .iter()
                .map(|(k, v)| (k.as_str().to_owned(), *v))
                .collect(),
            mismatched: c.mismatched,
        }
    }
}

fn recorded(r: &ReadTxn<'_>) -> Option<Recorded> {
    let raw = r.meta(meta::DERIVE_FINGERPRINT).ok()??;
    serde_json::from_str::<Recorded>(&raw)
        .ok()
        .filter(|x| x.v == RECORD_V)
}

/// 指紋の成分のうち、台帳ごとの成分を除いたもの (選択・指示・版)。
struct Basis {
    choice: Choice,
    directives: DirectiveStamp,
    versions: Versions,
}

impl Basis {
    fn components<'a>(&'a self, ledgers: &'a [LedgerDigest]) -> Components<'a> {
        Components {
            ledgers,
            directives: self.directives,
            versions: &self.versions,
            current: self.choice.current(),
            previous: self.choice.previous_selection(),
        }
    }
}

fn versions(rules: &Rules<'_>) -> Versions {
    Versions::new(
        Dictionary::bundled(),
        rules,
        derive::dates::date_rules(),
        evorag_memory::profile::PROFILE_VERSION,
    )
}

fn directive_stamp(r: &ReadTxn<'_>) -> Option<DirectiveStamp> {
    let (count, max) = r.count_ids(KIND_DIRECTIVE).ok()?;
    Some(DirectiveStamp { count, max })
}

/// 起動時の軽い検査 (04 §4 の「要る作り直しは状態から求める」、§5.3): 記録した成分 (台帳の件数と最大の ID・指示の
/// 件数と最大の ID・版・今の選択と直前の選択) が今と合えば、導き直さない。キーだけを数え、本体は読まない
/// (NFR-101)。合わない・記録が無い・読めなければ、裏の処理で導き直す。起動の後の突き合わせの中で呼ぶ。
pub(crate) async fn check_at_start(inner: &Arc<Inner>) {
    if crate::old_engine(inner) || inner.facts_key.key().is_none() {
        return;
    }
    let version = state(inner).version;
    let choice = Choice::of(inner);
    let store = inner.store.clone();
    let same = tokio::task::spawn_blocking(move || -> Option<bool> {
        let r = store.read().ok()?;
        let Some(rec) = recorded(&r) else {
            return Some(false);
        };
        let (count, max) = r.count_ids(KIND_PROPOSAL).ok()?;
        let rules = Rules::bundled();
        let basis = Basis {
            choice,
            directives: directive_stamp(&r)?,
            versions: versions(&rules),
        };
        Some(basis.components(&[]).stamp_counted(count, max) == rec.stamp)
    })
    .await
    .ok()
    .flatten();
    if same == Some(true) {
        let mut st = state(inner);
        if st.version == version {
            st.clean = Some(version);
            st.skipped += 1;
        }
        tracing::info!("the derived units match the recorded inputs; no derivation at startup");
    } else {
        tracing::info!(
            "the derived units do not match the recorded inputs; they are derived again"
        );
    }
}

/// 読んだ記録 (導出の入力を借りる元)。
struct Snapshot {
    /// すべての台帳の指紋の成分。
    digests: Vec<LedgerDigest>,
    /// 区切りの呼び出しの台帳 (区切りの ID ごと)。
    ledgers: HashMap<Id, Vec<(Id, LedgerBody)>>,
    directives: Vec<(Id, DirectiveBody)>,
    directive_stamp: DirectiveStamp,
    /// 台帳の根拠のターンのセッションのすべてのターン (ID の順)。
    turns: Vec<Turn>,
    /// 今の単位 (読めた本体と封筒)。読めない単位は ID だけ。
    units: HashMap<Id, Option<(Envelope, UnitBody)>>,
    /// `import-v04` の表と取り込んだ時点 (`import-v04` の根で、照らし終えていないときだけ)。
    import: Option<(V04Ended, Id)>,
    /// 取り込んだターンの区切り (表を照らし終えたかの判定に使う)。
    segments: Vec<SegmentBody>,
}

/// 読めなかった・導けない理由。
enum Unready {
    /// 記録を読めなかった (次の機会に試し直す)。
    Failed,
    /// 指示を読めない (忘れるの範囲を確かめられないので導かない、03 §3.1.1)。
    Closed,
}

fn load_directives(r: &ReadTxn<'_>) -> Result<Vec<(Id, DirectiveBody)>, Unready> {
    let mut bodies = Vec::new();
    let mut unreadable = 0usize;
    r.for_each(KIND_DIRECTIVE, |x| {
        match x {
            Read::Ok(e) => match e.body_as::<DirectiveBody>() {
                Ok(b) => bodies.push((e.id, b)),
                Err(_) => unreadable += 1,
            },
            _ => unreadable += 1,
        }
        true
    })
    .map_err(|_| Unready::Failed)?;
    if unreadable > 0 {
        tracing::warn!(
            unreadable,
            "directives could not be read; the derivation waits (forgotten ranges are not known)"
        );
        return Err(Unready::Closed);
    }
    Ok(bodies)
}

/// `import.source` の取り込んだ時刻の位置 (その時刻の最も小さい UUID v7 の形の ID)。
fn imported_at(r: &ReadTxn<'_>) -> Option<Id> {
    let raw = r.meta(meta::IMPORT_SOURCE).ok()??;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let ms = v.get("imported_at")?.as_i64()?;
    let mut b = [0u8; 16];
    b[..6].copy_from_slice(&ms.to_be_bytes()[2..]);
    b[6] = 0x70;
    b[8] = 0x80;
    Some(Id::from_bytes(b))
}

/// 台帳の成分と指示の成分から今の入力の指紋を求め、記録した指紋 (あれば) と同じかを返す関数。
type SameFingerprint<'a> = dyn Fn(&[LedgerDigest], DirectiveStamp, Option<&Recorded>) -> bool + 'a;

/// 記録を読む。`same` は、台帳の成分と指示の成分から今の入力の指紋を求め、記録した指紋 (あれば) と同じかを返す
/// (同じなら `Ok(None)`。単位とターンは読まない)。
fn read_snapshot(store: &Store, same: &SameFingerprint<'_>) -> Result<Option<Snapshot>, Unready> {
    let r = store.read().map_err(|_| Unready::Failed)?;
    let directives = load_directives(&r)?;
    let directive_stamp = directive_stamp(&r).ok_or(Unready::Failed)?;
    let mut digests = Vec::new();
    let mut ledgers: HashMap<Id, Vec<(Id, LedgerBody)>> = HashMap::new();
    r.for_each(KIND_PROPOSAL, |x| {
        match x {
            Read::Ok(e) => {
                digests.push(LedgerDigest {
                    id: e.id,
                    sha256: e.body_digest(),
                });
                if let Some(LedgerRead::Segment(body)) = read_ledger(&e)
                    && let Some(seg) = body.segment
                {
                    ledgers.entry(seg).or_default().push((e.id, *body));
                }
            }
            // 読めない台帳も指紋の成分に入れる (本体のハッシュの代わりに 0)。
            Read::Corrupt { id, .. } | Read::Newer { id, .. } => digests.push(LedgerDigest {
                id,
                sha256: [0; 32],
            }),
        }
        true
    })
    .map_err(|_| Unready::Failed)?;
    let import = r
        .meta(meta::IMPORT_V04_ENDED)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<V04Ended>(&raw).ok())
        .filter(|t| !t.done)
        .and_then(|t| Some((t, imported_at(&r)?)));
    // 照らし終えていない `import.v04_ended` があれば、指紋が同じでも照らす。
    if import.is_none() && same(&digests, directive_stamp, recorded(&r).as_ref()) {
        return Ok(None);
    }
    // 台帳の根拠のターンのセッション (04 §5.3 の「導出に渡すターン」)。
    let mut sources: BTreeSet<Id> = BTreeSet::new();
    for list in ledgers.values() {
        for (_, b) in list {
            sources.extend(b.sentences.iter().map(|s| s.turn));
            sources.extend(b.inputs.refs.iter().map(|s| s.turn));
        }
    }
    let mut sessions: BTreeSet<Id> = BTreeSet::new();
    for t in &sources {
        if let Ok(Some(Read::Ok(e))) = r.get(KIND_TURN, *t)
            && let Ok(b) = e.body_as::<evorag_memory::TurnBody>()
        {
            sessions.insert(b.session);
        }
    }
    let mut turns = Vec::new();
    for s in &sessions {
        turns.extend(evorag_memory::session_turns(&r, *s).map_err(|_| Unready::Failed)?);
    }
    turns.sort_by_key(|t| t.envelope.id);
    let mut units = HashMap::new();
    r.for_each(KIND_UNIT, |x| {
        match x {
            Read::Ok(e) => {
                let body = e.body_as::<UnitBody>().ok();
                units.insert(e.id, body.map(|b| (e, b)));
            }
            Read::Corrupt { id, .. } | Read::Newer { id, .. } => {
                units.insert(id, None);
            }
        }
        true
    })
    .map_err(|_| Unready::Failed)?;
    let mut segments = Vec::new();
    if import.is_some() {
        r.for_each(KIND_SEGMENT, |x| {
            if let Read::Ok(e) = x
                && let Ok(b) = e.body_as::<SegmentBody>()
            {
                segments.push(b);
            }
            true
        })
        .map_err(|_| Unready::Failed)?;
    }
    Ok(Some(Snapshot {
        digests,
        ledgers,
        directives,
        directive_stamp,
        turns,
        units,
        import,
        segments,
    }))
}

/// 導出に渡すターン (同じセッションの 1 つ前のターンを指す形、04 §5.3)。改訂の番号を読めないターンは渡さない
/// (根拠にならず、その先の訂正は `context_missing` に倒れる)。
fn turn_inputs(turns: &[Turn]) -> BTreeMap<Id, TurnInput<'_>> {
    let mut last: HashMap<Id, Id> = HashMap::new();
    let mut out = BTreeMap::new();
    for t in turns {
        let session = t.body.session;
        let prev = last.insert(session, t.envelope.id);
        let Some(rev) = turn_rev_checked(&t.envelope) else {
            continue;
        };
        let speaker = match t.body.role {
            TurnRole::User => Speaker::User,
            TurnRole::Assistant | TurnRole::System => Speaker::Assistant,
        };
        out.insert(
            t.envelope.id,
            TurnInput {
                session,
                prev,
                speaker,
                rev,
                text: &t.body.text,
                tz_offset: t.body.obs.as_ref().and_then(|o| o.tz_offset),
                // 長い一度の入力の範囲は、まだターンの観測値に記録していない (M5.5 の TUI の段取りで入れる)。
                long_inputs: &[],
            },
        );
    }
    out
}

/// 導いた結果 (書く前)。
struct Outcome {
    units: Vec<DerivedUnit>,
    record: Recorded,
    /// 今の単位 (足す・書き直す・消すを決める)。
    old: HashMap<Id, Option<(Envelope, UnitBody)>>,
    /// 使った台帳 (書く前に、残っていることを確かめる)。
    used: Vec<Id>,
    /// 単位の根拠のターンと、読んだときの改訂の番号。
    anchors: BTreeMap<Id, u32>,
    /// `import.v04_ended` で足した `end` の数。
    ends: usize,
    /// 照らし終えた印を書く `import.v04_ended` の値。
    import_done: Option<String>,
}

enum Prepared {
    /// 今の入力の指紋が、記録した指紋と同じ (導き直さない)。
    Same,
    Derived(Box<Outcome>),
    Unready(Unready),
}

/// 取り込んだターンの区切りに、台帳がそろったか (`import.v04_ended` の照らし終えた印、03 §12.4)。取り込んだ時点より
/// 前のターンだけからなる区切りのすべてに、区切りの呼び出しの台帳 (状態を問わない) がある。
fn imported_segments_done(
    segments: &[SegmentBody],
    ledgers: &HashMap<Id, Vec<(Id, LedgerBody)>>,
    at: Id,
) -> bool {
    segments
        .iter()
        .filter(|s| !s.pairs.is_empty() && s.pairs.iter().all(|t| *t < at))
        .all(|s| s.id().is_some_and(|id| ledgers.contains_key(&id)))
}

/// 記録を読み、要れば導く (裏のスレッドで、単位を書く経路のロックの下で呼ぶ)。`import-v04` の `end` は、ここで
/// 書いて導き直す。
fn prepare(inner: &Arc<Inner>, choice: Choice, cache: &mut GateCache) -> Prepared {
    let Some(key) = inner.facts_key.key() else {
        return Prepared::Unready(Unready::Closed);
    };
    let rules = Rules::bundled();
    let mut basis = Basis {
        choice,
        directives: DirectiveStamp::default(),
        versions: versions(&rules),
    };
    let same = |digests: &[LedgerDigest], directives: DirectiveStamp, rec: Option<&Recorded>| {
        let now = derive::fingerprint(&Components {
            ledgers: digests,
            directives,
            versions: &basis.versions,
            current: basis.choice.current(),
            previous: basis.choice.previous_selection(),
        });
        rec.is_some_and(|r| r.fingerprint == now.to_hex())
    };
    let snap = match read_snapshot(&inner.store, &same) {
        Ok(Some(s)) => s,
        Ok(None) => return Prepared::Same,
        Err(e) => return Prepared::Unready(e),
    };
    basis.directives = snap.directive_stamp;

    // 区切りごとに使う台帳 (04 §5.2.1)。
    let mut revs: HashMap<Id, u32> = HashMap::new();
    for t in &snap.turns {
        if let Some(rev) = turn_rev_checked(&t.envelope) {
            revs.insert(t.envelope.id, rev);
        }
    }
    let env = SelectEnv {
        current: basis.choice.current(),
        build_info: &basis.choice.build_info,
        previous: basis.choice.previous_selection(),
        versions: RuleVersions::current(CORRECTION_V1),
        turn_rev: |id: Id| revs.get(&id).copied(),
    };
    let mut segments: Vec<&Id> = snap.ledgers.keys().collect();
    segments.sort();
    let mut selected: Vec<Selected<'_>> = Vec::new();
    for seg in segments {
        let stored: Vec<StoredLedger<'_>> = snap.ledgers[seg]
            .iter()
            .map(|(id, body)| StoredLedger { id: *id, body })
            .collect();
        if let Some(s) = select_ledger(*seg, &stored, &env) {
            selected.push(s);
        }
    }
    let turns = turn_inputs(&snap.turns);
    let lang = inner.language;
    let mut bodies = snap.directives.clone();
    let directive_set = |bodies: &[(Id, DirectiveBody)]| {
        DirectiveSet::new(
            bodies.iter().cloned(),
            evorag_memory::redaction_marker(lang.as_str()),
            |s| rules.resolve_entity(s),
        )
    };
    let run = |directives: &DirectiveSet, cache: &mut GateCache| {
        derive::derive(
            &Inputs {
                ledgers: &selected,
                turns: &turns,
                directives,
                env: Env {
                    dictionary: Dictionary::bundled(),
                    rules: &rules,
                    key,
                },
                dates: derive::dates::date_rules(),
            },
            cache,
        )
    };
    let mut directives = directive_set(&bodies);
    let mut derived = run(&directives, cache);
    let mut ends = 0usize;
    let mut import_done = None;
    if let Some((table, at)) = &snap.import {
        // 足した `end` を書いて導き直し、無くなるまで繰り返す (組ごとに表の値の数で止まる、04 §7.4)。
        for _ in 0..=table.values.len() {
            let found = derive::import_ends(&derived, table, &directives, key, *at, |s| {
                rules.resolve_entity(s)
            });
            if found.is_empty() {
                break;
            }
            let w = crate::writes(inner);
            let mut ops = Vec::new();
            let mut added = Vec::new();
            for e in &found {
                let body = e.body();
                match w.directive(&body) {
                    Ok((id, o)) => {
                        ops.extend(o);
                        added.push((id, body));
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "an import end could not be made");
                        return Prepared::Unready(Unready::Failed);
                    }
                }
            }
            if let Err(err) = inner
                .writer
                .submit_wait(WriteRequest::background_durable(ops))
            {
                tracing::warn!(error = %err, "import ends could not be written");
                return Prepared::Unready(Unready::Failed);
            }
            ends += added.len();
            for (id, _) in &added {
                basis.directives.count += 1;
                basis.directives.max = basis.directives.max.max(Some(*id));
            }
            bodies.extend(added);
            directives = directive_set(&bodies);
            derived = run(&directives, cache);
        }
        if imported_segments_done(&snap.segments, &snap.ledgers, *at) {
            let mut done = table.clone();
            done.done = true;
            import_done = serde_json::to_string(&done).ok();
        }
    }
    let fingerprint = derive::fingerprint(&basis.components(&snap.digests));
    let stamp = basis.components(&snap.digests).stamp();
    let mut anchors = BTreeMap::new();
    for u in &derived.units {
        for a in &u.body.anchors {
            anchors.insert(a.turn, a.rev);
        }
    }
    let record = Recorded {
        v: RECORD_V,
        fingerprint: fingerprint.to_hex(),
        stamp,
        units: derived.units.len(),
        counts: RecordedCounts::of(&derived.counts),
    };
    tracing::debug!(
        units = derived.units.len(),
        hits = derived.cache.hits,
        misses = derived.cache.misses,
        "derived"
    );
    let used = selected.iter().map(|s| s.ledger.id).collect();
    Prepared::Derived(Box::new(Outcome {
        units: derived.units,
        record,
        old: snap.units,
        used,
        anchors,
        ends,
        import_done,
    }))
}

/// 単位の変化の件数 (状態の行の知らせ、04 §5.3 の「知らせ」)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Changes {
    added: usize,
    replaced: usize,
    contested: usize,
}

fn changes(old: &HashMap<Id, Option<(Envelope, UnitBody)>>, new: &[DerivedUnit]) -> Changes {
    let mut c = Changes::default();
    for u in new {
        let before = old
            .get(&u.id)
            .and_then(|x| x.as_ref())
            .map(|(_, b)| b.state);
        let now = u.body.state;
        match before {
            None => c.added += 1,
            Some(b) => {
                if b == Some(UnitState::Live) && now == Some(UnitState::Superseded) {
                    c.replaced += 1;
                }
            }
        }
        if now == Some(UnitState::Contested) && before.flatten() != Some(UnitState::Contested) {
            c.contested += 1;
        }
    }
    c
}

/// 書く操作 (単位ごとのまとまり) と、変わった単位の数。
fn unit_writes(inner: &Inner, o: &Outcome) -> Result<(Vec<Vec<WriteOp>>, usize), String> {
    let now = inner.clock.now();
    let mut groups = Vec::new();
    let mut changed = 0usize;
    let keep: BTreeSet<Id> = o.units.iter().map(|u| u.id).collect();
    for u in &o.units {
        let previous = o.old.get(&u.id).and_then(|x| x.as_ref());
        if previous.is_some_and(|(_, b)| *b == u.body) {
            continue;
        }
        let ops = evorag_memory::unit_ops(u.id, now, &u.body, previous.map(|(e, _)| e))
            .map_err(|e| e.to_string())?;
        groups.push(ops);
        changed += 1;
    }
    let mut gone: Vec<&Id> = o.old.keys().filter(|id| !keep.contains(id)).collect();
    gone.sort();
    for id in gone {
        let ops = match &o.old[id] {
            Some((e, _)) => evorag_memory::unit_delete_ops(e),
            // 読めない単位は封筒と関係を消す (派生の種類の壊れた記録は書き手が消す、03 §8)。
            None => vec![
                WriteOp::Delete {
                    kind: KIND_UNIT.into(),
                    id: *id,
                },
                WriteOp::DeleteLinksOf(*id),
            ],
        };
        groups.push(ops);
        changed += 1;
    }
    Ok((groups, changed))
}

/// 書く依頼に分ける。最後の依頼に、前提 (使った台帳があり、根拠のターンの改訂の番号が合う) と指紋を入れる。
/// 2 つ以上に分けるときは、最初の依頼で指紋を消す。
fn batches(groups: Vec<Vec<WriteOp>>, o: &Outcome) -> Result<Vec<Vec<WriteOp>>, String> {
    let mut out: Vec<Vec<WriteOp>> = Vec::new();
    let mut cur: Vec<WriteOp> = Vec::new();
    for g in groups {
        if !cur.is_empty() && cur.len() + g.len() > OPS_PER_WRITE {
            out.push(std::mem::take(&mut cur));
        }
        cur.extend(g);
    }
    out.push(cur);
    if out.len() > 1 {
        out[0].insert(0, WriteOp::SetDeriveFingerprint(None));
    }
    let last = out.last_mut().expect("at least one request");
    for id in &o.used {
        last.push(WriteOp::Expect {
            kind: KIND_PROPOSAL.into(),
            id: *id,
            field: None,
        });
    }
    for (turn, rev) in &o.anchors {
        last.push(WriteOp::Expect {
            kind: KIND_TURN.into(),
            id: *turn,
            field: Some((TURN_REV_FIELD.into(), u64::from(*rev))),
        });
    }
    let record = serde_json::to_string(&o.record).map_err(|e| e.to_string())?;
    last.push(WriteOp::SetDeriveFingerprint(Some(record)));
    if let Some(done) = &o.import_done {
        last.push(WriteOp::SetMetaLatest {
            key: meta::IMPORT_V04_ENDED.into(),
            value: done.clone(),
        });
    }
    Ok(out)
}

/// 手順を動かす。利用者が操作したら段の間で止め、`None` を返す。終えたら、進んだか (単位か指紋を書いた・読み直す
/// ために続けるとき真)。
pub(crate) async fn run(inner: &Arc<Inner>, generation: u64) -> Option<bool> {
    let yielded = || inner.activity.generation() != generation;
    if yielded() {
        return None;
    }
    let version = state(inner).version;
    let choice = Choice::of(inner);
    // 読んでから書き終えるまで、単位を書く経路のロックを持つ (04 §5.2.1 の「書き込みの直列化」)。
    let lock = inner.facts_lock.clone().lock_owned().await;
    if yielded() {
        return None;
    }
    let mut cache = std::mem::take(&mut state(inner).cache);
    let worker = inner.clone();
    let joined = tokio::task::spawn_blocking(move || {
        let prepared = prepare(&worker, choice, &mut cache);
        (prepared, cache)
    })
    .await;
    let Ok((prepared, cache)) = joined else {
        return Some(false);
    };
    state(inner).cache = cache;
    let outcome = match prepared {
        Prepared::Same => {
            let mut st = state(inner);
            if st.version == version {
                st.clean = Some(version);
            }
            st.skipped += 1;
            return Some(false);
        }
        Prepared::Unready(Unready::Closed | Unready::Failed) => return Some(false),
        Prepared::Derived(o) => o,
    };
    if outcome.ends > 0 {
        // 指示を足したので、台帳の手順と区切りの鍵も突き合わせ直す (`end` は鍵のふるいには効かない)。
        state(inner).import_ends += outcome.ends;
        super::touch(inner);
        super::keys::touch(inner);
        tracing::info!(
            ends = outcome.ends,
            "ends were added from the v0.4 state table"
        );
    }
    if yielded() {
        return None;
    }
    let (groups, changed) = match unit_writes(inner, &outcome) {
        Ok(x) => x,
        Err(e) => {
            tracing::warn!(error = %e, "derived units could not be written");
            return Some(false);
        }
    };
    let requests = match batches(groups, &outcome) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, "derived units could not be written");
            return Some(false);
        }
    };
    let n = requests.len();
    for (i, ops) in requests.into_iter().enumerate() {
        if i > 0 && yielded() {
            // 指紋は最初の依頼で消してあるので、次の機会に導き直す。
            return None;
        }
        if let Err(e) = crate::write_outcome(inner, evorag_memory::units_request(ops)).await {
            tracing::warn!(error = %e, batch = i, batches = n, "derived units were not written");
            // 読んだ後に入力が変わった (台帳の置き換え・伏せ字) なら、読み直して導き直す。
            return Some(state(inner).version != version);
        }
    }
    drop(lock);
    let c = changes(&outcome.old, &outcome.units);
    {
        let mut st = state(inner);
        if st.version == version {
            st.clean = Some(version);
        }
        st.runs += 1;
        st.last_units = Some(outcome.units.len());
    }
    tracing::info!(
        units = outcome.units.len(),
        changed,
        added = c.added,
        replaced = c.replaced,
        contested = c.contested,
        "units derived"
    );
    if changed > 0 {
        // private の印が変わりうるので、区切りの鍵を突き合わせ直す (04 §5.5、手順 5)。
        super::keys::touch(inner);
    }
    if c != Changes::default() {
        crate::emit(
            inner,
            Event::FactsChanged {
                added: c.added,
                replaced: c.replaced,
                contested: c.contested,
            },
        );
    }
    Some(true)
}
