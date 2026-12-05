//! 退避の写しの中の台帳の掃除 (03 §7.3、04 §7.2 の「退避」の行、v0.5 の根)。
//!
//! 忘れるの退避の写し直し (`forgets.rs` の `recopy_backups`) で、写しの台帳の記録を、生きている DB のすべての
//! 忘れるの指示で掃除する (台帳を書く前の掃除と同じ `scrub_ledger`。何度当てても同じ)。掃除に渡す本文は、生きている
//! DB の今の本文 (伏せ字の後。掃除は今の本文と伏せ字の前の本文のどちらがあっても同じ結果になる)。生きている DB に
//! 無いターン (消したセッション) は「本文が無い」として渡す (掃除は当たったとみなす側に倒す)。掃除できない台帳
//! (`v` がこの版より新しい台帳・`call` が `segment` 以外の台帳・型として読めない台帳) は書き換えず、生きている DB の
//! 当て直しと同じ判定で、当たれば写しから除く (04 §7.2 の「掃除できない台帳」)。

use std::collections::{BTreeSet, HashMap};

use evorag_memory::apply::{RawLedger, deletes_unscrubbable, judge_newer_ledger};
use evorag_memory::{
    DirectiveSet, ForgetKey, KIND_PROPOSAL, KIND_TURN, LedgerBody, LedgerShape, ScrubContext,
    TurnTexts, ledger_shape, scan_raw_ledger, scrub_ledger, turn_rev_checked,
};
use evorag_store::{Envelope, Read, ReadTxn};
use evorag_types::{Id, PromptLanguage};

/// 写しの台帳を掃除する材料 (生きている DB から読んだもの)。
pub(crate) struct BackupScrub {
    key: ForgetKey,
    directives: DirectiveSet,
    /// 生きている DB のターンの今の本文 (改訂の番号と本文)。
    turns: HashMap<Id, (u32, String)>,
    /// 区切りの鍵の検査の規則 (掃除で除いた鍵の埋め込みを求める、v0.6)。
    rules: evorag_memory::b3::Rules<'static>,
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
            rules: evorag_memory::b3::Rules::bundled(),
        })
    }

    /// 台帳の記録 `e` (生きている DB の写しか退避のもの) に、忘れた値の残りがあるか (`doctor --deep`、03 §10.1 の
    /// (3)・(7))。掃除できる台帳は、写し直しと同じ掃除の関数に通して、除く要素 (`output` の要素・`corr` の要素・
    /// 知らない項目の当たり) があるか、`input_hash` を消すか (送ったメッセージに忘れた値が入っていた) で判定する
    /// (位置の写し直しだけの変わりは残りに数えない)。掃除できない台帳は、消す判定 ([`Self::unscrubbable_hit`]) と
    /// 同じ判定にする (検出と削除を食い違わせない)。掃除の関数が誤りを返したとき (本文を渡せない) は `None`。
    pub(crate) fn leftover(&self, e: &Envelope) -> Option<bool> {
        let LedgerShape::Scrubbable(body) = ledger_shape(e) else {
            return self.unscrubbable(e);
        };
        let mut body = *body;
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

    /// 封筒を読めない台帳 (新しい形・壊れた記録) と隔離した台帳を消すか (消す判定に使う忘れるの指示があるか、
    /// 04 §7.2 の「掃除できない台帳」の細目)。`doctor --deep` は、これが真なら残りに数える。
    pub(crate) fn deletes_unreadable(&self) -> bool {
        deletes_unscrubbable(&self.directives)
    }

    /// 掃除できない台帳 `e` を消すか (04 §7.2 の「掃除できない台帳」)。`v` がこの版より新しいが型として読める台帳は
    /// 試しに掃除し ([`judge_newer_ledger`])、ほかは本体を生のまま走査する ([`scan_raw_ledger`])。掃除できる台帳と、
    /// 台帳でない記録は `false`。
    pub(crate) fn unscrubbable_hit(&self, e: &Envelope) -> bool {
        e.kind == KIND_PROPOSAL && self.unscrubbable(e).unwrap_or(true)
    }

    /// [`Self::unscrubbable_hit`] の本体。掃除できる台帳は `Some(false)`。試しの掃除が誤りを返したら `None`。
    fn unscrubbable(&self, e: &Envelope) -> Option<bool> {
        match ledger_shape(e) {
            LedgerShape::Scrubbable(_) => Some(false),
            LedgerShape::Newer(body) => {
                let texts = self.texts_of(&body);
                judge_newer_ledger(
                    e,
                    &body,
                    &ScrubContext {
                        key: &self.key,
                        directives: &self.directives,
                        first_turn: body.segment,
                        texts: &texts,
                    },
                )
                .ok()
                .map(|v| v == RawLedger::Delete)
            }
            LedgerShape::Raw => {
                Some(scan_raw_ledger(&self.key, &self.directives, e) == RawLedger::Delete)
            }
        }
    }

    /// 写しの台帳を `old` から `new` に掃除したとき、その台帳を指す区切りの鍵の埋め込み (値の鍵 `vk`) を写しから除くか
    /// (v0.6、03 §7.3 の「v0.6 の掃除の結果の渡し方」)。掃除の前と後に区切りの鍵の検査を当てた結果の差 (前にあって
    /// 後に無い鍵の値の鍵) に `vk` があれば除く。どの鍵のものか分からない埋め込み (`vk` が無い・読めない) も除く
    /// (生きている DB の当て直しと同じ、04 §7.2 の「当て直しの一覧」の 4)。台帳として読めなければ除かない。
    pub(crate) fn stale_key_embedding(
        &self,
        old: &Envelope,
        new: &Envelope,
        vk: Option<&str>,
    ) -> bool {
        let (LedgerShape::Scrubbable(old), LedgerShape::Scrubbable(new)) =
            (ledger_shape(old), ledger_shape(new))
        else {
            return false;
        };
        let Some(vk) = vk.and_then(evorag_memory::ValueKey::from_hex) else {
            return true;
        };
        let check = |b: &LedgerBody| {
            evorag_memory::segment_keys::check_keys(&self.rules, &self.key, &b.output)
        };
        evorag_memory::segment_keys::stale_embeddings(&check(&old), &check(&new)).contains(&vk)
    }

    /// 写しの今の台帳 `current` (書き換えの後) を指す区切りの鍵の埋め込みが、今の台帳の鍵に無いか (v0.6、03 §7.3 の
    /// 作りの細目 (M6.7))。今の台帳に区切りの鍵の検査を当てた鍵の値の鍵に `vk` が無ければ真 (前の写し直しが除かずに
    /// 残した、掃除で除いた鍵の埋め込みを含む)。どの鍵のものか分からない埋め込み (`vk` が無い・読めない) も真。
    /// 台帳として掃除できなければ偽 (除かない)。埋め込みは派生なので、除いても restore の後に作り直す。
    pub(crate) fn absent_key_embedding(&self, current: &Envelope, vk: Option<&str>) -> bool {
        let LedgerShape::Scrubbable(cur) = ledger_shape(current) else {
            return false;
        };
        let Some(vk) = vk.and_then(evorag_memory::ValueKey::from_hex) else {
            return true;
        };
        !evorag_memory::segment_keys::check_keys(&self.rules, &self.key, &cur.output)
            .vks()
            .contains(&vk)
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

    /// 写しの記録 `e` が掃除できる台帳なら掃除し、変わったときだけ書き換えた封筒を返す。掃除できない台帳は書き換え
    /// ない (忘れた値に当たるものは、呼び手の判定 ([`Self::unscrubbable_hit`]) で除く)。
    pub(crate) fn rewrite(&self, e: &Envelope) -> Option<Envelope> {
        if e.kind != KIND_PROPOSAL {
            return None;
        }
        let LedgerShape::Scrubbable(body) = ledger_shape(e) else {
            return None;
        };
        let mut body = *body;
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
