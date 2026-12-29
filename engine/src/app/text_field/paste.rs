//! The "Paste text" buttons and the key bar's Paste. Only the shell can read the clipboard, and it
//! answers later. So the app notes which field the text was asked for (`PasteTarget`), and by the
//! time it comes that must still be the field with the keys.

use super::focused::{Focused, Target};
use crate::app::App;
use crate::modal::Modal;

/// Identifies the exact text target (modal + field + composer room/thread) active when an
/// asynchronous `OsRequest::ReadClipboard` was requested, so a late `readText()` answer
/// cannot paste a secret into another field after Tab, Esc, or navigation.
#[derive(Clone, PartialEq, Eq)]
pub(in crate::app) struct PasteTarget {
    pub(super) modal: Option<std::mem::Discriminant<Modal>>,
    pub(super) target: Target,
    pub(super) label: &'static str,
    pub(super) room_id: Option<String>,
    pub(super) thread_open: bool,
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
    pub(in crate::app) fn is_composer(&self) -> bool {
        matches!(self.target, Target::Composer { .. })
    }

    /// Whether a paste of `text` puts nothing there: blank text only means something in a
    /// message.
    pub(in crate::app) fn pastes_nothing(&self, text: &str) -> bool {
        if self.is_composer() {
            text.is_empty()
        } else {
            text.trim().is_empty()
        }
    }

    pub(in crate::app) fn modal(&self) -> Option<std::mem::Discriminant<Modal>> {
        self.modal
    }
}

impl App {
    /// Whether a text target is currently focused and accepts pasted text (composer,
    /// one-line field, or secret field), without cloning any field text.
    pub(crate) fn text_paste_available(&self) -> bool {
        matches!(
            self.focused_text(),
            Some(Focused::Composer { focused: true, .. } | Focused::Line { .. })
        )
    }

    /// Snapshot of the currently active text target for guarding asynchronous clipboard
    /// reads (`OsRequest::ReadClipboard`).
    pub(in crate::app) fn current_paste_target(&self) -> Option<PasteTarget> {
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
    pub(in crate::app) fn request_clipboard_paste(&mut self) {
        if let Some(target) = self.current_paste_target() {
            while self.pending_pastes.len() >= crate::app::MAX_PENDING_PASTES {
                self.pending_pastes.pop_front();
            }
            let id = self.next_paste_id;
            self.next_paste_id = self.next_paste_id.wrapping_add(1).max(1);
            self.pending_pastes.push_back((id, target));
            self.os_requests
                .push(crate::app::OsRequest::ReadClipboard { id });
        }
    }
}

#[cfg(test)]
mod tests;
