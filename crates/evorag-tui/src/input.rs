//! 入力欄 (07 §2.1、§2.3)。S-03 の作りを引き継ぐ。
//!
//! - カーソルは書記素の境界のバイト位置。Backspace と ←→ は書記素の単位で動く (`unicode-segmentation`)。
//! - 幅は `unicode-width` で数え、行末に入らない全角は次の行へ折り返す。
//! - 画面は描画のたびに、端末の本当のカーソルを `layout` の位置に置き、隠さない
//!   (IME の候補の窓が入力位置に出るようにするため)。
//! - 1 回の読み取りで入った長い一度の入力の範囲を、編集に合わせて追う (07 §2.1、04 §5.2 の「見分け方と記録の細目」)。
//!   読み取りの挿入は [`InputBox::insert_read`]、打鍵の挿入は [`InputBox::insert`]。続けて届いた読み取りの挿入で、
//!   位置が前の挿入の終わりに接するものは 1 つにまとめる (間に打鍵の挿入・削除・カーソルの移動があればまとめない)。
//!   まとめた挿入が改行を含み、[`LONG_INPUT_CHARS`] 文字 (Unicode のスカラー値) を超えれば範囲にする。

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// 長い一度の入力の文字数のしきい値 (暫定。これを超え、改行を含めば長い、04 §5.2)。
pub const LONG_INPUT_CHARS: usize = 400;

/// まとめた挿入の文字列が長い一度の入力か (改行を 1 つ以上含み、Unicode のスカラー値の数が
/// [`LONG_INPUT_CHARS`] を超える、04 §5.2)。改行は挿入のときに `\n` にそろえてある。
pub fn is_long_input(s: &str) -> bool {
    s.contains('\n') && s.chars().count() > LONG_INPUT_CHARS
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct InputBox {
    text: String,
    cursor: usize,
    /// 長い一度の入力の範囲 (本文のバイト位置、位置の順で重ならない)。まとめている途中の挿入 (`run`) は含まない。
    long: Vec<Range<usize>>,
    /// まとめている途中の読み取りの挿入 (長いかどうかは、閉じるときに決める)。
    run: Option<Range<usize>>,
}

/// 折り返した入力欄。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputLayout {
    pub lines: Vec<String>,
    /// カーソルの行 (0 から)。
    pub row: usize,
    /// カーソルの桁 (表示の幅で数える)。
    pub col: usize,
}

impl InputBox {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// 文字列を差し込む (打鍵)。改行は `\n` にそろえる。まとめている読み取りの挿入を閉じる。
    pub fn insert(&mut self, s: &str) {
        self.close_run();
        self.insert_at_cursor(s);
    }

    /// 1 回の読み取り (文字が 2 つ以上のキーの束・`Event::Paste`・Ctrl+V。IME の確定の文字列も束で届く) の挿入
    /// (07 §2.1)。前の読み取りの挿入の終わりに接していれば、それと 1 つにまとめる。
    pub fn insert_read(&mut self, s: &str) {
        let at = self.cursor;
        let start = match &self.run {
            Some(r) if r.end == at => r.start,
            _ => {
                self.close_run();
                at
            }
        };
        let n = self.insert_at_cursor(s);
        self.run = Some(start..at + n);
    }

    /// カーソルの位置に差し込み、範囲を動かす (範囲より前の挿入でずらし、範囲の中の挿入で広げる。範囲の終わりの
    /// 挿入は範囲に入れない)。差し込んだバイト数を返す。
    fn insert_at_cursor(&mut self, s: &str) -> usize {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        let (at, n) = (self.cursor, s.len());
        self.text.insert_str(at, &s);
        self.cursor += n;
        for r in &mut self.long {
            if at <= r.start {
                *r = r.start + n..r.end + n;
            } else if at < r.end {
                r.end += n;
            }
        }
        n
    }

    /// 本文の `cut` を消し、範囲を縮める・ずらす (空になった範囲は捨てる)。
    fn remove(&mut self, cut: Range<usize>) {
        self.text.replace_range(cut.clone(), "");
        let n = cut.end - cut.start;
        let map = |p: usize| {
            if p <= cut.start {
                p
            } else if p >= cut.end {
                p - n
            } else {
                cut.start
            }
        };
        for r in &mut self.long {
            *r = map(r.start)..map(r.end);
        }
        self.long.retain(|r| r.start < r.end);
    }

    /// まとめている読み取りの挿入を閉じる。長ければ範囲にする。
    fn close_run(&mut self) {
        let Some(run) = self.run.take() else {
            return;
        };
        if self.text.get(run.clone()).is_some_and(is_long_input) {
            self.long.push(run);
            self.long = merge(std::mem::take(&mut self.long));
        }
    }

    /// 長い一度の入力の範囲 (本文のバイト位置、位置の順)。まとめている途中の挿入が長ければ含める。
    pub fn long_inputs(&self) -> Vec<Range<usize>> {
        let mut out = self.long.clone();
        if let Some(run) = &self.run
            && self.text.get(run.clone()).is_some_and(is_long_input)
        {
            out.push(run.clone());
            out = merge(out);
        }
        out
    }

    fn prev_boundary(&self) -> Option<usize> {
        self.text[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map(|(i, _)| i)
    }

    fn next_boundary(&self) -> Option<usize> {
        self.text[self.cursor..]
            .graphemes(true)
            .next()
            .map(|g| self.cursor + g.len())
    }

    pub fn backspace(&mut self) {
        self.close_run();
        if let Some(p) = self.prev_boundary() {
            self.remove(p..self.cursor);
            self.cursor = p;
        }
    }

    pub fn delete(&mut self) {
        self.close_run();
        if let Some(n) = self.next_boundary() {
            self.remove(self.cursor..n);
        }
    }

    pub fn left(&mut self) {
        self.close_run();
        if let Some(p) = self.prev_boundary() {
            self.cursor = p;
        }
    }

    pub fn right(&mut self) {
        self.close_run();
        if let Some(n) = self.next_boundary() {
            self.cursor = n;
        }
    }

    /// 今の行の先頭へ。
    pub fn home(&mut self) {
        self.close_run();
        self.cursor = self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
    }

    /// 今の行の末尾へ。
    pub fn end(&mut self) {
        self.close_run();
        self.cursor = self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |i| self.cursor + i);
    }

    /// 中身を取り出して空にする。長い一度の入力の範囲は捨てる。
    pub fn take(&mut self) -> String {
        self.take_with_long_inputs().0
    }

    /// 中身と長い一度の入力の範囲を取り出して空にする (送信)。
    pub fn take_with_long_inputs(&mut self) -> (String, Vec<Range<usize>>) {
        let long = self.long_inputs();
        self.cursor = 0;
        self.long.clear();
        self.run = None;
        (std::mem::take(&mut self.text), long)
    }

    /// 中身を置き換える (外部のエディタで書いた本文・起動時に戻した下書きなど)。カーソルは末尾。長い一度の入力の
    /// 範囲は持たない (読み取りではないため、04 §5.2)。
    pub fn set(&mut self, text: &str) {
        self.set_with_long_inputs(text, &[]);
    }

    /// 中身と長い一度の入力の範囲を置き換える (コアが送るのを断った発話を戻すとき、04 §5.2 の「入力欄で追う」)。
    /// 空の範囲・本文に収まらない範囲・文字の境界でない範囲は捨てる。カーソルは末尾。
    pub fn set_with_long_inputs(&mut self, text: &str, long: &[Range<usize>]) {
        self.text = text.replace("\r\n", "\n");
        self.cursor = self.text.len();
        self.run = None;
        let fits = |r: &&Range<usize>| r.start < r.end && self.text.get((*r).clone()).is_some();
        self.long = merge(long.iter().filter(fits).cloned().collect());
    }

    /// 幅 `width` で折り返す。
    pub fn layout(&self, width: usize) -> InputLayout {
        let width = width.max(2);
        let mut lines = vec![String::new()];
        let mut col = 0usize;
        let (mut row, mut ccol) = (0usize, 0usize);
        for (i, g) in self.text.grapheme_indices(true) {
            if g.contains('\n') {
                if i == self.cursor {
                    row = lines.len() - 1;
                    ccol = col;
                }
                lines.push(String::new());
                col = 0;
                continue;
            }
            let w = UnicodeWidthStr::width(g);
            if col + w > width {
                lines.push(String::new());
                col = 0;
            }
            if i == self.cursor {
                row = lines.len() - 1;
                ccol = col;
            }
            if let Some(l) = lines.last_mut() {
                l.push_str(g);
            }
            col += w;
        }
        if self.cursor >= self.text.len() {
            row = lines.len() - 1;
            ccol = col;
            if col >= width {
                // 行末ちょうどで終わるときは、次の行の先頭に置く。
                lines.push(String::new());
                row += 1;
                ccol = 0;
            }
        }
        InputLayout {
            lines,
            row,
            col: ccol,
        }
    }
}

/// 範囲を位置の順に並べ、重なる・接する範囲をつなぐ。
fn merge(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_by_key(|r| (r.start, r.end));
    let mut out: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        match out.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(s: &str) -> InputBox {
        let mut b = InputBox::default();
        b.insert(s);
        b
    }

    #[test]
    fn moves_and_deletes_by_grapheme() {
        // 結合文字と絵文字の連結は 1 つの書記素。
        let mut b = boxed("かが\u{3099}👨‍👩‍👧x");
        b.backspace();
        assert_eq!(b.text(), "かが\u{3099}👨‍👩‍👧");
        b.backspace();
        assert_eq!(b.text(), "かが\u{3099}");
        b.left();
        b.backspace();
        assert_eq!(b.text(), "が\u{3099}");
        b.home();
        b.delete();
        assert_eq!(b.text(), "");
    }

    #[test]
    fn wraps_wide_characters_to_the_next_line() {
        let b = boxed("あいう");
        let l = b.layout(5);
        // 幅 5 に全角 2 文字 (幅 4) は入り、3 文字目は次の行。
        assert_eq!(l.lines, ["あい", "う"]);
        assert_eq!((l.row, l.col), (1, 2));
    }

    #[test]
    fn cursor_at_an_exact_line_end_goes_to_the_next_line() {
        let l = boxed("abcd").layout(4);
        assert_eq!(l.lines, ["abcd", ""]);
        assert_eq!((l.row, l.col), (1, 0));
    }

    #[test]
    fn newlines_and_the_cursor_position() {
        let mut b = boxed("一行目\r\n二行目");
        assert_eq!(b.text(), "一行目\n二行目");
        b.home();
        let l = b.layout(20);
        assert_eq!(l.lines, ["一行目", "二行目"]);
        assert_eq!((l.row, l.col), (1, 0));
        b.left();
        let l = b.layout(20);
        assert_eq!((l.row, l.col), (0, 6));
        b.end();
        b.insert("!");
        assert_eq!(b.text(), "一行目!\n二行目");
    }

    #[test]
    fn take_and_set() {
        let mut b = boxed("送る");
        assert_eq!(b.take(), "送る");
        assert!(b.is_empty());
        b.set("戻す");
        b.insert("!");
        assert_eq!(b.text(), "戻す!");
    }

    /// 範囲 1 つの並び (clippy の single_range_in_vec_init を避ける)。
    fn one(r: std::ops::Range<usize>) -> Vec<std::ops::Range<usize>> {
        vec![r]
    }

    /// 改行を含み 401 文字の文書 (長い一度の入力の条件をちょうど満たす)。
    fn document() -> String {
        let mut d = "あ".repeat(200);
        d.push('\n');
        d.push_str(&"b".repeat(200));
        assert_eq!(d.chars().count(), LONG_INPUT_CHARS + 1);
        d
    }

    /// 長いは、改行を 1 つ以上含み、Unicode のスカラー値の数が 400 を超えること。改行の無いもの・400 文字ちょうど
    /// のものは範囲にしない。CRLF は LF にそろえてから数える。
    ///
    /// verifies: 04 §5.2 (長い: 改行を含み 400 文字を超える), 07 §2.1 (長い一度の入力)
    #[test]
    fn a_read_is_long_with_a_newline_and_more_than_400_characters() {
        let doc = document();
        let mut b = InputBox::default();
        b.insert_read(&doc);
        assert_eq!(b.long_inputs(), one(0..doc.len()));
        // 改行が無い。
        let mut b = InputBox::default();
        b.insert_read(&"a".repeat(500));
        assert!(b.long_inputs().is_empty());
        // 400 文字ちょうど (改行を含む)。
        let mut b = InputBox::default();
        b.insert_read(&doc[..doc.len() - 1]);
        assert!(b.long_inputs().is_empty());
        // CRLF は LF にそろえる (1 文字に数える)。
        let mut b = InputBox::default();
        let crlf = format!("{}\r\n{}", "a".repeat(199), "b".repeat(200));
        b.insert_read(&crlf);
        assert!(b.long_inputs().is_empty(), "401 before folding, 400 after");
        b.insert_read("c");
        assert_eq!(b.long_inputs(), one(0..b.text().len()));
        // 打鍵で入れた長い文は範囲にしない。
        let mut b = InputBox::default();
        b.insert(&doc);
        assert!(b.long_inputs().is_empty());
    }

    /// 続けて届いた読み取りの挿入で、位置が前の挿入の終わりに接するものは 1 つにまとめる (端末が大きな貼り付けを分けて
    /// 渡すとき)。間に打鍵の挿入・カーソルの移動・削除があればまとめない。
    ///
    /// verifies: 04 §5.2 (1 回の読み取り: 続けて届いて接するものは 1 つ), 07 §2.1 (長い一度の入力)
    #[test]
    fn touching_reads_merge_until_something_else_happens() {
        let doc = document();
        let (head, tail) = doc.split_at(doc.find('\n').unwrap());
        let mut b = InputBox::default();
        b.insert("前置き ");
        let at = b.text().len();
        b.insert_read(head);
        b.insert_read(tail);
        assert_eq!(b.long_inputs(), one(at..at + doc.len()));
        // 打鍵が間にあると、それぞれは短いので範囲にならない。
        for between in ["typed", "left", "backspace"] {
            let mut b = InputBox::default();
            b.insert_read(head);
            match between {
                "typed" => b.insert("x"),
                "left" => {
                    b.left();
                    b.right();
                }
                _ => {
                    b.insert_read("y");
                    b.backspace();
                }
            }
            b.insert_read(tail);
            assert!(b.long_inputs().is_empty(), "{between}");
        }
        // 接していない読み取り (カーソルの位置が違う) はまとめない。
        let mut b = InputBox::default();
        b.insert_read(head);
        b.home();
        b.insert_read(tail);
        assert!(b.long_inputs().is_empty());
    }

    /// 範囲は編集に合わせて動く: 範囲より前の挿入と削除でずれ、範囲の中の挿入で広がり、範囲の中の削除で縮み、空に
    /// なれば捨てる。範囲の終わりの打鍵は範囲に入れない。
    ///
    /// verifies: 04 §5.2 (入力欄で追う), 07 §2.1 (長い一度の入力を入力欄の編集に合わせて追う)
    #[test]
    fn ranges_follow_the_edits() {
        let doc = document();
        let mut b = InputBox::default();
        b.insert_read(&doc);
        let n = doc.len();
        // 範囲の終わりの打鍵は範囲の外。
        b.insert("!");
        assert_eq!(b.long_inputs(), one(0..n));
        // 範囲より前の挿入でずれる (範囲の始まりちょうども前とみなす)。
        // 先頭へ動かして打つ。
        b.home();
        b.left();
        b.home();
        assert_eq!(b.cursor, 0);
        b.insert("前");
        let p = "前".len();
        assert_eq!(b.long_inputs(), one(p..p + n));
        // 範囲の中の挿入で広がる。
        b.right();
        b.insert("中");
        let m = "中".len();
        assert_eq!(b.long_inputs(), one(p..p + n + m));
        // 範囲の中の削除で縮む。
        b.backspace();
        b.delete();
        assert_eq!(b.long_inputs(), one(p..p + n - "あ".len()));
        // 範囲より前の削除でずれる。
        b.home();
        b.delete();
        assert_eq!(b.long_inputs(), one(0..n - "あ".len()));
        // 範囲の全体を消せば捨てる。
        let mut b = InputBox::default();
        b.insert("x");
        b.insert_read(&doc);
        for _ in 0..doc.chars().count() {
            b.backspace();
        }
        assert_eq!(b.text(), "x");
        assert!(b.long_inputs().is_empty());
    }

    /// 外部のエディタで書いた本文と起動時に戻した下書き (`set`) は範囲を持たず、前の範囲も捨てる。送るとき
    /// (`take_with_long_inputs`) は範囲も取り出して空にする。断られた発話を戻すときは、範囲も戻す (本文に収まらない
    /// 範囲は捨てる)。
    ///
    /// verifies: 04 §5.2 (外部のエディタと下書きは範囲を持たない・断られたら範囲も戻す), 07 §2.1
    #[test]
    fn set_drops_and_restore_keeps_the_ranges() {
        let doc = document();
        let mut b = InputBox::default();
        b.insert_read(&doc);
        let (text, long) = b.take_with_long_inputs();
        assert_eq!(
            (text.as_str(), long.as_slice()),
            (doc.as_str(), &one(0..doc.len())[..])
        );
        assert!(b.is_empty() && b.long_inputs().is_empty());
        b.insert_read(&doc);
        b.set(&doc);
        assert!(
            b.long_inputs().is_empty(),
            "an edited or restored draft has no ranges"
        );
        b.set_with_long_inputs(
            &doc,
            &[
                0..doc.len(),
                Range { start: 5, end: 4 },
                0..doc.len() + 1,
                1..2,
            ],
        );
        assert_eq!(b.long_inputs(), one(0..doc.len()));
        assert_eq!(b.take(), doc);
        assert!(b.long_inputs().is_empty());
    }
}
