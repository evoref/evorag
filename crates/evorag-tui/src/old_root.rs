//! 古い根の処分を先に求める画面 (04 §7.1 の「古い根の処分を先に求める」、07 §3 の `/forget`・`/delete`)。
//!
//! - `import-v04` で取り込んだ根で古い根が残っている間は、忘れるとセッションの削除の前に、古い根に値が残ることを
//!   示し、「古い根を消してから続ける」と「やめる」だけを選ばせる (残したまま続ける選択は出さない)。
//! - 古い根が見つからないときは、言い替えた確認をもう一度求め、確かめてから `missing_ok` で処分を送る。
//! - 取り込みの後に古い根が変わっていたときは、処分を断り、取り込み直しの案内を示す。
//! - 処分が済んだら、元の操作を続ける (忘れるは見本を求め直し、削除は削除の確認を開く)。

use evorag_types::MessageKey;
use evorag_types::api::{Command, Event, OldRootNotice, OldRootState, OldRootStatus};

use crate::app::{Action, App, Key, Mode};

/// 処分を求める問いの状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OldRootAsk {
    pub notice: OldRootNotice,
    /// 処分を送り、結果を待っている。
    pub disposing: bool,
}

impl OldRootAsk {
    pub fn new(notice: OldRootNotice) -> Self {
        Self {
            notice,
            disposing: false,
        }
    }
}

/// 処分の後に続ける操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OldRootThen {
    Forget,
    Delete,
}

impl App {
    /// 問いの本文の行 (忘れるの確認の画面の先頭と、削除の前の画面に出す)。
    pub fn old_root_lines(&self, ask: &OldRootAsk, then: OldRootThen) -> Vec<String> {
        let c = &self.catalog;
        let n = &ask.notice;
        let head = match then {
            OldRootThen::Forget => MessageKey::UiOldRootForgetHead,
            OldRootThen::Delete => MessageKey::UiOldRootDeleteHead,
        };
        let mut lines = vec![
            c.with(head, &[("path", &n.path)]),
            c.with(
                MessageKey::UiOldRootExcluded,
                &[("n", &n.excluded_turns.to_string())],
            ),
        ];
        lines.push(match n.status {
            OldRootStatus::Disposable => c.key(MessageKey::UiOldRootDisposable),
            OldRootStatus::Resume => c.key(MessageKey::UiOldRootResume),
            OldRootStatus::Missing => c.with(MessageKey::ResetAskOldMissing, &[("path", &n.path)]),
            OldRootStatus::Changed { changed } => c.with(
                MessageKey::ResetOldChanged,
                &[("path", &n.path), ("lines", &changed.to_string())],
            ),
        });
        // 読めない退避は、処分しても消えない (03 §10.2)。
        if let Some(line) = self
            .unreadable_backups_line(MessageKey::ResetAskUnreadableBackups, &n.unreadable_backups)
        {
            lines.push(line);
        }
        if ask.disposing {
            lines.push(c.key(MessageKey::UiOldRootDisposing));
        } else if matches!(n.status, OldRootStatus::Changed { .. }) {
            // 変わった古い根は処分しない (取り込みの後の会話を失わないため)。閉じることだけを選べる。
            lines.push(format!("  {}", c.key(MessageKey::UiOldRootChoiceClose)));
        } else {
            let go = match then {
                OldRootThen::Forget => MessageKey::UiOldRootChoiceForget,
                OldRootThen::Delete => MessageKey::UiOldRootChoiceDelete,
            };
            lines.push(format!("  {}", c.key(go)));
            lines.push(format!("  {}", c.key(MessageKey::UiOldRootChoiceCancel)));
        }
        lines
    }

    /// 読めない退避のパスと件数の行 (無ければ `None`)。
    fn unreadable_backups_line(&self, key: MessageKey, paths: &[String]) -> Option<String> {
        (!paths.is_empty()).then(|| {
            self.catalog.with(
                key,
                &[
                    ("count", &paths.len().to_string()),
                    ("paths", &paths.join("; ")),
                ],
            )
        })
    }

    /// 削除の前の画面の本文。
    pub fn old_root_text(&self, ask: &OldRootAsk) -> String {
        self.old_root_lines(ask, OldRootThen::Delete).join("\n\n")
    }

    /// Enter: 処分を送る。見つからない古い根は、言い替えた確認を見た後なので `missing_ok` で送る。変わった古い根と、
    /// 送った後は何も送らない。
    pub(crate) fn old_root_enter(&mut self, ask: &mut OldRootAsk) -> Option<Action> {
        if ask.disposing {
            return None;
        }
        let missing_ok = match ask.notice.status {
            OldRootStatus::Disposable | OldRootStatus::Resume => false,
            OldRootStatus::Missing => true,
            OldRootStatus::Changed { changed } => {
                let m = self.catalog.with(
                    MessageKey::ResetOldChanged,
                    &[("path", &ask.notice.path), ("lines", &changed.to_string())],
                );
                self.notice(m);
                return None;
            }
        };
        ask.disposing = true;
        Some(Action::Command(Command::DisposeOldRoot { missing_ok }))
    }

    /// 削除の前の画面のキー。Enter と Esc だけを受ける。
    pub(crate) fn on_old_root_key(&mut self, key: Key) -> Vec<Action> {
        let Mode::ConfirmDeleteOldRoot(mut ask) = self.mode.clone() else {
            return Vec::new();
        };
        match key {
            Key::Esc => {
                self.mode = Mode::Chat;
                if ask.disposing {
                    let m = self.catalog.key(MessageKey::UiOldRootContinues);
                    self.notice(m);
                }
                Vec::new()
            }
            Key::Enter { newline: false } => {
                let out = self.old_root_enter(&mut ask).into_iter().collect();
                self.mode = Mode::ConfirmDeleteOldRoot(ask);
                out
            }
            _ => Vec::new(),
        }
    }

    /// 古い根の状態が届いた (照会の答え・処分を断った答え)。`/delete` の前の照会なら、削除の確認か処分の問いを
    /// 開く。開いている問いは、新しい状態で問い直す (見つからない・変わっていた)。
    fn old_root_state(&mut self, state: &OldRootState) {
        let kept = match state {
            OldRootState::Kept(n) => Some(n.clone()),
            OldRootState::NotImported | OldRootState::Disposed => None,
        };
        if std::mem::take(&mut self.delete_check) {
            if self.session.is_some() && matches!(self.mode, Mode::Chat | Mode::Panel { .. }) {
                self.mode = match kept {
                    Some(n) => Mode::ConfirmDeleteOldRoot(OldRootAsk::new(n)),
                    None => Mode::ConfirmDelete,
                };
            }
            return;
        }
        match &mut self.mode {
            Mode::ConfirmForget(f) => {
                let had = f.old_root.is_some();
                f.old_root = kept.map(OldRootAsk::new);
                if had && f.old_root.is_none() {
                    // もう残っていない: 見本を求め直してから忘れる。
                    f.preview = None;
                    let ask = f.preview_command();
                    self.outbox.push(ask);
                }
            }
            Mode::ConfirmDeleteOldRoot(ask) => match kept {
                Some(n) => *ask = OldRootAsk::new(n),
                None => {
                    if self.session.is_some() {
                        self.mode = Mode::ConfirmDelete;
                    } else {
                        self.mode = Mode::Chat;
                    }
                }
            },
            _ => {}
        }
    }

    /// 古い根の照会・処分の結果のイベント。扱ったら `true`。
    pub(crate) fn on_old_root_event(&mut self, ev: &Event) -> bool {
        match ev {
            Event::OldRootInfo { state } => self.old_root_state(state),
            Event::OldRootRejected { error, state } => {
                let m = self.catalog.message(error);
                self.notice(m);
                self.old_root_state(state);
            }
            Event::OldRootDisposed {
                backups,
                unreadable,
            } => {
                let m = self.catalog.with(
                    MessageKey::UiOldRootDisposed,
                    &[("n", &backups.to_string())],
                );
                self.notice(m);
                if let Some(m) =
                    self.unreadable_backups_line(MessageKey::ResetUnreadableBackups, unreadable)
                {
                    self.notice(m);
                }
                // 処分を待っていた画面なら、元の操作を続ける。
                match &mut self.mode {
                    Mode::ConfirmForget(f) if f.old_root.is_some() => {
                        f.old_root = None;
                        f.preview = None;
                        let ask = f.preview_command();
                        self.outbox.push(ask);
                        let m = self.catalog.key(MessageKey::UiOldRootThenForget);
                        self.notice(m);
                    }
                    Mode::ConfirmDeleteOldRoot(_) => {
                        self.mode = if self.session.is_some() {
                            Mode::ConfirmDelete
                        } else {
                            Mode::Chat
                        };
                    }
                    _ => {}
                }
            }
            _ => return false,
        }
        true
    }
}
