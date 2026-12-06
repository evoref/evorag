//! v0.5 のメモリの回帰ケース (`tests/memory-cases/v0.5/*.toml`、書式は同じ場所の README.md) のうち、コアの経路が要る
//! 事例 (`stage = "M5.4"`) を、コアの命令とイベントで走らせる走らせる側 (09 §3.5.2)。会話はすべて架空 (11 §9.7)。
//!
//! - **種を書く**: ターンの段は、コアを閉じている間に v0.5 の根へ書く (`seed.rs`。時刻は事例の `at`)。台帳の段は、
//!   その区切りの B2 の出力を偽の llama-server (`server.rs`、09 §3.3) に積み、裏の処理を 1 回流して、コアの経路
//!   (区切りを決め、B2 を呼び、書く前の確かめと掃除を通して台帳を書く、04 §2・§4・§5.2.1) で台帳を書かせる。書いた
//!   台帳を事例の名前に結び、区切りの往復が事例の `segment` の段と同じことを確かめる。末尾を開いたままの区切り
//!   (`closed = false`) の後は、区切りが閉じる時刻まで時計を進めない。
//! - **呼び出しの途中** (`call`): 偽のサーバが、続くその区切りの台帳の段の出力を途中まで流して待ち、飛ばしたまま
//!   次の段へ進む。続くその区切りの台帳の段は、答えを積み直さず、止めた呼び出しが書いた台帳 (か、書かなかったこと)
//!   を名前に結ぶ。
//! - **操作**: 忘れるは単位の一覧から行を選び、見本 (`PreviewUnitForget`) の計画のハッシュを添えて実行する
//!   (`ForgetUnit`、04 §7.1)。`derive`・`jobs`・`sleep` は裏の処理を流す。`select` は memory の役割のモデルの記録を
//!   付け替える (06 §3.2)。`quarantine`・`backup` はコアを閉じて書く。`export` はコアを閉じて、`evorag export` と
//!   同じ関数で書き出す (03 §11)。`private`・`private_off`・`accept`・`revert`・`unblock` は単位への操作の命令
//!   (`SetUnitPrivate`・`UnsetUnitPrivate`・`AcceptUnit`・`RevertUnit`・`UnblockUnit`) で行う (`revert` の行は置き換えの
//!   履歴から、`unblock` の指示は名前を付けた忘れるの段が足した指示を忘れた単位の一覧から引く)。`delete_session` は、
//!   削除の後に裏の処理を 1 回流す (全件の導き直しは次の導出、04 §7.1)。細工 (`tamper`) はコアを閉じて本文を書き換える。
//!   コアに口の無い段 (`dict`・`rules`) は、[`SKIPPED_FIELDS`] の `op.<kind>` に挙げ、そこで事例を打ち切る。
//! - **言語** (`lang`): データ根のプロンプトの言語を事例の `lang` にする。
//! - **取り込み** (`import_v04`): 事例に取り込みの段があれば、データ根を一時のフォルダの `evorag` に置き、外の退避の
//!   置き場所 (`storage.backup_dir`) を同じフォルダの `backups` にする。取り込みの前の段は v0.4 の根 (v0.4.0 として
//!   開いた形式の版 `0.3` の根) に書き、v0.4 の事実の表を書き、v0.4 の日次の退避を外の置き場所に作ってから、
//!   `evorag import-v04` と同じ関数 (`import_and_swap`) で取り込んで入れ替える (03 §12.4)。古い根の処分
//!   (`dispose_old_root`) はコアの命令 (`DisposeOldRoot`、03 §10.2 と同じ関数) で行う。`changed = true` は、コアを
//!   閉じて古い根を v0.4.0 として開き、会話を 1 つ足す (取り込みの後に v0.4 で使った)。`changed = "opened"` は、
//!   古い根を v0.4.0 として開いて何も書かずに閉じ、v0.4 の日次の退避を 1 つ足す (v0.4.0 で開いて閉じたときと同じく、
//!   DB と退避のファイルが変わり、ジャーナルは変わらない。v0.4.0 と同じエンジン 03ad9ac で見た変わり方を模す)。
//!   `changed = "broken"` は、古い根の DB を壊す。
//!   `confirm = true` は、照会 (`ShowOldRoot`) で足した様子を受け取り、それを `discard_added` に添えて処分する
//!   (画面の重ねた確かめの後と同じ)。取り込みの事例の `restart` は、
//!   通常の起動と同じく、先に止まった取り込みを扱い (`resume_on_startup`)、v0.4 の根のままならコアを起動しない。
//! - **reset** (`reset`): 事例に `reset` の段があれば、データ根を一時のフォルダの `evorag` に、外の退避の置き場所を
//!   `backups` に置き、最初の `reset` の段で、根の外の物 (この根の日次の退避・ほかの根とその退避・利用者のファイル・
//!   設定と状態のフォルダ) を置いてから、`evorag reset --yes` と同じ関数 (`reset::prepare` と `Prepared::run`) で消す
//!   (03 §10.2)。reset の後と取り込みの前の期待は、コアを起動せずに、フォルダの外から見る項目だけを比べる。
//! - **呼び出し** (`call`) の後に、その区切りの台帳の段までに期待の段しか無ければ、その時点で台帳の段の出力を返す。
//!   続く台帳の段が無ければ、出力の無い答えを返して要求だけを記録する (`b2_request`)。
//! - **期待**: README の項目のうち、書いた項目を比べる。比べない項目は [`SKIPPED_FIELDS`] に理由と並べる。
//! - **全件に当てること** (README の「走らせる側が全件に当てること」): 忘れる・private・削除の操作から次の期待までに
//!   B2 の要求が出ないことと、忘れるのある事例は最後に起動し直しても記録が変わらないこと (冪等、04 §7.2) を確かめる。
//!   到着の順を乱した導出は [`SKIPPED_FIELDS`] の `order` を見る。
//! - **観測の点** (`events`・`events_absent`・`prefetch_used`): コアの試験の口 (`Core::record_points`) で、操作の中で
//!   通った点 (`prefetch_stopped`・`background_stopped`・`generation_bumped`・`commit`・`index_purged`・
//!   `slot_erase:chat`・`slot_erase:memory` など) を順に記録し、前の期待の後の分を比べる。
//! - **障害の注入** (`faults.toml` の `points`): 点ごとに、子のプロセスで `crash` の段の点まで流して強制終了し、残りの段を
//!   親で流す (`crash.rs`)。書き手の 1 つの依頼の中の点は、強制終了の後のファイルの形を作って模す。`import-v04` と
//!   `reset` の点は、本体の試験の口 (`SwapHooks`・`RunHooks`) で止める。`points` の無い事例の `crash = "<点>"` の段も、
//!   その点の回として同じように流す。台帳の書き込みの前後の点は、偽のサーバが出力を途中まで流して待つ間
//!   (`call_in_flight`) か、本体の観測の点 (`ledger_before_write`・`ledger_commit`) で止める。
//! - **`sleep` の停止** (`interrupt`): `evorag sleep` と同じコアの口で流す (コアを起動し直し、前景の実行
//!   `Command::Sleep` を始め、最初の区切りの呼び出しを逐次表示の途中で待たせる)。`ctrl_c` は `evorag sleep` が Ctrl+C で
//!   送る中止の操作 (`Command::StopSleep`) を送ってストリームが落とされるまでの時間を測り、終了コードを `evorag sleep`
//!   と同じ関数 (`SleepSummary::exit_code`) で前景の実行のまとめから決める。`kill` は点 `call_in_flight` の `crash` の段
//!   として子のプロセスで流す。
//!
//! 失敗の文は事例の ID と、違った期待の項目を示す。値は事例のファイルにある文字列のほかは出さない。

#[path = "memory_cases/crash.rs"]
mod crash;
#[path = "memory_cases/seed.rs"]
mod seed;
#[path = "memory_cases/server.rs"]
mod server;

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use evorag_core::{Core, CoreConfig, MemoryConfig, PointHook, PromptLanguage};
use evorag_llm::replay::ReplayClient;
use evorag_llm::{ChatRequest, Generation, LlmClient, Role};
use evorag_memory::{
    ChunkBody, DirectiveBody, DirectiveOp, ForgetKey, KIND_CHUNK, KIND_DIRECTIVE, KIND_EMBEDDING,
    KIND_TURN, KIND_UNIT, LedgerBody, TurnBody, UnitBody, UnitState, UnitTense,
};
use evorag_store::KIND_QUARANTINE;
use evorag_store::testutil::TempDir;
use evorag_types::api::{
    BackgroundState, Command, Event, ForgetOptions, OldRootNotice, OldRootState, OldRootStatus,
    PrivateInfo, PrivateScope, UnitAspect, UnitForgetPreview, UnitGroupKey, UnitList, UnitRef,
    UnitRow, UnitRowRef, UnitSubject,
};
use evorag_types::{Id, ManualClock, MessageKey, Timestamp, UuidV7Gen};
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::UnboundedReceiver;
use toml::{Table, Value};

use seed::Seed;
use server::{Answer, Server, Shared, finished};

const MIN: i64 = 60_000;

/// 比べない期待の項目と、走らせる側が事例のとおりに流せない所 (事例の ID か `*`, 項目, 理由)。ここに挙げた項目は、
/// 事例に書いてあっても比べない。事例ごとの項目は、仕様か事例を直すまでの印で、直したら消す。
const SKIPPED_FIELDS: &[(&str, &str, &str)] = &[
    (
        "*",
        "scan.lex_index",
        "語彙の索引は項目の語を外から列挙する口が無い (チャンクの ID の有無は `chunks` で見る)",
    ),
    (
        "*",
        "scan.vec_index",
        "ベクトルの索引は数値だけで、文字列を持たない (埋め込みの記録は `embeddings` で見る)",
    ),
    (
        "*",
        "chunks.vec_index",
        "前の改訂の番号のチャンクが前の世代のベクトルの索引に無いことは見ない (語彙の索引と記録だけ)",
    ),
    (
        "*",
        "order",
        "導出の到着の順を乱す口がコアに無い (README の「導出の決定性」も同じ。純粋な走らせる側 \
         `evorag-memory` の derive::cases が見る)",
    ),
    (
        "*",
        "hits",
        "指示を 1 つ除いて導いた単位を作る口がコアに無い (純粋な走らせる側 `evorag-memory` の derive::cases が見る)",
    ),
    (
        "*",
        "op.dict",
        "同梱の辞書の版を上げて別名を足す口がコアに無い (辞書は同梱の表)。この段で事例を打ち切り、残りの段は純粋な \
         走らせる側 `evorag-memory` の derive::cases が見る",
    ),
    (
        "*",
        "op.rules",
        "同梱の規則の版を上げる口がコアに無い。この段で事例を打ち切り、残りの段は純粋な走らせる側 `evorag-memory` の \
         derive::cases が見る",
    ),
    (
        "FG55",
        "aborted.reason",
        "04 §7.1 の「中止」の壊れの扱い: 細工 (改訂の番号を変えずに本文を替える) の後は、見本の計画が今の本文から導き直す \
         ので、関門で港南台の単位が作られず、計画は値の不一致に届かずに「一覧が更新されました」 \
         (`error.facts.list_outdated`) で断る (仕様どおり)。中止の理由は比べず、実行されず記録が変わらないことを見る",
    ),
    (
        "FG03",
        "ledger.forced_call",
        "閉じた区切りは選択が変わっても呼び直さない (04 §5.2.1 の `needs_call` の 5)。明示の作り直し (`evorag rebuild \
         --ledgers`、#341) は、すべての区切りを今の選択で呼び直す job を書くので、L2 の段 (S1 と S2 がある) で使うと、\
         事例に答えの無い S2 の呼び直しが出て、`partial` の L2 の後に裏の処理を流さないという事例の組み立て (`note`) \
         とも合わない。L1・L2 は、コアが書いた S1 の台帳を型にして走らせる側が書く",
    ),
    (
        "FG32",
        "extra_call.S1",
        "事例の時機: S1 は末尾を開いたまま (`closed = false`) なので、セッション A の `send` の発話が S1 に入り、L2 の段の \
         裏の処理が S1 を呼び直す。事例にその台帳の段が無いので、出力の無い答えで終える",
    ),
    (
        "FI10",
        "extra_call.S2",
        "事例の時機: S2 は L1 の段の前に閉じているので、L1 の段の裏の処理は S1 に続けて S2 も呼ぶ (最初の往復の順)。事例の \
         S2 の呼び出しは `sleep` の段のもので、L1 の段には出力が無いので、出力の無い答え (5xx、TRANSIENT_EXTRA_CALLS) で終え、台帳を書かせない \
         (`sleep` の段はコアを起動し直すので、S2 をまた呼ぶ)",
    ),
    (
        "FI11",
        "reach.reapply_after_turn_line",
        "K1 から戻した後の起動では、ジャーナルの取り込みが忘れるの組 (伏せ字の後のターンの行を含む) を当てるので、当て直しは \
         ターンを書き直さず、点に着かない。止めずに流して、残りの期待 (伏せ字・台帳・走査) を見る",
    ),
];

/// 事例に無い呼び出しに 4xx でなく 5xx で答える事例 (`server::Shared::transient_extra`)。FI10 は L1 の段で S2 を
/// 呼ぶ (SKIPPED_FIELDS の `extra_call.S2`) が、v0.6 の 4xx は `request_rejected` の `failed` の台帳を書くので、
/// `sleep` の段で S2 を呼ばなくなる。
const TRANSIENT_EXTRA_CALLS: &[&str] = &["FI10"];

/// 事例 `case` で項目 `field` を比べないか。
fn skipped(case: &str, field: &str) -> bool {
    // 注入の点の回 (`FI10 @call_in_flight`) と型の回 (`FG03 [fallback]`) も、事例の ID で引く。
    let case = case.split([' ', '@', '[']).next().unwrap_or(case);
    SKIPPED_FIELDS
        .iter()
        .any(|(c, f, _)| (*c == "*" || *c == case) && *f == field)
}

/// 事例の変種 (台帳の `variant` の既定)。
const VARIANT: &str = "v1";

/// 応答の段 (`send`) の答え (目印の文字列を含まない)。
const REPLY: &str = "承知しました。";

fn cases_dir() -> PathBuf {
    // nextest が写しの中で走らせるとき (CI の no-network) は、実行時の値が写しの場所を指す (ビルド時の値は runner の
    // 作業フォルダを指し、試験の利用者から読めない)。
    std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
        .join("../../tests/memory-cases/v0.5")
}

fn load(file: &str, id: &str) -> Table {
    let text = std::fs::read_to_string(cases_dir().join(file)).expect(file);
    let doc: Table = toml::from_str(&text).expect("parses");
    doc["case"]
        .as_array()
        .expect("cases")
        .iter()
        .filter_map(Value::as_table)
        .find(|c| c.get("id").and_then(Value::as_str) == Some(id))
        .unwrap_or_else(|| panic!("no case {id} in {file}"))
        .clone()
}

fn str_of<'v>(t: &'v Table, k: &str) -> Option<&'v str> {
    t.get(k).and_then(Value::as_str)
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// `2026-04-01T10:00:00Z` を UNIX 時刻のミリ秒に。
fn parse_at(s: &str) -> i64 {
    let n = |r: Range<usize>| -> i64 { s[r].parse().expect("a number") };
    let (y, mo, d) = (n(0..4), n(5..7), n(8..10));
    let (h, mi, sec) = (n(11..13), n(14..16), n(17..19));
    // H. Hinnant の days_from_civil。
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    ((days * 24 + h) * 60 + mi) * 60_000 + sec * 1000
}

/// `"+09:00"` を分に。`"none"` は記録しない。
fn parse_tz(s: &str) -> Option<i32> {
    if s == "none" {
        return None;
    }
    let sign = if s.starts_with('-') { -1 } else { 1 };
    let h: i32 = s[1..3].parse().expect("hours");
    let m: i32 = s[4..6].parse().expect("minutes");
    Some(sign * (h * 60 + m))
}

/// 事例のモデルの名前 (`chat`・`m0`…) のサーバのファイル名と大きさ (大きさを変えると別のモデルになる)。
fn model_file(name: &str) -> (String, u64) {
    if name == "chat" {
        return ("chat.gguf".into(), 2);
    }
    let n: u64 = name.trim_start_matches('m').parse().unwrap_or(50);
    (format!("{name}.gguf"), 10 + n)
}

fn origin(name: &str) -> evorag_memory::ModelOrigin {
    let (file, size) = model_file(name);
    let meta = evorag_llm::ModelMeta {
        n_params: Some(1),
        size: Some(size),
        n_vocab: Some(3),
        n_ctx_train: None,
    };
    evorag_memory::ModelOrigin {
        model_key: evorag_llm::model_key(&format!("/m/{file}"), &meta, &file),
        file_name: file,
        model_name: format!("{name}.gguf"),
        n_params: meta.n_params,
        size: meta.size,
        n_vocab: meta.n_vocab,
        build_info: "b1-test".into(),
    }
}

/// 台帳の候補の要素を wire の形に (長い名前 → `s`・`l`・`e`・`a`・`v`・`m`・`tn`)。
fn wire_unit(v: &Value) -> Json {
    let t = v.as_table().expect("a unit is a table");
    let s = |k: &str, d: &str| str_of(t, k).unwrap_or(d).to_owned();
    json!({
        "s": t["sentence"].as_integer().expect("sentence"),
        "l": s("layer", "world"),
        "e": s("entity", "self"),
        "a": s("aspect", ""),
        "v": s("value", ""),
        "m": s("mood", "fact"),
        "tn": s("tense", "current"),
        "old": s("old", ""),
        "when": s("when", ""),
    })
}

/// 台帳の段の B2 の出力 (JSON の文字列)。
fn b2_output(l: &Table) -> String {
    let list = |k: &str| -> Vec<Json> {
        l.get(k)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|v| serde_json::to_value(v).expect("json"))
                    .collect()
            })
            .unwrap_or_default()
    };
    let units: Vec<Json> = l
        .get("units")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(wire_unit).collect())
        .unwrap_or_default();
    json!({"keys": list("keys"), "units": units, "corrections": list("corrections")}).to_string()
}

/// 台帳の出力の候補を `"<aspect>=<value>"` (主語が `self` でなければ `"<entity>/<aspect>=<value>"`) に。
fn ledger_units(b: &LedgerBody) -> Vec<String> {
    let out = serde_json::to_value(&b.output).expect("json");
    out.get("units")
        .and_then(Json::as_array)
        .map(|a| {
            a.iter()
                .map(|u| {
                    let g = |k: &str| u.get(k).and_then(Json::as_str).unwrap_or("").to_owned();
                    let (e, a, v) = (g("e"), g("a"), g("v"));
                    if e == "self" {
                        format!("{a}={v}")
                    } else {
                        format!("{e}/{a}={v}")
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn ledger_keys(b: &LedgerBody) -> Vec<String> {
    let out = serde_json::to_value(&b.output).expect("json");
    out.get("keys")
        .and_then(Json::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Json::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn ledger_corrections(b: &LedgerBody) -> Vec<i64> {
    let out = serde_json::to_value(&b.output).expect("json");
    out.get("corrections")
        .and_then(Json::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|c| c.get("id").and_then(Json::as_i64))
                .collect()
        })
        .unwrap_or_default()
}

/// 要求のメッセージの本文を行でつないだもの。
fn request_text(r: &ChatRequest) -> String {
    r.messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// 単位の札 (`"<entity>/<aspect>=<value>"`、予定は ` (予定)` を足す)。
fn unit_tag(b: &UnitBody) -> String {
    let planned = if b.tense == UnitTense::Planned {
        " (予定)"
    } else {
        ""
    };
    format!("{}/{}={}{planned}", b.entity, b.aspect, b.value)
}

/// 起動したコア。
struct Live {
    core: Core,
    rx: UnboundedReceiver<Event>,
    /// 読んだイベントのうち、裏の処理が手順を終えて休みに入った知らせ (`BackgroundState` の `Working` でないもの)
    /// の数 (`call` の段の止めた呼び出しが終わるのを待つ)。
    rested: usize,
}

impl Live {
    /// 読んだイベントを数える。
    fn note(&mut self, ev: &Event) {
        if let Event::BackgroundState { state } = ev
            && *state != BackgroundState::Working
        {
            self.rested += 1;
        }
    }
}

/// `call` の段で始めた区切りの呼び出し (飛ばしたまま次の段へ進んだもの)。
struct InCall {
    /// 事例の区切りの名前。
    seg: String,
    /// 呼び出しを始める前の台帳の ID。
    before: BTreeSet<Id>,
    /// 呼び出しが答えを待たれた時点の [`Live::rested`]。
    rested: usize,
}

/// 止めた呼び出しが台帳を書かなかったときに、事例の台帳の名前に結ぶ ID (どの記録の ID とも重ならない)。
const UNWRITTEN: Id = Id::from_bytes([0; 16]);

enum Phase {
    Closed,
    Seeding(Seed),
    Up(Live),
}

/// 事例を 1 回 (`modes` の 1 つの型で) 流す状態。
struct Run {
    case: String,
    /// `modes` の事例の今の型 (`redact`・`keep`)。
    mode: Option<&'static str>,
    /// `faults.toml` の事例の今の注入の点。
    point: Option<String>,
    /// データ根の一時のフォルダ (子のプロセスでは親が持つので `None`)。
    dir: Option<TempDir>,
    root: PathBuf,
    phase: Phase,
    /// これまでに使った最も新しい時刻 (種・コアの時計。戻さない)。
    now: i64,
    /// 最後に書いたターンの時刻。
    last_turn: i64,
    starts: u64,
    shared: Arc<Shared>,
    embed: ReplayClient,
    /// memory の役割の選択 (`None` は設定しない)、縮退 (memory のサーバが繋がらない)。
    memory: Option<String>,
    memory_down: bool,
    /// ターンの名前 → ID、応答 → 発話。
    names: BTreeMap<String, Id>,
    reply_of: BTreeMap<Id, Id>,
    sessions: BTreeMap<String, Id>,
    /// セッションの名前 → 直前の利用者の発話。
    last_user: BTreeMap<String, Id>,
    segments: BTreeMap<String, Vec<Id>>,
    ledgers: BTreeMap<String, Id>,
    /// 退避の名前 → (場所, 作ったときの DB のファイルの SHA-256)。
    backups: BTreeMap<String, (PathBuf, [u8; 32])>,
    key: Option<ForgetKey>,
    markers: Vec<String>,
    /// 忘れた値 (ジャーナルの指示の行に無いことを確かめる)。
    forgotten: Vec<String>,
    /// 前の期待の時点の要求の数 (chat と B2、埋め込み)。
    seen_requests: usize,
    seen_embeds: usize,
    /// 忘れる・private・削除の操作をした時点の要求の数 (次の期待で、その後に B2 の要求が無いことを確かめる)。
    governed_at: Option<usize>,
    /// 直前の `send` の要求の本文。
    chat_request: Option<String>,
    /// 忘れるの前のチャンクの記録 (ターン, チャンク, 改訂の番号)。
    old_chunks: Vec<(Id, Id, u32)>,
    had_forget: bool,
    problems: Vec<String>,
    seed_no: u64,
    /// 入力が止まったときの先読み (05 §4.5) を動かす (`prefetch` の段のある事例だけ)。
    precompute: bool,
    /// 前の期待の後に通った観測の点 (起動し直す前の分も足す)。
    points: Vec<&'static str>,
    /// 台帳の名前 → 前の期待の時点 (無ければ書いた時点) の記録の JSON (`ledgers` の `unchanged`)。
    ledger_seen: BTreeMap<String, String>,
    /// 期待の名前 (`label`) → その時点の単位の記録と導出の指紋 (`same_as`)。
    labels: BTreeMap<String, Vec<String>>,
    /// 最後の起動で、ジャーナルの行の欠けた組の数 (`doctor` の `journal_incomplete_group`)。
    incomplete_groups: usize,
    /// 起動のたびにコアに入れる、観測の点の関数 (子のプロセスの強制終了の点)。
    hook: Option<PointHook>,
    /// `restore` の後に起動しない (子のプロセスが、起動の途中の点を入れてから起動する)。
    defer_start: bool,
    /// 最後の区切りの段が末尾を開いたまま (`closed = false`) にした。起動のときに、区切りが閉じる時刻まで時計を
    /// 進めない。
    open: bool,
    /// `call` の段で始めて、まだ台帳の段に結んでいない呼び出し。
    in_call: Option<InCall>,
    /// 次の `forget` の見本の後に始める呼び出し (区切りの名前、本文の目印、流す出力)。
    deferred_call: Option<(String, Option<String>, String)>,
    /// `call` の段で、続く台帳の段の出力をその時点で返して書いた台帳の名前 (その台帳の段は飛ばす)。
    called_early: BTreeSet<String>,
    /// 区切りの名前 → 最後の区切りの呼び出し (B2) の要求の本文 (`b2_request`)。
    b2_requests: BTreeMap<String, String>,
    /// 直前の `send` の要求のメッセージ (役割, 本文)。`history` で見る。
    chat_messages: Vec<(Role, String)>,
    /// 書き出しの出力先を置く一時のフォルダ (最初の `export` の段で作る)。
    exports: Option<TempDir>,
    export_no: u32,
    /// 最後に書き出せた出力先 (`export` の期待と `scan` の置き場所 `export`)。
    exported: Option<PathBuf>,
    /// 直前の操作が断られた理由と、断られた書き出しの出力先 (`refused`。書き出しでない操作は `None`)。
    refused: Option<(&'static str, Option<PathBuf>)>,
    /// `others` を流せない忘れる (SKIPPED_FIELDS の `forget.others`) の後に、忘れた値を含んだまま残ったターンの
    /// 本文。`scan` は、置き場所のバイト列からこの本文を除いてから目印を探す。
    kept_others: Vec<String>,
    /// 取り込みの前 (事例に `import_v04` の段があり、まだ流していない)。種は v0.4 の根に書く。
    v04: bool,
    /// 外の退避の置き場所 (`storage.backup_dir`。取り込みの事例だけ)。
    backup_dir: Option<PathBuf>,
    /// 取り込みの後の古い根の場所と、比べる元のファイルの要約 (`old_root` の `intact`)。取り込みの途中で止めた後は、
    /// 古い根の今の場所 (元の名前か改名の後) と、最初の取り込みの前の要約。
    old_root: Option<(PathBuf, Files)>,
    /// 取り込みの事例 (`restart` の前に、止まった取り込みを扱う)。
    imports: bool,
    /// v0.4 の根に、事実の表と v0.4 の日次の退避を書いた (次の `import_v04` の段は書き直さない)。
    v04_written: bool,
    /// `reset` の事例の、根の外の物 (最初の `reset` の段で置く)。
    surround: Option<Surround>,
    /// `reset` を流した (データ根が無いか消しかけなので、期待の段でコアを起動しない)。
    was_reset: bool,
    /// 子のプロセスで、止める段を流している (状態を書き直す場所と段の番号)。`import_v04`・`reset` の段は、止める点
    /// の直前に状態を書き直し、本体の試験の口で止める。
    crashing: Option<(PathBuf, usize)>,
    /// 強制終了した `crash` の台帳の段 (子が台帳を名前に結ぶ前に止まった)。続く `restart` の段で、書かれた台帳 (か、
    /// 書かれなかったこと) に結ぶ。
    crashed_ledger: Option<Table>,
    /// 直前の `sleep` の `interrupt = "ctrl_c"` の終了コード (`exit`) と、停止の操作から裏の要求が止まるまでの
    /// ミリ秒 (`stop_within_ms`)。
    exit: Option<i64>,
    stop_ms: Option<u128>,
    /// データ根のプロンプトの言語 (事例の `lang`)。
    lang: PromptLanguage,
    /// 名前を付けた忘れる・private の段 (`name`) → 足した指示の ID (`unblock` が指す)。
    directive_names: BTreeMap<String, Id>,
    /// 直前の忘れるの見本 (`plan`)。
    preview: Option<UnitForgetPreview>,
    /// 直前の操作が中止された (`aborted`。中止の理由。次の期待で比べて戻す)。
    aborted: Option<String>,
    /// 前の期待の時点の導出の指紋 (`fingerprint`)。期待をまだ流していなければ `None`。
    fingerprint_seen: Option<Option<String>>,
    /// 期待の名前 (`label`) → その時点の、直前の `send` の要求のプロファイルの部分 (`profile_same_as`)。
    profile_parts: BTreeMap<String, Option<String>>,
    /// 走らせる側に口の無い段 (SKIPPED_FIELDS の `op.<kind>`) で事例を打ち切った。残りの段は流さない。
    cut: bool,
    /// 起動し直す段 (`restart`) で、裏の処理を 1 回流す (障害の注入 `during_unit_write` の回。導き直しは裏の処理の
    /// 手順なので、止めたまま起動すると、起動の後の導き直しを見られない)。
    settle_on_restart: bool,
}

/// データ根のファイルの要約 (相対パス → (SHA-256, 更新時刻))。ロックのファイルは除く。
type Files = BTreeMap<String, (String, std::time::SystemTime)>;

/// `reset` の事例の、データ根のフォルダの外の物 (`others_intact`・`config_kept`・`root` で比べる)。
#[derive(serde::Serialize, serde::Deserialize, Clone)]
struct Surround {
    /// 今の根の `data_root.id` (外の退避の置き場所の、この根の退避を見分ける)。
    own_id: String,
    /// 設定のファイルと状態のフォルダ (`evorag reset` が消さずに残すもの)。
    config: PathBuf,
    state: PathBuf,
    /// 置いた時点の、設定のファイルと状態のフォルダの要約。
    kept: Files,
    /// 置いた時点の、親のフォルダの下の要約 (データ根のフォルダ・その消しかけ・この根の外の退避を除く)。
    others: Files,
}

/// 子のプロセスが `crash` の段の前に書き、親が強制終了の後に読む状態 (`crash.rs`)。
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Resume {
    /// `crash` の段の番号。
    step: usize,
    now: i64,
    last_turn: i64,
    starts: u64,
    seed_no: u64,
    memory: Option<String>,
    memory_down: bool,
    names: BTreeMap<String, Id>,
    reply_of: Vec<(Id, Id)>,
    sessions: BTreeMap<String, Id>,
    last_user: BTreeMap<String, Id>,
    segments: BTreeMap<String, Vec<Id>>,
    ledgers: BTreeMap<String, Id>,
    backups: BTreeMap<String, (PathBuf, String)>,
    key: Option<String>,
    forgotten: Vec<String>,
    old_chunks: Vec<(Id, Id, u32)>,
    had_forget: bool,
    problems: Vec<String>,
    ledger_seen: BTreeMap<String, String>,
    labels: BTreeMap<String, Vec<String>>,
    chat_request: Option<String>,
    v04: bool,
    v04_written: bool,
    old_root: Option<(PathBuf, Files)>,
    surround: Option<Surround>,
    was_reset: bool,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex32(s: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).expect("hex");
    }
    out
}

impl Run {
    fn new(case: &str, mode: Option<&'static str>, markers: Vec<String>) -> Self {
        let dir = TempDir::new(&format!("case-{}", case.to_lowercase()));
        let root = dir.path().to_path_buf();
        Self::at(case, mode, markers, root, Some(dir))
    }

    /// データ根 `root` で流す (`dir` はそのフォルダを持つ一時のフォルダ)。
    fn at(
        case: &str,
        mode: Option<&'static str>,
        markers: Vec<String>,
        root: PathBuf,
        dir: Option<TempDir>,
    ) -> Self {
        let embed = ReplayClient::from_json(
            r#"{
              "props": {"build_info": "b1-test", "model_path": "/m/emb.gguf", "total_slots": 4,
                        "default_generation_settings": {"n_ctx": 8192}},
              "models": {"data": [{"id": "emb", "meta": {"n_params": 5, "size": 9, "n_vocab": 7}}]},
              "embed": {"dim": 32}
            }"#,
        )
        .expect("an embedder");
        Self {
            case: case.to_owned(),
            mode,
            point: None,
            dir,
            root,
            phase: Phase::Closed,
            now: 0,
            last_turn: 0,
            starts: 0,
            shared: Arc::new(if TRANSIENT_EXTRA_CALLS.contains(&case) {
                Shared::transient_extra()
            } else {
                Shared::default()
            }),
            embed,
            memory: None,
            memory_down: false,
            names: BTreeMap::new(),
            reply_of: BTreeMap::new(),
            sessions: BTreeMap::new(),
            last_user: BTreeMap::new(),
            segments: BTreeMap::new(),
            ledgers: BTreeMap::new(),
            backups: BTreeMap::new(),
            key: None,
            markers,
            forgotten: Vec::new(),
            seen_requests: 0,
            seen_embeds: 0,
            governed_at: None,
            chat_request: None,
            old_chunks: Vec::new(),
            had_forget: false,
            problems: Vec::new(),
            seed_no: 0,
            precompute: false,
            points: Vec::new(),
            ledger_seen: BTreeMap::new(),
            labels: BTreeMap::new(),
            incomplete_groups: 0,
            hook: None,
            defer_start: false,
            open: false,
            in_call: None,
            deferred_call: None,
            called_early: BTreeSet::new(),
            b2_requests: BTreeMap::new(),
            chat_messages: Vec::new(),
            exports: None,
            export_no: 0,
            exported: None,
            refused: None,
            kept_others: Vec::new(),
            v04: false,
            backup_dir: None,
            old_root: None,
            imports: false,
            v04_written: false,
            surround: None,
            was_reset: false,
            crashing: None,
            crashed_ledger: None,
            exit: None,
            stop_ms: None,
            lang: PromptLanguage::Ja,
            directive_names: BTreeMap::new(),
            preview: None,
            aborted: None,
            fingerprint_seen: None,
            profile_parts: BTreeMap::new(),
            cut: false,
            settle_on_restart: false,
        }
    }

    /// 取り込みか `reset` の事例にする: データ根を一時のフォルダの `evorag` に、外の退避の置き場所を `backups` に置く
    /// (取り込みと reset は、データ根のフォルダを同じ親の中で改名する)。取り込みの事例は、取り込みの段までの種を
    /// v0.4 の根に書く。
    fn place(&mut self, steps: &[Table]) {
        let imports = has_op(steps, "import_v04");
        if !imports && !has_op(steps, "reset") {
            return;
        }
        let base = self
            .dir
            .as_ref()
            .map_or_else(|| self.root.clone(), |d| d.path().to_path_buf());
        self.root = base.join("evorag");
        self.backup_dir = Some(base.join("backups"));
        self.v04 = imports;
        self.imports = imports;
    }

    /// 子のプロセス: 止める段の操作の途中 (止める点の前) の状態を書き直す (段の中で進めた時刻・取り込みの前の古い根の
    /// 要約・置いた根の外の物)。
    fn checkpoint(&self) {
        if let Some((path, step)) = &self.crashing {
            std::fs::write(path, serde_json::to_vec(&self.save(*step)).expect("json"))
                .expect("write the state");
        }
    }

    /// 子のプロセスの状態を書き出す (`crash` の段 `step` の前)。
    fn save(&self, step: usize) -> Resume {
        Resume {
            step,
            now: self.now,
            last_turn: self.last_turn,
            starts: self.starts,
            seed_no: self.seed_no,
            memory: self.memory.clone(),
            memory_down: self.memory_down,
            names: self.names.clone(),
            reply_of: self.reply_of.iter().map(|(a, b)| (*a, *b)).collect(),
            sessions: self.sessions.clone(),
            last_user: self.last_user.clone(),
            segments: self.segments.clone(),
            ledgers: self.ledgers.clone(),
            backups: self
                .backups
                .iter()
                .map(|(k, (p, d))| (k.clone(), (p.clone(), hex(d))))
                .collect(),
            key: self.key.as_ref().map(ForgetKey::to_hex),
            forgotten: self.forgotten.clone(),
            old_chunks: self.old_chunks.clone(),
            had_forget: self.had_forget,
            problems: self.problems.clone(),
            ledger_seen: self.ledger_seen.clone(),
            labels: self.labels.clone(),
            chat_request: self.chat_request.clone(),
            v04: self.v04,
            v04_written: self.v04_written,
            old_root: self.old_root.clone(),
            surround: self.surround.clone(),
            was_reset: self.was_reset,
        }
    }

    /// 強制終了した子の状態から続ける (要求の数は、この親の偽のサーバで 0 から数え直す)。
    fn resume(&mut self, r: Resume) {
        self.now = r.now;
        self.last_turn = r.last_turn;
        self.starts = r.starts;
        self.seed_no = r.seed_no;
        self.memory = r.memory;
        self.memory_down = r.memory_down;
        self.names = r.names;
        self.reply_of = r.reply_of.into_iter().collect();
        self.sessions = r.sessions;
        self.last_user = r.last_user;
        self.segments = r.segments;
        self.ledgers = r.ledgers;
        self.backups = r
            .backups
            .into_iter()
            .map(|(k, (p, d))| (k, (p, unhex32(&d))))
            .collect();
        self.key = r.key.as_deref().and_then(ForgetKey::from_hex);
        self.forgotten = r.forgotten;
        self.old_chunks = r.old_chunks;
        self.had_forget = r.had_forget;
        self.problems = r.problems;
        self.ledger_seen = r.ledger_seen;
        self.labels = r.labels;
        self.chat_request = r.chat_request;
        self.v04 = r.v04;
        self.v04_written = r.v04_written;
        self.old_root = r.old_root;
        self.surround = r.surround;
        self.was_reset = r.was_reset;
    }

    fn fail(&mut self, msg: impl Into<String>) {
        let mode = self.mode.map(|m| format!(" [{m}]")).unwrap_or_default();
        self.problems
            .push(format!("{}{mode}: {}", self.case, msg.into()));
    }

    fn name_of_turn(&self, id: Id) -> String {
        self.names
            .iter()
            .find(|(_, v)| **v == id)
            .map_or_else(|| id.to_string(), |(k, _)| k.clone())
    }

    fn core(&self) -> &Core {
        match &self.phase {
            Phase::Up(l) => &l.core,
            _ => panic!("the core is not running"),
        }
    }

    fn live(&mut self) -> &mut Live {
        match &mut self.phase {
            Phase::Up(l) => l,
            _ => panic!("the core is not running"),
        }
    }

    fn chat_key() -> String {
        origin("chat").model_key
    }

    // ---- コアと種の切り替え ----

    async fn close(&mut self) {
        // 止められなかった `call` の答えの関数が持つコアの複製を手放し、飛んだままの先読みを放す。
        self.shared.clear_on_stop();
        self.shared.release_warm();
        match std::mem::replace(&mut self.phase, Phase::Closed) {
            Phase::Up(l) => {
                self.points.extend(l.core.take_points());
                l.core.shutdown().await;
            }
            Phase::Seeding(s) => drop(s),
            Phase::Closed => {}
        }
    }

    /// 種を書く口を開く (コアを閉じる)。
    async fn seed(&mut self) -> &Seed {
        if !matches!(self.phase, Phase::Seeding(_)) {
            self.close().await;
            self.seed_no += 1;
            self.now += 1_000;
            let seed = if self.v04 {
                Seed::open_v04(&self.root, self.now, self.seed_no * 1_000)
            } else {
                Seed::open(&self.root, self.now, self.seed_no * 1_000)
            };
            if self.key.is_none() {
                seed.probe("chat", &Self::chat_key());
                self.key = Some(seed.forget_key());
            }
            self.phase = Phase::Seeding(seed);
        }
        match &self.phase {
            Phase::Seeding(s) => s,
            _ => unreachable!(),
        }
    }

    /// コアを起動する (種を閉じる)。時計は最後のターンから区切りが閉じる時間 (04 §2) より後にする。最後の区切りの段が
    /// 末尾を開いたままにしたときは、閉じる時間より前 (最後のターンの少し後) にする。
    async fn up(&mut self) {
        if matches!(self.phase, Phase::Up(_)) {
            return;
        }
        assert!(
            !self.v04,
            "{}: the core starts only after the `import_v04` step",
            self.case
        );
        if self.key.is_none() {
            self.seed().await;
        }
        self.close().await;
        self.now = if self.open {
            self.now.max(self.last_turn) + MIN
        } else {
            self.now.max(self.last_turn + 11 * MIN) + MIN
        };
        self.starts += 1;
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(self.now)));
        let mut aux = evorag_llm::RequestExtra::new();
        aux.insert(
            "chat_template_kwargs".into(),
            serde_json::json!({"enable_thinking": false}),
        );
        let memory = MemoryConfig {
            client: self.memory.as_deref().map(|m| {
                let (file, size) = model_file(m);
                Arc::new(Server::new(
                    &file,
                    size,
                    !self.memory_down,
                    self.shared.clone(),
                )) as Arc<dyn LlmClient>
            }),
            request_extra: Default::default(),
            reasoning_budget: evorag_core::probe::DEFAULT_REASONING_BUDGET,
            ..Default::default()
        };
        let config = CoreConfig {
            data_root: self.root.clone(),
            config_file: None,
            evorag_version: "0.5.0".into(),
            prompt_language: self.lang,
            prompt_language_explicit: true,
            generation: Generation::default(),
            request_extra: Default::default(),
            reserve_for_output: None,
            backup_dir: self.backup_dir.clone(),
            allow_unsafe_location: false,
            probe: evorag_core::Probe::system(),
            model_name: "test".into(),
            ignored_config: Vec::new(),
            embed: Some(Arc::new(self.embed.clone()) as Arc<dyn LlmClient>),
            rerank: None,
            memory,
            aux_request_extra: aux,
            probe_models: false,
            sleep: evorag_core::SleepConfig::immediate(),
            memory_enabled: true,
            precompute: self.precompute,
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::with_seed(clock, 7_000 + self.starts)),
        };
        let chat = Arc::new(Server::new("chat.gguf", 2, true, self.shared.clone()));
        let (core, rx, report) = Core::start(config, chat as Arc<dyn LlmClient>)
            .await
            .expect("start");
        self.incomplete_groups = report.store.journal_incomplete_groups;
        core.hold(true);
        core.record_points(self.hook.clone());
        self.phase = Phase::Up(Live {
            core,
            rx,
            rested: 0,
        });
    }

    /// 止めを解き、裏の処理の手順が終わるまで待ってから、また止める。
    async fn background(&mut self) {
        self.up().await;
        let n = self.requests();
        let core = self.core();
        core.hold(false);
        core.settle().await;
        core.settle_background().await;
        core.hold(true);
        core.settle().await;
        self.extra_calls(n);
    }

    /// 要求の記録の `from` より後の、事例に答えの無い要求 (事例に無い区切りの呼び出し) を知らせる。
    fn extra_calls(&mut self, from: usize) {
        let log = self.shared.log();
        for l in log.get(from..).unwrap_or_default() {
            if l.answer.is_some() {
                continue;
            }
            let text = request_text(&l.request);
            let seg = self
                .segments
                .iter()
                .find(|(_, p)| {
                    // 伏せ字にしない忘れるの後は、B2 に渡す本文が `[非表示]` に置き換わる。
                    let shown = self
                        .core()
                        .masked_exchange(p[0])
                        .and_then(|v| v.into_iter().next());
                    self.turn_record(p[0])
                        .map(|(t, _)| t)
                        .into_iter()
                        .chain(shown)
                        .any(|t| text.contains(longest_sentence(&t).as_str()))
                })
                .map_or_else(|| "?".to_owned(), |(k, _)| k.clone());
            if !skipped(&self.case, &format!("extra_call.{seg}")) {
                self.fail(format!(
                    "the core made a request the case has no answer for ({seg})"
                ));
            }
        }
    }

    /// 届いているイベントを捨てる。
    fn drain(&mut self) {
        let live = self.live();
        while let Ok(ev) = live.rx.try_recv() {
            live.note(&ev);
        }
    }

    async fn event(&mut self, pred: impl Fn(&Event) -> bool) -> Event {
        let live = self.live();
        loop {
            let ev = tokio::time::timeout(std::time::Duration::from_secs(30), live.rx.recv())
                .await
                .expect("an event in time")
                .expect("open");
            live.note(&ev);
            if pred(&ev) {
                return ev;
            }
        }
    }

    fn requests(&self) -> usize {
        self.shared.count()
    }

    fn embeds(&self) -> usize {
        self.embed.aux_calls().0
    }

    // ---- 段 ----

    /// 段 1 つを当てる。`rest` は続く段 (`sleep` の後の台帳の段は、その段が出力を返して裏の処理を流す。`call` の段は、
    /// 続くその区切りの台帳の段の出力を流す)。
    async fn step(&mut self, step: &Table, rest: &[Table]) {
        if self.cut {
            return;
        }
        let next = rest.first();
        if let Some(t) = step.get("turn").and_then(Value::as_table) {
            self.turn(t).await;
        } else if let Some(t) = step.get("tamper").and_then(Value::as_table) {
            let name = str_of(t, "id").expect("id");
            let text = str_of(t, "text").expect("text").to_owned();
            match self.names.get(name).copied() {
                Some(id) => self.seed().await.tamper(id, &text),
                None => self.fail(format!("tamper: no turn {name} in the case")),
            }
        } else if let Some(s) = step.get("segment").and_then(Value::as_table) {
            let name = str_of(s, "name").expect("name").to_owned();
            let pairs = strings(s.get("pairs"))
                .iter()
                .map(|n| self.names[n.as_str()])
                .collect();
            self.open = s.get("closed").and_then(Value::as_bool) == Some(false);
            self.segments.insert(name, pairs);
        } else if let Some(c) = step.get("call").and_then(Value::as_table) {
            self.call(c, rest).await;
        } else if let Some(l) = step.get("ledger").and_then(Value::as_table) {
            if !self.called_early.remove(str_of(l, "name").expect("name")) {
                self.ledger(l).await;
            }
        } else if let Some(op) = step.get("op").and_then(Value::as_table) {
            self.refused = None;
            let ledger_next = next.is_some_and(|n| n.contains_key("ledger"));
            if str_of(op, "kind") == Some("sleep") && ledger_next {
                if !op.contains_key("interrupt") {
                    return;
                }
                self.fail("the runner does not stream a ledger step into an interrupted `sleep`");
            }
            self.op(op).await;
        } else if let Some(e) = step.get("expect").and_then(Value::as_table) {
            self.expect(e).await;
        } else {
            let keys: Vec<&String> = step.keys().collect();
            self.fail(format!("the runner does not run the step {keys:?}"));
        }
    }

    async fn turn(&mut self, t: &Table) {
        let name = str_of(t, "id").expect("id").to_owned();
        let session = str_of(t, "session").expect("session").to_owned();
        let at = parse_at(str_of(t, "at").expect("at"));
        let text = str_of(t, "text").expect("text").to_owned();
        let tz = parse_tz(str_of(t, "tz").unwrap_or("+09:00"));
        let assistant = str_of(t, "role") == Some("assistant");
        if at <= self.now {
            self.fail(format!("turn {name} is not after the earlier steps"));
        }
        // 本文の全体が 1 回の読み取りで届いた長い一度の入力 (README の `long_input`)。範囲は、画面がコアに渡す形
        // (本文の全体) で、コアの送りと同じに丸めて発話の観測値に書く (04 §5.2 の「見分け方と記録の細目」)。
        let long = match t.get("long_input").map(Value::as_bool) {
            None | Some(Some(false)) => Vec::new(),
            Some(Some(true)) if !assistant => std::iter::once(0..text.len()).collect(),
            _ => {
                self.fail(format!(
                    "turn {name}: `long_input` is a boolean on an utterance"
                ));
                Vec::new()
            }
        };
        let to = if assistant {
            match str_of(t, "reply_to") {
                Some(r) => self.names.get(r).copied(),
                None => self.last_user.get(&session).copied(),
            }
        } else {
            None
        };
        let known = self.sessions.get(&session).copied();
        let seed = self.seed().await;
        seed.clock.set(Timestamp::from_millis(at));
        let sid = known.unwrap_or_else(|| seed.session(&session));
        let id = if assistant {
            let to = to.expect("an assistant turn answers an utterance");
            let id = seed.reply(sid, to, &text, &Self::chat_key());
            self.reply_of.insert(id, to);
            id
        } else {
            let id = seed.utterance(sid, &text, tz, &long);
            self.last_user.insert(session.clone(), id);
            id
        };
        self.sessions.insert(session, sid);
        self.names.insert(name, id);
        self.now = at;
        self.last_turn = at;
    }

    async fn ledger(&mut self, l: &Table) {
        let name = str_of(l, "name").expect("name").to_owned();
        let seg = str_of(l, "seg").expect("seg").to_owned();
        let Some(pairs) = self.segments.get(&seg).cloned() else {
            self.fail(format!("ledger {name}: no segment {seg}"));
            return;
        };
        if l.contains_key("rules") {
            self.fail(format!("ledger {name}: the runner does not write `rules`"));
        }
        let segment = evorag_memory::segment_id(pairs[0]);
        if self.in_call.as_ref().is_some_and(|c| c.seg == seg) {
            self.called_ledger(&name, &seg, l).await;
            return;
        }
        self.up().await;
        self.check_governed();
        let before: BTreeSet<Id> = self
            .core()
            .ledger_bodies()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let needle = self.needle(&pairs);
        let n = self.requests();
        if self.crashing.is_some() && self.point.as_deref() == Some("call_in_flight") {
            // 子のプロセスの止める段: 出力を閉じの `}` の前まで流して待たせ、逐次表示の受信中に強制終了する。
            let mut text = b2_output(l);
            text.pop();
            if self.hang_call(needle, text).await {
                crash::reached();
            }
            self.fail(format!("ledger {name}: the core did not call {seg}"));
            return;
        }
        self.shared
            .push(Answer::Ledger, needle, finished(&b2_output(l)));
        let called = self.core().segments_to_call().contains(&segment);
        self.background().await;
        self.note_b2(&seg, n);
        if self.shared.left() > 0 {
            self.shared.clear();
            if called {
                self.fail(format!("ledger {name}: the core did not call {seg}"));
            } else {
                // 閉じた区切りは、選択が変わっても自動では呼び直さない (04 §5.2.1 の「台帳を作り直すとき」、
                // `needs_call` の 5)。明示の作り直し (`evorag rebuild --ledgers`) はすべての区切りを呼び直すので、
                // コアが書いたその区切りの台帳を型にして、今の選択の台帳を書く (SKIPPED_FIELDS の `ledger.forced_call`)。
                self.seed_ledger(&name, segment, l).await;
                self.up().await;
            }
        }
        self.bind_ledger(&name, &seg, l, &before, false);
    }

    /// 区切りの呼び出しの要求を見分ける本文 (偽のサーバの答えの目印)。区切りの往復の発話のうち、B2 に渡す本文が
    /// 記録の本文と同じもの (伏せ字にしない忘れるの `[非表示]` の置き換えの無いもの) の最初を使う。どれも置き換わる
    /// ときは最初の発話の本文。本文のうち最も長い文で探す ([`longest_sentence`])。
    fn needle(&self, pairs: &[Id]) -> Option<String> {
        pairs
            .iter()
            .find_map(|p| {
                let (text, _) = self.turn_record(*p)?;
                let shown = self
                    .core()
                    .masked_exchange(*p)
                    .and_then(|v| v.into_iter().next());
                (shown.as_deref() == Some(text.as_str())).then_some(text)
            })
            .or_else(|| self.turn_record(pairs[0]).map(|(t, _)| t))
            .map(|t| longest_sentence(&t))
    }

    /// 要求の記録の `from` より後の、最後の区切りの呼び出しの要求を、区切り `seg` の要求として覚える。
    fn note_b2(&mut self, seg: &str, from: usize) {
        let log = self.shared.log();
        if let Some(l) = log
            .get(from..)
            .unwrap_or_default()
            .iter()
            .rev()
            .find(|l| l.answer == Some(Answer::Ledger))
        {
            self.b2_requests
                .insert(seg.to_owned(), request_text(&l.request));
        }
    }

    /// 台帳の段 `l` (名前 `name`、区切り `seg`) に、`before` に無かったその区切りの台帳を結び、区切りの往復と台帳の
    /// 項目を確かめる。`may_be_unwritten` なら、書かれなかったことを [`UNWRITTEN`] に結ぶ (止めた呼び出しの台帳を、
    /// 書く前の確かめが捨てたとき)。
    fn bind_ledger(
        &mut self,
        name: &str,
        seg: &str,
        l: &Table,
        before: &BTreeSet<Id>,
        may_be_unwritten: bool,
    ) {
        let name = name.to_owned();
        let pairs = self.segments[seg].clone();
        let segment = evorag_memory::segment_id(pairs[0]);
        let written: Vec<(Id, LedgerBody)> = self
            .core()
            .ledger_bodies()
            .into_iter()
            .filter(|(id, b)| !before.contains(id) && b.segment == Some(segment))
            .collect();
        let have = self
            .core()
            .segment_bodies()
            .into_iter()
            .find(|b| b.pairs.first() == Some(&pairs[0]));
        match have {
            Some(b) if b.pairs == pairs => {}
            Some(b) => {
                let got: Vec<String> = b.pairs.iter().map(|t| self.name_of_turn(*t)).collect();
                self.fail(format!("segment {seg}: the core made the pairs {got:?}"));
            }
            None => self.fail(format!("segment {seg}: the core made no such segment")),
        }
        if written.is_empty() && may_be_unwritten {
            self.ledgers.insert(name.clone(), UNWRITTEN);
            self.ledger_seen.remove(&name);
            return;
        }
        let [(id, body)] = written.as_slice() else {
            self.fail(format!(
                "ledger {name}: {} ledgers were written for {seg}",
                written.len()
            ));
            return;
        };
        if let Some(m) = str_of(l, "model")
            && body.model_key != origin(m).model_key
        {
            self.fail(format!("ledger {name}: not written with the model {m}"));
        }
        let fallback = l.get("fallback").and_then(Value::as_bool) == Some(true);
        if body.inputs.role_fallback != fallback {
            self.fail(format!(
                "ledger {name}: role_fallback is {}",
                body.inputs.role_fallback
            ));
        }
        // 事例の変種の名前は事例の中だけのもの。`v1` を同梱の変種 (`b2::VARIANT`) に写す。
        if str_of(l, "variant").unwrap_or(VARIANT) != VARIANT
            || body.variant != evorag_memory::b2::VARIANT
        {
            self.fail(format!(
                "ledger {name}: the runner writes only the bundled variant"
            ));
        }
        self.ledgers.insert(name.clone(), *id);
        if let Some(seen) = self.ledger_json(*id) {
            self.ledger_seen.insert(name.clone(), seen);
        }
        let status = str_of(l, "status").unwrap_or("complete");
        if status != body.status {
            self.fail(format!("ledger {name}: written as {}", body.status));
        }
    }

    /// `call`: 区切りの B2 の呼び出しを始め、飛ばしたまま次の段へ進む。偽のサーバは、続くその区切りの台帳の段の
    /// 出力を、閉じの `}` の前まで流して待つ (止められた出力の型の上で完結した部分を採らせ、`partial` にする。全体を
    /// 流すと、止められても全体が読めて `complete` になる、04 §5.2.1 の「止められたとき」)。止められてストリームを
    /// 落とされたら、裏の処理を止めておく (止めた呼び出しの後に、事例に無い呼び出しを始めさせない)。
    async fn call(&mut self, c: &Table, rest: &[Table]) {
        let seg = str_of(c, "seg").expect("seg").to_owned();
        let Some(pairs) = self.segments.get(&seg).cloned() else {
            self.fail(format!("call: no segment {seg}"));
            return;
        };
        let at = rest.iter().position(|s| {
            s.get("ledger")
                .and_then(Value::as_table)
                .is_some_and(|l| str_of(l, "seg") == Some(seg.as_str()))
        });
        let Some(at) = at else {
            // 続くその区切りの台帳の段が無い: 要求だけを記録する (`b2_request` で見る)。事例に出力が無いので、
            // 出力の無い答え (4xx) を返して、台帳を書かせずに呼び出しを終える。
            self.up().await;
            self.check_governed();
            let needle = self.needle(&pairs);
            let n = self.requests();
            self.shared.push_rejected(needle);
            self.background().await;
            if self.shared.left() > 0 {
                self.shared.clear();
                self.fail(format!("call {seg}: the core did not call the segment"));
            }
            self.note_b2(&seg, n);
            return;
        };
        let l = rest[at]["ledger"].as_table().expect("a ledger");
        // 台帳の段までに期待の段しか無い (呼び出しを止める操作が無い): その時点の入力で呼んで出力を返し、台帳の
        // 段では書いた台帳を結んだものとして飛ばす。
        if rest[..at].iter().all(|s| s.contains_key("expect")) {
            self.ledger(l).await;
            self.called_early
                .insert(str_of(l, "name").expect("name").to_owned());
            return;
        }
        let mut text = b2_output(l);
        text.pop();
        self.up().await;
        self.check_governed();
        let needle = self.needle(&pairs);
        // 次の段が忘れるなら、見本を作った後 (利用者が確認の画面を見ている間) に始める。見本を作るときに世代が進んで
        // 飛んでいる呼び出しは止まるので、先に始めると、忘れるの実行の時点では止めるものが無い。
        let forget_next = rest.first().is_some_and(|n| {
            n.get("op")
                .and_then(Value::as_table)
                .and_then(|o| str_of(o, "kind"))
                == Some("forget")
        });
        if forget_next {
            self.deferred_call = Some((seg, needle, text));
            return;
        }
        self.start_call(seg, needle, text).await;
    }

    /// 区切り `seg` の止められるまで待つ呼び出しを始め、コアが答えを待つまで待つ。
    async fn start_call(&mut self, seg: String, needle: Option<String>, text: String) {
        self.up().await;
        let before: BTreeSet<Id> = self
            .core()
            .ledger_bodies()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let core = self.core().clone();
        let n = self.requests();
        self.shared
            .push_hanging(needle, text, Box::new(move || core.hold(true)));
        self.core().hold(false);
        let mut waited = 0;
        while !self.shared.hang_waiting() && waited < 1_000 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            waited += 1;
        }
        if !self.shared.hang_waiting() {
            self.shared.clear();
            self.shared.clear_on_stop();
            self.core().hold(true);
            self.fail(format!("call {seg}: the core did not call the segment"));
            return;
        }
        self.note_b2(&seg, n);
        // 忘れるが世代を進めた直後 (ロックを取る前) で少し止め、止めた呼び出しの保存を先に走らせる。保存が忘れるの
        // 途中の印を待たなければ、止めた呼び出しの台帳が忘れるの前に書かれて掃除を受けて残り、伏せ字にしたときに
        // 捨てられない (04 §7.2 の「止めた区切りの呼び出しの台帳」の回帰の試験。待ちを外すと redact の型が落ちる)。
        let pause: PointHook = Arc::new(|p| {
            if p == "forget_touched" {
                // worker の待ち行列をほかのスレッドへ渡してから眠る (世代を進めて起こした裏の task は、この worker の
                // 待ち行列に入るので、そのまま眠ると、眠りが明けるまで動けない)。
                tokio::task::block_in_place(|| {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                });
            }
        });
        self.core().record_points(Some(pause));
        // ここまでに出たイベントを読んでから数え始める (呼び出しの前の手順の休みを数えない)。
        self.drain();
        let rested = self.live().rested;
        self.in_call = Some(InCall {
            seg,
            before,
            rested,
        });
    }

    /// 区切りの呼び出しを、本文 `text` を流してから止められるまで待つ答えで受け、止めを解いて、コアが逐次表示の続きを
    /// 待つまで待つ (待ったら真)。落とされても裏の処理を止めない (止める操作は呼び手がする)。待たなければ、答えを
    /// 捨てて止める。
    async fn hang_call(&mut self, needle: Option<String>, text: String) -> bool {
        self.shared.push_hanging(needle, text, Box::new(|| {}));
        self.core().hold(false);
        let mut waited = 0;
        while !self.shared.hang_waiting() && waited < 1_000 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            waited += 1;
        }
        if self.shared.hang_waiting() {
            return true;
        }
        self.shared.clear();
        self.shared.clear_on_stop();
        self.core().hold(true);
        false
    }

    /// `sleep` の `interrupt` (`evorag sleep` の途中の停止と強制終了、09 §4)。`evorag sleep` と同じコアの口で流す: 別の
    /// プロセスとして起動し直し (開くときの手順、07 §5)、前景の実行 (`Command::Sleep`) を始め、最初の区切りの呼び出しを
    /// 逐次表示の途中で待たせる (事例にこの呼び出しの出力が無いので、本文を流さない)。
    ///
    /// - `ctrl_c`: `evorag sleep` が Ctrl+C で送るのと同じ中止の操作 (`Command::StopSleep`) を送り、ストリームが落と
    ///   されるまでの時間 (`stop_within_ms`) を測る。前景の実行の終わり (`SleepFinished`) を待ち、終了コード (`exit`)
    ///   を `evorag sleep` と同じ関数 (`SleepSummary::exit_code`) で決めて閉じる。
    /// - `kill`: 子のプロセスで、受信中に強制終了する (点 `call_in_flight` の `crash` の段として流す。[`crash_step`])。
    async fn sleep_interrupted(&mut self, how: &str) {
        self.exit = None;
        self.stop_ms = None;
        match how {
            "ctrl_c" => {}
            "kill" if self.crashing.is_some() => {}
            "kill" => {
                self.fail("sleep: `kill` runs only as the crash step of a child");
                return;
            }
            other => {
                self.fail(format!("sleep: the runner does not send `{other}`"));
                return;
            }
        }
        self.close().await;
        self.up().await;
        self.checkpoint();
        self.check_governed();
        let Some(first) = self.core().segments_to_call().first().copied() else {
            self.fail("sleep: no segment to call");
            return;
        };
        let seg = self.segment_name(first);
        let needle = self
            .segments
            .get(&seg)
            .cloned()
            .and_then(|p| self.needle(&p));
        let n = self.requests();
        self.shared
            .push_hanging(needle, String::new(), Box::new(|| {}));
        // 裏の処理の回は止めたまま (`hold`)。前景の実行は待機・止めを見ずに流す (07 §5)。
        self.core().command(Command::Sleep);
        let mut waited = 0;
        while !self.shared.hang_waiting() && waited < 1_000 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            waited += 1;
        }
        if !self.shared.hang_waiting() {
            self.shared.clear();
            self.shared.clear_on_stop();
            self.core().command(Command::StopSleep);
            self.fail(format!("sleep: the core did not call {seg}"));
            return;
        }
        self.note_b2(&seg, n);
        if how == "kill" {
            crash::reached();
        }
        let asked = std::time::Instant::now();
        self.core().command(Command::StopSleep);
        let mut waited = 0;
        while !self.shared.hang_dropped() && waited < 500 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            waited += 1;
        }
        self.stop_ms = self
            .shared
            .hang_dropped_at()
            .map(|t| t.saturating_duration_since(asked).as_millis());
        let live = self.live();
        let finished = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                match live.rx.recv().await {
                    Some(Event::SleepFinished { summary }) => return Some(summary),
                    Some(ev) => live.note(&ev),
                    None => return None,
                }
            }
        })
        .await
        .ok()
        .flatten();
        match finished {
            Some(summary) => self.exit = Some(i64::from(summary.exit_code())),
            None => self.fail("sleep: the foreground run did not finish"),
        }
        self.core().settle().await;
        self.close().await;
    }

    /// 強制終了した `crash` の台帳の段を、起動し直した後に、書かれたその区切りの台帳 (か、書かれなかったこと) に結ぶ。
    fn bind_crashed(&mut self) {
        let Some(l) = self.crashed_ledger.take() else {
            return;
        };
        let name = str_of(&l, "name").expect("name").to_owned();
        let seg = str_of(&l, "seg").expect("seg").to_owned();
        let before: BTreeSet<Id> = self.ledgers.values().copied().collect();
        self.bind_ledger(&name, &seg, &l, &before, true);
    }

    /// `call` の後の台帳の段: 答えを積み直さず、止めた呼び出しが手順を終えるまで待ち、書いた台帳 (か、書かなかった
    /// こと) を名前に結ぶ。
    async fn called_ledger(&mut self, name: &str, seg: &str, l: &Table) {
        let Some(c) = self.in_call.take() else {
            return;
        };
        if !self.shared.hang_dropped() {
            self.fail(format!("ledger {name}: the call of {seg} was not stopped"));
            self.shared.clear_on_stop();
            self.core().hold(true);
        }
        let live = self.live();
        let ended = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            while live.rested <= c.rested {
                match live.rx.recv().await {
                    Some(ev) => live.note(&ev),
                    None => return false,
                }
            }
            true
        })
        .await
        .unwrap_or(false);
        if !ended {
            self.fail(format!(
                "ledger {name}: the stopped call of {seg} did not end"
            ));
            return;
        }
        self.core().settle().await;
        self.bind_ledger(name, seg, l, &c.before, true);
    }

    /// 区切り `segment` の台帳を、コアが書いた最新の台帳を型にして、今の選択と段の出力で書く (コアを閉じて書く)。
    async fn seed_ledger(&mut self, name: &str, segment: Id, l: &Table) {
        let template = self
            .core()
            .records(evorag_memory::KIND_PROPOSAL)
            .into_iter()
            .filter_map(|e| {
                let b = e.body_as::<LedgerBody>().ok()?;
                (b.segment == Some(segment)).then_some((e, b))
            })
            .max_by_key(|(e, _)| e.id);
        let Some((env, mut body)) = template else {
            self.fail(format!("ledger {name}: the core did not call the segment"));
            return;
        };
        let out: Json = serde_json::from_str(&b2_output(l)).expect("json");
        let section = |k: &str| out[k].as_array().cloned().unwrap_or_default();
        let mut output = evorag_memory::LedgerOutput::default();
        for k in [
            evorag_memory::LedgerOutput::KEYS,
            evorag_memory::LedgerOutput::UNITS,
            evorag_memory::LedgerOutput::CORRECTIONS,
        ] {
            output.set_section(k, &section(k)).expect("a section");
        }
        body.output = output;
        let memory = self.memory.as_deref().map(|m| origin(m).model_key);
        body.model_key = match (&memory, self.memory_down) {
            (Some(m), false) => m.clone(),
            _ => Self::chat_key(),
        };
        body.inputs.role_fallback = self.memory_down;
        body.inputs.role_model_key = memory.or_else(|| Some(Self::chat_key()));
        body.status = str_of(l, "status").unwrap_or("complete").to_owned();
        let v = env.v;
        let seed = self.seed().await;
        seed.put_new(evorag_memory::KIND_PROPOSAL, v, &body);
    }

    async fn op(&mut self, op: &Table) {
        let kind = str_of(op, "kind").expect("kind");
        match kind {
            // `order = "shuffle"` は SKIPPED_FIELDS の `order` (乱さずに導く)。
            "derive" => self.background().await,
            "jobs" => self.background().await,
            "sleep" => match str_of(op, "interrupt") {
                None => self.background().await,
                Some(how) => self.sleep_interrupted(how).await,
            },
            "forget" => self.forget(op).await,
            "private" => self.private(op).await,
            "private_off" => self.private_off(op).await,
            "accept" => self.accept_or_revert(op, true).await,
            "revert" => self.accept_or_revert(op, false).await,
            "unblock" => self.unblock(op).await,
            "dict" | "rules" if skipped(&self.case, &format!("op.{kind}")) => self.cut = true,
            "prefetch" => self.prefetch(op).await,
            "select" => self.select(op).await,
            "send" => self.send(op).await,
            "quarantine" => self.quarantine(op).await,
            "restart" => {
                self.close().await;
                // 通常の起動は、ストアを開く前に止まった取り込みを扱う (03 §12.4)。v0.4 の根のままなら (作りかけを
                // 消した)、起動は取り込むかを尋ねるので、コアを起動しない (取り込みは続く `import_v04` の段)。
                if self.imports {
                    self.resume_import();
                }
                if !self.v04 {
                    self.up().await;
                    self.bind_crashed();
                    if self.settle_on_restart {
                        self.background().await;
                    }
                }
            }
            "reset" => self.reset().await,
            "delete_session" => self.delete_session(op).await,
            "export" => self.export().await,
            "journal_drop" => {
                let line = str_of(op, "group_line").expect("group_line").to_owned();
                self.close().await;
                if crash::drop_group_line(&self.root, &line) == 0 {
                    self.fail(format!("journal_drop: no {line} line in the last group"));
                }
            }
            "restore" => {
                let name = str_of(op, "backup").expect("backup");
                let Some((dir, _)) = self.backups.get(name).cloned() else {
                    self.fail(format!("restore: no backup {name} in the case"));
                    return;
                };
                self.close().await;
                self.now += 1_000;
                evorag_store::restore::restore(
                    &self.root,
                    &dir,
                    self.now,
                    None,
                    &evorag_memory::carried_on_restore,
                )
                .expect("restore");
                // 戻した台帳は、戻した後の区切りの判定で呼び直すことがある (忘れるの掃除の要求ではない)。
                self.governed_at = None;
                // 戻した後の起動で、ジャーナルを当て直し、退避に写さない単位と導出の指紋を導き直す (03 §7.1・§10)。
                if !self.defer_start {
                    self.background().await;
                }
            }
            "backup" => {
                let name = str_of(op, "name").expect("name").to_owned();
                let dir = self.seed().await.backup();
                let digest = seed::read_backup(&dir).digest;
                self.backups.insert(name, (dir, digest));
            }
            "import_v04" => self.import_v04(op).await,
            "dispose_old_root" => self.dispose_old_root(op).await,
            other => self.fail(format!("the runner does not run the op `{other}`")),
        }
    }

    /// `import_v04`: 前の段で書いた v0.4 の根に事実の表を書き、v0.4 の日次の退避を外の置き場所に作ってから閉じ、
    /// `evorag import-v04` と同じ関数 (`import_and_swap`) で取り込んで入れ替える (03 §12.4)。以後の種と起動は、
    /// 新しい根 (元の名前) で行う。
    ///
    /// 前の取り込みが止まって v0.4 の根のままなら (作りかけを消した)、事実の表と退避を書き直さずに取り込み直す。前の段の
    /// 起動が止まった入れ替えを終えていれば、`evorag import-v04` と同じく、もう取り込んだ根として断られる
    /// (`NewerFormat`。何も変えない) ことを確かめる。子のプロセスの止める段では、注入の点で止める ([`import_hooks`])。
    async fn import_v04(&mut self, op: &Table) {
        use evorag_core::import_v04::{ImportError, import_and_swap};
        if !self.v04 && self.v04_written {
            self.close().await;
            let opts = self.import_options(Default::default());
            match import_and_swap(&opts, &mut |_| true) {
                Err(ImportError::Refused(evorag_store::import_v04::Refusal::NewerFormat {
                    ..
                })) => {}
                Ok(_) => self.fail("import_v04: the imported root was imported again"),
                Err(e) => self.fail(format!("import_v04: {e}")),
            }
            return;
        }
        if !self.v04 {
            self.fail("import_v04: the runner imports only once, before the core starts");
            return;
        }
        if str_of(op, "old_root").unwrap_or("kept") != "kept" {
            self.fail("import_v04: the runner keeps the old root only");
        }
        let v04 = op["v04"].as_table().expect("v04");
        if v04
            .get("directives")
            .and_then(Value::as_array)
            .is_some_and(|d| !d.is_empty())
        {
            self.fail("import_v04: the runner does not write v0.4 directives");
        }
        if !self.v04_written {
            self.write_v04(v04).await;
        }
        self.close().await;
        // 取り込み直すときは、最初の取り込みの前の要約と比べる (止めた取り込みも古い根を変えない)。
        let before = match self.old_root.take() {
            Some((_, b)) => b,
            None => root_files(&self.root),
        };
        self.old_root = Some((self.root.clone(), before.clone()));
        let hooks = self.import_hooks();
        let opts = self.import_options(hooks);
        self.checkpoint();
        match import_and_swap(&opts, &mut |_| true) {
            Ok(done) => {
                drop((done.new_root_lock, done.old_root_lock));
                self.old_root = Some((done.renamed_old_root, before));
            }
            Err(e) => {
                self.fail(format!("import_v04: {e}"));
                return;
            }
        }
        self.v04 = false;
        // 点検の結果は取り込まない (03 §12.4)。次の種で新しい根に書き、取り込んだ忘れるの鍵を読み直す。
        self.key = None;
    }

    /// `import-v04` の指定 (古い根は今のデータ根。時計は進める)。
    fn import_options(
        &mut self,
        swap_hooks: evorag_core::import_v04::SwapHooks,
    ) -> evorag_core::import_v04::ImportOptions {
        self.now += 1_000;
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(self.now)));
        self.seed_no += 1;
        evorag_core::import_v04::ImportOptions {
            old_root: self.root.clone(),
            evorag_version: "0.5.0".into(),
            clock: clock.clone(),
            ids: Arc::new(UuidV7Gen::with_seed(clock, self.seed_no * 1_000 + 9)),
            location: |_| evorag_store::location::Verdict::Ok,
            allow_unsafe_location: false,
            before_verify: None,
            swap_hooks,
        }
    }

    /// 子のプロセスの止める段で、注入の点に止める口 (README の「障害の注入」の表)。止める段でなければ何もしない。
    fn import_hooks(&self) -> evorag_core::import_v04::SwapHooks {
        let mut hooks = evorag_core::import_v04::SwapHooks::default();
        if self.crashing.is_none() {
            return hooks;
        }
        match self.point.as_deref() {
            // 新しい根の書き込みの途中 (最初の `meta` の行のコミットの後・記録を写す前。DB は開いたまま)。
            Some("import_during_write") => hooks.during_write = Some(stop_at_path),
            // 照合を終えた後・1 つ目の改名の直前 (改名の前の比べの後)。
            Some("import_after_verify") => hooks.before_rename = Some(stop_at_path),
            // 1 つ目の改名 (古い根 → `<名前>-v0.4-<日時>`) の後・2 つ目の改名の前。
            Some("import_after_first_rename") => hooks.between_renames = Some(stop_between),
            _ => {}
        }
        hooks
    }

    /// 起動の前に、止まった取り込みを扱う (`resume_on_startup`、通常の起動と同じ関数)。入れ替えを終えたら新しい根で
    /// 続け、古い根の場所を改名の後にする。作りかけを消したときは、v0.4 の根のまま。
    fn resume_import(&mut self) {
        use evorag_core::import_v04::{Resumed, resume_on_startup};
        match resume_on_startup(&self.root) {
            Ok(Resumed::Swapped {
                renamed_old_root,
                new_root_lock,
            }) => {
                drop(new_root_lock);
                self.v04 = false;
                self.key = None;
                if let Some((_, before)) = self.old_root.take() {
                    self.old_root = Some((renamed_old_root, before));
                }
            }
            Ok(_) => {}
            Err(e) => self.fail(format!("restart: {e}")),
        }
    }

    /// 取り込みの前の段で書いた v0.4 の根に、事例の事実の表を書き、v0.4 の日次の退避を外の置き場所に作る。
    async fn write_v04(&mut self, v04: &Table) {
        let facts = v04
            .get("facts")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let names = self.names.clone();
        let seed = self.seed().await;
        let texts: BTreeMap<String, (Id, String)> = names
            .into_iter()
            .map(|(n, id)| (n, (id, seed.turn_text(id))))
            .collect();
        let key = self.key.clone().expect("a key");
        let mut bodies = Vec::new();
        for f in &facts {
            let f = f.as_table().expect("a fact");
            let state = str_of(f, "state").expect("state");
            let value = str_of(f, "value").expect("value");
            if state != "Live" {
                self.fail(format!(
                    "import_v04: the runner writes only Live v0.4 facts ({value} is {state})"
                ));
                continue;
            }
            let mut sources = Vec::new();
            for n in strings(f.get("sources")) {
                let (turn, text) = texts[n.as_str()].clone();
                let Some(start) = text.find(value) else {
                    self.fail(format!("import_v04: {value} is not in the turn {n}"));
                    continue;
                };
                let at = |i: usize| u32::try_from(i).expect("fits");
                sources.push(evorag_memory::SourceBody {
                    turn,
                    rev: 0,
                    start: Some(at(start)),
                    end: Some(at(start + value.len())),
                });
            }
            bodies.push(evorag_memory::FactBody {
                subject: str_of(f, "entity").unwrap_or("self").to_owned(),
                attribute: str_of(f, "aspect").expect("aspect").to_owned(),
                value: Some(value.to_owned()),
                vk: Some(evorag_memory::value_key(&key, value).to_hex()),
                norm: evorag_memory::NORM_V1,
                tense: "current".into(),
                valid_from: None,
                valid_to: None,
                state: "live".into(),
                against: None,
                by: None,
                state_at: None,
                recorded_at: self.last_turn,
                private: false,
                sources,
            });
        }
        // v0.4 が閉じるときに作る日次の退避 (外の置き場所。古い根の処分が消す、03 §10.2 の手順 (2))。
        let backups = self.backup_dir.clone().expect("a backup dir");
        let seed = self.seed().await;
        for b in &bodies {
            seed.put_new(evorag_memory::KIND_FACT, 1, b);
        }
        seed.store
            .daily_backup(Some(&backups))
            .expect("a v0.4 backup");
        self.close().await;
        self.v04_written = true;
    }

    /// `reset`: `evorag reset --yes` と同じ関数 (`reset::prepare` と `Prepared::run`、03 §10.2) で今のデータ根を消す。
    /// 設定のファイルと状態のフォルダを消さずに残すもの (`keep`) に渡す。最初の `reset` の段では、先に根の外の物を
    /// 置く ([`Run::surround`])。子のプロセスの止める段では、注入の点で止める ([`reset_stopping`])。
    async fn reset(&mut self) {
        use evorag_store::reset::{MarkError, ResetOptions, Target, prepare};
        self.close().await;
        if self.surround.is_none() {
            self.surround().await;
        }
        let Some(s) = self.surround.clone() else {
            return;
        };
        self.now += 1_000;
        self.was_reset = true;
        self.checkpoint();
        let keep = [s.config.as_path(), s.state.as_path()];
        let opts = ResetOptions {
            target: Target::Current(&self.root),
            backup_dir: self.backup_dir.as_deref(),
            keep: &keep,
            now_ms: self.now,
        };
        let prepared = match prepare(&opts) {
            Ok(p) => p,
            Err(e) => {
                self.fail(format!("reset: {e}"));
                return;
            }
        };
        let mut no_mark = |_: &str| -> Result<(), MarkError> { Ok(()) };
        let done = match self.crashing.as_ref().and(self.point.as_deref()) {
            Some(point) => reset_stopping(prepared, point, &mut no_mark),
            None => prepared.run(&mut no_mark),
        };
        match done {
            Ok(d) if d.left.is_empty() => {}
            Ok(d) => self.fail(format!("reset: {} left", d.left.len())),
            Err(e) => self.fail(format!("reset: {e}")),
        }
    }

    /// `reset` の事例の、根の外の物を置く (03 §10.2 の「消すもの・残すもの」を確かめるため): この根の日次の退避
    /// (外の置き場所に。日次と週次)、ほかの根 (`other`) とその日次の退避 (同じ置き場所に)、利用者のファイル (親の
    /// フォルダと退避の置き場所の中)、設定のファイルと状態のフォルダ。置いた後の要約を覚える。
    async fn surround(&mut self) {
        let Some(dir) = self.backup_dir.clone() else {
            self.fail("reset: the runner resets only a root placed by the case");
            return;
        };
        let base = self.root.parent().expect("a parent").to_path_buf();
        let seed = self.seed().await;
        seed.store
            .daily_backup(Some(&dir))
            .expect("a backup of the root");
        let own_id = seed
            .store
            .meta(evorag_store::meta::DATA_ROOT_ID)
            .expect("meta")
            .expect("a data root id");
        self.close().await;
        self.now += 1_000;
        self.seed_no += 1;
        let other = Seed::open(&base.join("other"), self.now, self.seed_no * 1_000);
        other.session("ほかの根の会話");
        other
            .store
            .daily_backup(Some(&dir))
            .expect("a backup of the other root");
        drop(other);
        let write = |path: PathBuf, text: &str| {
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("a folder");
            std::fs::write(path, text).expect("write");
        };
        write(base.join("notes").join("memo.txt"), "利用者のメモ");
        write(
            dir.join(evorag_store::backup::DAILY_DIR)
                .join("notes")
                .join("memo.txt"),
            "退避の置き場所に利用者が置いたメモ",
        );
        let config = base.join("config").join("config.toml");
        let state = base.join("state");
        write(config.clone(), "# 事例の設定\n");
        write(state.join("logs").join("evorag.log"), "事例のログ\n");
        let mut s = Surround {
            own_id,
            config,
            state,
            kept: Files::new(),
            others: Files::new(),
        };
        s.kept = kept_files(&s);
        s.others = self.others_files(&s);
        self.surround = Some(s);
    }

    /// 親のフォルダの下の要約 (データ根のフォルダ・その消しかけ・この根の外の退避を除く。`others_intact`)。
    fn others_files(&self, s: &Surround) -> Files {
        let base = self.root.parent().expect("a parent");
        let deleting = format!(
            "{}{}",
            self.root
                .file_name()
                .and_then(|n| n.to_str())
                .expect("a name"),
            evorag_store::reset::DELETING_INFIX
        );
        let backup_dir = self.backup_dir.clone();
        files_under(base, &|p: &Path| {
            p == self.root
                || (p.parent() == Some(base)
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with(&deleting)))
                || backup_dir
                    .as_deref()
                    .is_some_and(|d| own_backup(p, d, &s.own_id))
        })
    }

    /// 外の退避の置き場所に残っている、この根の退避の数。
    fn own_backups_left(&self, s: &Surround) -> usize {
        let Some(dir) = self.backup_dir.as_deref() else {
            return 0;
        };
        backup_folders(dir)
            .iter()
            .filter(|p| own_backup(p, dir, &s.own_id))
            .count()
    }

    /// `dispose_old_root`: コアの命令で古い根を処分する (`DisposeOldRoot`、03 §10.2 と同じ関数)。`changed = true` は、
    /// 先にコアを閉じて古い根を v0.4.0 として開き、会話を 1 つ足す (取り込みの後に v0.4 で使った。ジャーナルの行が
    /// 増える)。`changed = "opened"` は、古い根を v0.4.0 として開いて何も書かずに閉じ、v0.4 の日次の退避を 1 つ足す
    /// (DB と退避のファイルが変わり、ジャーナルは変わらない)。比べる元の要約 (`old_root` の `intact`) は、変えた後の
    /// ものにする。`confirm = true` は、照会で受け取った足した様子を添えて処分する (重ねた確かめの後)。
    async fn dispose_old_root(&mut self, op: &Table) {
        let Some((old, _)) = self.old_root.clone() else {
            self.fail("dispose_old_root: no old root in the case");
            return;
        };
        let changed = match op.get("changed") {
            None | Some(Value::Boolean(false)) => None,
            Some(Value::Boolean(true)) => Some("conversation"),
            Some(Value::String(s)) if s == "opened" => Some("opened"),
            Some(Value::String(s)) if s == "broken" => Some("broken"),
            Some(other) => {
                self.fail(format!("dispose_old_root: unknown changed {other}"));
                return;
            }
        };
        if let Some(how) = changed {
            self.close().await;
            self.now += 1_000;
            self.seed_no += 1;
            let seed = Seed::open_v04(&old, self.now, self.seed_no * 1_000);
            if how == "conversation" {
                seed.session("取り込みの後の会話");
            }
            drop(seed);
            if how == "broken" {
                std::fs::write(old.join("evorag.redb"), b"not a database").expect("damage the DB");
            }
            if how == "opened" {
                // v0.4.0 が日をまたいで開いたときの日次の退避 (DB の写し)。
                let day = old.join("backups").join("daily").join("20991231");
                std::fs::create_dir_all(&day).expect("a daily backup folder");
                std::fs::copy(old.join("evorag.redb"), day.join("evorag.redb"))
                    .expect("a daily backup");
            }
            self.old_root = Some((old.clone(), root_files(&old)));
        }
        self.up().await;
        self.drain();
        self.core().command(Command::ShowOldRoot);
        let shown = match self.event(|e| matches!(e, Event::OldRootInfo { .. })).await {
            Event::OldRootInfo {
                state: OldRootState::Kept(notice),
            } => Some(notice),
            _ => None,
        };
        let discard_added = if op.get("confirm").and_then(Value::as_bool) == Some(true) {
            match &shown {
                Some(OldRootNotice {
                    status: OldRootStatus::Changed { added },
                    ..
                }) => Some(*added),
                other => {
                    self.fail(format!("dispose_old_root: nothing to confirm ({other:?})"));
                    return;
                }
            }
        } else {
            None
        };
        // 処分できない古い根の状態にはハッシュが無い (処分は理由で断られる)。
        let seen = shown
            .and_then(|n| n.seen)
            .unwrap_or_else(|| evorag_types::api::OldRootHash::new(String::new()));
        let before = self.snapshot();
        self.drain();
        self.core().command(Command::DisposeOldRoot {
            seen,
            missing_ok: false,
            discard_added,
        });
        let ev = self
            .event(|e| {
                matches!(
                    e,
                    Event::OldRootDisposed { .. } | Event::OldRootRejected { .. }
                )
            })
            .await;
        self.core().settle().await;
        if let Event::OldRootRejected { error, .. } = ev {
            self.refuse("dispose_old_root", error.key, &before);
        }
    }

    /// 操作が断られた: 理由を覚え (`refused`)、記録が操作の前 `before` と変わらないことを確かめる。README の
    /// `refused` の名前に無い理由は食い違いにする。
    fn refuse(&mut self, what: &str, key: MessageKey, before: &[Vec<String>; 4]) {
        let why = match key {
            MessageKey::ForgetOldRootKept | MessageKey::DeleteOldRootKept => "old_root_kept",
            MessageKey::ResetOldChanged => "old_root_changed",
            other => {
                self.fail(format!("{what}: rejected ({})", other.as_str()));
                return;
            }
        };
        self.refused = Some((why, None));
        if self.snapshot() != *before {
            self.fail(format!("{what}: refused ({why}) but the records changed"));
        }
    }

    async fn select(&mut self, op: &Table) {
        if let Some(f) = op.get("fallback").and_then(Value::as_bool) {
            self.memory_down = f;
        }
        let Some(model) = str_of(op, "model").map(str::to_owned) else {
            return;
        };
        if op.contains_key("variant") {
            self.fail("the runner selects only the bundled variant");
        }
        // 選択を替えるのは、データ根を閉じている間 (06 §3.2 の `evorag setup` の記録の付け替え)。
        self.close().await;
        if self.key.is_none() {
            self.seed().await;
            self.close().await;
        }
        self.now += 1_000;
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(self.now)));
        self.seed_no += 1;
        let m = evorag_core::rebind::DataRootModels::open(
            &self.root,
            "0.5.0",
            clock.clone(),
            Arc::new(UuidV7Gen::with_seed(clock, self.seed_no * 1_000 + 7)),
        )
        .expect("the models");
        let o = origin(&model);
        m.bind("memory", o.clone()).expect("bind");
        m.save_probe(&evorag_memory::ModelProbeBody {
            role: "memory".into(),
            model_key: o.model_key,
            build_info: "b1-test".into(),
            structured_ok: Some(true),
            thinking_off: Some(true),
            b2_ok: Some(true),
            ..evorag_memory::ModelProbeBody::default()
        })
        .expect("a probe");
        drop(m);
        self.memory = Some(model);
    }

    /// 段の `target` の行を単位の一覧から探す。
    async fn target_row(&mut self, op: &Table) -> Option<UnitRef> {
        self.target_value_row(op).await.map(|(key, _)| key)
    }

    /// 段の `target` の行と、その private の印。
    async fn target_value_row(&mut self, op: &Table) -> Option<(UnitRef, Option<PrivateInfo>)> {
        let target = op["target"].as_table().expect("target");
        let entity = str_of(target, "entity").unwrap_or("self");
        let aspect = str_of(target, "aspect").expect("aspect");
        let value = str_of(target, "value").expect("value");
        let free = target.get("free").and_then(Value::as_bool);
        self.drain();
        self.core().command(Command::ShowUnits);
        let Event::UnitsInfo { list } = self.event(|e| matches!(e, Event::UnitsInfo { .. })).await
        else {
            unreachable!()
        };
        let found = find_row(&list, entity, aspect, value, free);
        if found.is_none() {
            self.fail(format!("no unit row {entity}/{aspect}={value}"));
        }
        found
    }

    async fn forget(&mut self, op: &Table) {
        self.up().await;
        let Some(target) = self.target_row(op).await else {
            return;
        };
        let flag = |k: &str, d: bool| op.get(k).and_then(Value::as_bool).unwrap_or(d);
        let redact = match self.mode {
            Some("keep") if !op.contains_key("redact") => false,
            _ => flag("redact", true),
        };
        let options = ForgetOptions {
            redact,
            history: flag("history", false),
            echo: flag("echo", true),
            // `others` を流せない事例 (SKIPPED_FIELDS の `forget.others`) は、ほかのターンを伏せずに忘れる。
            others: flag("others", false) && !skipped(&self.case, "forget.others"),
        };
        let others_dropped = flag("others", false) && !options.others;
        let value = op["target"]["value"].as_str().expect("value").to_owned();
        // 忘れるの前のチャンク (前の改訂の番号のチャンクが索引から消えることを後で確かめる)。
        self.old_chunks = self
            .core()
            .records(KIND_CHUNK)
            .into_iter()
            .filter_map(|e| {
                let b = e.body_as::<ChunkBody>().ok()?;
                Some((b.turn, e.id, b.src_rev.unwrap_or(0)))
            })
            .collect();
        // 飛んでいる先読み (`prefetch` の段) は、忘れるが止める (04 §7.2 の順)。
        let prefetch_in_flight = self.shared.warm_waiting() && !self.shared.warm_dropped();
        let before = self.snapshot();
        let directives_before: BTreeSet<Id> =
            self.directives().into_iter().map(|(id, _)| id).collect();
        self.drain();
        self.core().command(Command::PreviewUnitForget {
            target: target.clone(),
            options,
        });
        let preview = match self
            .event(|e| {
                matches!(
                    e,
                    Event::UnitForgetPreviewInfo { .. } | Event::UnitForgetRejected { .. }
                )
            })
            .await
        {
            Event::UnitForgetPreviewInfo { preview } => preview,
            // 中止の理由を比べない事例 (SKIPPED_FIELDS の `aborted.reason`): 見本を断られても、実行されず記録が
            // 変わらなければ中止として扱う。
            Event::UnitForgetRejected { error, .. }
                if error.key == MessageKey::FactsOutdated
                    && skipped(&self.case, "aborted.reason") =>
            {
                self.core().settle().await;
                if self.snapshot() != before {
                    self.fail(format!("forget {value}: refused but the records changed"));
                }
                self.aborted = Some(format!("forget {value}: no preview (list outdated)"));
                return;
            }
            Event::UnitForgetRejected { error, .. } => {
                self.fail(format!(
                    "forget {value}: no preview ({})",
                    error.key.as_str()
                ));
                return;
            }
            _ => unreachable!(),
        };
        self.preview = Some(preview.clone());
        let plan = match preview.plan {
            Ok(p) => p,
            Err(w) => {
                // 中止 (04 §7.1 の「中止」): 実行できる計画が無い。記録が変わらないことを確かめ、次の期待の `aborted`
                // で比べる。
                self.core().settle().await;
                if self.snapshot() != before {
                    self.fail(format!("forget {value}: aborted but the records changed"));
                }
                self.aborted = Some(format!("forget {value}: the plan aborts ({w:?})"));
                return;
            }
        };
        if let Some((seg, needle, text)) = self.deferred_call.take() {
            self.start_call(seg, needle, text).await;
            if self.in_call.is_none() {
                return;
            }
        }
        self.core().command(Command::ForgetUnit {
            target,
            options,
            plan,
        });
        match self
            .event(|e| {
                matches!(
                    e,
                    Event::UnitForgotten { .. } | Event::UnitForgetRejected { .. }
                )
            })
            .await
        {
            Event::UnitForgotten { .. } => {}
            Event::UnitForgetRejected { error, .. } => {
                self.core().settle().await;
                self.refuse(&format!("forget {value}"), error.key, &before);
                self.governed_at = Some(self.requests());
                return;
            }
            _ => unreachable!(),
        }
        self.core().settle().await;
        if prefetch_in_flight && !self.shared.warm_dropped() {
            self.fail(format!(
                "forget {value}: the prefetch in flight was not stopped"
            ));
        }
        self.governed_at = Some(self.requests());
        if others_dropped {
            let kept: Vec<String> = self
                .core()
                .records(KIND_TURN)
                .into_iter()
                .filter_map(|e| e.body_as::<TurnBody>().ok())
                .map(|b| b.text)
                .filter(|t| t.contains(value.as_str()))
                .collect();
            self.kept_others.extend(kept);
        }
        self.name_directive(op, DirectiveOp::Forget, &directives_before);
        self.forgotten.push(value);
        self.had_forget = true;
    }

    /// 名前のある段 (`name`) の操作が足した、種類 `kind` の指示を名前に結ぶ (`unblock` が指す)。
    fn name_directive(&mut self, op: &Table, kind: DirectiveOp, before: &BTreeSet<Id>) {
        let Some(name) = str_of(op, "name") else {
            return;
        };
        let added: Vec<Id> = self
            .directives()
            .into_iter()
            .filter(|(id, b)| !before.contains(id) && b.op() == kind)
            .map(|(id, _)| id)
            .collect();
        match added.as_slice() {
            [id] => {
                self.directive_names.insert(name.to_owned(), *id);
            }
            _ => self.fail(format!(
                "{name}: the operation added {} directives of its kind",
                added.len()
            )),
        }
    }

    /// 名前のセッションを開く (無ければ作る)。
    async fn open_session(&mut self, session: &str) {
        self.up().await;
        self.drain();
        match self.sessions.get(session).copied() {
            Some(id) => self.core().command(Command::OpenSession { id }),
            None => self.core().command(Command::NewSession {
                title: session.to_owned(),
            }),
        }
        let Event::SessionOpened { session: view, .. } = self
            .event(|e| matches!(e, Event::SessionOpened { .. }))
            .await
        else {
            unreachable!()
        };
        self.sessions.insert(session.to_owned(), view.id);
    }

    /// `private`: 行を private にする (`SetUnitPrivate`、04 §7.5)。
    async fn private(&mut self, op: &Table) {
        self.up().await;
        let Some(target) = self.target_row(op).await else {
            return;
        };
        let scope = match str_of(op, "scope").unwrap_or("successors") {
            "value_only" => PrivateScope::ValueOnly,
            _ => PrivateScope::Successors,
        };
        let before: BTreeSet<Id> = self.directives().into_iter().map(|(id, _)| id).collect();
        self.unit_op("private", Command::SetUnitPrivate { target, scope })
            .await;
        self.name_directive(op, DirectiveOp::Private, &before);
        self.governed_at = Some(self.requests());
    }

    /// 単位への操作の命令を送り、答え (`UnitsUpdated` か `UnitOpRejected`) を待つ。断られたら食い違いにする。
    async fn unit_op(&mut self, what: &str, command: Command) {
        self.drain();
        self.core().command(command);
        if let Event::UnitOpRejected { error, .. } = self
            .event(|e| matches!(e, Event::UnitsUpdated { .. } | Event::UnitOpRejected { .. }))
            .await
        {
            self.fail(format!("{what}: rejected ({})", error.key.as_str()));
        }
        self.core().settle().await;
    }

    /// `private_off`: 行に効いているすべての private を解く (`UnsetUnitPrivate`、04 §7.5)。確認の画面に示す指示の
    /// 集合は、一覧の行の private の印が持つもの。
    async fn private_off(&mut self, op: &Table) {
        self.up().await;
        let Some((target, private)) = self.target_value_row(op).await else {
            return;
        };
        let Some(info) = private else {
            self.fail("private_off: the row is not private");
            return;
        };
        self.unit_op(
            "private_off",
            Command::UnsetUnitPrivate {
                target: UnitRowRef::Value(target),
                directives: info.directives,
            },
        )
        .await;
        self.governed_at = Some(self.requests());
    }

    /// `accept` (`Contested` の値を今の値にする) と `revert` (置き換えの履歴の値を今の値に戻す、04 §7.4)。戻す値は
    /// その (entity, 属性) の置き換えの履歴 (`ShowUnitHistory`) から探す。
    async fn accept_or_revert(&mut self, op: &Table, accept: bool) {
        self.up().await;
        if accept {
            let Some(target) = self.target_row(op).await else {
                return;
            };
            self.unit_op("accept", Command::AcceptUnit { target }).await;
            return;
        }
        let t = op["target"].as_table().expect("target");
        let entity = str_of(t, "entity").unwrap_or("self");
        let aspect = str_of(t, "aspect").expect("aspect");
        let value = str_of(t, "value").expect("value");
        self.drain();
        self.core().command(Command::ShowUnitHistory {
            group: UnitGroupKey {
                subject: subject_of(entity),
                attribute: aspect.to_owned(),
            },
        });
        let Event::UnitHistoryInfo { history } = self
            .event(|e| matches!(e, Event::UnitHistoryInfo { .. }))
            .await
        else {
            unreachable!()
        };
        let Some(target) = history
            .items
            .iter()
            .find(|r| r.value == value)
            .map(|r| r.key.clone())
        else {
            self.fail(format!("revert: no history row {entity}/{aspect}={value}"));
            return;
        };
        self.unit_op("revert", Command::RevertUnit { target }).await;
    }

    /// `unblock`: 名前で指した忘れるの指示の印を解く (`UnblockUnit`、04 §7.5)。指示は忘れた単位の一覧
    /// (`ShowForgottenUnits`) の項目から引く。
    async fn unblock(&mut self, op: &Table) {
        let name = str_of(op, "forget").expect("forget");
        let Some(directive) = self.directive_names.get(name).copied() else {
            self.fail(format!("unblock: no forget {name} in the case"));
            return;
        };
        self.up().await;
        self.drain();
        self.core().command(Command::ShowForgottenUnits);
        let Event::ForgottenUnitsInfo { items } = self
            .event(|e| matches!(e, Event::ForgottenUnitsInfo { .. }))
            .await
        else {
            unreachable!()
        };
        let Some(item) = items.iter().find(|i| i.target.directive == directive) else {
            self.fail(format!("unblock: {name} is not in the forgotten units"));
            return;
        };
        let target = item.target;
        self.unit_op("unblock", Command::UnblockUnit { target })
            .await;
    }

    /// `prefetch`: そのセッションで入力が止まったことを知らせ、先読み (05 §4.5) を始める。枠を作った後の要求を
    /// 飛ばしたまま、次の段へ進む (飛んでいる先読み)。
    async fn prefetch(&mut self, op: &Table) {
        let session = str_of(op, "session").expect("session").to_owned();
        let text = str_of(op, "text").expect("text").to_owned();
        if !self.precompute {
            self.fail("prefetch: the runner did not turn on the precompute");
            return;
        }
        self.open_session(&session).await;
        self.core().settle_precompute().await;
        // 枠を作った後の、次のターンを先に処理させる要求 (05 §4.5) を飛ばしたまま止め、先読みの終わりを待たずに次の
        // 段へ進む (飛んでいる先読み)。止める操作 (忘れる) は task を取り消し、世代を上げるだけの操作 (private) の後は
        // 次の `send` の前に放す。添えるものが無く枠を作らないときは、要求を出さずに先読みが終わるので、待たせ方を
        // 取り消す。
        self.shared.hang_next_warm();
        self.core().command(Command::InputIdle { text });
        let core = self.core().clone();
        let shared = self.shared.clone();
        let in_flight = async move {
            while !shared.warm_waiting() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        };
        tokio::select! {
            () = in_flight => {}
            () = core.settle_precompute() => self.shared.release_warm(),
        }
    }

    /// `delete_session`: そのセッションを開いて消す (`DeleteSession`、04 §7.1)。
    async fn delete_session(&mut self, op: &Table) {
        let session = str_of(op, "session").expect("session").to_owned();
        if !self.sessions.contains_key(&session) {
            self.fail(format!("delete_session: no session {session} in the case"));
            return;
        }
        self.open_session(&session).await;
        self.core().settle().await;
        let before = self.snapshot();
        self.core().command(Command::DeleteSession);
        let ev = self
            .event(|e| matches!(e, Event::SessionDeleted { .. } | Event::Rejected { .. }))
            .await;
        self.core().settle().await;
        let n = self.requests();
        if let Event::Rejected { error } = ev {
            self.refuse("delete_session", error.key, &before);
        } else if !self.defer_start {
            // 削除は単位と導出の指紋を消し、全件の導き直しは次の導出 (裏の処理の手順) で行う (04 §7.1 の「セッションの
            // 削除の core での細目」)。走らせる側は裏の処理を止めているので、削除の後に 1 回流して導き直させる (LLM の
            // 要求が出ないことは、全件に当てる確かめで見る)。
            self.background().await;
        }
        self.governed_at = Some(n);
    }

    async fn send(&mut self, op: &Table) {
        let session = str_of(op, "session").expect("session").to_owned();
        let text = str_of(op, "text").expect("text").to_owned();
        // 飛んだままの先読みを放す (世代を上げるだけの操作の後も、送る前の待ち合わせが終わるように)。
        self.shared.release_warm();
        self.open_session(&session).await;
        self.shared.push(Answer::Reply, None, finished(REPLY));
        self.core().command(Command::Send {
            text: text.clone(),
            long_inputs: Vec::new(),
        });
        self.event(|e| matches!(e, Event::ResponseFinished { .. } | Event::Rejected { .. }))
            .await;
        self.core().settle().await;
        if self.shared.left() > 0 {
            self.fail(format!("send {text}: no answer was requested"));
            self.shared.clear();
        }
        let last = self
            .shared
            .log()
            .into_iter()
            .rev()
            .find(|l| l.answer == Some(Answer::Reply));
        self.chat_request = last.as_ref().map(|l| request_text(&l.request));
        self.chat_messages = last
            .map(|l| {
                l.request
                    .messages
                    .into_iter()
                    .map(|m| (m.role, m.content))
                    .collect()
            })
            .unwrap_or_default();
    }

    /// `export`: コアを閉じて、`evorag export` と同じ関数 (`evorag_store::export::export` に、コアのメモリの層の
    /// 確かめ `ExportFilter` を渡す) で書き出す (03 §11。書き出しは TUI を閉じてから行うので、自分では当て直さない)。
    /// 断られたら理由を覚える (`refused`)。
    async fn export(&mut self) {
        use evorag_store::export::{ExportError, ExportOptions, export};
        self.close().await;
        let label = format!("case-{}-export", self.case.to_lowercase());
        let label: String = label
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let dir = self.exports.get_or_insert_with(|| TempDir::new(&label));
        self.export_no += 1;
        let out = dir.path().join(format!("out{}", self.export_no));
        let checks = evorag_core::export_checks::ExportFilter::new();
        // 書かない種類は `evorag export` と同じ (作り直せる派生の記録と手順の記録、03 §11)。
        let opts = ExportOptions {
            evorag_version: "0.5.0",
            now_ms: self.now,
            exclude: evorag_core::export_checks::EXPORT_EXCLUDED_KINDS,
            checks: &checks,
        };
        match export(&self.root, &out, &opts) {
            Ok(_) => self.exported = Some(out),
            // 当て直しの済んでいない忘れると、取り込んでいないジャーナルの行は、03 §11 の同じ断り (evorag を一度
            // 起動して済ませる) なので、どちらも `reapply_pending` にする (README の `refused`)。
            Err(ExportError::PendingForget | ExportError::PendingJournal { .. }) => {
                self.refused = Some(("reapply_pending", Some(out)));
            }
            Err(e) => self.fail(format!("export: {e}")),
        }
    }

    async fn quarantine(&mut self, op: &Table) {
        let copy = op.get("copy").and_then(Value::as_bool) == Some(true);
        let (kind, id) = if let Some(t) = str_of(op, "turn") {
            (KIND_TURN, self.names.get(t).copied())
        } else if let Some(l) = str_of(op, "ledger") {
            (evorag_memory::KIND_PROPOSAL, self.ledgers.get(l).copied())
        } else {
            self.fail("quarantine names neither a turn nor a ledger");
            return;
        };
        let Some(id) = id else {
            self.fail("quarantine names an unknown record");
            return;
        };
        self.seed().await.quarantine(kind, id, copy);
    }

    // ---- 期待 ----

    async fn expect(&mut self, e: &Table) {
        if let Some(m) = str_of(e, "mode")
            && Some(m) != self.mode
        {
            return;
        }
        if e.contains_key("point")
            && !strings(e.get("point"))
                .iter()
                .any(|p| Some(p.as_str()) == self.point.as_deref())
        {
            return;
        }
        // 取り込みの前 (v0.4 の根) と reset の後は、コアを起動しない (起動すると、v0.4 の根は取り込むかを尋ね、消した
        // 根は新しく作る)。フォルダの外から見る項目だけを比べる。
        if self.v04 || self.was_reset {
            for k in e.keys() {
                if !ROOT_ITEMS.contains(&k.as_str())
                    && !["mode", "point"].contains(&k.as_str())
                    && !skipped(&self.case, k)
                {
                    self.fail(format!(
                        "`{k}` needs the core, which does not start before the import or after a reset"
                    ));
                }
            }
            self.compare_root_items(e).await;
            return;
        }
        // 書き出しの結果だけを見る期待は、コアを起動しない (起動すると当て直すので、続く `restart` の段の前の状態を
        // 変える)。
        const OFFLINE: &[&str] = &["mode", "point", "refused", "export"];
        if e.keys().all(|k| OFFLINE.contains(&k.as_str())) {
            self.compare_exported(e);
            return;
        }
        self.up().await;
        self.core().settle().await;
        const KNOWN: &[&str] = &[
            "refused",
            "export",
            "b2_request",
            "history",
            "mode",
            "label",
            "units",
            "not_live",
            "profile",
            "turns",
            "recall",
            "requests",
            "ledgers",
            "seg_keys",
            "unit_keys",
            "ends",
            "scan",
            "chunks",
            "chat_request",
            "quarantine",
            "needs_call",
            "journal",
            "backups",
            "events",
            "events_absent",
            "prefetch_used",
            "point",
            "same_as",
            "doctor",
            "doctor_absent",
            "old_root",
            "new_root",
            "root",
            "others_intact",
            "config_kept",
            "exit",
            "stop_within_ms",
            "fingerprint",
            "plan",
            "aborted",
            "directives",
            "counts",
        ];
        for k in e.keys() {
            if !KNOWN.contains(&k.as_str()) && !skipped(&self.case, k) {
                self.fail(format!("the runner does not compare `{k}`"));
            }
        }
        self.check_governed();
        let units = self.units();
        if let Some(want) = e.get("units").and_then(Value::as_array)
            && !skipped(&self.case, "units")
        {
            self.compare_units(&units, want);
        }
        for w in strings(e.get("not_live")) {
            if units
                .iter()
                .any(|(_, b)| b.state == Some(UnitState::Live) && unit_tag(b) == w)
            {
                self.fail(format!("not_live: {w} is live"));
            }
        }
        if let Some(want) = e.get("profile") {
            self.compare_profile(&units, want).await;
        }
        if let Some(want) = e.get("turns").and_then(Value::as_array) {
            self.compare_turns(want);
        }
        if let Some(want) = e.get("recall").and_then(Value::as_array) {
            self.compare_recall(want);
        }
        if let Some(n) = e.get("requests").and_then(Value::as_integer)
            && !skipped(&self.case, "requests")
        {
            let have = (self.requests() - self.seen_requests) + (self.embeds() - self.seen_embeds);
            if i64::try_from(have).ok() != Some(n) {
                self.fail(format!("requests: {have}, want {n}"));
            }
        }
        if let Some(want) = e.get("ledgers").and_then(Value::as_array) {
            self.compare_ledgers(want);
        }
        if let Some(want) = e.get("seg_keys").and_then(Value::as_table) {
            self.compare_seg_keys(want);
        }
        if let Some(want) = e.get("unit_keys") {
            let mut have = self.core().indexed_unit_key_texts();
            have.sort();
            let mut want = strings(Some(want));
            want.sort();
            if have != want {
                self.fail(format!("unit_keys: {have:?}"));
            }
        }
        if let Some(want) = e.get("ends").and_then(Value::as_array) {
            self.compare_ends(want);
        }
        if let Some(want) = e.get("chunks").and_then(Value::as_array) {
            self.compare_chunks(want);
        }
        if let Some(want) = e.get("chat_request").and_then(Value::as_table)
            && !skipped(&self.case, "chat_request")
        {
            self.compare_chat_request(want);
        }
        if let Some(want) = e.get("history").and_then(Value::as_array) {
            self.compare_history(want);
        }
        if let Some(want) = e.get("b2_request").and_then(Value::as_table) {
            self.compare_b2_request(want);
        }
        if let Some(want) = e.get("directives").and_then(Value::as_array) {
            self.compare_directives(want);
        }
        if let Some(want) = e.get("plan").and_then(Value::as_table) {
            self.compare_plan(want);
        }
        let want_aborted = e.get("aborted").and_then(Value::as_bool) == Some(true);
        match (self.aborted.take(), want_aborted) {
            (Some(_), true) | (None, false) => {}
            (Some(why), false) => self.fail(why),
            (None, true) => self.fail("aborted: the operation was not aborted"),
        }
        if let Some(want) = e.get("counts").and_then(Value::as_table) {
            self.compare_counts(want);
        }
        let fingerprint = self.fingerprint();
        if let Some(want) = str_of(e, "fingerprint") {
            match (self.fingerprint_seen.clone(), want) {
                (None, _) => self.fail("fingerprint: no expectation before"),
                (Some(before), "same") if before != fingerprint => {
                    self.fail("fingerprint: changed");
                }
                (Some(before), "changed") if before == fingerprint => {
                    self.fail("fingerprint: the same");
                }
                (_, "same" | "changed") => {}
                (_, other) => self.fail(format!("fingerprint: unknown `{other}`")),
            }
        }
        self.fingerprint_seen = Some(fingerprint);
        self.compare_exported(e);
        if let Some(want) = e.get("quarantine").and_then(Value::as_array) {
            self.compare_quarantine(want);
        }
        if let Some(want) = e.get("needs_call") {
            let ids = self.core().segments_to_call();
            let have: BTreeSet<String> = ids.iter().map(|id| self.segment_name(*id)).collect();
            let want: BTreeSet<String> = strings(Some(want)).into_iter().collect();
            if have != want {
                self.fail(format!("needs_call: {have:?}"));
            }
        }
        if let Some(want) = e.get("journal").and_then(Value::as_table) {
            self.compare_journal(want);
        }
        if let Some(want) = e.get("backups").and_then(Value::as_array) {
            self.compare_backups(want);
        }
        self.compare_root_items(e).await;
        if let Some(want) = e.get("exit").and_then(Value::as_integer)
            && !skipped(&self.case, "exit")
        {
            match self.exit {
                Some(have) if have == want => {}
                Some(have) => self.fail(format!("exit: {have}")),
                None => self.fail("exit: no command ran before"),
            }
        }
        if let Some(limit) = e.get("stop_within_ms").and_then(Value::as_integer) {
            match self.stop_ms {
                Some(ms) if i128::try_from(ms).is_ok_and(|ms| ms <= i128::from(limit)) => {}
                Some(ms) => self.fail(format!("stop_within_ms: stopped after {ms} ms")),
                None => self.fail("stop_within_ms: no background request was stopped"),
            }
        }
        let mut points = std::mem::take(&mut self.points);
        points.extend(self.core().take_points());
        if let Some(want) = e.get("events") {
            let want = strings(Some(want));
            let mut at = points.iter();
            if !want.iter().all(|w| at.any(|p| p == w)) {
                self.fail(format!("events: {points:?}"));
            }
        }
        for w in strings(e.get("events_absent")) {
            if points.contains(&w.as_str()) {
                self.fail(format!("events_absent: {w} happened"));
            }
        }
        if let Some(used) = e.get("prefetch_used").and_then(Value::as_bool)
            && used != points.contains(&"prefetch_used")
        {
            self.fail(format!("prefetch_used: {}", !used));
        }
        if let Some(label) = str_of(e, "same_as") {
            match self.labels.get(label).cloned() {
                Some(before) if before == self.derived_state() => {}
                Some(_) => self.fail(format!("same_as: differs from {label}")),
                None => self.fail(format!("same_as: no label {label} before")),
            }
        }
        for item in strings(e.get("doctor")) {
            let have = match item.as_str() {
                "journal_incomplete_group" => self.incomplete_groups > 0,
                _ => {
                    self.fail(format!("doctor: the runner does not read `{item}`"));
                    continue;
                }
            };
            if !have {
                self.fail(format!("doctor: {item} is not reported"));
            }
        }
        for item in strings(e.get("doctor_absent")) {
            let have = match item.as_str() {
                "journal_incomplete_group" => self.incomplete_groups > 0,
                _ => {
                    self.fail(format!("doctor_absent: the runner does not read `{item}`"));
                    continue;
                }
            };
            if have {
                self.fail(format!("doctor: {item} is reported"));
            }
        }
        if let Some(label) = str_of(e, "label") {
            let state = self.derived_state();
            self.labels.insert(label.to_owned(), state);
            let part = self.profile_part();
            self.profile_parts.insert(label.to_owned(), part);
        }
        let seen: Vec<(String, Option<String>)> = self
            .ledgers
            .iter()
            .map(|(n, id)| (n.clone(), self.ledger_json(*id)))
            .collect();
        for (n, json) in seen {
            match json {
                Some(j) => self.ledger_seen.insert(n, j),
                None => self.ledger_seen.remove(&n),
            };
        }
        if let Some(want) = e.get("scan").and_then(Value::as_table) {
            self.scan(want, &units).await;
        }
        self.seen_requests = self.requests();
        self.seen_embeds = self.embeds();
    }

    /// 忘れる・private・削除の後は、次の期待 (か、事例が区切りを呼ぶ段) までに B2 の要求が出ない (04 §7.2 の台帳の
    /// 掃除、AC-FR-318-2)。
    fn check_governed(&mut self) {
        if let Some(n) = self.governed_at.take() {
            let b2 = self.shared.log()[n..]
                .iter()
                .filter(|l| l.answer != Some(Answer::Reply))
                .count();
            if b2 > 0 {
                self.fail(format!("{b2} B2 requests after the governance operation"));
            }
        }
    }

    fn segment_name(&self, id: Id) -> String {
        self.segments
            .iter()
            .find(|(_, p)| evorag_memory::segment_id(p[0]) == id)
            .map_or_else(|| id.to_string(), |(k, _)| k.clone())
    }

    /// 台帳の記録の JSON (無い・読めなければ `None`)。
    fn ledger_json(&self, id: Id) -> Option<String> {
        self.core()
            .records(evorag_memory::KIND_PROPOSAL)
            .into_iter()
            .find(|e| e.id == id)
            .map(|e| evorag_store::envelope_to_json(&e).to_string())
    }

    /// 単位の記録と導出の指紋 (`same_as` で比べる)。
    fn derived_state(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .core()
            .records(KIND_UNIT)
            .iter()
            .map(|e| evorag_store::envelope_to_json(e).to_string())
            .collect();
        out.push(format!(
            "fingerprint {:?}",
            self.core()
                .meta_value(evorag_store::meta::DERIVE_FINGERPRINT)
        ));
        out
    }

    fn units(&self) -> Vec<(Id, UnitBody)> {
        self.core()
            .records(KIND_UNIT)
            .into_iter()
            .filter_map(|e| Some((e.id, e.body_as::<UnitBody>().ok()?)))
            .collect()
    }

    fn compare_units(&mut self, units: &[(Id, UnitBody)], want: &[Value]) {
        let mut left: Vec<&UnitBody> = units.iter().map(|(_, b)| b).collect();
        let by_id: BTreeMap<Id, &UnitBody> = units.iter().map(|(id, b)| (*id, b)).collect();
        for w in want {
            let w = w.as_table().expect("a unit");
            let s = |k: &str, d: &'static str| str_of(w, k).unwrap_or(d).to_owned();
            let tag = format!(
                "{}/{}={}",
                s("entity", "self"),
                s("aspect", ""),
                s("value", "")
            );
            let anchors: Option<BTreeSet<String>> = w
                .get("anchors")
                .map(|a| strings(Some(a)).into_iter().collect());
            let pos = left.iter().position(|b| {
                let state = b.state.map(|st| match st {
                    UnitState::Live => "Live",
                    UnitState::Contested => "Contested",
                    UnitState::Superseded => "Superseded",
                });
                let layer = match b.layer {
                    evorag_memory::UnitLayer::World => "world",
                    evorag_memory::UnitLayer::Episode => "episode",
                };
                let tense = match b.tense {
                    UnitTense::Current => "current",
                    UnitTense::Past => "past",
                    UnitTense::Planned => "planned",
                };
                let have_anchors: BTreeSet<String> = b
                    .anchors
                    .iter()
                    .map(|a| self.name_of_turn(a.turn))
                    .collect();
                let other = |id: Option<Id>| {
                    id.and_then(|i| by_id.get(&i).map(|u| u.value.clone()))
                        .unwrap_or_else(|| "(none)".into())
                };
                layer == s("layer", "world")
                    && b.entity == s("entity", "self")
                    && b.aspect == s("aspect", "")
                    && b.free == w.get("free").and_then(Value::as_bool).unwrap_or(false)
                    && b.value == s("value", "")
                    && state == str_of(w, "state")
                    && tense == s("tense", "current")
                    && b.private == w.get("private").and_then(Value::as_bool).unwrap_or(false)
                    && anchors.as_ref().is_none_or(|a| *a == have_anchors)
                    && str_of(w, "by").is_none_or(|v| other(b.by) == v)
                    && str_of(w, "against").is_none_or(|v| other(b.against) == v)
            });
            if w.contains_key("when") {
                self.fail(format!("units: the runner does not compare `when` ({tag})"));
            }
            match pos {
                Some(i) => {
                    left.remove(i);
                }
                None => self.fail(format!("units: no unit {tag} as written")),
            }
        }
        for b in left {
            let tag = unit_tag(b);
            self.fail(format!("units: an extra unit {tag}"));
        }
    }

    /// プロファイルの行を比べる (README の `profile`): 属性と entity の組の並びは順で、同じ組の中は集合で比べる。
    async fn compare_profile(&mut self, units: &[(Id, UnitBody)], want: &Value) {
        let placed = self.core().profile_units().await;
        if let Some(t) = want.as_table() {
            if t.get("absent").and_then(Value::as_bool) == Some(true)
                && placed.as_ref().is_some_and(|p| !p.is_empty())
            {
                self.fail("profile: placed");
            }
            return;
        }
        let Some(placed) = placed else {
            self.fail("profile: not placed");
            return;
        };
        let tags: Vec<String> = placed
            .iter()
            .filter_map(|id| units.iter().find(|(u, _)| u == id))
            .map(|(_, b)| unit_tag(b))
            .collect();
        let want = strings(Some(want));
        let grouped = |rows: &[String]| -> Vec<(String, BTreeSet<String>)> {
            let mut out: Vec<(String, BTreeSet<String>)> = Vec::new();
            for r in rows {
                let group = r.split_once('=').map_or(r.as_str(), |(g, _)| g).to_owned();
                match out.last_mut() {
                    Some((g, set)) if *g == group => {
                        set.insert(r.clone());
                    }
                    _ => out.push((group, BTreeSet::from([r.clone()]))),
                }
            }
            out
        };
        if grouped(&tags) != grouped(&want) {
            self.fail(format!("profile: {tags:?}"));
        }
    }

    fn turn_record(&self, id: Id) -> Option<(String, u32)> {
        self.core()
            .records(KIND_TURN)
            .into_iter()
            .find(|e| e.id == id)
            .and_then(|e| {
                let rev = evorag_memory::turn_rev(&e);
                e.body_as::<TurnBody>().ok().map(|b| (b.text, rev))
            })
    }

    fn compare_turns(&mut self, want: &[Value]) {
        for w in want {
            let w = w.as_table().expect("a turn");
            let name = str_of(w, "id").expect("id");
            if skipped(&self.case, &format!("turns.{name}")) {
                continue;
            }
            let Some(id) = self.names.get(name).copied() else {
                self.fail(format!("turns: no turn {name} in the case"));
                continue;
            };
            let Some((text, rev)) = self.turn_record(id) else {
                self.fail(format!("turns: {name} cannot be read"));
                continue;
            };
            if str_of(w, "text").is_some_and(|t| t != text) {
                self.fail(format!("turns: {name} text {text:?}"));
            }
            if let Some(r) = w.get("rev").and_then(Value::as_integer)
                && r != i64::from(rev)
            {
                self.fail(format!("turns: {name} rev {rev}"));
            }
        }
    }

    fn compare_recall(&mut self, want: &[Value]) {
        for w in want {
            let w = w.as_table().expect("a recall");
            let name = str_of(w, "turn").expect("turn");
            let id = self.names[name];
            let (user, index) = match self.reply_of.get(&id) {
                Some(u) => (*u, 1),
                None => (id, 0),
            };
            let shown = self.core().masked_exchange(user).unwrap_or_default();
            let text = shown.get(index).cloned().unwrap_or_default();
            if Some(text.as_str()) != str_of(w, "text") {
                self.fail(format!("recall: {name} text {text:?}"));
            }
        }
    }

    fn compare_ledgers(&mut self, want: &[Value]) {
        let bodies: BTreeMap<Id, LedgerBody> = self.core().ledger_bodies().into_iter().collect();
        for w in want {
            let w = w.as_table().expect("a ledger");
            let name = str_of(w, "name").expect("name");
            let Some(id) = self.ledgers.get(name).copied() else {
                self.fail(format!("ledgers: no ledger {name} in the case"));
                continue;
            };
            let body = bodies.get(&id);
            let present = w.get("present").and_then(Value::as_bool).unwrap_or(true);
            if present != body.is_some() {
                self.fail(format!("ledgers: {name} present is {}", body.is_some()));
            }
            let Some(b) = body else { continue };
            let case = self.case.clone();
            let check = |field: &str| {
                w.contains_key(field) && !skipped(&case, &format!("ledgers.{name}.{field}"))
            };
            if w.get("unchanged").and_then(Value::as_bool) == Some(true)
                && self.ledger_json(id) != self.ledger_seen.get(name).cloned()
            {
                self.fail(format!("ledgers: {name} changed"));
            }
            if let Some(u) = w.get("units").filter(|_| check("units")) {
                let have = ledger_units(b);
                if have != strings(Some(u)) {
                    self.fail(format!("ledgers: {name} units {have:?}"));
                }
            }
            if let Some(k) = w.get("keys").filter(|_| check("keys")) {
                let have = ledger_keys(b);
                if have != strings(Some(k)) {
                    self.fail(format!("ledgers: {name} keys {have:?}"));
                }
            }
            let ints = |v: &Value| -> Vec<i64> {
                v.as_array()
                    .map(|a| a.iter().filter_map(Value::as_integer).collect())
                    .unwrap_or_default()
            };
            if let Some(c) = w.get("corrections").filter(|_| check("corrections")) {
                let have = ledger_corrections(b);
                if have != ints(c) {
                    self.fail(format!("ledgers: {name} corrections {have:?}"));
                }
            }
            if let Some(c) = w.get("corr").filter(|_| check("corr")) {
                let have: Vec<i64> = b.inputs.corr.iter().map(|c| i64::from(c.id)).collect();
                if have != ints(c) {
                    self.fail(format!("ledgers: {name} corr {have:?}"));
                }
            }
            if let Some(n) = w.get("scrubbed").and_then(Value::as_integer)
                && check("scrubbed")
                && n != i64::from(b.scrubbed)
            {
                self.fail(format!("ledgers: {name} scrubbed {}", b.scrubbed));
            }
            if let Some(h) = str_of(w, "input_hash") {
                let have = if b.inputs.input_hash.is_some() {
                    "set"
                } else {
                    "null"
                };
                if h != have {
                    self.fail(format!("ledgers: {name} input_hash {have}"));
                }
            }
            if let Some(s) = str_of(w, "status")
                && s != b.status
            {
                self.fail(format!("ledgers: {name} status {}", b.status));
            }
            if let Some(r) = w.get("rev").and_then(Value::as_table) {
                let mut have: BTreeMap<String, u32> = BTreeMap::new();
                for s in &b.sentences {
                    have.insert(self.name_of_turn(s.turn), s.rev);
                }
                let want: BTreeMap<String, u32> = r
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            u32::try_from(v.as_integer().expect("a rev")).expect("fits"),
                        )
                    })
                    .collect();
                if have != want {
                    self.fail(format!("ledgers: {name} rev {have:?}"));
                }
            }
        }
    }

    fn compare_seg_keys(&mut self, want: &Table) {
        let indexed: BTreeMap<Id, Vec<String>> =
            self.core().indexed_segment_keys().into_iter().collect();
        for (name, keys) in want {
            let Some(pairs) = self.segments.get(name) else {
                self.fail(format!("seg_keys: no segment {name} in the case"));
                continue;
            };
            if skipped(&self.case, &format!("seg_keys.{name}")) {
                continue;
            }
            let id = evorag_memory::segment_id(pairs[0]);
            let mut have = indexed.get(&id).cloned().unwrap_or_default();
            have.sort();
            let mut want = strings(Some(keys));
            want.sort();
            if have != want {
                self.fail(format!("seg_keys: {name} {have:?}"));
            }
        }
    }

    fn directives(&self) -> Vec<(Id, DirectiveBody)> {
        self.core()
            .records(KIND_DIRECTIVE)
            .into_iter()
            .filter_map(|e| Some((e.id, e.body_as::<DirectiveBody>().ok()?)))
            .collect()
    }

    fn compare_ends(&mut self, want: &[Value]) {
        let ends: Vec<(Id, DirectiveBody)> = self
            .directives()
            .into_iter()
            .filter(|(_, b)| b.op() == DirectiveOp::End)
            .collect();
        if ends.len() != want.len() {
            self.fail(format!("ends: {} ends, want {}", ends.len(), want.len()));
        }
        let key = self.key.clone().expect("a key");
        // 採る・戻すの指示の ID (04 §7.4: `end` の位置になりうる)。
        let adoptions: BTreeMap<Id, &str> = self
            .directives()
            .into_iter()
            .filter_map(|(id, b)| match b.op() {
                DirectiveOp::Accept => Some((id, "(accept)")),
                DirectiveOp::Revert => Some((id, "(revert)")),
                _ => None,
            })
            .collect();
        for w in want {
            let w = w.as_table().expect("an end");
            let aspect = str_of(w, "aspect").expect("aspect");
            let free = w.get("free").and_then(Value::as_bool) == Some(true);
            let mac = evorag_memory::aspect_key(&key, aspect).to_hex();
            let vk = evorag_memory::value_key(&key, str_of(w, "value").expect("value")).to_hex();
            let origin = str_of(w, "origin").unwrap_or("user");
            let turn = str_of(w, "turn").expect("turn");
            let found = ends.iter().any(|(id, b)| {
                let at_name = match b.turn {
                    None => "(self)".to_owned(),
                    Some(t) => adoptions
                        .get(&t)
                        .map_or_else(|| self.name_of_turn(t), |n| (*n).to_owned()),
                };
                let _ = id;
                (if free {
                    b.aspect_mac.as_deref() == Some(mac.as_str())
                } else {
                    b.aspect.as_deref() == Some(aspect)
                }) && b.vks.contains(&vk)
                    && b.origin().name() == origin
                    && at_name == turn
            });
            if !found {
                self.fail(format!("ends: no end {aspect} at {turn} ({origin})"));
            }
        }
    }

    fn compare_chunks(&mut self, want: &[Value]) {
        let lexical = self.core().lexical_ids();
        let chunks: Vec<(Id, ChunkBody)> = self
            .core()
            .records(KIND_CHUNK)
            .into_iter()
            .filter_map(|e| Some((e.id, e.body_as::<ChunkBody>().ok()?)))
            .collect();
        for w in want {
            let w = w.as_table().expect("a chunk");
            let name = str_of(w, "turn").expect("turn");
            let rev = u32::try_from(w["rev"].as_integer().expect("rev")).expect("fits");
            let turn = self.names[name];
            let mine: Vec<&(Id, ChunkBody)> =
                chunks.iter().filter(|(_, b)| b.turn == turn).collect();
            if mine.is_empty() {
                self.fail(format!("chunks: {name} has no chunk"));
            }
            for (id, b) in &mine {
                let have = b.src_rev.unwrap_or(0);
                if have != rev {
                    self.fail(format!("chunks: {name} has a chunk of rev {have}"));
                }
                if !lexical.contains(id) {
                    self.fail(format!(
                        "chunks: a chunk of {name} is not in the lexical index"
                    ));
                }
            }
            let stale = self
                .old_chunks
                .iter()
                .filter(|(t, id, r)| *t == turn && *r != rev && lexical.contains(id))
                .count();
            if stale > 0 {
                self.fail(format!(
                    "chunks: {stale} chunks of {name} from another rev stay in the lexical index"
                ));
            }
        }
    }

    fn compare_chat_request(&mut self, want: &Table) {
        let Some(text) = self.chat_request.clone() else {
            self.fail("chat_request: no request");
            return;
        };
        for p in strings(want.get("present")) {
            if !text.contains(&p) {
                self.fail(format!("chat_request: {p} is not in the request"));
            }
        }
        for a in strings(want.get("absent")) {
            if text.contains(&a) {
                self.fail(format!("chat_request: {a} is in the request"));
            }
        }
        if let Some(label) = str_of(want, "profile_same_as") {
            match self.profile_parts.get(label).cloned() {
                None => self.fail(format!("chat_request: no label {label} before")),
                Some(None) => self.fail(format!(
                    "chat_request: the request at {label} had no profile"
                )),
                Some(Some(before)) => match self.profile_part() {
                    Some(now) if now == before => {}
                    Some(_) => self.fail(format!(
                        "chat_request: the profile differs from the one at {label}"
                    )),
                    None => self.fail("chat_request: the request has no profile"),
                },
            }
        }
    }

    /// 直前の `send` の要求のプロファイルの部分 (システムプロンプトの、前置き [`evorag_memory::profile::head`] から
    /// 表の終わりまで。04 §5.4、05 §4.1)。要求が無いか、プロファイルが置かれていなければ `None`。
    fn profile_part(&self) -> Option<String> {
        let head = evorag_memory::profile::head(self.lang);
        self.chat_messages
            .iter()
            .filter(|(r, _)| *r == Role::System)
            .find_map(|(_, text)| {
                let rest = &text[text.find(head)?..];
                Some(rest.split("\n\n").next().unwrap_or(rest).to_owned())
            })
    }

    /// `counts`: 導出で数えた理由の件数。コアが指紋と一緒に記録した件数 (`memory.derive_fingerprint` の `counts`
    /// の関門 (`gates`)・訂正 (`corrections`)・別に数える理由 (`notes`)、04 §5.3 の「数えた理由の名前」) と比べる。
    /// 記録に無い理由は 0。
    fn compare_counts(&mut self, want: &Table) {
        let recorded: Option<Json> = self
            .core()
            .meta_value(evorag_store::meta::DERIVE_FINGERPRINT)
            .and_then(|raw| serde_json::from_str(&raw).ok());
        let Some(counts) = recorded.as_ref().and_then(|v| v.get("counts")) else {
            self.fail("counts: no derive fingerprint is recorded");
            return;
        };
        for (name, n) in want {
            let have = ["gates", "corrections", "notes"]
                .iter()
                .find_map(|part| counts.get(part)?.get(name.as_str())?.as_u64())
                .unwrap_or(0);
            if i64::try_from(have).ok() != n.as_integer() {
                self.fail(format!("count {name}: {have}"));
            }
        }
    }

    /// 記録した導出の指紋 (`memory.derive_fingerprint` の `fingerprint`。無ければ `None`)。
    fn fingerprint(&self) -> Option<String> {
        let raw = self
            .core()
            .meta_value(evorag_store::meta::DERIVE_FINGERPRINT)?;
        let v: Json = serde_json::from_str(&raw).ok()?;
        v.get("fingerprint")
            .and_then(Json::as_str)
            .map(str::to_owned)
    }

    /// `directives`: 足された指示 (`end` を除く) に、書いた項目が合うものがある。値は値の鍵で、自由記述の属性は
    /// 属性の鍵で比べる。
    fn compare_directives(&mut self, want: &[Value]) {
        let key = self.key.clone().expect("a key");
        let all: Vec<DirectiveBody> = self
            .directives()
            .into_iter()
            .map(|(_, b)| b)
            .filter(|b| b.op() != DirectiveOp::End)
            .collect();
        for w in want {
            let w = w.as_table().expect("a directive");
            let op = str_of(w, "op").expect("op");
            let entity = str_of(w, "entity").unwrap_or("self");
            let found = all.iter().any(|b| {
                b.op == op
                    && b.entity.as_deref() == Some(entity)
                    && str_of(w, "aspect").is_none_or(|a| {
                        b.aspect.as_deref() == Some(a)
                            || b.aspect_mac.as_deref()
                                == Some(evorag_memory::aspect_key(&key, a).to_hex().as_str())
                    })
                    && str_of(w, "value")
                        .is_none_or(|v| b.vks.contains(&evorag_memory::value_key(&key, v).to_hex()))
                    && str_of(w, "scope").is_none_or(|s| b.scope.as_deref() == Some(s))
                    && str_of(w, "origin").is_none_or(|o| b.origin().name() == o)
            });
            if !found {
                let aspect = str_of(w, "aspect").unwrap_or("");
                self.fail(format!("directives: no {op} directive {entity}/{aspect}"));
            }
        }
    }

    /// `plan`: 直前の忘れるの見本。
    fn compare_plan(&mut self, want: &Table) {
        let Some(p) = self.preview.clone() else {
            self.fail("plan: no forget before");
            return;
        };
        if let Some(a) = want.get("affected") {
            let have: BTreeSet<String> = p.affected.iter().map(|l| ref_group(&l.key)).collect();
            let want: BTreeSet<String> = strings(Some(a)).into_iter().collect();
            if have != want {
                self.fail(format!("plan: affected {have:?}"));
            }
        }
        for k in ["others", "warnings"] {
            if want.contains_key(k) {
                self.fail(format!("plan: the runner does not compare `{k}`"));
            }
        }
    }

    /// `history`: 直前の `send` の要求の、今のセッションの履歴のメッセージ (system と最後の利用者の発話を除く) に、
    /// 書いたターンの本文が、その役割で書いた順に現れる。
    fn compare_history(&mut self, want: &[Value]) {
        let messages = self.chat_messages.clone();
        let Some(((last_role, _), rest)) = messages.split_last() else {
            self.fail("history: no request");
            return;
        };
        if *last_role != Role::User {
            self.fail("history: the request does not end with the utterance");
        }
        let history: Vec<(Role, String)> = rest
            .iter()
            .filter(|(r, _)| *r != Role::System)
            .cloned()
            .collect();
        let mut at = history.iter();
        for w in want {
            let w = w.as_table().expect("a history turn");
            let name = str_of(w, "turn").expect("turn");
            let text = str_of(w, "text").expect("text");
            if skipped(&self.case, &format!("history.{name}")) {
                continue;
            }
            let Some(id) = self.names.get(name).copied() else {
                self.fail(format!("history: no turn {name} in the case"));
                continue;
            };
            let role = if self.reply_of.contains_key(&id) {
                Role::Assistant
            } else {
                Role::User
            };
            // 利用者の発話は、記録した時刻から作った日時の前置き `[<日時>] ` を付けて送る (05 §4.1 の 5)。前置きの
            // 後の本文を比べる。
            let sent = |t: &str| {
                t == text
                    || t.strip_suffix(text)
                        .is_some_and(|p| p.starts_with('[') && p.ends_with("] "))
            };
            if !at.any(|(r, t)| *r == role && sent(t)) {
                let have: Vec<&str> = history.iter().map(|(_, t)| t.as_str()).collect();
                self.fail(format!("history: {name} is not sent as written ({have:?})"));
                return;
            }
        }
    }

    /// `b2_request`: その区切りの最後の呼び出しの要求の本文。
    fn compare_b2_request(&mut self, want: &Table) {
        let seg = str_of(want, "seg").expect("seg");
        let Some(text) = self.b2_requests.get(seg).cloned() else {
            self.fail(format!("b2_request: no request for {seg}"));
            return;
        };
        for p in strings(want.get("present")) {
            if !text.contains(&p) {
                self.fail(format!("b2_request: {p} is not in the request for {seg}"));
            }
        }
        for a in strings(want.get("absent")) {
            if text.contains(&a) {
                self.fail(format!("b2_request: {a} is in the request for {seg}"));
            }
        }
    }

    /// 書き出しの記録 (`<kind>.jsonl` の先頭の行の後の封筒)。
    fn exported_records(dir: &Path) -> Vec<evorag_store::Envelope> {
        let mut out = Vec::new();
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .map(|rd| rd.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        files.sort();
        for f in files
            .iter()
            .filter(|f| f.extension().is_some_and(|x| x == "jsonl"))
        {
            let text = std::fs::read_to_string(f).expect("an exported file");
            for line in text.lines().skip(1) {
                let v: Json = serde_json::from_str(line).expect("a JSON line");
                out.push(evorag_store::envelope_from_json(&v).expect("an envelope"));
            }
        }
        out
    }

    /// `refused` と `export`: 直前の操作が断られた理由 (書き出しは出力先を作らない。記録が変わらないことは断られた
    /// 時点で確かめる)、書き出した台帳・単位・指示。
    fn compare_exported(&mut self, e: &Table) {
        if let Some(want) = str_of(e, "refused") {
            match self.refused.clone() {
                Some((why, out)) => {
                    if why != want {
                        self.fail(format!("refused: {why}"));
                    }
                    if out.is_some_and(|o| o.exists()) {
                        self.fail("refused: the export made its output");
                    }
                }
                None => self.fail("refused: the last op was not refused"),
            }
        }
        let Some(want) = e.get("export").and_then(Value::as_table) else {
            return;
        };
        let Some(dir) = self.exported.clone().filter(|_| self.refused.is_none()) else {
            self.fail("export: nothing was exported");
            return;
        };
        let records = Self::exported_records(&dir);
        if let Some(ls) = want.get("ledgers").and_then(Value::as_table) {
            for (lname, lw) in ls {
                let lw = lw.as_table().expect("a ledger");
                let Some(id) = self.ledgers.get(lname).copied() else {
                    self.fail(format!("export: no ledger {lname} in the case"));
                    continue;
                };
                let Some(b) = records
                    .iter()
                    .find(|r| r.kind == evorag_memory::KIND_PROPOSAL && r.id == id)
                    .and_then(|r| r.body_as::<LedgerBody>().ok())
                else {
                    self.fail(format!("export: no ledger {lname}"));
                    continue;
                };
                if let Some(u) = lw.get("units")
                    && ledger_units(&b) != strings(Some(u))
                {
                    self.fail(format!("export: {lname} units {:?}", ledger_units(&b)));
                }
                if let Some(k) = lw.get("keys")
                    && ledger_keys(&b) != strings(Some(k))
                {
                    self.fail(format!("export: {lname} keys {:?}", ledger_keys(&b)));
                }
            }
        }
        if let Some(u) = want.get("units").and_then(Value::as_bool) {
            let have = records.iter().any(|r| r.kind == KIND_UNIT);
            if have != u {
                self.fail(format!("export: has units: {have}"));
            }
        }
        if let Some(d) = want.get("directives") {
            let have: BTreeSet<String> = records
                .iter()
                .filter(|r| r.kind == KIND_DIRECTIVE)
                .filter_map(|r| r.body_as::<DirectiveBody>().ok())
                .filter(|b| b.op() != DirectiveOp::End)
                .map(|b| b.op.clone())
                .collect();
            let want: BTreeSet<String> = strings(Some(d)).into_iter().collect();
            if have != want {
                self.fail(format!("export: directives {have:?}"));
            }
        }
    }

    fn compare_quarantine(&mut self, want: &[Value]) {
        let mut have: BTreeSet<String> = BTreeSet::new();
        for e in self.core().records(KIND_QUARANTINE) {
            let v = evorag_store::envelope_to_json(&e);
            let body = &v["body"];
            let kind = body["kind"].as_str().unwrap_or("").to_owned();
            let id: Option<Id> = body["id"].as_str().and_then(|s| s.parse().ok());
            let name = match (kind.as_str(), id) {
                ("turn", Some(id)) => format!("turn {}", self.name_of_turn(id)),
                ("proposal", Some(id)) => format!(
                    "ledger {}",
                    self.ledgers
                        .iter()
                        .find(|(_, l)| **l == id)
                        .map_or_else(|| id.to_string(), |(k, _)| k.clone())
                ),
                _ => format!("{kind} {id:?}"),
            };
            have.insert(name);
        }
        let want: BTreeSet<String> = want
            .iter()
            .filter_map(Value::as_table)
            .map(|t| {
                if let Some(n) = str_of(t, "turn") {
                    format!("turn {n}")
                } else {
                    format!("ledger {}", str_of(t, "ledger").unwrap_or(""))
                }
            })
            .collect();
        if have != want {
            self.fail(format!("quarantine: {have:?}"));
        }
    }

    fn compare_journal(&mut self, want: &Table) {
        let revs = evorag_store::inspect::journal_revs(
            &self.root,
            KIND_TURN,
            evorag_memory::TURN_REV_FIELD,
        )
        .expect("the journal");
        if let Some(puts) = want.get("turn_puts").and_then(Value::as_array) {
            for p in puts.iter().filter_map(Value::as_table) {
                let name = str_of(p, "id").expect("id");
                let id = self.names[name];
                let have: BTreeSet<u64> = revs.get(&id).into_iter().flatten().copied().collect();
                let want: BTreeSet<u64> = p["revs"]
                    .as_array()
                    .expect("revs")
                    .iter()
                    .filter_map(Value::as_integer)
                    .map(|r| u64::try_from(r).expect("fits"))
                    .collect();
                if have != want {
                    self.fail(format!("journal: {name} puts of revs {have:?}"));
                }
            }
        }
        if want.get("no_value_in_directives").and_then(Value::as_bool) == Some(true) {
            let values: Vec<String> = self
                .forgotten
                .iter()
                .chain(&self.markers)
                .cloned()
                .collect();
            let mut found = 0;
            for line in journal_lines(&self.root) {
                let Ok(v) = serde_json::from_str::<Json>(&line) else {
                    continue;
                };
                if v["env"]["kind"].as_str() == Some(KIND_DIRECTIVE)
                    && values.iter().any(|x| line.contains(x.as_str()))
                {
                    found += 1;
                }
            }
            if found > 0 {
                self.fail(format!("journal: {found} directive lines have a value"));
            }
        }
    }

    fn compare_backups(&mut self, want: &[Value]) {
        for w in want {
            let w = w.as_table().expect("a backup");
            let name = str_of(w, "name").expect("name");
            let Some((dir, hash)) = self.backups.get(name).cloned() else {
                self.fail(format!("backups: no backup {name} in the case"));
                continue;
            };
            let view = seed::read_backup(&dir);
            // 写し直した退避は中身が変わる (飛ばした退避は変わらない、03 §7.3)。DB のファイルのバイト列は、開く
            // だけで変わりうるので比べない。
            if let Some(r) = w.get("rewritten").and_then(Value::as_bool)
                && r != (view.digest != hash)
            {
                self.fail(format!(
                    "backups: {name} rewritten is {}",
                    view.digest != hash
                ));
            }
            if let Some(u) = w.get("units").and_then(Value::as_bool) {
                let have = view.records.iter().any(|e| e.kind == KIND_UNIT);
                if u != have {
                    self.fail(format!("backups: {name} has units: {have}"));
                }
            }
            if let Some(f) = w.get("fingerprint").and_then(Value::as_bool)
                && f != view.fingerprint
            {
                self.fail(format!(
                    "backups: {name} has a fingerprint: {}",
                    view.fingerprint
                ));
            }
            if let Some(ls) = w.get("ledgers").and_then(Value::as_table) {
                for (lname, lw) in ls {
                    let lw = lw.as_table().expect("a ledger");
                    let Some(id) = self.ledgers.get(lname).copied() else {
                        self.fail(format!("backups: no ledger {lname} in the case"));
                        continue;
                    };
                    let Some(b) = view
                        .records
                        .iter()
                        .find(|e| e.id == id)
                        .and_then(|e| e.body_as::<LedgerBody>().ok())
                    else {
                        self.fail(format!("backups: {name} has no ledger {lname}"));
                        continue;
                    };
                    if let Some(u) = lw.get("units")
                        && ledger_units(&b) != strings(Some(u))
                    {
                        self.fail(format!(
                            "backups: {name} {lname} units {:?}",
                            ledger_units(&b)
                        ));
                    }
                    if let Some(k) = lw.get("keys")
                        && ledger_keys(&b) != strings(Some(k))
                    {
                        self.fail(format!(
                            "backups: {name} {lname} keys {:?}",
                            ledger_keys(&b)
                        ));
                    }
                }
            }
            if let Some(ts) = w.get("turns").and_then(Value::as_array) {
                for t in ts.iter().filter_map(Value::as_table) {
                    let tname = str_of(t, "id").expect("id");
                    let id = self.names[tname];
                    let text = view
                        .records
                        .iter()
                        .find(|e| e.id == id)
                        .and_then(|e| e.body_as::<TurnBody>().ok())
                        .map(|b| b.text);
                    if text.as_deref() != str_of(t, "text") {
                        self.fail(format!("backups: {name} {tname} text {text:?}"));
                    }
                }
            }
        }
    }

    /// `old_root`: 古い根のフォルダがあるか (`exists`)、すべてのファイルの SHA-256 と更新時刻が比べる元 (取り込みの
    /// 前。`changed = true` の処分では v0.4 で使った後) と同じか (`intact`)。
    fn compare_old_root(&mut self, want: &Table) {
        let Some((old, before)) = self.old_root.clone() else {
            self.fail("old_root: no old root in the case");
            return;
        };
        if let Some(exists) = want.get("exists").and_then(Value::as_bool)
            && old.exists() != exists
        {
            self.fail(format!("old_root: exists is {}", old.exists()));
        }
        if let Some(intact) = want.get("intact").and_then(Value::as_bool) {
            let changed = changed_files(&before, &root_files(&old));
            if changed.is_empty() != intact {
                self.fail(format!(
                    "old_root: intact is {}, {changed:?}",
                    changed.is_empty()
                ));
            }
        }
    }

    /// フォルダの外から見る項目 (`old_root`・`new_root`・`root`・`others_intact`・`config_kept`)。
    async fn compare_root_items(&mut self, e: &Table) {
        if let Some(want) = e.get("old_root").and_then(Value::as_table) {
            self.compare_old_root(want);
        }
        if let Some(want) = str_of(e, "new_root") {
            self.compare_new_root(want).await;
        }
        if let Some(want) = e.get("root").and_then(Value::as_table) {
            self.compare_root(want);
        }
        if let Some(want) = e.get("others_intact").and_then(Value::as_bool) {
            match self.surround.clone() {
                Some(s) => {
                    let changed = changed_files(&s.others, &self.others_files(&s));
                    if changed.is_empty() != want {
                        self.fail(format!(
                            "others_intact: {}, {changed:?}",
                            changed.is_empty()
                        ));
                    }
                }
                None => self.fail("others_intact: no reset in the case"),
            }
        }
        if let Some(want) = e.get("config_kept").and_then(Value::as_bool) {
            match self.surround.clone() {
                Some(s) => {
                    let changed = changed_files(&s.kept, &kept_files(&s));
                    let kept = changed.is_empty() && s.config.is_file() && s.state.is_dir();
                    if kept != want {
                        self.fail(format!("config_kept: {kept}, {changed:?}"));
                    }
                }
                None => self.fail("config_kept: no reset in the case"),
            }
        }
    }

    /// `new_root`: `"swapped"` は、`.v05-import` が無く、元の名前の根が照合を終えた新しい根 (形式の版 `0.5` か `0.6` で
    /// `import.report` がある)。`"swapped_or_absent"` は、それか、`.v05-import` が無く、元の名前の根が v0.4 の根のまま
    /// (作りかけが消えた)。
    async fn compare_new_root(&mut self, want: &str) {
        use evorag_store::meta;
        if matches!(self.phase, Phase::Seeding(_)) {
            self.close().await;
        }
        let pending = evorag_store::import_v04::import_dir(&self.root).is_some_and(|p| p.exists());
        let (format, report) = match &self.phase {
            Phase::Up(l) => (
                l.core.meta_value(meta::FORMAT_VERSION),
                l.core.meta_value(meta::IMPORT_REPORT),
            ),
            _ => {
                let m = evorag_store::root_rename::read_meta(&self.root).unwrap_or_default();
                (
                    m.get(meta::FORMAT_VERSION).cloned(),
                    m.get(meta::IMPORT_REPORT).cloned(),
                )
            }
        };
        // 取り込みは `0.5` の根を作り、開くと在り場所で `0.6` に移す (03 §12.1・§12.4)。
        let v05 = matches!(
            format.as_deref(),
            Some(evorag_store::FORMAT_V05 | evorag_store::FORMAT_V06)
        );
        let have = match (pending, v05, report.is_some(), format.is_some()) {
            (true, ..) => "pending",
            (false, true, true, _) => "swapped",
            (false, false, _, true) => "absent",
            _ => "unknown",
        };
        let ok = match want {
            "swapped" => have == "swapped",
            "swapped_or_absent" => have == "swapped" || have == "absent",
            other => {
                self.fail(format!("new_root: the runner does not read `{other}`"));
                return;
            }
        };
        if !ok {
            self.fail(format!("new_root: {have}"));
        }
    }

    /// `root`: 今のデータ根のフォルダか、その消しかけ (`<名前>.deleting-<日時>`) があるか。`exists = false` は、外の
    /// 退避の置き場所に、この根の退避も残っていないこと (03 §10.2 の手順 (2) を終えた) も確かめる。
    fn compare_root(&mut self, want: &Table) {
        let Some(exists) = want.get("exists").and_then(Value::as_bool) else {
            return;
        };
        let deleting = evorag_store::reset::deleting_leftovers(&self.root)
            .iter()
            .filter(|(_, of)| *of == evorag_store::reset::LeftoverOf::Current)
            .count();
        let have = self.root.exists() || deleting > 0;
        if have != exists {
            self.fail(format!(
                "root: exists is {have} ({deleting} folder(s) being deleted)"
            ));
        }
        if !exists && let Some(s) = self.surround.clone() {
            let left = self.own_backups_left(&s);
            if left > 0 {
                self.fail(format!(
                    "root: {left} backup(s) of the root are left in the backup folder"
                ));
            }
        }
    }

    /// `scan`: 目印の文字列が、置き場所のバイト列に無い。
    async fn scan(&mut self, want: &Table, units: &[(Id, UnitBody)]) {
        let absent = match want.get("absent") {
            Some(a) => strings(Some(a)),
            None => self.markers.clone(),
        };
        let places = strings(want.get("places"));
        for place in &places {
            if skipped(&self.case, &format!("scan.{place}")) || place == "db_file" {
                continue;
            }
            let Some(bytes) = self.place_bytes(place, units).await else {
                self.fail(format!(
                    "scan: the runner does not read the place `{place}`"
                ));
                continue;
            };
            let bytes = without(bytes, &self.kept_others);
            for a in &absent {
                if contains(&bytes, a.as_bytes()) {
                    self.fail(format!("scan: {a} is in {place}"));
                }
            }
        }
        // compact の後の DB のファイル (閉じてから読む。続く段が起動し直す)。
        if places.iter().any(|p| p == "db_file") {
            self.close().await;
            let bytes = std::fs::read(self.root.join(evorag_store::DB_FILE)).expect("the DB file");
            let bytes = without(bytes, &self.kept_others);
            for a in &absent {
                if contains(&bytes, a.as_bytes()) {
                    self.fail(format!("scan: {a} is in db_file"));
                }
            }
        }
    }

    async fn place_bytes(&self, place: &str, units: &[(Id, UnitBody)]) -> Option<Vec<u8>> {
        let records = |kind: &str| -> Vec<u8> {
            self.core()
                .records(kind)
                .iter()
                .map(|e| evorag_store::envelope_to_json(e).to_string())
                .collect::<Vec<_>>()
                .join("\n")
                .into_bytes()
        };
        Some(match place {
            "turns" => records(KIND_TURN),
            "ledgers" => records(evorag_memory::KIND_PROPOSAL),
            "units" => records(KIND_UNIT),
            "quarantine" => records(KIND_QUARANTINE),
            "chunks" => records(KIND_CHUNK),
            "embeddings" => records(KIND_EMBEDDING),
            "seg_keys" => {
                let keys: Vec<String> = self
                    .core()
                    .indexed_segment_keys()
                    .into_iter()
                    .flat_map(|(_, k)| k)
                    .collect();
                keys.join("\n").into_bytes()
            }
            "unit_keys" => self.core().indexed_unit_key_texts().join("\n").into_bytes(),
            "profile" => {
                let placed = self.core().profile_units().await.unwrap_or_default();
                placed
                    .iter()
                    .filter_map(|id| units.iter().find(|(u, _)| u == id))
                    .map(|(_, b)| unit_tag(b))
                    .collect::<Vec<_>>()
                    .join("\n")
                    .into_bytes()
            }
            "chat_request" => self.chat_request.clone().unwrap_or_default().into_bytes(),
            // これまでのすべての区切りの呼び出しの要求。
            "b2_request" => self
                .shared
                .log()
                .iter()
                .filter(|l| l.answer != Some(Answer::Reply))
                .map(|l| request_text(&l.request))
                .collect::<Vec<_>>()
                .join("\n")
                .into_bytes(),
            // ターンの観測値 (`obs`。読まない項目も含めて本体の JSON から取る、05 §3.6)。
            "observations" => self
                .core()
                .records(KIND_TURN)
                .iter()
                .map(|e| evorag_store::envelope_to_json(e)["body"]["obs"].to_string())
                .collect::<Vec<_>>()
                .join("\n")
                .into_bytes(),
            // 最後に書き出した出力先のファイル。
            "export" => dir_bytes(self.exported.as_deref()?),
            "prefetch" => self.core().prefetched_texts().join("\n").into_bytes(),
            "journal" => journal_lines(&self.root).join("\n").into_bytes(),
            "backups" => {
                let mut out = Vec::new();
                for b in evorag_store::restore::list_backups(&self.root, None) {
                    out.extend(dir_bytes(&b.dir));
                }
                out
            }
            // 取り込みの後の古い根のフォルダと、その消しかけ (`<名前>.deleting-*`)。
            "old_root" => {
                let (old, _) = self.old_root.as_ref()?;
                let name = old.file_name()?.to_string_lossy().into_owned();
                let mut out = Vec::new();
                for e in std::fs::read_dir(old.parent()?).ok()?.flatten() {
                    if e.file_name().to_string_lossy().starts_with(&name) {
                        out.extend(dir_bytes(&e.path()));
                    }
                }
                out
            }
            // 外の退避の置き場所 (`storage.backup_dir`) のうち、今の根の退避でないもの (古い根の退避。今の根の退避は
            // まだ忘れていない値を持ってよい)。
            "backup_dir" => {
                let dir = self.backup_dir.as_deref()?;
                let id = self.core().meta_value(evorag_store::meta::DATA_ROOT_ID);
                let own: Vec<PathBuf> = evorag_store::restore::list_backups(&self.root, Some(dir))
                    .into_iter()
                    .filter(|b| b.dir.starts_with(dir) && id.is_some() && b.data_root_id == id)
                    .map(|b| b.dir)
                    .collect();
                dir_bytes_except(dir, &own)
            }
            _ => return None,
        })
    }

    /// 走らせる側が全件に当てること: 忘れるのある事例は、起動し直して忘れるの指示を当て直しても記録が変わらない
    /// (04 §7.2 の冪等)。
    async fn finish(mut self) -> Vec<String> {
        if let Some(why) = self.aborted.take() {
            self.fail(why);
        }
        if self.had_forget && self.problems.is_empty() {
            self.up().await;
            let before = self.snapshot();
            self.close().await;
            self.up().await;
            let after = self.snapshot();
            for (place, (b, a)) in ["units", "ledgers", "turns", "directives"]
                .iter()
                .zip(before.into_iter().zip(after))
            {
                if b != a {
                    self.fail(format!("restart changed the {place}"));
                }
            }
        }
        self.close().await;
        self.problems
    }

    fn snapshot(&self) -> [Vec<String>; 4] {
        let of = |kind: &str| -> Vec<String> {
            self.core()
                .records(kind)
                .iter()
                .map(|e| {
                    let mut v = evorag_store::envelope_to_json(e);
                    // 書いた時刻は比べない (中身だけ)。
                    if let Some(o) = v.as_object_mut() {
                        o.remove("updated_at");
                        o.remove("writer");
                    }
                    v.to_string()
                })
                .collect()
        };
        [
            of(KIND_UNIT),
            of(evorag_memory::KIND_PROPOSAL),
            of(KIND_TURN),
            of(KIND_DIRECTIVE),
        ]
    }
}

/// 本文の最も長い文 (文の分け方 v1)。B2 の要求は発話を文ごとに番号を付けて並べるので、発話の全体ではなく文で探す。
fn longest_sentence(text: &str) -> String {
    evorag_memory::split_v1(text)
        .into_iter()
        .map(|r| &text[r])
        .max_by_key(|s| s.chars().count())
        .unwrap_or(text)
        .to_owned()
}

/// 一覧から (entity, 属性, 値) の行を探す。`free` が無ければ、辞書の属性・自由記述の属性のどちらでもよい。
fn find_row(
    list: &UnitList,
    entity: &str,
    aspect: &str,
    value: &str,
    free: Option<bool>,
) -> Option<(UnitRef, Option<PrivateInfo>)> {
    let subject = subject_of(entity);
    list.groups
        .iter()
        .filter(|g| g.entity == subject)
        .filter(|g| match (&g.aspect, free) {
            (UnitAspect::Dict(a), Some(false) | None) => a == aspect,
            (UnitAspect::Free(a), Some(true) | None) => a == aspect,
            _ => false,
        })
        .flat_map(|g| &g.rows)
        .find_map(|r| match r {
            UnitRow::Value {
                key,
                value: v,
                private,
                ..
            } if v == value => Some((key.clone(), private.clone())),
            _ => None,
        })
}

/// 事例の entity (`self` か名前) を一覧の主語に。
fn subject_of(entity: &str) -> UnitSubject {
    if entity == "self" {
        UnitSubject::User
    } else {
        UnitSubject::Named(entity.to_owned())
    }
}

/// 単位の札の主語と属性 (`"<entity>/<aspect>"`、`plan` の `affected`)。
fn ref_group(key: &UnitRef) -> String {
    let entity = match &key.entity {
        UnitSubject::User => "self".to_owned(),
        UnitSubject::Named(n) => n.clone(),
    };
    let aspect = match &key.aspect {
        UnitAspect::Dict(a) | UnitAspect::Free(a) => a.clone(),
    };
    format!("{entity}/{aspect}")
}

/// `hay` から、`cut` の各々の本文のバイト列をすべて除く。
fn without(mut hay: Vec<u8>, cut: &[String]) -> Vec<u8> {
    for c in cut.iter().map(String::as_bytes).filter(|c| !c.is_empty()) {
        while let Some(i) = hay.windows(c.len()).position(|w| w == c) {
            hay.drain(i..i + c.len());
        }
    }
    hay
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

fn dir_bytes(dir: &Path) -> Vec<u8> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(dir_bytes(&p));
            } else if let Ok(b) = std::fs::read(&p) {
                out.extend(b);
            }
        }
    }
    out
}

/// `dir` の下のファイルのバイト列 (`except` のフォルダの下を除く)。
fn dir_bytes_except(dir: &Path, except: &[PathBuf]) -> Vec<u8> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if except.contains(&p) {
                continue;
            }
            if p.is_dir() {
                out.extend(dir_bytes_except(&p, except));
            } else if let Ok(b) = std::fs::read(&p) {
                out.extend(b);
            }
        }
    }
    out
}

/// データ根 `root` のファイルの要約 (ロックのファイルは除く。取り込みと処分が取るロックで作られる、03 §12.4 の
/// 「読み方」)。
fn root_files(root: &Path) -> Files {
    files_under(root, &|p: &Path| {
        p.parent() == Some(root)
            && p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| ["lock", "lock.pid", "lock.pid.tmp"].contains(&n))
    })
}

/// `base` の下のファイルの要約 (相対パス → (SHA-256, 更新時刻))。`skip` が真のパス (とフォルダならその下) は入れない。
fn files_under(base: &Path, skip: &dyn Fn(&Path) -> bool) -> Files {
    fn walk(base: &Path, dir: &Path, skip: &dyn Fn(&Path) -> bool, out: &mut Files) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let path = e.path();
            if skip(&path) {
                continue;
            }
            if path.is_dir() {
                walk(base, &path, skip, out);
                continue;
            }
            let rel = path
                .strip_prefix(base)
                .expect("under the base")
                .to_string_lossy()
                .replace('\\', "/");
            let Ok(m) = std::fs::metadata(&path) else {
                continue;
            };
            let digest = hex(&Sha256::digest(std::fs::read(&path).unwrap_or_default()));
            out.insert(
                rel,
                (
                    digest,
                    m.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH),
                ),
            );
        }
    }
    let mut out = Files::new();
    walk(base, base, skip, &mut out);
    out
}

/// 2 つの要約で、増えた・消えた・変わったファイルの相対パス。
fn changed_files(before: &Files, now: &Files) -> Vec<String> {
    before
        .keys()
        .chain(now.keys())
        .filter(|k| before.get(*k) != now.get(*k))
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// 設定のファイルと状態のフォルダの要約 (`config_kept`)。
fn kept_files(s: &Surround) -> Files {
    let mut out = Files::new();
    if let Some(dir) = s.config.parent() {
        out.extend(
            files_under(dir, &|p: &Path| p != s.config)
                .into_iter()
                .map(|(k, v)| (format!("config/{k}"), v)),
        );
    }
    out.extend(
        files_under(&s.state, &|_| false)
            .into_iter()
            .map(|(k, v)| (format!("state/{k}"), v)),
    );
    out
}

/// 外の退避の置き場所 `dir` の、日次・週次・操作の前の退避のフォルダ。
fn backup_folders(dir: &Path) -> Vec<PathBuf> {
    use evorag_store::backup::{DAILY_DIR, PRE_OP_DIR, WEEKLY_DIR};
    [DAILY_DIR, WEEKLY_DIR, PRE_OP_DIR]
        .iter()
        .filter_map(|b| std::fs::read_dir(dir.join(b)).ok())
        .flat_map(|rd| rd.flatten().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect()
}

/// `p` が、外の退避の置き場所 `dir` の、根 `id` の退避のフォルダか。
fn own_backup(p: &Path, dir: &Path, id: &str) -> bool {
    p.parent().and_then(Path::parent).is_some_and(|d| d == dir)
        && p.is_dir()
        && evorag_store::backup::backup_root_id(p).as_deref() == Some(id)
}

/// 期待のうち、コアを起動せずにフォルダの外から見る項目。
const ROOT_ITEMS: &[&str] = &[
    "old_root",
    "new_root",
    "root",
    "others_intact",
    "config_kept",
];

/// 子のプロセス: 本体の試験の口から呼ばれて止まる (`import-v04` の点)。
fn stop_at_path(_: &Path) {
    crash::reached();
}

fn stop_between(_: &Path, _: &Path) {
    crash::reached();
}

/// 子のプロセス: `reset` を、注入の点 `point` で止めて流す (`RunHooks`、03 §10.2 の手順の (1)〜(3))。
///
/// - `reset_after_rename`: (1) の改名の後、(2) の外の退避の 1 つ目に触れる前。
/// - `reset_during_backup_delete`: (2) で外の退避の 1 つ目の中の、DB の写しのほかを消した後・DB の写しを消す前
///   (本体は DB の写しを最後に消す。03 §10.2 の「(2) の消す順と見分け」)。
/// - `reset_during_content_delete`: (3) で、改名したフォルダの DB を消した後 (本体は DB を最初に消す)、残りの前。
fn reset_stopping(
    prepared: evorag_store::reset::Prepared,
    point: &str,
    mark: &mut evorag_store::reset::MarkFn<'_>,
) -> Result<evorag_store::reset::Done, evorag_store::reset::ResetError> {
    let mut before_backup = |_: &Path| -> std::io::Result<()> {
        if point == "reset_after_rename" {
            crash::reached();
        }
        Ok(())
    };
    let mut before_backup_db = |_: &Path| -> std::io::Result<()> {
        if point == "reset_during_backup_delete" {
            crash::reached();
        }
        Ok(())
    };
    let mut midway = |dir: &Path| {
        if point == "reset_during_content_delete" {
            std::fs::remove_file(dir.join(evorag_store::DB_FILE)).expect("remove the DB");
            crash::reached();
        }
    };
    prepared.run_with(
        mark,
        evorag_store::reset::RunHooks {
            before_backup: Some(&mut before_backup),
            before_backup_db: Some(&mut before_backup_db),
            before_remove: Some(&mut midway),
            ..evorag_store::reset::RunHooks::default()
        },
    )
}

fn journal_lines(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let dir = root.join(evorag_store::JOURNAL_DIR);
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    files.sort();
    for f in files {
        if let Ok(text) = std::fs::read_to_string(&f) {
            out.extend(text.lines().map(str::to_owned));
        }
    }
    out
}

fn mode_of(m: &str) -> Option<&'static str> {
    match m {
        "redact" => Some("redact"),
        "keep" => Some("keep"),
        other => panic!("unknown mode {other}"),
    }
}

/// 事例のプロンプトの言語 (`lang`。省くと `ja`)。
fn lang_of(case: &Table) -> PromptLanguage {
    str_of(case, "lang").map_or(PromptLanguage::Ja, |l| {
        PromptLanguage::parse(l).expect("a language")
    })
}

fn steps_of(case: &Table) -> Vec<Table> {
    case.get("step")
        .and_then(Value::as_array)
        .expect("steps")
        .iter()
        .filter_map(Value::as_table)
        .cloned()
        .collect()
}

fn prefetching(steps: &[Table]) -> bool {
    has_op(steps, "prefetch")
}

/// 段に `op.kind = kind` の操作があるか。
fn has_op(steps: &[Table], kind: &str) -> bool {
    steps.iter().any(|s| {
        s.get("op")
            .and_then(Value::as_table)
            .is_some_and(|op| str_of(op, "kind") == Some(kind))
    })
}

/// 段が、注入の点 `point` の回の `crash` の段か (`crash = true` か、その点の名前)。
fn crash_step(step: &Table, point: &str) -> bool {
    if sleep_kill(step) {
        return point == "call_in_flight";
    }
    let body = step
        .get("op")
        .or_else(|| step.get("ledger"))
        .and_then(Value::as_table);
    match body.and_then(|b| b.get("crash")) {
        Some(Value::Boolean(b)) => *b,
        Some(Value::String(p)) => p == point,
        _ => false,
    }
}

/// 段が `op = { kind = "sleep", interrupt = "kill" }` か (`evorag sleep` の強制終了。点 `call_in_flight` の `crash` の段
/// として流す)。
fn sleep_kill(step: &Table) -> bool {
    step.get("op").and_then(Value::as_table).is_some_and(|op| {
        str_of(op, "kind") == Some("sleep") && str_of(op, "interrupt") == Some("kill")
    })
}

/// 強制終了の後に、ジャーナルの最後の組のどの行を残すか (書き手の中の点を、ファイルの形で模す、`crash.rs`)。
#[derive(Clone, Copy)]
enum Keep {
    /// すべての行 (組を書き終えた後・コミットの前)。
    All,
    /// 組の最初の `n` 行 (`forget` の行の後、`end` の行の後)。
    First(u64),
    /// `delete` の行だけ (`delete` の行の後・`end`・`private` の行の前)。
    Deletes,
}

/// 注入の点の模し方。
struct Plan {
    /// 止める観測の点と、何回目に通ったときか (`None` は段を終えてから止める)。
    trigger: Option<(&'static str, usize)>,
    /// 段の前にジャーナルの書き直しに入れる失敗 (止めた書き直しを模す)。
    fault: Option<evorag_store::RewriteFault>,
    /// コミットの前の DB に戻し、ジャーナルの最後の組をこの形にする (`pre.redb` は段の前に閉じて写す)。
    keep: Option<Keep>,
    /// 段を終えた後、DB の写しを取ってから起動し直し、起動の途中 (当て直し) の点で止める。
    at_start: bool,
    /// 止めた後に、compact の書きかけの写しを残す。
    compacting: bool,
    /// コアの外の操作 (`import-v04`・`reset`) の点。段の前にコアを起動せず、段の操作が本体の試験の口で止める
    /// ([`Run::import_hooks`]・[`reset_stopping`])。
    offline: bool,
    /// 導出の結果の書き込みの途中の点。段の前に単位と指紋を消して (前の段の裏の処理が導き終えているので、段の導出が
    /// 単位をすべて書き直すようにする)、導出の 1 回の依頼を単位 1 つにする (依頼を 2 つ以上に分け、最初の依頼の
    /// 後で止める)。続く `restart` の段は、起動の後に裏の処理を 1 回流す (導き直しは裏の処理の手順)。
    underive: bool,
}

/// 注入の点 (README の「障害の注入」の表) の模し方。この走らせる側で模せない点は `None`。
fn fault_plan(point: &str) -> Option<Plan> {
    use evorag_store::RewriteFault as F;
    let commit = Some(("commit", 1));
    let plan = |trigger, fault, keep| Plan {
        trigger,
        fault,
        keep,
        at_start: false,
        compacting: false,
        offline: false,
        underive: false,
    };
    Some(match point {
        // 台帳の書き込みの前後 (`ledger` の段) と `evorag sleep` の強制終了: 呼び出しの途中は、偽のサーバが出力を途中まで
        // 流して待つ間に止める ([`Run::ledger`]・[`Run::sleep_interrupted`])。コミットの前と後は、本体の観測の点
        // (台帳の書き込みの依頼を出す直前と、コミットを終えた直後) で止める。
        "call_in_flight" => plan(None, None, None),
        "before_ledger_commit" => plan(Some(("ledger_before_write", 1)), None, None),
        "after_ledger_commit" => plan(Some(("ledger_commit", 1)), None, None),
        "after_journal_group" | "before_txn_commit" => {
            plan(commit, Some(F::FailSwap { nth: 0 }), Some(Keep::All))
        }
        "after_forget_line" => plan(commit, Some(F::FailSwap { nth: 0 }), Some(Keep::First(1))),
        "after_end_line" => plan(commit, Some(F::FailSwap { nth: 0 }), Some(Keep::First(2))),
        "after_delete_line" => plan(commit, Some(F::FailSwap { nth: 0 }), Some(Keep::Deletes)),
        "after_commit_before_purge" => plan(commit, None, None),
        // コミットの後の書き直しは、書き手が同じ依頼の中で行う。入れ替えを失敗させて、書き直す前の形にする。
        "after_commit_before_journal_rewrite" => plan(commit, Some(F::FailSwap { nth: 0 }), None),
        "journal_rewrite_tmp_written" => plan(commit, Some(F::StopAfterTemp), None),
        "journal_rewrite_after_swap" => plan(commit, Some(F::StopAfterSwap), None),
        "backup_rewrite_after_first" => plan(Some(("backup_rewrite_next", 2)), None, None),
        "backup_rewrite_during_scrub" => plan(Some(("backup_rewrite_scrub", 1)), None, None),
        "compact_midway" => Plan {
            compacting: true,
            ..plan(None, None, None)
        },
        // 導出の結果の書き込みの途中: 本体の観測の点 (導出の依頼を 1 つ書き終えた直後) の 1 回目で止める。最初の依頼は
        // 指紋を消し、単位を書きかけにする ([`Plan::underive`])。
        "during_unit_write" => Plan {
            underive: true,
            ..plan(Some(("units_batch_commit", 1)), None, None)
        },
        "reapply_after_turn_line" => Plan {
            at_start: true,
            ..plan(Some(("reapply_commit", 1)), None, Some(Keep::All))
        },
        "import_during_write"
        | "import_after_verify"
        | "import_after_first_rename"
        | "reset_after_rename"
        | "reset_during_backup_delete"
        | "reset_during_content_delete" => Plan {
            offline: true,
            ..plan(None, None, None)
        },
        _ => return None,
    })
}

/// 点 `name` の `nth` 回目で止まる関数 (子のプロセスの中で使う)。
fn stop_at(name: &'static str, nth: usize) -> PointHook {
    let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    Arc::new(move |p: &'static str| {
        if p == name && seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 == nth {
            crash::reached();
        }
    })
}

impl Run {
    /// 子のプロセス: `crash` の段の前の支度 (起動し直して、止める点の関数と書き直しの失敗を入れる)。
    async fn prepare_crash(&mut self, plan: &Plan, work: &Path) {
        self.close().await;
        if plan.offline {
            return;
        }
        if plan.keep.is_some() && !plan.at_start {
            std::fs::copy(self.root.join(evorag_store::DB_FILE), work.join("pre.redb"))
                .expect("copy the DB");
        }
        if !plan.at_start {
            self.hook = plan.trigger.map(|(n, k)| stop_at(n, k));
        }
        if plan.underive {
            self.seed().await.drop_units();
        }
        self.up().await;
        if let Some(f) = plan.fault {
            self.core().inject_journal_rewrite_fault(f);
        }
        if plan.underive {
            self.core().inject_derive(0, Some(1), None);
        }
    }

    /// 子のプロセス: 段を終えた後に、起動の途中の点で止める支度をして起動し直す。
    async fn restart_into(&mut self, plan: &Plan, work: &Path) {
        // 取り込み (ジャーナルの行を DB に当てる) を済ませた DB を写す (当て直しの書き込みの前の DB)。
        self.seed().await;
        self.close().await;
        std::fs::copy(self.root.join(evorag_store::DB_FILE), work.join("pre.redb"))
            .expect("copy the DB");
        if let Some((n, k)) = plan.trigger {
            Core::record_points_at_start(&self.root, stop_at(n, k));
        }
        self.up().await;
    }
}

/// 事例を (`modes` があれば型ごとに、`points` があれば点ごとに) 流し、食い違いをまとめて示す。
async fn run_case(file: &str, id: &str) {
    let case = load(file, id);
    let modes: Vec<Option<&'static str>> = if strings(case.get("modes")).is_empty() {
        vec![None]
    } else {
        strings(case.get("modes"))
            .iter()
            .map(|m| mode_of(m))
            .collect()
    };
    let steps = steps_of(&case);
    let mut points = strings(case.get("points"));
    // `points` の無い事例の `crash = "<点>"` の段は、その点の回として流す (README の段の `crash`)。
    if points.is_empty() {
        for s in &steps {
            if let Some(Value::String(p)) = s
                .get("op")
                .or_else(|| s.get("ledger"))
                .and_then(Value::as_table)
                .and_then(|b| b.get("crash"))
                && !points.contains(p)
            {
                points.push(p.clone());
            }
        }
        // `evorag sleep` の強制終了 (`interrupt = "kill"`) は、点 `call_in_flight` の回として流す。
        if steps.iter().any(sleep_kill) {
            points.push("call_in_flight".to_owned());
        }
    }
    let mut problems = Vec::new();
    for mode in modes {
        if !points.is_empty() {
            for point in &points {
                problems.extend(run_fault(file, id, &case, mode, point).await);
            }
            continue;
        }
        let mut run = Run::new(id, mode, strings(case.get("markers")));
        run.lang = lang_of(&case);
        run.precompute = prefetching(&steps);
        run.place(&steps);
        for (i, s) in steps.iter().enumerate() {
            run.step(s, &steps[i + 1..]).await;
        }
        problems.extend(run.finish().await);
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// `faults.toml` の事例を、注入の点 `point` の回として流す: 子のプロセスで `crash` の段の点まで流して強制終了し、
/// 子が書いた状態から、残りの段を同じデータ根で流す。
async fn run_fault(
    file: &str,
    id: &str,
    case: &Table,
    mode: Option<&'static str>,
    point: &str,
) -> Vec<String> {
    let tag = format!(
        "{id}{} @{point}",
        mode.map(|m| format!(" [{m}]")).unwrap_or_default()
    );
    if skipped(id, &format!("point.{point}")) {
        return Vec::new();
    }
    let Some(plan) = fault_plan(point) else {
        return vec![format!("{tag}: the runner does not inject this point")];
    };
    let steps = steps_of(case);
    let dir = TempDir::new(&format!("case-{}", id.to_lowercase()));
    let work = TempDir::new(&format!("case-{}-work", id.to_lowercase()));
    let spec = crash::ChildSpec {
        file: file.to_owned(),
        id: id.to_owned(),
        mode: mode.map(str::to_owned),
        point: point.to_owned(),
        root: dir.path().to_path_buf(),
        work: work.path().to_path_buf(),
    };
    let (ended, spec) = tokio::task::spawn_blocking(move || (crash::run_child(&spec), spec))
        .await
        .expect("the child");
    let killed = match ended {
        crash::Ended::Killed => true,
        // 点に着かない回 (SKIPPED_FIELDS の `reach.<点>`) は、止めずに終えた子のデータ根で残りの段を流す。
        crash::Ended::NotReached if skipped(id, &format!("reach.{point}")) => false,
        crash::Ended::NotReached => {
            return vec![format!("{tag}: the steps did not reach the point")];
        }
        crash::Ended::Failed(tail) => return vec![format!("{tag}: the child failed:\n{tail}")],
    };
    let state: Resume = serde_json::from_slice(
        &std::fs::read(spec.work.join("state.json")).expect("the child state"),
    )
    .expect("the child state");
    // 強制終了した後のファイルの形を作る。
    if let Some(keep) = plan.keep.filter(|_| killed) {
        std::fs::copy(
            spec.work.join("pre.redb"),
            spec.root.join(evorag_store::DB_FILE),
        )
        .expect("put back the DB before the commit");
        let keep = move |at: u64, v: &Json| match keep {
            Keep::All => true,
            Keep::First(n) => at < n,
            Keep::Deletes => v.get("op").and_then(Json::as_str) == Some("delete"),
        };
        crash::truncate_last_group(&spec.root, &keep);
    }
    if plan.compacting && killed {
        crash::leave_compacting(&spec.root);
    }
    let mut run = Run::at(
        id,
        mode,
        strings(case.get("markers")),
        spec.root.clone(),
        Some(dir),
    );
    run.point = Some(point.to_owned());
    run.lang = lang_of(case);
    run.settle_on_restart = plan.underive;
    run.precompute = prefetching(&steps);
    run.place(&steps);
    let at = state.step;
    run.resume(state);
    run.case = format!("{id} @{point}");
    if killed && let Some(l) = steps[at].get("ledger").and_then(Value::as_table) {
        run.crashed_ledger = Some(l.clone());
    }
    // 止めた段の、走らせる側の覚え (操作は子が途中まで行った)。
    if let Some(op) = steps[at].get("op").and_then(Value::as_table) {
        match str_of(op, "kind") {
            Some("forget") => {
                run.forgotten
                    .push(op["target"]["value"].as_str().expect("value").to_owned());
                run.had_forget = true;
            }
            Some("reset") => run.was_reset = true,
            _ => {}
        }
    }
    for (i, s) in steps.iter().enumerate().skip(at + 1) {
        run.step(s, &steps[i + 1..]).await;
    }
    let problems = run.finish().await;
    drop(work);
    problems
}

/// 障害の注入の子のプロセス (`crash.rs`)。環境変数が無ければ何もしない (ふつうの試験の回)。
#[tokio::test(flavor = "multi_thread")]
async fn crash_child() {
    let Some(raw) = std::env::var_os(crash::CHILD_ENV) else {
        return;
    };
    let spec: crash::ChildSpec =
        serde_json::from_str(raw.to_str().expect("utf-8")).expect("the child spec");
    let case = load(&spec.file, &spec.id);
    let steps = steps_of(&case);
    let plan = fault_plan(&spec.point).expect("a point the runner injects");
    let mode = spec.mode.as_deref().and_then(mode_of);
    let mut run = Run::at(
        &spec.id,
        mode,
        strings(case.get("markers")),
        spec.root.clone(),
        None,
    );
    run.point = Some(spec.point.clone());
    run.lang = lang_of(&case);
    run.precompute = prefetching(&steps);
    run.place(&steps);
    let at = steps
        .iter()
        .position(|s| crash_step(s, &spec.point))
        .expect("a crash step");
    for (i, s) in steps.iter().enumerate().take(at) {
        run.step(s, &steps[i + 1..]).await;
    }
    run.prepare_crash(&plan, &spec.work).await;
    run.defer_start = plan.at_start;
    std::fs::write(
        spec.work.join("state.json"),
        serde_json::to_vec(&run.save(at)).expect("json"),
    )
    .expect("write the state");
    run.crashing = Some((spec.work.join("state.json"), at));
    run.step(&steps[at], &steps[at + 1..]).await;
    if plan.compacting {
        crash::reached();
    }
    if plan.at_start {
        run.restart_into(&plan, &spec.work).await;
    }
    crash::not_reached();
}

/// ターンの本文: 伏せ字にすると印に置き換わり改訂の番号が上がる。伏せ字にしないと本文は変わらず、想起で `[非表示]`。
///
/// verifies: 09 §3.5.2 (ターンの本文), 04 §7.1, 04 §7.3, 04 §7.5, AC-FR-318-1
#[tokio::test(flavor = "multi_thread")]
async fn fg01_turn_text() {
    run_case("forget.toml", "FG01").await;
}

/// 台帳の掃除: 規則 1〜4 で要素を除き、位置を写し直し、`input_hash` を null にし、`scrubbed` を足し、LLM を呼ばない。
///
/// verifies: 09 §3.5.2 (台帳), 04 §7.2 (台帳の掃除), 04 §7.5 (当て方の述語), AC-FR-318-1, AC-FR-318-2
#[tokio::test(flavor = "multi_thread")]
async fn fg02_ledger_scrub() {
    run_case("forget.toml", "FG02").await;
}

/// 台帳: 今・直前・ほかの選択・`partial`・縮退で作った台帳のすべてが掃除される。
///
/// verifies: 09 §3.5.2 (台帳), 04 §5.2.1 (選択と縮退), 04 §7.2 (台帳の掃除), AC-FR-318-1, AC-FR-318-2
#[tokio::test(flavor = "multi_thread")]
async fn fg03_all_selections() {
    run_case("forget.toml", "FG03").await;
}

/// 検索の鍵と索引: 区切りの鍵・単位の鍵とその埋め込みが消え、伏せ字のターンのチャンクが今の改訂の番号で作り直される。
///
/// verifies: 09 §3.5.2 (検索の鍵と語彙・ベクトルの索引), 04 §5.5, 04 §7.2 (索引), AC-FR-303-2, AC-FR-318-1
#[tokio::test(flavor = "multi_thread")]
async fn fg06_keys_and_indexes() {
    run_case("forget.toml", "FG06").await;
}

/// 先読みとスロットのキャッシュ: 忘れるは先読みと裏の要求を止めて確かめてから世代を上げ、コミットの後に索引から除いて
/// スロットの消去を求める。private は世代を上げるだけで、消去を求めない。
///
/// verifies: 09 §3.5.2 (先読みの結果・スロットのキャッシュ), 04 §7.2 (順と表), 05 §4.5, AC-FR-418-2
#[tokio::test(flavor = "multi_thread")]
async fn fg08_prefetch_and_slots() {
    run_case("forget.toml", "FG08").await;
}

/// プロファイル: 忘れた後の次のターンで差し替わり、続きのターンでも値が要求に出ない。
///
/// verifies: 09 §3.5.2 (プロファイル), 04 §5.4 (作り直す時機), 05 §4.1, AC-FR-316-1, AC-FR-419-1, AC-FR-318-1
#[tokio::test(flavor = "multi_thread")]
async fn fg07_profile() {
    run_case("forget.toml", "FG07").await;
}

/// quarantine: 対象のターンの隔離の記録と、隔離したすべての台帳の記録が消える。
///
/// verifies: 09 §3.5.2 (quarantine), 04 §7.2 (隔離した台帳), 03 §8, AC-FR-318-1
#[tokio::test(flavor = "multi_thread")]
async fn fg09_quarantine() {
    run_case("forget.toml", "FG09").await;
}

/// ジャーナル: 伏せ字の前の改訂の番号の `put` の行が除かれ、`directive` の行に値が無い。
///
/// verifies: 09 §3.5.2 (ジャーナル), 04 §7.2 (ジャーナル), 03 §6, AC-FR-318-1
#[tokio::test(flavor = "multi_thread")]
async fn fg10_journal() {
    run_case("forget.toml", "FG10").await;
}

/// 退避: 写しの中の台帳が掃除され、単位と導出の指紋が写されない。掃除の要素も対象のターンも無い退避は飛ばす。
///
/// verifies: 09 §3.5.2 (退避), 03 §7.1, 03 §7.3, AC-FR-318-1
#[tokio::test(flavor = "multi_thread")]
async fn fg11_backups() {
    run_case("forget.toml", "FG11").await;
}

/// 書き出し: 当て直しが済んでいなければ断る。済んだ後は台帳を掃除の後の形で書き、単位を書かず、private は印のまま
/// 書く。
///
/// verifies: 09 §3.5.2 (書き出し), 03 §11, AC-FR-318-1
#[tokio::test(flavor = "multi_thread")]
async fn fg12_export() {
    run_case("forget.toml", "FG12").await;
}

/// llama-server への要求: 忘れた後の区切りの呼び出しに値が出ない。private の値は B2 に伏せずに渡り、想起では
/// `[非表示]`。
///
/// verifies: 09 §3.5.2 (llama-server への要求), 04 §2 (末尾の区切りを呼ぶ時機), 04 §5.2 (忘れると private), 04 §5.2.1 (プロンプト), AC-FR-318-1
#[tokio::test(flavor = "multi_thread")]
async fn fg13_llm_requests() {
    run_case("forget.toml", "FG13").await;
}

/// 観測値: ID と数値と位置だけで本文を持たない (対象外であることの試験)。
///
/// verifies: 09 §3.5.2 (観測値), 04 §7.9 (観測値)
#[tokio::test(flavor = "multi_thread")]
async fn fg14_observations() {
    run_case("forget.toml", "FG14").await;
}

/// 再起動の後の DB のファイル: compact の後に、目印の文字列がどの置き場所のバイト列にも無い。
///
/// verifies: 09 §3.5.2 (再起動の後の DB のファイル), 04 §7.2, 03 §8, AC-FR-318-1
#[tokio::test(flavor = "multi_thread")]
async fn fg15_db_file_after_restart() {
    run_case("forget.toml", "FG15").await;
}

/// 伏せ字にしない忘れるは、今のセッションの履歴を chat に送るときも `[非表示]` にする (private は今のセッションの
/// 履歴には残す)。
///
/// verifies: 09 §3.5.2 (5 つの事例の 2), 04 §7.1 (伏せ字にしないで忘れたとき、private の確認の文言), AC-FR-318-3
#[tokio::test(flavor = "multi_thread")]
async fn fg32_current_history() {
    run_case("forget.toml", "FG32").await;
}

/// 今の値を忘れると、置き換えられていた前の値は `end` で終わり Live に戻らない。`end` の後に言い直せば Live になる。
///
/// verifies: AC-FR-317-1, AC-FR-318-3, 09 §3.5.2 (5 つの事例の 1), 04 §7.4 (end を足すとき・当て方)
#[tokio::test(flavor = "multi_thread")]
async fn fg20_forgetting_the_current_value_ends_the_previous() {
    run_case("forget.toml", "FG20").await;
}

/// `Contested` の値を忘れても今の値と前の値は変わらず `end` も足さない。続けて今の値を忘れると前の値は `end` で終わる。
///
/// verifies: AC-FR-317-1, AC-FR-318-3, 09 §3.5.2 (5 つの事例の 1), 04 §5.3 (単値の辞書の属性), 04 §7.4
#[tokio::test(flavor = "multi_thread")]
async fn fg21_forgetting_a_contested_value() {
    run_case("forget.toml", "FG21").await;
}

/// 多値の 1 件を忘れると、その値が置き換えた前の値だけが `end` で終わり、兄弟の値は Live のまま。
///
/// verifies: AC-FR-317-1, AC-FR-318-3, 09 §3.5.2 (5 つの事例の 1), 04 §5.3 (多値の辞書の属性), 04 §7.4
#[tokio::test(flavor = "multi_thread")]
async fn fg22_forgetting_one_of_many_values() {
    run_case("forget.toml", "FG22").await;
}

/// セッションの削除で今の値が消えたときも、前の値は `end` (origin = delete) で終わり Live に戻らない。消したセッションの
/// 区切りの台帳と単位は消え、プロファイルに出ず、LLM を呼ばない。起動し直して導き直しても同じ。
///
/// verifies: AC-FR-309-4, AC-FR-317-1, AC-FR-318-3, 09 §3.5.2 (5 つの事例の 1), 04 §7.1 (セッションの削除), 04 §7.4
#[tokio::test(flavor = "multi_thread")]
async fn fg23_deleting_the_session_of_the_current_value() {
    run_case("forget.toml", "FG23").await;
}

/// 自由記述の属性の world の組でも、終えた発言のセッションを消すと、前の値は `end` で終わり Live に戻らない。
///
/// verifies: AC-FR-317-1, AC-FR-318-3, 09 §3.5.2 (5 つの事例の 1), 04 §5.3 (自由記述の属性), 04 §7.4
#[tokio::test(flavor = "multi_thread")]
async fn fg24_deleting_the_session_that_ended_a_free_aspect_value() {
    run_case("forget.toml", "FG24").await;
}

/// 今の値を忘れると前の値は `end` で終わり、今の値より後に言った `Contested` の値は `Live` になる (その値には `end` を
/// 足さず、忘れるは断られない)。伏せ字にしてもしなくても、起動し直しても同じ。
///
/// verifies: AC-FR-317-1, AC-FR-318-3, 04 §7.4 (end を足すとき: 根拠がすべて位置より後の値・止め方), 10 OQ-49
#[tokio::test(flavor = "multi_thread")]
async fn fg25_a_later_contested_value_becomes_live_after_a_forget() {
    run_case("forget.toml", "FG25").await;
}

/// 今の値と後に言った `Contested` の値だけの組で今の値を忘れると、`Contested` の値が `Live` になり `end` は足さない。
///
/// verifies: AC-FR-317-1, AC-FR-318-3, 04 §7.4 (end を足すとき), 10 OQ-49
#[tokio::test(flavor = "multi_thread")]
async fn fg26_forgetting_the_current_value_promotes_a_later_contested_value() {
    run_case("forget.toml", "FG26").await;
}

/// FG25 をセッションの削除で: 削除は断られず、前の値は `end` (origin = delete) で終わり、後の値が `Live` になる。
///
/// verifies: AC-FR-309-4, AC-FR-317-1, AC-FR-318-3, 04 §7.1 (セッションの削除), 04 §7.4 (end を足すとき)
#[tokio::test(flavor = "multi_thread")]
async fn fg27_deleting_the_current_value_with_a_later_contested_value() {
    run_case("forget.toml", "FG27").await;
}

/// FG26 をセッションの削除で: 削除は断られず、後の `Contested` の値が `Live` になり `end` は足さない。
///
/// verifies: AC-FR-309-4, AC-FR-317-1, 04 §7.1 (セッションの削除), 04 §7.4 (end を足すとき)
#[tokio::test(flavor = "multi_thread")]
async fn fg28_deleting_the_current_value_promotes_a_later_contested_value() {
    run_case("forget.toml", "FG28").await;
}

/// 置き換えた値を忘れると、忘れた値より後に言い直した前の値は `end` で終えずに今の値になる (値ごとの位置、v0.6)。
/// 繰り返しは上限の内で収まる。
///
/// verifies: AC-FR-317-1, AC-FR-318-3, AC-FR-325-1, 04 §7.4 (end を足すとき: 値ごとの位置・止め方), 04 §5.3 (同じ単位の言い直し)
#[tokio::test(flavor = "multi_thread")]
async fn fg29_a_previous_value_restated_after_the_forgotten_one_becomes_current() {
    run_case("forget.toml", "FG29").await;
}

/// 伏せ字にしない忘れる: 本文は残り、台帳・単位・鍵・プロファイル・添える往復に値が出ず、次の区切りで同じ値が出ても
/// 覚えない。`unblock` の後に言った値だけを覚える。
///
/// verifies: AC-FR-317-2, AC-FR-318-3, 09 §3.5.2 (5 つの事例の 2), 04 §7.1 (伏せ字にしないで忘れたとき), 04 §7.2 (台帳の掃除), 04 §7.5 (unblock)
#[tokio::test(flavor = "multi_thread")]
async fn fg30_forget_without_redaction_and_unblock() {
    run_case("forget.toml", "FG30").await;
}

/// `unblock` は根拠のターンで決める: `unblock` の前の発話から後で作った台帳の要素は掃除され続け、`unblock` の後の発話の
/// 要素は残る。
///
/// verifies: AC-FR-317-2, AC-FR-318-3, 04 §7.2 (台帳の掃除の unblock), 04 §7.5 (unblock の当て方)
#[tokio::test(flavor = "multi_thread")]
async fn fg31_unblock_is_decided_by_the_anchor_turn() {
    run_case("forget.toml", "FG31").await;
}

/// 別の区切り・別のセッションで言った同じ値も単位にならない。忘れた後に作った台帳の要素も、entity を「私」と書いた
/// 要素も掃除される。
///
/// verifies: AC-FR-318-3, 09 §3.5.2 (5 つの事例の 3), 04 §5.1 (主語), 04 §7.2 (台帳の掃除の 2), 04 §7.6
#[tokio::test(flavor = "multi_thread")]
async fn fg40_the_same_value_in_another_segment() {
    run_case("forget.toml", "FG40").await;
}

/// 自由記述の属性の名前が区切りごとに違っても、同じ値の要素は掃除される (属性を見ない)。
///
/// verifies: AC-FR-317-2, AC-FR-318-3, 09 §3.5.2 (5 つの事例の 3), 04 §7.2 (台帳の掃除の 2), 04 §7.5 (当て方の述語)
#[tokio::test(flavor = "multi_thread")]
async fn fg41_a_free_aspect_value_under_other_names() {
    run_case("forget.toml", "FG41").await;
}

/// en: entity を "me" と書いた要素も self の忘れるに当たり、別の区切りの台帳から単位にならない。
///
/// verifies: AC-FR-318-3, 09 §3.5.2 (5 つの事例の 3), 04 §5.1 (subject_self), 04 §7.6 (entity の同値類)
#[tokio::test(flavor = "multi_thread")]
async fn fg42_me_is_self_in_english() {
    run_case("forget.toml", "FG42").await;
}

/// 訂正の候補の表: 忘れるで候補 1 を除いても、候補 2 の番号と判定の組はずれず、訂正が効き続ける。
///
/// verifies: AC-FR-318-1, AC-FR-318-2, 04 §6 (候補), 04 §7.2 (台帳の掃除の 3), 04 §7.5 (忘れると訂正)
#[tokio::test(flavor = "multi_thread")]
async fn fg50_correction_candidates_keep_their_numbers() {
    run_case("forget.toml", "FG50").await;
}

/// 影響するほかの単位: 同じターンのほかの単位は見本に示され、導き直すと消える。
///
/// verifies: AC-FR-318-1, 04 §7.1 (影響するほかの単位), 04 §7.2 (台帳の掃除の 1・2)
#[tokio::test(flavor = "multi_thread")]
async fn fg53_other_units_affected_by_the_forget() {
    run_case("forget.toml", "FG53").await;
}

/// 履歴もまとめて忘れると、どの値も Live に戻らず `end` は要らない。
///
/// verifies: AC-FR-317-1, 04 §7.1 (確認の画面の履歴), 04 §7.4
#[tokio::test(flavor = "multi_thread")]
async fn fg54_forgetting_with_the_history() {
    run_case("forget.toml", "FG54").await;
}

/// 伏せ字にする範囲の本文が忘れる値と合わなければ、操作の全体を中止し、本文・指示・台帳を変えない。
///
/// verifies: AC-FR-318-1, 04 §7.1 (中止), 04 §7.3 (値の鍵の検査)
/// AC-FR-307-5 (v0.5 の根の事例 FG55 でも判定する、01 §5.8)
#[tokio::test(flavor = "multi_thread")]
async fn fg55_a_mismatched_span_aborts_the_forget() {
    run_case("forget.toml", "FG55").await;
}

/// 訂正の発話に残る古い値 (08 §6 の v0.5 の行の (a)〜(d)・(f)、v0.6): `others` を選ぶと、古い値の根拠にならない訂正の
/// 発話と根拠の文の外の古い値も伏せ、選ばなければ残る。(f) は今の振る舞い (既知の穴、v0.7 に送った、08 §6) を確かめる。
///
/// verifies: AC-FR-318-1, 04 §7.1 (「訂正の発話に残る古い値」・「v0.6 で入れるもの」の `others`), 09 §3.5.3
#[tokio::test(flavor = "multi_thread")]
async fn fg70_to_fg76_old_values_left_in_corrections() {
    run_case("forget.toml", "FG70").await;
    run_case("forget.toml", "FG71").await;
    run_case("forget.toml", "FG72").await;
    run_case("forget.toml", "FG73").await;
    run_case("forget.toml", "FG74").await;
    run_case("forget.toml", "FG75").await;
    run_case("forget.toml", "FG76").await;
}

/// 同じ往復の応答の中の一致を伏せない選択では、利用者の発話だけを伏せる (v0.3 の F02 から移した)。
///
/// verifies: AC-FR-318-1, 04 §7.1 (同じ往復の応答)
#[tokio::test(flavor = "multi_thread")]
async fn fg56_forgetting_without_the_echo_keeps_the_answer() {
    run_case("forget.toml", "FG56").await;
}

/// 同じターンへの 2 回目の忘れるが、前の伏せ字で動いた位置を正しく扱う (v0.3 の F04 から移した)。
///
/// verifies: AC-FR-318-1, 04 §7.3 (位置の写し直し)
#[tokio::test(flavor = "multi_thread")]
async fn fg57_a_second_forget_on_the_same_turn() {
    run_case("forget.toml", "FG57").await;
}

/// 履歴もまとめて忘れても `Contested` の値は含めない (v0.3 の F14 から移した)。
///
/// verifies: AC-FR-317-1, 04 §7.1 (確認の画面の履歴), 04 §7.4
#[tokio::test(flavor = "multi_thread")]
async fn fg58_the_history_does_not_take_contested_values() {
    run_case("forget.toml", "FG58").await;
}

/// 応答の中の、空白だけが違う写しも照合の形で伏せる (v0.3 の F16・F17 から移した)。
///
/// verifies: AC-FR-318-1, 04 §7.3 (照合の形)
#[tokio::test(flavor = "multi_thread")]
async fn fg59_loose_copies_in_the_answer_are_hidden() {
    run_case("forget.toml", "FG59").await;
}

/// 空白の有無だけが違う書き方の値も、照合の鍵で一緒に忘れる (v0.3 の F18 から移した)。
///
/// verifies: AC-FR-318-1, 04 §7.1, 04 §5.6
#[tokio::test(flavor = "multi_thread")]
async fn fg60_a_value_spelled_with_spaces_is_forgotten_too() {
    run_case("forget.toml", "FG60").await;
}

/// 訂正の許しの付かない候補が置き換えても、古い値だけを忘れると訂正の発話の古い値も伏せる (英語)。
///
/// verifies: AC-FR-317-1, AC-FR-318-1, 04 §5.3 (終えた発言の根拠)
#[tokio::test(flavor = "multi_thread")]
async fn fg61_the_old_value_of_a_correction_with_twin_candidates_is_forgotten() {
    run_case("forget.toml", "FG61").await;
}

/// FG61 の日本語のもの (候補の順も逆)。
///
/// verifies: AC-FR-317-1, AC-FR-318-1, 04 §5.3 (終えた発言の根拠)
#[tokio::test(flavor = "multi_thread")]
async fn fg62_the_old_value_of_a_japanese_correction_with_twin_candidates_is_forgotten() {
    run_case("forget.toml", "FG62").await;
}

/// 型が 2 つの文にまたがる訂正でも、private と忘れるが、訂正の発話の古い値に届き、新しい値の文は残る。
///
/// verifies: AC-FR-317-1, AC-FR-318-1, 04 §5.3 (終えた発言の根拠), 04 §7.5 (想起での private)
#[tokio::test(flavor = "multi_thread")]
async fn fg63_the_old_value_in_its_own_sentence_is_hidden_and_forgotten() {
    run_case("forget.toml", "FG63").await;
}

/// 台帳を作った後に private にした値が、台帳を作り直さずに検索の鍵・プロファイル・添える往復から除かれ、
/// `/private off` の後の最初の応答の要求で、検索の鍵とプロファイルが前と同じに戻る。private の値を含む区切りの鍵は
/// 索引に入らない。
///
/// verifies: AC-FR-317-3, AC-FR-318-3, AC-FR-303-2, 09 §3.5.2 (5 つの事例の 4), 04 §5.4 (作り直す時機), 04 §5.5 (区切りの鍵の検査), 04 §7.5
#[tokio::test(flavor = "multi_thread")]
async fn gv01_private_after_the_ledger_and_private_off() {
    run_case("governance.toml", "GV01").await;
}

/// private では台帳を掃除しない (台帳はバイト列まで同じで `scrubbed` は 0)。`/private off` で鍵が戻る。
///
/// verifies: AC-FR-317-3, 04 §7.2 (private は掃除しない), 04 §5.5, 04 §7.9 (台帳の行)
#[tokio::test(flavor = "multi_thread")]
async fn gv02_private_does_not_scrub_the_ledger() {
    run_case("governance.toml", "GV02").await;
}

/// private の後継: 多値の属性であとで足した値も private になる。「この値だけ」では後の値は private にならない。
///
/// verifies: 04 §7.5 (後継、private の効く範囲)
#[tokio::test(flavor = "multi_thread")]
async fn gv03_private_successors() {
    run_case("governance.toml", "GV03").await;
}

/// 採る (`accept`) は `Contested` を今の値にし、導き直しても同じ。採った値を忘れると前の値は `end` で終わる。
///
/// verifies: AC-FR-317-1, 04 §7.4 (/memory accept), 04 §7.5 (accept の当て方)
#[tokio::test(flavor = "multi_thread")]
async fn gv04_accept_then_forget() {
    run_case("governance.toml", "GV04").await;
}

/// 戻す (`revert`) は履歴の値を今の値にし、後から置き換えの条件を満たす値が来れば通常どおり置き換わる。
///
/// verifies: 04 §7.4 (/memory revert), 04 §7.5 (revert の当て方)
#[tokio::test(flavor = "multi_thread")]
async fn gv05_revert_then_a_newer_value() {
    run_case("governance.toml", "GV05").await;
}

/// セッションの削除で後継でなくなる値には、「この値だけ」の private (origin = delete) を足し、private のまま残す。
///
/// verifies: AC-FR-309-4, 04 §7.1 (セッションの削除), 04 §7.5 (後継)
#[tokio::test(flavor = "multi_thread")]
async fn gv06_deleting_keeps_the_successor_private() {
    run_case("governance.toml", "GV06").await;
}

/// 戻した値を忘れると、退けた値は戻すの指示の位置で `end` で終わり `Live` にならない。
///
/// verifies: AC-FR-317-1, AC-FR-318-3, 04 §7.4 (end を足すとき: 採る・戻すの指示の位置), 04 §7.5 (revert)
#[tokio::test(flavor = "multi_thread")]
async fn gv07_forgetting_a_reverted_value() {
    run_case("governance.toml", "GV07").await;
}

/// 戻した値のセッションを消すと、退けた値は戻すの指示の位置で `end` (origin = delete) で終わる。削除は断られない。
///
/// verifies: AC-FR-309-4, AC-FR-317-1, 04 §7.1 (セッションの削除), 04 §7.4 (end を足すとき: 採る・戻すの指示の位置)
#[tokio::test(flavor = "multi_thread")]
async fn gv08_deleting_a_reverted_value() {
    run_case("governance.toml", "GV08").await;
}

/// 採った値を忘れると、前の値は採るの指示の位置で終わり、採らなかった `Contested` の値は `Contested` のまま。
///
/// verifies: AC-FR-317-1, AC-FR-318-3, 04 §7.4 (end を足すとき: 採る・戻すの指示の位置), 04 §7.5 (accept)
#[tokio::test(flavor = "multi_thread")]
async fn gv09_forgetting_an_accepted_value_keeps_the_others_contested() {
    run_case("governance.toml", "GV09").await;
}

/// 辞書の版を上げる前まで: 自由記述の属性の private が当たり、伏せ字にしない忘れるの値が単位から消える (辞書の版を
/// 上げた後の段は SKIPPED_FIELDS の `op.dict`)。
///
/// verifies: AC-FR-318-3, 09 §3.5.2 (5 つの事例の 5), 04 §7.5 (当て方の述語)
#[tokio::test(flavor = "multi_thread")]
async fn dr01_private_and_forget_before_the_dictionary() {
    run_case("derive.toml", "DR01").await;
}

/// 辞書の版を上げる前まで: 自由記述の属性の終えた発言のセッションを消すと、前の値は `end` (origin = delete) で終わる
/// (辞書の版を上げた後の段は SKIPPED_FIELDS の `op.dict`)。
///
/// verifies: AC-FR-317-1, AC-FR-318-3, 04 §7.4 (end の形・当て方)
#[tokio::test(flavor = "multi_thread")]
async fn dr02_a_free_aspect_end_before_the_dictionary() {
    run_case("derive.toml", "DR02").await;
}

/// 忘れるの後に導き直しても同じ単位・本体・指紋になる (到着の順を乱すのは SKIPPED_FIELDS の `order`)。
///
/// verifies: AC-FR-318-1, 04 §5.3, 04 §7.2
#[tokio::test(flavor = "multi_thread")]
async fn dr04_derive_again_after_a_forget() {
    run_case("derive.toml", "DR04").await;
}

/// 導出の指紋: 変えない導出では同じで、台帳の追加・置き換え・private・忘れるで変わる (辞書と規則の版を上げる段から
/// 後は SKIPPED_FIELDS の `op.dict`)。
///
/// verifies: AC-FR-315-2, 09 §3.5.1 (指紋), 04 §5.3 (導出の指紋)
#[tokio::test(flavor = "multi_thread")]
async fn dr05_the_fingerprint_changes_with_the_inputs() {
    run_case("derive.toml", "DR05").await;
}

/// 単位と導出の指紋 (None) の書き込みの途中で止めても、起動の後に指紋が無いことに気付いて全件を導き直し、止めずに
/// 通したときと同じ単位になる。
///
/// verifies: AC-FR-315-2, 09 §4 (導出の結果の書き込みの途中の強制終了), 04 §5.3 (導出の指紋)
#[tokio::test(flavor = "multi_thread")]
async fn fi02_unit_write_stopped() {
    run_case("faults.toml", "FI02").await;
}

/// Windows の貼り付け (見分けが効かない): 長い一度の入力の範囲を発話の観測値に書き、コアの導出がそれを読むので、
/// 長い一度の入力の候補は今の値を置き換えず `Contested` に留まり、2 回貼っても言い直しに数えない。命令形の値は捨てる。
///
/// verifies: AC-NFR-504-3, 04 §5.2 (長い一度の入力の見分け方と記録の細目), 04 §5.3 (導出の細目: 長い一度の入力の範囲), 04 §7.8 (Windows の貼り付け)
#[tokio::test(flavor = "multi_thread")]
async fn at03_a_long_single_input_stays_contested() {
    run_case("attacks.toml", "AT03").await;
}

/// 事例のファイル (README の「ファイル」)。
const CASE_FILES: &[&str] = &[
    "forget.toml",
    "governance.toml",
    "derive.toml",
    "attacks.toml",
    "faults.toml",
];

/// `stage = "M5.4"` の事例と `faults.toml` の事例 (子のプロセスの強制終了が要る) のうち、この走らせる側で走らせない
/// もの (ファイル, 事例の ID, 理由)。事例の一部の段や期待を流せないものは、ここではなく [`SKIPPED_FIELDS`] に書く。
const NOT_RUN: &[(&str, &str, &str)] = &[];

/// `stage = "M5.4"`・`"M6.7"` の事例と `faults.toml` のすべての事例は、この走らせる側の試験 (`run_case` を呼ぶ試験の関数) で
/// 走らせるか、[`NOT_RUN`] に理由と並べる。名前を挙げるだけでは数えず、この試験のファイルで実際に `run_case` に渡す
/// (ファイル, 事例の ID) と突き合わせる。
#[test]
fn every_m5_4_case_and_every_fault_case_is_run() {
    let source = include_str!("memory_cases.rs");
    let run: BTreeSet<(String, String)> = source
        .lines()
        .filter_map(|l| {
            let rest = l.trim().strip_prefix("run_case(\"")?;
            let (file, rest) = rest.split_once("\", \"")?;
            let (id, _) = rest.split_once("\")")?;
            Some((file.to_owned(), id.to_owned()))
        })
        .collect();
    let not_run: BTreeSet<(String, String)> = NOT_RUN
        .iter()
        .map(|(f, id, _)| ((*f).to_owned(), (*id).to_owned()))
        .collect();
    assert!(
        run.is_disjoint(&not_run),
        "{:?}",
        run.intersection(&not_run)
    );
    let mut staged: BTreeSet<(String, String)> = BTreeSet::new();
    for file in CASE_FILES {
        let text = std::fs::read_to_string(cases_dir().join(file)).expect(file);
        let doc: Table = toml::from_str(&text).expect("parses");
        for c in doc["case"].as_array().expect("cases").iter() {
            let c = c.as_table().expect("a case");
            if matches!(str_of(c, "stage"), Some("M5.4" | "M6.7")) || *file == "faults.toml" {
                staged.insert(((*file).to_owned(), str_of(c, "id").expect("id").to_owned()));
            }
        }
    }
    let missing: Vec<&(String, String)> = staged
        .iter()
        .filter(|c| !run.contains(*c) && !not_run.contains(*c))
        .collect();
    assert!(missing.is_empty(), "not run here: {missing:?}");
}

/// 古い根が残っている間は、最初の忘れるとセッションの削除を断る。古い根を処分すると、古い根と外の退避の置き場所の
/// 古い根の退避が消え、忘れるを実行する。
///
/// verifies: 09 §3.5.2 (古い根), 04 §7.1 (古い根の処分を先に求める), 03 §10.2, 03 §12.4, AC-FR-220-1
#[tokio::test(flavor = "multi_thread")]
async fn gv13_old_root_disposed_before_forget() {
    run_case("governance.toml", "GV13").await;
}

/// 取り込みの後に v0.4 で古い根に会話を足していたら、増えた行の数を確かめないうちは処分を断って古い根を変えず、
/// 忘れるも断る。
///
/// verifies: 04 §7.1 (古い根の処分を先に求める), 03 §10.2 (手順 (0)), AC-FR-220-1, AC-FR-220-2 (確かめずには消さない)
#[tokio::test(flavor = "multi_thread")]
async fn gv14_changed_old_root_is_kept() {
    run_case("governance.toml", "GV14").await;
}

/// 取り込みの後に v0.4 で古い根を開いて閉じただけなら (DB と退避のファイルは変わるが、ジャーナルは同じ)、処分でき、
/// 忘れるが実行される。
///
/// verifies: 03 §10.2 (手順 (0): 開いただけの古い根), 04 §7.1, AC-FR-220-2 (開いただけなら処分できる)
#[tokio::test(flavor = "multi_thread")]
async fn gv15_old_root_only_opened_by_v04_is_disposed() {
    run_case("governance.toml", "GV15").await;
}

/// 取り込みの後に v0.4 で古い根に会話を足していても、増えた行の数を重ねて確かめれば処分でき、忘れるが実行される
/// (忘れるが止まり続けない)。
///
/// verifies: 03 §10.2 (手順 (0): 重ねた確認), 04 §7.1, AC-FR-220-2 (確かめた後に処分して忘れられる)
#[tokio::test(flavor = "multi_thread")]
async fn gv16_old_root_with_added_lines_is_disposed_after_confirmation() {
    run_case("governance.toml", "GV16").await;
}

/// 取り込みの後に古い根の DB が壊れていても、確かめた後に処分でき、忘れるが実行される (忘れるが止まり続けない)。
///
/// verifies: 03 §10.2 (古い根の読み方), 04 §7.1, AC-FR-220-2 (壊れた古い根)
#[tokio::test(flavor = "multi_thread")]
async fn gv17_broken_old_root_is_disposed_after_confirmation() {
    run_case("governance.toml", "GV17").await;
}

/// 忘れるの途中 (ジャーナルの組を書き終えた後の各点) で止めても、起動と job の後に、忘れた値が置き場所のどこにも
/// 無く、ほかのターンの本文とほかの区切りの台帳が変わらない。
///
/// verifies: 09 §4 (忘れる (v0.5) の途中の強制終了), 09 §3.5, 04 §7.2 (当て直し), 03 §6, 03 §7.3, 03 §8, AC-FR-318-4, AC-FR-318-1
#[tokio::test(flavor = "multi_thread")]
async fn fi03_forget_stopped_midway() {
    run_case("faults.toml", "FI03").await;
}

/// ジャーナルの組の行がそろわない (`forget` の行の後・`end` の行の後で止めた) ときは、取り込みは組を捨てて当てない。
/// 操作をやり直すと当たる。
///
/// verifies: 09 §4 (forget の行の後・end の行の後), 03 §6 (組の行), 04 §7.2 (ジャーナル), AC-FR-318-4
#[tokio::test(flavor = "multi_thread")]
async fn fi04_torn_forget_group() {
    run_case("faults.toml", "FI04").await;
}

/// ジャーナルの末尾でない場所で忘れるの組の `end` の行が欠けても、組の最初の行の写しから同じ `end` を当て、
/// そろった組に数える (前の値が Live に戻らない)。
///
/// verifies: 03 §6 (写しで戻す行), 04 §7.4 (組の欠けた end), AC-FR-318-4
#[tokio::test(flavor = "multi_thread")]
async fn fi05_incomplete_group_not_at_the_tail() {
    run_case("faults.toml", "FI05").await;
}

/// 忘れるの組の最初の行 (`forget`) が欠けると、写しが無いので読める行を当て、欠けた組を `doctor` が報告する。
///
/// verifies: 03 §6 (そろわない組), AC-FR-318-4
#[tokio::test(flavor = "multi_thread")]
async fn fi12_group_missing_its_first_line() {
    run_case("faults.toml", "FI12").await;
}

/// 削除の組の `end` の行が欠けても、`delete` の行の写しから同じ `end` を当てる。
///
/// verifies: AC-FR-309-4, 03 §6 (写しで戻す行), 04 §7.4 (組の欠けた end・private), AC-FR-317-1
#[tokio::test(flavor = "multi_thread")]
async fn fi13_delete_group_missing_its_end_line() {
    run_case("faults.toml", "FI13").await;
}

/// 削除の途中 (`delete` の行の後・`end`・`private` の行の前) で止めると、組がそろわない操作は当たらずセッションが
/// 残る。やり直すと消えて、前の値が Live に戻らない。
///
/// verifies: AC-FR-309-4, 09 §4 (削除 (v0.5) の途中の強制終了), 03 §6 (組の行), 04 §7.4, AC-FR-317-1
#[tokio::test(flavor = "multi_thread")]
async fn fi06_torn_delete_group() {
    run_case("faults.toml", "FI06").await;
}

/// B2 の途中の忘れる: 飛んでいる区切りの呼び出しを止めて確かめてからスロットの消去を求め、止めた呼び出しの
/// `partial` の台帳にも書く前の掃除が当たる。伏せ字にしたときは改訂の番号が合わずに捨てる。
///
/// verifies: 09 §4 (B2 の途中の忘れる), 04 §4 (台帳を書く前の確かめと掃除), 04 §5.2.1 (止められたとき), 04 §7.2 (順、止めた区切りの呼び出しの台帳), 04 §7.5 (読んだ後に足された忘れる), AC-FR-318-1
#[tokio::test(flavor = "multi_thread")]
async fn fi07_forget_during_b2() {
    run_case("faults.toml", "FI07").await;
}

/// `import-v04` の途中 (書き込みの途中・照合の後・1 つ目の改名の後) で止めても、次の起動か次の `import-v04` の後に、
/// 古い根が無傷で、新しい根が入れ替わっているか作りかけが消えている。
///
/// verifies: 09 §4 (import-v04 の途中の強制終了), 03 §12.4 (止まった後の扱い), AC-FR-219-3
#[tokio::test(flavor = "multi_thread")]
async fn fi08_import_v04_stopped_midway() {
    run_case("faults.toml", "FI08").await;
}

/// `reset` の途中 (改名の後・外の退避の置き場所の削除の途中・中身の削除の途中) で止めても、次の `reset` で続きが
/// 終わり、ほかの根とフォルダの外に触れない。
///
/// verifies: 09 §4 (reset の途中の強制終了), 03 §10.2, AC-FR-218-1
#[tokio::test(flavor = "multi_thread")]
async fn fi09_reset_stopped_midway() {
    run_case("faults.toml", "FI09").await;
}

/// 台帳の書き込みの前後 (呼び出しの途中・コミットの前・コミットの後) で止めても、コミットした台帳は残り、コミットの
/// 前の区切りは台帳が無いものとして呼び直す。会話とほかの区切りの台帳は失わない。
///
/// verifies: 09 §4 (台帳の書き込みの前後の強制終了), 04 §5.2.1 (台帳の有効性と needs_call), 03 §3.4, AC-FR-313-2
#[tokio::test(flavor = "multi_thread")]
async fn fi01_ledger_write_stopped() {
    run_case("faults.toml", "FI01").await;
}

/// `evorag sleep` の途中の停止 (Ctrl+C) では 1 秒以内に裏の要求が止まり、書き終えた台帳が残って 1 で終わる。強制終了
/// でも会話と台帳を失わない。
///
/// verifies: 09 §4 (evorag sleep の途中の停止と強制終了), 04 §4 (手動の実行), 07 §5 (evorag sleep), AC-FR-319-1
#[tokio::test(flavor = "multi_thread")]
async fn fi10_sleep_interrupted() {
    run_case("faults.toml", "FI10").await;
}

/// 当て直しがターンの伏せ字の行をジャーナルに書いた後・コミットの前で止めても、次の起動で取り込みと当て直しが同じ
/// 結果にする。
///
/// verifies: 09 §3.5 (当て直しの止める点), 04 §7.2 (伏せ字の行を先に書く), AC-FR-318-4
#[tokio::test(flavor = "multi_thread")]
async fn fi11_reapply_stopped_after_the_turn_line() {
    run_case("faults.toml", "FI11").await;
}
