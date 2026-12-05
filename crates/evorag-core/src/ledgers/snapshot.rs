//! 記録を読んで、区切りを決め (04 §4 の手順 2)、呼ぶ区切りの B2 の入力を作る (手順 3 の前半)。I/O は読み取りだけ。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;

use evorag_memory::b2::{self, Text};
use evorag_memory::corrections::{CORRECTION_V1, find_holes};
use evorag_memory::{
    CallDecision, Current, DirectiveBody, DirectiveSet, KIND_DIRECTIVE, KIND_PROPOSAL,
    KIND_SEGMENT, LedgerBody, LedgerRead, LedgerStatus, MODE_CHAT, RedoJob, RedoSegment,
    RuleVersions, SegmentBody, SegmentChange, SelectEnv, Selection, Stage, StoredLedger, Through,
    Turn, TurnRole, ledger_valid, needs_call, plan_calls, plan_segments, read_ledger,
    restore_segment, select_ledger, turn_rev_checked,
};
use evorag_store::key::Part;
use evorag_store::{Envelope, LookupRange, Read, ReadTxn, Store};
use evorag_types::{Id, PromptLanguage, Timestamp};

use super::Target;

/// ターンの本文 (B2 に渡す形。`[非表示]` の範囲は今の本文の位置)。
#[derive(Debug, Clone)]
pub(super) struct OwnedText {
    pub(super) turn: Id,
    pub(super) rev: u32,
    pub(super) text: String,
    pub(super) hidden: Vec<Range<usize>>,
}

impl OwnedText {
    pub(super) fn view(&self) -> Text<'_> {
        Text {
            turn: self.turn,
            rev: self.rev,
            text: &self.text,
            hidden: &self.hidden,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct OwnedPair {
    pub(super) utterance: OwnedText,
    pub(super) reply: Option<OwnedText>,
}

#[derive(Debug, Clone)]
pub(super) struct OwnedCandidate {
    pub(super) turn: Id,
    pub(super) pattern: &'static str,
    pub(super) new: Range<usize>,
    pub(super) old: Option<Range<usize>>,
    pub(super) previous: Option<OwnedText>,
}

/// 呼ぶ区切り 1 つ。
#[derive(Debug, Clone)]
pub(super) struct Work {
    pub(super) id: Id,
    pub(super) body: SegmentBody,
    /// 渡せる往復 (発話が読めて、忘れるの指示と合うもの)。
    pub(super) pairs: Vec<OwnedPair>,
    pub(super) candidates: Vec<OwnedCandidate>,
}

impl Work {
    /// 台帳の `through`: 区切りの最後の往復と往復の数 (読めない往復を含む)。渡した往復で数えると、読めない往復の
    /// ある区切りは `through` が区切りに合わず、呼び直し続けるため (04 §5.2.1 の「判定の細目」)。
    pub(super) fn through(&self) -> Option<Through> {
        Some(Through {
            turn: *self.body.pairs.last()?,
            pairs: u32::try_from(self.body.pairs.len()).ok()?,
        })
    }
}

/// 手順 2 で読んで決めたもの。
pub(super) struct Snapshot {
    /// 書く区切り (本体と、読んだ前の記録)。最初の往復の順。
    pub(super) writes: Vec<(SegmentBody, Option<Envelope>)>,
    /// 呼ぶ区切り (`needs_call` が真の区切りを最初の往復の順 (セッションをまたぐ 1 本の列) に、その後に呼び直しの
    /// job の区切りを古い順に、04 §5.2.1 の「呼び直しの job」)。
    pub(super) work: Vec<Work>,
    pub(super) due_at: Option<i64>,
    /// 入力を読んだときに見えていた最新の忘れるの指示。
    pub(super) forgets_seen: Option<Id>,
    /// 読んだ呼び直しの job (無ければ空)。
    pub(super) redo: Vec<RedoJob>,
    /// 呼び直しの job にあるのに無くなった区切り (呼ばずに外す)。
    pub(super) gone: Vec<Id>,
}

/// 区切りを決めた結果 (呼ぶかの判定の前)。
struct Planned {
    writes: Vec<(SegmentBody, Option<Envelope>)>,
    due_at: Option<i64>,
    /// 区切りと、そのセッションのターン (`session_turns` の位置)。最初の往復の順。
    segments: Vec<(SegmentBody, usize)>,
    session_turns: Vec<Vec<Turn>>,
    /// 区切りを決められなかったセッションの、記録した区切り (区切りはあるので、呼び直しの job から外さない)。
    unplanned: Vec<Id>,
    ledgers: HashMap<Id, Vec<(Id, LedgerBody)>>,
}

impl Planned {
    /// 今ある区切りの ID (最初の往復の順に、区切りを決められなかったセッションの区切りを後ろに)。
    fn ids(&self) -> Vec<Id> {
        self.segments
            .iter()
            .filter_map(|(b, _)| b.id())
            .chain(self.unplanned.iter().copied())
            .collect()
    }
}

/// 効いている指示を読む。読めない指示があれば `None` (忘れるの範囲を確かめられないので呼ばない)。
pub(super) fn load_directives(r: &ReadTxn<'_>, lang: PromptLanguage) -> Option<DirectiveSet> {
    let mut bodies: Vec<(Id, DirectiveBody)> = Vec::new();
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
    .ok()?;
    if unreadable > 0 {
        tracing::warn!(
            unreadable,
            "directives could not be read; segment calls wait (forgotten ranges are not known)"
        );
        return None;
    }
    // 呼び名の解き方は、伏せる範囲と掃除には効かない (entity を見ない) ので、そのまま比べる。
    Some(DirectiveSet::new(
        bodies,
        evorag_memory::redaction_marker(lang.as_str()),
        str::to_owned,
    ))
}

/// 台帳を読む (区切りの呼び出しの台帳だけ。区切りの ID ごと)。型として読めない台帳は有効でない台帳なので
/// 選び方に渡さない (消さない)。
pub(super) fn load_ledgers(r: &ReadTxn<'_>) -> Option<HashMap<Id, Vec<(Id, LedgerBody)>>> {
    let mut out: HashMap<Id, Vec<(Id, LedgerBody)>> = HashMap::new();
    r.for_each(KIND_PROPOSAL, |x| {
        if let Read::Ok(e) = x
            && let Some(LedgerRead::Segment(body)) = read_ledger(&e)
            && let Some(seg) = body.segment
        {
            out.entry(seg).or_default().push((e.id, *body));
        }
        true
    })
    .ok()?;
    Some(out)
}

/// 区切り `segment` の台帳 (台帳の ID の順。[`load_ledgers`] のその区切りの分と同じ。副索引で引く)。読めない台帳は
/// 除く。読み取りに失敗したら `None`。
pub(super) fn ledgers_of(r: &ReadTxn<'_>, segment: Id) -> Option<Vec<(Id, LedgerBody)>> {
    let mut out = Vec::new();
    for l in r
        .lookup(
            KIND_PROPOSAL,
            evorag_memory::LOOKUP_LEDGER_SEGMENT,
            &LookupRange::Eq(Part::Id(segment)),
            false,
            None,
        )
        .ok()?
    {
        if let Some(Read::Ok(e)) = r.get(KIND_PROPOSAL, l.id).ok()?
            && let Some(LedgerRead::Segment(body)) = read_ledger(&e)
            && body.segment == Some(segment)
        {
            out.push((e.id, *body));
        }
    }
    out.sort_by_key(|(id, _)| *id);
    out.dedup_by_key(|(id, _)| *id);
    Some(out)
}

/// 記録した区切り (封筒と本体)。台帳から戻した区切りは、封筒が無い (まだ書いていない)。
type Known = (Option<Envelope>, SegmentBody);

/// 記録した区切り (セッションごと、封筒と本体)。
fn load_segments(r: &ReadTxn<'_>) -> Option<HashMap<Id, Vec<Known>>> {
    let mut out: HashMap<Id, Vec<Known>> = HashMap::new();
    r.for_each(KIND_SEGMENT, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<SegmentBody>()
        {
            out.entry(b.session).or_default().push((Some(e), b));
        }
        true
    })
    .ok()?;
    Some(out)
}

/// ターンを B2 に渡す形にする。忘れるの指示と合わない (印の範囲を求められない) ターンと、改訂の番号を読めない
/// ターンは渡さない (`None`)。
pub(super) fn owned_text(directives: &DirectiveSet, t: &Turn) -> Option<OwnedText> {
    let rev = turn_rev_checked(&t.envelope)?;
    let hidden = directives
        .redactions()
        .hidden_ranges(t.envelope.id, &t.body.text, rev)?;
    Some(OwnedText {
        turn: t.envelope.id,
        rev,
        text: t.body.text.clone(),
        hidden,
    })
}

/// 呼ぶかの判定に要る値 (呼ぶ先が決まっているときだけ)。
pub(super) struct Judge<'a> {
    /// 今の選択 (縮退の間は縮退の選択)。
    pub(super) current: Current<'a>,
    /// 今呼ぶ先の llama-server の `build_info`。
    pub(super) build_info: &'a str,
    /// 今の要求の付け足しのハッシュ (`failed` の台帳の `extra_hash` と比べる。分からなければ `None`、v0.6)。
    pub(super) extra_hash: Option<&'a str>,
    /// 思考だけのモデルの今の思考の予算 (思考で上限を使い切った台帳の予算と比べる。ほかは `None`、v0.6)。
    pub(super) reasoning_budget: Option<u32>,
    /// 今呼ぶ先のスロットの文脈の長さ (`request_rejected` の台帳の `n_ctx` と比べる。分からなければ `None`、v0.6)。
    pub(super) n_ctx: Option<u32>,
    /// 直前の選択の model_key。
    pub(super) previous: Option<String>,
    pub(super) unsent: &'a HashMap<Id, usize>,
}

impl<'a> Judge<'a> {
    /// 呼ぶ先 `target` で判定する。
    pub(super) fn of(
        target: &'a Target,
        previous: Option<String>,
        unsent: &'a HashMap<Id, usize>,
    ) -> Self {
        Self {
            current: target.current(),
            build_info: &target.build_info,
            extra_hash: Some(&target.extra_hash),
            reasoning_budget: target.reasoning_budget,
            n_ctx: target.n_ctx,
            previous,
            unsent,
        }
    }
}

/// 記録を読んで区切りを決める (手順 2。指示を読まない)。読めなければ `None`。
fn plan(r: &ReadTxn<'_>, now_ms: i64) -> Option<Planned> {
    let ledgers = load_ledgers(r)?;
    let mut segments = load_segments(r)?;
    let known_ids: BTreeSet<Id> = segments
        .values()
        .flatten()
        .filter_map(|(_, b)| b.id())
        .collect();
    let mut out = Planned {
        writes: Vec::new(),
        due_at: None,
        segments: Vec::new(),
        session_turns: Vec::new(),
        unplanned: Vec::new(),
        ledgers: HashMap::new(),
    };
    let mut sessions = evorag_memory::list_sessions(r, usize::MAX).ok()?;
    sessions.sort_by_key(|s| s.envelope.id);
    for s in sessions {
        if s.body.mode != MODE_CHAT {
            continue;
        }
        let sid = s.envelope.id;
        let turns = evorag_memory::session_turns(r, sid).ok()?;
        let mut known: Vec<Known> = segments.remove(&sid).unwrap_or_default();
        restore(
            sid,
            &turns,
            &ledgers,
            &known_ids,
            &mut known,
            &mut out.writes,
        );
        let bodies: Vec<SegmentBody> = known.iter().map(|(_, b)| b.clone()).collect();
        let plan = match plan_segments(
            sid,
            &s.body.mode,
            &turns,
            &bodies,
            Timestamp::from_millis(now_ms),
        ) {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(error = %e, "the recorded segments of a session do not fit; it is skipped");
                out.unplanned.extend(
                    known
                        .iter()
                        .filter(|(e, _)| e.is_some())
                        .filter_map(|(_, b)| b.id()),
                );
                continue;
            }
        };
        if plan.tail().is_some()
            && let Some(last) = turns
                .iter()
                .map(|t| t.envelope.created_at.as_millis())
                .max()
        {
            let at = last.saturating_add(evorag_memory::SEGMENT_CLOSE_AFTER_MS);
            out.due_at = Some(out.due_at.map_or(at, |d| d.min(at)));
        }
        for seg in plan.segments {
            if seg.change != SegmentChange::Kept {
                let previous = known
                    .iter()
                    .find_map(|(e, _)| e.as_ref().filter(|e| e.id == seg.id))
                    .cloned();
                out.writes.push((seg.body.clone(), previous));
            }
            out.segments.push((seg.body, out.session_turns.len()));
        }
        out.session_turns.push(turns);
    }
    out.writes.sort_by_key(|(b, _)| b.pairs.first().copied());
    out.segments.sort_by_key(|(b, _)| b.pairs.first().copied());
    out.ledgers = ledgers;
    Some(out)
}

/// 今ある区切りの ID (閉じていない末尾と、まだ書いていない区切りを含む。最初の往復の順)。`evorag rebuild --ledgers` が
/// 呼び直しの job の `ids` にする (04 §5.2.1 の「呼び直しの job」)。何も書かない。
pub(crate) fn segment_ids(store: &Store, now_ms: i64) -> Option<Vec<Id>> {
    let r = store.read().ok()?;
    Some(plan(&r, now_ms)?.ids())
}

/// 記録を読んで、区切りを決め (手順 2)、呼ぶ区切りの入力を作る (手順 3 の前半)。
pub(super) fn read(
    r: &ReadTxn<'_>,
    lang: PromptLanguage,
    now_ms: i64,
    judge: Option<&Judge<'_>>,
) -> Option<Snapshot> {
    let directives = load_directives(r, lang)?;
    let forgets_seen = directives.forgets().iter().map(|f| f.id()).max();
    let forgotten: BTreeSet<Id> = directives
        .forgets()
        .iter()
        .flat_map(|f| f.targets().iter().copied())
        .collect();
    let mut planned = plan(r, now_ms)?;
    let redo = read_redo(r)?;
    let redo_ids = evorag_memory::redo_ids(&redo);
    let present: BTreeSet<Id> = planned.ids().into_iter().collect();
    let mut snap = Snapshot {
        writes: std::mem::take(&mut planned.writes),
        work: Vec::new(),
        due_at: planned.due_at,
        forgets_seen,
        gone: redo_ids.difference(&present).copied().collect(),
        redo,
    };
    let Some(judge) = judge else {
        return Some(snap);
    };

    // 呼ぶかの判定 (04 §5.2.1 の `needs_call`)。
    let revs = revs_of(&planned);
    let env = select_env(judge, &revs);
    let judged: Vec<RedoSegment> = judge_all(&planned, judge, &env)
        .into_iter()
        .map(|j| j.redo)
        .collect();
    let by_id: HashMap<Id, (&SegmentBody, usize)> = planned
        .segments
        .iter()
        .filter_map(|(body, at)| Some((body.id()?, (body, *at))))
        .collect();
    // `needs_call` の区切りの後に、呼び直しの job の区切りを古い順に (04 §5.2.1 の「呼び直しの job」)。
    for id in plan_calls(&judged, &redo_ids).call {
        let Some((body, at)) = by_id.get(&id) else {
            continue;
        };
        let turns = &planned.session_turns[*at];
        snap.work
            .push(work_of(id, body, turns, &directives, &forgotten));
    }
    Some(snap)
}

/// 1 つのセッションの数え直しの結果 ([`session_calls`])。
pub(super) struct SessionCalls {
    /// 判定し直した区切り (閉じていない区切りと、まだ書いていない区切り)。
    pub(super) judged: BTreeSet<Id>,
    /// そのうち呼ぶ区切り ([`read`] の `work` と同じ決め方)。
    pub(super) call: BTreeSet<Id>,
}

/// セッション `session` の、閉じていない区切りとまだ書いていない区切りだけを判定し直す (状態の行の残りの区切りの数の、
/// 会話の途中の数え直し、07 §2.1)。読むのは、そのセッションのターンと区切り、判定する区切りの台帳だけ (全区切りの
/// 台帳は読まない)。閉じた区切りは往復を足しても変わらないので、判定し直さない。
///
/// 記録を失った区切り (台帳から戻す区切り、04 §2) があるかもしれないとき・区切りを決められないとき・読めないときは
/// `None` (全区切りで数え直す)。
pub(super) fn session_calls(
    r: &ReadTxn<'_>,
    lang: PromptLanguage,
    now_ms: i64,
    judge: &Judge<'_>,
    session: Id,
) -> Option<SessionCalls> {
    // 指示を読めなければ、全区切りの数え方 ([`read`]) は呼ぶ区切りを返さない。同じに数えるため、ここでは数え直さない。
    load_directives(r, lang)?;
    let s = evorag_memory::load_session(r, session).ok()?;
    let turns = evorag_memory::session_turns(r, session).ok()?;
    let mut known: Vec<SegmentBody> = Vec::new();
    for e in r
        .lookup(
            KIND_SEGMENT,
            evorag_memory::LOOKUP_SEGMENT_SESSION,
            &LookupRange::Eq(Part::Id(session)),
            false,
            None,
        )
        .ok()?
    {
        if let Some(Read::Ok(env)) = r.get(KIND_SEGMENT, e.id).ok()?
            && let Ok(b) = env.body_as::<SegmentBody>()
        {
            known.push(b);
        }
    }
    let ledgers_of = |seg: Id| -> Option<Vec<(Id, LedgerBody)>> {
        let mut out = Vec::new();
        for l in r
            .lookup(
                KIND_PROPOSAL,
                evorag_memory::LOOKUP_LEDGER_SEGMENT,
                &LookupRange::Eq(Part::Id(seg)),
                false,
                None,
            )
            .ok()?
        {
            if let Some(Read::Ok(e)) = r.get(KIND_PROPOSAL, l.id).ok()?
                && let Some(LedgerRead::Segment(body)) = read_ledger(&e)
                && body.segment == Some(seg)
            {
                out.push((e.id, *body));
            }
        }
        Some(out)
    };
    // 区切りに入っていない発話から始まる区切りに台帳があれば、記録を失った区切りかもしれない (戻すのは全区切りの
    // 読み方だけなので、ここでは数え直さない)。
    let covered: BTreeSet<Id> = known.iter().flat_map(|b| b.pairs.iter().copied()).collect();
    for t in turns
        .iter()
        .filter(|t| t.body.role == TurnRole::User && !covered.contains(&t.envelope.id))
    {
        if !ledgers_of(evorag_memory::segment_id(t.envelope.id))?.is_empty() {
            return None;
        }
    }
    let plan = plan_segments(
        session,
        &s.body.mode,
        &turns,
        &known,
        Timestamp::from_millis(now_ms),
    )
    .ok()?;
    let mut planned = Planned {
        writes: Vec::new(),
        due_at: None,
        segments: Vec::new(),
        session_turns: vec![turns],
        unplanned: Vec::new(),
        ledgers: HashMap::new(),
    };
    for seg in plan.segments {
        if seg.change == SegmentChange::Kept && seg.body.closed {
            continue;
        }
        planned.ledgers.insert(seg.id, ledgers_of(seg.id)?);
        planned.segments.push((seg.body, 0));
    }
    let redo_ids = evorag_memory::redo_ids(&read_redo(r)?);
    let revs = revs_of(&planned);
    let env = select_env(judge, &revs);
    let judged: Vec<RedoSegment> = judge_all(&planned, judge, &env)
        .into_iter()
        .map(|j| j.redo)
        .collect();
    Some(SessionCalls {
        judged: planned.ids().into_iter().collect(),
        call: plan_calls(&judged, &redo_ids).call.into_iter().collect(),
    })
}

/// 呼び直しの job を読む (読めなければ `None`)。
fn read_redo(r: &ReadTxn<'_>) -> Option<Vec<RedoJob>> {
    match evorag_memory::redo_jobs(r) {
        Ok(j) => Some(j),
        Err(e) => {
            tracing::warn!(error = %e, "the ledger redo job could not be read");
            None
        }
    }
}

/// ターンの今の改訂の番号 (読んだすべてのセッションのターンから)。
fn revs_of(planned: &Planned) -> HashMap<Id, u32> {
    let mut revs: HashMap<Id, u32> = HashMap::new();
    for turns in &planned.session_turns {
        for t in turns {
            if let Some(rev) = turn_rev_checked(&t.envelope) {
                revs.insert(t.envelope.id, rev);
            }
        }
    }
    revs
}

/// 選び方と判定の入力 (04 §5.2.1)。
fn select_env<'a>(
    judge: &'a Judge<'_>,
    revs: &'a HashMap<Id, u32>,
) -> SelectEnv<'a, impl Fn(Id) -> Option<u32> + 'a> {
    SelectEnv {
        current: judge.current,
        build_info: judge.build_info,
        extra_hash: judge.extra_hash,
        reasoning_budget: judge.reasoning_budget,
        n_ctx: judge.n_ctx,
        previous: judge.previous.as_deref().map(|model_key| Selection {
            variant: b2::VARIANT,
            model_key,
        }),
        versions: RuleVersions::current(CORRECTION_V1),
        turn_rev: |id: Id| revs.get(&id).copied(),
    }
}

/// 区切り 1 つの判定。
struct Judged {
    /// 呼び直しの job との組み合わせに渡す判定。
    redo: RedoSegment,
    /// 使う台帳の段 (使える台帳が無ければ `None`。区切りを決められなかったセッションの区切りも `None`)。
    stage: Option<Stage>,
}

/// 区切りごとに、使う台帳の段と、呼ぶか (04 §5.2.1 の `needs_call`) を決める (最初の往復の順)。区切りを決められ
/// なかったセッションの区切りは、呼ばずに置く (後ろに足す)。
fn judge_all<F: Fn(Id) -> Option<u32>>(
    planned: &Planned,
    judge: &Judge<'_>,
    env: &SelectEnv<'_, F>,
) -> Vec<Judged> {
    let mut out: Vec<Judged> = Vec::new();
    for (body, _) in &planned.segments {
        let Some(id) = body.id() else { continue };
        let stored: Vec<StoredLedger<'_>> = planned
            .ledgers
            .get(&id)
            .map(|v| {
                v.iter()
                    .map(|(lid, b)| StoredLedger { id: *lid, body: b })
                    .collect()
            })
            .unwrap_or_default();
        let stage = select_ledger(id, &stored, env).map(|s| s.stage);
        // 全部を送れなかった区切りは、往復が変わるまで (このプロセスの間) 呼ばずに置く。
        let held = judge.unsent.get(&id) == Some(&body.pairs.len());
        let needs = !held && {
            match needs_call(body, &stored, env) {
                CallDecision::Call(reason) => {
                    tracing::debug!(?reason, pairs = body.pairs.len(), "a segment is called");
                    true
                }
                CallDecision::Keep(_) => false,
            }
        };
        out.push(Judged {
            redo: RedoSegment {
                id,
                needs_call: needs,
                held,
            },
            stage,
        });
    }
    out.extend(planned.unplanned.iter().map(|id| Judged {
        redo: RedoSegment {
            id: *id,
            needs_call: false,
            held: true,
        },
        stage: None,
    }));
    out
}

/// 台帳と区切りの数 (`doctor` が示す、03 §10・04 §5.2.1)。値と本文を持たない。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Census {
    /// 区切りの呼び出しの台帳の、選択 (変種・呼んだ model_key・縮退で作ったか) ごとの数 (本体を型として読めない
    /// 台帳は、頭の変種と model_key で、縮退でないものとして数える)。
    pub(crate) by_selection: BTreeMap<(String, String, bool), usize>,
    /// 有効でない台帳 (出典の `{turn, rev}` か規則の版が今と合わない・本体を型として読めない) の数。
    pub(crate) invalid: usize,
    pub(crate) partial: usize,
    pub(crate) failed: usize,
    /// `failed` の台帳の、理由の種類ごとの数 (v0.6、07 §5 の「呼ぶのをやめた区切り」。[`failed_kind`])。
    pub(crate) failed_by_reason: BTreeMap<&'static str, usize>,
    /// 今ある区切りの数 (区切りを決められなかったセッションの記録した区切りを含む)。
    pub(crate) segments: usize,
    /// 使う台帳の段ごとの区切りの数。
    pub(crate) stages: BTreeMap<Stage, usize>,
    /// 使える台帳 (どの段でも) の無い区切りの数。
    pub(crate) no_ledger: usize,
    /// 台帳の 1 つも無い閉じた区切りの数 (まだ呼んでいない区切りと、1 文も送れなかった区切りを含む、04 §5.2.1 の
    /// 「全部を送れなかった区切り」)。
    pub(crate) closed_without_ledger: usize,
    /// 呼ぶ区切りの数 ([`read`] の `work` と同じ数え方: `needs_call` が真の区切りと、呼び直しの job の区切り)。
    pub(crate) to_call: usize,
    /// そのうち `needs_call` が真の区切りの数。
    pub(crate) needs_call: usize,
    /// `v` がこの版より新しい台帳と、封筒を読めない新しい形の台帳の数 (あれば区切りの呼び出しを止める、04 §5.2.1 の
    /// 「新しい版の台帳があるとき」)。
    pub(crate) newer: usize,
}

/// `failed` の台帳の理由の種類 (`unsendable`・`request_rejected`・`thinking_exhausted`・`server_error`、ほかは型が
/// 合わない `invalid`。07 §5 の「呼ぶのをやめた区切り」)。
pub(crate) fn failed_kind(l: &LedgerBody) -> &'static str {
    match l.failure_reason().as_deref() {
        Some("unsendable") => "unsendable",
        Some("request_rejected") => "request_rejected",
        Some("thinking_exhausted") => "thinking_exhausted",
        Some("server_error") => "server_error",
        _ => "invalid",
    }
}

/// 台帳と区切りを数える (`doctor`、何も書かない)。区切りの決め方と判定は [`read`] と同じ。読めなければ `None`。
pub(super) fn census(r: &ReadTxn<'_>, now_ms: i64, judge: &Judge<'_>) -> Option<Census> {
    let planned = plan(r, now_ms)?;
    let redo_ids = evorag_memory::redo_ids(&read_redo(r)?);
    let revs = revs_of(&planned);
    let env = select_env(judge, &revs);
    let mut out = Census::default();
    // 区切りの呼び出しの台帳。型として読めない台帳は、有効でない台帳として数える (04 §5.2.1 の「台帳の読み方」)。
    r.for_each(KIND_PROPOSAL, |x| {
        let e = match x {
            Read::Ok(e) => e,
            Read::Newer { .. } => {
                out.newer += 1;
                return true;
            }
            Read::Corrupt { .. } => return true,
        };
        if evorag_memory::is_newer_ledger(&e) {
            out.newer += 1;
        }
        let (variant, model_key, fallback, status, valid) = match read_ledger(&e) {
            Some(LedgerRead::Segment(l)) => {
                let valid = ledger_valid(&l, &env.turn_rev, env.versions).is_valid();
                if l.status() == LedgerStatus::Failed {
                    *out.failed_by_reason.entry(failed_kind(&l)).or_default() += 1;
                }
                (
                    l.variant.clone(),
                    l.model_key.clone(),
                    l.inputs.role_fallback,
                    l.status(),
                    valid,
                )
            }
            Some(LedgerRead::Unreadable(h)) => {
                let status = h.status();
                (h.variant, h.model_key, false, status, false)
            }
            Some(LedgerRead::OtherCall(_)) | None => return true,
        };
        *out.by_selection
            .entry((variant, model_key, fallback))
            .or_default() += 1;
        if !valid {
            out.invalid += 1;
        }
        match status {
            LedgerStatus::Partial => out.partial += 1,
            LedgerStatus::Failed => out.failed += 1,
            _ => {}
        }
        true
    })
    .ok()?;
    let judged = judge_all(&planned, judge, &env);
    out.segments = judged.len();
    for j in &judged {
        match j.stage {
            Some(stage) => *out.stages.entry(stage).or_default() += 1,
            None => out.no_ledger += 1,
        }
        if j.redo.needs_call {
            out.needs_call += 1;
        }
    }
    out.closed_without_ledger = planned
        .segments
        .iter()
        .filter(|(b, _)| b.closed)
        .filter_map(|(b, _)| b.id())
        .filter(|id| planned.ledgers.get(id).is_none_or(Vec::is_empty))
        .count();
    let redo: Vec<RedoSegment> = judged.into_iter().map(|j| j.redo).collect();
    out.to_call = plan_calls(&redo, &redo_ids).call.len();
    Some(out)
}

/// 記録を失った区切りを、その区切りの台帳から戻す (04 §2 の「台帳から戻す細目」)。戻した区切りは閉じた区切りと
/// して書く。戻せない区切りの往復は、区切り直す (台帳は消さない)。
fn restore(
    session: Id,
    turns: &[Turn],
    ledgers: &HashMap<Id, Vec<(Id, LedgerBody)>>,
    known_ids: &BTreeSet<Id>,
    known: &mut Vec<Known>,
    writes: &mut Vec<(SegmentBody, Option<Envelope>)>,
) {
    let mine: BTreeSet<Id> = turns
        .iter()
        .filter(|t| t.body.role == TurnRole::User)
        .map(|t| t.envelope.id)
        .collect();
    // 記録の無い区切りの台帳のうち、`through` の発話がこのセッションにあるもの (最初の往復の順は分からないので、
    // `through` の発話の順に戻す)。
    let mut lost: Vec<(Id, Id)> = ledgers
        .iter()
        .filter(|(seg, _)| !known_ids.contains(seg))
        .filter_map(|(seg, v)| {
            let last = v
                .iter()
                .filter_map(|(_, b)| b.inputs.through.map(|t| t.turn))
                .find(|t| mine.contains(t))?;
            Some((last, *seg))
        })
        .collect();
    lost.sort_unstable();
    let mut restored: Vec<SegmentBody> = Vec::new();
    for (_, seg) in lost {
        let stored: Vec<StoredLedger<'_>> = ledgers[&seg]
            .iter()
            .map(|(id, body)| StoredLedger { id: *id, body })
            .collect();
        let bodies: Vec<SegmentBody> = known
            .iter()
            .map(|(_, b)| b.clone())
            .chain(restored.iter().cloned())
            .collect();
        match restore_segment(seg, session, turns, &stored, &bodies) {
            Ok(body) => {
                tracing::info!(
                    pairs = body.pairs.len(),
                    "a lost segment was restored from its ledger"
                );
                restored.push(body);
            }
            Err(e) => tracing::info!(error = %e, "a lost segment is segmented again"),
        }
    }
    for body in restored {
        // 戻した区切りは、記録した区切りとして区切りの前提にする (前の記録は無いので、閉じた新しい区切りとして書く)。
        writes.push((body.clone(), None));
        known.push((None, body));
    }
}

/// 区切り 1 つの B2 の入力 (往復の本文と訂正の候補)。
fn work_of(
    id: Id,
    body: &SegmentBody,
    turns: &[Turn],
    directives: &DirectiveSet,
    forgotten: &BTreeSet<Id>,
) -> Work {
    let by_id: BTreeMap<Id, &Turn> = turns.iter().map(|t| (t.envelope.id, t)).collect();
    // 発話ごとの最新の完了した応答 (04 §2 の往復)。
    let mut replies: BTreeMap<Id, &Turn> = BTreeMap::new();
    for t in turns {
        if t.body.role == TurnRole::Assistant
            && t.body.state == evorag_memory::TurnState::Completed
            && let Some(u) = t.body.reply_to
        {
            let e = replies.entry(u).or_insert(t);
            if t.envelope.id > e.envelope.id {
                *e = t;
            }
        }
    }
    let mut answers: Vec<&Turn> = turns
        .iter()
        .filter(|t| t.body.role == TurnRole::Assistant)
        .collect();
    answers.sort_by_key(|t| t.envelope.id);
    let mut pairs = Vec::new();
    let mut candidates = Vec::new();
    for u in &body.pairs {
        let Some(t) = by_id.get(u).filter(|t| t.body.role == TurnRole::User) else {
            continue;
        };
        let Some(utterance) = owned_text(directives, t) else {
            continue;
        };
        let reply = replies.get(u).and_then(|r| owned_text(directives, r));
        // 訂正の候補 (04 §6): 忘れるの指示の `turns`・`redactions`・`hidden` の発話は候補にしない。
        if utterance.hidden.is_empty()
            && !forgotten.contains(u)
            && let Some(h) = find_holes(MODE_CHAT, &utterance.text)
        {
            // 直前の応答: 同じセッションの、候補の発話より前の最後の応答のターン (状態は問わない)。
            let previous = answers
                .iter()
                .rev()
                .find(|a| a.envelope.id < *u)
                .and_then(|a| owned_text(directives, a));
            candidates.push(OwnedCandidate {
                turn: *u,
                pattern: h.pattern,
                new: h.new,
                old: h.old,
                previous,
            });
        }
        pairs.push(OwnedPair { utterance, reply });
    }
    Work {
        id,
        body: body.clone(),
        pairs,
        candidates,
    }
}
