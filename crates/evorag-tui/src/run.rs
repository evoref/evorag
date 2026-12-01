//! 端末のループ (07 §2)。S-03 の作りを引き継ぐ。
//!
//! - raw mode・代替画面・bracketed paste を有効にし、終わるとき (パニックを含む) に元に戻す。
//! - IME の確定の文字列は `Char` の連続か `Paste` で来るので、たまった分をまとめて処理してから描画する。
//! - Windows の端末は貼り付けも `Char` の連続 (改行は Enter) で渡すので、まとめて届いた中の Enter は
//!   改行にする (07 §2.1、S-16)。
//! - キーを離したときのイベント (Windows の crossterm は届ける) は入力として扱わない。

use std::io;
use std::time::{Duration, Instant};

use evorag_core::Core;
use evorag_types::api::{Command, Event};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event as TermEvent, KeyCode, KeyEventKind,
    KeyModifiers,
};
use ratatui::crossterm::execute;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::app::{Action, App, Key};
use crate::draft::Draft;
use crate::render;
use evorag_types::MessageKey;

fn key_of(ev: TermEvent) -> Option<Key> {
    match ev {
        TermEvent::Paste(s) => Some(Key::Paste(s)),
        TermEvent::Key(k) if k.kind != KeyEventKind::Release => {
            let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
            Some(match k.code {
                KeyCode::Char('c') if ctrl => Key::CtrlC,
                KeyCode::Char('q') if ctrl => Key::CtrlQ,
                KeyCode::Char('e') if ctrl => Key::CtrlE,
                // 端末が貼り付けを受け持たないとき (conhost) は、Ctrl+V がキーで届く (07 §2.1)。
                KeyCode::Char('v') if ctrl => Key::Paste(crate::clipboard::text()?),
                KeyCode::Char(_) if ctrl => return None,
                KeyCode::Char(c) => Key::Char(c),
                KeyCode::Enter => Key::Enter {
                    // Windows Terminal は Shift+Enter を Enter と区別しないことがあるので、Alt+Enter も改行。
                    newline: k
                        .modifiers
                        .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT),
                },
                KeyCode::Backspace => Key::Backspace,
                KeyCode::Delete => Key::Delete,
                KeyCode::Left => Key::Left,
                KeyCode::Right => Key::Right,
                KeyCode::Up => Key::Up,
                KeyCode::Down => Key::Down,
                KeyCode::Home => Key::Home,
                KeyCode::End => Key::End,
                KeyCode::PageUp => Key::PageUp,
                KeyCode::PageDown => Key::PageDown,
                KeyCode::Esc => Key::Esc,
                KeyCode::Tab => Key::Tab,
                _ => return None,
            })
        }
        _ => None,
    }
}

/// 一度にまとめて届いたキーに文字が 2 つ以上あれば貼り付けとみなし、その中の Enter を改行にする
/// (07 §2.1)。Windows の端末は貼り付けを 1 文字ずつのキーで渡し、改行も Enter で届く (S-16)。
pub fn fold_paste_burst(keys: &mut [Key]) {
    let chars = keys.iter().filter(|k| matches!(k, Key::Char(_))).count();
    if chars < 2 {
        return;
    }
    for k in keys.iter_mut() {
        if let Key::Enter { newline } = k {
            *newline = true;
        }
    }
}

/// 画面を開いて、終了の操作まで動かす。終わったら端末を元に戻して戻る (コアの終了は呼び出し側)。返すのは終了の通知
/// ([`App::quit_notice`]。呼び出し側が端末を戻した後に標準エラーに出す。無ければ `None`)。
pub fn run(
    core: &Core,
    mut events: UnboundedReceiver<Event>,
    mut app: App,
    state_dir: Option<&std::path::Path>,
) -> io::Result<Option<String>> {
    // 前の起動で残った下書きを入力欄に戻す (04 §3)。読み取りではないので、長い一度の入力の範囲は持たない (04 §5.2)。
    let mut draft = state_dir.map(Draft::new);
    if let Some(text) = draft.as_mut().and_then(Draft::load) {
        app.input.set(&text);
        let m = app.catalog.key(MessageKey::UiDraftRestored);
        app.notices.push(m);
    }
    let mut term = ratatui::init();
    execute!(io::stdout(), EnableBracketedPaste)?;
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(io::stdout(), DisableBracketedPaste);
        prev(info); // ratatui の hook: 端末を元に戻してから表示する
    }));
    // 最後に使ったセッションを開く。
    if let Some(s) = core.sessions(1).first() {
        core.command(Command::OpenSession { id: s.id });
    }
    let r = event_loop(&mut term, core, &mut events, &mut app, draft.as_mut());
    let _ = execute!(io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    // 端末を戻してから数える (数え直すときに全区切りを読むので、画面を止めたままにしない)。
    r.map(|()| app.quit_notice(core.pending_segments()))
}

/// 外部のエディタを開く間だけ、端末を元に戻す。
fn edit_outside(term: &mut DefaultTerminal, app: &mut App, draft: &mut Draft) {
    let _ = execute!(io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    let result = draft.edit(app.input.text());
    *term = ratatui::init();
    let _ = execute!(io::stdout(), EnableBracketedPaste);
    let _ = term.clear();
    match result {
        // エディタで書いた本文は読み取りではないので、長い一度の入力の範囲をすべて捨てる (04 §5.2)。
        Ok(text) => app.input.set(&text),
        Err(e) => {
            let m = app
                .catalog
                .with(MessageKey::UiEditorFailed, &[("detail", &e.to_string())]);
            app.notices.push(m);
        }
    }
}

fn event_loop(
    term: &mut DefaultTerminal,
    core: &Core,
    events: &mut UnboundedReceiver<Event>,
    app: &mut App,
    mut draft: Option<&mut Draft>,
) -> io::Result<()> {
    let mut last_save = Instant::now();
    let mut idle = crate::app::IdleWatch::new(Instant::now());
    loop {
        // 下書きを 5 秒ごとに保存する (04 §3)。
        if last_save.elapsed() >= Duration::from_secs(5) {
            if let Some(d) = draft.as_deref_mut() {
                let _ = d.save(app.input.text());
            }
            last_save = Instant::now();
        }
        // イベントを受けて送る命令 (古い根の照会・処分の後の見本の求め直し) も、キーと同じに行う。
        let mut from_events = Vec::new();
        while let Ok(ev) = events.try_recv() {
            from_events.extend(app.on_event(ev));
        }
        if perform(term, core, app, draft.as_deref_mut(), from_events) {
            return Ok(());
        }
        // 入力が止まったら、想起を先に済ませてもらう (05 §4.5)。
        if idle.due(app.input.text(), Instant::now())
            && let Some(text) = app.idle_text()
        {
            core.command(Command::InputIdle { text });
            idle.sent();
        }
        term.draw(|f| render::draw(app, f))?;
        // トークンの受信から描画までを短く保つ (NFR-104 の 50 ms)。
        if event::poll(Duration::from_millis(16))? {
            // たまった分をまとめて読んでから処理する (貼り付けの見分けに使う。07 §2.1)。
            let mut keys: Vec<Key> = key_of(event::read()?).into_iter().collect();
            while event::poll(Duration::ZERO)? {
                keys.extend(key_of(event::read()?));
            }
            // キー入力は裏の処理を止める (04 §4、FR-301)。
            if !keys.is_empty() {
                core.touch();
            }
            fold_paste_burst(&mut keys);
            // 束は 1 回の読み取り (長い一度の入力の見分け、07 §2.1)。
            let actions = app.on_keys(keys);
            if perform(term, core, app, draft.as_deref_mut(), actions) {
                return Ok(());
            }
        }
    }
}

/// 画面の操作を行う。終了の操作なら `true`。
fn perform(
    term: &mut DefaultTerminal,
    core: &Core,
    app: &mut App,
    mut draft: Option<&mut Draft>,
    actions: Vec<Action>,
) -> bool {
    for a in actions {
        match a {
            Action::Command(c) => {
                // 送ったら下書きを消す。
                if matches!(c, Command::Send { .. })
                    && let Some(d) = draft.as_deref_mut()
                {
                    d.clear();
                }
                core.command(c);
            }
            Action::OpenEditor => match draft.as_deref_mut() {
                Some(d) => {
                    // 外部のエディタで書いている間は、裏の処理を出さない (06 §4)。
                    core.hold(true);
                    edit_outside(term, app, d);
                    core.hold(false);
                }
                None => {
                    let m = app
                        .catalog
                        .with(MessageKey::UiEditorFailed, &[("detail", "no state folder")]);
                    app.notices.push(m);
                }
            },
            Action::ListSessions => app.show_sessions(core.sessions(100)),
            Action::Quit => return true,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(s: &str) -> Vec<Key> {
        s.chars()
            .map(|c| match c {
                '\n' => Key::Enter { newline: false },
                c => Key::Char(c),
            })
            .collect()
    }

    #[test]
    fn enter_inside_a_paste_burst_becomes_a_newline() {
        let mut k = keys("一行目\nsecond\n");
        fold_paste_burst(&mut k);
        assert!(
            k.iter()
                .all(|k| !matches!(k, Key::Enter { newline: false }))
        );
        assert_eq!(
            k.iter()
                .filter(|k| matches!(k, Key::Enter { newline: true }))
                .count(),
            2
        );
    }

    #[test]
    fn a_typed_enter_still_sends() {
        // 1 回の読み取りに Enter だけ、または 1 文字と Enter (人の打鍵) は送信のまま。
        for s in ["\n", "a\n", "\n\n"] {
            let mut k = keys(s);
            let before = k.clone();
            fold_paste_burst(&mut k);
            assert_eq!(k, before, "{s:?}");
        }
    }
}
