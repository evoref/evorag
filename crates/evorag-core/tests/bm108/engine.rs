//! BM-108 のエンジンの口 (この作業ツリーの版)。数える側 ([`super`]) と走らせる側 (`live_background.rs`) は
//! エンジンに依らず、エンジンごとに違うところだけをここに置く: データ根の作り方と見本の書き込み、コアの設定、
//! 点検の結果の持ち越し、止めた呼び出しの出力を残す台帳の読み方。
//!
//! この作業ツリーのエンジンは 2 つ: v0.5 の根 ([`Engine::V05`]、区切りの呼び出しと導出) と、比較の台の v0.4 の
//! 形式の根 ([`Engine::V04Bench`]、旧エンジンの裏の処理。M5.5 で外すまで)。起点 (v0.4.0 のエンジン) は
//! コミット `03ad9ac` の作業ツリーで、このファイルを `engine_03ad9ac.rs` の中身で置き換えて流す (同じ名前と形の
//! 口。08 §2.6 の「M5.5 の PR の単位と順」の 4)。

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use evorag_core::{Core, CoreConfig, PromptLanguage, RootFormat};
use evorag_llm::LlmClient;
use evorag_memory::{AssistantTurn, LedgerStatus, ModelProbeBody, TurnObs, TurnState, Writes};
use evorag_store::migrate::FormatPlan;
use evorag_store::{OpenOptions, Read, Store, WriteRequest, Writer};
use evorag_types::{Clock, ManualClock, Timestamp, UuidV7Gen};

use super::Day;
use crate::eval::{self, Checks, Servers};

/// 測るエンジン。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    /// v0.5 の根: 区切りの呼び出し (B2) と導出。
    V05,
    /// 比較の台の v0.4 の形式の根: 旧エンジンのノート・事実の抽出・訂正の検証・事実の表。
    V04Bench,
}

impl Engine {
    /// 偽のサーバの試験で流すエンジン。
    pub fn all() -> Vec<Self> {
        vec![Self::V05, Self::V04Bench]
    }

    /// 本番で流すエンジン: `EVORAG_BM108_ENGINE=v0.4-bench` なら比較の台の旧エンジン、ほかは v0.5。
    pub fn from_env() -> Self {
        match std::env::var("EVORAG_BM108_ENGINE").as_deref() {
            Ok("v0.4-bench") => Self::V04Bench,
            _ => Self::V05,
        }
    }

    /// 記録に書くエンジンの名前。
    pub fn label(self) -> &'static str {
        match self {
            Self::V05 => "v0.5",
            Self::V04Bench => "v0.4-bench",
        }
    }

    /// 記録に書くデータ根の形式の版。
    pub fn root_format(self) -> &'static str {
        match self {
            Self::V05 => "0.5",
            Self::V04Bench => "0.3",
        }
    }

    fn format(self) -> RootFormat {
        match self {
            Self::V05 => RootFormat::V05,
            Self::V04Bench => RootFormat::V04Bench,
        }
    }

    /// 止めた呼び出しの出力を `partial` の台帳に残すエンジンか (旧エンジンは止めたら結果を捨てる)。
    pub fn keeps_partials(self) -> bool {
        self == Self::V05
    }

    /// memory の役割 (06 §2.1) を使うエンジンか。
    pub fn has_memory_role(self) -> bool {
        self == Self::V05
    }

    /// コアの設定 (評価の設定: temperature 0・固定の seed・sleep-time はすぐに動かす。プロンプトは日本語)。
    pub fn config(self, root: &Path, servers: &Servers, clock: Arc<dyn Clock>) -> CoreConfig {
        let mut cfg = eval::config(root, PromptLanguage::Ja, servers, clock);
        cfg.root_format = self.format();
        cfg
    }

    /// memory の役割の llama-server を置く。
    pub fn set_memory(self, cfg: &mut CoreConfig, client: Arc<dyn LlmClient>) {
        cfg.memory.client = Some(client);
    }

    /// 見本の会話を、新しいデータ根に書き込みの入口 (`Writes`) で時刻どおりに書く (応答の llama-server は使わない)。
    /// 発話のターンには、見本の UTC からのずれを書く (05 §3.6)。
    ///
    /// # Panics
    ///
    /// データ根を開けない・書けないとき。
    pub fn write_day(self, root: &Path, day: &Day) {
        let first = day.sessions.first().map_or(0, |s| s.start_ms);
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(first)));
        let dyn_clock: Arc<dyn Clock> = clock.clone();
        let (kinds, plan) = match self {
            Self::V05 => evorag_memory::v05_root(),
            Self::V04Bench => (evorag_memory::kinds(), FormatPlan::current()),
        };
        let (store, _) = Store::open_with(
            OpenOptions {
                data_root: root.to_path_buf(),
                evorag_version: env!("CARGO_PKG_VERSION").into(),
                kinds,
                clock: dyn_clock.clone(),
                ids: Arc::new(UuidV7Gen::with_seed(dyn_clock, 7)),
                config_file: None,
            },
            plan,
        )
        .expect("open the data root");
        let store = Arc::new(store);
        let (w, h) = Writer::new(store.clone()).expect("a writer");
        let t = std::thread::spawn(move || w.run());
        let writes = Writes {
            clock: &*clock,
            ids: &**store.ids(),
        };
        let read = |kind: &str, id| match store.read().expect("read").get(kind, id).expect("get") {
            Some(Read::Ok(e)) => e,
            other => panic!("cannot read back {kind} {id:?}: {other:?}"),
        };
        for s in &day.sessions {
            clock.set(Timestamp::from_millis(s.start_ms));
            let (sid, ops) = writes.create_session(&s.title).expect("a session");
            h.submit_wait(WriteRequest::conversation(ops))
                .expect("write the session");
            let mut user = None;
            for turn in &s.turns {
                clock.set(Timestamp::from_millis(turn.at_ms));
                let session = read(evorag_memory::KIND_SESSION, sid);
                let (id, ops) = if turn.user {
                    let obs = TurnObs {
                        tz_offset: Some(day.tz_minutes),
                        ..TurnObs::default()
                    };
                    writes
                        .user_turn_with(&session, &turn.text, Some(obs))
                        .expect("a user turn")
                } else {
                    let u = read(
                        evorag_memory::KIND_TURN,
                        user.expect("a user turn before an answer"),
                    );
                    writes
                        .assistant_turn(
                            &session,
                            &u,
                            AssistantTurn {
                                state: TurnState::Completed,
                                text: turn.text.clone(),
                                model_key: None,
                                generation: None,
                                attached: Vec::new(),
                                error: None,
                                recall: None,
                                obs: None,
                            },
                        )
                        .expect("an answer turn")
                };
                h.submit_wait(WriteRequest::conversation(ops))
                    .expect("write the turn");
                if turn.user {
                    user = Some(id);
                }
            }
        }
        h.shutdown();
        t.join().expect("the writer thread");
    }

    /// 前のデータ根で済んだ点検と較正の結果を、新しいデータ根 (見本を書いた後、コアを開く前) に書く。
    pub fn seed(self, root: &Path, checks: &Checks) {
        checks.seed_as(root, self.format());
    }

    /// 試験のため: 偽のサーバのモデル (`model_key`) が型縛りと B2 の型の点検に通った結果を書く (点検の要求を
    /// 偽のサーバに出さない)。
    pub fn seed_fake_probe(self, root: &Path, model_key: &str, build_info: &str) {
        let mut checks = Checks::default();
        checks.add_probe(ModelProbeBody {
            role: evorag_memory::ROLE_CHAT.into(),
            model_key: model_key.into(),
            build_info: build_info.into(),
            structured_ok: Some(true),
            thinking_off: Some(true),
            b2_ok: Some(true),
            ..ModelProbeBody::default()
        });
        self.seed(root, &checks);
    }

    /// 止めた呼び出しの出力を残しうる記録 (記録の ID): 区切りの台帳のうち `partial` と `complete` のもの (止められても
    /// 出力の全体が JSON のオブジェクトとして読めれば `complete` で書く、04 §5.2.1 の「状態の決め方」)。旧エンジン
    /// には無い。
    pub fn kept_ledgers(self, core: &Core) -> BTreeSet<String> {
        if !self.keeps_partials() {
            return BTreeSet::new();
        }
        core.ledger_bodies()
            .into_iter()
            .filter(|(_, b)| matches!(b.status(), LedgerStatus::Partial | LedgerStatus::Complete))
            .map(|(id, _)| id.to_string())
            .collect()
    }
}
