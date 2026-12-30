//! The engine's side of a shell's own text field (the browser's, docs/developers/WEB-PHASE-2.md §3):
//! the text target the field mirrors ([`App::text_focus`]), what is typed there
//! ([`InputEvent::Edit`], a path of its own, not a paste's) and the shell's buttons
//! ([`ShellCommand`]). The terminal has no such field: natively only the tests come here.
//!
//! [`InputEvent::Edit`]: crate::input::InputEvent::Edit

mod edit;
mod focused;
mod key_bar;
mod kinds;
mod line;
mod paste;

use focused::Focused;
use zeroize::Zeroizing;

use super::{App, KeyFrom};
use crate::action::{Action, Pane};
use crate::input::{KeyCode, KeyEvent, KeyModifiers, ShellCommand};
use crate::lineedit::LineEdit;
use crate::manage::NewPopup;
use crate::modal::Modal;
use crate::ui::hit::InputTarget;

pub(super) use focused::{LineTarget, Target};
pub use kinds::{EnterHint, LineKind, SecretKind, TextFocus, TextKind, TextPlace};
pub(super) use paste::PasteTarget;

impl App {
    /// The text target that what is typed goes to now, for a shell with a text field of
    /// its own to mirror. In a popup its text field in focus, or `None` when it has none
    /// in focus or none at all; `None` while the help or the picture viewer is open
    /// (they cover the composer); else the room filter with the room list, and the
    /// composer with the composer and with the messages (not focused then).
    pub fn text_focus(&self) -> Option<TextFocus> {
        Some(match self.focused_text()? {
            Focused::Composer {
                focused,
                submit_enabled,
            } => TextFocus {
                kind: TextKind::Composer,
                label: if self.thread_open() {
                    "Thread reply"
                } else {
                    "Message"
                },
                text: Zeroizing::new(self.composer.text().to_owned()),
                cursor: self.composer.cursor(),
                submit: "Send",
                submit_enabled,
                enter: EnterHint::Send,
                focused,
                auto_focus: false,
                one_row: false,
                place: TextPlace::Other,
            },
            Focused::Line {
                target,
                field,
                kind,
                label,
                submit,
                submit_enabled,
                enter,
            } => TextFocus {
                // Never a plain line, should one not say what it holds.
                kind: if field.is_secret() && matches!(kind, TextKind::Line(_)) {
                    TextKind::PASSPHRASE
                } else {
                    kind
                },
                label,
                text: Zeroizing::new(field.as_str().to_owned()),
                cursor: field.cursor(),
                submit,
                submit_enabled,
                enter,
                focused: true,
                auto_focus: matches!(
                    target,
                    LineTarget::Input(
                        InputTarget::PaletteQuery
                            | InputTarget::SearchQuery
                            | InputTarget::GlobalSearchQuery
                            | InputTarget::InfoEdit(_)
                            | InputTarget::DownloadDir
                            | InputTarget::NewField(NewPopup::MESSAGE)
                    )
                ) || (target == LineTarget::RoomFilter && self.sidebar.filter_active),
                one_row: field.is_message(),
                place: match target {
                    LineTarget::RoomFilter if !self.sidebar.typing_in_filter() => {
                        TextPlace::RoomList
                    }
                    LineTarget::RoomFilter => TextPlace::RoomFilter,
                    LineTarget::Input(InputTarget::EmojiQuery) => TextPlace::EmojiSearch,
                    LineTarget::Input(_) => TextPlace::Other,
                },
            },
        })
    }

    /// Whether a text field currently accepts typing, without cloning any field text
    /// (including secrets).
    pub(super) fn has_text_focus(&self) -> bool {
        self.focused_text().is_some()
    }

    /// Whether the room filter was explicitly activated for typing (as opposed to
    /// passively browsing the room list).
    pub fn room_filter_active(&self) -> bool {
        self.sidebar.filter_active
    }

    /// Clears active room-filter focus when the shell's native text control loses DOM
    /// focus (e.g. the user hides the soft keyboard or opens a non-text overlay),
    /// returning `true` if the flag changed.
    pub fn clear_room_filter_active(&mut self) -> bool {
        std::mem::replace(&mut self.sidebar.filter_active, false)
    }

    /// Whether the text target in focus holds exactly `text`, without copying any field's
    /// text (a secret's included). A shell uses it to tell an `input` that changes nothing
    /// (a composition that ends after the field lost the focus) from one that does.
    pub fn active_text_matches(&self, text: &str) -> bool {
        match self.focused_text() {
            Some(Focused::Composer { .. }) => self.composer.text() == text,
            Some(Focused::Line { field, .. }) => field.as_str() == text,
            None => false,
        }
    }

    /// Whether an edit to `text` changes anything: there is a text target, and it holds another text.
    pub(super) fn is_changed_by(&self, text: &str) -> bool {
        self.focused_text().is_some() && !self.active_text_matches(text)
    }

    /// Whether `text` has more than one character in a row that the text target in focus does
    /// not have there: a word that came as one. Copies no field's text either.
    pub(super) fn brings_several_characters(&self, text: &str) -> bool {
        let held = match self.focused_text() {
            Some(Focused::Composer { .. }) => self.composer.text(),
            Some(Focused::Line { field, .. }) => field.as_str(),
            None => "",
        };
        let same = |(a, b): &(char, char)| a == b;
        let bytes = |(c, _): (char, char)| c.len_utf8();
        let begin = held.chars().zip(text.chars());
        let begin = begin.take_while(same).map(bytes).sum::<usize>();
        let held = held.get(begin..).unwrap_or_default();
        let text = text.get(begin..).unwrap_or_default();
        let end = held.chars().rev().zip(text.chars().rev());
        let end = end.take_while(same).map(bytes).sum::<usize>();
        let new = text.get(..text.len() - end).unwrap_or_default();
        new.chars().nth(1).is_some()
    }

    /// Whether the text target in focus holds exactly `text` with its caret at byte offset
    /// `cursor`, without copying any field's text (a secret's included). A shell uses it to
    /// skip redundant `selectionchange` round-trips when the caret did not move.
    pub fn active_text_and_cursor_matches(&self, text: &str, cursor: usize) -> bool {
        match self.focused_text() {
            Some(Focused::Composer { .. }) => {
                self.composer.text() == text && self.composer.cursor() == cursor
            }
            Some(Focused::Line { field, .. }) => field.as_str() == text && field.cursor() == cursor,
            None => false,
        }
    }

    /// Whether the composer itself has something to send right now (draft text or waiting
    /// files when not editing, in an open room, and not blocked by an active or saving
    /// recording).
    pub fn composer_submit_enabled(&self) -> bool {
        if self.room().is_none() || self.recording_here().is_some() {
            return false;
        }
        let has_files = !matches!(self.compose_mode, super::ComposeMode::Edit(_))
            && !self.attachments().is_empty();
        !self.composer.text().trim().is_empty() || has_files
    }

    /// Whether the phone Send block beside the message box can submit right now (no
    /// overlay covers the composer, a room chat is open, and the composer can submit).
    pub fn composer_send_available(&self) -> bool {
        self.modal.is_none()
            && !self.help_open
            && !self.images.viewer_open()
            && !self.video_open()
            && !self.chat_closed()
            && self.composer_submit_enabled()
    }

    /// Submit label and enabled state for the currently focused text target (`"Send"`,
    /// `"Run"`, `"Log in"`, …), without cloning any draft or secret text. Used by
    /// `ShellCommand::Submit` and `#field-send`.
    pub(crate) fn text_submit(&self) -> Option<(&'static str, bool)> {
        Some(match self.focused_text()? {
            Focused::Composer { submit_enabled, .. } => ("Send", submit_enabled),
            Focused::Line {
                submit,
                submit_enabled,
                ..
            } => (submit, submit_enabled),
        })
    }

    /// Whether the active text target's Submit action would do something now.
    pub fn text_submit_enabled(&self) -> bool {
        self.text_submit().is_some_and(|(_, enabled)| enabled)
    }

    /// The text field that takes what is typed, with what it is called (a popup may have
    /// several in one place, one after the other). `None` where a character is a shortcut.
    pub(super) fn field_in_focus(&self) -> Option<(Target, &'static str)> {
        Some(match self.focused_text()? {
            Focused::Composer { focused: true, .. } => (
                Target::Composer { focused: true },
                if self.thread_open() {
                    "Thread reply"
                } else {
                    "Message"
                },
            ),
            Focused::Composer { focused: false, .. } => return None,
            Focused::Line { target, label, .. } => (Target::Line(target), label),
        })
    }

    /// Something is typed and neither sent nor cleared yet: in the message box (also with a
    /// window over it, or while the messages have the keys), or in the field that takes what is
    /// typed. No window opens over it by itself, however long the pause: the next word is
    /// thought about, or the key's next group looked for on paper.
    pub(super) fn something_typed(&self) -> bool {
        !self.composer.is_empty()
            || matches!(self.focused_text(), Some(Focused::Line { field, .. }) if !field.is_empty())
            // (Also while a button of the window has the focus.)
            || match &self.modal {
                Some(Modal::Recovery(form)) => !form.key.is_empty(),
                Some(Modal::Verify(popup)) => popup
                    .password
                    .as_ref()
                    .is_some_and(|typed| !typed.is_empty()),
                Some(Modal::UserInfo(popup)) => popup
                    .on_top.reason()
                    .is_some_and(|prompt| !prompt.reason.is_empty()),
                _ => false,
            }
    }

    /// Whether a composer completion popup (mention, emoji, or slash command) is open
    /// and should receive `Enter` directly even on coarse pointers.
    pub fn completion_open(&self) -> bool {
        self.modal.is_none()
            && !self.help_open
            && !self.images.viewer_open()
            && !self.video_open()
            && self.focus == Pane::Composer
            && self.complete.active.is_some()
    }

    /// Grid cell rectangle `(x, y, width, height)` of the currently focused text target
    /// from the last drawn frame, so a touch shell can position its invisible native
    /// `<textarea>` / `<input>` directly over the focused text cells.
    pub fn text_focus_rect(&self) -> Option<(u16, u16, u16, u16)> {
        let rect = match self.text_target()? {
            Target::Composer { .. } => self
                .hits
                .rect_of(crate::ui::hit::HitId::ComposerText)
                .or_else(|| {
                    self.hits
                        .rect_of(crate::ui::hit::HitId::Pane(Pane::Composer))
                })?,
            Target::Line(LineTarget::RoomFilter) => {
                self.hits.rect_of(crate::ui::hit::HitId::RoomFilter)?
            }
            Target::Line(LineTarget::Input(target)) => {
                self.hits.rect_of(crate::ui::hit::HitId::Input(target))?
            }
        };
        Some((rect.x, rect.y, rect.width, rect.height))
    }

    /// First visible wrapped row of the composer from the last drawn frame; of the message
    /// that is begun while its chat is being made, the line with the caret.
    pub fn composer_first_row(&self) -> usize {
        if let Some(message) = self.message_begun() {
            return message[..message.cursor()].matches('\n').count();
        }
        self.composer_view.first_row
    }

    /// The message being typed while its chat is made, if that is what is typed now.
    pub(super) fn message_begun(&self) -> Option<&LineEdit> {
        match &self.modal {
            Some(Modal::New(popup)) if popup.takes_message() => Some(&popup.message),
            _ => None,
        }
    }

    /// What is in the composer now: for the browser's stopped page, which offers to copy
    /// it (a draft is stored only after a pause in typing). A message begun in the "New chat"
    /// window goes before it: that one is stored nowhere, and the draft behind the window is.
    pub fn composer_text(&self) -> &str {
        match &self.modal {
            Some(Modal::New(popup)) if popup.message_written() => popup.message.as_str(),
            _ => self.composer.text(),
        }
    }

    /// Tells the engine whether the browser reports a coarse primary pointer (phone/tablet):
    /// the video player's cap and what it downloads of one file go by it. Separate from [`Self::set_key_bar`] so forcing the key bar on desktop does not
    /// add phone-only menu items such as Paste.
    pub fn set_coarse_pointer(&mut self, coarse: bool) {
        self.coarse_pointer = coarse;
    }

    /// Whether `(col, row)` sits on the phone Send block beside the message box (and no
    /// overlay covers it).
    pub fn is_composer_send_hit(&self, col: u16, row: u16) -> bool {
        self.modal.is_none()
            && !self.help_open
            && !self.images.viewer_open()
            && !self.video_open()
            && self.hits.at_rect(col, row).map(|(_, id)| id)
                == Some(crate::ui::hit::HitId::ComposerSend)
    }

    /// Whether `(col, row)` sits on the browser-only `"Paste text"` row of a password or
    /// recovery popup, so a touch shell can preserve keyboard focus instead of blurring.
    pub fn is_paste_text_hit(&self, col: u16, row: u16) -> bool {
        self.hits.at_rect(col, row).map(|(_, id)| id) == Some(crate::ui::hit::HitId::PasteText)
    }

    /// Whether `(col, row)` sits on a text input or the composer pane, so a touch shell
    /// can focus its native text field synchronously inside the tap gesture.
    pub fn is_text_hit(&self, col: u16, row: u16) -> bool {
        let hit = self.hits.at_rect(col, row).map(|(_, id)| id);
        if matches!(
            hit,
            Some(
                crate::ui::hit::HitId::ComposerText
                    | crate::ui::hit::HitId::Pane(Pane::Composer)
                    | crate::ui::hit::HitId::RoomFilter
                    | crate::ui::hit::HitId::Input(_)
                    | crate::ui::hit::HitId::InputLabel(_)
                    | crate::ui::hit::HitId::Field(_)
            )
        ) {
            return true;
        }
        matches!(
            (hit, &self.modal),
            (
                Some(crate::ui::hit::HitId::PollFormSlot(slot_idx)),
                Some(Modal::PollForm(form)),
            ) if form.slots().get(slot_idx) == Some(&crate::modal::PollFormSlot::AddAnswer)
        )
    }

    /// One of the shell's own buttons; each goes the way of an action or key there is.
    pub(super) fn on_shell(&mut self, command: ShellCommand) {
        match command {
            // (The Enter of an on-screen keyboard. The chat is not there to send it to.)
            ShellCommand::Submit if self.message_begun().is_some() => {
                self.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            }
            ShellCommand::Submit => {
                if !self.text_submit().is_some_and(|(_, enabled)| enabled) {
                    return;
                }
                match self.text_target() {
                    None => {}
                    Some(Target::Composer { .. }) => self.perform(Action::Send),
                    // The action the room list's Enter is bound to by default, so that the
                    // button does what it says (Open) however Enter is bound.
                    Some(Target::Line(LineTarget::RoomFilter)) => self.perform(Action::SidebarOpen),
                    // A popup's own Enter.
                    Some(Target::Line(LineTarget::Input(_))) => {
                        self.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                    }
                }
            }
            ShellCommand::FocusText => match self.text_target() {
                Some(Target::Composer { focused: false }) => {
                    self.perform(Action::Focus(Pane::Composer));
                }
                Some(Target::Line(LineTarget::RoomFilter)) => {
                    self.sidebar.filter_active = true;
                }
                _ => {}
            },
            ShellCommand::Palette => self.perform(Action::OpenPalette),
            ShellCommand::RecordVoice => self.perform(Action::RecordVoice),
            ShellCommand::Paste => {
                self.request_clipboard_paste();
            }
            ShellCommand::SendComposer => {
                if self.composer_send_available() {
                    self.perform(Action::Send);
                }
            }
            ShellCommand::Enter => self.on_key_from(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                KeyFrom::BarEnter,
            ),
            ShellCommand::ViewerStep(older) => {
                if self.viewer_interactive() {
                    self.step_viewer(older);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
