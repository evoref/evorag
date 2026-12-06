//! v0.6 の根の種類の golden fixture と、本体の読み方 (03 §3.3・§4.2 の規則 4・7、04 §5.7〜§5.10・§7.5)。
//!
//! 対象は `unit` v2 (`pinned`)、指示の `pin`・`pin_off`、見出しの台帳 (`proposal` の `topic_title`)、`topic`・`alias`・
//! `case`・`learned`・`adoption`。見本は `tests/fixtures/<kind>/<name>-key.bin` と `<name>.value` (今の形式。v0.7 の
//! 凍結までは形式を変えたら作り直してよい、03 §4.1)。キーは中身から作る ID を含むので、ID の作り方が変わっても気付く。
//! v0.5 の見本 (`golden_kinds_v05.rs`) のバイト列は変えない。
//!
//! 作り直すときは `EVORAG_BLESS=1 cargo nextest run -p evorag-memory --test golden_kinds_v06` を流す。

use std::collections::BTreeMap;
use std::path::PathBuf;

use evorag_memory::*;
use evorag_store::key::KeyBuf;
use evorag_store::{Envelope, envelope_to_json};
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

fn t(n: u8) -> Id {
    id(&format!("019ac1a0-0000-7000-8000-0000000000{n:02x}"))
}

fn bless() -> bool {
    std::env::var_os("EVORAG_BLESS").is_some_and(|v| v == "1")
}

fn key_of(kind: &str, rid: Id) -> Vec<u8> {
    let mut k = KeyBuf::new();
    k.str(kind).id(rid);
    k.into_bytes()
}

/// 見本 `<name>-key.bin`・`<name>.value` と同じに書け、見本から同じ本体が読めること。
fn check<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(
    kind: &str,
    name: &str,
    v: u32,
    rid: Id,
    body: &T,
) {
    let mut e = Envelope::new(
        rid,
        kind,
        v,
        Timestamp::from_millis(1_764_892_800_000),
        "0.6.0",
    );
    e.set_body(body).unwrap();
    let key = key_of(kind, rid);
    let value = e.encode(&key);
    let dir = fixtures(kind);
    let (key_file, value_file) = (
        dir.join(format!("{name}-key.bin")),
        dir.join(format!("{name}.value")),
    );
    if bless() {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&key_file, &key).unwrap();
        std::fs::write(&value_file, &value).unwrap();
        return;
    }
    let stored_key = std::fs::read(&key_file).expect("fixture; run with EVORAG_BLESS=1");
    let stored = std::fs::read(&value_file).expect("fixture; run with EVORAG_BLESS=1");
    assert!(stored_key == key, "{kind}/{name}: key encoding changed");
    let back = Envelope::decode(&stored_key, &stored).unwrap();
    assert_eq!(back.v, v, "{kind}/{name}");
    assert_eq!(back.body_as::<T>().unwrap(), *body, "{kind}/{name}");
    assert!(
        stored == value,
        "{kind}/{name}: stored form changed (03 §4)"
    );
}

fn vks() -> Vec<String> {
    vec!["ab".repeat(32), "cd".repeat(32)]
}

/// 単位 v2 (`pinned` が真。どの項目も埋める)。
fn sample_unit() -> UnitBody {
    let when = UnitWhen {
        from: Some("2026-01".into()),
        to: None,
        basis: WhenBasis::Stated,
    };
    UnitBody {
        layer: UnitLayer::World,
        entity: "self".into(),
        aspect: "residence".into(),
        free: false,
        value: "見本の町".into(),
        vk: "ab".repeat(32),
        norm: NORM_V1,
        when: Some(when.clone()),
        tense: UnitTense::Current,
        state: Some(UnitState::Live),
        against: None,
        by: None,
        state_at: None,
        private: false,
        pinned: true,
        anchors: vec![Anchor {
            turn: t(2),
            rev: 0,
            start: 6,
            end: 18,
            s_start: 0,
            s_end: 30,
            kind: AnchorKind::Said,
            when: Some(when),
        }],
    }
}

/// verifies: AC-NFR-304-1 (単位 v2 の見本、03 §3.3)
#[test]
fn unit_v2() {
    assert_eq!(UNIT_V, 2);
    check(KIND_UNIT, "v2", UNIT_V, t(30), &sample_unit());
}

/// verifies: AC-NFR-304-1 (`pin`・`pin_off` の指示の見本、04 §7.5)
#[test]
fn directive_pin_and_pin_off() {
    let pin = DirectiveBody {
        entity: Some("self".into()),
        aspect: Some("residence".into()),
        vks: vks(),
        at: Some(TurnSpan {
            turn: t(2),
            rev: 0,
            start: 6,
            end: 18,
        }),
        unit: Some(t(30)),
        ..DirectiveBody::new(DirectiveOp::Pin)
    };
    assert_eq!(pin.op(), DirectiveOp::Pin);
    check(KIND_DIRECTIVE, "v1-pin", 1, t(22), &pin);
    let off = DirectiveBody {
        target: Some(t(22)),
        ..DirectiveBody::new(DirectiveOp::PinOff)
    };
    assert_eq!(off.op(), DirectiveOp::PinOff);
    check(KIND_DIRECTIVE, "v1-pin_off", 1, t(23), &off);
}

fn sample_title() -> TopicTitleBody {
    let mut b = TopicTitleBody::new(topic_id(&[t(30), t(31)]));
    b.variant = "title-ja-1".into();
    b.model_key = format!("{:032x}", 0x0123_4567_89ab_cdef_u128);
    b.build_info = Some("b8000-0123abc".into());
    b.inputs.lines = vec![
        TitleLine {
            unit: t(30),
            vks: vks(),
        },
        TitleLine {
            unit: t(31),
            vks: vec!["ef".repeat(32)],
        },
    ];
    b.inputs.forgets_seen = Some(t(20));
    b.inputs.input_hash = Some("01".repeat(32));
    b.output.title = Some("見本の引っ越し".into());
    // `picks` が並びでなかった (節ごとの理由の符号、04 §5.7)。
    b.output.set_invalid("picks", "not_array");
    b.status = "complete".into();
    b.attempts = 1;
    b.tokens = LedgerTokens {
        input: 900,
        output: 40,
        ms: 2_500,
    };
    b.reasoning = Some(LedgerReasoning {
        budget: 512,
        deltas: 30,
        ms: 1_200,
    });
    b.extra_hash = Some("02".repeat(32));
    b.n_ctx = Some(8_192);
    b
}

/// 呼ぶのをやめた見出しの台帳 (`failed`。理由は節 `title` に書き、`title` と `picks` を持たない)。
fn sample_title_failed() -> TopicTitleBody {
    let mut b = sample_title();
    b.output = TitleOutput::default();
    b.output.set_invalid("title", "thinking_exhausted");
    b.status = "failed".into();
    b.tokens.output = 2_048;
    b
}

/// verifies: AC-NFR-304-1 (見出しの台帳の見本、04 §5.7。v0.6 の間も形を変えない)
#[test]
fn proposal_topic_title_v1() {
    let b = sample_title();
    assert_eq!(b.call, CALL_TOPIC_TITLE);
    assert_eq!(b.status(), LedgerStatus::Complete);
    assert_eq!(b.output.invalid_of("picks"), Some("not_array"));
    check(KIND_PROPOSAL, "v1-topic_title", 1, t(41), &b);
    let failed = sample_title_failed();
    assert_eq!(failed.status(), LedgerStatus::Failed);
    assert!(failed.output.title.is_none() && failed.output.picks.is_empty());
    check(KIND_PROPOSAL, "v1-topic_title-failed", 1, t(42), &failed);
    // v0.5 の読み方では、区切りの呼び出しでない台帳として読み飛ばして残す (03 §3.3)。
    let mut e = Envelope::new(t(41), KIND_PROPOSAL, 1, Timestamp::from_millis(0), "0.6.0");
    e.set_body(&b).unwrap();
    assert!(matches!(read_ledger(&e), Some(LedgerRead::OtherCall(_))));
}

fn sample_topic() -> (Id, TopicBody) {
    let core = vec![t(30), t(31)];
    (
        topic_id(&core),
        TopicBody {
            units: vec![t(30), t(31), t(32)],
            core,
            segments: vec![segment_id(t(2)), segment_id(t(8))],
            sessions: 2,
            from: Some("2026-01-01".into()),
            to: Some("2026-03-31".into()),
            embed_model: format!("{:032x}", 0xfeed_u128),
            // 見本の値 (規則の版を上げても、保存の形の見本は変えない)。
            rules: 1,
        },
    )
}

/// verifies: AC-NFR-304-1 (話題の群の見本、04 §5.7)
#[test]
fn topic_v1() {
    let (rid, b) = sample_topic();
    check(KIND_TOPIC, "v1", TOPIC_V, rid, &b);
}

/// verifies: AC-NFR-304-1 (別名の鍵の見本、04 §5.9)
#[test]
fn alias_v1() {
    let key = ForgetKey::from_bytes([7; 32]);
    let b = AliasBody {
        trigger: ALIAS_TRIGGER_REPHRASE.into(),
        src: SrcRev {
            turn: t(10),
            rev: 0,
        },
        to: t(2),
        terms: vec![
            alias_term_key(&key, "引っ越し").to_hex(),
            alias_term_key(&key, "住まい").to_hex(),
        ],
        rules: AliasRules {
            alias: ALIAS_VERSION,
            lex: 1,
        },
        cause: t(11),
    };
    check(KIND_ALIAS, "v1", ALIAS_V, alias_id(t(10), t(2)), &b);
}

/// verifies: AC-NFR-304-1 (学習の事例の見本、04 §5.10)
#[test]
fn case_v1() {
    let src = vec![
        SrcRev {
            turn: t(10),
            rev: 0,
        },
        SrcRev { turn: t(2), rev: 1 },
    ];
    let target = CaseTarget {
        pair: Some(t(2)),
        units: Vec::new(),
    };
    let b = CaseBody {
        stage: "recall".into(),
        src: src.clone(),
        input: CaseInput {
            query: Some(t(10)),
            candidates: vec![
                CaseCandidate {
                    pair: t(2),
                    score: Some(0.5),
                },
                CaseCandidate {
                    pair: t(4),
                    score: None,
                },
            ],
            reranker: Some(format!("{:032x}", 0xbeef_u128)),
            versions: BTreeMap::from([("recall".to_owned(), 3)]),
        },
        target: target.clone(),
        label: CaseLabel {
            positive: true,
            record: t(12),
        },
        at: 1_764_892_800_000,
        rules: 1,
    };
    check(
        KIND_CASE,
        "v1",
        CASE_V,
        case_id("recall", &src, &target),
        &b,
    );
    // 目当てが単位の鍵の並び (`target.units`)。
    let units = CaseTarget {
        pair: None,
        units: vec![
            UnitKeyRef {
                entity: "self".into(),
                aspect: "residence".into(),
                vk: "ab".repeat(32),
            },
            UnitKeyRef {
                entity: "self".into(),
                aspect: "12".repeat(32),
                vk: "cd".repeat(32),
            },
        ],
    };
    let by_units = CaseBody {
        stage: "dictionary".into(),
        target: units.clone(),
        ..b
    };
    check(
        KIND_CASE,
        "v1-units",
        CASE_V,
        case_id("dictionary", &src, &units),
        &by_units,
    );
}

/// verifies: AC-NFR-304-1 (学習の候補の見本、04 §5.10)
#[test]
fn learned_v1() {
    let b = LearnedBody {
        stage: "dictionary".into(),
        scope: "root".into(),
        payload: LearnedPayload {
            aspect_mac: Some("12".repeat(32)),
            aspect: Some("residence".into()),
            src_vks: vks(),
            ..LearnedPayload::default()
        },
        support: LearnedSupport {
            src: vec![SrcRev { turn: t(2), rev: 0 }],
            units: vec![UnitKeyRef {
                entity: "self".into(),
                aspect: "12".repeat(32),
                vk: "ab".repeat(32),
            }],
            count: 1,
        },
        eval: None,
        state: LEARNED_CANDIDATE.into(),
        rules: 1,
    };
    let aspect = "12".repeat(32);
    let rid = learned_id("dictionary", "root", &CandidateKey::Aspect(&aspect));
    check(KIND_LEARNED, "v1", LEARNED_V, rid, &b);
}

fn sample_eval() -> EvalSummary {
    EvalSummary {
        cases: 40,
        delta: Some(0.05),
        p: Some(0.01),
        false_rate: Some(0.0),
        passed: Some(true),
        base: named_numbers([("band_low".to_owned(), 0.2)]),
        base_versions: BTreeMap::from([("recall".to_owned(), 3)]),
        material: Some(TurnRange {
            from: t(2),
            to: t(40),
        }),
        holdout: Some(TurnRange {
            from: t(41),
            to: t(60),
        }),
        holdout_uses: 2,
        ..EvalSummary::default()
    }
}

fn learned(stage: &str, scope: &str, payload: LearnedPayload) -> LearnedBody {
    LearnedBody {
        stage: stage.into(),
        scope: scope.into(),
        payload,
        support: LearnedSupport {
            src: vec![SrcRev { turn: t(2), rev: 0 }],
            units: Vec::new(),
            count: 1,
        },
        eval: None,
        state: LEARNED_CANDIDATE.into(),
        rules: 1,
    }
}

/// verifies: AC-NFR-304-1 (学習の候補の中身の各形と評価の要約の見本、04 §5.10)
#[test]
fn learned_v1_payload_shapes() {
    // 段 1 の数値 (名前の順に並べる。scope ごとに 1 件) と評価の要約。
    let numbers = named_numbers([
        ("band_low".to_owned(), 0.25),
        ("band_high".to_owned(), 0.75),
    ]);
    assert_eq!(numbers[0].name, "band_high");
    let scope = format!("rerank:{:032x}:conversation", 0xff_u128);
    let mut b = learned(
        "recall",
        &scope,
        LearnedPayload {
            numbers,
            ..LearnedPayload::default()
        },
    );
    b.eval = Some(sample_eval());
    let rid = learned_id("recall", &scope, &CandidateKey::One);
    check(KIND_LEARNED, "v1-numbers", LEARNED_V, rid, &b);
    // 段 2 の変種。
    let scope = format!("chat:{:032x}", 0xee_u128);
    let b = learned(
        "variant",
        &scope,
        LearnedPayload {
            variant: Some("chat-ja-2".into()),
            schema: Some(1),
            ..LearnedPayload::default()
        },
    );
    let rid = learned_id("variant", &scope, &CandidateKey::One);
    check(KIND_LEARNED, "v1-variant", LEARNED_V, rid, &b);
    // entity の別名 (2 つの呼び名の鍵と、まとめた後の呼び名の鍵)。
    let (a, c) = ("34".repeat(32), "56".repeat(32));
    let b = learned(
        "entity_alias",
        "root",
        LearnedPayload {
            names: vec![a.clone(), c.clone()],
            canonical: Some(a.clone()),
            src_vks: vks(),
            ..LearnedPayload::default()
        },
    );
    let rid = learned_id("entity_alias", "root", &CandidateKey::Names(&a, &c));
    check(KIND_LEARNED, "v1-entity_alias", LEARNED_V, rid, &b);
    // 問いの分析の語。
    let term = "78".repeat(32);
    let b = learned(
        "analysis",
        "root",
        LearnedPayload {
            term: Some(term.clone()),
            analysis: Some("time".into()),
            src_vks: vks(),
            ..LearnedPayload::default()
        },
    );
    let rid = learned_id("analysis", "root", &CandidateKey::Term(&term));
    check(KIND_LEARNED, "v1-analysis", LEARNED_V, rid, &b);
}

/// verifies: AC-NFR-304-1 (採用の記録の見本、04 §5.10)
#[test]
fn adoption_v1() {
    let mut b = AdoptionBody::new("recall", "rerank:00ff:conversation", ACTION_EVALUATE);
    b.payload = Some(LearnedPayload {
        numbers: named_numbers([("band_low".to_owned(), 0.25)]),
        ..LearnedPayload::default()
    });
    b.eval = Some(sample_eval());
    b.versions = BTreeMap::from([("recall".to_owned(), 3)]);
    check(KIND_ADOPTION, "v1", 1, t(50), &b);
    // 巻き戻し (自動) は、指す相手と一緒に戻した下流を持つ。
    let mut back = AdoptionBody::new("recall", "rerank:00ff:conversation", ACTION_ROLLBACK);
    back.target = Some(t(51));
    back.also = vec![t(52)];
    back.origin = Some(ORIGIN_LEARNING_AUTO.into());
    back.reason = Some(AdoptionReason {
        code: "worse".into(),
        rate: Some(0.2),
    });
    assert!(back.is_auto());
    check(KIND_ADOPTION, "v1-rollback", 1, t(53), &back);
}

/// verifies: AC-NFR-304-1 (採用の記録の `merge`・`unmerge`・`adopt`・`reject`・`recheck` の見本、04 §5.10)
#[test]
fn adoption_v1_actions() {
    let (a, c) = ("34".repeat(32), "56".repeat(32));
    let mut merge = AdoptionBody::new("entity_alias", "root", ACTION_MERGE);
    merge.payload = Some(LearnedPayload {
        names: vec![a.clone(), c],
        canonical: Some(a),
        src_vks: vks(),
        ..LearnedPayload::default()
    });
    check(KIND_ADOPTION, "v1-merge", 1, t(54), &merge);
    let mut unmerge = AdoptionBody::new("entity_alias", "root", ACTION_UNMERGE);
    unmerge.target = Some(t(54));
    check(KIND_ADOPTION, "v1-unmerge", 1, t(55), &unmerge);
    let scope = "rerank:00ff:conversation";
    let mut adopt = AdoptionBody::new("recall", scope, ACTION_ADOPT);
    adopt.target = Some(t(50));
    adopt.versions = BTreeMap::from([("recall".to_owned(), 3)]);
    check(KIND_ADOPTION, "v1-adopt", 1, t(56), &adopt);
    let mut reject = AdoptionBody::new("recall", scope, ACTION_REJECT);
    reject.target = Some(t(50));
    check(KIND_ADOPTION, "v1-reject", 1, t(57), &reject);
    let mut recheck = AdoptionBody::new("recall", scope, ACTION_RECHECK);
    recheck.target = Some(t(56));
    recheck.eval = Some(EvalSummary {
        passed: Some(true),
        holdout_uses: 3,
        ..sample_eval()
    });
    recheck.versions = BTreeMap::from([("recall".to_owned(), 3)]);
    check(KIND_ADOPTION, "v1-recheck", 1, t(58), &recheck);
}

#[test]
fn content_ids_follow_their_inputs() {
    // 群の ID は核だけで決まり、核の順で変わる。
    assert_eq!(topic_id(&[t(1), t(2)]), topic_id(&[t(1), t(2)]));
    assert_ne!(topic_id(&[t(1), t(2)]), topic_id(&[t(2), t(1)]));
    // 別名は (問い, 目当て) の組で 1 件。
    assert_ne!(alias_id(t(1), t(2)), alias_id(t(2), t(1)));
    // 候補は段・範囲・候補の鍵で決まる (`rejected` を同じ ID で残せる)。
    let one = CandidateKey::One;
    assert_ne!(
        learned_id("a", "root", &one),
        learned_id("a", "root", &CandidateKey::Term("k"))
    );
    assert_ne!(learned_id("a", "b", &one), learned_id("ab", "", &one));
    // 別名の対は、どちらの順で見つけても同じ ID。
    assert_eq!(
        learned_id("entity_alias", "root", &CandidateKey::Names("x", "y")),
        learned_id("entity_alias", "root", &CandidateKey::Names("y", "x"))
    );
    assert_ne!(
        learned_id("entity_alias", "root", &CandidateKey::Names("x", "y")),
        learned_id("entity_alias", "root", &CandidateKey::Names("xy", ""))
    );
    // 事例の目当ては、往復と単位の鍵で見分ける。
    let src = [SrcRev { turn: t(1), rev: 0 }];
    let pair = CaseTarget {
        pair: Some(t(2)),
        units: Vec::new(),
    };
    let units = CaseTarget {
        pair: None,
        units: vec![UnitKeyRef {
            entity: "self".into(),
            aspect: "a".into(),
            vk: "b".into(),
        }],
    };
    assert_ne!(case_id("s", &src, &pair), case_id("s", &src, &units));
    // 語の鍵は鍵と語で決まる。
    let k = ForgetKey::from_bytes([1; 32]);
    assert_ne!(alias_term_key(&k, "a"), alias_term_key(&k, "b"));
    assert_ne!(alias_term_key(&k, "a"), value_key(&k, "a"));
}

#[test]
fn a_unit_without_pinned_reads_as_not_pinned() {
    let mut e = Envelope::new(t(30), KIND_UNIT, 1, Timestamp::from_millis(0), "0.5.0");
    let mut u = sample_unit();
    u.pinned = false;
    e.set_body(&u).unwrap();
    let mut json = envelope_to_json(&e);
    json["body"].as_object_mut().unwrap().remove("pinned");
    let back = evorag_store::envelope_from_json(&json).unwrap();
    assert!(!back.body_as::<UnitBody>().unwrap().pinned);
}
