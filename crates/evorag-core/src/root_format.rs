//! 開くデータ根の形式 (03 §12.4)。
//!
//! 製品 (`evorag` の TUI と CLI) は、v0.5 の根 (形式の版 `0.5`、v0.5 の種類) だけを開いて作る。v0.4 の根 (形式の版
//! `0.3`) は在り場所で移行せず、[`OpenError::NeedsImport`] で断る (TUI は取り込むかを尋ね、ほかのコマンドは
//! `evorag import-v04` を案内する)。v0.4 の根を読むだけの経路 (書き出し・`doctor`・取り込み) は、この型を使わない。
//! 旧エンジン (v0.4 の根を開いて動かす比較の台の形式) は M5.5 で外した (08 §2.6)。

use evorag_store::lock::DataRootLock;
use evorag_store::migrate::FormatPlan;
use evorag_store::{KindSpec, OpenError, OpenOptions, OpenReport, Store};

/// 開く (無ければ作る) データ根の形式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RootFormat {
    /// v0.5 の根 (形式の版 `0.5`、[`evorag_memory::kinds_v05`])。製品の経路はこれだけを使う。v0.4 の根は
    /// [`OpenError::NeedsImport`] で、正しく閉じていない・DB の無い・読めない v0.4 の根は
    /// [`OpenError::NeedsV04Open`] で断る (どちらも何も書かない、03 §8)。
    #[default]
    V05,
}

impl RootFormat {
    /// この形式の根の種類 (名前の順) と、書く形式。
    pub(crate) fn kinds_and_plan(self) -> (Vec<KindSpec>, FormatPlan) {
        let (mut kinds, plan) = match self {
            Self::V05 => evorag_memory::v05_root(),
        };
        kinds.sort_by_key(|k| k.name);
        (kinds, plan)
    }

    /// `opts` の種類をこの形式のものにして、データ根を書き込みで開く (無ければ作る)。`lock` は呼ぶ側が先に取った
    /// データ根のロック (`None` ならストアが取る)。
    ///
    /// # Errors
    /// [`Store::open_with`] と同じ。v0.5 の形式で v0.4 の根を開こうとしたときは [`OpenError::NeedsImport`]。
    pub(crate) fn open(
        self,
        opts: OpenOptions,
        lock: Option<DataRootLock>,
    ) -> Result<(Store, OpenReport), OpenError> {
        let (kinds, plan) = self.kinds_and_plan();
        let opts = OpenOptions { kinds, ..opts };
        match lock {
            Some(lock) => Store::open_locked_with(opts, plan, lock),
            None => Store::open_with(opts, plan),
        }
    }
}
