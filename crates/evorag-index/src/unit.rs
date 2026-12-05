//! 単位の索引 (05 §2.5、v0.6)。単位 1 つに 1 項目の、語彙の索引とベクトルの世代。
//!
//! ```text
//! index/memory/unit/
//!   CURRENT          ← 使っている世代のフォルダの名前 (`gen-<16 桁の 16 進>`)
//!   gen-<id>/
//!     header.json    ← 形式名・版・作り方の版・規則の版・件数・導出の指紋・埋め込み・作成時刻・各ファイルのハッシュ
//!     ids.bin        ← 行番号 → 単位の ID (`chunk-lex/` のセグメントと同じ形。セッションの欄は 0)
//!     lex.bin        ← 単位の表と posting (`chunk-lex/` のセグメントと同じ形)
//!     vec-ids.bin    ← ベクトルの行 → 単位の ID (`vec-<key>/` のセグメントと同じ形。埋め込みの済んだ単位だけ)
//!     vec.i8         ← int8 のベクトルと行ごとの尺度 (同上。行が無い世代には置かない)
//! ```
//!
//! - 世代は一度書いたら変えない。作り直すときは、新しい世代を書き切ってから、`CURRENT` を一時名に書いて rename で
//!   入れ替え、`CURRENT` が指さない世代を消す (読み手は世代をメモリに読んで持つので、フォルダを参照しない)。
//! - 開くときに、ハッシュ・形式・版のどれかが合わなければ、世代が無いものとして開く (作り直す。NFR-306)。
//! - 使えるか (導出の指紋が今と合うか) は呼び手が確かめる ([`Generation::derive`])。

use std::collections::HashSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use evorag_store::fsutil;
use evorag_types::Id;
use xxhash_rust::xxh3::xxh3_64;

use crate::lex::{DocInput, Segment, Snapshot};
use crate::vec::{Unit, VecInput, VecSegment, VecSnapshot};

/// 世代の形式名と版。
const GEN_FORMAT: &str = "evorag-unit-index";
const FORMAT_VERSION: u32 = 1;
const CURRENT: &str = "CURRENT";
const GEN_PREFIX: &str = "gen-";
/// ベクトルの行のファイル。
const VEC_IDS: &str = "vec-ids.bin";
const VEC_DATA: &str = "vec.i8";

/// 世代に入れる 1 項目。
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// 単位の ID。
    pub unit: Id,
    /// 項目の本文の語彙の単位の列 (重複を含む)。
    pub terms: Vec<String>,
    /// 項目の本文の埋め込み (埋め込みの済んでいない単位は `None`。語彙の側にだけ入る)。
    pub vector: Option<Vec<f32>>,
}

/// 作り方の版 (開くときに合わない世代を使わない)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Versions {
    /// 作り方の版 (`unit_index`)。
    pub unit_index: u32,
    /// 正規化の規則の版 (05 §2.1)。
    pub rules: u32,
}

/// 単位の索引の 1 つの世代 (メモリに読んだもの)。
#[derive(Debug)]
pub struct Generation {
    name: String,
    derive: String,
    snapshot: Arc<Snapshot>,
    /// 埋め込みの model_key とベクトルの行 (行が無い世代は `None`)。
    vectors: Option<(String, Arc<VecSnapshot>)>,
}

impl Generation {
    /// 作ったときの導出の指紋 (`memory.derive_fingerprint` の `fingerprint`)。
    pub fn derive(&self) -> &str {
        &self.derive
    }

    /// 語彙の索引 (BM25 の `avgdl` はこの世代の項目だけで求める)。
    pub fn snapshot(&self) -> &Arc<Snapshot> {
        &self.snapshot
    }

    /// 世代のフォルダの名前。
    pub fn name(&self) -> &str {
        &self.name
    }

    /// 入っている単位の ID。
    pub fn units(&self) -> HashSet<Id> {
        self.snapshot.ids()
    }

    /// ベクトルの埋め込みの model_key (行が無い世代は `None`)。
    pub fn embed_key(&self) -> Option<&str> {
        self.vectors.as_ref().map(|(k, _)| k.as_str())
    }

    /// ベクトルの行 (行が無い世代は `None`)。
    pub fn vectors(&self) -> Option<&Arc<VecSnapshot>> {
        self.vectors.as_ref().map(|(_, v)| v)
    }

    /// ベクトルの行を持つ単位の ID。
    pub fn vector_units(&self) -> HashSet<Id> {
        self.vectors().map(|v| v.ids()).unwrap_or_default()
    }
}

/// 読むだけで調べた世代 (doctor)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inspected {
    /// 世代のフォルダの名前。
    pub name: String,
    /// 単位の数。
    pub units: u64,
    /// ベクトルの行の数。
    pub vectors: u64,
    /// ベクトルの埋め込みの model_key (行が無い世代は `None`)。
    pub embed_key: Option<String>,
    /// 作ったときの導出の指紋。
    pub derive: String,
}

/// 開いたときの状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opened {
    /// 世代を開いた。
    Ok,
    /// 世代がまだ無い。
    Empty,
    /// 読めない・合わない世代があった (無いものとして開いた。作り直す)。
    NeedsRebuild(String),
}

/// 単位の索引。読むのは [`UnitIndex::current`]、変えるのは 1 つずつ (内部で順に並べる)。
pub struct UnitIndex {
    dir: PathBuf,
    versions: Versions,
    current: RwLock<Option<Arc<Generation>>>,
    /// 変える操作を順に並べ、次の世代の番号を持つ。
    writer: Mutex<u64>,
}

fn hex(v: u64) -> String {
    format!("{v:016x}")
}

fn invalid(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.into())
}

fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    fsutil::prepare_private_file(path)?;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

/// 単位の索引の項目は、どのセッションにも属さない。
const NO_SESSION: Id = Id::from_bytes([0; 16]);

impl UnitIndex {
    /// `dir` (`<データ根>/index/memory/unit`) を開く。
    pub fn open(dir: &Path, versions: Versions) -> io::Result<(Self, Opened)> {
        fsutil::create_private_dir(dir)?;
        let mut next = 1;
        for e in std::fs::read_dir(dir)?.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(n) = name
                .strip_prefix(GEN_PREFIX)
                .and_then(|s| u64::from_str_radix(s, 16).ok())
            {
                next = next.max(n + 1);
            }
        }
        let (current, opened) = match Self::load(dir, versions) {
            Ok(Some(g)) => (Some(Arc::new(g)), Opened::Ok),
            Ok(None) => (None, Opened::Empty),
            Err(e) => (None, Opened::NeedsRebuild(e.to_string())),
        };
        let index = Self {
            dir: dir.to_path_buf(),
            versions,
            current: RwLock::new(current),
            writer: Mutex::new(next),
        };
        index.remove_unreferenced();
        Ok((index, opened))
    }

    /// 読むだけで調べる (doctor)。世代が無ければ `None`。
    ///
    /// # Errors
    /// 世代が読めない・合わないとき (作り直す世代)。
    pub fn inspect(dir: &Path, versions: Versions) -> io::Result<Option<Inspected>> {
        Ok(Self::load(dir, versions)?.map(|g| Inspected {
            name: g.name.clone(),
            units: g.snapshot.len(),
            vectors: g.vectors().map_or(0, |v| v.len() as u64),
            embed_key: g.embed_key().map(str::to_owned),
            derive: g.derive.clone(),
        }))
    }

    fn load(dir: &Path, versions: Versions) -> io::Result<Option<Generation>> {
        let name = match std::fs::read_to_string(dir.join(CURRENT)) {
            Ok(s) => s.trim().to_owned(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        if !name.starts_with(GEN_PREFIX) || name.contains(['/', '\\', '.']) {
            return Err(invalid("CURRENT names an unexpected folder"));
        }
        let gen_dir = dir.join(&name);
        let header: serde_json::Value =
            serde_json::from_slice(&std::fs::read(gen_dir.join("header.json"))?)
                .map_err(|e| invalid(e.to_string()))?;
        if header["format"].as_str() != Some(GEN_FORMAT)
            || header["version"].as_u64() != Some(u64::from(FORMAT_VERSION))
        {
            return Err(invalid("not a unit index of this version"));
        }
        if header["unit_index"].as_u64() != Some(u64::from(versions.unit_index))
            || header["rules"].as_u64() != Some(u64::from(versions.rules))
        {
            return Err(invalid("the unit index was made by other rules"));
        }
        let derive = header["derive"]
            .as_str()
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| invalid("the unit index has no derive fingerprint"))?
            .to_owned();
        let read = |file: &str| -> io::Result<Vec<u8>> {
            let b = std::fs::read(gen_dir.join(file))?;
            let want = header["files"][file].as_str().unwrap_or_default();
            if hex(xxh3_64(&b)) != want {
                return Err(invalid(format!("{name}/{file}: the hash does not match")));
            }
            Ok(b)
        };
        let (ids, lex) = (read("ids.bin")?, read("lex.bin")?);
        let seg = Segment::parse(name.clone(), &ids, &lex)
            .ok_or_else(|| invalid(format!("{name}: unreadable")))?;
        if header["units"].as_u64() != Some(seg.docs().len() as u64) {
            return Err(invalid(format!("{name}: the count does not match")));
        }
        let vectors = match &header["embed"] {
            serde_json::Value::Null => None,
            e => {
                let key = e["model_key"]
                    .as_str()
                    .filter(|k| !k.is_empty())
                    .ok_or_else(|| invalid(format!("{name}: the embedding has no model")))?;
                let dim = e["dim"]
                    .as_u64()
                    .and_then(|d| usize::try_from(d).ok())
                    .filter(|d| *d > 0)
                    .ok_or_else(|| invalid(format!("{name}: the embedding has no dimension")))?;
                let (vids, vecs) = (read(VEC_IDS)?, read(VEC_DATA)?);
                let vseg = VecSegment::parse(name.clone(), dim, &vids, &vecs)
                    .ok_or_else(|| invalid(format!("{name}: unreadable vectors")))?;
                Some((
                    key.to_owned(),
                    Arc::new(VecSnapshot::of(vec![Arc::new(vseg)])),
                ))
            }
        };
        Ok(Some(Generation {
            name,
            derive,
            snapshot: Arc::new(Snapshot::new(vec![Arc::new(seg)])),
            vectors,
        }))
    }

    /// 今の世代 (無ければ `None`)。
    pub fn current(&self) -> Option<Arc<Generation>> {
        self.current
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// `entries` で新しい世代を書き、入れ替える。`derive` は作ったときの導出の指紋、`embed` はベクトルの埋め込みの
    /// model_key (ベクトルを持つ項目があるとき)。次元の違うベクトルの項目は、ベクトルの行に入れない。
    ///
    /// # Errors
    /// 世代を書けないとき (今の世代はそのまま)。
    pub fn publish(&self, derive: &str, embed: Option<&str>, entries: &[Entry]) -> io::Result<()> {
        let mut next = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let docs: Vec<DocInput> = entries
            .iter()
            .map(|e| DocInput {
                id: e.unit,
                session: NO_SESSION,
                terms: e.terms.clone(),
            })
            .collect();
        let name = Self::name(&mut next);
        let seg = Segment::build(name.clone(), &docs);
        let vectors = embed.and_then(|key| {
            let dim = entries.iter().find_map(|e| e.vector.as_ref())?.len();
            let rows: Vec<VecInput> = entries
                .iter()
                .filter_map(|e| {
                    let v = e.vector.as_ref().filter(|v| v.len() == dim)?;
                    Some(VecInput {
                        id: e.unit,
                        session: NO_SESSION,
                        unit: Unit::Key,
                        vector: v.clone(),
                    })
                })
                .collect();
            (dim > 0).then(|| (key.to_owned(), VecSegment::build(name.clone(), dim, &rows)))
        });
        self.swap(&name, derive, seg, vectors)
    }

    /// `ids` を含む世代を、その ID を除いた世代に書き直して入れ替える (忘れる・削除の後、05 §2.5)。導出の指紋は
    /// 前の世代のまま。含まなければ何もしない。書き直したら真。
    pub fn remove(&self, ids: &HashSet<Id>) -> io::Result<bool> {
        let mut next = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let Some(cur) = self.current() else {
            return Ok(false);
        };
        let contained = cur.snapshot.ids_where(|d| ids.contains(&d.id));
        if contained.is_empty() {
            return Ok(false);
        }
        let name = Self::name(&mut next);
        let keep = |id: Id| !ids.contains(&id);
        let seg = Segment::merge(name.clone(), cur.snapshot.segments(), &keep);
        let vectors = cur.vectors.as_ref().and_then(|(key, v)| {
            let dim = v.segments().first()?.dim();
            let merged = VecSegment::merge(name.clone(), dim, v.segments(), &keep);
            (merged.len() > 0).then(|| (key.clone(), merged))
        });
        self.swap(&name, &cur.derive, seg, vectors)?;
        Ok(true)
    }

    /// 世代を外す (`CURRENT` と世代を消す。フェイルクローズ、05 §2.5)。
    pub fn withdraw(&self) -> io::Result<()> {
        let _next = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        match std::fs::remove_file(self.dir.join(CURRENT)) {
            Ok(()) => fsutil::sync_dir(&self.dir)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = None;
        self.remove_unreferenced();
        Ok(())
    }

    fn name(next: &mut u64) -> String {
        let n = *next;
        *next += 1;
        format!("{GEN_PREFIX}{}", hex(n))
    }

    /// 世代 `seg` (とベクトルの行 `vectors`) を書き切り、`CURRENT` を入れ替え、読み手の世代を替え、古い世代を消す。
    fn swap(
        &self,
        name: &str,
        derive: &str,
        seg: Segment,
        vectors: Option<(String, VecSegment)>,
    ) -> io::Result<()> {
        let dir = self.dir.join(name);
        fsutil::create_private_dir(&dir)?;
        let ids = seg.ids_bytes();
        let lex = seg.lex_bytes();
        write_private(&dir.join("ids.bin"), &ids)?;
        write_private(&dir.join("lex.bin"), &lex)?;
        let mut files = serde_json::json!({
            "ids.bin": hex(xxh3_64(&ids)),
            "lex.bin": hex(xxh3_64(&lex)),
        });
        let vectors = vectors.filter(|(_, v)| v.len() > 0);
        let embed = match &vectors {
            Some((key, v)) => {
                let (vids, vecs) = (v.ids_bytes(), v.vec_bytes());
                write_private(&dir.join(VEC_IDS), &vids)?;
                write_private(&dir.join(VEC_DATA), &vecs)?;
                files[VEC_IDS] = hex(xxh3_64(&vids)).into();
                files[VEC_DATA] = hex(xxh3_64(&vecs)).into();
                serde_json::json!({ "model_key": key, "dim": v.dim() })
            }
            None => serde_json::Value::Null,
        };
        let header = serde_json::json!({
            "format": GEN_FORMAT,
            "version": FORMAT_VERSION,
            "unit_index": self.versions.unit_index,
            "rules": self.versions.rules,
            "units": seg.docs().len(),
            "derive": derive,
            "embed": embed,
            "created_ms": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64),
            "files": files,
        });
        write_private(
            &dir.join("header.json"),
            serde_json::to_string_pretty(&header)
                .map_err(io::Error::other)?
                .as_bytes(),
        )?;
        fsutil::sync_dir(&dir)?;
        let tmp = self.dir.join("CURRENT.tmp");
        write_private(&tmp, format!("{name}\n").as_bytes())?;
        fsutil::rename_durable(&tmp, &self.dir.join(CURRENT))?;
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(Generation {
            name: name.to_owned(),
            derive: derive.to_owned(),
            snapshot: Arc::new(Snapshot::new(vec![Arc::new(seg)])),
            vectors: vectors.map(|(k, v)| (k, Arc::new(VecSnapshot::of(vec![Arc::new(v)])))),
        }));
        self.remove_unreferenced();
        Ok(())
    }

    /// 今の世代でない世代と一時のファイルを消す。消せなければ次に開いたときに消す。
    fn remove_unreferenced(&self) {
        let live = self.current().map(|g| g.name.clone());
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with(GEN_PREFIX) && live.as_deref() != Some(name.as_str()) {
                let _ = std::fs::remove_dir_all(e.path());
            } else if name == "CURRENT.tmp" {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

#[cfg(test)]
mod tests;
