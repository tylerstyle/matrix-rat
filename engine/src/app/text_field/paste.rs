//! Everything that is pasted: by the terminal, by the browser, with the "Paste text" buttons and the
//! key bar's Paste. For the buttons only the shell can read the clipboard, and it answers later.
//! So the app notes which field the text was asked for (`PasteTarget`), and by the time it comes
//! that must still be the field with the keys. A picture from the clipboard is in
//! `paste_picture.rs`, dropped files are in `attach.rs`.

use super::focused::{Focused, LineTarget, Target};
use super::kinds::TextKind;
use crate::action::Pane;
use crate::app::App;
use crate::app::fs_query::{DropFileTarget, FsQuery, FsQueryKind, PendingDropFile};
use crate::devices::KeysStage;
use crate::input::InputEvent;
use crate::manage::SettingSubview;
use crate::modal::Modal;
use crate::people::OwnProfilePopup;
use crate::time::Instant;
use crate::ui::hit::InputTarget;

/// Maximum number of concurrent in-flight `OsRequest::ReadClipboard` requests remembered
/// before the oldest entry is evicted.
const MAX_PENDING_PASTES: usize = 4;

/// Identifies the exact text target (modal + field + composer room/thread) active when an
/// asynchronous `OsRequest::ReadClipboard` was requested, so a late `readText()` answer
/// cannot paste a secret into another field after Tab, Esc, or navigation.
#[derive(Clone, PartialEq, Eq)]
pub(in crate::app) struct PasteTarget {
    pub(super) modal: Option<std::mem::Discriminant<Modal>>,
    pub(super) target: Target,
    pub(super) label: &'static str,
    pub(super) kind: TextKind,
    /// The page of the keys' window. The passphrase of an export and that of an import have the
    /// same place there and the same name.
    pub(super) keys_page: Option<std::mem::Discriminant<KeysStage>>,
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
            .field("kind", &self.kind)
            .field("keys_page", &self.keys_page)
            .field("has_room", &self.room_id.is_some())
            .field("thread_open", &self.thread_open)
            .finish()
    }
}

impl PasteTarget {
    /// Whether a paste of `text` puts nothing there. Blank text only means something in a message,
    /// and in a password: that may be made of spaces ([`App::paste_into_line`]).
    pub(in crate::app) fn pastes_nothing(&self, text: &str) -> bool {
        match self.kind {
            TextKind::Composer => text.is_empty(),
            TextKind::RECOVERY_KEY | TextKind::Line(_) => text.trim().is_empty(),
            TextKind::Secret { .. } => text.split(['\n', '\r']).all(str::is_empty),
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
        let kind = self.text_focus()?.kind();
        let modal = self.modal.as_ref().map(std::mem::discriminant);
        let keys_page = match &self.modal {
            Some(Modal::Keys(popup)) => Some(std::mem::discriminant(&popup.stage)),
            _ => None,
        };
        let (room_id, thread_open) = if matches!(target, Target::Composer { .. }) {
            (self.room_id(), self.thread_open())
        } else {
            (None, false)
        };
        Some(PasteTarget {
            modal,
            target,
            label,
            kind,
            keys_page,
            room_id,
            thread_open,
        })
    }

    /// Records the active text target with a fresh request ID and pushes
    /// `OsRequest::ReadClipboard { id }`, evicting the oldest pending entry if the cap
    /// (`MAX_PENDING_PASTES`) is already full.
    pub(in crate::app) fn request_clipboard_paste(&mut self) {
        if let Some(target) = self.current_paste_target() {
            while self.pending_pastes.len() >= MAX_PENDING_PASTES {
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

    /// A text was pasted, whoever brought it: the terminal, the browser, or a button here that
    /// asked for the clipboard. In a window it goes into the field with the keys, else into the
    /// message, or the filter of the room list. This is the only way for pasted text, so what
    /// holds for a password ([`Self::paste_into_line`]) holds however it comes.
    pub(in crate::app) fn on_paste(&mut self, raw: &str) {
        self.dirty = true;
        // One kind of line end, into a buffer that is wiped and never grows: it may be a
        // password, and none of it is to stay behind in memory.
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
        if self.modal.is_some() {
            if !self.take_dropped_file(&text, first_line) {
                self.paste_into_line(&text, first_line);
            }
            return;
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
                self.edit_line(LineTarget::RoomFilter, |field| field.paste(first_line));
            }
            Pane::Timeline | Pane::Composer => {
                self.set_focus(Pane::Composer);
                self.insert_composer_text(&text);
                self.allow_text_edit_reopen_completion();
            }
        }
    }

    /// Puts a pasted `text` into the open window's field. What it takes of it depends on the
    /// field: a message all of it, a recovery key all its lines, on one. A password or a
    /// passphrase its first line that is not empty, with every space: they may belong to it.
    /// Any other field takes `first_line`, which has none around it.
    ///
    /// Without a field that takes text now it goes nowhere. It may be a password that comes too
    /// late, so it is not put anywhere else, and nothing is said of it.
    fn paste_into_line(&mut self, text: &str, first_line: &str) {
        let Some(target) = self.line_for_paste() else {
            // Somebody is typing, and not at this window: its Enter waits a moment.
            if let Some(Modal::Verify(popup)) = &mut self.modal {
                popup.still_typed();
            }
            return;
        };
        let recovery_key = self.asks_for_recovery_key();
        let outcome = self.edit_line(target, |field| {
            if field.is_message() {
                field.paste(text)
            } else if recovery_key {
                field.paste(&key_on_one_line(text))
            } else if field.is_secret() {
                field.paste(text.trim_start_matches('\n'))
            } else {
                field.paste(first_line)
            }
        });
        // (From a button of the same window, say.)
        if outcome.changed() {
            self.focus_line(target);
        }
    }

    /// The field of the open window that a paste goes into: the one with the keys, and some that
    /// typing would not reach just now.
    fn line_for_paste(&self) -> Option<InputTarget> {
        match &self.modal {
            // There is one text in these windows, so there is no doubt where it belongs. (A key
            // is different: on a button, Space presses it.)
            Some(Modal::Report(_)) => return Some(InputTarget::ReportReason),
            Some(Modal::ReasonConfirm(_)) => return Some(InputTarget::ReasonConfirm),
            // A browser has a search field of its own there, of which `focused_text` says nothing.
            Some(Modal::Emoji(_)) => return Some(InputTarget::EmojiQuery),
            // Nor of the members' filter while it cannot be used on a phone. Keys go there all
            // the same.
            Some(Modal::RoomInfo(info)) if !info.on_top.is_open() => {
                return Some(InputTarget::InfoFilter);
            }
            _ => {}
        }
        match self.text_target()? {
            Target::Line(LineTarget::Input(target)) => Some(target),
            Target::Line(LineTarget::RoomFilter) | Target::Composer { .. } => None,
        }
    }

    /// Files that are dropped on the terminal arrive as a paste of their paths. A window that
    /// asks for a file takes one, wherever in it the keys are; the form for a file of keys only
    /// while its name is typed, since the field beside it takes a passphrase. The file is looked
    /// at first (a slow disk would hold up the app), and the window hears of it in its
    /// `finish_…_drop`. True if that is under way.
    fn take_dropped_file(&mut self, text: &str, first_line: &str) -> bool {
        // In the browser no text names a file: files come through `on_files`.
        if self.platform.is_browser() || !crate::upload::looks_like_dropped_paths(text) {
            return false;
        }
        let looking = || Some("Looking…".to_owned());
        let (target, focus, field) = match &mut self.modal {
            Some(Modal::OwnProfile(form)) if form.busy.is_none() => {
                form.error = None;
                form.notice = looking();
                let field = match form.focus {
                    OwnProfilePopup::NAME_INPUT => &form.display_name,
                    _ => &form.avatar_path,
                };
                (DropFileTarget::OwnProfile, form.focus, field)
            }
            Some(Modal::RoomInfo(info)) if info.busy.is_none() => match info.on_top.page_mut() {
                Some(SettingSubview::Picture {
                    path,
                    focus,
                    error,
                    notice,
                    ..
                }) => {
                    *error = None;
                    *notice = looking();
                    (DropFileTarget::RoomPicture, *focus, &*path)
                }
                _ => return false,
            },
            Some(Modal::Keys(popup)) => {
                let KeysStage::Import(form) = &mut popup.stage else {
                    return false;
                };
                let waits = form.request.is_some() || self.fs_queries.import_stat.is_some();
                if form.focus != 0 || waits {
                    return false;
                }
                form.error = None;
                (DropFileTarget::KeysImport, 0, &form.path)
            }
            _ => return false,
        };
        let field_snapshot = field.as_str().to_owned();
        let id = self.fs_queries.alloc_id();
        self.fs_queries.drop_single_file = Some(PendingDropFile {
            id,
            started_at: Instant::now(),
            modal_gen: self.modal_gen,
            target,
            focus,
            field_snapshot,
        });
        self.dispatch_fs_query(FsQuery {
            id,
            kind: FsQueryKind::DropSingleFile {
                target,
                full_text: text.to_owned(),
                first_line: first_line.to_owned(),
            },
        });
        true
    }
}

/// A pasted recovery key as its field, which has one line, takes it. Copied from where it
/// was wrapped it comes in several, and the space between its groups means nothing: they
/// are put together. One that came on a single line stays as it is. The copy is wiped, and
/// its buffer never grows (that would leave part of the key behind).
fn key_on_one_line(raw: &str) -> zeroize::Zeroizing<String> {
    let lines = || {
        raw.split(['\n', '\r'])
            .filter(|line| !line.trim().is_empty())
    };
    let wrapped = lines().nth(1).is_some();
    let mut key = zeroize::Zeroizing::new(String::with_capacity(raw.len()));
    for line in lines() {
        if !key.is_empty() {
            key.push(' ');
        }
        key.push_str(if wrapped { line.trim() } else { line });
    }
    key
}

#[cfg(test)]
mod tests;
