//! 事例の走らせる側の偽の llama-server (09 §3.3 の記録と再生)。答えは段の順に積んだもの (台帳の段の B2 の出力と、
//! `send` の段の応答) を順に返す。サーバの能力 (`/props`・`/v1/models`・埋め込み) は記録の再生 (`ReplayClient`) に任せ、
//! 要求の数と、答えを積んでいないのに来た要求 (事例に無い呼び出し) を数える。`call` の段の答えは、本文の途中までを
//! 流してから、止められる (ストリームを落とされる) まで待つ ([`Shared::push_hanging`])。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use evorag_llm::replay::ReplayClient;
use evorag_llm::{BoxFuture, ChatEvent, ChatRequest, ChatStream, LlmClient, LlmError, ServerInfo};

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

/// 積んだ答えの本体。
enum Script {
    /// 記録の再生の形の答え ([`finished`])。
    Replay(String),
    /// 本文 (の途中まで) を 1 つの断片で流し、止められるまで待つ答え。
    Hang(String),
    /// 出力の無い答え (4xx、04 §5.2.1 の「失敗の扱い」)。要求を記録する (v0.6 のコアは `request_rejected` の
    /// `failed` の台帳を書く)。
    Reject,
}

/// 止められるまで待つ答えの様子。
#[derive(Default)]
struct Hang {
    /// 本文を流し終え、次の出来事を待たれている。
    waiting: bool,
    /// ストリームを落とされた (止められた)。
    dropped: bool,
    /// 落とされた時刻 (`sleep` の停止の `stop_within_ms`)。
    dropped_at: Option<std::time::Instant>,
    /// 落とされたときに 1 回だけ呼ぶ関数。
    on_stop: Option<Box<dyn FnOnce() + Send>>,
    /// 放す知らせ (放すと、ストリームは本文の後で終わる)。
    release: Arc<tokio::sync::Notify>,
}

/// サーバの間で共有する答えの列と記録 (chat と memory のサーバが同じ列から答える)。
#[derive(Default)]
pub struct Shared {
    /// (種類, 要求の本文に含まれるはずの文字列 (区切りの最初の発話), 答え)。
    queue: Mutex<VecDeque<(Answer, Option<String>, Script)>>,
    log: Mutex<Vec<Logged>>,
    hang: Arc<Mutex<Hang>>,
    /// 次の先読みの要求 (生成を 1 トークンに限る要求、05 §4.5) を止められるまで待たせるか (`prefetch` の段)。
    warm_armed: Mutex<bool>,
    /// 止められるまで待つ先読みの要求の様子。
    warm: Arc<Mutex<Hang>>,
    /// 事例に無い呼び出しに、4xx でなく 5xx (一時の失敗) で答えるか。v0.6 は 4xx の区切りに `request_rejected` の
    /// `failed` の台帳を書く (04 §5.2.1) ので、その区切りを後の段で呼ぶ事例では、台帳を書かせない 5xx にする
    /// (5xx はその回の裏の処理を終えるので、後に呼ぶ区切りがある事例では使わない)。
    transient_extra: bool,
}

impl Shared {
    /// 事例に無い呼び出しに 5xx で答える列 ([`Shared::transient_extra`])。
    pub fn transient_extra() -> Self {
        Self {
            transient_extra: true,
            ..Self::default()
        }
    }

    /// 答えを積む。`needle` があれば、本文にそれを含む要求 (その区切りの B2 の呼び出し) にだけ答える。
    pub fn push(&self, answer: Answer, needle: Option<String>, script: String) {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back((answer, needle, Script::Replay(script)));
    }

    /// 区切りの呼び出しに、本文 `text` を流してから止められるまで待つ答えを積む (`call` の段)。落とされたら
    /// `on_stop` を呼ぶ。
    pub fn push_hanging(
        &self,
        needle: Option<String>,
        text: String,
        on_stop: Box<dyn FnOnce() + Send>,
    ) {
        *self.hang() = Hang {
            on_stop: Some(on_stop),
            ..Hang::default()
        };
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back((Answer::Ledger, needle, Script::Hang(text)));
    }

    /// 区切りの呼び出しに、出力の無い答え (4xx) を積む (続く台帳の段の無い `call` の段。要求だけを記録する)。
    pub fn push_rejected(&self, needle: Option<String>) {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back((Answer::Ledger, needle, Script::Reject));
    }

    fn hang(&self) -> MutexGuard<'_, Hang> {
        self.hang.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn warm(&self) -> MutexGuard<'_, Hang> {
        self.warm.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 次の先読みの要求を、止められる (ストリームを落とされる) まで待たせる (`prefetch` の段、飛んでいる先読み)。
    pub fn hang_next_warm(&self) {
        *self.warm() = Hang::default();
        *self.warm_armed.lock().unwrap_or_else(|e| e.into_inner()) = true;
    }

    /// 待たせた先読みの要求が、次の出来事を待たれているか。
    pub fn warm_waiting(&self) -> bool {
        self.warm().waiting
    }

    /// 待たせた先読みの要求のストリームが落とされたか。
    pub fn warm_dropped(&self) -> bool {
        self.warm().dropped
    }

    /// 待たせた先読みの要求を放し (止められていなければ、ストリームを終える)、まだ届いていない待たせ方を取り消す。
    /// 世代を上げるだけで先読みを止めない操作 (private など) の後も、裏の task を終えさせるため。
    pub fn release_warm(&self) {
        *self.warm_armed.lock().unwrap_or_else(|e| e.into_inner()) = false;
        self.warm().release.notify_one();
    }

    /// 待つ答えが本文を流し終え、次の出来事を待たれているか。
    pub fn hang_waiting(&self) -> bool {
        self.hang().waiting
    }

    /// 待つ答えのストリームが落とされたか。
    pub fn hang_dropped(&self) -> bool {
        self.hang().dropped
    }

    /// 待つ答えのストリームが落とされた時刻 (落とされていなければ `None`)。
    pub fn hang_dropped_at(&self) -> Option<std::time::Instant> {
        self.hang().dropped_at
    }

    /// 落とされたときの関数を捨てる (呼ばれなかったとき。関数が持つコアの複製を手放す)。
    pub fn clear_on_stop(&self) {
        drop(self.hang().on_stop.take());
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
        // ASCII の文字は 4 文字で 1 トークン、ほかは 1 文字で 1 トークンに数える (記録の再生の既定の数え方は 1 文字で
        // 1 トークンで、`lang = "en"` の事例では B2 の英語のプロンプトだけで要求の予算を超え、区切りを呼ばない)。
        let ascii = text.chars().filter(char::is_ascii).count();
        let n = text.chars().count() - ascii + ascii.div_ceil(4);
        Box::pin(async move { Ok(n) })
    }

    fn chat(&self, req: ChatRequest) -> BoxFuture<'_, Result<Box<dyn ChatStream>, LlmError>> {
        // 次のターンを先に処理させる要求 (生成を 1 トークンに限る、05 §4.5) は、答えの列を使わない。
        if req.generation.max_tokens == Some(1) {
            let armed = std::mem::take(
                &mut *self
                    .shared
                    .warm_armed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()),
            );
            if armed {
                let slot = self.shared.warm.clone();
                let release = self.shared.warm().release.clone();
                return Box::pin(async move {
                    Ok(Box::new(Hanging {
                        text: None,
                        slot,
                        release,
                    }) as Box<dyn ChatStream>)
                });
            }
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
        let shared = self.shared.clone();
        Box::pin(async move {
            let script = match next {
                Some((_, _, Script::Hang(text))) => {
                    let release = shared.hang().release.clone();
                    return Ok(Box::new(Hanging {
                        text: Some(text),
                        slot: shared.hang.clone(),
                        release,
                    }) as Box<dyn ChatStream>);
                }
                Some((_, _, Script::Replay(s))) => Some(s),
                Some((_, _, Script::Reject)) => {
                    return Err(LlmError::Http {
                        status: 400,
                        body: "the case writes no ledger for this call".into(),
                    });
                }
                None => None,
            };
            let Some(script) = script else {
                // 事例に無い呼び出し: 出力の無い答え (4xx、04 §5.2.1 の `failed`) を返す。走らせる側が数えて知らせる。
                // 台帳を書かせない事例では 5xx (一時の失敗) にする ([`Shared::transient_extra`])。
                return Err(LlmError::Http {
                    status: if shared.transient_extra { 503 } else { 400 },
                    body: "the case has no answer for this request".into(),
                });
            };
            let one = ReplayClient::from_json(&format!(r#"{{{props}, "chats": [{script}]}}"#))
                .expect("a cassette");
            one.chat(req).await
        })
    }
}

/// 本文を 1 つの断片で流し、その後は止められる (落とされる) まで次の出来事を返さないストリーム (`call` の段)。
struct Hanging {
    text: Option<String>,
    /// この答えの様子 (区切りの呼び出しか先読みの要求か)。
    slot: Arc<Mutex<Hang>>,
    release: Arc<tokio::sync::Notify>,
}

impl Hanging {
    fn state(&self) -> MutexGuard<'_, Hang> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl ChatStream for Hanging {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<ChatEvent, LlmError>>> {
        if let Some(t) = self.text.take() {
            return Box::pin(async move { Some(Ok(ChatEvent::Delta(t))) });
        }
        self.state().waiting = true;
        let release = self.release.clone();
        Box::pin(async move {
            release.notified().await;
            None
        })
    }
}

impl Drop for Hanging {
    fn drop(&mut self) {
        let f = {
            let mut h = self.state();
            h.dropped = true;
            h.dropped_at = Some(std::time::Instant::now());
            h.on_stop.take()
        };
        if let Some(f) = f {
            f();
        }
    }
}
