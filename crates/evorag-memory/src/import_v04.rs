//! v0.4 のデータ根の読み手 (03 §12.4、08 §2.6 の M5.1)。`import-v04` が v0.4 の根を読むだけで開き、`fact` と
//! `fact_directive` の本体を読むのに要るものを、ここに集める。
//!
//! - `body`: v0.4 の `fact`・`fact_directive` の本体の型 (保存の形。v0.3〜v0.4 の形のまま変えない)。
//! - `note`: v0.4 の `note`・`correction` の本体の型と、ノートの出典の判定 ([`note_matches`])。v0.4 の根を読むだけで
//!   書き出し・`doctor` をするときに使う (03 §8 の「コマンドごとの扱い」、OQ-57 の 4)。
//! - `kind_set`: v0.4 の根の種類 ([`kinds_v04`])。v0.4 だけの種類 ([`V04_ONLY_KINDS`]) の名前・版・関係と
//!   副索引の作り方を持つ。
//! - `transfer`: 取り込みで写すもの・除くもの・変えて写すもの ([`Selector`]・[`imported_directive`]・[`v04_ended`])。
//!
//! **依存の規則**: 旧エンジン (v0.4 の抽出・統合・事実の表・ノート・訂正) は M5.5 で外した (08 §2.6)。このモジュールは
//! v0.4 の根を読むだけで、v0.4 の根に書く経路を持たない (03 §8)。依存してよいのは、v0.5 でも残る会話の層の種類
//! (`crate::kinds`)、v0.5 の指示と値の鍵 (`crate::directive`・`crate::value_key`)、読み出しの誤り (`crate::read`) と
//! 保存の層 (`evorag_store`。忘れるの純粋な核 `evorag_store::forget` を含む) だけ。

mod body;
mod kind_set;
mod note;
mod transfer;

use evorag_store::{Read, ReadTxn};
use evorag_types::Id;

use crate::read::MemoryError;
use crate::value_key::NORM_V1;

pub use body::{
    FactBody, FactDirectiveBody, HiddenBody, OP_FORGET, OP_UNBLOCK, ORIGIN_DELETE, ORIGIN_USER,
    Origin, RedactionBody, SourceBody,
};
pub(crate) use kind_set::FACT_DIRECTIVE_V;
pub use kind_set::{
    KIND_CORRECTION, KIND_FACT, KIND_FACT_DIRECTIVE, KIND_NOTE, REL_CANCELS, REL_CORRECTION_OF,
    REL_FACT_SRC, REL_NOTE_OF, V04_ONLY_KINDS, kinds_v04,
};
pub use note::{CorrectionBody, NoteBody, note_matches};
pub use transfer::{
    COPY_KINDS, Disposition, EndedValue, Exclusion, Selector, V04_ENDED_V, V04Ended, copy_ops,
    imported_directive, read_fact_directives, read_facts, read_kind, v04_ended,
};

/// 読める v0.4 の `fact_directive` の本体を、ID とともに順に渡す (`v` が新しい・形の違う・正規化の版の違う指示は
/// 飛ばす)。v0.5 の根には `fact_directive` が無いので、何も渡さない。
///
/// # Errors
/// 記録を読めないとき。
pub(crate) fn for_each_directive_body(
    tx: &ReadTxn<'_>,
    mut f: impl FnMut(Id, FactDirectiveBody),
) -> Result<(), MemoryError> {
    tx.for_each(KIND_FACT_DIRECTIVE, |r| {
        if let Read::Ok(e) = r
            && e.v == FACT_DIRECTIVE_V
            && let Ok(b) = e.body_as::<FactDirectiveBody>()
            && b.norm.is_none_or(|n| n == NORM_V1)
        {
            f(e.id, b);
        }
        true
    })?;
    Ok(())
}
