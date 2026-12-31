//! The form in which a reminder gets its time: one of a few fixed choices, or a time that is typed.
//! It opens for the selected message of the chat, or from the list of the saved ones. A message
//! that was not saved before is saved only when a time is taken.

use crate::app::App;
use crate::modal::Modal;
use crate::saved::{Preset, RemindForm, SavedPopup, Stage, WhenError, parse_when, when_label};

impl App {
    /// The reminder form for the selected message. A message that is not saved yet is
    /// saved once a time is chosen.
    pub(in crate::app) fn open_reminder_for_selected(&mut self) {
        let Some(item) = self.selected_as_saved() else {
            return;
        };
        let known = self.bookmarks.store.get(&item.room_id, &item.event_id);
        let has_reminder = known.is_some_and(|known| known.remind_at.is_some());
        let unsaved = known.is_none();
        if unsaved && let Some(why) = self.bookmarks.store.refuses() {
            self.show_toast(why.message());
            return;
        }
        let mut form = RemindForm::new(item.room_id.clone(), item.event_id.clone(), has_reminder);
        form.unsaved = unsaved.then_some(item);
        self.open_modal(Modal::Saved(SavedPopup::form(form)));
    }

    /// `r` or a click on "remind": the reminder form for that entry.
    pub(in crate::app) fn open_saved_form(&mut self, index: Option<usize>) {
        // The form does not say which message it is for.
        let counts = match index {
            Some(_) => self.row_click_counts(index),
            None => self.row_key_counts(),
        };
        if !counts {
            return;
        }
        let Some(item) = self.saved_at(index) else {
            return;
        };
        if let Some(Modal::Saved(popup)) = &mut self.modal {
            popup.stage = Stage::Remind(Box::new(RemindForm::new(
                item.room_id,
                item.event_id,
                item.remind_at.is_some(),
            )));
        }
    }

    /// A click on a row of the form: a fixed choice (or "no reminder") is taken at
    /// once; the typed time gets the cursor.
    pub(in crate::app) fn click_reminder_choice(&mut self, row: usize) {
        if let Some(Modal::Saved(popup)) = &mut self.modal
            && let Stage::Remind(form) = &mut popup.stage
        {
            form.select(row);
            if form.selected == row && row != RemindForm::TYPED {
                self.accept_reminder();
            }
        }
    }

    /// Enter in the form: sets the reminder to the chosen or typed time, or takes it
    /// away. A time that is not understood stays in the field, with the reason.
    pub(super) fn accept_reminder(&mut self) {
        let clock = self.bookmarks.clock.clone();
        let now = clock.now_local();
        let Some(Modal::Saved(popup)) = &mut self.modal else {
            return;
        };
        let Stage::Remind(form) = &mut popup.stage else {
            return;
        };
        let at = if form.selected == RemindForm::CLEAR {
            None
        } else {
            let when = match Preset::ALL.get(form.selected) {
                Some(preset) => preset.when(now).ok_or(WhenError::TooFar),
                None => parse_when(form.input.as_str(), now),
            };
            // The clock has the last word: the moment must exist and lie ahead.
            match when.and_then(|when| clock.resolve(when)) {
                Ok(secs) => Some(secs),
                Err(why) => {
                    form.error = Some(why.message());
                    return;
                }
            }
        };
        let (room_id, event_id) = (form.room_id.clone(), form.event_id.clone());
        if let Some(item) = form.unsaved.take()
            && let Err(why) = self.bookmarks.store.add(item.clone())
        {
            // Still to be saved, should the form be tried again.
            form.unsaved = Some(item);
            form.error = Some(why.message());
            return;
        }
        if !self.bookmarks.store.set_reminder(&room_id, &event_id, at) {
            form.error = Some("This message is not saved any more".to_owned());
            return;
        }
        self.saved_escape();
        self.persist_saved();
        self.sync_saved_flags(&room_id);
        let label = at
            .and_then(|secs| clock.local_of(secs))
            .map(|local| when_label(local, now));
        self.show_toast(match (at, label) {
            (Some(_), Some(label)) => format!("Reminder set for {label}"),
            (Some(_), None) => "Reminder set".to_owned(),
            (None, _) => "Reminder removed".to_owned(),
        });
    }
}

#[cfg(test)]
mod tests;
