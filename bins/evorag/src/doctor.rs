//! `evorag doctor` と `evorag backups list` (03 §10、FR-207、FR-213)。何も書かない (AC-FR-207-1)。

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use evorag_core::probe::ProbeIssue;
use evorag_llm::{Endpoint, HttpClient, LlmClient, RetryPolicy};
use evorag_memory::{ModelBindingBody, ModelProbeBody};
use evorag_store::OpenError;
use evorag_store::import_v04::unfinished_import_in_journal;
use evorag_store::inspect::{DbState, inspect_collect};
use evorag_store::restore::{BackupKind, BackupOf};
use evorag_tui::catalog::Catalog;
use evorag_types::MessageKey;

fn say(c: &Catalog, key: MessageKey, args: &[(&str, &str)]) {
    println!("{}", c.with(key, args));
}

pub fn run(
    c: &Catalog,
    cfg: &crate::config::Config,
    config_file: &Path,
    data_root: &Path,
    rt: &tokio::runtime::Runtime,
    llm: Arc<HttpClient>,
) -> ExitCode {
    let url = &cfg.chat_url();
    let backup_dir = cfg.storage.backup_dir.as_deref();
    say(
        c,
        MessageKey::DoctorConfig,
        &[("path", &config_file.display().to_string())],
    );
    let llm_state = rt.block_on(async {
        llm.health().await?;
        llm.server_info().await
    });
    match &llm_state {
        Ok(info) => say(
            c,
            MessageKey::DoctorLlmOk,
            &[
                ("url", url),
                ("model", &info.model_name),
                ("n_ctx", &info.n_ctx.to_string()),
                ("build", &info.build_info),
            ],
        ),
        Err(e) => say(
            c,
            MessageKey::DoctorLlmNg,
            &[("url", url), ("detail", &e.to_string())],
        ),
    }
    say(
        c,
        MessageKey::DoctorRoot,
        &[("path", &data_root.display().to_string())],
    );
    for line in crate::reset::leftover_lines(c, data_root) {
        println!("{line}");
    }
    // 種類は根の形式で選ぶ (v0.4 の根は、読むだけで点検し、取り込みを案内する、03 §12.4)。
    // 見分けは、ストアが書き込みで開く前と同じ (修復の要る DB は、データ根の外の写しを直して読む。何も書かない)。
    let v04 = evorag_store::root_probe::probe_root(data_root)
        .ok()
        .and_then(|p| p.v04());
    let mut kinds = if v04.is_some() {
        evorag_memory::kinds()
    } else {
        evorag_memory::kinds_v05()
    };
    kinds.sort_by_key(|k| k.name);
    // v0.5 の根を読めたか (v0.5 から示す項目を出す、03 §10)。
    let mut v05_opened = false;
    let report = match inspect_collect(
        data_root,
        kinds,
        backup_dir,
        &[
            evorag_memory::KIND_MODEL_PROBE,
            evorag_memory::KIND_MODEL_BINDING,
        ],
    ) {
        Ok(r) => r,
        Err(OpenError::Lock(evorag_store::lock::LockError::InUse { pid })) => {
            return crate::data_root_in_use(c, data_root, pid);
        }
        Err(e @ OpenError::Lock(_)) => {
            eprintln!(
                "{}",
                c.with(
                    MessageKey::CliDataRootUnusable,
                    &[("detail", &e.to_string())]
                )
            );
            return ExitCode::from(2);
        }
        Err(e) => {
            eprintln!(
                "{}",
                c.with(MessageKey::CliError, &[("detail", &e.to_string())])
            );
            return ExitCode::from(1);
        }
    };
    match &report.db {
        // v0.4 の根は、この版では修復も作り直しもしない (v0.4 で一度開いて閉じてから取り込む、03 §8)。
        DbState::Missing | DbState::NeedsRepair(_) | DbState::Unreadable(_) | DbState::Crashed
            if v04.is_some() =>
        {
            let unknown = c.key(MessageKey::CliFormatUnknown);
            let format = v04
                .as_ref()
                .and_then(|v| v.format.clone())
                .unwrap_or(unknown);
            say(c, MessageKey::DoctorNeedsV04Open, &[("format", &format)]);
        }
        // 作り直しても開けない根 (照合の結果の行が無い取り込みの根) には、作り直すとは示さない。
        DbState::Missing if unfinished_import_in_journal(data_root) => {
            println!("{}", crate::import::unfinished_import_text(c, data_root));
        }
        // DB を失った根: 「まだありません」とは言わない。この根の退避があれば、次の起動は戻すかを尋ねる (03 §8 の
        // 「DB のファイルが無いとき」、v0.6)。
        DbState::Missing if report.journal.pending > 0 => {
            let lines = report.journal.pending.to_string();
            match crate::lost_database_backup(data_root, backup_dir) {
                Some(b) => say(
                    c,
                    MessageKey::DoctorDbLostBackup,
                    &[("lines", &lines), ("path", &b.display().to_string())],
                ),
                None => say(c, MessageKey::DoctorDbLost, &[("lines", &lines)]),
            }
        }
        DbState::Missing => say(c, MessageKey::DoctorDbMissing, &[]),
        DbState::NeedsRepair(d) => say(c, MessageKey::DoctorDbRepair, &[("detail", d)]),
        DbState::Unreadable(d) => say(c, MessageKey::DoctorDbBad, &[("detail", d)]),
        // 読む途中で redb が panic した (03 §8 の「読む途中の redb の panic」): DB に触れずに示して 1 で終わる。
        DbState::Crashed => say(c, MessageKey::CliDbCrashed, &[]),
        DbState::Opened => {
            let get = |k: &str| report.meta.get(k).cloned().unwrap_or_default();
            say(
                c,
                MessageKey::DoctorDbOk,
                &[
                    ("format", &get("format.version")),
                    ("writer", &get("last_writer")),
                ],
            );
            if evorag_store::root_probe::older_than_v05(&get("format.version")) {
                say(
                    c,
                    MessageKey::DoctorNeedsImport,
                    &[("format", &get("format.version"))],
                );
            } else {
                v05_opened = true;
            }
            let (mut unreadable, mut corrupt, mut newer) = (0, 0, 0);
            for (kind, n) in &report.census.known {
                say(
                    c,
                    MessageKey::DoctorRecords,
                    &[("kind", kind), ("count", &n.ok.to_string())],
                );
                unreadable += n.unreadable;
                corrupt += n.corrupt;
                newer += n.newer_v;
            }
            if unreadable + corrupt + newer > 0 {
                say(
                    c,
                    MessageKey::DoctorProblemRecords,
                    &[
                        ("unreadable", &unreadable.to_string()),
                        ("corrupt", &corrupt.to_string()),
                        ("newer", &newer.to_string()),
                    ],
                );
            }
            let unknown: u64 = report.census.unknown.values().sum();
            if unknown > 0 {
                say(
                    c,
                    MessageKey::DoctorUnknownKinds,
                    &[("count", &unknown.to_string())],
                );
            }
            say(
                c,
                MessageKey::DoctorQuarantine,
                &[("count", &report.quarantined().to_string())],
            );
            // 空きが足りずに見送った compact も、次の起動でやり直すまで知らせる (03 §8、04 §7.8)。
            if report.compact_pending() {
                say(c, MessageKey::DoctorCompactPending, &[]);
            }
            // ジャーナルの `data_root.id` の行が DB の値と違う (開くときと同じ行を比べる、03 §3.1.1)。
            if let Some(db_id) = report.meta.get(evorag_store::meta::DATA_ROOT_ID)
                && let Some(line) = evorag_store::journaled_root_id(data_root)
                && line != *db_id
            {
                say(
                    c,
                    MessageKey::DoctorDataRootIdMismatch,
                    &[("db", db_id), ("journal", &line)],
                );
            }
            // 忘れるの指示と合わないターンと、当て直しの残り (04 §7.2)。
            let lang = report
                .meta
                .get(evorag_store::meta::PROMPT_LANGUAGE)
                .cloned();
            let key_ok = report
                .meta
                .get(evorag_store::meta::FORGET_KEY)
                .is_some_and(|k| evorag_memory::ForgetKey::from_hex(k).is_some());
            if let Ok(Some(Some(f))) = evorag_store::inspect::with_view(data_root, |v| {
                evorag_core::export_checks::forget_check(v, lang.as_deref())
            }) {
                if f.mismatched > 0 {
                    say(
                        c,
                        MessageKey::DoctorForgetMismatched,
                        &[("count", &f.mismatched.to_string())],
                    );
                }
                if f.pending {
                    say(c, MessageKey::DoctorForgetPending, &[]);
                }
                if f.directives > 0 && !key_ok {
                    say(c, MessageKey::DoctorForgetKeyMissing, &[]);
                }
                // ジャーナルに残っている伏せ字の前の行 (書き直しの済んでいない忘れる、04 §7.2)。
                if f.directives > 0
                    && let Ok(revs) = evorag_store::inspect::journal_revs(
                        data_root,
                        evorag_memory::KIND_TURN,
                        evorag_memory::TURN_REV_FIELD,
                    )
                    && let Ok(Some(Some(j))) = evorag_store::inspect::with_view(data_root, |v| {
                        evorag_core::export_checks::journal_leftovers(v, &revs)
                    })
                    && j.lines > 0
                {
                    say(
                        c,
                        MessageKey::DoctorForgetJournalLines,
                        &[
                            ("lines", &j.lines.to_string()),
                            ("directives", &j.directives.to_string()),
                        ],
                    );
                }
            }
        }
    }
    let j = &report.journal;
    say(
        c,
        MessageKey::DoctorJournal,
        &[
            ("files", &j.files.to_string()),
            ("lines", &j.lines.to_string()),
            ("bad", &j.bad.to_string()),
            ("newer", &j.newer.to_string()),
            ("partial", &j.partial.to_string()),
            ("pending", &j.pending.to_string()),
        ],
    );
    match evorag_core::inspect_index(data_root) {
        evorag_core::IndexState::Missing => say(c, MessageKey::DoctorIndexMissing, &[]),
        evorag_core::IndexState::Ok { segments, docs } => say(
            c,
            MessageKey::DoctorIndexOk,
            &[
                ("docs", &docs.to_string()),
                ("segments", &segments.to_string()),
            ],
        ),
        evorag_core::IndexState::NeedsRebuild(d) => {
            say(c, MessageKey::DoctorIndexRebuild, &[("detail", &d)]);
        }
    }
    let memory = memory_server(cfg, rt);
    let servers = Servers {
        chat: llm_state.as_ref().ok(),
        memory: memory.as_ref().and_then(|(_, m)| m.as_ref().ok()),
    };
    show_probes(c, &report, cfg.reasoning_budget(), &servers);
    show_memory(c, cfg, &report, llm_state.as_ref().ok(), memory.as_ref());
    if v05_opened {
        show_v05(c, cfg, data_root, &report);
        show_v06(c, cfg, data_root, &report, &servers, memory.is_some());
    }
    match report.backups.first() {
        Some(b) => say(
            c,
            MessageKey::DoctorBackups,
            &[
                ("count", &report.backups.len().to_string()),
                ("latest", &b.dir.display().to_string()),
            ],
        ),
        None => say(c, MessageKey::DoctorBackupsNone, &[]),
    }
    if let Some(first) = report.broken.first() {
        say(
            c,
            MessageKey::DoctorBroken,
            &[
                ("count", &report.broken.len().to_string()),
                ("path", &first.display().to_string()),
            ],
        );
    }
    if report.db == DbState::Crashed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// `evorag doctor --deep` (03 §10.1)。読むだけの点検 ([`run`]) の後に呼ぶ。データ根のロックを取ったまま DB を
/// データ根の外に写し、写しで調べる (データ根には書かない)。値と本文は出さない (ID と件数だけ、NFR-502)。
/// 食い違いが無ければ 0、見つかった・調べられなければ 1、ロックを取れなければ 2。
pub fn run_deep(c: &Catalog, cfg: &crate::config::Config, data_root: &Path) -> ExitCode {
    use evorag_core::deep::{CopyError, RootCopy};
    say(c, MessageKey::DoctorDeepStart, &[]);
    // v0.4 の根は調べない (取り込みを案内する、03 §12.4)。見分けは何も書かない。
    let v04 = evorag_store::root_probe::probe_root(data_root)
        .ok()
        .and_then(|p| p.v04());
    if v04.is_some() {
        say(c, MessageKey::DoctorDeepNeedsImport, &[]);
        return ExitCode::from(1);
    }
    // 写しを開く・調べる途中で redb が panic しても落ちない (03 §8 の「読む途中の redb の panic」。`doctor --deep` も
    // 読むだけの経路と同じく、DB に触れずに示して 1 で終わる)。
    let Some(opened) = evorag_store::root_probe::without_panic(|| RootCopy::open(data_root)) else {
        say(c, MessageKey::CliDbCrashed, &[]);
        return ExitCode::from(1);
    };
    let copy = match opened {
        Ok(copy) => copy,
        Err(CopyError::NoDatabase) if unfinished_import_in_journal(data_root) => {
            println!("{}", crate::import::unfinished_import_text(c, data_root));
            return ExitCode::from(1);
        }
        Err(CopyError::NoDatabase) => {
            say(c, MessageKey::DoctorDeepNoDatabase, &[]);
            return ExitCode::SUCCESS;
        }
        Err(CopyError::Lock(evorag_store::lock::LockError::InUse { pid })) => {
            return crate::data_root_in_use(c, data_root, pid);
        }
        Err(e @ CopyError::Lock(_)) => {
            eprintln!(
                "{}",
                c.with(
                    MessageKey::CliDataRootUnusable,
                    &[("detail", &e.to_string())]
                )
            );
            return ExitCode::from(2);
        }
        Err(CopyError::Open(OpenError::NeedsImport { .. } | OpenError::NeedsV04Open { .. })) => {
            say(c, MessageKey::DoctorDeepNeedsImport, &[]);
            return ExitCode::from(1);
        }
        // 写しを開けない (壊れた DB。写しの側で broken/ へ移した): データ根の DB には触れずに示して 1 で終わる (03 §8)。
        Err(CopyError::Open(OpenError::Broken { .. })) => {
            say(c, MessageKey::CliDbCrashed, &[]);
            return ExitCode::from(1);
        }
        Err(CopyError::Open(OpenError::UnfinishedImport)) => {
            println!("{}", crate::import::unfinished_import_text(c, data_root));
            return ExitCode::from(1);
        }
        Err(e) => {
            say(
                c,
                MessageKey::DoctorDeepFailed,
                &[("detail", &e.to_string())],
            );
            return ExitCode::from(1);
        }
    };
    let lang = copy
        .prompt_language()
        .unwrap_or_else(|| cfg.prompt_language());
    let found = evorag_store::root_probe::without_panic(|| {
        let broken = integrity_lines(c, &copy);
        let mismatched = derive_lines(c, &copy, lang, cfg.memory_role().is_some());
        let keys = keys_lines(c, &copy, lang, cfg.memory_role().is_some());
        let left = forget_lines(c, &copy, cfg.storage.backup_dir.as_deref(), lang);
        broken || mismatched || keys || left
    });
    let Some(found) = found else {
        say(c, MessageKey::CliDbCrashed, &[]);
        return ExitCode::from(1);
    };
    if found {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// 記録の整合 (03 §10.1) を、進み具合と項目ごとの件数の行にして示す。食い違いがある・確かめられない・調べられなければ
/// 真。ジャーナルの壊れた行と欠けた組は知らせだけにする (記録への影響は、無い記録と逆転として数える)。
fn integrity_lines(c: &Catalog, copy: &evorag_core::deep::RootCopy) -> bool {
    use evorag_core::deep::integrity_check;
    say(c, MessageKey::DoctorDeepIntegrityStart, &[]);
    let check = match integrity_check(copy) {
        Ok(check) => check,
        Err(e) => {
            say(
                c,
                MessageKey::DoctorDeepFailed,
                &[("detail", &e.to_string())],
            );
            return true;
        }
    };
    let n = |v: usize| v.to_string();
    let r = &check.store.records;
    let total = |m: &std::collections::BTreeMap<String, usize>| m.values().sum::<usize>();
    say(
        c,
        MessageKey::DoctorDeepIntegrityRecords,
        &[
            ("corrupt", &n(total(&r.corrupt))),
            ("unreadable", &n(total(&r.unreadable))),
            ("bad_keys", &n(r.bad_keys)),
        ],
    );
    let kinds: std::collections::BTreeSet<&String> =
        r.corrupt.keys().chain(r.unreadable.keys()).collect();
    for kind in kinds {
        let get =
            |m: &std::collections::BTreeMap<String, usize>| n(m.get(kind).copied().unwrap_or(0));
        say(
            c,
            MessageKey::DoctorDeepIntegrityRecordKind,
            &[
                ("kind", kind),
                ("corrupt", &get(&r.corrupt)),
                ("unreadable", &get(&r.unreadable)),
            ],
        );
    }
    let l = &check.store.links;
    say(
        c,
        MessageKey::DoctorDeepIntegrityLinks,
        &[
            ("dangling", &n(l.dangling)),
            ("unowned", &n(l.unowned)),
            ("unpaired", &n(l.unpaired)),
            ("missing", &n(l.missing)),
            ("extra", &n(l.extra)),
        ],
    );
    let k = &check.store.lookups;
    say(
        c,
        MessageKey::DoctorDeepIntegrityLookups,
        &[
            ("stale", &n(k.stale)),
            ("missing", &n(k.missing)),
            ("extra", &n(k.extra)),
        ],
    );
    match &check.journal {
        Some(j) => {
            say(
                c,
                MessageKey::DoctorDeepIntegrityJournal,
                &[
                    ("missing", &n(total(&j.missing))),
                    ("inverted", &n(j.inverted)),
                ],
            );
            for (kind, count) in &j.missing {
                say(
                    c,
                    MessageKey::DoctorDeepIntegrityJournalKind,
                    &[("kind", kind), ("count", &n(*count))],
                );
            }
            if j.bad_lines + j.incomplete_groups > 0 {
                say(
                    c,
                    MessageKey::DoctorDeepIntegrityJournalLines,
                    &[
                        ("bad", &n(j.bad_lines)),
                        ("groups", &n(j.incomplete_groups)),
                    ],
                );
            }
        }
        None => say(c, MessageKey::DoctorDeepIntegrityJournalUnknown, &[]),
    }
    let s = &check.sourceless;
    say(
        c,
        MessageKey::DoctorDeepIntegritySourceless,
        &[
            ("chunks", &n(s.chunks)),
            ("embeddings", &n(s.embeddings)),
            ("blobs", &n(check.store.orphan_blobs)),
            ("feedback", &n(s.feedback)),
            ("segments", &n(s.segments)),
            ("ledgers", &n(s.ledgers)),
            ("units", &n(s.units)),
        ],
    );
    if !check.found() {
        say(c, MessageKey::DoctorDeepIntegrityOk, &[]);
        return false;
    }
    // 次にすること (03 §10.1 の終了コード): 多くは次の起動の当て直しと導き直しで直る。直らなければ repair。
    say(c, MessageKey::DoctorDeepIntegrityNext, &[]);
    true
}

/// 導出のし直しの照合 (03 §10.1) を、進み具合と結果の行にして示す。食い違いがある・照合できなければ真。
fn derive_lines(
    c: &Catalog,
    copy: &evorag_core::deep::RootCopy,
    lang: evorag_types::PromptLanguage,
    memory_role_configured: bool,
) -> bool {
    use evorag_core::deep::{DeriveCheckError, FingerprintState, SelectionBasis, derive_check};
    say(c, MessageKey::DoctorDeepDeriveStart, &[]);
    let check = match derive_check(copy.store(), lang, memory_role_configured) {
        Ok(check) => check,
        Err(DeriveCheckError::KeyUnavailable) => {
            say(c, MessageKey::DoctorDeepDeriveKeyUnavailable, &[]);
            return true;
        }
        Err(DeriveCheckError::DirectivesUnreadable) => {
            say(c, MessageKey::DoctorDeepDeriveDirectivesUnreadable, &[]);
            return true;
        }
        Err(e @ DeriveCheckError::Read(_)) => {
            say(
                c,
                MessageKey::DoctorDeepFailed,
                &[("detail", &e.to_string())],
            );
            return true;
        }
    };
    say(
        c,
        match check.selection {
            SelectionBasis::Recorded => MessageKey::DoctorDeepDeriveSelectionRecorded,
            SelectionBasis::NoSelection => MessageKey::DoctorDeepDeriveSelectionNoSelection,
            SelectionBasis::NoRecord => MessageKey::DoctorDeepDeriveSelectionNoRecord,
        },
        &[],
    );
    if check.selection_changed {
        say(c, MessageKey::DoctorDeepDeriveSelectionChanged, &[]);
    }
    say(
        c,
        MessageKey::DoctorDeepDeriveUnits,
        &[
            ("derived", &check.derived.to_string()),
            ("stored", &check.stored.to_string()),
        ],
    );
    for (layer, d) in [("world", &check.world), ("episode", &check.episode)] {
        say(
            c,
            MessageKey::DoctorDeepDeriveLayer,
            &[
                ("layer", layer),
                ("missing", &d.missing.to_string()),
                ("extra", &d.extra.to_string()),
                ("differ", &d.differ.to_string()),
            ],
        );
    }
    if check.unreadable_extra > 0 {
        say(
            c,
            MessageKey::DoctorDeepDeriveUnreadable,
            &[("count", &check.unreadable_extra.to_string())],
        );
    }
    say(
        c,
        match check.fingerprint {
            FingerprintState::Matches => MessageKey::DoctorDeepDeriveFingerprintOk,
            FingerprintState::Differs => MessageKey::DoctorDeepDeriveFingerprintDiffers,
            FingerprintState::Missing => MessageKey::DoctorDeepDeriveFingerprintMissing,
        },
        &[],
    );
    if check.import_ends > 0 {
        say(
            c,
            MessageKey::DoctorDeepDeriveImportEnds,
            &[("count", &check.import_ends.to_string())],
        );
    }
    if !check.mismatched() {
        say(c, MessageKey::DoctorDeepDeriveOk, &[]);
        return false;
    }
    // 指紋が合わない・足す `end` があれば、次の起動の導出が直す。指紋が合うのに単位が違えば、起動の軽い検査では
    // 導き直さないので、`evorag rebuild` を案内する (03 §10.1 の細目)。
    say(
        c,
        if check.fingerprint != FingerprintState::Matches || check.import_ends > 0 {
            MessageKey::DoctorDeepDeriveMismatchRestart
        } else {
            MessageKey::DoctorDeepDeriveMismatchRebuild
        },
        &[],
    );
    true
}

/// 変わった分だけ読む突き合わせの照合 (03 §10.1、v0.6 の根) を、側ごとの件数の行にして示す。食い違いがあれば真。
/// v0.5 の形式の根では何も示さない。
fn keys_lines(
    c: &Catalog,
    copy: &evorag_core::deep::RootCopy,
    lang: evorag_types::PromptLanguage,
    memory_role_configured: bool,
) -> bool {
    use evorag_core::deep::{KeysSide, keys_check};
    let check = keys_check(copy, lang, memory_role_configured);
    if check.segments == KeysSide::NotApplicable && check.units == KeysSide::NotApplicable {
        return false;
    }
    say(c, MessageKey::DoctorDeepKeysStart, &[]);
    for (label, side) in [
        (MessageKey::DoctorKeysSegments, check.segments),
        (MessageKey::DoctorKeysUnits, check.units),
    ] {
        let name = c.key(label);
        match side {
            KeysSide::NotApplicable => {}
            KeysSide::Full => say(c, MessageKey::DoctorDeepKeysFull, &[("side", &name)]),
            KeysSide::Unavailable => {
                say(c, MessageKey::DoctorDeepKeysUnavailable, &[("side", &name)]);
            }
            KeysSide::Compared {
                pending,
                compared,
                missing,
                extra,
                differ,
            } => say(
                c,
                MessageKey::DoctorDeepKeysCompared,
                &[
                    ("side", &name),
                    ("pending", &pending.to_string()),
                    ("compared", &compared.to_string()),
                    ("missing", &missing.to_string()),
                    ("extra", &extra.to_string()),
                    ("differ", &differ.to_string()),
                ],
            ),
        }
    }
    if check.mismatched() {
        say(c, MessageKey::DoctorDeepKeysMismatch, &[]);
        true
    } else {
        say(c, MessageKey::DoctorDeepKeysOk, &[]);
        false
    }
}

/// `index.changed` と単位の索引の行 (v0.6、03 §10)。件数と状態だけで、値を出さない。
fn index_lines(c: &Catalog, r: &evorag_core::root_report::IndexReport) -> Vec<String> {
    use evorag_core::root_report::{NextRead, UnitIndexState};
    let mut out = Vec::new();
    let segments = c.key(MessageKey::DoctorKeysSegments);
    let units = c.key(MessageKey::DoctorKeysUnits);
    let mut all: Vec<&str> = Vec::new();
    if r.all_segments {
        all.push(&segments);
    }
    if r.all_units {
        all.push(&units);
    }
    let all = if all.is_empty() {
        c.key(MessageKey::DoctorIndexChangedAllNone)
    } else {
        all.join(", ")
    };
    out.push(c.with(
        MessageKey::DoctorIndexChanged,
        &[
            ("segments", &r.segments.to_string()),
            ("units", &r.units.to_string()),
            ("all", &all),
        ],
    ));
    for (side, next) in [(&segments, r.segment_keys), (&units, r.unit_keys)] {
        out.push(match next {
            NextRead::Nothing => c.with(MessageKey::DoctorIndexNextNothing, &[("side", side)]),
            NextRead::Changed(n) => c.with(
                MessageKey::DoctorIndexNextChanged,
                &[("side", side), ("count", &n.to_string())],
            ),
            NextRead::All => c.with(MessageKey::DoctorIndexNextAll, &[("side", side)]),
        });
    }
    match &r.unit_index {
        UnitIndexState::Missing => out.push(c.with(MessageKey::DoctorUnitIndexMissing, &[])),
        UnitIndexState::Unreadable => {
            out.push(c.with(MessageKey::DoctorUnitIndexUnreadable, &[]));
        }
        UnitIndexState::Ready {
            name,
            units,
            vectors,
            embed_key,
            derive_matches,
        } => {
            let model = embed_key.as_deref().map_or_else(
                || c.key(MessageKey::DoctorUnitIndexNoModel),
                |k| k.get(..12).unwrap_or(k).to_owned(),
            );
            out.push(c.with(
                MessageKey::DoctorUnitIndex,
                &[
                    ("name", name),
                    ("units", &units.to_string()),
                    ("vectors", &vectors.to_string()),
                    ("model", &model),
                ],
            ));
            out.push(c.with(
                if *derive_matches {
                    MessageKey::DoctorUnitIndexDeriveOk
                } else {
                    MessageKey::DoctorUnitIndexDeriveDiffers
                },
                &[],
            ));
        }
    }
    out
}

/// 忘れた値の残りの走査 (03 §10.1) を、進み具合と置き場所ごとの件数の行にして示す。残りか確かめられないものが
/// ある・走査できなければ真。
fn forget_lines(
    c: &Catalog,
    copy: &evorag_core::deep::RootCopy,
    backup_dir: Option<&Path>,
    lang: evorag_types::PromptLanguage,
) -> bool {
    use evorag_core::deep::{Leftovers, ScanError, forget_scan};
    let scan = match forget_scan(copy, backup_dir, lang) {
        Ok(scan) => scan,
        Err(ScanError::DirectivesUnreadable) => {
            say(c, MessageKey::DoctorDeepForgetDirectivesUnreadable, &[]);
            return true;
        }
        Err(e @ ScanError::Read(_)) => {
            say(
                c,
                MessageKey::DoctorDeepFailed,
                &[("detail", &e.to_string())],
            );
            return true;
        }
    };
    if scan.forgets == 0 {
        say(c, MessageKey::DoctorDeepForgetNone, &[]);
        return false;
    }
    say(
        c,
        MessageKey::DoctorDeepForgetStart,
        &[("count", &scan.forgets.to_string())],
    );
    if scan.key_missing {
        say(c, MessageKey::DoctorDeepForgetKeyUnavailable, &[]);
    }
    let place = |key: MessageKey, l: &Leftovers| {
        say(
            c,
            key,
            &[
                ("left", &l.left.to_string()),
                ("unknown", &l.unknown.to_string()),
            ],
        );
    };
    place(MessageKey::DoctorDeepForgetTurns, &scan.turns);
    place(MessageKey::DoctorDeepForgetJournal, &scan.journal);
    place(MessageKey::DoctorDeepForgetLedgers, &scan.ledgers);
    place(MessageKey::DoctorDeepForgetUnits, &scan.units);
    place(MessageKey::DoctorDeepForgetChunks, &scan.chunks);
    place(MessageKey::DoctorDeepForgetIndex, &scan.index);
    place(MessageKey::DoctorDeepForgetQuarantine, &scan.quarantine);
    let b = &scan.backups;
    say(
        c,
        MessageKey::DoctorDeepForgetBackups,
        &[
            ("checked", &b.checked.to_string()),
            ("unopened", &b.unopened.to_string()),
        ],
    );
    if b.checked > 0 {
        say(
            c,
            MessageKey::DoctorDeepForgetBackupPlaces,
            &[
                ("turns", &b.turns.left.to_string()),
                ("turns_unknown", &b.turns.unknown.to_string()),
                ("ledgers", &b.ledgers.left.to_string()),
                ("ledgers_unknown", &b.ledgers.unknown.to_string()),
                ("quarantine", &b.quarantine.left.to_string()),
                ("quarantine_unknown", &b.quarantine.unknown.to_string()),
            ],
        );
    }
    if let Some(line) = backup_facts_line(c, &b.facts) {
        println!("{line}");
    }
    if scan.old_root > 0 {
        say(
            c,
            MessageKey::DoctorDeepForgetOldRoot,
            &[("count", &scan.old_root.to_string())],
        );
    }
    if !scan.found() {
        say(c, MessageKey::DoctorDeepForgetOk, &[]);
        return false;
    }
    // 次にすること (03 §10.1 の終了コード): データ根の中は次の起動の当て直しと導き直し (直らなければ repair)、
    // 退避は backups purge、古い根は reset --old。
    if scan.in_root() {
        say(c, MessageKey::DoctorDeepForgetNextRestart, &[]);
    }
    if scan.backups.any() {
        say(c, MessageKey::DoctorDeepForgetNextBackups, &[]);
    }
    if scan.old_root > 0 {
        say(c, MessageKey::DoctorDeepForgetNextOldRoot, &[]);
    }
    true
}

/// 今繋がっている chat と memory のサーバ (繋がらない・設定が無ければ `None`)。
struct Servers<'a> {
    chat: Option<&'a evorag_llm::ServerInfo>,
    memory: Option<&'a evorag_llm::ServerInfo>,
}

impl Servers<'_> {
    fn of(&self, role: &str) -> Option<&evorag_llm::ServerInfo> {
        match role {
            evorag_memory::ROLE_CHAT => self.chat,
            evorag_memory::ROLE_MEMORY => self.memory,
            _ => None,
        }
    }
}

/// 共有の置き場所に残った v0.4 の退避の事実の行 (v0.6、07 §5 の #363)。終了コード 1 の判定 (退避の残り) と同じ数
/// (忘れた値に当たる事実と、確かめられない事実) を示し、`backups purge` を添える。どちらも無ければ出さない。
fn backup_facts_line(c: &Catalog, facts: &evorag_core::deep::Leftovers) -> Option<String> {
    facts.any().then(|| {
        c.with(
            MessageKey::DoctorDeepForgetBackupFacts,
            &[
                ("left", &facts.left.to_string()),
                ("unknown", &facts.unknown.to_string()),
            ],
        )
    })
}

/// モデルの点検の結果 (06 §3.3)。役割ごとに、いちばん新しいもの。chat と memory は思考の行も出す (v0.6、06 §6.1)。
/// `budget` は設定の思考の予算 (`memory.reasoning_budget`)。B2 を出しうる役割 (chat と memory) は、スロットの文脈の
/// 長さが区切りの呼び出しに足りなければ、点検の失敗の英語の詳細の代わりに、専用の行を出す (v0.6、06 §2.1)。
fn show_probes(
    c: &Catalog,
    report: &evorag_store::inspect::Inspection,
    budget: u32,
    servers: &Servers<'_>,
) {
    let newest = newest_probes(report);
    if newest.is_empty() {
        say(c, MessageKey::DoctorProbeNone, &[]);
    }
    for (role, p) in &newest {
        let server = servers.of(role);
        let context = server.and_then(|s| b2_context_line(c, role, p, budget, s));
        // 今のサーバの様子が分かれば、文脈の長さの失敗の英語の詳細は出さない (点検の結果にだけ残す)。
        let shown = if server.is_some() && evorag_core::probe::b2_context_short(p) {
            let mut q = p.clone();
            q.error = None;
            std::borrow::Cow::Owned(q)
        } else {
            std::borrow::Cow::Borrowed(p)
        };
        for line in probe_lines(c, role, &shown)
            .into_iter()
            .chain(context)
            .chain(thinking_lines(c, role, p, budget))
        {
            println!("{line}");
        }
    }
}

/// B2 の文脈の長さの行 (v0.6、06 §2.1 の「`doctor` の専用の行」、07 §5): 役割 `role` (chat か memory) のサーバ
/// `server` のスロットの文脈の長さが、区切りの呼び出しに要る長さ (思考だけのモデルは思考の予算 `budget` を含む) に
/// 足りないときだけ、要る長さと今の長さと直し方を示す。`-c` は起動の引数を読めないので `n_ctx` × スロットの数で示す。
fn b2_context_line(
    c: &Catalog,
    role: &str,
    p: &ModelProbeBody,
    budget: u32,
    server: &evorag_llm::ServerInfo,
) -> Option<String> {
    if role != evorag_memory::ROLE_CHAT && role != evorag_memory::ROLE_MEMORY {
        return None;
    }
    let needed = evorag_core::probe::b2_context_needed(p, budget) as u64;
    let n_ctx = u64::from(server.n_ctx);
    if n_ctx >= needed {
        return None;
    }
    let slots = u64::from(server.total_slots.max(1));
    Some(c.with(
        MessageKey::DoctorB2Context,
        &[
            ("role", role),
            ("needed", &needed.to_string()),
            ("n_ctx", &n_ctx.to_string()),
            ("c", &(n_ctx * slots).to_string()),
            ("np", &slots.to_string()),
            ("c_needed", &(needed * slots).to_string()),
        ],
    ))
}

/// 役割ごとに、いちばん新しい点検の結果。
fn newest_probes(
    report: &evorag_store::inspect::Inspection,
) -> std::collections::BTreeMap<String, ModelProbeBody> {
    let mut newest: std::collections::BTreeMap<String, (evorag_types::Timestamp, ModelProbeBody)> =
        Default::default();
    for e in report
        .collected
        .get(evorag_memory::KIND_MODEL_PROBE)
        .into_iter()
        .flatten()
    {
        if let Ok(b) = e.body_as::<ModelProbeBody>()
            && newest
                .get(&b.role)
                .is_none_or(|(at, _)| *at <= e.updated_at)
        {
            newest.insert(b.role.clone(), (e.updated_at, b));
        }
    }
    newest.into_iter().map(|(k, (_, b))| (k, b)).collect()
}

/// 役割・model_key・`build_info` の、いちばん新しい点検の結果。
fn probe_for(
    report: &evorag_store::inspect::Inspection,
    role: &str,
    model_key: &str,
    build_info: &str,
) -> Option<ModelProbeBody> {
    report
        .collected
        .get(evorag_memory::KIND_MODEL_PROBE)
        .into_iter()
        .flatten()
        .filter_map(|e| Some((e.updated_at, e.body_as::<ModelProbeBody>().ok()?)))
        .filter(|(_, b)| b.role == role && b.model_key == model_key && b.build_info == build_info)
        .max_by_key(|(at, _)| *at)
        .map(|(_, b)| b)
}

/// 点検の結果が、今の要求の付け足し `extra` と思考の予算 `budget` で点検したもので、型縛りの補助の呼び出し (区切りの
/// 呼び出し) に使えないか (06 §3.3。memory_role.rs と同じ判定で、B2 の型の点検に通らないものを含む。点検し直す結果と、
/// v0.5 の根で B2 の型をまだ点検していない結果は、まだ分からないとして数えない)。v0.6 の点検で思考だけのモデルと
/// 分かったものは、思考を切れないだけでは使えないとしない (06 §6.1)。v0.5 までの点検で通らなかった結果は、点検し直す
/// ので数えない。
fn probe_unusable(p: &ModelProbeBody, extra: &evorag_llm::RequestExtra, budget: u32) -> bool {
    evorag_core::probe::is_current(p, extra, budget)
        && !evorag_core::probe::unclassified(p)
        && !(p.structured_ok == Some(true)
            && (p.thinking_off != Some(false) || evorag_core::probe::thinking_only(p))
            && p.b2_ok != Some(false))
}

/// 設定した memory の役割と、そのサーバの様子 (繋いだ結果)。
type MemoryServer = (
    crate::config::RoleConfig,
    Result<evorag_llm::ServerInfo, evorag_llm::LlmError>,
);

/// 設定した memory のサーバに繋いで、様子を求める (設定が無ければ `None`)。10 秒で諦める。
fn memory_server(
    cfg: &crate::config::Config,
    rt: &tokio::runtime::Runtime,
) -> Option<MemoryServer> {
    let r = cfg.memory_role()?;
    let connected = Endpoint::new(&r.url, r.api_key.clone(), cfg.llm.allow_remote)
        .and_then(|e| HttpClient::new(e, RetryPolicy { delays: Vec::new() }))
        .map(|client| client.with_model(r.model.clone()));
    let info = match connected {
        Ok(client) => rt.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                client.health().await?;
                client.server_info().await
            })
            .await
            .unwrap_or_else(|_| Err(evorag_llm::LlmError::Connect("timed out".into())))
        }),
        Err(e) => Err(e),
    };
    Some((r, info))
}

/// memory の役割と縮退 (06 §2.1)。設定した memory のサーバに繋いで、記録と点検の結果と比べる。chat の点検の結果は、
/// 今繋がっている chat のモデル (`chat`) のものだけを見る。
fn show_memory(
    c: &Catalog,
    cfg: &crate::config::Config,
    report: &evorag_store::inspect::Inspection,
    chat: Option<&evorag_llm::ServerInfo>,
    memory: Option<&MemoryServer>,
) {
    let chat_extra = cfg.chat_aux_request_extra();
    let chat_unusable = chat
        .and_then(|s| {
            probe_for(
                report,
                evorag_memory::ROLE_CHAT,
                &s.model_key,
                &s.build_info,
            )
        })
        .is_some_and(|p| probe_unusable(&p, &chat_extra, cfg.reasoning_budget()));
    let Some((r, info)) = memory else {
        say(c, MessageKey::DoctorMemoryDefault, &[]);
        if chat_unusable {
            say(c, MessageKey::DoctorMemoryStopped, &[]);
        }
        return;
    };
    let recorded = report
        .collected
        .get(evorag_memory::KIND_MODEL_BINDING)
        .into_iter()
        .flatten()
        .filter_map(|e| e.body_as::<ModelBindingBody>().ok())
        .find(|b| b.role == evorag_memory::ROLE_MEMORY)
        .map(|b| b.current);
    let fallback = match info {
        Err(e) => {
            say(
                c,
                MessageKey::DoctorMemoryUnreachable,
                &[("url", &r.url), ("detail", &e.to_string())],
            );
            true
        }
        Ok(info) => {
            let now = evorag_core::origin(info);
            match &recorded {
                None => {
                    say(
                        c,
                        MessageKey::DoctorMemoryNotRecorded,
                        &[("url", &r.url), ("file", &now.file_name)],
                    );
                    false
                }
                Some(rec) if rec.model_key != now.model_key => {
                    say(
                        c,
                        MessageKey::DoctorMemoryMismatch,
                        &[("recorded", &rec.file_name), ("connected", &now.file_name)],
                    );
                    true
                }
                Some(_) => {
                    let failed = probe_for(
                        report,
                        evorag_memory::ROLE_MEMORY,
                        &now.model_key,
                        &now.build_info,
                    )
                    .is_some_and(|p| {
                        probe_unusable(&p, &cfg.memory_request_extra(), cfg.reasoning_budget())
                    });
                    if failed {
                        say(c, MessageKey::DoctorMemoryProbeFailed, &[]);
                    } else {
                        say(
                            c,
                            MessageKey::DoctorMemoryOk,
                            &[("url", &r.url), ("file", &now.file_name)],
                        );
                    }
                    failed
                }
            }
        }
    };
    if fallback && chat_unusable {
        say(c, MessageKey::DoctorMemoryStopped, &[]);
    }
}

/// v0.5 の根で示す項目 (03 §10 の `doctor` の行の「v0.5 から」)。取り込みの記録と古い根の処分の状態、導出の指紋、
/// 台帳の数と段ごとの区切りの数と残りの区切りの数、どの単位にも当たらなかった取り込みの private の数、欠けた組の
/// ジャーナルの行の数。データ根を読むだけで開いて求め (llama-server に繋がない)、件数と状態だけを示す (NFR-502)。
///
/// 続けて失敗して区切りの呼び出しを止めているか (04 §5.2.1 の「続けて失敗したとき」) は示さない: 止めは書き手の
/// プロセスの中だけで数え、次の起動で解くので、TUI と `evorag sleep` を閉じてから動く `doctor` には残っていない
/// (点検に通らずに止めているときは、memory の役割の行が示す)。
fn show_v05(
    c: &Catalog,
    cfg: &crate::config::Config,
    data_root: &Path,
    report: &evorag_store::inspect::Inspection,
) {
    use evorag_core::root_report::{self, FingerprintState, ImportedPrivates, OldRoot};
    use evorag_store::meta;
    let n = |v: usize| v.to_string();
    // 取り込みの記録と古い根の処分の状態 (取り込んだ根だけ)。
    if let Some(source) = report.meta.get(meta::IMPORT_SOURCE) {
        match report
            .meta
            .get(meta::IMPORT_REPORT)
            .map(|r| root_report::import_summary(r))
        {
            Some(Some(s)) => {
                let copied = s.kinds.values().sum::<u64>() + s.directives;
                let excluded = s.excluded.values().sum::<u64>();
                say(
                    c,
                    MessageKey::DoctorImportReport,
                    &[
                        ("copied", &copied.to_string()),
                        ("directives", &s.directives.to_string()),
                        ("without_at", &s.without_at.to_string()),
                        ("excluded", &excluded.to_string()),
                        ("v04_ended", &s.v04_ended.to_string()),
                    ],
                );
                for (kind, count) in &s.kinds {
                    say(
                        c,
                        MessageKey::DoctorImportReportKind,
                        &[("kind", kind), ("count", &count.to_string())],
                    );
                }
                for (reason, count) in &s.excluded {
                    let label = match reason.as_str() {
                        "turn_without_session" => {
                            c.key(MessageKey::DoctorImportExcludedTurnWithoutSession)
                        }
                        "redaction_mismatch" => {
                            c.key(MessageKey::DoctorImportExcludedRedactionMismatch)
                        }
                        "target_not_copied" => {
                            c.key(MessageKey::DoctorImportExcludedTargetNotCopied)
                        }
                        "deleted" => c.key(MessageKey::DoctorImportExcludedDeleted),
                        other => other.to_owned(),
                    };
                    say(
                        c,
                        MessageKey::DoctorImportReportExcluded,
                        &[("reason", &label), ("count", &count.to_string())],
                    );
                }
            }
            Some(None) => say(c, MessageKey::DoctorImportReportUnreadable, &[]),
            None => println!("{}", crate::import::unfinished_import_text(c, data_root)),
        }
        match report
            .meta
            .get(meta::IMPORT_OLD_ROOT)
            .map(|v| root_report::old_root_state(v))
        {
            Some(OldRoot::Kept) => {
                let path = evorag_store::reset::ImportSource::parse(source)
                    .map(|s| s.path.display().to_string())
                    .unwrap_or_default();
                say(c, MessageKey::DoctorImportOldRootKept, &[("path", &path)]);
            }
            Some(OldRoot::Disposed(at)) => {
                say(c, MessageKey::DoctorImportOldRootDisposed, &[("at", &at)]);
            }
            Some(OldRoot::Unknown) | None => say(c, MessageKey::DoctorImportOldRootUnknown, &[]),
        }
    }
    let lang = report
        .meta
        .get(meta::PROMPT_LANGUAGE)
        .and_then(|s| evorag_types::PromptLanguage::parse(s))
        .unwrap_or_else(|| cfg.prompt_language());
    let now = evorag_types::Clock::now(&evorag_types::SystemClock).as_millis();
    let memory_configured = cfg.memory_role().is_some();
    if let Ok(Some(r)) = evorag_store::inspect::with_read(data_root, |r| {
        root_report::report(r, lang, memory_configured, now)
    }) {
        // 導出の指紋 (03 §3.1.1) と、最後の導出で数えた理由の件数 (04 §5.3)。
        match &r.derive {
            Some(d) => {
                say(
                    c,
                    match d.fingerprint {
                        FingerprintState::Matches => MessageKey::DoctorDeriveFingerprintOk,
                        FingerprintState::Differs => MessageKey::DoctorDeriveFingerprintDiffers,
                        FingerprintState::Missing => MessageKey::DoctorDeriveFingerprintMissing,
                    },
                    &[],
                );
                if d.selection_changed {
                    say(c, MessageKey::DoctorDeriveSelectionChanged, &[]);
                }
                if let Some(counts) = &d.counts {
                    for line in derive_count_lines(c, counts) {
                        println!("{line}");
                    }
                }
            }
            None => say(c, MessageKey::DoctorDeriveUnreadable, &[]),
        }
        // 台帳の数・段ごとの区切りの数・残りの区切りの数 (04 §5.2.1)。
        match (&r.ledgers, &r.derive) {
            (Some(l), Some(d)) => {
                say(
                    c,
                    MessageKey::DoctorLedgers,
                    &[
                        ("total", &n(l.total)),
                        ("invalid", &n(l.invalid)),
                        ("partial", &n(l.partial)),
                        ("failed", &n(l.failed)),
                    ],
                );
                for s in &l.by_selection {
                    let model = s.file_name.clone().unwrap_or_else(|| {
                        format!(
                            "model_key {}",
                            s.model_key.get(..12).unwrap_or(&s.model_key)
                        )
                    });
                    say(
                        c,
                        if s.fallback {
                            MessageKey::DoctorLedgersSelectionFallback
                        } else {
                            MessageKey::DoctorLedgersSelection
                        },
                        &[
                            ("variant", &s.variant),
                            ("model", &model),
                            ("count", &n(s.count)),
                        ],
                    );
                }
                let st = &l.stages;
                say(
                    c,
                    MessageKey::DoctorLedgersStages,
                    &[
                        ("segments", &n(l.segments)),
                        ("current", &n(st.current)),
                        ("previous", &n(st.previous)),
                        ("latest", &n(st.latest)),
                        ("mismatch", &n(st.version_mismatch)),
                        ("none", &n(st.none)),
                        ("unledgered", &n(l.closed_without_ledger)),
                    ],
                );
                say(
                    c,
                    MessageKey::DoctorLedgersRemaining,
                    &[
                        ("count", &n(l.remaining)),
                        ("needs", &n(l.needs_call)),
                        ("redo", &n(l.remaining - l.needs_call)),
                    ],
                );
                if l.newer > 0 {
                    say(c, MessageKey::DoctorLedgersNewer, &[("count", &n(l.newer))]);
                }
                // 呼ぶのをやめた区切り (v0.6、07 §5): 理由ごとの `failed` の区切りの数。
                for line in failed_lines(c, &l.failed_by_reason) {
                    println!("{line}");
                }
                say(
                    c,
                    if d.basis == root_report::SelectionBasis::Recorded {
                        MessageKey::DoctorLedgersBasisRecorded
                    } else {
                        MessageKey::DoctorLedgersBasisRole
                    },
                    &[],
                );
            }
            _ => say(c, MessageKey::DoctorLedgersUnreadable, &[]),
        }
        // どの単位にも当たらなかった取り込みの private (04 §7.5、AC-FR-219-4)。
        match r.imported_privates {
            Some(ImportedPrivates::NotImported) => {}
            Some(ImportedPrivates::Unmatched(0)) => {
                say(c, MessageKey::DoctorImportedPrivatesNone, &[]);
            }
            Some(ImportedPrivates::Unmatched(count)) => {
                say(
                    c,
                    MessageKey::DoctorImportedPrivates,
                    &[("count", &n(count))],
                );
            }
            Some(ImportedPrivates::NotDerived) => {
                say(c, MessageKey::DoctorImportedPrivatesNotDerived, &[]);
            }
            Some(ImportedPrivates::KeyUnavailable) => {
                say(c, MessageKey::DoctorImportedPrivatesKeyUnavailable, &[]);
            }
            Some(ImportedPrivates::DirectivesUnreadable) | None => {
                say(c, MessageKey::DoctorImportedPrivatesUnreadable, &[]);
            }
        }
    }
    // `index.changed` と単位の索引 (v0.6、03 §10)。
    if let Ok(Some(Some(ix))) = evorag_store::inspect::with_read(data_root, |r| {
        evorag_core::root_report::index_report(data_root, r)
    }) {
        for line in index_lines(c, &ix) {
            println!("{line}");
        }
    }
    // 当てずに数えた指示 (v0.6、03 §10・04 §7.5)。
    if let Ok(Some(counts)) =
        evorag_store::inspect::with_read(data_root, |r| root_report::directive_counts(r, lang))
    {
        for line in directive_count_lines(c, counts.as_ref()) {
            println!("{line}");
        }
    }
    // 欠けた組のジャーナルの行 (03 §6 の「そろわない組」。忘れる・削除のやり直しを勧める)。
    let partial = report
        .meta
        .get(meta::JOURNAL_PARTIAL_GROUPS)
        .map_or(0, |v| root_report::partial_group_records(v));
    if partial > 0 {
        say(
            c,
            MessageKey::DoctorPartialGroups,
            &[("count", &n(partial))],
        );
    }
}

/// v0.6 で足す行 (07 §5 の「`evorag doctor` の v0.6 で足す行」): 機能のスイッチ、学習、開発側の表の `meta` の一致。
/// データ根を読むだけで開いて求め、記録の種類の名前と件数だけを示す (NFR-502)。`memory_configured` は `llm.memory`
/// を設定したか (設定しなければ、memory の役割は chat のモデルで動く)。
fn show_v06(
    c: &Catalog,
    cfg: &crate::config::Config,
    data_root: &Path,
    report: &evorag_store::inspect::Inspection,
    servers: &Servers<'_>,
    memory_configured: bool,
) {
    use evorag_core::switch_report;
    let now = evorag_types::Clock::now(&evorag_types::SystemClock);
    let read = evorag_store::inspect::with_read(data_root, |r| {
        (
            switch_report::feature_records(r),
            switch_report::learning_report(r, now),
        )
    });
    if let Ok(Some((records, learning))) = read {
        let switches = SwitchState {
            learning: cfg.learning_switches(),
            priority: cfg.priority_switches(),
            organize: cfg.sleep().organize,
            titles: cfg.sleep().topic_titles,
        };
        for line in switch_lines(c, &switches, &records)
            .into_iter()
            .chain(learning_lines(c, learning.as_ref(), cfg.approval_ignored()))
        {
            println!("{line}");
        }
    }
    let lang = report
        .meta
        .get(evorag_store::meta::PROMPT_LANGUAGE)
        .and_then(|s| evorag_types::PromptLanguage::parse(s))
        .unwrap_or_else(|| cfg.prompt_language());
    let tables = switch_report::bundled_tables(lang.as_str());
    // memory の役割は、設定しなければ chat のモデルで動く (06 §2.1)。
    let memory = if memory_configured {
        servers.memory
    } else {
        servers.chat
    };
    for (role, server) in [
        (evorag_memory::ROLE_MEMORY, memory),
        (evorag_memory::ROLE_CHAT, servers.chat),
    ] {
        if let Some(s) = server {
            for line in table_lines(c, tables, role, s) {
                println!("{line}");
            }
        }
    }
}

/// 機能のスイッチ (設定から読んだもの。`priority` は `learning.enabled` を畳んだもの)。
struct SwitchState {
    learning: evorag_core::LearningSwitches,
    priority: evorag_core::PrioritySwitches,
    organize: bool,
    titles: bool,
}

/// 機能のスイッチの行 (v0.6、07 §5 の「機能のスイッチ」、07 §4.2 の「機能ごとのスイッチの約束」): 切っている機能
/// ごとに、その機能の残っている記録の種類と数を示す。どれも切っていなければ 1 行で示す。`learning.enabled = false`
/// は段・別名の鍵・明示の対をまとめて 1 行にする。`memory.organize = false` なら見出しの行は出さない (効かない)。
fn switch_lines(
    c: &Catalog,
    s: &SwitchState,
    r: &evorag_core::switch_report::FeatureRecords,
) -> Vec<String> {
    use evorag_core::switch_report as st;
    let mut out = Vec::new();
    let mut row = |feature: MessageKey, key: &str, items: &[(MessageKey, usize)]| {
        let items: Vec<String> = items
            .iter()
            .filter(|(_, n)| *n > 0)
            .map(|(k, n)| c.with(*k, &[("count", &n.to_string())]))
            .collect();
        let feature = c.key(feature);
        out.push(if items.is_empty() {
            c.with(
                MessageKey::DoctorSwitchOffNone,
                &[("feature", &feature), ("key", key)],
            )
        } else {
            c.with(
                MessageKey::DoctorSwitchOff,
                &[
                    ("feature", &feature),
                    ("key", key),
                    ("items", &items.join(&c.key(MessageKey::UiSepComma))),
                ],
            )
        });
    };
    let learning = |stages: &[&str]| {
        let (cases, learned, adoptions) = r.learning(stages);
        [
            (MessageKey::DoctorRecordCases, cases),
            (MessageKey::DoctorRecordLearned, learned),
            (MessageKey::DoctorRecordAdoptions, adoptions),
        ]
    };
    if s.learning.enabled {
        for (on, feature, key, stages) in [
            (
                s.learning.recall,
                MessageKey::DoctorFeatureRecall,
                "learning.recall",
                &[st::STAGE_RECALL][..],
            ),
            (
                s.learning.variant,
                MessageKey::DoctorFeatureVariant,
                "learning.variant",
                &[st::STAGE_VARIANT][..],
            ),
            (
                s.learning.dictionary,
                MessageKey::DoctorFeatureDictionary,
                "learning.dictionary",
                &[st::STAGE_DICTIONARY, st::STAGE_ENTITY_ALIAS][..],
            ),
            (
                s.learning.query_words,
                MessageKey::DoctorFeatureQueryWords,
                "learning.query_words",
                &[st::STAGE_QUERY_WORDS][..],
            ),
        ] {
            if !on {
                row(feature, key, &learning(stages));
            }
        }
        if !s.priority.alias_keys {
            row(
                MessageKey::DoctorFeatureAliasKeys,
                "learning.alias_keys",
                &[(MessageKey::DoctorRecordAliases, r.aliases)],
            );
        }
        if !s.priority.pair_priority {
            row(
                MessageKey::DoctorFeaturePairPriority,
                "learning.pair_priority",
                &[],
            );
        }
    } else {
        let mut items = learning(&[]).to_vec();
        items.push((MessageKey::DoctorRecordAliases, r.aliases));
        row(
            MessageKey::DoctorFeatureLearning,
            "learning.enabled",
            &items,
        );
    }
    if !s.organize {
        row(
            MessageKey::DoctorFeatureOrganize,
            "memory.organize",
            &[
                (MessageKey::DoctorRecordTopics, r.topics),
                (MessageKey::DoctorRecordTitles, r.titles),
            ],
        );
    } else if !s.titles {
        row(
            MessageKey::DoctorFeatureTopicTitles,
            "memory.topic_titles",
            &[(MessageKey::DoctorRecordTitles, r.titles)],
        );
    }
    if !s.priority.priority {
        row(
            MessageKey::DoctorFeaturePriority,
            "memory.priority",
            &[(MessageKey::DoctorRecordPins, r.pins)],
        );
    }
    if out.is_empty() {
        out.push(c.key(MessageKey::DoctorSwitchesOn));
    }
    out
}

/// 学習の行 (v0.6、07 §5 の「学習」): 確認待ちの候補の数、見張りの間の採用、最後の自動の巻き戻し。採用の記録を
/// 読めなければ数えられないと示す。`approval_ignored` (`learning.require_approval = false` を書いた) なら、使えない
/// ことを添える (起動の標準エラーの警告と同じ知らせ、07 §4.2)。
fn learning_lines(
    c: &Catalog,
    report: Option<&evorag_core::switch_report::LearningReport>,
    approval_ignored: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    match report {
        None => out.push(c.key(MessageKey::DoctorLearningUnreadable)),
        Some(r) => {
            out.push(c.with(
                MessageKey::DoctorLearning,
                &[("pending", &r.pending.to_string())],
            ));
            for w in &r.watching {
                out.push(c.with(
                    MessageKey::DoctorLearningWatching,
                    &[
                        ("stage", &w.stage),
                        ("fires", &w.fires.to_string()),
                        ("need", &w.need.to_string()),
                        (
                            "until",
                            &evorag_core::localtime::datetime(w.until.as_millis()),
                        ),
                    ],
                ));
            }
            if let Some(b) = &r.last_auto_rollback {
                out.push(c.with(
                    MessageKey::DoctorLearningRolledBack,
                    &[
                        ("stage", &b.stage),
                        ("at", &evorag_core::localtime::datetime(b.at.as_millis())),
                        ("reason", b.reason.as_deref().unwrap_or("-")),
                    ],
                ));
            }
        }
    }
    if approval_ignored {
        out.push(c.key(MessageKey::DoctorLearningApprovalIgnored));
    }
    out
}

/// 開発側の表の行 (v0.6、13 §10.3 の「(2) の一致は `doctor` に示す」、AC-FR-611-1): 役割 `role` のモデル (サーバ
/// `server`) が、model_key ではなく `meta` の 3 値で表の行に当たったときだけ、表・役割・ファイル名・行の model_key の
/// 先頭を示す。
fn table_lines(
    c: &Catalog,
    tables: &evorag_core::switch_report::Tables,
    role: &str,
    server: &evorag_llm::ServerInfo,
) -> Vec<String> {
    let file = evorag_core::origin(server).file_name;
    evorag_core::switch_report::table_meta_matches(tables, role, &server.model_key, &server.meta)
        .into_iter()
        .map(|m| {
            c.with(
                MessageKey::DoctorTableMeta,
                &[
                    ("table", m.table.name()),
                    ("role", role),
                    ("model", &file),
                    ("row", &m.row),
                ],
            )
        })
        .collect()
}

/// 当てずに数えた指示の数 (v0.6、03 §10 の `doctor` の行、04 §7.5) を、理由ごとに利用者に見せる行にする。数だけを
/// 示し、値は示さない。知らない `op` の指示があれば、後の版が書いた指示を当てていないことを添える。`counts` が
/// `None` なら、読めない指示があって数えられないことを示す。
fn directive_count_lines(
    c: &Catalog,
    counts: Option<&evorag_memory::apply::DirectiveCounts>,
) -> Vec<String> {
    let Some(d) = counts else {
        return vec![c.key(MessageKey::DoctorDirectivesSkippedUnreadable)];
    };
    let items: Vec<String> = [
        (MessageKey::DirectiveSkipUnknownOp, d.unknown),
        (
            MessageKey::DirectiveSkipUnmatchedCancel,
            d.unmatched_cancels,
        ),
        (MessageKey::DirectiveSkipEarlyCancel, d.early_cancels),
        (MessageKey::DirectiveSkipIncomplete, d.incomplete),
        (MessageKey::DirectiveSkipUnreadableKeys, d.unreadable_keys),
        (MessageKey::DirectiveSkipOtherNorm, d.other_norm),
    ]
    .into_iter()
    .filter(|(_, n)| *n > 0)
    .map(|(key, n)| format!("{} {n}", c.key(key)))
    .collect();
    if items.is_empty() {
        return vec![c.key(MessageKey::DoctorDirectivesSkippedNone)];
    }
    let mut out = vec![c.with(
        MessageKey::DoctorDirectivesSkipped,
        &[("items", &items.join(&c.key(MessageKey::UiSepComma)))],
    )];
    if d.unknown > 0 {
        out.push(c.key(MessageKey::DoctorDirectivesSkippedNewer));
    }
    out
}

/// 最後の導出で数えた理由の件数 (04 §5.3 の「数えた理由」、OQ-56 の 3) を、利用者に見せる行にする。理由の名前
/// (04 §5.3 の「数えた理由の名前」) と件数だけを示し、値は示さない (NFR-502)。組 (関門・別に数えた候補・訂正・
/// 畳み) を分けて示す (同じ名前の `quoted`・`forgotten` を取り違えないため)。
fn derive_count_lines(c: &Catalog, counts: &evorag_core::root_report::DeriveCounts) -> Vec<String> {
    let mut out = vec![c.with(
        MessageKey::DoctorDeriveCounts,
        &[("units", &counts.units.to_string())],
    )];
    let groups = [
        (MessageKey::DoctorDeriveCountsGates, &counts.gates),
        (MessageKey::DoctorDeriveCountsNotes, &counts.notes),
        (
            MessageKey::DoctorDeriveCountsCorrections,
            &counts.corrections,
        ),
        (MessageKey::DoctorDeriveCountsFold, &counts.fold),
    ];
    for (group, reasons) in groups {
        let items = if reasons.is_empty() {
            c.key(MessageKey::DoctorDeriveCountsNone)
        } else {
            reasons
                .iter()
                .map(|(name, count)| format!("{name} {count}"))
                .collect::<Vec<_>>()
                .join(&c.key(MessageKey::UiSepComma))
        };
        out.push(c.with(
            MessageKey::DoctorDeriveCountsGroup,
            &[("group", &c.key(group)), ("items", &items)],
        ));
    }
    if counts.mismatched > 0 {
        out.push(c.with(
            MessageKey::DoctorDeriveCountsMismatched,
            &[("count", &counts.mismatched.to_string())],
        ));
    }
    out
}

/// 点検の結果を、利用者に見せる行にする (`doctor` と `setup` で使う)。
pub fn probe_lines(c: &Catalog, role: &str, p: &ModelProbeBody) -> Vec<String> {
    let num = |v: Option<String>| v.unwrap_or_else(|| "-".to_owned());
    let mut out = Vec::new();
    if let Some(e) = &p.error {
        out.push(c.with(
            MessageKey::DoctorProbeFailed,
            &[("role", role), ("detail", e)],
        ));
    }
    match role {
        evorag_memory::ROLE_CHAT | evorag_memory::ROLE_MEMORY => {
            let memory = role == evorag_memory::ROLE_MEMORY;
            // 状態の行と同じ判定 (B2 の型の点検に通らないことも、型縛りの出力が使えないとして示す、06 §3.3)。
            let issues: Vec<String> = evorag_core::probe::issues(p)
                .into_iter()
                .map(|issue| {
                    c.key(match issue {
                        ProbeIssue::ThinkingNotOff if memory => {
                            MessageKey::UiProbeMemoryThinkingNotOff
                        }
                        ProbeIssue::ThinkingNotOff => MessageKey::UiProbeThinkingNotOff,
                        ProbeIssue::StructuredBroken => MessageKey::UiProbeStructuredBroken,
                    })
                })
                .collect();
            let issues = if issues.is_empty() {
                c.key(MessageKey::DoctorProbeNoIssue)
            } else {
                c.with(
                    MessageKey::DoctorProbeIssues,
                    &[("issues", &issues.join(&c.key(MessageKey::UiSepSentence)))],
                )
            };
            out.push(c.with(
                if memory {
                    MessageKey::DoctorProbeMemory
                } else {
                    MessageKey::DoctorProbeChat
                },
                &[
                    ("prompt", &num(p.prompt_tps.map(|v| v.to_string()))),
                    ("gen", &num(p.gen_tps.map(|v| v.to_string()))),
                    ("issues", &issues),
                ],
            ));
            // 点検が思考を切る指定を自動で足した (06 §3.3、OQ-52)。
            if p.aux_thinking_off == Some(true) {
                out.push(c.key(if memory {
                    MessageKey::DoctorProbeMemoryAuxThinkingOff
                } else {
                    MessageKey::DoctorProbeAuxThinkingOff
                }));
            }
            // 要求の指定を足しても思考を切れないモデルには、llama-server の `--reasoning-budget 0` を案内する
            // (06 §2.1・§3.3、S-17 の 5)。
            if memory && p.thinking_off == Some(false) && p.aux_thinking_off != Some(true) {
                out.push(c.key(MessageKey::DoctorProbeReasoningBudget));
            }
        }
        evorag_memory::ROLE_EMBED if p.error.is_none() => out.push(c.with(
            MessageKey::DoctorProbeEmbed,
            &[
                ("dims", &num(p.dims.map(|v| v.to_string()))),
                ("ms", &num(p.embed_ms.map(|v| v.to_string()))),
            ],
        )),
        evorag_memory::ROLE_RERANK if p.error.is_none() => out.push(c.with(
            MessageKey::DoctorProbeRerank,
            &[("ms", &num(p.rerank6_ms.map(|v| v.to_string())))],
        )),
        _ => {}
    }
    out
}

/// 思考の行 (v0.6、06 §6.1 の「`doctor` の表示」)。chat と memory の点検の結果だけ。`budget` は設定の思考の予算
/// (`memory.reasoning_budget`)。思考の本文は点検の結果に無いので出さない。
pub fn thinking_lines(c: &Catalog, role: &str, p: &ModelProbeBody, budget: u32) -> Vec<String> {
    use evorag_core::probe::{THINKING_INLINE, Thinking, thinking_of};
    let mut out = Vec::new();
    if role != evorag_memory::ROLE_CHAT && role != evorag_memory::ROLE_MEMORY {
        return out;
    }
    match thinking_of(p) {
        Some(Thinking::None) => out.push(c.key(MessageKey::DoctorProbeThinkingNone)),
        Some(Thinking::Off) => out.push(c.key(if p.aux_thinking_off == Some(true) {
            MessageKey::DoctorProbeThinkingOffAuto
        } else {
            MessageKey::DoctorProbeThinkingOffConfig
        })),
        Some(t @ (Thinking::Kept | Thinking::Always)) => {
            if t == Thinking::Kept {
                out.push(c.key(MessageKey::DoctorProbeThinkingKept));
            }
            let b2 = p
                .b2_reasoning
                .map_or_else(|| "-".to_owned(), |n| n.to_string());
            out.push(c.with(
                MessageKey::DoctorProbeThinkingOnly,
                &[("budget", &budget.to_string()), ("b2", &b2)],
            ));
            if budget == 0 {
                out.push(c.key(MessageKey::DoctorProbeThinkingBudgetZero));
            } else if p
                .b2_reasoning
                .is_some_and(|n| u64::from(n) * 4 > u64::from(budget) * 3)
            {
                out.push(c.key(MessageKey::DoctorProbeThinkingBudgetLow));
            }
            out.push(c.key(MessageKey::DoctorProbeThinkingGuide));
        }
        None => {}
    }
    if p.error.as_deref() == Some(THINKING_INLINE) {
        out.push(c.key(MessageKey::DoctorProbeThinkingInline));
    }
    out
}

/// 呼ぶのをやめた区切りの行 (v0.6、07 §5): 理由の種類ごとの `failed` の区切りの数。無ければ出さない。思考で上限を
/// 使い切った区切りがあれば、思考の予算を増やす案内を添える (06 §6.1)。
fn failed_lines(c: &Catalog, by_reason: &[(String, usize)]) -> Vec<String> {
    let mut out = Vec::new();
    if by_reason.is_empty() {
        return out;
    }
    out.push(c.with(
        MessageKey::DoctorLedgersFailed,
        &[("items", &failed_items(c, by_reason))],
    ));
    if by_reason.iter().any(|(r, _)| r == "thinking_exhausted") {
        out.push(c.key(MessageKey::DoctorLedgersFailedThinking));
    }
    out
}

/// 理由の符号と数の並びを、利用者の言語の「理由 数」の並びにする (`doctor` と `evorag sleep` のまとめ)。
pub fn failed_items<N: std::fmt::Display>(c: &Catalog, by_reason: &[(String, N)]) -> String {
    by_reason
        .iter()
        .map(|(reason, count)| {
            let key = match reason.as_str() {
                "unsendable" => MessageKey::FailedReasonUnsendable,
                "request_rejected" => MessageKey::FailedReasonRequestRejected,
                "thinking_exhausted" => MessageKey::FailedReasonThinkingExhausted,
                "server_error" => MessageKey::FailedReasonServerError,
                _ => MessageKey::FailedReasonInvalid,
            };
            format!("{} {count}", c.key(key))
        })
        .collect::<Vec<_>>()
        .join(&c.key(MessageKey::UiSepComma))
}

pub fn list_backups(c: &Catalog, data_root: &Path, backup_dir: Option<&Path>) -> ExitCode {
    // この根の退避と、ID の分からない退避 (`storage.backup_dir` を共有するほかの根の退避は出さない、03 §7.1)。
    let owner = evorag_store::restore::BackupOwner::of(data_root, None);
    let list = evorag_store::restore::restore_candidates(data_root, backup_dir, &owner);
    if list.is_empty() {
        say(c, MessageKey::BackupsNone, &[]);
    }
    for (of, b) in list {
        let kind = match b.kind {
            BackupKind::Daily => "daily",
            BackupKind::Weekly => "weekly",
            BackupKind::PreOp => "pre-op",
        };
        let seq = b
            .journal_seq
            .map_or_else(|| "-".to_owned(), |s| s.to_string());
        let key = match of {
            BackupOf::ThisRoot => MessageKey::BackupsItem,
            // 候補に、ほかの根の退避は入らない。
            BackupOf::Unproven | BackupOf::AnotherRoot => MessageKey::BackupsItemUnknownRoot,
        };
        say(
            c,
            key,
            &[
                ("kind", kind),
                ("dir", &b.dir.display().to_string()),
                ("seq", &seq),
            ],
        );
    }
    // 今の根の DB を読む途中で redb が panic した: DB に触れずに示して 1 で終わる (03 §8 の「読む途中の redb の panic」)。
    if evorag_store::inspect::meta_crashes(&data_root.join(evorag_store::DB_FILE)) {
        say(c, MessageKey::CliDbCrashed, &[]);
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    /// memory のモデルの点検の行 (06 §3.3): 思考を切れないモデルには `--reasoning-budget 0` を案内し、点検が思考を
    /// 切る指定を足したときは、`llm.memory.request_extra` に書く形を示す。chat の行には案内を出さない。
    #[test]
    fn memory_probe_lines_guide_to_the_reasoning_budget() {
        for lang in ["ja", "en"] {
            let c = Catalog::load(lang);
            let never_off = ModelProbeBody {
                role: evorag_memory::ROLE_MEMORY.into(),
                thinking_off: Some(false),
                structured_ok: Some(false),
                aux_thinking_off: Some(false),
                ..ModelProbeBody::default()
            };
            let lines = probe_lines(&c, evorag_memory::ROLE_MEMORY, &never_off).join("\n");
            assert!(lines.contains("--reasoning-budget 0"), "{lines}");
            assert!(lines.contains("llm.memory.request_extra"), "{lines}");
            let chat = probe_lines(&c, evorag_memory::ROLE_CHAT, &never_off).join("\n");
            assert!(!chat.contains("--reasoning-budget"), "{chat}");

            let added = ModelProbeBody {
                thinking_off: Some(true),
                structured_ok: Some(true),
                aux_thinking_off: Some(true),
                ..never_off
            };
            let lines = probe_lines(&c, evorag_memory::ROLE_MEMORY, &added).join("\n");
            assert!(!lines.contains("--reasoning-budget"), "{lines}");
            assert!(lines.contains("[llm.memory.request_extra]"), "{lines}");
        }
    }

    /// chat と memory の点検の行 (06 §3.3): B2 の型の点検だけに通らないモデルも、型縛りの出力が使えないと示す
    /// (状態の行と同じ判定)。通ったモデルは問題なしと示す。
    ///
    /// verifies: 06 §3.3 (`doctor` が B2 の型の点検に通らないことを「型縛りの出力が使えない」として示す)
    #[test]
    fn probe_lines_show_a_failed_b2_type_check() {
        for lang in ["ja", "en"] {
            let c = Catalog::load(lang);
            let broken = c.key(MessageKey::UiProbeStructuredBroken);
            let no_issue = c.key(MessageKey::DoctorProbeNoIssue);
            for role in [evorag_memory::ROLE_CHAT, evorag_memory::ROLE_MEMORY] {
                let b2_failed = ModelProbeBody {
                    role: role.into(),
                    thinking_off: Some(true),
                    structured_ok: Some(true),
                    b2_ok: Some(false),
                    ..ModelProbeBody::default()
                };
                let lines = probe_lines(&c, role, &b2_failed).join("\n");
                assert!(lines.contains(&broken), "{role}: {lines}");
                assert!(!lines.contains(&no_issue), "{role}: {lines}");

                let passed = ModelProbeBody {
                    b2_ok: Some(true),
                    ..b2_failed
                };
                let lines = probe_lines(&c, role, &passed).join("\n");
                assert!(!lines.contains(&broken), "{role}: {lines}");
                assert!(lines.contains(&no_issue), "{role}: {lines}");
            }
        }
    }

    /// B2 の型の点検に通らない memory・chat のモデルは、区切りの呼び出しに使えない (memory の役割の行と縮退の行が
    /// 「点検に通らない」と示す、06 §2.1・§3.3)。B2 の型をまだ点検していない結果は、まだ分からないとして数えない。
    #[test]
    fn a_failed_b2_type_check_makes_the_probe_unusable() {
        let extra = evorag_llm::RequestExtra::default();
        // v0.6 の点検の結果 (`thinking` がある)。v0.5 の通らなかった結果は点検し直すので数えない。
        let passed = ModelProbeBody {
            role: evorag_memory::ROLE_MEMORY.into(),
            thinking_off: Some(true),
            thinking: Some("none".into()),
            structured_ok: Some(true),
            b2_ok: Some(true),
            ..ModelProbeBody::default()
        };
        assert!(!probe_unusable(&passed, &extra, 2_048));
        let b2_failed = ModelProbeBody {
            b2_ok: Some(false),
            ..passed.clone()
        };
        assert!(probe_unusable(&b2_failed, &extra, 2_048));
        let b2_unknown = ModelProbeBody {
            b2_ok: None,
            ..passed
        };
        assert!(!probe_unusable(&b2_unknown, &extra, 2_048));
    }

    /// 思考の行 (v0.6、06 §6.1 の「`doctor` の表示」): 思考の分け方ごとの文言。思考だけのモデルには予算と点検の B2 の
    /// 思考の数と案内を出し、B2 の思考が予算の 3/4 を超えたら予算を増やすよう示す。`thinking_inline` は起動の引数を
    /// 案内する。思考だけのモデルは、思考を切れないだけでは使えないとしない。
    ///
    /// verifies: AC-FR-516-1 (`doctor` で思考の分け方を示す), 06 §6.1 (`doctor` の表示)
    #[test]
    fn thinking_lines_follow_the_probe_classification() {
        for lang in ["ja", "en"] {
            let c = Catalog::load(lang);
            let base = ModelProbeBody {
                role: evorag_memory::ROLE_MEMORY.into(),
                structured_ok: Some(true),
                b2_ok: Some(true),
                ..ModelProbeBody::default()
            };
            let with = |thinking: &str, aux: Option<bool>, b2: Option<u32>| ModelProbeBody {
                thinking: Some(thinking.into()),
                thinking_off: Some(thinking == "none" || thinking == "off"),
                aux_thinking_off: aux,
                b2_reasoning: b2,
                ..base.clone()
            };
            let lines = |p: &ModelProbeBody, budget: u32| {
                thinking_lines(&c, evorag_memory::ROLE_MEMORY, p, budget)
            };
            assert_eq!(
                lines(&with("none", None, Some(0)), 2_048),
                [c.key(MessageKey::DoctorProbeThinkingNone)]
            );
            assert_eq!(
                lines(&with("off", Some(true), Some(0)), 2_048),
                [c.key(MessageKey::DoctorProbeThinkingOffAuto)]
            );
            assert_eq!(
                lines(&with("off", None, Some(0)), 2_048),
                [c.key(MessageKey::DoctorProbeThinkingOffConfig)]
            );
            let always = with("always", Some(false), Some(400));
            let text = lines(&always, 2_048).join("\n");
            assert!(text.contains("2048") && text.contains("400"), "{text}");
            assert!(text.contains("--reasoning-budget"), "{text}");
            assert!(
                !text.contains(&c.key(MessageKey::DoctorProbeThinkingBudgetLow)),
                "{text}"
            );
            // 予算の 3/4 を超えた。
            let text = lines(&with("always", Some(false), Some(1_600)), 2_048).join("\n");
            assert!(
                text.contains(&c.key(MessageKey::DoctorProbeThinkingBudgetLow)),
                "{text}"
            );
            let text = lines(&always, 0).join("\n");
            assert!(
                text.contains(&c.key(MessageKey::DoctorProbeThinkingBudgetZero)),
                "{text}"
            );
            let text = lines(&with("kept", None, Some(10)), 2_048).join("\n");
            assert!(
                text.contains(&c.key(MessageKey::DoctorProbeThinkingKept)),
                "{text}"
            );
            let inline = ModelProbeBody {
                error: Some("thinking_inline".into()),
                structured_ok: Some(false),
                ..with("always", Some(false), None)
            };
            let text = lines(&inline, 2_048).join("\n");
            assert!(text.contains("--reasoning-format deepseek"), "{text}");
            // embed・rerank には出さない。
            assert!(thinking_lines(&c, evorag_memory::ROLE_EMBED, &always, 2_048).is_empty());
            // 思考だけのモデルは使える (思考を切れないだけでは止めない)。
            let extra = evorag_llm::RequestExtra::default();
            assert!(!probe_unusable(&always, &extra, 2_048));
            // v0.5 の点検の結果で思考を切れなかったものは、点検し直すので数えない。
            let v05 = ModelProbeBody {
                thinking_off: Some(false),
                ..base.clone()
            };
            assert!(!probe_unusable(&v05, &extra, 2_048));
        }
    }

    /// 呼ぶのをやめた区切りの行 (v0.6、07 §5): 理由ごとの数を利用者の言語で示し、思考で上限を使い切った区切りが
    /// あれば予算を増やす案内を添える。無ければ何も出さない。
    ///
    /// verifies: AC-FR-516-3 (`doctor` に理由が出る), 07 §5 (`doctor` の「呼ぶのをやめた区切り」)
    #[test]
    fn failed_segments_are_shown_by_reason() {
        for lang in ["ja", "en"] {
            let c = Catalog::load(lang);
            assert!(failed_lines(&c, &[]).is_empty());
            let lines = failed_lines(
                &c,
                &[
                    ("request_rejected".to_owned(), 1),
                    ("thinking_exhausted".to_owned(), 3),
                    ("unsendable".to_owned(), 2),
                    ("invalid".to_owned(), 4),
                ],
            );
            let text = lines.join("\n");
            for (key, n) in [
                (MessageKey::FailedReasonRequestRejected, 1),
                (MessageKey::FailedReasonThinkingExhausted, 3),
                (MessageKey::FailedReasonUnsendable, 2),
                (MessageKey::FailedReasonInvalid, 4),
            ] {
                assert!(text.contains(&format!("{} {n}", c.key(key))), "{text}");
            }
            assert!(text.contains("reasoning_budget"), "{text}");
            let lines = failed_lines(&c, &[("unsendable".to_owned(), 1)]);
            assert_eq!(lines.len(), 1);
        }
    }

    /// 数えた理由の行 (04 §5.3、OQ-56 の 3): 組ごとに理由の名前と件数だけを並べ、理由の無い組は「なし」と示す。
    /// 型が合わずに捨てた要素は、あるときだけ示す。
    ///
    /// verifies: 04 §5.3 (数えた理由を `doctor` が報告する。値は出さない)
    #[test]
    fn derive_count_lines_show_reason_names_and_counts() {
        use evorag_core::root_report::DeriveCounts;
        let counts = DeriveCounts {
            units: 4,
            gates: [("sensitive".to_owned(), 3), ("no_cue".to_owned(), 2)].into(),
            corrections: [("quoted".to_owned(), 1)].into(),
            fold: [("added".to_owned(), 4)].into(),
            ..DeriveCounts::default()
        };
        let c = Catalog::load("ja");
        let lines = derive_count_lines(&c, &counts);
        assert_eq!(
            lines,
            [
                "最後の導出で数えた理由 (書いた単位 4 件。理由の名前と件数だけを示し、値は示しません):",
                "  関門で捨てた候補: no_cue 2、sensitive 3",
                "  関門を通って別に数えた候補: なし",
                "  訂正: quoted 1",
                "  畳み: added 4",
            ]
        );
        let c = Catalog::load("en");
        let lines = derive_count_lines(
            &c,
            &DeriveCounts {
                mismatched: 2,
                ..counts
            },
        )
        .join("\n");
        assert!(
            lines.contains("Candidates dropped by the gates: no_cue 2, sensitive 3"),
            "{lines}"
        );
        assert!(lines.contains("not matching the type: 2"), "{lines}");
    }

    fn server(n_ctx: u32, total_slots: u32) -> evorag_llm::ServerInfo {
        evorag_llm::ServerInfo {
            build_info: "b1".into(),
            model_path: "m.gguf".into(),
            model_name: "m".into(),
            total_slots,
            n_ctx,
            meta: evorag_llm::ModelMeta::default(),
            model_key: "k".into(),
        }
    }

    /// B2 の文脈の長さの行 (v0.6、06 §2.1 の「`doctor` の専用の行」): スロットの文脈の長さが足りない chat と memory の
    /// 役割だけに、要る長さ (思考だけのモデルは思考の予算を含む)・今の長さ・`-c` と `-np`・直し方を、利用者の言語で示す。
    /// 足りているときと、ほかの役割には出さない。
    ///
    /// verifies: 06 §2.1 (`doctor` の専用の行), 07 §5 (`doctor` の v0.6 で足す行の「B2 の文脈の長さ」)
    #[test]
    fn the_b2_context_line_shows_the_needed_length_and_how_to_fix_it() {
        let plain = ModelProbeBody {
            role: evorag_memory::ROLE_CHAT.into(),
            structured_ok: Some(true),
            thinking: Some("none".into()),
            thinking_off: Some(true),
            ..ModelProbeBody::default()
        };
        let only = ModelProbeBody {
            thinking: Some("always".into()),
            thinking_off: Some(false),
            ..plain.clone()
        };
        for lang in ["ja", "en"] {
            let c = Catalog::load(lang);
            let line = b2_context_line(
                &c,
                evorag_memory::ROLE_CHAT,
                &plain,
                2_048,
                &server(4_096, 2),
            )
            .expect("too small");
            for part in ["5632", "4096", "-c 8192", "-np 2", "11264"] {
                assert!(line.contains(part), "{part}: {line}");
            }
            // 思考だけのモデルは思考の予算の分も要る (5,632 + 2,048)。
            let line = b2_context_line(
                &c,
                evorag_memory::ROLE_MEMORY,
                &only,
                2_048,
                &server(6_000, 1),
            )
            .expect("too small");
            for part in ["7680", "6000", "-c 6000", "-np 1"] {
                assert!(line.contains(part), "{part}: {line}");
            }
            assert!(
                b2_context_line(
                    &c,
                    evorag_memory::ROLE_CHAT,
                    &plain,
                    2_048,
                    &server(5_632, 2)
                )
                .is_none()
            );
            assert!(
                b2_context_line(
                    &c,
                    evorag_memory::ROLE_MEMORY,
                    &only,
                    2_048,
                    &server(7_680, 1)
                )
                .is_none()
            );
            assert!(
                b2_context_line(
                    &c,
                    evorag_memory::ROLE_EMBED,
                    &plain,
                    2_048,
                    &server(512, 1)
                )
                .is_none()
            );
        }
        // 点検の失敗の英語の詳細は、専用の行に置き換える形のもの (b2_context_short) と分かる。
        let short = ModelProbeBody {
            error: Some(format!(
                "{}4096) is smaller than 5632",
                evorag_core::probe::B2_CONTEXT_SHORT
            )),
            ..plain.clone()
        };
        assert!(evorag_core::probe::b2_context_short(&short));
        assert!(!evorag_core::probe::b2_context_short(&plain));
    }

    /// 共有の置き場所に残った v0.4 の退避の事実の数 (v0.6、07 §5 の #363): 終了コード 1 の判定と同じ数 (残りと確かめ
    /// られないもの) を示し、`backups purge` を添える。無ければ出さない。
    ///
    /// verifies: 07 §5 (`doctor` の v0.6 で足す行の「v0.4 の退避の件数」) (#363)
    #[test]
    fn the_v04_backup_facts_line_shows_the_counts_that_make_the_exit_code_1() {
        use evorag_core::deep::Leftovers;
        for lang in ["ja", "en"] {
            let c = Catalog::load(lang);
            assert_eq!(backup_facts_line(&c, &Leftovers::default()), None);
            let line = backup_facts_line(
                &c,
                &Leftovers {
                    left: 3,
                    unknown: 1,
                },
            )
            .expect("a line");
            assert!(line.contains('3') && line.contains('1'), "{line}");
            assert!(
                line.contains("v0.4") && line.contains("evorag backups purge"),
                "{line}"
            );
            assert!(
                backup_facts_line(
                    &c,
                    &Leftovers {
                        left: 0,
                        unknown: 2
                    }
                )
                .is_some()
            );
        }
    }

    /// 当てずに数えた指示 (v0.6、03 §10・04 §7.5): 理由ごとの数だけを示し、知らない `op` があれば後の版の指示を当てて
    /// いないことを添える。無ければ「ありません」、読めない指示があれば数えられないと示す。
    ///
    /// verifies: 03 §10 (`doctor` の v0.6 の行: 当てずに数えた指示), 04 §7.5 (知らない `op` の読み方)
    #[test]
    fn directive_count_lines_show_counts_by_reason() {
        use evorag_memory::apply::DirectiveCounts;
        let c = Catalog::load("ja");
        assert_eq!(
            directive_count_lines(&c, Some(&DirectiveCounts::default())),
            [c.key(MessageKey::DoctorDirectivesSkippedNone)]
        );
        assert_eq!(
            directive_count_lines(&c, None),
            [c.key(MessageKey::DoctorDirectivesSkippedUnreadable)]
        );
        let counts = DirectiveCounts {
            unknown: 2,
            unmatched_cancels: 1,
            early_cancels: 3,
            incomplete: 4,
            unreadable_keys: 5,
            other_norm: 6,
        };
        let lines = directive_count_lines(&c, Some(&counts));
        assert_eq!(lines.len(), 2, "{lines:?}");
        for (key, n) in [
            (MessageKey::DirectiveSkipUnknownOp, 2),
            (MessageKey::DirectiveSkipUnmatchedCancel, 1),
            (MessageKey::DirectiveSkipEarlyCancel, 3),
            (MessageKey::DirectiveSkipIncomplete, 4),
            (MessageKey::DirectiveSkipUnreadableKeys, 5),
            (MessageKey::DirectiveSkipOtherNorm, 6),
        ] {
            let item = format!("{} {n}", c.key(key));
            assert!(lines[0].contains(&item), "{item}: {}", lines[0]);
        }
        assert_eq!(lines[1], c.key(MessageKey::DoctorDirectivesSkippedNewer));
        // 知らない `op` が無ければ、添え書きは出さず、0 の理由は並べない。
        let c = Catalog::load("en");
        let lines = directive_count_lines(
            &c,
            Some(&DirectiveCounts {
                incomplete: 1,
                ..DirectiveCounts::default()
            }),
        );
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].ends_with(&format!("{} 1", c.key(MessageKey::DirectiveSkipIncomplete))),
            "{}",
            lines[0]
        );
    }

    fn all_on() -> SwitchState {
        SwitchState {
            learning: evorag_core::LearningSwitches::default(),
            priority: evorag_core::PrioritySwitches::default(),
            organize: true,
            titles: true,
        }
    }

    /// 機能のスイッチの行 (v0.6、07 §5): 切っている機能ごとに、残っている記録の種類と数を示す (0 件の種類は並べず、
    /// 1 件も無ければ「ありません」)。`learning.enabled = false` は 1 行にまとめ、`memory.organize = false` なら見出しの
    /// 行を出さない。どれも切っていなければ 1 行で示す。
    ///
    /// verifies: 07 §5 (`doctor` の v0.6 で足す行の「機能のスイッチ」), 07 §4.2 (切ったことと記録が残っていることを示す)
    #[test]
    fn switch_lines_show_switched_off_features_and_their_records() {
        use evorag_core::switch_report::FeatureRecords;
        let records = FeatureRecords {
            cases: [("recall".to_owned(), 60)].into(),
            adoptions: [("recall".to_owned(), 3)].into(),
            aliases: 4,
            topics: 2,
            titles: 1,
            ..FeatureRecords::default()
        };
        let c = Catalog::load("ja");
        assert_eq!(
            switch_lines(&c, &all_on(), &records),
            [c.key(MessageKey::DoctorSwitchesOn)]
        );
        let mut s = all_on();
        s.learning.recall = false;
        s.learning.variant = false;
        s.priority.pair_priority = false;
        let lines = switch_lines(&c, &s, &records);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(
            lines[0].contains("learning.recall")
                && lines[0].contains("事例 60 件")
                && lines[0].contains("採用の記録 3 件")
                && !lines[0].contains("候補と結果"),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].contains("learning.variant") && lines[1].contains("ありません"),
            "{}",
            lines[1]
        );
        assert!(lines[2].contains("learning.pair_priority"), "{}", lines[2]);
        // 全体を切ると、段・別名の鍵・明示の対を 1 行にまとめる。
        let mut s = all_on();
        s.learning.enabled = false;
        s.priority.alias_keys = false;
        s.priority.pair_priority = false;
        s.organize = false;
        s.titles = false;
        s.priority.priority = false;
        let lines = switch_lines(&c, &s, &records);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(
            lines[0].contains("learning.enabled") && lines[0].contains("別名の鍵 4 件"),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].contains("memory.organize")
                && lines[1].contains("話題の群 2 件")
                && lines[1].contains("見出しの台帳 1 件"),
            "{}",
            lines[1]
        );
        assert!(lines[2].contains("memory.priority"), "{}", lines[2]);
        let c = Catalog::load("en");
        let mut s = all_on();
        s.titles = false;
        let lines = switch_lines(&c, &s, &records);
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].contains("memory.topic_titles") && lines[0].contains("1 heading ledgers"),
            "{}",
            lines[0]
        );
    }

    /// 学習の行 (v0.6、07 §5): 確認待ちの候補の数、見張りの間の採用、最後の自動の巻き戻しを示し、採用の記録を読めな
    /// ければ数えられないと示す。`learning.require_approval = false` を書いたら、使えないことを添える。
    ///
    /// verifies: 07 §5 (`doctor` の v0.6 で足す行の「学習」), 07 §4.2 (`learning.require_approval` の知らせ)
    #[test]
    fn learning_lines_show_pending_watching_and_rollbacks() {
        use evorag_core::switch_report::{AutoRollback, LearningReport, Watching};
        use evorag_types::Timestamp;
        for lang in ["ja", "en"] {
            let c = Catalog::load(lang);
            assert_eq!(
                learning_lines(&c, None, false),
                [c.key(MessageKey::DoctorLearningUnreadable)]
            );
            let empty = learning_lines(&c, Some(&LearningReport::default()), false);
            assert_eq!(empty.len(), 1);
            assert!(empty[0].contains('0'), "{}", empty[0]);
            let report = LearningReport {
                pending: 2,
                watching: vec![Watching {
                    stage: "recall".into(),
                    fires: 40,
                    need: 300,
                    until: Timestamp::from_millis(1_795_000_000_000),
                }],
                last_auto_rollback: Some(AutoRollback {
                    stage: "recall".into(),
                    at: Timestamp::from_millis(1_794_000_000_000),
                    reason: Some("irrelevant".into()),
                }),
            };
            let lines = learning_lines(&c, Some(&report), true);
            assert_eq!(lines.len(), 4, "{lines:?}");
            assert!(lines[0].contains('2') && lines[0].contains("/learned"));
            assert!(lines[1].contains("40/300") && lines[1].contains("recall"));
            assert!(lines[2].contains("irrelevant"), "{}", lines[2]);
            assert_eq!(lines[3], c.key(MessageKey::DoctorLearningApprovalIgnored));
            assert!(lines[3].contains("learning.require_approval = false"));
        }
    }

    /// 開発側の表の行 (13 §10.3): ファイル名だけが違う (model_key が違い、meta の 3 値が同じ) モデルが表の行に当たった
    /// ときだけ、表・役割・ファイル名・行を示す。model_key で当たったとき、meta が違う・分からないとき、表に無いときは
    /// 出さない。memory の役割は B2 と `keys` の表、chat の役割は予算と応答の指示の表を見る。
    ///
    /// verifies: AC-FR-611-1
    #[test]
    fn a_model_matched_by_meta_is_shown() {
        use evorag_core::switch_report::Tables;
        let row = |t: &str, value: &str| {
            format!(
                "[[{t}.row]]\nmodel_key = \"0123456789ab\"\nn_params = 7\nsize = 8\nn_vocab = 9\n{value}\n\
                 commit = \"0123abc\"\ncases = \"ja-1:00ff\"\nmeasured = \"2026-12-20\"\n"
            )
        };
        let text = format!(
            "lang = \"ja\"\n\
             [b2_variant]\nversion = 1\n[[b2_variant.row]]\ndefault = true\nvariant = \"sr3\"\n{}\
             [keys_variant]\nversion = 1\n[[keys_variant.row]]\ndefault = true\nvariant = \"sr3\"\n\
             [recall]\nversion = 1\n[[recall.row]]\ndefault = true\nfloor = 0.5\ntop = 6\ncount_top = 10\npriority_r = 0.25\n\
             [enumerate]\nversion = 1\n[[enumerate.row]]\ndefault = true\n\
             [budget]\nversion = 1\n[[budget.row]]\ndefault = true\nsmall = 800\nlarge = 800\n{}\
             [instruction]\nversion = 1\n[[instruction.row]]\ndefault = true\nvariant = \"core1\"\n",
            row("b2_variant", "variant = \"sr3\""),
            row("budget", "small = 600\nlarge = 900"),
        );
        let tables = Tables::parse("ja", &text).expect("the tables");
        let server =
            |key: &str, meta: (Option<u64>, Option<u64>, Option<u64>)| evorag_llm::ServerInfo {
                meta: evorag_llm::ModelMeta {
                    n_params: meta.0,
                    size: meta.1,
                    n_vocab: meta.2,
                    n_ctx_train: None,
                },
                model_key: key.into(),
                model_path: "/m/renamed-model.gguf".into(),
                ..server(8_192, 1)
            };
        let same = (Some(7), Some(8), Some(9));
        for lang in ["ja", "en"] {
            let c = Catalog::load(lang);
            // ファイル名だけが違う: model_key は違い、meta が同じ。
            let renamed = server("ffffffffffff0000", same);
            let lines = table_lines(&c, &tables, evorag_memory::ROLE_MEMORY, &renamed);
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert!(
                lines[0].contains("b2_variant")
                    && lines[0].contains("memory")
                    && lines[0].contains("renamed-model.gguf")
                    && lines[0].contains("0123456789ab"),
                "{}",
                lines[0]
            );
            let lines = table_lines(&c, &tables, evorag_memory::ROLE_CHAT, &renamed);
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert!(lines[0].contains("budget"), "{}", lines[0]);
            // model_key で当たった・meta が違う・分からないときは出さない。
            for s in [
                server("0123456789abcdef", same),
                server("ffffffffffff0000", (Some(7), Some(8), Some(10))),
                server("ffffffffffff0000", (Some(7), None, Some(9))),
            ] {
                assert!(table_lines(&c, &tables, evorag_memory::ROLE_MEMORY, &s).is_empty());
            }
            // 埋め込み・リランカーの役割の行は、このモデルの表に無い。
            assert!(table_lines(&c, &tables, evorag_memory::ROLE_EMBED, &renamed).is_empty());
        }
        // 同梱の表 (v0.6 の初版は既定の行だけ) では、どのモデルも meta で当たらない。
        let bundled = evorag_core::switch_report::bundled_tables("ja");
        assert!(
            table_lines(
                &Catalog::load("ja"),
                bundled,
                evorag_memory::ROLE_MEMORY,
                &server("ffffffffffff0000", same)
            )
            .is_empty()
        );
    }
}
