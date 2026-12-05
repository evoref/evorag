//! ベンチマークの口 (09 §5.1 の BM-110、NFR-109)。試験 (`tests/bench_collect.rs`) だけが使う。
//!
//! 1 万件の単位をコアの導出で作れないので、単位・ターン・チャンクを直接書いた v0.6 の根と、その単位の索引・チャンクの
//! 語彙の索引を作り、応答の経路と同じ収集の部品 (語彙の候補をターンに直す・単位の索引の候補・列挙の集め方と前順位)
//! を当てて時間を測る。問いの埋め込みとリランクは含めない (`timing.collect` と同じ範囲。ベクトルの走査は BM-106)。

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use evorag_index::lex::{DocInput, Snapshot};
use evorag_memory::{
    Anchor, AnchorKind, ChunkBody, KIND_SESSION, UnitBody, UnitLayer, UnitState, UnitTense,
    UnitWhen, WhenBasis, Writes,
};
use evorag_store::{OpenOptions, Read, Store, WriteRequest, Writer};
use evorag_types::{Clock, Id, IdGen, SystemClock, UuidV7Gen};

use crate::prompt::PromptLanguage;

/// 作った会話の話題 (本文の種)。
const TOPICS: &[&str] = &[
    "京都の紅葉と嵐山の朝の散歩",
    "カレーの玉葱を飴色に炒める時間",
    "観葉植物の水やりの頻度と葉の色",
    "ノートパソコンのメモリと SSD の容量",
    "確定申告の医療費控除の計算",
    "ランニングの膝の痛みとシューズ",
    "子猫のワクチンと爪とぎ",
    "Python の venv と辞書の使い方",
    "冷蔵庫の節電と霜取り",
    "引っ越しの初期費用と転入届",
];
/// 単位の属性の種 (自由記述)。
const ASPECTS: &[&str] = &[
    "したこと",
    "行った場所",
    "読んだ本",
    "作った料理",
    "買った物",
    "観た映画",
    "会った人",
    "通っている店",
];
/// 名前の entity の種。
const ENTITIES: &[&str] = &["ミケ", "佐藤さん", "田中さん", "叔父", "ポチ"];

/// 収集の時間 1 回分。
#[derive(Debug, Clone, Copy)]
pub struct CollectTime {
    /// 収集の全体 (v0.5 の語彙の候補 + v0.6 で足す単位の索引と列挙)。
    pub total: Duration,
    /// v0.6 で足す分 (単位の索引の候補と、列挙の集め方と前順位)。
    pub added: Duration,
    /// 列挙で集めた単位の数。
    pub pool: usize,
}

/// 合成のデータ根と索引。
pub struct CollectFixture {
    store: Arc<Store>,
    chunks: Arc<Snapshot>,
    units: Arc<evorag_index::unit::UnitIndex>,
    /// 今のセッション (どの単位の根拠も持たない)。
    current: Id,
}

fn turn_text(i: usize, chunks: usize) -> String {
    (0..chunks)
        .map(|c| {
            let t = TOPICS[(i + c) % TOPICS.len()];
            format!(
                "{t}について {} 回目の話です。条件は {} と {} です。",
                i / TOPICS.len(),
                (i + c) % 97,
                c
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl CollectFixture {
    /// `root` に、ターン `turns` 件 (1 ターンにチャンク `chunks_per_turn` 件) と単位 `units` 件の v0.6 の根を作る。
    ///
    /// # Panics
    /// 根や索引を作れないとき (ベンチマークの準備の失敗)。
    #[must_use]
    pub fn build(root: &Path, turns: usize, chunks_per_turn: usize, units: usize) -> Self {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let ids: Arc<dyn IdGen> = Arc::new(UuidV7Gen::new(clock.clone()));
        let (kinds, plan) = evorag_memory::v06_root();
        let (store, _) = Store::open_with(
            OpenOptions {
                data_root: root.to_path_buf(),
                evorag_version: env!("CARGO_PKG_VERSION").into(),
                kinds,
                clock: clock.clone(),
                ids: ids.clone(),
                config_file: None,
            },
            plan,
        )
        .expect("open the bench root");
        let store = Arc::new(store);
        let (w, h) = Writer::new(store.clone()).expect("a writer");
        let thread = std::thread::spawn(move || w.run());
        let writes = Writes {
            clock: &*clock,
            ids: &*ids,
        };
        const PER_SESSION: usize = 50;
        let mut turn_ids: Vec<Id> = Vec::with_capacity(turns);
        let mut docs: Vec<DocInput> = Vec::with_capacity(turns * chunks_per_turn);
        let mut n = 0;
        while n < turns {
            let (sid, ops) = writes
                .create_session(&format!("会話 {}", n / PER_SESSION))
                .expect("a session");
            h.submit_wait(WriteRequest::conversation(ops))
                .expect("write");
            for _ in 0..PER_SESSION.min(turns - n) {
                let session = match store.read().expect("read").get(KIND_SESSION, sid) {
                    Ok(Some(Read::Ok(e))) => e,
                    _ => panic!("the session"),
                };
                let text = turn_text(n, chunks_per_turn);
                let (tid, mut ops) = writes.user_turn(&session, &text).expect("a turn");
                // チャンクは文ごと (1 ターンに `chunks_per_turn` 件)。
                let mut bodies = Vec::with_capacity(chunks_per_turn);
                let mut at = 0usize;
                for line in text.split('\n') {
                    bodies.push(ChunkBody {
                        turn: tid,
                        session: sid,
                        start: u32::try_from(at).unwrap_or(u32::MAX),
                        end: u32::try_from(at + line.len()).unwrap_or(u32::MAX),
                        rules: evorag_retrieval::chunk::CHUNK_RULES_VERSION,
                        src_rev: Some(0),
                    });
                    at += line.len() + 1;
                }
                let (made, mut chunk_ops) = writes.chunks(&[], &bodies).expect("chunks");
                for (cid, c) in &made {
                    docs.push(crate::recall::chunk_doc(*cid, c, &text));
                }
                ops.append(&mut chunk_ops);
                h.submit_wait(WriteRequest::conversation(ops))
                    .expect("write");
                turn_ids.push(tid);
                n += 1;
            }
        }
        // 単位 (直接書く。根拠は既存のターン)。
        let mut entries: Vec<evorag_index::unit::Entry> = Vec::with_capacity(units);
        let mut batch = Vec::new();
        for i in 0..units {
            let episode = i % 2 == 0;
            let entity = if i % 10 < 7 {
                "self".to_owned()
            } else {
                evorag_memory::normalize_v1(ENTITIES[i % ENTITIES.len()])
            };
            let day = format!("202{}-{:02}-{:02}", 5 + i % 2, 1 + i % 12, 1 + i % 28);
            let when = Some(UnitWhen {
                from: Some(day.clone()),
                to: None,
                basis: WhenBasis::Stated,
            });
            let turn = turn_ids[i % turn_ids.len()];
            let body = UnitBody {
                layer: if episode {
                    UnitLayer::Episode
                } else {
                    UnitLayer::World
                },
                entity,
                aspect: ASPECTS[i % ASPECTS.len()].to_owned(),
                free: true,
                value: format!("{} の {} 番", TOPICS[i % TOPICS.len()], i),
                vk: format!("{i:064x}"),
                norm: 1,
                when: when.clone(),
                tense: UnitTense::Past,
                state: (!episode).then_some(UnitState::Live),
                against: None,
                by: None,
                state_at: None,
                private: false,
                pinned: false,
                anchors: vec![Anchor {
                    turn,
                    rev: 0,
                    start: 0,
                    end: 10,
                    s_start: 0,
                    s_end: 10,
                    kind: AnchorKind::Said,
                    when,
                }],
            };
            let id = ids.next_id();
            let text = evorag_memory::unit_index::entry_text(&body).unwrap_or_default();
            entries.push(evorag_index::unit::Entry {
                unit: id,
                terms: evorag_retrieval::normalize::units(&text)
                    .into_iter()
                    .map(|u| u.term)
                    .collect(),
                vector: None,
            });
            batch.extend(evorag_memory::unit_ops(id, clock.now(), &body, None).expect("unit ops"));
            if batch.len() > 2_000 {
                h.submit_wait(evorag_memory::units_request(std::mem::take(&mut batch)))
                    .expect("write");
            }
        }
        if !batch.is_empty() {
            h.submit_wait(evorag_memory::units_request(batch))
                .expect("write");
        }
        let (current, ops) = writes.create_session("今の会話").expect("a session");
        h.submit_wait(WriteRequest::conversation(ops))
            .expect("write");
        h.shutdown();
        let _ = thread.join();
        let (index, _) = evorag_index::unit::UnitIndex::open(
            &crate::ledgers::unit_index::dir(root),
            crate::ledgers::unit_index::versions(),
        )
        .expect("the unit index");
        index
            .publish("bench", None, &entries)
            .expect("a generation");
        Self {
            store,
            chunks: Arc::new(Snapshot::in_memory(&docs)),
            units: Arc::new(index),
            current,
        }
    }

    /// 問い `query` で 1 回収集する。`date` は問いの日付の範囲、`entity` は問いの名前の entity (正規化 v1 の前)。
    ///
    /// # Panics
    /// 単位の索引の世代が無いとき。
    #[must_use]
    pub fn collect(
        &self,
        query: &str,
        date: Option<(&str, &str)>,
        entity: Option<&str>,
    ) -> CollectTime {
        let lang = PromptLanguage::Ja;
        let started = Instant::now();
        let current = self.current;
        let r = evorag_retrieval::recall::recall(
            &self.chunks,
            query,
            None,
            &|d| d.session == current,
            &evorag_retrieval::recall::RecallConfig::default(),
        );
        let hits = crate::recall::turn_hits(&self.store, &r.candidates, current, lang);
        std::hint::black_box(hits);
        let base = started.elapsed();
        let g = self.units.current().expect("a generation");
        let found = crate::recall::unit_candidates_in(
            &self.store,
            &g,
            &|_| true,
            query,
            None,
            current,
            lang,
            None,
        );
        let ranked = found.map(|f| f.ranked).unwrap_or_default();
        let entity = entity.map(|e| {
            evorag_memory::unit_index::QueryEntity::Named(vec![evorag_memory::normalize_v1(e)])
        });
        let pool = match self.store.read() {
            Ok(rtx) => {
                let gate = crate::recall::UnitGate::load(&rtx, lang);
                let ask = crate::enumerate::Ask {
                    date,
                    entity: entity.as_ref(),
                    index_hits: &ranked,
                    organize: self.store.is_v06_root(),
                };
                crate::enumerate::collect(&rtx, &gate, &ask)
            }
            Err(_) => crate::enumerate::Pool::default(),
        };
        let top =
            crate::enumerate::prerank(&pool, query, &[], evorag_retrieval::enum_calibrate::PRERANK);
        std::hint::black_box(top);
        let total = started.elapsed();
        CollectTime {
            total,
            added: total - base,
            pool: pool.units.len(),
        }
    }
}
