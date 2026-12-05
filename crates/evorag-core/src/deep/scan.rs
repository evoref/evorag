//! 忘れた値の残りの走査 (03 §10.1 の表の「忘れた値の残りの走査」の (1)〜(8)、04 §7.9)。
//!
//! 値そのものは持たないので、値の鍵と照合の鍵 (`vks`) と、伏せ字の記録 (範囲・改訂の番号・本文のハッシュ) で
//! 確かめる。どの置き場所も、生きている経路と同じ関数で判定する (ターンの本文は当て直しの純粋な核、台帳は台帳の
//! 掃除の関数、単位は当て方の述語)。結果は置き場所ごとの件数だけで、値と本文を持たない (NFR-502)。

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use evorag_memory::{
    ChunkBody, DirectiveBody, DirectiveOp, DirectiveSet, FactBody, FactDirectiveBody, ForgetKey,
    KIND_CHUNK, KIND_DIRECTIVE, KIND_FACT, KIND_PROPOSAL, KIND_SEGMENT, KIND_TURN, KIND_UNIT,
    OP_FORGET, TURN_REV_FIELD, TurnForgets, UNIT_V, UnitBody, ValueKey, turn_rev_checked,
};
use evorag_store::export::ExportView;
use evorag_store::{DB_FILE, KIND_QUARANTINE, Read, ReadTxn, meta};
use evorag_types::{Id, PromptLanguage};

use super::RootCopy;
use crate::forgets::TurnCheck;
use crate::ledgers::backup::BackupScrub;

/// 1 つの置き場所の件数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Leftovers {
    /// 忘れた値が残っている (か、残りうる) もの。
    pub left: usize,
    /// 読めないので確かめられないもの。
    pub unknown: usize,
}

impl Leftovers {
    /// 残りか、確かめられないものがあるか。
    #[must_use]
    pub fn any(&self) -> bool {
        self.left + self.unknown > 0
    }

    fn add(&mut self, other: Self) {
        self.left += other.left;
        self.unknown += other.unknown;
    }
}

/// 退避の走査の結果 (03 §10.1 の (7))。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackupLeftovers {
    /// 開いて調べた退避の数。
    pub checked: usize,
    /// 開けない退避の数 (確かめられない)。
    pub unopened: usize,
    /// (1) ターンの本文。
    pub turns: Leftovers,
    /// (3) 台帳。
    pub ledgers: Leftovers,
    /// (6) `quarantine`。
    pub quarantine: Leftovers,
    /// v0.4 の退避の事実 (`fact`): 共有の退避の置き場所 (`storage.backup_dir`) に残った、この根の取り込み元の古い根の
    /// 退避と、ID の分からない退避の事実のうち、忘れるの指示の `vks` に当たるもの (退避の写し直しと同じ判定、03 §7.3)。
    /// 古い根の処分が途中で止まったときに残りうる。写し直しが除くのは古い根 (とこの根) の退避の分だけで、ID の分からない
    /// 退避の分は、どの根のものか分からないので除かずに残す (`backups purge` で消す)。
    pub facts: Leftovers,
}

impl BackupLeftovers {
    /// 残りか、確かめられないものがあるか。
    #[must_use]
    pub fn any(&self) -> bool {
        self.unopened > 0
            || self.turns.any()
            || self.ledgers.any()
            || self.quarantine.any()
            || self.facts.any()
    }
}

/// 忘れた値の残りの走査の結果 (03 §10.1)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ForgetScan {
    /// 忘れるの指示の数 (印を解いたものを含む)。0 なら何も調べていない。
    pub forgets: usize,
    /// `memory.forget_key` が使えないので、(3)・(4)・(7) の台帳を確かめられない (確かめられないに数えた)。
    pub key_missing: bool,
    /// (1) ターンの本文 (伏せ字の記録のターン)。
    pub turns: Leftovers,
    /// (2) ジャーナル (伏せ字の後の番号より小さい改訂の番号の、ターンの `put` の行の数)。
    pub journal: Leftovers,
    /// (3) 台帳 (すべての選択の台帳)。
    pub ledgers: Leftovers,
    /// (4) 単位。
    pub units: Leftovers,
    /// (5) チャンク (伏せ字の記録のターンのチャンク)。
    pub chunks: Leftovers,
    /// (5) 語彙の索引の項目。
    pub index: Leftovers,
    /// (6) `quarantine`。
    pub quarantine: Leftovers,
    /// (7) 退避。
    pub backups: BackupLeftovers,
    /// (8) 古い根を残している (`import.old_root` が `kept`) ときの、取り込みの後の忘れるの数 (取り込みで写した指示を
    /// 除く)。古い根を残していなければ 0。
    pub old_root: usize,
}

impl ForgetScan {
    /// データ根の中の置き場所 ((1)〜(6)) に、残りか確かめられないものがあるか。
    #[must_use]
    pub fn in_root(&self) -> bool {
        self.turns.any()
            || self.journal.any()
            || self.ledgers.any()
            || self.units.any()
            || self.chunks.any()
            || self.index.any()
            || self.quarantine.any()
    }

    /// 見つかったか ((1)〜(8) のどれか)。
    #[must_use]
    pub fn found(&self) -> bool {
        self.in_root() || self.backups.any() || self.old_root > 0
    }
}

/// 走査できない理由。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScanError {
    /// 読めない指示がある (忘れるの範囲を確かめられない、03 §3.1.1)。
    #[error("directives could not be read")]
    DirectivesUnreadable,
    #[error("the records could not be read: {0}")]
    Read(String),
}

/// 記録を読む口 (写しのストアの読み取りと、退避を読むだけで開いた読み取りの両方)。
trait Records {
    fn record(&self, kind: &str, id: Id) -> Result<Option<Read>, String>;
    fn each(&self, kind: &str, f: &mut dyn FnMut(Read) -> bool) -> Result<(), String>;
}

impl Records for ReadTxn<'_> {
    fn record(&self, kind: &str, id: Id) -> Result<Option<Read>, String> {
        self.get(kind, id).map_err(|e| e.to_string())
    }

    fn each(&self, kind: &str, f: &mut dyn FnMut(Read) -> bool) -> Result<(), String> {
        self.for_each(kind, f).map_err(|e| e.to_string())
    }
}

impl Records for ExportView<'_> {
    fn record(&self, kind: &str, id: Id) -> Result<Option<Read>, String> {
        self.get(kind, id).map_err(|e| e.to_string())
    }

    fn each(&self, kind: &str, f: &mut dyn FnMut(Read) -> bool) -> Result<(), String> {
        self.for_each(kind, f).map_err(|e| e.to_string())
    }
}

/// 写しから読んだ、置き場所に共通の材料。
struct Scope {
    /// ターンごとの忘れるの指示 (印を解いた指示を含む)。
    forgets: TurnForgets,
    /// 伏せ字の印 (データ根のプロンプトの言語。記録が無ければすべての印)。
    markers: Vec<&'static str>,
    /// 伏せ字の記録のあるターンと、その最も大きい伏せ字の後の改訂の番号。
    redacted: BTreeMap<Id, u32>,
    /// 最も新しい忘れるの指示の ID。
    latest: Option<Id>,
    /// 台帳の掃除の材料 (写しのすべての指示とターンの今の本文)。`memory.forget_key` が使えなければ `None`。
    scrub: Option<BackupScrub>,
    /// 忘れるの鍵 (v0.4 の退避の事実の照合の鍵を求める)。使えなければ `None`。
    key: Option<ForgetKey>,
    /// すべての忘れるの指示 (印を解いたものを含む) の `vks` (v0.4 の退避の事実と比べる)。
    vks: BTreeSet<ValueKey>,
    /// 掃除できない台帳と隔離した台帳を消す判定に使う忘れるの指示 (`vks` を持ち、印を解いていないもの) があるか
    /// (04 §7.2 の「掃除できない台帳」)。あれば、当て直しが隔離した台帳をすべて消すので、残りに数える。
    deletes_unscrubbable: bool,
}

/// 忘れた値の残りの走査 (03 §10.1 の表の「忘れた値の残りの走査」)。`copy` はデータ根の写し ([`RootCopy`])、
/// `backup_dir` は設定の `storage.backup_dir`、`lang` はデータ根のプロンプトの言語。ジャーナルは読むだけ、語彙の
/// 索引と退避の DB は写しの一時のフォルダに写してから開く。データ根と退避には何も書かない。
///
/// # Errors
/// [`ScanError`] の理由で走査できないとき。
pub fn forget_scan(
    copy: &RootCopy,
    backup_dir: Option<&Path>,
    lang: PromptLanguage,
) -> Result<ForgetScan, ScanError> {
    let read_error = |e: evorag_store::StoreError| ScanError::Read(e.to_string());
    let r = copy.store().read().map_err(read_error)?;
    let raw = directives(&r)?;
    let mut facts: Vec<(Id, FactDirectiveBody)> = Vec::new();
    evorag_memory::for_each_forget_body(&r, |id, b| {
        if b.op == OP_FORGET {
            facts.push((id, b));
        }
    })
    .map_err(|e| ScanError::Read(e.to_string()))?;
    let mut out = ForgetScan {
        forgets: facts.len(),
        ..ForgetScan::default()
    };
    if facts.is_empty() {
        return Ok(out);
    }
    let key = r
        .meta(meta::FORGET_KEY)
        .map_err(read_error)?
        .and_then(|h| ForgetKey::from_hex(&h));
    out.key_missing = key.is_none();
    let mut redacted: BTreeMap<Id, u32> = BTreeMap::new();
    for (_, b) in &facts {
        for x in &b.redactions {
            let e = redacted.entry(x.turn).or_insert(x.rev_after);
            *e = (*e).max(x.rev_after);
        }
    }
    let language = copy.prompt_language().map(|l| l.as_str().to_owned());
    let scope = Scope {
        forgets: TurnForgets::from_directives(facts.clone()),
        markers: crate::export_checks::markers(language.as_deref()),
        redacted,
        latest: facts.iter().map(|(id, _)| *id).max(),
        scrub: key.clone().and_then(|k| BackupScrub::load(&r, lang, k)),
        key: key.clone(),
        vks: facts
            .iter()
            .flat_map(|(_, b)| b.vks.iter().filter_map(|h| ValueKey::from_hex(h)))
            .collect(),
        deletes_unscrubbable: evorag_memory::apply::deletes_unscrubbable(&DirectiveSet::new(
            raw.iter().cloned(),
            evorag_memory::redaction_marker(lang.as_str()),
            str::to_owned,
        )),
    };
    if key.is_some() && scope.scrub.is_none() {
        return Err(ScanError::Read("the ledgers could not be read".into()));
    }
    let fail = ScanError::Read;
    // (1) ターンの本文。
    out.turns = turns(&r, &scope).map_err(fail)?;
    // (2) ジャーナル (データ根のジャーナルを読むだけ)。
    out.journal = journal(&copy.source, &scope);
    // (3) 台帳。
    out.ledgers = ledgers(&r, &scope).map_err(fail)?;
    // (4) 単位。
    out.units = units(&r, key.as_ref(), &raw, &facts, lang).map_err(fail)?;
    // (5) チャンクと語彙の索引。
    let (chunks, stale) = chunks(&r, &scope).map_err(fail)?;
    out.chunks = chunks;
    out.index = index(copy, &r, &stale).map_err(fail)?;
    // (6) `quarantine`。
    out.quarantine = quarantine(&r, &scope).map_err(fail)?;
    // (7) 退避。取り込みで作った根なら、取り込み元の古い根の ID の退避の v0.4 の事実も見る。
    let root_id = r.meta(meta::DATA_ROOT_ID).map_err(read_error)?;
    let old_root_id = r
        .meta(meta::IMPORT_SOURCE)
        .map_err(read_error)?
        .and_then(|s| evorag_store::reset::ImportSource::parse(&s))
        .map(|s| s.data_root_id);
    out.backups = backups(
        copy,
        backup_dir,
        root_id.as_deref(),
        old_root_id.as_deref(),
        &scope,
    );
    // (8) 古い根。
    if r.meta(meta::IMPORT_OLD_ROOT)
        .map_err(read_error)?
        .as_deref()
        == Some(meta::IMPORT_OLD_ROOT_KEPT)
    {
        out.old_root = raw
            .iter()
            .filter(|(_, b)| !b.imported && b.op() == DirectiveOp::Forget)
            .count();
    }
    Ok(out)
}

/// すべての指示 (読めない指示があれば、忘れるの範囲を確かめられないので断る)。
fn directives(r: &ReadTxn<'_>) -> Result<Vec<(Id, DirectiveBody)>, ScanError> {
    let mut out = Vec::new();
    let mut unreadable = 0usize;
    r.for_each(KIND_DIRECTIVE, |x| {
        match x {
            Read::Ok(e) => match e.body_as::<DirectiveBody>() {
                Ok(b) => out.push((e.id, b)),
                Err(_) => unreadable += 1,
            },
            _ => unreadable += 1,
        }
        true
    })
    .map_err(|e| ScanError::Read(e.to_string()))?;
    if unreadable > 0 {
        return Err(ScanError::DirectivesUnreadable);
    }
    Ok(out)
}

/// (1) ターンの本文: 伏せ字の記録のターンが、伏せ字の後の改訂の番号以上で、その版の本文のハッシュが合う (後の伏せ字と
/// 矛盾しない) か。当て直しの純粋な核と同じ判定 ([`crate::forgets::check_turn`]) で、当て直しで伏せ字にできる
/// (`Pending`) ターンと、合わない (`Mismatched`) ターンを残りに数える。無いターン (消したセッション) は数えず、
/// 読めないターンは確かめられないに数える。
fn turns(db: &dyn Records, s: &Scope) -> Result<Leftovers, String> {
    let mut out = Leftovers::default();
    for &t in s.redacted.keys() {
        match db.record(KIND_TURN, t)? {
            Some(Read::Ok(e)) => {
                if crate::export_checks::check_turn_any(&s.forgets, &e, &s.markers)
                    != TurnCheck::Current
                {
                    out.left += 1;
                }
            }
            Some(_) => out.unknown += 1,
            None => {}
        }
    }
    Ok(out)
}

/// (2) ジャーナル: 伏せ字の記録のターンの、伏せ字の後の番号 (ターンごとに最も大きいもの) より小さい改訂の番号の
/// `put` の行の数。ジャーナルを読めなければ確かめられないに 1 を数える。
fn journal(source: &Path, s: &Scope) -> Leftovers {
    let Ok(revs) = evorag_store::inspect::journal_revs(source, KIND_TURN, TURN_REV_FIELD) else {
        return Leftovers {
            left: 0,
            unknown: 1,
        };
    };
    let left = s
        .redacted
        .iter()
        .filter_map(|(t, after)| {
            revs.get(t)
                .map(|lines| lines.iter().filter(|&&v| v < u64::from(*after)).count())
        })
        .sum();
    Leftovers { left, unknown: 0 }
}

/// (3) 台帳: すべての台帳を、台帳の掃除の関数に通して除く要素があるか ([`BackupScrub::leftover`]。掃除できない
/// 台帳は、当て直しが消す判定と同じ)。封筒を読めない台帳は、当て直しが消す (消す判定に使う忘れるの指示がある) なら
/// 残りに、そうでなければ確かめられないに数える。鍵が使えないときのすべての台帳は、確かめられないに数える。
fn ledgers(db: &dyn Records, s: &Scope) -> Result<Leftovers, String> {
    let mut out = Leftovers::default();
    db.each(KIND_PROPOSAL, &mut |x| {
        match (&x, &s.scrub) {
            (Read::Ok(e), Some(scrub)) => match scrub.leftover(e) {
                Some(true) => out.left += 1,
                Some(false) => {}
                None => out.unknown += 1,
            },
            (Read::Newer { .. } | Read::Corrupt { .. }, Some(scrub))
                if scrub.deletes_unreadable() =>
            {
                out.left += 1;
            }
            _ => out.unknown += 1,
        }
        true
    })?;
    Ok(out)
}

/// (4) 単位: 当て方の述語 ([`evorag_memory::govern::unit_forgotten_by`]、生きている導出の関門 8 と同じ) で忘れるの
/// 指示に当たる単位と、根拠の値の範囲が伏せ字の範囲 (同じターンの伏せ字の前の改訂の番号) に掛かる単位。読めない・
/// 新しい版の単位と、鍵が使えないときのすべての単位は、確かめられないに数える。
fn units(
    r: &ReadTxn<'_>,
    key: Option<&ForgetKey>,
    raw: &[(Id, DirectiveBody)],
    facts: &[(Id, FactDirectiveBody)],
    lang: PromptLanguage,
) -> Result<Leftovers, String> {
    let rules = evorag_memory::b3::Rules::bundled();
    let set = DirectiveSet::new(
        raw.iter().cloned(),
        evorag_memory::redaction_marker(lang.as_str()),
        |s| rules.resolve_entity(s),
    );
    let mut out = Leftovers::default();
    r.each(KIND_UNIT, &mut |x| {
        let body = match &x {
            Read::Ok(e) if e.v == UNIT_V => e.body_as::<UnitBody>().ok(),
            _ => None,
        };
        match (body, key) {
            (Some(b), Some(key)) => {
                let hit = evorag_memory::govern::unit_forgotten_by(&set, key, &b).is_some()
                    || covers_redaction(&b, facts);
                if hit {
                    out.left += 1;
                }
            }
            _ => out.unknown += 1,
        }
        true
    })?;
    Ok(out)
}

/// 単位の根拠の値の範囲が、同じターンの伏せ字の前の改訂の番号の伏せ字の範囲に掛かるか (印を解いた指示の伏せ字も
/// 見る。伏せ字は印を解いても戻らず、その位置の値は伏せ字の前の本文にしか無いため)。
fn covers_redaction(b: &UnitBody, facts: &[(Id, FactDirectiveBody)]) -> bool {
    b.anchors.iter().any(|a| {
        facts.iter().any(|(_, f)| {
            f.redactions.iter().any(|x| {
                x.turn == a.turn && x.rev_before == a.rev && a.start < x.end && x.start < a.end
            })
        })
    })
}

/// (5) チャンク: 伏せ字の記録のターンのチャンクの `src_rev` が今の改訂の番号と合うか。合わないものを残りに数え、
/// ターンを読めないものは確かめられないに数える。あわせて、合わないチャンクの ID を返す (索引の項目を比べるため)。
fn chunks(r: &ReadTxn<'_>, s: &Scope) -> Result<(Leftovers, BTreeSet<Id>), String> {
    let mut out = Leftovers::default();
    let mut stale = BTreeSet::new();
    let mut found: Vec<(Id, Id, u32)> = Vec::new();
    r.each(KIND_CHUNK, &mut |x| {
        if let Read::Ok(e) = &x
            && let Ok(b) = e.body_as::<ChunkBody>()
            && s.redacted.contains_key(&b.turn)
        {
            found.push((e.id, b.turn, b.src_rev()));
        }
        true
    })?;
    for (chunk, turn, src_rev) in found {
        match r.record(KIND_TURN, turn)? {
            Some(Read::Ok(e)) => {
                if turn_rev_checked(&e) != Some(src_rev) {
                    out.left += 1;
                    stale.insert(chunk);
                }
            }
            Some(_) => out.unknown += 1,
            // 出典のターンが無いチャンク (消したセッション) は、出典の無い派生の記録として記録の整合が扱う。
            None => {}
        }
    }
    Ok((out, stale))
}

/// (5) 語彙の索引: データ根の語彙の索引 (チャンク・区切りの鍵・単位の鍵の項目を持つ) を写しの
/// 一時のフォルダに写して開き、項目が指す記録 (項目のセッションの値で種類を見分ける) が DB に無いものと、合わない
/// チャンクを指すものを残りに数える。索引が無ければ数えない。写せない・開けない (作り直しが要る) ときは確かめられない
/// に 1 を数える。
fn index(copy: &RootCopy, r: &ReadTxn<'_>, stale: &BTreeSet<Id>) -> Result<Leftovers, String> {
    let unknown = Leftovers {
        left: 0,
        unknown: 1,
    };
    let src = crate::recall::index_dir(&copy.source);
    match std::fs::symlink_metadata(&src) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Ok(unknown),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Leftovers::default()),
        Err(_) => return Ok(unknown),
    }
    let dst = copy.dir.join("chunk-lex");
    if copy_tree(&src, &dst).is_err() {
        return Ok(unknown);
    }
    let idx =
        match evorag_index::lex::LexIndex::open(&dst, evorag_retrieval::normalize::RULES_VERSION) {
            Ok((idx, evorag_index::lex::Opened::Ok)) => idx,
            _ => return Ok(unknown),
        };
    let snap = idx.snapshot();
    let mut out = Leftovers::default();
    let kinds: [(&str, HashSet<Id>); 3] = [
        (KIND_SEGMENT, snap.ids_where(crate::recall::is_segment_key)),
        (KIND_UNIT, snap.ids_where(crate::recall::is_unit_key)),
        (
            evorag_memory::KIND_TOPIC,
            snap.ids_where(crate::recall::is_title_key),
        ),
    ];
    for (kind, ids) in &kinds {
        for id in ids {
            if r.record(kind, *id)?.is_none() {
                out.left += 1;
            }
        }
    }
    // セッションに結び付く項目は、チャンク。
    let keyed: HashSet<Id> = kinds
        .iter()
        .flat_map(|(_, ids)| ids.iter().copied())
        .collect();
    for id in snap.ids().difference(&keyed) {
        let found = r.record(KIND_CHUNK, *id)?.is_some();
        if !found || stale.contains(id) {
            out.left += 1;
        }
    }
    Ok(out)
}

/// フォルダ `from` の中身を `to` に写す (リンクはたどらずに飛ばす)。
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    evorag_store::fsutil::create_private_dir_new(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let t = e.file_type()?;
        let target = to.join(e.file_name());
        if t.is_dir() {
            copy_tree(&e.path(), &target)?;
        } else if t.is_file() {
            evorag_store::fsutil::prepare_private_file(&target)?;
            std::fs::copy(e.path(), &target)?;
        }
    }
    Ok(())
}

/// (6) `quarantine`: 伏せ字の記録のターンの隔離の記録を残りに数える。隔離した台帳の原文 (元の種類が `proposal`) は、
/// 消す判定に使う忘れるの指示があれば (当て直しがすべて消すので) 残りに数え、無ければ、最も新しい忘れるより前に
/// 隔離したもの (その忘れるが消したはずのもの) を残りに、後に隔離したものを確かめられないに数える (中を読めない
/// ため)。読めない隔離の記録は確かめられないに数える。
fn quarantine(db: &dyn Records, s: &Scope) -> Result<Leftovers, String> {
    #[derive(serde::Deserialize)]
    struct Orig {
        kind: String,
        id: String,
    }
    let mut out = Leftovers::default();
    db.each(KIND_QUARANTINE, &mut |x| {
        let Read::Ok(q) = &x else {
            out.unknown += 1;
            return true;
        };
        let Ok(o) = q.body_as::<Orig>() else {
            out.unknown += 1;
            return true;
        };
        if o.id
            .parse::<Id>()
            .is_ok_and(|id| s.redacted.contains_key(&id))
        {
            out.left += 1;
        } else if o.kind == KIND_PROPOSAL {
            if s.deletes_unscrubbable || s.latest.is_some_and(|l| q.id < l) {
                out.left += 1;
            } else {
                out.unknown += 1;
            }
        }
        true
    })?;
    Ok(out)
}

/// (7) 退避: 保持している退避の DB を、1 つずつ写しの一時のフォルダに写してから読むだけで開き (退避の一覧
/// [`evorag_store::restore::list_backups`] は退避の DB を書き込みで開いて `meta` を読み、ファイルを書き換えるので使わず、
/// DB を開かない一覧 [`evorag_store::restore::backup_dirs`] を使う)、この根の退避 (`data_root.id` がほかの根のものは飛ばす) の (1)・(3)・(6)
/// を写しの指示と本文で確かめる (退避は単位を持たない、03 §7.3)。v0.4 の事実 (`fact`) は、この根の退避と、取り込み元の
/// 古い根 (`old_root_id`、`import.source` の ID) の退避で確かめる (共有の退避の置き場所に残った古い根の退避は、退避の
/// 写し直しが事実を除く相手なので。古い根の退避では (1)・(3)・(6) を見ない)。写せない・開けない・読めない退避は数える。
fn backups(
    copy: &RootCopy,
    backup_dir: Option<&Path>,
    root_id: Option<&str>,
    old_root_id: Option<&str>,
    s: &Scope,
) -> BackupLeftovers {
    let mut out = BackupLeftovers::default();
    for (n, (dir, _)) in evorag_store::restore::backup_dirs(&copy.source, backup_dir)
        .into_iter()
        .enumerate()
    {
        let file = copy.dir.join(format!("backup-{n}.redb"));
        let copied = evorag_store::fsutil::prepare_private_file(&file)
            .and_then(|()| std::fs::copy(dir.join(DB_FILE), &file));
        let seen = copied.ok().and_then(|_| {
            evorag_store::inspect::with_db_view(&file, |v| {
                let id = v.meta(meta::DATA_ROOT_ID).ok().flatten();
                let ours = id.is_none() || id.as_deref() == root_id;
                if !ours && id.as_deref() != old_root_id {
                    return None;
                }
                let none = || Ok(Leftovers::default());
                let (t, l, q) = if ours {
                    (turns(v, s), ledgers(v, s), quarantine(v, s))
                } else {
                    (none(), none(), none())
                };
                Some((t, l, q, backup_facts(v, s)))
            })
        });
        let _ = std::fs::remove_file(&file);
        match seen {
            Some(None) => {}
            Some(Some((Ok(t), Ok(l), Ok(q), Ok(f)))) => {
                out.checked += 1;
                out.turns.add(t);
                out.ledgers.add(l);
                out.quarantine.add(q);
                out.facts.add(f);
            }
            _ => out.unopened += 1,
        }
    }
    out
}

/// (7) 退避の v0.4 の事実: 退避の写し直しと同じ判定 ([`crate::forgets::fact_forgotten`]) で、忘れるの指示の `vks` に
/// 当たる事実を残りに数える。鍵が使えず照合の鍵で当たるかを確かめられない事実と、読めない事実は、確かめられないに
/// 数える (v0.5 の根の退避には事実が無いので、何も数えない)。ID の分からない退避は、(1)・(3)・(6) と同じくこの根の
/// 退避として数える (写し直しは、ほかの根のものかもしれないので、その事実を除かない)。
fn backup_facts(db: &dyn Records, s: &Scope) -> Result<Leftovers, String> {
    let mut out = Leftovers::default();
    db.each(KIND_FACT, &mut |x| {
        match &x {
            Read::Ok(e) => match e.body_as::<FactBody>() {
                Ok(b) => match crate::forgets::fact_forgotten(&b, s.key.as_ref(), &s.vks) {
                    Some(true) => out.left += 1,
                    Some(false) => {}
                    None => out.unknown += 1,
                },
                Err(_) => out.unknown += 1,
            },
            _ => out.unknown += 1,
        }
        true
    })?;
    Ok(out)
}
