//! `evorag setup` でのモデルの記録と切り替え (06 §3.2、FR-513、ADR-0018)。
//!
//! setup は TUI を閉じてから DB に書く (03 §9)。データ根のロックを取ってストアを開き、役割ごとの
//! 記録を読み、確かめた役割だけを書き換える。書き換えは 1 つの役割ごとに 1 つのコミット。
//! 作り直しの手順 (埋め込みの作り直しは M2.5、しきい値の求め直しは M2.3) は、それぞれの版で
//! 同じコミットに job として足す。

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use evorag_memory::{ModelOrigin, Writes};
use evorag_store::{OpenError, OpenOptions, Store, WriteRequest, Writer};
use evorag_types::{Clock, IdGen};

/// 1 つの役割の、記録と繋がっているモデルの違い。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoleDiff {
    /// 記録が無い (記録する)。
    New,
    /// 記録と同じ。
    Same,
    /// 記録と違う。`maybe_same` は、ファイル名だけが違い `meta` が同じ (同じモデルとして扱える候補)。
    Different {
        recorded: Box<ModelOrigin>,
        maybe_same: bool,
    },
}

/// 記録と繋がっているモデルを比べる。リランカーは「同じモデルとして扱う」を出さない
/// (しきい値は同梱の事例から求め直せるので、06 §3.2 の 7)。
pub fn diff(role: &str, recorded: Option<&ModelOrigin>, connected: &ModelOrigin) -> RoleDiff {
    match recorded {
        None => RoleDiff::New,
        Some(r) if r.model_key == connected.model_key => RoleDiff::Same,
        Some(r) => RoleDiff::Different {
            recorded: Box::new(r.clone()),
            maybe_same: role != evorag_memory::ROLE_RERANK && crate::same_meta(r, connected),
        },
    }
}

/// setup が開いたデータ根 (ロックを持つ)。
pub struct DataRootModels {
    store: Arc<Store>,
    handle: evorag_store::WriterHandle,
    thread: Option<std::thread::JoinHandle<()>>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGen>,
}

impl DataRootModels {
    /// データ根を `root_format` の形式で開く (製品は [`crate::RootFormat::V05`])。TUI が動いていれば、ロックが取れずに
    /// `OpenError::Lock` になる。v0.5 の形式で v0.4 の根を開こうとすると `OpenError::NeedsImport` (何も書かない)。
    pub fn open(
        data_root: &Path,
        root_format: crate::RootFormat,
        evorag_version: &str,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGen>,
    ) -> Result<Self, OpenError> {
        let (store, _) = root_format.open(
            OpenOptions {
                data_root: data_root.to_path_buf(),
                evorag_version: evorag_version.to_owned(),
                kinds: Vec::new(),
                clock: clock.clone(),
                ids: ids.clone(),
                config_file: None,
            },
            None,
        )?;
        let store = Arc::new(store);
        let (writer, handle) =
            Writer::new(store.clone()).map_err(|e| OpenError::Unreadable(e.to_string()))?;
        let thread = std::thread::Builder::new()
            .name("evorag-setup-writer".into())
            .spawn(move || writer.run())
            .map_err(|e| OpenError::Unreadable(e.to_string()))?;
        Ok(Self {
            store,
            handle,
            thread: Some(thread),
            clock,
            ids,
        })
    }

    /// 役割ごとの記録したモデル。
    pub fn recorded(&self) -> BTreeMap<String, ModelOrigin> {
        self.store
            .read()
            .ok()
            .and_then(|r| evorag_memory::load_bindings(&r).ok())
            .map(|b| {
                b.by_role
                    .into_iter()
                    .map(|(k, v)| (k, v.body.current))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 役割のモデルを記録する (前のモデルは履歴に残る)。
    pub fn bind(&self, role: &str, origin: ModelOrigin) -> Result<(), String> {
        let bindings = self
            .store
            .read()
            .map_err(|e| e.to_string())
            .and_then(|r| evorag_memory::load_bindings(&r).map_err(|e| e.to_string()))?;
        let w = Writes {
            clock: &*self.clock,
            ids: &*self.ids,
        };
        let ops = w
            .bind_model(&bindings, role, origin)
            .map_err(|e| e.to_string())?;
        self.handle
            .submit_wait(WriteRequest::conversation(ops))
            .map(drop)
            .map_err(|e| e.to_string())
    }
}

impl DataRootModels {
    /// その役割・model_key・`build_info` の点検の結果が、もう保存してあるか (06 §3.3)。
    /// 役割・model_key・`build_info` の点検の結果。
    pub fn probe(
        &self,
        role: &str,
        model_key: &str,
        build_info: &str,
    ) -> Option<evorag_memory::ModelProbeBody> {
        self.store
            .read()
            .ok()
            .and_then(|r| evorag_memory::load_probe(&r, role, model_key, build_info).ok())
            .flatten()
            .map(|(_, p)| p)
    }

    pub fn probed(&self, role: &str, model_key: &str, build_info: &str) -> bool {
        self.store
            .read()
            .ok()
            .and_then(|r| evorag_memory::load_probe(&r, role, model_key, build_info).ok())
            .flatten()
            .is_some()
    }

    /// データ根に記録したプロンプトの言語 (無ければ `None`、07 §6.1)。
    pub fn prompt_language(&self) -> Option<String> {
        self.store
            .meta(evorag_store::meta::PROMPT_LANGUAGE)
            .ok()
            .flatten()
    }

    /// リランカーのいちばん新しい版のしきい値の記録 (05 §3.7)。
    pub fn threshold(&self, reranker_key: &str) -> Option<evorag_memory::ThresholdBody> {
        let r = self.store.read().ok()?;
        evorag_memory::load_threshold(&r, reranker_key, evorag_memory::TARGET_CONVERSATION)
            .ok()?
            .map(|(_, b)| b)
    }

    /// しきい値の記録を足す (前の版は残す)。
    pub fn save_threshold(&self, body: &evorag_memory::ThresholdBody) -> Result<(), String> {
        let w = Writes {
            clock: &*self.clock,
            ids: &*self.ids,
        };
        let ops = w.save_threshold(body).map_err(|e| e.to_string())?;
        self.handle
            .submit_wait(WriteRequest::conversation(ops))
            .map(drop)
            .map_err(|e| e.to_string())
    }

    /// 点検の結果を保存する。同じ役割・model_key・`build_info` の前の結果は置き換える (setup は点検し直すたびに
    /// 保存するので、結果を積み増さない、06 §3.3)。
    pub fn save_probe(&self, body: &evorag_memory::ModelProbeBody) -> Result<(), String> {
        let w = Writes {
            clock: &*self.clock,
            ids: &*self.ids,
        };
        let old = self
            .store
            .read()
            .ok()
            .and_then(|r| {
                evorag_memory::load_probe(&r, &body.role, &body.model_key, &body.build_info).ok()
            })
            .flatten()
            .map(|(e, _)| e);
        let ops = w
            .save_probe(old.as_ref(), body)
            .map_err(|e| e.to_string())?;
        self.handle
            .submit_wait(WriteRequest::conversation(ops))
            .map(drop)
            .map_err(|e| e.to_string())
    }
}

impl Drop for DataRootModels {
    fn drop(&mut self) {
        self.handle.shutdown();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
