//! モデルの性質の点検 (06 §3.3、FR-514、OQ-37 の 7)。
//!
//! 小さな固定の課題 (作った文) で、速さ・思考を切れるか・型縛りの出力が空にならないかを確かめ、
//! 役割・model_key・`build_info` ごとに保存する。行うのは setup のときと、model_key か `build_info` が
//! 前回の点検と違うときだけ (起動のたびには行わない、NFR-101)。ただし、setup はすべての役割を点検し直し、速さで
//! 使えない結果 (rerank の `rerank_slow`) は起動のたびに 1 度だけ測り直す (06 §3.3 の「速さの値を測り直す条件」)。
//!
//! v0.6 から、chat と memory の点検は思考の出方でモデルを `none`・`off`・`kept`・`always` に分ける (06 §3.3 の
//! 「思考の分け方」)。思考を切れないモデル (思考だけのモデル) も、思考の後の型縛りの出力が型に合えば止めない
//! (06 §6.1、FR-516)。思考の本文は数えて捨てる (読まない・保存しない・ログに出さない、FR-517)。

use std::time::{Duration, Instant};

use evorag_llm::{
    ChatEvent, ChatMessage, ChatRequest, Generation, LlmClient, LlmError, RequestExtra, Role,
};
use evorag_memory::{ModelProbeBody, b2};
use evorag_types::PromptLanguage;
use serde_json::json;

/// 1 つの課題の締切 (遅いモデルでも、点検が止まり続けないように)。思考だけのモデルには、思考の予算を生成の速さで
/// 割った秒を足す (06 §6.1)。
const LIMIT: Duration = Duration::from_secs(120);

/// 思考の予算 (`memory.reasoning_budget`) の既定 (トークン、07 §4.2)。この値のときは、要求の付け足しのハッシュに
/// 予算を含めない (v0.5 の点検の結果と同じハッシュにする、06 §3.3)。
pub const DEFAULT_REASONING_BUDGET: u32 = 2_048;
/// 思考の予算の上限 (トークン、07 §4.2)。
pub const MAX_REASONING_BUDGET: u32 = 16_384;
/// 生成の速さを測れていないときに使う速さ (トークン毎秒、06 §6.1。12B 級のモデルの目安)。
pub const FALLBACK_GEN_TPS: f64 = 6.0;
/// 型縛りの確かめの生成の上限 (思考の予算を足す前。思考しないモデルはこの内で止まる)。
const STRUCTURED_MAX_TOKENS: u32 = 64;

/// 思考の予算 `budget` を生成の速さ `gen_tps` (測れていなければ [`FALLBACK_GEN_TPS`]) で出し切る時間 (締切に足す、
/// 06 §6.1)。
#[must_use]
pub fn reasoning_time(budget: u32, gen_tps: Option<f64>) -> Duration {
    let tps = gen_tps
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(FALLBACK_GEN_TPS);
    Duration::from_secs_f64(f64::from(budget) / tps)
}

/// 補助の呼び出しの要求での思考の出方 (点検の結果の `thinking`、06 §3.3 の「思考の分け方」)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Thinking {
    /// 思考を切る指定なしで、思考が出なかった (思考しないモデル)。
    None,
    /// 思考を切る指定 (設定のものか、点検が足したもの) で思考が出なくなった。
    Off,
    /// 思考が出て、設定の付け足しに `chat_template_kwargs` があるので、点検は思考を切る指定を試していない。
    Kept,
    /// 思考を切る指定を足しても思考が出た (思考を切れないモデル)。
    Always,
}

impl Thinking {
    /// 点検の結果に書く値。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Off => "off",
            Self::Kept => "kept",
            Self::Always => "always",
        }
    }

    /// 点検の結果の値を読む (知らない値は `None`)。
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "none" => Some(Self::None),
            "off" => Some(Self::Off),
            "kept" => Some(Self::Kept),
            "always" => Some(Self::Always),
            _ => None,
        }
    }

    /// 思考だけのモデルとして呼ぶか (思考を切る指定を足さず、生成の上限と締切に思考の予算を足す、06 §6.1)。
    #[must_use]
    pub const fn thinking_only(self) -> bool {
        matches!(self, Self::Kept | Self::Always)
    }
}

/// 点検の結果の思考の分け方。v0.5 までの結果 (`thinking` が無い) は、思考を切る指定を点検が足していれば `off`、
/// 思考が出なかったなら `none` とみなす (06 §3.3 の「v0.5 の点検の結果」)。どちらでもなければ `None` (点検し直す)。
#[must_use]
pub fn thinking_of(p: &ModelProbeBody) -> Option<Thinking> {
    match p.thinking.as_deref() {
        Some(s) => Thinking::parse(s),
        None if p.aux_thinking_off == Some(true) => Some(Thinking::Off),
        None if p.thinking_off == Some(true) => Some(Thinking::None),
        None => None,
    }
}

/// 点検の結果が、思考だけのモデル (`kept`・`always`) のものか。
#[must_use]
pub fn thinking_only(p: &ModelProbeBody) -> bool {
    thinking_of(p).is_some_and(Thinking::thinking_only)
}

/// B2 の 1 回の呼び出しに要るスロットの文脈の長さ (06 §2.1 の「文脈の長さ」): 要求の上限と生成の上限の和。思考だけの
/// モデル (点検の結果 `p` で決める) は、思考の予算 `budget` を足す。
#[must_use]
pub fn b2_context_needed(p: &ModelProbeBody, budget: u32) -> usize {
    let reasoning = if thinking_only(p) { budget } else { 0 };
    b2::REQUEST_TOKENS + b2::MAX_TOKENS as usize + reasoning as usize
}

/// B2 の型の点検で、スロットの文脈の長さが足りずに呼ばなかったときの、点検の結果の `error` の頭 (英語の詳細。`doctor` が
/// 利用者の言語の専用の行に置き換える、06 §2.1)。
pub const B2_CONTEXT_SHORT: &str = "b2: the slot context (";

/// 点検の結果 `p` の失敗が、スロットの文脈の長さが B2 に足りないためのものか ([`B2_CONTEXT_SHORT`])。
#[must_use]
pub fn b2_context_short(p: &ModelProbeBody) -> bool {
    p.error
        .as_deref()
        .is_some_and(|e| e.starts_with(B2_CONTEXT_SHORT))
}

/// 点検の結果のうち、使えない機能 (状態の行と `doctor` に出す理由)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeIssue {
    /// 補助の呼び出しの設定でも、思考が出る (思考を切れない)。v0.6 の点検で思考だけのモデルと分かったものは数えない
    /// (思考の後に読む、06 §6.1)。
    ThinkingNotOff,
    /// 型縛りの出力が空、または型に合わない。
    StructuredBroken,
}

/// 点検の結果から、使えない機能を拾う。B2 の型の点検 (v0.5 の根) に通らないことは、型縛りの出力が使えないことと
/// して数える (区切りの呼び出しを止める・縮退する理由、06 §3.3)。
pub fn issues(p: &ModelProbeBody) -> Vec<ProbeIssue> {
    let mut out = Vec::new();
    if p.thinking_off == Some(false) && !thinking_only(p) {
        out.push(ProbeIssue::ThinkingNotOff);
    }
    if p.structured_ok == Some(false) || p.b2_ok == Some(false) {
        out.push(ProbeIssue::StructuredBroken);
    }
    out
}

#[derive(Default)]
pub(crate) struct Collected {
    pub(crate) text: String,
    /// 生成が終わった理由 (`stop`・`length` など。サーバが返したときだけ)。
    pub(crate) finish_reason: Option<String>,
    /// 届いた思考の断片の数 (本文は読まずに捨てる、06 §6.1)。
    reasoning: u32,
    usage: Option<evorag_llm::Usage>,
    /// 最初の断片までの時間 (プロンプトの処理の時間とみなす)。
    first: Option<Duration>,
    elapsed: Duration,
}

impl Collected {
    /// 本文が `<think>` で始まる (サーバが思考を本文に混ぜて返した。`--reasoning-format none` など、06 §3.3)。
    fn inline(&self) -> bool {
        self.text.trim_start().starts_with("<think>")
    }
}

/// 逐次表示を最後まで受け取れなかった理由 (呼ぶ側が失敗の種類で扱いを分ける、06 §7)。
#[derive(Debug)]
pub(crate) enum ChatError {
    /// 締切までに終わらなかった。
    TimedOut,
    /// llama-server の失敗 (繋がらない・HTTP の状態・逐次表示の途中の失敗)。
    Llm(LlmError),
}

impl std::fmt::Display for ChatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TimedOut => f.write_str("timed out"),
            Self::Llm(e) => e.fmt(f),
        }
    }
}

/// 要求を送り、逐次表示を最後まで受け取る (締切は `limit`)。思考の断片は数えるだけにする。
pub(crate) async fn run_chat(
    llm: &dyn LlmClient,
    req: ChatRequest,
    limit: Duration,
) -> Result<Collected, ChatError> {
    let started = Instant::now();
    let fut = async {
        let mut stream = llm.chat(req).await.map_err(ChatError::Llm)?;
        let mut c = Collected::default();
        while let Some(ev) = stream.next().await {
            let ev = ev.map_err(ChatError::Llm)?;
            if c.first.is_none() && !matches!(ev, ChatEvent::Done { .. }) {
                c.first = Some(started.elapsed());
            }
            match ev {
                ChatEvent::Delta(d) => c.text.push_str(&d),
                ChatEvent::Reasoning(_) => c.reasoning = c.reasoning.saturating_add(1),
                ChatEvent::Done {
                    finish_reason,
                    usage,
                } => {
                    c.finish_reason = finish_reason;
                    c.usage = usage;
                    break;
                }
            }
        }
        Ok::<_, ChatError>(c)
    };
    let mut c = tokio::time::timeout(limit, fut)
        .await
        .map_err(|_| ChatError::TimedOut)??;
    c.elapsed = started.elapsed();
    Ok(c)
}

/// 毎秒の数 (小数 1 桁)。数か時間が 0 なら測れなかったとする。
fn per_sec(n: u64, d: Duration) -> Option<f64> {
    let secs = d.as_secs_f64();
    (n > 0 && secs > 0.0).then(|| (n as f64 / secs * 10.0).round() / 10.0)
}

/// 速さを測る課題のプロンプト (プロンプトの処理の時間が測れるよう、数百トークンにする)。
fn speed_prompt() -> String {
    let mut s = String::from("次の文を読んでから、最後の問いに答えてください。\n");
    for i in 1..=40 {
        s.push_str(&format!(
            "{i} 番目の棚には、植物の本と料理の本が並んでいる。\n"
        ));
    }
    s.push_str("問い: 1 から 30 までの数を、空白で区切って並べてください。");
    s
}

fn request(prompt: &str, extra: RequestExtra, max_tokens: u32, slot: Option<u32>) -> ChatRequest {
    ChatRequest {
        messages: vec![ChatMessage::new(Role::User, prompt.to_owned())],
        generation: Generation {
            temperature: 0.0,
            top_p: 1.0,
            max_tokens: Some(max_tokens),
            seed: Some(1),
        },
        id_slot: slot,
        model: None,
        extra,
    }
}

/// 思考を切る指定 (`chat_template_kwargs`) の項目の名前 (06 §6)。
pub const THINKING_KEY: &str = "chat_template_kwargs";

/// 点検が自動で足す、思考を切る指定 (OQ-52)。
pub fn thinking_off_value() -> serde_json::Value {
    json!({"enable_thinking": false})
}

/// 補助の呼び出しに足す JSON: 設定の指定に、点検が通った思考を切る指定 (`p.aux_thinking_off`) を足したもの
/// (設定に `chat_template_kwargs` があれば、そちらを使う、06 §6、OQ-52)。思考だけのモデル (`always`) は
/// `aux_thinking_off` が偽なので、思考を切る指定を足さない (06 §6.1)。
pub fn aux_extra_with(config: &RequestExtra, p: Option<&ModelProbeBody>) -> RequestExtra {
    let mut e = config.clone();
    if !e.contains_key(THINKING_KEY) && p.is_some_and(|p| p.aux_thinking_off == Some(true)) {
        e.insert(THINKING_KEY.into(), thinking_off_value());
    }
    e
}

/// 思考の予算を要求に付ける項目の名前 (llama-server、06 §6.1 の「思考の予算を要求に付ける」)。
pub const THINKING_BUDGET_KEY: &str = "thinking_budget_tokens";

/// 思考の予算 `budget` が 1 以上なら、要求の付け足し `extra` に [`THINKING_BUDGET_KEY`] を足す (思考を予算で打ち切らせ、
/// 本文に移らせる。06 §6.1)。`extra` (設定の付け足し) に同じ項目があれば、そちらを残す。0 は付けない (思考だけの
/// モデルが壊れた出力を上限まで出し続けるため)。
pub fn add_thinking_budget(extra: &mut RequestExtra, budget: u32) {
    if budget > 0 {
        extra
            .entry(THINKING_BUDGET_KEY)
            .or_insert_with(|| budget.into());
    }
}

/// JSON の値をキーの順に依らない文字列にする。
fn canonical(v: &serde_json::Value, out: &mut String) {
    match v {
        serde_json::Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::Value::String(k.clone()).to_string());
                out.push(':');
                canonical(&m[k], out);
            }
            out.push('}');
        }
        serde_json::Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(x, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// FNV-1a 64 ビットの 16 進 16 文字 (版をまたいで変わらない)。
fn fnv(text: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// 要求の付け足し (設定の指定) のハッシュ (点検の結果の `extra_hash`、06 §3.3)。キーの順に依らない
/// (FNV-1a 64 ビット、16 進 16 文字。版をまたいで変わらない)。
#[must_use]
pub fn extra_hash(extra: &RequestExtra) -> String {
    extra_hash_with(extra, DEFAULT_REASONING_BUDGET)
}

/// [`extra_hash`] に思考の予算 `budget` を含めた形 (v0.6、06 §3.3)。予算が既定 ([`DEFAULT_REASONING_BUDGET`]) なら
/// 含めず、[`extra_hash`] と同じ値にする (v0.5 の結果のハッシュと同じにするため)。
#[must_use]
pub fn extra_hash_with(extra: &RequestExtra, budget: u32) -> String {
    let mut text = String::new();
    canonical(&serde_json::Value::Object(extra.clone()), &mut text);
    if budget != DEFAULT_REASONING_BUDGET {
        text.push_str(&format!("\nreasoning_budget={budget}"));
    }
    fnv(&text)
}

/// 点検の結果が、今の要求の付け足し `extra` と思考の予算 `budget` で点検したものか (違えば点検し直す、06 §3.3 の
/// 例外)。ハッシュを持たない結果 (v0.5 より前の点検と、embed・rerank) は比べない。
#[must_use]
pub fn is_current(p: &ModelProbeBody, extra: &RequestExtra, budget: u32) -> bool {
    p.extra_hash
        .as_ref()
        .is_none_or(|h| *h == extra_hash_with(extra, budget))
}

/// 保存する点検の結果か。chat・memory で、型縛りの確かめが接続の失敗や締切切れで終わって結果が出なかったものは
/// 保存せず、次の機会に点検し直す (一時の失敗で「点検に通らない」に固定しないため、06 §3.3 の例外)。
#[must_use]
pub fn worth_saving(p: &ModelProbeBody) -> bool {
    let generating = p.role == evorag_memory::ROLE_CHAT || p.role == evorag_memory::ROLE_MEMORY;
    !(generating && p.structured_ok.is_none())
}

/// chat・memory の点検の結果が、点検に通らなかったものか (型縛りの出力が型に合わない・B2 の型の点検に通らない・
/// 思考を切れない)。v0.6 の点検で思考だけのモデルと分かったものは、思考を切れないだけでは通らないとしない (06 §3.3)。
#[must_use]
pub fn failed(p: &ModelProbeBody) -> bool {
    p.structured_ok == Some(false)
        || p.b2_ok == Some(false)
        || (p.thinking_off == Some(false) && !thinking_only(p))
}

/// chat の点検の結果が、思考を切る指定を試す前のもの (v0.3 までの点検) で、思考を切れない・型縛りの出力が
/// 空だったか。設定に思考を切る指定が無ければ、点検し直す (v0.3 から更新した利用者にも OQ-52 を効かせる)。
pub fn needs_retry(p: &ModelProbeBody, config: &RequestExtra) -> bool {
    p.role == evorag_memory::ROLE_CHAT
        && (p.thinking_off == Some(false) || p.structured_ok == Some(false))
        && p.aux_thinking_off.is_none()
        && !config.contains_key(THINKING_KEY)
}

/// v0.5 までの chat・memory の点検の結果 (`thinking` が無い) で、思考を切れない・型縛りか B2 の型の点検に通らなかった
/// ものか。v0.6 で 1 度点検し直す (v0.5 の点検は生成の上限 64 で確かめたので、思考だけのモデルは思考で上限を使い
/// 切って「空」になっていた、06 §3.3 の「v0.5 の点検の結果」)。
#[must_use]
pub fn unclassified(p: &ModelProbeBody) -> bool {
    (p.role == evorag_memory::ROLE_CHAT || p.role == evorag_memory::ROLE_MEMORY)
        && p.thinking.is_none()
        && (p.thinking_off == Some(false)
            || p.structured_ok == Some(false)
            || p.b2_ok == Some(false))
}

/// 型縛りの確かめ 1 回の結果。
struct Tried {
    /// 届いた思考の断片の数。
    reasoning: u32,
    /// 本文が `<think>` で始まる。
    inline: bool,
    /// 本文が型に合う JSON だった。
    ok: bool,
}

impl Tried {
    /// 思考が出たか (思考の断片が届いたか、本文に思考が混ざっていた)。
    fn thought(&self) -> bool {
        self.reasoning > 0 || self.inline
    }
}

/// 型縛りの補助の呼び出しを 1 回試す。
async fn structured(
    llm: &dyn LlmClient,
    aux_extra: &RequestExtra,
    slot: Option<u32>,
    max_tokens: u32,
    limit: Duration,
) -> Result<Tried, ChatError> {
    let mut extra = aux_extra.clone();
    extra.insert(
        "response_format".into(),
        json!({
            "type": "json_schema",
            "json_schema": {
                "name": "probe",
                "strict": true,
                "schema": {
                    "type": "object",
                    "properties": {"n": {"type": "integer"}},
                    "required": ["n"],
                    "additionalProperties": false
                }
            }
        }),
    );
    let c = run_chat(
        llm,
        request(
            "1 から 9 までの数を 1 つ選び、JSON で答えてください。",
            extra,
            max_tokens,
            slot,
        ),
        limit,
    )
    .await?;
    let inline = c.inline();
    let ok = !inline
        && serde_json::from_str::<serde_json::Value>(c.text.trim())
            .ok()
            .and_then(|v| v.get("n").and_then(serde_json::Value::as_i64))
            .is_some();
    Ok(Tried {
        reasoning: c.reasoning,
        inline,
        ok,
    })
}

/// 本文が `<think>` で始まったときの、点検の結果の `error` (06 §3.3)。
pub const THINKING_INLINE: &str = "thinking_inline";

/// chat の役割を点検する。`aux_extra` は補助の呼び出しに足す JSON (`llm.chat.aux_request_extra`)。`budget` は思考の
/// 予算 (`memory.reasoning_budget`、06 §6.1)。
pub async fn chat(
    llm: &dyn LlmClient,
    model_key: &str,
    build_info: &str,
    aux_extra: &RequestExtra,
    slot: Option<u32>,
    budget: u32,
) -> ModelProbeBody {
    generating(
        evorag_memory::ROLE_CHAT,
        llm,
        model_key,
        build_info,
        aux_extra,
        slot,
        budget,
    )
    .await
}

/// memory の役割を点検する (06 §3.3、v0.5)。`extra` は memory の呼び出しに足す JSON
/// (`llm.memory.request_extra`)。確かめることは chat と同じ (型縛りの出力・思考の出方・速さ)。思考を切れないと分かった
/// ら、`evorag doctor` と `evorag setup` が思考の量を下げる指定と llama-server の `--reasoning-budget` を案内する。
pub async fn memory(
    llm: &dyn LlmClient,
    model_key: &str,
    build_info: &str,
    extra: &RequestExtra,
    slot: Option<u32>,
    budget: u32,
) -> ModelProbeBody {
    generating(
        evorag_memory::ROLE_MEMORY,
        llm,
        model_key,
        build_info,
        extra,
        slot,
        budget,
    )
    .await
}

/// 型縛りの確かめで、モデルの思考を分ける (06 §3.3 の「思考の分け方」の手順 (1)・(2))。`p` の `thinking`・
/// `thinking_off`・`structured_ok`・`aux_thinking_off`・`error` を書く。
async fn classify(
    p: &mut ModelProbeBody,
    llm: &dyn LlmClient,
    aux_extra: &RequestExtra,
    slot: Option<u32>,
    budget: u32,
) {
    let max_tokens = STRUCTURED_MAX_TOKENS.saturating_add(budget);
    let limit = LIMIT + reasoning_time(budget, None);
    let has_key = aux_extra.contains_key(THINKING_KEY);
    // 思考の分け方を決める前に送るので、思考の型に依らず思考の予算を付ける (思考しないモデルには打ち切る思考が無い、
    // 06 §6.1)。
    let mut config = aux_extra.clone();
    add_thinking_budget(&mut config, budget);
    let aux_extra = &config;
    let mut with_off = aux_extra.clone();
    with_off.insert(THINKING_KEY.into(), thinking_off_value());
    // (1) 設定の付け足しのまま。
    let first = match structured(llm, aux_extra, slot, max_tokens, limit).await {
        Ok(t) => t,
        Err(e) => {
            p.error = Some(format!("structured: {e}"));
            return;
        }
    };
    let (thinking, decided) = if !first.thought() {
        // 思考しないモデル。型縛りの出力が空で設定に思考を切る指定が無ければ、指定を足して確かめ直す (OQ-52。思考が
        // 本文に分かれずに出力を空にするモデルがある、S-13 §4)。
        if first.ok || has_key {
            (Thinking::None, first)
        } else {
            match structured(llm, &with_off, slot, max_tokens, limit).await {
                Ok(t) if !t.thought() && t.ok => {
                    p.aux_thinking_off = Some(true);
                    (Thinking::Off, t)
                }
                _ => {
                    p.aux_thinking_off = Some(false);
                    (Thinking::None, first)
                }
            }
        }
    } else if has_key {
        // 設定に `chat_template_kwargs` があるので、点検は思考を切る指定を試さない。
        (Thinking::Kept, first)
    } else {
        // (2) 思考を切る指定を足して確かめ直す。
        match structured(llm, &with_off, slot, max_tokens, limit).await {
            Ok(t) if !t.thought() => {
                p.aux_thinking_off = Some(true);
                (Thinking::Off, t)
            }
            // 思考が残った: 思考だけのモデル。型縛りの結果は (1) の思考の後の本文で決める。
            Ok(_) => {
                p.aux_thinking_off = Some(false);
                (Thinking::Always, first)
            }
            Err(e) => {
                p.error = Some(format!("structured: {e}"));
                return;
            }
        }
    };
    p.thinking = Some(thinking.as_str().to_owned());
    p.thinking_off = Some(!thinking.thinking_only());
    // 本文に思考が混ざるサーバでは、型縛りの出力を読めない (`--reasoning-format deepseek` で起動し直す、06 §3.3)。
    if decided.inline {
        p.error = Some(THINKING_INLINE.to_owned());
    }
    // 思考の予算が 0 なら、思考だけのモデルは型縛りの確かめに通らないものとする (利用者が切る手段、06 §3.3)。
    p.structured_ok = Some(decided.ok && !(thinking.thinking_only() && budget == 0));
}

/// 生成の役割 (chat・memory) を点検する。
async fn generating(
    role: &str,
    llm: &dyn LlmClient,
    model_key: &str,
    build_info: &str,
    aux_extra: &RequestExtra,
    slot: Option<u32>,
    budget: u32,
) -> ModelProbeBody {
    let mut p = ModelProbeBody {
        role: role.into(),
        model_key: model_key.into(),
        build_info: build_info.into(),
        extra_hash: Some(extra_hash_with(aux_extra, budget)),
        ..ModelProbeBody::default()
    };
    // 型縛りの補助の呼び出し (06 §6): 型に合う JSON が返るか、思考がどう出るか。
    classify(&mut p, llm, aux_extra, slot, budget).await;
    let only = thinking_only(&p);
    let aux_extra = &aux_extra_with(aux_extra, Some(&p));
    // (3) 生成の速さ (補助の呼び出しと同じ設定で。思考だけのモデルは思考の分も生成の速さに数える)。
    // 前の点検のキャッシュでプロンプトの処理が省かれないようにする。
    let mut extra = aux_extra.clone();
    extra.insert("cache_prompt".into(), json!(false));
    let limit = LIMIT + reasoning_time(if only { budget } else { 0 }, None);
    match run_chat(llm, request(&speed_prompt(), extra, 96, slot), limit).await {
        Ok(c) => {
            if let (Some(u), Some(first)) = (c.usage, c.first) {
                p.prompt_tps = per_sec(u.prompt_tokens, first);
                // 最初の断片の後の時間で、残りのトークンを割る。
                p.gen_tps = per_sec(
                    u.completion_tokens.saturating_sub(1),
                    c.elapsed.saturating_sub(first),
                );
            }
        }
        Err(e) => {
            p.error.get_or_insert(format!("speed: {e}"));
        }
    }
    p
}

/// B2 の型の点検で呼ぶ、小さな固定の区切りの発話 (作った文、06 §3.3)。
fn b2_probe_utterance(lang: PromptLanguage) -> &'static str {
    match lang {
        PromptLanguage::Ja => "私は大阪に住んでいて、週末は将棋を指します。",
        PromptLanguage::En => "I live in Osaka and play shogi on weekends.",
    }
}

/// B2 の型の点検の生成の上限 (1 文の区切りの出力は 200 トークンに届かない)。思考だけのモデルは思考の予算を足す。
const B2_PROBE_MAX_TOKENS: u32 = 512;

/// B2 の型の点検 (06 §3.3、v0.5 の根の chat と memory): B2 の要求の形 (システムのメッセージ・利用者のメッセージの
/// 形・JSON Schema) で 1 文の固定の区切りを呼び、出力が型に合うか (`b2_ok`) と、届いた思考の断片の数
/// (`b2_reasoning`) を `p` に書く。スロットの文脈の長さが B2 に足りない構成 (06 §2.1 の「文脈の長さ」。思考だけの
/// モデルは思考の予算の分も要る) では呼ばずに偽にする。型縛りの確かめ (`structured_ok`) に通っていなければ呼ばずに
/// 偽にする。繋がらない・締切切れで結果が出なければ null のまま (点検を保存せず、次の機会に点検し直す、06 §3.3 の
/// 例外)。ほかの失敗 (4xx・5xx など) は偽にする。`config` は設定の要求の付け足し (点検が足した思考を切る指定は `p`
/// から足す)。思考だけのモデルは、生成の上限と締切に思考の予算 `budget` の分を足す (06 §6.1)。
pub async fn add_b2(
    p: &mut ModelProbeBody,
    llm: &dyn LlmClient,
    config: &RequestExtra,
    slot: Option<u32>,
    lang: PromptLanguage,
    budget: u32,
) {
    if p.structured_ok != Some(true) {
        p.b2_ok = Some(false);
        return;
    }
    let reasoning = if thinking_only(p) { budget } else { 0 };
    let n_ctx = match llm.server_info().await {
        Ok(s) => s.n_ctx,
        Err(e) => {
            p.error.get_or_insert(format!("b2: {e}"));
            return;
        }
    };
    if !usize::try_from(n_ctx).is_ok_and(|n| b2::fits_with(n, reasoning)) {
        p.b2_ok = Some(false);
        let needed = b2_context_needed(p, budget);
        p.error.get_or_insert(format!(
            "{B2_CONTEXT_SHORT}{n_ctx}) is smaller than {needed}"
        ));
        return;
    }
    let utterance = b2_probe_utterance(lang);
    let pairs = [b2::Pair {
        utterance: b2::Text {
            turn: evorag_types::Id::from_bytes([0; 16]),
            rev: 0,
            text: utterance,
            hidden: &[],
        },
        reply: None,
    }];
    let input = b2::Input {
        language: lang,
        pairs: &pairs,
        candidates: &[],
        correction_version: evorag_memory::corrections::CORRECTION_V1,
    };
    let Ok(layout) = b2::Layout::new(&input) else {
        p.b2_ok = Some(false);
        return;
    };
    let counts: Vec<usize> = layout.pieces().map(crate::estimate).collect();
    let Ok(plan) = layout.plan(&counts, usize::MAX) else {
        p.b2_ok = Some(false);
        return;
    };
    let call = layout.render(&plan);
    let Some(request) = call.requests.first() else {
        p.b2_ok = Some(false);
        return;
    };
    let extra = aux_extra_with(config, Some(p));
    // 思考だけのモデルは、思考の予算を要求に付ける (06 §6.1)。生成の上限は B2 の型の点検のものに置き換える。
    let mut req = crate::ledgers::chat_request(request, &extra, slot, reasoning);
    req.generation.max_tokens = Some(B2_PROBE_MAX_TOKENS.saturating_add(reasoning));
    let limit = LIMIT + reasoning_time(reasoning, p.gen_tps);
    match run_chat(llm, req, limit).await {
        Ok(c) => {
            p.b2_reasoning = Some(c.reasoning);
            let end = if c.finish_reason.as_deref() == Some("length") {
                b2::StreamEnd::Length
            } else {
                b2::StreamEnd::Finished
            };
            let ok = !c.inline()
                && matches!(
                    b2::read_output(request, &c.text, end),
                    b2::Reading::Complete(_)
                );
            p.b2_ok = Some(ok);
        }
        Err(e) => {
            // 繋がらない・締切切れだけは結果を出さない (点検し直す)。ほかの失敗 (4xx・5xx・途中の切断) は通らない
            // ものとする (同じ失敗で点検し直し続けないため)。
            if !matches!(
                e,
                ChatError::TimedOut | ChatError::Llm(LlmError::Connect(_))
            ) {
                p.b2_ok = Some(false);
            }
            p.error.get_or_insert(format!("b2: {e}"));
        }
    }
}

/// embed の役割を点検する。
pub async fn embed(llm: &dyn LlmClient, model_key: &str, build_info: &str) -> ModelProbeBody {
    let mut p = ModelProbeBody {
        role: evorag_memory::ROLE_EMBED.into(),
        model_key: model_key.into(),
        build_info: build_info.into(),
        ..ModelProbeBody::default()
    };
    let input = vec!["観葉植物の水やりは、土が乾いてからにする。".to_owned()];
    let started = Instant::now();
    match tokio::time::timeout(LIMIT, llm.embed(&input)).await {
        Ok(Ok(v)) if v.first().is_some_and(|x| !x.is_empty()) => {
            p.dims = Some(v[0].len() as u32);
            p.embed_ms = Some(started.elapsed().as_millis() as u32);
        }
        Ok(Ok(_)) => p.error = Some("empty embedding".into()),
        Ok(Err(e)) => p.error = Some(e.to_string()),
        Err(_) => p.error = Some("timed out".into()),
    }
    p
}

/// rerank の役割を点検する (往復 6 件ほどの長さの文書を並べ替える時間、05 §3.4)。
pub async fn rerank(llm: &dyn LlmClient, model_key: &str, build_info: &str) -> ModelProbeBody {
    let mut p = ModelProbeBody {
        role: evorag_memory::ROLE_RERANK.into(),
        model_key: model_key.into(),
        build_info: build_info.into(),
        ..ModelProbeBody::default()
    };
    let topics = [
        "水やり",
        "車の点検",
        "京都の宿",
        "朝の運動",
        "本の整理",
        "夕食の献立",
    ];
    let docs: Vec<String> = topics
        .iter()
        .map(|t| {
            format!(
                "利用者: {t}について相談したい。\nアシスタント: {t}について、順に考えましょう。"
            )
            .repeat(4)
        })
        .collect();
    let started = Instant::now();
    match tokio::time::timeout(LIMIT, llm.rerank("観葉植物の水やりの頻度", &docs)).await
    {
        Ok(Ok(s)) if s.len() == docs.len() && s.iter().all(|x| x.is_finite()) => {
            p.rerank6_ms = Some(started.elapsed().as_millis() as u32);
        }
        Ok(Ok(_)) => p.error = Some("bad scores".into()),
        Ok(Err(e)) => p.error = Some(e.to_string()),
        Err(_) => p.error = Some("timed out".into()),
    }
    if p.rerank6_ms.is_some() {
        p.rerank_enum_ms = rerank_enum(llm, &docs).await;
    }
    p
}

/// 往復 10 件と単位 30 件を 1 回で送るリランクの時間 (ms、05 §3.9 の 13、v0.6)。測れなければ `None` (列挙は単位
/// 30 件で試し、締切切れはその要求で縮退する)。
async fn rerank_enum(llm: &dyn LlmClient, exchanges: &[String]) -> Option<u32> {
    let things = [
        "庭の手入れ",
        "古い時計",
        "朝の散歩",
        "駅前の店",
        "家族の旅行",
    ];
    let mut docs: Vec<String> = exchanges.iter().cycle().take(10).cloned().collect();
    docs.extend((0..30).map(|i| format!("{} {}回目", things[i % things.len()], i + 1)));
    let started = Instant::now();
    match tokio::time::timeout(LIMIT, llm.rerank("観葉植物の水やりの頻度", &docs)).await
    {
        Ok(Ok(s)) if s.len() == docs.len() && s.iter().all(|x| x.is_finite()) => {
            Some(started.elapsed().as_millis() as u32)
        }
        _ => None,
    }
}
