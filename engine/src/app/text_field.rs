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
                    LineTarget::RoomFilter
                        if field.as_str().is_empty() && !self.sidebar.filter_opened =>
                    {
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
                    let kind = match row {
                        crate::manage::InfoRow::Topic => K::Prose,
                        _ => K::Name,
                    };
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
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::app::question::About;
    use crate::catching::CatchForm;
    use crate::complete::{Member, MentionKind, MentionMark};
    use crate::devices::{ExportForm, ImportForm, KeysPopup, Rename, SessionsPopup, SignOut};
    use crate::grant::{Grant, Step};
    use crate::manage::{
        BanPrompt, Confirm, InfoPopup, InfoRow, OnTop, PreviewButton, RoleChooser,
    };
    use crate::matrix::{
        EmoteCatalog, EmotePack, MatrixCmd, MatrixHandle, RoomDetails, RoomSettingsPower,
        StickerItem, UserMatch,
    };
    use crate::modal::{
        EmojiPicker, IgnoredUsersPopup, LoginForm, Pick, PinnedPopup, PollFormPopup, PollVotePopup,
        ReasonConfirmPopup, RecoveryForm, SettingsMenu, StickerPicker, ThreadsPopup,
    };
    use crate::model::{Message, PollAnswer, PollInfo, RoomKind, ThreadInfo};
    use crate::palette::{Category, ForwardTarget, Palette, Pick as RoomPick, PickItem};
    use crate::people::UserInfoPopup;
    use crate::person::{Own, Person};
    use crate::saved::SavedPopup;
    use crate::verify::VerifyPopup;

    fn demo() -> (App, UnboundedReceiver<MatrixCmd>) {
        let mut app = App::demo();
        let (handle, commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        (app, commands)
    }

    fn edit(app: &mut App, text: &str, cursor: usize) {
        app.on_event(InputEvent::Edit {
            text: text.to_owned(),
            cursor,
        });
    }

    fn shell(app: &mut App, command: ShellCommand) {
        app.on_event(InputEvent::Shell(command));
    }

    /// The typing notices sent since the last look; anything else sent is forgotten.
    fn typing(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<bool> {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                MatrixCmd::Typing { typing, .. } => Some(typing),
                _ => None,
            })
            .collect()
    }

    fn sent(commands: &mut UnboundedReceiver<MatrixCmd>) -> usize {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter(|command| matches!(command, MatrixCmd::Send { .. }))
            .count()
    }

    /// Every text target by name: a target added later does not compile here until the
    /// table below has a case for it.
    fn name(target: InputTarget) -> &'static str {
        match target {
            InputTarget::Login(_) => "Login",
            InputTarget::Recovery => "Recovery",
            InputTarget::DownloadDir => "DownloadDir",
            InputTarget::EmojiQuery => "EmojiQuery",
            InputTarget::PaletteQuery => "PaletteQuery",
            InputTarget::SearchQuery => "SearchQuery",
            InputTarget::GlobalSearchQuery => "GlobalSearchQuery",
            InputTarget::NewField(_) => "NewField",
            InputTarget::InfoEdit(_) => "InfoEdit",
            InputTarget::InfoFilter => "InfoFilter",
            InputTarget::VerifyPassword => "VerifyPassword",
            InputTarget::IgnoredFilter => "IgnoredFilter",
            InputTarget::ReportReason => "ReportReason",
            InputTarget::ReasonConfirm => "ReasonConfirm",
            InputTarget::BanReason => "BanReason",
            InputTarget::Devices(_) => "Devices",
            InputTarget::OwnProfileName => "OwnProfileName",
            InputTarget::OwnProfileAvatar => "OwnProfileAvatar",
            InputTarget::RoomSettingEncrypt => "RoomSettingEncrypt",
            InputTarget::RoomSettingAvatar => "RoomSettingAvatar",
            InputTarget::RoomSettingAlias => "RoomSettingAlias",
            InputTarget::PollQuestion => "PollQuestion",
            InputTarget::PollAnswer(_) => "PollAnswer",
            InputTarget::StickerFilter => "StickerFilter",
            InputTarget::ThreadsFilter => "ThreadsFilter",
            InputTarget::Keyword => "Keyword",
            InputTarget::Reminder => "Reminder",
        }
    }

    const URL: TextKind = TextKind::Line(LineKind::Url);
    const SEARCH: TextKind = TextKind::Line(LineKind::Search);
    const USERNAME: TextKind = TextKind::Line(LineKind::Username);
    const PROSE: TextKind = TextKind::Line(LineKind::Prose);
    const NAME: TextKind = TextKind::Line(LineKind::Name);
    const IDENT: TextKind = TextKind::Line(LineKind::Identifier);
    const LOGIN_PW: TextKind = TextKind::ACCOUNT_PASSWORD;
    const ONEOFF_PW: TextKind = TextKind::PASSPHRASE;
    const RECOVERY: TextKind = TextKind::RECOVERY_KEY;

    /// One text target: how to get it into focus, what `text_focus` says of it then, what
    /// is typed into it, and the mark its hook leaves (none before the edit, there after).
    struct Case {
        setup: fn(&mut App),
        kind: TextKind,
        label: &'static str,
        text: &'static str,
        cursor: usize,
        submit: &'static str,
        enter: EnterHint,
        typed: &'static str,
        hook: Option<fn(&App) -> bool>,
    }

    fn secret(text: &str) -> LineEdit {
        let mut field = LineEdit::secret();
        field.set(text);
        field
    }

    fn info(app: &mut App) -> &mut InfoPopup {
        if !matches!(app.modal, Some(Modal::RoomInfo(_))) {
            app.modal = Some(Modal::RoomInfo(Box::new(InfoPopup::new(
                "!room:example.org",
                "Room",
                RoomKind::Room,
            ))));
        }
        match &mut app.modal {
            Some(Modal::RoomInfo(info)) => info,
            _ => unreachable!(),
        }
    }

    fn new_popup(app: &mut App, stage: NewStage) -> &mut NewPopup {
        app.modal = Some(Modal::New(Box::new(NewPopup::new(stage))));
        match &mut app.modal {
            Some(Modal::New(popup)) => popup,
            _ => unreachable!(),
        }
    }

    fn login(slot: usize) -> LoginForm {
        let mut form = LoginForm::new(None);
        form.homeserver.set("example.org");
        form.username.set("al");
        form.password = secret("pw");
        form.focus_slot(slot);
        form
    }

    fn own_profile(app: &mut App, slot: usize) {
        let mut form = OwnProfilePopup::new(Some("@me:example.org".into()), None);
        form.set_focus(slot);
        form.display_name.set("Me");
        form.error = Some("taken".into());
        form.notice = Some("saved".into());
        app.modal = Some(Modal::OwnProfile(form));
    }

    fn keys(stage: KeysStage) -> Option<Modal> {
        Some(Modal::Keys(Box::new(KeysPopup { stage, focus: None })))
    }

    fn poll_form(app: &mut App, slot: PollFormSlot) {
        let mut form = PollFormPopup::create("!room:example.org".into(), "Lunch?");
        form.focus = form.slots().iter().position(|s| *s == slot).unwrap();
        form.error = Some("no answers".into());
        app.modal = Some(Modal::PollForm(form));
    }

    fn thread(root: &str, text: &str) -> ThreadInfo {
        ThreadInfo {
            root: root.into(),
            sender: "Ann".into(),
            text: text.into(),
            replies: 1,
            latest_sender: None,
            latest_when: None,
            unread: false,
            mine: false,
        }
    }

    fn sticker(code: &str) -> StickerItem {
        StickerItem {
            shortcode: code.into(),
            name: code.into(),
            url: format!("mxc://example.org/{code}"),
            pack_name: "Pack".into(),
            dimensions: None,
            size: None,
            mime: None,
        }
    }

    fn pick_items() -> Vec<PickItem> {
        vec![PickItem {
            id: "!rats:example.org".into(),
            name: "Rats".into(),
            hint: None,
            category: Category::Room,
        }]
    }

    /// A person found by the search for "@bo", and picked with the arrow keys.
    fn picked_person(popup: &mut NewPopup) {
        popup.user.set("@bo");
        popup.user_results.push(UserMatch {
            user_id: "@bob:example.org".into(),
            display_name: None,
            avatar: None,
        });
        popup.go_user_search(crate::lists::Move::Down);
    }

    fn cases() -> Vec<Case> {
        vec![
            // Without a popup.
            Case {
                setup: |app| app.composer.set_text("hi"),
                kind: TextKind::Composer,
                label: "Message",
                text: "hi",
                cursor: 2,
                submit: "Send",
                enter: EnterHint::Send,
                typed: "hi there",
                hook: None,
            },
            Case {
                setup: |app| {
                    app.focus = Pane::Sidebar;
                    app.sidebar.filter.set("ru");
                    app.sidebar.cursor = 1;
                },
                kind: SEARCH,
                label: "Filter rooms",
                text: "ru",
                cursor: 2,
                submit: "Open",
                enter: EnterHint::Go,
                typed: "rus",
                hook: Some(|app| app.sidebar.cursor == 0 && app.sidebar.reveal_cursor),
            },
            // The popups' fields.
            Case {
                setup: |app| app.modal = Some(Modal::Login(login(0))),
                kind: URL,
                label: "Homeserver",
                text: "example.org",
                cursor: 11,
                submit: "Next",
                enter: EnterHint::Next,
                typed: "example.com",
                hook: None,
            },
            Case {
                setup: |app| app.modal = Some(Modal::Login(login(1))),
                kind: USERNAME,
                label: "Username",
                text: "al",
                cursor: 2,
                submit: "Next",
                enter: EnterHint::Next,
                typed: "alice",
                hook: None,
            },
            Case {
                setup: |app| {
                    let mut form = login(2);
                    form.set_attempt_error("wrong password".into());
                    app.modal = Some(Modal::Login(form));
                },
                kind: LOGIN_PW,
                label: "Password",
                text: "pw",
                cursor: 2,
                submit: "Log in",
                enter: EnterHint::Go,
                typed: " hunter2 ",
                hook: Some(
                    |app| matches!(&app.modal, Some(Modal::Login(form)) if form.error.is_none()),
                ),
            },
            Case {
                setup: |app| {
                    app.modal = Some(Modal::Recovery(RecoveryForm {
                        key: secret("EsTc"),
                        ..RecoveryForm::default()
                    }));
                },
                kind: RECOVERY,
                label: "Recovery key",
                text: "EsTc",
                cursor: 4,
                submit: "Unlock",
                enter: EnterHint::Go,
                typed: "EsTc 1234",
                hook: None,
            },
            Case {
                setup: |app| {
                    app.modal = Some(Modal::Settings(SettingsMenu {
                        editing: Some(LineEdit::from("~/Down")),
                        ..SettingsMenu::default()
                    }));
                },
                kind: IDENT,
                label: crate::modal::Setting::ALL[0].label(),
                text: "~/Down",
                cursor: 6,
                submit: "Save",
                enter: EnterHint::Done,
                typed: "~/Downloads",
                hook: None,
            },
            Case {
                setup: |app| {
                    app.modal = Some(Modal::Emoji(EmojiPicker::for_reaction(
                        0,
                        "$event:example.org".into(),
                    )));
                },
                kind: SEARCH,
                label: "Find emoji",
                text: "",
                cursor: 0,
                submit: "Pick",
                enter: EnterHint::Done,
                typed: "rat",
                hook: Some(|app| match &app.modal {
                    Some(Modal::Emoji(picker)) => {
                        picker.selected() == Some(Pick::Unicode(emojis::get("🐀").unwrap()))
                    }
                    _ => false,
                }),
            },
            Case {
                setup: |app| app.perform(Action::OpenPalette),
                kind: SEARCH,
                label: "Find a command",
                text: "",
                cursor: 0,
                submit: "Run",
                enter: EnterHint::Go,
                typed: "no such thing at all",
                hook: Some(
                    |app| matches!(&app.modal, Some(Modal::Palette(p)) if p.filtered.is_empty()),
                ),
            },
            // The palette as a room or space picker: called what its title says.
            Case {
                setup: |app| {
                    let target = ForwardTarget {
                        from_room_id: "!here:example.org".into(),
                        event_id: "$event".into(),
                        preview: "lunch?".into(),
                    };
                    app.modal = Some(Modal::Palette(Palette::open_pick(
                        &pick_items(),
                        RoomPick::Forward(target),
                    )));
                },
                kind: SEARCH,
                label: "Forward to room",
                text: "",
                cursor: 0,
                submit: "Forward",
                enter: EnterHint::Send,
                typed: "no such room at all",
                hook: Some(
                    |app| matches!(&app.modal, Some(Modal::Palette(p)) if p.filtered.is_empty()),
                ),
            },
            Case {
                setup: |app| {
                    let pick = RoomPick::IntoSpace {
                        space_id: "!space:example.org".into(),
                        space_name: "Space".into(),
                        back: None,
                    };
                    app.modal = Some(Modal::Palette(Palette::open_pick(&pick_items(), pick)));
                },
                kind: SEARCH,
                label: "Add a room to the space",
                text: "",
                cursor: 0,
                submit: "Add",
                enter: EnterHint::Done,
                typed: "no such room at all",
                hook: Some(
                    |app| matches!(&app.modal, Some(Modal::Palette(p)) if p.filtered.is_empty()),
                ),
            },
            Case {
                setup: |app| {
                    let pick = RoomPick::ToSpace {
                        room_id: "!room:example.org".into(),
                        room_name: "Room".into(),
                        back: None,
                    };
                    app.modal = Some(Modal::Palette(Palette::open_pick(&pick_items(), pick)));
                },
                kind: SEARCH,
                label: "Add to a space",
                text: "",
                cursor: 0,
                submit: "Add",
                enter: EnterHint::Done,
                typed: "no such space at all",
                hook: Some(
                    |app| matches!(&app.modal, Some(Modal::Palette(p)) if p.filtered.is_empty()),
                ),
            },
            Case {
                setup: |app| {
                    // The bar opens only where it can be drawn.
                    app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
                    app.perform(Action::Search);
                },
                kind: SEARCH,
                label: "Find in room",
                text: "",
                cursor: 0,
                submit: "Find",
                enter: EnterHint::Search,
                typed: "event cache",
                hook: Some(
                    |app| matches!(&app.modal, Some(Modal::Search(bar)) if bar.hit.is_some()),
                ),
            },
            Case {
                setup: |app| {
                    app.modal = Some(Modal::GlobalSearch(
                        crate::app::global_search::GlobalSearch::new(1),
                    ));
                },
                kind: SEARCH,
                label: "Search messages",
                text: "",
                cursor: 0,
                submit: "Search",
                enter: EnterHint::Search,
                typed: "lunch",
                hook: Some(|app| app.search_gen > 0),
            },
            Case {
                setup: |app| {
                    let mut verify = VerifyPopup::set_up();
                    verify.password = Some(secret("pw"));
                    verify.field_focused = true;
                    app.modal = Some(Modal::Verify(verify));
                },
                kind: LOGIN_PW,
                label: "Password",
                text: "pw",
                cursor: 2,
                submit: "Set up",
                enter: EnterHint::Go,
                typed: "pw2",
                hook: None,
            },
            Case {
                // An address in Browse's search: Enter shows that room, nothing is searched.
                setup: |app| {
                    let popup = new_popup(app, NewStage::Browse);
                    popup.dir_query.set("#ro:example.org");
                },
                kind: SEARCH,
                label: "Search",
                text: "#ro:example.org",
                cursor: 15,
                submit: "Preview",
                enter: EnterHint::Go,
                typed: "@bob:example.org",
                // Now a person's: still nothing searched.
                hook: Some(|app| {
                    matches!(
                        &app.modal,
                        Some(Modal::New(p)) if matches!(p.dir_address(), Some(crate::manage::BrowseTarget::Person(_)))
                            && !p.dir_searching
                    ) && app.dir_search_debounce.is_none()
                }),
            },
            Case {
                // A person's: Enter opens their profile.
                setup: |app| {
                    let popup = new_popup(app, NewStage::Browse);
                    popup.dir_query.set("@bo:example.org");
                },
                kind: SEARCH,
                label: "Search",
                text: "@bo:example.org",
                cursor: 15,
                submit: "Open profile",
                enter: EnterHint::Go,
                typed: "#room:example.org",
                // Now a room's.
                hook: Some(|app| {
                    matches!(
                        &app.modal,
                        Some(Modal::New(p)) if matches!(p.dir_address(), Some(crate::manage::BrowseTarget::Room { .. }))
                            && !p.dir_searching
                    ) && app.dir_search_debounce.is_none()
                }),
            },
            Case {
                setup: |app| {
                    new_popup(app, NewStage::Direct);
                },
                kind: IDENT,
                label: "User ID",
                text: "",
                cursor: 0,
                submit: "Start chat",
                enter: EnterHint::Go,
                typed: "@bob",
                hook: Some(|app| app.user_search_gen > 0),
            },
            Case {
                setup: |app| {
                    new_popup(app, NewStage::Invite);
                },
                kind: IDENT,
                label: "User ID",
                text: "",
                cursor: 0,
                submit: "Invite",
                enter: EnterHint::Go,
                typed: "@bob",
                hook: Some(|app| app.user_search_gen > 0),
            },
            // With a person picked from the search, Enter takes that person.
            Case {
                setup: |app| picked_person(new_popup(app, NewStage::Direct)),
                kind: IDENT,
                label: "User ID",
                text: "@bo",
                cursor: 3,
                submit: "Open profile",
                enter: EnterHint::Go,
                typed: "@bob",
                hook: Some(|app| app.user_search_gen > 0),
            },
            Case {
                setup: |app| picked_person(new_popup(app, NewStage::Invite)),
                kind: IDENT,
                label: "User ID",
                text: "@bo",
                cursor: 3,
                submit: "Pick",
                enter: EnterHint::Done,
                typed: "@bob",
                hook: Some(|app| app.user_search_gen > 0),
            },
            Case {
                setup: |app| {
                    new_popup(app, NewStage::Browse).focus = NewPopup::DIR_SEARCH;
                },
                kind: SEARCH,
                label: "Search",
                text: "",
                cursor: 0,
                submit: "Search",
                enter: EnterHint::Search,
                typed: "rust",
                hook: Some(|app| app.dir_search_gen > 0),
            },
            Case {
                setup: |app| {
                    new_popup(app, NewStage::Browse).focus = NewPopup::DIR_SERVER;
                },
                kind: URL,
                label: "Server",
                text: "",
                cursor: 0,
                submit: "Search",
                enter: EnterHint::Search,
                typed: "example.org",
                hook: Some(|app| app.dir_search_gen > 0),
            },
            Case {
                setup: |app| {
                    let popup = new_popup(app, NewStage::Create);
                    popup.focus = NewPopup::TOPIC;
                    popup.error = Some("Give the room a name.".into());
                },
                kind: PROSE,
                label: "Topic",
                text: "",
                cursor: 0,
                submit: "Next",
                enter: EnterHint::Next,
                typed: "Lunch plans",
                hook: Some(|app| matches!(&app.modal, Some(Modal::New(p)) if p.error.is_none())),
            },
            Case {
                setup: |app| {
                    // A public room's address, in the slot of a private room's switch.
                    let popup = new_popup(app, NewStage::Create);
                    popup.public = true;
                    popup.focus = NewPopup::EXTRA;
                    popup.alias.set("lunch");
                    popup.error = Some("That address is taken.".into());
                },
                kind: IDENT,
                label: "Address",
                text: "lunch",
                cursor: 5,
                submit: "Next",
                enter: EnterHint::Next,
                typed: "lunch-plans",
                hook: Some(|app| matches!(&app.modal, Some(Modal::New(p)) if p.error.is_none())),
            },
            Case {
                setup: |app| {
                    let popup = new_popup(app, NewStage::CreateSpace);
                    popup.name.set("Rats");
                    popup.error = Some("Give the space a name.".into());
                },
                kind: NAME,
                label: "Name",
                text: "Rats",
                cursor: 4,
                submit: "Next",
                enter: EnterHint::Next,
                typed: "Rat club",
                hook: Some(|app| matches!(&app.modal, Some(Modal::New(p)) if p.error.is_none())),
            },
            Case {
                setup: |app| {
                    // No preview to go by: Join, Ask to join and Cancel, after the reason.
                    let popup = new_popup(app, NewStage::Preview);
                    assert!(popup.preview_has_reason());
                    popup.error = Some("Could not ask to join.".into());
                },
                kind: PROSE,
                label: "Reason",
                text: "",
                cursor: 0,
                submit: "Next",
                enter: EnterHint::Next,
                typed: "Ann sent me",
                hook: Some(|app| matches!(&app.modal, Some(Modal::New(p)) if p.error.is_none())),
            },
            Case {
                setup: |app| {
                    info(app).on_top = OnTop::Field(InfoRow::Topic, LineEdit::from("old"));
                },
                kind: PROSE,
                label: "Topic",
                text: "old",
                cursor: 3,
                submit: "Save",
                enter: EnterHint::Done,
                typed: "new topic",
                hook: None,
            },
            Case {
                setup: |app| {
                    let info = info(app);
                    info.details = Some(crate::matrix::RoomDetails {
                        name: "Room".into(),
                        members: vec![crate::matrix::RoomMember::default()],
                        ..crate::matrix::RoomDetails::default()
                    });
                    app.set_window_asks(Some(About::Row(Confirm::Leave)));
                },
                kind: SEARCH,
                label: "Filter",
                text: "",
                cursor: 0,
                submit: "Select",
                enter: EnterHint::Go,
                typed: "bob",
                hook: Some(|app| app.window_asks().is_none()),
            },
            Case {
                setup: |app| {
                    info(app).on_top =
                        OnTop::Reason(BanPrompt::new("@bob:example.org".into(), "Bob".into()));
                },
                kind: PROSE,
                label: "Reason",
                text: "",
                cursor: 0,
                submit: "Ban",
                enter: EnterHint::Go,
                typed: "spam",
                hook: None,
            },
            Case {
                setup: |app| {
                    let mut popup = UserInfoPopup::new(
                        "@bob:example.org".into(),
                        Some("!room:example.org".into()),
                        Some("Bob".into()),
                        None,
                        false,
                        0,
                        1,
                        1,
                        true,
                    );
                    popup.on_top =
                        OnTop::Reason(BanPrompt::new("@bob:example.org".into(), "Bob".into()));
                    app.modal = Some(Modal::UserInfo(Box::new(popup)));
                },
                kind: PROSE,
                label: "Reason",
                text: "",
                cursor: 0,
                submit: "Ban",
                enter: EnterHint::Go,
                typed: "spam",
                hook: None,
            },
            Case {
                setup: |app| {
                    let mut popup = IgnoredUsersPopup::new(&[
                        "@ann:example.org".to_owned(),
                        "@bob:example.org".to_owned(),
                    ]);
                    popup.place.scroll = 1;
                    app.modal = Some(Modal::IgnoredUsers(popup));
                },
                kind: SEARCH,
                label: "Filter",
                text: "",
                cursor: 0,
                submit: "Unignore",
                enter: EnterHint::Go,
                typed: "bob",
                hook: Some(|app| {
                    matches!(&app.modal, Some(Modal::IgnoredUsers(p))
                        if p.filtered.len() == 1 && p.place.scroll == 0)
                }),
            },
            Case {
                setup: |app| {
                    let mut form = ReportForm::new(
                        "!room:example.org".into(),
                        "$event:example.org".into(),
                        Some("@bob:example.org".into()),
                        "Bob".into(),
                        false,
                    );
                    form.error = Some("too long".into());
                    app.modal = Some(Modal::Report(form));
                },
                kind: PROSE,
                label: "Reason",
                text: "",
                cursor: 0,
                submit: "Report",
                enter: EnterHint::Send,
                typed: "spam",
                hook: Some(|app| matches!(&app.modal, Some(Modal::Report(f)) if f.error.is_none())),
            },
            Case {
                setup: |app| {
                    let mut popup = ReasonConfirmPopup::ban(
                        "!room:example.org".into(),
                        "@bob:example.org".into(),
                        "Bob".into(),
                    );
                    popup.error = Some("not allowed".into());
                    app.modal = Some(Modal::ReasonConfirm(popup));
                },
                kind: PROSE,
                label: "Reason",
                text: "",
                cursor: 0,
                submit: "Ban",
                enter: EnterHint::Go,
                typed: "spam",
                hook: Some(
                    |app| matches!(&app.modal, Some(Modal::ReasonConfirm(p)) if p.error.is_none()),
                ),
            },
            Case {
                setup: |app| {
                    app.modal = Some(Modal::Sessions(Box::new(SessionsPopup {
                        stage: SessionStage::Rename(Rename {
                            device_id: "DEV".into(),
                            name: LineEdit::from("laptop"),
                            request: None,
                            error: Some("refused".into()),
                        }),
                        ..SessionsPopup::default()
                    })));
                },
                kind: NAME,
                label: "Name",
                text: "laptop",
                cursor: 6,
                submit: "Rename",
                enter: EnterHint::Done,
                typed: "old laptop",
                hook: Some(|app| {
                    matches!(&app.modal, Some(Modal::Sessions(p))
                        if matches!(&p.stage, SessionStage::Rename(r) if r.error.is_none()))
                }),
            },
            Case {
                setup: |app| {
                    app.modal = Some(Modal::Sessions(Box::new(SessionsPopup {
                        stage: SessionStage::SignOut(SignOut {
                            device_id: "DEV".into(),
                            label: "laptop".into(),
                            request: None,
                            password: Some(LineEdit::secret()),
                            web: None,
                            error: Some("wrong password".into()),
                            on_confirm: false,
                        }),
                        ..SessionsPopup::default()
                    })));
                },
                kind: LOGIN_PW,
                label: "Password",
                text: "",
                cursor: 0,
                submit: "Sign out",
                enter: EnterHint::Go,
                typed: "hunter2",
                hook: Some(|app| {
                    matches!(&app.modal, Some(Modal::Sessions(p))
                        if matches!(&p.stage, SessionStage::SignOut(s) if s.error.is_none()))
                }),
            },
            Case {
                setup: |app| {
                    let mut grant = Grant::new(Some(1), Step::Making);
                    grant.ask_digits();
                    if let Some(digits) = grant.digits_mut() {
                        digits.error = Some("both");
                    }
                    app.modal = Some(Modal::Sessions(Box::new(SessionsPopup {
                        stage: SessionStage::Grant(Box::new(grant)),
                        ..SessionsPopup::default()
                    })));
                },
                kind: IDENT,
                label: "Digits",
                text: "",
                cursor: 0,
                submit: "Send",
                enter: EnterHint::Go,
                typed: "42",
                hook: Some(|app| {
                    matches!(&app.modal, Some(Modal::Sessions(p))
                        if matches!(&p.stage, SessionStage::Grant(g)
                            if g.digits().is_some_and(|d| d.error.is_none())))
                }),
            },
            Case {
                setup: |app| {
                    let mut digits = crate::grant::Digits::new();
                    digits.error = Some("both");
                    let mut code = crate::qr_login::QrLogin::new(1);
                    code.go(crate::qr_login::Step::Digits(digits));
                    let mut form = LoginForm::new(None);
                    form.show_code(code);
                    app.modal = Some(Modal::Login(form));
                },
                kind: IDENT,
                label: "Digits",
                text: "",
                cursor: 0,
                submit: "Send",
                enter: EnterHint::Go,
                typed: "42",
                hook: Some(|app| {
                    matches!(&app.modal, Some(Modal::Login(form))
                        if form.code.as_ref().and_then(|code| code.digits())
                            .is_some_and(|d| d.error.is_none()))
                }),
            },
            Case {
                setup: |app| {
                    let mut form = ExportForm::new(Path::new("keys.txt"));
                    form.focus = 0;
                    form.error = Some("exists".into());
                    app.modal = keys(KeysStage::Export(form));
                },
                kind: IDENT,
                label: "File",
                text: "keys.txt",
                cursor: 8,
                submit: "Next",
                enter: EnterHint::Next,
                typed: "keys-2.txt",
                hook: Some(|app| {
                    matches!(&app.modal, Some(Modal::Keys(p))
                        if matches!(&p.stage, KeysStage::Export(f) if f.error.is_none()))
                }),
            },
            Case {
                setup: |app| {
                    let mut form = ExportForm::new(Path::new("keys.txt"));
                    form.passphrase = secret("pass");
                    form.error = Some("too short".into());
                    app.modal = keys(KeysStage::Export(form));
                },
                kind: ONEOFF_PW,
                label: "Passphrase",
                text: "pass",
                cursor: 4,
                submit: "Next",
                enter: EnterHint::Next,
                typed: "passphrase",
                hook: Some(|app| {
                    matches!(&app.modal, Some(Modal::Keys(p))
                        if matches!(&p.stage, KeysStage::Export(f) if f.error.is_none()))
                }),
            },
            Case {
                setup: |app| {
                    let mut form = ExportForm::new(Path::new("keys.txt"));
                    form.focus = 2;
                    app.modal = keys(KeysStage::Export(form));
                },
                kind: ONEOFF_PW,
                label: "Once more",
                text: "",
                cursor: 0,
                submit: "Export",
                enter: EnterHint::Go,
                typed: "passphrase",
                hook: None,
            },
            Case {
                setup: |app| {
                    let mut form = ImportForm::new();
                    form.focus = 1;
                    form.error = Some("wrong".into());
                    app.modal = keys(KeysStage::Import(form));
                },
                kind: ONEOFF_PW,
                label: "Passphrase",
                text: "",
                cursor: 0,
                submit: "Import",
                enter: EnterHint::Go,
                typed: "passphrase",
                hook: Some(|app| {
                    matches!(&app.modal, Some(Modal::Keys(p))
                        if matches!(&p.stage, KeysStage::Import(f) if f.error.is_none()))
                }),
            },
            Case {
                setup: |app| {
                    let mut form = crate::recovery::SetUpForm::new(false, false);
                    form.step = crate::recovery::SetUpStep::Password {
                        field: LineEdit::secret(),
                        rejected: true,
                    };
                    app.modal = keys(KeysStage::SetUp(form));
                },
                kind: LOGIN_PW,
                label: "Password",
                text: "",
                cursor: 0,
                submit: "Continue",
                enter: EnterHint::Go,
                typed: "hunter2",
                hook: Some(|app| {
                    matches!(&app.modal, Some(Modal::Keys(p)) if matches!(
                        &p.stage,
                        KeysStage::SetUp(f) if matches!(
                            f.step,
                            crate::recovery::SetUpStep::Password { rejected: false, .. }
                        )
                    ))
                }),
            },
            Case {
                setup: |app| {
                    let mut form = CatchForm::open(Some(crate::matrix::Catching::Off));
                    if let crate::catching::CatchStep::Key { rejected, .. } = &mut form.step {
                        *rejected = true;
                    }
                    app.modal = keys(KeysStage::Catch(form));
                },
                kind: RECOVERY,
                label: "Recovery key",
                text: "",
                cursor: 0,
                submit: "Continue",
                enter: EnterHint::Go,
                typed: "EsTx",
                hook: Some(|app| {
                    matches!(&app.modal, Some(Modal::Keys(p)) if matches!(
                        &p.stage,
                        KeysStage::Catch(f) if matches!(
                            f.step,
                            crate::catching::CatchStep::Key { rejected: false, .. }
                        )
                    ))
                }),
            },
            Case {
                setup: |app| own_profile(app, OwnProfilePopup::NAME_INPUT),
                kind: NAME,
                label: "Display name",
                text: "Me",
                cursor: 2,
                submit: "Save name",
                enter: EnterHint::Done,
                typed: "Me Myself",
                hook: Some(|app| {
                    matches!(&app.modal, Some(Modal::OwnProfile(f))
                        if f.dirty_name && f.error.is_none() && f.notice.is_none())
                }),
            },
            Case {
                setup: |app| own_profile(app, OwnProfilePopup::AVATAR_PATH),
                kind: IDENT,
                label: "Avatar file",
                text: "",
                cursor: 0,
                submit: "Set avatar",
                enter: EnterHint::Done,
                typed: "me.png",
                hook: Some(|app| {
                    matches!(&app.modal, Some(Modal::OwnProfile(f))
                        if !f.dirty_name && f.error.is_none() && f.notice.is_none())
                }),
            },
            Case {
                setup: |app| {
                    info(app).on_top = OnTop::Page(SettingSubview::EncryptConfirm {
                        confirm: LineEdit::from("ENC"),
                        focus: 0,
                        error: Some("Type ENCRYPT".into()),
                    });
                },
                kind: IDENT,
                label: "Type ENCRYPT",
                text: "ENC",
                cursor: 3,
                submit: "Turn on",
                enter: EnterHint::Go,
                typed: "ENCRYPT",
                hook: Some(|app| {
                    matches!(&app.modal, Some(Modal::RoomInfo(i)) if matches!(
                        i.on_top.page(),
                        Some(SettingSubview::EncryptConfirm { error: None, .. })
                    ))
                }),
            },
            Case {
                setup: |app| {
                    info(app).on_top = OnTop::Page(SettingSubview::Picture {
                        path: LineEdit::new(),
                        focus: 0,
                        error: Some("not a picture".into()),
                        notice: Some("ready".into()),
                        picked: None,
                    });
                },
                kind: IDENT,
                label: "Image path",
                text: "",
                cursor: 0,
                submit: "Set picture",
                enter: EnterHint::Done,
                typed: "room.png",
                hook: Some(|app| {
                    matches!(&app.modal, Some(Modal::RoomInfo(i)) if matches!(
                        i.on_top.page(),
                        Some(SettingSubview::Picture { error: None, notice: None, .. })
                    ))
                }),
            },
            Case {
                setup: |app| {
                    let info = info(app);
                    info.details = Some(RoomDetails {
                        settings_power: RoomSettingsPower {
                            can_aliases: true,
                            ..RoomSettingsPower::default()
                        },
                        local_aliases: vec!["#old:example.org".into()],
                        ..RoomDetails::default()
                    });
                    info.on_top = OnTop::Page(SettingSubview::Addresses {
                        input: LineEdit::new(),
                        focus: 0,
                        selected: 0,
                        error: Some("taken".into()),
                        notice: Some("created".into()),
                    });
                    app.set_window_asks(Some(About::Address("#old:example.org".into())));
                },
                kind: IDENT,
                label: "Address",
                text: "",
                cursor: 0,
                submit: "Create local",
                enter: EnterHint::Done,
                typed: "lunch",
                hook: Some(|app| {
                    matches!(&app.modal, Some(Modal::RoomInfo(i)) if matches!(
                        i.on_top.page(),
                        Some(SettingSubview::Addresses { error: None, notice: None, .. })
                    )) && app.window_asks().is_none()
                }),
            },
            Case {
                setup: |app| poll_form(app, PollFormSlot::Question),
                kind: PROSE,
                label: "Question",
                text: "Lunch?",
                cursor: 6,
                submit: "Next",
                enter: EnterHint::Next,
                typed: "Lunch where?",
                hook: Some(
                    |app| matches!(&app.modal, Some(Modal::PollForm(f)) if f.error.is_none()),
                ),
            },
            Case {
                setup: |app| poll_form(app, PollFormSlot::Answer(1)),
                kind: PROSE,
                label: "Answer",
                text: "",
                cursor: 0,
                submit: "Create poll",
                enter: EnterHint::Go,
                typed: "Pizza",
                hook: Some(
                    |app| matches!(&app.modal, Some(Modal::PollForm(f)) if f.error.is_none()),
                ),
            },
            Case {
                setup: |app| {
                    let catalog = EmoteCatalog {
                        packs: vec![EmotePack {
                            id: "!room:example.org".into(),
                            name: "Pack".into(),
                            emojis: Vec::new(),
                            stickers: vec![sticker("cat"), sticker("dog")],
                            ..EmotePack::default()
                        }],
                    };
                    app.modal = Some(Modal::Stickers(StickerPicker::new(
                        "!room:example.org".into(),
                        "",
                        &catalog,
                        false,
                    )));
                },
                kind: SEARCH,
                label: "Filter",
                text: "",
                cursor: 0,
                submit: "Send",
                enter: EnterHint::Send,
                typed: "dog",
                hook: Some(
                    |app| matches!(&app.modal, Some(Modal::Stickers(p)) if p.filtered.len() == 1),
                ),
            },
            Case {
                setup: |app| {
                    let mut popup = ThreadsPopup::new(
                        "!room:example.org".into(),
                        "Room".into(),
                        1,
                        vec![thread("$a", "alpha thread"), thread("$b", "beta thread")],
                        false,
                    );
                    popup.place.selected = 1;
                    app.modal = Some(Modal::Threads(popup));
                },
                kind: SEARCH,
                label: "Filter",
                text: "",
                cursor: 0,
                submit: "Open",
                enter: EnterHint::Go,
                typed: "alpha",
                hook: Some(|app| {
                    matches!(&app.modal, Some(Modal::Threads(p))
                        if p.shown.len() == 1 && p.place.selected == 0)
                }),
            },
            Case {
                setup: |app| {
                    let mut popup =
                        crate::keywords::KeywordsPopup::new(Some((vec!["lunch".into()], 1)));
                    popup.error = Some("already there".into());
                    app.modal = Some(Modal::Keywords(popup));
                    app.set_window_asks(Some(About::Keyword("lunch".into())));
                },
                kind: IDENT,
                label: "Keyword",
                text: "",
                cursor: 0,
                submit: "Add",
                enter: EnterHint::Done,
                typed: "dinner",
                hook: Some(|app| {
                    matches!(&app.modal, Some(Modal::Keywords(p)) if p.error.is_none())
                        && app.window_asks().is_none()
                }),
            },
            Case {
                setup: |app| {
                    let mut form = RemindForm::new(
                        "!room:example.org".into(),
                        "$event:example.org".into(),
                        false,
                    );
                    form.select(0);
                    form.error = Some("not a time".into());
                    app.modal = Some(Modal::Saved(SavedPopup::form(form)));
                },
                kind: IDENT,
                label: "Remind at",
                text: "",
                cursor: 0,
                submit: "Set",
                enter: EnterHint::Done,
                typed: "9:00",
                hook: Some(|app| {
                    matches!(&app.modal, Some(Modal::Saved(p)) if matches!(
                        &p.stage,
                        SavedStage::Remind(f) if f.selected == RemindForm::TYPED && f.error.is_none()
                    ))
                }),
            },
        ]
    }

    /// `text_focus` and `Edit` on every text target: what the shell is told, and an edit
    /// that changes the text and runs what a paste into the target runs after.
    #[test]
    fn every_text_target_is_mirrored_and_edited() {
        let mut seen = BTreeSet::new();
        for case in cases() {
            let (mut app, _commands) = demo();
            (case.setup)(&mut app);
            let what = case.label;
            let focus = app
                .text_focus()
                .unwrap_or_else(|| panic!("{what}: no target"));
            assert_eq!(
                (focus.kind(), focus.label(), focus.text(), focus.cursor()),
                (case.kind, case.label, case.text, case.cursor),
                "{what}"
            );
            assert_eq!(
                (focus.submit_label(), focus.enter_hint()),
                (case.submit, case.enter),
                "{what}"
            );
            assert!(focus.focused(), "{what}");
            seen.insert(match app.text_target() {
                Some(Target::Composer { .. }) => "Composer",
                Some(Target::Line(LineTarget::RoomFilter)) => "RoomFilter",
                Some(Target::Line(LineTarget::Input(target))) => name(target),
                None => unreachable!(),
            });
            if let Some(hook) = case.hook {
                assert!(
                    !hook(&app),
                    "{what}: the hook's mark is there before the edit"
                );
            }

            app.dirty = false;
            edit(&mut app, case.typed, 1);
            let after = app.text_focus().unwrap_or_else(|| panic!("{what}: gone"));
            assert_eq!((after.text(), after.cursor()), (case.typed, 1), "{what}");
            assert!(app.dirty, "{what}");
            if let Some(hook) = case.hook {
                assert!(hook(&app), "{what}: the hook did not run");
            }
            // The caret alone moves.
            edit(&mut app, case.typed, case.typed.len());
            let after = app.text_focus().unwrap();
            assert_eq!(
                (after.text(), after.cursor()),
                (case.typed, case.typed.len())
            );
        }
        let all: BTreeSet<_> = [
            "Composer",
            "RoomFilter",
            "Login",
            "Recovery",
            "DownloadDir",
            "EmojiQuery",
            "PaletteQuery",
            "SearchQuery",
            "GlobalSearchQuery",
            "NewField",
            "InfoEdit",
            "InfoFilter",
            "VerifyPassword",
            "IgnoredFilter",
            "ReportReason",
            "ReasonConfirm",
            "BanReason",
            "Devices",
            "OwnProfileName",
            "OwnProfileAvatar",
            "RoomSettingEncrypt",
            "RoomSettingAvatar",
            "RoomSettingAlias",
            "PollQuestion",
            "PollAnswer",
            "StickerFilter",
            "ThreadsFilter",
            "Keyword",
            "Reminder",
        ]
        .into();
        assert_eq!(seen, all);
    }

    /// The ways text is pasted: by the terminal, by the key bar, and by the button "Paste
    /// text", which most popups draw (else by the key bar again).
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Way {
        Terminal,
        KeyBar,
        Button,
    }

    /// True if the button was there.
    fn paste(app: &mut App, way: Way, text: &str) -> bool {
        if way == Way::Terminal {
            app.on_event(InputEvent::Paste(text.to_owned()));
            return false;
        }
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(way == Way::KeyBar);
        draw_at(app, 100, 40);
        app.take_os_requests();
        let button = app.hits.rect_of(crate::ui::hit::HitId::PasteText);
        let button = button.filter(|_| way == Way::Button);
        match button {
            Some(rect) => {
                let left = crate::input::MouseButton::Left;
                press(app, left, (rect.x + 1, rect.y));
            }
            None => shell(app, ShellCommand::Paste),
        }
        let asked = app.take_os_requests();
        let [crate::app::OsRequest::ReadClipboard { id }] = asked.as_slice() else {
            panic!("the clipboard was not asked for: {asked:?}");
        };
        app.on_clipboard_paste(*id, text.to_owned());
        button.is_some()
    }

    /// Each field that holds a secret, empty, with each way to paste into it: what stands
    /// there then of `text(case)`, and whether what was said of the last try is gone (None:
    /// the case has nothing of the kind). And how many buttons there were.
    fn into_secrets(
        text: impl Fn(&Case) -> &'static str,
        mut look: impl FnMut(&str, &Case, Option<String>, Option<bool>),
    ) -> usize {
        let mut buttons = 0;
        let mut secrets = 0;
        for (at, case) in cases().into_iter().enumerate() {
            if !matches!(case.kind, TextKind::Secret { .. }) {
                continue;
            }
            secrets += 1;
            for way in [Way::Terminal, Way::KeyBar, Way::Button] {
                let (mut app, _commands) = demo();
                (case.setup)(&mut app);
                match app.modal.as_mut() {
                    Some(Modal::Login(form)) => form.password = LineEdit::secret(),
                    Some(Modal::Recovery(form)) => form.key = LineEdit::secret(),
                    Some(Modal::Verify(popup)) => popup.password = Some(LineEdit::secret()),
                    Some(Modal::Keys(popup)) => {
                        if let KeysStage::Export(form) = &mut popup.stage {
                            form.passphrase = LineEdit::secret();
                        }
                    }
                    _ => {}
                }
                buttons += usize::from(paste(&mut app, way, text(&case)));
                let there = app.text_focus().map(|focus| focus.text().to_owned());
                let what = format!("{at} {}, by {way:?}", case.label);
                look(&what, &case, there, case.hook.map(|hook| hook(&app)));
            }
        }
        // The login, the recovery key, setting up cross-signing, signing a session out,
        // the passphrase of an export (twice) and of an import, setting up recovery, and
        // catching messages. A new one needs a case above.
        assert_eq!(secrets, 9);
        buttons
    }

    /// A paste of the terminal and one by the "Paste text" button or the key bar put the
    /// same text into every field that holds a secret: a password or a passphrase as its
    /// first line came, with every space, a recovery key whole. What was said of the last
    /// try goes with either.
    #[test]
    fn every_secret_is_pasted_the_same_by_the_terminal_and_by_the_buttons() {
        let key = |case: &Case| case.kind == RECOVERY;
        let mut wrong = Vec::new();
        let buttons = into_secrets(
            |case| match key(case) {
                true => "EsTx 1234\n  ABCD EFGH\n",
                false => "  correct horse  \nnot this",
            },
            |what, case, there, cleared| {
                let given = match key(case) {
                    true => "EsTx 1234 ABCD EFGH",
                    false => "  correct horse  ",
                };
                if there.as_deref() != Some(given) {
                    wrong.push((what.to_owned(), there));
                } else if cleared == Some(false) {
                    wrong.push((format!("{what}: the error stayed"), None));
                }
            },
        );
        assert!(wrong.is_empty(), "{wrong:#?}");
        // Not in the file popups of the keys.
        assert_eq!(buttons, 6);
    }

    /// A secret copied with an empty line before it: the line it is on is taken, rather than
    /// nothing without a word.
    #[test]
    fn an_empty_first_line_is_no_secret_however_it_is_pasted() {
        let mut wrong = Vec::new();
        into_secrets(
            |_| "\r\n\n hunter2 \n",
            |what, _, there, _| {
                if there.as_deref() != Some(" hunter2 ") {
                    wrong.push((what.to_owned(), there));
                }
            },
        );
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// A paste that puts nothing in says nothing new: the reason why the last try failed
    /// stays.
    #[test]
    fn a_paste_of_nothing_leaves_what_was_said_of_the_last_try() {
        let mut wrong = Vec::new();
        for nothing in ["", "\n\r\n", "\u{7}\n"] {
            into_secrets(
                |_| nothing,
                |what, _, there, cleared| {
                    if there.as_deref() != Some("") || cleared == Some(true) {
                        wrong.push(format!("{what}: {nothing:?}"));
                    }
                },
            );
        }
        assert!(wrong.is_empty(), "the error is gone: {wrong:#?}");
    }

    /// The popups and states without a text field in focus, and the help and the
    /// picture viewer: no target, and an edit or Submit there does nothing.
    #[test]
    fn no_target_behind_popups_without_a_field_nor_the_help_and_the_viewer() {
        let menu = || {
            crate::menu::Menu::new(
                crate::menu::Target::Room {
                    id: "!room:example.org".into(),
                    kind: RoomKind::Room,
                },
                "Room",
                vec![crate::menu::Item {
                    label: "Mark as read".into(),
                    hint: String::new(),
                    run: None,
                    confirm: None,
                }],
                crate::menu::Anchor::at(0, 0),
            )
            .unwrap()
        };
        let poll = PollInfo {
            question: "Lunch?".into(),
            max_selections: 1,
            answers: vec![PollAnswer {
                id: "a".into(),
                text: "Pizza".into(),
                votes: 0,
                own: false,
            }],
            ..PollInfo::default()
        };
        let message = Message {
            id: "m".into(),
            body: "hello".into(),
            ..Message::default()
        };
        let mut role_chooser = InfoPopup::new("!room:example.org", "Room", RoomKind::Room);
        role_chooser.on_top = OnTop::Roles(RoleChooser::new(
            &Person::from_member(&crate::matrix::RoomMember::default(), true),
            Own {
                creator: true,
                level: 100,
                admins: 1,
            },
        ));
        let mut addresses = InfoPopup::new("!room:example.org", "Room", RoomKind::Room);
        addresses.on_top = OnTop::Page(SettingSubview::Addresses {
            input: LineEdit::new(),
            focus: 0,
            selected: 0,
            error: None,
            notice: None,
        });
        let mut busy = login(0);
        busy.busy = Some("Logging in…".into());
        let mut report = ReportForm::new(
            "!room:example.org".into(),
            "$event:example.org".into(),
            None,
            "Bob".into(),
            false,
        );
        report.focus = ReportForm::REASON + 1;
        let mut confirm = ReasonConfirmPopup::ban(
            "!room:example.org".into(),
            "@bob:example.org".into(),
            "Bob".into(),
        );
        confirm.focus = 1;
        let mut verify_typing = VerifyPopup::set_up();
        verify_typing.password = Some(secret("pw"));
        let popups = [
            ("menu", Modal::Menu(menu())),
            (
                "keybinds",
                Modal::Keybinds(crate::keymap::Editor::new(&crate::keymap::Keymap::default())),
            ),
            (
                "poll vote",
                Modal::PollVote(PollVotePopup::from_poll(
                    "!room:example.org".into(),
                    "$poll:example.org".into(),
                    &poll,
                )),
            ),
            (
                "pinned",
                Modal::Pinned(PinnedPopup::open(
                    "!room:example.org".into(),
                    "Room".into(),
                    true,
                )),
            ),
            (
                "details",
                Modal::Details(Box::new(crate::details::DetailsPopup::new(
                    &message, true, true, 1,
                ))),
            ),
            (
                "verify without a field",
                Modal::Verify(VerifyPopup::status()),
            ),
            // The field is there but has not the focus (a button has).
            ("verify on a button", Modal::Verify(verify_typing)),
            ("settings", Modal::Settings(SettingsMenu::default())),
            ("busy login", Modal::Login(busy)),
            ("report on a button", Modal::Report(report)),
            ("confirm on a button", Modal::ReasonConfirm(confirm)),
            ("role chooser", Modal::RoomInfo(Box::new(role_chooser))),
            (
                "addresses not editable",
                Modal::RoomInfo(Box::new(addresses)),
            ),
            ("saved list", Modal::Saved(SavedPopup::list())),
            ("sessions list", Modal::Sessions(Box::default())),
            (
                "a device being added",
                Modal::Sessions(Box::new(SessionsPopup {
                    stage: SessionStage::Grant(Box::new(Grant::new(Some(1), Step::Keys))),
                    ..SessionsPopup::default()
                })),
            ),
            (
                "key status",
                Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::Status,
                    focus: None,
                })),
            ),
            (
                "new: choose",
                Modal::New(Box::new(NewPopup::new(NewStage::Choose))),
            ),
        ];
        let nothing = |app: &mut App, what: &str| {
            assert_eq!(app.text_focus(), None, "{what}");
            let before = format!("{:?}", app.modal);
            app.dirty = false;
            edit(app, "typed", 5);
            assert!(!app.dirty, "{what}");
            assert!(app.composer.is_empty(), "{what}");
            shell(app, ShellCommand::Submit);
            assert_eq!(format!("{:?}", app.modal), before, "{what}");
        };
        for (what, popup) in popups {
            let (mut app, _commands) = demo();
            app.modal = Some(popup);
            nothing(&mut app, what);
        }
        // Those opened the way the user opens them.
        let (mut app, _commands) = demo();
        app.perform(Action::Doctor);
        assert!(matches!(app.modal, Some(Modal::Doctor(_))));
        nothing(&mut app, "doctor");
        let (mut app, _commands) = demo();
        app.focus = Pane::Timeline;
        app.timeline.selected = Some(0);
        app.perform(Action::ArchiveRoom);
        assert!(matches!(app.modal, Some(Modal::Collect(_))));
        nothing(&mut app, "collect");
        // The help and the viewer cover the composer.
        let (mut app, _commands) = demo();
        app.help_open = true;
        nothing(&mut app, "help");
        let (mut app, _commands) = demo();
        app.images.open_viewer(&crate::model::ImageInfo {
            key: crate::model::DEMO_IMAGE.to_owned(),
            source: crate::model::ImageSource::Demo,
            name: "photo.png".to_owned(),
            caption: None,
            dimensions: Some((10, 10)),
            size: Some(10),
            mime: None,
            sticker: false,
            blurhash: None,
            animated: None,
        });
        nothing(&mut app, "viewer");
    }

    /// Autocorrect before or after a pill keeps it; a change over it makes it look for
    /// its text again, as typing over it does.
    #[test]
    fn a_composer_edit_is_one_splice_that_the_pills_follow() {
        let (mut app, _commands) = demo();
        app.composer.set_text("hi Alice how");
        app.complete.marks = vec![MentionMark {
            kind: MentionKind::User {
                label: "Alice".into(),
                user_id: "@alice:example.org".into(),
            },
            at: Some(3),
        }];
        edit(&mut app, "hello Alice how", 5);
        assert_eq!(
            (app.composer.text(), app.composer.cursor()),
            ("hello Alice how", 5)
        );
        assert_eq!(app.complete.marks[0].at, Some(6));
        edit(&mut app, "hello Alice, how are you", 24);
        assert_eq!(app.complete.marks[0].at, Some(6));
        edit(&mut app, "hello Alicia, how are you", 12);
        assert_eq!(app.complete.marks[0].at, None);
        assert_eq!(app.composer.text(), "hello Alicia, how are you");
    }

    #[test]
    fn the_splice_is_the_common_start_and_end() {
        assert_eq!(splice("hello", "hello"), (5, 5, 5));
        assert_eq!(splice("", "abc"), (0, 0, 3));
        assert_eq!(splice("abc", ""), (0, 3, 0));
        assert_eq!(splice("hi Alice", "hello Alice"), (1, 2, 5));
        // A repeated letter: the start is taken first, so the end is what is left.
        assert_eq!(splice("aa", "aaa"), (2, 2, 3));
        // Never inside a character: é and è share their first byte.
        assert_eq!(splice("é", "è"), (0, 2, 2));
        assert_eq!(splice("xé", "xè"), (1, 3, 3));
        assert_eq!(splice("éx", "èx"), (0, 2, 2));
    }

    #[test]
    fn a_composer_edit_types_the_notice_but_an_empty_one_does_nothing() {
        let (mut app, mut commands) = demo();
        edit(&mut app, "hello", 5);
        assert_eq!(typing(&mut commands), [true]);
        // The same text and caret again: nothing at all, though a notice would be due.
        app.typing_sent = None;
        app.dirty = false;
        edit(&mut app, "hello", 5);
        assert!(typing(&mut commands).is_empty());
        assert!(!app.dirty);
        // Only the caret: drawn again, but no notice.
        edit(&mut app, "hello", 2);
        assert!(typing(&mut commands).is_empty());
        assert!(app.dirty);
        assert_eq!(app.composer.cursor(), 2);
        // Typed on, and emptied: the notice, then its end.
        edit(&mut app, "he-llo", 3);
        assert_eq!(typing(&mut commands), [true]);
        edit(&mut app, "", 0);
        assert_eq!(typing(&mut commands), [false]);
    }

    #[test]
    fn an_edited_path_is_text_not_an_attachment() {
        let scratch = crate::upload::tests::Scratch::new("text-field-edit");
        let file = scratch.file("notes.txt", b"hello");
        let path = file.display().to_string();
        let (mut app, _commands) = demo();
        edit(&mut app, &path, path.len());
        assert_eq!(app.composer.text(), path);
        assert!(app.attachments().is_empty());
        // Pasted, the same path is a file.
        app.composer.take();
        app.on_event(InputEvent::Paste(path.clone()));
        assert_eq!(app.attachments().len(), 1);
    }

    #[test]
    fn an_edit_from_the_messages_takes_the_focus_to_the_composer() {
        let (mut app, _commands) = demo();
        app.focus = Pane::Timeline;
        app.timeline.selected = Some(0);
        let focus = app.text_focus().unwrap();
        assert_eq!(focus.kind(), TextKind::Composer);
        assert!(!focus.focused());
        // Nothing changed: the focus stays.
        edit(&mut app, "", 0);
        assert_eq!(app.focus, Pane::Timeline);
        edit(&mut app, "x", 1);
        assert_eq!(app.focus, Pane::Composer);
        assert_eq!(app.timeline.selected, None);
        assert_eq!(app.composer.text(), "x");
        assert!(app.text_focus().unwrap().focused());
    }

    #[test]
    fn a_composer_edit_opens_the_completion_as_typing_does() {
        let (mut app, _commands) = demo();
        let room_id = app.rooms[0].id.clone();
        app.on_room_members(
            room_id,
            vec![Member {
                user_id: "@alice:example.org".into(),
                display_name: "Alice".into(),
            }],
            true,
        );
        edit(&mut app, "hi @Ali", 7);
        assert!(app.complete.active.is_some());
    }

    /// The caret comes from our own shell, but nothing from outside may panic.
    #[test]
    fn the_caret_is_clamped() {
        let (mut app, _commands) = demo();
        // Line breaks as a paste's, a tab as typed; past the end: at the end.
        edit(&mut app, "a\r\nb\tc", 99);
        assert_eq!(
            (app.composer.text(), app.composer.cursor()),
            ("a\nb    c", 8)
        );
        // Inside é: before it.
        edit(&mut app, "héllo", 2);
        assert_eq!((app.composer.text(), app.composer.cursor()), ("héllo", 1));
        // A line target alike.
        app.focus = Pane::Sidebar;
        edit(&mut app, "héllo", 99);
        assert_eq!(
            (app.sidebar.filter.as_str(), app.sidebar.filter.cursor()),
            ("héllo", 6)
        );
        edit(&mut app, "héllo", 2);
        assert_eq!(app.sidebar.filter.cursor(), 1);
        edit(&mut app, "two\nlines", 4);
        assert_eq!(app.sidebar.filter.as_str(), "two lines");
    }

    #[test]
    fn submit_sends_or_does_what_enter_does() {
        // The composer: the Send action.
        let (mut app, mut commands) = demo();
        edit(&mut app, "hello", 5);
        shell(&mut app, ShellCommand::Submit);
        assert_eq!(sent(&mut commands), 1);
        assert!(app.composer.is_empty());
        // From the messages too: the field shows the draft there.
        app.composer.set_text("again");
        app.focus = Pane::Timeline;
        shell(&mut app, ShellCommand::Submit);
        assert_eq!(sent(&mut commands), 1);
        // The room filter: the room the list's cursor is on opens.
        let (mut app, _commands) = demo();
        app.focus = Pane::Sidebar;
        edit(&mut app, "design", 6);
        let want = app.cursor_room().unwrap();
        assert_ne!(Some(want), app.open_index());
        shell(&mut app, ShellCommand::Submit);
        assert_eq!(app.open_index(), Some(want));
        assert_eq!(app.focus, Pane::Composer);
        // A popup's field: its Enter (here: on to the next field).
        let (mut app, _commands) = demo();
        app.modal = Some(Modal::Login(login(0)));
        shell(&mut app, ShellCommand::Submit);
        assert_eq!(app.text_focus().unwrap().label(), "Username");
    }

    /// How a key of the key bar comes in: as the browser's shell sends a tap on it (the
    /// bar's `Ctrl` and `Alt` are the app's, the shell keeps them in step), or as a click
    /// on the bar the engine drew. Both go through `App::press_bar_key`.
    #[derive(Debug, Clone, Copy)]
    enum Via {
        Shell,
        Click,
    }

    /// The demo on a phone in the browser, with the key bar.
    fn phone() -> (App, UnboundedReceiver<MatrixCmd>) {
        let (mut app, commands) = demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        (app, commands)
    }

    /// A press of `key` on the key bar, the way `via` says.
    fn bar(app: &mut App, key: crate::keybar::BarKey, via: Via) {
        match via {
            Via::Shell => {
                // What `Shell::press_bar_key` does with a tap on the bar.
                if let Some(event) = app.press_bar_key(key) {
                    app.on_event(event);
                }
            }
            Via::Click => {
                draw_at(app, 41, 23);
                let rect = app
                    .hits
                    .rect_of(crate::ui::hit::HitId::KeyBar(key))
                    .unwrap_or_else(|| panic!("{key:?} on the bar"));
                press(app, crate::input::MouseButton::Left, (rect.x, rect.y));
            }
        }
    }

    /// The edits of a message sent since the last look; anything else sent is forgotten.
    fn edits(commands: &mut UnboundedReceiver<MatrixCmd>) -> usize {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter(|command| matches!(command, MatrixCmd::Edit { .. }))
            .count()
    }

    /// In the message box the key bar's `↵` does what the phone keyboard's Enter does there
    /// (Settings → Enter on phones): a line break at the caret by default, a send when the
    /// setting says so. `Alt` then `↵` is a line break either way, and a keyboard's own
    /// Enter still sends.
    #[test]
    fn the_bars_enter_in_the_message_box_follows_enter_on_phones() {
        use crate::config::PhoneEnter;
        use crate::keybar::{BarKey, LatchState};

        for via in [Via::Shell, Via::Click] {
            // New line (the default): a line break where the caret is, nothing sent.
            let (mut app, mut commands) = phone();
            assert!(!app.phone_enter_sends());
            edit(&mut app, "hello world", 5);
            bar(&mut app, BarKey::Enter, via);
            assert_eq!(
                (app.composer.text(), app.composer.cursor()),
                ("hello\n world", 6),
                "{via:?}"
            );
            assert_eq!(app.focus, Pane::Composer, "{via:?}");
            assert_eq!(sent(&mut commands), 0, "{via:?}");
            // Alt then ↵: a line break as well, and Alt is spent.
            bar(&mut app, BarKey::Alt, via);
            bar(&mut app, BarKey::Enter, via);
            assert_eq!(
                (app.composer.text(), app.composer.cursor()),
                ("hello\n\n world", 7),
                "{via:?}"
            );
            assert_eq!(app.key_bar_latch().alt, LatchState::Off, "{via:?}");
            assert_eq!(sent(&mut commands), 0, "{via:?}");
            // A keyboard's Enter is not the bar's: it sends, as ever.
            app.on_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            )));
            assert_eq!(sent(&mut commands), 1, "{via:?}");
            assert!(app.composer.is_empty(), "{via:?}");

            // Send: ↵ sends, and Alt then ↵ is still a line break.
            app.phone_enter = PhoneEnter::Send;
            edit(&mut app, "ab", 1);
            bar(&mut app, BarKey::Alt, via);
            bar(&mut app, BarKey::Enter, via);
            assert_eq!(app.composer.text(), "a\nb", "{via:?}");
            assert_eq!(sent(&mut commands), 0, "{via:?}");
            bar(&mut app, BarKey::Enter, via);
            assert_eq!(sent(&mut commands), 1, "{via:?}");
            assert!(app.composer.is_empty(), "{via:?}");
            assert_eq!(app.focus, Pane::Composer, "{via:?}");
        }
    }

    /// `Ctrl` then `↵` is Ctrl-Enter, whatever "Enter on phones" says. Bound to Send here
    /// as well as Enter, it sends where `↵` alone breaks the line; with the default keys it
    /// is bound to nothing in the message box, and does nothing.
    #[test]
    fn ctrl_then_the_bars_enter_is_ctrl_enter() {
        use crate::keybar::{BarKey, LatchState};

        let config = crate::config::Config::parse(
            r#"
            [keys.composer]
            send = ["enter", "ctrl-enter"]
            "#,
        )
        .unwrap();
        for via in [Via::Shell, Via::Click] {
            let (mut app, mut commands) = phone();
            app.keymap = crate::keymap::Keymap::from_config(&config).0;
            edit(&mut app, "ab", 2);
            bar(&mut app, BarKey::Enter, via);
            assert_eq!(app.composer.text(), "ab\n", "{via:?}");
            assert_eq!(sent(&mut commands), 0, "{via:?}");
            bar(&mut app, BarKey::Ctrl, via);
            bar(&mut app, BarKey::Enter, via);
            assert_eq!(sent(&mut commands), 1, "{via:?}");
            assert!(app.composer.is_empty(), "{via:?}");
            assert_eq!(app.key_bar_latch().ctrl, LatchState::Off, "{via:?}");

            let (mut app, mut commands) = phone();
            edit(&mut app, "ab", 2);
            bar(&mut app, BarKey::Ctrl, via);
            bar(&mut app, BarKey::Enter, via);
            assert_eq!(app.composer.text(), "ab", "{via:?}");
            assert_eq!(sent(&mut commands), 0, "{via:?}");
            assert_eq!(app.key_bar_latch().ctrl, LatchState::Off, "{via:?}");
        }
    }

    /// With the completion open in the message box the key bar's `↵` takes the one chosen,
    /// as Enter does, under either setting: nothing is sent and the line does not break.
    #[test]
    fn the_bars_enter_takes_the_completion_under_either_setting() {
        use crate::config::PhoneEnter;
        use crate::keybar::BarKey;

        for phone_enter in PhoneEnter::ALL {
            for via in [Via::Shell, Via::Click] {
                let (mut app, mut commands) = phone();
                app.phone_enter = phone_enter;
                let room_id = app.rooms[0].id.clone();
                app.on_room_members(
                    room_id,
                    vec![Member {
                        user_id: "@alice:example.org".into(),
                        display_name: "Alice".into(),
                    }],
                    true,
                );
                edit(&mut app, "hi @Ali", 7);
                assert!(app.complete.active.is_some());
                bar(&mut app, BarKey::Enter, via);
                let case = format!("{phone_enter:?} {via:?}");
                assert!(app.complete.active.is_none(), "{case}");
                assert_eq!(app.composer.text(), "hi Alice ", "{case}");
                assert_eq!(sent(&mut commands), 0, "{case}");
            }
        }
    }

    /// Saving an edit is what Enter does while editing: the key bar's `↵` breaks the line
    /// by default, and saves the edit when "Enter on phones" says send.
    #[test]
    fn the_bars_enter_saves_an_edit_only_when_enter_on_phones_sends() {
        use crate::app::ComposeMode;
        use crate::config::PhoneEnter;
        use crate::keybar::BarKey;
        use crate::model::ItemRef;

        for via in [Via::Shell, Via::Click] {
            let (mut app, mut commands) = phone();
            let room = app.open_index().expect("a room is open");
            let own = app.rooms[room]
                .messages
                .iter()
                .rposition(Message::editable)
                .expect("a message of our own");
            app.rooms[room].messages[own].item = Some(ItemRef::Event("$own".into()));
            app.perform(Action::EditLast);
            assert_eq!(app.compose_mode, ComposeMode::Edit(own));
            edit(&mut app, "fixed", 5);
            bar(&mut app, BarKey::Enter, via);
            assert_eq!(app.composer.text(), "fixed\n", "{via:?}");
            assert_eq!(app.compose_mode, ComposeMode::Edit(own), "{via:?}");
            assert_eq!(edits(&mut commands), 0, "{via:?}");
            app.phone_enter = PhoneEnter::Send;
            bar(&mut app, BarKey::Enter, via);
            assert_eq!(edits(&mut commands), 1, "{via:?}");
            assert_eq!(app.compose_mode, ComposeMode::Normal, "{via:?}");
        }
    }

    /// Everywhere else the key bar's `↵` is Enter, under either setting: a Settings row
    /// changes (Enter on phones itself), the room list opens a room, a message gets a
    /// reply, and a popup's one-line fields step on and log in.
    #[test]
    fn elsewhere_the_bars_enter_is_enter() {
        use crate::app::ComposeMode;
        use crate::config::PhoneEnter;
        use crate::keybar::BarKey;
        use crate::modal::Setting;
        use crate::platform::Platform;

        for via in [Via::Shell, Via::Click] {
            let (mut app, _commands) = phone();
            app.modal = Some(Modal::Settings(SettingsMenu::select_on(
                Setting::PhoneEnter,
                false,
                Platform::Browser,
            )));
            bar(&mut app, BarKey::Enter, via);
            assert!(app.phone_enter_sends(), "{via:?}");
            bar(&mut app, BarKey::Enter, via);
            assert!(!app.phone_enter_sends(), "{via:?}");
            assert!(matches!(app.modal, Some(Modal::Settings(_))), "{via:?}");

            for phone_enter in PhoneEnter::ALL {
                let case = format!("{phone_enter:?} {via:?}");
                // The room list: the room under its cursor opens.
                let (mut app, mut commands) = phone();
                app.phone_enter = phone_enter;
                app.focus = Pane::Sidebar;
                edit(&mut app, "design", 6);
                let want = app.cursor_room().unwrap();
                assert_ne!(Some(want), app.open_index());
                bar(&mut app, BarKey::Enter, via);
                assert_eq!(app.open_index(), Some(want), "{case}");
                assert_eq!(app.focus, Pane::Composer, "{case}");
                assert_eq!(sent(&mut commands), 0, "{case}");

                // A message: a reply to it, the draft kept.
                let (mut app, mut commands) = phone();
                app.phone_enter = phone_enter;
                app.composer.set_text("draft");
                app.perform(Action::SelectOlder);
                assert_eq!(app.focus, Pane::Timeline);
                let selected = app.timeline.selected.expect("a message selected");
                bar(&mut app, BarKey::Enter, via);
                assert_eq!(app.compose_mode, ComposeMode::Reply(selected), "{case}");
                assert_eq!(app.composer.text(), "draft", "{case}");
                assert_eq!(sent(&mut commands), 0, "{case}");

                // A popup's one-line fields: on to the next one, and the last one logs in.
                let (mut app, mut commands) = phone();
                app.phone_enter = phone_enter;
                app.modal = Some(Modal::Login(login(0)));
                bar(&mut app, BarKey::Enter, via);
                assert_eq!(app.text_focus().unwrap().label(), "Username", "{case}");
                app.modal = Some(Modal::Login(login(2)));
                bar(&mut app, BarKey::Enter, via);
                assert!(
                    matches!(&app.modal, Some(Modal::Login(form)) if form.busy.is_some()),
                    "{case}"
                );
                let logins = std::iter::from_fn(|| commands.try_recv().ok())
                    .filter(|command| matches!(command, MatrixCmd::LoginPassword { .. }))
                    .count();
                assert_eq!(logins, 1, "{case}");
            }
        }
    }

    /// What the matrix side was asked for, typing notices aside.
    fn asked(commands: &mut UnboundedReceiver<MatrixCmd>) -> usize {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter(|command| !matches!(command, MatrixCmd::Typing { .. }))
            .count()
    }

    fn new_focus(app: &App) -> usize {
        match &app.modal {
            Some(Modal::New(popup)) if popup.busy.is_none() => popup.focus,
            _ => panic!("the popup is gone or busy"),
        }
    }

    /// The fields of the forms to create a room or a space, and the knock's reason, say
    /// Next: their Enter, and so Submit, steps to the next slot and submits nothing.
    #[test]
    fn submit_in_a_field_that_says_next_steps_on_as_enter_does() {
        let (mut app, mut commands) = demo();
        new_popup(&mut app, NewStage::Create).name.set("Lunch");
        shell(&mut app, ShellCommand::Submit);
        assert_eq!(new_focus(&app), NewPopup::TOPIC);
        let focus = app.text_focus().unwrap();
        assert_eq!(
            (focus.label(), focus.text(), focus.submit_label()),
            ("Topic", "", "Next")
        );
        assert_eq!(focus.enter_hint(), EnterHint::Next);
        // On from the topic: the access switch, where nothing is typed.
        shell(&mut app, ShellCommand::Submit);
        assert_eq!(new_focus(&app), NewPopup::ACCESS);
        assert!(app.text_focus().is_none());
        // A public room's address: on to the Create button.
        let popup = new_popup(&mut app, NewStage::Create);
        popup.name.set("Lunch");
        popup.public = true;
        popup.focus = NewPopup::EXTRA;
        shell(&mut app, ShellCommand::Submit);
        assert_eq!(new_focus(&app), NewPopup::BUTTON);
        assert!(app.text_focus().is_none());
        // A space's name: on to its topic.
        new_popup(&mut app, NewStage::CreateSpace).name.set("Rats");
        shell(&mut app, ShellCommand::Submit);
        assert_eq!(new_focus(&app), NewPopup::TOPIC);
        assert_eq!(app.text_focus().unwrap().label(), "Topic");
        // The knock's reason: on to the first button, without knocking.
        new_popup(&mut app, NewStage::Preview)
            .preview_reason
            .set("Ann sent me");
        shell(&mut app, ShellCommand::Submit);
        assert_eq!(new_focus(&app), 1);
        assert!(app.text_focus().is_none());
        match &app.modal {
            Some(Modal::New(popup)) => {
                assert_eq!(popup.preview_button_at(1), Some(PreviewButton::Join));
                assert_eq!(popup.preview_reason.as_str(), "Ann sent me");
            }
            _ => unreachable!(),
        }
        // Nothing was created, joined or asked for.
        assert_eq!(asked(&mut commands), 0);
    }

    /// With a person picked from the search, Submit takes that person as Enter does.
    #[test]
    fn submit_on_a_picked_person_takes_them() {
        // To invite: their ID into the field; the button invites again.
        let (mut app, mut commands) = demo();
        picked_person(new_popup(&mut app, NewStage::Invite));
        shell(&mut app, ShellCommand::Submit);
        let focus = app.text_focus().unwrap();
        assert_eq!(
            (focus.text(), focus.submit_label()),
            ("@bob:example.org", "Invite")
        );
        assert!(matches!(&app.modal, Some(Modal::New(p)) if p.busy.is_none()));
        assert_eq!(asked(&mut commands), 0);
        // To start a chat: their profile, where the chat starts.
        picked_person(new_popup(&mut app, NewStage::Direct));
        shell(&mut app, ShellCommand::Submit);
        assert!(matches!(app.modal, Some(Modal::UserInfo(_))));
    }

    #[test]
    fn focus_text_moves_from_the_messages_to_the_composer_only() {
        let (mut app, _commands) = demo();
        app.focus = Pane::Timeline;
        shell(&mut app, ShellCommand::FocusText);
        assert_eq!(app.focus, Pane::Composer);
        // The room list's field is its filter: the focus stays.
        app.focus = Pane::Sidebar;
        shell(&mut app, ShellCommand::FocusText);
        assert_eq!(app.focus, Pane::Sidebar);
        // Behind a popup, nothing moves.
        app.focus = Pane::Timeline;
        app.modal = Some(Modal::Login(login(0)));
        shell(&mut app, ShellCommand::FocusText);
        assert_eq!(app.focus, Pane::Timeline);
        assert!(matches!(app.modal, Some(Modal::Login(_))));
    }

    #[test]
    fn palette_opens_as_its_key_does() {
        let (mut app, _commands) = demo();
        shell(&mut app, ShellCommand::Palette);
        assert!(matches!(app.modal, Some(Modal::Palette(_))));
        // Over another popup, the action refuses as it does for the key.
        let (mut app, _commands) = demo();
        app.modal = Some(Modal::Login(login(0)));
        shell(&mut app, ShellCommand::Palette);
        assert!(matches!(app.modal, Some(Modal::Login(_))));
    }

    #[test]
    fn debug_never_shows_the_text() {
        let (mut app, _commands) = demo();
        app.composer.set_text("my private draft");
        let shown = format!("{:?}", app.text_focus().unwrap());
        assert!(
            shown.contains("16 bytes") && !shown.contains("private"),
            "{shown}"
        );
        app.modal = Some(Modal::Login(login(2)));
        edit(&mut app, "hunter2", 7);
        let shown = format!("{:?}", app.text_focus().unwrap());
        // Not even its length.
        assert!(
            shown.contains("<redacted>") && !shown.contains("hunter2"),
            "{shown}"
        );
        assert!(!shown.contains('7'), "{shown}");
    }

    /// Draws `app` once at `width` x `height`, for its hit map.
    fn draw_at(app: &mut App, width: u16, height: u16) {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    }

    /// A press and release of `button` on the cell `(column, row)`.
    fn press(app: &mut App, button: crate::input::MouseButton, (column, row): (u16, u16)) {
        use crate::input::{MouseEvent, MouseEventKind};

        for kind in [MouseEventKind::Down(button), MouseEventKind::Up(button)] {
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }));
        }
    }

    #[test]
    fn tapping_member_filter_clears_open_confirmation_on_another_row() {
        let (mut app, _commands) = demo();
        app.set_platform(crate::platform::Platform::Browser);
        info(&mut app).details = Some(crate::matrix::RoomDetails {
            name: "Room".into(),
            members: vec![crate::matrix::RoomMember::default()],
            ..crate::matrix::RoomDetails::default()
        });
        info(&mut app).select(InfoRow::Leave);
        app.set_window_asks(Some(About::Row(Confirm::Leave)));
        draw_at(&mut app, 80, 50);
        let cell = app
            .hits
            .rect_of(HitId::Input(InputTarget::InfoFilter))
            .expect("filter on screen");
        press(&mut app, crate::input::MouseButton::Left, (cell.x, cell.y));
        assert!(matches!(info(&mut app).current(), Some(InfoRow::Member(_))));
        assert_eq!(app.window_asks(), None);
    }

    /// The caret the composer last had survives the keyboard closing, a tap on a message
    /// and the composer's menu (a long press), and "Line break" there goes in at it, not at
    /// the start of the draft.
    #[test]
    fn the_composer_keeps_its_caret_through_a_blur_a_tap_on_a_message_and_the_menu() {
        use crate::input::MouseButton;
        use crate::ui::hit::HitId;

        for (cursor, want, want_cursor) in [(5, "aa\nbb\n", 6), (2, "aa\n\nbb", 3)] {
            let (mut app, _commands) = demo();
            draw_at(&mut app, 100, 30);
            shell(&mut app, ShellCommand::FocusText);
            edit(&mut app, "aa\nbb", cursor);
            draw_at(&mut app, 100, 30);
            assert_eq!(app.composer.cursor(), cursor, "after drawing");

            // A tap on a message: the messages have the focus, the draft and caret stay.
            let message = (0..30u16)
                .flat_map(|row| (0..100u16).map(move |column| (column, row)))
                .find(|&(column, row)| matches!(app.hits.at(column, row), Some(HitId::Message(_))))
                .expect("a message on screen");
            press(&mut app, MouseButton::Left, message);
            assert_eq!(app.focus, Pane::Timeline);
            assert_eq!(app.composer.text(), "aa\nbb");
            assert_eq!(app.composer.cursor(), cursor, "a tap on a message");

            // The menu of the box, and its "Line break".
            draw_at(&mut app, 100, 30);
            let rect = app.hits.rect_of(HitId::ComposerText).expect("the box");
            press(&mut app, MouseButton::Right, (rect.x, rect.y));
            let index = match &app.modal {
                Some(Modal::Menu(menu)) => menu
                    .items
                    .iter()
                    .position(|item| item.label == "Line break")
                    .expect("Line break in the box's menu"),
                other => panic!("expected the box's menu, got {other:?}"),
            };
            assert_eq!(app.composer.cursor(), cursor, "opening the menu");
            app.run_menu_at(index);
            assert_eq!(app.composer.text(), want);
            assert_eq!(app.composer.cursor(), want_cursor);
            assert_eq!(app.focus, Pane::Composer);
        }
    }

    /// What a shell asks to tell an `input` that changes nothing from one that does: the
    /// text in focus, secrets included, compared without copying it.
    #[test]
    fn the_text_in_focus_can_be_compared_without_copying_it() {
        let (mut app, _commands) = demo();
        app.composer.set_text("hi there");
        assert!(app.active_text_matches("hi there"));
        assert!(!app.active_text_matches("hi"));

        app.focus = Pane::Sidebar;
        app.sidebar.filter.set("ru");
        assert!(app.active_text_matches("ru"));
        assert!(!app.active_text_matches("hi there"));

        app.modal = Some(Modal::Login(login(2)));
        assert!(app.active_text_matches("pw"));
        assert!(!app.active_text_matches("p"));

        // No target (the help covers the composer): nothing matches, not even "".
        app.modal = None;
        app.help_open = true;
        assert!(!app.active_text_matches(""));
        assert!(!app.active_text_matches("ru"));
    }

    /// The cell just left of a field's value (its label's last cell) on the screen drawn
    /// now: the hit there is the label's (or the row's), a text hit, and not the value's.
    fn label_cell_of(app: &App, target: InputTarget, what: &str) -> (u16, u16) {
        use crate::ui::hit::HitId;

        let value = app
            .hits
            .rect_of(HitId::Input(target))
            .unwrap_or_else(|| panic!("{what}: the value was not drawn"));
        assert_eq!(
            app.text_focus_rect(),
            Some((value.x, value.y, value.width, value.height)),
            "{what}: the field sits over the value alone"
        );
        assert!(value.x > 0, "{what}");
        let cell = (value.x - 1, value.y);
        assert!(
            app.is_text_hit(cell.0, cell.1),
            "{what}: the label is a text hit"
        );
        assert!(
            matches!(
                app.hits.at(cell.0, cell.1),
                Some(HitId::InputLabel(_) | HitId::Field(_))
            ),
            "{what}: the label is not the value: {:?}",
            app.hits.at(cell.0, cell.1)
        );
        cell
    }

    /// A tap on a field's label is a tap on the field (a phone's keyboard opens for it, as
    /// for the value), and leaves its caret where it was, in every popup with labelled
    /// fields.
    #[test]
    fn a_tap_on_a_fields_label_focuses_the_field_and_keeps_its_caret() {
        use crate::input::MouseButton;

        let mut checked = Vec::new();
        for case in cases() {
            let (mut app, _commands) = demo();
            (case.setup)(&mut app);
            let Some(Target::Line(LineTarget::Input(target))) = app.text_target() else {
                continue;
            };
            draw_at(&mut app, 110, 50);
            let what = case.label;
            if app
                .hits
                .rect_of(crate::ui::hit::HitId::Input(target))
                .is_none()
            {
                // The fixture's popup does not draw this field (the settings' edit row
                // is checked below).
                continue;
            }
            let cell = label_cell_of(&app, target, what);
            let before = app.text_focus().expect(what);
            press(&mut app, MouseButton::Left, cell);
            let after = app.text_focus().unwrap_or_else(|| panic!("{what}: gone"));
            assert_eq!(
                (after.kind(), after.label(), after.text(), after.cursor()),
                (
                    before.kind(),
                    before.label(),
                    before.text(),
                    before.cursor()
                ),
                "{what}: a tap on the label"
            );
            assert!(after.focused(), "{what}");
            checked.push(name(target));
        }

        // The room info's rows that are typed into, with the details they are drawn from:
        // the topic while it is changed, and the filter of the members.
        let (mut app, _commands) = demo();
        {
            let info = info(&mut app);
            info.details = Some(RoomDetails {
                name: "Room".into(),
                topic: "old".into(),
                can_rename: true,
                can_set_topic: true,
                members: vec![crate::matrix::RoomMember::default()],
                ..RoomDetails::default()
            });
            info.on_top = OnTop::Field(InfoRow::Topic, LineEdit::from("old"));
        }
        draw_at(&mut app, 110, 50);
        let cell = label_cell_of(&app, InputTarget::InfoEdit(InfoRow::Topic), "Change topic");
        press(&mut app, MouseButton::Left, cell);
        assert_eq!(app.text_focus().expect("still typing").cursor(), 3);
        checked.push("InfoEdit");
        let (mut app, _commands) = demo();
        info(&mut app).details = Some(RoomDetails {
            name: "Room".into(),
            members: vec![crate::matrix::RoomMember::default()],
            ..RoomDetails::default()
        });
        draw_at(&mut app, 110, 50);
        let cell = label_cell_of(&app, InputTarget::InfoFilter, "Members filter");
        press(&mut app, MouseButton::Left, cell);
        assert_eq!(app.text_focus().expect("the filter").label(), "Filter");
        checked.push("InfoFilter");

        // The settings' text row while it is edited.
        let (mut app, _commands) = demo();
        let mut menu = SettingsMenu::select_on(
            crate::modal::Setting::DownloadDir,
            false,
            crate::platform::Platform::Terminal,
        );
        menu.editing = Some(LineEdit::from("~/Down"));
        app.modal = Some(Modal::Settings(menu));
        draw_at(&mut app, 110, 50);
        let cell = label_cell_of(&app, InputTarget::DownloadDir, "Download folder");
        press(&mut app, MouseButton::Left, cell);
        assert_eq!(app.text_focus().expect("still typing").cursor(), 6);
        checked.push("DownloadDir");

        let checked: BTreeSet<_> = checked.into_iter().collect();
        for target in [
            "Login",
            "Recovery",
            "EmojiQuery",
            "PaletteQuery",
            "NewField",
            "InfoEdit",
            "InfoFilter",
            "VerifyPassword",
            "IgnoredFilter",
            "ReportReason",
            "ReasonConfirm",
            "BanReason",
            "Devices",
            "OwnProfileName",
            "OwnProfileAvatar",
            "RoomSettingEncrypt",
            "RoomSettingAvatar",
            "RoomSettingAlias",
            "PollQuestion",
            "PollAnswer",
            "StickerFilter",
            "ThreadsFilter",
            "Keyword",
            "Reminder",
            "DownloadDir",
        ] {
            assert!(
                checked.contains(target),
                "{target} not checked: {checked:?}"
            );
        }
    }

    /// The label of another field of the same popup moves the focus there and keeps what
    /// that field had: the caret too.
    #[test]
    fn a_tap_on_the_label_of_another_field_moves_the_focus_there() {
        use crate::input::MouseButton;
        use crate::ui::hit::HitId;

        let click_label = |app: &mut App, target: InputTarget| {
            let rect = app
                .hits
                .rect_of(HitId::InputLabel(target))
                .unwrap_or_else(|| panic!("no label for {}", name(target)));
            press(app, MouseButton::Left, (rect.x, rect.y));
        };

        // "Create a room": Name focused, then the label of Topic, and back.
        let (mut app, _commands) = demo();
        {
            let popup = new_popup(&mut app, NewStage::Create);
            let _ = popup.name.set_text("hello", 5);
            let _ = popup.topic.set_text("world", 3);
            popup.focus = NewPopup::NAME;
        }
        draw_at(&mut app, 110, 50);
        click_label(&mut app, InputTarget::NewField(NewPopup::TOPIC));
        let focus = app.text_focus().expect("Topic");
        assert_eq!((focus.label(), focus.cursor()), ("Topic", 3));
        draw_at(&mut app, 110, 50);
        click_label(&mut app, InputTarget::NewField(NewPopup::NAME));
        let focus = app.text_focus().expect("Name");
        assert_eq!(
            (focus.label(), focus.text(), focus.cursor()),
            ("Name", "hello", 5)
        );

        // The poll: the question, then an answer's label; the answer's remove mark is
        // not its label.
        let (mut app, _commands) = demo();
        poll_form(&mut app, PollFormSlot::Question);
        if let Some(Modal::PollForm(form)) = &mut app.modal {
            let _ = form.answers[1].set_text("pizza", 2);
        }
        draw_at(&mut app, 110, 50);
        click_label(&mut app, InputTarget::PollAnswer(1));
        let focus = app.text_focus().expect("Answer 2");
        assert_eq!(
            (focus.label(), focus.text(), focus.cursor()),
            ("Answer", "pizza", 2)
        );
        draw_at(&mut app, 110, 50);
        let label = app
            .hits
            .rect_of(HitId::InputLabel(InputTarget::PollAnswer(0)));
        if let (Some(label), Some(remove)) = (label, app.hits.rect_of(HitId::PollFormRemove(0))) {
            assert!(!label.intersects(remove), "the remove mark is not a label");
        }
        click_label(&mut app, InputTarget::PollQuestion);
        let focus = app.text_focus().expect("Question");
        assert_eq!(focus.label(), "Question");

        // The key export: from the file to the passphrase.
        let (mut app, _commands) = demo();
        let mut form = ExportForm::new(Path::new("keys.txt"));
        form.focus = 0;
        app.modal = keys(KeysStage::Export(form));
        if let Some(Modal::Keys(popup)) = &mut app.modal
            && let KeysStage::Export(form) = &mut popup.stage
            && let Some(field) = form.field_mut(1)
        {
            let _ = field.set_text("secret-words", 6);
        }
        draw_at(&mut app, 110, 50);
        click_label(&mut app, InputTarget::Devices(1));
        let focus = app.text_focus().expect("the passphrase");
        assert_eq!(focus.cursor(), 6);
        assert!(matches!(focus.kind(), TextKind::Secret { .. }));

        // Your profile: from the Save button to the display name.
        let (mut app, _commands) = demo();
        own_profile(&mut app, OwnProfilePopup::SAVE_NAME);
        assert!(app.text_focus().is_none());
        draw_at(&mut app, 110, 50);
        click_label(&mut app, InputTarget::OwnProfileName);
        let focus = app.text_focus().expect("the display name");
        assert_eq!((focus.label(), focus.text()), ("Display name", "Me"));

        // The reminder: from a preset to the typed time. Typing anywhere in this form
        // types a time, so its field has the text focus all along; the label selects the
        // typed row and keeps the caret.
        let (mut app, _commands) = demo();
        let mut form = RemindForm::new(
            "!room:example.org".into(),
            "$event:example.org".into(),
            false,
        );
        form.select(0);
        let _ = form.input.set_text("tomorrow", 3);
        app.modal = Some(Modal::Saved(SavedPopup::form(form)));
        draw_at(&mut app, 110, 50);
        click_label(&mut app, InputTarget::Reminder);
        let Some(Modal::Saved(popup)) = &app.modal else {
            panic!("the reminder form");
        };
        let SavedStage::Remind(form) = &popup.stage else {
            panic!("the reminder form");
        };
        assert_eq!(form.selected, RemindForm::TYPED);
        let focus = app.text_focus().expect("the typed time");
        assert_eq!((focus.text(), focus.cursor()), ("tomorrow", 3));

        // The recovery key keeps its caret.
        let (mut app, _commands) = demo();
        app.modal = Some(Modal::Recovery(RecoveryForm {
            key: secret("EsTcabcd"),
            ..RecoveryForm::default()
        }));
        if let Some(Modal::Recovery(form)) = &mut app.modal {
            let _ = form.key.set_text("EsTcabcd", 4);
        }
        draw_at(&mut app, 110, 50);
        click_label(&mut app, InputTarget::Recovery);
        assert_eq!(app.text_focus().expect("the key").cursor(), 4);
    }

    #[test]
    fn is_text_hit_identifies_inputs_and_composer_not_rooms_or_messages() {
        use crate::ui::hit::HitId;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let (mut app, _commands) = demo();
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();

        let mut saw_composer = false;
        let mut saw_filter = false;
        let mut saw_room = false;
        let mut saw_message = false;
        for row in 0..30u16 {
            for col in 0..100u16 {
                match app.hits.at(col, row) {
                    Some(HitId::ComposerText | HitId::Pane(Pane::Composer)) => {
                        assert!(app.is_text_hit(col, row));
                        saw_composer = true;
                    }
                    Some(HitId::RoomFilter) => {
                        assert!(app.is_text_hit(col, row));
                        saw_filter = true;
                    }
                    Some(HitId::Room(_)) => {
                        assert!(!app.is_text_hit(col, row));
                        saw_room = true;
                    }
                    Some(HitId::Message(_)) => {
                        assert!(!app.is_text_hit(col, row));
                        saw_message = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(
            saw_composer && saw_filter && saw_room && saw_message,
            "composer={saw_composer} filter={saw_filter} room={saw_room} message={saw_message}"
        );

        app.modal = Some(Modal::Login(login(0)));
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let mut saw_login_input = false;
        for row in 0..30u16 {
            for col in 0..100u16 {
                if matches!(
                    app.hits.at(col, row),
                    Some(HitId::Input(InputTarget::Login(_)))
                ) {
                    assert!(app.is_text_hit(col, row));
                    saw_login_input = true;
                }
            }
        }
        assert!(saw_login_input);
    }

    #[test]
    fn submit_enabled_tracks_when_submit_acts() {
        // Composer: empty or whitespace-only disables Submit; text enables it.
        let (mut app, mut commands) = demo();
        assert!(!app.text_focus().unwrap().submit_enabled());
        edit(&mut app, "   ", 3);
        assert!(!app.text_focus().unwrap().submit_enabled());
        shell(&mut app, ShellCommand::Submit);
        assert_eq!(sent(&mut commands), 0);
        edit(&mut app, "hello", 5);
        assert!(app.text_focus().unwrap().submit_enabled());
        shell(&mut app, ShellCommand::Submit);
        assert_eq!(sent(&mut commands), 1);
        assert!(!app.text_focus().unwrap().submit_enabled());

        // Room filter: matching rooms enable Open; unmatched filter disables Open.
        app.focus = Pane::Sidebar;
        assert!(app.text_focus().unwrap().submit_enabled());
        edit(&mut app, "zzzz-no-room-matches", 20);
        assert!(!app.text_focus().unwrap().submit_enabled());

        // Global search: empty (no hits, nothing pending) disables Search; typing arms
        // pending_at and enables Search; empty results disable Search; hits enable Open.
        let mut app = App::demo();
        app.modal = Some(Modal::GlobalSearch(
            crate::app::global_search::GlobalSearch::new(1),
        ));
        let focus = app.text_focus().unwrap();
        assert_eq!(focus.submit_label(), "Search");
        assert!(!focus.submit_enabled());
        edit(&mut app, "zzzz-missing", 12);
        assert!(app.text_focus().unwrap().submit_enabled());
        shell(&mut app, ShellCommand::Submit);
        let focus = app.text_focus().unwrap();
        assert_eq!(focus.submit_label(), "Search");
        assert!(!focus.submit_enabled());
        edit(&mut app, "event", 5);
        shell(&mut app, ShellCommand::Submit);
        let focus = app.text_focus().unwrap();
        assert_eq!(focus.submit_label(), "Open");
        assert!(focus.submit_enabled());

        // In-room search: empty query disables Find; non-empty enables Find.
        let (mut app, _commands) = demo();
        app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
        app.perform(Action::Search);
        assert!(!app.text_focus().unwrap().submit_enabled());
        edit(&mut app, "rust", 4);
        assert!(app.text_focus().unwrap().submit_enabled());

        // Command palette: matches enable Run; unmatched filter disables Run.
        let (mut app, _commands) = demo();
        app.perform(Action::OpenPalette);
        assert!(app.text_focus().unwrap().submit_enabled());
        edit(&mut app, "zzzz-no-command-matches", 23);
        assert!(!app.text_focus().unwrap().submit_enabled());

        // Emoji picker: empty results disable Pick.
        let (mut app, _commands) = demo();
        app.modal = Some(Modal::Emoji(EmojiPicker::for_reaction(
            0,
            "$event:example.org".into(),
        )));
        assert!(app.text_focus().unwrap().submit_enabled());
        edit(&mut app, "zzzz-no-emoji-matches", 21);
        assert!(!app.text_focus().unwrap().submit_enabled());

        // RoomInfo filter: blind filter disables Select.
        let (mut app, _commands) = demo();
        info(&mut app).details = Some(crate::matrix::RoomDetails {
            name: "Room".into(),
            members: vec![crate::matrix::RoomMember::default()],
            ..crate::matrix::RoomDetails::default()
        });
        assert!(app.text_focus().unwrap().submit_enabled());
        edit(&mut app, "zzzz-no-member-matches", 22);
        assert!(!app.text_focus().unwrap().submit_enabled());

        // RoomInfo filter: hidden when details are absent or Members filter is off-screen.
        let (mut app, _commands) = demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        let _ = info(&mut app);
        draw_at(&mut app, 36, 23);
        assert!(app.text_focus().is_none());
        info(&mut app).details = Some(crate::matrix::RoomDetails {
            name: "Room".into(),
            topic: "Long topic to push members below the fold on a phone.".into(),
            members: (0..4)
                .map(|i| crate::matrix::RoomMember {
                    user_id: format!("@u{i}:example.org"),
                    name: format!("User {i}"),
                    ..crate::matrix::RoomMember::default()
                })
                .collect(),
            ..crate::matrix::RoomDetails::default()
        });
        draw_at(&mut app, 36, 23);
        assert!(app.text_focus().is_none());
        info(&mut app).select(InfoRow::Member(0));
        draw_at(&mut app, 36, 23);
        assert_eq!(app.text_focus().map(|f| f.label()), Some("Filter"));

        // Tapping Members filter on a tall phone keeps the filter in view and focused
        // when the viewport shrinks (soft keyboard opening).
        let (mut app, _commands) = demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        info(&mut app).details = Some(crate::matrix::RoomDetails {
            name: "Room".into(),
            topic: "Long topic to push members below the fold when the keyboard opens.".into(),
            members: (0..4)
                .map(|i| crate::matrix::RoomMember {
                    user_id: format!("@u{i}:example.org"),
                    name: format!("User {i}"),
                    ..crate::matrix::RoomMember::default()
                })
                .collect(),
            ..crate::matrix::RoomDetails::default()
        });
        draw_at(&mut app, 41, 39);
        let filter_cell = app
            .hits
            .rect_of(HitId::Input(InputTarget::InfoFilter))
            .expect("Members filter visible at 41x39");
        press(
            &mut app,
            crate::input::MouseButton::Left,
            (filter_cell.x, filter_cell.y),
        );
        draw_at(&mut app, 41, 18);
        assert!(
            app.hits
                .rect_of(HitId::Input(InputTarget::InfoFilter))
                .is_some()
        );
        assert_eq!(app.text_focus().map(|f| f.label()), Some("Filter"));

        // Ignored users filter: empty matches disable Unignore.
        let (mut app, _commands) = demo();
        app.modal = Some(Modal::IgnoredUsers(IgnoredUsersPopup::new(&[
            "@ann:example.org".to_owned(),
        ])));
        assert!(app.text_focus().unwrap().submit_enabled());
        edit(&mut app, "zzzz", 4);
        assert!(!app.text_focus().unwrap().submit_enabled());
    }

    #[test]
    fn paste_target_debug_omits_room_id() {
        let (mut app, _commands) = demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        let secret_room = "!secret_room_id_999:example.org";
        app.rooms[0].id = secret_room.to_owned();
        app.focus = Pane::Composer;
        let target = app.current_paste_target().expect("composer paste target");
        let dbg = format!("{target:?}");
        assert!(
            !dbg.contains(secret_room),
            "PasteTarget Debug must never contain room_id: {dbg}"
        );
        assert!(dbg.contains("has_room: true"), "{dbg}");
    }

    #[test]
    fn auto_focus_enabled_only_for_keyboard_first_and_inline_edit_targets() {
        // Composer and Sidebar room filter never auto-focus.
        let (mut app, _commands) = demo();
        app.focus = Pane::Composer;
        assert!(!app.text_focus().unwrap().auto_focus());
        app.focus = Pane::Sidebar;
        assert!(!app.text_focus().unwrap().auto_focus());

        // Search and GlobalSearch auto-focus.
        app.focus = Pane::Timeline;
        app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
        app.perform(Action::Search);
        assert!(app.text_focus().unwrap().auto_focus());
        app.modal = Some(Modal::GlobalSearch(
            crate::app::global_search::GlobalSearch::new(1),
        ));
        assert!(app.text_focus().unwrap().auto_focus());

        // InfoEdit and DownloadDir auto-focus.
        let (mut app, _commands) = demo();
        info(&mut app).on_top = OnTop::Field(InfoRow::Topic, LineEdit::from("old"));
        assert!(app.text_focus().unwrap().auto_focus());

        let (mut app, _commands) = demo();
        let mut menu = SettingsMenu::select_on(
            crate::modal::Setting::DownloadDir,
            false,
            crate::platform::Platform::Terminal,
        );
        menu.editing = Some(LineEdit::from("~/Down"));
        app.modal = Some(Modal::Settings(menu));
        assert!(app.text_focus().unwrap().auto_focus());

        // Check every case in `cases()`: PaletteQuery, SearchQuery, GlobalSearchQuery,
        // InfoEdit, and Settings DownloadDir auto-focus; Composer, Sidebar filter,
        // RoomInfo filter, Login, Recovery, Emoji, Verify, New, PollForm, etc. are false.
        for case in cases() {
            let (mut app, _commands) = demo();
            (case.setup)(&mut app);
            let focus = app.text_focus().unwrap_or_else(|| panic!("{}", case.label));
            let expected = matches!(
                &app.modal,
                Some(Modal::Palette(_) | Modal::Search(_) | Modal::GlobalSearch(_))
            ) || matches!(
                &app.modal,
                Some(Modal::Settings(menu)) if menu.editing.is_some()
            ) || matches!(
                &app.modal,
                Some(Modal::RoomInfo(info)) if info.on_top.field().is_some()
            );
            assert_eq!(
                focus.auto_focus(),
                expected,
                "auto_focus mismatch for {}: {:?}",
                case.label,
                focus
            );
        }
    }

    #[test]
    fn account_password_uia_fields_use_login_password() {
        let (mut app, _commands) = demo();
        let mut form = crate::recovery::SetUpForm::new(false, false);
        form.step = crate::recovery::SetUpStep::Password {
            field: secret("pw"),
            rejected: false,
        };
        app.modal = keys(KeysStage::SetUp(form));
        let focus = app.text_focus().expect("KeysStage::SetUp password");
        assert_eq!(focus.kind(), LOGIN_PW);
        assert_eq!(focus.label(), "Password");
    }

    #[test]
    fn active_text_and_cursor_matches_checks_text_and_caret_without_copying() {
        let (mut app, _commands) = demo();
        app.on_event(InputEvent::Edit {
            text: "hello world".to_owned(),
            cursor: 5,
        });
        assert!(app.active_text_and_cursor_matches("hello world", 5));
        assert!(!app.active_text_and_cursor_matches("hello world", 11));
        assert!(!app.active_text_and_cursor_matches("hello", 5));

        app.perform(Action::Search);
        app.on_event(InputEvent::Edit {
            text: "rust".to_owned(),
            cursor: 2,
        });
        assert!(app.active_text_and_cursor_matches("rust", 2));
        assert!(!app.active_text_and_cursor_matches("rust", 4));
        assert!(!app.active_text_and_cursor_matches("other", 2));
    }

    #[test]
    fn a_shell_is_told_the_room_filter_and_the_emoji_search_from_other_fields() {
        let (mut app, _commands) = demo();
        let place = |app: &App| app.text_focus().map(|focus| focus.place());
        app.set_focus(Pane::Composer);
        assert_eq!(place(&app), Some(TextPlace::Other));
        app.set_focus(Pane::Sidebar);
        assert_eq!(place(&app), Some(TextPlace::RoomList));
        app.set_focus(Pane::Composer);
        app.perform(Action::OpenPalette);
        assert_eq!(place(&app), Some(TextPlace::Other));
        app.close_modal();
        app.perform(Action::OpenEmoji);
        assert_eq!(place(&app), Some(TextPlace::EmojiSearch));
    }

    #[test]
    fn the_keys_are_the_room_lists_again_when_its_filter_is_emptied() {
        let (mut app, _commands) = demo();
        let place = |app: &App| app.text_focus().map(|focus| focus.place());
        let press = |app: &mut App, code| {
            app.on_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        };
        let edit = |app: &mut App, text: &str| {
            app.on_event(InputEvent::Edit {
                text: text.to_owned(),
                cursor: text.len(),
            });
        };
        app.set_focus(Pane::Sidebar);
        for opened in [false, true] {
            if opened {
                app.perform(Action::FocusRoomFilter);
                assert_eq!(place(&app), Some(TextPlace::RoomFilter));
            }
            press(&mut app, KeyCode::Char('e'));
            assert_eq!(place(&app), Some(TextPlace::RoomFilter));
            press(&mut app, KeyCode::Backspace);
            assert_eq!(place(&app), Some(TextPlace::RoomList));
            app.on_event(InputEvent::Paste("e".to_owned()));
            assert_eq!(place(&app), Some(TextPlace::RoomFilter));
            press(&mut app, KeyCode::Esc);
            assert_eq!(place(&app), Some(TextPlace::RoomList));
            edit(&mut app, "é");
            assert_eq!(place(&app), Some(TextPlace::RoomFilter));
            edit(&mut app, "");
            assert_eq!(place(&app), Some(TextPlace::RoomList));
            // A phone keeps its keyboard open all the same.
            assert!(app.text_focus().unwrap().auto_focus());
        }
        // Opened, and given up with Escape where there is no chat to go back to.
        app.perform(Action::CloseChat);
        assert_eq!(place(&app), Some(TextPlace::RoomList));
        app.perform(Action::FocusRoomFilter);
        assert_eq!(place(&app), Some(TextPlace::RoomFilter));
        press(&mut app, KeyCode::Esc);
        assert_eq!(place(&app), Some(TextPlace::RoomList));
    }

    #[test]
    fn room_filter_auto_focus_tracks_explicit_activation() {
        use crate::input::{MouseButton, MouseEvent, MouseEventKind};
        use crate::ui::hit::HitId;

        let click = |app: &mut App, x: u16, y: u16| {
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            }));
        };
        let room_filter_focus = |app: &App| {
            let focus = app.text_focus().expect("RoomFilter focus");
            assert_eq!(focus.label(), "Filter rooms");
            focus
        };

        // Action::FocusRoomFilter ("Find a room") activates auto_focus both with an open
        // chat and when chat_closed == true.
        let (mut app, _commands) = demo();
        app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
        app.perform(Action::FocusRoomFilter);
        assert!(app.room_filter_active());
        assert!(room_filter_focus(&app).auto_focus());

        app.perform(Action::CloseChat);
        assert!(app.chat_closed);
        assert!(!app.room_filter_active());
        assert!(!room_filter_focus(&app).auto_focus());

        app.perform(Action::FocusRoomFilter);
        assert!(app.chat_closed);
        assert!(app.room_filter_active());
        assert!(room_filter_focus(&app).auto_focus());

        // Passive entry via Action::Focus(Pane::Sidebar) clears auto_focus.
        app.perform(Action::Focus(Pane::Sidebar));
        assert!(!app.room_filter_active());
        assert!(!room_filter_focus(&app).auto_focus());

        // Opening a room and switching to Composer clears it; passive Focus(Sidebar)
        // on an open chat stays false.
        app.open_room(0);
        assert!(!app.chat_closed);
        assert!(!app.room_filter_active());
        app.perform(Action::FocusRoomFilter);
        assert!(app.room_filter_active());
        app.open_room(0);
        assert!(!app.room_filter_active());
        app.perform(Action::FocusRoomFilter);
        assert!(app.room_filter_active());
        app.set_focus(Pane::Composer);
        assert!(!app.room_filter_active());
        app.perform(Action::Focus(Pane::Sidebar));
        assert!(!app.room_filter_active());
        assert!(!room_filter_focus(&app).auto_focus());

        // Clicking HitId::RoomFilter activates it; clicking empty HitId::Pane(Sidebar)
        // clears it.
        let backend = ratatui::backend::TestBackend::new(100, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let filter_rect = app.hits.rect_of(HitId::RoomFilter).expect("RoomFilter hit");
        let empty_sidebar = (0..30u16)
            .flat_map(|row| (0..100u16).map(move |col| (col, row)))
            .find(|&(col, row)| app.hits.at(col, row) == Some(HitId::Pane(Pane::Sidebar)))
            .expect("empty sidebar pane hit");
        click(&mut app, filter_rect.x, filter_rect.y);
        assert!(app.room_filter_active());
        assert!(room_filter_focus(&app).auto_focus());
        click(&mut app, empty_sidebar.0, empty_sidebar.1);
        assert!(!app.room_filter_active());
        assert!(!room_filter_focus(&app).auto_focus());

        // ShellCommand::FocusText, InputEvent::Edit, key typing, and paste on RoomFilter
        // activate auto_focus.
        app.on_event(InputEvent::Shell(ShellCommand::FocusText));
        assert!(app.room_filter_active());
        assert!(room_filter_focus(&app).auto_focus());
        assert!(app.clear_room_filter_active());
        assert!(!app.clear_room_filter_active());
        assert!(!room_filter_focus(&app).auto_focus());

        app.on_event(InputEvent::Edit {
            text: "de".to_owned(),
            cursor: 2,
        });
        assert!(app.room_filter_active());
        assert!(room_filter_focus(&app).auto_focus());

        assert!(app.clear_room_filter_active());
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('s'),
            KeyModifiers::NONE,
        )));
        assert!(app.room_filter_active());
        assert!(room_filter_focus(&app).auto_focus());

        assert!(app.clear_room_filter_active());
        app.on_event(InputEvent::Paste("ig".to_owned()));
        assert!(app.room_filter_active());
        assert!(room_filter_focus(&app).auto_focus());

        // Opening Palette over an active RoomFilter and closing with Esc preserves
        // auto_focus == true; over a passive RoomFilter it stays false.
        app.perform(Action::OpenPalette);
        assert!(matches!(app.modal, Some(Modal::Palette(_))));
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )));
        assert!(app.modal.is_none());
        assert!(app.room_filter_active());
        assert!(room_filter_focus(&app).auto_focus());

        // Opening Search ("Find in room") over an active RoomFilter and closing with Esc
        // preserves auto_focus == true.
        app.perform(Action::Search);
        assert!(matches!(app.modal, Some(Modal::Search(_))));
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )));
        assert!(app.modal.is_none());
        assert!(app.room_filter_active());
        assert!(room_filter_focus(&app).auto_focus());

        // Passive RoomFilter (CloseChat) through Palette -> Esc stays auto_focus == false.
        app.perform(Action::CloseChat);
        assert!(!app.room_filter_active());
        app.perform(Action::OpenPalette);
        assert!(matches!(app.modal, Some(Modal::Palette(_))));
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )));
        assert!(app.modal.is_none());
        assert!(!app.room_filter_active());
        assert!(!room_filter_focus(&app).auto_focus());

        // reset_session clears filter_active.
        app.perform(Action::FocusRoomFilter);
        assert!(app.room_filter_active());
        app.reset_session();
        assert!(!app.room_filter_active());
    }

    #[test]
    fn login_edit_line_clears_error_when_text_changes() {
        let mut app = App::demo();
        let mut form = crate::modal::LoginForm::new(None);
        form.set_attempt_error("Bad homeserver".to_owned());
        app.modal = Some(Modal::Login(form));
        let target = LineTarget::Input(InputTarget::Login(0));
        // Editing to the existing value ("matrix.org") does not change the field.
        let _ = app.edit_line(target, "matrix.org", 10);
        assert!(matches!(
            &app.modal,
            Some(Modal::Login(form)) if form.error.as_deref() == Some("Bad homeserver")
        ));
        // Changing the text clears the stale attempt error.
        let _ = app.edit_line(target, "example.org", 11);
        match &app.modal {
            Some(Modal::Login(form)) => assert_eq!(form.error, None),
            other => panic!("expected login modal: {other:?}"),
        }

        // NeedLogin and blocked errors stay visible while editing.
        app.modal = Some(Modal::Login(crate::modal::LoginForm::new(Some(
            "Session ended".to_owned(),
        ))));
        let _ = app.edit_line(target, "example.org", 11);
        assert!(matches!(
            &app.modal,
            Some(Modal::Login(form)) if form.error.as_deref() == Some("Session ended")
        ));
        app.modal = Some(Modal::Login(crate::modal::LoginForm::blocked(
            crate::matrix::Hold::Keyring,
            "Keyring locked".to_owned(),
        )));
        let _ = app.edit_line(target, "example.org", 11);
        assert!(matches!(
            &app.modal,
            Some(Modal::Login(form)) if form.error.as_deref() == Some("Keyring locked")
        ));
    }

    #[test]
    fn is_text_hit_matches_poll_add_answer_only() {
        let mut app = App::demo();
        let form = crate::modal::PollFormPopup::create("!room:example.org".into(), "");
        let slots = form.slots();
        let add_idx = slots
            .iter()
            .position(|slot| *slot == crate::modal::PollFormSlot::AddAnswer)
            .expect("AddAnswer slot");
        let kind_idx = slots
            .iter()
            .position(|slot| *slot == crate::modal::PollFormSlot::Kind)
            .expect("Kind slot");
        let submit_idx = slots
            .iter()
            .position(|slot| *slot == crate::modal::PollFormSlot::Submit)
            .expect("Submit slot");
        let cancel_idx = slots
            .iter()
            .position(|slot| *slot == crate::modal::PollFormSlot::Cancel)
            .expect("Cancel slot");
        app.modal = Some(Modal::PollForm(form));
        app.hits.clear();
        app.hits.add(
            ratatui::layout::Rect::new(0, 0, 12, 1),
            crate::ui::hit::HitId::PollFormSlot(add_idx),
        );
        app.hits.add(
            ratatui::layout::Rect::new(0, 1, 12, 1),
            crate::ui::hit::HitId::PollFormSlot(kind_idx),
        );
        app.hits.add(
            ratatui::layout::Rect::new(0, 2, 12, 1),
            crate::ui::hit::HitId::PollFormSlot(submit_idx),
        );
        app.hits.add(
            ratatui::layout::Rect::new(0, 3, 12, 1),
            crate::ui::hit::HitId::PollFormSlot(cancel_idx),
        );
        assert!(app.is_text_hit(2, 0));
        assert!(!app.is_text_hit(2, 1));
        assert!(!app.is_text_hit(2, 2));
        assert!(!app.is_text_hit(2, 3));
    }
}
