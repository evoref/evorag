//! プロファイルを作り直して文脈に置く (04 §5.4、05 §4.1 の順 4・「プロファイルの差し替え」、04 §4 の手順 6、v0.5 の根)。
//!
//! 中身・並べ方・予算の選び方・差し替えの決め方は `evorag_memory::profile` の純粋な関数が持ち、ここは次を受け持つ。
//!
//! - **作る**: 記録した単位を読み、[`evorag_memory::profile::rows`] で行の候補を作り、行ごとに `/tokenize` で数えて
//!   [`evorag_memory::profile::render`] で本文と版にする。数えられないときは見積もり、予算を 2 割減らす (06 §8。
//!   数えられるようになったら 1 度だけ作り直す)。作ったものはプロセスの中だけに覚え、作り直す時機のほかは同じ
//!   バイト列を使い続ける (単位が変わらないターンでは、プロファイルを含む要求の先頭が前のターンと一致する、
//!   AC-FR-316-1)。
//! - **作り直す時機** (04 §5.4): 起動の後 ([`prepare`])、導出の手順が導き終えた後 ([`touch`]。裏の処理の手順 6 で
//!   作り直し、変わっていて差し替えの時機が来ていれば次のターンの分を先に処理させる)、忘れる・private・private の
//!   解除・削除の操作の後 ([`invalidate`]。次のターンの前に必ず作り直す)、予算が変わったとき。
//! - **作れないとき** (フェイルクローズ): 忘れるの鍵 (`memory.forget_key`) が使えない、記録した導出の指紋の成分が
//!   今と合わない (導出が今の入力で済んでいない。導出で付けた private の印を信じられない、04 §5.5 の区切りの鍵と
//!   同じ)、読めない単位がある、ときは作らない。前に作ったものが統治の操作より後のものなら置き続け (台帳が増えた
//!   だけなら、導き終えるまで前のプロファイルのまま)、そうでなければ置かない。置かないと決めたときは、鍵が使えない
//!   ときと同じに記録し、作れるようになった次のターンで置き直す (05 §4.1 の (b))。
//! - **置く** ([`Pick`]): セッションごとに置いた記録 ([`evorag_memory::profile::Placed`] と本文) を持ち、
//!   [`evorag_memory::profile::decide`] で次のターンに置くものを決める。メモリを切ったセッション (FR-409) にも
//!   置かない。差し替えたら先読みの世代の番号を上げる (05 §4.5)。

use std::collections::HashMap;
use std::sync::Arc;

use evorag_memory::b3::{Dictionary, Rules};
use evorag_memory::profile::{
    self, Decision, History, KeyState, Place, Placed, Profile, SwapPoint,
};
use evorag_memory::{KIND_UNIT, UnitBody};
use evorag_store::Read;
use evorag_types::Id;

use crate::{Inner, context};

/// プロファイルの状態 (このプロセスの間だけ)。
pub(crate) struct State {
    /// 単位が変わったかもしれないたびに増える ([`touch`]・[`invalidate`])。作り直し終えた版 (`clean`) と違えば、
    /// sleep-time に作り直す。
    version: u64,
    clean: Option<u64>,
    /// 忘れる・private・private の解除・削除の操作の回数 (データ根の全体、05 §4.1 の差し替えの細目)。
    governance: u64,
    /// 作ったプロファイル。
    built: Option<Built>,
    /// セッションごとに置いたもの (起動の後は無い。最初のターンで差し替える)。
    placed: HashMap<Id, Placement>,
}

impl Default for State {
    /// 起動のときは、起動の後の準備 ([`prepare`]) で作るので、sleep-time の手順は要らない状態で始める。
    fn default() -> Self {
        Self {
            version: 0,
            clean: Some(0),
            governance: 0,
            built: None,
            placed: HashMap::new(),
        }
    }
}

/// 作ったプロファイルと、作り始めたときの予算・操作の回数・版。
struct Built {
    budget: usize,
    governance: u64,
    /// 作り始めたときの `State::version` (後から始めて先に終えた作り直しを、古い結果で上書きしないため)。
    version: u64,
    /// すべての文字列を `/tokenize` で数えたか。
    exact: bool,
    /// 行が無ければ `None` (置かない)。
    profile: Option<Profile>,
}

/// セッションに置いたもの。
#[derive(Clone)]
struct Placement {
    record: Placed,
    /// 置いたプロファイル (`record.version` の本文。置かなかったときは `None`)。
    profile: Option<Profile>,
}

fn state(inner: &Inner) -> std::sync::MutexGuard<'_, State> {
    inner.profile.lock().unwrap_or_else(|e| e.into_inner())
}

/// 単位が変わったかもしれない (導出の手順が導き終えた)。sleep-time の手順で作り直す。
pub(crate) fn touch(inner: &Inner) {
    state(inner).version += 1;
}

/// 忘れる・private・private の解除・削除の操作をコミットした (04 §5.4 の「作り直す時機」)。次のターンの前に必ず
/// 作り直して差し替える。先読みした枠を捨てる (05 §4.5 の先読みの世代)。
pub(crate) fn invalidate(inner: &Inner) {
    {
        let mut st = state(inner);
        st.governance += 1;
        st.version += 1;
    }
    drop(inner.pre.bump());
}

/// sleep-time の手順が要るか (起動の後の突き合わせが済み、作り直していない変化があるとき)。
pub(crate) fn needed(inner: &Inner) -> bool {
    if !inner.startup_done.load(std::sync::atomic::Ordering::SeqCst) {
        return false;
    }
    let st = state(inner);
    st.clean != Some(st.version)
}

/// 今の接続の、プロファイルの予算 (05 §4.1 の順 4。`n_ctx` が小さければ半分)。
fn budget(inner: &Inner) -> usize {
    let (_, server, _) = inner.conn();
    let n_ctx = server.n_ctx as usize;
    let reserve = context::reserve_for_output(n_ctx, inner.reserve);
    context::frame_budgets(n_ctx, reserve, true).facts
}

/// 作れなかった理由。
enum Unready {
    /// 鍵が使えない・導出が今の入力で済んでいない・読めない単位がある (作れるようになったら作る)。
    Closed,
    /// 記録を読めなかった (sleep-time の手順は、間をおいて試し直す)。
    Failed,
}

/// 作ったプロファイルと、すべてを `/tokenize` で数えたか。
struct Made {
    profile: Option<Profile>,
    exact: bool,
}

/// 記録した単位を読んで行の候補を作る (I/O は読み取りだけ)。
fn read_rows(inner: &Inner) -> Result<Vec<profile::Row>, Unready> {
    if inner.facts_key.key().is_none() {
        return Err(Unready::Closed);
    }
    let r = inner.store.read().map_err(|_| Unready::Failed)?;
    // 導出が今の入力で済んでいなければ、導出で付けた private の印を信じられないので作らない (04 §5.5 と同じ)。
    if !crate::ledgers::derive::units_current(inner, &r) {
        return Err(Unready::Closed);
    }
    let mut units: Vec<(Id, UnitBody)> = Vec::new();
    let mut unreadable = 0usize;
    r.for_each(KIND_UNIT, |x| {
        match x {
            Read::Ok(e) => match e.body_as::<UnitBody>() {
                Ok(b) => units.push((e.id, b)),
                Err(_) => unreadable += 1,
            },
            _ => unreadable += 1,
        }
        true
    })
    .map_err(|_| Unready::Failed)?;
    if unreadable > 0 {
        // 読めない単位の private の印を確かめられない (導出が作り直すまで作らない、04 §5.3)。
        tracing::warn!(
            unreadable,
            "units could not be read; the profile waits for the derivation"
        );
        return Err(Unready::Closed);
    }
    let rules = Rules::bundled();
    // v0.6 の根で `memory.priority` が真なら、予算を超えるときに同じ属性の多値を優先度の高い順に入れる (04 §5.4・
    // §5.8)。v0.5 の根と、切ったときは v0.5 の選び方。
    let long = crate::priority::LongInputs::new(&r);
    let rank = |id: Id, b: &UnitBody| long.rank(id, b, true);
    let ranked = inner.switches.priority && inner.unit_index.is_some();
    Ok(profile::rows_ranked(
        units.iter().map(|(id, b)| (*id, b)),
        Dictionary::bundled(),
        &rules,
        inner.language,
        ranked.then_some(&rank as &dyn Fn(Id, &UnitBody) -> evorag_memory::priority::UnitPriority),
    ))
}

/// 単位を読み、トークンを数えてプロファイルを作る。
async fn build(inner: &Arc<Inner>, budget: usize) -> Result<Made, Unready> {
    let worker = inner.clone();
    let rows = tokio::task::spawn_blocking(move || read_rows(&worker))
        .await
        .map_err(|_| Unready::Failed)??;
    if rows.is_empty() {
        return Ok(Made {
            profile: None,
            exact: true,
        });
    }
    let (llm, server, _) = inner.conn();
    let head = profile::head(inner.language);
    let mut counts: HashMap<&str, usize> = HashMap::new();
    let mut exact = true;
    for text in std::iter::once(head).chain(rows.iter().map(profile::Row::line)) {
        if counts.contains_key(text) {
            continue;
        }
        let n = match inner.tokens.count(&*llm, &server.model_key, text).await {
            Some(n) => n,
            None => {
                exact = false;
                context::estimate(text)
            }
        };
        counts.insert(text, n);
    }
    let budget = if exact { budget } else { budget * 4 / 5 };
    let made = profile::render(&rows, inner.language, budget, |t| {
        counts
            .get(t)
            .copied()
            .unwrap_or_else(|| context::estimate(t))
    });
    if let Some(p) = &made
        && p.omitted > 0
    {
        tracing::info!(
            rows = p.units.len(),
            omitted = p.omitted,
            budget,
            "profile over budget; some units were left out"
        );
    }
    Ok(Made {
        profile: made,
        exact,
    })
}

/// 作り直して覚える。前と版が変わったか (置く・置かないの変化を含む) を返す。後から作り始めたものを先に覚えて
/// いたら、この結果では上書きしない (変わらなかったとみなす)。
async fn rebuild(inner: &Arc<Inner>) -> Result<bool, Unready> {
    let budget = budget(inner);
    let (governance, version) = {
        let st = state(inner);
        (st.governance, st.version)
    };
    let made = build(inner, budget).await?;
    let mut st = state(inner);
    if st.built.as_ref().is_some_and(|b| b.version > version) {
        return Ok(false);
    }
    let version_of = |p: &Option<Profile>| p.as_ref().map(|p| p.version.clone());
    let before = st.built.as_ref().map(|b| version_of(&b.profile));
    let changed = before != Some(version_of(&made.profile));
    st.built = Some(Built {
        budget,
        governance,
        version,
        exact: made.exact,
        profile: made.profile,
    });
    Ok(changed)
}

/// `/tokenize` で数えられるか (前置きを数えてみる。数えた値はキャッシュに残る)。
async fn can_count(inner: &Inner) -> bool {
    let (llm, server, _) = inner.conn();
    inner
        .tokens
        .count(&*llm, &server.model_key, profile::head(inner.language))
        .await
        .is_some()
}

/// 起動の後に作っておく (最初の応答の経路で数えないように)。作れなければ、導き終えた後の手順で作る。
pub(crate) async fn prepare(inner: &Arc<Inner>) {
    if state(inner).built.is_some() {
        return;
    }
    let _ = rebuild(inner).await;
}

/// 今の単位から作ったプロファイル (覚えたものが今のものならそのまま使う)。置けるものが無ければ `None`
/// (作れない・統治の操作より前のものしか無い)。`Some(None)` は、作れたが行が無い。
async fn current(inner: &Arc<Inner>) -> Option<Option<Profile>> {
    let budget = budget(inner);
    let cached = {
        let st = state(inner);
        st.built
            .as_ref()
            .filter(|b| b.budget == budget && b.governance == st.governance)
            .map(|b| (b.exact, b.profile.clone()))
    };
    match cached {
        Some((true, p)) => return Some(p),
        // 見積もりで作ったもの: まだ数えられなければ、そのまま使う (バイト列を保つ)。
        Some((false, p)) if !can_count(inner).await => return Some(p),
        _ => {}
    }
    let _ = rebuild(inner).await;
    let st = state(inner);
    // 作り直せなくても、統治の操作より後に作ったものは置き続ける (台帳が増えて導き終えていない間など)。操作より前の
    // ものは置かない (private にした値や消した値を、古いプロファイルで送らないため)。
    st.built
        .as_ref()
        .filter(|b| b.governance >= st.governance)
        .map(|b| b.profile.clone())
}

/// 試験のため: 次のターンに置くプロファイルの単位の ID (行の順)。[`current`] と同じ選び方で、置けるものが無ければ
/// `None`、作れたが行が無ければ空。
pub(crate) async fn current_units(inner: &Arc<Inner>) -> Option<Vec<Id>> {
    current(inner)
        .await
        .map(|p| p.map(|p| p.units).unwrap_or_default())
}

/// 次のターンに置くものの選び (05 §4.1 の「プロファイルの差し替え」)。要求を組み立てる前に作り、組み立てて古い
/// 発言を省いたと分かったら [`Pick::compacted`] で決め直し、応答の要求を送るときに [`Pick::commit`] で覚える。
pub(crate) struct Pick {
    new: Option<Profile>,
    before: Option<Placement>,
    at: SwapPoint,
}

impl Pick {
    /// セッション `session` の次のターンの選び。`history_tokens` は履歴 (前のターンが始めた位置から) のトークンの
    /// 数の見積もり。
    pub(crate) async fn of(inner: &Arc<Inner>, session: Id, history_tokens: usize) -> Self {
        // メモリを切ったセッション (FR-409) と、作れないときは、鍵が使えないときと同じに置かない (作れるように
        // なった・メモリを入れた次のターンで置き直す)。
        let made = if crate::memory_on(inner, session) {
            current(inner).await
        } else {
            None
        };
        let st = state(inner);
        let (new, key) = match made {
            Some(p) => (p, KeyState::Available),
            None => (None, KeyState::Unavailable),
        };
        Self {
            new,
            before: st.placed.get(&session).cloned(),
            at: SwapPoint {
                governance: st.governance,
                key,
                history_tokens,
                history: History::Kept,
            },
        }
    }

    fn decision(&self) -> Decision<'_> {
        profile::decide(
            self.before.as_ref().map(|b| &b.record),
            self.new.as_ref().map(|p| p.version.as_str()),
            &self.at,
        )
    }

    /// 置くプロファイル。
    pub(crate) fn chosen(&self) -> Option<&Profile> {
        match self.decision().place {
            Place::New => self.new.as_ref(),
            Place::Keep => self.before.as_ref().and_then(|b| b.profile.as_ref()),
            Place::Omit => None,
        }
    }

    /// 古い発言をまとめて省いた (どのみち処理し直す)。置くものが変わったら真 (呼び手は組み立て直す)。
    pub(crate) fn compacted(&mut self) -> bool {
        let before = self.chosen().map(|p| p.version.clone());
        self.at.history = History::Compacted;
        before != self.chosen().map(|p| p.version.clone())
    }

    /// 前に置いたものと版が違う (次のターンの分を先に処理し直す価値がある)。
    pub(crate) fn differs(&self) -> bool {
        let placed = self
            .before
            .as_ref()
            .and_then(|b| b.record.version.as_deref());
        placed != self.decision().version
    }

    /// 応答の要求に置いたものを覚える。前に置いていた版から変わったら、先読みの世代を上げる (05 §4.5)。
    pub(crate) fn commit(&self, inner: &Inner, session: Id) {
        let decision = self.decision();
        let placement = Placement {
            record: decision.record(&self.at),
            profile: self.chosen().cloned(),
        };
        state(inner).placed.insert(session, placement);
        if decision.swapped {
            drop(inner.pre.bump());
        }
    }
}

/// sleep-time の手順 (04 §4 の手順 6): 作り直し、変わっていて差し替えの時機が来ていれば、次のターンの分を先に
/// 処理させる (05 §4.5)。済んだら `true`。作れない (導出が済んでいない・鍵が使えない) ときも済みにする (導き
/// 終えたら [`touch`] される)。
pub(crate) async fn run(inner: &Arc<Inner>) -> bool {
    let version = state(inner).version;
    match rebuild(inner).await {
        Ok(changed) => {
            if changed
                && !crate::is_running(inner)
                && let Some(session) = crate::current_session(inner)
                && crate::memory_on(inner, session)
            {
                let conv = crate::conversation(inner, session, Id::from_bytes([0xff; 16]));
                let pick = Pick::of(inner, session, crate::history_estimate(&conv)).await;
                if pick.differs() {
                    tracing::info!("profile changed; preparing the next turn");
                    crate::precompute::warm_next(inner, session);
                }
            }
        }
        Err(Unready::Closed) => {}
        Err(Unready::Failed) => return false,
    }
    let mut st = state(inner);
    // 作り直している間に増えた版は、次の手順で作り直す。
    if st.clean.is_none_or(|c| c < version) {
        st.clean = Some(version);
    }
    true
}
