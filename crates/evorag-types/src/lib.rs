//! ID、時刻、エラー、文言キー、コアの API (命令・イベント・照会) の型。
//!
//! 仕様: 02 §3, 02 §4.1, 02 §6。外部の依存は serde だけ (02 §4.3 の R4)。

pub mod api;
mod id;
mod language;
mod message;
mod time;

pub use id::{Id, IdGen, ParseIdError, UuidV7Gen};
pub use language::PromptLanguage;
pub use message::{Message, MessageKey, has_cjk};
pub use time::{Clock, ManualClock, SystemClock, Timestamp};

/// 全角の英数字と記号 (U+FF01〜U+FF5E) を半角にそろえる。確かめの語を、IME がオンのまま打っても比べられるように
/// する (03 §10.2 の「足した古い根」)。
#[must_use]
pub fn half_width(c: char) -> char {
    match c {
        '\u{ff01}'..='\u{ff5e}' => char::from_u32(u32::from(c) - 0xfee0).unwrap_or(c),
        _ => c,
    }
}
