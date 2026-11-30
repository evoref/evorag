//! 試験のための観測の点 (09 §3.5.2 の事例の走らせる側の `events` と、09 §4 の障害の注入の止める点)。
//!
//! 操作の途中の決まった所で [`Points::mark`] を呼ぶ。既定では切ってあり、切っている間は原子的な値を 1 回読むだけ
//! (記録も呼び出しもしない)。試験が [`crate::Core::record_points`] で入れると、点の名前を起きた順に記録し、渡した
//! 関数をその場で (点を通る task のスレッドで) 呼ぶ。関数は、強制終了の注入のために止まってよい (戻らなくてよい)。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// 点を通るたびに呼ぶ関数 (引数は点の名前)。
pub type PointHook = Arc<dyn Fn(&'static str) + Send + Sync>;

/// 起動の途中 (忘れるの当て直し) から記録する点の関数 (データ根ごと。起動が 1 回だけ取り出す)。
static AT_START: Mutex<Vec<(PathBuf, PointHook)>> = Mutex::new(Vec::new());

/// 次にデータ根 `root` を開く起動で、起動の途中から点を記録させる。
pub(crate) fn at_start(root: &Path, hook: PointHook) {
    AT_START
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((root.to_path_buf(), hook));
}

/// データ根 `root` の起動の途中から記録する関数を取り出す (無ければ `None`)。
pub(crate) fn take_at_start(root: &Path) -> Option<PointHook> {
    let mut all = AT_START.lock().unwrap_or_else(|e| e.into_inner());
    let i = all.iter().position(|(r, _)| r == root)?;
    Some(all.swap_remove(i).1)
}

/// 観測の点の記録。
#[derive(Default)]
pub(crate) struct Points {
    on: AtomicBool,
    log: Mutex<Vec<&'static str>>,
    hook: Mutex<Option<PointHook>>,
}

impl Points {
    /// 点 `name` を通った。
    pub(crate) fn mark(&self, name: &'static str) {
        if !self.on.load(Ordering::Relaxed) {
            return;
        }
        self.log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(name);
        let hook = self.hook.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(h) = hook {
            h(name);
        }
    }

    /// 記録を始める (`hook` があれば、点を通るたびに呼ぶ)。
    pub(crate) fn start(&self, hook: Option<PointHook>) {
        *self.hook.lock().unwrap_or_else(|e| e.into_inner()) = hook;
        self.on.store(true, Ordering::SeqCst);
    }

    /// これまでに通った点 (起きた順) を取り出して、記録を空にする。
    pub(crate) fn take(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.log.lock().unwrap_or_else(|e| e.into_inner()))
    }
}
