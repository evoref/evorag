//! 話題の見出しを呼ぶ (長い待機の手順 2、04 §4 の「長い待機の段取り」・§5.7 の「見出しの呼び出し」、v0.6)。
//!
//! - **きっかけ**: 群を書き直した後 ([`touch`]) と起動の後。長い待機に入ったとき (`sleep.rs`) だけ動かす。
//! - **呼ぶ群**: 見出しの台帳の無い群と、使う台帳の `inputs` の `lines` の単位のうち群の核にあるものが核の半分を
//!   下回った群 (作りの細目 (M6.5)、04 §5.7)。群の最近の順 (`to` の新しい順、無い群は後ろ、同じなら群の ID の順)。
//!   最新の台帳が `failed` の群は、同じ核で呼び直さない (`rebuild --ledgers` に任せる)。
//! - **1 回の量**: 1 回の長い待機 (操作の世代) で [`CALLS_PER_LONG_IDLE`] 回まで。
//! - **書く前の確かめ**: `facts_lock` の下で読み直し、群がまだあり、行の単位がまだあって private でなく、送った後に
//!   足された忘れるの指示が行の鍵にも見出しの語句にも当たらないときだけ書く。前の同じ群の台帳は同じ依頼で消す。

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use evorag_llm::{ChatMessage, ChatRequest, Generation, Role};
use evorag_memory::title_call::{
    self, CALLS_PER_LONG_IDLE, CONTEXT_TOKENS, DEADLINE_SECS, LINES_MAX, MAX_TOKENS,
    REQUEST_MAX_TOKENS, TITLE_VARIANT, TitleSource,
};
use evorag_memory::{
    KIND_TOPIC, KIND_UNIT, LedgerReasoning, LedgerStatus, LedgerTokens, SubstringKeys, TitleLine,
    TopicBody, TopicTitleBody, UnitBody,
};
use evorag_store::Read;
use evorag_types::Id;
use sha2::{Digest, Sha256};

use super::call::{Failure, Streamed, Yield, response_slot_busy, stream};
use super::{Target, halted_for, state as ledger_state};
use crate::sleep::Ran;
use crate::{Inner, MemoryRoute};

/// 手順の状態 (このプロセスの間だけ)。
#[derive(Default)]
pub(crate) struct State {
    /// 群が変わったかもしれないたびに増える。
    version: u64,
    clean: Option<u64>,
    /// 呼んだ回数を数えている長い待機 (操作の世代) と、その回数。
    window: Option<u64>,
    calls: usize,
}

fn state(inner: &Inner) -> std::sync::MutexGuard<'_, State> {
    inner.titles.lock().unwrap_or_else(|e| e.into_inner())
}

/// 群が変わったかもしれない (群の手順が書いた後・忘れる・削除の後)。
pub(crate) fn touch(inner: &Inner) {
    state(inner).version += 1;
}

/// 今の長い待機で、まだ呼べる回数。
fn budget_left(st: &State, generation: u64) -> usize {
    if st.window == Some(generation) {
        CALLS_PER_LONG_IDLE.saturating_sub(st.calls)
    } else {
        CALLS_PER_LONG_IDLE
    }
}

/// 要るか (見出しを使い、起動の突き合わせが済み、確かめていない変更があり、今の長い待機で呼べる回数が残るとき)。
pub(crate) fn needed(inner: &Inner) -> bool {
    if !crate::organize::titles_enabled(inner)
        || inner.facts_key.key().is_none()
        || !inner.startup_done.load(std::sync::atomic::Ordering::SeqCst)
    {
        return false;
    }
    let generation = inner.activity.generation();
    {
        let st = state(inner);
        if st.clean == Some(st.version) || budget_left(&st, generation) == 0 {
            return false;
        }
    }
    callable(inner)
}

/// memory の役割を今呼べるか (呼ぶ先が決まり、新しい版の台帳が無く、区切りの呼び出しを止めていない)。呼べない間は
/// 手順を要るとしない (残りの手順に数えず、`evorag sleep` を失敗で終えない。呼べるようになれば、また要る)。
fn callable(inner: &Inner) -> bool {
    if inner.store.creation_blocked(evorag_memory::KIND_PROPOSAL) {
        return false;
    }
    match crate::memory_role::resolve(inner).1 {
        MemoryRoute::Call(c) => !halted_for(
            ledger_state(inner).halted.as_ref(),
            &Target::of(&c).halt_key(),
        ),
        _ => false,
    }
}

/// 呼ぶ群 1 つの材料。
struct Job {
    topic: Id,
    lines: Vec<TitleSource>,
    /// 行ごとの値の鍵と照合の鍵 (16 進)。
    vks: Vec<Vec<String>>,
}

/// 群の最近の順 (`to` の新しい順、無い群は後ろ、同じなら群の ID の順)。
fn recent_order(a: &(Id, TopicBody), b: &(Id, TopicBody)) -> std::cmp::Ordering {
    match (&a.1.to, &b.1.to) {
        (Some(x), Some(y)) => y.cmp(x),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
    .then(a.0.cmp(&b.0))
}

/// 見出しを呼ぶか (04 §5.7 の「作り直しの時機」): 台帳の無い群は呼ぶ。最新の台帳 (`complete` でも `failed` でも)
/// の `lines` の単位のうち核にあるものが、核の数の半分を下回れば (核が入れ替わった) 呼ぶ。最新の台帳が同じ核で
/// `failed` なら呼び直さない (`rebuild --ledgers` に任せる)。
fn wants(core: &[Id], latest: Option<&TopicTitleBody>) -> bool {
    let Some(latest) = latest else {
        return true;
    };
    let lines: BTreeSet<Id> = latest.inputs.lines.iter().map(|l| l.unit).collect();
    let kept = core.iter().filter(|u| lines.contains(u)).count();
    kept * 2 < core.len()
}

fn wants_title(r: &evorag_store::ReadTxn<'_>, id: Id, body: &TopicBody) -> bool {
    let all = crate::organize::titles_of(r, id);
    wants(&body.core, all.last().map(|(_, b)| b))
}

/// 送る行を選ぶ (04 §5.7 の「入力」の作りの細目 (M6.5)): 群の核の単位を先に、残りをその後に、それぞれ並びの日付の
/// 新しい順 (日付の無い単位は後ろ、同じなら単位の ID の順) に並べ、24 件までにする。要求に入らなければ末尾から
/// 減らす (核の単位を最後まで残す。核の入れ替わりで呼び直す判定と合わせるため)。
fn select_lines<T>(
    mut units: Vec<(Option<String>, Id, T)>,
    core: &[Id],
) -> Vec<(Option<String>, Id, T)> {
    units.sort_by(|a, b| {
        let in_core = |x: &(Option<String>, Id, T)| !core.contains(&x.1);
        in_core(a).cmp(&in_core(b)).then(match (&a.0, &b.0) {
            (Some(x), Some(y)) => y.cmp(x).then(a.1.cmp(&b.1)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.1.cmp(&b.1),
        })
    });
    units.truncate(LINES_MAX);
    units
}

/// 新しい台帳と同じ依頼で消す、同じ群の前の台帳 (`complete` の台帳は、新しい台帳が `complete` のときだけ消す。
/// 呼び直しが失敗しても、使える見出しを失わないため)。
fn replaced(new_complete: bool, olds: &[(Id, TopicTitleBody)]) -> Vec<Id> {
    olds.iter()
        .filter(|(_, b)| new_complete || b.status() != LedgerStatus::Complete)
        .map(|(id, _)| *id)
        .collect()
}

/// 呼ぶ群を読む (最大 `max`)。
fn jobs(inner: &Inner, max: usize) -> Option<Vec<Job>> {
    let key = inner.facts_key.key()?.clone();
    let r = inner.store.read().ok()?;
    let gate = crate::recall::UnitGate::load(&r, inner.language);
    let mut topics: Vec<(Id, TopicBody)> = Vec::new();
    r.for_each(KIND_TOPIC, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<TopicBody>()
        {
            topics.push((e.id, b));
        }
        true
    })
    .ok()?;
    topics.sort_by(recent_order);
    let mut out = Vec::new();
    for (id, body) in topics {
        if out.len() >= max {
            break;
        }
        if !wants_title(&r, id, &body) {
            continue;
        }
        let units: Vec<(Option<String>, Id, UnitBody)> = body
            .units
            .iter()
            .filter_map(|u| match r.get(KIND_UNIT, *u) {
                Ok(Some(Read::Ok(e))) => e
                    .body_as::<UnitBody>()
                    .ok()
                    .filter(|b| !gate.private(*u, b))
                    .map(|b| (order_date(&b), *u, b)),
                _ => None,
            })
            .collect();
        if units.is_empty() {
            continue;
        }
        let units = select_lines(units, &body.core);
        let vks = units
            .iter()
            .map(|(_, _, b)| {
                vec![
                    b.vk.clone(),
                    evorag_memory::loose_key(&key, &b.value).to_hex(),
                ]
            })
            .collect();
        let lines = units
            .into_iter()
            .map(|(date, unit, b)| TitleSource {
                unit,
                entity: b.entity,
                aspect: b.aspect,
                value: b.value,
                date,
            })
            .collect();
        out.push(Job {
            topic: id,
            lines,
            vks,
        });
    }
    Some(out)
}

fn order_date(b: &UnitBody) -> Option<String> {
    b.when
        .as_ref()
        .and_then(|w| w.from.as_deref())
        .and_then(evorag_memory::order_date)
}

/// 要求の上限に収まるまで古い行 (末尾) を減らす (04 §5.7 の「上限・締切・要る文脈」)。`/tokenize` が使えなければ
/// 見積もりで数え、予算を 2 割減らす。
async fn fit(
    call: &crate::MemoryCall,
    job: &mut Job,
    lang: evorag_types::PromptLanguage,
    stop: &mut Yield<'_>,
) -> Option<bool> {
    let system = title_call::system(lang);
    while !job.lines.is_empty() {
        let user = title_call::user_message(&job.lines, lang);
        let text = format!("{system}\n{user}");
        let fits = match stop.run(call.client.count_tokens(&text)).await? {
            Ok(n) => n <= REQUEST_MAX_TOKENS,
            Err(_) => crate::context::estimate(&text) <= REQUEST_MAX_TOKENS * 4 / 5,
        };
        if fits {
            return Some(true);
        }
        job.lines.pop();
        job.vks.pop();
    }
    Some(false)
}

/// 1 回の呼び出しの終わり方。
enum Called {
    /// 台帳に書く本体。
    Body(Box<TopicTitleBody>),
    /// 書かずに次の機会に送り直す (締切切れ・5xx・繋がらない)。手順を終える。
    Retry,
    /// 構成の誤り (呼ぶ先が変わった)。手順を終える。
    Misconfigured,
    /// 利用者の操作で止めた。
    Stopped,
}

fn hex(b: &[u8]) -> String {
    use std::fmt::Write;
    b.iter().fold(String::new(), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

/// 見出しの要求 (04 §5.7: 型縛り・temperature 0・固定の seed・固定のスロット・要求の付け足し)。`reasoning` は思考の
/// 予算 (思考だけのモデル、06 §6.1。ほかは 0)。生成の上限に足し、1 以上なら要求にも `thinking_budget_tokens` として
/// 付ける (`extra` に同じ項目があれば、そちらを採る)。
fn title_request(
    system: &str,
    user: &str,
    lines: usize,
    extra: &evorag_llm::RequestExtra,
    slot: Option<u32>,
    reasoning: u32,
) -> ChatRequest {
    let mut extra = extra.clone();
    extra.insert("response_format".into(), title_call::response_format(lines));
    crate::probe::add_thinking_budget(&mut extra, reasoning);
    ChatRequest {
        messages: vec![
            ChatMessage::new(Role::System, system.to_owned()),
            ChatMessage::new(Role::User, user.to_owned()),
        ],
        generation: Generation {
            temperature: 0.0,
            top_p: 1.0,
            max_tokens: Some(MAX_TOKENS.saturating_add(reasoning)),
            seed: Some(1),
        },
        id_slot: slot,
        model: None,
        extra,
    }
}

/// 群 1 つを呼ぶ。
async fn call_one(
    inner: &Inner,
    call: &crate::MemoryCall,
    target: &Target,
    job: &Job,
    n_ctx: Option<u32>,
    stop: &mut Yield<'_>,
) -> Called {
    let lang = inner.language;
    let user = title_call::user_message(&job.lines, lang);
    let system = title_call::system(lang);
    let reasoning_budget = call.reasoning_budget.unwrap_or(0);
    let req = title_request(
        system,
        &user,
        job.lines.len(),
        &call.extra,
        call.slot,
        reasoning_budget,
    );
    let input_hash = {
        let mut h = Sha256::new();
        h.update(system.as_bytes());
        h.update([0u8]);
        h.update(user.as_bytes());
        hex(&h.finalize())
    };
    let limit = Duration::from_secs(DEADLINE_SECS)
        + crate::probe::reasoning_time(reasoning_budget, call.gen_tps);
    let started = Instant::now();
    let in_flight = inner.activity.request();
    let streamed = stream(&*call.client, req, limit, stop).await;
    drop(in_flight);
    let mut body = TopicTitleBody::new(job.topic);
    body.variant = TITLE_VARIANT.to_owned();
    body.model_key.clone_from(&target.model_key);
    body.build_info = Some(target.build_info.clone()).filter(|b| !b.is_empty());
    body.extra_hash = Some(target.extra_hash.clone());
    body.n_ctx = n_ctx;
    body.inputs.lines = job
        .lines
        .iter()
        .zip(&job.vks)
        .map(|(l, vks)| TitleLine {
            unit: l.unit,
            vks: vks.clone(),
        })
        .collect();
    body.inputs.input_hash = Some(input_hash);
    let sent: Vec<Id> = job.lines.iter().map(|l| l.unit).collect();
    let mut tokens = LedgerTokens::default();
    let fail = |body: &mut TopicTitleBody, code: &str| {
        body.status = LedgerStatus::Failed.name().unwrap_or("failed").to_owned();
        body.output = evorag_memory::TitleOutput::default();
        body.output.set_invalid("title", code);
    };
    match streamed {
        Streamed::Stopped { .. } => return Called::Stopped,
        Streamed::Failed(Failure::Transient | Failure::Unreachable) => return Called::Retry,
        Streamed::Failed(Failure::Misconfigured) => return Called::Misconfigured,
        Streamed::Failed(Failure::Rejected) => fail(&mut body, "request_rejected"),
        Streamed::Finished {
            text,
            length,
            usage,
            thought,
        } => {
            if let Some(u) = usage {
                tokens.input = u32::try_from(u.prompt_tokens).unwrap_or(u32::MAX);
                tokens.output = u32::try_from(u.completion_tokens).unwrap_or(u32::MAX);
            }
            if thought.deltas > 0 {
                body.reasoning = Some(LedgerReasoning {
                    budget: reasoning_budget,
                    deltas: thought.deltas,
                    ms: thought.ms(),
                });
            }
            let read = title_call::read_output(&text, &sent, &evorag_memory::b3::Rules::bundled());
            if length && thought.deltas > 0 && text.trim().is_empty() {
                fail(&mut body, "thinking_exhausted");
            } else if length && read.output.title.is_none() {
                fail(&mut body, "truncated");
            } else {
                if read.unknown_picks > 0 {
                    tracing::info!(
                        dropped = read.unknown_picks,
                        "unknown picks of a topic title were dropped"
                    );
                }
                body.status = LedgerStatus::Complete
                    .name()
                    .unwrap_or("complete")
                    .to_owned();
                body.output = read.output;
            }
        }
    }
    tokens.ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    body.tokens = tokens;
    Called::Body(Box::new(body))
}

/// 書く前の確かめ (`facts_lock` の下)。群がまだあり、行の単位がまだあって private でなく、効いている忘れるの指示が
/// 行の鍵にも見出しの語句にも当たらなければ、書く依頼 (前の同じ群の台帳を消す) を返す。
fn checked_request(inner: &Inner, body: &mut TopicTitleBody) -> Option<evorag_store::WriteRequest> {
    let key = inner.facts_key.key()?.clone();
    let r = inner.store.read().ok()?;
    let topic = body.topic?;
    if !matches!(r.get(KIND_TOPIC, topic), Ok(Some(Read::Ok(_)))) {
        return None;
    }
    let gate = crate::recall::UnitGate::load(&r, inner.language);
    for l in &body.inputs.lines {
        let alive = match r.get(KIND_UNIT, l.unit) {
            Ok(Some(Read::Ok(e))) => e
                .body_as::<UnitBody>()
                .is_ok_and(|b| !gate.private(l.unit, &b)),
            _ => false,
        };
        if !alive {
            return None;
        }
    }
    let set = super::directive_set(&r, inner.language)?;
    body.inputs.forgets_seen = set.forgets().iter().map(|f| f.id()).max();
    let line_keys: BTreeSet<evorag_memory::ValueKey> = body
        .inputs
        .lines
        .iter()
        .flat_map(|l| l.vks.iter())
        .filter_map(|h| evorag_memory::ValueKey::from_hex(h))
        .collect();
    let title_keys = body
        .output
        .title
        .as_deref()
        .map(|t| SubstringKeys::of(&key, t));
    let hit = set.forgets().iter().any(|f| {
        f.vks().iter().any(|k| line_keys.contains(k))
            || title_keys.as_ref().is_some_and(|t| t.hits(f.vks()))
    });
    if hit {
        return None;
    }
    let complete = body.status() == LedgerStatus::Complete;
    let replaces: Vec<evorag_store::Envelope> =
        replaced(complete, &crate::organize::titles_of(&r, topic))
            .into_iter()
            .filter_map(|id| match r.get(evorag_memory::KIND_PROPOSAL, id) {
                Ok(Some(Read::Ok(e))) => Some(e),
                _ => None,
            })
            .collect();
    crate::writes(inner)
        .topic_title(body, &replaces)
        .ok()
        .map(|(_, req)| req)
}

/// 手順を動かす。利用者が操作したら、流れている要求を止めて `None` を返す (書きかけの見出しは書かない)。
pub(crate) async fn run(inner: &Arc<Inner>, generation: u64) -> Option<Ran> {
    let mut stop = Yield::new(inner);
    if inner.activity.generation() != generation {
        return None;
    }
    let version = state(inner).version;
    let budget = {
        let mut st = state(inner);
        if st.window != Some(generation) {
            st.window = Some(generation);
            st.calls = 0;
        }
        budget_left(&st, generation)
    };
    // 呼ぶ群を先に読む (無ければ呼ぶ先を確かめずに終える)。
    let worker = inner.clone();
    let Ok(Some(mut jobs)) = tokio::task::spawn_blocking(move || jobs(&worker, budget)).await
    else {
        return Some(Ran::Finished(false));
    };
    if jobs.is_empty() {
        state(inner).clean = Some(version);
        return Some(Ran::Finished(false));
    }
    let blocked = inner.store.creation_blocked(evorag_memory::KIND_PROPOSAL);
    let call = match crate::memory_role::resolve(inner).1 {
        MemoryRoute::Call(c) if !blocked => c,
        // 呼べない (memory の役割を止めている・点検に通らない・新しい版の台帳がある)。待たせて試し直す。
        _ => return Some(Ran::Finished(false)),
    };
    let target = Target::of(&call);
    // 区切りの呼び出しを続けての失敗で止めた呼ぶ先には、見出しも呼ばない。
    if halted_for(ledger_state(inner).halted.as_ref(), &target.halt_key()) {
        return Some(Ran::Finished(false));
    }
    let n_ctx = stop.run(call.verify()).await?.ok().map(|i| i.n_ctx);
    let reasoning = call.reasoning_budget.unwrap_or(0) as usize;
    if n_ctx.is_some_and(|n| (n as usize) < CONTEXT_TOKENS + reasoning) {
        // 要る文脈の長さが足りない構成では呼ばない (04 §5.7)。
        tracing::info!("the memory slot is too small for topic titles; they are not called");
        state(inner).clean = Some(version);
        return Some(Ran::Finished(false));
    }
    let mut progressed = false;
    let more = jobs.len() >= budget;
    for job in &mut jobs {
        if stop.run(response_slot_busy(&*call.client)).await? {
            return Some(if progressed {
                Ran::Finished(true)
            } else {
                Ran::SlotBusy
            });
        }
        if !fit(&call, job, inner.language, &mut stop).await? {
            continue;
        }
        state(inner).calls += 1;
        let mut body = match call_one(inner, &call, &target, job, n_ctx, &mut stop).await {
            Called::Body(b) => *b,
            Called::Stopped => return None,
            Called::Retry => return Some(Ran::Finished(progressed)),
            Called::Misconfigured => {
                crate::memory_role::mark_unreachable(inner);
                return Some(Ran::Finished(progressed));
            }
        };
        let req = {
            let _lock = inner.facts_lock.lock().await;
            let Some(req) = checked_request(inner, &mut body) else {
                continue;
            };
            // 観測の点 (試験のため): 見出しの台帳のコミットの前と後 (09 §4 の v0.6 の注入の点)。
            inner.points.mark("title_before_write");
            crate::write_outcome(inner, req).await
        };
        match req {
            Ok(_) => {
                inner.points.mark("title_commit");
                progressed = true;
                crate::ledgers::title_keys::touch(inner);
                // 見出しの台帳も台帳 (`proposal`) なので、導出の指紋の成分 (台帳の件数と最大の ID、04 §5.3) が変わる。
                // 導き直して指紋を書き直さないと、単位が今の入力で導き終えていないとみなされ、プロファイルと窓の
                // 日付が応答から落ちる (フェイルクローズ、04 §5.4)。単位は変わらないので、導き直しは指紋だけを
                // 書き直す。
                crate::ledgers::derive::touch(inner);
                tracing::info!(status = %body.status, "a topic title ledger was written");
            }
            Err(e) => {
                tracing::warn!(error = %e, "a topic title ledger could not be written");
                return Some(Ran::Finished(progressed));
            }
        }
    }
    if !more {
        let mut st = state(inner);
        if st.version == version {
            st.clean = Some(version);
        }
    }
    Some(Ran::Finished(progressed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use evorag_memory::TitleLine;

    /// 見出しの要求は、思考の予算が 1 以上なら `thinking_budget_tokens` を付け、0 なら付けない。設定の付け足しに
    /// 同じ項目があれば、そちらを送る (06 §6.1 の「思考の予算を要求に付ける」)。
    ///
    /// verifies: AC-FR-516-5
    #[test]
    fn the_title_request_carries_a_positive_thinking_budget() {
        let key = crate::probe::THINKING_BUDGET_KEY;
        let none = evorag_llm::RequestExtra::new();
        let r = title_request("s", "u", 3, &none, Some(1), 0);
        assert!(!r.extra.contains_key(key), "a zero budget is not sent");
        assert_eq!(r.generation.max_tokens, Some(MAX_TOKENS));
        assert_eq!(r.id_slot, Some(1));

        let r = title_request("s", "u", 3, &none, None, 512);
        assert_eq!(r.extra.get(key), Some(&serde_json::json!(512)));
        assert_eq!(r.generation.max_tokens, Some(MAX_TOKENS + 512));
        assert!(r.extra.contains_key("response_format"));

        let mut config = evorag_llm::RequestExtra::new();
        config.insert(key.into(), serde_json::json!(32));
        let r = title_request("s", "u", 3, &config, None, 512);
        assert_eq!(
            r.extra.get(key),
            Some(&serde_json::json!(32)),
            "the settings win"
        );
    }

    fn id(n: u8) -> Id {
        Id::from_bytes([n; 16])
    }

    fn ledger(status: LedgerStatus, lines: &[Id]) -> TopicTitleBody {
        let mut b = TopicTitleBody::new(id(200));
        b.status = status.name().unwrap_or_default().to_owned();
        b.inputs.lines = lines
            .iter()
            .map(|u| TitleLine {
                unit: *u,
                vks: Vec::new(),
            })
            .collect();
        b
    }

    /// 核の単位は、日付が古くても無くても、送る行に先に入る (群が 24 件を超えても、書いた直後に呼び直しにならない)。
    ///
    /// verifies: 04 §5.7 (見出しの呼び出しの入力・作り直しの時機、作りの細目 (M6.5))
    #[test]
    fn core_units_come_first_in_the_lines() {
        let core = [id(1), id(2)];
        let mut units = vec![
            (None, id(1), ()),
            (Some("2020-01-01".to_owned()), id(2), ()),
        ];
        for n in 10..50u8 {
            let d = format!("2026-{:02}-{:02}", 1 + n % 12, 1 + n % 28);
            units.push((Some(d), id(n), ()));
        }
        let picked = select_lines(units, &core);
        assert_eq!(picked.len(), LINES_MAX);
        assert_eq!(picked[0].1, id(2), "dated core first");
        assert_eq!(picked[1].1, id(1));
        let lines: Vec<Id> = picked.iter().map(|x| x.1).collect();
        let written = ledger(LedgerStatus::Complete, &lines);
        assert!(
            !wants(&core, Some(&written)),
            "no re-call right after writing"
        );
    }

    /// 呼び直しが失敗しても `complete` の台帳は消さず、同じ核では呼び直さない。核が入れ替われば呼ぶ。
    ///
    /// verifies: 04 §5.7 (作り直しの時機・選び方、作りの細目 (M6.5))
    #[test]
    fn a_failed_re_call_keeps_the_complete_ledger() {
        let core = [id(1), id(2), id(3), id(4)];
        let olds = vec![
            (id(100), ledger(LedgerStatus::Complete, &[id(1), id(9)])),
            (id(101), ledger(LedgerStatus::Failed, &[id(1)])),
        ];
        assert_eq!(replaced(false, &olds), vec![id(101)]);
        assert_eq!(replaced(true, &olds), vec![id(100), id(101)]);
        assert!(wants(&core, Some(&olds[0].1)), "the core moved");
        let failed = ledger(LedgerStatus::Failed, &core);
        assert!(
            !wants(&core, Some(&failed)),
            "the same core failed: no re-call"
        );
        assert!(wants(&core, None));
    }
}
