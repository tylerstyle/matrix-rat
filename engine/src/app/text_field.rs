//! The engine's side of a shell's own text field (the browser's, docs/developers/WEB-PHASE-2.md §3):
//! the text target the field mirrors ([`App::text_focus`]), what is typed there
//! ([`InputEvent::Edit`], a path of its own, not a paste's) and the shell's buttons
//! ([`ShellCommand`]). The terminal has no such field: natively only the tests come here.
//!
//! [`InputEvent::Edit`]: crate::input::InputEvent::Edit

use std::fmt;

use zeroize::Zeroizing;

use super::thread_list;
use super::{App, KeyFrom};
use crate::action::{Action, Pane};
use crate::composer::clean_raw;
use crate::devices::{KeysStage, SessionStage};
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers, ShellCommand};
use crate::lineedit::{EditOutcome, LineEdit};
use crate::manage::{NewPopup, RoomSetting, SettingSubview, Stage as NewStage};
use crate::modal::{Modal, PollFormSlot, ReasonConfirmKind, ReportForm};
use crate::palette::Pick;
use crate::people::OwnProfilePopup;
use crate::saved::{RemindForm, Stage as SavedStage};
use crate::time::Instant;
use crate::ui::hit::{HitId, InputTarget};

/// The text target a shell's own text field mirrors: what it holds, where its caret
/// is, and what it is for. From [`App::text_focus`]; compared with what the field shows
/// after each event, so equal values mean nothing to write.
#[derive(Clone, PartialEq, Eq)]
pub struct TextFocus {
    kind: TextKind,
    label: &'static str,
    /// Wiped when dropped: it may be a password, a passphrase or the recovery key, and
    /// is a copy of the text the field keeps (and wipes) itself.
    text: Zeroizing<String>,
    cursor: usize,
    submit: &'static str,
    submit_enabled: bool,
    enter: EnterHint,
    focused: bool,
    auto_focus: bool,
    one_row: bool,
    place: TextPlace,
}

/// The text targets that a shell with a field of its own treats in another way than the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextPlace {
    /// The room list, whose filter takes what is typed, but has no text and was not opened to
    /// type into: the keys are mostly for the list.
    RoomList,
    /// The filter over the room list, with text or opened to type into.
    RoomFilter,
    /// What the emoji picker looks for. A shell that draws the picker itself has a field of
    /// its own there.
    EmojiSearch,
    /// The message box, or any other field.
    Other,
}

impl TextFocus {
    pub fn kind(&self) -> TextKind {
        self.kind
    }

    /// What the target is called (a placeholder, a label for screen readers).
    pub fn label(&self) -> &'static str {
        self.label
    }

    /// The whole text, as the target holds it.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The caret: a byte offset into [`Self::text`], on a grapheme boundary.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// The label of the shell's submit button (Send, Log in, Next, …): what
    /// [`ShellCommand::Submit`] does here.
    pub fn submit_label(&self) -> &'static str {
        self.submit
    }

    /// Whether [`ShellCommand::Submit`] currently does something for this target. When
    /// `false`, `mr.text_field=always`'s button is shown greyed out and ignores taps.
    pub fn submit_enabled(&self) -> bool {
        self.submit_enabled
    }

    /// What the Enter key of an on-screen keyboard says for the target.
    pub fn enter_hint(&self) -> EnterHint {
        self.enter
    }

    /// Whether the field takes what is typed. Not while the messages have the focus:
    /// the field shows the draft then, but a letter typed is not to reach the messages'
    /// one-key actions; a tap on the field sends [`ShellCommand::FocusText`] first.
    pub fn focused(&self) -> bool {
        self.focused
    }

    /// Whether opening or switching to this field should auto-focus the native text
    /// control (opening a mobile soft keyboard) without a direct tap on the field.
    pub fn auto_focus(&self) -> bool {
        self.auto_focus
    }

    /// Whether the text, line breaks and all, is shown in one row that scrolls sideways: a
    /// shell's field of several rows does not wrap it then.
    pub fn one_row(&self) -> bool {
        self.one_row
    }

    /// Which of the targets it is, as far as a shell treats them differently.
    pub fn place(&self) -> TextPlace {
        self.place
    }
}

/// Never prints the text, nor for a secret its length or caret.
impl fmt::Debug for TextFocus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = f.debug_struct("TextFocus");
        out.field("kind", &self.kind).field("label", &self.label);
        if matches!(self.kind, TextKind::Secret { .. }) {
            out.field("text", &format_args!("<redacted>"));
        } else {
            out.field("text", &format_args!("{} bytes", self.text.len()))
                .field("cursor", &self.cursor);
        }
        out.field("submit", &self.submit)
            .field("submit_enabled", &self.submit_enabled)
            .field("enter", &self.enter)
            .field("focused", &self.focused)
            .field("auto_focus", &self.auto_focus)
            .field("one_row", &self.one_row)
            .field("place", &self.place)
            .finish()
    }
}

/// What kind of plain one-line text a target takes, for shells that choose a native
/// input type, keyboard layout, autofill hint, or text correction mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineKind {
    /// A server or URL address (homeserver, room directory server).
    Url,
    /// A search, filter, or picker query.
    Search,
    /// A login username.
    Username,
    /// Natural-language text (topic, reason, poll).
    Prose,
    /// The name of a room, a person or a device. No keyboard is to correct it: it does so at
    /// Enter, which saves the name, and nobody sees the other word before.
    Name,
    /// A technical identifier, address, confirmation word, keyword, reminder time, or
    /// path/setting value.
    Identifier,
}

/// What kind of secret a target takes, so shells distinguish Matrix account passwords
/// (which may allow password-manager autofill) from one-off passphrases and recovery keys
/// (which suppress autofill).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecretKind {
    /// Matrix account password (login and UIA prompts: verify, sign out session, key setup;
    /// `autocomplete="current-password"`).
    LoginPassword,
    /// One-off secret such as a recovery key or key export/import passphrase.
    OneOffSecret,
}

/// What a text target takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextKind {
    /// The composer: a message, with line breaks (from the composer's menu on a phone). Also
    /// the message that is begun while its chat is being made: it goes on in the composer.
    Composer,
    /// One line of plain text.
    Line(LineKind),
    /// One line that is a password, a passphrase or the recovery key: for a field that
    /// does not suggest, correct or remember. `masked` when the popup shows it as dots
    /// (the recovery key is shown as typed).
    Secret { masked: bool, kind: SecretKind },
}

impl TextKind {
    /// The password of the Matrix account.
    pub const ACCOUNT_PASSWORD: Self = Self::Secret {
        masked: true,
        kind: SecretKind::LoginPassword,
    };
    /// A passphrase, for a file of keys.
    pub const PASSPHRASE: Self = Self::Secret {
        masked: true,
        kind: SecretKind::OneOffSecret,
    };
    /// The recovery key: shown as typed, and never to be taken for a password (a browser
    /// would offer to save it).
    pub const RECOVERY_KEY: Self = Self::Secret {
        masked: false,
        kind: SecretKind::OneOffSecret,
    };
}

impl From<LineKind> for TextKind {
    fn from(kind: LineKind) -> Self {
        Self::Line(kind)
    }
}

/// What the Enter key of an on-screen keyboard says for a target; named after the
/// values of HTML's `enterkeyhint`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnterHint {
    /// Enter keeps or saves what was typed.
    Done,
    /// Enter acts: opens, logs in, runs.
    Go,
    /// Enter moves on to the next field.
    Next,
    /// Enter searches.
    Search,
    /// Enter sends.
    Send,
}

/// A one-line text target: the room filter, or a popup's field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LineTarget {
    RoomFilter,
    Input(InputTarget),
}

/// Which text target is in focus, without what it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    /// The composer; `focused` as [`TextFocus::focused`].
    Composer {
        focused: bool,
    },
    Line(LineTarget),
}

/// Identifies the exact text target (modal + field + composer room/thread) active when an
/// asynchronous `OsRequest::ReadClipboard` was requested, so a late `readText()` answer
/// cannot paste a secret into another field after Tab, Esc, or navigation.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct PasteTarget {
    modal: Option<std::mem::Discriminant<Modal>>,
    target: Target,
    label: &'static str,
    room_id: Option<String>,
    thread_open: bool,
}

/// Hand-written: the room ID stays out of `Debug` output.
impl std::fmt::Debug for PasteTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PasteTarget")
            .field("has_modal", &self.modal.is_some())
            .field("target", &self.target)
            .field("label", &self.label)
            .field("has_room", &self.room_id.is_some())
            .field("thread_open", &self.thread_open)
            .finish()
    }
}

impl PasteTarget {
    pub(super) fn is_composer(&self) -> bool {
        matches!(self.target, Target::Composer { .. })
    }

    /// Whether a paste of `text` puts nothing there: blank text only means something in a
    /// message.
    pub(super) fn pastes_nothing(&self, text: &str) -> bool {
        if self.is_composer() {
            text.is_empty()
        } else {
            text.trim().is_empty()
        }
    }

    pub(super) fn modal(&self) -> Option<std::mem::Discriminant<Modal>> {
        self.modal
    }
}

/// The text target in focus, as [`App::focused_text`] finds it.
enum Focused<'a> {
    Composer {
        focused: bool,
        submit_enabled: bool,
    },
    Line {
        target: LineTarget,
        field: &'a LineEdit,
        kind: TextKind,
        label: &'static str,
        submit: &'static str,
        submit_enabled: bool,
        enter: EnterHint,
    },
}

fn line<'a>(
    target: InputTarget,
    kind: impl Into<TextKind>,
    field: &'a LineEdit,
    label: &'static str,
    submit: &'static str,
    enter: EnterHint,
) -> Option<Focused<'a>> {
    line_when(target, kind, field, label, submit, true, enter)
}

fn line_when<'a>(
    target: InputTarget,
    kind: impl Into<TextKind>,
    field: &'a LineEdit,
    label: &'static str,
    submit: &'static str,
    submit_enabled: bool,
    enter: EnterHint,
) -> Option<Focused<'a>> {
    Some(Focused::Line {
        target: LineTarget::Input(target),
        field,
        kind: kind.into(),
        label,
        submit,
        submit_enabled,
        enter,
    })
}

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

    /// Whether a text target is currently focused and accepts pasted text (composer,
    /// one-line field, or secret field), without cloning any field text.
    pub(crate) fn text_paste_available(&self) -> bool {
        matches!(
            self.focused_text(),
            Some(Focused::Composer { focused: true, .. } | Focused::Line { .. })
        )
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

    /// Snapshot of the currently active text target for guarding asynchronous clipboard
    /// reads (`OsRequest::ReadClipboard`).
    pub(super) fn current_paste_target(&self) -> Option<PasteTarget> {
        let (target, label) = self.field_in_focus()?;
        let modal = self.modal.as_ref().map(std::mem::discriminant);
        let (room_id, thread_open) = if matches!(target, Target::Composer { .. }) {
            (self.room_id(), self.thread_open())
        } else {
            (None, false)
        };
        Some(PasteTarget {
            modal,
            target,
            label,
            room_id,
            thread_open,
        })
    }

    /// Records the active text target with a fresh request ID and pushes
    /// `OsRequest::ReadClipboard { id }`, evicting the oldest pending entry if the cap
    /// (`MAX_PENDING_PASTES`) is already full.
    pub(super) fn request_clipboard_paste(&mut self) {
        if let Some(target) = self.current_paste_target() {
            while self.pending_pastes.len() >= super::MAX_PENDING_PASTES {
                self.pending_pastes.pop_front();
            }
            let id = self.next_paste_id;
            self.next_paste_id = self.next_paste_id.wrapping_add(1).max(1);
            self.pending_pastes.push_back((id, target));
            self.os_requests
                .push(super::OsRequest::ReadClipboard { id });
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

    /// Enables or disables the engine-drawn phone key bar row (`☰ Esc Tab Ctrl Alt ↵ ← ↑ ↓ → Paste`).
    pub fn set_key_bar(&mut self, visible: bool) {
        if self.key_bar != visible {
            self.key_bar = visible;
            if !visible {
                self.key_bar_latch.clear_all();
            }
            self.dirty = true;
        }
    }

    /// Whether the engine-drawn phone key bar row is currently enabled.
    pub fn key_bar_visible(&self) -> bool {
        self.key_bar
    }

    /// Current `Ctrl`/`Alt` latch state of the engine-drawn key bar.
    pub fn key_bar_latch(&self) -> crate::keybar::ModifierLatch {
        self.key_bar_latch
    }

    /// Updates the `Ctrl`/`Alt` latch state of the engine-drawn key bar (e.g. after a
    /// keyboard or `beforeinput` event consumes a one-shot latch).
    pub fn set_key_bar_latch(&mut self, latch: crate::keybar::ModifierLatch) {
        if self.key_bar_latch != latch {
            self.key_bar_latch = latch;
            self.dirty = true;
        }
    }

    /// A tap on `key` of the key bar: the event it stands for, for [`Self::on_event`]. None
    /// for `Ctrl` and `Alt`, which wait for the next key, for any key just after the app
    /// took the text field away ([`Self::key_bar_rests`]), and for the second one of a double
    /// tap whose first one asked something ([`super::twice`]).
    pub fn press_bar_key(&mut self, key: crate::keybar::BarKey) -> Option<InputEvent> {
        if self.key_bar_rests() || self.is_second_tap(key) {
            return None;
        }
        self.dirty = true;
        let event = self.key_bar_latch.press_bar(key);
        self.note_bar_tap(key, matches!(event, Some(InputEvent::Key(_))));
        event
    }

    /// Handles a long-press (>= 450 ms) on `Ctrl` or `Alt` on the key bar: locks the
    /// modifier across keys and shows a reminder toast when entering the locked state.
    pub fn long_press_bar_key(&mut self, key: crate::keybar::BarKey) {
        use crate::keybar::BarKey;
        if !self.key_bar_rests() && self.key_bar_latch.long_press_bar(key) {
            let note = match key {
                BarKey::Ctrl => "Ctrl is locked: tap Ctrl to release",
                BarKey::Alt => "Alt is locked: tap Alt to release",
                BarKey::Paste
                | BarKey::Esc
                | BarKey::Tab
                | BarKey::Enter
                | BarKey::Left
                | BarKey::Up
                | BarKey::Down
                | BarKey::Right
                | BarKey::Palette
                | BarKey::Record => return,
            };
            self.show_toast(note);
            self.dirty = true;
        }
    }

    /// Returns the key-bar button at grid cell `(col, row)`, if any.
    pub fn key_bar_hit(&self, col: u16, row: u16) -> Option<crate::keybar::BarKey> {
        if let Some((_, crate::ui::hit::HitId::KeyBar(key))) = self.hits.at_rect(col, row) {
            Some(key)
        } else {
            None
        }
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

    /// Where a typed key would go, with what the shell shows for it. A popup's field
    /// counts where its keys type (a paste into some popups moves the focus to their
    /// field first, which typing does not).
    fn focused_text(&self) -> Option<Focused<'_>> {
        use EnterHint::{Done, Go, Next, Search, Send};
        use InputTarget as T;
        use LineKind as K;
        let Some(modal) = &self.modal else {
            // The help, picture viewer, and video overlay cover the composer: nothing is
            // typed where it cannot be seen (as with a paste).
            if self.help_open || self.images.viewer_open() || self.video_open() {
                return None;
            }
            return Some(match self.focus {
                Pane::Sidebar => Focused::Line {
                    target: LineTarget::RoomFilter,
                    field: &self.sidebar.filter,
                    kind: K::Search.into(),
                    label: "Filter rooms",
                    submit: "Open",
                    submit_enabled: self.cursor_room().is_some(),
                    enter: Go,
                },
                Pane::Composer | Pane::Timeline => Focused::Composer {
                    focused: self.focus == Pane::Composer,
                    submit_enabled: self.composer_submit_enabled(),
                },
            });
        };
        match modal {
            Modal::Login(form) => {
                if let Some(digits) = form.code.as_ref().and_then(|code| code.digits()) {
                    return line(
                        T::Devices(0),
                        K::Identifier,
                        &digits.field,
                        "Digits",
                        "Send",
                        Go,
                    );
                }
                if form.busy.is_some() {
                    return None;
                }
                let slot = form.focus;
                let field = form.field_at(slot)?;
                match slot {
                    0 => line(T::Login(slot), K::Url, field, "Homeserver", "Next", Next),
                    1 => line(T::Login(slot), K::Username, field, "Username", "Next", Next),
                    _ => line(
                        T::Login(slot),
                        TextKind::ACCOUNT_PASSWORD,
                        field,
                        "Password",
                        "Log in",
                        Go,
                    ),
                }
            }
            Modal::Recovery(form) => {
                if form.busy {
                    return None;
                }
                line(
                    T::Recovery,
                    TextKind::RECOVERY_KEY,
                    &form.key,
                    "Recovery key",
                    "Unlock",
                    Go,
                )
            }
            Modal::Settings(menu) => {
                let field = menu.editing.as_ref()?;
                line(
                    T::DownloadDir,
                    K::Identifier,
                    field,
                    menu.current().label(),
                    "Save",
                    Done,
                )
            }
            Modal::Emoji(picker) => {
                if self.platform.is_browser() {
                    return None;
                }
                line_when(
                    T::EmojiQuery,
                    K::Search,
                    &picker.query,
                    "Find emoji",
                    "Pick",
                    picker.selected().is_some(),
                    Done,
                )
            }
            Modal::Palette(palette) => {
                let query = &palette.query;
                let enabled = !palette.filtered.is_empty();
                // As a room or space picker, it is called what its title says and its
                // button does what its footer's Enter does.
                let Some(pick) = &palette.pick else {
                    return line_when(
                        T::PaletteQuery,
                        K::Search,
                        query,
                        "Find a command",
                        "Run",
                        enabled,
                        Go,
                    );
                };
                let (title, ..) = pick.texts();
                match pick {
                    Pick::Forward(_) => line_when(
                        T::PaletteQuery,
                        K::Search,
                        query,
                        title,
                        "Forward",
                        enabled,
                        Send,
                    ),
                    Pick::IntoSpace { .. } | Pick::ToSpace { .. } => line_when(
                        T::PaletteQuery,
                        K::Search,
                        query,
                        title,
                        "Add",
                        enabled,
                        Done,
                    ),
                }
            }
            Modal::Search(bar) => line_when(
                T::SearchQuery,
                K::Search,
                &bar.query,
                "Find in room",
                "Find",
                !bar.query.trim().is_empty(),
                Search,
            ),
            Modal::GlobalSearch(search) => {
                let label = "Search messages";
                if search.hits.is_empty() {
                    line_when(
                        T::GlobalSearchQuery,
                        K::Search,
                        &search.query,
                        label,
                        "Search",
                        search.pending_at.is_some(),
                        Search,
                    )
                } else {
                    line_when(
                        T::GlobalSearchQuery,
                        K::Search,
                        &search.query,
                        label,
                        "Open",
                        true,
                        Go,
                    )
                }
            }
            Modal::Verify(popup) => {
                if !(popup.field_focused && popup.has_field(&self.verify)) {
                    return None;
                }
                let field = popup.password.as_ref()?;
                line(
                    T::VerifyPassword,
                    TextKind::ACCOUNT_PASSWORD,
                    field,
                    "Password",
                    "Set up",
                    Go,
                )
            }
            Modal::New(popup) => {
                // It is called as the message box is, where what is typed goes on once the
                // chat is open. Nothing is sent from here.
                if popup.takes_message() {
                    return line_when(
                        T::NewField(NewPopup::MESSAGE),
                        TextKind::Composer,
                        &popup.message,
                        "Message",
                        "Send",
                        false,
                        Send,
                    );
                }
                if popup.busy.is_some() {
                    return None;
                }
                let slot = popup.focus;
                let field = popup.field_at(slot)?;
                let target = T::NewField(slot);
                match popup.stage {
                    // Enter on a person picked from the search: their profile (a chat
                    // starts from there), or their ID into the field.
                    NewStage::Direct
                        if popup.user_selected.is_some() && !popup.message_written() =>
                    {
                        line(target, K::Identifier, field, "User ID", "Open profile", Go)
                    }
                    NewStage::Direct | NewStage::Invite if popup.user_selected.is_some() => {
                        line(target, K::Identifier, field, "User ID", "Pick", Done)
                    }
                    NewStage::Direct => {
                        line(target, K::Identifier, field, "User ID", "Start chat", Go)
                    }
                    NewStage::Invite => line(target, K::Identifier, field, "User ID", "Invite", Go),
                    NewStage::Browse => {
                        let (line_kind, label) = if slot == NewPopup::DIR_SERVER {
                            (K::Url, "Server")
                        } else {
                            (K::Search, "Search")
                        };
                        // An address: Enter shows what it names. Otherwise Enter searches
                        // until there is something to preview (and does nothing while a
                        // search is already in flight with no results).
                        if let Some(address) = popup.dir_address() {
                            let submit = match address {
                                crate::manage::BrowseTarget::Room { .. } => "Preview",
                                crate::manage::BrowseTarget::Person(_) => "Open profile",
                            };
                            line(target, line_kind, field, label, submit, Go)
                        } else if self.dir_search_debounce.is_some() || popup.dir_results.is_empty()
                        {
                            let enabled =
                                self.dir_search_debounce.is_some() || !popup.dir_searching;
                            line_when(target, line_kind, field, label, "Search", enabled, Search)
                        } else {
                            line_when(target, line_kind, field, label, "Preview", true, Go)
                        }
                    }
                    // Enter in these fields steps to the next slot (the knock's
                    // reason: to the first button); only a button submits.
                    NewStage::Preview => line(target, K::Prose, field, "Reason", "Next", Next),
                    NewStage::Create | NewStage::CreateSpace => {
                        let (line_kind, label) = match slot {
                            NewPopup::NAME => (K::Name, "Name"),
                            NewPopup::TOPIC => (K::Prose, "Topic"),
                            _ => (K::Identifier, "Address"),
                        };
                        line(target, line_kind, field, label, "Next", Next)
                    }
                    NewStage::Choose => None,
                }
            }
            Modal::RoomInfo(info) => {
                if let Some(view) = info.on_top.page() {
                    if info.busy.is_some() {
                        return None;
                    }
                    return match view {
                        SettingSubview::EncryptConfirm {
                            confirm, focus: 0, ..
                        } => line(
                            T::RoomSettingEncrypt,
                            K::Identifier,
                            confirm,
                            "Type ENCRYPT",
                            "Turn on",
                            Go,
                        ),
                        // In the browser the field is the file picker's: nothing to type.
                        SettingSubview::Picture { path, focus: 0, .. }
                            if !self.platform.is_browser() =>
                        {
                            line(
                                T::RoomSettingAvatar,
                                K::Identifier,
                                path,
                                "Image path",
                                "Set picture",
                                Done,
                            )
                        }
                        SettingSubview::Addresses {
                            input, focus: 0, ..
                        } if info.setting_editable(RoomSetting::Addresses) => line(
                            T::RoomSettingAlias,
                            K::Identifier,
                            input,
                            "Address",
                            "Create local",
                            Done,
                        ),
                        SettingSubview::EncryptConfirm { .. }
                        | SettingSubview::Picture { .. }
                        | SettingSubview::Addresses { .. }
                        | SettingSubview::JoinRule { .. }
                        | SettingSubview::JoinSpaces { .. }
                        | SettingSubview::GuestAccess { .. }
                        | SettingSubview::ListConfirm { .. }
                        | SettingSubview::History { .. }
                        | SettingSubview::Permissions { .. }
                        | SettingSubview::UpgradeConfirm { .. } => None,
                    };
                }
                if let Some(prompt) = info.on_top.reason() {
                    return line(T::BanReason, K::Prose, &prompt.reason, "Reason", "Ban", Go);
                }
                // The role chooser takes its keys; none of them type.
                if info.on_top.roles().is_some() {
                    return None;
                }
                if let Some((row, field)) = info.on_top.field() {
                    let is_text = row == crate::manage::InfoRow::Topic;
                    let kind = if is_text { K::Prose } else { K::Name };
                    return line(
                        T::InfoEdit(row),
                        kind,
                        field,
                        row.edit_label(),
                        "Save",
                        Done,
                    );
                }
                let has_members = info
                    .details
                    .as_ref()
                    .is_some_and(|d| !d.members.is_empty() || d.members_loading);
                let filter_shown = self.hits.rect_of(HitId::Overlay).is_none()
                    || self.hits.rect_of(HitId::Input(T::InfoFilter)).is_some();
                if info.busy.is_some() || !has_members || !filter_shown {
                    return None;
                }
                line_when(
                    T::InfoFilter,
                    K::Search,
                    &info.filter,
                    "Filter",
                    "Select",
                    !info.typing_blind() && info.current().is_some(),
                    Go,
                )
            }
            Modal::UserInfo(popup) => {
                if popup.busy.is_some() {
                    return None;
                }
                let prompt = popup.on_top.reason()?;
                line(T::BanReason, K::Prose, &prompt.reason, "Reason", "Ban", Go)
            }
            Modal::OwnProfile(form) => {
                if form.busy.is_some() {
                    return None;
                }
                match form.focus {
                    OwnProfilePopup::NAME_INPUT => line(
                        T::OwnProfileName,
                        K::Name,
                        &form.display_name,
                        "Display name",
                        "Save name",
                        Done,
                    ),
                    // In the browser the field is the file picker's: nothing to type.
                    OwnProfilePopup::AVATAR_PATH if !self.platform.is_browser() => line(
                        T::OwnProfileAvatar,
                        K::Identifier,
                        &form.avatar_path,
                        "Avatar file",
                        "Set avatar",
                        Done,
                    ),
                    _ => None,
                }
            }
            Modal::IgnoredUsers(popup) => line_when(
                T::IgnoredFilter,
                K::Search,
                &popup.filter,
                "Filter",
                "Unignore",
                popup.selected_user().is_some(),
                Go,
            ),
            // Its keys type only into the reason (a paste moves the focus there).
            Modal::Report(form) => {
                if form.focus != ReportForm::REASON {
                    return None;
                }
                line(
                    T::ReportReason,
                    K::Prose,
                    &form.reason,
                    "Reason",
                    "Report",
                    Send,
                )
            }
            // Likewise.
            Modal::ReasonConfirm(popup) => {
                if !popup.on_reason() {
                    return None;
                }
                let submit = match popup.kind {
                    ReasonConfirmKind::Redact { .. } => "Delete",
                    ReasonConfirmKind::Ban { .. } => "Ban",
                    ReasonConfirmKind::Kick { .. } => "Remove",
                    ReasonConfirmKind::Unban { .. } => "Unban",
                };
                line(
                    T::ReasonConfirm,
                    K::Prose,
                    &popup.reason,
                    "Reason",
                    submit,
                    Go,
                )
            }
            Modal::PollForm(form) => match form.current_slot() {
                PollFormSlot::Question => line(
                    T::PollQuestion,
                    K::Prose,
                    &form.question,
                    "Question",
                    "Next",
                    Next,
                ),
                PollFormSlot::Answer(i) => {
                    let field = form.answers.get(i)?;
                    if i + 1 < form.answers.len() {
                        line(T::PollAnswer(i), K::Prose, field, "Answer", "Next", Next)
                    } else if form.editing.is_some() {
                        line(T::PollAnswer(i), K::Prose, field, "Answer", "Save poll", Go)
                    } else {
                        line(
                            T::PollAnswer(i),
                            K::Prose,
                            field,
                            "Answer",
                            "Create poll",
                            Go,
                        )
                    }
                }
                PollFormSlot::AddAnswer
                | PollFormSlot::Kind
                | PollFormSlot::MaxSelections
                | PollFormSlot::Submit
                | PollFormSlot::Cancel => None,
            },
            Modal::Stickers(picker) => line_when(
                T::StickerFilter,
                K::Search,
                &picker.filter,
                "Filter",
                "Send",
                !picker.filtered.is_empty(),
                Send,
            ),
            Modal::Threads(popup) => line_when(
                T::ThreadsFilter,
                K::Search,
                &popup.filter,
                "Filter",
                "Open",
                popup.thread_at(popup.place.selected).is_some()
                    || (popup.place.selected == popup.shown.len()
                        && popup.load == crate::modal::ThreadsLoad::More
                        && popup.next.is_some()),
                Go,
            ),
            Modal::Keywords(popup) => line(
                T::Keyword,
                K::Identifier,
                &popup.input,
                "Keyword",
                "Add",
                Done,
            ),
            // Typing anywhere in the reminder form types a time.
            Modal::Saved(popup) => match &popup.stage {
                SavedStage::Remind(form) => line(
                    T::Reminder,
                    K::Identifier,
                    &form.input,
                    "Remind at",
                    "Set",
                    Done,
                ),
                SavedStage::List => None,
            },
            Modal::Sessions(popup) => match &popup.stage {
                SessionStage::Rename(rename) if rename.request.is_none() => {
                    line(T::Devices(0), K::Name, &rename.name, "Name", "Rename", Done)
                }
                SessionStage::SignOut(sign_out) if sign_out.typing() => {
                    let field = sign_out.password.as_ref()?;
                    line(
                        T::Devices(0),
                        TextKind::ACCOUNT_PASSWORD,
                        field,
                        "Password",
                        "Sign out",
                        Go,
                    )
                }
                SessionStage::Grant(grant) => {
                    let digits = grant.digits()?;
                    line(
                        T::Devices(0),
                        K::Identifier,
                        &digits.field,
                        "Digits",
                        "Send",
                        Go,
                    )
                }
                SessionStage::List | SessionStage::Rename(_) | SessionStage::SignOut(_) => None,
            },
            Modal::Keys(popup) => match &popup.stage {
                KeysStage::Export(form) if form.request.is_none() => {
                    let slot = form.focus;
                    let field = form.field(slot)?;
                    match slot {
                        0 => line(T::Devices(slot), K::Identifier, field, "File", "Next", Next),
                        1 => line(
                            T::Devices(slot),
                            TextKind::PASSPHRASE,
                            field,
                            "Passphrase",
                            "Next",
                            Next,
                        ),
                        _ => line(
                            T::Devices(slot),
                            TextKind::PASSPHRASE,
                            field,
                            "Once more",
                            "Export",
                            Go,
                        ),
                    }
                }
                KeysStage::Import(form) if form.request.is_none() => {
                    let slot = form.focus;
                    let field = form.field(slot)?;
                    match slot {
                        0 => line(T::Devices(slot), K::Identifier, field, "File", "Next", Next),
                        _ => line(
                            T::Devices(slot),
                            TextKind::PASSPHRASE,
                            field,
                            "Passphrase",
                            "Import",
                            Go,
                        ),
                    }
                }
                KeysStage::SetUp(form) => line(
                    T::Devices(0),
                    TextKind::ACCOUNT_PASSWORD,
                    form.password()?,
                    "Password",
                    "Continue",
                    Go,
                ),
                KeysStage::Key(shown) => match &shown.save {
                    Some(save) if save.request.is_none() && save.focus == 0 => {
                        line(T::Devices(0), K::Identifier, &save.path, "File", "Save", Go)
                    }
                    _ => None,
                },
                KeysStage::Catch(form) => line(
                    T::Devices(0),
                    TextKind::RECOVERY_KEY,
                    form.field()?,
                    "Recovery key",
                    "Continue",
                    Go,
                ),
                KeysStage::Status | KeysStage::Export(_) | KeysStage::Import(_) => None,
            },
            // No text field: a paste into them is ignored too.
            Modal::Menu(_)
            | Modal::QuickReact(_)
            | Modal::Keybinds(_)
            | Modal::PollVote(_)
            | Modal::Pinned(_)
            | Modal::Identities(_)
            | Modal::Details(_)
            | Modal::Doctor(_)
            | Modal::CrashNote(_)
            | Modal::Collect(_)
            | Modal::Gallery(_)
            | Modal::Toast(_) => None,
        }
    }

    fn text_target(&self) -> Option<Target> {
        Some(match self.focused_text()? {
            Focused::Composer { focused, .. } => Target::Composer { focused },
            Focused::Line { target, .. } => Target::Line(target),
        })
    }

    /// The text target in focus, and what it holds.
    pub(super) fn target_text(&self) -> Option<(Target, &str)> {
        Some(match self.focused_text()? {
            Focused::Composer { focused, .. } => {
                (Target::Composer { focused }, self.composer.text())
            }
            Focused::Line { target, field, .. } => (Target::Line(target), field.as_str()),
        })
    }

    /// An [`InputEvent::Edit`](crate::input::InputEvent::Edit): the whole text of the
    /// shell's field and its caret replace the text and cursor of the target in focus,
    /// as one edit of it. Not a paste: nothing is attached, and a line target's text is
    /// set, not inserted into. An edit that changes nothing does nothing. True if the
    /// composer's text changed: the caller then runs what typing runs after (the typing
    /// notice, the draft).
    pub(super) fn on_edit(&mut self, text: &str, cursor: usize) -> bool {
        let target = match self.text_target() {
            None => return false,
            Some(Target::Composer { .. }) => {
                let changed = self.edit_composer_text(text, cursor);
                if changed {
                    self.enter_let_go();
                }
                return changed;
            }
            Some(Target::Line(target)) => target,
        };
        let outcome = self.edit_line(target, text, cursor);
        if outcome.changed() {
            self.enter_let_go();
        }
        if outcome != EditOutcome::Ignored {
            self.dirty = true;
            // Typing defers a verification request (as a key does).
            self.verify.last_key = Some(Instant::now());
        }
        false
    }

    /// The composer's side of [`Self::on_edit`]: the change as one splice, which the
    /// pills follow. True if the text changed.
    fn edit_composer_text(&mut self, raw: &str, cursor: usize) -> bool {
        let raw_cursor = floor_char_boundary(raw, cursor);
        // What the composer would keep of it, and the caret in that; the text as it is
        // stays so (a draft can hold what typing would not leave, a tab say).
        let (text, at) = if raw == self.composer.text() {
            (raw.to_owned(), raw_cursor)
        } else {
            (clean_raw(raw), clean_raw(&raw[..raw_cursor]).len())
        };
        let at = crate::composer::floor_grapheme(&text, at);
        let changed = text != self.composer.text();
        if !changed && at == self.composer.cursor() {
            return false;
        }
        self.dirty = true;
        self.verify.last_key = Some(Instant::now());
        self.cancel_pending_jump();
        // From the messages: the composer takes the focus first, as with a paste.
        if self.focus != Pane::Composer {
            self.set_focus(Pane::Composer);
        }
        if !changed {
            self.composer.set_cursor(at);
            self.sync_completion();
            return false;
        }
        let (start, old_end, new_end) = splice(self.composer.text(), &text);
        self.composer
            .replace_range(start..old_end, &text[start..new_end]);
        self.adjust_marks_for_splice(start, old_end, new_end);
        self.composer.set_cursor(at);
        self.allow_text_edit_reopen_completion();
        true
    }

    /// The line target's side of [`Self::on_edit`]: its text and cursor are set, then
    /// what a paste into it runs after (refilter, a new search, an error cleared, …).
    fn edit_line(&mut self, target: LineTarget, raw: &str, cursor: usize) -> EditOutcome {
        use EditOutcome::Ignored;
        let set = |field: &mut LineEdit| field.set_text(raw, cursor);
        let target = match target {
            LineTarget::RoomFilter => {
                let outcome = set(&mut self.sidebar.filter);
                if outcome != Ignored {
                    self.sidebar.filter_active = true;
                    self.cancel_pending_jump();
                }
                if outcome.changed() {
                    self.sidebar.filter_opened = false;
                    self.sidebar.cursor = 0;
                    self.sidebar.reveal_cursor = true;
                }
                return outcome;
            }
            LineTarget::Input(target) => target,
        };
        let modal = &mut self.modal;
        match target {
            InputTarget::Login(slot) => match modal {
                Some(Modal::Login(form)) => {
                    let outcome = form.field_at_mut(slot).map_or(Ignored, set);
                    if outcome.changed() {
                        form.clear_attempt_error();
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::Recovery => match modal {
                Some(Modal::Recovery(form)) => set(&mut form.key),
                _ => Ignored,
            },
            InputTarget::DownloadDir => match modal {
                Some(Modal::Settings(menu)) => menu.editing.as_mut().map_or(Ignored, set),
                _ => Ignored,
            },
            InputTarget::EmojiQuery => match modal {
                Some(Modal::Emoji(picker)) => {
                    let outcome = set(&mut picker.query);
                    if outcome.changed() {
                        picker.refilter();
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::PaletteQuery => match modal {
                Some(Modal::Palette(palette)) => {
                    let outcome = set(&mut palette.query);
                    if outcome.changed() {
                        palette.on_query_changed();
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::SearchQuery => {
                let outcome = match modal {
                    Some(Modal::Search(bar)) => set(&mut bar.query),
                    _ => Ignored,
                };
                if outcome.changed() {
                    self.search_restart();
                }
                outcome
            }
            InputTarget::GlobalSearchQuery => {
                let outcome = match modal {
                    Some(Modal::GlobalSearch(search)) => set(&mut search.query),
                    _ => Ignored,
                };
                if outcome.changed() {
                    self.on_global_search_query_changed();
                }
                outcome
            }
            InputTarget::NewField(slot) => {
                let Some(Modal::New(popup)) = modal else {
                    return Ignored;
                };
                let stage = popup.stage;
                let outcome = popup.field_at_mut(slot).map_or(Ignored, set);
                if slot != NewPopup::MESSAGE && outcome.changed() {
                    popup.error = None;
                    match stage {
                        NewStage::Direct | NewStage::Invite => self.on_user_search_input_changed(),
                        NewStage::Browse => self.on_dir_search_input_changed(),
                        NewStage::Choose
                        | NewStage::Create
                        | NewStage::CreateSpace
                        | NewStage::Preview => {}
                    }
                }
                outcome
            }
            InputTarget::InfoEdit(row) => match modal {
                Some(Modal::RoomInfo(info)) => match info.on_top.field_mut() {
                    Some((typed_in, field)) if typed_in == row => set(field),
                    _ => Ignored,
                },
                _ => Ignored,
            },
            InputTarget::InfoFilter => match modal {
                Some(Modal::RoomInfo(info)) => info.apply_filter(set),
                _ => Ignored,
            },
            InputTarget::BanReason => match modal {
                Some(Modal::RoomInfo(info)) => info
                    .on_top
                    .reason_mut()
                    .map_or(Ignored, |p| set(&mut p.reason)),
                Some(Modal::UserInfo(popup)) => popup
                    .on_top
                    .reason_mut()
                    .map_or(Ignored, |p| set(&mut p.reason)),
                _ => Ignored,
            },
            InputTarget::VerifyPassword => match modal {
                Some(Modal::Verify(popup)) => popup.password.as_mut().map_or(Ignored, set),
                _ => Ignored,
            },
            InputTarget::IgnoredFilter => match modal {
                Some(Modal::IgnoredUsers(popup)) => {
                    let outcome = set(&mut popup.filter);
                    if outcome.changed() {
                        popup.refilter();
                        popup.place.scroll = 0;
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::ReportReason => match modal {
                Some(Modal::Report(form)) => {
                    let outcome = set(&mut form.reason);
                    if outcome.changed() {
                        form.error = None;
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::ReasonConfirm => match modal {
                Some(Modal::ReasonConfirm(popup)) => {
                    let outcome = set(&mut popup.reason);
                    if outcome.changed() {
                        popup.error = None;
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::Devices(slot) => match modal {
                Some(Modal::Login(form)) => form
                    .code
                    .as_mut()
                    .and_then(|code| code.digits_mut())
                    .map_or(Ignored, |digits| digits.edit(set)),
                Some(Modal::Sessions(popup)) => match &mut popup.stage {
                    SessionStage::Rename(rename) => {
                        let outcome = set(&mut rename.name);
                        if outcome.changed() {
                            rename.error = None;
                        }
                        outcome
                    }
                    SessionStage::SignOut(sign_out) => {
                        let outcome = sign_out.password.as_mut().map_or(Ignored, set);
                        if outcome.changed() {
                            sign_out.error = None;
                        }
                        outcome
                    }
                    SessionStage::Grant(grant) => grant
                        .digits_mut()
                        .map_or(Ignored, |digits| digits.edit(set)),
                    SessionStage::List => Ignored,
                },
                Some(Modal::Keys(popup)) => match &mut popup.stage {
                    KeysStage::Export(form) => {
                        let outcome = form.field_mut(slot).map_or(Ignored, set);
                        if outcome.changed() {
                            form.error = None;
                        }
                        outcome
                    }
                    KeysStage::Import(form) => {
                        let outcome = form.field_mut(slot).map_or(Ignored, set);
                        if outcome.changed() {
                            form.error = None;
                        }
                        outcome
                    }
                    KeysStage::SetUp(form) => {
                        let outcome = form.password_mut().map_or(Ignored, set);
                        if outcome.changed()
                            && let crate::recovery::SetUpStep::Password { rejected, .. } =
                                &mut form.step
                        {
                            *rejected = false;
                        }
                        outcome
                    }
                    KeysStage::Key(shown) => match &mut shown.save {
                        Some(save) if save.request.is_none() => {
                            let outcome = set(&mut save.path);
                            if outcome.changed() {
                                save.error = None;
                            }
                            outcome
                        }
                        _ => Ignored,
                    },
                    KeysStage::Catch(form) => {
                        let outcome = form.field_mut().map_or(Ignored, set);
                        if outcome.changed() {
                            form.typed();
                        }
                        outcome
                    }
                    KeysStage::Status => Ignored,
                },
                _ => Ignored,
            },
            InputTarget::OwnProfileName => match modal {
                Some(Modal::OwnProfile(form)) => {
                    let outcome = set(&mut form.display_name);
                    if outcome.changed() {
                        form.dirty_name = true;
                        form.error = None;
                        form.notice = None;
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::OwnProfileAvatar => match modal {
                Some(Modal::OwnProfile(form)) => {
                    let outcome = set(&mut form.avatar_path);
                    if outcome.changed() {
                        form.error = None;
                        form.notice = None;
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::RoomSettingEncrypt => match modal {
                Some(Modal::RoomInfo(info)) => match info.on_top.page_mut() {
                    Some(SettingSubview::EncryptConfirm { confirm, error, .. }) => {
                        let outcome = set(confirm);
                        if outcome.changed() {
                            *error = None;
                        }
                        outcome
                    }
                    _ => Ignored,
                },
                _ => Ignored,
            },
            InputTarget::RoomSettingAvatar => match modal {
                Some(Modal::RoomInfo(info)) => match info.on_top.page_mut() {
                    Some(SettingSubview::Picture {
                        path,
                        error,
                        notice,
                        ..
                    }) => {
                        let outcome = set(path);
                        if outcome.changed() {
                            *error = None;
                            *notice = None;
                        }
                        outcome
                    }
                    _ => Ignored,
                },
                _ => Ignored,
            },
            InputTarget::RoomSettingAlias => match modal {
                Some(Modal::RoomInfo(info)) => match info.on_top.page_mut() {
                    Some(SettingSubview::Addresses {
                        input,
                        error,
                        notice,
                        ..
                    }) => {
                        let outcome = set(input);
                        if outcome.changed() {
                            *error = None;
                            *notice = None;
                        }
                        outcome
                    }
                    _ => Ignored,
                },
                _ => Ignored,
            },
            InputTarget::PollQuestion => match modal {
                Some(Modal::PollForm(form)) => {
                    let outcome = set(&mut form.question);
                    if outcome.changed() {
                        form.error = None;
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::PollAnswer(i) => match modal {
                Some(Modal::PollForm(form)) => {
                    let outcome = form.answers.get_mut(i).map_or(Ignored, set);
                    if outcome.changed() {
                        form.error = None;
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::StickerFilter => match modal {
                Some(Modal::Stickers(picker)) => {
                    let outcome = set(&mut picker.filter);
                    if outcome.changed() {
                        picker.refilter();
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::ThreadsFilter => match modal {
                Some(Modal::Threads(popup)) => {
                    let outcome = set(&mut popup.filter);
                    if outcome.changed() {
                        thread_list::refilter(popup);
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::Keyword => match modal {
                Some(Modal::Keywords(popup)) => {
                    let outcome = set(&mut popup.input);
                    if outcome.changed() {
                        popup.error = None;
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::Reminder => match modal {
                Some(Modal::Saved(popup)) => match &mut popup.stage {
                    SavedStage::Remind(form) => {
                        let outcome = set(&mut form.input);
                        if outcome != Ignored {
                            form.select(RemindForm::TYPED);
                        }
                        if outcome.changed() {
                            form.error = None;
                        }
                        outcome
                    }
                    SavedStage::List => Ignored,
                },
                _ => Ignored,
            },
        }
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

/// `at` at most `text`'s length and moved down to a character boundary.
fn floor_char_boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// The one splice that turns `old` into `new`: `old[start..old_end]` is replaced by
/// `new[start..new_end]`, and what is before and after stays (the longest common start,
/// then the longest common end of the rest). Each on a character boundary of both.
fn splice(old: &str, new: &str) -> (usize, usize, usize) {
    let mut start = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
        start -= 1;
    }
    let room = old.len().min(new.len()) - start;
    let mut end = old
        .bytes()
        .rev()
        .zip(new.bytes().rev())
        .take(room)
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(old.len() - end) || !new.is_char_boundary(new.len() - end) {
        end -= 1;
    }
    (start, old.len() - end, new.len() - end)
}

#[cfg(test)]
mod tests;
