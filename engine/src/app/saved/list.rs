//! The popup with the saved messages of all rooms: its keys (those of the form for a reminder too),
//! going to a message, taking one off the list. The list may change while the popup is open, so the
//! highlight stays with its message and not with its row.

use crate::app::App;
use crate::input::{KeyCode, KeyModifiers};
use crate::modal::Modal;
use crate::saved::{RemindForm, Reminder, SavedItem, SavedPopup, Stage};
use crate::ui::hit::InputTarget;

impl App {
    /// The saved messages of all rooms. A due reminder is selected, if there is one.
    pub(in crate::app) fn open_saved_list(&mut self) {
        let now = self.bookmarks.clock.now_secs();
        let mut popup = SavedPopup::list();
        popup.place.selected = self
            .bookmarks
            .store
            .items()
            .iter()
            .position(|item| matches!(item.reminder(now), Reminder::Due(_)))
            .unwrap_or(0);
        self.open_modal(Modal::Saved(popup));
        self.saved_fetch_visible();
    }

    pub(in crate::app) fn on_saved_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let Some(Modal::Saved(popup)) = &mut self.modal else {
            return;
        };
        if let Stage::Remind(form) = &mut popup.stage {
            let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
            #[expect(
                clippy::wildcard_enum_match_arm,
                reason = "input events stand in for the terminal's (crate::input)"
            )]
            match code {
                KeyCode::Enter => self.accept_reminder(),
                // Typing anywhere in the form types a time.
                KeyCode::Char(_) if plain && form.selected != RemindForm::TYPED => {
                    self.focus_line(InputTarget::Reminder);
                    self.type_in(InputTarget::Reminder, code, mods);
                }
                _ if form.selected == RemindForm::TYPED => {
                    self.type_in(InputTarget::Reminder, code, mods);
                }
                _ => {}
            }
            return;
        }
        match (code, mods) {
            (KeyCode::Enter, _) => {
                if self.row_key_counts() {
                    self.activate_saved(None);
                }
            }
            (KeyCode::Delete, _) => {
                if self.row_key_counts() {
                    self.remove_saved(None);
                }
            }
            (KeyCode::Char('r'), KeyModifiers::NONE) => self.open_saved_form(None),
            _ => {}
        }
        self.saved_fetch_visible();
    }

    /// Esc, or a click beside the popup: from the form back to the list it came from,
    /// else closed.
    pub(in crate::app) fn saved_escape(&mut self) {
        if let Some(Modal::Saved(popup)) = &mut self.modal
            && matches!(popup.stage, Stage::Remind(_))
            && !popup.form_only
        {
            popup.stage = Stage::List;
            return;
        }
        self.modal = None;
    }

    /// The entry at `index` of the list, which a click also selects, or the selected one.
    pub(super) fn saved_at(&mut self, index: Option<usize>) -> Option<SavedItem> {
        let len = self.bookmarks.store.len();
        let Some(Modal::Saved(popup)) = &mut self.modal else {
            return None;
        };
        if let Some(index) = index {
            popup.select(index, len);
        }
        let at = popup.guard.highlighted(popup.place.selected)?;
        self.bookmarks.store.items().get(at).cloned()
    }

    /// Which messages are listed, from the top.
    fn saved_rows(&self) -> Vec<(String, String)> {
        let items = self.bookmarks.store.items().iter();
        items
            .map(|item| (item.room_id.clone(), item.event_id.clone()))
            .collect()
    }

    /// Enter or a click on a row: goes to the message.
    pub(in crate::app) fn activate_saved(&mut self, index: Option<usize>) {
        let Some(item) = self.saved_at(index) else {
            return;
        };
        self.modal = None;
        self.go_to_saved(&item);
    }

    /// Del or a click on "remove": the message is saved no more. The highlight stays with its
    /// own message: with another one than was clicked, and with none where that one went.
    pub(in crate::app) fn remove_saved(&mut self, index: Option<usize>) {
        let item = match index {
            Some(index) if !self.row_click_counts(Some(index)) => return,
            Some(index) => self.bookmarks.store.items().get(index).cloned(),
            None => self.saved_at(None),
        };
        let Some(item) = item else {
            return;
        };
        let before = self.saved_rows();
        if !self.may_remove_saved(&item.room_id, &item.event_id) {
            return;
        }
        if self.bookmarks.store.remove(&item.room_id, &item.event_id) {
            self.persist_saved();
            self.sync_saved_flags(&item.room_id);
            self.show_toast("Removed from the saved messages");
        }
        let now = self.saved_rows();
        if let Some(Modal::Saved(popup)) = &mut self.modal {
            popup.follow(&before, &now);
        }
        self.saved_fetch_visible();
    }
}

#[cfg(test)]
mod tests;
