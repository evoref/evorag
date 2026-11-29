//! 記録の整合 (03 §10.1 の表の「記録の整合」)。
//!
//! 写しのストアで、全記録のチェックサム・関係の参照先・副索引と記録の食い違いを数え (ストアの層の
//! [`evorag_store::ReadTxn::integrity`])、データ根のジャーナルを読むだけで DB と比べ
//! ([`evorag_store::ReadTxn::journal_diff`])、出典の無い派生の記録を起動のたびの突き合わせと同じ見つけ方で数える
//! (03 §4.2 の規則 12)。結果は件数だけで、値と本文を持たない (NFR-502)。

pub use evorag_store::integrity::{Integrity, JournalDiff, LinkFaults, LookupFaults, RecordFaults};

use super::RootCopy;

/// 出典の無い派生の記録の数 (03 §4.2 の規則 12。v0.5 の根にある派生の種類)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sourceless {
    /// 出典のターンが無いチャンク。
    pub chunks: usize,
    /// 対象 (チャンク・台帳・単位) が無いか、消す台帳を指す埋め込み。
    pub embeddings: usize,
    /// 問いの応答のターンか対象の往復のターンが無い想起への操作。
    pub feedback: usize,
    /// セッションか往復のターンがすべて無い区切り。
    pub segments: usize,
    /// 出典のターンがすべて無い台帳。
    pub ledgers: usize,
    /// 根拠のターン (副索引 `src`) が無い単位。
    pub units: usize,
}

impl Sourceless {
    /// 見つかったか。
    #[must_use]
    pub fn any(&self) -> bool {
        self.chunks + self.embeddings + self.feedback + self.segments + self.ledgers + self.units
            > 0
    }
}

/// 記録の整合の結果 (03 §10.1)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IntegrityCheck {
    /// 記録・関係・副索引・大きなデータ。
    pub store: Integrity,
    /// DB とジャーナルの食い違い。ジャーナルを読めない・写しの元の `journal.last_seq` が分からないときは `None`
    /// (確かめられない)。
    pub journal: Option<JournalDiff>,
    /// 出典の無い派生の記録。
    pub sourceless: Sourceless,
}

impl IntegrityCheck {
    /// 見つかったか (確かめられないジャーナルを含む)。ジャーナルの壊れた行と欠けた組は知らせだけで数えない。
    #[must_use]
    pub fn found(&self) -> bool {
        self.store.any()
            || self.journal.as_ref().is_none_or(JournalDiff::any)
            || self.sourceless.any()
    }
}

/// 記録の整合を調べられない理由。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IntegrityError {
    #[error("the records could not be read: {0}")]
    Read(String),
}

/// 記録の整合 (03 §10.1 の表の「記録の整合」)。`copy` はデータ根の写し ([`RootCopy`])。ジャーナルはデータ根のものを
/// 読むだけ。データ根には何も書かない。
///
/// # Errors
/// 写しの記録を読めないとき。
pub fn integrity_check(copy: &RootCopy) -> Result<IntegrityCheck, IntegrityError> {
    let fail = |e: evorag_store::StoreError| IntegrityError::Read(e.to_string());
    let r = copy.store().read().map_err(fail)?;
    let store = r.integrity().map_err(fail)?;
    let journal = copy
        .journal_seq
        .and_then(|last| r.journal_diff(&copy.source, last).ok());
    let sourceless = crate::orphans::sourceless(copy.store())
        .ok_or_else(|| IntegrityError::Read("the derived records could not be read".into()))?;
    Ok(IntegrityCheck {
        store,
        journal,
        sourceless,
    })
}
