//! 退避の写しの中の台帳の掃除 (03 §7.3、04 §7.2 の「退避」の行、v0.5 の根)。
//!
//! 忘れるの退避の写し直し (`forgets.rs` の `recopy_backups`) で、写しの台帳の記録を、生きている DB のすべての
//! 忘れるの指示で掃除する (台帳を書く前の掃除と同じ `scrub_ledger`。何度当てても同じ)。掃除に渡す本文は、生きている
//! DB の今の本文 (伏せ字の後。掃除は今の本文と伏せ字の前の本文のどちらがあっても同じ結果になる)。生きている DB に
//! 無いターン (消したセッション) は「本文が無い」として渡す (掃除は当たったとみなす側に倒す)。

use std::collections::{BTreeSet, HashMap};

use evorag_memory::{
    DirectiveSet, ForgetKey, KIND_PROPOSAL, KIND_TURN, LedgerBody, ScrubContext, TurnTexts,
    scrub_ledger, turn_rev_checked,
};
use evorag_store::{Envelope, Read, ReadTxn};
use evorag_types::{Id, PromptLanguage};

/// 写しの台帳を掃除する材料 (生きている DB から読んだもの)。
pub(crate) struct BackupScrub {
    key: ForgetKey,
    directives: DirectiveSet,
    /// 生きている DB のターンの今の本文 (改訂の番号と本文)。
    turns: HashMap<Id, (u32, String)>,
}

impl BackupScrub {
    /// 生きている DB から読む。指示を読めなければ `None` (写しの台帳を掃除できないので、呼び手は job を残す)。
    pub(crate) fn load(r: &ReadTxn<'_>, lang: PromptLanguage, key: ForgetKey) -> Option<Self> {
        let directives = super::snapshot::load_directives(r, lang)?;
        let mut turns = HashMap::new();
        r.for_each(KIND_TURN, |x| {
            if let Read::Ok(e) = x
                && let Some(rev) = turn_rev_checked(&e)
                && let Ok(b) = e.body_as::<evorag_memory::TurnBody>()
            {
                turns.insert(e.id, (rev, b.text));
            }
            true
        })
        .ok()?;
        Some(Self {
            key,
            directives,
            turns,
        })
    }

    /// 写しの記録 `e` が台帳なら掃除し、変わったときだけ書き換えた封筒を返す。読めない台帳は書き換えない (呼び手の
    /// 判定で除く)。
    pub(crate) fn rewrite(&self, e: &Envelope) -> Option<Envelope> {
        if e.kind != KIND_PROPOSAL {
            return None;
        }
        let mut body = e.body_as::<LedgerBody>().ok()?;
        let mut turns: BTreeSet<Id> = body.sources().into_iter().map(|s| s.turn).collect();
        turns.extend(body.inputs.corr.iter().map(|c| c.turn));
        let mut texts = TurnTexts::new();
        for t in turns {
            match self.turns.get(&t) {
                Some((rev, text)) => {
                    texts.insert(t, *rev, text);
                }
                None => {
                    texts.unreadable(t);
                }
            }
        }
        let first = body.segment;
        let scrubbed = scrub_ledger(
            &mut body,
            &ScrubContext {
                key: &self.key,
                directives: &self.directives,
                first_turn: first,
                texts: &texts,
            },
        )
        .ok()?;
        if !scrubbed.changed() {
            return None;
        }
        let mut out = e.clone();
        out.set_body(&body).ok()?;
        Some(out)
    }
}
