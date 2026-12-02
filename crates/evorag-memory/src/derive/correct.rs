//! 訂正の関門のうち、畳みの前に当てる 1・2・3・5 と `forgotten` (04 §6 の「関門」「判定の入力」、§5.3 の「訂正を
//! 当てる位置」)。関門 4 と単位への効き方は、畳みの中で訂正の位置に来たときに当てる (`fold`)。
//!
//! 新しい値と古い値は、LLM の写しではなく、台帳の `corr` の穴の範囲と、同じ根拠の文の単位の候補 (関門を通った
//! もの) から決定論に決める (04 §6 の「値の決め方」「訂正の型の使い方」)。

use std::fmt;
use std::ops::Range;

use evorag_types::Id;

use super::{Cand, Inputs, Speaker};
use crate::apply::ValueKeys;
use crate::b3::{About, Passed, Recorded, SELF, correction_context, quoted};
use crate::chars::is_separator;
use crate::corrections::fixed_regions;
use crate::ledger::{ByteRange, CorrInput, LedgerVerdict};
use crate::value_key::normalize_v1;

/// 訂正の関門と単位への効き方で数える理由 (04 §6 の括弧の中の名前と、効き方の結果)。並びは当てる順。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CorrectionReason {
    /// 判定の `id` が、台帳の `corr` の候補の番号に無い (04 §5.2 の「`id` が候補の番号の外の判定」)。
    UnknownId,
    /// 関門 1: `verdict` が `accept` でない。
    NotCorrection,
    /// 古い値の穴の無い型 (`I meant {new}` など)。単位を変えない訂正 (学習 (v0.7) にだけ使う)。
    Unanchored,
    /// 関門 2: 新しい値の単位の候補が、`{new}` の穴の固定の部分に接する端に無い。
    NewNotInUtterance,
    /// 関門 3: 新しい値の位置か型の固定の部分が、括弧・引用符の内側にある。
    Quoted,
    /// 訂正の関門 3x: 訂正の文の、新しい値と古い値の穴の外に、利用者以外の人・ものを指す語がある (他人のことを
    /// 言う訂正)。同じ発話のほかの文にその語があり、訂正の文に本人を指す語が無いときも。
    OtherSubject,
    /// 関門 5: 古い値と新しい値の値の鍵が同じか、照合の形で同じ。
    Direction,
    /// 古い値か新しい値が、忘れるの指示の `vks` にある。
    Forgotten,
    /// 関門 4: 古い値が直前の応答・それより前の発話・今の値のどれにも無い、または関門 6 か 200 文字の上限に外れる。
    OldNotFound,
    /// 検証済みの訂正だが、古い値が今の値 (時制 `current` の `Live`) のどれとも一致しないか、新しい値の候補が同じ
    /// (entity, 属性) に無い。単位を変えない。
    NoEffect,
    /// 検証済みの訂正だが、古い値が 2 つ以上の (entity, 属性) の今の値と一致する。単位を変えない。
    Ambiguous,
    /// 検証済みの訂正が、単位の置き換えの条件 (04 §5.3 の「単値の辞書の属性」の 2 つ目) になった。
    Applied,
    /// 関門 4 の材料 (候補の発話の前の、同じセッションのターン) が入力に欠けている。関門 4 を落とす側に倒す。
    ContextMissing,
    /// 版の不一致の段で選んだ台帳の判定 (使わない、04 §5.2.1)。
    StaleLedger,
}

impl CorrectionReason {
    /// 数えるときの名前。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnknownId => "unknown_id",
            Self::NotCorrection => "not_correction",
            Self::Unanchored => "unanchored",
            Self::NewNotInUtterance => "new_not_in_utterance",
            Self::Quoted => "quoted",
            Self::OtherSubject => "other_subject",
            Self::Direction => "direction",
            Self::Forgotten => "forgotten",
            Self::OldNotFound => "old_not_found",
            Self::NoEffect => "no_effect",
            Self::Ambiguous => "ambiguous",
            Self::Applied => "applied",
            Self::ContextMissing => "context_missing",
            Self::StaleLedger => "stale_ledger",
        }
    }
}

impl fmt::Display for CorrectionReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 古い値の上限 (文字数、04 §6 の関門 4)。
pub(super) const OLD_MAX_CHARS: usize = 200;

/// 畳みの前の関門を通った訂正 (畳みの中で関門 4 と効き方を当てる)。
#[derive(Debug, Clone)]
pub(super) struct Prepared {
    /// 候補の発話のターン。
    pub turn: Id,
    /// 候補の発話の改訂の番号。
    pub rev: u32,
    /// 新しい値の範囲 (入力の順の位置。新しい値の候補の値の範囲)。
    pub new_range: ByteRange,
    /// 古い値 (`{old}` の穴の全体の保存した本文の部分文字列)。
    pub old: Recorded,
    /// 穴が主題の語句で始まるときの、その後ろの古い値と主題の語句 (04 §6 の「主題の語句」。畳みは穴の全体を先に
    /// 試す)。
    pub old_topic: Option<Topic>,
    /// 新しい値の単位の候補 (畳みの候補の番号。入力の順)。
    pub cands: Vec<usize>,
    /// 関門 4 で古い値を探す本文のターン (直前の応答と、同じセッションのそれより前の利用者の発話)。
    pub context: Vec<Id>,
}

/// 主題の語句で切った古い値 (04 §6 の「主題の語句」)。
#[derive(Debug, Clone)]
pub(super) struct Topic {
    /// 主題の語句の後ろの古い値。
    pub old: Recorded,
    /// 主題の語句 (正規化 v1。新しい値の候補の主語と比べる)。
    pub name: String,
    /// 主題の語句が許しの一覧にある ([`crate::b3::Rules::topic_allowed`])。無ければ、主語が主題の語句と同じ候補にだけ、切った
    /// 古い値の許しを付ける。
    pub allowed: bool,
}

/// 保存した本文 `text` の範囲 `r` から、前後の区切りの文字 (空白・記号) を除いた範囲。空になれば `None`。
fn trim_separators(text: &str, r: &Range<usize>) -> Option<Range<usize>> {
    let s = text.get(r.clone())?;
    let lead = s.len() - s.trim_start_matches(is_separator).len();
    let trail = s.len() - s.trim_end_matches(is_separator).len();
    (lead + trail < s.len()).then(|| r.start + lead..r.end - trail)
}

/// 古い値の穴の前後の読点・空白を除いた範囲 (04 §6 の「古い値は穴の全体」)。
fn trim_old(text: &str, r: &Range<usize>) -> Option<Range<usize>> {
    let s = text.get(r.clone())?;
    let edge = |c: char| c.is_whitespace() || matches!(c, '、' | '，' | ',');
    let lead = s.len() - s.trim_start_matches(edge).len();
    let trail = s.len() - s.trim_end_matches(edge).len();
    (lead + trail < s.len()).then(|| r.start + lead..r.end - trail)
}

/// 主題の語句の後の助詞 (04 §6 の「主題の語句」)。
const TOPIC_PARTICLES: [&str; 2] = ["は", "って"];

/// 古い値の穴 `whole` (前後の読点・空白を除いたもの) の、主題の語句の後ろと主題の語句 (04 §6 の「主題の語句」)。
/// 穴が、1 文字以上の主題の語句と、その後の最初の「は」か「って」で始まり、その後ろが空でないときだけ。主題の語句が
/// 許しの一覧 ([`crate::b3::Rules::topic_allowed`]) にあるかは、使う側 (畳み) が見る。
fn topic_tail<'t>(text: &'t str, whole: &Range<usize>) -> Option<(Range<usize>, &'t str)> {
    let s = text.get(whole.clone())?;
    let (i, n) = TOPIC_PARTICLES
        .iter()
        .filter_map(|p| s.find(p).map(|i| (i, p.len())))
        .min_by_key(|&(i, _)| i)?;
    let topic = &s[..i];
    if topic.is_empty() {
        return None;
    }
    Some((trim_old(text, &(whole.start + i + n..whole.end))?, topic))
}

/// 手がかりを待つ候補の値と比べるとき、`{new}` の穴の末尾から 1 回だけ除く語 (04 §5.2 の関門 3a の「訂正の新しい
/// 値」)。長いものから試す。
const COPULAS: [&str; 4] = ["でした", "だった", "です", "だ"];

/// `{new}` の穴 `hole` (前後の記号・空白を除いたもの) が、値の範囲 `value` と同じか、末尾の [`COPULAS`] の 1 つを
/// 除くと同じか。
fn hole_is_value(text: &str, hole: &Range<usize>, value: &Range<usize>) -> bool {
    if hole == value {
        return true;
    }
    let Some(h) = text.get(hole.clone()) else {
        return false;
    };
    COPULAS.iter().any(|c| {
        h.ends_with(c)
            && trim_separators(text, &(hole.start..hole.end - c.len())).as_ref() == Some(value)
    })
}

fn to_range(r: ByteRange) -> Range<usize> {
    usize::try_from(r.start).unwrap_or(usize::MAX)..usize::try_from(r.end).unwrap_or(usize::MAX)
}

/// 畳みの前の関門 (1・2・3・3x・5 と `forgotten`) を当てる (04 §6)。`corr` は判定の `id` で引いた候補、`cands` は
/// 同じ台帳の、関門を通った単位の候補 (畳みの候補の番号と組。入力の順)、`dropped` は同じ台帳の、関門 1〜7 を通った
/// (手がかりを待つ候補を含む) が関門 8 で捨てた候補。通れば `Ok(Some)`、古い値の穴の無い型は `Ok(None)` (単位を
/// 変えない訂正)、外れれば最初に外れた理由。新しい値の候補が関門 8 で捨てた候補にしか無ければ `forgotten`。
pub(super) fn prepare(
    inputs: &Inputs<'_>,
    corr: &CorrInput,
    verdict: LedgerVerdict,
    cands: &[(usize, &Cand)],
    dropped: &[&Cand],
) -> Result<Option<Prepared>, CorrectionReason> {
    if verdict != LedgerVerdict::Accept {
        return Err(CorrectionReason::NotCorrection);
    }
    let Some(old_hole) = corr.old else {
        return Ok(None);
    };
    let turn = inputs
        .turns
        .get(&corr.turn)
        .filter(|t| t.speaker == Speaker::User && t.rev == corr.rev)
        .ok_or(CorrectionReason::NewNotInUtterance)?;
    let text = turn.text;
    // 関門 2: 新しい値の候補は、同じターンの、値の位置が `{new}` の穴の固定の部分に接する端にあるもの。後ろに固定の
    // 部分がある穴では値の終わりを穴の終わりに、末尾の穴では値の始まりを穴の始まりに合わせる (間の記号・空白は
    // 飛ばす)。
    let hole =
        trim_separators(text, &to_range(corr.new)).ok_or(CorrectionReason::NewNotInUtterance)?;
    let trailing = corr.pattern.trim_end().ends_with("{new}");
    let at_edge = |p: &Passed| {
        let v = to_range(p.value.range);
        p.turn == corr.turn
            && p.rev == corr.rev
            && hole.start <= v.start
            && v.end <= hole.end
            && if trailing {
                v.start == hole.start
            } else {
                v.end == hole.end
            }
    };
    // 手がかりを待つ候補 (関門 3a だけに外れたもの) は、穴が値の全体のときだけ新しい値の候補にする (04 §5.2 の
    // 関門 3a の「訂正の新しい値」。主題の語句で切った古い値の許しは、畳みで付けない)。
    let fits = |c: &Cand| {
        at_edge(&c.passed)
            && (!c.cueless || hole_is_value(text, &hole, &to_range(c.passed.value.range)))
    };
    let aligned: Vec<(usize, &Cand)> = cands.iter().copied().filter(|(_, c)| fits(c)).collect();
    if aligned.is_empty() {
        // 新しい値の候補が忘れた値だった (関門 8 で捨てた。手がかりを待つ候補を含む) ときは、忘れた値として数える
        // (04 §6)。
        return Err(if dropped.iter().any(|c| fits(c)) {
            CorrectionReason::Forgotten
        } else {
            CorrectionReason::NewNotInUtterance
        });
    }
    // 関門 3: 新しい値の一致と型の固定の部分が、括弧・引用符の内側に無い。
    let old_range = to_range(old_hole);
    let rules = inputs.env.rules;
    if quoted(
        rules,
        text,
        &fixed_regions(text, &corr.pattern, &hole, &old_range),
    ) {
        return Err(CorrectionReason::Quoted);
    }
    let unquoted: Vec<(usize, &Cand)> = aligned
        .into_iter()
        .filter(|(_, c)| !quoted(rules, text, &[to_range(c.passed.value.range)]))
        .collect();
    if unquoted.is_empty() {
        return Err(CorrectionReason::Quoted);
    }
    // 訂正の関門 3x: 訂正の文の、古い値の穴と新しい値の候補の外に、利用者以外の人・ものを指す語があれば、他人の
    // ことを言う訂正とみなして、主語が `self` の新しい値の候補を使わない (B2 が他人の値を self にしても、訂正の許しで
    // 利用者の今の値を置き換えないため)。同じ発話のほかの文に人や動物を指す語があるときは、訂正の文に本人を指す語が
    // あるときだけ、利用者のことを言う訂正とみなす (「妹の話です。住まいは A じゃなくて B です。」)。ほかの文の
    // 日常の主題 (「今日は天気が良かったので…」) は見ない。主語が呼び名の候補
    // (他人の値の訂正) は残す。
    // `{old}` の穴が許しの一覧の主題の語句で始まるときは、主題の語句を文に残す (「私は A じゃなくて B に住んで
    // います」の「私は」は、本人を指す語)。ほかは穴の全体を除く (名前の中の「は」を主題と取り違えないため)。
    let allowed_tail = trim_old(text, &old_range)
        .and_then(|at| topic_tail(text, &at))
        .filter(|(_, topic)| rules.topic_allowed(topic))
        .map(|(tail, _)| tail);
    let mut mask: Vec<Range<usize>> = vec![allowed_tail.unwrap_or_else(|| old_range.clone())];
    mask.extend(unquoted.iter().map(|(_, c)| to_range(c.passed.value.range)));
    let around = hole.start.min(old_range.start)..hole.end.max(old_range.end);
    let (sentence, rest) = correction_context(text, &around, &mask);
    let about_another = match rules.about(&sentence) {
        About::Other => true,
        About::Me => false,
        About::Unmarked => rules.names_another(&rest),
    };
    let unquoted: Vec<(usize, &Cand)> = if about_another {
        let others: Vec<(usize, &Cand)> = unquoted
            .into_iter()
            .filter(|(_, c)| c.passed.entity != SELF)
            .collect();
        if others.is_empty() {
            return Err(CorrectionReason::OtherSubject);
        }
        others
    } else {
        unquoted
    };
    // 古い値: `{old}` の穴の全体 (前後の読点・空白を除く) の保存した本文と、主題の語句の後ろ。
    let recorded = |at: &Range<usize>| -> Result<Recorded, CorrectionReason> {
        let t = text.get(at.clone()).ok_or(CorrectionReason::OldNotFound)?;
        Ok(Recorded {
            text: t.to_owned(),
            range: ByteRange {
                start: u32::try_from(at.start).map_err(|_| CorrectionReason::OldNotFound)?,
                end: u32::try_from(at.end).map_err(|_| CorrectionReason::OldNotFound)?,
            },
            keys: ValueKeys::of(inputs.env.key, t),
        })
    };
    let old_at = trim_old(text, &old_range).ok_or(CorrectionReason::OldNotFound)?;
    let old = recorded(&old_at)?;
    let old_topic = topic_tail(text, &old_at)
        .map(|(r, topic)| {
            Ok::<_, CorrectionReason>(Topic {
                old: recorded(&r)?,
                name: normalize_v1(topic),
                allowed: rules.topic_allowed(topic),
            })
        })
        .transpose()?;
    // 関門 5: 向き。古い値と新しい値が値の鍵か照合の形で同じなら落とす。
    let directed: Vec<(usize, &Cand)> = unquoted
        .into_iter()
        .filter(|(_, c)| {
            let n = c.passed.value.keys;
            n.vk != old.keys.vk && n.loose != old.keys.loose
        })
        .collect();
    // 訂正の位置は、新しい値の候補のうち最も前の値の範囲 (台帳の中の候補の順に依らない)。
    let Some(new_range) = directed
        .iter()
        .map(|(_, c)| c.passed.value.range)
        .min_by_key(|r| (r.start, r.end))
    else {
        return Err(CorrectionReason::Direction);
    };
    // 忘れた値を訂正で戻さない (04 §6 の「判定の入力」。entity と属性を問わない広い側)。
    let mut keys: Vec<ValueKeys> = vec![old.keys];
    keys.extend(old_topic.as_ref().map(|o| o.old.keys));
    keys.extend(directed.iter().map(|(_, c)| c.passed.value.keys));
    if inputs
        .directives
        .forgotten_correction(&keys, corr.turn)
        .is_some()
    {
        return Err(CorrectionReason::Forgotten);
    }
    Ok(Some(Prepared {
        turn: corr.turn,
        rev: corr.rev,
        new_range,
        old,
        old_topic,
        cands: directed.iter().map(|(i, _)| *i).collect(),
        context: Vec::new(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::b3::Rules;

    #[test]
    fn separators_are_trimmed_from_holes() {
        let t = "いや、大阪じゃなくて 東京。";
        let r = 0..t.len();
        let got = trim_separators(t, &r).map(|r| &t[r]);
        assert_eq!(got, Some("いや、大阪じゃなくて 東京"));
        assert_eq!(trim_separators("、。 ", &(0.."、。 ".len())), None);
        let o = " 大阪、";
        assert_eq!(trim_old(o, &(0..o.len())).map(|r| &o[r]), Some("大阪"));
    }

    #[test]
    fn the_old_value_drops_only_an_allowed_topic() {
        let rules = Rules::bundled();
        let tail = |t: &'static str| {
            topic_tail(t, &(0..t.len()))
                .filter(|(_, topic)| rules.topic_allowed(topic))
                .map(|(r, _)| &t[r])
        };
        assert_eq!(tail("誕生日は5月3日"), Some("5月3日"));
        assert_eq!(tail("誕生日って5月3日"), Some("5月3日"));
        assert_eq!(tail("住まいは 大阪"), Some("大阪"));
        assert_eq!(tail("私は大阪"), Some("大阪"));
        assert_eq!(tail("私の誕生日は5月3日"), Some("5月3日"));
        assert_eq!(tail("僕の 住まいは大阪"), Some("大阪"));
        // 許しの一覧に無い主題 (他人・実家・好きな人・名前の中の「は」の前) は切らない。穴の頭の「は」・後ろが空・
        // 「は」の無い穴も切らない。
        // 許しの一覧に無い主題も切った形は作る (主語が主題の語句と同じ候補にだけ使う)。
        assert_eq!(
            topic_tail("妻は11月8日", &(0.."妻は11月8日".len())).map(|(r, t)| (r.start, t)),
            Some(("妻は".len(), "妻"))
        );
        for t in [
            "妻は11月8日",
            "母は霧島台",
            "妻の実家は大阪",
            "実家は大阪",
            "私の妻は5月3日",
            "好きな人は大阪",
            "好きな色って青",
            "ちはる",
            "はるか",
            "誕生日は",
            "Denver",
            "東大阪",
        ] {
            assert_eq!(tail(t), None, "{t:?}");
        }
    }

    #[test]
    fn another_person_in_the_correction_is_found() {
        let rules = Rules::bundled();
        for t in [
            "妻の誕生日は、 じゃなくて です。",
            "母は じゃなくて に住んでいます。",
            "田中さんは じゃなくて です。",
            "長男は、 じゃなくて が誕生日です。",
            "うちの犬は、 じゃなくて が誕生日です。",
            "妻とは じゃなくて で出会いました。",
            "My wife's birthday is  , not  .",
            "Mom's not in  , she lives in  .",
            "Ken's birthday is  , not  .",
            "my brother lives in  , not  .",
            "My sis lives in  , not  .",
            "My bestie lives in  , not  .",
            "my old landlord lives in  , not  .",
            "I think my wife's birthday is  , not  .",
        ] {
            assert_eq!(rules.about(t), About::Other, "{t:?}");
        }
        for t in [
            "私は じゃなくて に住んでいます。",
            "私の誕生日は、 じゃなくて です。",
            "私は じゃなくて に妻と住んでいます。",
            "I live in  , not  .",
            "Sorry, my place's in  , not  , I live there.",
            "My name's  , not  .",
            "My favorite food is  , not  .",
            "I live with my wife in  , not  .",
        ] {
            assert_eq!(rules.about(t), About::Me, "{t:?}");
        }
        // 同じ発話のほかの文は、人や動物を指す語だけを見る (日常の主題と "my" + 名詞は見ない)。
        for t in [
            "妹の話です。",
            "うちの犬の話です。",
            "長男のことなんですが。",
            "About my sister.",
            "And my sister?",
            "My dog is cute.",
            "Ken's birthday party was fun.",
        ] {
            assert!(rules.names_another(t), "{t:?}");
        }
        for t in [
            "今日は天気が良かったので、近所の公園まで散歩に出かけて、帰りにパン屋に寄りました。",
            "夕方からは少し雨が降りそうなので、洗濯物は早めに取り込んでおこうと思います。",
            "週末は映画を見ました。",
            "今日は暑いですね。",
            "仕事は忙しいです。",
            "お疲れ様です。皆さんお元気ですか。",
            "妻と映画を見ました。",
            "It rained in Tokyo, so my plans changed.",
            "Today was busy.",
            "My bad.",
            "It's been a long week.",
            "I went out with my wife.",
        ] {
            assert!(!rules.names_another(t), "{t:?}");
        }
        for t in [
            "誕生日は じゃなくて でした。",
            "好きな麺は、 じゃなくて です。",
            "母国語は じゃなくて です。",
            "大丈夫、 じゃなくて です。",
            "たくさん じゃなくて です。",
            "じゃなくて に妻と住んでいます。",
            "実は、 じゃなくて です。",
            "今日は、 じゃなくて に泊まります。",
            "いや、 じゃなくて に住んでいます。",
            "ではなく です。",
            "Sorry, it's  , not  .",
            "That's  , not  .",
            "The birthday is  , not  .",
        ] {
            assert_eq!(rules.about(t), About::Unmarked, "{t:?}");
        }
    }

    #[test]
    fn a_cueless_value_must_fill_the_new_hole() {
        let at = |t: &str, v: &str| {
            let i = t.find(v).expect("present");
            hole_is_value(t, &(0..t.len()), &(i..i + v.len()))
        };
        assert!(at("東京", "東京"));
        assert!(at("奈良でした", "奈良"));
        assert!(at("東京 です", "東京"));
        assert!(at("Boulder", "Boulder"));
        assert!(!at("東京に出張です", "東京"));
        assert!(!at("We moved to Kyoto", "Kyoto"));
        assert!(!at("東京ですね", "東京"));
    }

    #[test]
    fn fixed_regions_cover_the_gap_and_the_tail() {
        let t = "東京、大阪ではなく";
        let new = 0.."東京".len();
        let old = "東京、".len().."東京、大阪".len();
        let got: Vec<&str> = fixed_regions(t, "{new}、{old}ではなく", &new, &old)
            .into_iter()
            .map(|r| &t[r])
            .collect();
        assert_eq!(got, vec!["、", "ではなく"]);
        let t = "I meant Kyoto";
        let new = "I meant ".len()..t.len();
        let got: Vec<&str> = fixed_regions(t, "I meant {new}", &new, &new)
            .into_iter()
            .map(|r| &t[r])
            .collect();
        assert_eq!(got, vec!["meant "]);
    }
}
