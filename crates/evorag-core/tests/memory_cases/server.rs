//! 事例の走らせる側の偽の llama-server (09 §3.3 の記録と再生)。答えは段の順に積んだもの (台帳の段の B2 の出力と、
//! `send` の段の応答) を順に返す。サーバの能力 (`/props`・`/v1/models`・埋め込み) は記録の再生 (`ReplayClient`) に任せ、
//! 要求の数と、答えを積んでいないのに来た要求 (事例に無い呼び出し) を数える。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use evorag_llm::replay::ReplayClient;
use evorag_llm::{BoxFuture, ChatRequest, ChatStream, LlmClient, LlmError, ServerInfo};

/// 積んだ答えの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// 区切りの呼び出し (B2) の出力。
    Ledger,
    /// chat の応答 (`send`)。
    Reply,
}

/// 受けた要求 1 つと、答えた種類 (積んでいなければ `None`)。
#[derive(Debug, Clone)]
pub struct Logged {
    pub request: ChatRequest,
    pub answer: Option<Answer>,
}

/// サーバの間で共有する答えの列と記録 (chat と memory のサーバが同じ列から答える)。
#[derive(Default)]
pub struct Shared {
    /// (種類, 要求の本文に含まれるはずの文字列 (区切りの最初の発話), 答え)。
    queue: Mutex<VecDeque<(Answer, Option<String>, String)>>,
    log: Mutex<Vec<Logged>>,
}

impl Shared {
    /// 答えを積む。`needle` があれば、本文にそれを含む要求 (その区切りの B2 の呼び出し) にだけ答える。
    pub fn push(&self, answer: Answer, needle: Option<String>, script: String) {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back((answer, needle, script));
    }

    /// まだ使っていない答えの数。
    pub fn left(&self) -> usize {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// 使わなかった答えを捨てる。
    pub fn clear(&self) {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// 受けた要求 (順に)。
    pub fn log(&self) -> Vec<Logged> {
        self.log.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn count(&self) -> usize {
        self.log.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

/// 偽の llama-server 1 つ。
pub struct Server {
    replay: ReplayClient,
    props: String,
    shared: Arc<Shared>,
}

/// `file` のモデルを動かしているサーバの `/props` と `/v1/models` (記録の再生の形)。
fn head(file: &str, size: u64, healthy: bool) -> String {
    format!(
        r#""props": {{"build_info": "b1-test", "model_path": "/m/{file}", "total_slots": 1,
                     "default_generation_settings": {{"n_ctx": 8192}}}},
          "models": {{"data": [{{"id": "{file}", "meta": {{"n_params": 1, "size": {size}, "n_vocab": 3}}}}]}},
          "health": {healthy}"#
    )
}

impl Server {
    pub fn new(file: &str, size: u64, healthy: bool, shared: Arc<Shared>) -> Self {
        let props = head(file, size, healthy);
        let replay = ReplayClient::from_json(&format!("{{{props}}}")).expect("a cassette");
        Self {
            replay,
            props,
            shared,
        }
    }
}

/// 生成を終えた答え。
pub fn finished(text: &str) -> String {
    format!(
        r#"{{"events": [{{"delta": {}}}, {{"done": {{"prompt_tokens": 120, "completion_tokens": 30}}}}]}}"#,
        serde_json::to_string(text).expect("a string")
    )
}

impl LlmClient for Server {
    fn health(&self) -> BoxFuture<'_, Result<(), LlmError>> {
        self.replay.health()
    }

    fn server_info(&self) -> BoxFuture<'_, Result<ServerInfo, LlmError>> {
        self.replay.server_info()
    }

    fn count_tokens<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<usize, LlmError>> {
        self.replay.count_tokens(text)
    }

    fn chat(&self, req: ChatRequest) -> BoxFuture<'_, Result<Box<dyn ChatStream>, LlmError>> {
        // 次のターンを先に処理させる要求 (生成を 1 トークンに限る、05 §4.5) は、答えの列を使わない。
        if req.generation.max_tokens == Some(1) {
            return self.replay.chat(req);
        }
        let text: String = req
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let next = {
            let mut q = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.iter()
                .position(|(_, n, _)| n.as_ref().is_none_or(|n| text.contains(n.as_str())))
                .and_then(|i| q.remove(i))
        };
        self.shared
            .log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Logged {
                request: req.clone(),
                answer: next.as_ref().map(|(a, _, _)| *a),
            });
        let props = self.props.clone();
        Box::pin(async move {
            let Some((_, _, script)) = next else {
                // 事例に無い呼び出し: 出力の無い答え (4xx、04 §5.2.1 の `failed`) を返す。走らせる側が数えて知らせる。
                return Err(LlmError::Http {
                    status: 400,
                    body: "the case has no answer for this request".into(),
                });
            };
            let one = ReplayClient::from_json(&format!(r#"{{{props}, "chats": [{script}]}}"#))
                .expect("a cassette");
            one.chat(req).await
        })
    }
}
