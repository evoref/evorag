//! 退避の写しの中の台帳の掃除 (03 §7.3、04 §7.2 の「退避」の行、v0.5 の根)。
//!
//! 忘れるの退避の写し直し (`forgets.rs` の `recopy_backups`) で、写しの台帳の記録を、生きている DB のすべての
//! 忘れるの指示で掃除する (台帳を書く前の掃除と同じ `scrub_ledger`。何度当てても同じ)。掃除に渡す本文は、生きている
//! DB の今の本文 (伏せ字の後。掃除は今の本文と伏せ字の前の本文のどちらがあっても同じ結果になる)。生きている DB に
//! 無いターン (消したセッション) は「本文が無い」として渡す (掃除は当たったとみなす側に倒す)。

use std::collections::{BTreeSet, HashMap};

use evorag_memory::apply::RawLedger;
use evorag_memory::{
    DirectiveSet, ForgetKey, KIND_PROPOSAL, KIND_TURN, LedgerBody, LedgerRead, ScrubContext,
    TurnTexts, read_ledger, scan_raw_ledger, scrub_ledger, turn_rev_checked,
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

    /// 台帳の記録 `e` (生きている DB の写しか退避のもの) に、忘れた値の残りがあるか (`doctor --deep`、03 §10.1 の
    /// (3)・(7))。区切りの呼び出しの台帳は、写し直しと同じ掃除の関数に通して、除く要素 (`output` の要素・`corr` の
    /// 要素・知らない項目の当たり) があるか、`input_hash` を消すか (送ったメッセージに忘れた値が入っていた) で判定する
    /// (位置の写し直しだけの変わりは残りに数えない)。区切りの呼び出しでない台帳と型として読めない台帳は、本体を生の
    /// まま走査する ([`scan_raw_ledger`])。掃除の関数が誤りを返したとき (本文を渡せない) は `None`。
    pub(crate) fn leftover(&self, e: &Envelope) -> Option<bool> {
        match read_ledger(e) {
            Some(LedgerRead::Segment(_)) => {}
            _ => {
                return Some(scan_raw_ledger(&self.key, &self.directives, e) == RawLedger::Delete);
            }
        }
        let mut body = e.body_as::<LedgerBody>().ok()?;
        let texts = self.texts_of(&body);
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
        Some(
            scrubbed.removed() > 0
                || scrubbed.corr > 0
                || scrubbed.unknown_fields > 0
                || scrubbed.hash_cleared,
        )
    }

    /// 台帳の出典のターン (`sentences`・`refs`・`corr` のターン) の今の本文。無いターンは「本文が無い」として渡す。
    fn texts_of(&self, body: &LedgerBody) -> TurnTexts<'_> {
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
        texts
    }

    /// 写しの記録 `e` が台帳なら掃除し、変わったときだけ書き換えた封筒を返す。読めない台帳は書き換えない (呼び手の
    /// 判定で除く)。
    pub(crate) fn rewrite(&self, e: &Envelope) -> Option<Envelope> {
        if e.kind != KIND_PROPOSAL {
            return None;
        }
        let mut body = e.body_as::<LedgerBody>().ok()?;
        let texts = self.texts_of(&body);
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
