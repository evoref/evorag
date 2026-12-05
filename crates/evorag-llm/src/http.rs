//! HTTP の実装 (reqwest、TLS なし、プロキシなし)。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::endpoint::Endpoint;
use crate::model_key::model_key;
use crate::sse::SseParser;
use crate::types::{ChatEvent, ChatRequest, ModelMeta, ServerInfo};
use crate::{BoxFuture, ChatStream, LlmClient, LlmError};

/// 再試行の待ち時間 (06 §7: 0.5 s、1 s、2 s の 3 回)。
#[derive(Debug, Clone)]
pub struct RetryPolicy {
    pub delays: Vec<Duration>,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            delays: vec![
                Duration::from_millis(500),
                Duration::from_secs(1),
                Duration::from_secs(2),
            ],
        }
    }
}

/// ルーターモードで、読み込みの終わりを待つ長さ (06 §2。`meta` が出るまで)。
const LOAD_WAIT: Duration = Duration::from_secs(120);

pub struct HttpClient {
    endpoint: Endpoint,
    http: reqwest::Client,
    retry: RetryPolicy,
    /// ルーターモードで使うモデルの名前 (設定の `llm.<役割>.model`、06 §2)。
    model: Option<String>,
    /// 繋いだ先がルーターだった (`server_info` で見分ける)。真のときだけ、すべての要求に名前を付ける。
    router: AtomicBool,
}

impl HttpClient {
    pub fn new(endpoint: Endpoint, retry: RetryPolicy) -> Result<Self, LlmError> {
        let http = reqwest::Client::builder()
            // 外へ通信するのは設定した llama-server だけ (P2)。環境変数のプロキシも使わない。
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .build()
            .map_err(|e| LlmError::BadEndpoint(e.to_string()))?;
        Ok(Self {
            endpoint,
            http,
            retry,
            model: None,
            router: AtomicBool::new(false),
        })
    }

    /// ルーターモードのときに使うモデルの名前を付ける。ルーターでない llama-server では使わない。
    #[must_use]
    pub fn with_model(mut self, model: Option<String>) -> Self {
        self.model = model.filter(|m| !m.trim().is_empty());
        self
    }

    /// ルーターに付けるモデルの名前 (ルーターと分かった後だけ)。
    fn routed(&self) -> Option<&str> {
        self.model
            .as_deref()
            .filter(|_| self.router.load(Ordering::Relaxed))
    }

    /// GET。ルーターなら `?model=` を付ける。
    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        let mut url = self.endpoint.join(path);
        if let Some(m) = self.routed() {
            url.query_pairs_mut().append_pair("model", m);
        }
        self.auth(self.http.get(url))
    }

    /// 名前を付けない GET (ルーターそのものの `/props` と `/v1/models`)。
    fn get_plain(&self, path: &str) -> reqwest::RequestBuilder {
        self.auth(self.http.get(self.endpoint.join(path)))
    }

    /// POST の本文に、ルーターならモデルの名前を足す。
    fn body(&self, mut v: Value) -> Value {
        if let (Some(m), Some(o)) = (self.routed(), v.as_object_mut()) {
            o.entry("model").or_insert_with(|| m.into());
        }
        v
    }

    /// ルーターの `/v1/models` の、名前の一覧。
    fn model_ids(models: &Value) -> Vec<String> {
        models
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|m| m.get("id").and_then(Value::as_str).map(str::to_owned))
            .collect()
    }

    /// ルーターが持つモデルの名前 (setup が役割の候補を出すため)。ルーターでなければ `None`。
    pub async fn router_models(&self) -> Result<Option<Vec<String>>, LlmError> {
        let props = self.json(|| self.get_plain("/props")).await?;
        if !is_router(&props) {
            return Ok(None);
        }
        let models = self.json(|| self.get_plain("/v1/models")).await?;
        Ok(Some(Self::model_ids(&models)))
    }

    /// ルーターの、名前を付けたモデルの能力を読む。読み込んでいなければ、読み込みを待つ (06 §2)。
    async fn routed_server_info(&self, name: &str) -> Result<ServerInfo, LlmError> {
        let started = std::time::Instant::now();
        loop {
            // `/props?model=…` が読み込みを始める (autoload)。知らない名前は 400。
            let props = match self.json(|| self.get("/props")).await {
                Ok(p) => p,
                Err(LlmError::Http { status: 400, body }) => {
                    return Err(LlmError::RouterModel {
                        model: name.to_owned(),
                        detail: body,
                    });
                }
                Err(e) => return Err(e),
            };
            let models = self.json(|| self.get_plain("/v1/models")).await?;
            let entry = models.get("data").and_then(Value::as_array).and_then(|d| {
                d.iter()
                    .find(|m| m.get("id").and_then(Value::as_str) == Some(name))
            });
            if entry.is_some_and(|m| m.get("meta").is_some_and(Value::is_object)) {
                let only = json!({"data": [entry.cloned().unwrap_or_default()]});
                return parse_server_info(&props, &only);
            }
            if started.elapsed() >= LOAD_WAIT {
                return Err(LlmError::RouterModel {
                    model: name.to_owned(),
                    detail: "the model did not finish loading".into(),
                });
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.auth(self.http.post(self.endpoint.join(path)))
    }

    fn auth(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self.endpoint.api_key() {
            Some(k) => rb.bearer_auth(k),
            None => rb,
        }
    }

    /// 送って、2xx の応答を返す。接続の失敗と 5xx だけを再試行する (06 §7、FR-507)。
    async fn send(
        &self,
        make: impl Fn() -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, LlmError> {
        let mut attempt = 0;
        loop {
            let result = make().send().await;
            let retryable = match &result {
                Err(e) => e.is_connect() || e.is_timeout(),
                Ok(r) => r.status().is_server_error(),
            };
            if retryable && attempt < self.retry.delays.len() {
                tokio::time::sleep(self.retry.delays[attempt]).await;
                attempt += 1;
                continue;
            }
            return match result {
                Err(e) => Err(LlmError::Connect(e.to_string())),
                Ok(r) if r.status().is_success() => Ok(r),
                Ok(r) => {
                    let status = r.status().as_u16();
                    let body = r.text().await.unwrap_or_default();
                    Err(LlmError::Http {
                        status,
                        body: body.chars().take(500).collect(),
                    })
                }
            };
        }
    }

    async fn json(&self, make: impl Fn() -> reqwest::RequestBuilder) -> Result<Value, LlmError> {
        let r = self.send(make).await?;
        let bytes = r
            .bytes()
            .await
            .map_err(|e| LlmError::Protocol(e.to_string()))?;
        serde_json::from_slice(&bytes).map_err(|e| LlmError::Protocol(format!("bad JSON: {e}")))
    }
}

/// `/props` (名前を付けない) が、ルーターモードの llama-server のものか (06 §2)。
fn is_router(props: &Value) -> bool {
    props.get("role").and_then(Value::as_str) == Some("router")
}

/// `/props` と `/v1/models` の JSON から能力を読む (06 §3)。
pub(crate) fn parse_server_info(props: &Value, models: &Value) -> Result<ServerInfo, LlmError> {
    let missing = |what: &str| LlmError::Protocol(format!("missing {what}"));
    let n_ctx = props
        .pointer("/default_generation_settings/n_ctx")
        .and_then(Value::as_u64)
        .ok_or_else(|| missing("default_generation_settings.n_ctx in /props"))?;
    let total_slots = props
        .get("total_slots")
        .and_then(Value::as_u64)
        .unwrap_or(1);
    let model_path = props
        .get("model_path")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let build_info = props
        .get("build_info")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let first = models
        .pointer("/data/0")
        .ok_or_else(|| missing("data[0] in /v1/models"))?;
    let model_name = first
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let m = first.get("meta");
    let num = |k: &str| m.and_then(|m| m.get(k)).and_then(Value::as_u64);
    let meta = ModelMeta {
        n_params: num("n_params"),
        size: num("size"),
        n_vocab: num("n_vocab"),
        n_ctx_train: num("n_ctx_train"),
    };
    let key = model_key(&model_path, &meta, &model_name);
    Ok(ServerInfo {
        build_info,
        model_path,
        model_name,
        total_slots: u32::try_from(total_slots).unwrap_or(u32::MAX),
        n_ctx: u32::try_from(n_ctx).unwrap_or(u32::MAX),
        meta,
        model_key: key,
    })
}

pub(crate) fn chat_body(req: &ChatRequest) -> Value {
    let g = &req.generation;
    let mut body = json!({
        "messages": req.messages,
        "stream": true,
        "stream_options": {"include_usage": true},
        "temperature": g.temperature,
        "top_p": g.top_p,
    });
    let o = body.as_object_mut().expect("object");
    if let Some(m) = g.max_tokens {
        o.insert("max_tokens".into(), m.into());
    }
    if let Some(s) = g.seed {
        o.insert("seed".into(), s.into());
    }
    if let Some(s) = req.id_slot {
        o.insert("id_slot".into(), s.into());
    }
    if let Some(m) = &req.model {
        o.insert("model".into(), m.clone().into());
    }
    for (k, v) in &req.extra {
        // evorag が決めた項目は上書きしない (07 §4.2)。
        if !o.contains_key(k) {
            o.insert(k.clone(), v.clone());
        }
    }
    // 思考を本文と分けて返させる (06 §6.1、v0.6)。思考が本文に混ざると、B2 の読み取りと保存が壊れるため。
    // 設定の付け足しに `reasoning_format` があれば、そちらを使う。
    o.entry(REASONING_FORMAT_KEY)
        .or_insert_with(|| REASONING_FORMAT.into());
    body
}

/// 思考の分け方を指す要求の項目の名前 (llama-server)。
const REASONING_FORMAT_KEY: &str = "reasoning_format";
/// 思考を `reasoning_content` に分けて返させる値 (06 §6.1)。
const REASONING_FORMAT: &str = "deepseek";

/// `/v1/embeddings` の応答から、入力の順のベクトルを取り出す (`data[].index` で並べ直す)。
pub(crate) fn parse_embeddings(v: &Value, n: usize) -> Result<Vec<Vec<f32>>, LlmError> {
    let bad = |m: &str| LlmError::Protocol(format!("/v1/embeddings: {m}"));
    let data = v
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| bad("missing data"))?;
    let mut out = vec![Vec::new(); n];
    for (i, d) in data.iter().enumerate() {
        let index = d
            .get("index")
            .and_then(Value::as_u64)
            .map_or(i, |x| x as usize);
        let e = d
            .get("embedding")
            .and_then(Value::as_array)
            .ok_or_else(|| bad("missing embedding"))?;
        let vec: Option<Vec<f32>> = e.iter().map(|x| x.as_f64().map(|f| f as f32)).collect();
        *out.get_mut(index)
            .ok_or_else(|| bad("index out of range"))? =
            vec.ok_or_else(|| bad("non-numeric embedding"))?;
    }
    if out.iter().any(Vec::is_empty) {
        return Err(bad("some inputs have no embedding"));
    }
    Ok(out)
}

/// `/v1/rerank` の応答から、文書の順の生のスコアを取り出す (`results[].index` で並べ直す)。
pub(crate) fn parse_rerank(v: &Value, n: usize) -> Result<Vec<f32>, LlmError> {
    let bad = |m: &str| LlmError::Protocol(format!("/v1/rerank: {m}"));
    let results = v
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| bad("missing results"))?;
    let mut out = vec![None; n];
    for r in results {
        let index = r
            .get("index")
            .and_then(Value::as_u64)
            .ok_or_else(|| bad("missing index"))? as usize;
        let score = r
            .get("relevance_score")
            .and_then(Value::as_f64)
            .ok_or_else(|| bad("missing relevance_score"))?;
        *out.get_mut(index)
            .ok_or_else(|| bad("index out of range"))? = Some(score as f32);
    }
    out.into_iter()
        .map(|s| s.ok_or_else(|| bad("some documents have no score")))
        .collect()
}

impl LlmClient for HttpClient {
    fn is_loopback(&self) -> bool {
        self.endpoint.is_loopback()
    }

    fn health(&self) -> BoxFuture<'_, Result<(), LlmError>> {
        Box::pin(async move {
            // /health は API キーなしで呼べる。
            self.send(|| self.http.get(self.endpoint.join("/health")))
                .await
                .map(drop)
        })
    }

    fn server_info(&self) -> BoxFuture<'_, Result<ServerInfo, LlmError>> {
        Box::pin(async move {
            let props = self.json(|| self.get_plain("/props")).await?;
            let router = is_router(&props);
            self.router.store(router, Ordering::Relaxed);
            if router {
                return match self.model.as_deref() {
                    Some(name) => self.routed_server_info(name).await,
                    None => {
                        let models = self.json(|| self.get_plain("/v1/models")).await?;
                        Err(LlmError::RouterNeedsModel {
                            models: Self::model_ids(&models),
                        })
                    }
                };
            }
            let models = self.json(|| self.get_plain("/v1/models")).await?;
            parse_server_info(&props, &models)
        })
    }

    fn count_tokens<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<usize, LlmError>> {
        Box::pin(async move {
            let v = self
                .json(|| {
                    self.post("/tokenize")
                        .json(&self.body(json!({"content": text})))
                })
                .await?;
            v.get("tokens")
                .and_then(Value::as_array)
                .map(Vec::len)
                .ok_or_else(|| LlmError::Protocol("missing tokens in /tokenize".into()))
        })
    }

    fn embed<'a>(&'a self, inputs: &'a [String]) -> BoxFuture<'a, Result<Vec<Vec<f32>>, LlmError>> {
        Box::pin(async move {
            let v = self
                .json(|| {
                    self.post("/v1/embeddings")
                        .json(&self.body(json!({"input": inputs})))
                })
                .await?;
            parse_embeddings(&v, inputs.len())
        })
    }

    fn rerank<'a>(
        &'a self,
        query: &'a str,
        documents: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<f32>, LlmError>> {
        Box::pin(async move {
            let v = self
                .json(|| {
                    self.post("/v1/rerank")
                        .json(&self.body(json!({"query": query, "documents": documents})))
                })
                .await?;
            parse_rerank(&v, documents.len())
        })
    }

    fn slots(&self) -> BoxFuture<'_, Result<Vec<crate::SlotState>, LlmError>> {
        Box::pin(async move {
            let v = self.json(|| self.get("/slots")).await?;
            crate::parse_slots(&v)
        })
    }

    fn erase_slot(&self, id: u32) -> BoxFuture<'_, Result<(), LlmError>> {
        Box::pin(async move {
            // POST なので、ルーターならモデルの名前を本文に付ける (06 §2)。断られる (501) のが既定の構成なので、
            // 再試行しない。
            let mut url = self.endpoint.join(&format!("/slots/{id}"));
            url.query_pairs_mut().append_pair("action", "erase");
            let rb = self.auth(self.http.post(url)).json(&self.body(json!({})));
            let r = rb
                .send()
                .await
                .map_err(|e| LlmError::Connect(e.to_string()))?;
            if r.status().is_success() {
                return Ok(());
            }
            let status = r.status().as_u16();
            let body = r.text().await.unwrap_or_default();
            Err(LlmError::Http {
                status,
                body: body.chars().take(500).collect(),
            })
        })
    }

    fn chat(&self, req: ChatRequest) -> BoxFuture<'_, Result<Box<dyn ChatStream>, LlmError>> {
        Box::pin(async move {
            let body = self.body(chat_body(&req));
            let resp = self
                .send(|| self.post("/v1/chat/completions").json(&body))
                .await?;
            Ok(Box::new(HttpChatStream {
                resp: Some(resp),
                parser: SseParser::default(),
            }) as Box<dyn ChatStream>)
        })
    }
}

struct HttpChatStream {
    /// `None` は終わった (接続は閉じた)。
    resp: Option<reqwest::Response>,
    parser: SseParser,
}

impl ChatStream for HttpChatStream {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<ChatEvent, LlmError>>> {
        Box::pin(async move {
            loop {
                if let Some(ev) = self.parser.next_event() {
                    if ev.is_err() || self.parser.is_done() {
                        // 終わった・失敗した。応答を落として接続を閉じる。
                        self.resp = None;
                    }
                    return Some(ev);
                }
                let resp = self.resp.as_mut()?;
                match resp.chunk().await {
                    Ok(Some(bytes)) => self.parser.push(&bytes),
                    Ok(None) => {
                        self.resp = None;
                        return Some(Err(LlmError::Cut("the stream ended before [DONE]".into())));
                    }
                    Err(e) => {
                        self.resp = None;
                        return Some(Err(LlmError::Cut(e.to_string())));
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ChatMessage, Generation, Role};

    #[test]
    fn embeddings_and_rerank_results_are_put_back_in_input_order() {
        let v = json!({"data": [
            {"index": 1, "embedding": [0.5, 0.5]},
            {"index": 0, "embedding": [1.0, 0.0]}
        ]});
        assert_eq!(
            parse_embeddings(&v, 2).unwrap(),
            [vec![1.0, 0.0], vec![0.5, 0.5]]
        );
        assert!(
            parse_embeddings(&v, 3).is_err(),
            "a missing input is an error"
        );
        let r = json!({"results": [
            {"index": 2, "relevance_score": -10.9},
            {"index": 0, "relevance_score": -5.06},
            {"index": 1, "relevance_score": -10.92}
        ]});
        assert_eq!(parse_rerank(&r, 3).unwrap(), [-5.06, -10.92, -10.9]);
        assert!(parse_rerank(&json!({"results": []}), 1).is_err());
    }

    #[test]
    fn server_info_is_read_from_props_and_models() {
        let props = json!({
            "build_info": "b6000-abc",
            "model_path": "/m/Qwen.gguf",
            "total_slots": 2,
            "default_generation_settings": {"n_ctx": 8192}
        });
        let models = json!({"data": [{"id": "qwen", "meta": {"n_params": 1, "size": 2, "n_vocab": 3, "n_ctx_train": 4}}]});
        let info = parse_server_info(&props, &models).unwrap();
        assert_eq!(info.n_ctx, 8192);
        assert_eq!(info.total_slots, 2);
        assert_eq!(info.model_name, "qwen");
        assert_eq!(info.meta.n_ctx_train, Some(4));
        assert_eq!(info.model_key, model_key("Qwen.gguf", &info.meta, "qwen"));
        assert!(parse_server_info(&json!({}), &models).is_err());
    }

    #[test]
    fn chat_body_has_stream_and_optional_fields_only_when_set() {
        let mut req = ChatRequest {
            messages: vec![ChatMessage::new(Role::User, "hi")],
            generation: Generation::default(),
            id_slot: None,
            model: None,
            extra: Default::default(),
        };
        let b = chat_body(&req);
        assert_eq!(b["stream"], true);
        assert_eq!(b["messages"][0]["role"], "user");
        assert!(b.get("id_slot").is_none() && b.get("model").is_none());
        req.id_slot = Some(0);
        req.model = Some("m".into());
        req.extra.insert(
            "chat_template_kwargs".into(),
            json!({"enable_thinking": false}),
        );
        req.extra.insert("stream".into(), false.into());
        let b = chat_body(&req);
        assert_eq!(b["id_slot"], 0);
        assert_eq!(b["model"], "m");
        assert_eq!(b["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(b["stream"], true, "extra must not override evorag's fields");
        assert_eq!(b["reasoning_format"], "deepseek");
    }

    /// verifies: 06 §6.1 (思考を本文と分けて返させる。設定の付け足しが優先)
    #[test]
    fn chat_body_asks_for_separated_reasoning_unless_the_extra_sets_it() {
        let mut req = ChatRequest {
            messages: vec![ChatMessage::new(Role::User, "hi")],
            generation: Generation::default(),
            id_slot: None,
            model: None,
            extra: Default::default(),
        };
        assert_eq!(chat_body(&req)["reasoning_format"], "deepseek");
        req.extra.insert("reasoning_format".into(), "none".into());
        assert_eq!(chat_body(&req)["reasoning_format"], "none");
    }
}
