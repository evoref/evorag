//! BM-108 のエンジンの口 (起点の作業ツリーの版。**この作業ツリーではコンパイルしない**)。
//!
//! 起点 (v0.4.0 のエンジン) は、v0.4.0 と同じエンジンのコミット `03ad9ac` の作業ツリーで流す (08 §2.6 の
//! 「M5.5 の PR の単位と順」の 4)。その作業ツリーに試験のコードだけを載せる:
//!
//! - `crates/evorag-core/tests/live_background.rs` と `crates/evorag-core/tests/bm108/mod.rs` はそのまま写す。
//! - `tests/bench/day-v0.5-ops.toml` もこの版のものを写す (`03ad9ac` のものには注入の回の数 `seeds` が無い)。
//!   `tests/bench/day-v0.5.toml` は `03ad9ac` のものと同じ中身。
//! - `crates/evorag-core/tests/bm108/engine.rs` には、このファイルの中身を写す (同じ名前と形の口。`03ad9ac` には
//!   v0.5 の根・`RootFormat`・memory の役割・台帳が無いので、v0.4 の根だけを作り、`partial` は無いとする)。
//! - `crates/evorag-core/tests/eval/mod.rs` は `03ad9ac` のものを使う (`Servers`・`config`・`Checks`・`settle`・
//!   `today`・`out_dir`・`write_json`・`init_log` だけを使う。どれも `03ad9ac` にある)。

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use evorag_core::rebind::DataRootModels;
use evorag_core::{Core, CoreConfig, PromptLanguage};
use evorag_llm::LlmClient;
use evorag_memory::{AssistantTurn, ModelProbeBody, TurnState, Writes};
use evorag_store::{OpenOptions, Read, Store, WriteRequest, Writer};
use evorag_types::{Clock, ManualClock, SystemClock, Timestamp, UuidV7Gen};

use super::Day;
use crate::eval::{self, Checks, Servers};

/// 測るエンジン。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    /// v0.4.0 のエンジン (ノート・事実の抽出と統合・訂正の検証・事実の表)。
    V04,
}

impl Engine {
    /// 偽のサーバの試験で流すエンジン。
    pub fn all() -> Vec<Self> {
        vec![Self::V04]
    }

    /// 本番で流すエンジン。
    pub fn from_env() -> Self {
        Self::V04
    }

    /// 記録に書くエンジンの名前。
    pub fn label(self) -> &'static str {
        "v0.4.0"
    }

    /// 記録に書くデータ根の形式の版。
    pub fn root_format(self) -> &'static str {
        "0.3"
    }

    /// 止めた呼び出しの出力を `partial` の台帳に残すエンジンか (旧エンジンは止めたら手順の future を落とし、
    /// 結果を書かない)。
    pub fn keeps_partials(self) -> bool {
        false
    }

    /// 起点のエンジンか (起点のエンジンだけ、起点の記録が無くても流せる。09 §5.1)。
    pub fn is_baseline(self) -> bool {
        true
    }

    /// memory の役割 (06 §2.1、v0.5) を使うエンジンか。
    pub fn has_memory_role(self) -> bool {
        false
    }

    /// コアの設定 (評価の設定: temperature 0・固定の seed・sleep-time はすぐに動かす。プロンプトは日本語)。
    pub fn config(self, root: &Path, servers: &Servers, clock: Arc<dyn Clock>) -> CoreConfig {
        eval::config(root, PromptLanguage::Ja, servers, clock)
    }

    /// memory の役割は無い ([`Self::has_memory_role`] が偽なので呼ばれない)。
    pub fn set_memory(self, cfg: &mut CoreConfig, client: Arc<dyn LlmClient>) {
        let _ = (cfg, client);
    }

    /// 見本の会話を、新しいデータ根に書き込みの入口 (`Writes`) で時刻どおりに書く (応答の llama-server は使わない)。
    ///
    /// # Panics
    ///
    /// データ根を開けない・書けないとき。
    pub fn write_day(self, root: &Path, day: &Day) {
        let first = day.sessions.first().map_or(0, |s| s.start_ms);
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(first)));
        let dyn_clock: Arc<dyn Clock> = clock.clone();
        let (store, _) = Store::open(OpenOptions {
            data_root: root.to_path_buf(),
            evorag_version: env!("CARGO_PKG_VERSION").into(),
            kinds: evorag_memory::kinds(),
            clock: dyn_clock.clone(),
            ids: Arc::new(UuidV7Gen::with_seed(dyn_clock, 7)),
            config_file: None,
        })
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
                    writes.user_turn(&session, &turn.text).expect("a user turn")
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

    /// 試験のため: 偽のサーバのモデル (`model_key`) が型縛りの点検に通った結果を書く。
    pub fn seed_fake_probe(self, root: &Path, model_key: &str, build_info: &str) {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let m = DataRootModels::open(
            root,
            env!("CARGO_PKG_VERSION"),
            clock.clone(),
            Arc::new(UuidV7Gen::new(clock)),
        )
        .expect("open the data root");
        m.save_probe(&ModelProbeBody {
            role: evorag_memory::ROLE_CHAT.into(),
            model_key: model_key.into(),
            build_info: build_info.into(),
            structured_ok: Some(true),
            thinking_off: Some(true),
            ..ModelProbeBody::default()
        })
        .expect("save the probe result");
    }

    /// 止めた呼び出しの出力を残す記録は無い (旧エンジンは止めた呼び出しの出力を残さない)。
    pub fn kept_ledgers(self, core: &Core) -> BTreeSet<String> {
        let _ = core;
        BTreeSet::new()
    }
}
