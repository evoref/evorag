//! 忘れる (04 §7.1〜§7.5): 当て直しと、v0.5 の根の単位の忘れるの書き込み。
//!
//! - 単位の忘れるの書き込み ([`unit_forget_ops`]): 計画 (`govern::plan_forget`) から、書き手に渡す操作の列を作る
//!   (04 §7.2 の表)。
//! - 当て直し ([`replay_forgets`]): 忘れるの指示だけから、DB の層 (ターンの本文・消す派生の記録・台帳) を当て直す
//!   (04 §7.2 の「当て直し」)。何度当てても同じ。
//! - ジャーナルの層 ([`journal_cuts`]): 書き直しの対象 (04 §7.2 の「ジャーナルの層の見つけ方」)。
//! - ターンごとの指示 ([`TurnForgets`]): 伏せ字と `[非表示]` の範囲。画面の印と想起の伏せに使う。
//!
//! 値の鍵の検査は操作のときだけ行い、当て直しでは行わない (ハッシュで確かめる、04 §7.2 の純粋な核)。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Range;

use evorag_store::forget::{
    HiddenRange, Mark, MarkKind, Redaction, TurnDirective, TurnOutcome, apply_to_turn,
    display_marks, redacted_turn_patch, turn_patch,
};
use evorag_store::{Envelope, JournalCut, KIND_QUARANTINE, Read, ReadTxn, RevSpan, WriteOp};
use evorag_types::{Id, IdGen, Timestamp};
use serde::Deserialize;

use crate::import_v04::{
    FactDirectiveBody, HiddenBody, KIND_CORRECTION, KIND_NOTE, OP_FORGET, ORIGIN_USER,
    REL_CORRECTION_OF, REL_NOTE_OF, RedactionBody, for_each_directive_body,
};
use crate::kinds::{
    ChunkBody, EmbeddingBody, JOB_FORGET_BACKUPS, JOB_PURGE_INDEXES, JobBody, KIND_CHUNK,
    KIND_EMBEDDING, KIND_JOB, KIND_TURN, REL_CHUNK_OF, REL_EMBEDDING_OF, turn_rev_checked,
};
use crate::read::MemoryError;
use crate::value_key::{ForgetKey, ValueKey};

/// この版が読むターンの `v` (03 §3.3)。これより新しい `v` のターンは、伏せ字にできない (03 §4.2 の規則 6)。
const TURN_V: u32 = 1;

/// 当て直しの環境。
pub struct ForgetEnv<'a> {
    /// 値の鍵の HMAC の鍵 (台帳の掃除に使う)。`memory.forget_key` が使えなければ `None`: 値の鍵で当てる部分
    /// (台帳の掃除の値の鍵による部分と、掃除できない台帳の値の鍵による判定) だけを飛ばし、鍵の要らない層は当てる
    /// (03 §3.1.1、04 §7.2)。
    pub key: Option<&'a ForgetKey>,
    /// 伏せ字の印 (プロンプトの言語で選ぶ、04 §7.3。[`crate::redaction_marker`])。
    pub marker: &'a str,
    /// job の ID。ストアと同じ、単調に増える ID の作り手を渡す。
    pub ids: &'a dyn IdGen,
    pub now: Timestamp,
}

impl fmt::Debug for ForgetEnv<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ForgetEnv")
            .field("marker", &self.marker)
            .field("now", &self.now)
            .finish_non_exhaustive()
    }
}

/// 読めるターン (`v` がこの版のもので、役割・本文・改訂の番号が読めるもの) の改訂の番号。
fn readable_rev(e: &Envelope) -> Option<u32> {
    /// 読めるかを確かめる項目 (値は使わない)。
    #[derive(Deserialize)]
    struct TurnFields {
        #[serde(rename = "role")]
        _role: String,
        #[serde(rename = "text")]
        _text: String,
        #[serde(rename = "reply_to", default)]
        _reply_to: Option<Id>,
    }
    if e.v > TURN_V {
        return None;
    }
    e.body_as::<TurnFields>().ok()?;
    turn_rev_checked(e)
}

/// 消す派生の記録を集める。
#[derive(Debug, Default)]
struct Purge {
    /// (種類, ID)。ID の順に 1 回だけ消す。
    records: BTreeMap<Id, &'static str>,
}

impl Purge {
    fn add(&mut self, kind: &'static str, id: Id) {
        self.records.entry(id).or_insert(kind);
    }

    /// 埋め込みも含めて、チャンクかノートを消す。
    fn with_embeddings(
        &mut self,
        tx: &ReadTxn<'_>,
        kind: &'static str,
        id: Id,
    ) -> Result<(), MemoryError> {
        self.add(kind, id);
        for (emb, _) in tx.links_to(id, REL_EMBEDDING_OF)? {
            self.add(KIND_EMBEDDING, emb);
        }
        Ok(())
    }

    fn ids(&self) -> Vec<Id> {
        self.records.keys().copied().collect()
    }

    fn ops(&self) -> Vec<WriteOp> {
        let mut ops = Vec::new();
        for (id, kind) in &self.records {
            ops.push(WriteOp::Delete {
                kind: (*kind).into(),
                id: *id,
            });
            if *kind == KIND_EMBEDDING {
                ops.push(WriteOp::DeleteBlobs(*id));
            }
            ops.push(WriteOp::DeleteLinksOf(*id));
        }
        ops
    }
}

/// ターンの隔離の記録 (本体の `id` がそのターン) の ID。
fn quarantined_of(tx: &ReadTxn<'_>, turns: &BTreeSet<Id>) -> Result<Vec<Id>, MemoryError> {
    #[derive(Deserialize)]
    struct Orig {
        id: String,
    }
    let mut out = Vec::new();
    if turns.is_empty() {
        return Ok(out);
    }
    tx.for_each(KIND_QUARANTINE, |r| {
        if let Read::Ok(e) = r
            && let Ok(o) = e.body_as::<Orig>()
            && o.id.parse::<Id>().is_ok_and(|id| turns.contains(&id))
        {
            out.push(e.id);
        }
        true
    })?;
    Ok(out)
}

fn job(
    ids: &dyn IdGen,
    now: Timestamp,
    task: &str,
    targets: Vec<Id>,
    directive: Option<Id>,
) -> Result<WriteOp, MemoryError> {
    let mut e = Envelope::new(ids.next_id(), KIND_JOB, 1, now, "");
    e.set_body(&JobBody {
        task: task.into(),
        ids: targets,
        directive,
    })?;
    Ok(WriteOp::Put(e))
}

/// v0.5 の根の単位の忘れるの書き込みの材料 (04 §7.2 の表の `evorag.redb` とジャーナル)。
pub struct UnitForgetWrite<'a> {
    pub writes: &'a crate::write::Writes<'a>,
    /// 値の鍵の HMAC の鍵 (掃除できない台帳を生のまま走査する、04 §7.2 の「掃除の補い」)。
    pub key: &'a ForgetKey,
    /// 忘れるの指示 (先に決めた ID と本体)。
    pub forget: (Id, &'a crate::directive::DirectiveBody),
    /// 足す `end` の指示 (ID と本体)。
    pub ends: &'a [(Id, crate::directive::DirectiveBody)],
    /// 伏せ字にするターン。
    pub turns: &'a [crate::govern::RedactedTurn],
    /// `[非表示]` の範囲を足すターンと、読んだときの改訂の番号 (前提)。
    pub hidden: &'a [(Id, u32)],
    /// 掃除で変わった台帳 (ID と新しい本体)。
    pub ledgers: &'a [(Id, &'a crate::ledger::LedgerBody)],
    /// 索引と退避から除くほかの ID (忘れる単位・影響する単位・掃除した台帳の区切り)。
    pub index_ids: &'a [Id],
    /// 伏せ字の印 (長い一度の入力の範囲を写し直すのに使う、04 §7.3)。
    pub marker: &'a str,
}

/// [`unit_forget_ops`] の結果。
#[derive(Debug)]
pub struct UnitForgetOps {
    /// 1 つの依頼の操作 (ジャーナルの組の行: 忘れる → `end` → 伏せ字にしたターン)。単位の書き込みと指紋は、
    /// 呼ぶ側が後ろに足す。
    pub ops: Vec<WriteOp>,
    /// 索引と退避から除く ID (消す派生の記録と `index_ids`)。
    pub index_ids: Vec<Id>,
}

/// v0.5 の根の単位の忘れるの書き込みを作る (04 §7.2)。前提 (伏せるターンの改訂の番号・掃除する台帳の本体)、
/// 忘れると `end` の指示、ターンの伏せ字、台帳の差し替え、消す派生の記録 (伏せ字にしたターンのチャンクと埋め込み・
/// ノート・訂正、掃除した台帳の区切りの鍵の埋め込み、隔離の記録: 対象のものと、種類 `proposal` のすべて)、
/// 掃除できない台帳のうち、足す忘れるの指示を含む忘れるの指示に当たるものと、封筒を読めない台帳 (区切りの鍵の
/// 埋め込みごと。04 §7.2 の「掃除できない台帳」、[`scrub_ledgers`])、索引の整理と退避の写し直しの job、compact の印、
/// ジャーナルの書き直し。
/// 掃除で変わった台帳 (`ledgers`) のうち、`v` がこの版より新しいものは書き換えられない (03 §4.2 の規則 6) ので
/// 差し替えず、掃除できない台帳として扱う。
///
/// # Errors
/// 記録を読めないとき、本体を書けないとき、掃除する台帳が読めないとき。
pub fn unit_forget_ops(
    tx: &ReadTxn<'_>,
    w: &UnitForgetWrite<'_>,
) -> Result<UnitForgetOps, MemoryError> {
    let mut ops = Vec::new();
    for t in w.turns {
        ops.push(crate::write::expect_turn(t.id, t.rev_before));
    }
    for (turn, rev) in w.hidden {
        ops.push(crate::write::expect_turn(*turn, *rev));
    }
    // 掃除できない台帳と隔離した台帳 (足す忘れるの指示も当てる)。
    let set = directive_set(tx, w.marker, Some((w.forget.0, w.forget.1.clone())))?;
    let deletes = scrub_ledgers(
        tx,
        Some(w.key),
        &set,
        &BTreeMap::new(),
        LedgerWork::DeleteOnly,
    )?;
    let mut replaced = Vec::new();
    for (id, body) in w.ledgers {
        let Some(Read::Ok(old)) = tx.get(crate::ledger::KIND_PROPOSAL, *id)? else {
            return Err(MemoryError::NotFound(*id));
        };
        if !matches!(
            crate::ledger::ledger_shape(&old),
            crate::ledger::LedgerShape::Scrubbable(_)
        ) {
            continue;
        }
        ops.push(WriteOp::ExpectBody {
            kind: crate::ledger::KIND_PROPOSAL.into(),
            id: *id,
            body: Some(old.body_digest()),
        });
        let mut e = old.clone();
        e.set_body(*body)?;
        replaced.push(e);
    }
    ops.extend(w.writes.directive_with(w.forget.0, w.forget.1)?);
    for (id, b) in w.ends {
        ops.extend(w.writes.directive_with(*id, b)?);
    }
    for t in w.turns {
        // 長い一度の入力の範囲 (観測値) も、同じ差し替えで写し直す (04 §7.3)。前提で改訂の番号を確かめるので、
        // ここで読んだ観測値は書くときと同じ。
        let fields = match (tx.get(KIND_TURN, t.id)?, t.redaction()) {
            (Some(Read::Ok(e)), Some(r)) => {
                redacted_turn_patch(&e, &t.text, t.rev_after, &[r], w.marker)?
            }
            _ => turn_patch(&t.text, t.rev_after)?,
        };
        ops.push(WriteOp::Patch {
            kind: KIND_TURN.into(),
            id: t.id,
            fields,
            updated_at: None,
        });
    }
    for e in replaced {
        ops.extend(crate::write::ledger_embedding_deletes(tx, e.id)?);
        ops.push(WriteOp::Put(e));
    }
    ops.extend(deletes.ops);
    // 消す派生の記録。
    let mut purge = Purge::default();
    for e in deletes.embeddings {
        purge.add(KIND_EMBEDDING, e);
    }
    for q in deletes.quarantined {
        purge.add(KIND_QUARANTINE, q);
    }
    let redacted: BTreeSet<Id> = w.turns.iter().map(|t| t.id).collect();
    for &turn in &redacted {
        for (c, _) in tx.links_to(turn, REL_CHUNK_OF)? {
            purge.with_embeddings(tx, KIND_CHUNK, c)?;
        }
    }
    let touched: BTreeSet<Id> = redacted
        .iter()
        .copied()
        .chain(w.hidden.iter().map(|(t, _)| *t))
        .chain(w.forget.1.turns.iter().copied())
        .collect();
    for &turn in &touched {
        for (n, _) in tx.links_to(turn, REL_NOTE_OF)? {
            purge.with_embeddings(tx, KIND_NOTE, n)?;
        }
        for (c, _) in tx.links_to(turn, REL_CORRECTION_OF)? {
            purge.add(KIND_CORRECTION, c);
        }
    }
    let quarantine_of: BTreeSet<Id> = touched
        .iter()
        .copied()
        .chain(purge.ids())
        .chain(w.index_ids.iter().copied())
        .collect();
    for q in quarantined_of(tx, &quarantine_of)? {
        purge.add(KIND_QUARANTINE, q);
    }
    // 隔離した台帳の原文は、中を読んで掃除できないので、忘れるのたびにすべて消す (04 §7.2 の「台帳の掃除」)。
    for q in quarantined_ledgers(tx)? {
        purge.add(KIND_QUARANTINE, q);
    }
    ops.extend(purge.ops());
    let mut index_ids: Vec<Id> = purge.ids();
    index_ids.extend(w.index_ids.iter().copied());
    index_ids.extend(deletes.deleted);
    index_ids.extend(deletes.segments);
    index_ids.sort_unstable();
    index_ids.dedup();
    ops.push(job(
        w.writes.ids,
        w.writes.clock.now(),
        JOB_PURGE_INDEXES,
        index_ids.clone(),
        None,
    )?);
    ops.push(forget_backups_job(
        w.writes.ids,
        w.writes.clock.now(),
        w.forget.0,
        index_ids.clone(),
    )?);
    ops.push(WriteOp::SetCompactPending);
    let journal: BTreeMap<Id, JournalCut> = w
        .turns
        .iter()
        .map(|t| (t.id, JournalCut::Below(u64::from(t.rev_after))))
        .collect();
    if !journal.is_empty() {
        ops.push(WriteOp::RewriteJournal(journal));
    }
    ops.push(WriteOp::GroupJournalLines);
    Ok(UnitForgetOps { ops, index_ids })
}

/// 隔離した台帳の原文 (種類 `quarantine` の、元の種類が `proposal` のもの) の ID。
fn quarantined_ledgers(tx: &ReadTxn<'_>) -> Result<Vec<Id>, MemoryError> {
    Ok(quarantined_ledger_origins(tx)?
        .into_iter()
        .map(|(q, _)| q)
        .collect())
}

/// 隔離した台帳の原文の ID と、元の台帳の ID (読めれば。退避の写しの中の同じ台帳を ID で除くため)。
fn quarantined_ledger_origins(tx: &ReadTxn<'_>) -> Result<Vec<(Id, Option<Id>)>, MemoryError> {
    #[derive(Deserialize)]
    struct Orig {
        kind: String,
        #[serde(default)]
        id: Option<String>,
    }
    let mut out = Vec::new();
    tx.for_each(KIND_QUARANTINE, |r| {
        if let Read::Ok(e) = r
            && let Ok(o) = e.body_as::<Orig>()
            && o.kind == crate::ledger::KIND_PROPOSAL
        {
            out.push((e.id, o.id.and_then(|s| s.parse().ok())));
        }
        true
    })?;
    Ok(out)
}

/// 忘れるの退避の写し直しの job (03 §7.3)。`directive` は忘れるの指示、`ids` は退避から除く ID。
///
/// # Errors
/// 本体を書けないとき (起きない)。
pub fn forget_backups_job(
    ids: &dyn IdGen,
    now: Timestamp,
    directive: Id,
    targets: Vec<Id>,
) -> Result<WriteOp, MemoryError> {
    job(ids, now, JOB_FORGET_BACKUPS, targets, Some(directive))
}

// ---------------------------------------------------------------------------------------------------------------
// ターンごとの忘れるの指示
// ---------------------------------------------------------------------------------------------------------------

/// v0.5 の根の忘れる・印を解くの指示 (`directive`) を、ターンごとの忘れるの判定 ([`TurnForgets`]、当て直し・書き出し
/// と `doctor` の確かめ) が読む `fact_directive` の本体の形に写す。忘れると印を解くのほかの指示は `None`。
///
/// `import-v04` は `fact_directive` の伏せ字・`[非表示]` の範囲・`turns`・`vks` などを値を変えずに `directive` へ写す
/// (03 §12.4) ので、その逆に写す。主語と属性は entity と辞書の属性 (無ければ空)。
#[must_use]
pub fn directive_as_fact_directive(
    b: &crate::directive::DirectiveBody,
) -> Option<FactDirectiveBody> {
    use crate::directive::DirectiveOp;
    let op = match b.op() {
        DirectiveOp::Forget => OP_FORGET,
        DirectiveOp::Unblock => crate::import_v04::OP_UNBLOCK,
        _ => return None,
    };
    Some(FactDirectiveBody {
        op: op.to_owned(),
        subject: b.entity.clone().unwrap_or_default(),
        attribute: b.aspect.clone().unwrap_or_default(),
        vk: None,
        norm: b.norm,
        fact: None,
        target: b.target,
        scope: None,
        marks: b.marks.clone(),
        vks: b.vks.clone(),
        turns: b.turns.clone(),
        redactions: b
            .redactions
            .iter()
            .map(|r| RedactionBody {
                turn: r.turn,
                rev_before: r.rev_before,
                rev_after: r.rev_after,
                start: r.start,
                end: r.end,
                hash: r.hash.clone(),
            })
            .collect(),
        hidden: b
            .hidden
            .iter()
            .map(|h| HiddenBody {
                turn: h.turn,
                rev: h.rev,
                start: h.start,
                end: h.end,
            })
            .collect(),
        history: b.history,
        redact: b.redact,
        origin: ORIGIN_USER.to_owned(),
    })
}

/// 1 つの忘れるの指示が 1 つのターンに持つもの。
#[derive(Debug, Clone)]
struct Step {
    directive: Id,
    redaction: Option<Redaction>,
    hidden: Vec<HiddenRange>,
}

/// ターンごとの忘れるの指示 (伏せ字と `[非表示]` の範囲、指示の ID の順)。忘れるの指示は書き換えないので、読む
/// ときに後の伏せ字で写す (04 §7.3 の「位置の写し直し」)。
#[derive(Debug, Clone, Default)]
pub struct TurnForgets {
    turns: BTreeMap<Id, Vec<Step>>,
    /// 記録した伏せ字が形として正しくないターン (合わないターンとして扱う)。
    invalid_redaction: BTreeSet<Id>,
    /// 記録した `[非表示]` の範囲が形として正しくないターン。
    invalid_hidden: BTreeSet<Id>,
}

impl TurnForgets {
    /// 読める忘れるの指示から作る。
    ///
    /// # Errors
    /// 記録を読めないとき。
    pub fn load(tx: &ReadTxn<'_>) -> Result<Self, MemoryError> {
        let mut steps = Vec::new();
        for_each_directive_body(tx, |id, b| {
            if b.op == OP_FORGET {
                steps.push((id, b.redactions, b.hidden));
            }
        })?;
        // v0.5 の根の忘れるの指示 (`directive`。操作で書いたものと、`import-v04` で写したもの、03 §12.4)。v0.4 の根には
        // `directive` が無く、v0.5 の根には `fact_directive` が無い。
        tx.for_each(crate::directive::KIND_DIRECTIVE, |r| {
            if let Read::Ok(e) = r
                && e.v == crate::directive::DIRECTIVE_V
                && let Ok(b) = e.body_as::<crate::directive::DirectiveBody>()
                && let Some(b) = directive_as_fact_directive(&b)
                && b.op == OP_FORGET
            {
                steps.push((e.id, b.redactions, b.hidden));
            }
            true
        })?;
        Ok(Self::from_steps(steps))
    }

    /// 事実への指示の本体 (ID と本体) から作る。忘れるでない指示は無視する。DB の読み取りの口
    /// ([`ReadTxn`]) を持たない呼び手 (書き出しの確かめと `doctor`) のため。
    #[must_use]
    pub fn from_directives(bodies: Vec<(Id, FactDirectiveBody)>) -> Self {
        Self::from_bodies(
            bodies
                .into_iter()
                .filter(|(_, b)| b.op == OP_FORGET)
                .collect(),
        )
    }

    fn from_bodies(bodies: Vec<(Id, FactDirectiveBody)>) -> Self {
        Self::from_steps(
            bodies
                .into_iter()
                .map(|(id, b)| (id, b.redactions, b.hidden))
                .collect(),
        )
    }

    /// 忘れるの指示ごとの (ID、伏せ字、`[非表示]` の範囲) から作る (指示の ID の順に当てる)。
    fn from_steps(mut steps: Vec<(Id, Vec<RedactionBody>, Vec<HiddenBody>)>) -> Self {
        steps.sort_by_key(|(id, _, _)| *id);
        let mut out = Self::default();
        for (directive, redactions, hidden_spans) in steps {
            let mut per_turn: BTreeMap<Id, (Vec<&RedactionBody>, Vec<&HiddenBody>)> =
                BTreeMap::new();
            for r in &redactions {
                per_turn.entry(r.turn).or_default().0.push(r);
            }
            for h in &hidden_spans {
                per_turn.entry(h.turn).or_default().1.push(h);
            }
            for (turn, (rs, hs)) in per_turn {
                let redaction = match rs.first() {
                    None => None,
                    Some(first) => {
                        let same = rs.iter().all(|r| {
                            (r.rev_before, r.rev_after, &r.hash)
                                == (first.rev_before, first.rev_after, &first.hash)
                        });
                        match Redaction::from_stored(
                            first.rev_before,
                            first.rev_after,
                            rs.iter().map(|r| (u64::from(r.start), u64::from(r.end))),
                            &first.hash,
                        ) {
                            Ok(r) if same => Some(r),
                            _ => {
                                out.invalid_redaction.insert(turn);
                                None
                            }
                        }
                    }
                };
                let mut hidden = Vec::new();
                for h in hs {
                    match HiddenRange::from_stored(h.rev, u64::from(h.start), u64::from(h.end)) {
                        Some(x) => hidden.push(x),
                        None => {
                            out.invalid_hidden.insert(turn);
                        }
                    }
                }
                out.turns.entry(turn).or_default().push(Step {
                    directive,
                    redaction,
                    hidden,
                });
            }
        }
        out
    }

    /// `[非表示]` の範囲だけから作る (試験と、指示の ID の順が要らない呼び手のため)。範囲はそのまま (写さずに)
    /// 使う。
    #[must_use]
    pub fn from_hidden(list: Vec<HiddenBody>) -> Self {
        let mut out = Self::default();
        for h in list {
            match HiddenRange::from_stored(h.rev, u64::from(h.start), u64::from(h.end)) {
                Some(x) => out.turns.entry(h.turn).or_default().push(Step {
                    directive: Id::from_bytes([0; 16]),
                    redaction: None,
                    hidden: vec![x],
                }),
                None => {
                    out.invalid_hidden.insert(h.turn);
                }
            }
        }
        out
    }

    /// 指示が 1 つも無い。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.turns.is_empty()
    }

    /// 忘れるの指示が掛かるターン (ID の順)。
    pub fn turns(&self) -> impl Iterator<Item = Id> + '_ {
        self.turns.keys().copied()
    }

    /// ターン `turn` に伏せ字の指示があるか (形の正しくないものを含む)。
    #[must_use]
    pub fn has_redactions(&self, turn: Id) -> bool {
        self.invalid_redaction.contains(&turn)
            || self
                .turns
                .get(&turn)
                .is_some_and(|steps| steps.iter().any(|s| s.redaction.is_some()))
    }

    /// ターン `turn` の伏せ字 (指示の ID の順)。記録が形として正しくなければ `None`。
    #[must_use]
    pub fn redactions(&self, turn: Id) -> Option<Vec<Redaction>> {
        if self.invalid_redaction.contains(&turn) {
            return None;
        }
        Some(
            self.turns
                .get(&turn)
                .map(|steps| steps.iter().filter_map(|s| s.redaction.clone()).collect())
                .unwrap_or_default(),
        )
    }

    /// ターン `turn` (今の本文 `text`、改訂の番号 `rev`) の印の範囲 (04 §7.3 の「画面への印の範囲」)。指示の無い
    /// ターンは空。指示の伏せ字と今の本文が合わない (当て直しが済んでいない・指示が欠けている・記録が壊れている)
    /// ときは `None` (呼び手は、そのターンを「合わないターン」として扱う、04 §7.2)。
    #[must_use]
    pub fn marks(&self, turn: Id, text: &str, rev: u32, marker: &str) -> Option<Vec<Mark>> {
        if self.invalid_redaction.contains(&turn) || self.invalid_hidden.contains(&turn) {
            return None;
        }
        let Some(steps) = self.turns.get(&turn) else {
            return Some(Vec::new());
        };
        let dirs: Vec<TurnDirective<'_>> = steps
            .iter()
            .map(|s| TurnDirective {
                redaction: s.redaction.as_ref(),
                hidden: &s.hidden,
            })
            .collect();
        display_marks(text, rev, &dirs, marker)
    }

    /// ターンの `[非表示]` の範囲 (今の本文の位置)。印の範囲を求められない (合わないターン) ときは `None`: 呼び手は
    /// そのターンを除く (想起・候補の帯・裏の LLM の呼び出し・書き出し、04 §7.2)。
    #[must_use]
    pub fn hidden_ranges(
        &self,
        turn: Id,
        text: &str,
        rev: u32,
        marker: &str,
    ) -> Option<Vec<Range<usize>>> {
        self.marks(turn, text, rev, marker).map(|marks| {
            marks
                .into_iter()
                .filter(|m| m.kind == MarkKind::Hidden)
                .map(|m| m.range)
                .collect()
        })
    }

    /// ターン `turn` に掛かる指示の ID (指示の ID の順)。
    fn directives_of(&self, turn: Id) -> Vec<Id> {
        self.turns
            .get(&turn)
            .map(|steps| steps.iter().map(|s| s.directive).collect())
            .unwrap_or_default()
    }
}

/// 忘れると印を解くの指示の本体 (ID と、`fact_directive` の本体の形)。v0.4 の根の `fact_directive` と、v0.5 の根の
/// `directive` ([`directive_as_fact_directive`] で写したもの) の両方を読む (v0.4 の根には `directive` が無く、v0.5 の
/// 根には `fact_directive` が無い)。ジャーナルの層の書き直し・起動のときの当て直し・退避の写し直しの job が、v0.5 の
/// 根の忘れるにも当たるようにする (04 §7.2、03 §6・§7.3。M5.4)。
///
/// # Errors
/// 記録を読めないとき。
pub fn for_each_forget_body(
    tx: &ReadTxn<'_>,
    mut f: impl FnMut(Id, FactDirectiveBody),
) -> Result<(), MemoryError> {
    for_each_directive_body(tx, &mut f)?;
    tx.for_each(crate::directive::KIND_DIRECTIVE, |r| {
        if let Read::Ok(e) = r
            && e.v == crate::directive::DIRECTIVE_V
            && let Ok(b) = e.body_as::<crate::directive::DirectiveBody>()
            && let Some(b) = directive_as_fact_directive(&b)
        {
            f(e.id, b);
        }
        true
    })?;
    Ok(())
}

/// 最も新しい忘れるの指示の ID (読める指示のうち)。ノートの `forgets_seen` に、鍵を作る入力を読んだのと同じ
/// 読み取りで書く。
///
/// # Errors
/// 記録を読めないとき。
pub fn latest_forget(tx: &ReadTxn<'_>) -> Result<Option<Id>, MemoryError> {
    let mut last = None;
    for_each_forget_body(tx, |id, b| {
        if b.op == OP_FORGET {
            last = last.max(Some(id));
        }
    })?;
    Ok(last)
}

// ---------------------------------------------------------------------------------------------------------------
// 当て直し
// ---------------------------------------------------------------------------------------------------------------

/// 忘れるの当て直しの結果 ([`replay_forgets`])。
#[derive(Debug, Clone, Default)]
pub struct Replay {
    /// 書き込みの操作。DB を変えるときは、`purge_indexes`・`forget_backups` の job と `compact.pending` を同じ
    /// 依頼に入れてある。伏せ字にするターンの `Patch` は、書き手がジャーナルに伏せ字の後の `put` の行を書いてから
    /// コミットする (04 §7.2 の「伏せ字の行を先に書く」)。
    pub ops: Vec<WriteOp>,
    /// 当て直しで伏せ字にしたターン。
    pub patched: Vec<Id>,
    /// 合わないターン (本文が記録と合わない・先の指示が無い・読めない)。本文は変えない。呼び手は、ジャーナルに
    /// 伏せ字の後の番号でハッシュが合う `put` の行があればそれを当て、無ければ想起・候補の帯・裏の LLM の
    /// 呼び出し・書き出しから除いて、状態の行と `doctor` に示す (04 §7.2 の DB の層)。
    pub mismatched: Vec<Id>,
    /// 消した派生の記録 (掃除できずに消した台帳を含む)。
    pub deleted: Vec<Id>,
    /// 掃除した台帳 (v0.5 の根)。
    pub ledgers: Vec<Id>,
    /// 掃除した台帳の区切り (区切りの鍵の項目を索引から除く。`purge_indexes` の job にも入れてある)。
    pub segment_keys: Vec<Id>,
    /// DB の記録を変えたもの (job を書いた忘れるの指示)。
    pub directives: Vec<Id>,
}

impl Replay {
    /// DB を変える操作があるか。
    #[must_use]
    pub fn changed(&self) -> bool {
        !self.ops.is_empty()
    }
}

/// 忘れるの指示だけから DB の層を当て直す (04 §7.2 の「当て直し」・`apply_forget` の DB の層)。何度当てても同じ。
///
/// 1. ターンの本文: そのターンのすべての忘れるの指示を、指示の ID の順に純粋な核で当てる。
/// 2. 消す派生の記録: 伏せ字にしたターンを出典とし、出典の改訂の番号が今と合わないチャンクと埋め込み、伏せ字に
///    したターンの隔離の記録。
/// 3. 台帳 (v0.5 の根): すべての区切りの呼び出しの台帳を掃除し (04 §7.2 の「台帳の掃除」)、変えた台帳の区切りの鍵の
///    うち除いた鍵の埋め込みを消し、区切りの鍵を索引の掃除の job に入れ、導出の指紋を消す (全件を導き直させる)。
///    掃除できない台帳 (新しい版・`segment` 以外の呼び出し・型として読めない台帳) は、生のまま走査して忘れた値に
///    当たれば、区切りの鍵の埋め込みごと消す (04 §7.2 の「掃除の補い」)。
///
/// 2・3 はターンの本文の結果に関わらず当てる (ジャーナルの書き直しの済み具合では飛ばさない)。DB を変えるときは、
/// 同じ操作の列に job と `compact.pending` を足す。呼ぶ側は、事実を書く経路のロックを `tx` を開く前から書き終える
/// まで持つ。
///
/// # Errors
/// 記録を読めない・本体を書けないとき。
pub fn replay_forgets(tx: &ReadTxn<'_>, env: &ForgetEnv<'_>) -> Result<Replay, MemoryError> {
    let mut bodies: Vec<(Id, FactDirectiveBody)> = Vec::new();
    for_each_forget_body(tx, |id, b| {
        if b.op == OP_FORGET {
            bodies.push((id, b));
        }
    })?;
    bodies.sort_by_key(|(id, _)| *id);
    let forgets = TurnForgets::from_bodies(bodies.clone());
    let mut out = Replay::default();
    let mut touched: BTreeSet<Id> = BTreeSet::new();
    let mut ops = Vec::new();

    // 1. ターンの本文。今の改訂の番号 (当てた後) を覚える。
    let mut now_rev: BTreeMap<Id, u32> = BTreeMap::new();
    // 当て直しで伏せ字にしたターンの、伏せ字の後の改訂の番号と本文 (台帳の掃除に渡す)。
    let mut patched_texts: BTreeMap<Id, (u32, String)> = BTreeMap::new();
    for turn in forgets.turns() {
        // 合わないターンにするのは、伏せ字の指示のあるターンだけ (`[非表示]` だけのターンは本文を変えない)。
        let redacted = forgets.has_redactions(turn);
        let e = match tx.get(KIND_TURN, turn)? {
            None => continue,
            Some(Read::Ok(e)) => e,
            Some(_) => {
                if redacted {
                    out.mismatched.push(turn);
                }
                continue;
            }
        };
        let Some(rev_now) = readable_rev(&e) else {
            if redacted {
                out.mismatched.push(turn);
            }
            continue;
        };
        if !redacted {
            now_rev.insert(turn, rev_now);
            continue;
        }
        let Some(steps) = forgets.redactions(turn) else {
            out.mismatched.push(turn);
            now_rev.insert(turn, rev_now);
            continue;
        };
        match apply_to_turn(&e, &steps, env.marker) {
            TurnOutcome::Unchanged => {
                now_rev.insert(turn, rev_now);
            }
            TurnOutcome::Changed { text, rev } => {
                ops.push(crate::write::expect_turn(turn, rev_now));
                ops.push(WriteOp::Patch {
                    kind: KIND_TURN.into(),
                    id: turn,
                    fields: redacted_turn_patch(&e, &text, rev, &steps, env.marker)?,
                    updated_at: None,
                });
                out.patched.push(turn);
                touched.extend(forgets.directives_of(turn));
                now_rev.insert(turn, rev);
                patched_texts.insert(turn, (rev, text));
            }
            TurnOutcome::NeedsEarlier | TurnOutcome::Mismatch => {
                out.mismatched.push(turn);
                now_rev.insert(turn, rev_now);
            }
        }
    }

    // 2. 消す派生の記録。ターンの改訂の番号は当て直しの後のもので読む。
    let mut purge = Purge::default();
    let redacted_turns: BTreeSet<Id> = bodies
        .iter()
        .flat_map(|(_, b)| b.redactions.iter().map(|r| r.turn))
        .collect();
    for &turn in &redacted_turns {
        let Some(&rev) = now_rev.get(&turn) else {
            continue;
        };
        let ds = forgets.directives_of(turn);
        let n = purge.records.len();
        for (c, _) in tx.links_to(turn, REL_CHUNK_OF)? {
            // 読めない (新しい `v` の) チャンクは本体を解釈せずに残す。
            let Some(Read::Ok(e)) = tx.get(KIND_CHUNK, c)? else {
                continue;
            };
            let Ok(b) = e.body_as::<ChunkBody>() else {
                continue;
            };
            if b.src_rev() != rev {
                purge.with_embeddings(tx, KIND_CHUNK, c)?;
                continue;
            }
            for (emb, _) in tx.links_to(c, REL_EMBEDDING_OF)? {
                if let Some(Read::Ok(x)) = tx.get(KIND_EMBEDDING, emb)?
                    && let Ok(eb) = x.body_as::<EmbeddingBody>()
                    && eb.src_rev.is_some_and(|r| r != rev)
                {
                    purge.add(KIND_EMBEDDING, emb);
                }
            }
        }
        attribute_to(&purge, n, &ds, &mut touched);
    }
    // 隔離の記録: 伏せ字の指示のあるターン・消す派生の記録のもの。
    let quarantine_of: BTreeSet<Id> = redacted_turns.iter().copied().chain(purge.ids()).collect();
    for q in quarantined_of(tx, &quarantine_of)? {
        purge.add(KIND_QUARANTINE, q);
    }
    // 3. 台帳 (v0.5 の根、「当て直しの一覧」の 2・4): すべての区切りの呼び出しの台帳を、読める忘れるの指示で
    //    掃除する。掃除で除いた区切りの鍵の埋め込みを消し、区切りの鍵を索引から除き、導出の指紋を消す (全件を
    //    導き直させる。台帳を同じ ID で書き換えても、記録した導出の成分は変わらないため)。
    //    掃除できない台帳は、当たれば消す。隔離した台帳は、消す判定に使う忘れるの指示があればすべて消す
    //    (04 §7.2 の「掃除できない台帳」)。
    if tx.is_v05_root() {
        let set = directive_set(tx, env.marker, None)?;
        let scrubbed = scrub_ledgers(
            tx,
            env.key,
            &set,
            &patched_texts,
            LedgerWork::ScrubAndDelete,
        )?;
        if !scrubbed.is_empty() {
            ops.extend(scrubbed.ops);
            for e in scrubbed.embeddings {
                purge.add(KIND_EMBEDDING, e);
            }
            for q in scrubbed.quarantined {
                purge.add(KIND_QUARANTINE, q);
            }
            out.ledgers = scrubbed.ledgers;
            out.segment_keys = scrubbed.segments;
            out.deleted = scrubbed.deleted;
            // どの指示が台帳を変えたかは掃除の結果から分からないので、読める忘れるの指示のすべての退避を写し直す。
            touched.extend(bodies.iter().map(|(id, _)| *id));
            ops.push(WriteOp::SetDeriveFingerprint(None));
        }
    }

    out.deleted.extend(purge.ids());
    out.deleted.sort_unstable();
    out.deleted.dedup();
    ops.extend(purge.ops());

    if !ops.is_empty() {
        let mut ids: Vec<Id> = out.deleted.clone();
        ids.extend(out.segment_keys.iter().copied());
        ids.sort_unstable();
        ids.dedup();
        ops.push(job(env.ids, env.now, JOB_PURGE_INDEXES, ids.clone(), None)?);
        // 変えたものを特定できないときも、退避は写し直す。
        if touched.is_empty() {
            touched.extend(bodies.iter().map(|(id, _)| *id));
        }
        for d in &touched {
            ops.push(forget_backups_job(env.ids, env.now, *d, ids.clone())?);
        }
        // 読める忘れるの指示が無い (この版より新しい `v` の指示だけで台帳を消した) ときも、消した ID を退避から除く
        // (指示を持たない job。写し直しは生きている DB のすべての指示で判定する、03 §7.3)。
        if touched.is_empty() {
            ops.push(job(
                env.ids,
                env.now,
                JOB_FORGET_BACKUPS,
                ids.clone(),
                None,
            )?);
        }
        ops.push(WriteOp::SetCompactPending);
        out.directives = touched.into_iter().collect();
    }
    out.mismatched.sort_unstable();
    out.mismatched.dedup();
    out.ops = ops;
    Ok(out)
}

/// `before` 件より後に消す記録が増えていれば、その指示 `ds` を DB を変えたものとして覚える。
fn attribute_to(purge: &Purge, before: usize, ds: &[Id], touched: &mut BTreeSet<Id>) {
    if purge.records.len() > before {
        touched.extend(ds.iter().copied());
    }
}

/// 読める忘れるなどの指示 (`directive`) の集まり。`extra` (まだ書いていない忘れるの指示) を足す。読めない指示は
/// 当てない。
fn directive_set(
    tx: &ReadTxn<'_>,
    marker: &str,
    extra: Option<(Id, crate::directive::DirectiveBody)>,
) -> Result<crate::apply::DirectiveSet, MemoryError> {
    use crate::directive::{DirectiveBody, KIND_DIRECTIVE};
    let mut bodies: Vec<(Id, DirectiveBody)> = Vec::new();
    tx.for_each(KIND_DIRECTIVE, |r| {
        if let Read::Ok(e) = r
            && let Ok(b) = e.body_as::<DirectiveBody>()
        {
            bodies.push((e.id, b));
        }
        true
    })?;
    bodies.extend(extra);
    Ok(crate::apply::DirectiveSet::new(
        bodies,
        marker,
        str::to_owned,
    ))
}

/// 台帳の層 ([`scrub_ledgers`]) で何をするか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LedgerWork {
    /// 掃除できる台帳を掃除して書き戻し、掃除できない台帳のうち当たるものを消す (当て直し)。
    ScrubAndDelete,
    /// 掃除できない台帳のうち当たるものを消すだけ (忘れるの実行。掃除できる台帳は計画が掃除する)。
    DeleteOnly,
}

/// 台帳の層の結果 ([`scrub_ledgers`])。
#[derive(Debug, Default)]
struct ScrubbedLedgers {
    /// 前提 (読んだときの本体) と、掃除した台帳の書き込みと、掃除できない台帳を消す操作。
    ops: Vec<WriteOp>,
    /// 掃除した台帳。
    ledgers: Vec<Id>,
    /// 掃除できずに消した台帳 (04 §7.2 の「掃除できない台帳」) と、消す隔離した台帳の元の台帳の ID (索引と退避から
    /// 除く)。
    deleted: Vec<Id>,
    /// 掃除した台帳と消した台帳の区切り。
    segments: Vec<Id>,
    /// 掃除で除いた区切りの鍵と、消した台帳の区切りの鍵の埋め込み (呼び手が [`Purge`] で消す)。
    embeddings: Vec<Id>,
    /// 消す隔離した台帳 (元の種類が `proposal` の `quarantine` の記録。呼び手が [`Purge`] で消す)。
    quarantined: Vec<Id>,
}

impl ScrubbedLedgers {
    fn is_empty(&self) -> bool {
        self.ops.is_empty() && self.embeddings.is_empty() && self.quarantined.is_empty()
    }
}

/// v0.5 の根の台帳の層 (04 §7.2 の「台帳の掃除」と「掃除できない台帳」、「当て直しの一覧」の 2)。台帳を 1 回だけ
/// 走査し、形 ([`crate::ledger::ledger_shape`]) で分ける。
///
/// - 掃除できる台帳 ([`LedgerWork::ScrubAndDelete`] のときだけ): 読める忘れるの指示で掃除し (何度当てても同じ)、
///   変わったものを書き戻す。掃除で除いた区切りの鍵の埋め込みを消す。
/// - `v` がこの版より新しいが型として読める台帳: 試しに掃除し ([`crate::apply::judge_newer_ledger`])、除く要素が
///   あれば消す (書き戻さない)。
/// - `call` が `segment` 以外の台帳と型として読めない台帳: 生のまま走査し ([`crate::apply::scan_raw_ledger`])、
///   当たれば消す。
/// - 封筒を読めない台帳 (新しい形・壊れた記録): 走査できないので消す (安全の側。削除は本体を解釈せずにできる、
///   03 §4.2 の規則 6)。隔離した台帳 (`quarantine` の元の種類が `proposal`) もすべて消す。
///
/// 消すかを決めるのは、`vks` を持ち印を解いていない忘れるの指示があるときだけ ([`crate::apply::deletes_unscrubbable`])。
/// 値の鍵で当てる判定 (新しい版の台帳と生の走査) は、忘れるの鍵が使えない (`key` が `None`) ときは飛ばす (鍵の
/// 要らない、封筒を読めない台帳と隔離した台帳は消す)。掃除に渡す本文は、今の DB の本文と、当て直しで伏せ字にした
/// ターンの伏せ字の後の本文 (`patched`)。読めないターンと無いターンは「本文が無い」として渡す。
fn scrub_ledgers(
    tx: &ReadTxn<'_>,
    key: Option<&ForgetKey>,
    set: &crate::apply::DirectiveSet,
    patched: &BTreeMap<Id, (u32, String)>,
    work: LedgerWork,
) -> Result<ScrubbedLedgers, MemoryError> {
    use crate::apply::{
        RawLedger, ScrubContext, ScrubError, TurnTexts, deletes_unscrubbable, judge_newer_ledger,
        scan_raw_ledger, scrub_ledger,
    };
    use crate::ledger::{KIND_PROPOSAL, LedgerBody, LedgerShape, ledger_shape};

    let mut out = ScrubbedLedgers::default();
    if set.forgets().is_empty() {
        return Ok(out);
    }
    let deleting = deletes_unscrubbable(set);
    let mut scrubbable: Vec<(Envelope, LedgerBody)> = Vec::new();
    let mut newer: Vec<(Envelope, LedgerBody)> = Vec::new();
    // 消す台帳 (封筒を読めない台帳は封筒が無い)。
    let mut gone: Vec<(Id, Option<Envelope>)> = Vec::new();
    tx.for_each(KIND_PROPOSAL, |r| {
        match r {
            Read::Ok(e) => match ledger_shape(&e) {
                LedgerShape::Scrubbable(body) => {
                    if work == LedgerWork::ScrubAndDelete {
                        scrubbable.push((e, *body));
                    }
                }
                LedgerShape::Newer(body) => {
                    if deleting && key.is_some() {
                        newer.push((e, *body));
                    }
                }
                LedgerShape::Raw => {
                    if let Some(k) = key
                        && scan_raw_ledger(k, set, &e) == RawLedger::Delete
                    {
                        gone.push((e.id, Some(e)));
                    }
                }
            },
            Read::Newer { id, .. } | Read::Corrupt { id, .. } => {
                if deleting {
                    gone.push((id, None));
                }
            }
        }
        true
    })?;
    // 台帳の出典のターンの今の本文 (改訂の番号と本文)。`None` は読めない・無いターン。
    let mut texts: BTreeMap<Id, Option<(u32, String)>> = BTreeMap::new();
    for (_, body) in scrubbable.iter().chain(&newer) {
        let turns = body
            .sources()
            .into_iter()
            .map(|s| s.turn)
            .chain(body.inputs.corr.iter().map(|c| c.turn));
        for t in turns {
            if texts.contains_key(&t) {
                continue;
            }
            let now = match tx.get(KIND_TURN, t)? {
                Some(Read::Ok(e)) => turn_rev_checked(&e).and_then(|rev| {
                    e.body_as::<crate::kinds::TurnBody>()
                        .ok()
                        .map(|b| (rev, b.text))
                }),
                _ => None,
            };
            texts.insert(t, now);
        }
    }
    let mut all = TurnTexts::new();
    for (t, now) in &texts {
        match now {
            Some((rev, text)) => {
                all.insert(*t, *rev, text);
            }
            None => {
                all.unreadable(*t);
            }
        }
    }
    for (t, (rev, text)) in patched {
        if texts.contains_key(t) {
            all.insert(*t, *rev, text);
        }
    }
    // 忘れるの鍵が使えなければ、どの値の鍵にも当たらない置き換えの鍵で掃除する (鍵の要らない伏せ字の層だけが効く)。
    let zero = ForgetKey::from_bytes([0; 32]);
    let scrub_key = key.unwrap_or(&zero);
    let scrub_error = |err: ScrubError| match err {
        ScrubError::Body(b) => MemoryError::Body(b),
        ScrubError::TurnNotGiven(t) => MemoryError::NotFound(t),
    };
    for (e, body) in newer {
        let cx = ScrubContext {
            key: scrub_key,
            directives: set,
            first_turn: body.segment,
            texts: &all,
        };
        if judge_newer_ledger(&e, &body, &cx).map_err(scrub_error)? == RawLedger::Delete {
            gone.push((e.id, Some(e)));
        }
    }
    for (e, mut body) in scrubbable {
        let cx = ScrubContext {
            key: scrub_key,
            directives: set,
            first_turn: body.segment,
            texts: &all,
        };
        let scrubbed = scrub_ledger(&mut body, &cx).map_err(scrub_error)?;
        if !scrubbed.changed() {
            continue;
        }
        out.ops.push(WriteOp::ExpectBody {
            kind: KIND_PROPOSAL.into(),
            id: e.id,
            body: Some(e.body_digest()),
        });
        let mut next = e.clone();
        next.set_body(&body)?;
        out.ops.push(WriteOp::Put(next));
        // 消すのは、掃除で除いた鍵の埋め込み (と、どの鍵のものか分からない埋め込み) だけ。残った鍵の埋め込みは使い
        // 続ける (04 §7.2 の「当て直しの一覧」の 4。残りの差は区切りの鍵の同期が除く)。
        let removed: BTreeSet<ValueKey> = scrubbed.removed_keys.iter().copied().collect();
        for (emb, b) in crate::read::embeddings_of(tx, e.id)? {
            let stale = match b {
                Some(b) if b.unit == crate::kinds::UNIT_SEGMENT_KEY => {
                    b.vk.as_deref()
                        .and_then(ValueKey::from_hex)
                        .is_none_or(|v| removed.contains(&v))
                }
                Some(_) => false,
                None => true,
            };
            if stale {
                out.embeddings.push(emb);
            }
        }
        out.ledgers.push(e.id);
        out.segments.extend(body.segment);
    }
    delete_ledgers(tx, &gone, &mut out)?;
    if deleting {
        for (q, orig) in quarantined_ledger_origins(tx)? {
            out.quarantined.push(q);
            // 元の台帳の ID も、退避から除く ID に入れる (退避の写しには、隔離する前の壊れた記録が残りうる)。
            out.deleted.extend(orig);
        }
    }
    out.segments.sort_unstable();
    out.segments.dedup();
    Ok(out)
}

/// 台帳 `gone` を、関係・副索引 (宣言したすべての副索引) と、その台帳を指す区切りの鍵の埋め込みごと消す操作を
/// `out` に足す。区切りは区切りへの関係から求める (本体を読まない)。封筒を読めた台帳は、読んだときの本体を前提に
/// する。
fn delete_ledgers(
    tx: &ReadTxn<'_>,
    gone: &[(Id, Option<Envelope>)],
    out: &mut ScrubbedLedgers,
) -> Result<(), MemoryError> {
    use crate::ledger::{KIND_PROPOSAL, LEDGER_LOOKUPS, REL_LEDGER_SEGMENT};
    use evorag_store::LookupRange;

    if gone.is_empty() {
        return Ok(());
    }
    let ids: BTreeSet<Id> = gone.iter().map(|(id, _)| *id).collect();
    for field in LEDGER_LOOKUPS {
        let all = LookupRange::Between {
            from: None,
            to: None,
        };
        for entry in tx.lookup(KIND_PROPOSAL, field, &all, false, None)? {
            if ids.contains(&entry.id) {
                out.ops.push(WriteOp::DeleteLookup {
                    kind: KIND_PROPOSAL.into(),
                    field: (*field).into(),
                    value: entry.value,
                    id: entry.id,
                });
            }
        }
    }
    for (id, e) in gone {
        if let Some(e) = e {
            out.ops.push(WriteOp::ExpectBody {
                kind: KIND_PROPOSAL.into(),
                id: *id,
                body: Some(e.body_digest()),
            });
        }
        out.segments.extend(
            tx.links_from(*id, REL_LEDGER_SEGMENT)?
                .into_iter()
                .map(|(seg, _)| seg),
        );
        out.embeddings.extend(
            crate::read::embeddings_of(tx, *id)?
                .into_iter()
                .map(|(emb, _)| emb),
        );
        out.ops.push(WriteOp::Delete {
            kind: KIND_PROPOSAL.into(),
            id: *id,
        });
        out.ops.push(WriteOp::DeleteLinksOf(*id));
        out.deleted.push(*id);
    }
    Ok(())
}

/// 隔離した台帳 (元の種類が `proposal` の `quarantine` の記録) をすべて消す操作 (04 §7.2 の「掃除できない台帳」。
/// 中を読めないため)。書き手は、読んだ壊れた台帳を依頼の前に隔離するので、忘れると当て直しの依頼が消そうとした
/// 壊れた台帳は、隔離の記録になって残る。呼び手は、その依頼のコミットの後にこれを書く。消す判定に使う忘れるの
/// 指示 (`vks` を持ち、印を解いていないもの) が無いか、消す記録が無ければ空。`marker` は伏せ字の印。
///
/// # Errors
/// 記録を読めないとき。
pub fn quarantined_ledger_deletes(
    tx: &ReadTxn<'_>,
    marker: &str,
) -> Result<Vec<WriteOp>, MemoryError> {
    if !crate::apply::deletes_unscrubbable(&directive_set(tx, marker, None)?) {
        return Ok(Vec::new());
    }
    let mut purge = Purge::default();
    for q in quarantined_ledgers(tx)? {
        purge.add(KIND_QUARANTINE, q);
    }
    let mut ops = purge.ops();
    if !ops.is_empty() {
        ops.push(WriteOp::SetCompactPending);
    }
    Ok(ops)
}

/// ジャーナルの層の書き直しの対象 (04 §7.2 の「ジャーナルの層の見つけ方」、03 §6)。忘れるの指示の伏せ字の
/// ターンのうち、ジャーナルに集めた `put` の行の改訂の番号の範囲 (`rev_span`、[`evorag_store::Store::journal_rev_span`])
/// が `min < 伏せ字の後の番号 <= max` のものを、その最も大きい伏せ字の後の番号より小さい行を除く書き直しにする
/// (伏せ字の後の行が無ければ、何も除かない)。DB の層は、この結果に関わらず毎回当て直す。
///
/// # Errors
/// 記録を読めないとき。
pub fn journal_cuts(
    tx: &ReadTxn<'_>,
    rev_span: &dyn Fn(Id) -> Option<RevSpan>,
) -> Result<BTreeMap<Id, JournalCut>, MemoryError> {
    let mut best: BTreeMap<Id, u64> = BTreeMap::new();
    for_each_forget_body(tx, |_, b| {
        if b.op != OP_FORGET {
            return;
        }
        for r in &b.redactions {
            let after = u64::from(r.rev_after);
            if let Some(span) = rev_span(r.turn)
                && span.min < after
                && after <= span.max
            {
                let e = best.entry(r.turn).or_insert(after);
                *e = (*e).max(after);
            }
        }
    })?;
    Ok(best
        .into_iter()
        .map(|(id, after)| (id, JournalCut::Below(after)))
        .collect())
}

/// すべての忘れるの指示の `forget_backups` の job を作り直す操作 (03 §4.2 の規則 12。restore の後と、
/// `last_writer` が 0.3.0 より前のデータ根を開いたとき)。`compact.pending` も書く。指示が無ければ空。
///
/// # Errors
/// 記録を読めない・本体を書けないとき。
pub fn forget_backups_for_all(
    tx: &ReadTxn<'_>,
    ids: &dyn IdGen,
    now: Timestamp,
) -> Result<Vec<WriteOp>, MemoryError> {
    let mut directives = Vec::new();
    for_each_forget_body(tx, |id, b| {
        if b.op == OP_FORGET {
            directives.push(id);
        }
    })?;
    directives.sort_unstable();
    let mut ops = Vec::new();
    for d in directives {
        ops.push(forget_backups_job(ids, now, d, Vec::new())?);
    }
    if !ops.is_empty() {
        ops.push(WriteOp::SetCompactPending);
    }
    Ok(ops)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mask::{Masker, TurnText};
    use crate::value_key::NORM_V1;

    const M: &str = "[伏せ字]";

    /// `[非表示]` の範囲は、その指示より後の伏せ字で今の本文の位置に写して伏せる。
    /// verifies: 04 §7.3 の「位置の写し直し」(`[非表示]` の範囲)、§7.5 の「想起での private」
    #[test]
    fn hidden_ranges_follow_later_redactions() {
        let turn = Id::from_bytes([5; 16]);
        let text = "aa XX bb";
        let bb = text.find("bb").expect("bb");
        let (r, t1) = Redaction::plan(text, 0, std::iter::once(3..5), M).expect("plan");
        let body = |op_hidden: Vec<HiddenBody>, reds: Vec<RedactionBody>| FactDirectiveBody {
            op: OP_FORGET.into(),
            subject: "self".into(),
            attribute: "hobby".into(),
            vk: None,
            norm: Some(NORM_V1),
            fact: None,
            target: None,
            scope: None,
            marks: Vec::new(),
            vks: Vec::new(),
            turns: Vec::new(),
            redactions: reds,
            hidden: op_hidden,
            history: false,
            redact: false,
            origin: ORIGIN_USER.into(),
        };
        let forgets = TurnForgets::from_bodies(vec![
            (
                Id::from_bytes([1; 16]),
                body(
                    vec![HiddenBody {
                        turn,
                        rev: 0,
                        start: u32::try_from(bb).expect("short"),
                        end: u32::try_from(bb + 2).expect("short"),
                    }],
                    Vec::new(),
                ),
            ),
            (
                Id::from_bytes([2; 16]),
                body(
                    Vec::new(),
                    vec![RedactionBody {
                        turn,
                        rev_before: 0,
                        rev_after: 1,
                        start: 3,
                        end: 5,
                        hash: r.hash().to_string(),
                    }],
                ),
            ),
        ]);
        let m = Masker::new(forgets.clone(), M);
        let masked = m.mask(
            &[TurnText {
                id: turn,
                rev: 1,
                text: &t1,
            }],
            "[非表示]",
        );
        assert_eq!(masked, [format!("aa {M} [非表示]")]);
        assert_eq!(
            m.mask_hidden(
                &[TurnText {
                    id: turn,
                    rev: 1,
                    text: &t1
                }],
                "[非表示]"
            ),
            masked
        );
        let marks = forgets.marks(turn, &t1, 1, M).expect("marks");
        assert_eq!(marks.len(), 2);
        // 伏せ字がまだ当たっていない本文では印を求めない (合わないターン)。呼び手は除き、伏せるときは全体を伏せる。
        assert_eq!(forgets.marks(turn, text, 0, M), None);
        let stale = TurnText {
            id: turn,
            rev: 0,
            text,
        };
        assert!(m.excluded(&stale));
        assert_eq!(m.mask(&[stale], "[非表示]"), ["[非表示]"]);
    }
}
