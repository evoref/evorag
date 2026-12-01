//! 忘れるの命令に共通の処理 (04 §7.1〜§7.3・§7.8、07 §3)。単位の忘れるの見本と実行は `unit_ops.rs` と
//! `ledgers/forget.rs` が持つ。
//!
//! - 忘れるの途中の印 ([`Forgetting`]): 印が立っている間は、発話・作り直し・先に済ませる処理を始めない。
//! - 読み直し ([`reread`]): 開いているセッションの伏せたターンを、印の範囲と帯を添えて読み直す。
//! - スロットのキャッシュの消去 ([`erase_slots`]): 応答のモデルのすべてのスロットに消去を求める (04 §7.2)。
//! - `broken/` ([`discard_broken`]): 忘れるの後に、残っている壊れた DB のファイルの数を知らせ、利用者が選んだら
//!   消す (中身を読まないので伏せ字にはできない、04 §7.2)。

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use evorag_llm::{LlmClient, LlmError};
use evorag_memory::{KIND_TURN, TurnBody};
use evorag_store::Read;
use evorag_types::Id;
use evorag_types::api::{Event, TurnView};

use crate::{Inner, emit, masking, views};

/// スロットの数え上げと、キャッシュの消去を 1 つ待つ長さ (応えない llama-server で終了を止めないため)。
const ERASE_WAIT: Duration = Duration::from_secs(5);
/// スロットのキャッシュの消去の全体を待つ長さ。
const ERASE_TOTAL: Duration = Duration::from_secs(10);
/// `/slots` で数えられないときに、`total_slots` から求めるスロットの数の上限。
const ERASE_MAX_SLOTS: u32 = 64;

/// 落とされない task で行う (終了の処理は `background` で待つ)。
fn spawn(inner: &Arc<Inner>, job: impl Future<Output = ()> + Send + 'static) {
    let task = tokio::spawn(job);
    let mut bg = inner.background.lock().unwrap_or_else(|e| e.into_inner());
    bg.retain(|t| !t.is_finished());
    bg.push(task);
}

/// 忘れるの途中の印 (`State::forgetting`)。落とすと (結果のどれでも、task が panic しても) 印を下ろす。
pub(crate) struct Forgetting(Arc<Inner>);

impl Forgetting {
    pub(crate) fn start(inner: &Arc<Inner>) -> Self {
        inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .forgetting = true;
        Self(inner.clone())
    }
}

impl Drop for Forgetting {
    fn drop(&mut self) {
        self.0
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .forgetting = false;
        // 印が下りるのを待つ台帳の保存を起こす (04 §7.2 の「止めた区切りの呼び出しの台帳」)。
        self.0.forget_done.notify_waiters();
    }
}

/// 忘れるの途中の印が下りるまで待つ (ロックを持たずに呼ぶ)。
pub(crate) async fn until_not_forgetting(inner: &Inner) {
    loop {
        let done = inner.forget_done.notified();
        tokio::pin!(done);
        // 印を見る前に待つ準備をする (見てから待つまでの間に下りた知らせを取りこぼさない)。
        done.as_mut().enable();
        if !crate::forgetting(inner) {
            return;
        }
        done.await;
    }
}

/// セッション `session` のターンのうち、`turns` にあるものと、候補の帯にその往復を含む応答を、印の範囲と帯を
/// 添えて読み直す (04 §7.3、05 §5.2。帯の冒頭に伏せる前の値を残さないため)。
pub(crate) fn reread(inner: &Inner, session: Id, turns: &[Id]) -> Vec<TurnView> {
    let Ok(r) = inner.store.read() else {
        return Vec::new();
    };
    let all = evorag_memory::session_turns(&r, session).unwrap_or_default();
    // 伏せたターンと、その往復の代表 (利用者の発話)。帯は往復の代表のターンを指す。
    let mut touched: HashSet<Id> = turns.iter().copied().collect();
    for id in turns {
        if let Ok(Some(Read::Ok(e))) = r.get(KIND_TURN, *id)
            && let Ok(b) = e.body_as::<TurnBody>()
            && let Some(u) = b.reply_to
        {
            touched.insert(u);
        }
    }
    let hide = masking::Hide::load(&r, inner.language);
    let hidden = crate::irrelevant_in_session(inner, &all);
    all.iter()
        .filter(|t| {
            touched.contains(&t.envelope.id)
                || t.body
                    .obs
                    .as_ref()
                    .is_some_and(|o| o.band.iter().any(|b| touched.contains(b)))
        })
        .map(|t| {
            let mut v = views::display(hide.as_ref(), t);
            crate::decorate(inner, &mut v, &t.body, &hidden);
            v
        })
        .collect()
}

/// ログに出すエラーの分類 (llama-server の応答の本文は出さない)。
fn error_kind(e: &LlmError) -> String {
    match e {
        LlmError::Http { status, .. } => format!("http {status}"),
        LlmError::Connect(_) => "connect".into(),
        LlmError::Cut(_) => "cut".into(),
        LlmError::Server(_) => "server".into(),
        LlmError::Protocol(_) => "protocol".into(),
        _ => "other".into(),
    }
}

/// 応答 (`chat`) と、設定したときの `memory` (v0.5) の役割のモデルの、すべてのスロットにキャッシュの消去を求める
/// (04 §7.2、06 §4。忘れると削除の後)。構成を見分けない。断られたら (既定の構成の 501 など) 無視する。スロットは
/// `/slots` で数え、数えられなければ `total_slots` から求める。応えない llama-server で終了を止めないよう、全体の
/// 長さを限る。
pub(crate) async fn erase_slots(inner: &Inner) {
    let (client, server, _) = inner.conn();
    let mut targets: Vec<(Arc<dyn LlmClient>, u32, &'static str)> =
        vec![(client, server.total_slots, "slot_erase:chat")];
    targets.extend(
        inner
            .aux
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|a| a.role == evorag_memory::ROLE_MEMORY)
            .filter_map(|a| Some((a.client.clone()?, a.slots, "slot_erase:memory"))),
    );
    let all = async {
        let (mut total, mut erased) = (0usize, 0usize);
        for (client, total_slots, point) in &targets {
            inner.points.mark(point);
            let ids: Vec<u32> = match tokio::time::timeout(ERASE_WAIT, client.slots()).await {
                Ok(Ok(slots)) if !slots.is_empty() => slots.iter().map(|s| s.id).collect(),
                _ => (0..(*total_slots).clamp(1, ERASE_MAX_SLOTS)).collect(),
            };
            for id in &ids {
                match tokio::time::timeout(ERASE_WAIT, client.erase_slot(*id)).await {
                    Ok(Ok(())) => erased += 1,
                    Ok(Err(e)) => {
                        tracing::debug!(slot = id, error = %error_kind(&e), "the slot cache was not erased");
                    }
                    Err(_) => tracing::debug!(slot = id, "the slot cache erase timed out"),
                }
            }
            total += ids.len();
        }
        (total, erased)
    };
    match tokio::time::timeout(ERASE_TOTAL, all).await {
        Ok((slots, erased)) => {
            tracing::info!(slots, erased, "asked llama-server to erase the slot caches")
        }
        Err(_) => tracing::warn!("erasing the slot caches did not finish in time"),
    }
}

/// `broken/` に残っている、壊れた DB の置き場所 (03 §8 の `broken/<日時>/`)。
pub(crate) fn broken_entries(inner: &Inner) -> Vec<PathBuf> {
    let dir = inner
        .store
        .data_root()
        .join(evorag_store::restore::BROKEN_DIR);
    std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(Result::ok).map(|e| e.path()).collect())
        .unwrap_or_default()
}

/// `DiscardBroken`: `broken/` の置き場所を消す (利用者が選んだとき、04 §7.2)。ファイルの操作は裏のスレッドで行う。
pub(crate) fn discard_broken(inner: &Arc<Inner>) {
    let worker = inner.clone();
    spawn(inner, async move {
        let w = worker.clone();
        let (removed, failed) = tokio::task::spawn_blocking(move || {
            let mut removed = 0;
            let mut failed = 0;
            for p in broken_entries(&w) {
                let r = if p.is_dir() {
                    std::fs::remove_dir_all(&p)
                } else {
                    std::fs::remove_file(&p)
                };
                match r {
                    Ok(()) => removed += 1,
                    Err(e) => {
                        tracing::warn!(error = %e, "a broken database folder could not be removed");
                        failed += 1;
                    }
                }
            }
            (removed, failed)
        })
        .await
        .unwrap_or((0, 0));
        emit(&worker, Event::BrokenDiscarded { removed, failed });
    });
}
