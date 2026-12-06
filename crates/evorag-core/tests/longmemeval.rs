//! LongMemEval での評価 (09 §5.2 の「LongMemEval」)。合否の判定は、版の間の対の比較で行う
//! (`cargo xtask lme-compare`)。`cargo xtask longmemeval --data <path>` で流す。
//!
//! - データはリポジトリに置かない。`EVORAG_LONGMEMEVAL_DATA` に元のファイル (oracle) のパスを置く。SHA-256 が
//!   問いの組の定義と違えば流さない。データは信用しない入力として、ここの型で読むだけにする。
//! - 問いの組 (`EVORAG_LME_SET`): `dev` (既定。開発の組 `tests/longmemeval/subset-v0.3.toml`、調整に使う) か、
//!   `holdout:<切片>` (保留の問い `tests/longmemeval/holdout-v0.4.toml`、判定にだけ使う)。封をした切片
//!   (`opened` が空) は、取り込みだけ (`EVORAG_LME_INGEST_ONLY`) を許す。
//! - 問いごとに新しい v0.5 の根を作り、以前のセッションのターン (利用者と応答の両方、データのまま) を、各
//!   セッションの日時で書き込みの入口から書く。コアは問いの日時の時計で開き、sleep-time の手順 (点検・区切りの
//!   呼び出し・導出・区切りと単位の鍵・プロファイル。埋め込みとリランカーを置けば埋め込みと較正も) が済むまで待ち
//!   (上限は `EVORAG_LME_SETTLE_SECS`)、いったん閉じる。開き直して、新しいセッションで、入力が止まったことを
//!   知らせて (05 §4.5。`EVORAG_LME_TYPING=0` で省く) から問う。
//! - `EVORAG_LME_ROOTS` を置くと、閉じた時点のデータ根を問いごとに保存し、次からは取り込みを省いて使い回す
//!   (取り込みの手順の版 `WRITE_PATH` とモデルが同じときだけ)。想起と文脈だけを変える比べ方で使う。v0.5 は
//!   書き込みの経路を変えた版なので `WRITE_PATH` を 2 にし、v0.4 で保存したデータ根は使わずに取り込み直す
//!   (09 §5.3)。v0.6 は B2 の変種を `sr3` に上げた (M6.9) ので 3 にし、v0.5 で保存したデータ根は使わない (09 §5.5)。
//! - 学習を切った構成 (`EVORAG_LME_LEARNING=off`、09 §5.5 の (7)): 答える段のコアを、設定の
//!   `learning.enabled = false` と同じスイッチ (`learning.*` をまとめて切り、`learning.pair_priority`・
//!   `learning.alias_keys` も切る、07 §4.2) で開く。取り込み (と `EVORAG_LME_RESAVE`) は既定の構成のままなので、保存
//!   したデータ根は学習を入れた構成と使い回せる。結果のファイルの名前に `-learning-off` を足し、中身の `learning` に
//!   `on`・`off` を書く。
//! - 問いの ID で絞る (`EVORAG_LME_IDS=<id>,<id>,...`): 組の中の問いだけを、組の順で流す (組に無い ID は断る)。
//!   `EVORAG_LONGMEMEVAL_LIMIT` と合わせれば、絞った後の先頭から数える。組の全部でなければ `partial` を真にし、
//!   `selected_by` (`ids`・`limit`) と組の問いの数 (`set_size`) を書く。ID で分けて流した結果は、組の全部の問いが
//!   そろえば `cargo xtask lme-compare` で 1 つの組として比べられる。タグ (`EVORAG_LME_TAG`) が無ければ、ファイルの
//!   名前に `-ids-<ID の並びの SHA-256 の先頭 8 桁>` を足し、組の全部の結果を上書きしない。
//! - 根拠のターンの被覆率 (09 §5.3、記録だけ): 問いに答えさせる前のデータ根で、データの根拠の印 (`has_answer`)
//!   の付いた利用者のターンのうち、そのターンを `anchors` に持つ単位があるものを数える。根拠の印の付いた応答の
//!   ターンは別に数える。保留の切片は `EVAL-coverage.json` に切片ごとに並べ (開けた切片の累積)、ほかの組は
//!   `EVAL-coverage-<組>.json`。封をした切片 (取り込みだけ) は数えない。
//! - 判定は決定論 (LLM で判定しない。元の評価は GPT-4o の判定なので、値は元の論文の値と比べられない)。
//!   答えと正解を NFKC・小文字にして語に分け (数詞は数字に)、正解の語の並びがそのまま含まれるか、正解の内容語が
//!   すべて含まれれば正しい。`_abs` の問いは、断った印があれば正しい。内容語の再現率の平均と、照合で解ける
//!   見込みの問い (正解の内容語が `SOLVABLE_WORDS` 以下) の正解率も記録する。
//! - 結果: `EVAL-longmemeval[-holdout-<切片>].json` (`EVORAG_BENCH_OUT`、無ければ target の試験用のフォルダ)。
//!   問いごとに、TTFT・想起の記録と観測値 (ID と数値だけ) を残す。問いと答えの本文はリポジトリに戻さないように、
//!   target の試験用のフォルダの `*.details.json` にだけ書く。

mod eval;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eval::judge;
use eval::{Checks, Servers, Session, Speaker};
use evorag_core::{Core, CoreConfig, LearningSwitches, PromptLanguage};
use evorag_store::testutil::TempDir;
use evorag_types::{Clock, ManualClock, Timestamp};
use serde::Deserialize;
use sha2::{Digest, Sha256};

const SUBSET_FILE: &str = "tests/longmemeval/subset-v0.3.toml";
const SUBSET: &str = include_str!("../../../tests/longmemeval/subset-v0.3.toml");
const HOLDOUT_FILE: &str = "tests/longmemeval/holdout-v0.4.toml";
const HOLDOUT: &str = include_str!("../../../tests/longmemeval/holdout-v0.4.toml");
const S_FILE: &str = "tests/longmemeval/subset-s-v0.4.toml";
const S_SUBSET: &str = include_str!("../../../tests/longmemeval/subset-s-v0.4.toml");
const ABSTENTION: &str = "abstention";
/// 照合で解ける見込みの問いの、正解の内容語の数の上限 (開発の組では、これを超える 7 問は言い回しで外れる)。
const SOLVABLE_WORDS: u64 = 5;

/// 裏の処理を待つ上限 (1 問あたり)。
const SETTLE: Duration = Duration::from_secs(1800);
/// 答えを待つ上限。
const ANSWER: Duration = Duration::from_secs(600);

/// 一部の定義。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Subset {
    source: String,
    source_url: String,
    source_sha256: String,
    license: String,
    seed: String,
    excluded_types: Vec<String>,
    size: usize,
    stratum: Vec<Stratum>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stratum {
    name: String,
    pool: usize,
    quota: usize,
    ids: Vec<String>,
}

impl Subset {
    /// 選んだ問いの ID (層の順)。
    fn ids(&self) -> impl Iterator<Item = (&str, &str)> {
        self.stratum
            .iter()
            .flat_map(|s| s.ids.iter().map(move |id| (s.name.as_str(), id.as_str())))
    }

    /// ID の並び (1 行に 1 つ、改行で終える) の SHA-256。
    fn ids_sha256(&self) -> String {
        let mut h = Sha256::new();
        for (_, id) in self.ids() {
            h.update(id.as_bytes());
            h.update(b"\n");
        }
        hex(&h.finalize())
    }
}

/// S の一部の定義 (`subset-s-v0.4.toml`)。層の割り当ては固定の数で、選び方は開発の組と同じ順。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SSubset {
    source: String,
    source_url: String,
    source_sha256: String,
    license: String,
    seed: String,
    excluded_types: Vec<String>,
    excluded_subset: String,
    stratum: Vec<Stratum>,
}

fn s_subset() -> SSubset {
    toml::from_str(S_SUBSET).expect("tests/longmemeval/subset-s-v0.4.toml is valid")
}

impl SSubset {
    /// 元のデータの確かめ方は開発の組と同じ (`Subset` の形に写す)。
    fn as_subset(&self) -> Subset {
        Subset {
            source: self.source.clone(),
            source_url: self.source_url.clone(),
            source_sha256: self.source_sha256.clone(),
            license: self.license.clone(),
            seed: self.seed.clone(),
            excluded_types: self.excluded_types.clone(),
            size: self.stratum.iter().map(|s| s.quota).sum(),
            stratum: self
                .stratum
                .iter()
                .map(|s| Stratum {
                    name: s.name.clone(),
                    pool: s.pool,
                    quota: s.quota,
                    ids: s.ids.clone(),
                })
                .collect(),
        }
    }
}

fn subset() -> Subset {
    toml::from_str(SUBSET).expect("tests/longmemeval/subset-v0.3.toml is valid")
}

/// 保留の問いの定義 (`holdout-v0.4.toml`)。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Holdout {
    source: String,
    source_url: String,
    source_sha256: String,
    license: String,
    seed: String,
    excluded_types: Vec<String>,
    excluded_subset: String,
    slice: Vec<Slice>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Slice {
    name: String,
    size: usize,
    /// 判定のために開けた版。空なら封をしている。
    opened: String,
    stratum: Vec<SliceStratum>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SliceStratum {
    name: String,
    quota: usize,
    ids: Vec<String>,
}

fn holdout() -> Holdout {
    toml::from_str(HOLDOUT).expect("tests/longmemeval/holdout-v0.4.toml is valid")
}

/// 最大剰余法で `size` を層の数 `counts` の比で割り当てる (剰余が同じなら名前の順)。
fn quotas(size: usize, counts: &BTreeMap<String, usize>) -> BTreeMap<String, usize> {
    let total: usize = counts.values().sum();
    let mut q: BTreeMap<String, usize> = counts
        .iter()
        .map(|(k, v)| (k.clone(), size * v / total))
        .collect();
    let mut by_rest: Vec<(usize, &str)> = counts
        .iter()
        .map(|(k, v)| (size * v % total, k.as_str()))
        .collect();
    by_rest.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
    let left = size - q.values().sum::<usize>();
    for (_, k) in by_rest.into_iter().take(left) {
        *q.get_mut(k).expect("a stratum") += 1;
    }
    q
}

/// 保留の問いの分け方 (定義の説明のとおり) で、データから切片を選び直す。(切片の名前, 層 → ID)。
fn split_holdout(
    h: &Holdout,
    dev: &Subset,
    entries: &[Entry],
) -> Vec<(String, BTreeMap<String, Vec<String>>)> {
    let dev_ids: std::collections::HashSet<&str> = dev.ids().map(|(_, i)| i).collect();
    let mut ranked: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for e in entries.iter().filter(|e| {
        !h.excluded_types.contains(&e.question_type) && !dev_ids.contains(e.question_id.as_str())
    }) {
        let key = hex(&Sha256::digest(
            format!("{}:{}", h.seed, e.question_id).as_bytes(),
        ));
        ranked
            .entry(e.stratum().to_owned())
            .or_default()
            .push((key, e.question_id.clone()));
    }
    for v in ranked.values_mut() {
        v.sort();
    }
    let mut out = Vec::new();
    for s in &h.slice {
        let counts: BTreeMap<String, usize> =
            ranked.iter().map(|(k, v)| (k.clone(), v.len())).collect();
        let q = quotas(s.size, &counts);
        let mut chosen = BTreeMap::new();
        for (k, v) in &mut ranked {
            let n = q[k];
            chosen.insert(k.clone(), v.drain(..n).map(|(_, id)| id).collect());
        }
        out.push((s.name.clone(), chosen));
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        write!(s, "{b:02x}").expect("writing to a String");
        s
    })
}

/// データの 1 問 (使う項目だけ。ほかの項目は読まない)。
#[derive(Debug, Deserialize)]
struct Entry {
    question_id: String,
    question_type: String,
    question: String,
    /// 文字列か数。
    answer: serde_json::Value,
    question_date: String,
    haystack_dates: Vec<String>,
    haystack_sessions: Vec<Vec<Message>>,
}

#[derive(Debug, Deserialize)]
struct Message {
    role: String,
    content: String,
    /// データの根拠の印 (答えの根拠のターン)。根拠のターンの被覆率 (09 §5.3) にだけ使う。
    #[serde(default)]
    has_answer: bool,
}

impl Entry {
    /// 層の名前 (`_abs` の問いは abstention)。
    fn stratum(&self) -> &str {
        if self.question_id.ends_with("_abs") {
            ABSTENTION
        } else {
            &self.question_type
        }
    }

    fn answer_text(&self) -> String {
        match &self.answer {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        }
    }
}

/// データのファイルを読む (SHA-256 を確かめる)。
fn load(subset: &Subset) -> Option<(PathBuf, Vec<Entry>)> {
    load_as(subset, SUBSET_FILE)
}

/// データのファイルを、問いの組の定義 `subset` (ファイル `file`) の元のデータとして読む。
fn load_as(subset: &Subset, file: &str) -> Option<(PathBuf, Vec<Entry>)> {
    let path = PathBuf::from(std::env::var_os("EVORAG_LONGMEMEVAL_DATA")?);
    let bytes =
        std::fs::read(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let sha = hex(&Sha256::digest(&bytes));
    assert_eq!(
        sha,
        subset.source_sha256,
        "{} is not the {} that {file} was made from ({})",
        path.display(),
        subset.source,
        subset.source_url
    );
    let entries: Vec<Entry> = serde_json::from_slice(&bytes).expect("LongMemEval JSON");
    Some((path, entries))
}

/// 一部の選び方 (subset の説明のとおり) で、データから選び直す。層の名前 → (元の数, 選んだ ID)。
fn select(subset: &Subset, entries: &[Entry]) -> BTreeMap<String, (usize, Vec<String>)> {
    let mut pools: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for e in entries
        .iter()
        .filter(|e| !subset.excluded_types.contains(&e.question_type))
    {
        pools
            .entry(e.stratum().to_owned())
            .or_default()
            .push(&e.question_id);
    }
    let total: usize = pools.values().map(Vec::len).sum();
    // 最大剰余法: 床の数を配り、残りを剰余の大きい順 (同じなら名前の順) に 1 つずつ足す。
    let mut quotas: BTreeMap<&str, usize> = pools
        .iter()
        .map(|(k, v)| (k.as_str(), subset.size * v.len() / total))
        .collect();
    let mut by_rest: Vec<(usize, &str)> = pools
        .iter()
        .map(|(k, v)| (subset.size * v.len() % total, k.as_str()))
        .collect();
    by_rest.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
    let left = subset.size - quotas.values().sum::<usize>();
    for (_, k) in by_rest.into_iter().take(left) {
        *quotas.get_mut(k).expect("a stratum") += 1;
    }
    pools
        .iter()
        .map(|(k, ids)| {
            let mut ranked: Vec<(String, &str)> = ids
                .iter()
                .map(|id| {
                    let key = hex(&Sha256::digest(format!("{}:{id}", subset.seed).as_bytes()));
                    (key, *id)
                })
                .collect();
            ranked.sort();
            let chosen = ranked
                .into_iter()
                .take(quotas[k.as_str()])
                .map(|(_, id)| id.to_owned())
                .collect();
            (k.clone(), (ids.len(), chosen))
        })
        .collect()
}

/// `2023/05/20 (Sat) 02:21` を地方時として読む。
fn parse_date(s: &str) -> Option<Timestamp> {
    let (date, rest) = s.split_once(' ')?;
    let time = rest.rsplit(' ').next()?;
    let mut d = date.split('/').map(str::parse::<i64>);
    let (y, m, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let (hh, mm) = time.split_once(':')?;
    let (hh, mm): (i64, i64) = (hh.parse().ok()?, mm.parse().ok()?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) || hh > 23 || mm > 59 {
        return None;
    }
    let local = (days_from_civil(y, m, day) * 86_400 + hh * 3600 + mm * 60) * 1000;
    let off = evorag_core::localtime::offset(local).unwrap_or(0);
    Some(Timestamp::from_millis(local - i64::from(off) * 1000))
}

/// 年月日から 1970-01-01 からの日数 (Howard Hinnant の days_from_civil)。
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// 書き込みの数 (結果に書く)。
#[derive(Debug, Default)]
struct Ingest {
    sessions: usize,
    user_turns: usize,
    assistant_turns: usize,
    /// セッションの頭の応答 (前に利用者の発話が無い) で、書かなかったもの。
    dropped: usize,
    /// 同じ話し手が続いたので、前のターンにつないだもの。
    merged: usize,
    /// 書くセッションごと・ターンごとの、根拠の印 (`has_answer`) の有無 (つないだターンは、どれかに印があれば有り)。
    evidence: Vec<Vec<bool>>,
    /// 書かなかったセッションの頭の応答のうち、根拠の印の付いたもの。
    dropped_evidence: usize,
}

/// 1 問の以前の会話を、書き込む形にする (日時の順に並べ、交互にする)。
fn sessions_of(e: &Entry) -> (Vec<Session>, Ingest) {
    let mut n = Ingest::default();
    let mut dated: Vec<(Timestamp, usize)> = e
        .haystack_dates
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let at =
                parse_date(d).unwrap_or_else(|| panic!("{}: unreadable date {d:?}", e.question_id));
            (at, i)
        })
        .collect();
    dated.sort();
    let mut out = Vec::new();
    for (at, i) in dated {
        let mut turns: Vec<(Speaker, String)> = Vec::new();
        let mut evidence: Vec<bool> = Vec::new();
        for m in &e.haystack_sessions[i] {
            let speaker = match m.role.as_str() {
                "user" => Speaker::User,
                "assistant" => Speaker::Assistant,
                other => panic!("{}: unknown role {other:?}", e.question_id),
            };
            match turns.last_mut() {
                None if speaker == Speaker::Assistant => {
                    n.dropped += 1;
                    n.dropped_evidence += usize::from(m.has_answer);
                }
                Some((last, text)) if *last == speaker => {
                    text.push_str("\n\n");
                    text.push_str(&m.content);
                    n.merged += 1;
                    if let Some(ev) = evidence.last_mut() {
                        *ev |= m.has_answer;
                    }
                }
                _ => {
                    turns.push((speaker, m.content.clone()));
                    evidence.push(m.has_answer);
                }
            }
        }
        if turns.is_empty() {
            continue;
        }
        n.evidence.push(evidence);
        n.sessions += 1;
        n.user_turns += turns.iter().filter(|t| t.0 == Speaker::User).count();
        n.assistant_turns += turns.iter().filter(|t| t.0 == Speaker::Assistant).count();
        out.push(Session {
            title: format!("{} #{}", e.question_id, n.sessions),
            start: at,
            turns,
        });
    }
    (out, n)
}

/// 判定の語の扱い。
mod score {
    use super::judge;

    /// 語の比べ方で除く語 (英語の機能語。否定の語は残す)。
    const STOP: &[&str] = &[
        "a", "an", "the", "i", "you", "my", "your", "me", "we", "our", "it", "its", "is", "are",
        "was", "were", "be", "been", "am", "do", "did", "does", "have", "has", "had", "of", "in",
        "on", "at", "to", "for", "with", "from", "by", "and", "or", "as", "that", "this", "these",
        "those", "there", "their", "they", "he", "she", "his", "her", "them", "so", "s", "t",
    ];

    /// 数詞を数字に (0〜20 と 10 の倍数)。
    const NUMBERS: &[(&str, &str)] = &[
        ("zero", "0"),
        ("one", "1"),
        ("two", "2"),
        ("three", "3"),
        ("four", "4"),
        ("five", "5"),
        ("six", "6"),
        ("seven", "7"),
        ("eight", "8"),
        ("nine", "9"),
        ("ten", "10"),
        ("eleven", "11"),
        ("twelve", "12"),
        ("thirteen", "13"),
        ("fourteen", "14"),
        ("fifteen", "15"),
        ("sixteen", "16"),
        ("seventeen", "17"),
        ("eighteen", "18"),
        ("nineteen", "19"),
        ("twenty", "20"),
        ("thirty", "30"),
        ("forty", "40"),
        ("fifty", "50"),
        ("sixty", "60"),
        ("seventy", "70"),
        ("eighty", "80"),
        ("ninety", "90"),
        ("hundred", "100"),
    ];

    /// 正規化 (NFKC・小文字) して、英数字以外で区切った語の並び (数詞は数字に)。
    pub fn tokens(s: &str) -> Vec<String> {
        judge::normalize(s)
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(|w| {
                NUMBERS
                    .iter()
                    .find(|(k, _)| *k == w)
                    .map_or_else(|| w.to_owned(), |(_, v)| (*v).to_owned())
            })
            .collect()
    }

    /// 正解の別表記 (「X. Y (including the last day) is also acceptable.」の形なら X と Y)。
    pub fn keys(answer: &str) -> Vec<String> {
        let a = answer.trim();
        if let Some((first, rest)) = a.split_once(". ")
            && rest.contains("also acceptable")
        {
            let second = rest
                .split(" (including")
                .next()
                .unwrap_or(rest)
                .split(" is also acceptable")
                .next()
                .unwrap_or(rest);
            return vec![first.to_owned(), second.to_owned()];
        }
        vec![a.to_owned()]
    }

    /// 内容語の数。
    pub fn content(key: &str) -> usize {
        tokens(key)
            .iter()
            .filter(|w| !STOP.contains(&w.as_str()))
            .count()
    }

    /// (語の並びがそのまま含まれるか、内容語の再現率)。
    pub fn compare(key: &str, response: &[String]) -> (bool, f64) {
        let k = tokens(key);
        if k.is_empty() {
            return (false, 0.0);
        }
        let joined = format!(" {} ", response.join(" "));
        let exact = joined.contains(&format!(" {} ", k.join(" ")));
        let content: Vec<&String> = k.iter().filter(|w| !STOP.contains(&w.as_str())).collect();
        let recall = if content.is_empty() {
            f64::from(u8::from(exact))
        } else {
            let hit = content.iter().filter(|w| response.contains(w)).count();
            hit as f64 / content.len() as f64
        };
        (exact, recall)
    }

    /// 判定: (正しいか, 内容語の再現率)。
    pub fn judge(answer: &str, response: &str, abstention: bool) -> (bool, f64) {
        if abstention {
            let ok = judge::abstained(response);
            return (ok, f64::from(u8::from(ok)));
        }
        let r = tokens(response);
        keys(answer)
            .iter()
            .map(|k| {
                let (exact, recall) = compare(k, &r);
                (exact || recall >= 1.0, recall)
            })
            .fold((false, 0.0), |(ok, best), (o, rc)| (ok || o, best.max(rc)))
    }
}

/// 流す問いの組 (`EVORAG_LME_SET`): `dev` (既定、開発の組) か `holdout:<切片>` (保留の問い)。
#[derive(Debug)]
struct Plan {
    /// 結果のファイルの名前に使う (`dev`・`holdout-A`)。
    name: String,
    file: &'static str,
    ids_sha256: String,
    /// (層, ID)。
    ids: Vec<(String, String)>,
    /// 問いに答えさせてよいか (封をした切片は取り込みだけ)。
    open: bool,
}

fn plan(subset: &Subset) -> Plan {
    let set = std::env::var("EVORAG_LME_SET").unwrap_or_else(|_| "dev".into());
    if set == "dev" {
        return Plan {
            name: "dev".into(),
            file: SUBSET_FILE,
            ids_sha256: subset.ids_sha256(),
            ids: subset
                .ids()
                .map(|(s, i)| (s.to_owned(), i.to_owned()))
                .collect(),
            open: true,
        };
    }
    if set == "s" {
        let s = s_subset().as_subset();
        return Plan {
            name: "s".into(),
            file: S_FILE,
            ids_sha256: s.ids_sha256(),
            ids: s
                .ids()
                .map(|(st, i)| (st.to_owned(), i.to_owned()))
                .collect(),
            open: true,
        };
    }
    let Some(name) = set.strip_prefix("holdout:") else {
        panic!("EVORAG_LME_SET is dev, s or holdout:<slice> (got {set:?})");
    };
    let h = holdout();
    let s = h
        .slice
        .iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("no slice {name:?} in {HOLDOUT_FILE}"));
    let ids: Vec<(String, String)> = s
        .stratum
        .iter()
        .flat_map(|st| st.ids.iter().map(|i| (st.name.clone(), i.clone())))
        .collect();
    let mut sha = Sha256::new();
    for (_, id) in &ids {
        sha.update(id.as_bytes());
        sha.update(b"\n");
    }
    Plan {
        name: format!("holdout-{name}"),
        file: HOLDOUT_FILE,
        ids_sha256: hex(&sha.finalize()),
        ids,
        open: !s.opened.is_empty(),
    }
}

/// 取り込みの手順の版 (09 §5.2 の「データ根の保存」)。保存したデータ根の中身を変える変更 (書き込みの経路・
/// 裏の処理の手順・データ根の形式) で上げる (上げると、保存したデータ根を使わずに取り込み直す)。
///
/// - 1: v0.3〜v0.4 (v0.4 の形式の根。ノート・事実の抽出と統合・訂正の検証・事実の表・埋め込み)。
/// - 2: v0.5 (v0.5 の根。区切りの呼び出しと台帳・全件の導出と単位・区切りと単位の鍵・プロファイル・埋め込み。
///   発話のターンに UTC からのずれを書く)。v0.5 は書き込みの経路を変えた版なので、v0.4 で保存したデータ根は
///   使わずに取り込み直す (09 §5.3)。
/// - 3: v0.6 (v0.6 の根。B2 の変種を `sr3` に上げた (M6.9、04 §5.2.1) ので、区切りの台帳と導出した単位の中身が
///   変わる。ほかに話題の群・別名の鍵・列挙用のしきい値の較正の記録が根に加わる)。09 §5.5 のとおり、変種を上げた
///   版なので、v0.5 で保存したデータ根は使わずに取り込み直す。学習を切った構成 (`EVORAG_LME_LEARNING=off`) は
///   答える段だけを変えるので、同じ版の保存したデータ根を使い回す。
const WRITE_PATH: u32 = 3;

/// 保存したデータ根 (`EVORAG_LME_ROOTS`)。問いごとに `<dir>/<id>/data` と `<dir>/<id>/ingest.json`。
/// 取り込み (書き込みと裏の処理) を済ませ、問いを送る前の状態を保存し、想起と文脈だけを変える比べ方で使い回す
/// (09 §5.2)。
struct Roots(PathBuf);

impl Roots {
    fn from_env() -> Option<Self> {
        std::env::var_os("EVORAG_LME_ROOTS").map(|d| Self(PathBuf::from(d)))
    }

    /// 同じ手順の版と同じモデルで取り込んだデータ根があれば、`to` に写して、その記録を返す。
    fn load(
        &self,
        id: &str,
        fingerprint: &serde_json::Value,
        to: &Path,
    ) -> Option<serde_json::Value> {
        let dir = self.0.join(id);
        let marker: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("ingest.json")).ok()?).ok()?;
        if &marker["fingerprint"] != fingerprint {
            println!("{id}: the saved data root was ingested differently; ingesting again");
            return None;
        }
        copy_dir(&dir.join("data"), to);
        Some(marker)
    }

    fn save(&self, id: &str, from: &Path, marker: &serde_json::Value) {
        let dir = self.0.join(id);
        let data = dir.join("data");
        if data.exists() {
            std::fs::remove_dir_all(&data).expect("remove the old saved data root");
        }
        copy_dir(from, &data);
        eval::write_json(&dir.join("ingest.json"), marker);
    }
}

/// フォルダを写す (錠のプロセスの記録と、空きの予約のファイルは写さない。開くときに作り直す)。
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create the folder");
    for e in std::fs::read_dir(from).expect("read the folder") {
        let e = e.expect("a folder entry");
        let name = e.file_name();
        if name == "lock.pid" || name == "reserve.space" {
            continue;
        }
        let ty = e.file_type().expect("a file type");
        if ty.is_dir() {
            copy_dir(&e.path(), &to.join(&name));
        } else {
            std::fs::copy(e.path(), to.join(&name)).expect("copy a file");
        }
    }
}

/// 正解の内容語の数 (判定の照合の上限を見積もる。多いほど言い回しで外れやすい、09 §5.2)。
fn content_words(answer: &str) -> usize {
    score::keys(answer)
        .iter()
        .map(|k| score::content(k))
        .min()
        .unwrap_or(0)
}

/// `EVORAG_LME_TUNING` (`名前=値` をカンマで区切る) から想起の数値を読む。無ければ `None` (既定のまま)。
fn tuning_from_env() -> Option<evorag_core::RecallTuning> {
    let spec = std::env::var("EVORAG_LME_TUNING").ok()?;
    let mut t = evorag_core::RecallTuning::default();
    for kv in spec.split(',').filter(|s| !s.is_empty()) {
        let (k, v) = kv
            .split_once('=')
            .unwrap_or_else(|| panic!("EVORAG_LME_TUNING: {kv:?} is not name=value"));
        let n = || -> usize {
            v.parse()
                .unwrap_or_else(|_| panic!("{k}={v} is not a number"))
        };
        match k {
            "windows" => t.windows = v == "1",
            "floor" => t.floor = v.parse().unwrap_or_else(|_| panic!("floor={v}")),
            "max" => t.max_exchanges = n(),
            "budget" => t.budget = n(),
            "window" => t.window = n(),
            "hits" => t.hits_per_turn = n(),
            "short" => t.short_chars = n(),
            "turn" => t.turn_chars = n(),
            "widen" => t.count_widen = v == "1",
            "ctop" => t.count_top = n(),
            "cmax" => t.count_max = n(),
            "cbudget" => t.count_budget = n(),
            other => panic!("EVORAG_LME_TUNING: unknown {other:?}"),
        }
    }
    Some(t)
}

/// 答える段の学習の構成 (`EVORAG_LME_LEARNING`、09 §5.5 の (7))。`on` (既定) か `off`。
fn learning_from_env() -> bool {
    match std::env::var("EVORAG_LME_LEARNING").as_deref() {
        Err(_) | Ok("on") => true,
        Ok("off") => false,
        Ok(other) => panic!("EVORAG_LME_LEARNING is on or off (got {other:?})"),
    }
}

/// 設定の `learning.enabled = false` (ほかの `learning.*` は書かない) と同じスイッチにする: 学習の輪の段を
/// まとめて切り、`learning.pair_priority`・`learning.alias_keys` も切る (07 §4.2。製品の読み方は
/// `bins/evorag/src/config.rs` の `learning_switches`・`priority_switches`)。`memory.priority` は学習のスイッチ
/// ではないので変えない。
fn learning_off(cfg: &mut CoreConfig) {
    cfg.memory.learning = LearningSwitches {
        enabled: false,
        ..LearningSwitches::default()
    };
    cfg.memory.switches.pair_priority = false;
    cfg.memory.switches.alias_keys = false;
}

/// `EVORAG_LME_IDS` (問いの ID をカンマで区切る)。無ければ `None`。
fn ids_from_env() -> Option<Vec<String>> {
    let spec = std::env::var("EVORAG_LME_IDS").ok()?;
    Some(
        spec.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

/// 流す問い (組の順) と、組の一部だけを選んだときの選び方 (`ids`・`limit`)。
#[derive(Debug, PartialEq, Eq)]
struct Selection {
    /// (層, ID)。
    ids: Vec<(String, String)>,
    /// 組の全部なら `None`。`--limit` で先頭を切ったら `limit` (比べられない試しの流し)、ID で絞っただけなら `ids`。
    by: Option<&'static str>,
    /// ID で絞ったとき、絞った ID の並び (組の順) の SHA-256 の先頭 8 桁 (結果のファイルの名前に使う)。
    ids_sha8: Option<String>,
}

/// 組の問い `all` (層, ID) を、ID の並び `ids` (あれば) で絞り、先頭の `limit` 問 (あれば) にする。組の順は変えない。
/// 組に無い ID・重なった ID・空の並びは断る。
fn select_questions(
    all: &[(String, String)],
    ids: Option<&[String]>,
    limit: Option<usize>,
) -> Result<Selection, String> {
    let mut picked: Vec<(String, String)> = all.to_vec();
    let mut ids_sha8 = None;
    if let Some(ids) = ids {
        if ids.is_empty() {
            return Err("EVORAG_LME_IDS has no question ids".into());
        }
        let mut seen = std::collections::BTreeSet::new();
        for id in ids {
            if !seen.insert(id.as_str()) {
                return Err(format!("EVORAG_LME_IDS: {id} appears twice"));
            }
            if !all.iter().any(|(_, i)| i == id) {
                return Err(format!("EVORAG_LME_IDS: {id} is not in the set"));
            }
        }
        picked.retain(|(_, i)| seen.contains(i.as_str()));
        let mut h = Sha256::new();
        for (_, id) in &picked {
            h.update(id.as_bytes());
            h.update(b"\n");
        }
        ids_sha8 = Some(hex(&h.finalize())[..8].to_owned());
    }
    let mut by = ids_sha8.as_ref().map(|_| "ids");
    if let Some(n) = limit
        && n < picked.len()
    {
        picked.truncate(n);
        by = Some("limit");
    }
    if by == Some("ids") && picked.len() == all.len() {
        by = None;
    }
    Ok(Selection {
        ids: picked,
        by,
        ids_sha8,
    })
}

/// 結果のファイルの名前の、組の名前の後ろに足す部分: 学習を切った構成は `-learning-off`、続けてタグ (`-<tag>`)、
/// タグが無く ID で組の一部を絞ったとき (`--limit` と合わせたときも) は `-ids-<8 桁>`。
fn result_suffix(learning: bool, tag: Option<&str>, selection: &Selection) -> String {
    let mut s = String::new();
    if !learning {
        s.push_str("-learning-off");
    }
    match (tag, selection.by, &selection.ids_sha8) {
        (Some(t), _, _) => {
            s.push('-');
            s.push_str(t);
        }
        (None, Some(_), Some(h)) => {
            s.push_str("-ids-");
            s.push_str(h);
        }
        _ => {}
    }
    s
}

/// 1 問の取り込み: 新しい v0.5 の根 `root` に以前の会話を書き込みの入口で書き (09 §5.2 の「流し方」)、問いの
/// 時刻の時計でコアを開いて裏の処理を済ませ、閉じる。保存するデータ根の記録 (`ingest.json` の中身。
/// `fingerprint` は呼ぶ側が足す) を返す。根拠の印 (`has_answer`) の付いた利用者のターンの ID と、根拠の印の
/// 付いた応答のターンの数も書く (根拠のターンの被覆率、09 §5.3)。
async fn ingest(
    e: &Entry,
    root: &Path,
    config: &eval::ConfigFn<'_>,
    chat: &Arc<dyn evorag_llm::LlmClient>,
    checks: &mut Checks,
    settle_limit: Duration,
) -> serde_json::Value {
    let t0 = Instant::now();
    let (sessions, ingest) = sessions_of(e);
    let first = sessions
        .first()
        .map_or(Timestamp::from_millis(0), |s| s.start);
    let asked = parse_date(&e.question_date)
        .unwrap_or_else(|| panic!("{}: unreadable question date", e.question_id));
    let clock = Arc::new(ManualClock::new(first));
    let (last, ids) = eval::write_sessions_ids(root, &clock, &sessions);
    // 問いは、以前の会話の後に問う (データで同じ日の後の時刻に会話があっても、順を保つ)。
    let at = asked.as_millis().max(last.as_millis() + 60_000);
    checks.seed(root);
    let core_clock: Arc<dyn Clock> = Arc::new(ManualClock::new(Timestamp::from_millis(at)));
    let (core, mut rx, _) = Core::start(config(root, PromptLanguage::En, core_clock), chat.clone())
        .await
        .expect("the core starts against the llama-server");
    core.settle().await;
    let settled = eval::settle(&core, settle_limit).await;
    checks.capture(&core);
    let facts = eval::facts(&core, &mut rx).await;
    core.shutdown().await;
    let mut evidence_user = Vec::new();
    let mut evidence_assistant = 0usize;
    for ((s, ids), marks) in sessions.iter().zip(&ids).zip(&ingest.evidence) {
        for (((speaker, _), id), marked) in s.turns.iter().zip(ids).zip(marks) {
            match (speaker, marked) {
                (Speaker::User, true) => evidence_user.push(id.to_string()),
                (Speaker::Assistant, true) => evidence_assistant += 1,
                _ => {}
            }
        }
    }
    serde_json::json!({
        "evorag": env!("CARGO_PKG_VERSION"),
        "root_format": eval::ROOT_FORMAT_NAME,
        "asked_at_ms": at,
        "settled": settled,
        "facts": facts,
        "sessions": ingest.sessions,
        "user_turns": ingest.user_turns,
        "assistant_turns": ingest.assistant_turns,
        "dropped_turns": ingest.dropped,
        "merged_turns": ingest.merged,
        "evidence_user_turns": evidence_user,
        "evidence_assistant_turns": evidence_assistant,
        "dropped_evidence_turns": ingest.dropped_evidence,
        "ingest_seconds": t0.elapsed().as_secs_f64(),
    })
}

/// 根拠のターン `evidence` のうち、そのターンを `anchors` に持つ単位が 1 つ以上あるものの数 (09 §5.3 の「根拠の
/// ターンの被覆率」の分子)。単位は層・属性・状態・private を問わない。
fn covered_turns(evidence: &[evorag_types::Id], units: &[evorag_memory::UnitBody]) -> usize {
    let anchored: std::collections::HashSet<evorag_types::Id> = units
        .iter()
        .flat_map(|u| u.anchors.iter().map(|a| a.turn))
        .collect();
    evidence.iter().filter(|t| anchored.contains(t)).count()
}

/// 1 問の根拠のターンの被覆 (09 §5.3): 取り込みの記録 `marker` の根拠の印の付いた利用者のターンと、データ根
/// `root` の単位から数える。
fn coverage_of(root: &Path, marker: &serde_json::Value) -> serde_json::Value {
    let evidence: Vec<evorag_types::Id> = marker["evidence_user_turns"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str()?.parse().ok())
        .collect();
    let units = eval::units(root);
    serde_json::json!({
        "evidence_user_turns": evidence.len(),
        "covered_user_turns": covered_turns(&evidence, &units),
        "evidence_assistant_turns": marker["evidence_assistant_turns"].as_u64().unwrap_or(0),
        "dropped_evidence_turns": marker["dropped_evidence_turns"].as_u64().unwrap_or(0),
        "units": units.len(),
    })
}

/// 被覆の行の集まり (問いの種類ごとと全体) の数え。率は、根拠の印の付いた利用者のターンの和に対する、覆われた
/// ターンの和 (ターンで数える)。根拠の印の付いた利用者のターンが無ければ `null`。
fn coverage_tally<'a>(rows: impl Iterator<Item = &'a serde_json::Value>) -> serde_json::Value {
    let (mut n, mut with, mut ev, mut cov, mut asst, mut dropped) = (0u64, 0u64, 0, 0, 0, 0);
    for r in rows {
        let e = r["evidence_user_turns"].as_u64().unwrap_or(0);
        n += 1;
        with += u64::from(e > 0);
        ev += e;
        cov += r["covered_user_turns"].as_u64().unwrap_or(0);
        asst += r["evidence_assistant_turns"].as_u64().unwrap_or(0);
        dropped += r["dropped_evidence_turns"].as_u64().unwrap_or(0);
    }
    serde_json::json!({
        "questions": n,
        "questions_with_evidence": with,
        "evidence_user_turns": ev,
        "covered_user_turns": cov,
        "coverage": (ev > 0).then(|| cov as f64 / ev as f64),
        "evidence_assistant_turns": asst,
        "dropped_evidence_turns": dropped,
    })
}

/// `EVAL-coverage*.json` の中身 (09 §5.3)。`rows` は組 `set` の問いごとの被覆 ([`coverage_of`] に `id`・`stratum`
/// を足したもの)。`prev` (同じファイルの前の中身) が `header` と同じ版・取り込みの手順・元のデータ・モデルなら、
/// ほかの組の行を残して並べる (保留の切片を開けた順に流して、開けた切片の累積にする)。同じ組の前の行は置き換える。
fn coverage_file(
    prev: Option<&serde_json::Value>,
    header: &serde_json::Value,
    set: &str,
    rows: Vec<serde_json::Value>,
) -> serde_json::Value {
    let same = |p: &serde_json::Value| {
        ["evorag", "write_path", "source_sha256", "models"]
            .iter()
            .all(|k| p[k] == header[k])
    };
    let mut results: Vec<serde_json::Value> = match prev {
        Some(p) if same(p) => p["results"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["set"] != set)
            .cloned()
            .collect(),
        Some(_) => {
            println!(
                "longmemeval: the earlier coverage file is from another run; starting a new one"
            );
            Vec::new()
        }
        None => Vec::new(),
    };
    results.extend(rows.into_iter().map(|mut r| {
        r["set"] = serde_json::json!(set);
        r
    }));
    let sets: std::collections::BTreeSet<&str> =
        results.iter().filter_map(|r| r["set"].as_str()).collect();
    let mut strata: BTreeMap<&str, Vec<&serde_json::Value>> = BTreeMap::new();
    for r in &results {
        strata
            .entry(r["stratum"].as_str().unwrap_or("?"))
            .or_default()
            .push(r);
    }
    let per_type: serde_json::Map<String, serde_json::Value> = strata
        .iter()
        .map(|(k, v)| ((*k).to_owned(), coverage_tally(v.iter().copied())))
        .collect();
    let mut v = header.clone();
    v["sets"] = serde_json::json!(sets);
    v["all"] = coverage_tally(results.iter());
    v["per_type"] = serde_json::Value::Object(per_type);
    v["results"] = serde_json::json!(results);
    v
}

/// LongMemEval の問いの組を流し、結果を記録する (合否には使わない。版の間の比較は `cargo xtask lme-compare`)。
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a real llama-server and the LongMemEval data (cargo xtask longmemeval --data <path>)"]
async fn live_longmemeval_baseline() {
    // S の一部は、元のデータ (S) と定義が違う。ほかは開発の組の定義で確かめる (oracle)。
    let subset = if std::env::var("EVORAG_LME_SET").as_deref() == Ok("s") {
        s_subset().as_subset()
    } else {
        subset()
    };
    let plan = plan(&subset);
    let Some((path, entries)) = load_as(&subset, plan.file) else {
        eprintln!("longmemeval: set EVORAG_LONGMEMEVAL_DATA to the data file (skipped)");
        return;
    };
    let Some(servers) = Servers::from_env() else {
        eprintln!("longmemeval: set EVORAG_LIVE_LLM_URL to run (skipped)");
        return;
    };
    let ingest_only = std::env::var_os("EVORAG_LME_INGEST_ONLY").is_some();
    // 保存したデータ根の裏の処理を済ませ直して保存し直す (取り込みだけと組み合わせて使う)。
    let resave = std::env::var_os("EVORAG_LME_RESAVE").is_some();
    assert!(
        plan.open || ingest_only,
        "{} is sealed (opened = \"\" in {HOLDOUT_FILE}); set EVORAG_LME_INGEST_ONLY=1 to only ingest it",
        plan.name
    );
    let limit: Option<usize> = std::env::var("EVORAG_LONGMEMEVAL_LIMIT")
        .ok()
        .map(|v| v.parse().expect("EVORAG_LONGMEMEVAL_LIMIT is a number"));
    let selection = select_questions(&plan.ids, ids_from_env().as_deref(), limit)
        .unwrap_or_else(|e| panic!("{e} ({})", plan.file));
    let partial = selection.by.is_some();
    // 答える段の学習の構成 (09 §5.5 の (7))。取り込みは構成に依らない (保存したデータ根を使い回す)。
    let learning = learning_from_env();
    let settle_limit = std::env::var("EVORAG_LME_SETTLE_SECS")
        .ok()
        .map_or(SETTLE, |v| {
            Duration::from_secs(v.parse().expect("EVORAG_LME_SETTLE_SECS is a number"))
        });
    let roots = Roots::from_env();
    // 送る前に「入力が止まった」を知らせる (既定)。`EVORAG_LME_TYPING=0` で、応答の経路だけで想起する。
    let typing = std::env::var("EVORAG_LME_TYPING").map_or(true, |v| v != "0");
    // 想起の数値 (S-17 の 1・7)。`EVORAG_LME_TUNING="windows=1,floor=0.5,budget=800,..."`。
    let tuning = tuning_from_env();
    if let Some(t) = tuning {
        evorag_core::set_tuning(t);
    }
    let tag = std::env::var("EVORAG_LME_TAG").ok();
    let suffix = result_suffix(learning, tag.as_deref(), &selection);
    let by_id: HashMap<&str, &Entry> = entries
        .iter()
        .map(|e| (e.question_id.as_str(), e))
        .collect();
    eval::init_log();
    let chat = servers.chat_client();
    let models = eval::models(&servers).await;
    // 取り込みの結果を左右するもの (手順の版と、応答・埋め込み・リランカーのモデル)。
    let fingerprint = serde_json::json!({
        "write_path": WRITE_PATH,
        "chat": models["chat"]["model_fp"],
        "embed": models.get("embed").map(|m| m["model_fp"].clone()),
        "rerank": models.get("rerank").map(|m| m["model_fp"].clone()),
    });
    let config = |root: &Path, lang, clock| eval::config(root, lang, &servers, clock);
    let mut checks = Checks::default();
    let mut rows = Vec::new();
    let mut coverage_rows = Vec::new();
    let mut details = Vec::new();
    let started = Instant::now();
    for (stratum, id) in &selection.ids {
        let (stratum, id) = (stratum.as_str(), id.as_str());
        let e = by_id
            .get(id)
            .unwrap_or_else(|| panic!("{id} is not in {}", path.display()));
        let t0 = Instant::now();
        let dir = TempDir::new("live-lme");
        let saved = roots
            .as_ref()
            .and_then(|r| r.load(id, &fingerprint, dir.path()));
        let marker = if let Some(mut m) = saved {
            // 保存したデータ根の裏の処理を済ませ直して、保存し直す (`EVORAG_LME_RESAVE`)。済んだかの判定は
            // 待たせている手順を除くので、取り込みのときに GPU を取り合うと、抽出などが残ったまま保存されうる
            // (残りは開き直すたびに走り、答えの比べを揺らす)。
            if resave {
                let at = m["asked_at_ms"]
                    .as_i64()
                    .expect("the saved data root records when to ask");
                let core_clock: Arc<dyn Clock> =
                    Arc::new(ManualClock::new(Timestamp::from_millis(at)));
                let (core, mut rx, _) = Core::start(
                    config(dir.path(), PromptLanguage::En, core_clock),
                    chat.clone(),
                )
                .await
                .expect("the core starts against the live llama-server");
                core.settle().await;
                let settled = eval::settle(&core, settle_limit).await;
                let facts = eval::facts(&core, &mut rx).await;
                core.shutdown().await;
                m["settled"] = serde_json::json!(settled);
                m["facts"] = serde_json::json!(facts);
                m["resaved_seconds"] = serde_json::json!(t0.elapsed().as_secs_f64());
                if let Some(r) = &roots {
                    r.save(id, dir.path(), &m);
                }
            }
            m
        } else {
            let mut m = ingest(e, dir.path(), &config, &chat, &mut checks, settle_limit).await;
            m["fingerprint"] = fingerprint.clone();
            if let Some(r) = &roots {
                r.save(id, dir.path(), &m);
            }
            m
        };
        if ingest_only {
            println!(
                "{id} ({stratum}): ingested, settled {} in {:.0}s",
                marker["settled"],
                t0.elapsed().as_secs_f64()
            );
            rows.push(serde_json::json!({
                "id": id,
                "stratum": stratum,
                "settled": marker["settled"],
                "facts": marker["facts"].as_array().map_or(0, Vec::len),
                "ingest_seconds": marker["ingest_seconds"],
            }));
            continue;
        }
        // 根拠のターンの被覆率 (09 §5.3、記録だけ)。問いに答えさせる前のデータ根の単位で数える (封をした切片は
        // 取り込みだけなので数えない)。
        let mut coverage = coverage_of(dir.path(), &marker);
        coverage["id"] = serde_json::json!(id);
        coverage["stratum"] = serde_json::json!(stratum);
        coverage_rows.push(coverage);
        let at = marker["asked_at_ms"]
            .as_i64()
            .expect("the saved data root records when to ask");
        let core_clock: Arc<dyn Clock> = Arc::new(ManualClock::new(Timestamp::from_millis(at)));
        let mut cfg = config(dir.path(), PromptLanguage::En, core_clock);
        // 実際の使い方に合わせ、入力が止まったときの処理 (05 §4.5) を済ませてから送る。
        cfg.precompute = typing;
        if !learning {
            learning_off(&mut cfg);
        }
        let (core, mut rx, _) = Core::start(cfg, chat.clone())
            .await
            .expect("the core starts against the live llama-server");
        core.settle().await;
        let ready = eval::settle(&core, settle_limit).await;
        let timed = eval::ask_timed(&core, &mut rx, &e.question, ANSWER, typing).await;
        core.shutdown().await;
        let (response, sources, record, ttft, total) = match timed {
            Some(t) => (
                t.turn.text,
                t.turn.sources,
                eval::answer_record(dir.path(), t.turn.id),
                t.ttft.map(|d| d.as_secs_f64()),
                Some(t.total.as_secs_f64()),
            ),
            None => (String::new(), 0, serde_json::Value::Null, None, None),
        };
        let answer = e.answer_text();
        let (correct, recall) = score::judge(&answer, &response, stratum == ABSTENTION);
        let seconds = t0.elapsed().as_secs_f64();
        println!(
            "{id} ({stratum}): {} recall {recall:.2} in {seconds:.0}s | {}",
            if correct { "OK" } else { "NG" },
            response.replace('\n', " ")
        );
        rows.push(serde_json::json!({
            "id": id,
            "stratum": stratum,
            "correct": correct,
            "token_recall": recall,
            "gold_content_words": content_words(&answer),
            "sources": sources,
            "facts": marker["facts"].as_array().map_or(0, Vec::len),
            "settled": marker["settled"],
            "ready": ready,
            "sessions": marker["sessions"],
            "user_turns": marker["user_turns"],
            "assistant_turns": marker["assistant_turns"],
            "dropped_turns": marker["dropped_turns"],
            "merged_turns": marker["merged_turns"],
            "ttft_seconds": ttft,
            "answer_seconds": total,
            "answer": record,
            "seconds": seconds,
        }));
        details.push(serde_json::json!({
            "id": id,
            "question": e.question,
            "answer": answer,
            "response": response,
            "facts": marker["facts"],
        }));
    }
    let n = rows.len();
    let mut file = String::from("EVAL-longmemeval");
    if plan.name != "dev" {
        file.push('-');
        file.push_str(&plan.name);
    }
    file.push_str(&suffix);
    file.push_str(".json");
    if ingest_only {
        println!(
            "longmemeval: ingested {n} questions in {:.0}s",
            started.elapsed().as_secs_f64()
        );
        return;
    }
    let mut per: BTreeMap<&str, (usize, usize, f64)> = BTreeMap::new();
    for r in &rows {
        let s = r["stratum"].as_str().expect("a stratum");
        let p = per.entry(s).or_default();
        p.0 += 1;
        p.1 += usize::from(r["correct"] == true);
        p.2 += r["token_recall"].as_f64().unwrap_or(0.0);
    }
    let correct: usize = per.values().map(|p| p.1).sum();
    let recall: f64 = per.values().map(|p| p.2).sum();
    let ratio = |a: f64, b: usize| if b == 0 { 0.0 } else { a / b as f64 };
    let per_type: serde_json::Map<String, serde_json::Value> = per
        .iter()
        .map(|(k, (n, c, r))| {
            (
                (*k).to_owned(),
                serde_json::json!({
                    "questions": n,
                    "correct": c,
                    "accuracy": ratio(*c as f64, *n),
                    "mean_token_recall": ratio(*r, *n),
                }),
            )
        })
        .collect();
    // 判定の照合で解ける見込みの問い (abstention か、正解の内容語が SOLVABLE_WORDS 以下)。
    let solvable: Vec<&serde_json::Value> = rows
        .iter()
        .filter(|r| {
            r["stratum"] == ABSTENTION
                || r["gold_content_words"]
                    .as_u64()
                    .is_some_and(|w| w <= SOLVABLE_WORDS)
        })
        .collect();
    let solvable_correct = solvable.iter().filter(|r| r["correct"] == true).count();
    println!(
        "longmemeval ({}): {correct}/{n} correct ({:.3}) in {:.0}s",
        plan.name,
        ratio(correct as f64, n),
        started.elapsed().as_secs_f64()
    );
    let v = serde_json::json!({
        "id": "EVAL-longmemeval",
        "set": plan.name,
        "evorag": env!("CARGO_PKG_VERSION"),
        "date": eval::today(),
        "subset_file": plan.file,
        "subset_ids_sha256": plan.ids_sha256,
        "source": subset.source,
        "source_sha256": subset.source_sha256,
        "license": subset.license,
        "partial": partial,
        "selected_by": selection.by,
        "selected_ids": selection.by.map(|_| selection.ids.iter().map(|(_, i)| i.as_str()).collect::<Vec<_>>()),
        "set_size": plan.ids.len(),
        "learning": if learning { "on" } else { "off" },
        "typing": typing,
        "tuning": tuning.map(|t| format!("{t:?}")),
        "setup": servers.setup(),
        "models": models,
        "root_format": eval::ROOT_FORMAT_NAME,
        "write_path": WRITE_PATH,
        "ingest": "haystack turns (user and assistant, as in the data) written through the store's write path at the session dates into a new v0.5 root; segments, ledgers, the derivation (units), keys and embeddings by evorag's own sleep-time steps",
        "judge": "deterministic: NFKC + lowercase word tokens (number words to digits); correct if the gold answer's word sequence appears in the response or all its content words do; _abs: an abstention marker. Not comparable with the official GPT-4o judge",
        "questions": n,
        "correct": correct,
        "accuracy": ratio(correct as f64, n),
        "mean_token_recall": ratio(recall, n),
        "solvable_words": SOLVABLE_WORDS,
        "solvable_questions": solvable.len(),
        "solvable_correct": solvable_correct,
        "solvable_accuracy": ratio(solvable_correct as f64, solvable.len()),
        "per_type": per_type,
        "seconds": started.elapsed().as_secs_f64(),
        "results": rows,
    });
    eval::write_json(&eval::out_dir().join(&file), &v);
    eval::write_json(
        &PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(file.replace(".json", ".details.json")),
        &serde_json::json!({ "id": "EVAL-longmemeval", "set": plan.name, "details": details }),
    );
    // 根拠のターンの被覆率 (09 §5.3、記録だけ)。保留の切片 (タグなし・全問・学習を入れた構成) は `EVAL-coverage.json`
    // に切片ごとに並べて、開けた切片の累積にする。ほかの組・タグ付き・一部だけ・学習を切った構成の流しは
    // `EVAL-coverage-<組><結果のファイルと同じ足し>.json`。
    let cumulative = plan.name.starts_with("holdout-") && suffix.is_empty() && !partial;
    let cov_name = if cumulative {
        "EVAL-coverage.json".to_owned()
    } else {
        format!("EVAL-coverage-{}{suffix}.json", plan.name)
    };
    let cov_path = eval::out_dir().join(&cov_name);
    let prev: Option<serde_json::Value> = if cumulative {
        std::fs::read(&cov_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
    } else {
        None
    };
    let header = serde_json::json!({
        "id": "EVAL-coverage",
        "evorag": env!("CARGO_PKG_VERSION"),
        "date": eval::today(),
        "root_format": eval::ROOT_FORMAT_NAME,
        "write_path": WRITE_PATH,
        "subset_file": plan.file,
        "source": subset.source,
        "source_sha256": subset.source_sha256,
        "partial": partial,
        "setup": servers.setup(),
        "models": models,
        "definition": "per question: user turns with has_answer in the data (merged turns count once), and those that some unit (any layer, attribute, state) has in its anchors, counted in the data root before the question is asked; assistant turns with has_answer are counted apart (units are not made from answers). coverage = covered / evidence user turns, summed over the questions",
    });
    let cov = coverage_file(prev.as_ref(), &header, &plan.name, coverage_rows);
    println!(
        "longmemeval ({}): evidence turn coverage {}/{} (sets {})",
        plan.name, cov["all"]["covered_user_turns"], cov["all"]["evidence_user_turns"], cov["sets"]
    );
    eval::write_json(&cov_path, &cov);
}

/// 一部の定義が、データから選び直したものと一致する (データを置いたときだけ。サーバは要らない)。
#[test]
#[ignore = "needs the LongMemEval data (EVORAG_LONGMEMEVAL_DATA)"]
fn longmemeval_subset_matches_the_data() {
    let subset = subset();
    let Some((_, entries)) = load(&subset) else {
        eprintln!("longmemeval: set EVORAG_LONGMEMEVAL_DATA to the data file (skipped)");
        return;
    };
    let chosen = select(&subset, &entries);
    assert_eq!(chosen.len(), subset.stratum.len(), "strata: {chosen:?}");
    for s in &subset.stratum {
        let (pool, ids) = chosen
            .get(&s.name)
            .unwrap_or_else(|| panic!("no stratum {}", s.name));
        assert_eq!(*pool, s.pool, "{}: pool", s.name);
        assert_eq!(ids, &s.ids, "{}: chosen ids", s.name);
    }
    for (_, id) in subset.ids() {
        let e = entries
            .iter()
            .find(|e| e.question_id == id)
            .expect("the id is in the data");
        let (sessions, _) = sessions_of(e);
        assert!(!sessions.is_empty(), "{id}: no session");
        assert!(
            parse_date(&e.question_date).is_some(),
            "{id}: question date"
        );
    }
}

/// 保留の問いの定義が、データから選び直したものと一致する (データを置いたときだけ。サーバは要らない)。
#[test]
#[ignore = "needs the LongMemEval data (EVORAG_LONGMEMEVAL_DATA)"]
fn longmemeval_holdout_matches_the_data() {
    let dev = subset();
    let Some((_, entries)) = load(&dev) else {
        eprintln!("longmemeval: set EVORAG_LONGMEMEVAL_DATA to the data file (skipped)");
        return;
    };
    let h = holdout();
    let split = split_holdout(&h, &dev, &entries);
    assert_eq!(split.len(), h.slice.len());
    for ((name, chosen), s) in split.iter().zip(&h.slice) {
        assert_eq!(name, &s.name);
        let listed: BTreeMap<String, Vec<String>> = s
            .stratum
            .iter()
            .map(|st| (st.name.clone(), st.ids.clone()))
            .collect();
        let chosen: BTreeMap<String, Vec<String>> = chosen
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        assert_eq!(&chosen, &listed, "slice {name}");
    }
}

/// 保留の問いの定義の形 (サーバもデータも要らない)。
#[test]
fn the_longmemeval_holdout_is_well_formed() {
    let dev = subset();
    let h = holdout();
    assert_eq!(h.source_sha256, dev.source_sha256);
    assert_eq!(h.source, dev.source);
    assert_eq!(h.excluded_subset, SUBSET_FILE);
    assert_eq!(h.excluded_types, dev.excluded_types);
    assert!(!h.seed.is_empty() && h.seed != dev.seed);
    assert!(!h.source_url.is_empty() && !h.license.is_empty());
    let dev_ids: std::collections::HashSet<&str> = dev.ids().map(|(_, i)| i).collect();
    let mut seen = std::collections::BTreeSet::new();
    for s in &h.slice {
        let n: usize = s.stratum.iter().map(|st| st.ids.len()).sum();
        assert_eq!(n, s.size, "slice {}: size", s.name);
        for st in &s.stratum {
            assert_eq!(st.ids.len(), st.quota, "{}/{}: quota", s.name, st.name);
            for id in &st.ids {
                assert!(seen.insert(id.as_str()), "{id}: listed twice");
                assert!(!dev_ids.contains(id.as_str()), "{id}: in the dev subset");
                assert_eq!(
                    id.ends_with("_abs"),
                    st.name == ABSTENTION,
                    "{id} in {}",
                    st.name
                );
            }
        }
    }
    // 切片は前から順に開ける (開けた切片の累積で判定するため)。
    let opened: Vec<bool> = h.slice.iter().map(|s| !s.opened.is_empty()).collect();
    assert!(
        opened.windows(2).all(|w| w[0] || !w[1]),
        "slices open in order: {opened:?}"
    );
}

#[test]
fn holdout_quotas_follow_the_largest_remainder() {
    let counts: BTreeMap<String, usize> = [("a", 5), ("b", 3), ("c", 2)]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
    let q = quotas(4, &counts);
    assert_eq!(q.values().sum::<usize>(), 4);
    assert_eq!((q["a"], q["b"], q["c"]), (2, 1, 1));
}

/// S の一部の定義の形 (サーバもデータも要らない)。
#[test]
fn the_longmemeval_s_subset_is_well_formed() {
    let dev = subset();
    let s = s_subset();
    assert_eq!(s.excluded_subset, SUBSET_FILE);
    assert_eq!(s.excluded_types, dev.excluded_types);
    assert_ne!(s.source_sha256, dev.source_sha256);
    let dev_ids: std::collections::HashSet<&str> = dev.ids().map(|(_, i)| i).collect();
    let mut seen = std::collections::BTreeSet::new();
    for st in &s.stratum {
        assert_eq!(st.ids.len(), st.quota, "{}", st.name);
        for id in &st.ids {
            assert!(seen.insert(id.as_str()), "{id} listed twice");
            assert!(!dev_ids.contains(id.as_str()), "{id} is in the dev subset");
            assert_eq!(id.ends_with("_abs"), st.name == ABSTENTION, "{id}");
        }
    }
    assert_eq!(seen.len(), 30);
}

/// S の一部の定義が、データから選び直したものと一致する (S のデータを置いたときだけ)。
#[test]
#[ignore = "needs the LongMemEval S data (EVORAG_LONGMEMEVAL_DATA)"]
fn longmemeval_s_subset_matches_the_data() {
    let s = s_subset();
    let Some((_, entries)) = load_as(&s.as_subset(), S_FILE) else {
        eprintln!("longmemeval: set EVORAG_LONGMEMEVAL_DATA to the S data file (skipped)");
        return;
    };
    let dev = subset();
    let dev_ids: std::collections::HashSet<&str> = dev.ids().map(|(_, i)| i).collect();
    for st in &s.stratum {
        let mut pool: Vec<(String, &str)> = entries
            .iter()
            .filter(|e| !s.excluded_types.contains(&e.question_type))
            .filter(|e| !dev_ids.contains(e.question_id.as_str()))
            .filter(|e| e.stratum() == st.name)
            .map(|e| {
                let key = hex(&Sha256::digest(
                    format!("{}:{}", s.seed, e.question_id).as_bytes(),
                ));
                (key, e.question_id.as_str())
            })
            .collect();
        assert_eq!(pool.len(), st.pool, "{}: pool", st.name);
        pool.sort();
        let chosen: Vec<&str> = pool.iter().take(st.quota).map(|(_, i)| *i).collect();
        assert_eq!(chosen, st.ids, "{}", st.name);
    }
}

/// 一部の定義の形 (サーバもデータも要らない)。
#[test]
fn the_longmemeval_subset_is_well_formed() {
    let s = subset();
    assert_eq!(s.source_sha256.len(), 64);
    assert!(s.source_sha256.chars().all(|c| c.is_ascii_hexdigit()));
    let mut seen = std::collections::BTreeSet::new();
    for st in &s.stratum {
        assert_eq!(st.ids.len(), st.quota, "{}: quota", st.name);
        assert!(st.quota <= st.pool, "{}: quota over pool", st.name);
        for id in &st.ids {
            assert!(seen.insert(id.as_str()), "{id}: listed twice");
            assert_eq!(
                id.ends_with("_abs"),
                st.name == ABSTENTION,
                "{id} in {}",
                st.name
            );
        }
        assert!(
            !s.excluded_types.contains(&st.name),
            "{}: excluded type has a stratum",
            st.name
        );
    }
    assert_eq!(seen.len(), s.size, "subset size");
    assert_eq!(s.ids_sha256().len(), 64);
}

#[test]
fn the_longmemeval_judge_is_deterministic() {
    use score::judge as j;
    assert!(j("Golden Retriever", "Your dog is a golden retriever.", false).0);
    assert!(j("Five", "You have finished 5 issues so far.", false).0);
    assert!(j("$65", "In total you spent 65 dollars.", false).0);
    assert!(
        j(
            "17 days ago. 18 days (including the last day) is also acceptable.",
            "That was 18 days ago.",
            false
        )
        .0
    );
    let (ok, recall) = j(
        "GPS system not functioning correctly",
        "The GPS system was not working.",
        false,
    );
    assert!(!ok);
    assert!((recall - 0.6).abs() < 1e-9, "recall {recall}");
    assert!(!j("Doc Martin", "I am not sure.", false).0);
    assert!(j("x", "You did not mention a 30-gallon tank.", true).0);
    assert!(!j("x", "There are 12 fish.", true).0);
    assert_eq!(
        score::keys("6 days. 7 days (including the last day) is also acceptable."),
        vec!["6 days".to_owned(), "7 days".to_owned()]
    );
}

#[test]
fn longmemeval_dates_are_read_in_order() {
    let a = parse_date("2023/05/20 (Sat) 02:21").expect("a date");
    let b = parse_date("2023/05/20 (Sat) 14:05").expect("a date");
    let c = parse_date("2024/01/02 (Tue) 00:00").expect("a date");
    assert!(a < b && b < c);
    assert_eq!(b.as_millis() - a.as_millis(), (11 * 60 + 44) * 60 * 1000);
    assert!(parse_date("2023-05-20 02:21").is_none());
    assert!(parse_date("2023/13/20 (Sat) 02:21").is_none());
}

#[test]
fn longmemeval_sessions_alternate_from_the_user() {
    let e: Entry = serde_json::from_value(serde_json::json!({
        "question_id": "q1",
        "question_type": "multi-session",
        "question": "?",
        "answer": 3,
        "question_date": "2023/05/21 (Sun) 10:00",
        "haystack_dates": ["2023/05/20 (Sat) 12:00", "2023/05/19 (Fri) 12:00"],
        "haystack_session_ids": ["b", "a"],
        "haystack_sessions": [
            [{"role": "user", "content": "later"}],
            [
                {"role": "assistant", "content": "hello"},
                {"role": "user", "content": "one"},
                {"role": "user", "content": "two", "has_answer": true},
                {"role": "assistant", "content": "ok"}
            ]
        ],
        "answer_session_ids": ["a"]
    }))
    .expect("an entry");
    assert_eq!(e.answer_text(), "3");
    let (s, n) = sessions_of(&e);
    assert_eq!(s.len(), 2);
    assert_eq!(
        s[0].turns,
        vec![
            (Speaker::User, "one\n\ntwo".to_owned()),
            (Speaker::Assistant, "ok".to_owned())
        ]
    );
    assert_eq!(s[1].turns, vec![(Speaker::User, "later".to_owned())]);
    assert!(s[0].start < s[1].start);
    assert_eq!((n.dropped, n.merged, n.user_turns), (1, 1, 2));
}

/// 根拠の印 (`has_answer`) は、書くターンの並びに沿って写す: つないだ発話は、どれかに印があれば根拠のターン、
/// 書かなかったセッションの頭の応答の印は別に数える。
///
/// verifies: 09 §5.3 (根拠のターンの被覆率: `has_answer` の付いた利用者のターンと応答のターン)
#[test]
fn evidence_marks_follow_the_written_turns() {
    let e: Entry = serde_json::from_value(serde_json::json!({
        "question_id": "q2",
        "question_type": "single-session-user",
        "question": "?",
        "answer": "x",
        "question_date": "2023/05/21 (Sun) 10:00",
        "haystack_dates": ["2023/05/20 (Sat) 12:00", "2023/05/19 (Fri) 12:00"],
        "haystack_sessions": [
            [
                {"role": "user", "content": "later"},
                {"role": "assistant", "content": "noted", "has_answer": true}
            ],
            [
                {"role": "assistant", "content": "hello", "has_answer": true},
                {"role": "user", "content": "one", "has_answer": true},
                {"role": "user", "content": "two"},
                {"role": "assistant", "content": "ok"},
                {"role": "user", "content": "three"}
            ]
        ]
    }))
    .expect("an entry");
    let (s, n) = sessions_of(&e);
    assert_eq!(s.len(), 2);
    // 日時の順: 05/19 のセッションが先。
    assert_eq!(s[0].turns[0], (Speaker::User, "one\n\ntwo".to_owned()));
    assert_eq!(
        n.evidence,
        vec![vec![true, false, false], vec![false, true]]
    );
    assert_eq!(n.dropped_evidence, 1);
}

/// 被覆の数え方: 根拠のターンのうち、そのターンを `anchors` に持つ単位 (層・属性・状態を問わない) が 1 つ以上
/// あるものを数える。
///
/// verifies: 09 §5.3 (根拠のターンの被覆率の分子)
#[test]
fn covered_turns_are_those_anchored_by_some_unit() {
    use evorag_memory::{Anchor, AnchorKind, UnitBody, UnitLayer, UnitState, UnitTense};
    use evorag_types::Id;
    let t = |n: u8| Id::from_bytes([n; 16]);
    let unit = |layer, free, anchors: &[u8]| UnitBody {
        layer,
        entity: "self".into(),
        aspect: "residence".into(),
        free,
        value: "Portland".into(),
        vk: "0".repeat(64),
        norm: 1,
        when: None,
        tense: UnitTense::Current,
        state: (layer == UnitLayer::World).then_some(UnitState::Superseded),
        against: None,
        by: None,
        state_at: None,
        private: true,
        pinned: false,
        anchors: anchors
            .iter()
            .map(|n| Anchor {
                turn: t(*n),
                rev: 0,
                start: 0,
                end: 1,
                s_start: 0,
                s_end: 1,
                kind: AnchorKind::Said,
                when: None,
            })
            .collect(),
    };
    let units = [
        unit(UnitLayer::World, false, &[1, 2]),
        unit(UnitLayer::Episode, false, &[4]),
        unit(UnitLayer::World, true, &[2]),
    ];
    assert_eq!(covered_turns(&[t(1), t(3), t(4), t(5)], &units), 2);
    assert_eq!(covered_turns(&[], &units), 0);
    assert_eq!(covered_turns(&[t(1)], &[]), 0);
}

/// 被覆率の記録 (`EVAL-coverage.json`): 問いの種類ごとと全体を、ターンの和で数える。同じ版・取り込みの手順・
/// 元のデータ・モデルの前の記録があれば、ほかの切片の行を残して並べ (開けた切片の累積)、同じ切片の行は置き換える。
/// 違う流しの記録は捨てる。
///
/// verifies: 09 §5.3 (根拠のターンの被覆率: 問いの種類ごとと全体、開けた切片の累積、`EVAL-coverage.json`)
#[test]
fn the_coverage_file_sums_turns_and_accumulates_slices() {
    let row = |id: &str, stratum: &str, ev: u64, cov: u64, asst: u64| {
        serde_json::json!({
            "id": id, "stratum": stratum, "evidence_user_turns": ev, "covered_user_turns": cov,
            "evidence_assistant_turns": asst, "dropped_evidence_turns": 0, "units": 3,
        })
    };
    let header = serde_json::json!({
        "id": "EVAL-coverage", "evorag": "0.5.0", "write_path": WRITE_PATH,
        "source_sha256": "ab", "models": {"chat": {"model_fp": "x"}},
    });
    let a = coverage_file(
        None,
        &header,
        "holdout-A",
        vec![
            row("q1", "multi-session", 3, 2, 1),
            row("q2", "multi-session", 1, 1, 0),
            row("q3", "abstention", 0, 0, 0),
        ],
    );
    assert_eq!(a["sets"], serde_json::json!(["holdout-A"]));
    assert_eq!(a["all"]["questions"], 3);
    assert_eq!(a["all"]["questions_with_evidence"], 2);
    assert_eq!(a["all"]["evidence_user_turns"], 4);
    assert_eq!(a["all"]["covered_user_turns"], 3);
    assert_eq!(a["all"]["coverage"], 0.75);
    assert_eq!(a["all"]["evidence_assistant_turns"], 1);
    assert_eq!(a["per_type"]["multi-session"]["coverage"], 0.75);
    assert_eq!(
        a["per_type"]["abstention"]["coverage"],
        serde_json::Value::Null
    );
    assert!(
        a["results"]
            .as_array()
            .expect("rows")
            .iter()
            .all(|r| r["set"] == "holdout-A")
    );

    // 切片 B を足す (A の行は残る)。A を流し直すと A の行だけを置き換える。
    let ab = coverage_file(
        Some(&a),
        &header,
        "holdout-B",
        vec![row("q4", "temporal-reasoning", 4, 1, 2)],
    );
    assert_eq!(ab["sets"], serde_json::json!(["holdout-A", "holdout-B"]));
    assert_eq!(ab["all"]["questions"], 4);
    assert_eq!(ab["all"]["evidence_user_turns"], 8);
    assert_eq!(ab["all"]["covered_user_turns"], 4);
    assert_eq!(ab["all"]["coverage"], 0.5);
    let again = coverage_file(
        Some(&ab),
        &header,
        "holdout-A",
        vec![row("q1", "multi-session", 3, 3, 1)],
    );
    assert_eq!(again["all"]["questions"], 2);
    assert_eq!(again["all"]["covered_user_turns"], 4);

    // ほかの版の記録は使わない。
    let mut other = header.clone();
    other["evorag"] = serde_json::json!("0.5.1");
    let fresh = coverage_file(
        Some(&ab),
        &other,
        "holdout-B",
        vec![row("q4", "temporal-reasoning", 4, 1, 2)],
    );
    assert_eq!(fresh["sets"], serde_json::json!(["holdout-B"]));
    assert_eq!(fresh["all"]["questions"], 1);
}

/// 取り込みが v0.5 の根で動き、根拠のターンの被覆を数える (サーバなし。llama-server は記録の再生で置き換える):
/// 区切りの呼び出しの答えの単位が根拠に持つ利用者のターンだけが覆われ、根拠の印の付いた応答のターンは別に数える。
///
/// verifies: 09 §5.3 (保留の問いを v0.5 の根で取り込む・根拠のターンの被覆率), 09 §5.2 (LongMemEval の流し方)
#[tokio::test(flavor = "multi_thread")]
async fn ingest_on_a_v05_root_counts_the_covered_evidence_turns() {
    let e: Entry = serde_json::from_value(serde_json::json!({
        "question_id": "q3",
        "question_type": "single-session-user",
        "question": "Where do I live?",
        "answer": "Portland",
        "question_date": "2023/05/22 (Mon) 10:00",
        "haystack_dates": ["2023/05/20 (Sat) 12:00"],
        "haystack_sessions": [[
            {"role": "user", "content": "I live in Portland.", "has_answer": true},
            {"role": "assistant", "content": "Portland is a nice city."},
            {"role": "user", "content": "My sister plays the violin.", "has_answer": true},
            {"role": "assistant", "content": "That sounds lovely.", "has_answer": true}
        ]]
    }))
    .expect("an entry");
    let b2 = r#"{"keys": ["Portland home"], "units": [{"s": 1, "l": "world", "e": "self", "a": "residence", "v": "Portland", "m": "fact", "tn": "current", "old": "", "when": ""}], "corrections": []}"#;
    let fake = Arc::new(eval::FakeServer::new(b2, "You live in Portland."));
    let chat: Arc<dyn evorag_llm::LlmClient> = fake.clone();
    let mut checks = Checks::default();
    checks.add_probe(eval::FakeServer::probe());
    let dir = TempDir::new("lme-ingest");
    let marker = ingest(
        &e,
        dir.path(),
        &eval::FakeServer::config,
        &chat,
        &mut checks,
        Duration::from_secs(60),
    )
    .await;
    assert!(fake.calls().0 >= 1, "the segment was called: {marker}");
    assert_eq!(marker["settled"], true, "{marker}");
    assert_eq!(marker["root_format"], "0.5");
    assert_eq!(
        marker["facts"],
        serde_json::json!(["self/residence=Portland (Live, Current)"]),
        "{marker}"
    );
    assert_eq!(
        marker["evidence_user_turns"].as_array().map(Vec::len),
        Some(2)
    );
    let c = coverage_of(dir.path(), &marker);
    assert_eq!(c["evidence_user_turns"], 2, "{c}");
    assert_eq!(c["covered_user_turns"], 1, "{c}");
    assert_eq!(c["evidence_assistant_turns"], 1, "{c}");
    assert_eq!(c["dropped_evidence_turns"], 0, "{c}");
}

/// 問いの ID で絞ると、組の順のまま、その問いだけを流す。組に無い・重なった・空の ID の並びは断り、`--limit` は
/// 絞った後の先頭から数える。
///
/// verifies: 09 §5.5 (保留の問いと S の一部を分けて流す道具)
#[test]
fn questions_are_selected_by_id_in_the_set_order() {
    let all: Vec<(String, String)> = [("a", "q1"), ("a", "q2"), ("b", "q3"), ("b", "q4")]
        .iter()
        .map(|(s, i)| ((*s).to_owned(), (*i).to_owned()))
        .collect();
    let ids = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let whole = select_questions(&all, None, None).expect("the whole set");
    assert_eq!((whole.ids.len(), whole.by, whole.ids_sha8), (4, None, None));

    let some = select_questions(&all, Some(&ids(&["q4", "q2"])), None).expect("two questions");
    assert_eq!(
        some.ids,
        vec![
            ("a".to_owned(), "q2".to_owned()),
            ("b".to_owned(), "q4".to_owned())
        ]
    );
    assert_eq!(some.by, Some("ids"));
    let sha8 = some.ids_sha8.clone().expect("the id hash");
    assert_eq!(sha8.len(), 8);
    // 並びの順に依らず、組の順で同じ名前になる。
    let again = select_questions(&all, Some(&ids(&["q2", "q4"])), None).expect("the same");
    assert_eq!(again, some);

    let limited = select_questions(&all, Some(&ids(&["q4", "q2", "q1"])), Some(2)).expect("limit");
    assert_eq!(limited.ids.len(), 2);
    assert_eq!(limited.by, Some("limit"));
    assert_eq!(
        select_questions(&all, None, Some(9))
            .expect("a large limit")
            .by,
        None
    );
    // 組の全部の ID を並べたのは、組の全部と同じ。
    let every = select_questions(&all, Some(&ids(&["q1", "q2", "q3", "q4"])), None).expect("all");
    assert_eq!(every.by, None);

    assert!(select_questions(&all, Some(&ids(&["q9"])), None).is_err());
    assert!(select_questions(&all, Some(&ids(&["q1", "q1"])), None).is_err());
    assert!(select_questions(&all, Some(&[]), None).is_err());
}

/// 結果のファイルの名前で、学習を切った構成と、ID で絞った流しを見分けられる。
///
/// verifies: 09 §5.5 の (7) (学習を切った構成の結果を、学習を入れた構成の結果と別に残す)
#[test]
fn result_names_tell_the_learning_configuration_and_the_selection() {
    let all: Vec<(String, String)> = vec![("a".into(), "q1".into()), ("a".into(), "q2".into())];
    let whole = select_questions(&all, None, None).expect("the whole set");
    let one = select_questions(&all, Some(&["q2".to_owned()]), None).expect("one question");
    let h = one.ids_sha8.clone().expect("the id hash");
    assert_eq!(result_suffix(true, None, &whole), "");
    assert_eq!(result_suffix(false, None, &whole), "-learning-off");
    assert_eq!(result_suffix(true, None, &one), format!("-ids-{h}"));
    assert_eq!(
        result_suffix(false, None, &one),
        format!("-learning-off-ids-{h}")
    );
    assert_eq!(result_suffix(false, Some("x"), &one), "-learning-off-x");
}

/// 学習を切った構成は、設定の `learning.enabled = false` と同じスイッチ (学習の輪の段をまとめて切り、
/// `learning.pair_priority`・`learning.alias_keys` も切る。`memory.priority` は残す)。
///
/// verifies: 09 §5.5 の (7), 07 §4.2 (`learning.enabled = false` は `learning.*` をまとめて切る)
#[test]
fn learning_off_matches_the_learning_enabled_false_setting() {
    let servers = Servers {
        chat: "http://127.0.0.1:9".into(),
        api_key: None,
        aux: None,
    };
    let dir = TempDir::new("lme-learning-off");
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(Timestamp::from_millis(0)));
    let mut cfg = eval::config(dir.path(), PromptLanguage::En, &servers, clock);
    assert!(cfg.memory.learning.enabled && cfg.memory.switches.alias_keys);
    learning_off(&mut cfg);
    assert!(!cfg.memory.learning.enabled);
    assert_eq!(
        cfg.memory.switches,
        evorag_core::PrioritySwitches {
            priority: true,
            pair_priority: false,
            alias_keys: false,
        }
    );
}

/// 列挙用のしきい値の較正の結果も、往復のしきい値と同じく、同じサーバなら次のデータ根に持ち越す (サーバなし。
/// リランカーは記録の再生で置き換える): 次の根では、リランカーに較正の要求を出さず、持ち越した記録を使う。
///
/// verifies: 09 §5.2 (点検と較正の結果は、同じサーバなら次の事例のデータ根に持ち越してよい), 05 §3.7
#[tokio::test(flavor = "multi_thread")]
async fn the_enumeration_threshold_is_carried_to_the_next_data_root() {
    let rerank = || {
        Arc::new(
            evorag_llm::replay::ReplayClient::from_json(
                r#"{
                  "props": {"build_info": "b1-test", "model_path": "/m/rr.gguf", "total_slots": 4,
                            "default_generation_settings": {"n_ctx": 8192}},
                  "models": {"data": [{"id": "rr", "meta": {"n_params": 5, "size": 6, "n_vocab": 7}}]},
                  "rerank": true
                }"#,
            )
            .expect("a reranker cassette"),
        )
    };
    let fake = Arc::new(eval::FakeServer::new(
        r#"{"keys": [], "units": [], "corrections": []}"#,
        "ok",
    ));
    let chat: Arc<dyn evorag_llm::LlmClient> = fake;
    let start = |root: &Path, rr: Arc<evorag_llm::replay::ReplayClient>| {
        let clock: Arc<dyn Clock> =
            Arc::new(ManualClock::new(Timestamp::from_millis(1_762_650_000_000)));
        let mut cfg = eval::FakeServer::config(root, PromptLanguage::En, clock);
        cfg.rerank = Some(rr as Arc<dyn evorag_llm::LlmClient>);
        cfg.probe_models = true;
        Core::start(cfg, chat.clone())
    };
    let mut checks = Checks::default();
    checks.add_probe(eval::FakeServer::probe());

    let first = TempDir::new("lme-carry-1");
    checks.seed(first.path());
    let rr = rerank();
    let (core, _rx, _) = start(first.path(), rr.clone()).await.expect("starts");
    core.settle_calibration().await;
    checks.capture(&core);
    core.shutdown().await;
    assert!(rr.aux_calls().1 > 0, "the first root is calibrated");
    let carried = checks
        .enum_threshold()
        .cloned()
        .expect("the enumeration threshold is captured");
    assert_eq!(carried.target, evorag_memory::TARGET_UNIT);

    let second = TempDir::new("lme-carry-2");
    checks.seed(second.path());
    let again = rerank();
    let (core, _rx, _) = start(second.path(), again.clone()).await.expect("starts");
    core.settle_calibration().await;
    assert_eq!(again.aux_calls().1, 0, "no calibration on the next root");
    assert_eq!(core.enum_threshold(), Some(carried));
    assert!(core.threshold().is_some());
    core.shutdown().await;
}
