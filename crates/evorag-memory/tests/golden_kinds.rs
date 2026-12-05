//! 会話の層の種類の golden fixture (03 §4.2 の規則 4、NFR-304)。
//!
//! 見本は `tests/fixtures/<kind>/v1-key.bin` と `v1.value`。v0.1〜v0.4 は今の形式の見本だけを持つ
//! (03 §4.1)。作り直すときは `EVORAG_BLESS=1 cargo nextest run -p evorag-memory` を流す。
//!
//! verifies: AC-NFR-304-1

use std::path::PathBuf;

use evorag_memory::*;
use evorag_store::Envelope;
use evorag_store::key::KeyBuf;
use evorag_types::{Id, Timestamp};
use serde::Serialize;
use serde::de::DeserializeOwned;

fn fixtures(kind: &str) -> PathBuf {
    let dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    dir.join("../../tests/fixtures").join(kind)
}

fn id(s: &str) -> Id {
    s.parse().unwrap()
}

/// 見本と同じに書け、見本から同じ本体が読めること。
fn check<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(
    kind: &str,
    rid: Id,
    body: T,
) {
    let mut e = Envelope::new(
        rid,
        kind,
        1,
        Timestamp::from_millis(1_762_650_000_000),
        "0.0.3",
    );
    e.set_body(&body).unwrap();
    let mut k = KeyBuf::new();
    k.str(kind).id(rid);
    let key = k.into_bytes();
    let value = e.encode(&key);
    let dir = fixtures(kind);
    if std::env::var_os("EVORAG_BLESS").is_some_and(|v| v == "1") {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("v1-key.bin"), &key).unwrap();
        std::fs::write(dir.join("v1.value"), &value).unwrap();
        return;
    }
    let stored_key =
        std::fs::read(dir.join("v1-key.bin")).expect("fixture; run with EVORAG_BLESS=1");
    let stored = std::fs::read(dir.join("v1.value")).expect("fixture; run with EVORAG_BLESS=1");
    assert_eq!(stored_key, key, "{kind}: key encoding changed");
    assert_eq!(stored, value, "{kind}: stored form changed (03 §4)");
    let back = Envelope::decode(&stored_key, &stored).unwrap();
    assert_eq!(back.body_as::<T>().unwrap(), body);
}

#[test]
fn session_v1() {
    check(
        KIND_SESSION,
        id("019a6a2b-0000-7000-8000-000000000001"),
        SessionBody {
            title: "見本のセッション".into(),
            mode: "chat".into(),
            state: SessionState::Active,
            memory: Some(false),
        },
    );
}

#[test]
fn turn_v1() {
    check(
        KIND_TURN,
        id("019a6a2b-0000-7000-8000-000000000002"),
        TurnBody {
            session: id("019a6a2b-0000-7000-8000-000000000001"),
            role: TurnRole::Assistant,
            state: TurnState::Interrupted,
            text: "途中までの応答".into(),
            model_key: Some("0123456789abcdef0123456789abcdef".into()),
            generation: Some(GenerationRecord {
                temperature: 0.7,
                top_p: 0.95,
                max_tokens: Some(512),
                seed: None,
            }),
            attached: vec![id("019a6a2b-0000-7000-8000-000000000009")],
            reply_to: Some(id("019a6a2b-0000-7000-8000-000000000003")),
            error: Some("interrupted".into()),
            recall: Some(RecallRecord {
                decision: RecallDecision::Fire,
                sources: vec![1],
            }),
            obs: Some(TurnObs {
                source_base: Some(3),
                history_from: Some(id("019a6a2b-0000-7000-8000-000000000003")),
                recall_position: Some(RECALL_BEFORE_UTTERANCE.into()),
                answer: [("language".to_owned(), "auto".to_owned())].into(),
                reranked: vec![Reranked {
                    id: id("019a6a2b-0000-7000-8000-00000000000a"),
                    score: -2.5,
                }],
                reranker: Some(format!("{:032x}", 0x0fed_cba9_8765_4321_u128)),
                threshold_version: Some(1),
                band: vec![id("019a6a2b-0000-7000-8000-00000000000b")],
                user_attached: vec![id("019a6a2b-0000-7000-8000-00000000000c")],
                degraded: vec![DEGRADED_NO_EMBED.into()],
                // 見本 (tests/fixtures/) は v0.2 の形のまま。事実の表の版は任意の項目なので、無くても読める。
                fact_table: None,
                // v0.4 の観測値 (候補・窓・先読みなど) も任意の項目で、無くても読める。
                ..TurnObs::default()
            }),
        },
    );
}

#[test]
fn signal_v1() {
    check(
        KIND_SIGNAL,
        id("019a6a2b-0000-7000-8000-000000000004"),
        SignalBody {
            kind: SignalKind::Retry,
            target: id("019a6a2b-0000-7000-8000-000000000002"),
            reason: None,
        },
    );
}

#[test]
fn setting_v1() {
    check(
        KIND_SETTING,
        id("019a6a2b-0000-7000-8000-000000000006"),
        SettingBody {
            name: SETTING_ANSWER_LENGTH.into(),
            value: "short".into(),
        },
    );
}

#[test]
fn model_binding_v1() {
    let origin = |key: &str, file: &str| ModelOrigin {
        model_key: key.into(),
        file_name: file.into(),
        model_name: "qwen".into(),
        n_params: Some(8_953_803_264),
        size: Some(5_669_554_176),
        n_vocab: Some(248_320),
        build_info: "b1-138789d".into(),
    };
    check(
        KIND_MODEL_BINDING,
        id("019a6a2b-0000-7000-8000-000000000007"),
        ModelBindingBody {
            role: ROLE_CHAT.into(),
            current: origin("0123456789abcdef0123456789abcdef", "qwen-b.gguf"),
            history: vec![origin("fedcba9876543210fedcba9876543210", "qwen-a.gguf")],
        },
    );
}

#[test]
fn model_probe_v1() {
    check(
        KIND_MODEL_PROBE,
        id("019a6a2b-0000-7000-8000-000000000008"),
        ModelProbeBody {
            role: ROLE_CHAT.into(),
            // 16 進の 32 文字 (秘密情報の検査に、鍵と見なされないように式で作る)。
            model_key: format!("{:032x}", 0x0123_4567_89ab_cdef_u128),
            build_info: "b1-138789d".into(),
            prompt_tps: Some(812.5),
            gen_tps: Some(41.2),
            thinking_off: Some(true),
            structured_ok: Some(false),
            // v0.4 の任意の項目。見本 (v0.2 の形) には無い。
            aux_thinking_off: None,
            dims: None,
            embed_ms: None,
            rerank6_ms: None,
            error: Some("speed: timed out".into()),
            // v0.5 の任意の項目。見本には無い。
            extra_hash: None,
            b2_ok: None,
            // v0.6 の任意の項目。見本には無い。
            thinking: None,
            b2_reasoning: None,
            rerank_enum_ms: None,
        },
    );
}

#[test]
fn threshold_v1() {
    check(
        KIND_THRESHOLD,
        id("019a6a2b-0000-7000-8000-000000000009"),
        ThresholdBody {
            reranker_key: format!("{:032x}", 0x0fed_cba9_8765_4321_u128),
            target: TARGET_CONVERSATION.into(),
            version: 2,
            method: METHOD_BUNDLED.into(),
            cases: "ja-1".into(),
            passed: true,
            threshold: Some(-4.09),
            band_low: Some(-5.52),
            stats: [("rank_ok".to_owned(), 33), ("rank_n".to_owned(), 36)].into(),
        },
    );
}

#[test]
fn recall_feedback_v1() {
    check(
        KIND_RECALL_FEEDBACK,
        id("019a6a2b-0000-7000-8000-00000000000d"),
        RecallFeedbackBody {
            op: FEEDBACK_IRRELEVANT.into(),
            answer: id("019a6a2b-0000-7000-8000-000000000002"),
            target: id("019a6a2b-0000-7000-8000-00000000000b"),
            score: Some(-3.5),
            reranker: Some(format!("{:032x}", 0x0fed_cba9_8765_4321_u128)),
        },
    );
}

#[test]
fn chunk_v1() {
    check(
        KIND_CHUNK,
        id("019a6a2b-0000-7000-8000-00000000000e"),
        ChunkBody {
            turn: id("019a6a2b-0000-7000-8000-000000000003"),
            session: id("019a6a2b-0000-7000-8000-000000000001"),
            start: 0,
            end: 398,
            rules: 1,
            src_rev: Some(1),
        },
    );
}

#[test]
fn embedding_v1() {
    check(
        KIND_EMBEDDING,
        id("019a6a2b-0000-7000-8000-00000000000f"),
        EmbeddingBody {
            target: id("019a6a2b-0000-7000-8000-00000000000e"),
            unit: UNIT_CHUNK.into(),
            session: id("019a6a2b-0000-7000-8000-000000000001"),
            model_key: format!("{:032x}", 0x0fed_cba9_8765_4321_u128),
            dim: 1024,
            key: None,
            src_rev: Some(1),
            vk: None,
        },
    );
}

#[test]
fn note_v1() {
    check(
        KIND_NOTE,
        id("019a6a2b-0000-7000-8000-000000000010"),
        NoteBody {
            session: id("019a6a2b-0000-7000-8000-000000000001"),
            exchanges: vec![id("019a6a2b-0000-7000-8000-000000000002")],
            keys: vec!["観葉植物の水やり".into(), "モンステラ".into()],
            model_key: format!("{:032x}", 0x0123_4567_89ab_cdef_u128),
            rules: 1,
            src_revs: vec![
                SrcRev {
                    turn: id("019a6a2b-0000-7000-8000-000000000002"),
                    rev: 0,
                },
                SrcRev {
                    turn: id("019a6a2b-0000-7000-8000-000000000003"),
                    rev: 1,
                },
            ],
            forgets_seen: Some(id("019a6a2b-0000-7000-8000-000000000022")),
        },
    );
}

#[test]
fn job_v1() {
    check(
        KIND_JOB,
        id("019a6a2b-0000-7000-8000-000000000005"),
        JobBody {
            task: JOB_PURGE_BACKUPS.into(),
            ids: vec![id("019a6a2b-0000-7000-8000-000000000001")],
            directive: None,
        },
    );
}

#[test]
fn fact_v1() {
    check(
        KIND_FACT,
        id("019a6a2b-0000-7000-8000-000000000020"),
        FactBody {
            subject: "self".into(),
            attribute: "residence".into(),
            value: Some("見本の町".into()),
            vk: Some("ab".repeat(32)),
            norm: 1,
            tense: "current".into(),
            valid_from: Some("2026-01".into()),
            valid_to: None,
            state: "superseded".into(),
            against: None,
            by: Some(id("019a6a2b-0000-7000-8000-000000000021")),
            state_at: Some(1_762_650_000_000),
            recorded_at: 1_762_640_000_000,
            private: false,
            sources: vec![SourceBody {
                turn: id("019a6a2b-0000-7000-8000-000000000002"),
                rev: 0,
                start: Some(0),
                end: Some(12),
            }],
        },
    );
}

#[test]
fn fact_directive_v1() {
    check(
        KIND_FACT_DIRECTIVE,
        id("019a6a2b-0000-7000-8000-000000000022"),
        FactDirectiveBody {
            op: "forget".into(),
            subject: "self".into(),
            attribute: "hobby".into(),
            vk: None,
            norm: Some(1),
            fact: Some(id("019a6a2b-0000-7000-8000-000000000020")),
            target: None,
            scope: None,
            marks: vec!["cd".repeat(32)],
            vks: vec!["ab".repeat(32)],
            turns: vec![id("019a6a2b-0000-7000-8000-000000000002")],
            redactions: vec![RedactionBody {
                turn: id("019a6a2b-0000-7000-8000-000000000002"),
                rev_before: 0,
                rev_after: 1,
                start: 3,
                end: 9,
                hash: "ef".repeat(32),
            }],
            hidden: vec![HiddenBody {
                turn: id("019a6a2b-0000-7000-8000-000000000002"),
                rev: 1,
                start: 0,
                end: 3,
            }],
            history: false,
            redact: true,
            origin: "user".into(),
        },
    );
}

#[test]
fn correction_v1() {
    check(
        KIND_CORRECTION,
        id("019a6a2b-0000-7000-8000-000000000023"),
        CorrectionBody {
            stage: "verified".into(),
            turn: id("019a6a2b-0000-7000-8000-000000000002"),
            rev: 0,
            previous: Some(id("019a6a2b-0000-7000-8000-000000000003")),
            pattern: "{old}じゃなくて{new}".into(),
            dir_old: Some("見本の村".into()),
            dir_new: Some("見本の町".into()),
            checked: true,
            rejected: None,
            target: Some("fact".into()),
            old: Some("見本の村".into()),
            new: Some("見本の町".into()),
            old_vk: Some("ab".repeat(32)),
            new_vk: Some("cd".repeat(32)),
            norm: Some(1),
            start: Some(21),
            end: Some(33),
            old_start: Some(0),
            old_end: Some(12),
        },
    );
}

/// v0.3.0 の `turn` の本体の形 (v0.3.0 の kinds.rs の写し。観測値の項目は v0.3 まで)。v0.4 の観測値を足した
/// 本体を、v0.3.0 の読み手が読めることを確かめる (知らない項目は読み飛ばす、03 §4.2 の規則 7)。
mod v03 {
    use evorag_memory::{GenerationRecord, RecallRecord, Reranked, TurnRole, TurnState};
    use evorag_types::Id;
    use serde::Deserialize;

    #[derive(Debug, Deserialize)]
    pub struct TurnBody {
        pub session: Id,
        pub role: TurnRole,
        pub state: TurnState,
        pub text: String,
        #[serde(default)]
        pub model_key: Option<String>,
        #[serde(default)]
        pub generation: Option<GenerationRecord>,
        #[serde(default)]
        pub attached: Vec<Id>,
        #[serde(default)]
        pub reply_to: Option<Id>,
        #[serde(default)]
        pub error: Option<String>,
        #[serde(default)]
        pub recall: Option<RecallRecord>,
        #[serde(default)]
        pub obs: Option<TurnObs>,
    }

    #[derive(Debug, Deserialize)]
    pub struct TurnObs {
        #[serde(default)]
        pub source_base: Option<u32>,
        #[serde(default)]
        pub reranked: Vec<Reranked>,
        #[serde(default)]
        pub degraded: Vec<String>,
        #[serde(default)]
        pub fact_table: Option<String>,
    }
}

/// verifies: AC-FR-420-2
#[test]
fn v0_4_observations_are_read_by_the_v0_3_shape() {
    let rid = id("019a6a2b-0000-7000-8000-000000000020");
    let body = TurnBody {
        session: id("019a6a2b-0000-7000-8000-000000000001"),
        role: TurnRole::Assistant,
        state: TurnState::Completed,
        text: "応答".into(),
        model_key: None,
        generation: None,
        attached: vec![id("019a6a2b-0000-7000-8000-000000000009")],
        reply_to: Some(id("019a6a2b-0000-7000-8000-000000000003")),
        error: None,
        recall: Some(RecallRecord {
            decision: RecallDecision::Fire,
            sources: vec![1],
        }),
        obs: Some(TurnObs {
            source_base: Some(2),
            reranked: vec![Reranked {
                id: id("019a6a2b-0000-7000-8000-00000000000a"),
                score: 1.5,
            }],
            degraded: vec![DEGRADED_NO_EMBED.into()],
            candidates: vec![RecallCandidate {
                id: id("019a6a2b-0000-7000-8000-00000000000a"),
                lex: Some(1),
                vec: None,
                unit_lex: None,
                unit_vec: None,
                alias: None,
            }],
            packed: Some(Packed {
                windows: vec![WindowRef {
                    turn: id("019a6a2b-0000-7000-8000-00000000000a"),
                    rev: 0,
                    start: 0,
                    end: 12,
                    center: None,
                    unit: None,
                    when: None,
                }],
                tokens: 40,
                budget: 300,
                ..Packed::default()
            }),
            query: Some(QueryObs {
                count: true,
                ..QueryObs::default()
            }),
            prefetch: Some(PrefetchObs {
                kind: "a".into(),
                ttft_ms: Some(320),
                processed: Some(48),
            }),
            rephrase: Some(id("019a6a2b-0000-7000-8000-000000000005")),
            versions: [("recall".to_owned(), "0.4.0".to_owned())].into(),
            tz_offset: Some(540),
            idle: Some(30),
            pending_at_start: Some(vec!["Notes".into()]),
            ..TurnObs::default()
        }),
    };
    let mut e = Envelope::new(rid, KIND_TURN, 1, Timestamp::from_millis(1), "0.4.0");
    e.set_body(&body).unwrap();
    let mut k = KeyBuf::new();
    k.str(KIND_TURN).id(rid);
    let key = k.into_bytes();
    let back = Envelope::decode(&key, &e.encode(&key)).unwrap();
    // 今の版は全部を読み戻す。
    assert_eq!(back.body_as::<TurnBody>().unwrap(), body);
    // v0.3.0 の形でも読め、知っている項目は同じ。
    let old = back.body_as::<v03::TurnBody>().unwrap();
    assert_eq!(old.text, "応答");
    assert_eq!(
        (old.role, old.state),
        (TurnRole::Assistant, TurnState::Completed)
    );
    let obs = old.obs.unwrap();
    assert_eq!(obs.source_base, Some(2));
    assert_eq!(obs.reranked.len(), 1);
    assert_eq!(obs.degraded, [DEGRADED_NO_EMBED]);
    assert_eq!(obs.fact_table, None);
    assert_eq!(old.attached.len(), 1);
    assert!(old.recall.is_some() && old.generation.is_none() && old.model_key.is_none());
    assert_eq!(old.reply_to, body.reply_to);
    assert_eq!(old.error, None);
    assert_eq!(old.session, body.session);
}

/// v0.5 の長い一度の入力の範囲 (`obs.long_inputs`、04 §5.2) は任意の項目で、`turn` の `v` と形式の版を変えない。項目の
/// 無い前の版の見本のターンは、範囲の無いターンとして読める。範囲を書いたターンは、前の版の形 (v0.3.0) でも読める。
///
/// verifies: 03 §3.3 (`turn` の `long_inputs`), 03 §4.2 の規則 4・7, AC-NFR-304-1
#[test]
fn long_inputs_are_an_optional_field_of_the_turn() {
    let dir = fixtures(KIND_TURN);
    let back = Envelope::decode(
        &std::fs::read(dir.join("v1-key.bin")).unwrap(),
        &std::fs::read(dir.join("v1.value")).unwrap(),
    )
    .unwrap();
    assert_eq!(back.v, 1);
    let old: TurnBody = back.body_as().unwrap();
    assert!(
        old.obs
            .expect("the sample has observations")
            .long_inputs
            .is_empty()
    );

    let rid = id("019a6a2b-0000-7000-8000-000000000021");
    let body = TurnBody {
        session: id("019a6a2b-0000-7000-8000-000000000001"),
        role: TurnRole::User,
        state: TurnState::Pending,
        text: "見本の前置き。\n見本の貼った文書。".into(),
        model_key: None,
        generation: None,
        attached: Vec::new(),
        reply_to: None,
        error: None,
        recall: None,
        obs: Some(TurnObs {
            tz_offset: Some(540),
            long_inputs: vec![ByteRange { start: 22, end: 49 }],
            ..TurnObs::default()
        }),
    };
    let mut e = Envelope::new(rid, KIND_TURN, 1, Timestamp::from_millis(1), "0.5.0");
    e.set_body(&body).unwrap();
    let mut k = KeyBuf::new();
    k.str(KIND_TURN).id(rid);
    let key = k.into_bytes();
    let back = Envelope::decode(&key, &e.encode(&key)).unwrap();
    assert_eq!(back.v, 1, "the version of the turn stays");
    assert_eq!(back.body_as::<TurnBody>().unwrap(), body);
    let json = evorag_store::envelope_to_json(&back);
    assert_eq!(
        json["body"]["obs"]["long_inputs"],
        serde_json::json!([{"start": 22, "end": 49}])
    );
    let v03 = back.body_as::<v03::TurnBody>().unwrap();
    assert_eq!(v03.text, body.text);
    assert_eq!(v03.obs.unwrap().source_base, None);
    // 範囲の無い観測値は項目を書かない。
    let mut plain = e.clone();
    plain
        .set_body(&TurnBody {
            obs: Some(TurnObs::default()),
            ..body
        })
        .unwrap();
    let json = evorag_store::envelope_to_json(&plain);
    assert!(json["body"]["obs"].get("long_inputs").is_none(), "{json}");
}

/// 新しい版が観測値と範囲の要素に足した知らない項目は、発話の状態の差し替え (応答の後) と伏せ字の差し替え (範囲の
/// 写し直しを含む) で書き直しても残る。
///
/// verifies: 03 §4.2 の規則 7 (知らない項目を残す), 04 §7.3 (伏せ字で長い一度の入力の範囲を写し直す)
#[test]
fn unknown_fields_next_to_long_inputs_survive_rewrites() {
    let rid = id("019a6a2b-0000-7000-8000-000000000022");
    let text = "見本の値は霧ヶ丘です。\n貼った文書の本文。";
    let mut e = Envelope::new(rid, KIND_TURN, 1, Timestamp::from_millis(1), "0.6.0");
    e.set_body(&TurnBody {
        session: id("019a6a2b-0000-7000-8000-000000000001"),
        role: TurnRole::User,
        state: TurnState::Pending,
        text: text.into(),
        model_key: None,
        generation: None,
        attached: Vec::new(),
        reply_to: None,
        error: None,
        recall: None,
        obs: None,
    })
    .unwrap();
    // 新しい版が書いた観測値 (知らない項目 `paste_seen` と、範囲の要素の知らない項目 `kind`)。
    let start = text.find('\n').unwrap();
    let obs = serde_json::json!({
        "tz_offset": 540,
        "paste_seen": true,
        "long_inputs": [{"start": start, "end": text.len(), "kind": "paste"}],
    });
    let patch = evorag_store::BodyPatch::new()
        .set(
            "obs",
            &evorag_store::RawValue::from_serialize(&obs).unwrap(),
        )
        .unwrap();
    e.apply_patch(&patch).unwrap();
    let read: TurnBody = e.body_as().unwrap();
    assert_eq!(
        read.obs.as_ref().unwrap().long_inputs,
        [ByteRange {
            start: u32::try_from(start).unwrap(),
            end: u32::try_from(text.len()).unwrap(),
        }]
    );
    // 発話の状態の差し替え。
    e.apply_patch(
        &evorag_store::BodyPatch::new()
            .set("state", &TurnState::Confirmed)
            .unwrap(),
    )
    .unwrap();
    // 伏せ字の差し替え (値は範囲より前なので、範囲は印との長さの差だけずれる)。
    let m = "[伏せ字]";
    let value = text.find("霧ヶ丘").unwrap();
    let (r, after) = evorag_store::forget::Redaction::plan(
        text,
        0,
        std::iter::once(value..value + "霧ヶ丘".len()),
        m,
    )
    .unwrap();
    let before = e.clone();
    e.apply_patch(&evorag_store::forget::redacted_turn_patch(&before, &after, 1, &[r], m).unwrap())
        .unwrap();
    let json = evorag_store::envelope_to_json(&e);
    let body = &json["body"];
    assert_eq!(body["state"], "confirmed");
    assert_eq!(body["text"], after.as_str());
    assert_eq!(body["obs"]["paste_seen"], true);
    assert_eq!(body["obs"]["tz_offset"], 540);
    let moved = start + m.len() - "霧ヶ丘".len();
    assert_eq!(
        body["obs"]["long_inputs"],
        serde_json::json!([{"start": moved, "end": after.len(), "kind": "paste"}])
    );
    assert!(after[moved..].starts_with('\n'));
}
