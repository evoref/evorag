//! 区切り 1 つを B2 で呼び、台帳を書くまで (04 §5.2.1)。止め方 ([`Yield`]) と、要求の逐次表示の受け取り
//! ([`stream`]) と、呼び出しの進め方 ([`super::flow`]) の配線。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use evorag_llm::{ChatEvent, ChatRequest, LlmClient, LlmError, ServerInfo};
use evorag_memory::b2::{
    self, Call, CallerInputs, Candidate, CountMismatch, Counting, Input, InvalidReason, Layout,
    LedgerMeta, Pair, Plan, StreamEnd,
};
use evorag_memory::corrections::CORRECTION_V1;
use evorag_memory::{LedgerBody, LedgerReasoning, LedgerTokens, Through};
use evorag_types::Id;
use tokio::sync::futures::Notified;

use super::flow::{self, Ended, Finish, Flow, Health, Next};
use super::save::{Saved, save};
use super::snapshot::{OwnedText, Work};
use super::{HaltReason, Target, state};
use crate::{Inner, MemoryCall};

/// 1 回の B2 の要求の締切 (04 §5.2.1 の「失敗の扱い」の締切切れ)。生成の上限 (2,048 トークン) を遅いモデル
/// (12B 級で約 6 tok/s) で出し切る時間 (約 340 秒) に、プロンプトの処理と余裕を足した値 (暫定)。思考だけのモデルは、
/// 思考の予算を点検で測った生成の速さで割った秒を足す (06 §6.1)。
const DEADLINE: Duration = Duration::from_secs(600);
/// 組み立てた利用者のメッセージを数え直して計画を直す回数の上限 (予算は直すたびに小さくなるので、ふつうは数回で
/// 終わる)。
const REFIT_ROUNDS: usize = 64;

/// 利用者の操作を待つ口。一度鳴ったら、以後の待ちはすぐに終わる。
pub(super) struct Yield<'a> {
    notified: Pin<Box<Notified<'a>>>,
    fired: bool,
}

impl<'a> Yield<'a> {
    pub(super) fn new(inner: &'a Inner) -> Self {
        let mut notified = Box::pin(inner.activity.touched_notify().notified());
        notified.as_mut().enable();
        Self {
            notified,
            fired: false,
        }
    }

    /// `fut` を流し、利用者が操作したら落として `None` を返す。
    pub(super) async fn run<T>(&mut self, fut: impl Future<Output = T>) -> Option<T> {
        if self.fired {
            return None;
        }
        tokio::select! {
            biased;
            () = self.notified.as_mut() => {
                self.fired = true;
                None
            }
            v = fut => Some(v),
        }
    }
}

/// 1 回の要求の終わり方。
pub(super) enum Streamed {
    /// 生成を終えた (`length` なら上限で切れた)。
    Finished {
        text: String,
        length: bool,
        usage: Option<evorag_llm::Usage>,
        thought: Thought,
    },
    /// 利用者の操作で止めた (ストリームを落として接続を閉じた)。受け取ったところまでの本文。
    Stopped { text: String, thought: Thought },
    /// 失敗した。
    Failed(Failure),
}

/// 1 回の要求で届いた思考の数え (06 §6.1。思考の本文は読まずに捨てる: ためない・保存しない・ログに出さない)。
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Thought {
    /// 届いた思考の断片の数。
    pub(super) deltas: u32,
    /// 最初の思考の断片が届いた時刻。
    started: Option<Instant>,
    /// 最初の思考の断片から最初の本文の断片 (本文が無ければ終わり) までの時間。
    took: Option<Duration>,
}

impl Thought {
    fn reasoning(&mut self) {
        self.deltas = self.deltas.saturating_add(1);
        self.started.get_or_insert_with(Instant::now);
    }

    /// 本文の断片が届いたか、生成が終わった (思考の時間を閉じる)。
    fn close(&mut self) {
        if self.took.is_none()
            && let Some(at) = self.started
        {
            self.took = Some(at.elapsed());
        }
    }

    pub(super) fn ms(&self) -> u64 {
        self.took
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
    }
}

/// 失敗の種類 (04 §5.2.1 の「失敗の扱い」)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Failure {
    /// 4xx (408・429 を除く。要求そのものが受け付けられない)。
    Rejected,
    /// 締切切れ・5xx・408・429・途中の切断・ルーターのモデルの読み込みの失敗 (書かずに次の機会に送り直す)。
    Transient,
    /// 繋がらない (回数に入れず、書かずに待つ)。
    Unreachable,
    /// 構成の誤り (接続先の形・ループバック以外・ルーターのモデルの名前が無い)。
    Misconfigured,
}

impl Failure {
    pub(super) fn of(e: &LlmError) -> Self {
        match e {
            LlmError::Connect(_) => Self::Unreachable,
            LlmError::Http {
                status: 408 | 429, ..
            } => Self::Transient,
            LlmError::Http { status, .. } if (400..500).contains(status) => Self::Rejected,
            LlmError::BadEndpoint(_)
            | LlmError::RemoteNotAllowed(_)
            | LlmError::RouterNeedsModel { .. } => Self::Misconfigured,
            _ => Self::Transient,
        }
    }
}

/// 要求を逐次表示で送り、終わるまで受け取る (締切は `limit`)。利用者が操作したら、ストリームを落として止める
/// (06 §4)。思考の断片は数えて捨てる (06 §6.1)。
pub(super) async fn stream(
    llm: &dyn LlmClient,
    req: ChatRequest,
    limit: Duration,
    stop: &mut Yield<'_>,
) -> Streamed {
    let deadline = tokio::time::Instant::now() + limit;
    let opened = stop
        .run(tokio::time::timeout_at(deadline, llm.chat(req)))
        .await;
    let mut s = match opened {
        None => {
            return Streamed::Stopped {
                text: String::new(),
                thought: Thought::default(),
            };
        }
        Some(Err(_)) => {
            tracing::warn!("a segment call timed out before it started");
            return Streamed::Failed(Failure::Transient);
        }
        Some(Ok(Err(e))) => {
            tracing::warn!(error = %e, "a segment call could not start");
            return Streamed::Failed(Failure::of(&e));
        }
        Some(Ok(Ok(s))) => s,
    };
    let mut text = String::new();
    let mut thought = Thought::default();
    loop {
        let ev = stop.run(tokio::time::timeout_at(deadline, s.next())).await;
        match ev {
            // 止める: ストリームを落として接続を閉じる (llama-server は生成を取り消す)。
            None => {
                drop(s);
                thought.close();
                return Streamed::Stopped { text, thought };
            }
            Some(Err(_)) => {
                tracing::warn!("a segment call timed out");
                return Streamed::Failed(Failure::Transient);
            }
            Some(Ok(None)) => return Streamed::Failed(Failure::Transient),
            Some(Ok(Some(Err(e)))) => {
                tracing::warn!(error = %e, "a segment call failed while streaming");
                return Streamed::Failed(Failure::of(&e));
            }
            Some(Ok(Some(Ok(ChatEvent::Delta(d))))) => {
                thought.close();
                text.push_str(&d);
            }
            // 思考の本文は読まずに捨てる (数えるだけ)。
            Some(Ok(Some(Ok(ChatEvent::Reasoning(_))))) => thought.reasoning(),
            Some(Ok(Some(Ok(ChatEvent::Done {
                finish_reason,
                usage,
            })))) => {
                thought.close();
                return Streamed::Finished {
                    text,
                    length: finish_reason.as_deref() == Some("length"),
                    usage,
                    thought,
                };
            }
        }
    }
}

/// 区切り 1 つを処理した結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Done {
    /// 台帳を書いた。
    Written,
    /// 書かなかった (組み立てられない・計画の誤り・書く前の確かめに合わない・前の `partial` の方が多い)。次へ
    /// 進む。
    Skipped,
    /// 1 文も送れなかった開いている末尾の区切り (数えて飛ばす)。閉じた区切りは `unsendable` の `failed` の台帳を
    /// 書いて [`Done::Written`] (v0.6)。
    Unsent,
    /// 4xx が返った (続けての失敗に数えた。v0.6 から `request_rejected` の `failed` の台帳を書く)。次へ進む。
    Rejected,
    /// 応答のスロットが処理中で、要求を出さなかった。失敗ではないので 5 分待たせず、数秒後に確かめ直す (04 §4 の
    /// 「応答のスロットが使用中のとき」)。
    Busy,
    /// 利用者の操作で止めた (止めたところまでを書いた後)。手順を終える。
    Stopped,
    /// 締切切れ・5xx で、書かずに次の機会に送り直す。手順を終える。
    Retry,
    /// 繋がらない。手順を終える。
    Unreachable,
    /// 続けて失敗したか構成の誤りなので、呼び出しを止めた。
    Halted,
}

/// 計画を立てられなかった理由。
enum Unfit {
    /// 利用者の操作で止めた。
    Stopped,
    /// 計画の誤り (数の並びが行と合わない。起きない)。
    Plan(CountMismatch),
}

impl From<CountMismatch> for Unfit {
    fn from(e: CountMismatch) -> Self {
        Self::Plan(e)
    }
}

/// 計画から呼び出しを作り、台帳の `through` を区切りのもの ([`Work::through`]) にする。
fn render(layout: &Layout, plan: &Plan, through: Option<Through>) -> Call {
    let mut call = layout.render(plan);
    if let Some(t) = through {
        call.through = t;
    }
    call
}

/// 呼び出しの出力を数えて、台帳に書くまで。
pub(super) struct Calling<'a> {
    pub(super) inner: &'a Arc<Inner>,
    pub(super) call: &'a MemoryCall,
    pub(super) target: &'a Target,
    pub(super) forgets_seen: Option<Id>,
}

impl Calling<'_> {
    async fn count(
        &self,
        text: &str,
        counting: &mut Counting,
        stop: &mut Yield<'_>,
    ) -> Option<usize> {
        let llm = &*self.call.client;
        let n = stop
            .run(self.inner.tokens.count(llm, &self.call.model_key, text))
            .await?;
        Some(n.unwrap_or_else(|| {
            *counting = Counting::Estimated;
            crate::estimate(text)
        }))
    }

    /// 計画を予算に収め (組み立てた利用者のメッセージを `/tokenize` で数えられるなら確かめて直し)、呼び出しを作る。
    /// 1 文も送れなければ、計画の [`Plan::nothing_sent`] が真。
    async fn fit(
        &self,
        layout: &Layout,
        through: Option<Through>,
        stop: &mut Yield<'_>,
    ) -> Result<(Plan, Call), Unfit> {
        if layout.is_empty() {
            let counts = vec![0; layout.pieces().len()];
            let plan = layout.plan(&counts, 0)?;
            let call = render(layout, &plan, through);
            return Ok((plan, call));
        }
        let mut counting = Counting::Exact;
        let system = self
            .count(layout.system(), &mut counting, stop)
            .await
            .ok_or(Unfit::Stopped)?;
        let pieces: Vec<String> = layout.pieces().map(str::to_owned).collect();
        let mut counts = Vec::with_capacity(pieces.len());
        for p in &pieces {
            counts.push(
                self.count(p, &mut counting, stop)
                    .await
                    .ok_or(Unfit::Stopped)?,
            );
        }
        let budget = b2::user_budget(system, counting);
        let mut plan = layout.plan(&counts, budget)?;
        let mut call = render(layout, &plan, through);
        if counting == Counting::Exact {
            let mut i = 0;
            let mut rounds = 0;
            while i < call.requests.len() && rounds < REFIT_ROUNDS {
                rounds += 1;
                let mut exact = Counting::Exact;
                let user = call.requests[i].user.clone();
                let measured = self
                    .count(&user, &mut exact, stop)
                    .await
                    .ok_or(Unfit::Stopped)?;
                if exact != Counting::Exact {
                    break;
                }
                match layout.refit(&plan, i, &counts, budget, measured)? {
                    Some((p, _)) => {
                        plan = p;
                        call = render(layout, &plan, through);
                    }
                    None => i += 1,
                }
            }
        }
        Ok((plan, call))
    }

    /// 続けての失敗を数え、止めるなら止める (止めたら真)。`reason` は止めたときの理由。
    fn count_health(&self, health: Health, reason: HaltReason) -> bool {
        let mut st = state(self.inner);
        if flow::tally(&mut st.consecutive, health) {
            tracing::warn!(
                failures = st.consecutive,
                ?reason,
                "segment calls kept failing; they are stopped until the call target or its settings change"
            );
            st.halted = Some((self.target.halt_key(), reason));
            true
        } else {
            false
        }
    }

    /// 台帳の `inputs` のうち、呼び手が知っているもの。
    fn caller(&self) -> CallerInputs {
        CallerInputs {
            forgets_seen: self.forgets_seen,
            role_fallback: self.call.is_fallback(),
            role_model_key: self.call.role_model_key.clone(),
        }
    }

    /// 思考の数えを台帳の `reasoning` にする (思考の断片が届かなければ null、06 §6.1)。
    fn reasoning(&self, deltas: u32, ms: u64) -> Option<LedgerReasoning> {
        (deltas > 0).then(|| LedgerReasoning {
            budget: self.call.reasoning_budget.unwrap_or(0),
            deltas,
            ms,
        })
    }

    /// v0.6 で足した台帳の項目 (`reasoning`・`extra_hash`・`n_ctx`) を入れる。`n_ctx` は、送ったとき (送らなかった
    /// 台帳は判定したとき) のスロットの文脈の長さ (04 §5.2.1 の「呼ぶのをやめた区切りの記録」)。
    fn finish_body(
        &self,
        mut body: LedgerBody,
        reasoning: Option<LedgerReasoning>,
        n_ctx: u32,
    ) -> LedgerBody {
        body.reasoning = reasoning;
        body.extra_hash = Some(self.target.extra_hash.clone());
        body.n_ctx = Some(n_ctx);
        body
    }

    /// 呼ぶのをやめた区切りの `failed` の台帳を書く (v0.6、04 §5.2.1 の「呼ぶのをやめた区切りの記録」・「思考で上限を
    /// 使い切ったとき」)。`sent` は送った呼び出しの数 (入力に入れる)。書いたら真。
    #[allow(clippy::too_many_arguments)]
    async fn write_failed(
        &self,
        work: &Work,
        call: &Call,
        sent: usize,
        reason: InvalidReason,
        to: &ServerInfo,
        tokens: LedgerTokens,
        reasoning: Option<LedgerReasoning>,
    ) -> bool {
        let caller = self.caller();
        let meta = LedgerMeta {
            segment: work.id,
            model_key: &self.target.model_key,
            build_info: Some(to.build_info.as_str()).filter(|b| !b.is_empty()),
            caller: &caller,
            attempts: 0,
            tokens,
        };
        let body = match b2::failed_ledger(call, sent, reason, &meta) {
            Ok(b) => self.finish_body(b, reasoning, to.n_ctx),
            Err(e) => {
                tracing::warn!(error = %e, "a failed ledger could not be assembled");
                return false;
            }
        };
        let first = work.body.pairs.first().copied();
        let saved = save(self.inner, body, first, self.target.clone()).await;
        let mut st = state(self.inner);
        st.server_errors.remove(&work.id);
        if saved == Saved::Written {
            st.counters.written += 1;
            st.counters.output_tokens += u64::from(tokens.output);
            *st.counters.failed.entry(reason.as_str()).or_default() += 1;
            true
        } else {
            false
        }
    }

    /// 区切り 1 つを呼び、台帳を書く (04 §5.2.1 の「呼び出しの進め方」)。`to` は、呼ぶ前に確かめた呼ぶ先の能力
    /// (`build_info` とスロットの文脈の長さを台帳に書く)。
    pub(super) async fn segment(&self, work: &Work, to: &ServerInfo, stop: &mut Yield<'_>) -> Done {
        let inner = self.inner;
        let pairs: Vec<Pair<'_>> = work
            .pairs
            .iter()
            .map(|p| Pair {
                utterance: p.utterance.view(),
                reply: p.reply.as_ref().map(OwnedText::view),
            })
            .collect();
        if pairs.is_empty() {
            tracing::info!("no pair of a segment can be read; it is not called");
            return Done::Skipped;
        }
        let candidates: Vec<Candidate<'_>> = work
            .candidates
            .iter()
            .map(|c| Candidate {
                turn: c.turn,
                pattern: c.pattern,
                new: c.new.clone(),
                old: c.old.clone(),
                previous: c.previous.as_ref().map(OwnedText::view),
            })
            .collect();
        let input = Input {
            language: inner.language,
            pairs: &pairs,
            candidates: &candidates,
            correction_version: CORRECTION_V1,
        };
        let layout = match Layout::new(&input) {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!(error = %e, "a segment call could not be laid out; it is skipped");
                return Done::Skipped;
            }
        };
        // 応答のスロットの空きは、要求を出す前 (計画を立てる前) に確かめる。処理中なら要求を出さずに終え、手順は
        // 待たせずに数秒後に確かめ直す (04 §4 の「応答のスロットが使用中のとき」、06 §4)。送る文の無い区切りは
        // 要求を出さないので確かめない。
        if !layout.is_empty() {
            match stop.run(response_slot_busy(&*self.call.client)).await {
                None => return Done::Stopped,
                Some(true) => return Done::Busy,
                Some(false) => {}
            }
        }
        let through = work.through();
        let (mut plan, mut call) = match self.fit(&layout, through, stop).await {
            Err(Unfit::Stopped) => return Done::Stopped,
            Err(Unfit::Plan(e)) => {
                tracing::warn!(error = %e, "a segment call could not be planned; it is skipped");
                return Done::Skipped;
            }
            Ok(x) => x,
        };
        if plan.nothing_sent() {
            // 閉じた区切りは、理由 `unsendable` の `failed` の台帳を書く (続けての失敗に数えない。v0.6、04 §5.2.1 の
            // 「呼ぶのをやめた区切りの記録」)。開いている末尾は往復が変われば送れうるので、覚えるだけにする。
            let written = work.body.closed
                && self
                    .write_failed(
                        work,
                        &call,
                        0,
                        InvalidReason::Unsendable,
                        to,
                        LedgerTokens::default(),
                        None,
                    )
                    .await;
            tracing::warn!(
                sentences = layout.sentence_count(),
                ledger = written,
                "no sentence of a segment fits the request budget"
            );
            if written {
                state(inner).unsent.remove(&work.id);
                return Done::Written;
            }
            state(inner).unsent.insert(work.id, work.body.pairs.len());
            return Done::Unsent;
        }
        state(inner).unsent.remove(&work.id);
        // 思考だけのモデルは、生成の上限と締切に思考の予算の分を足す (06 §6.1)。
        let reasoning_budget = self.call.reasoning_budget.unwrap_or(0);
        let limit = DEADLINE + crate::probe::reasoning_time(reasoning_budget, self.call.gen_tps);
        let mut deltas = 0u32;
        let mut thought_ms = 0u64;
        // 送った呼び出しの数 (台帳の入力に入れる)。
        let mut sent_requests = 0usize;

        let started = Instant::now();
        let mut tokens = LedgerTokens::default();
        let mut flow = Flow::default();
        let mut next = flow.start(call.requests.len());
        // 要求を送ったか (前景の実行のまとめの区切りの数、07 §5)。
        let mut sent = false;
        let (stopped, gave_up) = loop {
            let i = match next {
                Next::Send(i) => i,
                Next::Halve(i) => {
                    next = if let Some((p, _)) = plan.halve(i, &layout) {
                        tracing::info!(
                            "a segment call was cut at the output limit; it is sent in halves"
                        );
                        plan = p;
                        call = render(&layout, &plan, through);
                        flow.halved(call.requests.len())
                    } else {
                        flow.unsplittable(call.requests.len())
                    };
                    continue;
                }
                Next::Finish(Finish::Write { stopped, gave_up }) => break (stopped, gave_up),
                Next::Finish(Finish::Stopped) => return Done::Stopped,
                Next::Finish(Finish::Retry) => return Done::Retry,
                Next::Finish(Finish::Unreachable) => return Done::Unreachable,
                Next::Finish(Finish::Rejected) => {
                    // 設定の誤りが多いので続けての失敗に数える。台帳は `request_rejected` の `failed` で書き、
                    // `extra_hash` で設定を直したら呼び直す (v0.6、04 §5.2.1 の `needs_call`)。
                    let halted = self.count_health(Health::Error, HaltReason::Failures);
                    self.write_failed(
                        work,
                        &call,
                        sent_requests,
                        InvalidReason::RequestRejected,
                        to,
                        LedgerTokens::default(),
                        None,
                    )
                    .await;
                    return if halted { Done::Halted } else { Done::Rejected };
                }
                Next::Finish(Finish::ThinkingExhausted) => {
                    // 区切りを分けず、やり直さず、`thinking_exhausted` の `failed` の台帳を書き、続けての失敗に数える
                    // (06 §6.1)。思考の予算を増やしたら呼び直す (04 §5.2.1 の `needs_call`)。
                    tracing::warn!(
                        reasoning_deltas = deltas,
                        budget = reasoning_budget,
                        "a segment call used up its output limit while thinking"
                    );
                    let halted = self.count_health(Health::Error, HaltReason::ThinkingExhausted);
                    tokens.ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                    let reasoning = self.reasoning(deltas, thought_ms);
                    let written = self
                        .write_failed(
                            work,
                            &call,
                            sent_requests,
                            InvalidReason::ThinkingExhausted,
                            to,
                            tokens,
                            reasoning,
                        )
                        .await;
                    return if halted {
                        Done::Halted
                    } else if written {
                        Done::Written
                    } else {
                        Done::Skipped
                    };
                }
                Next::Finish(Finish::Misconfigured) => {
                    tracing::warn!(
                        "the segment call target is misconfigured; calls are stopped until it changes"
                    );
                    state(inner).halted = Some((self.target.halt_key(), HaltReason::Misconfigured));
                    return Done::Halted;
                }
            };
            let request = &call.requests[i];
            let req =
                super::chat_request(request, &self.call.extra, self.call.slot, reasoning_budget);
            sent_requests = sent_requests.max(i + 1);
            if !sent {
                sent = true;
                state(inner).counters.called += 1;
            }
            // 要求が飛んでいる間の印 (忘れるが、止まったことを確かめる、04 §7.2)。
            let in_flight = inner.activity.request();
            let streamed = stream(&*self.call.client, req, limit, stop).await;
            drop(in_flight);
            let ended = match streamed {
                Streamed::Stopped { text, thought } => {
                    deltas = deltas.saturating_add(thought.deltas);
                    thought_ms = thought_ms.saturating_add(thought.ms());
                    Ended::Read {
                        reading: b2::read_output(request, &text, StreamEnd::Stopped),
                        stopped: true,
                    }
                }
                Streamed::Finished {
                    text,
                    length,
                    usage,
                    thought,
                } => {
                    deltas = deltas.saturating_add(thought.deltas);
                    thought_ms = thought_ms.saturating_add(thought.ms());
                    if let Some(u) = usage {
                        let to_u32 = |n: u64| u32::try_from(n).unwrap_or(u32::MAX);
                        tokens.input = tokens.input.saturating_add(to_u32(u.prompt_tokens));
                        tokens.output = tokens.output.saturating_add(to_u32(u.completion_tokens));
                    }
                    if length && thought.deltas > 0 && text.trim().is_empty() {
                        // 思考で上限を使い切った (本文が空、06 §6.1)。
                        Ended::ThinkingExhausted
                    } else {
                        let end = if length {
                            StreamEnd::Length
                        } else {
                            StreamEnd::Finished
                        };
                        Ended::Read {
                            reading: b2::read_output(request, &text, end),
                            stopped: false,
                        }
                    }
                }
                Streamed::Failed(Failure::Transient) => {
                    let mut st = state(inner);
                    let n = st.server_errors.entry(work.id).or_default();
                    *n += 1;
                    Ended::Transient { count: *n }
                }
                Streamed::Failed(Failure::Rejected) => Ended::Rejected,
                Streamed::Failed(Failure::Unreachable) => Ended::Unreachable,
                Streamed::Failed(Failure::Misconfigured) => Ended::Misconfigured,
            };
            next = flow.on(ended, call.requests.len());
        };
        tokens.ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let results = flow.into_results();
        let health = flow::health(&results, gave_up);
        if health == Health::Error && self.count_health(health, HaltReason::Failures) {
            // 続けて失敗した区切りには `failed` の台帳を書かずに止める (04 §5.2.1 の「続けて失敗したとき」)。
            return Done::Halted;
        }
        if health == Health::Answered {
            flow::tally(&mut state(inner).consecutive, health);
        }
        // 締切切れと 5xx で送り直した回数 (諦めた呼び出しの最後の失敗は、送り直していない)。
        let failures = state(inner)
            .server_errors
            .get(&work.id)
            .copied()
            .unwrap_or(0);
        let attempts = failures.saturating_sub(u32::from(gave_up));
        let caller = self.caller();
        let meta = LedgerMeta {
            segment: work.id,
            model_key: &self.target.model_key,
            build_info: Some(to.build_info.as_str()).filter(|b| !b.is_empty()),
            caller: &caller,
            attempts,
            tokens,
        };
        let reasoning = self.reasoning(deltas, thought_ms);
        let body = match b2::ledger_body(&call, &results, &meta) {
            Ok(b) => self.finish_body(b, reasoning, to.n_ctx),
            Err(b2::AssembleError::NoResult) if stopped => return Done::Stopped,
            Err(e) => {
                tracing::warn!(error = %e, "a ledger could not be assembled");
                return Done::Skipped;
            }
        };
        let first = work.body.pairs.first().copied();
        let output_tokens = u64::from(body.tokens.output);
        // `failed` の台帳の理由の種類 (前景の実行のまとめ、07 §5)。締切切れ・5xx 以外は型が合わないとして数える。
        let failed_reason: Option<&'static str> =
            (body.status() == evorag_memory::LedgerStatus::Failed).then(|| {
                if gave_up {
                    InvalidReason::ServerError.as_str()
                } else {
                    "invalid"
                }
            });
        let saved = save(inner, body, first, self.target.clone()).await;
        {
            let mut st = state(inner);
            st.server_errors.remove(&work.id);
            if saved == Saved::Written {
                st.counters.written += 1;
                st.counters.output_tokens += output_tokens;
                if let Some(reason) = failed_reason {
                    *st.counters.failed.entry(reason).or_default() += 1;
                }
            }
        }
        match (saved, stopped) {
            (_, true) => Done::Stopped,
            (Saved::Written, false) => Done::Written,
            (Saved::Discarded | Saved::Kept, false) => Done::Skipped,
        }
    }
}

/// 応答のスロット (0) が処理中か (06 §4)。`/slots` が使えなければ見ない。
pub(super) async fn response_slot_busy(llm: &dyn LlmClient) -> bool {
    llm.slots()
        .await
        .is_ok_and(|s| s.iter().any(|x| x.id == 0 && x.is_processing))
}
