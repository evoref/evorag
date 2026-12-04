//! v0.4 の `note`・`correction` の本体の型と、ノートの出典の判定 (03 §8 の「コマンドごとの扱い」、OQ-57 の 4)。
//!
//! 旧エンジン (ノートの作り・訂正の検証) は外した (08 §2.6 の M5.5)。v0.4 の根を読むだけで書き出し・`doctor` を
//! するとき (03 §11 の「派生の記録の確かめ」) に要る型と判定だけを、ここに残す。保存の形なので、v0.3〜v0.4 の形の
//! まま変えない。

use evorag_types::Id;
use serde::{Deserialize, Serialize};

use crate::SrcRev;
use crate::value_key::{ForgetKey, ValueKey, loose_key};

/// `note` の本体 (v1、種類 [`KIND_NOTE`](crate::import_v04::KIND_NOTE))。出典の往復の発話のターンの ID を
/// 本体にも持つ (03 §4.2 の規則 12)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteBody {
    pub session: Id,
    /// 区切りの往復 (各往復の利用者の発話のターンの ID、古い順)。
    pub exchanges: Vec<Id>,
    /// 検索の鍵 (検査を通ったもの、8 個まで)。空なら索引の項目を作らない。
    pub keys: Vec<String>,
    /// 鍵を作った応答のモデルの model_key。
    pub model_key: String,
    /// 区切りと鍵の作り方の版 (04 §2)。変われば作り直す。
    pub rules: u32,
    /// 鍵を作ったときに読んだ出典のターン (往復の発話と応答) ごとの改訂の番号 (v0.3 の任意の項目、03 §3.3、
    /// 04 §7.7 の 4)。項目の無い (古い) ノートは空で読み、出典の番号を 0 とみなす。合わなければノートを
    /// 作り直す。
    #[serde(default)]
    pub src_revs: Vec<SrcRev>,
    /// 鍵を作る入力を読んだときに見えていた、最も新しい忘れるの指示の ID (v0.3 の任意の項目、04 §7.2 の当て直し
    /// の一覧の 4)。指示が無ければ null。忘れるの当て直しは、伏せ字にしないときの `[非表示]` の範囲を持つ往復の
    /// ノートのうち、これが無いか指示より前のもの (その範囲を伏せずに作ったもの) を消す。
    #[serde(default)]
    pub forgets_seen: Option<Id>,
}

/// ノートが今の出典と合うか (04 §7.7 の 4)。`rev_of` はターンの今の改訂の番号 (無い・読めないターンは
/// `None`)、`answers_of` は発話への応答のターン。合わないノートは、伏せ字・削除の前の本文から作ったものとして、
/// 書き出しから除く (03 §11 の「派生の記録の確かめ」)。
///
/// - 記録した出典 (`src_revs`) のターンがすべてあり、番号が今と同じ。
/// - 往復の発話のターンがすべてあり、`src_revs` に無ければ番号が 0。
/// - `src_revs` の無い古いノート (03 §3.3) は、往復の応答のターンも、すべて番号が 0 (どの応答から作ったかを
///   持たないため)。
pub fn note_matches(
    body: &NoteBody,
    rev_of: impl Fn(Id) -> Option<u32>,
    answers_of: impl Fn(Id) -> Vec<Id>,
) -> bool {
    let revs = &body.src_revs;
    revs.iter().all(|s| rev_of(s.turn) == Some(s.rev))
        && body.exchanges.iter().all(|t| {
            let recorded = revs.iter().find(|s| s.turn == *t).map_or(0, |s| s.rev);
            rev_of(*t) == Some(recorded)
                && (!revs.is_empty() || answers_of(*t).into_iter().all(|a| rev_of(a) == Some(0)))
        })
}

/// `correction` の本体 (v1、04 §6 の「記録の形」)。最上位を平らにし、検証済みでない項目は null にする。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorrectionBody {
    /// `candidate`・`verified`。知らない値の記録は読むだけにする。
    pub stage: String,
    /// 候補の発話のターン。
    pub turn: Id,
    /// 候補を見つけたときの、そのターンの改訂の番号 (03 §3.3 の `src_rev` の代わり)。
    pub rev: u32,
    /// 直前の応答のターン。
    pub previous: Option<Id>,
    pub pattern: String,
    /// `{old}` の穴の本文 (200 文字まで)。古い値の無い型では null。
    pub dir_old: Option<String>,
    /// `{new}` の穴の本文 (200 文字まで)。検証の結果が忘れた値だったときは null (04 §6)。
    #[serde(default)]
    pub dir_new: Option<String>,
    /// 検証を済ませたか。
    pub checked: bool,
    /// 検証を済ませたが検証済みにならなかった理由。落ちた候補は `candidate` のまま残す。
    #[serde(default)]
    pub rejected: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub old: Option<String>,
    #[serde(default)]
    pub new: Option<String>,
    #[serde(default)]
    pub old_vk: Option<String>,
    #[serde(default)]
    pub new_vk: Option<String>,
    #[serde(default)]
    pub norm: Option<u32>,
    /// 新しい値の、候補の発話の保存した本文の中のバイト位置。
    #[serde(default)]
    pub start: Option<u32>,
    #[serde(default)]
    pub end: Option<u32>,
    /// 古い値の、候補の発話の保存した本文の中のバイト位置 (`{old}` の穴の中。古い値の穴の無い型では null)。
    #[serde(default)]
    pub old_start: Option<u32>,
    #[serde(default)]
    pub old_end: Option<u32>,
}

impl CorrectionBody {
    /// 検証済みの記録の、古い値と新しい値の値の鍵と照合の鍵 (04 §5.6)。値の無い記録は空。忘れた値の訂正を退避の
    /// 写しから除くときに、忘れるの指示の `vks` と比べる (03 §7.3、04 §7.5 の「忘れると訂正」)。
    #[must_use]
    pub fn value_keys(&self, key: &ForgetKey) -> Vec<ValueKey> {
        [self.old_vk.as_deref(), self.new_vk.as_deref()]
            .into_iter()
            .flatten()
            .filter_map(ValueKey::from_hex)
            .chain(
                [self.old.as_deref(), self.new.as_deref()]
                    .into_iter()
                    .flatten()
                    .map(|v| loose_key(key, v)),
            )
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use evorag_store::Envelope;
    use evorag_types::Timestamp;

    use super::*;

    fn id(n: u8) -> Id {
        Id::from_bytes([n; 16])
    }

    /// ノートは、出典の往復の発話と応答の改訂の番号を持ち、番号が今と合わない・出典が無いノートは今の出典と
    /// 合わないとみなす。`src_revs` の無い古いノートは、発話の番号を 0 として比べる。
    /// verifies: 03 §3.3 (`src_revs`)、04 §7.7 の 1・4
    #[test]
    fn a_note_matches_only_the_revisions_it_was_made_from() {
        // 往復 1 (発話 1・応答 2) と往復 2 (発話 3・応答 4)。応答 2 は伏せ字の後 (改訂の番号 1)。
        let src_revs = vec![
            SrcRev {
                turn: id(1),
                rev: 0,
            },
            SrcRev {
                turn: id(2),
                rev: 1,
            },
            SrcRev {
                turn: id(3),
                rev: 0,
            },
            SrcRev {
                turn: id(4),
                rev: 0,
            },
        ];
        let old = NoteBody {
            session: id(0),
            exchanges: vec![id(1), id(3)],
            keys: vec!["架空の鍵".into()],
            model_key: "k".into(),
            rules: 1,
            src_revs: Vec::new(),
            forgets_seen: None,
        };
        let body = NoteBody {
            src_revs,
            ..old.clone()
        };
        let now = |changed: Option<(u8, u32)>, gone: Option<u8>| {
            move |t: Id| {
                if gone.is_some_and(|g| id(g) == t) {
                    return None;
                }
                Some(match changed {
                    Some((c, rev)) if id(c) == t => rev,
                    _ if t == id(2) => 1,
                    _ => 0,
                })
            }
        };
        let answers = |t: Id| match t {
            t if t == id(1) => vec![id(2)],
            t if t == id(3) => vec![id(4)],
            _ => Vec::new(),
        };
        assert!(note_matches(&body, now(None, None), answers));
        assert!(
            !note_matches(&body, now(Some((3, 1)), None), answers),
            "redacted later"
        );
        assert!(
            !note_matches(&body, now(None, Some(4)), answers),
            "a source is gone"
        );
        // `src_revs` の無い古いノート: 項目が無くても読め、発話と応答の番号がすべて 0 のままなら合う。
        let mut e = Envelope::new(id(9), "note", 1, Timestamp::from_millis(0), "test");
        e.set_body(&serde_json::json!({
            "session": id(0),
            "exchanges": [id(1), id(3)],
            "keys": ["架空の鍵"],
            "model_key": "k",
            "rules": 1,
        }))
        .unwrap();
        assert_eq!(e.body_as::<NoteBody>().unwrap(), old);
        let all_zero = |_: Id| Some(0);
        assert!(note_matches(&old, all_zero, answers));
        assert!(
            !note_matches(&old, now(None, None), answers),
            "the answer was redacted"
        );
        assert!(!note_matches(&old, now(Some((1, 1)), None), answers));
    }

    /// 訂正の値の鍵は、記録した値の鍵と、値の照合の鍵の両方 (04 §5.6)。値の無い記録は空。
    #[test]
    fn correction_value_keys_cover_both_keys() {
        let key = ForgetKey::from_bytes([3; 32]);
        let vk = crate::value_key::value_key(&key, "7月22日");
        let mut b: CorrectionBody = serde_json::from_value(serde_json::json!({
            "stage": "candidate", "turn": id(1), "rev": 0, "previous": null, "pattern": "p",
            "dir_old": null, "checked": false,
        }))
        .unwrap();
        assert!(b.value_keys(&key).is_empty());
        b.old_vk = Some(vk.to_hex());
        b.old = Some("7月22日".into());
        b.new = Some("8月1日".into());
        let keys = b.value_keys(&key);
        assert_eq!(keys.len(), 3);
        assert_eq!(keys[0], vk);
        assert!(keys.contains(&loose_key(&key, "7 月 22 日")));
        assert!(keys.contains(&loose_key(&key, "8月1日")));
    }
}
