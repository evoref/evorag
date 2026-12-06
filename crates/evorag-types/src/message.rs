//! 文言キー (`MessageKey`)。コアは利用者に見せる文言を文言キーと引数で返し、画面がカタログで訳す
//! (02 §3 の決めごと 1、07 §6)。
//!
//! キーは `message_keys!` の中だけで定義する。`cargo xtask i18n` が `MessageKey::ALL` と
//! `locales/<言語>.toml` を突き合わせ、差分があれば失敗にする (NFR-602)。
//! 値は足すだけにし、既存のキーの文字列の意味を変えない (02 §3 の決めごと 3)。

macro_rules! message_keys {
    ($($(#[$meta:meta])* $variant:ident => $key:literal,)*) => {
        /// 利用者に見せる文言のキー。文字列は `locales/<言語>.toml` の点でつないだ名前。
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        #[non_exhaustive]
        pub enum MessageKey {
            $($(#[$meta])* $variant,)*
        }

        impl MessageKey {
            /// 定義したすべてのキー (定義の順)。
            pub const ALL: &'static [MessageKey] = &[$(MessageKey::$variant,)*];

            /// カタログでの名前。
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(MessageKey::$variant => $key,)*
                }
            }
        }
    };
}

message_keys! {
    /// 引数: `detail`。
    LlmConnect => "error.llm.connect",
    /// 引数: `status`、`detail`。
    LlmHttp => "error.llm.http",
    /// 引数: `detail`。
    LlmStreamCut => "error.llm.stream_cut",
    /// 引数: `detail`。
    LlmServer => "error.llm.server",
    /// 引数: `detail`。
    LlmProtocol => "error.llm.protocol",
    /// 発話を保存できず、送らなかった (04 §3 の 1)。引数: `detail`。
    SendNotSaved => "error.send.not_saved",
    /// 応答を保存できなかった。引数: `detail`。
    ResponseNotSaved => "error.response.not_saved",
    /// 生成中に、もう 1 つ送ろうとした。
    Busy => "error.busy",
    /// セッションを開いていない。
    NoSession => "error.no_session",
    /// 作り直す・送り直す発話が無い。
    NothingToRetry => "error.nothing_to_retry",
    /// 評価する応答が無い。
    NothingToRate => "error.nothing_to_rate",
    /// セッションを消せなかった。引数: `detail`。
    DeleteFailed => "error.delete_failed",
    /// 取り込んだ古い根が残っているので、セッションを消さない (先に処分を求める、04 §7.1)。
    DeleteOldRootKept => "error.delete_old_root_kept",
    /// 空きが足りないので裏の処理を止めた。引数: `free`、`need` (MiB)。
    LowSpace => "notice.low_space",
    /// 引数: `detail`。
    CliUnsafeLocation => "cli.unsafe_location",
    /// 引数: `detail`。
    CliLocationWarning => "cli.location_warning",
    /// 引数: `name`。
    ModelSwitchInSetup => "error.model_switch_in_setup",
    ModelChanged => "error.model_changed",
    CliModelMismatch => "cli.model_mismatch",
    CliModelMismatchSameMeta => "cli.model_mismatch_same_meta",
    CliModelRecorded => "cli.model_recorded",
    CliModelRecordedUnusual => "cli.model_recorded_unusual",
    CliConfigObsolete => "cli.config_obsolete",
    UiModelRole => "ui.notice.model_role",
    CliRoleRecorded => "cli.role_recorded",
    CliSetupTuiRunning => "cli.setup.tui_running",
    CliSetupRoleFound => "cli.setup.role_found",
    CliSetupRoleMissing => "cli.setup.role_missing",
    CliSetupEmbedExample => "cli.setup.embed_example",
    CliSetupRerankExample => "cli.setup.rerank_example",
    CliSetupExtraChat => "cli.setup.extra_chat",
    CliSetupModelRecorded => "cli.setup.model_recorded",
    CliSetupModelDiff => "cli.setup.model_diff",
    CliSetupRedoChat => "cli.setup.redo_chat",
    CliSetupRedoEmbed => "cli.setup.redo_embed",
    CliSetupRedoRerank => "cli.setup.redo_rerank",
    CliSetupAskSame => "cli.setup.ask_same",
    CliSetupAskSwitch => "cli.setup.ask_switch",
    CliSetupSwitched => "cli.setup.switched",
    CliSetupKeptChat => "cli.setup.kept_chat",
    CliSetupKept => "cli.setup.kept",
    CliSetupNeedsConfirm => "cli.setup.needs_confirm",
    /// 引数: `url`, `models`。
    CliSetupRouterFound => "cli.setup.router_found",
    /// 引数: `model`。
    CliSetupRouterChecking => "cli.setup.router_checking",
    /// 引数: `role`, `choices`。
    CliSetupRouterChoose => "cli.setup.router_choose",
    CliSetupPresetExample => "cli.setup.preset_example",
    /// 引数: `role`。
    CliSetupProbing => "cli.setup.probing",
    CliRoleMismatch => "cli.role_mismatch",
    CliRoleWaiting => "cli.role_waiting",
    /// 引数: `url`, `models`。
    CliRouterNeedsModel => "cli.router_needs_model",
    /// 引数: `url`, `model`, `detail`。
    CliRouterModel => "cli.router_model",
    UiRoleReady => "ui.notice.role_ready",
    UiRoleStatusUnset => "ui.role_status.unset",
    UiRoleStatusWaiting => "ui.role_status.waiting",
    UiRoleStatusReady => "ui.role_status.ready",
    UiRoleStatusMismatch => "ui.role_status.mismatch",
    /// モデルの点検で使えない機能が見つかった (06 §3.3)。引数: `role`, `reasons`。
    UiProbeIssues => "ui.notice.probe_issues",
    UiProbeThinkingNotOff => "probe.thinking_not_off",
    UiProbeStructuredBroken => "probe.structured_broken",
    /// 裏の処理で事実が変わった (04 §5.3 の「知らせ」)。引数: `parts` (下の 3 つを並べたもの)。
    UiFactsChanged => "ui.notice.facts.changed",
    /// 引数: `n`。
    UiFactsAdded => "ui.notice.facts.added",
    /// 引数: `n`。
    UiFactsReplaced => "ui.notice.facts.replaced",
    /// 引数: `n`。
    UiFactsContested => "ui.notice.facts.contested",
    /// 引数: `current`、`model`、`n_ctx`、`choices`。
    /// 出典が見つからない。引数: `n`。
    SourceNotFound => "error.source_not_found",
    StyleUnknownValue => "error.style_unknown_value",
    BandNotLatest => "error.band_not_latest",
    BandUnknown => "error.band_unknown",
    FeedbackNotSaved => "error.feedback_not_saved",
    UiStyleInfo => "ui.notice.style",
    /// 引数: `title`。
    UiBandSelected => "ui.notice.band_selected",
    UiIrrelevantMarked => "ui.notice.irrelevant_marked",
    UiIrrelevantCleared => "ui.notice.irrelevant_cleared",
    UiBandRelated => "ui.band.related",
    UiBandNearby => "ui.band.nearby",
    /// 引数: `title`, `at`, `head`。
    UiBandItem => "ui.band.item",
    UiBandMarked => "ui.band.marked",
    /// 引数: `title`, `at`, `excerpt`。
    UiBandDetail => "ui.band.detail",
    /// 引数: `n`。
    UiDetailSource => "ui.band.detail_source",
    UiActionAttach => "ui.band.action_attach",
    UiActionIrrelevant => "ui.band.action_irrelevant",
    UiActionIrrelevantUndo => "ui.band.action_irrelevant_undo",
    UiStyleChanged => "ui.notice.style_changed",
    UiStyleTitle => "ui.style.title",
    UiStyleLanguage => "ui.style.language",
    UiStyleLength => "ui.style.length",
    UiStyleFormat => "ui.style.format",
    UiStyleHint => "ui.style.hint",
    UiSourcesOn => "ui.notice.sources_on",
    UiSourcesOff => "ui.notice.sources_off",
    /// 引数: `n`。
    UiSourceSelected => "ui.notice.source_selected",
    /// 引数: `n`、`title`、`at`、`excerpt`。
    UiSourceDetail => "ui.notice.source",
    UiNoSources => "ui.notice.no_sources",
    /// `/memory` (FR-310)。
    UiMemoryHeader => "ui.memory.header",
    UiMemoryNoAnswer => "ui.memory.no_answer",
    UiMemoryNothing => "ui.memory.nothing",
    /// 引数: `n`・`title`・`head`・`score`。
    UiMemoryAttached => "ui.memory.attached",
    /// 引数: `title`・`head`・`score`。
    UiMemoryBand => "ui.memory.band",
    UiMemoryBelow => "ui.memory.below",
    /// 引数: `delta`・`raw`。
    UiMemoryScore => "ui.memory.score",
    /// 引数: `raw`。
    UiMemoryScoreRaw => "ui.memory.score_raw",
    UiMemorySources => "ui.memory.sources",
    /// 引数: `n`・`title`・`head`。
    UiMemorySource => "ui.memory.source",
    UiMemoryDegradedNoEmbed => "ui.memory.degraded_no_embed",
    UiMemoryDegradedEmbedDeadline => "ui.memory.degraded_embed_deadline",
    UiMemoryDegradedNoRerank => "ui.memory.degraded_no_rerank",
    UiMemoryDegradedRerankSlow => "ui.memory.degraded_rerank_slow",
    UiMemoryDegradedRerankDeadline => "ui.memory.degraded_rerank_deadline",
    UiMemoryDegradedRerankError => "ui.memory.degraded_rerank_error",
    UiMemoryDegradedNoThreshold => "ui.memory.degraded_no_threshold",
    UiMemoryDegradedNoIndex => "ui.memory.degraded_no_index",
    UiMemoryDegradedNoUnitIndex => "ui.memory.degraded_no_unit_index",
    /// 引数: `reason`。
    UiMemoryDegradedOther => "ui.memory.degraded_other",
    // 事実の一覧と事実への操作 (04 §7.1・§7.4〜§7.6、07 §3)。
    /// 指した行が、一覧を表示した後に変わった (実行しない)。
    FactsOutdated => "error.facts.list_outdated",
    /// 操作の前提が合わない (private でない行への `/private off` など)。
    FactsNotAllowed => "error.facts.not_allowed",
    /// `memory.forget_key` が使えないので、事実への操作ができない。
    FactsDisabled => "error.facts.disabled",
    /// 引数: `detail`。
    FactsNotSaved => "error.facts.not_saved",
    /// 伏せる値 (private・忘れた値) を確かめられないので、往復の本文を出さなかった (04 §7.5)。
    MaskUnavailable => "error.mask_unavailable",
    /// 番号の一覧をまだ出していない。引数: `list` (先に打つコマンド)。
    FactsNoList => "error.facts.no_list",
    /// 引数: `n`。
    FactsBadNumber => "error.facts.bad_number",
    UiFactsTitle => "ui.facts.title",
    UiFactsHeader => "ui.facts.header",
    UiFactsEmpty => "ui.facts.empty",
    UiFactsSelf => "ui.facts.self",
    /// 引数: `n`・`subject`・`attr`・`value`・`marks`。
    UiFactsRow => "ui.facts.row",
    /// 引数: `n`・`subject`・`attr`・`history`。
    UiFactsVacant => "ui.facts.vacant",
    /// 引数: `n`・`subject`・`attr`。
    UiFactsRuleOnly => "ui.facts.rule_only",
    UiFactsMarkContested => "ui.facts.mark_contested",
    UiFactsMarkPlanned => "ui.facts.mark_planned",
    UiFactsMarkChanged => "ui.facts.mark_changed",
    UiFactsMarkPrivateSuccessors => "ui.facts.mark_private_successors",
    UiFactsMarkPrivateValueOnly => "ui.facts.mark_private_value_only",
    UiFactsMarkPrivateSuccessor => "ui.facts.mark_private_successor",
    UiFactsMarkPrivateKept => "ui.facts.mark_private_kept",
    /// 引数: `n`。
    UiFactsMarkHistory => "ui.facts.mark_history",
    UiFactsNoteSleepOff => "ui.facts.note_sleep_off",
    UiFactsNoteProbe => "ui.facts.note_probe",
    UiFactsNoteKey => "ui.facts.note_key",
    UiFactsHint => "ui.facts.hint",
    /// 引数: `subject`・`attr`。
    UiFactsHistoryTitle => "ui.facts.history_title",
    /// 引数: `n`・`value`・`at`・`marks`。
    UiFactsHistoryRow => "ui.facts.history_row",
    UiFactsHistoryEmpty => "ui.facts.history_empty",
    UiFactsHistoryHint => "ui.facts.history_hint",
    UiFactsMarkPrivate => "ui.facts.mark_private",
    UiFactsForgottenTitle => "ui.facts.forgotten_title",
    UiFactsForgottenRedacted => "ui.facts.forgotten_redacted",
    UiFactsForgottenKept => "ui.facts.forgotten_kept",
    /// 引数: `n`。
    UiFactsForgottenDeleted => "ui.facts.forgotten_deleted",
    UiFactsForgottenEmpty => "ui.facts.forgotten_empty",
    UiFactsForgottenHint => "ui.facts.forgotten_hint",
    UiFactsDonePrivate => "ui.facts.done_private",
    UiFactsDonePrivateOff => "ui.facts.done_private_off",
    UiFactsDoneAccept => "ui.facts.done_accept",
    UiFactsDoneRevert => "ui.facts.done_revert",
    UiFactsDoneUnblock => "ui.facts.done_unblock",
    // v0.6 の `/memory pin` (07 §3、04 §5.8)。
    UiFactsDonePin => "ui.facts.done_pin",
    UiFactsDonePinOff => "ui.facts.done_pin_off",
    /// すでに固定した行への `/memory pin` (何もしない)。
    UiFactsPinAlready => "ui.facts.pin_already",
    /// 固定していない行への `/memory pin off` (何もしない)。
    UiFactsPinNotPinned => "ui.facts.pin_not_pinned",
    /// private の行を固定したときに添える知らせ。
    UiFactsPinPrivate => "ui.facts.pin_private",
    /// 固定した行の印。
    UiFactsMarkPinned => "ui.facts.mark_pinned",
    UiFactsSlowNext => "ui.facts.slow_next",
    // v0.5 の単位の一覧 (07 §3 の `/memory`、04 §7.1)。行の形は事実の一覧のキーを使い回し、違う分だけを足す。
    /// 出来事 (`episode`) の行の前の見出し。
    UiUnitsEpisodes => "ui.units.episodes",
    /// 出来事の行。引数: `n`・`when`・`subject`・`attr`・`value`・`marks`。
    UiUnitsEpisodeRow => "ui.units.episode_row",
    /// 出来事の日付の範囲。引数: `from`・`to`。
    UiUnitsDateRange => "ui.units.date_range",
    /// 終わりだけが分かる日付。引数: `to`。
    UiUnitsDateUntil => "ui.units.date_until",
    UiUnitsDateNone => "ui.units.date_none",
    /// 日付の決め方の印 (相対の日付を発話のときから解いた)。
    UiUnitsDateRelative => "ui.units.date_relative",
    /// 日付の決め方の印 (発話のときの日付)。
    UiUnitsDateUtterance => "ui.units.date_utterance",
    /// 日付の決め方の印 (UTC からのずれが無いターンの日付)。
    UiUnitsDateNoOffset => "ui.units.date_no_offset",
    /// 値の行の印 (自由記述の属性の `world` の単位で、状態が `Superseded`)。
    UiUnitsMarkSuperseded => "ui.units.mark_superseded",
    /// 導出が今の入力で済んでいない (行や private の印が変わりうる)。
    UiUnitsNoteDeriving => "ui.units.note_deriving",
    /// `memory.priority = false` で、固定した行があるとき (v0.6)。
    UiUnitsNotePriorityOff => "ui.units.note_priority_off",
    /// まだ台帳の無い区切りがある。引数: `n`。
    UiUnitsNotePending => "ui.units.note_pending",
    /// 取り込んだ古い根が残っている。引数: `path`。
    UiUnitsNoteOldRoot => "ui.units.note_old_root",
    /// どの単位にも当たらなかった取り込みの private がある (04 §7.5)。引数: `n`。
    UiUnitsNoteUnmatchedPrivates => "ui.units.note_unmatched_privates",
    /// 忘れた単位の一覧で、自由記述の属性 (名前を示さない、04 §7.5)。
    UiUnitsFreeAspect => "ui.units.free_aspect",
    /// 忘れた単位の一覧の行。引数: `n`・`label`・`at`・`how`・`sessions`。
    UiUnitsForgottenRow => "ui.units.forgotten_row",
    /// 忘れた単位の一覧で、entity も属性も持たない指示。
    UiUnitsForgottenNoLabel => "ui.units.forgotten_no_label",
    /// 置き換えた時刻の分からない履歴の行。引数: `n`・`value`・`marks`。
    UiUnitsHistoryRowUndated => "ui.units.history_row_undated",
    // v0.6 の予定・最近の話題・目次と、話題の群・時系列の窓 (07 §3 の `/memory`・`/memory topic`・
    // `/memory timeline`)。
    /// 値の行の印 (`/memory pin` で固定した単位)。
    UiUnitsMarkPinned => "ui.units.mark_pinned",
    /// 予定の節の見出し。
    UiOutlineSchedule => "ui.outline.schedule",
    /// 予定が無い。
    UiOutlineScheduleEmpty => "ui.outline.schedule_empty",
    /// 示さなかった予定の数。引数: `n`。
    UiOutlineScheduleMore => "ui.outline.schedule_more",
    /// 最近の話題の節の見出し。
    UiOutlineRecent => "ui.outline.recent",
    /// 最近の話題の行。引数: `n`・`title`・`period`。
    UiOutlineRecentRow => "ui.outline.recent_row",
    /// 目次の節の見出し。
    UiOutlineToc => "ui.outline.toc",
    /// 目次の行。引数: `n`・`title`・`period`・`units`・`sessions`。
    UiOutlineTocRow => "ui.outline.toc_row",
    /// 話題の群が無い。
    UiOutlineTocEmpty => "ui.outline.toc_empty",
    /// 見出しの無い話題の群 (核の単位も読めない)。
    UiOutlineUntitled => "ui.outline.untitled",
    /// 見出しの無い話題の群。引数: `core` (核の単位の entity・属性)。
    UiOutlineUntitledCore => "ui.outline.untitled_core",
    /// 整理を切っているので、最近の話題と目次を出さない (`memory.organize = false`)。
    UiOutlineOff => "ui.outline.off",
    /// 整理を切っているので、`T` の番号を使えない。
    UiOutlineNoTopics => "ui.outline.no_topics",
    /// 時系列・話題の群の窓の単位の行。引数: `n` (`F3 ` の形か空)・`when`・`subject`・`attr`・`value`・
    /// `marks`・`sessions`。
    UiTimelineRow => "ui.timeline.row",
    /// 行の根拠のセッションの題名。引数: `sessions`。
    UiTimelineSessions => "ui.timeline.sessions",
    /// 今の値ではない印 (終わった日時つき)。引数: `at`。
    UiTimelineMarkEnded => "ui.timeline.mark_ended",
    /// 時系列の見出し (絞りなし)。
    UiTimelineTitle => "ui.timeline.title",
    /// 時系列の見出し (entity で絞った)。引数: `entity`。
    UiTimelineTitleEntity => "ui.timeline.title_entity",
    /// 時系列の見出し (話題の群で絞った)。引数: `topic`。
    UiTimelineTitleTopic => "ui.timeline.title_topic",
    /// 時系列に並べる単位が無い。
    UiTimelineEmpty => "ui.timeline.empty",
    /// 日付が無くて並べなかった単位の数。引数: `n`。
    UiTimelineUndated => "ui.timeline.undated",
    /// 上限を超えて示さなかった数。引数: `n`。
    UiTimelineMore => "ui.timeline.more",
    /// 時系列・話題の群の窓の操作の案内。
    UiTimelineHint => "ui.timeline.hint",
    /// 合う entity が 2 つ以上ある (候補を続けて示す)。
    UiTimelineCandidates => "ui.timeline.candidates",
    /// 候補の行。引数: `name`。
    UiTimelineCandidateRow => "ui.timeline.candidate_row",
    /// 合う entity が無い。
    UiTimelineNoEntity => "ui.timeline.no_entity",
    /// 単位を読めないので、時系列・話題の群を出せない。
    UiTimelineUnavailable => "ui.timeline.unavailable",
    /// 話題の群が無くなった (目次を出し直す)。
    UiTopicGone => "ui.topic.gone",
    /// 開いた話題の群の見出し。引数: `n` (`T3 ` の形か空)・`title`・`period`・`units`・`sessions`。
    UiTopicTitle => "ui.topic.title",
    /// 代表の単位の節の見出し。
    UiTopicPicks => "ui.topic.picks",
    /// 残りの単位の節の見出し。
    UiTopicRest => "ui.topic.rest",
    /// 群に示せる単位が無い。
    UiTopicEmpty => "ui.topic.empty",
    /// 中止の理由: 根拠の文に値の跡がまったく無い (F11)。
    UiForgetWarnNoTrace => "ui.forget.warn_no_trace",
    /// まとめて忘れる単位の見出し (2 件以上のとき)。引数: `n`。
    UiForgetForgotten => "ui.forget.forgotten",
    // 古い根の処分を先に求める (04 §7.1、07 §3 の `/forget`・`/delete`)。
    UiOldRootTitle => "ui.old_root.title",
    /// 忘れるの確認の先頭。引数: `path`。
    UiOldRootForgetHead => "ui.old_root.forget_head",
    /// 削除の前の確認の先頭。引数: `path`。
    UiOldRootDeleteHead => "ui.old_root.delete_head",
    /// 取り込みで除いたターンの数。引数: `n`。
    UiOldRootExcluded => "ui.old_root.excluded",
    UiOldRootDisposable => "ui.old_root.disposable",
    /// 前の処分が途中で止まっている (`*.deleting-*`)。
    UiOldRootResume => "ui.old_root.resume",
    /// 取り込みの後に v0.4 で記録を足した (消すと一緒に消える、03 §10.2 の「足した古い根」)。引数: `added`
    /// (`reset.added_lines` か `reset.added_uncountable` の文言)。
    UiOldRootChanged => "ui.old_root.changed",
    /// 足した記録も消すことを確かめる段に進む、Enter の選択。引数: `word` (次に打つ語)。
    UiOldRootChoiceChanged => "ui.old_root.choice_changed",
    /// 見つからない古い根の、外の退避も消すことを確かめる段に進む、Enter の選択。引数: `word` (次に打つ語)。
    UiOldRootChoiceMissing => "ui.old_root.choice_missing",
    /// 見つからない古い根の重ねた確かめ。引数: `word`。
    UiOldRootConfirmMissing => "ui.old_root.confirm_missing",
    /// 古い根の今の様子を照会している (まだ処分を送れない)。
    UiOldRootChecking => "ui.old_root.checking",
    /// 重ねた確かめ (語を打って Enter で、足した記録も含めて消す)。引数: `word`。
    UiOldRootConfirmChanged => "ui.old_root.confirm_changed",
    /// 打った語が違うので消していない。引数: `word`。
    UiOldRootTypedMismatch => "ui.old_root.typed_mismatch",
    UiOldRootChoiceForget => "ui.old_root.choice_forget",
    /// 処分できないときに、もう一度確かめる (照会し直す) Enter の選択。
    UiOldRootChoiceRetry => "ui.old_root.choice_retry",
    /// 本文が窓に入りきらないときに、読み進めるキー。
    UiOldRootScroll => "ui.old_root.scroll",
    /// 処分を送ったのと同じキーが続いたので、次の確認で受けていない (07 §3 の「処分を送ったキー」)。
    UiKeyHeld => "ui.key_held",
    UiOldRootChoiceDelete => "ui.old_root.choice_delete",
    UiOldRootChoiceCancel => "ui.old_root.choice_cancel",
    UiOldRootDisposing => "ui.old_root.disposing",
    /// 引数: `n` (一緒に消した古い根の退避の数)。
    UiOldRootDisposed => "ui.old_root.disposed",
    /// 古い根が見つからず、外の退避を消して処分を記録した。引数: `n` (消した退避の数)。
    UiOldRootDisposedMissing => "ui.old_root.disposed_missing",
    /// 処分の後に、忘れるの見本を求め直した。
    UiOldRootThenForget => "ui.old_root.then_forget",
    /// 確認の画面を閉じたが、処分は続いている。
    UiOldRootContinues => "ui.old_root.continues",
    UiOldRootHint => "ui.old_root.hint",
    UiPanelHint => "ui.panel.hint",
    UiPrivateTitle => "ui.private.title",
    /// 引数: `label` (主語・属性・値)。
    UiPrivateBody => "ui.private.body",
    UiPrivateScopeSuccessors => "ui.private.scope_successors",
    UiPrivateScopeValueOnly => "ui.private.scope_value_only",
    UiPrivateMulti => "ui.private.multi",
    UiPrivateRemote => "ui.private.remote",
    UiPrivateHint => "ui.private.hint",
    UiPrivateOffTitle => "ui.private_off.title",
    /// 引数: `label` (主語・属性・値)。
    UiPrivateOffBody => "ui.private_off.body",
    UiPrivateOffOthers => "ui.private_off.others",
    /// 引数: `n`。
    UiPrivateOffHistory => "ui.private_off.history",
    UiPrivateOffHint => "ui.private_off.hint",
    // 忘れる (`/forget`、04 §7.1〜§7.3・§7.8、07 §3)。
    /// どれかのセッションで応答を生成しているので、忘れるを受け付けない。
    ForgetBusy => "error.forget.busy",
    /// 見本の後に計画が変わった (実行せずに新しい見本を出す)。
    ForgetOutdated => "error.forget.outdated",
    /// 伏せ字にできないので中止した (理由は、一緒に返す見本の警告)。
    ForgetAborted => "error.forget.aborted",
    /// 取り込んだ古い根が残っているので、忘れるを受け付けない (先に処分を求める、04 §7.1)。
    ForgetOldRootKept => "error.forget.old_root_kept",
    /// 伏せ字にできない見本で Enter を押した。
    ForgetBlocked => "error.forget.blocked",
    /// 見本がまだ届いていない。
    ForgetCounting => "error.forget.counting",
    /// 忘れるを実行している間に、発話・作り直しを送ろうとした。
    ForgetInProgress => "error.forget.in_progress",
    /// 忘れるを書いた後に、事実の一覧を読み直せなかった (忘れるは済んでいる)。
    UiForgetListUnreadable => "ui.forget.list_unreadable",
    /// 忘れるの確認の画面を閉じたが、実行は続いている。
    UiForgetContinues => "ui.forget.continues",
    /// 確認の画面の外で忘れるが済み、`broken/` に置き場所が残っている。引数: `n`。
    UiForgetBrokenLater => "ui.forget.broken_later",
    UiForgetTitle => "ui.forget.title",
    /// 引数: `label` (主語・属性・値)。
    UiForgetTarget => "ui.forget.target",
    UiForgetCounting => "ui.forget.counting",
    UiForgetSamplesRedact => "ui.forget.samples_redact",
    UiForgetSamplesHide => "ui.forget.samples_hide",
    /// 引数: `who`・`text`。
    UiForgetSampleBefore => "ui.forget.sample_before",
    /// 引数: `text`。
    UiForgetSampleAfter => "ui.forget.sample_after",
    UiForgetNoSamples => "ui.forget.no_samples",
    /// 引数: `turns`・`matches`。
    UiForgetOthers => "ui.forget.others",
    /// 引数: `n`。
    UiForgetHistory => "ui.forget.history",
    /// 引数: `n`。
    UiForgetSkipped => "ui.forget.skipped",
    /// 引数: `n`。
    UiForgetUnredacted => "ui.forget.unredacted",
    UiForgetAffected => "ui.forget.affected",
    /// 繰り上がる行 (v0.6、04 §7.1)。
    UiForgetRising => "ui.forget.rising",
    /// ほかのターンの、見本に出さなかった行の数。引数: `n`。
    UiForgetOthersMore => "ui.forget.others_more",
    /// ほかのターンのうち、値の位置を確かめられずに伏せないターンの数。引数: `n`。
    UiForgetOthersUnplaced => "ui.forget.others_unplaced",
    /// 引数: `reason`。
    UiForgetWarning => "ui.forget.warning",
    UiForgetWarnUnreadable => "ui.forget.warn_unreadable",
    UiForgetWarnStale => "ui.forget.warn_stale",
    UiForgetWarnValue => "ui.forget.warn_value",
    UiForgetKeptNote => "ui.forget.kept_note",
    /// 引数: `summary`。
    UiForgetChoicesFolded => "ui.forget.choices_folded",
    UiForgetChoiceRedact => "ui.forget.choice_redact",
    UiForgetChoiceHistory => "ui.forget.choice_history",
    UiForgetChoiceEcho => "ui.forget.choice_echo",
    UiForgetChoiceOthers => "ui.forget.choice_others",
    UiForgetPromiseFolded => "ui.forget.promise_folded",
    UiForgetPromise => "ui.forget.promise",
    UiForgetHint => "ui.forget.hint",
    UiForgetHintOpen => "ui.forget.hint_open",
    UiForgetSending => "ui.forget.sending",
    /// 引数: `n`。
    UiForgetDone => "ui.forget.done",
    UiForgetDoneKept => "ui.forget.done_kept",
    /// 引数: `n`。
    UiForgetBroken => "ui.forget.broken",
    /// 引数: `n`。
    UiForgetBrokenRemoved => "ui.forget.broken_removed",
    /// 引数: `n`。
    UiForgetBrokenFailed => "ui.forget.broken_failed",
    /// 本文が忘れるの指示と合わないので表示しないターンの、本文の代わりの文 (04 §7.2)。
    UiMarkUnverified => "ui.mark.unverified",
    /// 伏せ字にしないで忘れた値の範囲を、表示するときに置き換える印 (04 §7.3)。
    UiMarkHidden => "ui.mark.hidden",
    /// 伏せ字の範囲を表示するときの印 (UI の言語の印。本文の印はプロンプトの言語のまま、04 §7.3)。
    UiMarkRedacted => "ui.mark.redacted",
    /// 引数: `count`。
    UiStatusForgetMismatched => "ui.status.forget_mismatched",
    UiStatusForgetJournal => "ui.status.forget_journal",
    /// 利用者が中断した。
    Interrupted => "response.interrupted",
    // 画面の文言 (07 §2)。
    UiYou => "ui.you",
    UiAssistant => "ui.assistant",
    UiMarkInterrupted => "ui.mark.interrupted",
    UiMarkFailed => "ui.mark.failed",
    UiMarkNoReply => "ui.mark.no_reply",
    UiStatusIdle => "ui.status.idle",
    UiStatusLimited => "ui.status.limited",
    UiStatusWorking => "ui.status.working",
    UiStatusPending => "ui.status.pending",
    /// 引数: `count`, `segments`。
    UiStatusPendingSegments => "ui.status.pending_segments",
    UiStatusBattery => "ui.status.paused_battery",
    UiStatusLowSpace => "ui.status.paused_low_space",
    UiRecallStandard => "ui.status.recall_standard",
    UiRecallSimple => "ui.status.recall_simple",
    UiRecallCandidates => "ui.status.recall_candidates",
    UiRecallCalibrating => "ui.status.recall_calibrating",
    UiRecallFailed => "ui.status.recall_failed",
    /// 引数: `percent`。
    UiRecallRebuilding => "ui.status.recall_rebuilding",
    UiCalibrated => "ui.notice.calibrated",
    UiCalibrationFailed => "ui.notice.calibration_failed",
    /// 引数: `done`, `total`。
    CliSetupCalibrating => "cli.setup.calibrating",
    /// 引数: `threshold`, `band`, `rank_ok`, `rank_n`, `value_ok`, `value_n`。
    CliSetupCalibrated => "cli.setup.calibrated",
    /// 引数: `rank_ok`, `rank_n`, `value_ok`, `value_n`。
    CliSetupCalibrationFailed => "cli.setup.calibration_failed",
    UiStatusGenerating => "ui.status.generating",
    UiStatusThinking => "ui.status.thinking",
    UiThinking => "ui.thinking",
    /// 引数: `title`。
    UiTitleSession => "ui.title.session",
    UiTitleNoSession => "ui.title.no_session",
    UiSessionsTitle => "ui.sessions.title",
    UiSessionsEmpty => "ui.sessions.empty",
    /// 引数: `title`。
    UiDeleteConfirm => "ui.delete.confirm",
    UiHelpTitle => "ui.help.title",
    UiHelpBody => "ui.help.body",
    UiNoticeRatedGood => "ui.notice.rated_good",
    UiNoticeRatedBad => "ui.notice.rated_bad",
    UiNoticeDeleted => "ui.notice.deleted",
    /// 引数: `title`。
    UiNoticeRenamed => "ui.notice.renamed",
    /// 引数: `count`。
    UiNoticeUnreadableTurns => "ui.notice.unreadable_turns",
    /// 引数: `name`。
    UiUnknownCommand => "ui.error.unknown_command",
    /// 引数: `name`。
    UiNotYet => "ui.error.not_yet",
    UiQuitHint => "ui.quit_hint",
    /// 引数: `count`。
    UiQuitSegments => "ui.quit_segments",
    UiDefaultSessionTitle => "ui.default_session_title",
    UiDraftRestored => "ui.notice.draft_restored",
    /// 引数: `detail`。
    UiEditorFailed => "ui.error.editor",
    // コマンドの行 (07 §5)。
    /// 引数: `url`、`detail`。
    CliLlmUnreachable => "cli.llm_unreachable",
    /// 引数: `detail`。
    CliDataRootUnusable => "cli.data_root_unusable",
    /// 引数: `detail`。
    CliConfigError => "cli.config_error",
    /// 設定が、この版の読めない新しい形式の版 (12 §7.2・§7.3)。
    CliConfigNewerHint => "cli.config_newer_hint",
    /// 引数: `key`。
    CliConfigIgnored => "cli.config_ignored",
    /// 引数: `recorded`。
    CliPromptLanguageFixed => "cli.prompt_language_fixed",
    /// 引数: `detail`。
    CliError => "cli.error",
    /// 引数: `moved_to`、`reason`。
    CliBroken => "cli.broken",
    CliAskRestore => "cli.ask_restore",
    /// 引数: `from`。
    CliRestored => "cli.restored",
    /// 引数: `backup`・`removed`・`docs`。
    CliRebuilt => "cli.rebuilt",
    /// 引数: `backup`・`docs`。
    CliRebuiltIndex => "cli.rebuilt_index",
    /// 引数: `detail`。
    CliRebuildFailed => "cli.rebuild_failed",
    CliRestoredFromJournal => "cli.restored_from_journal",
    /// `repair` の結果。引数: `backup`・`replayed`・`deletes`・`restored`・`lower`・`quarantined`・`metas`・
    /// `bad_lines`・`links_added`・`links_removed`・`lookups_added`・`lookups_removed`。
    CliRepaired => "cli.repaired",
    /// `repair` の忘れるの当て直し。引数: `patched`・`retracted`・`deleted`・`mismatched`。
    CliRepairedForgets => "cli.repaired_forgets",
    /// ジャーナルの伏せ字の前の行を除けなかった。
    CliRepairJournalPending => "cli.repair_journal_pending",
    /// 値の鍵が使えないので、忘れた値の事実の取り消しを当てていない。
    CliRepairKeyMissing => "cli.repair_key_missing",
    /// 引数: `detail`。
    CliRepairFailed => "cli.repair_failed",
    /// ストアの層をコミットした後に失敗した。引数: `restored`・`links_added`・`links_removed`・`lookups_added`・
    /// `lookups_removed`・`detail`・`backup`。
    CliRepairFailedAfterStore => "cli.repair_failed_after_store",
    /// DB のファイルが壊れていたので、`repair` ではなく `restore` で戻す案内。
    CliRepairBrokenHint => "cli.repair_broken_hint",
    /// データ根のフォルダが無い (何も作らずに断った)。引数: `path`。
    CliDataRootMissing => "cli.data_root_missing",
    /// データ根が新しい形式なので書き換えない。引数: `min_write`。
    CliReadOnlyNewerFormat => "cli.read_only_newer_format",
    /// 古い形式のデータ根を移行できず、読むだけで開いた。引数: `reason`。
    CliReadOnlyMigrationFailed => "cli.read_only_migration_failed",
    /// llama-server が API キーを拒んだ。引数: `url`、`status`、`env`。
    CliLlmUnauthorized => "cli.llm_unauthorized",
    /// データ根をほかの evorag が使っている。引数: `path`、`pid`。
    CliDataRootInUse => "cli.data_root_in_use",
    /// 引数: `count`、`path`、`kinds`。
    CliExported => "cli.exported",
    /// 引数: `path`、`backup`。
    CliConfigMigrated => "cli.config_migrated",
    /// 引数: `tried`。
    CliSetupGuide => "cli.setup_guide",
    /// 引数: `url`。
    CliSetupNeedsKey => "cli.setup_needs_key",
    /// 引数: `url`、`model`、`n_ctx`、`build`。
    CliSetupFound => "cli.setup_found",
    /// 引数: `default` (Enter で選ぶ言語。UI の言語)。
    CliSetupAskLanguage => "cli.setup_ask_language",
    /// 引数: `path`、`backup`。
    CliSetupAskOverwrite => "cli.setup_ask_overwrite",
    /// 引数: `path`。
    CliSetupWritten => "cli.setup_written",
    /// 引数: `path`。
    CliSetupUnchanged => "cli.setup_unchanged",
    /// 引数: `path`。
    CliSetupNotWritten => "cli.setup_not_written",
    /// 引数: `newer`、`corrupt`。
    CliExportSkipped => "cli.export_skipped",
    /// 引数: `path`。
    CliExportNotEmpty => "cli.export_not_empty",
    /// 出力先がデータ根の中にある (03 §11)。引数: `path`・`root`。
    CliExportInsideDataRoot => "cli.export_inside_data_root",
    /// 取り込んでいないジャーナルの行があるので書き出さない (03 §11)。引数: `count`。
    CliExportRefusedJournal => "cli.export_refused_journal",
    /// 当て直しの済んでいない忘れるがあるので書き出さない (03 §11)。
    CliExportRefusedForget => "cli.export_refused_forget",
    /// 空きが足りないので起動時の compact を見送った (03 §8)。引数: `free`、`need` (MiB)。
    CliCompactLowSpace => "cli.compact_low_space",
    /// 起動時の compact に失敗した (元のファイルのまま)。引数: `detail`。
    CliCompactFailed => "cli.compact_failed",
    /// 忘れるの指示と合わないターンがある (想起・裏の処理・書き出しから除く、04 §7.2)。引数: `count`。
    CliForgetMismatched => "cli.forget_mismatched",
    /// ジャーナルに伏せ字の前の行が残っている (書き直しの入れ替えに失敗した。sleep-time に試し直す、04 §7.8)。
    CliForgetJournalPending => "cli.forget_journal_pending",
    /// 再び覚えない印の鍵が使えないので、忘れた値に当たる事実の取り消しを当てていない (03 §3.1.1、04 §7.2)。
    CliForgetKeyMissing => "cli.forget_key_missing",
    // `evorag update` と、起動の更新の片付け (12 §7.2・§7.3)。
    /// 引数: `current`。
    CliUpdateUpToDate => "cli.update.up_to_date",
    /// 引数: `version`・`date`。
    CliUpdateAvailable => "cli.update.available",
    /// 引数: `version`・`date`。
    CliUpdateTarget => "cli.update.target",
    CliUpdateNotesHeader => "cli.update.notes_header",
    /// 引数: `url`。
    CliUpdateNotesPage => "cli.update.notes_page",
    /// 引数: `build`。
    CliUpdateLlamaMinBuild => "cli.update.llama_min_build",
    /// 引数: `min_write`・`current`。
    CliUpdateDbMinWrite => "cli.update.db_min_write",
    /// 引数: `key_id`。
    CliUpdateAddedKey => "cli.update.added_key",
    CliUpdateApplyHint => "cli.update.apply_hint",
    /// 引数: `current`・`upgrade_from`。
    CliUpdateUpgradeFirst => "cli.update.upgrade_first",
    /// 引数: `name`・`size`。
    CliUpdateDownloading => "cli.update.downloading",
    /// 引数: `dir`。
    CliUpdateGapApply => "cli.update.gap_apply",
    /// 引数: `dir`。
    CliUpdateGapRollback => "cli.update.gap_rollback",
    /// 引数: `op`。
    CliUpdateResumedCompleted => "cli.update.resumed_completed",
    /// 引数: `op`。
    CliUpdateResumedReverted => "cli.update.resumed_reverted",
    /// 引数: `files`。
    CliUpdateResumeUntouched => "cli.update.resume_untouched",
    /// 引数: `files`。
    CliUpdateResumeMissing => "cli.update.resume_missing",
    /// 引数: `files`。
    CliUpdateCleaned => "cli.update.cleaned",
    /// 引数: `from`・`to`。
    CliUpdateApplied => "cli.update.applied",
    /// 引数: `files`。
    CliUpdateLeft => "cli.update.left",
    /// 引数: `from`・`to`。
    CliUpdateRolledBack => "cli.update.rolled_back",
    CliUpdateDataUsable => "cli.update.data_usable",
    /// 引数: `format`・`min_write`。
    CliUpdateDataReadOnly => "cli.update.data_read_only",
    /// 引数: `format`・`min_read`。
    CliUpdateDataUnopenable => "cli.update.data_unopenable",
    CliUpdateDataUnknown => "cli.update.data_unknown",
    /// 引数: `path`。
    CliUpdateDataBackup => "cli.update.data_backup",
    CliUpdateDataJournal => "cli.update.data_journal",
    CliUpdateDataNoBackup => "cli.update.data_no_backup",
    /// v0.5 の取り込みで作った根を、戻した版が開けない (12 §7.2 の rollback の 3)。引数: `format`・`min_read`。
    CliUpdateDataImported => "cli.update.data_imported",
    /// 取り込みの前の古い根が残っている (`import.old_root` が `kept`)。引数: `path`。
    CliUpdateDataImportedKept => "cli.update.data_imported_kept",
    /// 取り込みの前の古い根を処分した (`disposed`)。
    CliUpdateDataImportedDisposed => "cli.update.data_imported_disposed",
    /// 取り込みの前の古い根が残っているかが分からない。引数: `path`。
    CliUpdateDataImportedUnknown => "cli.update.data_imported_unknown",
    /// 引数: `path`。
    CliUpdateConfigBackup => "cli.update.config_backup",
    /// 引数: `channel`。
    CliUpdateNotZip => "cli.update.not_zip",
    /// 引数: `found`・`expected`。
    CliUpdateExeName => "cli.update.exe_name",
    CliUpdateBusy => "cli.update.busy",
    /// 引数: `path`・`pid`。
    CliUpdateDataRootInUse => "cli.update.data_root_in_use",
    /// 引数: `path`。
    CliUpdateDataRootLock => "cli.update.data_root_lock",
    /// 引数: `requested`・`current`。
    CliUpdateNotNewer => "cli.update.not_newer",
    /// 引数: `version`。
    CliUpdateBadVersion => "cli.update.bad_version",
    /// 引数: `missing`・`url`。
    CliUpdateCpu => "cli.update.cpu",
    /// 引数: `arch`・`url`。
    CliUpdateArch => "cli.update.arch",
    /// 引数: `url`。
    CliUpdateNoRoots => "cli.update.no_roots",
    /// 引数: `reason`・`url`。
    CliUpdateNetwork => "cli.update.network",
    /// 引数: `reset`。
    CliUpdateRateLimited => "cli.update.rate_limited",
    CliUpdateRateLimitedUnknown => "cli.update.rate_limited_unknown",
    /// 引数: `version`・`what`。
    CliUpdateMissingFile => "cli.update.missing_file",
    /// 引数: `url`。
    CliUpdateListUnreadable => "cli.update.list_unreadable",
    /// 引数: `reason`。
    CliUpdateTampered => "cli.update.tampered",
    /// 引数: `reason`。
    CliUpdateUnusable => "cli.update.unusable",
    /// 引数: `url`。
    CliUpdateUnknownSchema => "cli.update.unknown_schema",
    /// 引数: `reason`。
    CliUpdateFailed => "cli.update.failed",
    /// 引数: `reason`。
    CliUpdateReverted => "cli.update.reverted",
    /// 引数: `reason`。
    CliUpdateNotRecorded => "cli.update.not_recorded",
    /// 引数: `reason`。
    CliUpdateRevertedNotRecorded => "cli.update.reverted_not_recorded",
    /// 引数: `dir`。
    CliUpdateForeignPlan => "cli.update.foreign_plan",
    CliUpdateNoPrev => "cli.update.no_prev",
    /// 引数: `line`。
    CliUpdatePrevNotEvorag => "cli.update.prev_not_evorag",
    /// 引数: `name`。
    CliUpdateLeftover => "cli.update.leftover",
    /// 引数: `name`。
    CliUpdateUnrelatedLeftover => "cli.update.unrelated_leftover",
    /// 引数: `dir`・`advice`。
    CliUpdateNotWritable => "cli.update.not_writable",
    /// 引数: `path`・`advice`。
    CliUpdateOthersCanWrite => "cli.update.others_can_write",
    CliUpdateNoStateDir => "cli.update.no_state_dir",
    /// 引数: `state`。
    CliUpdateManual => "cli.update.manual",
    CliUpdateStartupRestart => "cli.update.startup_restart",
    /// 引数: `reason`。
    CliUpdateStartupFailed => "cli.update.startup_failed",
    /// 続きが途中で失敗し、動いている evorag がインストール先のものと違う (12 §7.3)。引数: `reason`。
    CliUpdateStartupFailedRestart => "cli.update.startup_failed_restart",
    /// 引数: `files`。
    CliUpdateStartupKept => "cli.update.startup_kept",
    /// SOCKS のプロキシ。引数: `var`・`url`。
    CliUpdateUnsupportedProxySocks => "cli.update.unsupported_proxy_socks",
    /// http・https のほかのスキーム。引数: `var`・`url`。
    CliUpdateUnsupportedProxyScheme => "cli.update.unsupported_proxy_scheme",
    /// URL として読めない。引数: `var`・`url`。
    CliUpdateUnsupportedProxyInvalid => "cli.update.unsupported_proxy_invalid",
    /// 引数: `op`。
    CliUpdateRunAgain => "cli.update.run_again",
    /// 引数: `command`。
    CliUpdateReinstall => "cli.update.reinstall",
    CliUpdateReinstallSteps => "cli.update.reinstall_steps",
    /// 引数: `channel`・`version`。
    CliUpdateReinstallChannel => "cli.update.reinstall_channel",
    /// 引数: `current`・`upgrade_from`。
    CliUpdateUpgradeFirstReinstall => "cli.update.upgrade_first_reinstall",
    /// 引数: `path`・`advice`。
    CliUpdateOwnedByOther => "cli.update.owned_by_other",
    /// 引数: `path`・`advice`。
    CliUpdateUnsafeOwner => "cli.update.unsafe_owner",
    CliUpdateAdviceWindows => "cli.update.advice_windows",
    CliUpdateAdviceUnix => "cli.update.advice_unix",
    /// 引数: `detail`。
    CliUpdateDetail => "cli.update.detail",
    /// 引数: `cause`・`reason`。
    CliUpdateRevertFailed => "cli.update.revert_failed",
    /// 引数: `cause`・`reason`。
    CliUpdateRevertedNotRecordedCause => "cli.update.reverted_not_recorded_cause",
    // 理由の句と操作の名前 (置き換え・検証・通信の失敗を、英語の文言を差し込まずに示す、FR-907)。
    CliUpdateOpOpen => "cli.update.op.open",
    CliUpdateOpCreate => "cli.update.op.create",
    CliUpdateOpLock => "cli.update.op.lock",
    CliUpdateOpRead => "cli.update.op.read",
    CliUpdateOpWrite => "cli.update.op.write",
    CliUpdateOpRename => "cli.update.op.rename",
    CliUpdateOpRemove => "cli.update.op.remove",
    CliUpdateOpSync => "cli.update.op.sync",
    CliUpdateOpOther => "cli.update.op.other",
    /// 引数: `found`・`expected`。
    CliUpdateReasonExeName => "cli.update.reason.exe_name",
    CliUpdateReasonBusy => "cli.update.reason.busy",
    CliUpdateReasonStateUnreadable => "cli.update.reason.state_unreadable",
    /// 引数: `dir`。
    CliUpdateReasonForeignPlan => "cli.update.reason.foreign_plan",
    CliUpdateReasonPlanPending => "cli.update.reason.plan_pending",
    CliUpdateReasonUnknownRole => "cli.update.reason.unknown_role",
    /// 引数: `name`。
    CliUpdateReasonForeignFile => "cli.update.reason.foreign_file",
    CliUpdateReasonNothingToRestore => "cli.update.reason.nothing_to_restore",
    /// 引数: `name`。
    CliUpdateReasonLeftover => "cli.update.reason.leftover",
    /// 引数: `name`。
    CliUpdateReasonUnrelatedLeftover => "cli.update.reason.unrelated_leftover",
    /// 引数: `path`。
    CliUpdateReasonBlockingFile => "cli.update.reason.blocking_file",
    /// 引数: `path`。
    CliUpdateReasonOthersCanWrite => "cli.update.reason.others_can_write",
    /// 引数: `path`。
    CliUpdateReasonOwnedByOther => "cli.update.reason.owned_by_other",
    /// 引数: `dir`。
    CliUpdateReasonNotWritable => "cli.update.reason.not_writable",
    /// 引数: `name`。
    CliUpdateReasonNotRegularFile => "cli.update.reason.not_regular_file",
    /// 引数: `path`。
    CliUpdateReasonUnsafeOwner => "cli.update.reason.unsafe_owner",
    CliUpdateReasonNoPrev => "cli.update.reason.no_prev",
    /// 引数: `line`。
    CliUpdateReasonPrevNotEvorag => "cli.update.reason.prev_not_evorag",
    /// 引数: `reason`。
    CliUpdateReasonPrevProbe => "cli.update.reason.prev_probe",
    /// 引数: `name`。
    CliUpdateReasonChanged => "cli.update.reason.changed",
    CliUpdateReasonSameFile => "cli.update.reason.same_file",
    CliUpdateReasonWrittenDigest => "cli.update.reason.written_digest",
    /// 引数: `name`。
    CliUpdateReasonCopiedDigest => "cli.update.reason.copied_digest",
    /// 引数: `reason`。
    CliUpdateReasonReverted => "cli.update.reason.reverted",
    /// 引数: `reason`。
    CliUpdateReasonNotRecorded => "cli.update.reason.not_recorded",
    /// 引数: `reason`。
    CliUpdateReasonRevertedNotRecorded => "cli.update.reason.reverted_not_recorded",
    /// 引数: `cause`・`reason`。
    CliUpdateReasonRevertFailed => "cli.update.reason.revert_failed",
    /// 引数: `name`・`op`。
    CliUpdateReasonFile => "cli.update.reason.file",
    /// 引数: `path`・`op`。
    CliUpdateReasonIo => "cli.update.reason.io",
    /// 引数: `reason`。
    CliUpdateReasonState => "cli.update.reason.state",
    /// 引数: `line`・`expected`。
    CliUpdateReasonCheckVersion => "cli.update.reason.check_version",
    CliUpdateReasonProbeSpawn => "cli.update.reason.probe_spawn",
    /// 引数: `seconds`。
    CliUpdateReasonProbeTimeout => "cli.update.reason.probe_timeout",
    /// 引数: `status`。
    CliUpdateReasonProbeFailed => "cli.update.reason.probe_failed",
    CliUpdateReasonProbeOutput => "cli.update.reason.probe_output",
    CliUpdateReasonUnknown => "cli.update.reason.unknown",
    CliUpdateVerifySignatureMalformed => "cli.update.verify.signature_malformed",
    CliUpdateVerifyLegacySignature => "cli.update.verify.legacy_signature",
    /// 引数: `key_id`。
    CliUpdateVerifyUnknownKey => "cli.update.verify.unknown_key",
    /// 引数: `key_id`。
    CliUpdateVerifyBadSignature => "cli.update.verify.bad_signature",
    CliUpdateVerifyTrustedComment => "cli.update.verify.trusted_comment",
    CliUpdateVerifyUnknownSchema => "cli.update.verify.unknown_schema",
    CliUpdateVerifyMalformed => "cli.update.verify.malformed",
    CliUpdateVerifyNameMismatch => "cli.update.verify.name_mismatch",
    /// 引数: `found`・`source`・`expected`。
    CliUpdateVerifyVersionMismatch => "cli.update.verify.version_mismatch",
    CliUpdateVerifySourceComment => "cli.update.verify.source_comment",
    CliUpdateVerifySourceTag => "cli.update.verify.source_tag",
    CliUpdateVerifySourceRequested => "cli.update.verify.source_requested",
    /// 引数: `version`・`current`。
    CliUpdateVerifyNotNewer => "cli.update.verify.not_newer",
    /// 引数: `date`・`current`。
    CliUpdateVerifyDateTooOld => "cli.update.verify.date_too_old",
    /// 引数: `upgrade_from`。
    CliUpdateVerifyBelowUpgradeFrom => "cli.update.verify.below_upgrade_from",
    /// 引数: `target`。
    CliUpdateVerifyNoArtifact => "cli.update.verify.no_artifact",
    /// 引数: `target`・`count`。
    CliUpdateVerifyAmbiguousArtifact => "cli.update.verify.ambiguous_artifact",
    /// 引数: `what`・`limit`。
    CliUpdateVerifyTooLarge => "cli.update.verify.too_large",
    CliUpdateVerifyArchive => "cli.update.verify.archive",
    CliUpdateVerifyBuildDate => "cli.update.verify.build_date",
    /// 引数: `actual`・`expected`。
    CliUpdateVerifyArchiveSize => "cli.update.verify.archive_size",
    /// 引数: `size`。
    CliUpdateVerifyArchiveLonger => "cli.update.verify.archive_longer",
    CliUpdateVerifyArchiveDigest => "cli.update.verify.archive_digest",
    CliUpdateVerifyArchiveUnreadable => "cli.update.verify.archive_unreadable",
    CliUpdateVerifyExeMissing => "cli.update.verify.exe_missing",
    CliUpdateVerifyExeNotRegular => "cli.update.verify.exe_not_regular",
    CliUpdateVerifyDuplicateEntries => "cli.update.verify.duplicate_entries",
    /// 引数: `limit`。
    CliUpdateVerifyExeTooLarge => "cli.update.verify.exe_too_large",
    /// 引数: `limit`。
    CliUpdateVerifyUnpackedTooLarge => "cli.update.verify.unpacked_too_large",
    CliUpdateVerifyExeDigest => "cli.update.verify.exe_digest",
    CliUpdateNetRefused => "cli.update.net.refused",
    CliUpdateNetTooManyRedirects => "cli.update.net.too_many_redirects",
    CliUpdateNetBadRedirect => "cli.update.net.bad_redirect",
    CliUpdateNetConnect => "cli.update.net.connect",
    /// 引数: `seconds`。
    CliUpdateNetTimedOut => "cli.update.net.timed_out",
    /// 引数: `limit`。
    CliUpdateNetTooLarge => "cli.update.net.too_large",
    CliUpdateNetNotFound => "cli.update.net.not_found",
    /// 引数: `status`。
    CliUpdateNetStatus => "cli.update.net.status",
    // `evorag doctor` と `evorag backups list` (03 §10)。
    /// 引数: `path`。
    DoctorConfig => "doctor.config",
    /// 引数: `url`, `model`, `n_ctx`, `build`。
    DoctorLlmOk => "doctor.llm_ok",
    /// 引数: `url`, `detail`。
    DoctorLlmNg => "doctor.llm_ng",
    /// 引数: `path`。
    DoctorRoot => "doctor.root",
    DoctorDbMissing => "doctor.db_missing",
    /// DB のファイルが無いが、ジャーナルに行がある (DB を失った)。この根の退避は無い。引数: `lines`。
    DoctorDbLost => "doctor.db_lost",
    /// DB のファイルが無いが、ジャーナルに行があり、この根の退避がある (03 §8 の「DB のファイルが無いとき」)。
    /// 引数: `lines`, `path`。
    DoctorDbLostBackup => "doctor.db_lost_backup",
    /// 引数: `format`, `writer`。
    DoctorDbOk => "doctor.db_ok",
    /// 引数: `detail`。
    DoctorDbRepair => "doctor.db_repair",
    /// 引数: `detail`。
    DoctorDbBad => "doctor.db_bad",
    /// 引数: `kind`, `count`。
    DoctorRecords => "doctor.records",
    /// 引数: `unreadable`, `corrupt`, `newer`。
    DoctorProblemRecords => "doctor.problem_records",
    /// 引数: `count`。
    DoctorUnknownKinds => "doctor.unknown_kinds",
    /// 引数: `count`。
    DoctorQuarantine => "doctor.quarantine",
    /// 引数: `files`, `lines`, `bad`, `newer`, `partial`, `pending`。
    DoctorJournal => "doctor.journal",
    /// 引数: `count`, `latest`。
    DoctorBackups => "doctor.backups",
    DoctorBackupsNone => "doctor.backups_none",
    /// 引数: `prompt`, `gen`, `issues`。
    DoctorProbeChat => "doctor.probe_chat",
    DoctorProbeNoIssue => "doctor.probe_no_issue",
    DoctorProbeAuxThinkingOff => "doctor.probe_aux_thinking_off",
    /// 引数: `dims`, `ms`。
    DoctorProbeEmbed => "doctor.probe_embed",
    /// 引数: `ms`。
    DoctorProbeRerank => "doctor.probe_rerank",
    /// 引数: `role`, `detail`。
    DoctorProbeFailed => "doctor.probe_failed",
    DoctorProbeNone => "doctor.probe_none",
    /// 引数: `count`, `path`。
    DoctorBroken => "doctor.broken",
    /// 次の起動で compact する (`compact.pending`、03 §8)。
    DoctorCompactPending => "doctor.compact_pending",
    /// ジャーナルの `data_root.id` の行の値が DB の値と違う (03 §3.1.1)。引数: `db`, `journal`。
    DoctorDataRootIdMismatch => "doctor.data_root_id_mismatch",
    /// 忘れるの指示と合わないターンの数 (04 §7.2)。引数: `count`。
    DoctorForgetMismatched => "doctor.forget_mismatched",
    /// 当て直しの済んでいない忘れるがある (次の起動で当て直す、04 §7.2)。
    DoctorForgetPending => "doctor.forget_pending",
    /// ジャーナルに伏せ字の前の行が残っている。引数: `lines`・`directives`。
    DoctorForgetJournalLines => "doctor.forget_journal_lines",
    /// 忘れるの指示があるのに再び覚えない印の鍵が使えない (鍵に頼る当て直しを止めている、03 §3.1.1)。
    DoctorForgetKeyMissing => "doctor.forget_key_missing",
    /// 引数: `docs`, `segments`。
    DoctorIndexOk => "doctor.index_ok",
    DoctorIndexMissing => "doctor.index_missing",
    /// 引数: `detail`。
    DoctorIndexRebuild => "doctor.index_rebuild",
    /// 引数: `kind`, `dir`, `seq`。
    BackupsItem => "backups.item",
    BackupsNone => "backups.none",
    /// `backups purge` の確認。引数: `count`。
    BackupsPurgeAsk => "backups.purge_ask",
    /// 確かめなかったので消さなかった。
    BackupsPurgeDeclined => "backups.purge_declined",
    /// 引数: `count`。
    BackupsPurged => "backups.purged",
    /// 消せなかった退避がある。引数: `count`・`detail`。
    BackupsPurgeFailed => "backups.purge_failed",
    /// `import-v04` の確認 (03 §12.4、07 §5)。引数: `old`・`renamed`・`root`。
    ImportV04Ask => "import_v04.ask",
    /// `import-v04` の確認に足す、前の取り込みを消してやり直すこと。引数: `new`。
    ImportV04AskRedo => "import_v04.ask_redo",
    /// 照合を終えて止まった入れ替えを続けるかの確認。引数: `new`・`old`・`renamed`・`root`。
    ImportV04AskContinue => "import_v04.ask_continue",
    /// 確認で y 以外を答えた。
    ImportV04Declined => "import_v04.declined",
    /// 取り込みを始めた (書き始める前)。
    ImportV04Started => "import_v04.started",
    /// 取り込んで入れ替えた。引数: `root`・`renamed`・`copied`・`directives`・`excluded`。
    ImportV04Done => "import_v04.done",
    /// 止まった入れ替えを続けて終えた。引数: `root`・`renamed`。
    ImportV04Continued => "import_v04.continued",
    /// 取り込める根でない。引数: `reason`・`next`。
    ImportV04Refused => "import_v04.refused",
    /// 断った理由: データ根でない。引数: `path`。
    ImportV04ReasonNotDataRoot => "import_v04.reason.not_data_root",
    /// 断った理由: v0.4 で書き込みで開いていない。引数: `format`・`writer`。
    ImportV04ReasonNotOpenedByV04 => "import_v04.reason.not_opened_by_v04",
    /// 断った理由: もう新しい形式。引数: `format`。
    ImportV04ReasonNewerFormat => "import_v04.reason.newer_format",
    /// 断った理由: 忘れるの当て直しが残る。
    ImportV04ReasonForgetPending => "import_v04.reason.forget_pending",
    /// 断った理由: ジャーナルに取り込んでいない行・書きかけの末尾・書き直しの跡がある。引数: `lines`。
    ImportV04ReasonJournalPending => "import_v04.reason.journal_pending",
    /// 断った理由: 忘れるの鍵が使えない。
    ImportV04ReasonForgetKey => "import_v04.reason.forget_key",
    /// 断った理由: 前の v0.4 が正しく閉じていない。引数: `detail`。
    ImportV04ReasonUnfinished => "import_v04.reason.unfinished",
    /// 断った理由: 読めない。引数: `detail`。
    ImportV04ReasonUnreadable => "import_v04.reason.unreadable",
    /// 次にすること: 取り込み元のパスを確かめる。
    ImportV04NextCheckPath => "import_v04.next.check_path",
    /// 次にすること: v0.4 で一度起動して閉じる。
    ImportV04NextOpenOnceWithV04 => "import_v04.next.open_once_with_v04",
    /// 次にすること: v0.4 の doctor・repair で確かめる。
    ImportV04NextRepairWithV04 => "import_v04.next.repair_with_v04",
    /// 次にすること: 取り込みは要らない。
    ImportV04NextNothing => "import_v04.next.nothing",
    /// 照合が合わなかった (新しい根は消した)。引数: `detail`。
    ImportV04Mismatch => "import_v04.mismatch",
    /// 残った `.v05-import` を続けることも片付けることもできない。引数: `path`。
    ImportV04Leftover => "import_v04.leftover",
    /// 照合を終えた新しい根の古い根が無い。引数: `new`・`path`。
    ImportV04OldRootMissing => "import_v04.old_root_missing",
    /// 入れ替えの改名ができなかった。引数: `detail`。
    ImportV04RenameFailed => "import_v04.rename_failed",
    /// 入れ替えの改名の隙に、ほかのプロセスが根を開いた・書いた (改名は元に戻した)。引数: `detail`。
    ImportV04RenameGap => "import_v04.rename_gap",
    /// 作りかけの新しい根を消せなかった。引数: `path`・`detail`。
    ImportV04NotRemoved => "import_v04.not_removed",
    /// 断った理由: 古い根のパスがリンク。引数: `path`。
    ImportV04ReasonLink => "import_v04.reason.link",
    /// 断った理由: 古い根がマウントポイント。引数: `path`。
    ImportV04ReasonMountPoint => "import_v04.reason.mount_point",
    /// 断った理由: パスが Unicode として読めない。引数: `path`。
    ImportV04ReasonNonUnicode => "import_v04.reason.non_unicode",
    /// 次にすること: リンクの先の実際のフォルダを指す。
    ImportV04NextRealFolder => "import_v04.next.real_folder",
    /// 次にすること: マウントポイントの下のフォルダへ移す。
    ImportV04NextMoveIntoFolder => "import_v04.next.move_into_folder",
    /// 改名を元に戻せなかった (根の残った場所を示す)。引数: `left`・`detail`。
    ImportV04RenameNotUndone => "import_v04.rename_not_undone",
    /// 元の名前の根が無いので、`.v05-import` に触れずに止めた。引数: `root`・`new`。
    ImportV04OriginalMissing => "import_v04.original_missing",
    /// 元の名前の根と改名の後の古い根の両方がある。引数: `root`・`renamed`。
    ImportV04BothRoots => "import_v04.both_roots",
    /// 元の名前の根が、取り込み元とは別の根。引数: `root`・`new`。
    ImportV04OtherRoot => "import_v04.other_root",
    /// 元の名前の根を読めない。引数: `root`。
    ImportV04OriginalUnreadable => "import_v04.original_unreadable",
    /// `.v05-import` が壊れている (DB を読めない・ジャーナルが無い)。引数: `path`。
    ImportV04DamagedLeftover => "import_v04.damaged_leftover",
    /// `.v05-import` の DB を、ほかのプログラムが開いている (壊れたとせずに触れずに止めた)。引数: `path`。
    ImportV04LeftoverInUse => "import_v04.leftover_in_use",
    /// 照合の後に新しい根へ書いたのに、古い根も変わっている。引数: `new`。
    ImportV04NewRootUsed => "import_v04.new_root_used",
    ImportV04NewRootUnclear => "import_v04.new_root_unclear",
    /// `.v05-import` の取り込み元の記録が、この根のものでない。引数: `new`。
    ImportV04ForeignSource => "import_v04.foreign_source",
    /// データ根が無く、入れ替えが途中 (根を作らずに断った)。引数: `new`。
    CliImportPending => "cli.import_pending",
    /// `import.source` があって `import.report` が無い、ふだん使う名前のデータ根なので開かずに断った (03 §12.4 の
    /// 「書き方」)。引数: `path`。
    CliUnfinishedImport => "cli.unfinished_import",
    /// 照合の前に止まった取り込みの新しい根 (`.v05-import`) なので開かずに断った。引数: `path`・`original`。
    CliUnfinishedNewRoot => "cli.unfinished_new_root",
    /// v0.4 の根なので、在り場所では開かずに断った (何も書いていない、03 §12.4)。引数: `path`・`format`。
    CliNeedsImport => "cli.needs_import",
    /// 前回正しく閉じていない v0.4 の根か、DB が無い・読めない v0.4 の根なので、修復も作り直しもせずに断った (何も
    /// 書いていない、03 §8)。引数: `path`・`format`。
    CliNeedsV04Open => "cli.needs_v04_open",
    /// 形式の版が分からないときの `format` の引数。
    CliFormatUnknown => "cli.format_unknown",
    /// v0.5 の根へ、v0.4 以前の形式の退避を戻そうとした (何も変えていない)。引数: `backup`・`format`。
    CliRestoreBackupV04 => "cli.restore_backup_v04",
    CliRestoreOtherRoot => "cli.restore_other_root",
    CliRestoreUnproven => "cli.restore_unproven",
    CliRestoreUnprovenDamaged => "cli.restore_unproven_damaged",
    /// `rebuild --facts` は v0.5 では受け付けない (03 §10、OQ-55 の 5)。
    CliRebuildFactsV05 => "cli.rebuild_facts_v05",
    /// `rebuild --ledgers` の確認の前に示す、頼む呼び直し (03 §10、04 §5.2.1)。引数: `count`。
    CliRebuildLedgersPlan => "cli.rebuild_ledgers_plan",
    /// `rebuild --ledgers` の時間の目安 (分)。引数: `minutes`。
    CliRebuildLedgersEstimateMinutes => "cli.rebuild_ledgers_estimate_minutes",
    /// `rebuild --ledgers` の時間の目安 (時間)。引数: `hours`。
    CliRebuildLedgersEstimateHours => "cli.rebuild_ledgers_estimate_hours",
    /// `rebuild --ledgers` で、点検で測った生成の速さが無いので時間の目安を示せない。
    CliRebuildLedgersNoEstimate => "cli.rebuild_ledgers_no_estimate",
    /// `rebuild --ledgers` の確認。
    CliRebuildLedgersAsk => "cli.rebuild_ledgers_ask",
    /// `rebuild --ledgers` の確認で y 以外を答えた (何も変えずに 1 で終わる)。
    CliRebuildLedgersDeclined => "cli.rebuild_ledgers_declined",
    /// `rebuild --ledgers` で、区切りが 1 つも無い (何も変えずに 0 で終わる)。
    CliRebuildLedgersNone => "cli.rebuild_ledgers_none",
    /// `rebuild --ledgers` で job を書いた。引数: `backup`・`count`。
    CliRebuiltLedgers => "cli.rebuilt_ledgers",
    /// TUI の起動で v0.4 の根を開こうとした (取り込むかを尋ねる前の説明、03 §12.4)。引数: `path`・`format`。
    ImportV04AtStartup => "import_v04.at_startup",
    /// TUI の起動の取り込みの確認で y 以外を答えた (何も変えずに 2 で終わる)。
    ImportV04DeclinedAtStartup => "import_v04.declined_at_startup",
    /// `doctor`: v0.4 の根 (v0.5 では取り込みが要る)。引数: `format`。
    DoctorNeedsImport => "doctor.needs_import",
    /// `doctor`: 前回正しく閉じていない (か DB が無い・読めない) v0.4 の根。引数: `format`。
    DoctorNeedsV04Open => "doctor.needs_v04_open",
    /// `backups list` の、ID の分からない退避の行。引数: `kind`, `dir`, `seq`。
    BackupsItemUnknownRoot => "backups.item_unknown_root",
    /// 起動の前に、止まった入れ替えを続けて終えた。引数: `root`・`renamed`。
    ImportV04ResumedAtStartup => "import_v04.resumed_at_startup",
    /// 起動の前に、作りかけの新しい根を消した。引数: `new`。
    ImportV04RemovedUnfinishedAtStartup => "import_v04.removed_unfinished_at_startup",
    /// 起動の前に、古い根が変わっていたので、取り込んだ新しい根を消して古い根を元の名前に戻した。引数: `root`。
    ImportV04RemovedStaleAtStartup => "import_v04.removed_stale_at_startup",
    /// `reset` の確認: 今のデータ根を消す (03 §10.2)。引数: `path`・`backups` (中の退避の数)。
    ResetAskRoot => "reset.ask_root",
    /// `reset --old` の確認: 古い根を消す。引数: `path`・`backups`。
    ResetAskOldRoot => "reset.ask_old_root",
    /// `reset --old` の確認: 古い根がもう無い (外の退避を消して処分を記録するだけ)。引数: `path`。
    ResetAskOldMissing => "reset.ask_old_missing",
    /// `reset --old` の確認: 古い根が無いまま続けると消す外の退避。引数: `dir`・`count`・`paths` (始めの 10 個)。画面でも
    /// 使う。
    ResetAskOldOutside => "reset.ask_old_outside",
    /// `reset --old` の 2 つ目の問い: 古い根が無いまま、外の退避も消すか。引数: `count`。
    ResetAskOldOutsideConfirm => "reset.ask_old_outside_confirm",
    /// 古い根が無く、外の退避に取り込みより新しいものか読めないものがある。画面でも使う。
    ResetAskOldOutsideNewer => "reset.ask_old_outside_newer",
    /// `reset` の確認: 前の reset の消しかけのフォルダの続きも消す。引数: `path`。
    ResetAskLeftover => "reset.ask_leftover",
    /// `reset` の確認: `storage.backup_dir` の中の、対象の根の退避も消す。引数: `dir`・`count`。
    ResetAskBackups => "reset.ask_backups",
    /// `reset --old` の確認: 古い根の中の DB (退避と `broken/`) は、別の根のものも一緒に消える (03 §10.2 の「中の退避」)。
    /// 引数: `count`・`others`。画面でも使う。
    ResetAskOldInside => "reset.ask_old_inside",
    ResetAskOldNewerBackups => "reset.ask_old_newer_backups",
    /// `reset` の確認: `storage.backup_dir` の中に、写しを修復しても読めない退避がある (どの根のものか分からないので
    /// 消さない、03 §10.2)。引数: `count`・`paths`。
    ResetAskUnreadableBackups => "reset.ask_unreadable_backups",
    /// `reset` の結果: 読めない退避を消さずに残した。引数: `count`・`paths`。
    ResetUnreadableBackups => "reset.unreadable_backups",
    /// `reset --old` の確認: 取り込みの後に忘れた値が古い根に残っていること。引数: `forgets`・`excluded`。
    ResetAskOldForgets => "reset.ask_old_forgets",
    /// `reset --old` の確認: 取り込みの後に v0.4 で記録を足した (消すと一緒に消える、03 §10.2 の「足した古い根」)。
    /// 引数: `added` (`reset.added_lines` か `reset.added_uncountable` の文言)。
    ResetAskOldChanged => "reset.ask_old_changed",
    /// `reset --old` の確認: DB が無いか壊れていて、中の手がかりで古い根と確かめたもの (書き出せないので、フォルダごと
    /// 写すことを示す、03 §10.2 の「足した古い根」)。画面でも使う。
    ResetAskOldNoDatabase => "reset.ask_old_no_database",
    /// `reset --old` の重ねた確認: 語を打たせる (`--yes` でも省かない)。引数: `word`。
    ResetAskOldChangedConfirm => "reset.ask_old_changed_confirm",
    ResetAskOldOnlyHere => "reset.ask_old_only_here",
    ResetAskOldTotal => "reset.ask_old_total",
    /// 足した様子: 増えた行の数。引数: `lines`。
    ResetAddedLines => "reset.added_lines",
    /// 足した様子: 古い根の連番が減っていて、数えられない。
    ResetAddedUncountable => "reset.added_uncountable",
    /// 足した様子: 古い根の DB が無い・壊れていて、数えられない。
    ResetAddedNoDatabase => "reset.added_no_database",
    /// 足した様子: 古い根のジャーナルが無い・読めないので、数えられない。
    ResetAddedNoJournal => "reset.added_no_journal",
    /// 足した様子: 取り込みより新しい退避があり、数えられない。
    ResetAddedNewerBackup => "reset.added_newer_backup",
    /// 足した様子: 古い根が見つからず、外の退避に取り込みより新しいものか読めないものがある。
    ResetAddedMissingRoot => "reset.added_missing_root",
    /// 古い根の DB をほかが開いている・権限が無い (2)。引数: `path`。
    ResetDbInUse => "reset.db_in_use",
    /// DB を読むための写しを作れない (壊れたとはみなさない)。引数: `path`・`detail`。
    ResetDbNotCopied => "reset.db_not_copied",
    ResetDbUnreadable => "reset.db_unreadable",
    /// 古い根の中に、evorag の作らないものがある。引数: `path`・`count`・`names`。
    ResetOldForeign => "reset.old_foreign",
    /// DB が無いか壊れていて、古い根だと示す手がかりも無い。引数: `path`。
    ResetOldUnconfirmed => "reset.old_unconfirmed",
    /// 確かめた後にファイルが足された・変わった。引数: `path`・`names`。
    ResetChangedAfterCheck => "reset.changed_after_check",
    /// 今の根が正しく閉じていないか壊れていて、`--old` を続けられない。引数: `root`。
    ResetCurrentUnclean => "reset.current_unclean",
    /// `reset` の確認: 今の根が正しく閉じていない。引数: `path`。
    ResetAskUnclean => "reset.ask_unclean",
    /// 古い根を処分できないときに、次にすること: ほかのプログラムを閉じてやり直す。引数: `path`。
    ResetOldNext => "reset.old_next",
    /// 次にすること: 一時のフォルダに空きを作る。引数: `path`。
    ResetOldNextCopy => "reset.old_next_copy",
    /// 次にすること: evorag の作らないものを外へ移す。引数: `path`。
    ResetOldNextForeign => "reset.old_next_foreign",
    /// 次にすること: 中身を確かめて手で消すか移す (別の根・マウントポイント・消しかけに見えないフォルダ)。引数: `path`。
    ResetOldNextByHand => "reset.old_next_by_hand",
    /// 次にすること: DB が無いか壊れている (v0.4 で開かず、残すならフォルダごと写す)。引数: `path`。
    ResetOldNextNoDatabase => "reset.old_next_no_database",
    /// 次にすること: 古い根がリンク。引数: `path`。
    ResetOldNextLink => "reset.old_next_link",
    /// 次にすること: 古い根の中の退避の置き場所の中身を移してから、設定を直す。引数: `path`・`dir`。
    ResetOldNextMoveBackups => "reset.old_next_move_backups",
    /// 次にすること: 重なるものがあるので、手で消さない。引数: `path`。
    ResetOldNextOverlap => "reset.old_next_overlap",
    /// 次にすること: 確かめた後に変わったので、確かめ直す。引数: `path`。
    ResetOldNextAgain => "reset.old_next_again",
    /// 次にすることの続き: 手で消せば、古い根が見つからないものとして続けられる。
    ResetOldNextMissing => "reset.old_next_missing",
    /// 次にすることの続き: 手で消しても、ほかに残るものがある。引数: `paths`。
    ResetOldNextRest => "reset.old_next_rest",
    /// 次にすることの続き: 見つからないものとして続けると、外の退避も消える。引数: `dir`。
    ResetOldNextBackups => "reset.old_next_backups",
    /// `reset` の確認: 取り込みの前の古い根が残っている (一緒に消すことを勧める)。引数: `path`。
    ResetAskKeptOld => "reset.ask_kept_old",
    /// `reset` の確認: 消しかけの続きだけでなく、今のデータ根も消すこと。引数: `path`。
    ResetAskAlsoRoot => "reset.ask_also_root",
    /// `reset` (`--old` なし) の確認: 古い根の消しかけは、この操作では消えない (`--old` で消す)。引数: `path`。
    ResetAskOldLeftoverNotHere => "reset.ask_old_leftover_not_here",
    /// `reset` の注意 (元に戻せない・OS のバックアップと書き出しには残りうる・設定は残す)。`--yes` でも出す。
    ResetIrreversible => "reset.irreversible",
    /// `reset` の問い。
    ResetAskConfirm => "reset.ask_confirm",
    /// 確認で y 以外を答えた。
    ResetDeclined => "reset.declined",
    /// 今のデータ根を消した。引数: `path`・`backups` (消した外の退避の数)。
    ResetDone => "reset.done",
    /// 古い根を消して処分を記録した。引数: `path`・`backups`。
    ResetDoneOld => "reset.done_old",
    /// 古い根が見つからず、外の退避を消して処分を記録した。引数: `path`・`backups`。
    ResetDoneOldMissing => "reset.done_old_missing",
    /// 画面に示した古い根の様子と、処分の直前に調べたものが違う。
    ResetStateChanged => "reset.state_changed",
    /// 消せないものが残った。引数: `paths`・`command`。
    ResetLeft => "reset.left",
    /// データ根でない。引数: `path`。
    ResetNotDataRoot => "reset.not_data_root",
    /// 今の根が import-v04 で作った根でない。引数: `root`。
    ResetNotImported => "reset.not_imported",
    /// 古い根はもう処分してある。
    ResetAlreadyDisposed => "reset.already_disposed",
    /// 古い根の ID が import.source と違う。引数: `path`。
    ResetIdMismatch => "reset.id_mismatch",
    /// 対象が今の根・設定・状態のフォルダと重なる。引数: `path`・`other`。
    ResetOverlaps => "reset.overlaps",
    /// 対象がリンク。引数: `path`。
    ResetLink => "reset.link",
    /// 古い根がリンク。引数: `path`・`to` (リンクの先)。
    ResetOldLink => "reset.old_link",
    /// 対象がマウントポイント。引数: `path`。
    ResetMountPoint => "reset.mount_point",
    /// 取り込みの後に古い根へ足した記録を消すことが、確かめられていない (手順の (0))。引数: `path`。
    ResetOldChanged => "reset.old_changed",
    /// 消しかけに見えないフォルダがある。引数: `path`。
    ResetUnknownLeftover => "reset.unknown_leftover",
    ResetUnknownLeftoverNext => "reset.unknown_leftover_next",
    /// 改名の隙にほかのプロセスが開いた (2)。引数: `detail`。
    ResetRenameGap => "reset.rename_gap",
    /// 改名できなかった。引数: `detail`。
    ResetRenameFailed => "reset.rename_failed",
    /// 改名を元に戻せなかった。引数: `left`・`detail`・`command`。
    ResetRenameNotUndone => "reset.rename_not_undone",
    /// 今の根の取り込みが途中 (`.v05-import` がある)。引数: `root`・`new`。
    ResetImportPending => "reset.import_pending",
    /// 今の根に取り込みの照合の結果が無い。引数: `root`。
    ResetImportUnfinished => "reset.import_unfinished",
    /// 古い根の親のフォルダが無い。引数: `path`。
    ResetOldParentMissing => "reset.old_parent_missing",
    /// 対象の中の退避の置き場所に、ほかの根の退避がある。引数: `path`・`dir`・`backup`。
    ResetBackupDirInside => "reset.backup_dir_inside",
    /// 古い根の中の `backups` のほかの場所に、`storage.backup_dir` がある。引数: `path`・`dir`。
    ResetBackupDirInsideOld => "reset.backup_dir_inside_old",
    /// 古い根を消したが、処分を記録できなかった。引数: `detail`。
    ResetMarkFailed => "reset.mark_failed",
    /// `doctor`: 今の根の reset の消しかけのフォルダが残っている。引数: `path`・`root`。
    ResetLeftoverFound => "reset.leftover_found",
    /// `doctor`: 古い根の reset --old の消しかけのフォルダが残っている。引数: `path`。
    ResetLeftoverFoundOld => "reset.leftover_found_old",
    /// 終了のために中断した。
    InterruptedByShutdown => "response.interrupted_by_shutdown",
    /// 応答が、本文が空のまま思考で生成の上限を使い切った (失敗のターン、06 §6.1、v0.6)。
    ResponseThinkingExhausted => "response.thinking_exhausted",
    /// 応答の本文の頭に混ざった思考 (`<think>`) が、`</think>` の無いまま終わった (失敗のターン、06 §6.1、v0.6)。
    ResponseThinkingUnclosed => "response.thinking_unclosed",
    /// 応答の欄の「考えています」に思考の経過の秒を添えた形 (07 §2.2、v0.6)。引数: `secs`。
    UiThinkingFor => "ui.thinking_for",
    /// 状態の行の「考えています」に思考の経過の秒を添えた形 (07 §2.2、v0.6)。引数: `secs`。
    UiStatusThinkingFor => "ui.status.thinking_for",
    /// 並べた語の区切り (`ja` は読点)。セッションの題名・点検の理由・書き出した記録の種類を並べる。
    UiSepComma => "ui.sep.comma",
    /// 並べた短い項目の区切り (`ja` は中黒)。事実の変化の件数・忘れるの選択を並べる。
    UiSepDot => "ui.sep.dot",
    /// 並べた文の区切り (`ja` は句点)。
    UiSepSentence => "ui.sep.sentence",
    /// 事実の行の主語と属性 (確認の画面・ほかの行の表示)。引数: `subject`、`attr`。
    UiFactsLabel => "ui.facts.label",
    /// `doctor` のモデルの点検の問題 (`ui.sep.sentence` で並べた理由)。引数: `issues`。
    DoctorProbeIssues => "doctor.probe_issues",
    /// API キーの環境変数を設定していない (`cli.llm_unauthorized` の `env`)。
    CliEnvUnset => "cli.env_unset",
    /// `evorag setup` が書く設定ファイルの説明 (TOML のコメント、`# ` で始める)。
    CliSetupConfigHeader => "cli.setup.config_header",
    CliSetupConfigPromptLanguage => "cli.setup.config_prompt_language",
    CliSetupConfigRouterModel => "cli.setup.config_router_model",
    CliSetupConfigApiKeyEnv => "cli.setup.config_api_key_env",
    /// `--help` の文 (07 §5)。clap の命令に、UI の言語のカタログから当てる。
    CliHelpAbout => "cli.help.about",
    CliHelpDataRoot => "cli.help.data_root",
    CliHelpConfig => "cli.help.config",
    CliHelpSetup => "cli.help.setup",
    CliHelpSetupUrl => "cli.help.setup_url",
    CliHelpSetupApiKeyEnv => "cli.help.setup_api_key_env",
    CliHelpSetupYes => "cli.help.setup_yes",
    CliHelpDoctor => "cli.help.doctor",
    CliHelpBackups => "cli.help.backups",
    CliHelpBackupsList => "cli.help.backups_list",
    CliHelpBackupsPurge => "cli.help.backups_purge",
    CliHelpBackupsPurgeYes => "cli.help.backups_purge_yes",
    CliHelpExport => "cli.help.export",
    CliHelpExportOut => "cli.help.export_out",
    CliHelpRebuild => "cli.help.rebuild",
    CliHelpRebuildIndex => "cli.help.rebuild_index",
    CliHelpRebuildFacts => "cli.help.rebuild_facts",
    CliHelpRebuildLedgers => "cli.help.rebuild_ledgers",
    CliHelpRebuildYes => "cli.help.rebuild_yes",
    CliHelpRestore => "cli.help.restore",
    CliHelpRestoreBackup => "cli.help.restore_backup",
    CliHelpRepair => "cli.help.repair",
    CliHelpUpdate => "cli.help.update",
    CliHelpUpdateCheck => "cli.help.update_check",
    CliHelpUpdateApply => "cli.help.update_apply",
    CliHelpUpdateApplyVersion => "cli.help.update_apply_version",
    CliHelpUpdateRollback => "cli.help.update_rollback",
    CliHelpImportV04 => "cli.help.import_v04",
    CliHelpImportV04From => "cli.help.import_v04_from",
    CliHelpReset => "cli.help.reset",
    CliHelpResetOld => "cli.help.reset_old",
    CliHelpResetYes => "cli.help.reset_yes",
    CliHelpSleep => "cli.help.sleep",
    CliHelpSleepYes => "cli.help.sleep_yes",
    /// `evorag sleep` (07 §5): 始めた (止め方を示す)。
    CliSleepStarted => "cli.sleep.started",
    /// `evorag sleep`: 電池で動いている (続けるかを尋ねる)。
    CliSleepAskBattery => "cli.sleep.ask_battery",
    /// `evorag sleep`: 電池の問いに y 以外を答えた (何も変えずに 1 で終わる)。
    CliSleepDeclined => "cli.sleep.declined",
    /// `evorag sleep`: 進み具合の 1 行 (件数を数えない手順)。引数: `elapsed`・`step`・`steps`。
    CliSleepProgress => "cli.sleep.progress",
    /// `evorag sleep`: 進み具合の 1 行 (残りの件数のある手順)。引数: `elapsed`・`step`・`count`・`steps`。
    CliSleepProgressCount => "cli.sleep.progress_count",
    /// `evorag sleep`: 止める操作を受けた (書き終えたものを残してから終わる。もう一度で待たずに終える、07 §5)。
    CliSleepStopping => "cli.sleep.stopping",
    /// `evorag sleep`: 残りが無くなった。引数: `segments`・`ledgers`・`tokens`・`elapsed`。
    CliSleepDone => "cli.sleep.done",
    /// `evorag sleep`: 止めた。引数: `segments`・`ledgers`・`tokens`・`elapsed`。
    CliSleepStopped => "cli.sleep.stopped",
    /// `evorag sleep`: 手順の一部が終わらなかった。引数: `segments`・`ledgers`・`tokens`・`elapsed`。
    CliSleepFailed => "cli.sleep.failed",
    /// `evorag sleep`: 空きが足りないので止めた。引数: `segments`・`ledgers`・`tokens`・`elapsed`。
    CliSleepLowSpace => "cli.sleep.low_space",
    /// `evorag sleep`: 残っている手順。引数: `steps` (`ui.sep.comma` で並べた手順の名前)。
    CliSleepRemaining => "cli.sleep.remaining",
    /// `evorag sleep`: 呼び直すかの判定に当たる区切りの残り。引数: `count`。
    CliSleepRemainingSegments => "cli.sleep.remaining_segments",
    /// `evorag sleep`: 区切りの呼び出しを止めている (モデルの点検に通らない、06 §2.1)。
    CliSleepMemoryStopped => "cli.sleep.memory_stopped",
    /// `evorag sleep`: 区切りの呼び出しが、モデルの点検を待っている (点検が終わらなかった)。
    CliSleepMemoryPending => "cli.sleep.memory_pending",
    /// `evorag sleep`: 続きは次の `evorag sleep` か TUI の裏の処理で進む。
    CliSleepContinueLater => "cli.sleep.continue_later",
    /// `evorag sleep` の手順の名前 (進み具合と残りの行)。
    CliSleepStepProbe => "cli.sleep.step.probe",
    CliSleepStepCalibrate => "cli.sleep.step.calibrate",
    CliSleepStepForget => "cli.sleep.step.forget",
    CliSleepStepEmbed => "cli.sleep.step.embed",
    CliSleepStepLedgers => "cli.sleep.step.ledgers",
    CliSleepStepDerive => "cli.sleep.step.derive",
    CliSleepStepIndex => "cli.sleep.step.index",
    CliSleepStepProfile => "cli.sleep.step.profile",
    CliSleepStepCleanup => "cli.sleep.step.cleanup",
    CliSleepStepBackup => "cli.sleep.step.backup",
    CliSleepStepOther => "cli.sleep.step.other",
    /// `/model` の memory の役割で、`llm.memory` を設定していない (chat と同じモデルを使う、06 §2.1)。
    UiRoleStatusSameAsChat => "ui.role_status.same_as_chat",
    /// 状態の行: memory の役割を使えず、chat で区切りの呼び出しをしている (06 §2.1)。
    UiStatusMemoryFallback => "ui.status.memory_fallback",
    /// 状態の行: chat でも呼べないので、区切りの呼び出しを止めている (06 §2.1)。
    UiStatusMemoryStopped => "ui.status.memory_stopped",
    /// memory の役割の縮退に入った。引数: `reason` (`ui.memory_reason.*`)。
    UiMemoryFallback => "ui.notice.memory_fallback",
    /// memory の役割が使えるようになった (縮退から戻った)。
    UiMemoryRestored => "ui.notice.memory_restored",
    /// chat でも呼べないので、区切りの呼び出しを止めた。
    UiMemoryStopped => "ui.notice.memory_stopped",
    /// chat で区切りの呼び出しができるようになった (止めていたのを戻した)。
    UiMemoryResumed => "ui.notice.memory_resumed",
    /// memory の役割を使えない理由。
    UiMemoryReasonWaiting => "ui.memory_reason.waiting",
    UiMemoryReasonMismatch => "ui.memory_reason.mismatch",
    UiMemoryReasonProbeFailed => "ui.memory_reason.probe_failed",
    /// memory のモデルの点検で、使えない機能が見つかった。引数: `reasons`。
    UiProbeIssuesMemory => "ui.notice.probe_issues_memory",
    /// memory のモデルの点検: 思考を切れない (`--reasoning-budget 0` の案内、06 §3.3)。
    UiProbeMemoryThinkingNotOff => "probe.memory_thinking_not_off",
    /// 起動時: memory の役割に繋がらない (chat で代行する)。
    CliMemoryWaiting => "cli.memory_waiting",
    /// 起動時: memory のモデルが記録と違う (chat で代行する)。引数: `recorded`、`connected`。
    CliMemoryMismatch => "cli.memory_mismatch",
    /// `doctor` の memory の役割 (06 §2.1)。
    DoctorMemoryDefault => "doctor.memory_default",
    /// 引数: `url`、`file`。
    DoctorMemoryOk => "doctor.memory_ok",
    /// 引数: `url`、`file`。
    DoctorMemoryNotRecorded => "doctor.memory_not_recorded",
    /// 引数: `url`、`detail`。
    DoctorMemoryUnreachable => "doctor.memory_unreachable",
    /// 引数: `recorded`、`connected`。
    DoctorMemoryMismatch => "doctor.memory_mismatch",
    DoctorMemoryProbeFailed => "doctor.memory_probe_failed",
    DoctorMemoryStopped => "doctor.memory_stopped",
    /// `doctor` の memory のモデルの点検。引数: `prompt`、`gen`、`issues`。
    DoctorProbeMemory => "doctor.probe_memory",
    /// 点検が memory の呼び出しに思考を切る指定を自動で足した (06 §6、OQ-52)。
    DoctorProbeMemoryAuxThinkingOff => "doctor.probe_memory_aux_thinking_off",
    /// 要求の指定では思考を切れないモデルへの `--reasoning-budget 0` の案内 (06 §3.3)。
    DoctorProbeReasoningBudget => "doctor.probe_reasoning_budget",
    /// `doctor --deep` (03 §10.1)。値と本文を出さない (ID と件数だけ、NFR-502)。
    DoctorDeepStart => "doctor.deep_start",
    DoctorDeepNeedsImport => "doctor.deep_needs_import",
    DoctorDeepNoDatabase => "doctor.deep_no_database",
    /// 引数: `detail`。
    DoctorDeepFailed => "doctor.deep_failed",
    /// 記録の整合 (03 §10.1)。
    DoctorDeepIntegrityStart => "doctor.deep_integrity_start",
    /// 引数: `corrupt`、`unreadable`、`bad_keys`。
    DoctorDeepIntegrityRecords => "doctor.deep_integrity_records",
    /// 種類ごとの壊れた記録。引数: `kind`、`corrupt`、`unreadable`。
    DoctorDeepIntegrityRecordKind => "doctor.deep_integrity_record_kind",
    /// 引数: `dangling`、`unowned`、`unpaired`、`missing`、`extra`。
    DoctorDeepIntegrityLinks => "doctor.deep_integrity_links",
    /// 引数: `stale`、`missing`、`extra`。
    DoctorDeepIntegrityLookups => "doctor.deep_integrity_lookups",
    /// 引数: `missing`、`inverted`。
    DoctorDeepIntegrityJournal => "doctor.deep_integrity_journal",
    /// 種類ごとの、ジャーナルにあって DB に無い記録。引数: `kind`、`count`。
    DoctorDeepIntegrityJournalKind => "doctor.deep_integrity_journal_kind",
    /// ジャーナルの壊れた行と欠けた組 (知らせ)。引数: `bad`、`groups`。
    DoctorDeepIntegrityJournalLines => "doctor.deep_integrity_journal_lines",
    DoctorDeepIntegrityJournalUnknown => "doctor.deep_integrity_journal_unknown",
    /// 引数: `chunks`、`embeddings`、`blobs`、`feedback`、`segments`、`ledgers`、`units`。
    DoctorDeepIntegritySourceless => "doctor.deep_integrity_sourceless",
    DoctorDeepIntegrityOk => "doctor.deep_integrity_ok",
    DoctorDeepIntegrityNext => "doctor.deep_integrity_next",
    DoctorDeepDeriveStart => "doctor.deep_derive_start",
    DoctorDeepDeriveSelectionRecorded => "doctor.deep_derive_selection_recorded",
    DoctorDeepDeriveSelectionNoSelection => "doctor.deep_derive_selection_no_selection",
    DoctorDeepDeriveSelectionNoRecord => "doctor.deep_derive_selection_no_record",
    DoctorDeepDeriveSelectionChanged => "doctor.deep_derive_selection_changed",
    /// 引数: `derived`、`stored`。
    DoctorDeepDeriveUnits => "doctor.deep_derive_units",
    /// 引数: `layer` (`world`・`episode`)、`missing`、`extra`、`differ`。
    DoctorDeepDeriveLayer => "doctor.deep_derive_layer",
    /// 引数: `count`。
    DoctorDeepDeriveUnreadable => "doctor.deep_derive_unreadable",
    DoctorDeepDeriveFingerprintOk => "doctor.deep_derive_fingerprint_ok",
    DoctorDeepDeriveFingerprintDiffers => "doctor.deep_derive_fingerprint_differs",
    DoctorDeepDeriveFingerprintMissing => "doctor.deep_derive_fingerprint_missing",
    /// 引数: `count`。
    DoctorDeepDeriveImportEnds => "doctor.deep_derive_import_ends",
    DoctorDeepDeriveKeyUnavailable => "doctor.deep_derive_key_unavailable",
    DoctorDeepDeriveDirectivesUnreadable => "doctor.deep_derive_directives_unreadable",
    DoctorDeepDeriveOk => "doctor.deep_derive_ok",
    DoctorDeepDeriveMismatchRestart => "doctor.deep_derive_mismatch_restart",
    DoctorDeepDeriveMismatchRebuild => "doctor.deep_derive_mismatch_rebuild",
    /// 忘れた値の残りの走査 (03 §10.1)。引数: `count` (忘れるの指示の数)。
    DoctorDeepForgetStart => "doctor.deep_forget_start",
    DoctorDeepForgetNone => "doctor.deep_forget_none",
    DoctorDeepForgetDirectivesUnreadable => "doctor.deep_forget_directives_unreadable",
    DoctorDeepForgetKeyUnavailable => "doctor.deep_forget_key_unavailable",
    /// 置き場所ごとの件数。引数: `left`、`unknown`。
    DoctorDeepForgetTurns => "doctor.deep_forget_turns",
    /// 引数: `left`、`unknown`。
    DoctorDeepForgetJournal => "doctor.deep_forget_journal",
    /// 引数: `left`、`unknown`。
    DoctorDeepForgetLedgers => "doctor.deep_forget_ledgers",
    /// 引数: `left`、`unknown`。
    DoctorDeepForgetUnits => "doctor.deep_forget_units",
    /// 引数: `left`、`unknown`。
    DoctorDeepForgetChunks => "doctor.deep_forget_chunks",
    /// 引数: `left`、`unknown`。
    DoctorDeepForgetIndex => "doctor.deep_forget_index",
    /// 引数: `left`、`unknown`。
    DoctorDeepForgetQuarantine => "doctor.deep_forget_quarantine",
    /// 引数: `checked`、`unopened`。
    DoctorDeepForgetBackups => "doctor.deep_forget_backups",
    /// 引数: `turns`、`turns_unknown`、`ledgers`、`ledgers_unknown`、`quarantine`、`quarantine_unknown`。
    DoctorDeepForgetBackupPlaces => "doctor.deep_forget_backup_places",
    /// 引数: `count` (取り込みの後の忘れるの数)。
    DoctorDeepForgetOldRoot => "doctor.deep_forget_old_root",
    DoctorDeepForgetOk => "doctor.deep_forget_ok",
    DoctorDeepForgetNextRestart => "doctor.deep_forget_next_restart",
    DoctorDeepForgetNextBackups => "doctor.deep_forget_next_backups",
    DoctorDeepForgetNextOldRoot => "doctor.deep_forget_next_old_root",
    // `evorag doctor` の v0.5 の根の項目 (03 §10)。
    /// 取り込みの記録 (`import.report`、03 §3.1.1)。引数: `copied`・`directives`・`without_at`・`excluded`・`v04_ended`。
    DoctorImportReport => "doctor.import_report",
    /// 写した種類ごとの数。引数: `kind`・`count`。
    DoctorImportReportKind => "doctor.import_report_kind",
    /// 除いた理由ごとの数。引数: `reason` (理由の文言か名前)・`count`。
    DoctorImportReportExcluded => "doctor.import_report_excluded",
    /// 除いた理由 `turn_without_session`。
    DoctorImportExcludedTurnWithoutSession => "doctor.import_excluded_turn_without_session",
    /// 除いた理由 `redaction_mismatch`。
    DoctorImportExcludedRedactionMismatch => "doctor.import_excluded_redaction_mismatch",
    /// 除いた理由 `target_not_copied`。
    DoctorImportExcludedTargetNotCopied => "doctor.import_excluded_target_not_copied",
    /// 除いた理由 `deleted`。
    DoctorImportExcludedDeleted => "doctor.import_excluded_deleted",
    /// `import.report` が読めない (知らない版・壊れた値)。
    DoctorImportReportUnreadable => "doctor.import_report_unreadable",
    /// 古い根が残っている (`import.old_root` が `kept`)。引数: `path`。
    DoctorImportOldRootKept => "doctor.import_old_root_kept",
    /// 古い根を消した。引数: `at` (UTC の時刻)。
    DoctorImportOldRootDisposed => "doctor.import_old_root_disposed",
    /// 古い根の処分の状態が分からない。
    DoctorImportOldRootUnknown => "doctor.import_old_root_unknown",
    /// 台帳の数 (04 §5.2.1)。引数: `total`・`invalid`・`partial`・`failed`。
    DoctorLedgers => "doctor.ledgers",
    /// 選択ごとの台帳の数。引数: `variant`・`model`・`count`。
    DoctorLedgersSelection => "doctor.ledgers_selection",
    /// 縮退で作った台帳の数。引数: `variant`・`model`・`count`。
    DoctorLedgersSelectionFallback => "doctor.ledgers_selection_fallback",
    /// 使う台帳の選び方の段ごとの区切りの数。引数: `segments`・`current`・`previous`・`latest`・`mismatch`・`none`・`unledgered`。
    DoctorLedgersStages => "doctor.ledgers_stages",
    /// 残っている区切りの数。引数: `count`・`needs`・`redo`。
    DoctorLedgersRemaining => "doctor.ledgers_remaining",
    /// 新しい版の台帳があるので、区切りの呼び出しを止めている。引数: `count`。
    DoctorLedgersNewer => "doctor.ledgers_newer",
    /// 段と残りを、導出の記録の選択で数えた。
    DoctorLedgersBasisRecorded => "doctor.ledgers_basis_recorded",
    /// 段と残りを、役割の記録のモデルで数えた (導出の記録に選択が無い)。
    DoctorLedgersBasisRole => "doctor.ledgers_basis_role",
    /// 台帳と区切りを読めない。
    DoctorLedgersUnreadable => "doctor.ledgers_unreadable",
    /// どの単位にも当たらなかった取り込みの private (04 §7.5)。引数: `count`。
    DoctorImportedPrivates => "doctor.imported_privates",
    /// どの単位にも当たらなかった取り込みの private が無い。
    DoctorImportedPrivatesNone => "doctor.imported_privates_none",
    /// 導出の記録が無いので数えない。
    DoctorImportedPrivatesNotDerived => "doctor.imported_privates_not_derived",
    /// 忘れるの鍵が使えないので数えない。
    DoctorImportedPrivatesKeyUnavailable => "doctor.imported_privates_key_unavailable",
    /// 読めない指示があるので数えない。
    DoctorImportedPrivatesUnreadable => "doctor.imported_privates_unreadable",
    /// 欠けた組のジャーナルの行 (`journal.partial_groups`、03 §6)。引数: `count`。
    DoctorPartialGroups => "doctor.partial_groups",
    /// 変わった分だけ読む突き合わせの照合 (03 §10.1、v0.6)。
    DoctorDeepKeysStart => "doctor.deep_keys_start",
    /// 引数: `side`・`pending`・`compared`・`missing`・`extra`・`differ`。
    DoctorDeepKeysCompared => "doctor.deep_keys_compared",
    /// 引数: `side`。
    DoctorDeepKeysFull => "doctor.deep_keys_full",
    /// 引数: `side`。
    DoctorDeepKeysUnavailable => "doctor.deep_keys_unavailable",
    DoctorDeepKeysOk => "doctor.deep_keys_ok",
    DoctorDeepKeysMismatch => "doctor.deep_keys_mismatch",
    /// 側の名前 (区切りの鍵)。
    DoctorKeysSegments => "doctor.keys_segments",
    /// 側の名前 (単位の鍵)。
    DoctorKeysUnits => "doctor.keys_units",
    /// `index.changed` の行 (v0.6、03 §10)。引数: `segments`・`units`・`all`。
    DoctorIndexChanged => "doctor.index_changed",
    DoctorIndexChangedAllNone => "doctor.index_changed_all_none",
    /// 引数: `side`。
    DoctorIndexNextNothing => "doctor.index_next_nothing",
    /// 引数: `side`・`count`。
    DoctorIndexNextChanged => "doctor.index_next_changed",
    /// 引数: `side`。
    DoctorIndexNextAll => "doctor.index_next_all",
    /// 単位の索引の行 (v0.6、05 §2.5)。
    DoctorUnitIndexMissing => "doctor.unit_index_missing",
    DoctorUnitIndexUnreadable => "doctor.unit_index_unreadable",
    /// 引数: `name`・`units`・`vectors`・`model`。
    DoctorUnitIndex => "doctor.unit_index",
    DoctorUnitIndexNoModel => "doctor.unit_index_no_model",
    DoctorUnitIndexDeriveOk => "doctor.unit_index_derive_ok",
    DoctorUnitIndexDeriveDiffers => "doctor.unit_index_derive_differs",
    /// 導出の指紋が今の入力と合う (03 §3.1.1)。
    DoctorDeriveFingerprintOk => "doctor.derive_fingerprint_ok",
    /// 導出の指紋が今の入力と合わない。
    DoctorDeriveFingerprintDiffers => "doctor.derive_fingerprint_differs",
    /// 導出の指紋の記録が無い。
    DoctorDeriveFingerprintMissing => "doctor.derive_fingerprint_missing",
    /// 役割の記録のモデルが、導出に使ったモデルと違う。
    DoctorDeriveSelectionChanged => "doctor.derive_selection_changed",
    /// 台帳か指示を読めないので、指紋を確かめられない。
    DoctorDeriveUnreadable => "doctor.derive_unreadable",
    /// 最後の導出で数えた理由の見出し (04 §5.3 の「数えた理由」。名前と件数だけ)。引数: `units`。
    DoctorDeriveCounts => "doctor.derive_counts",
    /// 数えた理由の 1 つの組の行。引数: `group` (組の名前)・`items` (`ui.sep.comma` で並べた「名前 数」)。
    DoctorDeriveCountsGroup => "doctor.derive_counts_group",
    /// 組の名前: 関門で捨てた候補 (04 §5.2)。
    DoctorDeriveCountsGates => "doctor.derive_counts_gates",
    /// 組の名前: 関門を通ったが別に数えた候補。
    DoctorDeriveCountsNotes => "doctor.derive_counts_notes",
    /// 組の名前: 訂正 (04 §6)。
    DoctorDeriveCountsCorrections => "doctor.derive_counts_corrections",
    /// 組の名前: 畳み (04 §5.3)。
    DoctorDeriveCountsFold => "doctor.derive_counts_fold",
    /// 組に数えた理由が無い。
    DoctorDeriveCountsNone => "doctor.derive_counts_none",
    /// 読むときの型が合わずに捨てた台帳の要素の数。引数: `count`。
    DoctorDeriveCountsMismatched => "doctor.derive_counts_mismatched",
    CliHelpDoctorDeep => "cli.help.doctor_deep",
    /// `evorag setup` の memory の役割 (06 §3.2)。
    CliSetupMemoryDefault => "cli.setup.memory_default",
    /// 引数: `url`。
    CliSetupMemoryMissing => "cli.setup.memory_missing",
    CliSetupRedoMemory => "cli.setup.redo_memory",
    /// chat のモデルを切り替えると、台帳の選択も替わる (`llm.memory` を設定していないとき)。
    CliSetupRedoChatLedgers => "cli.setup.redo_chat_ledgers",
    /// memory に chat と別のモデルを置くと、chat のキャッシュを追い出しうる (06 §2.1)。
    CliSetupMemoryCache => "cli.setup.memory_cache",
    /// memory の接続先がループバック以外 (06 §9)。引数: `url`。
    CliSetupMemoryRemote => "cli.setup.memory_remote",
    /// 設定の移行に失敗した・見送った (古い版のまま続ける、07 §4.1)。引数: `detail` (ファイルの名前と理由)。
    CliConfigMigrateFailed => "cli.config_migrate_failed",
    /// `[llm.memory]` に `url` も `model` も無いのに `request_extra` を書いた (07 §4.2)。
    CliConfigMemoryExtraUnused => "cli.config_memory_extra_unused",
    /// 起動時に、OS の一時のフォルダに残ったデータ根の写しを消せなかった (03 §2.3)。引数: `count`。
    CliTempCopiesLeft => "cli.temp_copies_left",
    /// `doctor` の思考の行 (v0.6、06 §6.1 の「`doctor` の表示」): 思考しないモデル。
    DoctorProbeThinkingNone => "doctor.probe_thinking_none",
    /// 思考を切っている (設定の指定で)。
    DoctorProbeThinkingOffConfig => "doctor.probe_thinking_off_config",
    /// 思考を切っている (点検が自動で足した指定で)。
    DoctorProbeThinkingOffAuto => "doctor.probe_thinking_off_auto",
    /// 思考を切れない (思考だけのモデル)。引数: `budget` (思考の予算)・`b2` (点検の B2 の思考の断片の数)。
    DoctorProbeThinkingOnly => "doctor.probe_thinking_only",
    /// 思考が出たが、設定に `chat_template_kwargs` があるので、切る指定を試していない。
    DoctorProbeThinkingKept => "doctor.probe_thinking_kept",
    /// 思考だけのモデルへの案内 (思考の量を下げる指定・`--reasoning-budget N`・思考しないモデルを置くと速い)。
    DoctorProbeThinkingGuide => "doctor.probe_thinking_guide",
    /// 点検の B2 の思考が、思考の予算の 3/4 を超えた (予算を増やす)。
    DoctorProbeThinkingBudgetLow => "doctor.probe_thinking_budget_low",
    /// 思考の予算が 0 なので、思考だけのモデルでは区切りの呼び出しを止めている。
    DoctorProbeThinkingBudgetZero => "doctor.probe_thinking_budget_zero",
    /// サーバが思考を本文に混ぜて返す (`thinking_inline`。`--reasoning-format deepseek` で起動し直す、06 §3.3)。
    DoctorProbeThinkingInline => "doctor.probe_thinking_inline",
    /// 呼ぶのをやめた区切り (v0.6、07 §5): 理由ごとの `failed` の区切りの数。引数: `items`。
    DoctorLedgersFailed => "doctor.ledgers_failed",
    /// 思考で上限を使い切った区切りがあるときの案内 (06 §6.1)。
    DoctorLedgersFailedThinking => "doctor.ledgers_failed_thinking",
    /// 呼ぶのをやめた理由: 予算に入らず 1 文も送れなかった (`unsendable`)。
    FailedReasonUnsendable => "failed_reason.unsendable",
    /// 呼ぶのをやめた理由: 要求を断られた (4xx、`request_rejected`)。
    FailedReasonRequestRejected => "failed_reason.request_rejected",
    /// 呼ぶのをやめた理由: 思考で生成の上限を使い切った (`thinking_exhausted`)。
    FailedReasonThinkingExhausted => "failed_reason.thinking_exhausted",
    /// 呼ぶのをやめた理由: 締切切れ・サーバの失敗が続いた (`server_error`)。
    FailedReasonServerError => "failed_reason.server_error",
    /// 呼ぶのをやめた理由: 出力の型が合わない (ほかの符号)。
    FailedReasonInvalid => "failed_reason.invalid",
    /// `evorag sleep` のまとめ (v0.6、07 §5): この実行で `failed` になった区切りの数。引数: `items`。
    CliSleepFailedSegments => "cli.sleep.failed_segments",
    /// `doctor` の B2 の文脈の長さの行 (v0.6、06 §2.1 の「`doctor` の専用の行」): スロットの文脈の長さが区切りの
    /// 呼び出しに足りない。引数: `role`・`needed` (要る長さ)・`n_ctx` (今のスロットの長さ)・`c` (`n_ctx` × スロットの
    /// 数)・`np` (スロットの数)・`c_needed` (要る長さ × スロットの数)。
    DoctorB2Context => "doctor.b2_context",
    /// `doctor` の機能のスイッチの行 (v0.6、07 §5 の「機能のスイッチ」): どの機能も切っていない。
    DoctorSwitchesOn => "doctor.switches_on",
    /// 機能を切っていて、その機能の記録が残っている。引数: `feature` (機能の名前)・`key` (設定のキー)・`items` (記録の
    /// 種類と数の並び)。
    DoctorSwitchOff => "doctor.switch_off",
    /// 機能を切っていて、その機能の記録は残っていない。引数: `feature`・`key`。
    DoctorSwitchOffNone => "doctor.switch_off_none",
    /// 機能の名前: 学習の輪 (全体、`learning.enabled`)。
    DoctorFeatureLearning => "doctor.feature_learning",
    /// 機能の名前: 段 1 (`learning.recall`)。
    DoctorFeatureRecall => "doctor.feature_recall",
    /// 機能の名前: 段 2 (`learning.variant`)。
    DoctorFeatureVariant => "doctor.feature_variant",
    /// 機能の名前: 段 3 の辞書と entity の別名 (`learning.dictionary`)。
    DoctorFeatureDictionary => "doctor.feature_dictionary",
    /// 機能の名前: 問いの分析の語 (`learning.query_words`)。
    DoctorFeatureQueryWords => "doctor.feature_query_words",
    /// 機能の名前: 別名の鍵 (`learning.alias_keys`)。
    DoctorFeatureAliasKeys => "doctor.feature_alias_keys",
    /// 機能の名前: 優先度の明示の対 (`learning.pair_priority`)。
    DoctorFeaturePairPriority => "doctor.feature_pair_priority",
    /// 機能の名前: 記憶の整理 (`memory.organize`)。
    DoctorFeatureOrganize => "doctor.feature_organize",
    /// 機能の名前: 話題の見出し (`memory.topic_titles`)。
    DoctorFeatureTopicTitles => "doctor.feature_topic_titles",
    /// 機能の名前: 優先度 (`memory.priority`)。
    DoctorFeaturePriority => "doctor.feature_priority",
    /// 残っている記録: 学習の事例。引数: `count`。
    DoctorRecordCases => "doctor.record_cases",
    /// 残っている記録: 学習の候補と結果。引数: `count`。
    DoctorRecordLearned => "doctor.record_learned",
    /// 残っている記録: 採用の記録。引数: `count`。
    DoctorRecordAdoptions => "doctor.record_adoptions",
    /// 残っている記録: 別名の鍵。引数: `count`。
    DoctorRecordAliases => "doctor.record_aliases",
    /// 残っている記録: 話題の群。引数: `count`。
    DoctorRecordTopics => "doctor.record_topics",
    /// 残っている記録: 見出しの台帳。引数: `count`。
    DoctorRecordTitles => "doctor.record_titles",
    /// 残っている記録: 固定の指示。引数: `count`。
    DoctorRecordPins => "doctor.record_pins",
    /// `doctor` の学習の行 (v0.6、07 §5 の「学習」): 確認待ちの候補の数。引数: `pending`。
    DoctorLearning => "doctor.learning",
    /// 学習の行: 見張りの間の採用。引数: `stage`・`fires`・`need`・`until`。
    DoctorLearningWatching => "doctor.learning_watching",
    /// 学習の行: 最後の自動の巻き戻し。引数: `stage`・`at`・`reason`。
    DoctorLearningRolledBack => "doctor.learning_rolled_back",
    /// 学習の行: 採用の記録に読めないものがあり、数えられない。
    DoctorLearningUnreadable => "doctor.learning_unreadable",
    /// 学習の行: `learning.require_approval = false` を書いた (v0.6 は承認制だけで動く、07 §4.2)。
    DoctorLearningApprovalIgnored => "doctor.learning_approval_ignored",
    /// 開発側の表で、モデルが `meta` で行に当たった (13 §10.3、AC-FR-611-1)。引数: `table`・`role`・`model`
    /// (ファイル名)・`row` (行の model_key の先頭)。
    DoctorTableMeta => "doctor.table_meta",
    /// `doctor --deep` の退避の行 (v0.6、07 §5 の #363): 共有の置き場所に残った v0.4 の退避の、忘れた値に当たる事実の
    /// 数。引数: `left`・`unknown`。
    DoctorDeepForgetBackupFacts => "doctor.deep_forget_backup_facts",
    /// 当てずに数えた指示 (v0.6、03 §10・04 §7.5)。引数: `items` (理由と数の並び)。
    DoctorDirectivesSkipped => "doctor.directives_skipped",
    /// 当てずに数えた指示が無い。
    DoctorDirectivesSkippedNone => "doctor.directives_skipped_none",
    /// 読めない指示があるので、当てずに数えた指示を数えられない。
    DoctorDirectivesSkippedUnreadable => "doctor.directives_skipped_unreadable",
    /// 知らない `op` の指示があるときの添え書き (後の版が書いた指示を当てていない)。
    DoctorDirectivesSkippedNewer => "doctor.directives_skipped_newer",
    /// 当てずに数えた理由: 知らない `op`。
    DirectiveSkipUnknownOp => "directive_skip.unknown_op",
    /// 当てずに数えた理由: 相手の無い解く指示 (相手が無い・種類が違う)。
    DirectiveSkipUnmatchedCancel => "directive_skip.unmatched_cancel",
    /// 当てずに数えた理由: 解く相手より ID の小さい解く指示。
    DirectiveSkipEarlyCancel => "directive_skip.early_cancel",
    /// 当てずに数えた理由: entity か属性を欠く `end`・採る・戻す。
    DirectiveSkipIncomplete => "directive_skip.incomplete",
    /// 当てずに数えた理由 (読めた要素だけで当てた): 読めない `vks` の要素。
    DirectiveSkipUnreadableKeys => "directive_skip.unreadable_keys",
    /// 当てずに数えた理由 (v0.5 の版の鍵とは当たらない): `norm` が 1 でない。
    DirectiveSkipOtherNorm => "directive_skip.other_norm",
    /// `update rollback` のデータの案内 (v0.6、12 §7.2 の #352): 修復の要る DB を写して修復しても読めず、取り込みで
    /// 作った根か (古い根の場所) を見分けられなかった。
    CliUpdateDataUnidentified => "cli.update.data_unidentified",
    /// DB のファイルが無く、ジャーナルに行があり、この根の退避がある (v0.6、03 §8 の「DB のファイルが無いとき」)。TUI は
    /// 続けて戻すかを尋ねる。引数: `path` (最新の退避)。
    CliLostDatabase => "cli.lost_database",
    /// DB のファイルを失った根で、退避から戻さずに、ジャーナルだけから作り直す。
    CliLostDatabaseJournal => "cli.lost_database_journal",
    /// DB のファイルを失った根で、尋ねられない書くコマンドが、退避から戻せることを示して 2 で終わる。引数: `path`。
    CliLostDatabaseRefuse => "cli.lost_database_refuse",
    /// 読むだけのコマンド (`doctor`・`export`・`backups list`) で、DB を読む redb が panic した (v0.6、03 §8 の「読む途中の
    /// redb の panic」)。DB には触れず、次の起動で `broken/` へ移して戻すかを尋ねることを示す。
    CliDbCrashed => "cli.db_crashed",
    // 学習 (13、07 §3 の `/learned`、v0.6 の M6.8)。
    LearnedOff => "error.learned.off",
    /// 引数: `switch`。
    LearnedStageOff => "error.learned.stage_off",
    /// 引数: `until`。
    LearnedWatching => "error.learned.watching",
    LearnedStale => "error.learned.stale",
    LearnedNotFound => "error.learned.not_found",
    LearnedNothing => "error.learned.nothing",
    LearnedNotSaved => "error.learned.not_saved",
    /// 引数: `have`, `need`。
    LearnedNoSlice => "error.learned.no_slice",
    /// 採る前後で指示の当たる単位が縮む (13 §6.5)。
    LearnedShrinks => "error.learned.shrinks",
    /// まとめられない 2 つの行 (13 §6.4)。
    LearnedMergeUnsupported => "error.learned.merge_unsupported",
    /// 同じまとめるがもうある。
    LearnedMergeExists => "error.learned.merge_exists",
    UiLearnedTitle => "ui.learned.title",
    UiLearnedOff => "ui.learned.off",
    UiLearnedPending => "ui.learned.pending",
    UiLearnedAdopted => "ui.learned.adopted",
    UiLearnedRolledBack => "ui.learned.rolled_back",
    UiLearnedNone => "ui.learned.none",
    UiLearnedStageRecall => "ui.learned.stage_recall",
    UiLearnedStageVariant => "ui.learned.stage_variant",
    UiLearnedStageDictionary => "ui.learned.stage_dictionary",
    UiLearnedStageEntityAlias => "ui.learned.stage_entity_alias",
    UiLearnedStageQueryWords => "ui.learned.stage_query_words",
    /// 引数: `name`。
    UiLearnedStageOther => "ui.learned.stage_other",
    UiLearnedNameThreshold => "ui.learned.name_threshold",
    UiLearnedNameFloor => "ui.learned.name_floor",
    /// 引数: `name`, `before`, `after`。
    UiLearnedChange => "ui.learned.change",
    /// 引数: `cases`, `improved`, `worsened`, `p`, `false_rate`。
    UiLearnedEvidence => "ui.learned.evidence",
    /// 引数: `n`, `stage`, `at`。
    UiLearnedRow => "ui.learned.row",
    /// 引数: `fires`, `need`, `until`。
    UiLearnedWatching => "ui.learned.watching",
    UiLearnedWatched => "ui.learned.watched",
    UiLearnedNotInUse => "ui.learned.not_in_use",
    /// 引数: `list`。
    UiLearnedDownstream => "ui.learned.downstream",
    UiLearnedManual => "ui.learned.manual",
    /// 引数: `reason`。
    UiLearnedAuto => "ui.learned.auto",
    UiLearnedReasonIrrelevant => "ui.learned.reason_irrelevant",
    UiLearnedReasonBadRetry => "ui.learned.reason_bad_retry",
    UiLearnedReasonTokens => "ui.learned.reason_tokens",
    UiLearnedReasonTtft => "ui.learned.reason_ttft",
    UiLearnedReasonRecheck => "ui.learned.reason_recheck",
    /// 引数: `code`。
    UiLearnedReasonOther => "ui.learned.reason_other",
    UiLearnedStops => "ui.learned.stops",
    UiLearnedStopOff => "ui.learned.stop_off",
    /// 引数: `stage`。
    UiLearnedStopStageOff => "ui.learned.stop_stage_off",
    UiLearnedStopNoCalibration => "ui.learned.stop_no_calibration",
    /// 引数: `have`, `need`。
    UiLearnedStopSlice => "ui.learned.stop_slice",
    /// 引数: `negative`, `need_negative`, `positive`, `need_positive`。
    UiLearnedStopMaterial => "ui.learned.stop_material",
    UiLearnedStopDaily => "ui.learned.stop_daily",
    /// 引数: `until`。
    UiLearnedStopWatching => "ui.learned.stop_watching",
    UiLearnedStopPending => "ui.learned.stop_pending",
    UiLearnedStopVariantInTable => "ui.learned.stop_variant_in_table",
    UiLearnedStopVariantOnlyOne => "ui.learned.stop_variant_only_one",
    UiLearnedStopVariantNoCases => "ui.learned.stop_variant_no_cases",
    UiLearnedMerges => "ui.learned.merges",
    UiLearnedNameAspect => "ui.learned.name_aspect",
    UiLearnedScopeRecall => "ui.learned.scope_recall",
    UiLearnedScopeMemory => "ui.learned.scope_memory",
    UiLearnedNameEntity => "ui.learned.name_entity",
    UiLearnedGone => "ui.learned.gone",
    UiLearnedUnused => "ui.learned.unused",
    UiLearnedMerged => "ui.learned.merged",
    UiLearnedUnmerged => "ui.learned.unmerged",
    UiLearnedReasonGovernance => "ui.learned.reason_governance",
    /// 引数: `first`, `second`。
    UiLearnedCanonicalHint => "ui.learned.canonical_hint",
    UiLearnedHint => "ui.learned.hint",
    UiLearnedApproveTitle => "ui.learned.approve_title",
    /// 引数: `stage`, `changes`, `scope`, `fires`, `days`。
    UiLearnedApproveConfirm => "ui.learned.approve_confirm",
    UiLearnedRollbackTitle => "ui.learned.rollback_title",
    /// 引数: `stage`, `at`, `also`。
    UiLearnedRollbackConfirm => "ui.learned.rollback_confirm",
    /// 引数: `list`。
    UiLearnedRollbackAlso => "ui.learned.rollback_also",
    UiLearnedApproved => "ui.learned.approved",
    UiLearnedRejected => "ui.learned.rejected",
    UiLearnedRolled => "ui.learned.rolled",
    /// 引数: `stage`。
    UiLearnedCandidate => "ui.learned.candidate",
    /// 引数: `stage`, `reason`。
    UiLearnedAutoRollback => "ui.learned.auto_rollback",
    /// 引数: `count`。
    UiLearnedStatus => "ui.learned.status",
    UiLearnedPrecepts => "ui.learned.precepts",
    UiLearnedNoList => "ui.learned.no_list",
    CliConfigApprovalIgnored => "cli.config_approval_ignored",
    CliSleepStepLearning => "cli.sleep.step.learning",
}

/// 漢字・仮名・全角の文字を含むか。`ja` 以外の文言カタログの検査 (`cargo xtask i18n`) と、英語の UI の試験で
/// 使う (英語の画面に出てはいけない文字、AC-FR-908-1)。
pub fn has_cjk(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(c,
            '\u{3000}'..='\u{30ff}'     // 全角の記号・ひらがな・カタカナ
            | '\u{31f0}'..='\u{31ff}'   // カタカナの小書き
            | '\u{3200}'..='\u{33ff}'   // 囲み文字・CJK の互換の記号
            | '\u{3400}'..='\u{4dbf}'   // 漢字 (拡張 A)
            | '\u{4e00}'..='\u{9fff}'   // 漢字
            | '\u{f900}'..='\u{faff}'   // 互換漢字
            | '\u{fe30}'..='\u{fe4f}'   // CJK の互換の形
            | '\u{ff00}'..='\u{ffef}'   // 全角の英数・半角カナ
            | '\u{20000}'..='\u{2fa1f}' // 漢字 (拡張 B 以降と互換の補助)
        )
    })
}

/// 文言キーと引数 (02 §3 の決めごと 1)。画面がカタログで訳す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub key: MessageKey,
    pub args: Vec<(String, String)>,
}

impl Message {
    pub fn new(key: MessageKey) -> Self {
        Self {
            key,
            args: Vec::new(),
        }
    }

    pub fn arg(mut self, name: &str, value: impl Into<String>) -> Self {
        self.args.push((name.to_owned(), value.into()));
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cjk_covers_kana_kanji_and_full_width_forms() {
        for text in ["あ", "ア", "ㇰ", "㈱", "㎡", "漢", "︰", "Ａ", "、", "𠀋"] {
            assert!(has_cjk(text), "{text}");
        }
        for text in ["", "ASCII", "café · → … ▶ ↑↓"] {
            assert!(!has_cjk(text), "{text}");
        }
    }
}
