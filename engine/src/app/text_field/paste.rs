//! Everything that is pasted: by the terminal, by the browser, with the "Paste text" buttons and the
//! key bar's Paste. For the buttons only the shell can read the clipboard, and it answers later.
//! So the app notes which field the text was asked for (`PasteTarget`), and by the time it comes
//! that must still be the field with the keys. A picture from the clipboard is in
//! `paste_picture.rs`, dropped files are in `attach.rs`.

use super::focused::{Focused, Target};
use crate::action::Pane;
use crate::app::App;
use crate::input::InputEvent;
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

    /// Delivers text returned asynchronously by `OsRequest::ReadClipboard { id }`. Matches
    /// `id` against `pending_pastes`: an unknown/evicted/cleared `id` is wiped and dropped
    /// silently; a matched `id` whose active text target changed shows a cancellation toast;
    /// an empty clipboard shows an empty toast.
    pub fn on_clipboard_paste(&mut self, id: u64, text: String) {
        let mut text = zeroize::Zeroizing::new(text);
        let Some(pos) = self
            .pending_pastes
            .iter()
            .position(|(req_id, _)| *req_id == id)
        else {
            return;
        };
        let Some((_, expected)) = self.pending_pastes.remove(pos) else {
            return;
        };
        let current = self.current_paste_target();
        if current.as_ref() != Some(&expected) {
            self.show_toast("Paste cancelled: another field is active");
            self.dirty = true;
            return;
        }
        if expected.pastes_nothing(&text) {
            self.show_toast("The clipboard is empty");
            self.dirty = true;
            return;
        }
        // It is the paste that was asked for, as if the text had been there at once.
        self.on_event(InputEvent::Paste(std::mem::take(&mut *text)));
    }

    /// The shell could not read text from the clipboard (`OsRequest::ReadClipboard { id }`
    /// refused or unavailable on plain http). Drops silently if `id` is no longer pending.
    pub fn on_paste_failed(&mut self, id: u64) {
        let Some(pos) = self
            .pending_pastes
            .iter()
            .position(|(req_id, _)| *req_id == id)
        else {
            return;
        };
        let _ = self.pending_pastes.remove(pos);
        self.show_toast("Could not read clipboard");
        self.dirty = true;
    }

    /// Clears all pending clipboard reads if a modal that asked for one has closed or
    /// changed to a different modal.
    pub(in crate::app) fn prune_pending_pastes(&mut self) {
        if self.pending_pastes.is_empty() {
            return;
        }
        let current_modal = self.modal.as_ref().map(std::mem::discriminant);
        let modal_closed = self
            .pending_pastes
            .iter()
            .any(|(_, target)| target.modal().is_some() && target.modal() != current_modal);
        if modal_closed {
            self.pending_pastes.clear();
        }
    }

    pub(in crate::app) fn on_paste(&mut self, raw: &str) {
        self.dirty = true;
        // Single-pass newline normalization into a zeroized buffer so pasted passwords,
        // passphrases, and recovery keys never leave unzeroized copies on the heap.
        let mut text = zeroize::Zeroizing::new(String::with_capacity(raw.len()));
        let mut chars = raw.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\r' {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                text.push('\n');
            } else {
                text.push(ch);
            }
        }
        let first_line = text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("");
        match &mut self.modal {
            Some(Modal::Login(form)) => {
                if let Some(code) = &mut form.code {
                    if let Some(digits) = code.digits_mut() {
                        digits.edit(|field| field.paste(first_line));
                    }
                } else if form.busy.is_none()
                    && let Some(field) = form.field_mut()
                    && field.paste(first_line).changed()
                {
                    form.clear_attempt_error();
                }
                return;
            }
            // Its key went to its field before this (`paste_secret`), or is at work.
            Some(Modal::Recovery(_)) => return,
            Some(Modal::Emoji(picker)) => {
                if picker.query.paste(first_line).changed() {
                    picker.refilter();
                }
                return;
            }
            Some(Modal::Settings(menu)) => {
                if let Some(typed) = &mut menu.editing {
                    typed.paste(first_line);
                }
                return;
            }
            Some(Modal::Verify(popup)) => return popup.still_typed(),
            Some(Modal::Palette(palette)) => {
                if palette.query.paste(first_line).changed() {
                    palette.on_query_changed();
                }
                return;
            }
            Some(Modal::Search(_)) => return self.search_paste(first_line),
            Some(Modal::GlobalSearch(_)) => return self.global_search_paste(first_line),
            Some(Modal::New(_) | Modal::RoomInfo(_)) => {
                return self.on_manage_paste(&text, first_line);
            }
            // A paste is not an answer to a menu or quick-react pill.
            Some(Modal::Menu(_) | Modal::QuickReact(_)) => return,
            Some(Modal::Keybinds(_)) => return,
            Some(Modal::IgnoredUsers(_)) => return self.on_ignored_users_paste(first_line),
            Some(Modal::Report(_)) => return self.on_report_paste(first_line),
            Some(Modal::ReasonConfirm(_)) => return self.on_reason_confirm_paste(first_line),
            Some(Modal::PollForm(_)) => return self.on_poll_form_paste(first_line),
            Some(Modal::PollVote(_)) => return,
            Some(Modal::Stickers(_)) => return self.on_stickers_paste(first_line),
            Some(Modal::Threads(_)) => return self.on_threads_paste(first_line),
            Some(Modal::Keywords(_)) => return self.on_keywords_paste(first_line),
            Some(Modal::Saved(_)) => return self.on_saved_paste(first_line),
            Some(Modal::Sessions(_) | Modal::Keys(_)) => {
                return self.on_devices_paste(&text, first_line);
            }
            Some(
                Modal::Pinned(_)
                | Modal::Details(_)
                | Modal::Identities(_)
                | Modal::Doctor(_)
                | Modal::CrashNote(_)
                | Modal::Collect(_)
                | Modal::Gallery(_)
                | Modal::Toast(_),
            ) => {
                return;
            }
            Some(Modal::UserInfo(_)) => return self.on_user_info_paste(first_line),
            Some(Modal::OwnProfile(_)) => return self.on_own_profile_paste(&text, first_line),
            None => {}
        }
        // The picture viewer and the help cover the composer: nothing is pasted
        // (or attached) where it cannot be seen.
        if self.help_open || self.images.viewer_open() || self.video_open() {
            return;
        }
        self.cancel_pending_jump();
        // Files dropped on the terminal arrive as a paste of their paths.
        if self.attach_pasted(&text, first_line) {
            return;
        }
        match self.focus {
            Pane::Sidebar => {
                if self.sidebar.filter.paste(first_line).changed() {
                    self.sidebar.filter_active = true;
                    self.sidebar.filter_opened = false;
                    self.sidebar.cursor = 0;
                    self.sidebar.reveal_cursor = true;
                }
            }
            Pane::Timeline | Pane::Composer => {
                self.set_focus(Pane::Composer);
                self.insert_composer_text(&text);
                self.allow_text_edit_reopen_completion();
            }
        }
    }
}

#[cfg(test)]
mod tests;
