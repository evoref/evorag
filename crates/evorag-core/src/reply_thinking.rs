//! 応答の経路の思考の扱い (06 §6.1 の「応答の経路」、FR-517、v0.6)。
//!
//! - 思考の断片 (`reasoning_content`) は、数えて捨てる (表示・保存・ログ・文脈に入れない。主記憶にためない)。
//! - 本文が (先頭の空白を除いて) `<think>` で始まる (サーバが思考を本文に混ぜて返した) ときは、`</think>` までを
//!   思考として同じく数えて捨て、残りを本文にする。本文の途中の `<think>` は除かない。
//! - TTFT は、最初の **本文** の断片まで。最初の思考の断片までの時間と、思考の時間 (最初の思考の断片から最初の
//!   本文の断片まで。本文が無ければ終わりまで) を別に数える (05 §3.6 の `reasoning_first_ms`・`thinking_ms`)。

use std::time::Duration;

/// 本文に混ざった思考の始まり。
const OPEN: &str = "<think>";
/// 本文に混ざった思考の終わり。
const CLOSE: &str = "</think>";

/// 本文の頭の読み方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// 本文の頭がまだ決まらない (空白か、`<think>` の頭だけが届いた)。
    Undecided,
    /// 本文に混ざった思考の中 (`</think>` を待つ)。
    Inline,
    /// 本文。
    Body,
}

/// 断片 1 つを受けた結果。
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Fed {
    /// 思考が始まった (「考えています」を知らせる。1 回の応答で 1 回だけ真になる)。
    pub thinking: bool,
    /// 画面に出して本文に足す分 (無ければ `None`)。
    pub body: Option<String>,
}

/// 応答の終わりの扱い。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// 本文がある (思考しないモデルを含む)。`rest` は、まだ出していない本文の残り (無ければ空)。
    Text { rest: String },
    /// 本文が空のまま生成の上限で終わり、思考の断片が届いた (思考で使い切った。失敗のターン)。
    Exhausted,
    /// 本文の頭の `<think>` が、`</think>` の無いまま終わった (失敗のターン)。
    Unclosed,
}

/// 応答 1 つの思考の数えと、本文の頭の思考の除き方。思考の本文は持たない (`</think>` の頭になりうる末尾の
/// 7 バイトまでだけを、次の断片とつなぐために持つ)。
#[derive(Debug)]
pub(crate) struct ReplyThinking {
    mode: Mode,
    /// 決まるまでの本文の頭、または思考の中で `</think>` の頭になりうる末尾。
    pending: String,
    /// `</think>` の直後の空白を除く (本文の最初の断片が来るまで)。
    strip_lead: bool,
    announced: bool,
    /// 思考の断片の数 (本文に混ざった思考は、その断片の数)。
    deltas: u32,
    first_reasoning: Option<Duration>,
    first_body: Option<Duration>,
}

impl Default for ReplyThinking {
    fn default() -> Self {
        Self {
            mode: Mode::Undecided,
            pending: String::new(),
            strip_lead: false,
            announced: false,
            deltas: 0,
            first_reasoning: None,
            first_body: None,
        }
    }
}

impl ReplyThinking {
    /// 思考の断片 (`reasoning_content`) を 1 つ受けた。中身は受け取らない (数えるだけ)。`at` は送ってからの時間。
    pub(crate) fn reasoning(&mut self, at: Duration) -> Fed {
        Fed {
            thinking: self.thought(at),
            body: None,
        }
    }

    /// 本文の断片 `d` を 1 つ受けた。`at` は送ってからの時間。
    pub(crate) fn delta(&mut self, d: &str, at: Duration) -> Fed {
        let mut fed = Fed::default();
        match self.mode {
            Mode::Body => self.body(d, at, &mut fed),
            Mode::Inline => {
                fed.thinking = self.thought(at);
                self.inline(d, at, &mut fed);
            }
            Mode::Undecided => {
                self.pending.push_str(d);
                let head = self.pending.trim_start();
                if let Some(rest) = head.strip_prefix(OPEN) {
                    // 本文に混ざった思考 (06 §6.1)。`<think>` の手前の空白も本文に入れない。
                    let rest = rest.to_owned();
                    self.pending.clear();
                    self.mode = Mode::Inline;
                    fed.thinking = self.thought(at);
                    self.inline(&rest, at, &mut fed);
                } else if !OPEN.starts_with(head) {
                    self.mode = Mode::Body;
                    let all = std::mem::take(&mut self.pending);
                    self.body(&all, at, &mut fed);
                }
            }
        }
        fed
    }

    /// 応答が終わった (`length` は `finish_reason` が `length`)。`text` はそれまでに出した本文。
    pub(crate) fn finish(&mut self, text: &str, length: bool) -> End {
        match self.mode {
            Mode::Inline => End::Unclosed,
            mode => {
                // 決まらないまま終わった頭 (空白か `<think>` の頭だけ) は、本文として出す。
                let rest = if mode == Mode::Undecided {
                    std::mem::take(&mut self.pending)
                } else {
                    String::new()
                };
                if length && self.deltas > 0 && text.trim().is_empty() && rest.trim().is_empty() {
                    End::Exhausted
                } else {
                    End::Text { rest }
                }
            }
        }
    }

    /// 最初の本文の断片までの時間 (TTFT)。本文が無ければ `None`。
    pub(crate) fn ttft(&self) -> Option<Duration> {
        self.first_body
    }

    /// 最初の思考の断片までの時間 (05 §3.6 の `reasoning_first_ms`)。思考が無ければ `None`。
    pub(crate) fn reasoning_first(&self) -> Option<Duration> {
        self.first_reasoning
    }

    /// 思考の時間 (05 §3.6 の `thinking_ms`): 最初の思考の断片から、最初の本文の断片 (無ければ `end`) まで。
    /// 思考が無ければ `None`。
    pub(crate) fn thinking(&self, end: Duration) -> Option<Duration> {
        self.first_reasoning
            .map(|r| self.first_body.unwrap_or(end).saturating_sub(r))
    }

    /// 思考の断片の数 (長さの目安。ログに出すのは数だけ)。
    pub(crate) fn deltas(&self) -> u32 {
        self.deltas
    }

    /// 思考の断片を数える。思考が始まったと知らせるなら真 (本文がまだ無く、まだ知らせていない)。
    fn thought(&mut self, at: Duration) -> bool {
        self.deltas = self.deltas.saturating_add(1);
        if self.first_reasoning.is_none() {
            self.first_reasoning = Some(at);
        }
        if self.announced || self.first_body.is_some() {
            return false;
        }
        self.announced = true;
        true
    }

    /// 本文に混ざった思考の中の断片。`</think>` が来たら、その後を本文にする。
    fn inline(&mut self, d: &str, at: Duration, fed: &mut Fed) {
        self.pending.push_str(d);
        if let Some(i) = self.pending.find(CLOSE) {
            let rest = self.pending[i + CLOSE.len()..].to_owned();
            self.pending.clear();
            self.mode = Mode::Body;
            self.strip_lead = true;
            self.body(&rest, at, fed);
        } else {
            // 思考の本文はためない。`</think>` の頭になりうる末尾 (ASCII なので文字の境界) だけを残す。
            let keep = tail_prefix_len(&self.pending, CLOSE);
            let cut = self.pending.len() - keep;
            self.pending.drain(..cut);
        }
    }

    fn body(&mut self, d: &str, at: Duration, fed: &mut Fed) {
        let d = if self.strip_lead { d.trim_start() } else { d };
        if d.is_empty() {
            return;
        }
        self.strip_lead = false;
        if self.first_body.is_none() {
            self.first_body = Some(at);
        }
        fed.body.get_or_insert_with(String::new).push_str(d);
    }
}

/// `s` の末尾のうち、`pat` の頭 (`pat` より短い) と一致する最も長い長さ (バイト)。
fn tail_prefix_len(s: &str, pat: &str) -> usize {
    let (s, pat) = (s.as_bytes(), pat.as_bytes());
    (1..pat.len().min(s.len() + 1))
        .rev()
        .find(|&k| s[s.len() - k..] == pat[..k])
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// 断片を順に流し、出した本文と、思考を知らせた回数と、終わりを返す。
    fn run(deltas: &[&str], length: bool) -> (String, usize, End, ReplyThinking) {
        let mut r = ReplyThinking::default();
        let mut text = String::new();
        let mut announced = 0;
        for (i, d) in deltas.iter().enumerate() {
            let fed = r.delta(d, ms(i as u64 * 10));
            announced += usize::from(fed.thinking);
            text.push_str(fed.body.as_deref().unwrap_or(""));
        }
        let end = r.finish(&text, length);
        if let End::Text { rest } = &end {
            text.push_str(rest);
        }
        (text, announced, end, r)
    }

    #[test]
    fn plain_text_passes_through_and_the_first_delta_is_the_ttft() {
        let (text, announced, end, r) = run(&["こん", "にちは"], false);
        assert_eq!(text, "こんにちは");
        assert_eq!(announced, 0);
        assert_eq!(
            end,
            End::Text {
                rest: String::new()
            }
        );
        assert_eq!(r.ttft(), Some(ms(0)));
        assert_eq!(r.reasoning_first(), None);
        assert_eq!(r.thinking(ms(99)), None);
    }

    #[test]
    fn a_think_head_split_across_deltas_is_dropped_with_its_thinking() {
        let (text, announced, end, r) = run(
            &[
                "\n<th",
                "ink>秘密の",
                "考え</th",
                "ink>\n\n",
                "答え",
                "です",
            ],
            false,
        );
        assert_eq!(text, "答えです");
        assert_eq!(announced, 1);
        assert!(matches!(end, End::Text { .. }));
        // 本文の最初の断片 (5 つ目、40 ms) が TTFT。思考は 2 つ目 (10 ms) から。
        assert_eq!(r.ttft(), Some(ms(40)));
        assert_eq!(r.reasoning_first(), Some(ms(10)));
        assert_eq!(r.thinking(ms(99)), Some(ms(30)));
        assert!(r.deltas() >= 3);
    }

    #[test]
    fn thinking_is_not_kept_in_memory() {
        let mut r = ReplyThinking::default();
        r.delta("<think>", ms(0));
        for _ in 0..100 {
            r.delta("考えている途中の長い文", ms(1));
        }
        assert!(r.pending.len() < CLOSE.len(), "{}", r.pending);
    }

    #[test]
    fn a_think_in_the_middle_of_the_text_is_kept() {
        let (text, announced, _, _) = run(&["答えは ", "<think>x</think>", " です"], false);
        assert_eq!(text, "答えは <think>x</think> です");
        assert_eq!(announced, 0);
    }

    #[test]
    fn a_text_that_only_looks_like_the_head_is_text() {
        let (text, _, end, _) = run(&["<thi"], false);
        assert_eq!(text, "<thi");
        assert!(matches!(end, End::Text { .. }));
        let (text, _, _, _) = run(&["<b>太字</b>"], false);
        assert_eq!(text, "<b>太字</b>");
    }

    #[test]
    fn an_unclosed_think_fails() {
        let (text, announced, end, _) = run(&["<think>考え", "続ける"], true);
        assert_eq!(text, "");
        assert_eq!(announced, 1);
        assert_eq!(end, End::Unclosed);
    }

    #[test]
    fn reasoning_that_uses_up_the_limit_fails_and_announces_once() {
        let mut r = ReplyThinking::default();
        let a = r.reasoning(ms(5));
        let b = r.reasoning(ms(6));
        assert!(a.thinking && !b.thinking);
        assert_eq!(r.finish("", true), End::Exhausted);
        assert_eq!(r.thinking(ms(50)), Some(ms(45)));
        // 上限でなく終わったときと、思考が無いときは失敗にしない。
        let mut r = ReplyThinking::default();
        r.reasoning(ms(5));
        assert!(matches!(r.finish("", false), End::Text { .. }));
        let mut r = ReplyThinking::default();
        assert!(matches!(r.finish("", true), End::Text { .. }));
    }

    #[test]
    fn reasoning_then_text_measures_the_time_to_the_text() {
        let mut r = ReplyThinking::default();
        r.reasoning(ms(10));
        r.reasoning(ms(20));
        let fed = r.delta("答え", ms(70));
        assert_eq!(fed.body.as_deref(), Some("答え"));
        assert!(!fed.thinking);
        // 本文の後の思考の断片は数えるが、知らせない。
        assert!(!r.reasoning(ms(80)).thinking);
        assert_eq!(r.ttft(), Some(ms(70)));
        assert_eq!(r.reasoning_first(), Some(ms(10)));
        assert_eq!(r.thinking(ms(99)), Some(ms(60)));
        assert_eq!(r.deltas(), 3);
    }

    #[test]
    fn the_tail_prefix_is_found() {
        assert_eq!(tail_prefix_len("abc</th", CLOSE), 4);
        assert_eq!(tail_prefix_len("abc<", CLOSE), 1);
        assert_eq!(tail_prefix_len("abc", CLOSE), 0);
        assert_eq!(tail_prefix_len("", CLOSE), 0);
        assert_eq!(tail_prefix_len("考え</", CLOSE), 2);
    }
}
