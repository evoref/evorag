//! `import-v04` で取り込んだ古い根の照会と処分 (07 §3 の `/delete` の前の確認、04 §7.1 の「古い根の処分を先に
//! 求める」、03 §10.2)。
//!
//! 処分は `evorag reset --old` と同じ関数 ([`evorag_store::reset`]) で行う。今の根のロックはコアが持っているので、
//! 処分の記録 (`meta` の `import.old_root` を `disposed:<時刻>` にする) は、コアの書き手で書く。古い根が残って
//! いる間は、忘れるを断る (`unit_ops.rs`)。取り込みの後に古い根へ記録を足していれば、利用者が重ねて確かめた様子
//! (`discard_added`) が調べ直したものと同じときだけ処分する (03 §10.2 の手順の (0))。コアは確認の間に古い根のロックを
//! 持たないので、画面に示したもののハッシュ (`seen`) も添えさせ、処分の直前に比べる (「確かめた後の変化」)。

use std::path::Path;
use std::sync::Arc;

use evorag_store::reset::{
    HasAnyRecord, ImportSource, LackedRecords, NextStep, Prepared, RecordIds, ResetError,
    ResetOptions, Target, excluded_records, lacked_in_store, prepare, shown_names,
};
use evorag_store::root_rename::RenameRootError;
use evorag_store::{WriteOp, WriteRequest, meta};
use evorag_types::api::{
    Event, OldRootAdded, OldRootHash, OldRootLines, OldRootNotice, OldRootState, OldRootStatus,
};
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
        ResetError::Link { path: p, to } => {
            let m = m(MessageKey::ResetOldLink).arg("path", path(p));
            m.arg("to", to.as_deref().map_or_else(|| "?".to_owned(), path))
        }
        ResetError::MountPoint { path: p } => m(MessageKey::ResetMountPoint).arg("path", path(p)),
        ResetError::DbInUse { path: p } => m(MessageKey::ResetDbInUse).arg("path", path(p)),
        ResetError::DbNotCopied { path: p, reason } => m(MessageKey::ResetDbNotCopied)
            .arg("path", path(p))
            .arg("detail", reason.clone()),
        ResetError::OldRootForeign { path: p, names } => m(MessageKey::ResetOldForeign)
            .arg("path", path(p))
            .arg("count", names.len().to_string())
            .arg("names", shown_names(names)),
        ResetError::OldRootUnconfirmed { path: p } => {
            m(MessageKey::ResetOldUnconfirmed).arg("path", path(p))
        }
        ResetError::ChangedAfterCheck { path: p, names } => m(MessageKey::ResetChangedAfterCheck)
            .arg("path", path(p))
            .arg("names", shown_names(names)),
        // 書き出せないので、書き出しの案内は出さない (03 §10.2 の「足した古い根」)。
        ResetError::OldRootChanged { added, .. } if added.lines == OldRootLines::NoDatabase => {
            m(MessageKey::ResetAskOldNoDatabase)
        }
        ResetError::OldRootChanged { path: p, .. } => {
            m(MessageKey::ResetOldChanged).arg("path", path(p))
        }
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
            backup: Some(backup),
        } => m(MessageKey::ResetBackupDirInside)
            .arg("path", path(p))
            .arg("dir", path(dir))
            .arg("backup", path(backup)),
        ResetError::BackupDirInside {
            path: p,
            dir,
            backup: None,
        } => m(MessageKey::ResetBackupDirInsideOld)
            .arg("path", path(p))
            .arg("dir", path(dir)),
        ResetError::Rename(r) if r.is_lock() => {
            m(MessageKey::ResetRenameGap).arg("detail", r.to_string())
        }
        ResetError::Rename(r) => m(MessageKey::ResetRenameFailed).arg("detail", r.to_string()),
        ResetError::Mark(d) => m(MessageKey::ResetMarkFailed).arg("detail", d.clone()),
        other => m(MessageKey::CliError).arg("detail", other.to_string()),
    }
}

/// 古い根 `old_root` を処分できない理由 `e` の「次にすること」の文言 (03 §10.2)。`evorag reset --old` と画面で同じ。
/// 理由が根の側に無ければ空。`backup_dir` は設定 `storage.backup_dir`。
#[must_use]
pub fn next_steps(e: &ResetError, old_root: &Path, backup_dir: Option<&Path>) -> Vec<Message> {
    let Some(step) = e.next_step() else {
        return Vec::new();
    };
    let key = match step {
        NextStep::Retry => MessageKey::ResetOldNext,
        NextStep::MakeRoomForCopy => MessageKey::ResetOldNextCopy,
        NextStep::MoveFilesOut => MessageKey::ResetOldNextForeign,
        NextStep::ByHand => MessageKey::ResetOldNextByHand,
        NextStep::NoDatabase => MessageKey::ResetOldNextNoDatabase,
        NextStep::Link => MessageKey::ResetOldNextLink,
        NextStep::MoveBackupDir => MessageKey::ResetOldNextMoveBackups,
        NextStep::Overlap => MessageKey::ResetOldNextOverlap,
        NextStep::CheckAgain => MessageKey::ResetOldNextAgain,
    };
    let mut first = Message::new(key).arg("path", path(&e.next_step_folder(old_root)));
    if let ResetError::BackupDirInside { dir, .. } = e {
        first = first.arg("dir", path(dir));
    }
    let mut out = vec![first];
    if step.deletes_by_hand() {
        // 手で消してやり直すと何が起きるか。
        let rest = e.rest_after_next_step(old_root);
        out.push(if rest.is_empty() {
            Message::new(MessageKey::ResetOldNextMissing)
        } else {
            Message::new(MessageKey::ResetOldNextRest).arg("paths", paths(&rest).join(", "))
        });
        if let Some(dir) = backup_dir {
            out.push(Message::new(MessageKey::ResetOldNextBackups).arg("dir", path(dir)));
        }
    }
    out
}

/// 今の根の `import.source` (無ければ `None`)。
fn import_source(inner: &Inner) -> Option<ImportSource> {
    let s = inner.store.read().ok()?.meta(meta::IMPORT_SOURCE).ok()??;
    ImportSource::parse(&s)
}

/// 処分の前の確かめ (何も消さない)。古い根を取り込んでいない・処分した根では `Ok(None)`。`discard_added` は、
/// 取り込みの後に足した記録を消すことを利用者が確かめた様子 (無ければ、足していれば断る)。
fn prepared(
    inner: &Inner,
    discard_added: Option<OldRootAdded>,
) -> Result<Option<(Prepared, ImportSource)>, ResetError> {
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
    let report = r.meta(meta::IMPORT_REPORT).ok().flatten();
    let excluded = excluded_records(&report.unwrap_or_default());
    drop(r);
    let lacks = |wanted: &RecordIds| lacked_in_store(&inner.store, wanted);
    let has = |wanted: &RecordIds| {
        inner.store.read().is_ok_and(|r| {
            wanted
                .iter()
                .any(|(kind, id)| matches!(r.get(kind, *id), Ok(Some(_))))
        })
    };
    let keep: Vec<&Path> = inner.config_file.iter().map(|p| p.as_path()).collect();
    let opts = ResetOptions {
        target: Target::Old {
            current_root: inner.store.data_root(),
            source: &source,
            current_has: HasAnyRecord(&has),
            current_lacks: LackedRecords(&lacks),
            excluded: &excluded,
            discard_added,
        },
        backup_dir: inner.backup_dir.as_deref(),
        keep: &keep,
        now_ms: inner.clock.now().as_millis(),
    };
    Ok(Some((prepare(&opts)?, source)))
}

/// `meta` だけから分かる状態 (古い根のフォルダは見ない)。
fn base_state(inner: &Inner) -> OldRootState {
    inner
        .store
        .read()
        .map(|r| crate::unit_ops::old_root(&r))
        .unwrap_or(OldRootState::NotImported)
}

/// 今の状態 (確かめの結果を `status` に入れる)。
fn state(inner: &Inner) -> OldRootState {
    let mut notice = match base_state(inner) {
        OldRootState::Kept(n) => n,
        other => return other,
    };
    notice.backup_dir = inner.backup_dir.as_deref().map(path);
    // 足した記録があれば、その様子で確かめ直して、消すものを示す。
    let (p, added) = match prepared(inner, None) {
        Err(ResetError::OldRootChanged { path: p, added, .. }) => {
            notice.path = path(&p);
            (prepared(inner, Some(added)), Some(added))
        }
        p => (p, None),
    };
    match p {
        Ok(Some((p, _))) => {
            show_plan(&mut notice, &p);
            notice.status = match added {
                Some(added) => OldRootStatus::Changed { added },
                None if p.nothing_found() => OldRootStatus::Missing,
                None if p.leftovers().next().is_some() => OldRootStatus::Resume,
                None => OldRootStatus::Disposable,
            };
        }
        // その間に処分が済んだ。
        Ok(None) => return base_state(inner),
        Err(e) => {
            // 処分できない理由と次にすることを、問いを開いたまま示す (03 §10.2 の「古い根の読み方」)。
            notice.reasons.push(reset_error(&e));
            let old = import_source(inner).map(|s| s.old_root(inner.store.data_root()));
            if let Some(old) = old {
                let steps = next_steps(&e, &old, inner.backup_dir.as_deref());
                notice.reasons.extend(steps);
            }
            notice.status = OldRootStatus::Blocked;
        }
    }
    OldRootState::Kept(notice)
}

/// 処分で消すもの `p` を、知らせに入れる。
fn show_plan(notice: &mut OldRootNotice, p: &Prepared) {
    notice.seen = Some(p.seen());
    notice.outside_backups = p.outside_backup_paths().map(path).collect();
    notice.inside = p.inside_dbs();
    // 処分しても消さない、読めない退避 (03 §10.2)。
    notice.unreadable_backups = paths(p.unreadable_backups());
}

/// 古い根を調べる・処分する task が止まったときの、理由と状態。古い根が残っている (`base`) なら、取り込んでいない・処分
/// したとは示さず、処分できないものとして、調べ直せるようにする。
fn stopped(e: &tokio::task::JoinError, base: OldRootState) -> (Message, OldRootState) {
    let error = Message::new(MessageKey::CliError).arg("detail", e.to_string());
    let state = match base {
        OldRootState::Kept(mut notice) => {
            notice.status = OldRootStatus::Blocked;
            notice.reasons = vec![error.clone()];
            OldRootState::Kept(notice)
        }
        other => other,
    };
    (error, state)
}

/// 古い根の状態を照会する (`ShowOldRoot`)。
pub(crate) fn show(inner: &Arc<Inner>) {
    let worker = inner.clone();
    tokio::spawn(async move {
        let w = worker.clone();
        let state = tokio::task::spawn_blocking(move || state(&w))
            .await
            .unwrap_or_else(|e| stopped(&e, base_state(&worker)).1);
        crate::emit(&worker, Event::OldRootInfo { state });
    });
}

/// 古い根を処分する (`DisposeOldRoot`、03 §10.2 と同じ関数)。`missing_ok` は、古い根が見つからないことを利用者が
/// 確かめたとき (偽なら、見つからなければ断って確かめ直させる)。`discard_added` は、取り込みの後に足した記録も
/// 消すことを利用者が確かめた様子、`seen` は利用者に示したもののハッシュ (どちらも、調べ直したものと違えば、断って
/// 新しい様子を状態で返す)。
pub(crate) fn dispose(
    inner: &Arc<Inner>,
    seen: OldRootHash,
    missing_ok: bool,
    discard_added: Option<OldRootAdded>,
) {
    let worker = inner.clone();
    let task = tokio::spawn(async move {
        let w = worker.clone();
        let ev = tokio::task::spawn_blocking(move || run(&w, &seen, missing_ok, discard_added))
            .await
            .unwrap_or_else(|e| {
                let (error, state) = stopped(&e, base_state(&worker));
                Event::OldRootRejected { error, state }
            });
        crate::emit(&worker, ev);
    });
    inner
        .background
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(task);
}

fn run(
    inner: &Inner,
    seen: &OldRootHash,
    missing_ok: bool,
    discard_added: Option<OldRootAdded>,
) -> Event {
    let rejected = |error: Message| Event::OldRootRejected {
        error,
        state: state(inner),
    };
    let (p, _) = match prepared(inner, discard_added) {
        Ok(Some(x)) => x,
        Ok(None) => {
            return rejected(Message::new(MessageKey::ResetAlreadyDisposed));
        }
        Err(e) => return rejected(reset_error(&e)),
    };
    let missing = p.nothing_found();
    // 見つからないことを前提にした語 (`MissingRoot`) を確かめていれば、重ねて求めない。
    let missing_ok =
        missing_ok || discard_added.is_some_and(|a| a.lines == OldRootLines::MissingRoot);
    if missing && !missing_ok {
        let target = path(p.target());
        // 断る前に、確かめに取ったロックを放す (新しい様子を調べるため)。
        drop(p);
        return rejected(Message::new(MessageKey::ResetAskOldMissing).arg("path", target));
    }
    if p.seen() != *seen {
        drop(p);
        return rejected(Message::new(MessageKey::ResetStateChanged));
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
            missing,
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 調べる・処分する task が panic で止まっても、残っている古い根を「取り込んでいない」とは示さない。
    ///
    /// verifies: AC-FR-220-2 (コアの層: 壊れた DB で止まらない), 03 §10.2 (古い根の読み方)
    #[tokio::test]
    async fn a_stopped_task_keeps_the_real_state() {
        let e = tokio::task::spawn_blocking(|| -> () { panic!("stopped for the test") })
            .await
            .expect_err("the task panicked");
        let notice = OldRootNotice {
            path: "old".into(),
            excluded_turns: 2,
            status: OldRootStatus::Disposable,
            unreadable_backups: Vec::new(),
            reasons: Vec::new(),
            seen: None,
            backup_dir: None,
            outside_backups: Vec::new(),
            inside: evorag_types::api::OldRootInside::default(),
        };
        let (error, state) = stopped(&e, OldRootState::Kept(notice));
        assert_eq!(error.key, MessageKey::CliError);
        let OldRootState::Kept(n) = state else {
            panic!("{state:?}")
        };
        assert_eq!((n.status, n.reasons), (OldRootStatus::Blocked, vec![error]));
        assert_eq!(n.seen, None);
        for base in [OldRootState::NotImported, OldRootState::Disposed] {
            assert_eq!(stopped(&e, base.clone()).1, base);
        }
    }

    /// 手で消すことを示す理由には、やり直すと何が起きるか (ほかに残るもの・消える外の退避) を添える。重なりなど、手で
    /// 消してはいけない理由には添えない。
    ///
    /// verifies: AC-FR-220-2 (次にすること), 03 §10.2 (次にすること)
    #[test]
    fn the_next_steps_say_what_the_retry_does() {
        let dir = evorag_store::testutil::TempDir::new("old-root-next-steps");
        let old = dir.path().join("data-v0.4-x");
        let left = dir.path().join("data-v0.4-x.deleting-20261127T000000000Z");
        std::fs::create_dir(&old).unwrap();
        let backups = Path::new("shared");
        let keys = |e: &ResetError, b: Option<&Path>| -> Vec<MessageKey> {
            next_steps(e, &old, b).iter().map(|m| m.key).collect()
        };
        let e = ResetError::IdMismatch { path: old.clone() };
        let by_hand = MessageKey::ResetOldNextByHand;
        assert_eq!(keys(&e, None), [by_hand, MessageKey::ResetOldNextMissing]);
        assert_eq!(
            keys(&e, Some(backups)),
            [
                by_hand,
                MessageKey::ResetOldNextMissing,
                MessageKey::ResetOldNextBackups
            ]
        );
        std::fs::create_dir(&left).unwrap();
        assert_eq!(keys(&e, None), [by_hand, MessageKey::ResetOldNextRest]);
        let e = ResetError::UnknownLeftover { path: left };
        assert_eq!(keys(&e, None), [by_hand, MessageKey::ResetOldNextRest]);
        for (e, key) in [
            (
                ResetError::Overlaps {
                    path: old.clone(),
                    other: old.clone(),
                },
                MessageKey::ResetOldNextOverlap,
            ),
            (
                ResetError::BackupDirInside {
                    path: old.clone(),
                    dir: old.join("backups"),
                    backup: None,
                },
                MessageKey::ResetOldNextMoveBackups,
            ),
            (
                ResetError::ChangedAfterCheck {
                    path: old.clone(),
                    names: Vec::new(),
                },
                MessageKey::ResetOldNextAgain,
            ),
        ] {
            assert_eq!(keys(&e, Some(backups)), [key]);
        }
        assert!(keys(&ResetError::Mark("x".into()), Some(backups)).is_empty());
    }
}
