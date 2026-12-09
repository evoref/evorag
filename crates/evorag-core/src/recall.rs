//! 以前の会話を引いて文脈に添える (05 §3〜§5)。v0.1 は語彙の索引だけ。
//!
//! - 索引の更新: ターンを書いたら足し、セッションを消したら除く。起動時に DB と突き合わせ、
//!   足りないものを足し、DB に無いものを除く (索引が読めなければ DB から作り直す)。
//! - 応答の前: 今の発話で引き (今のセッションのターンは直近の会話に入るので除く)、選んだターンを
//!   その往復の相手と一緒に、セッションごとに 1 つの出典にまとめる (§3.4 の多様性)。
//! - 出典は「信頼しない引用」の枠に入れ、今の発話の直前に置く (次のターンでは外す、§4.1)。枠の区切りに
//!   は要求ごとの乱数の並びを含め、本文に同じ並びがあれば除く (§4.3)。予算は 800 トークン (n_ctx が
//!   小さければ半分、§4.1。`context::frame_budgets`)。
//! - 区切りの鍵 (04 §5.5、v0.5 の根) は、区切りのすべての往復を引くためだけに使う。当たったら区切りの往復の原文を
//!   添える (鍵は添えない、OQ-36 の 7)。項目は区切りの ID で、セッションに結び付けない値で入れ、今のセッションの
//!   区切りの項目は候補を集める段階で除く ([`CurrentOnly`])。
//! - 単位の鍵 (04 §5.5) は、根拠の往復を引くためだけに使う。当たったら、今の単位を読み直し (private になった
//!   単位の鍵は、索引に残っていても使わない、05 §3.2)、根拠の往復の原文を添える (鍵は添えない、OQ-36 の 7)。
//! - 出典の番号は、セッションの中の通し番号 (§5.1)。

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;

use evorag_index::lex::{LexIndex, Opened};
use evorag_llm::LlmClient;
use evorag_memory::{
    ChunkBody, KIND_CHUNK, KIND_SEGMENT, KIND_SESSION, KIND_TURN, KIND_UNIT, REL_SEGMENT_SESSION,
    RecallDecision, RecallRecord, SegmentBody, Turn, TurnBody, TurnRole, TurnState, UnitBody,
};
use evorag_retrieval::doc_input;
use evorag_retrieval::recall::{Decision, RecallConfig, recall};
use evorag_store::{Read, Store};
use evorag_types::Id;

use crate::context::{TokenCache, estimate};
use crate::prompt::PromptLanguage;

/// 引用する 1 ターンの本文の上限 (文字)。
const EXCERPT_CHARS: usize = 400;

/// 想起の数値 (05 §3.8、OQ-51。S-17 の 1・7 で決めた)。`windows = false` は v0.3 の形 (最上位の 1 往復を
/// 400 文字で添える。評価で起点と比べるために残す)。
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RecallTuning {
    /// 往復で選び、文の窓で詰める (v0.4、05 §3.4)。`false` なら v0.3 の形。
    pub windows: bool,
    /// 2 件目以降の下限の位置: しきい値から帯の下限へ向けた割合 (0 ならしきい値、1 なら帯の下限)。
    pub floor: f64,
    /// 添える往復の上限。
    pub max_exchanges: usize,
    /// 想起の予算 (トークン。n_ctx が小さいときは今と同じ比で減らす)。
    pub budget: usize,
    /// 先読みが当たらなかったとき・先読みが無いときの予算 (トークン。05 §3.8 の 5)。
    pub small_budget: usize,
    /// 窓に足す前後の文の数。
    pub window: usize,
    /// 1 ターンの中で中心にする当たった文の数。
    pub hits_per_turn: usize,
    /// これ以下の長さ (文字) のターンは、窓にせず全文を添える。
    pub short_chars: usize,
    /// 1 ターンの引用の上限 (文字)。
    pub turn_chars: usize,
    /// 件数・合計・一覧の意図がある問いで、候補と予算を広げる (S-17 の 7)。
    pub count_widen: bool,
    /// 広げるときのリランクの往復の数。
    pub count_top: usize,
    /// 広げるときの添える往復の上限。
    pub count_max: usize,
    /// 広げるときの予算。
    pub count_budget: usize,
}

impl Default for RecallTuning {
    fn default() -> Self {
        Self {
            windows: true,
            floor: 0.5,
            max_exchanges: 4,
            budget: 800,
            window: 1,
            hits_per_turn: 2,
            short_chars: 300,
            small_budget: 800,
            turn_chars: 700,
            count_widen: true,
            count_top: 10,
            count_max: 8,
            count_budget: 1200,
        }
    }
}

static TUNING: std::sync::RwLock<Option<RecallTuning>> = std::sync::RwLock::new(None);

/// 評価のため: 想起の数値を差し替える (プロセス全体)。
#[doc(hidden)]
pub fn set_tuning(t: RecallTuning) {
    *TUNING.write().unwrap_or_else(|e| e.into_inner()) = Some(t);
}

fn tuning() -> RecallTuning {
    TUNING
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .unwrap_or_default()
}

/// 想起の作りの版 (観測値の `versions`、05 §3.6)。選び方・窓・予算を変えたら上げる。
/// 0.5.0: 検索の鍵を、ノートと事実から区切りと単位に替えた。
/// 0.6.0: 候補に単位の索引・話題の見出しの鍵・別名の鍵を足し、優先度で詰める順を変えた。
pub(crate) const RECALL_VERSION: &str = "0.6.0";

/// 索引の置き場所 (05 §2.3)。v0.2 はチャンクを単位にした `chunk-lex/`。
pub fn index_dir(data_root: &std::path::Path) -> std::path::PathBuf {
    data_root.join("index").join("memory").join("chunk-lex")
}

/// 索引を開く。開けなければ `None` (想起は Skip になる)。v0.1 の索引 (`lex/`) は使わないので消す
/// (05 §2.3。v0.1.2 に戻すと、v0.1.2 が作り直す)。
pub fn open_index(data_root: &std::path::Path) -> (Option<Arc<LexIndex>>, bool) {
    let old = data_root.join("index").join("memory").join("lex");
    if old.is_dir() {
        let _ = std::fs::remove_dir_all(&old);
    }
    match LexIndex::open(
        &index_dir(data_root),
        evorag_retrieval::normalize::RULES_VERSION,
    ) {
        Ok((ix, opened)) => (Some(Arc::new(ix)), opened != Opened::Ok),
        Err(_) => (None, false),
    }
}

/// 索引に入れるターンか (本文があり、失敗していない)。
pub(crate) fn indexable(b: &TurnBody) -> bool {
    !b.text.trim().is_empty() && b.state != TurnState::Failed && b.role != TurnRole::System
}

/// ターンの本文 (改訂の番号 `rev`) から、チャンクの本体を作る (05 §2.4)。作ったときの改訂の番号を `src_rev` に
/// 持つ (03 §3.3)。
pub(crate) fn chunk_bodies(turn: Id, rev: u32, b: &TurnBody) -> Vec<ChunkBody> {
    evorag_retrieval::chunk::split(&b.text)
        .into_iter()
        .map(|s| ChunkBody {
            turn,
            session: b.session,
            start: s.start as u32,
            end: s.end as u32,
            rules: evorag_retrieval::chunk::CHUNK_RULES_VERSION,
            src_rev: Some(rev),
        })
        .collect()
}

/// チャンクを索引の 1 件にする。
pub(crate) fn chunk_doc(id: Id, c: &ChunkBody, text: &str) -> evorag_index::lex::DocInput {
    let span = evorag_retrieval::chunk::Span {
        start: c.start as usize,
        end: c.end as usize,
    };
    doc_input(id, c.session, &evorag_retrieval::chunk::slice(text, span))
}

/// 区切りの鍵の項目のセッション (04 §5.5)。鍵の項目はセッションに結び付けないので、どのセッションにも属さない
/// 値で語彙とベクトルの索引に入れる。今のセッションの区切りの項目は、候補を集める段階で除く ([`CurrentOnly`])。
pub(crate) const SEGMENT_KEY_SESSION: Id =
    Id::from_bytes([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);

/// 区切りの鍵を語彙の索引の項目にする (鍵ごとに 1 件。ID は区切りの ID、04 §5.5)。
pub(crate) fn segment_docs<'k>(
    segment: Id,
    keys: impl IntoIterator<Item = &'k str>,
) -> Vec<evorag_index::lex::DocInput> {
    keys.into_iter()
        .map(|k| doc_input(segment, SEGMENT_KEY_SESSION, k))
        .collect()
}

/// 索引の項目が区切りの鍵か。
pub(crate) fn is_segment_key(d: &evorag_index::lex::Doc) -> bool {
    d.session == SEGMENT_KEY_SESSION
}

/// 単位の鍵の項目のセッション (04 §5.5)。単位の根拠は複数のセッションにまたがるので、鍵はどのセッションにも属さ
/// ない値で語彙の索引に入れる。区切りの鍵の値とは分ける (それぞれの手順が、ほかの鍵の項目を除かないため)。
/// 今のセッションのターンは、当たりをターンに直すときに除く ([`hit_turns`])。
pub(crate) const UNIT_KEY_SESSION: Id =
    Id::from_bytes([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2]);

/// 単位の鍵を語彙の索引の項目にする (単位 1 つに 1 件。ID は単位の ID、04 §5.5)。
pub(crate) fn unit_doc(k: &evorag_memory::unit_keys::UnitKey) -> evorag_index::lex::DocInput {
    doc_input(k.unit, UNIT_KEY_SESSION, &k.text)
}

/// 索引の項目が単位の鍵か。
pub(crate) fn is_unit_key(d: &evorag_index::lex::Doc) -> bool {
    d.session == UNIT_KEY_SESSION
}

/// 話題の見出しの鍵の項目のセッション (04 §5.7 の「使い方」、v0.6)。見出しは群の単位の根拠の往復を指し、複数の
/// セッションにまたがるので、どのセッションにも属さない値で語彙の索引に入れる (区切りの鍵・単位の鍵の値と分ける)。
pub(crate) const TITLE_KEY_SESSION: Id =
    Id::from_bytes([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3]);

/// 見出しを語彙の索引の項目にする (群 1 つに 1 件。ID は群の ID、04 §5.7)。
pub(crate) fn title_doc(topic: Id, title: &str) -> evorag_index::lex::DocInput {
    doc_input(topic, TITLE_KEY_SESSION, title)
}

/// 索引の項目が話題の見出しの鍵か。
pub(crate) fn is_title_key(d: &evorag_index::lex::Doc) -> bool {
    d.session == TITLE_KEY_SESSION
}

/// セッションに結び付けない索引の項目のうち、今のセッション `current` の往復だけを指すもの。想起の候補を集める
/// 段階で除く (今のセッションのターンを添えないのと同じ、04 §5.5、05 §3.2)。
struct CurrentOnly {
    session: Id,
    /// 今のセッションの区切り (の鍵の ID)。
    segments: HashSet<Id>,
}

impl CurrentOnly {
    fn of(store: &Store, current: Id) -> Self {
        Self {
            session: current,
            segments: current_segments(store, current),
        }
    }

    /// 語彙の索引の項目を除くか。
    fn skips(&self, d: &evorag_index::lex::Doc) -> bool {
        d.session == self.session || (is_segment_key(d) && self.segments.contains(&d.id))
    }

    /// ベクトルの索引の行を除くか。
    fn skips_row(&self, row: &evorag_index::vec::VecRow) -> bool {
        row.session == self.session
            || (row.session == SEGMENT_KEY_SESSION && self.segments.contains(&row.id))
    }
}

/// セッション `current` の区切り (v0.5 の根。区切りの無い根では空)。
fn current_segments(store: &Store, current: Id) -> HashSet<Id> {
    store
        .read()
        .ok()
        .and_then(|r| r.links_to(current, REL_SEGMENT_SESSION).ok())
        .map(|v| v.into_iter().map(|(id, _)| id).collect())
        .unwrap_or_default()
}

/// 索引の当たり (チャンク・区切りの鍵・単位の鍵) が指すターン。区切りの鍵は、区切りのすべての往復の発話のターンの
/// うち読めるもの (今のセッションの区切りは無し、04 §5.5)。単位の鍵は、今の状態で鍵を持つ単位の根拠のターンの
/// うち、今のセッション `current` に無いもの (新しい順、04 §5.5、05 §3.2)。
/// 単位の鍵の当たりで、単位が private かを決める材料 (04 §5.5・§7.5)。記録の印だけでなく、今の指示の集合でも
/// 確かめる (指示を足してから導き直すまでの間に、private にした単位の鍵を使わないため)。
pub(crate) enum UnitGate {
    /// 指示を読めない (単位の鍵の当たりを使わない)。
    Unreadable,
    /// 解かれていない private の指示が無い (記録の印で決める)。
    Plain,
    Directives(Box<crate::masking::UnitPrivacy>),
}

impl UnitGate {
    pub(crate) fn load(rtx: &evorag_store::ReadTxn<'_>, lang: PromptLanguage) -> Self {
        match crate::masking::UnitPrivacy::load(rtx, lang) {
            Ok(Some(p)) => Self::Directives(Box::new(p)),
            Ok(None) => Self::Plain,
            Err(()) => Self::Unreadable,
        }
    }

    pub(crate) fn private(&self, id: Id, body: &UnitBody) -> bool {
        match self {
            Self::Unreadable => true,
            Self::Plain => body.private,
            Self::Directives(p) => p.is_private(id, body),
        }
    }
}

fn hit_turns(rtx: &evorag_store::ReadTxn<'_>, id: Id, current: Id, gate: &UnitGate) -> Vec<Id> {
    if let Ok(Some(Read::Ok(e))) = rtx.get(KIND_CHUNK, id) {
        return e
            .body_as::<ChunkBody>()
            .map(|c| vec![c.turn])
            .unwrap_or_default();
    }
    if let Ok(Some(Read::Ok(e))) = rtx.get(KIND_SEGMENT, id) {
        // 消したセッションの区切りは DB に無い (05 §3.2 の「DB に無い記録」)。往復の発話のターンが見えなくなっても
        // 区切りは変わらないので、読めるターンだけを指す。
        return e
            .body_as::<SegmentBody>()
            .ok()
            .filter(|s| s.session != current)
            .map(|s| {
                s.pairs
                    .into_iter()
                    .filter(|t| matches!(rtx.get(KIND_TURN, *t), Ok(Some(Read::Ok(_)))))
                    .collect()
            })
            .unwrap_or_default();
    }
    if let Ok(Some(Read::Ok(_))) = rtx.get(evorag_memory::KIND_TOPIC, id) {
        return title_turns(rtx, id, current, gate);
    }
    if let Ok(Some(Read::Ok(e))) = rtx.get(KIND_UNIT, id) {
        // 単位を読み直し、今も鍵を持つ (private でない・範囲の中) ときだけ指す (04 §5.5。索引から除くまでの間に
        // private になった・状態が変わった単位の鍵を使わない)。消した単位は DB に無い。
        return e
            .body_as::<UnitBody>()
            .ok()
            .filter(|b| !gate.private(id, b))
            .and_then(|b| {
                evorag_memory::unit_keys::unit_key(id, &b, evorag_memory::b3::Dictionary::bundled())
            })
            .map(|k| {
                k.turns
                    .into_iter()
                    .filter(|t| match rtx.get(KIND_TURN, *t) {
                        Ok(Some(Read::Ok(e))) => {
                            e.body_as::<TurnBody>().is_ok_and(|b| b.session != current)
                        }
                        _ => false,
                    })
                    .collect()
            })
            .unwrap_or_default();
    }
    Vec::new()
}

/// 見出しの鍵の当たり (群の ID) が指すターン (04 §5.7 の「使い方」): 使う見出しの台帳の `picks` の単位 (空なら群の
/// 核の単位) の根拠のターンのうち、今のセッション `current` に無いもの。問いのたびに、使う見出しの台帳がまだあり、
/// `lines` の単位と指す単位がまだあって private でないことを確かめる (索引から除くまでの間に、忘れた・private に
/// した見出しを使わないため)。
fn title_turns(
    rtx: &evorag_store::ReadTxn<'_>,
    topic: Id,
    current: Id,
    gate: &UnitGate,
) -> Vec<Id> {
    let Ok(Some(Read::Ok(e))) = rtx.get(evorag_memory::KIND_TOPIC, topic) else {
        return Vec::new();
    };
    let Ok(body) = e.body_as::<evorag_memory::TopicBody>() else {
        return Vec::new();
    };
    let Some((_, title)) = crate::organize::chosen_title(rtx, topic) else {
        return Vec::new();
    };
    let live = |u: Id| -> Option<UnitBody> {
        match rtx.get(KIND_UNIT, u) {
            Ok(Some(Read::Ok(e))) => e.body_as::<UnitBody>().ok().filter(|b| !gate.private(u, b)),
            _ => None,
        }
    };
    if title.inputs.lines.iter().any(|l| live(l.unit).is_none()) {
        return Vec::new();
    }
    let picks: Vec<Id> = title
        .output
        .picks
        .iter()
        .filter(|u| body.units.contains(u))
        .copied()
        .collect();
    let targets = if picks.is_empty() { body.core } else { picks };
    let mut out: Vec<Id> = Vec::new();
    for u in targets {
        let Some(b) = live(u) else { continue };
        let mut turns: Vec<Id> = b.anchors.iter().map(|a| a.turn).collect();
        turns.sort();
        turns.dedup();
        for t in turns {
            let other = match rtx.get(KIND_TURN, t) {
                Ok(Some(Read::Ok(e))) => {
                    e.body_as::<TurnBody>().is_ok_and(|b| b.session != current)
                }
                _ => false,
            };
            if other && !out.contains(&t) {
                out.push(t);
            }
        }
    }
    out
}

/// 起動時の突き合わせの計画 (DB を読むだけ)。
#[derive(Default)]
pub(crate) struct SyncPlan {
    /// 元のターンが無い・区切り方の版が古いチャンク (消す)。
    pub delete: Vec<Id>,
    /// チャンクの無いターンの、新しいチャンク。
    pub create: Vec<ChunkBody>,
    /// 残すチャンクの、索引の 1 件。
    pub keep: Vec<evorag_index::lex::DocInput>,
    /// ターンの本文 (新しいチャンクの索引の 1 件を作るため)。
    pub texts: HashMap<Id, String>,
}

/// DB のターンとチャンクを突き合わせる (05 §2.3。古い版が消したターンのチャンクも、ここで片付ける)。
pub(crate) fn sync_plan(store: &Store) -> SyncPlan {
    let Ok(rtx) = store.read() else {
        return SyncPlan::default();
    };
    let mut turns: HashMap<Id, TurnBody> = HashMap::new();
    let mut revs: HashMap<Id, u32> = HashMap::new();
    let _ = rtx.for_each(KIND_TURN, |r| {
        if let Read::Ok(e) = r
            && let Ok(b) = e.body_as::<TurnBody>()
            && indexable(&b)
            && let Some(rev) = evorag_memory::turn_rev_checked(&e)
        {
            revs.insert(e.id, rev);
            turns.insert(e.id, b);
        }
        true
    });
    let mut chunks: Vec<(Id, ChunkBody)> = Vec::new();
    let _ = rtx.for_each(KIND_CHUNK, |r| {
        if let Read::Ok(e) = r
            && let Ok(b) = e.body_as::<ChunkBody>()
        {
            chunks.push((e.id, b));
        }
        true
    });
    drop(rtx);
    let mut plan = SyncPlan::default();
    let mut covered: HashSet<Id> = HashSet::new();
    for (id, c) in chunks {
        match turns.get(&c.turn) {
            // 伏せ字の前の本文から作ったチャンク (出典の改訂の番号が今と合わない) は使わずに作り直す
            // (04 §7.7 の 1)。
            Some(t)
                if c.rules == evorag_retrieval::chunk::CHUNK_RULES_VERSION
                    && revs.get(&c.turn) == Some(&c.src_rev()) =>
            {
                covered.insert(c.turn);
                plan.keep.push(chunk_doc(id, &c, &t.text));
            }
            _ => plan.delete.push(id),
        }
    }
    for (id, t) in &turns {
        if !covered.contains(id) {
            plan.create.extend(chunk_bodies(*id, revs[id], t));
        }
    }
    plan.texts = turns.into_iter().map(|(id, t)| (id, t.text)).collect();
    plan
}

/// 語彙の当たり (チャンク) を、ターンの当たりにまとめる。ターンの値は、そのチャンクの最も良い値
/// (05 §2.4。並びはチャンクの値の順なので、最初に出たものを残す)。
pub(crate) fn turn_hits(
    store: &Store,
    hits: &[evorag_retrieval::recall::Hit],
    current: Id,
    lang: PromptLanguage,
) -> Vec<evorag_retrieval::recall::Hit> {
    let Ok(rtx) = store.read() else {
        return Vec::new();
    };
    let gate = UnitGate::load(&rtx, lang);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for h in hits {
        for turn in hit_turns(&rtx, h.id, current, &gate) {
            if seen.insert(turn) {
                out.push(evorag_retrieval::recall::Hit { id: turn, ..*h });
            }
        }
    }
    out
}
/// 文脈に添えるもの。
#[derive(Clone)]
pub struct Attached {
    /// 今の発話の直前に置く引用の枠 (添えるものが無ければ `None`)。
    pub quote: Option<String>,
    /// 引用の枠の中身 (乱数の区切りを除く)。先読みの枠と同じかを比べる (05 §4.5)。
    pub body: String,
    pub attached: Vec<Id>,
    pub record: RecallRecord,
    /// 観測値 (05 §3.6): リランクの値、帯、縮退の理由。
    pub obs: RecallObs,
}

/// 想起の観測値 (応答のターンの `obs` に写す)。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecallObs {
    pub reranked: Vec<evorag_memory::Reranked>,
    pub reranker: Option<String>,
    pub threshold_version: Option<u32>,
    pub band: Vec<Id>,
    pub user_attached: Vec<Id>,
    pub degraded: Vec<String>,
    /// 候補の上位 (05 §3.6、v0.4)。
    pub candidates: Vec<evorag_memory::RecallCandidate>,
    /// 問いの分析の結果 (05 §3.1 の 5、v0.4)。
    pub query: Option<evorag_memory::QueryObs>,
    /// 引用に詰めた窓 (05 §3.8、v0.4)。
    pub packed: Option<evorag_memory::Packed>,
    /// 候補の段階で当たった単位 (05 §3.6、v0.6)。
    pub units: Vec<evorag_memory::UnitHit>,
    /// 応答の前の処理の時間 (05 §3.6、v0.6)。
    pub timing: Option<evorag_memory::TimingObs>,
    /// 列挙 (05 §3.9、v0.6)。列挙をしたときだけ。
    pub enumerate: Option<evorag_memory::EnumerateObs>,
    /// 候補に使った別名の鍵 (05 §3.6 の `alias_hits`、v0.6)。
    pub alias_hits: Vec<Id>,
    /// 優先度で詰める順を決めたとき、前へ動かした往復と優先度の版 (05 §3.6 の `packed` の `reordered`・
    /// `priority_version`、v0.6)。詰めた窓 (`packed`) に写す。
    pub priority: Option<(Vec<Id>, u32)>,
    /// 使った往復のしきい値と 2 件目の下限の出どころ (05 §3.6 の `recall_params`、v0.6)。段 1 の採用があるときだけ。
    pub recall_params: Option<evorag_memory::RecallParams>,
    /// 使っている段 1 の採用の記録 (`versions` の `adoption`、13 §8.3)。
    pub adoption: Option<Id>,
    /// 候補に使った単位の索引の世代の導出の指紋の頭 16 桁 (`versions` の `derive`、05 §3.6)。
    pub derive: Option<String>,
}

/// 観測値に残す導出の指紋の頭の桁数 (05 §3.6 の `versions`)。
const DERIVE_HEAD: usize = 16;

/// 観測値に残す候補の数 (05 §3.6)。
const CANDIDATES_OBS: usize = 30;

/// 観測値の時間 (ms)。
fn millis(d: std::time::Duration) -> u32 {
    u32::try_from(d.as_millis()).unwrap_or(u32::MAX)
}

/// 候補の並び (05 §3.3)。並びごとに、ターンと順位 (1 から) の列。
#[derive(Default)]
struct Lists {
    lex: Vec<(Id, u32)>,
    vec: Option<Vec<(Id, u32)>>,
    /// 単位の索引の語彙 (v0.6、05 §3.2)。1 つの単位が指すターンは、その単位の順位を持つ。
    unit_lex: Option<Vec<(Id, u32)>>,
    /// 単位の索引のベクトル (v0.6、05 §3.2)。
    unit_vec: Option<Vec<(Id, u32)>>,
    /// 別名の鍵 (v0.6、05 §3.2)。目当ての往復の発話のターンと順位。
    alias: Option<Vec<(Id, u32)>>,
}

/// 位置の順を順位にする (1 から)。
fn positions(ids: &[Id]) -> Vec<(Id, u32)> {
    ids.iter()
        .enumerate()
        .map(|(i, id)| (*id, u32::try_from(i + 1).unwrap_or(u32::MAX)))
        .collect()
}

impl Lists {
    /// 主の順位: 語彙とベクトルの RRF (05 §3.3 の 1。v0.5 と同じ)。
    fn main_order(&self) -> Vec<Id> {
        let mut lists: Vec<&[(Id, u32)]> = vec![&self.lex];
        lists.extend(self.vec.as_deref());
        rrf(&lists)
    }

    /// 単位の順位: 単位の索引の語彙・ベクトルと別名の鍵の RRF (05 §3.3 の 1、v0.6)。どれも無ければ空。
    fn unit_order(&self) -> Vec<Id> {
        let lists: Vec<&[(Id, u32)]> = [&self.unit_lex, &self.unit_vec, &self.alias]
            .into_iter()
            .filter_map(|l| l.as_deref())
            .collect();
        rrf(&lists)
    }
}

/// 単位の足しの最大の数 (05 §3.3 の 2、OQ-65 の 1)。
pub const UNIT_EXTRA: usize = 2;

/// リランクに回す往復 (05 §3.3 の 2): 主の順位の上位 `top` 往復に、単位の順位から、まだ無い往復を最大 `extra` 件
/// 後ろに足す。観測値の `candidates` の並び (主の順位の後に単位の順位、§3.6) も返す。
fn fused_exchanges(
    store: &Store,
    lists: &Lists,
    top: usize,
    extra: usize,
    lang: PromptLanguage,
    check: Option<&crate::ledgers::derive::UnitsCheck>,
) -> (Vec<Exchange>, Vec<Id>) {
    let main = lists.main_order();
    let units = lists.unit_order();
    let mut ex = exchanges(store, &main, top, lang, check);
    if extra > 0 && !units.is_empty() {
        let more = exchanges(store, &units, ex.len() + extra, lang, check);
        let added: Vec<Exchange> = more
            .into_iter()
            .filter(|x| !ex.iter().any(|e| e.rep == x.rep))
            .take(extra)
            .collect();
        ex.extend(added);
    }
    let mut order = main;
    order.extend(units);
    (ex, order)
}

/// 融合の順 `ranked` の上位を、往復の代表のターンにまとめ、並びごとの順位を添える (05 §3.6、v0.4。v0.6 から単位の
/// 索引の並び)。
fn candidate_obs(
    store: &Store,
    lists: &Lists,
    ranked: &[Id],
) -> Vec<evorag_memory::RecallCandidate> {
    let Ok(rtx) = store.read() else {
        return Vec::new();
    };
    let rank = |list: Option<&[(Id, u32)]>, id: Id| -> Option<u16> {
        list?
            .iter()
            .find(|x| x.0 == id)
            .and_then(|x| u16::try_from(x.1).ok())
    };
    let mut out: Vec<evorag_memory::RecallCandidate> = Vec::new();
    for id in ranked {
        if out.len() >= CANDIDATES_OBS {
            break;
        }
        let rep = match rtx.get(KIND_TURN, *id) {
            Ok(Some(Read::Ok(e))) => match e.body_as::<TurnBody>() {
                Ok(b) if b.role != TurnRole::User => b.reply_to.unwrap_or(*id),
                _ => *id,
            },
            _ => continue,
        };
        if out.iter().any(|c| c.id == rep) {
            continue;
        }
        out.push(evorag_memory::RecallCandidate {
            id: rep,
            lex: rank(Some(&lists.lex), *id),
            vec: rank(lists.vec.as_deref(), *id),
            unit_lex: rank(lists.unit_lex.as_deref(), *id),
            unit_vec: rank(lists.unit_vec.as_deref(), *id),
            alias: rank(lists.alias.as_deref(), *id),
        });
    }
    out
}

/// 単位の索引の当たり ([`unit_candidates`])。
pub(crate) struct UnitFound {
    /// 語彙で当たった単位の根拠のターンと、その単位の順位 (1 から)。
    turns: Vec<(Id, u32)>,
    /// ベクトルで当たった単位の根拠のターンと、その単位の順位 (ベクトルを引かなかったら `None`)。
    vec_turns: Option<Vec<(Id, u32)>>,
    /// 観測値の `units` (上位 30 件)。
    hits: Vec<evorag_memory::UnitHit>,
    /// 当たった単位の本体 (順位の順)。
    bodies: Vec<(Id, UnitBody)>,
    /// 当たった単位を、単位の索引の 2 つの並びの RRF で並べたもの (列挙の集め方の 1.、05 §3.9)。
    pub(crate) ranked: Vec<Id>,
}

/// 並び 1 つで残った単位 (ID、並びの順位、本体)。
type RankedUnit = (Id, u32, UnitBody);

/// 単位の索引の当たり (05 §3.2、v0.6): 語彙とベクトル (問いの埋め込み `qv` のモデルが世代のものと同じとき) で引いた
/// 単位を読み直し、無い・private・索引に入れない単位を除いて、根拠のターン (読めて今のセッション `current` に無い
/// もの、新しい順に 3 つまで) を、並びごとに単位の順位で並べる。使えないとき (世代が無い・導出の指紋が合わない、
/// 05 §2.5) は `None`。
fn unit_candidates(
    store: &Store,
    check: &crate::ledgers::derive::UnitsCheck,
    query: &str,
    previous: Option<&str>,
    current: Id,
    lang: PromptLanguage,
    qv: Option<(&str, &[f32])>,
) -> Option<UnitFound> {
    let g = check.unit_index()?;
    unit_candidates_in(
        store,
        g,
        &|r| check.unit_index_usable(r, g),
        query,
        previous,
        current,
        lang,
        qv,
    )
}

/// [`unit_candidates`] の本体。`usable` は、当たった単位を読み直すのと同じ読み取りで世代を使えるかを確かめる
/// (05 §2.5 の「使えるか」。ベンチマークは確かめを省く)。
#[allow(clippy::too_many_arguments)]
pub(crate) fn unit_candidates_in(
    store: &Store,
    g: &evorag_index::unit::Generation,
    usable: &dyn Fn(&evorag_store::ReadTxn<'_>) -> bool,
    query: &str,
    previous: Option<&str>,
    current: Id,
    lang: PromptLanguage,
    qv: Option<(&str, &[f32])>,
) -> Option<UnitFound> {
    let found = recall(
        g.snapshot(),
        query,
        previous,
        &|_| false,
        &RecallConfig::default(),
    );
    let lex_units: Vec<Id> = found.candidates.iter().map(|h| h.id).collect();
    let vec_units: Option<Vec<Id>> = qv.and_then(|(key, v)| {
        let rows = g.vectors().filter(|_| g.embed_key() == Some(key))?;
        Some(
            rows.search(v, CANDIDATES, &|_| false)
                .into_iter()
                .map(|(r, _)| r.id)
                .collect(),
        )
    });
    let rtx = store.read().ok()?;
    if !usable(&rtx) {
        return None;
    }
    let gate = UnitGate::load(&rtx, lang);
    // 単位を読み直して、使える単位の根拠のターンを求める (語彙とベクトルで同じ単位は 1 度だけ読む)。
    let mut usable: HashMap<Id, Option<(UnitBody, Vec<Id>)>> = HashMap::new();
    let mut read = |id: Id| -> Option<(UnitBody, Vec<Id>)> {
        usable
            .entry(id)
            .or_insert_with(|| {
                let Ok(Some(Read::Ok(e))) = rtx.get(KIND_UNIT, id) else {
                    return None;
                };
                let b = e.body_as::<UnitBody>().ok()?;
                if gate.private(id, &b) || evorag_memory::unit_index::entry_text(&b).is_none() {
                    return None;
                }
                let turns = evorag_memory::unit_index::anchor_turns(&b)
                    .into_iter()
                    .filter(|t| match rtx.get(KIND_TURN, *t) {
                        Ok(Some(Read::Ok(te))) => te
                            .body_as::<TurnBody>()
                            .is_ok_and(|tb| tb.session != current),
                        _ => false,
                    })
                    .take(evorag_memory::unit_index::ANCHOR_TURNS)
                    .collect();
                Some((b, turns))
            })
            .clone()
    };
    // 並び 1 つ: 残った単位の順 (1 から) と、根拠のターンの順位。
    let mut ranks = |units: &[Id]| -> (Vec<(Id, u32)>, Vec<RankedUnit>) {
        let mut turns: Vec<(Id, u32)> = Vec::new();
        let mut seen: HashSet<Id> = HashSet::new();
        let mut kept: Vec<(Id, u32, UnitBody)> = Vec::new();
        let mut rank: u32 = 0;
        for id in units {
            let Some((b, pointed)) = read(*id) else {
                continue;
            };
            rank += 1;
            for t in pointed {
                if seen.insert(t) {
                    turns.push((t, rank));
                }
            }
            kept.push((*id, rank, b));
        }
        (turns, kept)
    };
    let (turns, lex_kept) = ranks(&lex_units);
    let vec_found = vec_units.as_deref().map(&mut ranks);
    let mut hits: Vec<evorag_memory::UnitHit> = Vec::new();
    let mut bodies: Vec<(Id, UnitBody)> = Vec::new();
    for (id, rank, b) in &lex_kept {
        if hits.len() < CANDIDATES_OBS {
            hits.push(evorag_memory::UnitHit {
                id: *id,
                lex: u16::try_from(*rank).ok(),
                vec: None,
            });
        }
        bodies.push((*id, b.clone()));
    }
    if let Some((_, vec_kept)) = &vec_found {
        for (id, rank, b) in vec_kept {
            match hits.iter_mut().find(|h| h.id == *id) {
                Some(h) => h.vec = u16::try_from(*rank).ok(),
                None => {
                    if hits.len() < CANDIDATES_OBS {
                        hits.push(evorag_memory::UnitHit {
                            id: *id,
                            lex: None,
                            vec: u16::try_from(*rank).ok(),
                        });
                    }
                }
            }
            if !bodies.iter().any(|(u, _)| u == id) {
                bodies.push((*id, b.clone()));
            }
        }
    }
    let unit_ranks = |kept: &[RankedUnit]| -> Vec<(Id, u32)> {
        kept.iter().map(|(id, rank, _)| (*id, *rank)).collect()
    };
    let lex_ranks = unit_ranks(&lex_kept);
    let vec_ranks = vec_found
        .as_ref()
        .map(|(_, kept)| unit_ranks(kept))
        .unwrap_or_default();
    Some(UnitFound {
        turns,
        vec_turns: vec_found.map(|(t, _)| t),
        hits,
        bodies,
        ranked: rrf(&[&lex_ranks, &vec_ranks]),
    })
}

/// 応答の経路のリランクの使い方 (05 §3.4・§3.5)。
pub enum RerankMode {
    /// リランクしない。v0.1 の語彙の規則で選ぶ。値は縮退の理由 (`no_rerank`・`rerank_slow`)。
    Lexical(&'static str),
    /// リランクする。
    Use(RerankUse),
}

pub struct RerankUse {
    pub client: Arc<dyn LlmClient>,
    /// リランカーの model_key。
    pub key: String,
    /// 使えるしきい値・帯の下限・記録の版 (無ければ `no_threshold`)。
    pub threshold: Option<(f64, f64, u32)>,
    /// リランクする往復の数 (既定 6、点検の結果で減らす、§3.4)。
    pub top: usize,
    /// 単位の足しの数 (05 §3.3 の 2。点検のリランクの時間の見積もりが締切を超えるときは 0)。
    pub unit_extra: usize,
    /// リランクの結果のキャッシュ (05 §4.5)。
    pub cache: Arc<RerankCache>,
    /// 列挙の使い方 (05 §3.9、v0.6)。
    pub enumeration: Enumeration,
    /// 列挙の候補に決定論のつながりと話題の群を足すか (05 §3.9 の 2 の 4・5。`memory.organize`、v0.6 の根)。
    pub organize: bool,
    /// 学習の段 1 の値 (05 §3.10、v0.6)。採用が無い・学習を切っているときは `None`。
    pub learned: Option<LearnedRecall>,
}

/// 応答の経路で読んだ学習の段 1 の値 (05 §3.10)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LearnedRecall {
    /// 使っている段 1 の採用の記録。
    pub adoption: Id,
    /// しきい値と 2 件目の下限。較正の版が採用の後に変わった・守りの外のときは `None` (較正の値で動く)。
    pub values: Option<(f64, f64)>,
}

/// 列挙の使い方 (05 §3.9 の 1・13)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Enumeration {
    /// 列挙しない根 (v0.5 の根)。縮退の理由も足さない。
    Off,
    /// 列挙用のしきい値が無い・較正に落ちた (`no_enum_threshold`)。
    NoThreshold,
    /// 往復と単位のリランクが締切に収まらない (`enum_slow`)。
    Slow,
    /// 列挙する。`units` はリランクに回す単位の数。
    Use {
        threshold: f64,
        version: u32,
        units: usize,
    },
}

/// 点検で測った「往復 10 件 + 単位 30 件」のリランクの時間から、リランクに回す単位の数 (05 §3.9 の 13)。締切以下なら
/// 30 件、超えたら文書の数の比で見積もった 15 件の時間が締切以下なら 15 件、それも超えたら `None` (`enum_slow`)。
/// 測っていなければ 30 件。
pub(crate) fn enum_units(ms: Option<u32>) -> Option<usize> {
    let deadline = RERANK_DEADLINE.as_millis() as f64;
    let full = evorag_retrieval::enum_calibrate::PRERANK;
    match ms {
        None => Some(full),
        Some(ms) if f64::from(ms) <= deadline => Some(full),
        Some(ms) if f64::from(ms) * 25.0 / 40.0 <= deadline => Some(full / 2),
        Some(_) => None,
    }
}

/// 単位の足しの数 (05 §3.3 の 2、OQ-65 の 2)。点検で測った往復 6 件のリランクの時間を件数の比で延ばした、`top` 件に
/// 足した後の見積もりが締切以下なら [`UNIT_EXTRA`]、超えるなら 0。測っていなければ足す。
pub(crate) fn unit_extra(top: usize, rerank6_ms: Option<u32>) -> usize {
    let deadline = RERANK_DEADLINE.as_millis() as f64;
    match rerank6_ms {
        Some(ms) if f64::from(ms) / 6.0 * (top + UNIT_EXTRA) as f64 > deadline => 0,
        _ => UNIT_EXTRA,
    }
}

/// リランクの締切 (05 §3.4)。
pub const RERANK_DEADLINE: std::time::Duration = std::time::Duration::from_millis(400);
/// 帯に出す往復の上限 (05 §3.4)。
const BAND_MAX: usize = 3;
/// リランカーに渡す往復の、発話と応答の長さの上限 (文字。入力の上限 512 トークンに収める、§3.3)。
const RERANK_USER_CHARS: usize = 400;
const RERANK_ANSWER_CHARS: usize = 800;

fn nonce() -> String {
    // 要求ごとに変わる乱数の並び (標準ライブラリの乱数の種を使う)。
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    );
    format!("{:016x}", h.finish())
}

fn excerpt(text: &str, nonce: &str) -> String {
    let t = text.replace(nonce, "");
    let mut out: String = t.chars().take(EXCERPT_CHARS).collect();
    if t.chars().count() > EXCERPT_CHARS {
        out.push('…');
    }
    out
}

fn head(text: &str, n: usize) -> String {
    text.chars().take(n).collect()
}

/// 出典 1 つ (同じセッションの選んだターンと、その往復の相手)。
struct Source {
    session: Id,
    title: String,
    turns: Vec<Turn>,
}

fn role_label(lang: PromptLanguage, role: TurnRole) -> &'static str {
    match (lang, role) {
        (PromptLanguage::Ja, TurnRole::User) => "利用者",
        (PromptLanguage::Ja, _) => "アシスタント",
        (PromptLanguage::En, TurnRole::User) => "User",
        (PromptLanguage::En, _) => "Assistant",
    }
}

fn render_source(lang: PromptLanguage, n: usize, s: &Source, nonce: &str) -> String {
    let at = s
        .turns
        .first()
        .map(|t| crate::localtime::datetime(t.envelope.created_at.as_millis()))
        .unwrap_or_default();
    let title = s.title.replace(nonce, "");
    let mut out = match lang {
        PromptLanguage::Ja => format!("[{n}] {at} セッション「{title}」\n"),
        PromptLanguage::En => format!("[{n}] {at} session \"{title}\"\n"),
    };
    for t in &s.turns {
        out.push_str(role_label(lang, t.body.role));
        out.push_str(": ");
        out.push_str(&excerpt(&t.body.text, nonce));
        out.push('\n');
    }
    out
}

/// 往復の相手: 発話なら、その最後の完了した応答。応答なら、その発話。
fn partner(turns: &[Turn], id: Id, b: &TurnBody) -> Option<Id> {
    match b.role {
        TurnRole::User => turns
            .iter()
            .rev()
            .find(|t| t.body.reply_to == Some(id) && t.body.state != TurnState::Failed)
            .map(|t| t.envelope.id),
        _ => b.reply_to,
    }
}

/// 選んだターンを、その往復の相手と一緒に、セッションごとの出典にまとめる (スコアの順)。本文には `[非表示]` の
/// 置き換えを当てる (04 §7.5、05 §3.4)。
fn sources(store: &Store, hits: &[Id], lang: PromptLanguage) -> Vec<Source> {
    let Ok(rtx) = store.read() else {
        return Vec::new();
    };
    // 伏せる値を確かめられなければ、今回は添えない (帯・詳細にも出さない、04 §7.5)。
    let Some(hide) = crate::masking::Hide::load(&rtx, lang) else {
        return Vec::new();
    };
    let mut order: Vec<Id> = Vec::new();
    let mut picked: HashMap<Id, HashSet<Id>> = HashMap::new();
    let mut session_turns: HashMap<Id, Vec<Turn>> = HashMap::new();
    for id in hits {
        let Ok(Some(Read::Ok(e))) = rtx.get(KIND_TURN, *id) else {
            continue;
        };
        // 忘れるの指示と合わないターンは添えない・帯に出さない (04 §7.2)。
        if hide.excluded(&e) {
            continue;
        }
        let Ok(b) = e.body_as::<TurnBody>() else {
            continue;
        };
        let turns = session_turns
            .entry(b.session)
            .or_insert_with(|| evorag_memory::session_turns(&rtx, b.session).unwrap_or_default());
        let set = picked.entry(b.session).or_default();
        if set.is_empty() {
            order.push(b.session);
        }
        set.insert(*id);
        set.extend(partner(turns, *id, &b));
    }
    order
        .into_iter()
        .map(|sid| {
            let title = evorag_memory::load_session(&rtx, sid)
                .map(|s| s.body.title)
                .unwrap_or_default();
            let set = &picked[&sid];
            let mut turns: Vec<Turn> = session_turns
                .remove(&sid)
                .unwrap_or_default()
                .into_iter()
                .filter(|t| set.contains(&t.envelope.id) && !hide.excluded(&t.envelope))
                .collect();
            hide.apply(&rtx, &mut turns);
            Source {
                session: sid,
                title,
                turns,
            }
        })
        .collect()
}

/// 1 つの往復 (05 §3.3)。
struct Exchange {
    /// 代表のターン (利用者の発話。発話の無い往復は、そのターン)。
    rep: Id,
    session: Id,
    /// セッションの中の代表のターンの位置 (帯で隣り合う往復を見分ける)。
    pos: usize,
    turns: Vec<Turn>,
}

/// 語彙の上位のターンを往復にまとめ、上位 `limit` 往復にする (05 §3.3 の 2)。本文には `[非表示]` の置き換えを
/// 当てる (リランクの要求にも private の値を送らない、04 §7.5)。
fn exchanges(
    store: &Store,
    ranked: &[Id],
    limit: usize,
    lang: PromptLanguage,
    check: Option<&crate::ledgers::derive::UnitsCheck>,
) -> Vec<Exchange> {
    let Ok(rtx) = store.read() else {
        return Vec::new();
    };
    // 伏せる値を確かめられなければ、リランクにも送らない (今回は添えない)。
    let Some(hide) = crate::masking::Hide::load_for_recall(&rtx, lang, check) else {
        return Vec::new();
    };
    let mut session_turns: HashMap<Id, Vec<Turn>> = HashMap::new();
    let mut out: Vec<Exchange> = Vec::new();
    for id in ranked {
        if out.len() >= limit {
            break;
        }
        let Ok(Some(Read::Ok(e))) = rtx.get(KIND_TURN, *id) else {
            continue;
        };
        // 忘れるの指示と合わないターンは、リランクにも送らない (04 §7.2)。
        if hide.excluded(&e) {
            continue;
        }
        let Ok(b) = e.body_as::<TurnBody>() else {
            continue;
        };
        let turns = session_turns
            .entry(b.session)
            .or_insert_with(|| evorag_memory::session_turns(&rtx, b.session).unwrap_or_default());
        let other = partner(turns, *id, &b);
        let rep = match b.role {
            TurnRole::User => *id,
            _ => other.unwrap_or(*id),
        };
        // 後継の値がまだ単位になっていないかもしれない往復は、リランクにも帯にも出さない (04 §7.5)。
        if hide.unsettled(&rtx, rep, b.session) {
            continue;
        }
        if out.iter().any(|x| x.rep == rep) {
            continue;
        }
        let mut members: Vec<Turn> = turns
            .iter()
            .filter(|t| t.envelope.id == *id || Some(t.envelope.id) == other)
            .filter(|t| !hide.excluded(&t.envelope))
            .cloned()
            .collect();
        hide.apply(&rtx, &mut members);
        let pos = turns.iter().position(|t| t.envelope.id == rep).unwrap_or(0);
        out.push(Exchange {
            rep,
            session: b.session,
            pos,
            turns: members,
        });
    }
    out
}

/// リランカーに渡す往復の本文 (較正と同じ形、05 §3.7)。
fn exchange_text(lang: PromptLanguage, x: &Exchange) -> String {
    let pick = |role: TurnRole| {
        x.turns
            .iter()
            .find(|t| t.body.role == role)
            .map(|t| t.body.text.as_str())
            .unwrap_or("")
    };
    evorag_retrieval::calibrate::exchange_text(
        lang.as_str(),
        &head(pick(TurnRole::User), RERANK_USER_CHARS),
        &head(pick(TurnRole::Assistant), RERANK_ANSWER_CHARS),
    )
}

/// 帯の往復を選ぶ (05 §3.4): 最大 3 件、同じセッションの隣り合う往復を 2 つ以上出さない。
fn band(order: &[(usize, f32)], ex: &[Exchange], keep: impl Fn(usize, f32) -> bool) -> Vec<Id> {
    let mut picked: Vec<usize> = Vec::new();
    for &(i, s) in order {
        if picked.len() >= BAND_MAX {
            break;
        }
        if !keep(i, s) {
            continue;
        }
        let near = picked
            .iter()
            .any(|&j| ex[j].session == ex[i].session && ex[j].pos.abs_diff(ex[i].pos) <= 2);
        if !near {
            picked.push(i);
        }
    }
    picked.into_iter().map(|i| ex[i].rep).collect()
}

/// ベクトルの候補を引く用意 (05 §3.2)。埋め込みのモデルが使え、索引を作り直していないときだけ。
pub struct VectorQuery {
    pub client: Arc<dyn LlmClient>,
    /// 埋め込みのモデルの model_key (問いの埋め込みのキャッシュの鍵)。
    pub key: String,
    pub index: Arc<evorag_index::vec::VecIndex>,
    pub cache: Arc<QueryCache>,
}

/// 問いの埋め込みの締切 (05 §3.4)。
pub const EMBED_DEADLINE: std::time::Duration = std::time::Duration::from_millis(200);
/// 問いの埋め込みのキャッシュの長さ (05 §3.1 の 4)。
const QUERY_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(300);
/// 語彙とベクトルのそれぞれで集める候補の数 (05 §3.2)。
const CANDIDATES: usize = 50;
/// RRF の k (05 §3.3)。
const RRF_K: f64 = 60.0;

/// 問いの埋め込みのキャッシュ (同じ問いは 5 分の間使い回す。入力が止まったときに先に作る、05 §4.5)。
#[derive(Default)]
pub struct QueryCache(std::sync::Mutex<HashMap<CacheKey, (std::time::Instant, Vec<f32>)>>);

/// 問いの埋め込みのキャッシュの鍵 (埋め込みのモデルの model_key と、問いの本文)。
type CacheKey = (String, String);

impl QueryCache {
    pub fn get(&self, key: &str, text: &str) -> Option<Vec<f32>> {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        m.retain(|_, (t, _)| t.elapsed() < QUERY_CACHE_TTL);
        m.get(&(key.to_owned(), text.to_owned()))
            .map(|(_, v)| v.clone())
    }

    pub fn put(&self, key: &str, text: &str, v: Vec<f32>) {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        m.insert(
            (key.to_owned(), text.to_owned()),
            (std::time::Instant::now(), v),
        );
    }

    /// すべて捨てる (忘れるの後、04 §7.2 の「捨てるキャッシュ」)。
    pub(crate) fn clear(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// リランクの結果のキャッシュ (入力が止まったときに先に済ませた結果を、同じ発話を送ったときに使う、
/// 05 §4.5)。鍵はリランカーの model_key・問い・往復の本文で、候補が変われば使わない。保存しない。
#[derive(Default)]
pub struct RerankCache(std::sync::Mutex<Vec<(std::time::Instant, RerankKey, Vec<f32>)>>);

type RerankKey = (String, String, Vec<String>);

/// リランクの結果のキャッシュに残す数。
const RERANK_CACHE_MAX: usize = 8;

impl RerankCache {
    fn get(&self, key: &RerankKey) -> Option<Vec<f32>> {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        m.retain(|(t, _, _)| t.elapsed() < QUERY_CACHE_TTL);
        m.iter()
            .find(|(_, k, _)| k == key)
            .map(|(_, _, s)| s.clone())
    }

    fn put(&self, key: RerankKey, scores: Vec<f32>) {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        m.retain(|(_, k, _)| *k != key);
        if m.len() >= RERANK_CACHE_MAX {
            m.remove(0);
        }
        m.push((std::time::Instant::now(), key, scores));
    }

    /// すべて捨てる (忘れるの後、04 §7.2 の「捨てるキャッシュ」)。
    pub(crate) fn clear(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// リランクの要求が使えなかった訳 (05 §3.5 の `rerank_deadline`・`rerank_error`)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RerankFail {
    /// 締切に間に合わない。
    Deadline,
    /// 要求が失敗した (繋がらない、値の数が合わない)。
    Error,
}

/// 問い `query` で文書 `docs` をリランクする (キャッシュにあればそれ)。締切 `until` を過ぎたら
/// [`RerankFail::Deadline`]。値の数が合わない結果はキャッシュに残さない。
async fn rerank_cached(
    u: &RerankUse,
    query: &str,
    docs: Vec<String>,
    until: tokio::time::Instant,
) -> Result<Vec<f32>, RerankFail> {
    let key: RerankKey = (u.key.clone(), query.to_owned(), docs);
    if let Some(s) = u.cache.get(&key) {
        return Ok(s);
    }
    match tokio::time::timeout_at(until, u.client.rerank(query, &key.2)).await {
        Ok(Ok(s)) if s.len() == key.2.len() => {
            u.cache.put(key, s.clone());
            Ok(s)
        }
        Ok(_) => Err(RerankFail::Error),
        Err(_) => Err(RerankFail::Deadline),
    }
}

/// 問いの埋め込みとリランクの締切。応答の経路は 05 §3.4 の値。先に済ませる処理は利用者を待たせない
/// ので長くする (遅いサーバでも、送ったときにキャッシュから使えるように)。
#[derive(Debug, Clone, Copy)]
pub struct Deadlines {
    pub embed: std::time::Duration,
    pub rerank: std::time::Duration,
}

pub const RESPONSE_DEADLINES: Deadlines = Deadlines {
    embed: EMBED_DEADLINE,
    rerank: RERANK_DEADLINE,
};

pub const PRECOMPUTE_DEADLINES: Deadlines = Deadlines {
    embed: std::time::Duration::from_secs(5),
    rerank: std::time::Duration::from_secs(5),
};

/// 問いを埋め込む (キャッシュにあればそれ。締切を過ぎたら `None`)。
pub async fn embed_query(
    v: &VectorQuery,
    text: &str,
    deadline: std::time::Duration,
) -> Option<Vec<f32>> {
    if let Some(e) = v.cache.get(&v.key, text) {
        return Some(e);
    }
    let input = [text.to_owned()];
    match tokio::time::timeout(deadline, v.client.embed(&input)).await {
        Ok(Ok(mut out)) if out.len() == 1 && !out[0].is_empty() => {
            let e = out.pop()?;
            v.cache.put(&v.key, text, e.clone());
            Some(e)
        }
        _ => None,
    }
}

/// ベクトルの当たり (チャンク) を、ターンの順位にする (チャンクの最も良い順位をターンの順位にする)。
fn vector_turns(
    store: &Store,
    rows: &[(evorag_index::vec::VecRow, f32)],
    current: Id,
    lang: PromptLanguage,
) -> Vec<Id> {
    let Ok(rtx) = store.read() else {
        return Vec::new();
    };
    let gate = UnitGate::load(&rtx, lang);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (row, _) in rows {
        for turn in hit_turns(&rtx, row.id, current, &gate) {
            if seen.insert(turn) {
                out.push(turn);
            }
        }
    }
    out
}

/// 順位の列を RRF (k = 60) で 1 つにする (05 §3.3。値は混ぜない)。同点は新しいターンを先にする。順位は 1 から。
pub(crate) fn rrf(lists: &[&[(Id, u32)]]) -> Vec<Id> {
    let mut score: HashMap<Id, f64> = HashMap::new();
    for list in lists {
        for (id, rank) in *list {
            *score.entry(*id).or_default() += 1.0 / (RRF_K + f64::from(*rank));
        }
    }
    let mut out: Vec<(Id, f64)> = score.into_iter().collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then(b.0.cmp(&a.0)));
    out.into_iter().map(|(id, _)| id).collect()
}

/// 評価のため (09 §5.2 の検索の評価): リランクの前の順位 (語彙とベクトルの候補を RRF で合わせたもの) を、
/// 上位 `limit` 往復のターンの並びで返す。応答の経路 (`select_for`) と同じ部品で組み立てる。締切は設けない。
pub(crate) async fn eval_exchanges(
    store: &Store,
    index: Option<&LexIndex>,
    session: Id,
    query: &str,
    vectors: Option<&VectorQuery>,
    limit: usize,
    check: Option<&crate::ledgers::derive::UnitsCheck>,
) -> Vec<Vec<Id>> {
    let Some(index) = index else {
        return Vec::new();
    };
    let snap = index.snapshot();
    let current_only = CurrentOnly::of(store, session);
    let r = recall(
        &snap,
        query,
        None,
        &|d| current_only.skips(d),
        &RecallConfig::default(),
    );
    let mut lists = Lists {
        lex: positions(
            &turn_hits(store, &r.candidates, session, PromptLanguage::Ja)
                .iter()
                .map(|h| h.id)
                .collect::<Vec<_>>(),
        ),
        ..Lists::default()
    };
    let mut qv_kept: Option<(String, Vec<f32>)> = None;
    if let Some(v) = vectors
        && let Some(qv) = embed_query(v, query, std::time::Duration::from_secs(30)).await
    {
        let rows = v
            .index
            .snapshot()
            .search(&qv, CANDIDATES, &|row| current_only.skips_row(row));
        lists.vec = Some(positions(&vector_turns(
            store,
            &rows,
            session,
            PromptLanguage::Ja,
        )));
        qv_kept = Some((v.key.clone(), qv));
    }
    if let Some(c) = check
        && let Some(f) = unit_candidates(
            store,
            c,
            query,
            None,
            session,
            PromptLanguage::Ja,
            qv_kept.as_ref().map(|(k, v)| (k.as_str(), v.as_slice())),
        )
    {
        lists.unit_lex = Some(f.turns);
        lists.unit_vec = f.vec_turns;
    }
    // ID だけを返すので、置き換えの言語はどちらでもよい。応答の経路と同じく単位の足しを加える (締切は見ない)。
    fused_exchanges(store, &lists, limit, UNIT_EXTRA, PromptLanguage::Ja, check)
        .0
        .into_iter()
        .map(|x| x.turns.iter().map(|t| t.envelope.id).collect())
        .collect()
}

/// 自動で選んだ結果 (添えるターン、判定点、観測値)。
struct Selection {
    hits: Vec<Id>,
    decision: RecallDecision,
    obs: RecallObs,
    /// 引いた問い (追い質問なら直前の発話を足したもの)。窓の文の点数に使う。
    query: String,
    intent: evorag_retrieval::window::QueryIntent,
    /// 候補の段階で単位の索引で当たった単位 (単位の順位の順。private と索引に入れない単位を除いたもの)。当たった文の
    /// 決め方 (05 §3.8 の 2) と窓の日付 (§3.8 の 7) に使う。
    units: Vec<(Id, UnitBody)>,
    /// 列挙の結果 (05 §3.9、v0.6)。数える単位が 1 件以上のときだけ。
    enumerated: Option<crate::enumerate::Enumerated>,
}

/// セッションの `upto` までの発話の本文 (新しい順)。
fn user_texts(store: &Store, session: Id, upto: Id, lang: PromptLanguage) -> Vec<String> {
    user_texts_spoken(store, session, upto, lang).0
}

/// [`user_texts`] と、いちばん新しい発話の時点 (時刻と UTC からのずれ。問いの日付の範囲を解く、05 §3.1 の 6)。
fn user_texts_spoken(
    store: &Store,
    session: Id,
    upto: Id,
    lang: PromptLanguage,
) -> (Vec<String>, Option<evorag_memory::derive::dates::Spoken>) {
    let Ok(r) = store.read() else {
        return (Vec::new(), None);
    };
    let turns = evorag_memory::session_turns(&r, session).unwrap_or_default();
    // 忘れるの指示と合わない発話は、問いの本文 (語彙・埋め込み・リランクの問い) に使わない (04 §7.2)。確かめ
    // られなければ使わない。
    let hide = crate::masking::Hide::load(&r, lang);
    let users: Vec<&evorag_memory::Turn> = turns
        .iter()
        .rev()
        .filter(|t| t.body.role == TurnRole::User && t.envelope.id <= upto)
        .filter(|t| hide.as_ref().is_some_and(|h| !h.excluded(&t.envelope)))
        .collect();
    let spoken = users.first().map(|t| evorag_memory::derive::dates::Spoken {
        at: t.envelope.created_at,
        offset_minutes: t.body.obs.as_ref().and_then(|o| o.tz_offset),
    });
    (users.iter().map(|t| t.body.text.clone()).collect(), spoken)
}

/// 問いの分析の足しの結果 (05 §3.1 の 6)。列挙 (§3.9) の副索引が使う。
#[derive(Default)]
struct Asked {
    date: Option<(String, String)>,
    entity: Option<evorag_memory::unit_index::QueryEntity>,
}

/// 問いの分析の足し (05 §3.1 の 6、v0.6 の根だけ): 解けた日付の範囲と、entity が決まったか (`self`・`named`。名前は
/// 書かない) を観測値に残す。候補と関係の判定には使わない (列挙の副索引、§3.9 だけが使う)。
fn add_query_analysis(
    store: &Store,
    check: &crate::ledgers::derive::UnitsCheck,
    query: &str,
    spoken: Option<evorag_memory::derive::dates::Spoken>,
    obs: &mut RecallObs,
) -> Asked {
    let mut asked = Asked::default();
    let Some(q) = obs.query.as_mut() else {
        return asked;
    };
    asked.date = spoken.and_then(|s| evorag_memory::unit_index::query_date_range(query, s));
    q.date_range = asked
        .date
        .clone()
        .map(|(from, to)| evorag_memory::DateRange { from, to });
    if check.unit_index().is_some()
        && let Ok(r) = store.read()
    {
        asked.entity = check.query_entity(&r, query);
        q.entity = asked.entity.as_ref().map(|e| {
            match e {
                evorag_memory::unit_index::QueryEntity::Named(_) => {
                    evorag_memory::QUERY_ENTITY_NAMED
                }
                evorag_memory::unit_index::QueryEntity::User => evorag_memory::QUERY_ENTITY_SELF,
            }
            .to_owned()
        });
    }
    asked
}

/// 列挙に回す単位 (05 §3.9 の 2・3)。
struct EnumAttempt {
    pool: crate::enumerate::Pool,
    /// リランクに回す単位 (プールの位置、前順位の順)。
    top: Vec<usize>,
    threshold: f64,
    version: u32,
}

/// 列挙をするかを決め (05 §3.9 の 1・13)、するなら単位を集めて前順位で絞る。しないときの縮退の理由と、問いの観測値の
/// `enumerate` を `obs` に書く。
#[allow(clippy::too_many_arguments)]
fn enumeration_attempt(
    store: &Store,
    check: Option<&crate::ledgers::derive::UnitsCheck>,
    u: &RerankUse,
    asked: &Asked,
    count_intent: bool,
    query: &str,
    qv: Option<(&str, &[f32])>,
    index_hits: &[Id],
    lang: PromptLanguage,
    obs: &mut RecallObs,
) -> Option<EnumAttempt> {
    let check = check.filter(|c| c.has_unit_index())?;
    if !count_intent {
        return None;
    }
    if let Some(q) = obs.query.as_mut() {
        q.enumerate = Some(false);
    }
    if (asked.date.is_none() && asked.entity.is_none()) || u.threshold.is_none() {
        return None;
    }
    let (threshold, version, units) = match u.enumeration {
        Enumeration::Off => return None,
        Enumeration::NoThreshold => {
            obs.degraded
                .push(evorag_memory::DEGRADED_NO_ENUM_THRESHOLD.to_owned());
            return None;
        }
        Enumeration::Slow => {
            obs.degraded
                .push(evorag_memory::DEGRADED_ENUM_SLOW.to_owned());
            return None;
        }
        Enumeration::Use {
            threshold,
            version,
            units,
        } => (threshold, version, units),
    };
    let rtx = store.read().ok()?;
    // 導出が今の入力で済んでいない間は列挙しない (05 §3.9 の 2、§3.5 の `no_unit_index`)。
    if !check.current(&rtx) {
        return None;
    }
    let gate = UnitGate::load(&rtx, lang);
    let ask = crate::enumerate::Ask {
        date: asked.date.as_ref().map(|(a, b)| (a.as_str(), b.as_str())),
        entity: asked.entity.as_ref(),
        index_hits,
        organize: u.organize,
    };
    let pool = crate::enumerate::collect(&rtx, &gate, &ask);
    drop(rtx);
    let vec_order: Vec<Id> = match (check.unit_index(), qv) {
        (Some(g), Some((key, v))) if g.embed_key() == Some(key) && !pool.units.is_empty() => {
            let ids: HashSet<Id> = pool.units.iter().map(|x| x.id).collect();
            g.vectors()
                .map(|rows| {
                    rows.search(v, ids.len(), &|r| !ids.contains(&r.id))
                        .into_iter()
                        .map(|(r, _)| r.id)
                        .collect()
                })
                .unwrap_or_default()
        }
        _ => Vec::new(),
    };
    let top = crate::enumerate::prerank(&pool, query, &vec_order, units);
    if let Some(q) = obs.query.as_mut() {
        q.enumerate = Some(true);
    }
    Some(EnumAttempt {
        pool,
        top,
        threshold,
        version,
    })
}

/// リランクした列挙の単位から数える単位を決め、観測値の `enumerate` を書く (05 §3.9 の 4〜6、§3.6)。private で除いた
/// 単位は、ID も数も書かない。
fn enumeration_result(
    store: &Store,
    a: &EnumAttempt,
    scores: &[f32],
    current: Id,
    lang: PromptLanguage,
    obs: &mut RecallObs,
) -> crate::enumerate::Enumerated {
    let scored: Vec<(Id, f32)> = a
        .top
        .iter()
        .zip(scores)
        .map(|(&i, &s)| (a.pool.units[i].id, s))
        .collect();
    let Ok(rtx) = store.read() else {
        return crate::enumerate::Enumerated::default();
    };
    let gate = UnitGate::load(&rtx, lang);
    let (counted, kept) = crate::enumerate::count(&rtx, &gate, &scored, a.threshold, current);
    drop(rtx);
    // 読み直しで除いた単位は、集めた数にも数えない。
    let dropped: HashSet<Id> = scored
        .iter()
        .map(|(id, _)| *id)
        .filter(|id| !kept.contains(id))
        .collect();
    let pool = crate::enumerate::Pool {
        units: a
            .pool
            .units
            .iter()
            .filter(|x| !dropped.contains(&x.id))
            .cloned()
            .collect(),
    };
    let mut reranked: Vec<evorag_memory::Reranked> = scored
        .iter()
        .filter(|(id, _)| kept.contains(id))
        .map(|(id, score)| evorag_memory::Reranked {
            id: *id,
            score: *score,
        })
        .collect();
    reranked.sort_by(|x, y| y.score.total_cmp(&x.score).then(y.id.cmp(&x.id)));
    obs.enumerate = Some(evorag_memory::EnumerateObs {
        pool: u32::try_from(pool.units.len()).unwrap_or(u32::MAX),
        from: pool.from(),
        reranked,
        threshold_version: Some(a.version),
        listed: counted.iter().map(|c| c.id).collect(),
        packed: 0,
        omitted: 0,
    });
    crate::enumerate::Enumerated { counted }
}

/// 引いて、添えるターンを自動で選ぶ (05 §3.3〜§3.5)。
#[allow(clippy::too_many_arguments)]
async fn select(
    store: &Store,
    index: Option<&LexIndex>,
    lang: PromptLanguage,
    session: Id,
    user_turn: Id,
    mode: &RerankMode,
    vectors: Option<&VectorQuery>,
    check: Option<&crate::ledgers::derive::UnitsCheck>,
) -> Selection {
    let (users, spoken) = user_texts_spoken(store, session, user_turn, lang);
    let mut users = users.into_iter();
    let query = users.next().unwrap_or_default();
    let previous = users.next();
    select_for(
        store,
        index,
        lang,
        session,
        query,
        previous,
        mode,
        vectors,
        RESPONSE_DEADLINES,
        check,
        spoken,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn select_for(
    store: &Store,
    index: Option<&LexIndex>,
    lang: PromptLanguage,
    session: Id,
    query: String,
    previous: Option<String>,
    mode: &RerankMode,
    vectors: Option<&VectorQuery>,
    deadlines: Deadlines,
    check: Option<&crate::ledgers::derive::UnitsCheck>,
    spoken: Option<evorag_memory::derive::dates::Spoken>,
) -> Selection {
    let mut obs = RecallObs::default();
    let started = std::time::Instant::now();
    let t = tuning();
    let intent = evorag_retrieval::window::analyze(&query);
    let widen = t.windows && t.count_widen && intent.count;
    obs.query = Some(evorag_memory::QueryObs {
        count: intent.count,
        date: intent.date,
        explicit: intent.explicit,
        widened: widen,
        ..Default::default()
    });
    let asked = match check.filter(|c| c.has_unit_index()) {
        Some(c) => add_query_analysis(store, c, &query, spoken, &mut obs),
        None => Asked::default(),
    };
    if vectors.is_none() {
        // 埋め込みが無い・記録と違う・作り直しの途中 (05 §3.5 の `no_embed`)。
        obs.degraded
            .push(evorag_memory::DEGRADED_NO_EMBED.to_owned());
    }
    let q_for_window = query.clone();
    let none = |decision, obs: RecallObs| Selection {
        hits: Vec::new(),
        decision,
        obs,
        query: q_for_window.clone(),
        intent,
        units: Vec::new(),
        enumerated: None,
    };
    let Some(index) = index else {
        obs.degraded = vec![evorag_memory::DEGRADED_NO_INDEX.to_owned()];
        return none(RecallDecision::Skip, obs);
    };
    let mut timing = evorag_memory::TimingObs {
        prepare: Some(millis(started.elapsed())),
        ..Default::default()
    };
    let collect_started = std::time::Instant::now();
    let snap = index.snapshot();
    // 今のセッションのターンは直近の会話に入るので、候補から除く (05 §3.2)。今のセッションだけを出典とする
    // 事実の鍵と、今のセッションの区切りの鍵も除く (04 §5.5)。
    let current_only = CurrentOnly::of(store, session);
    let mut r = recall(
        &snap,
        &query,
        previous.as_deref(),
        &|d| current_only.skips(d),
        &RecallConfig::default(),
    );
    if r.decision == Decision::Skip {
        obs.degraded = vec![evorag_memory::DEGRADED_NO_INDEX.to_owned()];
        return none(RecallDecision::Skip, obs);
    }
    // 索引の単位はチャンク。ターンにまとめる (05 §2.4)。
    // 単位の鍵で当たった単位 (語彙の順)。当たった文の決め方に使う (05 §3.8 の 2)。
    let key_units: Vec<Id> = r
        .candidates
        .iter()
        .filter(|h| h.session == UNIT_KEY_SESSION)
        .map(|h| h.id)
        .collect();
    r.hits = turn_hits(store, &r.hits, session, lang);
    r.candidates = turn_hits(store, &r.candidates, session, lang);
    let mut lists = Lists {
        lex: positions(&r.candidates.iter().map(|h| h.id).collect::<Vec<_>>()),
        ..Lists::default()
    };
    obs.candidates = candidate_obs(
        store,
        &lists,
        &lists.lex.iter().map(|x| x.0).collect::<Vec<_>>(),
    );
    let mut collect = collect_started.elapsed();
    timing.collect = Some(millis(collect));
    obs.timing = Some(timing);
    let lexical = |obs: RecallObs| {
        // ターンに直して何も残らない当たり (鍵の事実が読み直しで外れたなど) は、添えない。
        if r.decision == Decision::Abstain || r.hits.is_empty() {
            none(RecallDecision::Abstain, obs)
        } else {
            Selection {
                hits: r.hits.iter().map(|h| h.id).collect(),
                decision: RecallDecision::Fire,
                obs,
                query: q_for_window.clone(),
                intent,
                units: Vec::new(),
                enumerated: None,
            }
        }
    };
    let u = match mode {
        RerankMode::Lexical(reason) => {
            obs.degraded.push((*reason).to_owned());
            return lexical(obs);
        }
        RerankMode::Use(u) => u,
    };
    // 追い質問は、直前の発話を足した問いで引き、リランクする (05 §3.1)。
    let q = match previous
        .as_deref()
        .filter(|_| evorag_retrieval::recall::is_follow_up(&query))
    {
        Some(p) => format!("{p}\n{query}"),
        None => query.clone(),
    };
    // 語彙とベクトルと単位の索引の候補を RRF で 1 つの順位にする (05 §3.2・§3.3)。
    let mut qv_kept: Option<(String, Vec<f32>)> = None;
    if let Some(v) = vectors {
        let embed_started = std::time::Instant::now();
        let qv = embed_query(v, &q, deadlines.embed).await;
        timing.embed = Some(millis(embed_started.elapsed()));
        match qv {
            Some(qv) => {
                let search_started = std::time::Instant::now();
                let rows = v
                    .index
                    .snapshot()
                    .search(&qv, CANDIDATES, &|row| current_only.skips_row(row));
                lists.vec = Some(positions(&vector_turns(store, &rows, session, lang)));
                collect += search_started.elapsed();
                qv_kept = Some((v.key.clone(), qv));
            }
            // 問いの埋め込みが締切に間に合わない: その要求だけ語彙の候補で (05 §3.5)。
            None => obs
                .degraded
                .push(evorag_memory::DEGRADED_EMBED_DEADLINE.to_owned()),
        }
    }
    let units_started = std::time::Instant::now();
    let mut unit_bodies: Vec<(Id, UnitBody)> = Vec::new();
    let mut index_units: Vec<Id> = Vec::new();
    if let Some(c) = check.filter(|c| c.has_unit_index()) {
        match unit_candidates(
            store,
            c,
            &query,
            previous.as_deref(),
            session,
            lang,
            qv_kept.as_ref().map(|(k, v)| (k.as_str(), v.as_slice())),
        ) {
            Some(found) => {
                obs.derive = c
                    .unit_index()
                    .map(|g| g.derive().chars().take(DERIVE_HEAD).collect());
                lists.unit_lex = Some(found.turns);
                lists.unit_vec = found.vec_turns;
                obs.units = found.hits;
                unit_bodies = found.bodies;
                index_units = found.ranked;
            }
            // 単位の索引を使えない (05 §2.5 のフェイルクローズ・世代が無い): 単位の索引の並びを使わない (§3.5)。
            None => obs
                .degraded
                .push(evorag_memory::DEGRADED_NO_UNIT_INDEX.to_owned()),
        }
    }
    // 別名の鍵 (05 §3.2): リランクの値で判定するターン (しきい値がある) だけで引く。
    if let Some(c) = check.filter(|c| c.has_unit_index() && c.switches.alias_keys)
        && u.threshold.is_some()
        && let Some(found) = c.aliases(store, lang, &query, session)
    {
        lists.alias = Some(found.turns);
        obs.alias_hits = found.ids;
    }
    let top_n = if widen { t.count_top.max(u.top) } else { u.top };
    let (ex, ranked) = fused_exchanges(store, &lists, top_n, u.unit_extra, lang, check);
    collect += units_started.elapsed();
    timing.collect = Some(millis(collect));
    obs.timing = Some(timing);
    obs.candidates = candidate_obs(store, &lists, &ranked);
    // 列挙の単位を集めて絞る (05 §3.9 の 2・3。収集の時間に数える、§3.6 の `timing.collect`)。
    let enum_started = std::time::Instant::now();
    let attempt = enumeration_attempt(
        store,
        check,
        u,
        &asked,
        intent.count,
        &q,
        qv_kept.as_ref().map(|(k, v)| (k.as_str(), v.as_slice())),
        &index_units,
        lang,
        &mut obs,
    );
    collect += enum_started.elapsed();
    timing.collect = Some(millis(collect));
    obs.timing = Some(timing);
    let enum_docs: Vec<String> = attempt
        .as_ref()
        .map(|a| {
            a.top
                .iter()
                .map(|&i| a.pool.units[i].text.clone())
                .collect()
        })
        .unwrap_or_default();
    if ex.is_empty() && enum_docs.is_empty() {
        if let Some(a) = &attempt {
            enumeration_result(store, a, &[], session, lang, &mut obs);
        }
        return none(RecallDecision::Abstain, obs);
    }
    // リランクが使えなかった: その要求だけ、v0.1 の規則に戻す (05 §3.5)。v0.1 の規則は語彙の当たりだけで決めるので、
    // 別名の鍵だけから来た候補は入らない。別名を使ったことも残さない。
    let fall_back = |mut obs: RecallObs, fail: RerankFail| {
        obs.alias_hits.clear();
        obs.degraded.push(
            match fail {
                RerankFail::Deadline => evorag_memory::DEGRADED_RERANK_DEADLINE,
                RerankFail::Error => evorag_memory::DEGRADED_RERANK_ERROR,
            }
            .to_owned(),
        );
        lexical(obs)
    };
    let ex_docs: Vec<String> = ex.iter().map(|x| exchange_text(lang, x)).collect();
    // 列挙の単位は、件数・一覧の言い方を除いた問いでリランクする (05 §3.9 の 4 の「単位の問い」)。
    let unit_q = evorag_retrieval::window::without_count_words(&q);
    let rerank_started = std::time::Instant::now();
    // 往復と単位の要求を合わせた締切 (05 §3.4 の「単位の問いが違うとき」)。
    let until = tokio::time::Instant::now() + deadlines.rerank;
    let (scores, unit_scores): (Vec<f32>, Option<Vec<f32>>) = if enum_docs.is_empty() || unit_q == q
    {
        // 往復と列挙の単位を 1 回のリランクの要求にまとめる (05 §3.4 の「列挙の単位」)。
        let n = ex_docs.len();
        let mut docs = ex_docs;
        docs.extend(enum_docs);
        match rerank_cached(u, &q, docs, until).await {
            Ok(mut s) => {
                let units = s.split_off(n);
                (s, Some(units))
            }
            Err(fail) => {
                timing.rerank = Some(millis(rerank_started.elapsed()));
                obs.timing = Some(timing);
                return fall_back(obs, fail);
            }
        }
    } else {
        // 問いが違うので 2 回にする。往復の要求を先に、続けて単位の要求を送る。
        let ex_scores = if ex_docs.is_empty() {
            Vec::new()
        } else {
            match rerank_cached(u, &q, ex_docs, until).await {
                Ok(s) => s,
                Err(fail) => {
                    timing.rerank = Some(millis(rerank_started.elapsed()));
                    obs.timing = Some(timing);
                    return fall_back(obs, fail);
                }
            }
        };
        match rerank_cached(u, &unit_q, enum_docs, until).await {
            Ok(s) => (ex_scores, Some(s)),
            // 単位の要求だけが締切に遅れた: 単位の列挙をせずに、往復だけで答える (`enum_slow`)。
            Err(RerankFail::Deadline) => {
                obs.degraded
                    .push(evorag_memory::DEGRADED_ENUM_SLOW.to_owned());
                (ex_scores, None)
            }
            Err(fail @ RerankFail::Error) => {
                timing.rerank = Some(millis(rerank_started.elapsed()));
                obs.timing = Some(timing);
                return fall_back(obs, fail);
            }
        }
    };
    timing.rerank = Some(millis(rerank_started.elapsed()));
    obs.timing = Some(timing);
    let scores = scores.as_slice();
    // 値の高い順。同じ値は新しい往復を先にする (05 §3.4)。
    let mut order: Vec<(usize, f32)> = scores.iter().copied().enumerate().collect();
    order.sort_by(|a, b| b.1.total_cmp(&a.1).then(ex[b.0].rep.cmp(&ex[a.0].rep)));
    obs.reranked = order
        .iter()
        .map(|&(i, score)| evorag_memory::Reranked {
            id: ex[i].rep,
            score,
        })
        .collect();
    obs.reranker = Some(u.key.clone());
    let Some((thr, band_low, version)) = u.threshold else {
        // しきい値が無い: 添えずに、上位 3 件を帯に出す (05 §3.5 の `no_threshold`)。
        obs.degraded
            .push(evorag_memory::DEGRADED_NO_THRESHOLD.to_owned());
        obs.band = band(&order, &ex, |_, _| true);
        return none(RecallDecision::Abstain, obs);
    };
    obs.threshold_version = Some(version);
    // 学習の段 1 の値 (05 §3.10)。較正の版が変わった・守りの外なら較正の値で動き、出どころを残す。
    let calibrated_thr = thr;
    let (thr, learned_floor) = match u.learned.and_then(|l| l.values) {
        Some((lt, lf)) => (lt, Some(lf)),
        None => (thr, None),
    };
    if let Some(l) = u.learned {
        let use_of = |value: f64, adopted: bool| evorag_memory::ParamUse {
            value,
            source: if adopted {
                evorag_memory::PARAM_ADOPTED
            } else {
                evorag_memory::PARAM_CALIBRATED
            }
            .to_owned(),
            version: Some(version.to_string()),
        };
        let floor = learned_floor.unwrap_or(calibrated_thr - t.floor * (calibrated_thr - band_low));
        obs.recall_params = Some(evorag_memory::RecallParams {
            threshold: Some(use_of(thr, l.values.is_some())),
            floor: Some(use_of(floor, l.values.is_some())),
            ..evorag_memory::RecallParams::default()
        });
        obs.adoption = Some(l.adoption);
    }
    let enumerated = attempt
        .as_ref()
        .zip(unit_scores.as_deref())
        .map(|(a, us)| enumeration_result(store, a, us, session, lang, &mut obs))
        .filter(|e| !e.counted.is_empty());
    // 列挙の単位だけで Fire にする (05 §3.9 の 10)。往復の窓の材料は、往復を添えるときだけ。
    let by_enum = |obs: RecallObs, enumerated: Option<crate::enumerate::Enumerated>| Selection {
        hits: Vec::new(),
        decision: RecallDecision::Fire,
        obs,
        query: q_for_window.clone(),
        intent,
        units: Vec::new(),
        enumerated,
    };
    let Some(&(top, top_score)) = order.first() else {
        return match enumerated {
            Some(e) => by_enum(obs, Some(e)),
            None => none(RecallDecision::Abstain, obs),
        };
    };
    let fire = f64::from(top_score) >= thr;
    // 2 件目以降は、下限 (しきい値と帯の下限の間) 以上の往復も採る (v0.4、05 §3.4)。
    let mut chosen = vec![top];
    if fire && t.windows {
        let floor = learned_floor.unwrap_or(thr - t.floor * (thr - band_low));
        let max = if widen { t.count_max } else { t.max_exchanges };
        for &(i, s) in order.iter().skip(1) {
            if chosen.len() >= max {
                break;
            }
            if f64::from(s) >= floor {
                chosen.push(i);
            }
        }
    }
    obs.band = band(&order, &ex, |i, s| {
        (!fire || !chosen.contains(&i)) && f64::from(s) >= band_low && f64::from(s) < thr
    });
    // 優先度で詰める順 (05 §3.8 の 4。添える・帯の判定の後で、採った往復の並びだけを変える)。
    if fire
        && t.windows
        && let Some(c) = check.filter(|c| c.has_unit_index())
    {
        reorder_by_priority(
            store,
            c,
            &query,
            &mut chosen,
            scores,
            &ex,
            thr - band_low,
            &mut obs,
        );
    }
    if !fire {
        return match enumerated {
            Some(e) => by_enum(obs, Some(e)),
            None => none(RecallDecision::Abstain, obs),
        };
    }
    Selection {
        enumerated,
        hits: chosen
            .iter()
            .flat_map(|&i| ex[i].turns.iter().map(|t| t.envelope.id))
            .collect(),
        query: q_for_window.clone(),
        intent,
        decision: RecallDecision::Fire,
        obs,
        // 根拠の文で窓を作るのは v0.6 の根だけ (v0.5 の根は v0.5 と同じ窓、05 §1)。
        units: if check.is_some_and(|c| c.has_unit_index()) {
            with_key_units(store, unit_bodies, &key_units, lang)
        } else {
            Vec::new()
        },
    }
}

/// 採った往復 `chosen` (値の高い順) を、優先度で詰める順に並べ直す (05 §3.8 の 4)。`width` はしきい値と帯の下限の
/// 差 (組の幅 δ = r × `width`)。`memory.priority` と `learning.pair_priority` をどちらも切っていれば何もしない
/// (値の順のまま詰め、観測値にも書かない、05 §3.8 の 4 の「機能のスイッチ」)。
#[allow(clippy::too_many_arguments)]
fn reorder_by_priority(
    store: &Store,
    check: &crate::ledgers::derive::UnitsCheck,
    query: &str,
    chosen: &mut [usize],
    scores: &[f32],
    ex: &[Exchange],
    width: f64,
    obs: &mut RecallObs,
) {
    let sw = check.switches;
    if !(sw.priority || sw.pair_priority) {
        return;
    }
    let Ok(r) = store.read() else {
        return;
    };
    let long = crate::priority::LongInputs::new(&r);
    let reps: std::collections::BTreeSet<Id> = chosen.iter().map(|&i| ex[i].rep).collect();
    let pairs = if sw.pair_priority {
        crate::priority::pair_values(&r, query, &reps)
    } else {
        HashMap::new()
    };
    let items: Vec<crate::priority::PackItem> = chosen
        .iter()
        .map(|&i| {
            let turns: Vec<Id> = ex[i].turns.iter().map(|t| t.envelope.id).collect();
            crate::priority::PackItem {
                rep: ex[i].rep,
                score: scores[i],
                priority: crate::priority::ExchangePriority {
                    pair: pairs.get(&ex[i].rep).copied().unwrap_or(0),
                    unit: if sw.priority {
                        crate::priority::exchange_unit_priority(&r, &long, &turns, true)
                    } else {
                        None
                    },
                },
            }
        })
        .collect();
    let order = crate::priority::pack_order(&items, crate::priority::GROUP_RATIO * width.max(0.0));
    let moved = crate::priority::moved_forward(&items, &order);
    let before: Vec<usize> = chosen.to_vec();
    for (slot, &k) in chosen.iter_mut().zip(&order) {
        *slot = before[k];
    }
    obs.priority = Some((moved, evorag_memory::priority::PRIORITY_VERSION));
}

/// 単位の索引で当たった単位 `units` の後に、単位の鍵で当たった単位 `keys` (読み直して private でなく、今も鍵を
/// 持つもの) を足す (当たった文の決め方、05 §3.8 の 2)。
fn with_key_units(
    store: &Store,
    mut units: Vec<(Id, UnitBody)>,
    keys: &[Id],
    lang: PromptLanguage,
) -> Vec<(Id, UnitBody)> {
    if keys.is_empty() {
        return units;
    }
    let Ok(rtx) = store.read() else {
        return units;
    };
    let gate = UnitGate::load(&rtx, lang);
    for id in keys {
        if units.iter().any(|(u, _)| u == id) {
            continue;
        }
        if let Ok(Some(Read::Ok(e))) = rtx.get(KIND_UNIT, *id)
            && let Ok(b) = e.body_as::<UnitBody>()
            && !gate.private(*id, &b)
            && evorag_memory::unit_keys::unit_key(*id, &b, evorag_memory::b3::Dictionary::bundled())
                .is_some()
        {
            units.push((*id, b));
        }
    }
    units
}

/// 応答の前に引いて、文脈に添えるものを作る。出典の番号は `base` から振る (05 §5.1)。
/// `extra` は、利用者が帯から選んで添えた往復 (05 §5.2 の「添えて作り直す」)。自動で選んだものに足す。
#[allow(clippy::too_many_arguments)]
pub async fn attach(
    store: &Store,
    index: Option<&LexIndex>,
    lang: PromptLanguage,
    llm: &dyn LlmClient,
    tokens: &TokenCache,
    model_key: &str,
    budget: usize,
    large: bool,
    session: Id,
    user_turn: Id,
    base: u32,
    mode: &RerankMode,
    vectors: Option<&VectorQuery>,
    extra: &[Id],
    check: Option<&crate::ledgers::derive::UnitsCheck>,
) -> Attached {
    let mut sel = select(store, index, lang, session, user_turn, mode, vectors, check).await;
    for id in extra {
        if !sel.hits.contains(id) {
            sel.hits.push(*id);
        }
    }
    drop_unsettled(store, &mut sel.hits, lang, check);
    sel.obs.user_attached = extra.to_vec();
    if sel.hits.is_empty() && sel.enumerated.is_none() {
        return Attached {
            quote: None,
            body: String::new(),
            attached: Vec::new(),
            record: RecallRecord {
                decision: sel.decision,
                sources: Vec::new(),
            },
            obs: sel.obs,
        };
    }
    pack(
        store, lang, llm, tokens, model_key, budget, large, session, base, sel, check,
    )
    .await
}

/// 選んだ往復を引用にする (v0.4 は文の窓、05 §3.8)。`budget` は文脈の枠の予算 (n_ctx が小さいときは減って
/// いる)。`large` は先読みが当たったときの大きな予算を使うか (05 §3.8 の 5)。
#[allow(clippy::too_many_arguments)]
async fn pack(
    store: &Store,
    lang: PromptLanguage,
    llm: &dyn LlmClient,
    tokens: &TokenCache,
    model_key: &str,
    budget: usize,
    large: bool,
    session: Id,
    base: u32,
    sel: Selection,
    check: Option<&crate::ledgers::derive::UnitsCheck>,
) -> Attached {
    let started = std::time::Instant::now();
    let mut out = pack_inner(
        store, lang, llm, tokens, model_key, budget, large, session, base, sel, check,
    )
    .await;
    if let Some(t) = out.obs.timing.as_mut() {
        t.pack = Some(millis(started.elapsed()));
    }
    out
}

#[allow(clippy::too_many_arguments)]
async fn pack_inner(
    store: &Store,
    lang: PromptLanguage,
    llm: &dyn LlmClient,
    tokens: &TokenCache,
    model_key: &str,
    budget: usize,
    large: bool,
    session: Id,
    base: u32,
    sel: Selection,
    check: Option<&crate::ledgers::derive::UnitsCheck>,
) -> Attached {
    let t = tuning();
    if t.windows {
        let b = if t.count_widen && sel.intent.count {
            t.count_budget
        } else if large {
            t.budget
        } else {
            t.small_budget
        };
        // n_ctx が小さいとき (frame_budgets が減らしたとき) は、同じ比で減らす。
        let budget = b * budget / crate::context::RECALL_BUDGET;
        return finish_windows(
            store, lang, llm, tokens, model_key, budget, session, base, sel, &t, check,
        )
        .await;
    }
    finish(
        store, lang, llm, tokens, model_key, budget, session, base, sel.hits, sel.obs,
    )
    .await
}

/// 入力が止まったときに、送る前の発話 `draft` で想起し、大きな予算で引用の枠を作る (投機的な先読み、
/// 05 §4.5)。問いの埋め込みとリランクの結果はキャッシュに残る。保存しない。`spoken` は先読みの時点の時刻と UTC
/// からのずれで、問いの分析の日付の範囲を解くのに使う (05 §3.1 の 6 の「先読みでも求める」)。
#[allow(clippy::too_many_arguments)]
pub async fn draft_attach(
    store: &Store,
    index: Option<&LexIndex>,
    lang: PromptLanguage,
    llm: &dyn LlmClient,
    tokens: &TokenCache,
    model_key: &str,
    budget: usize,
    session: Id,
    draft: String,
    base: u32,
    mode: &RerankMode,
    vectors: Option<&VectorQuery>,
    check: Option<&crate::ledgers::derive::UnitsCheck>,
    spoken: evorag_memory::derive::dates::Spoken,
) -> Attached {
    // 送ると、今の最後の発話が「直前の発話」になる。
    let previous = user_texts(store, session, Id::from_bytes([0xff; 16]), lang)
        .into_iter()
        .next();
    let mut sel = select_for(
        store,
        index,
        lang,
        session,
        draft,
        previous,
        mode,
        vectors,
        PRECOMPUTE_DEADLINES,
        check,
        Some(spoken),
    )
    .await;
    drop_unsettled(store, &mut sel.hits, lang, check);
    if sel.hits.is_empty() && sel.enumerated.is_none() {
        return Attached {
            quote: None,
            body: String::new(),
            attached: Vec::new(),
            record: RecallRecord {
                decision: sel.decision,
                sources: Vec::new(),
            },
            obs: sel.obs,
        };
    }
    pack(
        store, lang, llm, tokens, model_key, budget, true, session, base, sel, check,
    )
    .await
}

/// 先読みで作った引用のターンを、今も添えてよいか (添える直前のふるい分け、05 §3.4)。DB に無い・忘れるの
/// 指示と合わないターンがあれば偽。
pub fn still_attachable(
    store: &Store,
    ids: &[Id],
    lang: PromptLanguage,
    check: Option<&crate::ledgers::derive::UnitsCheck>,
) -> bool {
    let Ok(rtx) = store.read() else {
        return false;
    };
    let Some(hide) = crate::masking::Hide::load_for_recall(&rtx, lang, check) else {
        return false;
    };
    ids.iter().all(|id| match rtx.get(KIND_TURN, *id) {
        Ok(Some(Read::Ok(e))) => {
            !hide.excluded(&e)
                && e.body_as::<TurnBody>()
                    .is_ok_and(|b| !hide.unsettled(&rtx, exchange_user(*id, &b), b.session))
        }
        _ => false,
    })
}

/// 選んだ当たりから、後継の値がまだ単位になっていないかもしれないターン (とその往復) を除く (添える直前の
/// ふるい分け、04 §7.5・05 §3.4)。伏せる値を確かめられなければ、すべて除く。
fn drop_unsettled(
    store: &Store,
    hits: &mut Vec<Id>,
    lang: PromptLanguage,
    check: Option<&crate::ledgers::derive::UnitsCheck>,
) {
    if hits.is_empty() || check.is_none() {
        return;
    }
    let Ok(rtx) = store.read() else {
        hits.clear();
        return;
    };
    let Some(hide) = crate::masking::Hide::load_for_recall(&rtx, lang, check) else {
        hits.clear();
        return;
    };
    hits.retain(|id| {
        let Ok(Some(Read::Ok(e))) = rtx.get(KIND_TURN, *id) else {
            return false;
        };
        let Ok(b) = e.body_as::<TurnBody>() else {
            return false;
        };
        !hide.unsettled(&rtx, exchange_user(*id, &b), b.session)
    });
}

/// 出典のターン `turns` (時刻の順) を往復ごとに分け、往復の値の高い順 (`hit_rank` の位置の小さい順) に並べる
/// (05 §3.8 の 4 の「入らない出典の詰め直し」)。各往復は、出典の中のターンの位置の並び (時刻の順)。採った往復に
/// 位置の無いターン (相手だけのもの) は、同じ往復の位置で並ぶ。
fn exchange_parts(turns: &[Turn], hit_rank: &HashMap<Id, usize>) -> Vec<Vec<usize>> {
    let mut parts: Vec<(usize, Id, Vec<usize>)> = Vec::new();
    for (ti, t) in turns.iter().enumerate() {
        let user = exchange_user(t.envelope.id, &t.body);
        let rank = hit_rank.get(&t.envelope.id).copied().unwrap_or(usize::MAX);
        match parts.iter_mut().find(|(_, u, _)| *u == user) {
            Some(p) => {
                p.0 = p.0.min(rank);
                p.2.push(ti);
            }
            None => parts.push((rank, user, vec![ti])),
        }
    }
    // 値の順が同じ (どちらも位置が無い) なら、時刻の順のまま。
    parts.sort_by_key(|(rank, _, _)| *rank);
    parts.into_iter().map(|(_, _, p)| p).collect()
}

/// ターン `id` (本体 `b`) の往復の発話のターン (区切りの `pairs` が持つもの)。応答は、その発話。
fn exchange_user(id: Id, b: &TurnBody) -> Id {
    match b.role {
        TurnRole::User => id,
        _ => b.reply_to.unwrap_or(id),
    }
}

/// 1 ターンを窓にした引用の本文 (v0.4、05 §3.4)。`scores` はそのターンの文ごとの点数。
fn window_text(
    text: &str,
    sents: &[evorag_retrieval::window::Sentence],
    scores: &[f64],
    forced: &[usize],
    role: TurnRole,
    t: &RecallTuning,
) -> (String, Vec<(usize, usize)>) {
    if text.chars().count() <= t.short_chars || sents.is_empty() {
        return head_span(text, t.turn_chars);
    }
    // 単位の根拠の文を先に当たった文にする (05 §3.8 の 2、v0.6)。残りを点数で決める。
    let mut ranked: Vec<usize> = Vec::new();
    for &i in forced {
        if i < sents.len() && !ranked.contains(&i) && ranked.len() < t.hits_per_turn {
            ranked.push(i);
        }
    }
    let mut scored: Vec<usize> = (0..sents.len())
        .filter(|&i| scores[i] > 0.0 && !ranked.contains(&i))
        .collect();
    scored.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]).then(a.cmp(&b)));
    scored.truncate(t.hits_per_turn - ranked.len().min(t.hits_per_turn));
    // 2 つ目以降の当たった文は、最も高い文の半分以上の点数のものだけ (機能語だけが重なる文を除く)。
    // 根拠の文があるときも、点数の文どうしの最も高いものの半分で見る。
    if let Some(&best) = scored.first() {
        let top = scores[best];
        scored.retain(|&i| scores[i] * 2.0 >= top);
    }
    ranked.extend(scored);
    ranked.sort_unstable();
    if ranked.is_empty() {
        // 当たった文が無い (言い換え): 発話は短い頭、応答は頭から。
        let n = if role == TurnRole::User {
            t.short_chars / 2
        } else {
            t.turn_chars / 2
        };
        return head_span(text, n);
    }
    let body = |i: usize| &text[sents[i].start..sents[i].end];
    let is_table = |i: usize| body(i).trim_start().starts_with('|');
    let is_list = |i: usize| {
        let b = body(i).trim_start();
        b.starts_with("- ")
            || b.starts_with("* ")
            || b.starts_with('・')
            || b.split_once(". ")
                .is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
    };
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for &h in &ranked {
        let lo = h.saturating_sub(t.window);
        let hi = (h + t.window).min(sents.len() - 1);
        ranges.push((lo, hi));
        // 表や箇条書きの中なら、見出しの行 (表の 1 行目、箇条の前の文) を足す。
        if is_table(h) {
            let mut s0 = h;
            while s0 > 0 && is_table(s0 - 1) {
                s0 -= 1;
            }
            ranges.push((s0, s0));
        } else if is_list(h) {
            let mut s0 = h;
            while s0 > 0 && is_list(s0 - 1) {
                s0 -= 1;
            }
            if s0 > 0 {
                ranges.push((s0 - 1, s0 - 1));
            }
        }
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (lo, hi) in ranges {
        match merged.last_mut() {
            Some(last) if lo <= last.1 + 1 => last.1 = last.1.max(hi),
            _ => merged.push((lo, hi)),
        }
    }
    let mut out = String::new();
    if merged[0].0 > 0 {
        out.push_str("… ");
    }
    for (k, (lo, hi)) in merged.iter().enumerate() {
        if k > 0 {
            out.push_str(" … ");
        }
        out.push_str(&text[sents[*lo].start..sents[*hi].end]);
    }
    if merged.last().is_some_and(|l| l.1 + 1 < sents.len()) {
        out.push_str(" …");
    }
    let spans = merged
        .iter()
        .map(|(lo, hi)| (sents[*lo].start, sents[*hi].end))
        .collect();
    (head_ellipsis(&out, t.turn_chars), spans)
}

/// 単位の根拠の文を中心にした窓 (05 §3.8 の 2・7)。
struct Anchored {
    /// 根拠の文の番号 (単位の順位の良い順)。
    sentences: Vec<usize>,
    /// 中心にした単位 (最初の根拠の単位)。
    unit: Id,
    /// 見出しの日付と印、日付を付けたか。
    heading: Option<(String, bool)>,
}

/// ターン `turn` (添える本文 `text`、文 `sents`) の、当たった単位 `units` の根拠の文。根拠の改訂の番号がターンの今の
/// 改訂と違うとき・添える本文が保存した本文と違う (伏せ字にした) ときは、位置を写せないので使わない (点数で決める)。
/// 範囲が文の区切りと合わなければ、範囲に掛かる文のすべてを当たった文にする。
fn anchored_sentences(
    turn: &Turn,
    text: &str,
    sents: &[evorag_retrieval::window::Sentence],
    units: &[(Id, UnitBody)],
    lang: PromptLanguage,
) -> Option<Anchored> {
    if units.is_empty() {
        return None;
    }
    let stored = turn.envelope.body_as::<TurnBody>().ok()?;
    if stored.text != text {
        return None;
    }
    let rev = evorag_memory::turn_rev(&turn.envelope);
    let mut out: Option<Anchored> = None;
    for (uid, ub) in units {
        for a in ub
            .anchors
            .iter()
            .filter(|a| a.turn == turn.envelope.id && a.rev == rev)
        {
            let (lo, hi) = (a.s_start as usize, a.s_end as usize);
            let hit: Vec<usize> = (0..sents.len())
                .filter(|&i| sents[i].start < hi && sents[i].end > lo)
                .collect();
            if hit.is_empty() {
                continue;
            }
            let o = out.get_or_insert_with(|| {
                let until = ub.state_at.map(|ms| {
                    crate::localtime::datetime(ms)
                        .chars()
                        .take(10)
                        .collect::<String>()
                });
                Anchored {
                    sentences: Vec::new(),
                    unit: *uid,
                    heading: evorag_memory::unit_index::date_heading(
                        ub,
                        a.when.as_ref().or(ub.when.as_ref()),
                        until.as_deref(),
                        lang == PromptLanguage::Ja,
                    ),
                }
            });
            for i in hit {
                if !o.sentences.contains(&i) {
                    o.sentences.push(i);
                }
            }
        }
    }
    out
}

/// 頭から `n` 文字 (と、その範囲)。
fn head_span(text: &str, n: usize) -> (String, Vec<(usize, usize)>) {
    let end = text.char_indices().nth(n).map_or(text.len(), |(i, _)| i);
    (head_ellipsis(text, n), vec![(0, end)])
}

fn head_ellipsis(text: &str, n: usize) -> String {
    let mut out: String = text.chars().take(n).collect();
    if text.chars().count() > n {
        out.push('…');
    }
    out
}

/// 列挙の窓を詰めた結果 (05 §3.9 の 7〜9)。
#[derive(Default)]
struct EnumPacked {
    /// 列挙の見出し・窓・件数の行 (引用の枠の中に置く)。
    text: String,
    cost: usize,
    windows: Vec<evorag_memory::WindowRef>,
    /// 窓に入れたターン (往復の窓と二重に入れない)。
    turns: HashSet<Id>,
    packed: u32,
    omitted: u32,
}

/// 列挙の窓の材料 (同じターンの窓は 1 つにまとめる、05 §3.9 の 7)。
struct EnumTurn {
    turn: Turn,
    /// 添える本文 (置き換えの後、乱数の並びを除いたもの)。
    text: String,
    /// 根拠の文 (当たった文にする)。
    forced: Vec<usize>,
    heading: Option<(String, bool)>,
    /// このターンを窓にする単位 (数える単位の位置)。
    units: Vec<usize>,
    /// 単位の値の最大 (詰める順)。
    score: f32,
    title: String,
}

/// 列挙の見出しの行 (05 §3.9 の 8・13)。
fn enum_heading(lang: PromptLanguage, n: usize) -> String {
    match lang {
        PromptLanguage::Ja => format!("該当しそうな記録: {n} 件 (日付の順)\n"),
        PromptLanguage::En => format!("Matching records: {n} (by date)\n"),
    }
}

/// 今のセッションの単位の行 (05 §3.9 の 9・13)。
fn enum_current(lang: PromptLanguage, n: usize) -> String {
    match lang {
        PromptLanguage::Ja => format!("この会話の中: {n} 件\n"),
        PromptLanguage::En => format!("In this conversation: {n}\n"),
    }
}

/// 予算に入らない件の行 (05 §3.9 の 8)。
fn enum_omitted(lang: PromptLanguage, n: usize) -> String {
    match lang {
        PromptLanguage::Ja => format!("ほかに該当しそうな記録が {n} 件あります (本文は省略)\n"),
        PromptLanguage::En => format!("{n} more matching records (text omitted)\n"),
    }
}

/// 列挙の窓を作って詰める (05 §3.9 の 7〜9・11・13)。数える単位をリランクの値の高い順に選んで窓を予算に入るだけ詰め、
/// 表示は時系列の順にする。出典の番号は、表示の順に初めて出たセッションへ振り、`groups` (番号の順のセッションと
/// ターン) に足す。
#[allow(clippy::too_many_arguments)]
async fn enum_block(
    store: &Store,
    lang: PromptLanguage,
    llm: &dyn LlmClient,
    tokens: &TokenCache,
    model_key: &str,
    budget: usize,
    base: u32,
    query: &str,
    en: &crate::enumerate::Enumerated,
    nonce: &str,
    t: &RecallTuning,
    check: Option<&crate::ledgers::derive::UnitsCheck>,
    groups: &mut Vec<(Id, Vec<Id>)>,
) -> EnumPacked {
    let cost_of = async |text: &str| -> usize {
        match tokens.count(llm, model_key, text).await {
            Some(n) => n,
            None => estimate(text) * 5 / 4,
        }
    };
    let total = en.counted.len();
    let current = en.counted.iter().filter(|c| c.current).count();
    // 窓の材料 (表示の順に、初めて出たターンごと)。
    let mut cands: Vec<EnumTurn> = Vec::new();
    if let Ok(rtx) = store.read()
        && let Some(hide) = crate::masking::Hide::load_for_recall(&rtx, lang, check)
    {
        for (ui, c) in en.counted.iter().enumerate() {
            let Some(a) = c.anchor.as_ref().filter(|_| !c.current) else {
                continue;
            };
            if let Some(x) = cands.iter_mut().find(|x| x.turn.envelope.id == a.turn) {
                x.units.push(ui);
                x.score = x.score.max(c.score);
                continue;
            }
            let Ok(Some(Read::Ok(e))) = rtx.get(KIND_TURN, a.turn) else {
                continue;
            };
            // 添える直前のふるい分け (05 §3.4): 忘れるの指示と合わない・後継の値が単位になっていないかもしれない往復。
            if hide.excluded(&e) {
                continue;
            }
            let Ok(b) = e.body_as::<TurnBody>() else {
                continue;
            };
            if hide.unsettled(&rtx, exchange_user(a.turn, &b), b.session) {
                continue;
            }
            let title = evorag_memory::load_session(&rtx, b.session)
                .map(|s| s.body.title)
                .unwrap_or_default()
                .replace(nonce, "");
            let mut turns = [Turn {
                envelope: e,
                body: b,
            }];
            hide.apply(&rtx, &mut turns);
            let [turn] = turns;
            let text = turn.body.text.replace(nonce, "");
            let sents = evorag_retrieval::window::sentences(&text);
            let anchored =
                anchored_sentences(&turn, &text, &sents, &[(c.id, c.body.clone())], lang);
            cands.push(EnumTurn {
                forced: anchored
                    .as_ref()
                    .map(|x| x.sentences.clone())
                    .unwrap_or_default(),
                heading: anchored.and_then(|x| x.heading),
                turn,
                text,
                units: vec![ui],
                score: c.score,
                title,
            });
        }
    }
    let render = |x: &EnumTurn, n: usize| -> (String, Vec<(usize, usize)>) {
        let sents = evorag_retrieval::window::sentences(&x.text);
        let flat: Vec<&str> = sents.iter().map(|s| &x.text[s.start..s.end]).collect();
        let scores = evorag_retrieval::window::sentence_scores(query, &flat);
        let (w, spans) = window_text(&x.text, &sents, &scores, &x.forced, x.turn.body.role, t);
        let at = crate::localtime::datetime(x.turn.envelope.created_at.as_millis());
        let mut line = match lang {
            PromptLanguage::Ja => format!("[{n}] {at} セッション「{}」 ", x.title),
            PromptLanguage::En => format!("[{n}] {at} session \"{}\" ", x.title),
        };
        line.push_str(role_label(lang, x.turn.body.role));
        if let Some((h, _)) = &x.heading {
            line.push_str(" [");
            line.push_str(h);
            line.push(']');
        }
        line.push_str(": ");
        line.push_str(&w);
        line.push('\n');
        (line, spans)
    };
    // 見出しと件数の行の分を先に取る (件数だけの行は、最も大きい数で見積もる)。
    let mut fixed = enum_heading(lang, total);
    if current > 0 {
        fixed.push_str(&enum_current(lang, current));
    }
    let omitted_max = total - current;
    if omitted_max > 0 {
        fixed.push_str(&enum_omitted(lang, omitted_max));
    }
    let mut used = cost_of(&fixed).await;
    // 値の高い順に選ぶ。
    let mut by_score: Vec<usize> = (0..cands.len()).collect();
    by_score.sort_by(|&a, &b| cands[b].score.total_cmp(&cands[a].score).then(a.cmp(&b)));
    let mut taken: Vec<usize> = Vec::new();
    let provisional = base as usize + groups.len() + cands.len();
    for i in by_score {
        let (line, _) = render(&cands[i], provisional);
        let cost = cost_of(&line).await;
        if used + cost > budget {
            continue;
        }
        used += cost;
        taken.push(i);
    }
    // 表示は時系列の順 (材料は表示の順に作った)。
    taken.sort_unstable();
    let packed: usize = taken.iter().map(|&i| cands[i].units.len()).sum();
    let omitted = total - current - packed;
    let mut out = EnumPacked {
        packed: u32::try_from(packed).unwrap_or(u32::MAX),
        omitted: u32::try_from(omitted).unwrap_or(u32::MAX),
        ..EnumPacked::default()
    };
    let mut text = enum_heading(lang, total);
    for &i in &taken {
        let x = &cands[i];
        let session = x.turn.body.session;
        let at = match groups.iter().position(|(s, _)| *s == session) {
            Some(p) => p,
            None => {
                groups.push((session, Vec::new()));
                groups.len() - 1
            }
        };
        groups[at].1.push(x.turn.envelope.id);
        let (line, spans) = render(x, base as usize + at);
        text.push_str(&line);
        out.turns.insert(x.turn.envelope.id);
        let rev = evorag_memory::turn_rev(&x.turn.envelope);
        let unit = en.counted[x.units[0]].id;
        out.windows.extend(spans.into_iter().map(|(a, b)| {
            evorag_memory::WindowRef {
                turn: x.turn.envelope.id,
                rev,
                start: u32::try_from(a).unwrap_or(u32::MAX),
                end: u32::try_from(b).unwrap_or(u32::MAX),
                center: Some(
                    if x.forced.is_empty() {
                        evorag_memory::CENTER_LEX
                    } else {
                        evorag_memory::CENTER_UNIT
                    }
                    .to_owned(),
                ),
                unit: (!x.forced.is_empty()).then_some(unit),
                when: Some(x.heading.as_ref().is_some_and(|h| h.1)),
            }
        }));
    }
    if current > 0 {
        text.push_str(&enum_current(lang, current));
    }
    if omitted > 0 {
        text.push_str(&enum_omitted(lang, omitted));
    }
    out.cost = cost_of(&text).await;
    out.text = text;
    out
}

/// 選んだ往復を出典にまとめ、文の窓で詰める (v0.4、05 §3.4)。値の高い往復の出典から、予算に入るだけ。v0.6 の列挙
/// (05 §3.9) があれば、列挙の窓を先に詰め、残りの予算で往復の窓を詰める。
#[allow(clippy::too_many_arguments)]
async fn finish_windows(
    store: &Store,
    lang: PromptLanguage,
    llm: &dyn LlmClient,
    tokens: &TokenCache,
    model_key: &str,
    budget: usize,
    session: Id,
    base: u32,
    sel: Selection,
    t: &RecallTuning,
    check: Option<&crate::ledgers::derive::UnitsCheck>,
) -> Attached {
    let nonce = nonce();
    // 出典の番号の順のセッションとターン (05 §3.9 の 11)。
    let mut groups: Vec<(Id, Vec<Id>)> = Vec::new();
    let enumerated = match sel.enumerated.as_ref() {
        Some(en) => Some(
            enum_block(
                store,
                lang,
                llm,
                tokens,
                model_key,
                budget,
                base,
                &sel.query,
                en,
                &nonce,
                t,
                check,
                &mut groups,
            )
            .await,
        ),
        None => None,
    };
    let enum_turns: HashSet<Id> = enumerated
        .as_ref()
        .map(|e| e.turns.clone())
        .unwrap_or_default();
    let srcs: Vec<Source> = sources(store, &sel.hits, lang)
        .into_iter()
        .filter(|s| s.session != session)
        .map(|mut s| {
            // 列挙の窓に入れたターンは、往復の側では添えない (05 §3.9 の 7)。
            s.turns.retain(|t| !enum_turns.contains(&t.envelope.id));
            s
        })
        .filter(|s| !s.turns.is_empty())
        .collect();
    // 文の点数の重みは、添える候補のすべての文で求める。
    let texts: Vec<Vec<String>> = srcs
        .iter()
        .map(|s| {
            s.turns
                .iter()
                .map(|t| t.body.text.replace(&nonce, ""))
                .collect()
        })
        .collect();
    let sents: Vec<Vec<Vec<evorag_retrieval::window::Sentence>>> = texts
        .iter()
        .map(|ts| {
            ts.iter()
                .map(|x| evorag_retrieval::window::sentences(x))
                .collect()
        })
        .collect();
    let mut flat: Vec<&str> = Vec::new();
    for (si, ts) in texts.iter().enumerate() {
        for (ti, x) in ts.iter().enumerate() {
            for s in &sents[si][ti] {
                flat.push(&x[s.start..s.end]);
            }
        }
    }
    let all_scores = evorag_retrieval::window::sentence_scores(&sel.query, &flat);
    // 各ターンの文の点数の始まり (all_scores の中の位置)。
    let mut offs: Vec<Vec<usize>> = Vec::with_capacity(sents.len());
    let mut at = 0;
    for ss in &sents {
        offs.push(
            ss.iter()
                .map(|x| {
                    let o = at;
                    at += x.len();
                    o
                })
                .collect(),
        );
    }
    // 単位の根拠の文 (05 §3.8 の 2・7、v0.6): ターンごとに、根拠の文の番号と、中心にした単位と見出し。
    let anchored: Vec<Vec<Option<Anchored>>> = srcs
        .iter()
        .enumerate()
        .map(|(si, s)| {
            s.turns
                .iter()
                .enumerate()
                .map(|(ti, turn)| {
                    anchored_sentences(turn, &texts[si][ti], &sents[si][ti], &sel.units, lang)
                })
                .collect()
        })
        .collect();
    // 出典 `si` の、`only` のターン (出典の中の位置。`None` ならすべて) の引用の本文と窓 (番号 `n`、数値 `tt`)。
    let render = |si: usize, n: usize, tt: &RecallTuning, only: Option<&[usize]>| {
        let s = &srcs[si];
        // 見出しの日時は、添える最初のターンのもの。
        let first = only.map_or(Some(0), |o| o.iter().min().copied());
        let when = first
            .and_then(|ti| s.turns.get(ti))
            .map(|t| crate::localtime::datetime(t.envelope.created_at.as_millis()))
            .unwrap_or_default();
        let title = s.title.replace(&nonce, "");
        let mut text = match lang {
            PromptLanguage::Ja => format!("[{n}] {when} セッション「{title}」\n"),
            PromptLanguage::En => format!("[{n}] {when} session \"{title}\"\n"),
        };
        let mut these = Vec::new();
        for (ti, turn) in s.turns.iter().enumerate() {
            if only.is_some_and(|o| !o.contains(&ti)) {
                continue;
            }
            let o = offs[si][ti];
            let scores = &all_scores[o..o + sents[si][ti].len()];
            let anc = anchored[si][ti].as_ref();
            let forced = anc.map_or(&[][..], |a| a.sentences.as_slice());
            let (w, spans) = window_text(
                &texts[si][ti],
                &sents[si][ti],
                scores,
                forced,
                turn.body.role,
                tt,
            );
            text.push_str(role_label(lang, turn.body.role));
            if let Some((h, _)) = anc.and_then(|a| a.heading.as_ref()) {
                text.push_str(" [");
                text.push_str(h);
                text.push(']');
            }
            text.push_str(": ");
            let center = match anc {
                Some(_) => evorag_memory::CENTER_UNIT,
                None if scores.iter().any(|x| *x > 0.0) => evorag_memory::CENTER_LEX,
                None => evorag_memory::CENTER_HEAD,
            };
            text.push_str(&w);
            text.push('\n');
            // 窓の範囲は、添えたときの本文 ([非表示] の置き換えの後) のバイト位置。
            let rev = evorag_memory::turn_rev(&turn.envelope);
            these.extend(spans.into_iter().map(|(a, b)| evorag_memory::WindowRef {
                turn: turn.envelope.id,
                rev,
                start: u32::try_from(a).unwrap_or(u32::MAX),
                end: u32::try_from(b).unwrap_or(u32::MAX),
                center: Some(center.to_owned()),
                unit: anc.map(|x| x.unit),
                when: anc.map(|x| x.heading.as_ref().is_some_and(|h| h.1)),
            }));
        }
        (text, these)
    };
    // 予算に入らない出典で試し直す、狭い窓 (当たった文だけ、05 §3.8 の 4)。
    let tight = RecallTuning {
        window: 0,
        hits_per_turn: 1,
        short_chars: t.short_chars.min(120),
        turn_chars: t.turn_chars.min(240),
        ..*t
    };
    let mut body = String::new();
    let mut used = 0;
    let mut windows: Vec<evorag_memory::WindowRef> = Vec::new();
    if let Some(e) = &enumerated {
        body.push_str(&e.text);
        used += e.cost;
        windows.extend(e.windows.iter().cloned());
    }
    let cost_of = async |text: &str| match tokens.count(llm, model_key, text).await {
        Some(n) => n,
        None => estimate(text) * 5 / 4,
    };
    // 採った往復の値の順 (`sel.hits` の位置。添える往復の値の高い順に並んでいる)。
    let hit_rank: HashMap<Id, usize> = sel
        .hits
        .iter()
        .enumerate()
        .rev()
        .map(|(i, id)| (*id, i))
        .collect();
    for (si, s) in srcs.iter().enumerate() {
        let existing = groups.iter().position(|(sid, _)| *sid == s.session);
        let n = base as usize + existing.unwrap_or(groups.len());
        // 出典のまま、入らなければ狭い窓で試す。それでも入らなければ、往復ごとに分けて値の高い順に、狭い窓の
        // 往復を入るだけ詰める (05 §3.8 の 4 の「入らない出典の詰め直し」)。
        let mut fitted: Option<(String, Vec<evorag_memory::WindowRef>, Vec<usize>, usize)> = None;
        for tt in [t, &tight] {
            let (text, these) = render(si, n, tt, None);
            let cost = cost_of(&text).await;
            if used + cost <= budget {
                fitted = Some((text, these, (0..s.turns.len()).collect(), cost));
                break;
            }
        }
        if fitted.is_none() {
            let parts = exchange_parts(&s.turns, &hit_rank);
            if parts.len() > 1 {
                let mut kept: Vec<usize> = Vec::new();
                for part in parts {
                    let mut trial: Vec<usize> = kept.iter().chain(&part).copied().collect();
                    trial.sort_unstable();
                    let (text, these) = render(si, n, &tight, Some(&trial));
                    let cost = cost_of(&text).await;
                    if used + cost <= budget {
                        kept.clone_from(&trial);
                        fitted = Some((text, these, trial, cost));
                    }
                }
            }
        }
        let Some((text, these, turns, cost)) = fitted else {
            continue;
        };
        used += cost;
        body.push_str(&text);
        let ids = turns.iter().map(|&ti| s.turns[ti].envelope.id);
        match existing {
            Some(p) => groups[p].1.extend(ids),
            None => groups.push((s.session, ids.collect())),
        }
        windows.extend(these);
    }
    let mut obs = sel.obs;
    if let (Some(e), Some(o)) = (&enumerated, obs.enumerate.as_mut()) {
        o.packed = e.packed;
        o.omitted = e.omitted;
    }
    let (reordered, priority_version) = match obs.priority.take() {
        Some((moved, v)) => (moved, Some(v)),
        None => (Vec::new(), None),
    };
    obs.packed = Some(evorag_memory::Packed {
        windows,
        tokens: u32::try_from(used).unwrap_or(u32::MAX),
        budget: u32::try_from(budget).unwrap_or(u32::MAX),
        reordered,
        priority_version,
    });
    if groups.is_empty() && enumerated.is_none() {
        return Attached {
            quote: None,
            body: String::new(),
            attached: Vec::new(),
            record: RecallRecord {
                decision: RecallDecision::Abstain,
                sources: Vec::new(),
            },
            obs,
        };
    }
    let counts: Vec<u32> = groups.iter().map(|(_, ts)| ts.len() as u32).collect();
    let attached: Vec<Id> = groups.into_iter().flat_map(|(_, ts)| ts).collect();
    Attached {
        quote: Some(crate::prompt::quote_block(lang, &nonce, &body)),
        body,
        attached,
        record: RecallRecord {
            decision: RecallDecision::Fire,
            sources: counts,
        },
        obs,
    }
}

/// 選んだターンを出典にまとめ、予算の中で引用の枠を作る。
#[allow(clippy::too_many_arguments)]
async fn finish(
    store: &Store,
    lang: PromptLanguage,
    llm: &dyn LlmClient,
    tokens: &TokenCache,
    model_key: &str,
    budget: usize,
    session: Id,
    base: u32,
    hits: Vec<Id>,
    obs: RecallObs,
) -> Attached {
    let nonce = nonce();
    let mut body = String::new();
    let mut used = 0;
    let mut attached = Vec::new();
    let mut counts = Vec::new();
    for s in sources(store, &hits, lang) {
        if s.session == session || s.turns.is_empty() {
            continue;
        }
        let text = render_source(lang, base as usize + counts.len(), &s, &nonce);
        let cost = match tokens.count(llm, model_key, &text).await {
            Some(n) => n,
            None => estimate(&text) * 5 / 4,
        };
        if used + cost > budget {
            continue;
        }
        used += cost;
        body.push_str(&text);
        counts.push(s.turns.len() as u32);
        attached.extend(s.turns.iter().map(|t| t.envelope.id));
    }
    if counts.is_empty() {
        return Attached {
            quote: None,
            body: String::new(),
            attached: Vec::new(),
            record: RecallRecord {
                decision: RecallDecision::Abstain,
                sources: Vec::new(),
            },
            obs,
        };
    }
    Attached {
        quote: Some(crate::prompt::quote_block(lang, &nonce, &body)),
        body,
        attached,
        record: RecallRecord {
            decision: RecallDecision::Fire,
            sources: counts,
        },
        obs,
    }
}

/// 往復 (代表のターンと、その相手) のターン。帯の詳細に使う (05 §5.2)。本文には `[非表示]` の置き換えを当てる。
pub fn exchange_turns(store: &Store, target: Id, lang: PromptLanguage) -> Option<Vec<Turn>> {
    sources(store, &[target], lang)
        .into_iter()
        .next()
        .map(|s| s.turns)
        .filter(|t| !t.is_empty())
}

/// 出典の番号の始まり (05 §5.1)。観測値の無いターン (v0.1) は 1。
pub fn source_base(answer: &TurnBody) -> u32 {
    answer.obs.as_ref().and_then(|o| o.source_base).unwrap_or(1)
}

/// このセッションで次に振る出典の番号 (これまでに振った番号の最大 + 1)。
pub fn next_source_number(turns: &[Turn]) -> u32 {
    turns
        .iter()
        .filter_map(|t| {
            let n = t.body.recall.as_ref()?.sources.len() as u32;
            (n > 0).then(|| source_base(&t.body) + n)
        })
        .max()
        .unwrap_or(1)
}

/// 応答の出典 `n` (このセッションの通し番号) のターン。本文には `[非表示]` の置き換えを当てる (表示に使う)。
pub fn source_turns(
    store: &Store,
    answer: &TurnBody,
    n: usize,
    lang: PromptLanguage,
) -> Option<Vec<Turn>> {
    let counts = &answer.recall.as_ref()?.sources;
    // その応答の中での位置 (0 から)。
    let i = n.checked_sub(source_base(answer) as usize)?;
    let start: usize = counts.iter().take(i).map(|c| *c as usize).sum();
    let len = *counts.get(i)? as usize;
    let ids = answer.attached.get(start..start + len)?;
    let rtx = store.read().ok()?;
    let mut out = Vec::new();
    for id in ids {
        if let Ok(Some(Read::Ok(e))) = rtx.get(KIND_TURN, *id)
            && let Ok(body) = e.body_as::<TurnBody>()
        {
            out.push(Turn { envelope: e, body });
        }
    }
    let hide = crate::masking::Hide::load(&rtx, lang)?;
    // 忘れるの指示と合わないターンは出さない (04 §7.2)。
    out.retain(|t| !hide.excluded(&t.envelope));
    hide.apply(&rtx, &mut out);
    (!out.is_empty()).then_some(out)
}

/// 出典のセッションの名前。
pub fn session_title(store: &Store, session: Id) -> Option<String> {
    let rtx = store.read().ok()?;
    match rtx.get(KIND_SESSION, session).ok()?? {
        Read::Ok(e) => e
            .body_as::<evorag_memory::SessionBody>()
            .ok()
            .map(|b| b.title),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 今のセッションの区切りの鍵の項目と行は、候補を集める段階で除く。ほかのセッションの区切りの鍵と、セッションに
    /// 結び付く項目 (チャンク) の今のセッションの判定は、そのまま。
    ///
    /// verifies: 04 §5.5 (鍵の項目はセッションに結び付けない), 05 §3.2 (今のセッションのターンは除く)
    #[test]
    fn segment_keys_of_the_current_session_are_skipped() {
        let id = |b: u8| Id::from_bytes([b; 16]);
        let (current, other) = (id(1), id(2));
        let (mine, theirs) = (id(3), id(4));
        let only = CurrentOnly {
            session: current,
            segments: [mine].into_iter().collect(),
        };
        let doc = |id: Id, session: Id| evorag_index::lex::Doc {
            id,
            session,
            len: 1,
        };
        assert!(only.skips(&doc(mine, SEGMENT_KEY_SESSION)));
        assert!(!only.skips(&doc(theirs, SEGMENT_KEY_SESSION)));
        assert!(
            only.skips(&doc(id(5), current)),
            "a chunk of the current session"
        );
        assert!(!only.skips(&doc(id(5), other)));
        let row = |id: Id, session: Id| evorag_index::vec::VecRow {
            id,
            session,
            unit: evorag_index::vec::Unit::Key,
        };
        assert!(only.skips_row(&row(mine, SEGMENT_KEY_SESSION)));
        assert!(!only.skips_row(&row(theirs, SEGMENT_KEY_SESSION)));
        // 区切りの鍵の値でない行は、区切りの ID と同じでも除かない (ノートの鍵などの別の項目)。
        assert!(!only.skips_row(&row(mine, other)));
    }

    /// verifies: 05 §3.9 (13 のリランクの単位の数), 06 §3.3 (rerank の `rerank_enum_ms`)
    #[test]
    fn the_enumeration_units_follow_the_probed_time() {
        assert_eq!(enum_units(None), Some(30), "not measured");
        assert_eq!(enum_units(Some(400)), Some(30));
        // 25 / 40 の見積もりで締切 (400 ms) に収まれば 15 件。
        assert_eq!(enum_units(Some(640)), Some(15));
        assert_eq!(enum_units(Some(641)), None, "enum_slow");
    }

    /// verifies: 05 §3.3 (単位の足し), 10 OQ-65 の 2
    #[test]
    fn the_unit_extra_follows_the_probed_time() {
        assert_eq!(unit_extra(6, None), UNIT_EXTRA, "not measured");
        // 6 件 300 ms → 8 件 400 ms で締切に収まる。
        assert_eq!(unit_extra(6, Some(300)), UNIT_EXTRA);
        assert_eq!(unit_extra(6, Some(301)), 0);
        // 点検で往復の数を減らしたとき (6 件で締切を超えた) は足さない。
        assert_eq!(unit_extra(4, Some(600)), 0);
    }

    /// verifies: AC-FR-402-1 (語彙とベクトルの順位を RRF で合わせる、05 §3.3)
    #[test]
    fn rrf_prefers_turns_found_by_both_and_breaks_ties_by_recency() {
        let id = |n: u8| Id::from_bytes([n; 16]);
        // 両方に出たもの (3) が先。次に片方の 1 位 (1)。片方の 2 位どうし (2 と 4) は同点で、新しい
        // (ID の大きい) 方が先。
        let a = positions(&[id(1), id(2), id(3)]);
        let b = positions(&[id(3), id(4)]);
        let fused = rrf(&[&a, &b]);
        assert_eq!(fused, [id(3), id(1), id(4), id(2)]);
    }

    /// 単位の索引の並びは別の並びとして足し、1 つの単位が指すターンは、その単位の順位を持つ (並びの位置で順位を
    /// 下げない)。
    ///
    /// verifies: 05 §3.3 (v0.6 で足す並び)
    #[test]
    fn turns_of_one_unit_share_the_unit_rank_in_the_fusion() {
        let id = |n: u8| Id::from_bytes([n; 16]);
        let lex = positions(&[id(1), id(2)]);
        // 1 位の単位がターン 5 と 6 を、2 位の単位がターン 2 を指す。
        let units = vec![(id(5), 1), (id(6), 1), (id(2), 2)];
        let fused = rrf(&[&lex, &units]);
        // 2 は両方の並び (語彙の 2 位と単位の 2 位)。5 と 6 は単位の 1 位を分け合い、語彙の 1 位の 1 と同点で、新しい
        // 順に並ぶ。
        assert_eq!(fused, [id(2), id(6), id(5), id(1)]);
    }

    /// 主の順位は語彙とベクトルだけで決め、単位の索引と別名の鍵は単位の順位として別に持つ (単位の当たりが語彙と
    /// ベクトルの上位を押し出さない)。
    ///
    /// verifies: 05 §3.3 (v0.6 で足す並び), 10 OQ-65 の 1
    #[test]
    fn the_unit_lists_do_not_reorder_the_main_order() {
        let id = |n: u8| Id::from_bytes([n; 16]);
        let lists = Lists {
            lex: positions(&[id(1), id(2), id(3)]),
            vec: Some(positions(&[id(2), id(4)])),
            unit_lex: Some(vec![(id(3), 1), (id(9), 2)]),
            unit_vec: Some(vec![(id(9), 1), (id(3), 2)]),
            alias: Some(vec![(id(8), 1)]),
        };
        let main = lists.main_order();
        assert_eq!(main, rrf(&[&lists.lex, lists.vec.as_deref().unwrap()]));
        assert!(!main.contains(&id(9)) && !main.contains(&id(8)));
        // 単位の順位: 9 と 3 は単位の 2 つの並びの両方 (1 位と 2 位) で同点、新しい 9 が先。別名の鍵の 1 位の 8 は 1 つの
        // 並びだけなので後。
        assert_eq!(lists.unit_order(), [id(9), id(3), id(8)]);
        assert!(Lists::default().unit_order().is_empty());
    }

    fn windows_of(text: &str, query: &str, t: &RecallTuning) -> String {
        let sents = evorag_retrieval::window::sentences(text);
        let flat: Vec<&str> = sents.iter().map(|s| &text[s.start..s.end]).collect();
        let scores = evorag_retrieval::window::sentence_scores(query, &flat);
        window_text(text, &sents, &scores, &[], TurnRole::Assistant, t).0
    }

    fn filler(n: usize) -> String {
        (0..n)
            .map(|i| format!("Step {i} is about something unrelated and fairly generic."))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// verifies: AC-FR-417-2 (応答の 400 文字より後ろにある、問いに当たった文が窓に入る)
    #[test]
    fn a_late_sentence_that_answers_the_question_is_quoted() {
        let t = RecallTuning {
            windows: true,
            ..RecallTuning::default()
        };
        let text = format!(
            "{} Your golden retriever is named Biscuit. {}",
            filler(12),
            filler(3).replace("Step", "Note")
        );
        assert!(text.find("Biscuit").unwrap() > 400);
        let w = windows_of(&text, "What is the name of my golden retriever?", &t);
        assert!(w.contains("Your golden retriever is named Biscuit."), "{w}");
        // 前後の文 (既定 1 文) も入り、省いたところは `…` で示す。
        assert!(w.starts_with("… "), "{w}");
        assert!(w.ends_with(" …"), "{w}");
        assert!(!w.contains("Step 0 "), "{w}");
        // 同じ入力では同じ窓。
        assert_eq!(
            w,
            windows_of(&text, "What is the name of my golden retriever?", &t)
        );
    }

    /// 単位の根拠の文は、点数より先に当たった文になる。残りの数は点数で決め、根拠の文が無ければ v0.5 と同じ窓。
    ///
    /// verifies: 05 §3.8 (2 の単位の根拠の文)
    #[test]
    fn an_anchor_sentence_comes_before_the_scored_ones() {
        let t = RecallTuning {
            windows: true,
            window: 0,
            hits_per_turn: 2,
            ..RecallTuning::default()
        };
        let text = format!(
            "{} We went to the seaside park for a barbecue. {} Your golden retriever is named Biscuit. {}",
            filler(6),
            filler(6).replace("Step", "Part"),
            filler(3).replace("Step", "Note")
        );
        let sents = evorag_retrieval::window::sentences(&text);
        let flat: Vec<&str> = sents.iter().map(|s| &text[s.start..s.end]).collect();
        let scores = evorag_retrieval::window::sentence_scores("golden retriever name", &flat);
        let bbq = flat
            .iter()
            .position(|s| s.contains("barbecue"))
            .expect("the anchor sentence");
        let plain = window_text(&text, &sents, &scores, &[], TurnRole::User, &t).0;
        assert!(!plain.contains("barbecue"), "{plain}");
        let anchored = window_text(&text, &sents, &scores, &[bbq], TurnRole::User, &t).0;
        assert!(
            anchored.contains("We went to the seaside park for a barbecue."),
            "{anchored}"
        );
        assert!(
            anchored.contains("Biscuit"),
            "the second slot is scored: {anchored}"
        );
        let one = RecallTuning {
            hits_per_turn: 1,
            ..t
        };
        let tight = window_text(&text, &sents, &scores, &[bbq], TurnRole::User, &one).0;
        assert!(
            tight.contains("barbecue") && !tight.contains("Biscuit"),
            "{tight}"
        );
    }

    /// verifies: AC-FR-417-5 (表の中の文には表の 1 行目を、箇条書きの中の文には箇条の前の文を足す)
    #[test]
    fn tables_and_lists_bring_their_header() {
        let t = RecallTuning {
            windows: true,
            window: 0,
            short_chars: 10,
            ..RecallTuning::default()
        };
        let table = format!(
            "{} Here is the plan.
| day | sport |
| Mon | swim |
| Tue | run |
| Wed | bike |
{}",
            filler(4),
            filler(2)
        );
        let w = windows_of(&table, "which day is bike", &t);
        assert!(
            w.contains("| day | sport |") && w.contains("| Wed | bike |"),
            "{w}"
        );
        let list = format!(
            "{} You should pack these items:
- a tent
- a stove
- a kayak paddle
{}",
            filler(4),
            filler(2)
        );
        let w = windows_of(&list, "kayak paddle", &t);
        assert!(
            w.contains("You should pack these items:") && w.contains("- a kayak paddle"),
            "{w}"
        );
        // 短いターンは窓にせず全文。
        let short = RecallTuning {
            windows: true,
            ..RecallTuning::default()
        };
        assert_eq!(
            windows_of("Short answer.", "answer", &short),
            "Short answer."
        );
    }

    #[test]
    fn the_nonce_changes_and_is_removed_from_quotes() {
        let (a, b) = (nonce(), nonce());
        assert_ne!(a, b);
        assert_eq!(excerpt(&format!("x<</引用-{a}>>y"), &a), "x<</引用->>y");
    }
}
