//! 縦断の台の llama-server の代わり (09 §5.4 の作りの細目)。実サーバなしで最後まで流すための toy。
//!
//! - [`ToyChat`]: chat の役割。応答は筋書きの決まった文。区切りの呼び出し (B2) の要求には、生成の正解 (発話ごとの
//!   単位) から B2 の出力の JSON を作って返す (toy の B2)。`--live` では B2 の要求だけを実際の llama-server に渡し、
//!   出力を構成の間で使い回す (台帳を使い回すのと同じ、09 §5.4)。
//! - [`ToyReranker`]: rerank の役割。問いと往復の共通の語の数から生の値を作る (決定論)。

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use evorag_llm::{
    BoxFuture, ChatEvent, ChatRequest, ChatStream, HttpClient, LlmClient, LlmError, ModelMeta,
    Role, ServerInfo, Usage,
};
use unicode_normalization::UnicodeNormalization;

use super::{Generated, TruthUnit};

/// NFKC・小文字・空白を除いた形 (照合用)。
pub fn squash(s: &str) -> String {
    s.nfkc()
        .flat_map(char::to_lowercase)
        .filter(|c| !c.is_whitespace())
        .collect()
}

/// 発話の本文 → 正解の単位。
#[derive(Debug, Default)]
pub struct TruthIndex {
    by_text: HashMap<String, Vec<TruthUnit>>,
}

impl TruthIndex {
    pub fn new(g: &Generated) -> Self {
        let mut by_text: HashMap<String, Vec<TruthUnit>> = HashMap::new();
        for u in g
            .schedule
            .iter()
            .flat_map(|d| &d.sessions)
            .flat_map(|s| &s.utterances)
        {
            if !u.units.is_empty() {
                by_text
                    .entry(squash(&u.text))
                    .or_insert_with(|| u.units.clone());
            }
        }
        Self { by_text }
    }

    /// 文 (B2 の要求の 1 行) の正解の単位。同じ本文が無ければ、含む・含まれる本文のうち最も長いもの。
    fn lookup(&self, sentence: &str) -> &[TruthUnit] {
        let s = squash(sentence);
        if s.is_empty() {
            return &[];
        }
        if let Some(v) = self.by_text.get(&s) {
            return v;
        }
        self.by_text
            .iter()
            .filter(|(k, _)| k.contains(&s) || s.contains(k.as_str()))
            .max_by(|a, b| a.0.len().cmp(&b.0.len()).then(b.0.cmp(a.0)))
            .map_or(&[], |(_, v)| v.as_slice())
    }
}

/// toy の B2: 要求の利用者のメッセージの「[文番号] 本文」の行から、正解の単位を B2 の出力の JSON にする。訂正の
/// 候補はすべて `accept` にする。値と古い値が文の中に無い単位は出さない (B2 の規則、04 §5.2)。
pub fn toy_b2_output(index: &TruthIndex, req: &ChatRequest) -> (String, usize) {
    let user = req
        .messages
        .iter()
        .rev()
        .find(|m| m.role == Role::User)
        .map_or("", |m| m.content.as_str());
    let mut units = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    let mut corrections = Vec::new();
    for line in user.lines() {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix('[') {
            let Some((num, text)) = rest.split_once("] ") else {
                continue;
            };
            let Ok(n) = num.parse::<u32>() else {
                continue;
            };
            for u in index.lookup(text) {
                if !text.contains(&u.v) || (!u.old.is_empty() && !text.contains(&u.old)) {
                    continue;
                }
                units.push(serde_json::json!({
                    "s": n, "l": u.l, "e": u.e, "a": u.a, "v": u.v,
                    "m": "fact", "tn": u.tn, "old": u.old, "when": "",
                }));
                if keys.len() < 8 && !keys.contains(&u.v) {
                    keys.push(u.v.clone());
                }
            }
        } else if let Some(rest) = t
            .strip_prefix("(候補 ")
            .or_else(|| t.strip_prefix("(candidate "))
            && let Some(id) = rest
                .split(')')
                .next()
                .and_then(|x| x.trim().parse::<u32>().ok())
        {
            corrections.push(serde_json::json!({"id": id, "verdict": "accept"}));
        }
    }
    units.truncate(evorag_memory::b2::UNITS_MAX);
    let n = units.len();
    let out = serde_json::json!({"keys": keys, "units": units, "corrections": corrections});
    (out.to_string(), n)
}

/// toy のサーバの `/tokenize` の代わり: コアの見積もり (06 §8 の「`/tokenize` が使えないとき」。全角 1 文字 = 1、
/// ASCII 4 文字 = 1) で数える (09 §5.4)。文字数で数えると、英語の B2 のシステムのメッセージ (約 4,400 文字) だけで
/// B2 の要求の上限 ([`evorag_memory::b2::REQUEST_TOKENS`]) を超え、英語の筋書きで B2 が 1 度も呼ばれない。
fn toy_tokens(text: &str) -> usize {
    evorag_core::estimate(text)
}

/// B2 の要求か (システムのメッセージが出力の型 `units` を説明している)。
fn is_b2(req: &ChatRequest) -> bool {
    req.messages
        .iter()
        .any(|m| m.role == Role::System && m.content.contains("\"units\""))
}

/// B2 の出どころ。
pub enum B2Source {
    /// 生成の正解から作る (既定)。
    Truth(TruthIndex),
    /// 実際の llama-server (`--live`)。
    Live(Arc<HttpClient>),
}

/// 呼び出しの数 (要約に出す)。
#[derive(Debug, Default, Clone, Copy)]
pub struct Calls {
    pub replies: usize,
    pub b2: usize,
    /// 構成の間で使い回した B2 の出力の数 (`--live`)。
    pub b2_cached: usize,
    pub b2_units: usize,
}

#[derive(Default)]
struct Log {
    last_reply: Option<ChatRequest>,
    calls: Calls,
}

/// 構成の間で使い回す B2 の出力 (要求のメッセージ → 出力の本文)。
pub type B2Cache = Arc<Mutex<HashMap<String, String>>>;

/// chat の役割の toy。
pub struct ToyChat {
    info: ServerInfo,
    reply: String,
    b2: Arc<B2Source>,
    cache: B2Cache,
    log: Arc<Mutex<Log>>,
}

/// toy のサーバの能力 (`model_key` は記録の再生と同じ作り方)。
fn toy_info(file: &str, name: &str, meta: (u64, u64, u64)) -> ServerInfo {
    let meta = ModelMeta {
        n_params: Some(meta.0),
        size: Some(meta.1),
        n_vocab: Some(meta.2),
        n_ctx_train: None,
    };
    let path = format!("/toy/{file}");
    ServerInfo {
        build_info: "toy-longitudinal".into(),
        model_key: evorag_llm::model_key(&path, &meta, name),
        model_path: path,
        model_name: name.into(),
        total_slots: 1,
        n_ctx: 16_384,
        meta,
    }
}

impl ToyChat {
    /// `--live` なら、能力は実際のサーバのもの (B2 の台帳の `model_key` が実際のモデルになる)。
    pub async fn new(reply: &str, b2: Arc<B2Source>, cache: B2Cache) -> Result<Self, String> {
        let info = match &*b2 {
            B2Source::Truth(_) => toy_info("chat.gguf", "toy-chat", (1, 2, 3)),
            B2Source::Live(c) => c
                .server_info()
                .await
                .map_err(|e| format!("the live llama-server: {e}"))?,
        };
        Ok(Self {
            info,
            reply: reply.to_owned(),
            b2,
            cache,
            log: Arc::new(Mutex::new(Log::default())),
        })
    }

    pub fn info(&self) -> &ServerInfo {
        &self.info
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Log> {
        lock_log(&self.log)
    }

    /// 最後の応答の要求 (問いの文脈の漏れを見る)。
    pub fn take_last_reply(&self) -> Option<ChatRequest> {
        self.lock().last_reply.take()
    }

    pub fn calls(&self) -> Calls {
        self.lock().calls
    }
}

fn lock_log(log: &Mutex<Log>) -> std::sync::MutexGuard<'_, Log> {
    log.lock().unwrap_or_else(|e| e.into_inner())
}

/// B2 の出力の本文の単位の数 (`units` の並びの長さ)。JSON の前後に別の文字があっても、最初の `{` から最後の `}`
/// までを読む。読めなければ 0。
fn output_units(text: &str) -> usize {
    let (Some(from), Some(to)) = (text.find('{'), text.rfind('}')) else {
        return 0;
    };
    text.get(from..=to)
        .and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok())
        .and_then(|v| v.get("units").and_then(|u| u.as_array()).map(Vec::len))
        .unwrap_or(0)
}

fn cache_key(req: &ChatRequest) -> String {
    let mut k = String::new();
    for m in &req.messages {
        k.push_str(match m.role {
            Role::System => "\u{1}S",
            Role::User => "\u{1}U",
            Role::Assistant => "\u{1}A",
        });
        k.push_str(&m.content);
    }
    k
}

impl LlmClient for ToyChat {
    fn health(&self) -> BoxFuture<'_, Result<(), LlmError>> {
        Box::pin(async move {
            match &*self.b2 {
                B2Source::Truth(_) => Ok(()),
                B2Source::Live(c) => c.health().await,
            }
        })
    }

    fn server_info(&self) -> BoxFuture<'_, Result<ServerInfo, LlmError>> {
        Box::pin(async move { Ok(self.info.clone()) })
    }

    fn count_tokens<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<usize, LlmError>> {
        Box::pin(async move {
            match &*self.b2 {
                B2Source::Truth(_) => Ok(toy_tokens(text)),
                B2Source::Live(c) => c.count_tokens(text).await,
            }
        })
    }

    fn chat(&self, req: ChatRequest) -> BoxFuture<'_, Result<Box<dyn ChatStream>, LlmError>> {
        Box::pin(async move {
            if !is_b2(&req) {
                let mut log = self.lock();
                log.calls.replies += 1;
                log.last_reply = Some(req);
                return Ok(one_shot(self.reply.clone()));
            }
            match &*self.b2 {
                B2Source::Truth(index) => {
                    let (text, n) = toy_b2_output(index, &req);
                    let mut log = self.lock();
                    log.calls.b2 += 1;
                    log.calls.b2_units += n;
                    Ok(one_shot(text))
                }
                B2Source::Live(client) => {
                    let key = cache_key(&req);
                    let cached = self
                        .cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&key)
                        .cloned();
                    if let Some(text) = cached {
                        let mut log = self.lock();
                        log.calls.b2_cached += 1;
                        log.calls.b2_units += output_units(&text);
                        return Ok(one_shot(text));
                    }
                    self.lock().calls.b2 += 1;
                    let inner = client.chat(req).await?;
                    Ok(Box::new(Recording {
                        inner,
                        buf: String::new(),
                        key,
                        cache: self.cache.clone(),
                        log: self.log.clone(),
                    }) as Box<dyn ChatStream>)
                }
            }
        })
    }
}

/// 決まった本文を 1 度に返して終える。
fn one_shot(text: String) -> Box<dyn ChatStream> {
    #[allow(clippy::cast_possible_truncation)]
    let completion = (text.chars().count() / 4) as u64;
    Box::new(OneShot {
        steps: VecDeque::from([
            ChatEvent::Delta(text),
            ChatEvent::Done {
                finish_reason: Some("stop".into()),
                usage: Some(Usage {
                    prompt_tokens: 100,
                    completion_tokens: completion.max(1),
                    processed: None,
                }),
            },
        ]),
    })
}

struct OneShot {
    steps: VecDeque<ChatEvent>,
}

impl ChatStream for OneShot {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<ChatEvent, LlmError>>> {
        Box::pin(async move { self.steps.pop_front().map(Ok) })
    }
}

/// 実際の B2 の出力を、終わったら構成の間の使い回しに残し、単位の数を数える。
struct Recording {
    inner: Box<dyn ChatStream>,
    buf: String,
    key: String,
    cache: B2Cache,
    log: Arc<Mutex<Log>>,
}

impl ChatStream for Recording {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<ChatEvent, LlmError>>> {
        Box::pin(async move {
            let ev = self.inner.next().await;
            match &ev {
                Some(Ok(ChatEvent::Delta(t))) => self.buf.push_str(t),
                Some(Ok(ChatEvent::Done { finish_reason, .. }))
                    if finish_reason.as_deref() != Some("length") =>
                {
                    lock_log(&self.log).calls.b2_units += output_units(&self.buf);
                    self.cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(std::mem::take(&mut self.key), std::mem::take(&mut self.buf));
                }
                _ => {}
            }
            ev
        })
    }
}

// ---- リランカー ----

/// 英語の機能語 (toy のリランカーの語から除く)。
const STOP: &[&str] = &[
    "the", "and", "you", "your", "for", "are", "was", "what", "which", "how", "with", "this",
    "that", "have", "has", "from", "does", "did", "again", "these", "days", "now", "any", "can",
    "got", "will", "keep", "mind", "about", "like", "best", "remember",
];

/// 漢字か (CJK 統合漢字・拡張 A・互換漢字と踊り字の「々」)。
fn is_kanji(c: char) -> bool {
    matches!(c, '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}' | '\u{F900}'..='\u{FAFF}' | '々')
}

/// toy のリランカーの語 (09 §5.4 の「実サーバなしの既定」): 英数字は 3 文字以上の語 (機能語を除く)。漢字は続いた
/// 漢字の 2 文字の組 (続いた漢字が 1 文字だけならその 1 文字)。それ以外は平仮名と記号を除いた 1 文字ずつ。
pub(super) fn terms(s: &str) -> HashSet<String> {
    let norm: String = s.nfkc().flat_map(char::to_lowercase).collect();
    let mut out = HashSet::new();
    let mut word = String::new();
    let mut kanji: Vec<char> = Vec::new();
    let flush = |w: &mut String, out: &mut HashSet<String>| {
        if w.chars().count() >= 3 && !STOP.contains(&w.as_str()) {
            out.insert(std::mem::take(w));
        } else {
            w.clear();
        }
    };
    let flush_kanji = |k: &mut Vec<char>, out: &mut HashSet<String>| {
        if let [one] = k.as_slice() {
            out.insert(one.to_string());
        } else {
            out.extend(k.windows(2).map(|p| p.iter().collect::<String>()));
        }
        k.clear();
    };
    for c in norm.chars() {
        if is_kanji(c) {
            flush(&mut word, &mut out);
            kanji.push(c);
            continue;
        }
        flush_kanji(&mut kanji, &mut out);
        if c.is_ascii_alphanumeric() {
            word.push(c);
            continue;
        }
        flush(&mut word, &mut out);
        let hiragana = ('\u{3040}'..='\u{309F}').contains(&c) || c == 'ー';
        if !c.is_ascii() && c.is_alphanumeric() && !hiragana {
            out.insert(c.to_string());
        }
    }
    flush(&mut word, &mut out);
    flush_kanji(&mut kanji, &mut out);
    out
}

/// toy のリランカーの生の値: 共通の語の数 × 2 − 3 (語が 2 つ重なると 1、1 つで −1、無ければ −3)。
pub fn toy_score(query: &str, document: &str) -> f32 {
    let q = terms(query);
    let d = terms(document);
    #[allow(clippy::cast_precision_loss)]
    let shared = q.intersection(&d).count() as f32;
    shared * 2.0 - 3.0
}

/// 台が置く較正のしきい値と帯の下限 (toy のリランカーの目盛り。語が 3 つ重なれば添え、1 つなら帯に出す、05 §3.7 の
/// 形)。
pub const TOY_THRESHOLD: f64 = 3.0;
pub const TOY_BAND_LOW: f64 = -1.0;

/// rerank の役割の toy。
pub struct ToyReranker {
    info: ServerInfo,
}

impl ToyReranker {
    pub fn new() -> Self {
        Self {
            info: toy_info("rr.gguf", "toy-rr", (5, 6, 7)),
        }
    }

    pub fn info(&self) -> &ServerInfo {
        &self.info
    }
}

impl LlmClient for ToyReranker {
    fn health(&self) -> BoxFuture<'_, Result<(), LlmError>> {
        Box::pin(async { Ok(()) })
    }

    fn server_info(&self) -> BoxFuture<'_, Result<ServerInfo, LlmError>> {
        Box::pin(async move { Ok(self.info.clone()) })
    }

    fn count_tokens<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<usize, LlmError>> {
        Box::pin(async move { Ok(toy_tokens(text)) })
    }

    fn chat(&self, _req: ChatRequest) -> BoxFuture<'_, Result<Box<dyn ChatStream>, LlmError>> {
        Box::pin(async {
            Err(LlmError::Http {
                status: 501,
                body: "toy reranker: no chat".into(),
            })
        })
    }

    fn rerank<'a>(
        &'a self,
        query: &'a str,
        documents: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<f32>, LlmError>> {
        Box::pin(async move { Ok(documents.iter().map(|d| toy_score(query, d)).collect()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use evorag_llm::{ChatMessage, Generation};

    fn req(system: &str, user: &str) -> ChatRequest {
        ChatRequest {
            messages: vec![
                ChatMessage::new(Role::System, system),
                ChatMessage::new(Role::User, user),
            ],
            generation: Generation::default(),
            id_slot: None,
            model: None,
            extra: evorag_llm::RequestExtra::new(),
        }
    }

    #[test]
    fn the_toy_b2_returns_the_truth_units_of_the_numbered_sentences() {
        let mut index = TruthIndex::default();
        index.by_text.insert(
            squash("仙台から札幌に引っ越しました。"),
            vec![TruthUnit {
                l: "world".into(),
                e: "self".into(),
                a: "residence".into(),
                v: "札幌".into(),
                tn: "current".into(),
                old: "仙台".into(),
            }],
        );
        let r = req(
            "... {\"keys\": [...], \"units\": [...]} ...",
            "[1] 今日は寒いです。\n[2] 仙台から札幌に引っ越しました。\n\n訂正の候補:\n(候補 1) 文 [2]、型「から」、新しい側「札幌」",
        );
        assert!(is_b2(&r));
        let (out, n) = toy_b2_output(&index, &r);
        assert_eq!(n, 1);
        let v: serde_json::Value = serde_json::from_str(&out).expect("json");
        assert_eq!(v["units"][0]["s"], 2);
        assert_eq!(v["units"][0]["v"], "札幌");
        assert_eq!(v["units"][0]["old"], "仙台");
        assert_eq!(v["corrections"][0]["verdict"], "accept");
        assert!(!is_b2(&req("you are a helpful assistant", "hi")));
    }

    /// toy の数え方で、どの言語の B2 のシステムのメッセージも要求の上限に収まり、利用者のメッセージに予算が残る
    /// (文字数で数えていたときは、英語の筋書きで B2 が 1 度も呼ばれなかった)。
    #[test]
    fn the_toy_token_count_leaves_a_b2_budget_in_every_language() {
        use evorag_memory::b2::{Counting, Input, Layout, Pair, Text, user_budget};
        use evorag_types::{Id, PromptLanguage};
        for (language, text) in [
            (PromptLanguage::Ja, "仙台から札幌に引っ越しました。"),
            (PromptLanguage::En, "I moved from Leeds to York last month."),
        ] {
            let pairs = [Pair {
                utterance: Text {
                    turn: Id::from_bytes([1; 16]),
                    rev: 0,
                    text,
                    hidden: &[],
                },
                reply: None,
            }];
            let layout = Layout::new(&Input {
                language,
                pairs: &pairs,
                candidates: &[],
                correction_version: 1,
            })
            .expect("a layout");
            let system = toy_tokens(layout.system());
            assert!(
                user_budget(system, Counting::Exact) >= 1_000,
                "{language:?}: the system message takes {system} of {} tokens",
                evorag_memory::b2::REQUEST_TOKENS
            );
        }
    }

    /// 漢字は続いた 2 文字の組を語にし、1 文字ずつは語にしない (09 §5.4、OQ-64 の 5 の (e))。
    #[test]
    fn kanji_make_pairs_of_two_characters() {
        let t = terms("図書館で司書。月");
        for w in ["図書", "書館", "司書", "月"] {
            assert!(t.contains(w), "{w}: {t:?}");
        }
        for w in ["図", "書", "館", "司"] {
            assert!(!t.contains(w), "{w}: {t:?}");
        }
        // 片仮名は 1 文字ずつのまま、平仮名は語にしない。
        let t = terms("ミカは");
        assert_eq!(t, HashSet::from(["ミ".to_owned(), "カ".to_owned()]));
        // 1 文字だけ重なる漢字の語では帯の下限 (語 1 つ) にとどまり、別の漢字の組は重ならない。
        assert!((toy_score("私の仕事は何?", "仕事は司書です。") - -1.0).abs() < f32::EPSILON);
        assert!((toy_score("図書館", "図面と書類") - -3.0).abs() < f32::EPSILON);
    }

    #[test]
    fn a_live_b2_output_counts_its_units() {
        assert_eq!(output_units("{\"keys\": [], \"units\": [{}, {}]}"), 2);
        assert_eq!(output_units("text {\"units\": [{}]} tail"), 1);
        assert_eq!(output_units("no json"), 0);
    }

    #[test]
    fn the_toy_reranker_counts_shared_terms() {
        assert!(toy_score("私が住んでいる街は?", "住んでいる街は札幌です。") >= 1.0);
        assert!(toy_score("月までの距離は?", "住んでいる街は札幌です。") < 0.0);
        assert!(toy_score("Which city do I live in now?", "I live in Leeds city.") >= 1.0);
        assert!(toy_score("the and you", "the and you") < 0.0);
    }
}
