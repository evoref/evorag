//! `[非表示]` の置き換えを、添える往復・リランクに渡す往復・帯と `/memory` と出典の詳細に出す本文・訂正の検証の
//! プロンプトに入れる直前の応答に当てる (04 §7.1・§7.5、05 §3.4)。保存した本文は変えない。
//!
//! 伏せる範囲は往復ごとに決まる ([`evorag_memory::Masker`])。事実の出典は利用者の発話なので、応答だけを渡された
//! ときは、その往復の発話 (の ID と改訂の番号) を DB から足して判定する。
//!
//! 忘れるの指示と合わないターン (04 §7.2 の「合わないターン」) は、伏せるのではなく除く ([`Hide::excluded`])。
//! 想起・候補の帯・リランク・裏の LLM の呼び出し (ノート・訂正の検証・事実の抽出) は、本文を使う前にこれで確かめる。

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use evorag_memory::derive::DerivedUnit;
use evorag_memory::{
    DirectiveSet, ForgetKey, KIND_PROPOSAL, KIND_SEGMENT, KIND_TURN, KIND_UNIT,
    LOOKUP_LEDGER_SEGMENT, LOOKUP_SEGMENT_SESSION, LOOKUP_UNIT_SRC, LedgerBody, LedgerStatus,
    Masker, PrivateUnit, SegmentBody, Turn, TurnForgets, TurnRole, TurnText, UnitBody,
    apply_ranges, hidden_marker, redaction_marker, turn_rev,
};
use evorag_store::key::Part;
use evorag_store::{LookupRange, Read, ReadTxn};
use evorag_types::Id;

use crate::prompt::PromptLanguage;

/// 伏せる材料と印。
pub(crate) struct Hide {
    masker: Masker,
    marker: &'static str,
    /// 忘れるの指示 (合わないターンを見分ける)。
    forgets: TurnForgets,
    /// 忘れるの指示が掛かるターン。
    forget_turns: BTreeSet<Id>,
    /// 伏せ字の印 (プロンプトの言語で選ぶ)。
    redaction: &'static str,
    /// v0.5 の根で、解かれていない private の指示があるときの、単位による伏せ方の材料。
    units: Option<UnitPrivacy>,
    /// 想起の経路で、後継の値がまだ単位になっていないかもしれないターンを見分ける材料 ([`Hide::unsettled`])。
    unsettled: Option<Unsettled>,
}

/// 単位が private か (記録の印か、今の指示の集合での当たり、04 §7.5)。
pub(crate) struct UnitPrivacy {
    set: DirectiveSet,
    key: ForgetKey,
}

impl UnitPrivacy {
    /// 記録から読む。解かれていない private の指示が無ければ `Ok(None)`。指示か鍵を読めなければ `Err(())`
    /// (伏せる値を確かめられない)。
    pub(crate) fn load(r: &ReadTxn<'_>, lang: PromptLanguage) -> Result<Option<Self>, ()> {
        let set = crate::ledgers::directive_set(r, lang).ok_or(())?;
        if set.privates().is_empty() {
            return Ok(None);
        }
        let key = r
            .meta(evorag_store::meta::FORGET_KEY)
            .ok()
            .flatten()
            .and_then(|h| ForgetKey::from_hex(&h))
            .ok_or(())?;
        Ok(Some(Self { set, key }))
    }

    /// 単位 `id` (本体 `body`) が private か。記録の印が付いていれば private (導き直す前の `/private off` では
    /// 伏せすぎる側)。印が無くても、今の指示の集合で当たれば private (指示を足してから導き直すまでの間も伏せる)。
    pub(crate) fn is_private(&self, id: Id, body: &UnitBody) -> bool {
        if body.private {
            return true;
        }
        let u = DerivedUnit {
            id,
            body: body.clone(),
            private_by: None,
        };
        evorag_memory::govern::private_info(&self.set, &self.key, &u).is_some()
    }

    /// 解かれていない「後継まで」の private の指示のうち、最も小さい ID。
    fn first_successor_rule(&self) -> Option<Id> {
        self.set
            .privates()
            .iter()
            .filter(|p| p.scope() == evorag_memory::PrivateScope::Successors)
            .map(|p| p.id())
            .min()
    }
}

/// 後継の値がまだ単位になっていないかもしれないターンを見分ける材料 (04 §7.5 の「想起での private」)。
struct Unsettled {
    /// 解かれていない「後継まで」の private の指示のうち、最も小さい ID。
    first: Id,
    /// 読み取りの時点で、導出が今の入力で済んでいたか。
    current: bool,
    /// セッションごとの、欠けの無い台帳を持つ区切りの往復 (発話のターン)。
    ledgered: RefCell<HashMap<Id, BTreeSet<Id>>>,
}

/// セッション `session` の区切りのうち、台帳を持つもののターン。
fn ledgered_turns(r: &ReadTxn<'_>, session: Id) -> BTreeSet<Id> {
    let mut out = BTreeSet::new();
    let Ok(segments) = r.lookup(
        KIND_SEGMENT,
        LOOKUP_SEGMENT_SESSION,
        &LookupRange::Eq(Part::Id(session)),
        false,
        None,
    ) else {
        return out;
    };
    for s in segments {
        // 欠けの無い台帳 (`complete` で、やり直しの後も失敗した部分が無い) だけを数える。`partial`・`failed` の
        // 台帳からは、後継の値が分からないかもしれない。
        let complete = r
            .lookup(
                KIND_PROPOSAL,
                LOOKUP_LEDGER_SEGMENT,
                &LookupRange::Eq(Part::Id(s.id)),
                false,
                None,
            )
            .is_ok_and(|v| {
                v.iter().any(|l| match r.get(KIND_PROPOSAL, l.id) {
                    Ok(Some(Read::Ok(e))) => e.body_as::<LedgerBody>().is_ok_and(|b| {
                        b.is_segment_call()
                            && b.status() == LedgerStatus::Complete
                            && b.failed_parts == 0
                    }),
                    _ => false,
                })
            });
        if !complete {
            continue;
        }
        if let Ok(Some(Read::Ok(e))) = r.get(KIND_SEGMENT, s.id)
            && let Ok(b) = e.body_as::<SegmentBody>()
        {
            out.extend(b.pairs);
        }
    }
    out
}

/// 往復の鍵 (利用者の発話の ID。応答は、その発話)。
fn exchange_key(t: &Turn) -> Id {
    match t.body.role {
        TurnRole::User => t.envelope.id,
        _ => t.body.reply_to.unwrap_or(t.envelope.id),
    }
}

impl Hide {
    /// 記録から読む。読めなければ `None` (伏せる値を確かめられないので、呼ぶ側は本文を添えない・出さない)。
    pub(crate) fn load(r: &ReadTxn<'_>, lang: PromptLanguage) -> Option<Self> {
        let redaction = redaction_marker(lang.as_str());
        match (Masker::load(r, redaction), TurnForgets::load(r)) {
            (Ok(masker), Ok(forgets)) => {
                let Ok(units) = UnitPrivacy::load(r, lang) else {
                    tracing::warn!("directives could not be read for hiding private units");
                    return None;
                };
                Some(Self {
                    masker,
                    marker: hidden_marker(lang.as_str()),
                    forget_turns: forgets.turns().collect(),
                    forgets,
                    redaction,
                    units,
                    unsettled: None,
                })
            }
            (Err(e), _) | (_, Err(e)) => {
                tracing::warn!(error = %e, "facts could not be read for hiding private values");
                None
            }
        }
    }

    /// 想起の経路のための読み込み ([`Self::load`] に、[`Self::unsettled`] の材料を足す)。`check` は v0.5 の根で
    /// 導出が今の入力で済んでいるかを確かめるもの (旧エンジンの根では `None`)。
    pub(crate) fn load_for_recall(
        r: &ReadTxn<'_>,
        lang: PromptLanguage,
        check: Option<&crate::ledgers::derive::UnitsCheck>,
    ) -> Option<Self> {
        let mut hide = Self::load(r, lang)?;
        if let (Some(check), Some(first)) = (
            check,
            hide.units
                .as_ref()
                .and_then(UnitPrivacy::first_successor_rule),
        ) {
            hide.unsettled = Some(Unsettled {
                first,
                current: check.current(r),
                ledgered: RefCell::new(HashMap::new()),
            });
        }
        Some(hide)
    }

    /// 往復 (発話のターン `turn`、セッション `session`) を、想起で添える往復・候補の帯・リランクから除くか: 解かれていない
    /// 「後継まで」の private の指示より後のターンで、導出が今の入力で済んでいないか、ターンの区切りが台帳を
    /// 持たない (後継の値がまだ単位になっていないかもしれない、04 §7.5 の「想起での private」)。台帳を作る呼び出し
    /// には当てない (導出が進まなくなるため)。
    pub(crate) fn unsettled(&self, r: &ReadTxn<'_>, turn: Id, session: Id) -> bool {
        let Some(u) = &self.unsettled else {
            return false;
        };
        if turn <= u.first {
            return false;
        }
        if !u.current {
            return true;
        }
        let mut cache = u.ledgered.borrow_mut();
        !cache
            .entry(session)
            .or_insert_with(|| ledgered_turns(r, session))
            .contains(&turn)
    }

    /// 往復のターン `turns` を根拠に持つ private の単位 (伏せる値)。
    fn private_units(&self, r: &ReadTxn<'_>, turns: &[Id]) -> Vec<PrivateUnit> {
        let Some(p) = &self.units else {
            return Vec::new();
        };
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for t in turns {
            let Ok(found) = r.lookup(
                KIND_UNIT,
                LOOKUP_UNIT_SRC,
                &LookupRange::Eq(Part::Id(*t)),
                false,
                None,
            ) else {
                // 引けなければ、伏せる値を確かめられないので往復の全体を伏せる (呼び手の `apply` が当てる)。
                out.push(PrivateUnit::new("", &[]));
                continue;
            };
            for f in found {
                if !seen.insert(f.id) {
                    continue;
                }
                match r.get(KIND_UNIT, f.id) {
                    Ok(Some(Read::Ok(e))) => match e.body_as::<UnitBody>() {
                        Ok(body) if p.is_private(f.id, &body) => {
                            out.push(PrivateUnit::new(&body.value, &body.anchors));
                        }
                        Ok(_) => {}
                        Err(_) => out.push(PrivateUnit::new("", &[])),
                    },
                    _ => out.push(PrivateUnit::new("", &[])),
                }
            }
        }
        out
    }

    /// ターン `turn` を除くか: 本文が忘れるの指示と合わない (当て直しが済んでいないものを含む、04 §7.2)。除いた
    /// ターンは、想起・候補の帯・リランク・裏の LLM の呼び出し・書き出しに使わない (伏せる前の本文かもしれない
    /// ため)。
    pub(crate) fn excluded(&self, turn: &evorag_store::Envelope) -> bool {
        self.forget_turns.contains(&turn.id)
            && crate::forgets::check_turn(&self.forgets, turn, self.redaction)
                != crate::forgets::TurnCheck::Current
    }

    /// 画面への印の範囲 (04 §7.3)。指示の無いターンは空。指示と合わないターン ([`Self::excluded`]) は `None`
    /// (画面は本文を出さない)。
    pub(crate) fn marks(&self, turn: &Turn) -> Option<Vec<evorag_store::forget::Mark>> {
        if !self.forget_turns.contains(&turn.envelope.id) {
            return Some(Vec::new());
        }
        if self.excluded(&turn.envelope) {
            return None;
        }
        self.forgets.marks(
            turn.envelope.id,
            &turn.body.text,
            turn_rev(&turn.envelope),
            self.redaction,
        )
    }

    /// 除くターン ([`Self::excluded`]) の本文を、伏せ字の印だけにする (会話の履歴と画面の表示。本文は使わずに、
    /// そこに発言があったことだけを残す)。除いたら `true`。
    pub(crate) fn withhold(&self, turn: &mut Turn) -> bool {
        if !self.excluded(&turn.envelope) {
            return false;
        }
        turn.body.text = self.redaction.to_owned();
        true
    }

    /// 伏せ字にしないで忘れた範囲 (`[非表示]` の範囲) を、ターン `turn` の本文に当てる (04 §7.1 の「今のセッションの
    /// 履歴」: 今のセッションの履歴を chat に送るときも、忘れた値は伏せる。private は今のセッションの履歴に残すので
    /// 当てない)。指示と合わないターン ([`Self::excluded`]) は、呼び手が先に [`Self::withhold`] で伏せ字の印にする。
    /// 範囲を求められないターンは、本文の全体を `[非表示]` にする (伏せる側に倒す)。
    pub(crate) fn hide_forgotten(&self, turn: &mut Turn) {
        if !self.forget_turns.contains(&turn.envelope.id) || self.excluded(&turn.envelope) {
            return;
        }
        match self.forgets.hidden_ranges(
            turn.envelope.id,
            &turn.body.text,
            turn_rev(&turn.envelope),
            self.redaction,
        ) {
            Some(ranges) if ranges.is_empty() => {}
            Some(ranges) => turn.body.text = apply_ranges(&turn.body.text, &ranges, self.marker),
            None => self.marker.clone_into(&mut turn.body.text),
        }
    }

    /// `turns` の本文に置き換えを当てる (往復ごとに)。除くターンの本文は空にする (呼び手は、使う前に
    /// [`Self::excluded`] で除く。念のため本文を出さない)。
    pub(crate) fn apply(&self, r: &ReadTxn<'_>, turns: &mut [Turn]) {
        for t in turns.iter_mut() {
            if self.excluded(&t.envelope) {
                t.body.text.clear();
            }
        }
        if self.masker.is_empty() && self.units.is_none() {
            return;
        }
        let mut groups: BTreeMap<Id, Vec<usize>> = BTreeMap::new();
        for (i, t) in turns.iter().enumerate() {
            groups.entry(exchange_key(t)).or_default().push(i);
        }
        for (key, idx) in groups {
            let masked = {
                let mut texts: Vec<TurnText<'_>> = idx
                    .iter()
                    .map(|&i| TurnText {
                        id: turns[i].envelope.id,
                        rev: turn_rev(&turns[i].envelope),
                        text: &turns[i].body.text,
                    })
                    .collect();
                if !texts.iter().any(|t| t.id == key)
                    && let Ok(Some(Read::Ok(e))) = r.get(KIND_TURN, key)
                {
                    texts.push(TurnText {
                        id: key,
                        rev: turn_rev(&e),
                        text: "",
                    });
                }
                let ids: Vec<Id> = texts.iter().map(|t| t.id).collect();
                let units = self.private_units(r, &ids);
                if units.iter().any(PrivateUnit::is_unknown) {
                    // 読めない単位がある往復は、伏せる値を確かめられないので本文の全体を伏せる。
                    texts.iter().map(|_| self.marker.to_owned()).collect()
                } else {
                    self.masker.mask_with(&texts, self.marker, &units)
                }
            };
            for (j, &i) in idx.iter().enumerate() {
                turns[i].body.text.clone_from(&masked[j]);
            }
        }
    }

    /// 1 つのターンの本文に置き換えを当てたもの。
    pub(crate) fn text(&self, r: &ReadTxn<'_>, turn: &Turn) -> String {
        let mut one = [turn.clone()];
        self.apply(r, &mut one);
        let [t] = one;
        t.body.text
    }
}
