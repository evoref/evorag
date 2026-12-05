//! スラッシュコマンドの読み取り (07 §3)。後の版のコマンドも名前は予約し、別の意味で使わない。

use evorag_types::api::StyleItem;

/// 読み取ったコマンド。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slash {
    Help,
    New(Option<String>),
    Sessions,
    Rename(String),
    Delete,
    Retry,
    Good,
    Bad(Option<String>),
    Quit,
    Model(Option<String>),
    /// `/sources [on|off]`。
    Sources(Option<bool>),
    /// `/memory` (FR-310)。
    Memory,
    /// `/memory accept <F の番号>` (04 §7.4)。
    MemoryAccept(usize),
    /// `/memory history <F の番号>`。
    MemoryHistory(usize),
    /// `/memory revert <H の番号>`。
    MemoryRevert(usize),
    /// `/memory forgotten` (04 §7.6)。
    MemoryForgotten,
    /// `/memory unblock <X の番号>`。
    MemoryUnblock(usize),
    /// `/memory topic <T の番号>` (07 §3、v0.6)。
    MemoryTopic(usize),
    /// `/memory timeline [<entity> | <T の番号>]` (07 §3、v0.6)。
    MemoryTimeline(TimelineArg),
    /// `/memory pin <F の番号>` (v0.6、04 §5.8)。
    MemoryPin(usize),
    /// `/memory pin off <F の番号>`。
    MemoryPinOff(usize),
    /// `/private <F の番号>` (04 §7.5)。
    Private(usize),
    /// `/private off <F の番号>`。
    PrivateOff(usize),
    /// `/forget <F の番号>` (04 §7.1)。
    Forget(usize),
    /// 番号の形が違う (`/memory revert F2` など)。値は打った番号。
    BadNumber(String),
    /// `/style [<項目> <値>]` (07 §3)。値はコアが確かめる。
    Style(Option<(StyleItem, String)>),
    /// `/learned` (13 §6.3、v0.6)。
    Learned,
    /// `/learned approve <L の番号> [1|2]`。2 つ目は entity の別名の候補で、まとめた後の呼び名に選ぶ側 (1 は 1 つ目の
    /// 呼び名、2 は 2 つ目。省くと 2 つ目、07 §3 の作りの細目)。値は 0 から数えた位置。
    LearnedApprove(usize, Option<u8>),
    /// `/learned reject <L の番号>`。
    LearnedReject(usize),
    /// `/learned rollback [<A の番号>]`。番号を省くと最後の採用。
    LearnedRollback(Option<usize>),
    /// `/learned merge <F の番号> <F の番号>` (13 §6.4、07 §3 の作りの細目)。
    LearnedMerge(usize, usize),
    /// `/learned unmerge <M の番号>`。
    LearnedUnmerge(usize),
    /// 名前は予約してあるが、この版ではまだ使えない (`/precepts`)。
    NotYet(String),
    /// 知らないコマンド・引数の誤り。
    Invalid(String),
}

/// `/memory timeline` の絞り。`T3`・`t3` の形は目次の番号で、ほかは entity の名前 (`3` だけの名前も entity と
/// みなす。名前と番号の取り違えを避けるため、番号には頭の `T` を要る)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimelineArg {
    All,
    Topic(usize),
    Entity(String),
}

/// 後の版で入るコマンド (07 §3)。
const RESERVED: &[&str] = &["precepts"];

/// 一覧の番号を読む (04 §7.1)。頭の文字 (`F`・`H`・`X`。大文字・小文字を問わない) は省いてよい。省いたときは、
/// その命令が取る一覧の番号とみなす。1 から始まる。
pub fn parse_number(arg: &str, prefix: char) -> Option<usize> {
    let digits = match arg.chars().next() {
        Some(c) if c.eq_ignore_ascii_case(&prefix) => &arg[c.len_utf8()..],
        _ => arg,
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|n| *n > 0)
}

/// 番号を 1 つ取る命令の読み取り。
fn numbered(arg: &str, prefix: char, make: fn(usize) -> Slash) -> Slash {
    match parse_number(arg, prefix) {
        Some(n) => make(n),
        None => Slash::BadNumber(arg.to_owned()),
    }
}

/// `/` で始まる入力を読む。`/` で始まらなければ `None` (普通の発話)。
/// `//` で始めると、先頭の `/` を 1 つ取った普通の発話として送る。
pub fn parse(input: &str) -> Option<Slash> {
    let s = input.trim();
    let rest = s.strip_prefix('/')?;
    if rest.starts_with('/') {
        return None;
    }
    let (name, arg) = match rest.split_once(char::is_whitespace) {
        Some((n, a)) => (n, Some(a.trim()).filter(|a| !a.is_empty())),
        None => (rest, None),
    };
    Some(match (name, arg) {
        ("help", _) => Slash::Help,
        ("new", a) => Slash::New(a.map(str::to_owned)),
        ("sessions", None) => Slash::Sessions,
        ("rename", Some(a)) => Slash::Rename(a.to_owned()),
        ("delete", None) => Slash::Delete,
        ("retry", None) => Slash::Retry,
        ("good", None) => Slash::Good,
        ("bad", a) => Slash::Bad(a.map(str::to_owned)),
        ("quit", None) => Slash::Quit,
        ("model", a) => Slash::Model(a.map(str::to_owned)),
        ("sources", None) => Slash::Sources(None),
        ("sources", Some("on")) => Slash::Sources(Some(true)),
        ("sources", Some("off")) => Slash::Sources(Some(false)),
        ("memory", None) => Slash::Memory,
        ("memory", Some(a)) => match a.split_once(char::is_whitespace) {
            Some(("accept", n)) => numbered(n.trim(), 'F', Slash::MemoryAccept),
            Some(("history", n)) => numbered(n.trim(), 'F', Slash::MemoryHistory),
            Some(("revert", n)) => numbered(n.trim(), 'H', Slash::MemoryRevert),
            Some(("unblock", n)) => numbered(n.trim(), 'X', Slash::MemoryUnblock),
            Some(("topic", n)) => numbered(n.trim(), 'T', Slash::MemoryTopic),
            Some(("timeline", arg)) => Slash::MemoryTimeline(timeline_arg(arg.trim())),
            Some(("pin", n)) => match n.trim().split_once(char::is_whitespace) {
                Some(("off", m)) => numbered(m.trim(), 'F', Slash::MemoryPinOff),
                _ if n.trim() == "off" => Slash::Invalid("/memory".into()),
                _ => numbered(n.trim(), 'F', Slash::MemoryPin),
            },
            None if a == "forgotten" => Slash::MemoryForgotten,
            None if a == "timeline" => Slash::MemoryTimeline(TimelineArg::All),
            _ => Slash::Invalid("/memory".into()),
        },
        ("private", Some("off")) => Slash::Invalid("/private".into()),
        ("private", Some(a)) => match a.split_once(char::is_whitespace) {
            Some(("off", n)) => numbered(n.trim(), 'F', Slash::PrivateOff),
            _ => numbered(a, 'F', Slash::Private),
        },
        ("forget", Some(a)) => numbered(a, 'F', Slash::Forget),
        ("learned", None) => Slash::Learned,
        ("learned", Some(a)) => match a.split_once(char::is_whitespace) {
            Some(("approve", n)) => approve_arg(n.trim()),
            Some(("merge", n)) => merge_arg(n.trim()),
            Some(("unmerge", n)) => numbered(n.trim(), 'M', Slash::LearnedUnmerge),
            Some(("reject", n)) => numbered(n.trim(), 'L', Slash::LearnedReject),
            Some(("rollback", n)) => numbered(n.trim(), 'A', |k| Slash::LearnedRollback(Some(k))),
            None if a == "rollback" => Slash::LearnedRollback(None),
            _ => Slash::Invalid("/learned".into()),
        },
        ("style", None) => Slash::Style(None),
        ("style", Some(a)) => match a.split_once(char::is_whitespace) {
            Some((item, value)) if !value.trim().contains(char::is_whitespace) => {
                match StyleItem::parse(item) {
                    Some(item) => Slash::Style(Some((item, value.trim().to_owned()))),
                    None => Slash::Invalid("/style".into()),
                }
            }
            _ => Slash::Invalid("/style".into()),
        },
        (n, _) if RESERVED.contains(&n) => Slash::NotYet(format!("/{n}")),
        _ => Slash::Invalid(format!("/{name}")),
    })
}

/// `/learned approve` の引数 (`L1` か `L1 2`)。
fn approve_arg(arg: &str) -> Slash {
    let (n, pick) = match arg.split_once(char::is_whitespace) {
        Some((n, p)) => (n, Some(p.trim())),
        None => (arg, None),
    };
    let Some(n) = parse_number(n, 'L') else {
        return Slash::BadNumber(n.to_owned());
    };
    match pick {
        None => Slash::LearnedApprove(n, None),
        Some("1") => Slash::LearnedApprove(n, Some(0)),
        Some("2") => Slash::LearnedApprove(n, Some(1)),
        Some(_) => Slash::Invalid("/learned".into()),
    }
}

/// `/learned merge` の引数 (`F1 F2`)。
fn merge_arg(arg: &str) -> Slash {
    let mut parts = arg.split_whitespace();
    let (Some(a), Some(b), None) = (parts.next(), parts.next(), parts.next()) else {
        return Slash::Invalid("/learned".into());
    };
    match (parse_number(a, 'F'), parse_number(b, 'F')) {
        (Some(x), Some(y)) if x != y => Slash::LearnedMerge(x, y),
        (Some(_), Some(_)) => Slash::Invalid("/learned".into()),
        (None, _) => Slash::BadNumber(a.to_owned()),
        (_, None) => Slash::BadNumber(b.to_owned()),
    }
}

/// `/memory timeline` の引数 (空でない)。頭に `T`・`t` があって番号として読めれば目次の番号、ほかは entity の名前。
fn timeline_arg(arg: &str) -> TimelineArg {
    let topic = arg
        .chars()
        .next()
        .filter(|c| c.eq_ignore_ascii_case(&'T'))
        .and_then(|_| parse_number(arg, 'T'));
    match topic {
        Some(n) => TimelineArg::Topic(n),
        None => TimelineArg::Entity(arg.to_owned()),
    }
}

/// `//…` で始まる発話から、先頭の `/` を 1 つ取る。
pub fn unescape(input: &str) -> &str {
    match input.trim_start().strip_prefix("//") {
        Some(_) => &input.trim_start()[1..],
        None => input,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_v0_1_commands() {
        assert_eq!(parse("/help"), Some(Slash::Help));
        assert_eq!(parse("/new"), Some(Slash::New(None)));
        assert_eq!(
            parse("/new  旅行の計画 "),
            Some(Slash::New(Some("旅行の計画".into())))
        );
        assert_eq!(
            parse("/rename 新しい名前"),
            Some(Slash::Rename("新しい名前".into()))
        );
        assert_eq!(parse("/bad 違う"), Some(Slash::Bad(Some("違う".into()))));
        assert_eq!(parse("/bad"), Some(Slash::Bad(None)));
        assert_eq!(parse(" /quit "), Some(Slash::Quit));
    }

    #[test]
    fn reserved_unknown_and_wrong_arguments() {
        assert_eq!(parse("/model"), Some(Slash::Model(None)));
        assert_eq!(parse("/model big"), Some(Slash::Model(Some("big".into()))));
        assert_eq!(parse("/precepts"), Some(Slash::NotYet("/precepts".into())));
        assert_eq!(parse("/learned"), Some(Slash::Learned));
        assert_eq!(
            parse("/learned approve L2"),
            Some(Slash::LearnedApprove(2, None))
        );
        assert_eq!(
            parse("/learned approve L2 1"),
            Some(Slash::LearnedApprove(2, Some(0)))
        );
        assert_eq!(
            parse("/learned approve L2 3"),
            Some(Slash::Invalid("/learned".into()))
        );
        assert_eq!(
            parse("/learned merge F1 F3"),
            Some(Slash::LearnedMerge(1, 3))
        );
        assert_eq!(
            parse("/learned merge F1"),
            Some(Slash::Invalid("/learned".into()))
        );
        assert_eq!(parse("/learned unmerge M2"), Some(Slash::LearnedUnmerge(2)));
        assert_eq!(parse("/learned reject 1"), Some(Slash::LearnedReject(1)));
        assert_eq!(
            parse("/learned rollback"),
            Some(Slash::LearnedRollback(None))
        );
        assert_eq!(
            parse("/learned rollback A3"),
            Some(Slash::LearnedRollback(Some(3)))
        );
        assert_eq!(
            parse("/learned approve A1"),
            Some(Slash::BadNumber("A1".into()))
        );
        assert_eq!(parse("/memory"), Some(Slash::Memory));
        assert_eq!(parse("/forget"), Some(Slash::Invalid("/forget".into())));
        assert_eq!(parse("/private"), Some(Slash::Invalid("/private".into())));
        assert_eq!(parse("/sources"), Some(Slash::Sources(None)));
        assert_eq!(parse("/sources off"), Some(Slash::Sources(Some(false))));
        assert_eq!(parse("/sources x"), Some(Slash::Invalid("/sources".into())));
        assert_eq!(parse("/style"), Some(Slash::Style(None)));
        assert_eq!(
            parse("/style length  short"),
            Some(Slash::Style(Some((StyleItem::Length, "short".into()))))
        );
        // 値はコアが確かめる。項目の名前と引数の数はここで確かめる。
        assert_eq!(
            parse("/style format odd"),
            Some(Slash::Style(Some((StyleItem::Format, "odd".into()))))
        );
        assert_eq!(
            parse("/style color red"),
            Some(Slash::Invalid("/style".into()))
        );
        assert_eq!(
            parse("/style language"),
            Some(Slash::Invalid("/style".into()))
        );
        assert_eq!(
            parse("/frobnicate"),
            Some(Slash::Invalid("/frobnicate".into()))
        );
        assert_eq!(parse("/rename"), Some(Slash::Invalid("/rename".into())));
        assert_eq!(parse("/delete now"), Some(Slash::Invalid("/delete".into())));
    }

    /// 番号は頭の文字を省いてよく、省いたときはその命令の一覧の番号とみなす。別の一覧の頭の文字は誤り (04 §7.1)。
    #[test]
    fn fact_commands_take_list_numbers() {
        assert_eq!(parse("/memory accept F2"), Some(Slash::MemoryAccept(2)));
        assert_eq!(parse("/memory accept 2"), Some(Slash::MemoryAccept(2)));
        assert_eq!(parse("/memory history f10"), Some(Slash::MemoryHistory(10)));
        assert_eq!(parse("/memory revert H1"), Some(Slash::MemoryRevert(1)));
        assert_eq!(parse("/memory revert 3"), Some(Slash::MemoryRevert(3)));
        assert_eq!(
            parse("/memory revert F1"),
            Some(Slash::BadNumber("F1".into()))
        );
        assert_eq!(parse("/memory forgotten"), Some(Slash::MemoryForgotten));
        assert_eq!(parse("/memory unblock X4"), Some(Slash::MemoryUnblock(4)));
        assert_eq!(parse("/private F3"), Some(Slash::Private(3)));
        assert_eq!(parse("/private 3"), Some(Slash::Private(3)));
        assert_eq!(parse("/private off F3"), Some(Slash::PrivateOff(3)));
        assert_eq!(parse("/memory pin F2"), Some(Slash::MemoryPin(2)));
        assert_eq!(parse("/memory pin 4"), Some(Slash::MemoryPin(4)));
        assert_eq!(parse("/memory pin off F2"), Some(Slash::MemoryPinOff(2)));
        assert_eq!(
            parse("/memory pin off"),
            Some(Slash::Invalid("/memory".into()))
        );
        assert_eq!(parse("/memory pin H2"), Some(Slash::BadNumber("H2".into())));
        assert_eq!(parse("/private off  3 "), Some(Slash::PrivateOff(3)));
        assert_eq!(
            parse("/private off"),
            Some(Slash::Invalid("/private".into()))
        );
        assert_eq!(parse("/private F0"), Some(Slash::BadNumber("F0".into())));
        assert_eq!(parse("/forget F2"), Some(Slash::Forget(2)));
        assert_eq!(parse("/forget 12"), Some(Slash::Forget(12)));
        assert_eq!(parse("/forget H2"), Some(Slash::BadNumber("H2".into())));
        assert_eq!(parse("/private x"), Some(Slash::BadNumber("x".into())));
        assert_eq!(
            parse("/memory unblock"),
            Some(Slash::Invalid("/memory".into()))
        );
        assert_eq!(
            parse("/memory what"),
            Some(Slash::Invalid("/memory".into()))
        );
    }

    /// `/memory topic` は `T` の番号 (頭の文字は省ける) を取る。`/memory timeline` は、引数なしで全体、`T3`・`t3` で
    /// 話題の群、ほかは entity の名前 (空白を含む名前・数字だけの名前も名前) で絞る。
    ///
    /// verifies: 07 §3 (`/memory topic <T番号>`、`/memory timeline [<entity> | <T番号>]` の打ち方)
    #[test]
    fn topic_and_timeline_commands() {
        assert_eq!(parse("/memory topic T3"), Some(Slash::MemoryTopic(3)));
        assert_eq!(parse("/memory topic t3"), Some(Slash::MemoryTopic(3)));
        assert_eq!(parse("/memory topic 3"), Some(Slash::MemoryTopic(3)));
        assert_eq!(
            parse("/memory topic F3"),
            Some(Slash::BadNumber("F3".into()))
        );
        assert_eq!(
            parse("/memory topic"),
            Some(Slash::Invalid("/memory".into()))
        );
        assert_eq!(
            parse("/memory timeline"),
            Some(Slash::MemoryTimeline(TimelineArg::All))
        );
        assert_eq!(
            parse("/memory timeline  T2 "),
            Some(Slash::MemoryTimeline(TimelineArg::Topic(2)))
        );
        assert_eq!(
            parse("/memory timeline t12"),
            Some(Slash::MemoryTimeline(TimelineArg::Topic(12)))
        );
        assert_eq!(
            parse("/memory timeline 汐見坂"),
            Some(Slash::MemoryTimeline(TimelineArg::Entity("汐見坂".into())))
        );
        assert_eq!(
            parse("/memory timeline 鳴瀬台 の家"),
            Some(Slash::MemoryTimeline(TimelineArg::Entity(
                "鳴瀬台 の家".into()
            )))
        );
        // 頭の `T` が無い数字や、番号として読めない `T…` は名前。
        assert_eq!(
            parse("/memory timeline 3"),
            Some(Slash::MemoryTimeline(TimelineArg::Entity("3".into())))
        );
        assert_eq!(
            parse("/memory timeline Taro"),
            Some(Slash::MemoryTimeline(TimelineArg::Entity("Taro".into())))
        );
        assert_eq!(
            parse("/memory timeline T0"),
            Some(Slash::MemoryTimeline(TimelineArg::Entity("T0".into())))
        );
    }

    #[test]
    fn plain_text_and_escaped_slashes_are_utterances() {
        assert_eq!(parse("こんにちは"), None);
        assert_eq!(parse("//etc/hosts を見て"), None);
        assert_eq!(unescape("//etc/hosts を見て"), "/etc/hosts を見て");
        assert_eq!(unescape("普通"), "普通");
    }
}
