//! `doctor --deep` の記録の整合のストアの層 (03 §10.1 の表の「記録の整合」)。読み取りのトランザクションの上で読むだけで、
//! 何も書かない。結果は種類ごとの件数だけで、値と本文を持たない (NFR-502)。
//!
//! - 記録: すべての記録の封筒のチェックサムと復号を、読むときと同じ判定 ([`classify`]) で確かめる。
//! - 関係と副索引: `repair` の作り直し (03 §10 の「repair の作り直し」) と同じく、種類の定め (`derive`) が記録から作る
//!   ものだけを正として比べる。宣言の無い名前の行 (後の版が足したもの)・知らない種類・新しい版・読めない記録・
//!   `derive` の無い種類の行は比べない (03 §4.2 の規則 6・11)。
//! - ジャーナル: [`ReadTxn::journal_diff`] (ジャーナルを読むだけ)。

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use evorag_types::Id;
use redb::ReadableTable;

use crate::journal::LineOp;
use crate::key::{self, OwnedPart};
use crate::relations::{REVERSE, link_key, lookup_key};
use crate::store::{
    BLOBS, LINKS, LOOKUP, RECORDS, Read, ReadTxn, StoreError, classify, db, parse_ids,
    split_record_key,
};
use crate::writer::WriteOp;

/// 記録の封筒の件数 (03 §10.1 の「全記録のチェックサム」)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordFaults {
    /// 種類ごとの、チェックサムが合わない (か封筒を復号できない) 記録の数。知らない種類も数える。
    pub corrupt: BTreeMap<String, usize>,
    /// 種類ごとの、チェックサムは合うが封筒を読めない記録 (知らない値の配置・キーと合わない ID か種類) の数。知っている
    /// 種類だけを数える (知らない種類のものは、新しい版の記録として読み飛ばす、03 §4.2 の規則 6)。
    pub unreadable: BTreeMap<String, usize>,
    /// キーとして読めない記録の行の数。
    pub bad_keys: usize,
}

impl RecordFaults {
    /// 見つかったか。
    #[must_use]
    pub fn any(&self) -> bool {
        self.bad_keys > 0 || !self.corrupt.is_empty() || !self.unreadable.is_empty()
    }
}

/// 関係 (`links`) の件数 (03 §10.1 の「関係の参照先」)。どれも、どれかの種類の定めが作りうる名前の行だけを数える。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LinkFaults {
    /// 参照先 (`to`) の記録がどの種類にも無い順向きの行。
    pub dangling: usize,
    /// 参照先はあるが、持ち主 (`from`) の記録がどの種類にも無い順向きの行。
    pub unowned: usize,
    /// 対の行 (順向きなら逆向き、逆向きなら順向き) が無い行。
    pub unpaired: usize,
    /// 持ち主の記録から作れる (参照先のある) のに無い順向きの行。
    pub missing: usize,
    /// 持ち主の記録はあり、その種類の名前の行なのに、記録から作れない順向きの行 (参照先と持ち主のある行)。
    pub extra: usize,
}

impl LinkFaults {
    /// 見つかったか。
    #[must_use]
    pub fn any(&self) -> bool {
        self.dangling + self.unowned + self.unpaired + self.missing + self.extra > 0
    }
}

/// 副索引 (`lookup`) の件数 (03 §10.1 の「副索引と記録の食い違い」)。どれも、種類の定めが宣言した項目だけを数える。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LookupFaults {
    /// 指す記録 (同じ種類・同じ ID) が無い項目。
    pub stale: usize,
    /// 記録から作れるのに無い項目。
    pub missing: usize,
    /// 記録はあるのに、記録から作れない項目 (古い値の項目など)。
    pub extra: usize,
}

impl LookupFaults {
    /// 見つかったか。
    #[must_use]
    pub fn any(&self) -> bool {
        self.stale + self.missing + self.extra > 0
    }
}

/// 記録と関係と副索引の整合 ([`ReadTxn::integrity`])。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Integrity {
    pub records: RecordFaults,
    pub links: LinkFaults,
    pub lookups: LookupFaults,
    /// 記録の無い ID の大きなデータ (`blobs`。埋め込みのベクトルなど) の ID の数 (03 §4.2 の規則 12 の「その blob」)。
    pub orphan_blobs: usize,
}

impl Integrity {
    /// 見つかったか。
    #[must_use]
    pub fn any(&self) -> bool {
        self.records.any() || self.links.any() || self.lookups.any() || self.orphan_blobs > 0
    }
}

/// DB とジャーナルの食い違い ([`ReadTxn::journal_diff`]、03 §10.1 の「DB とジャーナルの食い違い」)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JournalDiff {
    /// 種類ごとの、ジャーナルにあって DB に無い記録の数。
    pub missing: BTreeMap<String, usize>,
    /// DB の記録の単調に増える項目 (ターンの改訂の番号) が、ジャーナルの行の最も大きい値より小さい記録の数。
    pub inverted: usize,
    /// チェックサムの合わない行の数 (知らせ。`doctor` と同じ数)。
    pub bad_lines: usize,
    /// 行の欠けた組の数 (知らせ。読める行は当てている、03 §6 の「組の行」)。
    pub incomplete_groups: usize,
}

impl JournalDiff {
    /// 記録の食い違いがあるか (無い記録・逆転)。壊れた行と欠けた組は知らせだけで数えない (その行の記録への影響は、
    /// 無い記録と逆転として数える)。
    #[must_use]
    pub fn any(&self) -> bool {
        self.inverted > 0 || !self.missing.is_empty()
    }
}

/// 記録の扱い (`repair` の作り直しと同じ分け方)。
enum Owner {
    /// 記録から関係と副索引を作り直せる (知っている種類で、今の版で読めて、`derive` が何かを作る)。種類の名前を持つ。
    Rederive(String),
    /// 比べない (知らない種類・新しい版・読めない記録・`derive` の無い種類・関係に要る項目を読めない記録)。
    Keep,
}

impl ReadTxn<'_> {
    /// 記録と関係と副索引の整合を数える (03 §10.1 の「記録の整合」)。読むだけ。
    ///
    /// # Errors
    /// DB を読めないとき。
    pub fn integrity(&self) -> Result<Integrity, StoreError> {
        let kinds = &self.store.kinds;
        let mut out = Integrity::default();
        // ID ごとの扱いと、ある記録の (種類, ID)。
        let mut owners: HashMap<Id, Owner> = HashMap::new();
        let mut present: HashSet<(String, Id)> = HashSet::new();
        // 記録から作れる関係の順向きの行 (キー → 参照先) と、副索引の項目のキー。
        let mut want_links: HashMap<Vec<u8>, Id> = HashMap::new();
        let mut want_lookups: HashSet<Vec<u8>> = HashSet::new();
        {
            let records = self.tx.open_table(RECORDS).map_err(db)?;
            for item in records.iter().map_err(db)? {
                let (k, v) = item.map_err(db)?;
                let Some((kind, id)) = split_record_key(k.value()) else {
                    out.records.bad_keys += 1;
                    continue;
                };
                let spec = kinds.get(kind.as_str());
                let owner = match classify(&kind, id, k.value(), v.value()) {
                    Read::Ok(e) => match spec.and_then(|s| Some((s, s.derive?))) {
                        Some((s, derive)) if e.v <= s.current_v => {
                            let ops = derive(&e);
                            if ops.is_empty() {
                                Owner::Keep
                            } else {
                                for op in ops {
                                    match op {
                                        WriteOp::PutLink { from, rel, to, .. } => {
                                            want_links.insert(link_key(from, &rel, to), to);
                                        }
                                        WriteOp::PutLookup {
                                            kind,
                                            field,
                                            value,
                                            id,
                                        } => {
                                            want_lookups.insert(lookup_key(
                                                &kind,
                                                &field,
                                                &crate::writer::part(&value),
                                                id,
                                            ));
                                        }
                                        _ => {}
                                    }
                                }
                                Owner::Rederive(kind.clone())
                            }
                        }
                        _ => Owner::Keep,
                    },
                    Read::Newer { .. } => {
                        if spec.is_some() {
                            *out.records.unreadable.entry(kind.clone()).or_default() += 1;
                        }
                        Owner::Keep
                    }
                    Read::Corrupt { .. } => {
                        *out.records.corrupt.entry(kind.clone()).or_default() += 1;
                        Owner::Keep
                    }
                };
                match owners.entry(id) {
                    std::collections::hash_map::Entry::Vacant(v) => {
                        v.insert(owner);
                    }
                    // 同じ ID の記録が 2 つの種類にあれば比べない側に倒す (`repair` と同じ)。
                    std::collections::hash_map::Entry::Occupied(mut o) => {
                        o.insert(Owner::Keep);
                    }
                }
                present.insert((kind, id));
            }
        }
        out.links = self.link_faults(&owners, &want_links)?;
        out.lookups = self.lookup_faults(&owners, &present, &want_lookups)?;
        // 大きなデータは (ID, 部分) のキー。持ち主の記録の無い ID を数える。
        let blobs = self.tx.open_table(BLOBS).map_err(db)?;
        let mut orphans = BTreeSet::new();
        for item in blobs.iter().map_err(db)? {
            let (k, _) = item.map_err(db)?;
            if let Ok(parts) = key::decode(k.value())
                && let Some(OwnedPart::Id(id)) = parts.first()
                && !owners.contains_key(id)
            {
                orphans.insert(*id);
            }
        }
        out.orphan_blobs = orphans.len();
        Ok(out)
    }

    /// 関係の表の件数 ([`LinkFaults`])。
    fn link_faults(
        &self,
        owners: &HashMap<Id, Owner>,
        want: &HashMap<Vec<u8>, Id>,
    ) -> Result<LinkFaults, StoreError> {
        let kinds = &self.store.kinds;
        let known: BTreeSet<&str> = kinds
            .values()
            .flat_map(|s| s.derived_rels.iter().copied())
            .collect();
        let rows: HashSet<Vec<u8>> = {
            let t = self.tx.open_table(LINKS).map_err(db)?;
            let mut rows = HashSet::new();
            for item in t.iter().map_err(db)? {
                rows.insert(item.map_err(db)?.0.value().to_vec());
            }
            rows
        };
        let mut out = LinkFaults::default();
        for k in &rows {
            let Ok(parts) = key::decode(k) else {
                continue;
            };
            let [OwnedPart::Id(a), OwnedPart::Str(rel), OwnedPart::Id(b)] = parts.as_slice() else {
                continue;
            };
            let (from, forward, to, reverse) = match rel.strip_prefix(REVERSE) {
                Some(f) => (*b, f, *a, true),
                None => (*a, rel.as_str(), *b, false),
            };
            // 後の版が足した名前の行は比べない。
            if !known.contains(forward) {
                continue;
            }
            let partner = if reverse {
                link_key(from, forward, to)
            } else {
                link_key(to, &format!("{REVERSE}{forward}"), from)
            };
            if !rows.contains(&partner) {
                out.unpaired += 1;
            }
            if reverse {
                continue;
            }
            if !owners.contains_key(&to) {
                out.dangling += 1;
            } else if !owners.contains_key(&from) {
                out.unowned += 1;
            } else if let Some(Owner::Rederive(kind)) = owners.get(&from)
                && kinds
                    .get(kind.as_str())
                    .is_some_and(|s| s.derived_rels.contains(&forward))
                && !want.contains_key(k)
            {
                out.extra += 1;
            }
        }
        // 参照先の無い行は、作れても数えない (出典の無い派生の記録として、別に数える)。
        out.missing = want
            .iter()
            .filter(|(k, to)| !rows.contains(*k) && owners.contains_key(to))
            .count();
        Ok(out)
    }

    /// 副索引の表の件数 ([`LookupFaults`])。
    fn lookup_faults(
        &self,
        owners: &HashMap<Id, Owner>,
        present: &HashSet<(String, Id)>,
        want: &HashSet<Vec<u8>>,
    ) -> Result<LookupFaults, StoreError> {
        let kinds = &self.store.kinds;
        let t = self.tx.open_table(LOOKUP).map_err(db)?;
        let mut out = LookupFaults::default();
        let mut rows: HashSet<Vec<u8>> = HashSet::new();
        for item in t.iter().map_err(db)? {
            let k = item.map_err(db)?.0.value().to_vec();
            if let Some((kind, field, id)) = crate::repair::lookup_owner(&k)
                && kinds
                    .get(kind.as_str())
                    .is_some_and(|s| s.derived_lookups.contains(&field.as_str()))
            {
                if !present.contains(&(kind.clone(), id)) {
                    out.stale += 1;
                } else if matches!(owners.get(&id), Some(Owner::Rederive(owner)) if *owner == kind)
                    && !want.contains(&k)
                {
                    out.extra += 1;
                }
            }
            rows.insert(k);
        }
        out.missing = want.iter().filter(|k| !rows.contains(*k)).count();
        Ok(out)
    }

    /// DB とジャーナルの食い違いを数える (03 §10.1 の「DB とジャーナルの食い違い」)。`journal_root` はジャーナルを持つ
    /// データ根 (読むだけ)、`last_seq` は DB の `journal.last_seq` (ストアとして開く前の値)。
    ///
    /// 比べるのは、連番が `last_seq` 以下の (DB が取り込み終えたはずの) `put` の行のうち、ジャーナルに書く種類と知らない
    /// 種類の行 (`repair` が戻す行と同じ)。`last_seq` より後の行は、次の起動で取り込むので比べない。削除の行のある ID
    /// (連番に関わらない) と `cleanup.pending_deletes` の ID の行は、消した記録として比べない (書き直しの前に残った行を
    /// 含む。03 §6 の「削除と忘れる」)。
    /// - 無い記録: その (種類, ID) の記録が DB に無い。壊れた・新しい版の記録は、記録としては「ある」(全記録の
    ///   チェックサムで数える)。
    /// - 逆転: 種類が単調に増える項目を宣言していれば、DB の記録の値 (項目が無ければ 0、読めなければ比べない) が、
    ///   その記録の行の値の最大より小さい。
    ///
    /// # Errors
    /// ジャーナルのファイルか DB を読めないとき。
    pub fn journal_diff(
        &self,
        journal_root: &Path,
        last_seq: u64,
    ) -> Result<JournalDiff, StoreError> {
        let kinds = &self.store.kinds;
        let read = crate::journal::read_all(journal_root)
            .map_err(|e| StoreError::Io(format!("journal: {e}")))?;
        let mut out = JournalDiff {
            bad_lines: read.bad,
            incomplete_groups: read.incomplete_groups,
            ..JournalDiff::default()
        };
        let mut deleted: HashSet<Id> = read
            .lines
            .iter()
            .filter_map(|l| match &l.op {
                LineOp::Delete { id, .. } => Some(*id),
                _ => None,
            })
            .collect();
        if let Some(v) = self.meta(crate::meta::PENDING_DELETES)? {
            deleted.extend(parse_ids(&v).ids);
        }
        // (種類, ID) → その記録の行の単調に増える項目の最大 (宣言の無い種類・読めない値は `None`)。
        let mut seen: BTreeMap<(String, Id), Option<u64>> = BTreeMap::new();
        for line in &read.lines {
            let LineOp::Put(env) = &line.op else {
                continue;
            };
            let spec = kinds.get(env.kind.as_str());
            if line.seq > last_seq
                || deleted.contains(&env.id)
                || spec.is_some_and(|s| !s.journaled)
            {
                continue;
            }
            let rev = spec
                .and_then(|s| s.monotonic)
                .and_then(|f| env.body_uint(f));
            match seen.entry((env.kind.clone(), env.id)) {
                Entry::Vacant(v) => {
                    v.insert(rev);
                }
                Entry::Occupied(mut o) => {
                    let e = o.get_mut();
                    *e = (*e).max(rev);
                }
            }
        }
        for ((kind, id), rev) in seen {
            match self.get(&kind, id)? {
                None => *out.missing.entry(kind).or_default() += 1,
                Some(Read::Ok(e)) => {
                    let field = kinds.get(kind.as_str()).and_then(|s| s.monotonic);
                    if let (Some(field), Some(rev)) = (field, rev)
                        && e.body_uint(field).is_some_and(|now| now < rev)
                    {
                        out.inverted += 1;
                    }
                }
                Some(_) => {}
            }
        }
        Ok(out)
    }
}
