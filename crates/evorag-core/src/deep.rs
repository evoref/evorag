//! `evorag doctor --deep` の調べる手順 (03 §10.1、FR-207、v0.5 の根)。
//!
//! データ根には何も書かない (ファイルの中身も更新時刻も変えない、AC-FR-207-2)。データ根のロックを取ったまま、
//! `evorag.redb` をデータ根の外の一時のフォルダ (所有者だけの権限) に写し ([`RootCopy`])、その写しを v0.5 の
//! 種類と形式でストアとして開いて調べる。写しは調べ終えたら消す。
//!
//! 調べることごとに 1 つの関数にする (03 §10.1 の表の行)。
//! - 記録の整合 ([`integrity_check`])。ジャーナルは、データ根のものを読むだけで DB の写しと比べる。
//! - 導出のし直しの照合 ([`derive_check`])。
//! - 変わった分だけ読む突き合わせの照合 ([`keys_check`]。v0.6 の根)。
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

use evorag_store::lock::{DataRootLock, LockError};
use evorag_store::temp_copy::{CopyKind, TempCopyDir};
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

/// 変わった分だけ読む突き合わせの照合の、側 1 つ (区切りの鍵か単位の鍵) の結果 (03 §10.1、04 §5.5 の「守り」)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeysSide {
    /// v0.5 の形式の根 (`index.changed` が無い。調べない)。
    NotApplicable,
    /// 次の突き合わせは全件を読む ((c)。比べない)。
    Full,
    /// 鍵を求められない (導出が今の入力で済んでいない・鍵が使えない・読めない指示か単位がある)。
    Unavailable,
    /// (a)・(b): 並び (`pending` 件) に無い `compared` 件を比べた結果。
    Compared {
        pending: usize,
        compared: usize,
        /// 全件にだけある。
        missing: usize,
        /// ファイルにだけある。
        extra: usize,
        /// 指紋が違う。
        differ: usize,
    },
}

impl KeysSide {
    /// 食い違いがあるか。
    #[must_use]
    pub fn mismatched(&self) -> bool {
        matches!(self, Self::Compared { missing, extra, differ, .. } if missing + extra + differ > 0)
    }
}

/// 変わった分だけ読む突き合わせの照合の結果 (区切りの鍵と単位の鍵)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeysCheck {
    pub segments: KeysSide,
    pub units: KeysSide,
}

impl KeysCheck {
    pub(crate) fn unavailable() -> Self {
        Self {
            segments: KeysSide::Unavailable,
            units: KeysSide::Unavailable,
        }
    }

    /// 食い違いがあるか。
    #[must_use]
    pub fn mismatched(&self) -> bool {
        self.segments.mismatched() || self.units.mismatched()
    }
}

/// 変わった分だけ読む突き合わせの照合 (03 §10.1 の「変わった分だけ読む突き合わせの照合」)。索引の指紋のファイルは
/// データ根のものを読むだけ。llama-server に繋がず、何も書かない。
#[must_use]
pub fn keys_check(
    copy: &RootCopy,
    lang: PromptLanguage,
    memory_role_configured: bool,
) -> KeysCheck {
    crate::ledgers::derive::deep_keys_check(
        copy.store(),
        &copy.source,
        lang,
        memory_role_configured,
    )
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
    /// 写しのフォルダのパス (`_scratch` のもの)。
    dir: PathBuf,
    /// 写しの元のデータ根 (ジャーナル・索引・退避を読むだけで調べる)。
    source: PathBuf,
    /// 写しをストアとして開く前の `journal.last_seq` (無ければ 0)。ストアとして開くと、写しの側でジャーナルの印を
    /// 書いて値が変わるため、開く前に読んでおく。`meta` を読めなければ `None`。
    journal_seq: Option<u64>,
    /// 写しのフォルダ。ストアを閉じた後に落ちて、フォルダを消す (残りの片付けは 03 §2.3)。
    _scratch: TempCopyDir,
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
        // 写しは会話を含むので、ほかの利用者が読めないフォルダとファイルにする。
        // データ根の中には置かない (TempCopyDir が確かめる)。
        let scratch = TempCopyDir::create(CopyKind::Deep, data_root)?;
        let mut out = Self {
            store: None,
            dir: scratch.path().to_path_buf(),
            source: data_root.to_path_buf(),
            journal_seq: None,
            _scratch: scratch,
            _lock: lock,
        };
        let root = out.dir.join("root");
        fsutil::create_private_dir_new(&root)?;
        let copy = root.join(DB_FILE);
        fsutil::prepare_private_file(&copy)?;
        std::fs::copy(&file, &copy)?;
        let copied = evorag_store::inspect::copy_meta(&copy);
        out.journal_seq = copied.as_ref().map(|m| {
            m.get(meta::JOURNAL_LAST_SEQ)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0)
        });
        let clock = Arc::new(SystemClock);
        // 写しは記録した形式の版のまま開く (`0.5` の根は `0.5` の種類で開いて移さず、規則 12 も当てない、03 §10.1)。
        let v05 = copied
            .as_ref()
            .and_then(|m| m.get(meta::FORMAT_VERSION))
            .is_some_and(|v| v == evorag_store::FORMAT_V05);
        let (kinds, plan) = if v05 {
            evorag_memory::v05_root()
        } else {
            evorag_memory::v06_root()
        };
        let (store, _) = Store::open_as_found(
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
        // ストアを先に閉じる。フォルダは、この後に落ちる `_scratch` が消す。
        drop(self.store.take());
    }
}
