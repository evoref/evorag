//! `evorag rebuild --ledgers` (03 §10、04 §5.2.1 の「台帳を作り直すとき」「呼び直しの job」、OQ-55 の 8、v0.5 の根)。
//!
//! 台帳を消さずに、頼んだ時点のすべての区切り (閉じていない末尾と、まだ書いていない区切りを含む) を今の選択で呼び直す
//! job (`redo_ledgers`) を `Immediate` で書いて終わる。llama-server には繋がない。呼び直しは、次に TUI を開いたときの
//! 裏の処理と `evorag sleep` が、新しい区切りの後に進める (それまでは前の台帳を使う)。もう一度頼んだら、job の `ids` を
//! その時点の区切りで置き換える (1 つの根に 1 つだけ)。
//!
//! 開いて区切りの数と時間の目安を求める ([`LedgerRedo::open`]) のと、退避して job を書く ([`LedgerRedo::write`]) の間で、
//! CLI が確認を求める (その間もデータ根のロックを持つ)。`rebuild` なので、書く前に退避する (03 §7.1、AC-FR-212-1。呼び
//! 直した台帳が前の選択の台帳を置き換えて消すことがあるため)。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use evorag_memory::{KIND_MODEL_PROBE, KIND_PROPOSAL, LedgerRead, ModelProbeBody, Writes};
use evorag_store::{OpenOptions, Read, ReadTxn, Store, WriteRequest, Writer};
use evorag_types::{Clock, Id, IdGen};

use super::RebuildError;

/// 時間の目安に使う、区切り 1 つの生成トークン数 (記録した台帳にトークン数が 1 つも無いとき。04 §5.2.1 の出力の上限
/// 2,048 と、8 往復の区切りの実測の最大の約 1,100 から、ふつうの区切りの大きさとして置いた目安)。
const TYPICAL_OUTPUT_TOKENS: u64 = 600;
/// 時間の目安に使う、区切り 1 つの入力のトークン数 (同じく、記録した台帳に数が無いとき。B2 の要求の上限 3,584 の内)。
const TYPICAL_INPUT_TOKENS: u64 = 2_000;

/// `evorag rebuild --ledgers` の設定。
pub struct LedgersOptions {
    pub data_root: PathBuf,
    /// 開くデータ根の形式 (製品は [`crate::RootFormat::V05`]。v0.4 の根は [`evorag_store::OpenError::NeedsImport`] で
    /// 断る)。
    pub root_format: crate::RootFormat,
    pub evorag_version: String,
    /// 退避に含める `config.toml`。
    pub config_file: Option<PathBuf>,
    /// 設定 `llm.memory` で memory の役割のサーバを置いたか (時間の目安に使う点検の結果の役割、06 §2.1)。
    pub memory_configured: bool,
    pub clock: Arc<dyn Clock>,
    pub ids: Arc<dyn IdGen>,
}

/// 開いたデータ根と、頼む呼び直し (確認の前)。
pub struct LedgerRedo {
    store: Store,
    config_file: Option<PathBuf>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGen>,
    segments: Vec<Id>,
    estimate: Option<Duration>,
}

/// job を書いた結果。
#[derive(Debug)]
pub struct LedgersReport {
    /// 書く前に作った退避。
    pub backup: PathBuf,
    /// job に入れた区切りの数 (0 なら job を書いていない)。
    pub segments: usize,
}

impl LedgerRedo {
    /// データ根を書き込みで開き (ロック・ジャーナルの取り込みは `rebuild` と同じ)、今ある区切りと時間の目安を求める。
    /// 何も書かない (開くときの取り込みを除く)。
    ///
    /// # Errors
    /// データ根を開けない・読むだけで開いた・区切りを読めないとき。v0.5 の根でない形式を渡したとき。
    pub fn open(o: LedgersOptions) -> Result<Self, RebuildError> {
        if o.root_format != crate::RootFormat::V05 {
            return Err(RebuildError::LedgersNeedV05);
        }
        let (store, _) = o.root_format.open(
            OpenOptions {
                data_root: o.data_root.clone(),
                evorag_version: o.evorag_version.clone(),
                kinds: Vec::new(),
                clock: o.clock.clone(),
                ids: o.ids.clone(),
                config_file: o.config_file.clone(),
            },
            None,
        )?;
        if let Some(r) = store.read_only() {
            return Err(RebuildError::ReadOnly(format!("{r:?}")));
        }
        let segments = crate::ledgers::segment_ids(&store, o.clock.now().as_millis())
            .ok_or_else(|| RebuildError::Read("the segments could not be read".into()))?;
        let estimate = {
            let r = store
                .read()
                .map_err(|e| RebuildError::Read(e.to_string()))?;
            estimate(&r, o.memory_configured, segments.len())
        };
        Ok(Self {
            store,
            config_file: o.config_file,
            clock: o.clock,
            ids: o.ids,
            segments,
            estimate,
        })
    }

    /// 呼び直す区切りの数。
    #[must_use]
    pub fn segments(&self) -> usize {
        self.segments.len()
    }

    /// 点検で測った生成の速さからの時間の目安 (点検の結果に生成の速さが無ければ `None`)。
    #[must_use]
    pub fn estimate(&self) -> Option<Duration> {
        self.estimate
    }

    /// 退避してから、呼び直しの job を `Immediate` で書く (前の呼び直しの job は置き換える。区切りが無ければ、前の job を
    /// 消すだけ)。
    ///
    /// # Errors
    /// 退避・読み取り・書き込みに失敗したとき (job は書いていない)。
    pub fn write(self) -> Result<LedgersReport, RebuildError> {
        let extra: Vec<&std::path::Path> = self.config_file.as_deref().into_iter().collect();
        let backup = self
            .store
            .pre_op_backup("rebuild", &extra)
            .map_err(|e| RebuildError::Backup(e.to_string()))?;
        let store = Arc::new(self.store);
        let existing = {
            let r = store
                .read()
                .map_err(|e| RebuildError::Read(e.to_string()))?;
            evorag_memory::redo_jobs(&r).map_err(|e| RebuildError::Read(e.to_string()))?
        };
        let n = self.segments.len();
        let writes = Writes {
            clock: &*self.clock,
            ids: &*self.ids,
        };
        let ops = writes
            .redo_ledgers_job(&existing, self.segments)
            .map_err(|e| RebuildError::Write(e.to_string()))?;
        if !ops.is_empty() {
            let (writer, handle) =
                Writer::new(store.clone()).map_err(|e| RebuildError::Write(e.to_string()))?;
            let thread = std::thread::Builder::new()
                .name("evorag-writer".into())
                .spawn(move || writer.run())
                .map_err(|e| RebuildError::Write(e.to_string()))?;
            let written = handle.submit_wait(WriteRequest::background_durable(ops));
            handle.shutdown();
            let _ = thread.join();
            written.map_err(|e| RebuildError::Write(e.to_string()))?;
        }
        tracing::info!(segments = n, "the ledger redo job was written");
        Ok(LedgersReport {
            backup,
            segments: n,
        })
    }
}

/// 区切り `segments` 個を呼び直す時間の目安 (03 §10、06 §2.1)。区切りの呼び出しの役割に記録したモデルの、点検で測った
/// 生成の速さ (と、あればプロンプトの処理の速さ) と、記録した台帳の区切り 1 つのトークン数の平均 (台帳に数が無ければ
/// 目安の定数) から求める。`llm.memory` の点検の結果が無ければ、chat のものを使う (縮退で chat のモデルで呼ぶ)。生成の
/// 速さが無ければ `None`。
fn estimate(r: &ReadTxn<'_>, memory_configured: bool, segments: usize) -> Option<Duration> {
    let roles: &[bool] = if memory_configured {
        &[true, false]
    } else {
        &[false]
    };
    let probe = roles.iter().find_map(|mc| {
        let (role, key) = crate::ledgers::call_target_of(r, *mc);
        if key.is_empty() {
            return None;
        }
        latest_probe(r, role, &key)
    })?;
    let positive = |v: Option<f64>| v.filter(|v| v.is_finite() && *v > 0.0);
    let generation = positive(probe.gen_tps)?;
    let prompt = positive(probe.prompt_tps);
    let (input, output) = typical_tokens(r);
    let per_segment = to_f64(output) / generation + prompt.map_or(0.0, |p| to_f64(input) / p);
    let secs = per_segment * to_f64(u64::try_from(segments).unwrap_or(u64::MAX));
    // 目安なので、表せない大きさは 1 年で頭打ちにする。
    Some(Duration::from_secs_f64(secs.clamp(0.0, 365.0 * 86_400.0)))
}

#[allow(clippy::cast_precision_loss)]
fn to_f64(n: u64) -> f64 {
    n as f64
}

/// 役割 `role` のモデル `model_key` の、生成の速さを持つ最新の点検の結果 (呼ぶ先の `build_info` は分からないので問わない)。
fn latest_probe(r: &ReadTxn<'_>, role: &str, model_key: &str) -> Option<ModelProbeBody> {
    let mut best: Option<(evorag_types::Timestamp, ModelProbeBody)> = None;
    r.for_each(KIND_MODEL_PROBE, |x| {
        if let Read::Ok(e) = x
            && let Ok(b) = e.body_as::<ModelProbeBody>()
            && b.role == role
            && b.model_key == model_key
            && b.gen_tps.is_some()
            && best.as_ref().is_none_or(|(t, _)| *t <= e.updated_at)
        {
            best = Some((e.updated_at, b));
        }
        true
    })
    .ok()?;
    best.map(|(_, b)| b)
}

/// 記録した区切りの呼び出しの台帳の、区切り 1 つの入力と出力のトークン数の平均 (生成のあった台帳だけ。無ければ目安の
/// 定数)。
fn typical_tokens(r: &ReadTxn<'_>) -> (u64, u64) {
    let (mut n, mut input, mut output) = (0u64, 0u64, 0u64);
    let _ = r.for_each(KIND_PROPOSAL, |x| {
        if let Read::Ok(e) = x
            && let Some(LedgerRead::Segment(b)) = evorag_memory::read_ledger(&e)
            && b.tokens.output > 0
        {
            n += 1;
            input = input.saturating_add(u64::from(b.tokens.input));
            output = output.saturating_add(u64::from(b.tokens.output));
        }
        true
    });
    match (input.checked_div(n), output.checked_div(n)) {
        (Some(i), Some(o)) => (i, o),
        _ => (TYPICAL_INPUT_TOKENS, TYPICAL_OUTPUT_TOKENS),
    }
}
