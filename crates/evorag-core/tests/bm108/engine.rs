//! BM-108 のエンジンの口 (この作業ツリーの版)。数える側 ([`super`]) と走らせる側 (`live_background.rs`) は
//! エンジンに依らず、エンジンごとに違うところだけをここに置く: データ根の作り方と見本の書き込み、コアの設定、
//! 点検の結果の持ち越し、止めた呼び出しの出力を残す台帳の読み方。
//!
//! この作業ツリーのエンジンは v0.6 の根 ([`Engine::V06`]、区切りの呼び出しと導出。B2 の変種は `sr3`) だけ (比較の台の
//! v0.4 の形式の根は M5.5 で旧エンジンと一緒に外した)。v0.5 の判定の起点 (v0.4.0 のエンジン) はコミット `03ad9ac` の
//! 作業ツリーで、このファイルを `engine_03ad9ac.rs` の中身で置き換えて流した (同じ名前と形の口。08 §2.6 の「M5.5 の
//! PR の単位と順」の 4)。v0.6 で流すときの起点 (`EVORAG_BM108_BASELINE`) は、この道具 (エンジンに依らない
//! `live_background.rs` と `bm108/mod.rs`) で流し直した、別の名のエンジンの記録にする (09 §5.1 の「v0.6 の足し」)。
//!
//! エンジンの名 ([`Engine::label`]) は記録の `engine` に書き、起点の記録と別のエンジンであることの確かめ
//! (`bm108::load_baseline`) と、同じエンジンの前の記録の行の持ち越し (`bm108::merge_runs`) に使う (09 §5.1 の
//! 「起点の指定」)。起点と同じ名だと起点を読めないので、版ごとに変える。このファイルは道具の SHA-256 に含めない
//! (09 §5.1 の「起点との照合」) ので、名を変えても起点を取り直さなくてよい。

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use evorag_core::{Core, CoreConfig, PromptLanguage};
use evorag_llm::LlmClient;
use evorag_memory::{AssistantTurn, LedgerStatus, ModelProbeBody, TurnObs, TurnState, Writes};
use evorag_store::{OpenOptions, Read, Store, WriteRequest, Writer};
use evorag_types::{Clock, ManualClock, Timestamp, UuidV7Gen};

use super::Day;
use crate::eval::{self, Checks, Servers};

/// 測るエンジン。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    /// v0.6 の根: 区切りの呼び出し (B2) と導出。
    V06,
}

impl Engine {
    /// 偽のサーバの試験で流すエンジン。
    pub fn all() -> Vec<Self> {
        vec![Self::V06]
    }

    /// 本番で流すエンジン (この作業ツリーでは v0.6 だけ)。
    pub fn from_env() -> Self {
        Self::V06
    }

    /// 記録に書くエンジンの名前。
    pub fn label(self) -> &'static str {
        match self {
            Self::V06 => "v0.6",
        }
    }

    /// 記録に書くデータ根の形式の版 (製品と同じく v0.6 の根を作る、03 §12.1)。
    pub fn root_format(self) -> &'static str {
        match self {
            Self::V06 => "0.6",
        }
    }

    /// 止めた呼び出しの出力を `partial` の台帳に残すエンジンか (起点の旧エンジンは止めたら結果を捨てる)。
    pub fn keeps_partials(self) -> bool {
        self == Self::V06
    }

    /// 起点のエンジンか (起点のエンジンだけ、起点の記録が無くても流せる。09 §5.1)。
    pub fn is_baseline(self) -> bool {
        false
    }

    /// memory の役割 (06 §2.1) を使うエンジンか (起点の旧エンジンは使わない)。
    pub fn has_memory_role(self) -> bool {
        self == Self::V06
    }

    /// コアの設定 (評価の設定: temperature 0・固定の seed・sleep-time はすぐに動かす。プロンプトは日本語)。
    pub fn config(self, root: &Path, servers: &Servers, clock: Arc<dyn Clock>) -> CoreConfig {
        eval::config(root, PromptLanguage::Ja, servers, clock)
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
            Self::V06 => evorag_memory::v06_root(),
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
        checks.seed(root);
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
    /// 出力の全体が JSON のオブジェクトとして読めれば `complete` で書く、04 §5.2.1 の「状態の決め方」)。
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
