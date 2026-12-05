//! 話題の見出しを検索の鍵として語彙の索引に入れる (04 §5.7 の「使い方」、v0.6 の根)。
//!
//! 群ごとに、使う見出しの台帳 ([`crate::organize::chosen_title`]) の見出しに、区切りの鍵の検査 (関門 6・6a) と
//! 導出の時点のふるい (忘れる・private の値の鍵か照合の鍵が見出しの語句か部分文字列に当たるもの、`lines` の単位が
//! 今 private のものを除く) を当て、残った見出しを群の ID の項目として語彙の索引に入れる (群 1 つに 1 件。
//! セッションに結び付けない値 [`crate::recall::TITLE_KEY_SESSION`] で入れる)。想起で当たったら、`picks` の単位 (空なら
//! 核の単位) の根拠のターンの往復を引く (`recall.rs` の `title_turns`)。
//!
//! - **突き合わせ** ([`sync`]): 起動の後と、群・見出し・単位・指示が変わったかもしれないとき ([`touch`]。群の手順の
//!   確かめ直しと同じ時機) に、求めた見出しと、このプロセスで入れた見出しを比べ、違う群の項目だけを入れ替える。
//!   起動の後の最初の回は、索引の見出しの鍵の項目をすべて入れ替える (群は少ないので、指紋のファイルを持たない)。
//! - **フェイルクローズ**: `memory.organize`・`memory.topic_titles` が偽、`memory.forget_key` が使えない、指示を
//!   読めないときは、見出しの鍵の項目をすべて外す。
//! - **すぐに除くもの**: 見出しの台帳を忘れるで消したときと、群を消したとき (セッションの削除・private・忘れる) は、
//!   同じ依頼で群を消すので、消した群の ID として、知らせる前に索引から除く ([`crate::remove_from_indexes`])。
//! - 鍵の埋め込み (ベクトルの索引) は作らない (語彙の索引だけ。04 §5.7 の作りの細目 (M6.5))。

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use evorag_types::Id;

use crate::Inner;

/// 手順の状態 (このプロセスの間だけ)。
#[derive(Default)]
pub(crate) struct State {
    /// 群・見出し・単位・指示が変わったかもしれないたびに増える。
    version: u64,
    clean: Option<u64>,
    /// このプロセスで索引に入れた見出し (群の ID → 見出し)。起動の後に合わせるまでと、失敗した後は `None`。
    indexed: Option<BTreeMap<Id, String>>,
}

fn state(inner: &Inner) -> std::sync::MutexGuard<'_, State> {
    inner.title_keys.lock().unwrap_or_else(|e| e.into_inner())
}

/// 群・見出し・単位・指示が変わったかもしれない。
pub(crate) fn touch(inner: &Inner) {
    state(inner).version += 1;
}

/// 要るか (v0.6 の根で語彙の索引があり、起動の突き合わせが済み、確かめていない変更があるとき)。
pub(crate) fn needed(inner: &Inner) -> bool {
    if inner.index.is_none()
        || !inner.store.is_v06_root()
        || !inner.startup_done.load(std::sync::atomic::Ordering::SeqCst)
    {
        return false;
    }
    let st = state(inner);
    st.clean != Some(st.version)
}

/// 試験のため: 索引に入れた見出し (群の ID → 見出し)。
pub(crate) fn indexed(inner: &Inner) -> BTreeMap<Id, String> {
    state(inner).indexed.clone().unwrap_or_default()
}

/// 求める見出しを読む。読めなければ `None` (この回は何もしない)。外すべきときは空。
fn desired(inner: &Inner) -> Option<BTreeMap<Id, String>> {
    if !crate::organize::titles_enabled(inner) {
        return Some(BTreeMap::new());
    }
    let r = inner.store.read().ok()?;
    let rules = evorag_memory::b3::Rules::bundled();
    Some(
        crate::organize::screened_titles(inner, &r)
            .into_iter()
            .filter(|(_, t)| evorag_memory::b3::check_title(&rules, t).is_ok())
            .collect(),
    )
}

/// 索引を合わせる。項目を入れ替えたかを返す。
pub(crate) async fn sync(inner: &Arc<Inner>) -> bool {
    let Some(ix) = inner.index.clone() else {
        return false;
    };
    // 読む前に `index_lock` を取る (読んでから当てるまでに、ほかの手順が索引を変えないため)。
    let _lock = inner.index_lock.clone().lock_owned().await;
    let version = state(inner).version;
    let worker = inner.clone();
    let Ok(Some(want)) = tokio::task::spawn_blocking(move || desired(&worker)).await else {
        return false;
    };
    let have = state(inner).indexed.clone();
    let gone: HashSet<Id> = match &have {
        Some(have) => have
            .iter()
            .filter(|(id, t)| want.get(id) != Some(t))
            .map(|(id, _)| *id)
            .collect(),
        None => ix.snapshot().ids_where(crate::recall::is_title_key),
    };
    let docs: Vec<_> = want
        .iter()
        .filter(|(id, t)| {
            have.as_ref()
                .is_none_or(|h| h.get(id) != Some(*t) || gone.contains(id))
        })
        .map(|(id, t)| crate::recall::title_doc(*id, t))
        .collect();
    if gone.is_empty() && docs.is_empty() {
        let mut st = state(inner);
        st.indexed = Some(want);
        st.clean = Some(version);
        return false;
    }
    state(inner).indexed = None;
    if !gone.is_empty() {
        let lex = ix.clone();
        let g = gone.clone();
        let removed = matches!(
            tokio::task::spawn_blocking(move || lex.remove(&g)).await,
            Ok(Ok(()))
        );
        if !removed {
            tracing::warn!("topic title keys could not be removed from the lexical index");
            super::keys::queue_cleanup(inner, &gone).await;
            return false;
        }
    }
    let n = docs.len();
    if !docs.is_empty() {
        let added = matches!(
            tokio::task::spawn_blocking(move || ix.add(docs)).await,
            Ok(Ok(()))
        );
        if !added {
            tracing::warn!("topic title keys could not be written to the lexical index");
            return false;
        }
    }
    tracing::info!(added = n, removed = gone.len(), "topic title keys synced");
    let mut st = state(inner);
    st.indexed = Some(want);
    st.clean = Some(version);
    true
}
