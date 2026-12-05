//! データ根の開き方 (03 §12.4)。
//!
//! 製品 (`evorag` の TUI と CLI) は、v0.6 の根 (形式の版 `0.6`、v0.6 の種類) を開いて作る (`0.5` の根は在り場所で `0.6` に移す、03 §12.1)。v0.4 の根 (形式の版
//! `0.3`) は在り場所で移行せず、[`OpenError::NeedsImport`] で断る (TUI は取り込むかを尋ね、ほかのコマンドは
//! `evorag import-v04` を案内する)。正しく閉じていない・DB の無い・読めない v0.4 の根は
//! [`OpenError::NeedsV04Open`] で断る (どちらも何も書かない、03 §8)。v0.4 の根を読むだけの経路 (書き出し・
//! `doctor`・取り込み) は、この関数を使わない。旧エンジン (v0.4 の根を開いて動かす比較の台の形式) は M5.5 で外し、
//! 形式の選び (`RootFormat`) は M6.1 で外した (08 §2.6・§6)。

use evorag_store::lock::DataRootLock;
use evorag_store::migrate::FormatPlan;
use evorag_store::{KindSpec, OpenError, OpenOptions, OpenReport, Store};

/// この形式の根の種類 (名前の順) と、書く形式 ([`evorag_memory::kinds_v06`])。`0.5` の根は在り場所で `0.6` に
/// 移す (03 §12.1)。
fn kinds_and_plan() -> (Vec<KindSpec>, FormatPlan) {
    let (mut kinds, plan) = evorag_memory::v06_root();
    kinds.sort_by_key(|k| k.name);
    (kinds, plan)
}

/// `opts` の種類を v0.6 のものにして、データ根を書き込みで開く (無ければ作る)。`lock` は呼ぶ側が先に取った
/// データ根のロック (`None` ならストアが取る)。
///
/// # Errors
/// [`Store::open_with`] と同じ。v0.4 の根を開こうとしたときは [`OpenError::NeedsImport`]。
pub(crate) fn open(
    opts: OpenOptions,
    lock: Option<DataRootLock>,
) -> Result<(Store, OpenReport), OpenError> {
    let (kinds, plan) = kinds_and_plan();
    let opts = OpenOptions { kinds, ..opts };
    match lock {
        Some(lock) => Store::open_locked_with(opts, plan, lock),
        None => Store::open_with(opts, plan),
    }
}
