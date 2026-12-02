//! `evorag doctor --deep` の調べる手順 (03 §10.1、FR-207、v0.5 の根)。
//!
//! データ根には何も書かない (ファイルの中身も更新時刻も変えない、AC-FR-207-2)。データ根のロックを取ったまま、
//! `evorag.redb` をデータ根の外の一時のフォルダ (所有者だけの権限) に写し ([`RootCopy`])、その写しを v0.5 の
//! 種類と形式でストアとして開いて調べる。写しは調べ終えたら消す。
//!
//! 調べることごとに 1 つの関数にする (03 §10.1 の表の行)。
//! - 記録の整合 ([`integrity_check`])。ジャーナルは、データ根のものを読むだけで DB の写しと比べる。
//! - 導出のし直しの照合 ([`derive_check`])。
//! - 忘れた値の残りの走査 ([`forget_scan`])。ジャーナルと索引と退避は、データ根のものを読むだけで調べる (ジャーナルは
//!   読むだけ、語彙の索引と退避の DB は一時のフォルダに写してから開く)。
//!
//! 結果は ID と件数だけで、値と本文を持たない (NFR-502)。

mod integrity;
mod scan;

pub use integrity::{
    Integrity, IntegrityCheck, IntegrityError, JournalDiff, LinkFaults, LookupFaults, RecordFaults,
    Sourceless, integrity_check,
};
pub use scan::{BackupLeftovers, ForgetScan, Leftovers, ScanError, forget_scan};

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use evorag_store::lock::{DataRootLock, LockError};
use evorag_store::{DB_FILE, OpenError, OpenOptions, Store, fsutil, meta};
use evorag_types::{PromptLanguage, SystemClock, UuidV7Gen};

/// 層 1 つの食い違いの件数 (03 §10.1)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LayerDiff {
    /// 導き直した単位にあって、保存した単位に無い。
    pub missing: usize,
    /// 保存した単位にあって、導き直した単位に無い。
    pub extra: usize,
    /// 同じ ID の単位の本体が違う (保存した本体を読めない・新しい版の単位を含む)。
    pub differ: usize,
}

impl LayerDiff {
    /// 食い違いがあるか。
    #[must_use]
    pub fn any(&self) -> bool {
        self.missing + self.extra + self.differ > 0
    }
}

/// 記録した導出の指紋 (`memory.derive_fingerprint`) と、今の入力から求めた指紋の比べ方の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FingerprintState {
    Matches,
    Differs,
    /// 記録が無い・読めない (生きている導出は、次の起動で導き直す)。
    Missing,
}

/// 導き直しに使った選択の出どころ (03 §10.1 の細目)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionBasis {
    /// 導出の記録の `selection`。
    Recorded,
    /// 導出の記録はあるが、`selection` を書く前の記録 (役割の記録のモデルで導き直した)。
    NoSelection,
    /// 導出の記録が無い (役割の記録のモデルで導き直した)。
    NoRecord,
}

/// 導出のし直しの照合の結果 (03 §10.1)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeriveCheck {
    pub world: LayerDiff,
    pub episode: LayerDiff,
    /// 保存した単位のうち、本体を読めない (か新しい版の) もので、導き直した単位に無いもの (層が分からない)。
    pub unreadable_extra: usize,
    /// 導き直した単位の数。
    pub derived: usize,
    /// 保存した単位の数。
    pub stored: usize,
    pub fingerprint: FingerprintState,
    pub selection: SelectionBasis,
    /// 記録した選択のモデルが、区切りの呼び出しの役割の記録の今のモデルと違う (知らせだけ。次の起動で導き直す)。
    pub selection_changed: bool,
    /// `import-v04` の根で、生きている導出が `import.v04_ended` の表から足す `end` の数 (04 §7.4)。
    pub import_ends: usize,
}

impl DeriveCheck {
    /// 食い違いがあるか (単位・指紋・足す `end`)。`selection_changed` は数えない (知らせだけ)。
    #[must_use]
    pub fn mismatched(&self) -> bool {
        self.world.any()
            || self.episode.any()
            || self.unreadable_extra > 0
            || self.fingerprint != FingerprintState::Matches
            || self.import_ends > 0
    }
}

/// 導出のし直しの照合ができない理由。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DeriveCheckError {
    /// `memory.forget_key` が無い・形が正しくない (値の鍵を作れないので導けない、03 §3.1.1)。
    #[error("the forget key is unavailable")]
    KeyUnavailable,
    /// 読めない指示がある (忘れるの範囲を確かめられないので導かない、03 §3.1.1)。
    #[error("directives could not be read")]
    DirectivesUnreadable,
    #[error("the records could not be read: {0}")]
    Read(String),
}

/// 導出のし直しの照合 (03 §10.1 の表の「導出のし直しの照合」)。`store` はデータ根の外の写し ([`RootCopy`]) を渡す。
/// `lang` はデータ根のプロンプトの言語 (`meta` の `prompt.language`、07 §6.1)、`memory_role_configured` は設定
/// `llm.memory` を置いたか (区切りの呼び出しの役割を決める、06 §2.1)。llama-server に繋がず、LLM を使わず、何も
/// 書かない。
///
/// # Errors
/// [`DeriveCheckError`] の理由で照合できないとき。
pub fn derive_check(
    store: &Store,
    lang: PromptLanguage,
    memory_role_configured: bool,
) -> Result<DeriveCheck, DeriveCheckError> {
    crate::ledgers::derive::deep_check(store, lang, memory_role_configured)
}

/// 写しを作れない・開けない理由。
#[derive(Debug, thiserror::Error)]
pub enum CopyError {
    /// データ根のロックを取れない (使っているプロセスがある)。
    #[error(transparent)]
    Lock(#[from] LockError),
    /// データ根に `evorag.redb` が無い。
    #[error("the data root has no database")]
    NoDatabase,
    #[error("the database could not be copied: {0}")]
    Io(#[from] std::io::Error),
    /// 写しをストアとして開けない (v0.4 の根・作りかけの取り込みの根・壊れた DB など)。
    #[error(transparent)]
    Open(#[from] OpenError),
}

/// データ根の DB の、データ根の外の写し (03 §10.1)。落とすと、ストアを閉じてから一時のフォルダを消し、データ根の
/// ロックを放す。
pub struct RootCopy {
    store: Option<Store>,
    dir: PathBuf,
    /// 写しの元のデータ根 (ジャーナル・索引・退避を読むだけで調べる)。
    source: PathBuf,
    /// 写しをストアとして開く前の `journal.last_seq` (無ければ 0)。ストアとして開くと、写しの側でジャーナルの印を
    /// 書いて値が変わるため、開く前に読んでおく。`meta` を読めなければ `None`。
    journal_seq: Option<u64>,
    _lock: Option<DataRootLock>,
}

impl RootCopy {
    /// データ根 `data_root` のロックを何も書かずに取り、`evorag.redb` を一時のフォルダに写して、v0.5 の種類と形式で
    /// 開く。データ根のファイルには触れない (読むだけ)。
    ///
    /// # Errors
    /// [`CopyError`] の理由のとき (一時のフォルダは消してから返す)。
    pub fn open(data_root: &Path) -> Result<Self, CopyError> {
        let lock = DataRootLock::acquire_quiet(data_root)?;
        let file = data_root.join(DB_FILE);
        if !file.is_file() {
            return Err(CopyError::NoDatabase);
        }
        let dir = scratch_dir(data_root)?;
        let mut out = Self {
            store: None,
            dir,
            source: data_root.to_path_buf(),
            journal_seq: None,
            _lock: lock,
        };
        // 写しは会話を含むので、ほかの利用者が読めないフォルダとファイルにする。
        fsutil::create_private_dir_new(&out.dir)?;
        let root = out.dir.join("root");
        fsutil::create_private_dir_new(&root)?;
        let copy = root.join(DB_FILE);
        fsutil::prepare_private_file(&copy)?;
        std::fs::copy(&file, &copy)?;
        out.journal_seq = evorag_store::inspect::copy_meta(&copy).map(|m| {
            m.get(meta::JOURNAL_LAST_SEQ)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0)
        });
        let clock = Arc::new(SystemClock);
        let (kinds, plan) = evorag_memory::v05_root();
        let (store, _) = Store::open_with(
            OpenOptions {
                data_root: root,
                evorag_version: env!("CARGO_PKG_VERSION").into(),
                kinds,
                clock: clock.clone(),
                ids: Arc::new(UuidV7Gen::new(clock)),
                config_file: None,
            },
            plan,
        )?;
        out.store = Some(store);
        Ok(out)
    }

    /// 写しのストア。
    ///
    /// # Panics
    /// 開き終えていないとき (起きない)。
    #[must_use]
    pub fn store(&self) -> &Store {
        self.store.as_ref().expect("the copy is open")
    }

    /// 記録したプロンプトの言語 (`meta` の `prompt.language`。無い・知らない値は `None`)。
    #[must_use]
    pub fn prompt_language(&self) -> Option<PromptLanguage> {
        self.store()
            .meta(meta::PROMPT_LANGUAGE)
            .ok()
            .flatten()
            .and_then(|s| PromptLanguage::parse(&s))
    }
}

impl Drop for RootCopy {
    fn drop(&mut self) {
        drop(self.store.take());
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 写しを置く一時のフォルダの名前 (OS の一時のフォルダの中。データ根の中には置かない)。
fn scratch_dir(data_root: &Path) -> std::io::Result<PathBuf> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "evorag-deep-{}-{nanos}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    let inside = std::path::absolute(data_root)
        .is_ok_and(|root| std::path::absolute(&dir).is_ok_and(|d| d.starts_with(&root)));
    if inside {
        return Err(std::io::Error::other(
            "the temporary folder is inside the data root",
        ));
    }
    Ok(dir)
}
