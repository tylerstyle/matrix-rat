//! What a shell's own text field is told of the field it stands for: what is in it, where the caret
//! is, what it is for (a password, a name, a message) and what Enter does there. The browser picks
//! the phone's keyboard by it, and lets a password manager fill in only what is a password.

use std::fmt;

use zeroize::Zeroizing;

/// The text target a shell's own text field mirrors: what it holds, where its caret
/// is, and what it is for. From [`App::text_focus`](crate::app::App::text_focus); compared with
/// what the field shows after each event, so equal values mean nothing to write.
#[derive(Clone, PartialEq, Eq)]
pub struct TextFocus {
    pub(super) kind: TextKind,
    pub(super) label: &'static str,
    /// Wiped when dropped: it may be a password, a passphrase or the recovery key, and
    /// is a copy of the text the field keeps (and wipes) itself.
    pub(super) text: Zeroizing<String>,
    pub(super) cursor: usize,
    pub(super) submit: &'static str,
    pub(super) submit_enabled: bool,
    pub(super) enter: EnterHint,
    pub(super) focused: bool,
    pub(super) auto_focus: bool,
    pub(super) one_row: bool,
    pub(super) place: TextPlace,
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
    /// [`ShellCommand::Submit`](crate::input::ShellCommand::Submit) does here.
    pub fn submit_label(&self) -> &'static str {
        self.submit
    }

    /// Whether [`ShellCommand::Submit`](crate::input::ShellCommand::Submit) currently does
    /// something for this target. When `false`, `mr.text_field=always`'s button is shown greyed out
    /// and ignores taps.
    pub fn submit_enabled(&self) -> bool {
        self.submit_enabled
    }

    /// What the Enter key of an on-screen keyboard says for the target.
    pub fn enter_hint(&self) -> EnterHint {
        self.enter
    }

    /// Whether the field takes what is typed. Not while the messages have the focus:
    /// the field shows the draft then, but a letter typed is not to reach the messages'
    /// one-key actions; a tap on the field sends
    /// [`ShellCommand::FocusText`](crate::input::ShellCommand::FocusText) first.
    pub fn focused(&self) -> bool {
        self.focused
    }

    /// Whether opening or switching to this field should auto-focus the native text
    /// control (opening a mobile soft keyboard) without a direct tap on the field. A keyboard
    /// that is open then stays open after a tap on anything else, too. The message box asks for
    /// it while the user writes there (`writing.rs`).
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

#[cfg(test)]
mod tests;
