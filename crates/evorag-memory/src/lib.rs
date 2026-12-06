//! メモリの書き込み・統合・読み出し、事実の入口、訂正の検証。
//!
//! 仕様: 04, 03 §3.3。v0.1 は会話の層 (セッション・ターン・信号) だけを持つ。
//!
//! 書き込みは、書き手 (`evorag_store::Writer`) に送る操作の列 (`WriteOp`) として組み立てる。
//! 記録とその関係・副索引は、1 つの依頼 (= 1 つのトランザクション) にまとめる (03 §3.4)。

mod alias;
pub mod apply;
pub mod b2;
pub mod b3;
mod chars;
pub mod corrections;
pub mod derive;
mod derived;
pub use derived::RecordError;
mod directive;
mod forget;
pub mod govern;
mod import_v04;
mod index_note;
mod kinds;
mod learning;
mod learnmap;
mod ledger;
mod ledger_select;
mod lexical;
mod mask;
mod prefilter;
pub mod priority;
pub mod profile;
mod read;
mod redo;
mod rules;
mod segment;
pub mod segment_keys;
mod segment_plan;
mod segment_restore;
mod sentences;
pub mod title_call;
mod topic;
mod unit;
pub mod unit_index;
pub mod unit_keys;
mod value_key;
mod write;

pub use alias::{
    ALIAS_TRIGGER_ATTACH, ALIAS_TRIGGER_REPHRASE, ALIAS_V, ALIAS_VERSION, AliasBody, AliasRules,
    KIND_ALIAS, LOOKUP_ALIAS_SRC, LOOKUP_ALIAS_TERM, LOOKUP_ALIAS_TO, alias_delete_by_id,
    alias_delete_ops, alias_deletes_for_turns, alias_id, alias_ops, alias_purge_ops,
};
pub use apply::{
    DirectiveSet, Probe, ProbeAspect, ResolvedEntity, ScrubContext, ScrubError, Scrubbed,
    SubstringKeys, TurnTexts, UnitProbe, ValueKeys, scan_raw_ledger, scrub_ledger,
};
pub use directive::{
    DirectiveBody, DirectiveOp, DirectiveOrigin, DirectiveRedaction, KIND_DIRECTIVE,
    LOOKUP_DIRECTIVE_ENT, LOOKUP_DIRECTIVE_TURN, LOOKUP_DIRECTIVE_VK, PrivateScope,
    REL_DIRECTIVE_CANCELS, TurnSpan, is_forget_record,
};
pub use forget::{
    ForgetEnv, Replay, TurnForgets, UnitForgetOps, UnitForgetWrite, directive_as_fact_directive,
    for_each_forget_body, forget_backups_for_all, forget_backups_job, journal_cuts, latest_forget,
    quarantined_ledger_deletes, replay_forgets, unit_forget_ops,
};
pub use import_v04::{
    COPY_KINDS, CorrectionBody, Disposition, EndedValue, Exclusion, FactBody, FactDirectiveBody,
    HiddenBody, KIND_CORRECTION, KIND_FACT, KIND_FACT_DIRECTIVE, KIND_NOTE, NoteBody, OP_FORGET,
    OP_UNBLOCK, ORIGIN_DELETE, ORIGIN_USER, Origin, REL_CANCELS, REL_CORRECTION_OF, REL_FACT_SRC,
    REL_NOTE_OF, RedactionBody, Selector, SourceBody, V04_ENDED_V, V04_ONLY_KINDS, V04Ended,
    copy_ops, imported_directive, kinds_v04, note_matches, read_fact_directives, read_facts,
    read_kind, v04_ended,
};
pub use kinds::{
    AutoLabels, CENTER_HEAD, CENTER_LEX, CENTER_UNIT, ChunkBody, DEGRADED_EMBED_DEADLINE,
    DEGRADED_ENUM_SLOW, DEGRADED_NO_EMBED, DEGRADED_NO_ENUM_THRESHOLD, DEGRADED_NO_INDEX,
    DEGRADED_NO_RERANK, DEGRADED_NO_THRESHOLD, DEGRADED_NO_UNIT_INDEX, DEGRADED_RERANK_DEADLINE,
    DEGRADED_RERANK_ERROR, DEGRADED_RERANK_SLOW, DateRange, EmbeddingBody, EnumerateFrom,
    EnumerateObs, FEEDBACK_ATTACH, FEEDBACK_IRRELEVANT, GenerationRecord, JOB_FORGET_BACKUPS,
    JOB_PURGE_BACKUPS, JOB_PURGE_INDEXES, JOB_REDO_LEDGERS, JobBody, KIND_CHUNK, KIND_EMBEDDING,
    KIND_JOB, KIND_MODEL_BINDING, KIND_MODEL_PROBE, KIND_RECALL_FEEDBACK, KIND_SESSION,
    KIND_SETTING, KIND_SIGNAL, KIND_THRESHOLD, KIND_TURN, METHOD_BUNDLED, METHOD_BUNDLED_TABLE,
    ModelBindingBody, ModelOrigin, ModelProbeBody, PARAM_ADOPTED, PARAM_BUNDLED, PARAM_CALIBRATED,
    PARAM_DEFAULT, PREFETCH_NONE, Packed, ParamUse, PrefetchObs, QUERY_ENTITY_NAMED,
    QUERY_ENTITY_SELF, QueryObs, RECALL_BEFORE_UTTERANCE, RECALL_SEPARATE_MESSAGE, REL_CHUNK_OF,
    REL_EMBEDDING_OF, REL_FEEDBACK_ANSWER, REL_FEEDBACK_TARGET, REL_IN_SESSION, REL_REPLY_TO,
    REL_TARGET, ROLE_CHAT, ROLE_EMBED, ROLE_MEMORY, ROLE_RERANK, RecallCandidate, RecallDecision,
    RecallFeedbackBody, RecallParams, RecallRecord, Reranked, SETTING_ANSWER_FORMAT,
    SETTING_ANSWER_LANGUAGE, SETTING_ANSWER_LENGTH, SETTING_IGNORED_CONFIG, SessionBody,
    SessionState, SettingBody, SignalBody, SignalKind, SrcRev, TARGET_CONVERSATION, TARGET_UNIT,
    TURN_REV_FIELD, ThresholdBody, TimingObs, TurnBody, TurnObs, TurnRole, TurnState, UNIT_CHUNK,
    UNIT_KEY, UNIT_SEGMENT_KEY, UNIT_UNIT_INDEX, UNIT_UNIT_KEY, UnitHit, WindowRef,
    carried_on_restore, kinds, kinds_v05, kinds_v06, round_long_inputs, turn_rev, turn_rev_checked,
    v05_root, v06_root,
};
pub use learning::{
    ACTION_ADOPT, ACTION_EVALUATE, ACTION_MERGE, ACTION_RECHECK, ACTION_REJECT, ACTION_ROLLBACK,
    ACTION_UNMERGE, AdoptionBody, AdoptionReason, CASE_V, CandidateKey, CaseBody, CaseCandidate,
    CaseInput, CaseLabel, CaseTarget, EvalSummary, KIND_ADOPTION, KIND_CASE, KIND_LEARNED,
    LEARNED_CANDIDATE, LEARNED_REJECTED, LEARNED_V, LOOKUP_LEARNING_SCOPE, LOOKUP_LEARNING_SRC,
    LOOKUP_LEARNING_STAGE, LearnedBody, LearnedPayload, LearnedSupport, LearningPurge, NamedNumber,
    ORIGIN_LEARNING_AUTO, ORIGIN_LEARNING_USER, PurgeForget, REL_ADOPTION_CANCELS, TurnRange,
    UnitKeyRef, UnitKeys, case_delete_ops, case_id, case_ops, learned_delete_ops, learned_id,
    learned_ops, learning_forget_deletes, named_numbers,
};
pub use learnmap::{AspectMap, LearnedMaps, NameMap};
pub use ledger::{
    ByteRange, CALL_SEGMENT, CALL_TOPIC_TITLE, CorrInput, KIND_PROPOSAL, LEDGER_SCHEMA,
    LOOKUP_LEDGER_SEGMENT, LOOKUP_LEDGER_SELECTION, LOOKUP_LEDGER_TOPIC, LedgerBody,
    LedgerCorrection, LedgerCorrectionOut, LedgerError, LedgerHead, LedgerInputs, LedgerLayer,
    LedgerMood, LedgerOutput, LedgerOutputError, LedgerRead, LedgerReasoning, LedgerRef,
    LedgerShape, LedgerStatus, LedgerTense, LedgerTokens, LedgerUnit, LedgerUnitOut, LedgerVerdict,
    REL_LEDGER_SEGMENT, REL_LEDGER_TURN, Section, SegmentUpdate, SentenceSpan, TITLE_RENDER_V1,
    Through, TitleInputs, TitleLine, TitleOutput, TopicTitleBody, UnknownFields, is_newer_ledger,
    ledger_shape, read_ledger, selection_key,
};
pub use ledger_select::{
    CallDecision, CallReason, Current, Invalid, KeepReason, Rule, RuleVersions, SelectEnv,
    Selected, Selection, Stage, StoredLedger, Validity, ledger_valid, needs_call, select_ledger,
};
pub use lexical::{Signals, evidence_language, signals};
pub use mask::{
    Masker, PrivateUnit, REDACTION_MARKERS, TurnText, apply_ranges, hidden_marker, redaction_marker,
};
pub use prefilter::{MODE_CHAT, Prefiltered, Screened, SkipReason, prefilter};
pub use read::{
    Binding, Bindings, MemoryError, Session, SessionTurns, Setting, Settings, Turn, chunks_of,
    embedding_bodies, embedding_vector, embeddings_of, embeddings_of_chunk, embeddings_of_model,
    feedback_for_answer, list_sessions, load_bindings, load_probe, load_session, load_settings,
    load_threshold, pending_user_turns, session_turns, session_turns_counted,
    turns_without_session,
};
pub use redo::{RedoJob, RedoPlan, RedoSegment, plan_calls, redo_ids, redo_jobs, redo_remove_ops};
pub use rules::{
    Attribute, Attributes, Cardinality, CommonRules, CorrectionRules, EntityAliasRules,
    LanguageRules, MAX_VALUE_CHARS, Prefilter, Quote, RULE_LANGUAGES, ReadingRules, SafetyRules,
    all_language_rules, attributes, common_rules, language_rules,
};
pub use segment::{
    KIND_SEGMENT, LOOKUP_SEGMENT_FIRST, LOOKUP_SEGMENT_SESSION, REL_SEGMENT_SESSION,
    REL_SEGMENT_TURN, SegmentBody, SegmentError, segment_id,
};
pub use segment_plan::{
    PlanError, PlannedPair, PlannedSegment, SEGMENT_CLOSE_AFTER_MS, SEGMENT_MAX_CHARS,
    SEGMENT_MAX_PAIRS, SegmentChange, SegmentPlan, TAIL_CALL_PAIRS, plan_segments, tail_call_due,
};
pub use segment_restore::{RestoreError, restore_segment};
pub use sentences::{SPLITTER_V1, split_v1};
pub use topic::{
    KIND_TOPIC, LOOKUP_TOPIC_SEG, LOOKUP_TOPIC_UNIT, TOPIC_CORE_MAX, TOPIC_MAX_POINTS,
    TOPIC_NEIGHBORS, TOPIC_THRESHOLD_DEFAULT, TOPIC_V, TOPIC_VERSION, TopicBody, TopicPoint,
    TopicUnitInfo, build_topics, order_date, point_vector, rounded_cos, title_ledger_deletes_for,
    topic_delete_ops, topic_deletes_for, topic_deletes_for_titles, topic_id, topic_ops,
    topic_purge_ops,
};
pub use unit::{
    Anchor, AnchorKind, KIND_UNIT, LOOKUP_UNIT_DATE, LOOKUP_UNIT_EA, LOOKUP_UNIT_SRC,
    LOOKUP_UNIT_VK, REL_UNIT_ANCHOR, UNIT_V, UnitBody, UnitLayer, UnitState, UnitTense, UnitWhen,
    WhenBasis, entity_aspect_key, unit_delete_ops, unit_ops, units_request,
};
pub use value_key::{
    BlockMark, ForgetKey, NORM_V1, ValueKey, alias_term_key, aspect_key, block_mark, loose_key,
    name_key, normalize_loose, normalize_v1, value_key,
};
pub use write::{
    AssistantTurn, CleanupJob, Writes, delete_segment_or_ledger, delete_session,
    delete_session_keyed, deleted_ids, expect_record, expect_turn, index_job,
    ledger_embedding_deletes, pending_cleanup_jobs, pending_purge_jobs, purge_job,
    session_vanished_keys,
};
