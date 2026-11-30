//! `import-v04` で取り込んだ古い根の照会と処分 (07 §3 の `/delete` の前の確認、04 §7.1 の「古い根の処分を先に
//! 求める」、03 §10.2)。
//!
//! 処分は `evorag reset --old` と同じ関数 ([`evorag_store::reset`]) で行う。今の根のロックはコアが持っているので、
//! 処分の記録 (`meta` の `import.old_root` を `disposed:<時刻>` にする) は、コアの書き手で書く。古い根が残って
//! いる間は、忘れるを断る (`unit_ops.rs`)。

use std::path::Path;
use std::sync::Arc;

use evorag_store::reset::{ImportSource, Prepared, ResetError, ResetOptions, Target, prepare};
use evorag_store::root_rename::RenameRootError;
use evorag_store::{WriteOp, WriteRequest, meta};
use evorag_types::api::{Event, OldRootState, OldRootStatus};
use evorag_types::{Message, MessageKey};

use crate::Inner;

fn path(p: &Path) -> String {
    p.display().to_string()
}

fn paths(ps: &[std::path::PathBuf]) -> Vec<String> {
    ps.iter().map(|p| path(p)).collect()
}

/// 断りの理由の文言 (`evorag reset --old` と同じ文言と引数、03 §10.2)。
fn reset_error(e: &ResetError) -> Message {
    let m = |key: MessageKey| Message::new(key);
    match e {
        ResetError::NotDataRoot { path: p } => m(MessageKey::ResetNotDataRoot).arg("path", path(p)),
        ResetError::IdMismatch { path: p } => m(MessageKey::ResetIdMismatch).arg("path", path(p)),
        ResetError::Overlaps { path: p, other } => m(MessageKey::ResetOverlaps)
            .arg("path", path(p))
            .arg("other", path(other)),
        ResetError::Link { path: p } => m(MessageKey::ResetLink).arg("path", path(p)),
        ResetError::MountPoint { path: p } => m(MessageKey::ResetMountPoint).arg("path", path(p)),
        ResetError::OldRootChanged { path: p, lines } => m(MessageKey::ResetOldChanged)
            .arg("path", path(p))
            .arg("lines", lines.to_string()),
        ResetError::UnknownLeftover { path: p } => {
            m(MessageKey::ResetUnknownLeftover).arg("path", path(p))
        }
        ResetError::Locked { path: p, pid } => m(MessageKey::CliDataRootInUse)
            .arg("path", path(p))
            .arg("pid", pid.map_or_else(|| "?".to_owned(), |p| p.to_string())),
        ResetError::Lock { error, .. } => {
            m(MessageKey::CliDataRootUnusable).arg("detail", error.to_string())
        }
        ResetError::Rename(RenameRootError::NotUndone { left, .. }) => {
            m(MessageKey::ResetRenameNotUndone)
                .arg("left", path(left))
                .arg("detail", e.to_string())
                .arg("command", "/delete")
        }
        ResetError::ImportPending { path: p, new_root } => m(MessageKey::ResetImportPending)
            .arg("root", path(p))
            .arg("new", path(new_root)),
        ResetError::OldRootParentMissing { path: p } => {
            m(MessageKey::ResetOldParentMissing).arg("path", path(p))
        }
        ResetError::BackupDirInside {
            path: p,
            dir,
            backup,
        } => m(MessageKey::ResetBackupDirInside)
            .arg("path", path(p))
            .arg("dir", path(dir))
            .arg("backup", path(backup)),
        ResetError::Rename(r) if r.is_lock() => {
            m(MessageKey::ResetRenameGap).arg("detail", r.to_string())
        }
        ResetError::Rename(r) => m(MessageKey::ResetRenameFailed).arg("detail", r.to_string()),
        ResetError::Mark(d) => m(MessageKey::ResetMarkFailed).arg("detail", d.clone()),
        other => m(MessageKey::CliError).arg("detail", other.to_string()),
    }
}

/// 処分の前の確かめ (何も消さない)。古い根を取り込んでいない・処分した根では `Ok(None)`。
fn prepared(inner: &Inner) -> Result<Option<(Prepared, ImportSource)>, ResetError> {
    let Ok(r) = inner.store.read() else {
        return Ok(None);
    };
    let Some(source) = r
        .meta(meta::IMPORT_SOURCE)
        .ok()
        .flatten()
        .and_then(|s| ImportSource::parse(&s))
    else {
        return Ok(None);
    };
    if !matches!(crate::unit_ops::old_root(&r), OldRootState::Kept(_)) {
        return Ok(None);
    }
    drop(r);
    let keep: Vec<&Path> = inner.config_file.iter().map(|p| p.as_path()).collect();
    let opts = ResetOptions {
        target: Target::Old {
            current_root: inner.store.data_root(),
            source: &source,
        },
        backup_dir: inner.backup_dir.as_deref(),
        keep: &keep,
        now_ms: inner.clock.now().as_millis(),
    };
    Ok(Some((prepare(&opts)?, source)))
}

/// 今の状態 (確かめの結果を `status` に入れる)。
fn state(inner: &Inner) -> Result<OldRootState, Message> {
    let base = inner
        .store
        .read()
        .map(|r| crate::unit_ops::old_root(&r))
        .unwrap_or(OldRootState::NotImported);
    let OldRootState::Kept(mut notice) = base else {
        return Ok(base);
    };
    let p = prepared(inner);
    if let Ok(Some((p, _))) = &p {
        // 処分しても消さない、読めない退避 (03 §10.2)。
        notice.unreadable_backups = paths(p.unreadable_backups());
    }
    notice.status = match p {
        Ok(Some((p, _))) if p.leftovers().next().is_some() => OldRootStatus::Resume,
        Ok(Some((p, _))) if !p.target_exists() => OldRootStatus::Missing,
        Ok(_) => OldRootStatus::Disposable,
        Err(ResetError::OldRootChanged { lines, .. }) => OldRootStatus::Changed {
            changed: usize::try_from(lines).unwrap_or(usize::MAX),
        },
        Err(e) => return Err(reset_error(&e)),
    };
    Ok(OldRootState::Kept(notice))
}

/// 古い根の状態を照会する (`ShowOldRoot`)。
pub(crate) fn show(inner: &Arc<Inner>) {
    let worker = inner.clone();
    tokio::spawn(async move {
        let w = worker.clone();
        let ev = tokio::task::spawn_blocking(move || match state(&w) {
            Ok(state) => Event::OldRootInfo { state },
            Err(error) => Event::OldRootRejected {
                error,
                state: OldRootState::NotImported,
            },
        })
        .await;
        if let Ok(ev) = ev {
            crate::emit(&worker, ev);
        }
    });
}

/// 古い根を処分する (`DisposeOldRoot`、03 §10.2 と同じ関数)。`missing_ok` は、古い根が見つからないことを利用者が
/// 確かめたとき (偽なら、見つからなければ断って確かめ直させる)。
pub(crate) fn dispose(inner: &Arc<Inner>, missing_ok: bool) {
    let worker = inner.clone();
    let task = tokio::spawn(async move {
        let w = worker.clone();
        let ev = tokio::task::spawn_blocking(move || run(&w, missing_ok))
            .await
            .unwrap_or_else(|e| Event::OldRootRejected {
                error: Message::new(MessageKey::CliError).arg("detail", e.to_string()),
                state: OldRootState::NotImported,
            });
        crate::emit(&worker, ev);
    });
    inner
        .background
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(task);
}

fn run(inner: &Inner, missing_ok: bool) -> Event {
    let rejected = |error: Message| Event::OldRootRejected {
        error,
        state: state(inner).unwrap_or(OldRootState::NotImported),
    };
    let (p, _) = match prepared(inner) {
        Ok(Some(x)) => x,
        Ok(None) => {
            return rejected(Message::new(MessageKey::ResetAlreadyDisposed));
        }
        Err(e) => return rejected(reset_error(&e)),
    };
    if !p.target_exists() && p.leftovers().next().is_none() && !missing_ok {
        let target = path(p.target());
        return rejected(Message::new(MessageKey::ResetAskOldMissing).arg("path", target));
    }
    let mut mark = |value: &str| -> Result<(), evorag_store::reset::MarkError> {
        inner
            .writer
            .submit_wait(WriteRequest::conversation(vec![WriteOp::SetMetaLatest {
                key: meta::IMPORT_OLD_ROOT.into(),
                value: value.into(),
            }]))
            .map(|_| ())
            .map_err(|e| e.to_string().into())
    };
    match p.run(&mut mark) {
        Ok(done) if done.left.is_empty() => Event::OldRootDisposed {
            backups: done.backups_removed,
            unreadable: paths(&done.unreadable),
        },
        Ok(done) => rejected(
            Message::new(MessageKey::ResetLeft)
                .arg("paths", done.left.join(", "))
                .arg("command", "/delete"),
        ),
        Err(e) => rejected(reset_error(&e)),
    }
}
