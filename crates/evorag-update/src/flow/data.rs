//! `rollback` のデータの案内 (12 §7.2 の rollback の 3): 戻す版が、データ根の DB を書けるか・読めるか。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use evorag_store::inspect::{self, DbState};
use evorag_store::lock::DataRootLock;
use evorag_store::reset::ImportSource;
use evorag_store::restore::{self, BackupKind};
use evorag_store::root_probe::{self, MetaRead, Repair};
use evorag_store::version::Version as FormatVersion;
use evorag_store::{meta, migrate};

/// 探す移行の前の退避の世代の数 (新しいものから、03 §7.2)。
const PRE_OP_SHOWN: usize = 3;

/// 戻す版と、データ根の DB の形式の比べ。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DataVerdict {
    /// データ根か DB が無く、移行や compact の跡も無い (案内することは無い)。
    NoData,
    /// 戻した版でそのまま使える (`format.min_write` 以上)。
    Usable,
    /// 戻した版は読むだけで起動する (`min_read` 以上、`min_write` 未満)。書けるようにするには、移行の前の
    /// 退避から戻す。
    ReadOnly {
        /// 戻す版の DB の形式の版。
        format: String,
        /// DB の `format.min_write`。
        min_write: String,
    },
    /// 戻した版では開けない (`min_read` 未満)。移行の前の退避から戻す必要がある。
    Unopenable {
        /// 戻す版の DB の形式の版。
        format: String,
        /// DB の `format.min_read`。
        min_read: String,
    },
    /// v0.5 の `import-v04` で作った根 (`meta` の `import.source` を読める根) で、戻した版では開けない
    /// (`min_read` 未満。12 §7.2 の rollback の 3 の「v0.5 の根から v0.4 へ戻すとき」)。在り場所で移行して
    /// いないので移行の前の退避は無く、代わりに取り込みの前の古い根を案内する。
    Imported {
        /// 戻す版の DB の形式の版。
        format: String,
        /// DB の `format.min_read`。
        min_read: String,
        /// 取り込みの前の古い根の様子 (`meta` の `import.old_root`)。
        old_root: ImportedOldRoot,
    },
    /// 戻す版の形式の版、または DB の形式の版が分からない (DB が読めない、DB が無いのに移行や compact の
    /// 跡がある、を含む)。一般の案内を示す。
    Unknown,
}

/// `import-v04` の取り込みの前の古い根 (`<名前>-v0.4-<日時>`) の様子 (03 §3.1.1 の `import.old_root`)。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ImportedOldRoot {
    /// 残っている (`kept`)。v0.4 で `--data-root` を指せば開ける。`path` は古い根の今の場所
    /// ([`ImportSource::old_root`]。今の根の親のフォルダと、記録した名前から求める)。
    Kept {
        /// 古い根の場所。
        path: PathBuf,
    },
    /// 処分した (`disposed:<時刻>`)。v0.4 では会話を開けない。
    Disposed,
    /// 値が無い・知らない値で、残っているかが分からない。`path` は [`ImportedOldRoot::Kept`] と同じく求めた場所。
    Unknown {
        /// 古い根があるはずの場所。
        path: PathBuf,
    },
}

/// `rollback` のデータの案内。入れ替えの前に求め、入れ替えの後に示す。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DataGuidance {
    /// 比べた結果。
    pub verdict: DataVerdict,
    /// 移行の前の退避 (新しいものから 3 世代)。戻す必要があるか、分からないときだけ探す。
    pub pre_op_backups: Vec<PathBuf>,
    /// 設定の移行で残した写し (03 §12.3) のうち、今の `config.toml` の形式の版 `V` より小さい版 `N` の
    /// `config.toml.bak-v<N>` で、`N` がいちばん大きいもの。DB の案内に関わらず示す。設定の形式の版が
    /// 変わっていない (そういう写しが無い) ときは `None`。
    pub config_backup: Option<PathBuf>,
    /// データ根の DB が修復の要る状態か壊れていて、データ根の外の写しを修復しても `meta` を読めなかった (v0.6、
    /// 12 §7.2 の #352)。v0.5 より古い版 (か形式の版の分からない版) へ戻すときだけ立てる: 取り込みで作った根か
    /// (古い根の場所) を見分けられなかったことを、一般の案内に添える。
    pub unidentified: bool,
}

impl DataGuidance {
    /// 試験のための案内 (evorag-update の外の試験が、表示を確かめるために作る)。
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn for_test(
        verdict: DataVerdict,
        pre_op_backups: Vec<PathBuf>,
        config_backup: Option<PathBuf>,
    ) -> Self {
        Self {
            verdict,
            pre_op_backups,
            config_backup,
            unidentified: false,
        }
    }

    /// 試験のための案内に、取り込みで作った根かを見分けられなかった印 ([`DataGuidance::unidentified`]) を付ける。
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn with_unidentified(mut self) -> Self {
        self.unidentified = true;
        self
    }

    /// 戻した後に、移行の前の退避から戻す必要がある (か、ありうる) か。取り込みで作った根
    /// ([`DataVerdict::Imported`]) は、移行の前の退避が無いので当たらない (古い根を案内する)。
    #[must_use]
    pub const fn needs_restore(&self) -> bool {
        matches!(
            self.verdict,
            DataVerdict::ReadOnly { .. } | DataVerdict::Unopenable { .. } | DataVerdict::Unknown
        )
    }
}

/// 設定のファイルと、その形式の版 (`version`。書いていなければ 0)。
#[derive(Debug, Clone, Copy)]
pub(crate) struct ConfigFile<'a> {
    pub path: &'a Path,
    pub version: u32,
}

/// 戻す版の DB の形式の版 `prev_format` と、データ根の DB の `format.min_read`・`format.min_write` を
/// 比べる。DB は `lock` を持ったまま、読むだけで開く。`lock` が無いのはデータ根が無いとき。
pub(crate) fn guidance(
    lock: Option<&DataRootLock>,
    data_root: &Path,
    backup_dir: Option<&Path>,
    config: Option<ConfigFile<'_>>,
    prev_format: Option<&str>,
) -> DataGuidance {
    let mut unidentified = false;
    let verdict = lock.map_or(DataVerdict::NoData, |lock| {
        let (state, meta) = inspect::read_meta_locked(lock);
        let opened = |meta: &BTreeMap<String, String>| {
            imported(
                compare(
                    prev_format,
                    meta.get(meta::FORMAT_MIN_READ).map(String::as_str),
                    meta.get(meta::FORMAT_MIN_WRITE).map(String::as_str),
                ),
                meta,
                data_root,
            )
        };
        match state {
            // DB が無くても、移行や compact の跡があれば、元の記録が跡の側にありうる (03 §12.1)。
            DbState::Missing if migrate::leftover(data_root).is_some() => DataVerdict::Unknown,
            DbState::Missing => DataVerdict::NoData,
            DbState::Opened => opened(&meta),
            // 修復の要る DB (クラッシュの直後) は、データ根の外の一時の場所へ写して修復し、写しの `meta` を読む
            // (03 §8 の見分け方の (2)。データ根の DB は書き換えない。v0.6、12 §7.2 の #352)。読めなければ一般の案内。
            DbState::NeedsRepair(_) | DbState::Unreadable(_) | DbState::Crashed => {
                match root_probe::read_meta_probed(data_root, Repair::Copy) {
                    MetaRead::Readable { meta, .. } => opened(&meta),
                    _ => {
                        unidentified = before_v05(prev_format);
                        DataVerdict::Unknown
                    }
                }
            }
        }
    });
    let mut out = DataGuidance {
        verdict,
        pre_op_backups: Vec::new(),
        config_backup: config.and_then(|c| config_backup(c.path, c.version)),
        unidentified,
    };
    if out.needs_restore() {
        out.pre_op_backups = restore::list_backups(data_root, backup_dir)
            .into_iter()
            .filter(|b| b.kind == BackupKind::PreOp)
            .take(PRE_OP_SHOWN)
            .map(|b| b.dir)
            .collect();
    }
    out
}

/// v0.5 の根から v0.4 へ戻すとき (12 §7.2 の rollback の 3): 戻した版で開けない根が `import-v04` で作った根
/// (`import.source` を読める根) なら、移行の前の退避の案内の代わりに、`import.old_root` で古い根を案内する。
/// 取り込みで作った根でなければ、`min_read` 未満の案内 (`verdict`) のまま。データ根には何も書かない (`meta` は
/// 読むだけで開いて読んだもの。古い根の場所を求めるのにファイルの有無を見るだけ)。
fn imported(verdict: DataVerdict, m: &BTreeMap<String, String>, data_root: &Path) -> DataVerdict {
    let DataVerdict::Unopenable { format, min_read } = verdict else {
        return verdict;
    };
    let Some(source) = m
        .get(meta::IMPORT_SOURCE)
        .and_then(|s| ImportSource::parse(s))
    else {
        return DataVerdict::Unopenable { format, min_read };
    };
    let path = source.old_root(data_root);
    let old_root = match m.get(meta::IMPORT_OLD_ROOT).map(String::as_str) {
        Some(meta::IMPORT_OLD_ROOT_KEPT) => ImportedOldRoot::Kept { path },
        Some(v) if v.starts_with(meta::IMPORT_OLD_ROOT_DISPOSED) => ImportedOldRoot::Disposed,
        _ => ImportedOldRoot::Unknown { path },
    };
    DataVerdict::Imported {
        format,
        min_read,
        old_root,
    }
}

/// 戻す版の DB の形式の版 `prev_format` が v0.5 より古いか、分からない (取り込みで作った根なら、戻した版で開けない)。
fn before_v05(prev_format: Option<&str>) -> bool {
    prev_format.is_none_or(|f| f.parse::<FormatVersion>().is_err() || root_probe::older_than_v05(f))
}

/// 形式の版を比べる (03 §4 の規則 6)。どれかが無い・読めなければ [`DataVerdict::Unknown`]。
pub(crate) fn compare(
    prev_format: Option<&str>,
    min_read: Option<&str>,
    min_write: Option<&str>,
) -> DataVerdict {
    let parse = |s: Option<&str>| s.and_then(|s| s.parse::<FormatVersion>().ok());
    let (Some(prev), Some(read), Some(write)) =
        (parse(prev_format), parse(min_read), parse(min_write))
    else {
        return DataVerdict::Unknown;
    };
    let format = prev_format.unwrap_or_default().to_owned();
    if prev >= write {
        DataVerdict::Usable
    } else if prev >= read {
        DataVerdict::ReadOnly {
            format,
            min_write: min_write.unwrap_or_default().to_owned(),
        }
    } else {
        DataVerdict::Unopenable {
            format,
            min_read: min_read.unwrap_or_default().to_owned(),
        }
    }
}

/// `config.toml` と同じフォルダの `config.toml.bak-v<N>` のうち、`N` が `version` より小さく、いちばん
/// 大きいもの。
fn config_backup(config_file: &Path, version: u32) -> Option<PathBuf> {
    let (dir, name) = (config_file.parent()?, config_file.file_name()?);
    let prefix = format!("{}.bak-v", name.to_string_lossy());
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| {
            let n = e
                .file_name()
                .to_str()?
                .strip_prefix(&prefix)
                .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))?
                .parse::<u32>()
                .ok()?;
            (n < version).then(|| (n, e.path()))
        })
        .max_by_key(|(n, _)| *n)
        .map(|(_, path)| path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_are_compared_with_min_read_and_min_write() {
        assert_eq!(
            compare(Some("0.3"), Some("0.1"), Some("0.1")),
            DataVerdict::Usable
        );
        assert_eq!(
            compare(Some("0.2"), Some("0.1"), Some("0.3")),
            DataVerdict::ReadOnly {
                format: "0.2".into(),
                min_write: "0.3".into()
            }
        );
        assert_eq!(
            compare(Some("0.1"), Some("0.2"), Some("0.3")),
            DataVerdict::Unopenable {
                format: "0.1".into(),
                min_read: "0.2".into()
            }
        );
        assert_eq!(
            compare(Some("0.3"), Some("0.3"), Some("0.3")),
            DataVerdict::Usable
        );
        for (p, r, w) in [
            (None, Some("0.1"), Some("0.1")),
            (Some("0.2"), None, Some("0.1")),
            (Some("0.2"), Some("0.1"), None),
            (Some("x"), Some("0.1"), Some("0.1")),
        ] {
            assert_eq!(compare(p, r, w), DataVerdict::Unknown, "{p:?} {r:?} {w:?}");
        }
    }

    #[test]
    fn the_config_backup_is_the_newest_older_than_the_current_version() {
        let dir = evorag_store::testutil::TempDir::new("update-config-bak");
        let config = dir.path().join("config.toml");
        for name in [
            "config.toml",
            "config.toml.bak-v0",
            "config.toml.bak-v1",
            "config.toml.bak-v2",
            "config.toml.bak-v10",
            "config.toml.bak-vx",
            "config.toml.bak-v",
            "other.toml.bak-v1",
        ] {
            std::fs::write(dir.path().join(name), "x").expect("write");
        }
        // 今の版が 2 なら、2 より小さい中でいちばん大きい 1。
        assert_eq!(
            config_backup(&config, 2),
            Some(dir.path().join("config.toml.bak-v1"))
        );
        assert_eq!(
            config_backup(&config, 11),
            Some(dir.path().join("config.toml.bak-v10"))
        );
        // 版が変わっていない (今の版より小さい写しが無い) ときは示さない。
        assert_eq!(config_backup(&config, 0), None);
        let empty = evorag_store::testutil::TempDir::new("update-config-bak-none");
        assert_eq!(config_backup(&empty.path().join("config.toml"), 1), None);
    }

    /// 古い根を案内するのは、戻した版で開けない (`min_read` 未満)、`import.source` を読める根だけ。
    /// `import.old_root` の知らない値は「分からない」(`kept` とも `disposed` ともしない)。
    #[test]
    fn only_an_unopenable_imported_root_points_at_the_old_root() {
        let root = Path::new("parent").join("data");
        let source = serde_json::json!({
            "v": 1, "data_root_id": "x", "path": "data-v0.4-20261201T000000Z",
            "imported_at": 0, "evorag": "0.5.0", "journal_last_seq": 0, "files": 0,
            "files_sha256": "",
        })
        .to_string();
        let m = |source: &str, old_root: &str| {
            BTreeMap::from([
                (meta::IMPORT_SOURCE.to_owned(), source.to_owned()),
                (meta::IMPORT_OLD_ROOT.to_owned(), old_root.to_owned()),
            ])
        };
        let unopenable = || DataVerdict::Unopenable {
            format: "0.3".into(),
            min_read: "0.5".into(),
        };
        let old = std::path::absolute(&root)
            .expect("absolute")
            .with_file_name("data-v0.4-20261201T000000Z");
        for (value, expected) in [
            ("kept", ImportedOldRoot::Kept { path: old.clone() }),
            ("disposed:1", ImportedOldRoot::Disposed),
            ("other", ImportedOldRoot::Unknown { path: old.clone() }),
        ] {
            assert_eq!(
                imported(unopenable(), &m(&source, value), &root),
                DataVerdict::Imported {
                    format: "0.3".into(),
                    min_read: "0.5".into(),
                    old_root: expected,
                },
                "{value}"
            );
        }
        // `import.source` が無い・読めない根は、`min_read` 未満の案内のまま。
        assert_eq!(
            imported(unopenable(), &BTreeMap::new(), &root),
            unopenable()
        );
        assert_eq!(
            imported(unopenable(), &m("{}", "kept"), &root),
            unopenable()
        );
        // 戻した版で開ける根には、古い根を案内しない。
        assert_eq!(
            imported(DataVerdict::Usable, &m(&source, "kept"), &root),
            DataVerdict::Usable
        );
    }

    /// 取り込みで作った根の DB が修復の要る状態 (クラッシュの直後) でも、データ根の外の写しを修復して `meta` を読み、
    /// 古い根を案内する。データ根の DB は書き換えない。写しを直しても読めなければ一般の案内にし、v0.5 より古い版へ
    /// 戻すときだけ、見分けられなかったことを添える。
    ///
    /// verifies: 12 §7.2 (v0.5 の根から v0.4 へ戻すとき、修復の要る DB) (#352)
    #[test]
    fn an_imported_root_that_needs_a_repair_still_points_at_the_old_root() {
        let dir = evorag_store::testutil::TempDir::new("update-guidance-repair");
        let root = dir.path().join("data");
        evorag_store::fsutil::create_private_dir(&root).expect("mkdir");
        let source = serde_json::json!({
            "v": 1, "data_root_id": "x", "path": "data-v0.4-20261201T000000Z",
            "imported_at": 0, "evorag": "0.5.0", "journal_last_seq": 0, "files": 0,
            "files_sha256": "",
        })
        .to_string();
        for (key, value) in [
            (meta::FORMAT_VERSION, "0.5"),
            (meta::FORMAT_MIN_READ, "0.5"),
            (meta::FORMAT_MIN_WRITE, "0.5"),
            (meta::IMPORT_SOURCE, source.as_str()),
            (meta::IMPORT_OLD_ROOT, meta::IMPORT_OLD_ROOT_KEPT),
        ] {
            evorag_store::testutil::raw_set_meta(&root, key, value);
        }
        let db = root.join(evorag_store::DB_FILE);
        let mut bytes = std::fs::read(&db).expect("read");
        // redb の頭の、修復の要る印 (正しく閉じずに終わった DB)。
        bytes[9] |= 2;
        std::fs::write(&db, &bytes).expect("write");
        let lock = DataRootLock::acquire(&root).expect("lock");
        assert!(matches!(
            inspect::read_meta_locked(&lock).0,
            DbState::NeedsRepair(_) | DbState::Unreadable(_)
        ));
        let old = std::path::absolute(&root)
            .expect("absolute")
            .with_file_name("data-v0.4-20261201T000000Z");
        let g = guidance(Some(&lock), &root, None, None, Some("0.4"));
        assert_eq!(
            g.verdict,
            DataVerdict::Imported {
                format: "0.4".into(),
                min_read: "0.5".into(),
                old_root: ImportedOldRoot::Kept { path: old },
            }
        );
        assert!(!g.unidentified && !g.needs_restore());
        assert_eq!(
            std::fs::read(&db).expect("read"),
            bytes,
            "the original is unchanged"
        );

        // 写しを直しても読めない DB: 一般の案内に、見分けられなかったことを添える (v0.5 より古い版へ戻すときだけ)。
        let garbage = vec![7u8; 40_000];
        std::fs::write(&db, &garbage).expect("damage");
        let g = guidance(Some(&lock), &root, None, None, Some("0.4"));
        assert_eq!(g.verdict, DataVerdict::Unknown);
        assert!(g.unidentified && g.needs_restore());
        let g = guidance(Some(&lock), &root, None, None, Some("0.5"));
        assert_eq!(g.verdict, DataVerdict::Unknown);
        assert!(!g.unidentified);
        assert_eq!(std::fs::read(&db).expect("read"), garbage);
    }

    /// DB が無くても、移行の跡があれば「分からない」と案内する (「データが無い」とは言わない)。
    #[test]
    fn a_missing_db_with_migration_leftovers_is_unknown() {
        let dir = evorag_store::testutil::TempDir::new("update-guidance-leftover");
        let root = dir.path().join("data");
        evorag_store::fsutil::create_private_dir(&root).expect("mkdir");
        let lock = DataRootLock::acquire(&root).expect("lock");
        let g = guidance(Some(&lock), &root, None, None, Some("0.3"));
        assert_eq!(g.verdict, DataVerdict::NoData);
        assert!(!g.needs_restore());
        std::fs::write(root.join("evorag.redb.pre-migration"), b"x").expect("leftover");
        let g = guidance(Some(&lock), &root, None, None, Some("0.3"));
        assert_eq!(g.verdict, DataVerdict::Unknown);
        assert!(g.needs_restore());
        // データ根が無ければ (ロックが無ければ) データは無い。
        let g = guidance(None, &dir.path().join("none"), None, None, Some("0.3"));
        assert_eq!(g.verdict, DataVerdict::NoData);
    }
}
