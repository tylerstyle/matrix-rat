//! The windows that only show a text until they are closed: the note of a crash, and a message of
//! the status line that did not fit there or must not pass by unread.

use crate::time::Instant;
use crate::verify::GUARD;

/// Scrollable local crash note from a previous run (`Action::ShowCrashNote`).
#[derive(Clone, PartialEq, Eq)]
pub struct CrashNotePopup {
    pub note: crate::crash::CrashNote,
    pub lines: crate::scroll::Text,
}

impl CrashNotePopup {
    pub fn new(note: crate::crash::CrashNote) -> Self {
        Self {
            note,
            lines: crate::scroll::Text::default(),
        }
    }
}

/// Hand-written: keeps popup debug logs minimal and structural.
impl std::fmt::Debug for CrashNotePopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CrashNotePopup")
            .field("platform", &self.note.platform)
            .field("part", &self.note.part)
            .field("scroll", &self.lines.scroll)
            .finish_non_exhaustive()
    }
}

/// Text in a window of its own, until it is closed: the whole of a status-line toast that was
/// cut off, opened by tapping it, or something that must not pass by unread, which opens by
/// itself.
#[derive(Clone, PartialEq, Eq)]
pub struct ToastPopup {
    pub text: String,
    /// When it opened, if it did so by itself: it closes only [`GUARD`] after that, so that a
    /// key meant for what was there before does not close it unread. And never by a key that
    /// somebody presses who goes on writing.
    unasked: Option<Instant>,
    pub lines: crate::scroll::Text,
}

impl ToastPopup {
    /// Opened by the user.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            unasked: None,
            lines: crate::scroll::Text::default(),
        }
    }

    /// Opened by itself.
    pub fn unasked(text: impl Into<String>) -> Self {
        Self {
            unasked: Some(Instant::now()),
            ..Self::new(text)
        }
    }

    /// The user did not ask for it.
    pub fn is_unasked(&self) -> bool {
        self.unasked.is_some()
    }

    /// Nobody can have read it yet.
    pub fn just_opened(&self) -> bool {
        self.unasked.is_some_and(|since| since.elapsed() < GUARD)
    }

    /// The guard time is over.
    #[cfg(test)]
    pub fn settle(&mut self) {
        self.unasked = self.unasked.and_then(|since| since.checked_sub(GUARD));
    }
}

/// Hand-written: toast text stays out of debug logs.
impl std::fmt::Debug for ToastPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToastPopup")
            .field("text_bytes", &self.text.len())
            .finish()
    }
}
