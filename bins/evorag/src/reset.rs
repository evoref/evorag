//! `evorag reset [--old] [--yes]` (03 §10.2、07 §5、FR-218)。
//!
//! 今のデータ根 (`--old` では、`import-v04` の後の古い根) を丸ごと消す。消す範囲と、元に戻せないことを示して
//! 確かめてから消す (`--yes` で省く)。`--old` で、取り込みの後に古い根へ v0.4 で記録を足していれば、
//! 増えた行の数 (数えられなければ `discard`) を打たせて重ねて確かめる。今の根に無い会話が古い根にだけあるときも、その
//! 件数を (両方なら合わせた数を) 打たせる。どちらも `--yes` でも省かない (03 §10.2)。手順は `evorag_store::reset`
//! (TUI の処分の操作と同じ関数)。
//!
//! 終了コード: 0 消し終えた。1 確認で y 以外を答えた・対象が条件に合わない・消せないファイルが残った。2 ロックが
//! 取れない (改名の隙にほかのプロセスが開いたときを含む)。

use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use evorag_memory::{DirectiveBody, DirectiveOp, KIND_DIRECTIVE};
use evorag_store::lock::{DataRootLock, LockError};
use evorag_store::migrate::FormatPlan;
use evorag_store::reset::{
    Done, HasAnyRecord, ImportSource, LackedRecords, LeftoverOf, MarkError, Prepared, ResetError,
    ResetOptions, Target, deleting_leftovers, excluded_records, has_any_record, lacked_records,
    prepare, read_records, shown_names,
};
use evorag_store::root_probe::{
    JournalMark, MetaRead, Repair, RootProbe, probe_root, read_meta_probed,
};
use evorag_store::root_rename::RenameRootError;
use evorag_store::{DB_FILE, OpenOptions, Store, WriteOp, WriteRequest, Writer, meta};
use evorag_tui::catalog::Catalog;
use evorag_types::api::{OldRootAdded, OldRootLines};
use evorag_types::{Clock, MessageKey, UuidV7Gen};

/// `evorag reset` に要る場所。
pub(crate) struct Places<'a> {
    /// 今のデータ根 (`--data-root`・`storage.data_root`・既定の順)。
    pub data_root: &'a Path,
    /// 設定 `storage.backup_dir`。
    pub backup_dir: Option<&'a Path>,
    /// 消さずに残すもの (設定のファイル・状態のフォルダ)。
    pub keep: &'a [&'a Path],
}

/// `evorag reset [--old] [--yes]` を行う。
pub(crate) fn run(
    catalog: &Catalog,
    places: &Places<'_>,
    old: bool,
    yes: bool,
    clock: Arc<dyn Clock>,
) -> ExitCode {
    if old {
        run_old(catalog, places, yes, clock)
    } else {
        run_current(catalog, places, yes, clock)
    }
}

fn path(p: &Path) -> String {
    p.display().to_string()
}

/// 今のデータ根を消す。
fn run_current(
    catalog: &Catalog,
    places: &Places<'_>,
    yes: bool,
    clock: Arc<dyn Clock>,
) -> ExitCode {
    let opts = ResetOptions {
        target: Target::Current(places.data_root),
        backup_dir: places.backup_dir,
        keep: places.keep,
        now_ms: clock.now().as_millis(),
    };
    let prepared = match prepare(&opts) {
        Ok(p) => p,
        Err(e) => return failed(catalog, &e, CURRENT),
    };
    let mut lines = plan_lines(catalog, &prepared, false);
    // 前の evorag が正しく閉じていない (消す前に知っておけるように)。
    if prepared.target_unclean() {
        lines.push(catalog.with(
            MessageKey::ResetAskUnclean,
            &[("path", &path(prepared.target()))],
        ));
    }
    // 消しかけの続きを消すときも、今の根を消すことを明示する (03 §10.2 の「案内のコマンド」)。
    if prepared.target_exists() && prepared.leftovers().next().is_some() {
        lines.push(catalog.with(
            MessageKey::ResetAskAlsoRoot,
            &[("path", &path(prepared.target()))],
        ));
    }
    // 古い根の消しかけは、この操作では消えない (`--old` で消す)。
    for (p, _) in deleting_leftovers(places.data_root)
        .iter()
        .filter(|(_, of)| *of == LeftoverOf::Old)
    {
        lines.push(catalog.with(
            MessageKey::ResetAskOldLeftoverNotHere,
            &[("path", &path(p))],
        ));
    }
    // 取り込みの前の古い根が残っていれば、そのパスを示し、先に消すことを勧める (03 §10.2 の「確認」)。
    if let Some(m) = prepared.target_meta()
        && let Some(kept) = kept_old_root(prepared.target(), m)
    {
        lines.push(catalog.with(MessageKey::ResetAskKeptOld, &[("path", &path(&kept))]));
    }
    if !confirm(catalog, lines, yes) {
        return declined(catalog);
    }
    let target = prepared.target().to_path_buf();
    match prepared.run(&mut |_| Ok(())) {
        Ok(done) => finished(catalog, &done, CURRENT, || {
            catalog.with(
                MessageKey::ResetDone,
                &[
                    ("path", &path(&target)),
                    ("backups", &done.backups_removed.to_string()),
                ],
            )
        }),
        Err(e) => failed(catalog, &e, CURRENT),
    }
}

/// 案内に示すコマンド (03 §10.2 の「案内のコマンド」。古い根の残りに `--old` なしを打つと、今の根を消すため)。
const CURRENT: &str = "evorag reset";
const OLD: &str = "evorag reset --old";

/// 今の根 `root` の `meta` (`m`) の `import.old_root` が `kept` なら、残っている古い根のパス (あるときだけ)。
fn kept_old_root(root: &Path, m: &BTreeMap<String, String>) -> Option<std::path::PathBuf> {
    if m.get(meta::IMPORT_OLD_ROOT).map(String::as_str) != Some(meta::IMPORT_OLD_ROOT_KEPT) {
        return None;
    }
    let old = ImportSource::parse(m.get(meta::IMPORT_SOURCE)?)?.old_root(root);
    std::fs::symlink_metadata(&old).is_ok().then_some(old)
}

/// `import-v04` の後の古い根を消す。今の根のロックを持ったまま行い、消し終えたら今の根の `import.old_root` を
/// `disposed:<時刻>` にする (DB とジャーナル)。
fn run_old(catalog: &Catalog, places: &Places<'_>, yes: bool, clock: Arc<dyn Clock>) -> ExitCode {
    let root = places.data_root;
    let not_imported = || {
        crate::fail(
            catalog,
            1,
            MessageKey::ResetNotImported,
            &[("root", &path(root))],
        )
    };
    let current_unclean = || {
        crate::fail(
            catalog,
            1,
            MessageKey::ResetCurrentUnclean,
            &[("root", &path(root))],
        )
    };
    // DB を失った v0.5 の根 (ジャーナルに印がある) を、取り込みで作った根でないとは示さない (03 §10.2)。
    let no_database = || match probe_root(root) {
        Ok(RootProbe::NoDatabase {
            journal: JournalMark::V05,
        }) => current_unclean(),
        _ => not_imported(),
    };
    // DB の無いフォルダには、ロックのファイルも作らない。
    if !root.join(DB_FILE).is_file() {
        return no_database();
    }
    let lock = match DataRootLock::acquire(root) {
        Ok(l) => l,
        Err(LockError::InUse { pid }) => return crate::data_root_in_use(catalog, root, pid),
        Err(e) => {
            return crate::fail(
                catalog,
                2,
                MessageKey::CliDataRootUnusable,
                &[("detail", &e.to_string())],
            );
        }
    };
    // 正しく閉じていない今の根はその場で修復せず、取り込みで作った根でないともみなさない (03 §10.2)。
    let m = match read_meta_probed(root, Repair::No) {
        MetaRead::Readable { meta, .. } => meta,
        MetaRead::NoDatabase => return no_database(),
        MetaRead::InUse => {
            return failed(
                catalog,
                &ResetError::DbInUse {
                    path: root.to_path_buf(),
                },
                OLD,
            );
        }
        MetaRead::NeedsRepair
        | MetaRead::Unreadable
        | MetaRead::Crashed
        | MetaRead::CannotCopy(_) => return current_unclean(),
    };
    let Some(source) = m
        .get(meta::IMPORT_SOURCE)
        .and_then(|s| ImportSource::parse(s))
    else {
        return not_imported();
    };
    if m.get(meta::IMPORT_OLD_ROOT)
        .is_some_and(|v| v.starts_with(meta::IMPORT_OLD_ROOT_DISPOSED))
    {
        return crate::fail(catalog, 1, MessageKey::ResetAlreadyDisposed, &[]);
    }
    // 照合を終えていない取り込みの根 (`import.source` があって `import.report` が無い) を正として、古い根を消さない。
    let Some(report) = m.get(meta::IMPORT_REPORT) else {
        return crate::fail(
            catalog,
            1,
            MessageKey::ResetImportUnfinished,
            &[("root", &path(root))],
        );
    };
    let excluded = excluded_turns(report);
    let excluded_ids = excluded_records(report);
    let unreadable = || failed(catalog, &unreadable_root(root), OLD);
    // 数えられないのを 0 件とみなさない。
    let Ok(forgets) = forgets_after_import(root) else {
        return unreadable();
    };
    let old_root = source.old_root(root);
    let now_ms = clock.now().as_millis();
    let has = |wanted: &_| has_any_record(root, wanted);
    let lacks = |wanted: &_| lacked_records(root, wanted);
    let opts = |discard_added: Option<OldRootAdded>| ResetOptions {
        target: Target::Old {
            current_root: root,
            source: &source,
            current_has: HasAnyRecord(&has),
            current_lacks: LackedRecords(&lacks),
            excluded: &excluded_ids,
            discard_added,
        },
        backup_dir: places.backup_dir,
        keep: places.keep,
        now_ms,
    };
    // 取り込みの後に古い根へ記録を足していれば (手順の (0))、その様子で確かめ直す。2 回目の確かめから消すまでは
    // 古い根のロックを持つので、確かめた後に増えない (1 回目との間に変われば、2 回目が断る)。
    let (prepared, added) = match prepare(&opts(None)) {
        Ok(p) => (p, None),
        Err(ResetError::OldRootChanged { added, .. }) => match prepare(&opts(Some(added))) {
            Ok(p) => (p, Some(added)),
            Err(e) => return failed_old(catalog, &e, &old_root, places),
        },
        Err(e) => return failed_old(catalog, &e, &old_root, places),
    };
    // 古い根も消しかけも見つからない (外の退避を消して、処分を記録するだけ)。
    let missing = prepared.nothing_found();
    let mut lines = plan_lines(catalog, &prepared, true);
    lines.push(catalog.with(
        MessageKey::ResetAskOldForgets,
        &[
            ("forgets", &forgets.to_string()),
            ("excluded", &excluded.to_string()),
        ],
    ));
    let confirmed = match added {
        None => {
            confirm(catalog, lines, yes)
                // 見つからない古い根の退避を消すことは、処分の記録と分けて確かめる (03 §10.2 の「古い根が無いとき」)。
                && (yes
                    || !missing
                    || prepared.outside_backups() == 0
                    || crate::ask_yes(&catalog.with(
                        MessageKey::ResetAskOldOutsideConfirm,
                        &[("count", &prepared.outside_backups().to_string())],
                    )))
        }
        Some(added) => {
            lines.extend(match added.lines {
                // 古い根にだけある会話だけ (下で足す)。
                OldRootLines::Count(0) => None,
                OldRootLines::NoDatabase => Some(catalog.key(MessageKey::ResetAskOldNoDatabase)),
                OldRootLines::MissingRoot => Some(catalog.key(MessageKey::ResetAskOldOutsideNewer)),
                OldRootLines::Count(_)
                | OldRootLines::WentBack
                | OldRootLines::NoJournal
                | OldRootLines::NewerBackup => Some(catalog.with(
                    MessageKey::ResetAskOldChanged,
                    &[("added", &catalog.old_root_added(&added))],
                )),
            });
            lines.extend(catalog.old_root_only_here(&added));
            confirm_added(catalog, lines, &added)
        }
    };
    if !confirmed {
        return declined(catalog);
    }
    // 今の根を開けないまま、古い根を消さない (古い根が、読める最後の写しのことがある)。
    let Ok(store) = without_panic(|| open_current(root, lock, clock)) else {
        return unreadable();
    };
    // 開くとジャーナルを取り込むので、確かめた数より失われていないかを調べ直す (03 §10.2 の「古い根にだけある会話」)。
    if let Err(e) = prepared.recheck_current(&store) {
        return failed_old(catalog, &e, &old_root, places);
    }
    let target = prepared.target().to_path_buf();
    let mut store = Some(store);
    let mut mark = |value: &str| -> Result<(), MarkError> {
        let store = store.take().ok_or("the disposal is recorded only once")?;
        without_panic(|| mark_disposed(store, value))
    };
    match prepared.run(&mut mark) {
        Ok(done) => finished(catalog, &done, OLD, || {
            catalog.with(
                if missing {
                    MessageKey::ResetDoneOldMissing
                } else {
                    MessageKey::ResetDoneOld
                },
                &[
                    ("path", &path(&target)),
                    ("backups", &done.backups_removed.to_string()),
                ],
            )
        }),
        Err(e) => failed_old(catalog, &e, &old_root, places),
    }
}

/// [`failed`] と同じ。古い根の側の理由なら、次にすることも示す (03 §10.2 の「古い根の読み方」)。
fn failed_old(catalog: &Catalog, e: &ResetError, old_root: &Path, places: &Places<'_>) -> ExitCode {
    let code = failed(catalog, e, OLD);
    for m in evorag_core::old_root_next_steps(e, old_root, places.backup_dir) {
        eprintln!("{}", catalog.message(&m));
    }
    code
}

fn unreadable_root(root: &Path) -> ResetError {
    ResetError::DbUnreadable {
        path: root.to_path_buf(),
    }
}

/// 今の根の DB が壊れていて redb が panic したら、誤りにする (書き手のスレッドの分も含めて、panic の文は出さない)。
fn without_panic<T>(f: impl FnOnce() -> Result<T, MarkError>) -> Result<T, MarkError> {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    std::panic::set_hook(prev);
    out.unwrap_or_else(|_| Err("the database of the current data root is damaged".into()))
}

/// 今の根 `root` を、持っているロック `lock` のまま v0.5 の根として開く。
fn open_current(
    root: &Path,
    lock: DataRootLock,
    clock: Arc<dyn Clock>,
) -> Result<Store, MarkError> {
    let opts = OpenOptions {
        data_root: root.to_path_buf(),
        evorag_version: env!("CARGO_PKG_VERSION").to_owned(),
        kinds: evorag_memory::kinds_v05(),
        clock: clock.clone(),
        ids: Arc::new(UuidV7Gen::new(clock)),
        config_file: None,
    };
    Ok(Store::open_locked_with(opts, FormatPlan::v05(), lock)?.0)
}

/// 開いた今の根 `store` の `import.old_root` を `value` にする (DB とジャーナルの両方、03 §3.1.1)。
fn mark_disposed(store: Store, value: &str) -> Result<(), MarkError> {
    let (writer, handle) = Writer::new(Arc::new(store))?;
    let thread = std::thread::spawn(move || writer.run());
    let written = handle.submit_wait(WriteRequest::conversation(vec![WriteOp::SetMetaLatest {
        key: meta::IMPORT_OLD_ROOT.into(),
        value: value.into(),
    }]));
    handle.shutdown();
    thread
        .join()
        .map_err(|_| "the writer thread stopped unexpectedly")?;
    written?;
    Ok(())
}

/// 取り込みの後に書いた忘れるの指示の数 (取り込みで写した指示を除く)。
fn forgets_after_import(root: &Path) -> std::io::Result<usize> {
    Ok(read_records(root, KIND_DIRECTIVE)?
        .iter()
        .filter_map(|env| env.body_as::<DirectiveBody>().ok())
        .filter(|b| !b.imported && b.op() == DirectiveOp::Forget)
        .count())
}

/// `import.report` の、取り込みで除いたターンの数。
fn excluded_turns(report: &str) -> usize {
    serde_json::from_str::<serde_json::Value>(report)
        .ok()
        .and_then(|v| {
            v.get("excluded")?.as_array().map(|a| {
                a.iter()
                    .filter(|e| e.get("kind").and_then(|k| k.as_str()) == Some("turn"))
                    .count()
            })
        })
        .unwrap_or(0)
}

/// 確認に示す、消す範囲の行。
fn plan_lines(catalog: &Catalog, p: &Prepared, old: bool) -> Vec<String> {
    let mut lines = Vec::new();
    let target = path(p.target());
    let backups = p.inside_backups().to_string();
    if p.target_exists() {
        let key = if old {
            MessageKey::ResetAskOldRoot
        } else {
            MessageKey::ResetAskRoot
        };
        lines.push(catalog.with(key, &[("path", &target), ("backups", &backups)]));
    } else if old && p.nothing_found() {
        lines.push(catalog.with(MessageKey::ResetAskOldMissing, &[("path", &target)]));
    }
    for l in p.leftovers() {
        lines.push(catalog.with(MessageKey::ResetAskLeftover, &[("path", &path(l))]));
    }
    // 中の退避は、別の根のものでも一緒に消える (03 §10.2 の「中の退避」)。
    let inside = p.inside_dbs();
    if inside.others > 0 {
        lines.push(catalog.with(
            MessageKey::ResetAskOldInside,
            &[
                ("count", &inside.count.to_string()),
                ("others", &inside.others.to_string()),
            ],
        ));
    }
    if let Some(dir) = p.backup_dir()
        && p.outside_backups() > 0
        && old
        && p.nothing_found()
    {
        let paths: Vec<String> = p.outside_backup_paths().map(path).collect();
        lines.push(catalog.with(
            MessageKey::ResetAskOldOutside,
            &[
                ("dir", &path(dir)),
                ("count", &paths.len().to_string()),
                ("paths", &shown_names(&paths)),
            ],
        ));
    } else if let Some(dir) = p.backup_dir()
        && p.outside_backups() > 0
    {
        lines.push(catalog.with(
            MessageKey::ResetAskBackups,
            &[
                ("dir", &path(dir)),
                ("count", &p.outside_backups().to_string()),
            ],
        ));
    }
    if inside.newer > 0 {
        lines.push(catalog.with(
            MessageKey::ResetAskOldNewerBackups,
            &[("count", &inside.newer.to_string())],
        ));
    }
    // 読めない退避は、どの根のものか分からないので消さない (03 §10.2 の「(2) の消す順と見分け」)。
    if let Some(line) = unreadable_line(
        catalog,
        MessageKey::ResetAskUnreadableBackups,
        p.unreadable_backups(),
    ) {
        lines.push(line);
    }
    lines
}

/// 読めない退避のパスと件数の行 (無ければ `None`)。
fn unreadable_line(
    catalog: &Catalog,
    key: MessageKey,
    backups: &[std::path::PathBuf],
) -> Option<String> {
    (!backups.is_empty()).then(|| {
        let paths: Vec<String> = backups.iter().map(|b| path(b)).collect();
        catalog.with(
            key,
            &[
                ("count", &backups.len().to_string()),
                ("paths", &paths.join("; ")),
            ],
        )
    })
}

/// 消す範囲と、元に戻せないことを示して確かめる (`yes` なら尋ねずに示すだけ、03 §10.2 の細目)。
fn confirm(catalog: &Catalog, mut lines: Vec<String>, yes: bool) -> bool {
    lines.push(catalog.key(MessageKey::ResetIrreversible));
    let text = lines.join("\n");
    if yes {
        eprintln!("{text}");
        return true;
    }
    crate::ask_yes(&format!(
        "{text}\n{}",
        catalog.key(MessageKey::ResetAskConfirm)
    ))
}

/// 取り込みの後に古い根へ足した記録 `added` も消すことを、語を打たせて確かめる (`--yes` でも省かない、03 §10.2 の
/// 「足した古い根」)。入力の終わり・違う入力は消さない。
fn confirm_added(catalog: &Catalog, mut lines: Vec<String>, added: &OldRootAdded) -> bool {
    use std::io::{BufRead, Write};
    lines.push(catalog.key(MessageKey::ResetIrreversible));
    lines.push(catalog.with(
        MessageKey::ResetAskOldChangedConfirm,
        &[("word", &added.confirm_word())],
    ));
    eprint!("{} ", lines.join("\n"));
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    match std::io::stdin().lock().read_line(&mut answer) {
        Ok(0) | Err(_) => false,
        Ok(_) => added.confirmed_by(&answer),
    }
}

fn declined(catalog: &Catalog) -> ExitCode {
    eprintln!("{}", catalog.key(MessageKey::ResetDeclined));
    ExitCode::from(1)
}

/// 消し終えた (0)。消せないものが残れば、残ったパスを示して 1。
fn finished(
    catalog: &Catalog,
    done: &Done,
    command: &str,
    message: impl FnOnce() -> String,
) -> ExitCode {
    // 読めない退避は消し残しに数えない (終了コードを変えない) が、パスと件数を示す。
    if let Some(line) = unreadable_line(
        catalog,
        MessageKey::ResetUnreadableBackups,
        &done.unreadable,
    ) {
        eprintln!("{line}");
    }
    if done.left.is_empty() {
        eprintln!("{}", message());
        return ExitCode::SUCCESS;
    }
    crate::fail(
        catalog,
        1,
        MessageKey::ResetLeft,
        &[("paths", &done.left.join("; ")), ("command", command)],
    )
}

/// 断った・止まった理由の文言 (何が起きたか・データは無事か・次に何をするか、NFR-604)。`command` は、続きを
/// 行うときに打つコマンド。
fn failed(catalog: &Catalog, e: &ResetError, command: &str) -> ExitCode {
    let code = e.exit_code();
    let say = |key: MessageKey, args: &[(&str, &str)]| crate::fail(catalog, code, key, args);
    match e {
        ResetError::NotDataRoot { path: p } => {
            say(MessageKey::ResetNotDataRoot, &[("path", &path(p))])
        }
        ResetError::IdMismatch { path: p } => {
            say(MessageKey::ResetIdMismatch, &[("path", &path(p))])
        }
        ResetError::Overlaps { path: p, other } => say(
            MessageKey::ResetOverlaps,
            &[("path", &path(p)), ("other", &path(other))],
        ),
        // 今の根は、リンクの先を --data-root で指せる。古い根では勧めない (03 §10.2 の「次にすること」)。
        ResetError::Link { path: p, .. } if command == CURRENT => {
            say(MessageKey::ResetLink, &[("path", &path(p))])
        }
        ResetError::Link { path: p, to } => {
            let to = to.as_deref().map_or_else(|| "?".to_owned(), path);
            say(MessageKey::ResetOldLink, &[("path", &path(p)), ("to", &to)])
        }
        ResetError::MountPoint { path: p } => {
            say(MessageKey::ResetMountPoint, &[("path", &path(p))])
        }
        ResetError::DbInUse { path: p } => say(MessageKey::ResetDbInUse, &[("path", &path(p))]),
        ResetError::DbNotCopied { path: p, reason } => say(
            MessageKey::ResetDbNotCopied,
            &[("path", &path(p)), ("detail", reason)],
        ),
        ResetError::OldRootForeign { path: p, names } => say(
            MessageKey::ResetOldForeign,
            &[
                ("path", &path(p)),
                ("count", &names.len().to_string()),
                ("names", &shown_names(names)),
            ],
        ),
        ResetError::OldRootUnconfirmed { path: p } => {
            say(MessageKey::ResetOldUnconfirmed, &[("path", &path(p))])
        }
        ResetError::ChangedAfterCheck { path: p, names } => say(
            MessageKey::ResetChangedAfterCheck,
            &[("path", &path(p)), ("names", &shown_names(names))],
        ),
        ResetError::OldRootChanged { added, .. } if added.lines == OldRootLines::NoDatabase => {
            say(MessageKey::ResetAskOldNoDatabase, &[])
        }
        ResetError::OldRootChanged { path: p, .. } => {
            say(MessageKey::ResetOldChanged, &[("path", &path(p))])
        }
        ResetError::DbUnreadable { path: p } => {
            say(MessageKey::ResetDbUnreadable, &[("path", &path(p))])
        }
        ResetError::UnknownLeftover { path: p } => {
            let code = say(MessageKey::ResetUnknownLeftover, &[("path", &path(p))]);
            // `--old` では、[`failed_old`] が次にすることを示す。
            if command == CURRENT {
                let next = MessageKey::ResetUnknownLeftoverNext;
                eprintln!("{}", catalog.with(next, &[("path", &path(p))]));
            }
            code
        }
        ResetError::Locked { path: p, pid } => crate::data_root_in_use(catalog, p, *pid),
        ResetError::Lock { error, .. } => say(
            MessageKey::CliDataRootUnusable,
            &[("detail", &error.to_string())],
        ),
        ResetError::Rename(RenameRootError::NotUndone { left, .. }) => say(
            MessageKey::ResetRenameNotUndone,
            &[
                ("left", &path(left)),
                ("detail", &e.to_string()),
                ("command", command),
            ],
        ),
        ResetError::ImportPending { path: p, new_root } => say(
            MessageKey::ResetImportPending,
            &[("root", &path(p)), ("new", &path(new_root))],
        ),
        ResetError::OldRootParentMissing { path: p } => {
            say(MessageKey::ResetOldParentMissing, &[("path", &path(p))])
        }
        ResetError::BackupDirInside {
            path: p,
            dir,
            backup: None,
        } => say(
            MessageKey::ResetBackupDirInsideOld,
            &[("path", &path(p)), ("dir", &path(dir))],
        ),
        ResetError::BackupDirInside {
            path: p,
            dir,
            backup: Some(backup),
        } => say(
            MessageKey::ResetBackupDirInside,
            &[
                ("path", &path(p)),
                ("dir", &path(dir)),
                ("backup", &path(backup)),
            ],
        ),
        ResetError::Rename(r) if r.is_lock() => {
            say(MessageKey::ResetRenameGap, &[("detail", &r.to_string())])
        }
        ResetError::Rename(r) => say(MessageKey::ResetRenameFailed, &[("detail", &r.to_string())]),
        ResetError::Mark(d) => say(MessageKey::ResetMarkFailed, &[("detail", d)]),
        other => say(MessageKey::CliError, &[("detail", &other.to_string())]),
    }
}

/// `evorag doctor` に示す、データ根の隣に残っている reset の消しかけのフォルダ。今の根のものと古い根のものを分け、
/// 続きを消すコマンドを示す (今の根のものには、今の根も一緒に消えることを添える、03 §10.2)。
pub(crate) fn leftover_lines(catalog: &Catalog, data_root: &Path) -> Vec<String> {
    deleting_leftovers(data_root)
        .iter()
        .map(|(p, of)| match of {
            LeftoverOf::Current => catalog.with(
                MessageKey::ResetLeftoverFound,
                &[("path", &path(p)), ("root", &path(data_root))],
            ),
            LeftoverOf::Old => {
                catalog.with(MessageKey::ResetLeftoverFoundOld, &[("path", &path(p))])
            }
        })
        .collect()
}
