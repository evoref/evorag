//! 全件の導出 (B4) の sleep-time の手順 (04 §4 の手順 4、§5.3、v0.5 の根)。
//!
//! 台帳 (手順 3) の後、区切りの鍵 (手順 5) の前に置く。台帳か指示か選択が変わった ([`touch`]) か、起動時の軽い
//! 検査で記録した成分が今と合わなかった ([`check_at_start`]) ときだけ動く。
//!
//! 1. 単位を書く経路のロック (04 §5.2.1) を取り、記録を読む: すべての台帳 (指紋の成分)・区切りごとに使う台帳
//!    ([`evorag_memory::select_ledger`])・指示・台帳の根拠のターンのセッションのすべてのターン (04 §5.3 の
//!    「導出に渡すターン」)。
//! 2. 今の入力の指紋が記録した指紋と同じなら、導き直さない (指紋は単位を書き終えた最後の依頼で書くので、単位は
//!    その入力から作ったもの)。
//! 3. 導く ([`evorag_memory::derive::derive`]。関門の結果の覚えはこのプロセスの中だけに持つ)。`import-v04` の根では、
//!    `import.v04_ended` の表で足す `end` を書いて導き直し、無くなるまで繰り返す (04 §7.4)。
//! 4. 単位の集合を丸ごと置き換える (足す・変わったものを書き直す・無くなったものを消す) と、指紋・軽い検査の成分・
//!    数えた理由の件数を書く (04 §5.3 の「単位の書き方」)。操作が多いときは単位の境で分け、最初の依頼で指紋を
//!    消し、最後の依頼で書く。最後の依頼は、使った台帳の本体・指示の件数と最大の ID・単位の根拠のターンの改訂の
//!    番号が読んだときと合うことを、書き手のトランザクションの中で確かめる (合わなければ捨てて導き直す)。
//!
//! 導出は LLM を使わない。利用者が操作したら (と終了のとき)、段の間 (読んだ後・導くたび・書く依頼の間) で止め、
//! 書かずに終える (関門の結果の覚えは残るので、次の機会の導出は速い)。進み具合は指紋から分かるので job を書かない
//! (04 §4)。`memory.forget_key` が使えない・指示を読めないときは導かない (03 §3.1.1 のフェイルクローズ)。
//!
//! 区切りの鍵の手順 ([`super::keys`]) は、記録した指紋の成分が今と合うとき ([`recorded_matches`]) だけ鍵を入れる
//! (導出で private の印を付けた単位の値でふるうため)。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use evorag_memory::ForgetKey;
use evorag_memory::b3::{Dictionary, Env, Rules};
use evorag_memory::corrections::CORRECTION_V1;
use evorag_memory::derive::{
    self, Components, Counts, DerivedUnit, DirectiveStamp, GateCache, Inputs, LedgerDigest,
    Speaker, Stamp, TurnInput, Versions,
};
use evorag_memory::{
    DirectiveBody, DirectiveSet, KIND_DIRECTIVE, KIND_PROPOSAL, KIND_SEGMENT, KIND_TURN, KIND_UNIT,
    LedgerBody, LedgerRead, LedgerStatus, REL_IN_SESSION, RuleVersions, SegmentBody, SelectEnv,
    Selected, StoredLedger, TURN_REV_FIELD, Turn, TurnRole, UNIT_V, UnitBody, UnitState, V04Ended,
    read_ledger, select_ledger, turn_rev_checked,
};
use evorag_store::{Envelope, Read, ReadTxn, Store, WriteOp, WriteRequest, meta};
use evorag_types::api::Event;
use evorag_types::{Id, PromptLanguage};
use serde::{Deserialize, Serialize};

use super::keys::{Choice, RecordedChoice};
use crate::Inner;

/// 1 回の書き込みの依頼に入れる操作の数の目安 (`evorag rebuild` と同じ。書き手を長く塞がないため)。単位の操作は
/// 単位の境で分けるので、1 つの依頼はこれを少し超えうる。
const OPS_PER_WRITE: usize = 2_000;

/// 記録する指紋の形の版 (`memory.derive_fingerprint` の JSON の `v`)。
const RECORD_V: u32 = 1;

/// 試験のための注入 ([`crate::Core::inject_derive`])。
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Injected {
    /// 次の何回の導出を、記録を読めなかったものとして失敗させるか。
    pub(crate) failures: usize,
    /// 1 回の依頼の操作の数の目安 (無ければ [`OPS_PER_WRITE`])。
    pub(crate) ops_per_write: Option<usize>,
    /// この番号の依頼を、書き手に前提の外れで断らせる (一度だけ)。
    pub(crate) stale_batch: Option<usize>,
}

/// 手順の状態 (このプロセスの間だけ)。
#[derive(Default)]
pub(crate) struct State {
    /// 台帳・指示・選択が変わるたびに増える。導き終えた版と違えば、もう一度確かめる。
    version: u64,
    clean: Option<u64>,
    /// 関門 1〜7 の結果の覚え (プロセスの中だけ、04 §5.3)。導いている間は取り出している。
    cache: GateCache,
    /// このプロセスの間に導いて単位を書いた回数。
    runs: usize,
    /// このプロセスの間に、指紋が記録と同じで導かなかった回数 (起動時の軽い検査で済んだ回を含む)。
    skipped: usize,
    /// 最後に導いたときの単位の数 (数えた理由の件数は指紋と一緒に記録する、`doctor` が読む)。
    last_units: Option<usize>,
    /// このプロセスの間に `import.v04_ended` で足した `end` の数。
    import_ends: usize,
    injected: Injected,
}

fn state(inner: &Inner) -> std::sync::MutexGuard<'_, State> {
    inner.derive.lock().unwrap_or_else(|e| e.into_inner())
}

/// 本筋の導出の関門の結果の覚えの写し (段 3 の縮むかの確かめ・見張りの比べ・別名の呼び名の導き直しが使う)。覚えの
/// 鍵には版と鍵の由来と辞書の要約が入るので、ほかの対応付けで導いても誤らない (04 §5.3)。写しを使い、本筋の覚えは
/// 書き換えない (ほかの対応付けで導くと、その回に使わなかった鍵が除かれるため)。本筋の導出が取り出している間は空。
fn cache_copy(inner: &Inner) -> GateCache {
    state(inner).cache.clone()
}

/// 導出の入力 (台帳・指示・選択) が変わったかもしれない。
pub(crate) fn touch(inner: &Inner) {
    state(inner).version += 1;
}

/// 試験のための注入。
pub(crate) fn inject(inner: &Inner, injected: Injected) {
    state(inner).injected = injected;
}

/// 要るか (起動時の突き合わせが済み、鍵が使え、確かめていない変更があるとき)。
pub(crate) fn needed(inner: &Inner) -> bool {
    if inner.facts_key.key().is_none() || !inner.startup_done.load(Ordering::SeqCst) {
        return false;
    }
    let st = state(inner);
    st.clean != Some(st.version)
}

/// 試験と `doctor` のための数 ([`super::LedgerStats`] に入れる)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Stats {
    pub(crate) runs: usize,
    pub(crate) skipped: usize,
    pub(crate) units: Option<usize>,
    pub(crate) import_ends: usize,
}

pub(crate) fn stats(inner: &Inner) -> Stats {
    let st = state(inner);
    Stats {
        runs: st.runs,
        skipped: st.skipped,
        units: st.last_units,
        import_ends: st.import_ends,
    }
}

/// 記録する指紋 (`meta` の `memory.derive_fingerprint` の値。JSON)。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Recorded {
    v: u32,
    /// 導出の指紋 (64 桁の小文字の 16 進)。
    fingerprint: String,
    /// 起動時の軽い検査の成分 (04 §5.3)。
    stamp: Stamp,
    /// 書いた単位の数。
    units: usize,
    /// 数えた理由の件数 (理由の名前 → 数。値は持たない、04 §5.3 の「数えた理由」)。
    counts: RecordedCounts,
    /// 導出に使った選択 (今の選択・`build_info`・直前の選択。`doctor --deep` が同じ選択で導き直す、03 §10.1)。
    /// この項目を足す前に書いた記録には無い (`None`)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selection: Option<RecordedChoice>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RecordedCounts {
    gates: BTreeMap<String, usize>,
    notes: BTreeMap<String, usize>,
    corrections: BTreeMap<String, usize>,
    fold: BTreeMap<String, usize>,
    mismatched: usize,
}

fn named<K: Copy>(
    m: &BTreeMap<K, usize>,
    name: impl Fn(K) -> &'static str,
) -> BTreeMap<String, usize> {
    m.iter().map(|(k, v)| (name(*k).to_owned(), *v)).collect()
}

impl RecordedCounts {
    fn of(c: &Counts) -> Self {
        Self {
            gates: named(&c.gates, |k| k.as_str()),
            notes: named(&c.notes, |k| k.as_str()),
            corrections: named(&c.corrections, |k| k.as_str()),
            fold: named(&c.fold, |k| k.as_str()),
            mismatched: c.mismatched,
        }
    }

    /// `doctor` に示す形にする (名前と数だけ)。
    fn into_report(self, units: usize) -> crate::root_report::DeriveCounts {
        crate::root_report::DeriveCounts {
            units,
            gates: self.gates,
            notes: self.notes,
            corrections: self.corrections,
            fold: self.fold,
            mismatched: self.mismatched,
        }
    }
}

fn recorded(r: &ReadTxn<'_>) -> Option<Recorded> {
    let raw = r.meta(meta::DERIVE_FINGERPRINT).ok()??;
    serde_json::from_str::<Recorded>(&raw)
        .ok()
        .filter(|x| x.v == RECORD_V)
}

/// 導出の版 (規則・辞書・プロファイルと、選択 `choice` の採った対応付け (段 3・まとめる、04 §5.10。無ければ成分に
/// 入れない))。
fn versions(rules: &Rules<'_>, choice: &Choice) -> Versions {
    Versions::new(
        Dictionary::bundled(),
        rules,
        evorag_memory::profile::PROFILE_VERSION,
    )
    .with_learned(choice.maps.digest())
}

fn directive_stamp(r: &ReadTxn<'_>) -> Option<DirectiveStamp> {
    let (count, max) = r.count_ids(KIND_DIRECTIVE).ok()?;
    Some(DirectiveStamp { count, max })
}

fn components<'a>(
    choice: &'a Choice,
    versions: &'a Versions,
    directives: DirectiveStamp,
    ledgers: &'a [LedgerDigest],
) -> Components<'a> {
    Components {
        ledgers,
        directives,
        versions,
        current: choice.current(),
        previous: choice.previous_selection(),
    }
}

/// 記録した指紋の軽い検査の成分 (台帳の件数と最大の ID・指示の件数と最大の ID・版・今の選択と直前の選択) が、
/// 今と合うか (04 §5.3)。記録が無い・読めない・合わなければ偽。台帳と指示はキーの範囲を数えるだけで、本体は
/// 復号しない (NFR-101)。区切りの鍵の手順も、鍵を入れる前にこれで確かめる (04 §5.5)。
pub(super) fn recorded_matches(r: &ReadTxn<'_>, choice: &Choice) -> bool {
    let Some(rec) = recorded(r) else {
        return false;
    };
    let (Ok((count, max)), Some(directives)) = (r.count_ids(KIND_PROPOSAL), directive_stamp(r))
    else {
        return false;
    };
    let rules = Rules::bundled();
    let versions = versions(&rules, choice);
    components(choice, &versions, directives, &[]).stamp_counted(count, max) == rec.stamp
}

/// 記録した導出の指紋 (`memory.derive_fingerprint` の `fingerprint`。無い・読めなければ `None`)。単位の索引が、
/// 世代を作ったときの指紋と比べる (05 §2.5)。
pub(crate) fn recorded_fingerprint(r: &ReadTxn<'_>) -> Option<String> {
    recorded(r).map(|x| x.fingerprint)
}

/// 単位が今の入力で導き終えてあるか ([`recorded_matches`] を今の選択で)。プロファイル (`crate::profile`) が、
/// 導出で付けた private の印を信じてよいかを確かめる (04 §5.4。区切りの鍵と同じフェイルクローズ、§5.5)。
pub(crate) fn units_current(inner: &Inner, r: &ReadTxn<'_>) -> bool {
    recorded_matches(r, &Choice::of(inner))
}

/// 導出が今の入力で済んでいるかを、後で別の読み取りの中で確かめるための今の選択 (想起が、材料を読むのと同じ
/// 読み取りで確かめる、04 §7.5 の「想起での private」)。
pub(crate) struct UnitsCheck {
    choice: Choice,
    /// 単位の索引を持つ根か (v0.6 の根。持たない根では、単位の索引の候補も縮退の理由も足さない、05 §2.5)。
    has_unit_index: bool,
    /// この想起で使う単位の索引の世代 (作った時点のもの)。
    unit_index: Option<std::sync::Arc<evorag_index::unit::Generation>>,
    /// 問いの entity の集合と、それを集めた導出の指紋 (05 §3.1 の 6)。
    entities: Option<(String, std::sync::Arc<std::collections::BTreeSet<String>>)>,
    /// 優先度と別名の鍵のスイッチ (v0.6、07 §4.2)。
    pub(crate) switches: crate::PrioritySwitches,
    /// 別名の鍵を引く鍵 (`memory.forget_key`。使えなければ `None`)。
    alias_key: Option<evorag_memory::ForgetKey>,
}

impl UnitsCheck {
    pub(crate) fn of(inner: &Inner) -> Self {
        Self {
            choice: Choice::of(inner),
            has_unit_index: inner.unit_index.is_some(),
            unit_index: inner.unit_index.as_ref().and_then(|ix| ix.current()),
            entities: super::unit_index::entities(inner),
            switches: inner.switches,
            alias_key: inner.facts_key.key().cloned(),
        }
    }

    /// 問い `query` で別名の鍵を引く (05 §3.2、04 §5.9 の「当たり方」)。鍵が使えない・読めないときは `None`。
    pub(crate) fn aliases(
        &self,
        store: &evorag_store::Store,
        lang: PromptLanguage,
        query: &str,
        session: Id,
    ) -> Option<crate::aliases::Found> {
        let key = self.alias_key.as_ref()?;
        let r = store.read().ok()?;
        crate::aliases::lookup(&r, key, lang, query, session)
    }

    /// 読み取り `r` で、問い `query` の entity が決まるか (05 §3.1 の 6)。単位の索引の世代が使え、entity の集合が
    /// その世代と同じ導出から集めたものであるときだけ判定する (そうでなければ `None`)。
    pub(crate) fn query_entity(
        &self,
        r: &ReadTxn<'_>,
        query: &str,
    ) -> Option<evorag_memory::unit_index::QueryEntity> {
        let g = self.unit_index.as_ref()?;
        let (derive, set) = self.entities.as_ref()?;
        if derive != g.derive() || !self.unit_index_usable(r, g) {
            return None;
        }
        evorag_memory::unit_index::query_entity(query, set)
    }

    /// 単位の索引を持つ根か。
    pub(crate) fn has_unit_index(&self) -> bool {
        self.has_unit_index
    }

    /// この想起で使う単位の索引の世代 (使えるかは [`Self::unit_index_usable`] で確かめる)。
    pub(crate) fn unit_index(&self) -> Option<&std::sync::Arc<evorag_index::unit::Generation>> {
        self.unit_index.as_ref()
    }

    /// 読み取り `r` で、単位の索引の世代 `g` を使えるか (05 §2.5 の「使えるか」: 導出の成分が今と合い、世代の
    /// 導出の指紋が記録と同じ)。
    pub(crate) fn unit_index_usable(
        &self,
        r: &ReadTxn<'_>,
        g: &evorag_index::unit::Generation,
    ) -> bool {
        self.current(r) && recorded_fingerprint(r).as_deref() == Some(g.derive())
    }

    /// 読み取り `r` で、記録した導出の成分が今と合うか ([`recorded_matches`])。
    pub(crate) fn current(&self, r: &ReadTxn<'_>) -> bool {
        recorded_matches(r, &self.choice)
    }
}

/// 起動時の軽い検査 (04 §4 の「要る作り直しは状態から求める」、§5.3): 記録した成分が今と合えば、導き直さない。
/// 合わない・記録が無い・読めなければ、裏の処理で導き直す。起動の後の突き合わせの中で呼ぶ。このプロセスでまだ
/// 一度も [`touch`] されていないときだけ、導き終えたものとする (起動の前に入った変更を取りこぼさないため)。合えば
/// 真。
pub(crate) async fn check_at_start(inner: &Arc<Inner>) -> bool {
    if inner.facts_key.key().is_none() {
        return false;
    }
    let choice = Choice::of(inner);
    let store = inner.store.clone();
    let same = tokio::task::spawn_blocking(move || {
        store
            .read()
            .ok()
            .is_some_and(|r| recorded_matches(&r, &choice))
    })
    .await
    .unwrap_or(false);
    let mut st = state(inner);
    if same && st.version == 0 {
        st.clean = Some(0);
        st.skipped += 1;
        tracing::info!("the derived units match the recorded inputs; no derivation at startup");
        true
    } else {
        tracing::info!(
            "the derived units do not match the recorded inputs; they are derived again"
        );
        false
    }
}

/// 今の単位 1 つ (読めた本体と封筒。本体を読めない・新しい版の単位は `None`)。
pub(super) type OldUnit = Option<(Envelope, UnitBody)>;

/// 読んだ記録 (導出の入力を借りる元)。
pub(super) struct Snapshot {
    /// すべての台帳の指紋の成分。
    digests: Vec<LedgerDigest>,
    /// 区切りの呼び出しの台帳 (区切りの ID ごと)。
    pub(super) ledgers: HashMap<Id, Vec<(Id, LedgerBody)>>,
    pub(super) directives: Vec<(Id, DirectiveBody)>,
    directive_stamp: DirectiveStamp,
    /// 台帳の根拠のターンのセッションの、読めたターン。
    pub(super) turns: Vec<Turn>,
    /// セッションごとの、すべてのターンの ID (読めないターンを含む。ID の順)。1 つ前のターンの鎖を作る。
    pub(super) chains: Vec<(Id, Vec<Id>)>,
    /// 今の単位。
    pub(super) units: HashMap<Id, OldUnit>,
    /// `import-v04` の表と取り込んだ時点 (`import-v04` の根で、照らし終えていないときだけ)。
    import: Option<(V04Ended, Id)>,
    /// 記録した区切り (`import.v04_ended` を照らし終えたかの判定に使う)。
    segments: Vec<SegmentBody>,
}

/// 導けない理由。
enum Unready {
    /// 記録を読めなかった・書けなかった (次の機会に試し直す)。
    Failed,
    /// 指示を読めない (忘れるの範囲を確かめられないので導かない、03 §3.1.1)。
    Closed,
    /// 利用者が操作した・終了する。
    Stopped,
}

fn load_directives(r: &ReadTxn<'_>) -> Result<Vec<(Id, DirectiveBody)>, Unready> {
    let mut bodies = Vec::new();
    let mut unreadable = 0usize;
    r.for_each(KIND_DIRECTIVE, |x| {
        match x {
            Read::Ok(e) => match e.body_as::<DirectiveBody>() {
                Ok(b) => bodies.push((e.id, b)),
                Err(_) => unreadable += 1,
            },
            _ => unreadable += 1,
        }
        true
    })
    .map_err(|_| Unready::Failed)?;
    if unreadable > 0 {
        tracing::warn!(
            unreadable,
            "directives could not be read; the derivation waits (forgotten ranges are not known)"
        );
        return Err(Unready::Closed);
    }
    Ok(bodies)
}

/// `import.source` の取り込んだ時刻の位置 (その時刻の最も小さい UUID v7 の形の ID)。
fn imported_at(r: &ReadTxn<'_>) -> Option<Id> {
    let raw = r.meta(meta::IMPORT_SOURCE).ok()??;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let ms = v.get("imported_at")?.as_i64()?;
    let mut b = [0u8; 16];
    b[..6].copy_from_slice(&ms.to_be_bytes()[2..]);
    b[6] = 0x70;
    b[8] = 0x80;
    Some(Id::from_bytes(b))
}

/// 区切りの呼び出しの台帳 (区切りの ID ごと)。
type SegmentLedgers = HashMap<Id, Vec<(Id, LedgerBody)>>;

/// すべての台帳の指紋の成分と、区切りの呼び出しの台帳 (区切りの ID ごと) を読む。
fn read_ledgers(
    r: &ReadTxn<'_>,
) -> Result<(Vec<LedgerDigest>, SegmentLedgers), evorag_store::StoreError> {
    let mut digests = Vec::new();
    let mut ledgers: SegmentLedgers = HashMap::new();
    r.for_each(KIND_PROPOSAL, |x| {
        match x {
            Read::Ok(e) => {
                digests.push(LedgerDigest {
                    id: e.id,
                    sha256: e.body_digest(),
                });
                if let Some(LedgerRead::Segment(body)) = read_ledger(&e)
                    && let Some(seg) = body.segment
                {
                    ledgers.entry(seg).or_default().push((e.id, *body));
                }
            }
            // 読めない台帳も指紋の成分に入れる (本体のハッシュの代わりに 0)。
            Read::Corrupt { id, .. } | Read::Newer { id, .. } => digests.push(LedgerDigest {
                id,
                sha256: [0; 32],
            }),
        }
        true
    })?;
    Ok((digests, ledgers))
}

/// 今の入力 (選択 `choice`・指示の成分・台帳の成分) の導出の指紋 (16 進)。
fn fingerprint_hex(
    choice: &Choice,
    directives: DirectiveStamp,
    digests: &[LedgerDigest],
) -> String {
    let rules = Rules::bundled();
    let versions = versions(&rules, choice);
    derive::fingerprint(&components(choice, &versions, directives, digests)).to_hex()
}

/// 記録した指紋と今の入力の指紋 `now` の比べ (03 §10.1)。
fn fingerprint_state(rec: Option<&Recorded>, now: &str) -> crate::deep::FingerprintState {
    use crate::deep::FingerprintState;
    match rec {
        None => FingerprintState::Missing,
        Some(x) if x.fingerprint == now => FingerprintState::Matches,
        Some(_) => FingerprintState::Differs,
    }
}

/// llama-server に繋がずに比べるときの選択 (03 §10.1 の細目): 記録した選択 (`selection`) を使い、記録に無ければ
/// 呼ぶ先が決まっていないときの選択 ([`Choice::fallback`]) を使う。記録 (読めれば) も返す。
fn offline_choice(
    r: &ReadTxn<'_>,
    memory_configured: bool,
) -> (Choice, crate::deep::SelectionBasis, Option<Recorded>) {
    use crate::deep::SelectionBasis;
    let rec = recorded(r);
    let (choice, basis) = match rec.as_ref().map(|x| x.selection.as_ref()) {
        Some(Some(sel)) => {
            let mut c = Choice::from_recorded(sel);
            c.maps = Arc::new(crate::learning::maps_read(r, c.dictionary));
            (c, SelectionBasis::Recorded)
        }
        Some(None) => (
            Choice::fallback(r, memory_configured),
            SelectionBasis::NoSelection,
        ),
        None => (
            Choice::fallback(r, memory_configured),
            SelectionBasis::NoRecord,
        ),
    };
    (choice, basis, rec)
}

/// 変わった分だけ読む突き合わせの照合 (`doctor --deep`、03 §10.1。04 §5.5 の「守り」)。`store` はデータ根の外の写し、
/// `root` はデータ根 (索引の指紋のファイルを読むだけ)。
pub(crate) fn deep_keys_check(
    store: &Store,
    root: &std::path::Path,
    lang: PromptLanguage,
    memory_configured: bool,
) -> crate::deep::KeysCheck {
    use crate::deep::{KeysCheck, KeysSide};
    use evorag_store::meta_values::IndexChanged;
    let Ok(r) = store.read() else {
        return KeysCheck::unavailable();
    };
    if r.meta(meta::FORMAT_VERSION).ok().flatten().as_deref() != Some(evorag_store::FORMAT_V06) {
        return KeysCheck {
            segments: KeysSide::NotApplicable,
            units: KeysSide::NotApplicable,
        };
    }
    let changed = IndexChanged::read(r.meta(meta::INDEX_CHANGED).ok().flatten().as_deref());
    let key = r
        .meta(meta::FORGET_KEY)
        .ok()
        .flatten()
        .and_then(|h| ForgetKey::from_hex(&h));
    let (choice, _, _) = offline_choice(&r, memory_configured);
    let current = recorded_matches(&r, &choice);
    drop(r);
    // 区切りの鍵: ファイルに記録した選択が今の比べ方の選択と違えば (c)。
    let (seg_recorded, seg_mark) = super::keys::recorded_with_choice(root);
    let seg_mark = seg_mark
        .filter(|(_, c)| *c == choice.recorded())
        .map(|(m, _)| m);
    let segments = compare_side(
        super::changed::scope(super::changed::Side::Segments, &changed, seg_mark),
        &seg_recorded,
        || {
            let key = key.as_ref()?;
            current
                .then(|| super::keys::full_fingerprints(store, lang, key, &choice))
                .flatten()
        },
    );
    let (unit_recorded, unit_mark) = super::unit_keys::recorded_file(root);
    let units = compare_side(
        super::changed::scope(super::changed::Side::Units, &changed, unit_mark),
        &unit_recorded,
        || {
            key.as_ref()?;
            current
                .then(|| super::unit_keys::full_fingerprints(store))
                .flatten()
        },
    );
    KeysCheck { segments, units }
}

/// 側 1 つの照合: (c) なら比べない。(a)・(b) なら、並びに無い ID について、ファイルの指紋と全件の指紋を比べる。
fn compare_side(
    scope: super::changed::Scope,
    recorded: &BTreeMap<Id, String>,
    full: impl FnOnce() -> Option<BTreeMap<Id, String>>,
) -> crate::deep::KeysSide {
    use super::changed::Scope;
    use crate::deep::KeysSide;
    let pending: BTreeSet<Id> = match scope {
        Scope::All => return KeysSide::Full,
        Scope::Nothing => BTreeSet::new(),
        Scope::Only(ids) => ids,
    };
    let Some(full) = full() else {
        return KeysSide::Unavailable;
    };
    let (mut missing, mut extra, mut differ, mut compared) = (0, 0, 0, 0);
    let ids: BTreeSet<&Id> = recorded.keys().chain(full.keys()).collect();
    for id in ids {
        if pending.contains(id) {
            continue;
        }
        compared += 1;
        match (recorded.get(id), full.get(id)) {
            (None, Some(_)) => missing += 1,
            (Some(_), None) => extra += 1,
            (Some(a), Some(b)) if a != b => differ += 1,
            _ => {}
        }
    }
    KeysSide::Compared {
        pending: pending.len(),
        compared,
        missing,
        extra,
        differ,
    }
}

/// `doctor` (読むだけの点検、03 §10) の導出の記録の照合: 導き直さずに、今の台帳と指示の成分から指紋を求めて記録と
/// 比べる (`doctor --deep` と同じ選択と比べ方)。比べた選択も持つ (台帳の段と残りの区切りを数えるため)。
pub(super) struct OfflineCheck {
    pub(super) choice: Choice,
    pub(super) basis: crate::deep::SelectionBasis,
    pub(super) fingerprint: crate::deep::FingerprintState,
    pub(super) selection_changed: bool,
    /// 記録した、最後の導出で数えた理由の件数 (記録が無ければ `None`)。
    pub(super) counts: Option<crate::root_report::DeriveCounts>,
}

/// [`OfflineCheck`] を求める。何も書かない。台帳か指示の件数を読めなければ `None`。
pub(super) fn offline_check(r: &ReadTxn<'_>, memory_configured: bool) -> Option<OfflineCheck> {
    use crate::deep::SelectionBasis;
    let (choice, basis, rec) = offline_choice(r, memory_configured);
    let (digests, _) = read_ledgers(r).ok()?;
    let directives = directive_stamp(r)?;
    let now = fingerprint_hex(&choice, directives, &digests);
    let role_model = super::save::role_model_of(r, memory_configured);
    Some(OfflineCheck {
        fingerprint: fingerprint_state(rec.as_ref(), &now),
        selection_changed: basis == SelectionBasis::Recorded
            && choice.intended_model() != role_model,
        counts: rec.map(|x| x.counts.into_report(x.units)),
        choice,
        basis,
    })
}

/// どの単位にも当たらなかった取り込みの private の数 (04 §7.5 の「取り込んだ指示の位置」)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportedPrivates {
    /// `import-v04` で作った根ではない。
    NotImported,
    /// `memory.forget_key` が無い・形が正しくない (値の鍵で当てられないので数えない、03 §3.1.1)。
    KeyUnavailable,
    /// 導出の記録が無い (取り込みの最初の導出の前か、導き直しの途中。数えない)。
    NotDerived,
    /// 読めない指示がある (当たりを確かめられない)。
    DirectivesUnreadable,
    /// 数えた。
    Unmatched(usize),
}

/// 記録した単位 (導出の結果) と指示から、どの単位にも当たらなかった取り込みの private を数える (導出と同じ指示の
/// 集合の作り方と当て方、[`evorag_memory::derive::unmatched_imported_privates`])。`doctor` と `/memory` が使う。
/// 何も書かない。
///
/// # Errors
/// 記録を読めないとき。
pub(crate) fn imported_privates(
    r: &ReadTxn<'_>,
    lang: PromptLanguage,
    key: Option<&ForgetKey>,
) -> Result<ImportedPrivates, evorag_store::StoreError> {
    if r.meta(meta::IMPORT_SOURCE)?.is_none() {
        return Ok(ImportedPrivates::NotImported);
    }
    let Some(key) = key else {
        return Ok(ImportedPrivates::KeyUnavailable);
    };
    if recorded(r).is_none() {
        return Ok(ImportedPrivates::NotDerived);
    }
    let directives = match load_directives(r) {
        Ok(d) => d,
        Err(Unready::Closed) => return Ok(ImportedPrivates::DirectivesUnreadable),
        Err(_) => {
            return Err(evorag_store::StoreError::Io(
                "the directives could not be read".into(),
            ));
        }
    };
    let rules = Rules::bundled();
    let set = DirectiveSet::new(
        directives,
        evorag_memory::redaction_marker(lang.as_str()),
        |s| rules.resolve_entity(s),
    );
    let mut units: Vec<DerivedUnit> = Vec::new();
    r.for_each(KIND_UNIT, |x| {
        if let Read::Ok(e) = x
            && e.v == UNIT_V
            && let Ok(body) = e.body_as::<UnitBody>()
        {
            units.push(DerivedUnit {
                id: e.id,
                body,
                private_by: None,
            });
        }
        true
    })?;
    Ok(ImportedPrivates::Unmatched(
        derive::unmatched_imported_privates(&units, &set, key).len(),
    ))
}

/// 台帳の成分と指示の成分から今の入力の指紋を求め、記録した指紋 (あれば) と同じかを返す関数。
type SameFingerprint<'a> = dyn Fn(&[LedgerDigest], DirectiveStamp, Option<&Recorded>) -> bool + 'a;

/// 記録を読む。`same` が真なら `Ok(None)` (単位とターンは読まない)。
fn read_snapshot(store: &Store, same: &SameFingerprint<'_>) -> Result<Option<Snapshot>, Unready> {
    let r = store.read().map_err(|_| Unready::Failed)?;
    let directives = load_directives(&r)?;
    let directive_stamp = directive_stamp(&r).ok_or(Unready::Failed)?;
    let (digests, ledgers) = read_ledgers(&r).map_err(|_| Unready::Failed)?;
    let import = r
        .meta(meta::IMPORT_V04_ENDED)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<V04Ended>(&raw).ok())
        .filter(|t| !t.done)
        .and_then(|t| Some((t, imported_at(&r)?)));
    // 照らし終えていない `import.v04_ended` があれば、指紋が同じでも照らす。
    if import.is_none() && same(&digests, directive_stamp, recorded(&r).as_ref()) {
        return Ok(None);
    }
    // 台帳の根拠のターンのセッション (04 §5.3 の「導出に渡すターン」)。
    let mut sources: BTreeSet<Id> = BTreeSet::new();
    for list in ledgers.values() {
        for (_, b) in list {
            sources.extend(b.sentences.iter().map(|s| s.turn));
            sources.extend(b.inputs.refs.iter().map(|s| s.turn));
        }
    }
    let mut sessions: BTreeSet<Id> = BTreeSet::new();
    for t in &sources {
        if let Ok(Some(Read::Ok(e))) = r.get(KIND_TURN, *t)
            && let Ok(b) = e.body_as::<evorag_memory::TurnBody>()
        {
            sessions.insert(b.session);
        }
    }
    let mut turns = Vec::new();
    let mut chains = Vec::new();
    for s in &sessions {
        turns.extend(evorag_memory::session_turns(&r, *s).map_err(|_| Unready::Failed)?);
        let mut ids: Vec<Id> = r
            .links_to(*s, REL_IN_SESSION)
            .map_err(|_| Unready::Failed)?
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        ids.sort();
        chains.push((*s, ids));
    }
    let mut units = HashMap::new();
    r.for_each(KIND_UNIT, |x| {
        match x {
            Read::Ok(e) => {
                // 新しい版の単位は、読めない単位として導き直して置き換える (03 §4.2 の規則 6)。
                let body = (e.v == UNIT_V)
                    .then(|| e.body_as::<UnitBody>().ok())
                    .flatten();
                units.insert(e.id, body.map(|b| (e, b)));
            }
            Read::Corrupt { id, .. } | Read::Newer { id, .. } => {
                units.insert(id, None);
            }
        }
        true
    })
    .map_err(|_| Unready::Failed)?;
    let mut segments = Vec::new();
    if import.is_some() {
        r.for_each(KIND_SEGMENT, |x| {
            if let Read::Ok(e) = x
                && let Ok(b) = e.body_as::<SegmentBody>()
            {
                segments.push(b);
            }
            true
        })
        .map_err(|_| Unready::Failed)?;
    }
    Ok(Some(Snapshot {
        digests,
        ledgers,
        directives,
        directive_stamp,
        turns,
        chains,
        units,
        import,
        segments,
    }))
}

/// すべての入力を読む (指紋を比べない。忘れるの計画が、今の入力で導くため)。
pub(super) fn read_all(store: &Store) -> Option<Snapshot> {
    read_snapshot(store, &|_, _, _| false).ok().flatten()
}

/// ターンの今の改訂の番号。
pub(super) fn revs_of(turns: &[Turn]) -> HashMap<Id, u32> {
    turns
        .iter()
        .filter_map(|t| Some((t.envelope.id, turn_rev_checked(&t.envelope)?)))
        .collect()
}

/// 今の選択で、区切りごとに使う台帳を選ぶ (04 §5.2.1)。`complete` の台帳を選んだ区切りを `complete` に足す。
fn select_all<'a>(
    ledgers: &'a HashMap<Id, Vec<(Id, LedgerBody)>>,
    choice: &Choice,
    revs: &HashMap<Id, u32>,
    complete: &mut BTreeSet<Id>,
) -> Vec<Selected<'a>> {
    let env = SelectEnv {
        current: choice.current(),
        build_info: &choice.build_info,
        extra_hash: None,
        reasoning_budget: None,
        n_ctx: None,
        previous: choice.previous_selection(),
        versions: RuleVersions::current(CORRECTION_V1),
        turn_rev: |id: Id| revs.get(&id).copied(),
    };
    let mut segments: Vec<&Id> = ledgers.keys().collect();
    segments.sort();
    let mut selected: Vec<Selected<'a>> = Vec::new();
    for seg in segments {
        let stored: Vec<StoredLedger<'a>> = ledgers[seg]
            .iter()
            .map(|(id, body)| StoredLedger { id: *id, body })
            .collect();
        if let Some(s) = select_ledger(*seg, &stored, &env) {
            if LedgerStatus::of(&s.ledger.body.status) == LedgerStatus::Complete {
                complete.insert(*seg);
            }
            selected.push(s);
        }
    }
    selected
}

/// 導出の入力のうち、写しに依らないもの (値の鍵の鍵・プロンプトの言語・選択)。
pub(super) struct Basis<'a> {
    pub(super) key: &'a ForgetKey,
    pub(super) lang: PromptLanguage,
    pub(super) choice: &'a Choice,
}

/// 台帳 (区切りごと)・ターン・指示の写しから、選択 `basis.choice` で導く (忘れるの計画が、計画を当てた入力を
/// メモリの上で導き直すため、04 §7.1。`doctor --deep` が記録から導き直すため、03 §10.1)。`Inner` を使わない。
pub(super) fn derive_from(
    basis: &Basis<'_>,
    ledgers: &HashMap<Id, Vec<(Id, LedgerBody)>>,
    turns: &BTreeMap<Id, TurnInput<'_>>,
    directives: &[(Id, DirectiveBody)],
    revs: &HashMap<Id, u32>,
    cache: &mut GateCache,
) -> derive::Derived {
    let key = basis.key;
    let rules = Rules::bundled();
    let mut complete = BTreeSet::new();
    let selected = select_all(ledgers, basis.choice, revs, &mut complete);
    let set = DirectiveSet::new(
        directives.iter().cloned(),
        evorag_memory::redaction_marker(basis.lang.as_str()),
        |s| rules.resolve_entity(s),
    );
    derive::derive(
        &Inputs {
            ledgers: &selected,
            turns,
            directives: &set,
            env: Env {
                dictionary: Dictionary::bundled(),
                rules: &rules,
                key,
            },
            dates: derive::dates::date_rules(),
            maps: &basis.choice.maps,
        },
        cache,
    )
}

/// 指示の `aliases` (04 §7.5、13 §6.5 の作りの細目 (M6.8)): 導出が使っている entity の別名で `entity` へ写した、写す
/// 前の呼び名 (辞書順。`entity` 自身は除く)。
pub(crate) fn aliases_of(
    renamed: &BTreeMap<String, BTreeSet<String>>,
    entity: Option<&str>,
) -> Vec<String> {
    entity
        .and_then(|e| renamed.get(e))
        .map(|set| {
            set.iter()
                .filter(|n| Some(n.as_str()) != entity)
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// 今の入力で導いたときの、entity の別名で写した呼び名 ([`evorag_memory::derive::Derived::renamed`])。使う対応付けに
/// entity の別名が無ければ導かずに空を返す。記録を読めない・鍵が無いときは `None`。
pub(crate) fn renamed_now(inner: &Inner) -> Option<BTreeMap<String, BTreeSet<String>>> {
    let choice = Choice::of(inner);
    if choice.maps.names.is_empty() {
        return Some(BTreeMap::new());
    }
    let key = inner.facts_key.key()?.clone();
    let snap = read_all(&inner.store)?;
    let revs = revs_of(&snap.turns);
    let long = long_inputs_of(&snap.turns);
    let turns = turn_inputs(&snap.turns, &snap.chains, &long);
    let basis = Basis {
        key: &key,
        lang: inner.language,
        choice: &choice,
    };
    Some(
        derive_from(
            &basis,
            &snap.ledgers,
            &turns,
            &snap.directives,
            &revs,
            &mut cache_copy(inner),
        )
        .renamed,
    )
}

/// 区切り `segments` の台帳だけを、対応付けを `with` と `without` にして 2 回導き、関門で捨てた候補の数の組を返す
/// (段 3 の見張りの関門で捨てた数、13 §5.5 の作りの細目 (M6.8))。記録を読めない・鍵が無いときは `None`。
pub(crate) fn gate_discards(
    inner: &Inner,
    with: &evorag_memory::LearnedMaps,
    without: &evorag_memory::LearnedMaps,
    segments: &BTreeSet<Id>,
) -> Option<(usize, usize)> {
    let key = inner.facts_key.key()?.clone();
    let snap = read_all(&inner.store)?;
    let ledgers: HashMap<Id, Vec<(Id, LedgerBody)>> = snap
        .ledgers
        .iter()
        .filter(|(seg, _)| segments.contains(seg))
        .map(|(seg, l)| (*seg, l.clone()))
        .collect();
    let revs = revs_of(&snap.turns);
    let long = long_inputs_of(&snap.turns);
    let turns = turn_inputs(&snap.turns, &snap.chains, &long);
    let mut cache = cache_copy(inner);
    let mut count = |maps: &evorag_memory::LearnedMaps| {
        let mut choice = Choice::of(inner);
        choice.maps = Arc::new(maps.clone());
        let basis = Basis {
            key: &key,
            lang: inner.language,
            choice: &choice,
        };
        derive_from(
            &basis,
            &ledgers,
            &turns,
            &snap.directives,
            &revs,
            &mut cache,
        )
        .counts
        .gates
        .values()
        .sum::<usize>()
    };
    Some((count(with), count(without)))
}

/// 採った対応付けに `extra` を足す前後で導き、指示 (忘れる・private・`end`・`pin`) が当たる単位の集合 (根拠の
/// (ターン, 値の範囲) で比べる) が縮む指示を返す (13 §6.5)。記録を読めない・鍵が無いときは `None` (採らない側に
/// 倒す)。指示が 1 つも単位に当たっていなければ、足した後を導かずに空を返す。
pub(crate) fn shrinking(inner: &Inner, extra: &evorag_memory::LearnedMaps) -> Option<Vec<Id>> {
    let key = inner.facts_key.key()?.clone();
    let snap = read_all(&inner.store)?;
    let choice = Choice::of(inner);
    let revs = revs_of(&snap.turns);
    let long = long_inputs_of(&snap.turns);
    let turns = turn_inputs(&snap.turns, &snap.chains, &long);
    // 前の導出は本筋と同じ対応付けなので、本筋の覚えの写しでほぼすべて当たる。後の導出も、同じ写しを使い回す。
    let mut cache = cache_copy(inner);
    let mut derive_with = |choice: &Choice| {
        let basis = Basis {
            key: &key,
            lang: inner.language,
            choice,
        };
        derive_from(
            &basis,
            &snap.ledgers,
            &turns,
            &snap.directives,
            &revs,
            &mut cache,
        )
    };
    let before = derive_with(&choice);
    if before.reach.by.is_empty() {
        return Some(Vec::new());
    }
    let mut merged = (*choice.maps).clone();
    merged.aspects.extend(extra.aspects.iter().cloned());
    merged.names.extend(extra.names.iter().cloned());
    let mut after_choice = Choice::of(inner);
    after_choice.maps = Arc::new(merged.sorted());
    let after = derive_with(&after_choice);
    Some(after.reach.shrunk_from(&before.reach))
}

/// 発話のターンの長い一度の入力の範囲 (観測値 `obs.long_inputs` を記録したまま、04 §5.3 の「導出の細目」)。範囲の
/// ある発話のターンだけを持つ (応答のターンと、v0.5 より前に書いたターンは範囲が無いものとして導く、04 §5.2)。
/// [`turn_inputs`] に渡す。
pub(super) fn long_inputs_of(turns: &[Turn]) -> BTreeMap<Id, Vec<std::ops::Range<usize>>> {
    turns
        .iter()
        .filter(|t| t.body.role == TurnRole::User)
        .filter_map(|t| {
            let ranges = t.body.obs.as_ref()?.long_input_ranges();
            (!ranges.is_empty()).then_some((t.envelope.id, ranges))
        })
        .collect()
}

/// 導出に渡すターン (同じセッションの 1 つ前のターンを指す形、04 §5.3)。鎖はセッションのすべてのターンの ID で
/// 作り、読めない・改訂の番号を読めないターンは渡さない (鎖の欠けになり、その先の訂正は `context_missing` に
/// 倒れる)。長い一度の入力の範囲は `long` ([`long_inputs_of`]) から渡す (導出の指紋には入れない、04 §5.2)。
pub(super) fn turn_inputs<'t>(
    turns: &'t [Turn],
    chains: &[(Id, Vec<Id>)],
    long: &'t BTreeMap<Id, Vec<std::ops::Range<usize>>>,
) -> BTreeMap<Id, TurnInput<'t>> {
    let by_id: HashMap<Id, &Turn> = turns.iter().map(|t| (t.envelope.id, t)).collect();
    let mut out = BTreeMap::new();
    for (session, ids) in chains {
        let mut prev: Option<Id> = None;
        for id in ids {
            if let Some(t) = by_id.get(id)
                && let Some(rev) = turn_rev_checked(&t.envelope)
            {
                let speaker = match t.body.role {
                    TurnRole::User => Speaker::User,
                    TurnRole::Assistant | TurnRole::System => Speaker::Assistant,
                };
                out.insert(
                    *id,
                    TurnInput {
                        session: *session,
                        prev,
                        speaker,
                        rev,
                        text: &t.body.text,
                        tz_offset: t.body.obs.as_ref().and_then(|o| o.tz_offset),
                        long_inputs: long.get(id).map_or(&[], Vec::as_slice),
                    },
                );
            }
            prev = Some(*id);
        }
    }
    out
}

/// 導いた結果 (書く前)。
struct Outcome {
    units: Vec<DerivedUnit>,
    record: Recorded,
    /// 今の単位 (足す・書き直す・消すを決める)。
    old: HashMap<Id, OldUnit>,
    /// 使った台帳と本体の SHA-256 (書く前に、変わっていないことを確かめる)。
    used: Vec<(Id, [u8; 32])>,
    /// 書く前に確かめる指示の件数と最大の ID (足した `end` を含む)。
    directives: DirectiveStamp,
    /// 単位の根拠のターンと、読んだときの改訂の番号。
    anchors: BTreeMap<Id, u32>,
    /// 照らし終えた印を書く `import.v04_ended` の値。
    import_done: Option<String>,
}

enum Prepared {
    /// 今の入力の指紋が、記録した指紋と同じ (導き直さない)。
    Same,
    Derived(Box<Outcome>),
    Unready(Unready),
}

/// 止める印 (利用者の操作・終了・手順の future が落とされた)。
struct Stop<'a> {
    inner: &'a Inner,
    generation: u64,
    cancel: &'a AtomicBool,
}

impl Stop<'_> {
    fn now(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
            || self.inner.shutting_down.load(Ordering::SeqCst)
            || self.inner.activity.generation() != self.generation
    }
}

/// 手順の future が落とされたら (終了の abort)、裏のスレッドにも止めさせる。
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// 取り込んだターンの区切りの台帳がそろったか (`import.v04_ended` の照らし終えた印、03 §12.4・04 §7.4)。取り込んだ
/// 時点より前のターンだけからなる記録した区切りのすべてに、使う台帳 (選び方で選べるもの) があり、`complete`。
fn imported_segments_done(segments: &[SegmentBody], complete: &BTreeSet<Id>, at: Id) -> bool {
    segments
        .iter()
        .filter(|s| !s.pairs.is_empty() && s.pairs.iter().all(|t| *t < at))
        .all(|s| s.id().is_some_and(|id| complete.contains(&id)))
}

/// 記録を読み、要れば導く (裏のスレッドで、単位を書く経路のロックの下で呼ぶ)。`import-v04` の `end` は、ここで
/// 書いて導き直す。2 つ目は、書いた `end` の数 (失敗・停止のときも、書けた分を数える)。
fn prepare(
    inner: &Arc<Inner>,
    choice: &Choice,
    cache: &mut GateCache,
    stop: &Stop<'_>,
) -> (Prepared, usize) {
    let Some(key) = inner.facts_key.key() else {
        return (Prepared::Unready(Unready::Closed), 0);
    };
    let rules = Rules::bundled();
    let versions = versions(&rules, choice);
    let same = |digests: &[LedgerDigest], directives: DirectiveStamp, rec: Option<&Recorded>| {
        let now = derive::fingerprint(&components(choice, &versions, directives, digests));
        rec.is_some_and(|r| r.fingerprint == now.to_hex())
    };
    let snap = match read_snapshot(&inner.store, &same) {
        Ok(Some(s)) => s,
        Ok(None) => return (Prepared::Same, 0),
        Err(e) => return (Prepared::Unready(e), 0),
    };
    if stop.now() {
        return (Prepared::Unready(Unready::Stopped), 0);
    }
    let mut directive_stamp = snap.directive_stamp;

    // 区切りごとに使う台帳 (04 §5.2.1)。
    let revs = revs_of(&snap.turns);
    let mut complete: BTreeSet<Id> = BTreeSet::new();
    let selected = select_all(&snap.ledgers, choice, &revs, &mut complete);
    let long = long_inputs_of(&snap.turns);
    let turns = turn_inputs(&snap.turns, &snap.chains, &long);
    let lang = inner.language;
    let mut bodies = snap.directives.clone();
    let directive_set = |bodies: &[(Id, DirectiveBody)]| {
        DirectiveSet::new(
            bodies.iter().cloned(),
            evorag_memory::redaction_marker(lang.as_str()),
            |s| rules.resolve_entity(s),
        )
    };
    let run = |directives: &DirectiveSet, cache: &mut GateCache| {
        derive::derive(
            &Inputs {
                ledgers: &selected,
                turns: &turns,
                directives,
                env: Env {
                    dictionary: Dictionary::bundled(),
                    rules: &rules,
                    key,
                },
                dates: derive::dates::date_rules(),
                maps: &choice.maps,
            },
            cache,
        )
    };
    let mut directives = directive_set(&bodies);
    let mut derived = run(&directives, cache);
    let mut ends = 0usize;
    let mut import_done = None;
    if let Some((table, at)) = &snap.import {
        // 足した `end` を書いて導き直し、無くなるまで繰り返す (組ごとに表の値の数で止まる、04 §7.4)。
        let mut settled = false;
        for _ in 0..=table.values.len() {
            if stop.now() {
                return (Prepared::Unready(Unready::Stopped), ends);
            }
            let found = derive::import_ends(&derived, table, &directives, key, *at, |s| {
                rules.resolve_entity(s)
            });
            if found.is_empty() {
                settled = true;
                break;
            }
            let w = crate::writes(inner);
            let mut ops = Vec::new();
            let mut added = Vec::new();
            for e in &found {
                let body = e.body();
                match w.directive(&body) {
                    Ok((id, o)) => {
                        ops.extend(o);
                        added.push((id, body));
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "an import end could not be made");
                        return (Prepared::Unready(Unready::Failed), ends);
                    }
                }
            }
            if let Err(err) = inner
                .writer
                .submit_wait(WriteRequest::background_durable(ops))
            {
                tracing::warn!(error = %err, "import ends could not be written");
                return (Prepared::Unready(Unready::Failed), ends);
            }
            ends += added.len();
            for (id, _) in &added {
                directive_stamp.count += 1;
                directive_stamp.max = directive_stamp.max.max(Some(*id));
            }
            bodies.extend(added);
            directives = directive_set(&bodies);
            derived = run(&directives, cache);
        }
        // 最後の照らしで足すものが無く、取り込んだターンの区切りに使う `complete` の台帳がそろったときだけ、
        // 照らし終えた印を書く (`partial`・`failed` の区切りは、後で呼び直した候補で値が戻りうるため)。
        if settled && imported_segments_done(&snap.segments, &complete, *at) {
            let mut done = table.clone();
            done.done = true;
            import_done = serde_json::to_string(&done).ok();
        }
    }
    if stop.now() {
        return (Prepared::Unready(Unready::Stopped), ends);
    }
    let parts = components(choice, &versions, directive_stamp, &snap.digests);
    let fingerprint = derive::fingerprint(&parts);
    let stamp = parts.stamp();
    let mut anchors = BTreeMap::new();
    for u in &derived.units {
        for a in &u.body.anchors {
            anchors.insert(a.turn, a.rev);
        }
    }
    let record = Recorded {
        v: RECORD_V,
        fingerprint: fingerprint.to_hex(),
        stamp,
        units: derived.units.len(),
        counts: RecordedCounts::of(&derived.counts),
        selection: Some(choice.recorded()),
    };
    tracing::debug!(
        units = derived.units.len(),
        hits = derived.cache.hits,
        misses = derived.cache.misses,
        "derived"
    );
    let digest: HashMap<Id, [u8; 32]> = snap.digests.iter().map(|d| (d.id, d.sha256)).collect();
    let used = selected
        .iter()
        .map(|s| {
            (
                s.ledger.id,
                digest.get(&s.ledger.id).copied().unwrap_or([0; 32]),
            )
        })
        .collect();
    let outcome = Outcome {
        units: derived.units,
        record,
        old: snap.units,
        used,
        directives: directive_stamp,
        anchors,
        import_done,
    };
    (Prepared::Derived(Box::new(outcome)), ends)
}

/// 単位の変化の件数 (状態の行の知らせ、04 §5.3 の「知らせ」)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Changes {
    added: usize,
    replaced: usize,
    contested: usize,
}

fn changes(old: &HashMap<Id, OldUnit>, new: &[DerivedUnit]) -> Changes {
    let mut c = Changes::default();
    for u in new {
        let before = old
            .get(&u.id)
            .and_then(|x| x.as_ref())
            .map(|(_, b)| b.state);
        let now = u.body.state;
        match before {
            None => c.added += 1,
            Some(b) => {
                if b == Some(UnitState::Live) && now == Some(UnitState::Superseded) {
                    c.replaced += 1;
                }
            }
        }
        if now == Some(UnitState::Contested) && before.flatten() != Some(UnitState::Contested) {
            c.contested += 1;
        }
    }
    c
}

/// 本体を読めない単位を、関係と副索引ごと消す操作 (封筒から副索引を作れないので、副索引を走査して消す)。
fn unreadable_unit_deletes(id: Id) -> Vec<WriteOp> {
    vec![
        WriteOp::Delete {
            kind: KIND_UNIT.into(),
            id,
        },
        WriteOp::DeleteLinksOf(id),
        WriteOp::DeleteLookupsOf {
            kind: KIND_UNIT.into(),
            id,
        },
    ]
}

/// 書く操作 (単位ごとのまとまり) と、変わった単位の数。
fn unit_writes(inner: &Inner, o: &Outcome) -> Result<(Vec<Vec<WriteOp>>, usize), String> {
    unit_diff(inner, &o.units, &o.old)
}

/// 導いた単位 `units` と今の単位 `old` の差の書き込み (単位ごとの組。足す・書き直す・消す) と、変えた単位の数。
pub(super) fn unit_diff(
    inner: &Inner,
    units: &[DerivedUnit],
    old: &HashMap<Id, OldUnit>,
) -> Result<(Vec<Vec<WriteOp>>, usize), String> {
    let now = inner.clock.now();
    let mut groups = Vec::new();
    let mut changed = 0usize;
    let keep: BTreeSet<Id> = units.iter().map(|u| u.id).collect();
    for u in units {
        let mut ops = Vec::new();
        let previous = match old.get(&u.id) {
            Some(Some((e, b))) => {
                if *b == u.body {
                    continue;
                }
                Some(e)
            }
            // 同じ ID の読めない・新しい版の単位は、先に消してから書く (03 §4.2 の規則 6)。
            Some(None) => {
                ops.extend(unreadable_unit_deletes(u.id));
                None
            }
            None => None,
        };
        ops.extend(
            evorag_memory::unit_ops(u.id, now, &u.body, previous).map_err(|e| e.to_string())?,
        );
        groups.push(ops);
        changed += 1;
    }
    let mut gone: Vec<&Id> = old.keys().filter(|id| !keep.contains(id)).collect();
    gone.sort();
    for id in gone {
        let ops = match &old[id] {
            Some((e, _)) => evorag_memory::unit_delete_ops(e),
            None => unreadable_unit_deletes(*id),
        };
        groups.push(ops);
        changed += 1;
    }
    Ok((groups, changed))
}

/// 書く依頼に分ける (`limit` は 1 回の依頼の操作の数の目安)。最後の依頼に、前提 (使った台帳の本体・指示の件数と
/// 最大の ID・根拠のターンの改訂の番号) と指紋を入れる。2 つ以上に分けるときは、最初の依頼で指紋を消す。
fn batches(
    groups: Vec<Vec<WriteOp>>,
    o: &Outcome,
    limit: usize,
) -> Result<Vec<Vec<WriteOp>>, String> {
    let mut out: Vec<Vec<WriteOp>> = Vec::new();
    let mut cur: Vec<WriteOp> = Vec::new();
    for g in groups {
        if !cur.is_empty() && cur.len() + g.len() > limit {
            out.push(std::mem::take(&mut cur));
        }
        cur.extend(g);
    }
    out.push(cur);
    if out.len() > 1 {
        out[0].insert(0, WriteOp::SetDeriveFingerprint(None));
    }
    let last = out.last_mut().expect("at least one request");
    for (id, digest) in &o.used {
        last.push(WriteOp::ExpectBody {
            kind: KIND_PROPOSAL.into(),
            id: *id,
            body: Some(*digest),
        });
    }
    last.push(WriteOp::ExpectIds {
        kind: KIND_DIRECTIVE.into(),
        count: o.directives.count,
        max: o.directives.max,
    });
    for (turn, rev) in &o.anchors {
        last.push(WriteOp::Expect {
            kind: KIND_TURN.into(),
            id: *turn,
            field: Some((TURN_REV_FIELD.into(), u64::from(*rev))),
        });
    }
    let record = serde_json::to_string(&o.record).map_err(|e| e.to_string())?;
    last.push(WriteOp::SetDeriveFingerprint(Some(record)));
    if let Some(done) = &o.import_done {
        last.push(WriteOp::SetMetaLatest {
            key: meta::IMPORT_V04_ENDED.into(),
            value: done.clone(),
        });
    }
    Ok(out)
}

/// 導き終えた (指紋が今の入力と合う)。区切りの鍵を、その単位の private の印でふるい直させ (04 §5.5)、プロファイルを
/// 作り直させる (04 §4 の手順 6、§5.4)。
fn settled(inner: &Inner, version: u64) {
    let mut st = state(inner);
    if st.version == version {
        st.clean = Some(version);
    }
    drop(st);
    super::keys::touch(inner);
    super::unit_keys::touch(inner);
    crate::profile::touch(inner);
}

/// 手順を動かす。利用者が操作したら段の間で止め、`None` を返す。終えたら、進んだか (単位か指紋を書いた・入力が
/// 変わったので続けるとき真)。
pub(crate) async fn run(inner: &Arc<Inner>, generation: u64) -> Option<bool> {
    if inner.activity.generation() != generation {
        return None;
    }
    let (version, injected) = {
        let mut st = state(inner);
        let injected = st.injected;
        st.injected.failures = st.injected.failures.saturating_sub(1);
        st.injected.stale_batch = None;
        (st.version, injected)
    };
    let choice = Choice::of(inner);
    // 読んでから書き終えるまで、単位を書く経路のロックを持つ (04 §5.2.1 の「書き込みの直列化」)。
    let lock = inner.facts_lock.clone().lock_owned().await;
    if inner.activity.generation() != generation {
        return None;
    }
    if injected.failures > 0 {
        tracing::warn!("the derivation failed (injected)");
        return Some(false);
    }
    let mut cache = std::mem::take(&mut state(inner).cache);
    let cancel = Arc::new(AtomicBool::new(false));
    let _cancel_on_drop = CancelOnDrop(cancel.clone());
    let worker = inner.clone();
    let joined = tokio::task::spawn_blocking(move || {
        let stop = Stop {
            inner: &worker,
            generation,
            cancel: &cancel,
        };
        let prepared = prepare(&worker, &choice, &mut cache, &stop);
        (prepared, cache)
    })
    .await;
    let Ok(((prepared, ends), cache)) = joined else {
        return Some(false);
    };
    state(inner).cache = cache;
    if ends > 0 {
        // 指示を足したので、台帳の手順と区切りの鍵も突き合わせ直す (止まった・失敗したときも、書けた分は数える)。
        state(inner).import_ends += ends;
        super::touch(inner);
        super::keys::touch(inner);
        tracing::info!(ends, "ends were added from the v0.4 state table");
    }
    let outcome = match prepared {
        Prepared::Same => {
            state(inner).skipped += 1;
            settled(inner, version);
            // 読んだ後に入力が変わっていれば、すぐに確かめ直す (待たせない)。
            return Some(state(inner).version != version);
        }
        Prepared::Unready(Unready::Stopped) => return None,
        Prepared::Unready(Unready::Closed | Unready::Failed) => return Some(false),
        Prepared::Derived(o) => o,
    };
    if inner.activity.generation() != generation {
        return None;
    }
    let (groups, changed) = match unit_writes(inner, &outcome) {
        Ok(x) => x,
        Err(e) => {
            tracing::warn!(error = %e, "derived units could not be written");
            return Some(false);
        }
    };
    let limit = injected.ops_per_write.unwrap_or(OPS_PER_WRITE);
    let mut requests = match batches(groups, &outcome, limit) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, "derived units could not be written");
            return Some(false);
        }
    };
    if let Some(i) = injected.stale_batch
        && let Some(ops) = requests.get_mut(i)
    {
        // 試験のため: 無い台帳を前提に入れて、書き手に断らせる。
        ops.push(WriteOp::Expect {
            kind: KIND_PROPOSAL.into(),
            id: Id::from_bytes([0; 16]),
            field: None,
        });
    }
    let n = requests.len();
    for (i, ops) in requests.into_iter().enumerate() {
        if i > 0 && inner.activity.generation() != generation {
            // 指紋は最初の依頼で消してあるので、次の機会に導き直す。
            return None;
        }
        if let Err(e) = crate::write_outcome(inner, evorag_memory::units_request(ops)).await {
            tracing::warn!(error = %e, batch = i, batches = n, "derived units were not written");
            // 前の依頼まで書けた (指紋は消してある) か、読んだ後に入力が変わった (台帳の置き換え・伏せ字・指示) なら、
            // 待たせずに読み直して導き直す (書けた分だけ、次の回の差分は小さくなる)。
            return Some(i > 0 || state(inner).version != version);
        }
        // 試験のための観測の点: 依頼を 1 つ書き終えた (2 つ以上に分けたときは、最後の依頼の前は指紋が無く単位が
        // 書きかけ。09 §4 の「導出の結果の書き込みの途中の強制終了」の止める点)。
        inner.points.mark("units_batch_commit");
    }
    drop(lock);
    let c = changes(&outcome.old, &outcome.units);
    {
        let mut st = state(inner);
        st.runs += 1;
        st.last_units = Some(outcome.units.len());
    }
    settled(inner, version);
    tracing::info!(
        units = outcome.units.len(),
        changed,
        added = c.added,
        replaced = c.replaced,
        contested = c.contested,
        "units derived"
    );
    if c != Changes::default() {
        crate::emit(
            inner,
            Event::FactsChanged {
                added: c.added,
                replaced: c.replaced,
                contested: c.contested,
            },
        );
    }
    Some(true)
}

/// セッション `session` のターンを根拠に持つ単位を消す操作と、導出の指紋を消す操作 (セッションの削除と同じ依頼に
/// 入れる、04 §7.1)。単位は副索引 `src` で引く。消す単位が無ければ空。
///
/// # Errors
/// 記録を読めないとき。
pub(crate) fn session_unit_deletes(
    r: &ReadTxn<'_>,
    session: Id,
) -> Result<Vec<WriteOp>, evorag_store::StoreError> {
    let mut units: BTreeSet<Id> = BTreeSet::new();
    for (turn, _) in r.links_to(session, REL_IN_SESSION)? {
        let found = r.lookup(
            KIND_UNIT,
            evorag_memory::LOOKUP_UNIT_SRC,
            &evorag_store::LookupRange::Eq(evorag_store::key::Part::Id(turn)),
            false,
            None,
        )?;
        units.extend(found.into_iter().map(|e| e.id));
    }
    let mut ops = Vec::new();
    for id in &units {
        match r.get(KIND_UNIT, *id)? {
            Some(Read::Ok(e)) => ops.extend(evorag_memory::unit_delete_ops(&e)),
            _ => ops.extend(unreadable_unit_deletes(*id)),
        }
    }
    if !ops.is_empty() {
        ops.push(WriteOp::SetDeriveFingerprint(None));
    }
    Ok(ops)
}

/// `doctor --deep` の導出のし直しの照合 (03 §10.1)。`store` (データ根の外の写し) のすべての入力を読み、生きている導出と
/// 同じ関数 ([`derive_from`]) で導き直して、保存した単位と層ごとに比べ、今の入力の指紋を記録した指紋と比べる。選択は
/// 記録した選択 (`selection`) を使い、記録に無ければ呼ぶ先が決まっていないときの選択 ([`Choice::fallback`]) を使う
/// (llama-server に繋がない)。何も書かない。結果は ID と件数だけ (NFR-502)。
pub(crate) fn deep_check(
    store: &Store,
    lang: PromptLanguage,
    memory_configured: bool,
) -> Result<crate::deep::DeriveCheck, crate::deep::DeriveCheckError> {
    use crate::deep::{DeriveCheck, DeriveCheckError, LayerDiff, SelectionBasis};
    let read_error = |e: evorag_store::StoreError| DeriveCheckError::Read(e.to_string());
    let r = store.read().map_err(read_error)?;
    let key = r
        .meta(meta::FORGET_KEY)
        .map_err(read_error)?
        .and_then(|h| ForgetKey::from_hex(&h))
        .ok_or(DeriveCheckError::KeyUnavailable)?;
    let role_model = super::save::role_model_of(&r, memory_configured);
    let (choice, selection, rec) = offline_choice(&r, memory_configured);
    drop(r);
    let snap = match read_snapshot(store, &|_, _, _| false) {
        Ok(Some(s)) => s,
        Err(Unready::Closed) => return Err(DeriveCheckError::DirectivesUnreadable),
        Ok(None) | Err(Unready::Failed | Unready::Stopped) => {
            return Err(DeriveCheckError::Read(
                "the records could not be read".into(),
            ));
        }
    };
    let revs = revs_of(&snap.turns);
    let long = long_inputs_of(&snap.turns);
    let turns = turn_inputs(&snap.turns, &snap.chains, &long);
    let basis = Basis {
        key: &key,
        lang,
        choice: &choice,
    };
    let mut cache = GateCache::default();
    let derived = derive_from(
        &basis,
        &snap.ledgers,
        &turns,
        &snap.directives,
        &revs,
        &mut cache,
    );
    let rules = Rules::bundled();
    // `import-v04` の根で、`import.v04_ended` の表から生きている導出が足す `end` (04 §7.4。足すと単位が変わる)。
    let import_ends = snap.import.as_ref().map_or(0, |(table, at)| {
        let set = DirectiveSet::new(
            snap.directives.iter().cloned(),
            evorag_memory::redaction_marker(lang.as_str()),
            |s| rules.resolve_entity(s),
        );
        derive::import_ends(&derived, table, &set, &key, *at, |s| {
            rules.resolve_entity(s)
        })
        .len()
    });
    let now = fingerprint_hex(&choice, snap.directive_stamp, &snap.digests);
    let fingerprint = fingerprint_state(rec.as_ref(), &now);
    // 層ごとの食い違い (0 が world、1 が episode)。
    let mut layers = [LayerDiff::default(), LayerDiff::default()];
    let slot = |l: evorag_memory::UnitLayer| match l {
        evorag_memory::UnitLayer::World => 0,
        evorag_memory::UnitLayer::Episode => 1,
    };
    for u in &derived.units {
        let d = &mut layers[slot(u.body.layer)];
        match snap.units.get(&u.id) {
            None => d.missing += 1,
            Some(Some((_, b))) if *b == u.body => {}
            // 本体が違う・読めない・新しい版の単位 (生きている導出は書き直す)。
            Some(_) => d.differ += 1,
        }
    }
    let ids: BTreeSet<Id> = derived.units.iter().map(|u| u.id).collect();
    let mut unreadable_extra = 0usize;
    for (id, old) in &snap.units {
        if ids.contains(id) {
            continue;
        }
        match old {
            Some((_, b)) => layers[slot(b.layer)].extra += 1,
            None => unreadable_extra += 1,
        }
    }
    let [world, episode] = layers;
    Ok(DeriveCheck {
        world,
        episode,
        unreadable_extra,
        derived: derived.units.len(),
        stored: snap.units.len(),
        fingerprint,
        selection,
        selection_changed: selection == SelectionBasis::Recorded
            && choice.intended_model() != role_model,
        import_ends,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 選択 (`selection`) を足す前に書いた記録も読め、選択は無いものとして扱う (03 §3.1.1)。
    ///
    /// verifies: 03 §3.1.1 (`memory.derive_fingerprint` の `selection`)
    #[test]
    fn a_record_without_the_selection_still_reads() {
        let old = r#"{"v":1,"fingerprint":"00","stamp":{"components":{}},"units":0,"counts":{"gates":{},"notes":{},"corrections":{},"fold":{},"mismatched":0}}"#;
        let rec: Recorded = serde_json::from_str(old).expect("an older record");
        assert!(rec.selection.is_none());
        let again = serde_json::to_string(&rec).expect("json");
        assert!(!again.contains("selection"), "{again}");
    }

    /// 照合は、並びの ID (次の突き合わせが読み直す) を除いて、ファイルと全件の指紋を比べる。(c) なら比べない。
    ///
    /// verifies: 03 §10.1 (変わった分だけ読む突き合わせの照合)
    #[test]
    fn the_keys_check_skips_the_listed_ids_and_the_full_reads() {
        use super::super::changed::Scope;
        use crate::deep::KeysSide;
        let id = |n: u8| Id::from_bytes([n; 16]);
        let file: BTreeMap<Id, String> = [
            (id(1), "a".into()),
            (id(2), "b".into()),
            (id(3), "c".into()),
        ]
        .into();
        let full: BTreeMap<Id, String> = [
            (id(1), "a".into()),
            (id(2), "x".into()),
            (id(4), "d".into()),
        ]
        .into();
        assert_eq!(
            compare_side(Scope::Nothing, &file, || Some(full.clone())),
            KeysSide::Compared {
                pending: 0,
                compared: 4,
                missing: 1,
                extra: 1,
                differ: 1
            }
        );
        // 並びにある 2・3・4 は比べない。
        assert_eq!(
            compare_side(Scope::Only([id(2), id(3), id(4)].into()), &file, || {
                Some(full.clone())
            }),
            KeysSide::Compared {
                pending: 3,
                compared: 1,
                missing: 0,
                extra: 0,
                differ: 0
            }
        );
        assert_eq!(compare_side(Scope::All, &file, || None), KeysSide::Full);
        assert_eq!(
            compare_side(Scope::Nothing, &file, || None),
            KeysSide::Unavailable
        );
    }
}
