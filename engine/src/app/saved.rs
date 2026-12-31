//! The app's side of saved messages and reminders: saving the selected message, the
//! "Saved messages" popup with its reminder form, and reminders coming due.
//!
//! The list is the store's (`crate::saved`); who wrote a saved message and what it says
//! is asked from the worker while the popup shows it, and for a due reminder's
//! notification only when notifications show text at all.

use std::collections::HashSet;
use std::time::Duration;

use super::App;
use super::global_search::find_target_message;
use crate::action::Action;
use crate::input::{KeyCode, KeyModifiers};
use crate::matrix::{MatrixCmd, Notice, SAVED_MAX_FETCH, SavedCmd, SavedEvent};
use crate::modal::Modal;
use crate::model::{Message, MsgKind, SendState};
use crate::saved::{
    Preset, RemindForm, Reminder, RoomLabel, SavedDetails, SavedItem, SavedPopup, SavedStore,
    SavedText, Stage, WhenError, parse_when, when_label,
};
use crate::text::{sanitize_line, truncate};
use crate::time::Instant;
use crate::ui::hit::InputTarget;

/// How long a due reminder waits for its message's text before its notification goes
/// out without it (offline, say).
pub(super) const TEXT_WAIT: Duration = Duration::from_secs(8);
/// Rows asked for beyond those the popup showed last, so that a step down finds its
/// row filled.
const FETCH_AHEAD: usize = 4;
/// Rows asked for before the popup was drawn once.
const FETCH_FIRST: usize = 12;
/// Up to this many reminders that come due together are each notified of.
const NOTIFY_EACH_MOST: usize = 3;
/// How long the question about removing a message whose reminder waits stands.
const CONFIRM_WAIT: Duration = Duration::from_secs(10);
/// The demo's excerpts are as long as the worker's.
const SNIPPET_MAX: usize = 120;

/// Marks the messages that are saved. `by_index`: the demo's messages have no ids and
/// are known by their place (`demo:3`). True if a mark changed.
pub(super) fn flag(messages: &mut [Message], saved: &HashSet<&str>, by_index: bool) -> bool {
    let mut changed = false;
    for (index, message) in messages.iter_mut().enumerate() {
        let is_saved = match message.event_id() {
            Some(id) => saved.contains(id),
            None if !message.id.is_empty() => saved.contains(message.id.as_str()),
            None => by_index && saved.contains(demo_key(index).as_str()),
        };
        changed |= message.saved != is_saved;
        message.saved = is_saved;
    }
    changed
}

fn demo_key(index: usize) -> String {
    format!("demo:{index}")
}

/// A message of an ignored user shows nothing of them, as in the pinned list.
fn hide_ignored(
    mut details: SavedDetails,
    ignored: &std::collections::BTreeSet<String>,
) -> SavedDetails {
    if details
        .sender_id
        .as_deref()
        .is_some_and(|id| ignored.contains(id))
    {
        details.sender = "Ignored user".to_owned();
        details.sender_id = None;
        details.snippet = "Message from an ignored user".to_owned();
    }
    details
}

impl App {
    // ----- the list and its file -----------------------------------------------------

    /// Reads the saved messages of the account `owner` from the profile's file.
    /// Called when a session is up, not before: whose list the file holds is not
    /// known until then, and nothing of it is shown or comes due. The demo keeps
    /// its list in memory.
    pub(crate) fn load_saved(&mut self, owner: &str) {
        let now = self.bookmarks.clock.now_secs();
        // A small file of the profile, read on the interface thread once per login:
        // a few kilobytes, at most `MAX_FILE_BYTES`.
        let (store, problem) = SavedStore::load(self.storage.as_ref(), owner, now);
        self.bookmarks.store = store;
        self.bookmarks.at_login = 0;
        let missed = self.bookmarks.store.due(now).count();
        if let Some(problem) = problem {
            tracing::warn!("the saved messages file could not be read in full");
            self.show_toast(problem.message());
        } else if missed == 1 {
            self.show_toast("A reminder came due while matrix-rat was not running");
        } else if missed > 1 {
            self.show_toast(format!(
                "{missed} reminders came due while matrix-rat was not running"
            ));
        }
    }

    /// The login of `owner` ended and is to be done again. The form may be answered with a logout
    /// as well, and that deletes the list.
    pub(super) fn count_saved_at_login(&mut self, owner: &str) {
        if self.bookmarks.stored {
            self.bookmarks.at_login = SavedStore::kept_of(self.storage.as_ref(), owner);
        }
    }

    /// Writes the list after a change. On the interface thread, and waited for: the
    /// file is small and bounded (at most 500 short entries), it is written only on
    /// an action of the user's (never on a timer or per message), and the user is
    /// told at once if the change did not reach the disk.
    fn persist_saved(&mut self) {
        if let Err(err) = self.bookmarks.store.write(self.storage.as_ref()) {
            tracing::warn!(why = %crate::logsafe::kind_any(&err), "could not write the saved messages");
            self.show_toast("Could not write the saved messages file");
        }
    }

    /// How many reminders are due and not gone to yet, for the status line.
    pub(crate) fn reminders_due(&self) -> usize {
        self.bookmarks
            .store
            .due(self.bookmarks.clock.now_secs())
            .count()
    }

    pub(crate) fn saved_room_label(&self, room_id: &str) -> RoomLabel {
        match self.rooms.iter().find(|room| room.id == room_id) {
            Some(room) => RoomLabel::Name(room.name.clone()),
            None if !self.is_demo() && !self.rooms_received => RoomLabel::Unknown,
            None => RoomLabel::Gone,
        }
    }

    /// Under what the message at `index` of the open conversation is saved: its event
    /// id; in the demo, its id or its place in the room. `None` for what cannot be
    /// saved: a line that is no message, one that is not sent yet, a deleted one
    /// (unless it is saved, so that it can be unsaved).
    pub(super) fn saved_key(&self, index: usize) -> Option<String> {
        let message = self.messages().get(index)?;
        if message.is_system_or_marker()
            || message.state != SendState::Sent
            || (message.kind == MsgKind::Redacted && !message.saved)
            || self.room()?.is_pending()
        {
            return None;
        }
        if let Some(id) = message.event_id() {
            return Some(id.to_owned());
        }
        if !self.is_demo() {
            return None;
        }
        if !message.id.is_empty() {
            return Some(message.id.clone());
        }
        // The demo's thread view counts its messages differently.
        (!self.thread_open()).then(|| demo_key(index))
    }

    /// The selected message as an entry for the list.
    fn selected_as_saved(&mut self) -> Option<SavedItem> {
        let Some(index) = self.timeline.selected else {
            self.show_toast("No message is selected");
            return None;
        };
        let (Some(event_id), Some(room_id)) = (self.saved_key(index), self.room_id()) else {
            self.show_toast("This message cannot be saved");
            return None;
        };
        Some(SavedItem {
            room_id,
            event_id,
            thread: self.threads.open_root().map(str::to_owned),
            saved_at: self.bookmarks.clock.now_secs(),
            remind_at: None,
            done: false,
        })
    }

    /// Saves the selected message for later, or takes it off the list.
    pub(super) fn toggle_saved(&mut self) {
        let Some(item) = self.selected_as_saved() else {
            return;
        };
        let room_id = item.room_id.clone();
        if self.bookmarks.store.contains(&room_id, &item.event_id) {
            if !self.may_remove_saved(&room_id, &item.event_id) {
                return;
            }
            self.bookmarks.store.remove(&room_id, &item.event_id);
            self.show_toast("Removed from the saved messages");
        } else if let Err(why) = self.bookmarks.store.add(item) {
            self.show_toast(why.message());
            return;
        } else {
            let hint = match self.keymap.label_for(Action::OpenSaved) {
                Some(key) => format!("Saved for later ({key} shows the list)"),
                None => "Saved for later".to_owned(),
            };
            self.show_toast(hint);
        }
        self.persist_saved();
        self.sync_saved_flags(&room_id);
    }

    /// Whether the message may be taken off the list now. One whose reminder still
    /// waits is asked about once: the reminder goes with it. The second try within a
    /// few seconds is the answer.
    fn may_remove_saved(&mut self, room_id: &str, event_id: &str) -> bool {
        let now = self.bookmarks.clock.now_secs();
        let waits = self
            .bookmarks
            .store
            .get(room_id, event_id)
            .is_some_and(|item| matches!(item.reminder(now), Reminder::Waiting(_)));
        let asked = self.bookmarks.confirm.take().is_some_and(|(key, since)| {
            key.0 == room_id && key.1 == event_id && since.elapsed() < CONFIRM_WAIT
        });
        if waits && !asked {
            self.bookmarks.confirm =
                Some(((room_id.to_owned(), event_id.to_owned()), Instant::now()));
            // (Short enough for the status line of a phone.)
            self.show_toast("Again removes it and its reminder");
            self.notice_asks_again();
            return false;
        }
        true
    }

    /// Marks the saved messages among those loaded of a room, and among those put
    /// aside while a thread of it is open. Called when the room's messages arrive and
    /// when the list changes.
    pub(super) fn sync_saved_flags(&mut self, room_id: &str) {
        let ids: Vec<String> = self
            .bookmarks
            .store
            .in_room(room_id)
            .map(str::to_owned)
            .collect();
        let saved: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let demo = self.is_demo();
        let open_here = self.room_id().as_deref() == Some(room_id);
        let thread_here = open_here && self.threads.open.is_some();
        let mut changed = false;
        if let Some(room) = self.rooms.iter_mut().find(|room| room.id == room_id) {
            // With a thread open, the room's list holds the thread's messages.
            changed = flag(&mut room.messages, &saved, demo && !thread_here);
        }
        if thread_here && let Some(thread) = &mut self.threads.open {
            thread.apply_saved(&saved, demo);
        }
        if changed && open_here {
            self.timeline_rev += 1;
        }
    }

    // ----- the popup -----------------------------------------------------------------

    /// The saved messages of all rooms. A due reminder is selected, if there is one.
    pub(super) fn open_saved_list(&mut self) {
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

    /// The reminder form for the selected message. A message that is not saved yet is
    /// saved once a time is chosen.
    pub(super) fn open_reminder_for_selected(&mut self) {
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

    /// Asks the worker about the rows on screen that it has not told about yet (the
    /// demo looks at its own messages).
    pub(super) fn saved_fetch_visible(&mut self) {
        let Some(Modal::Saved(popup)) = &self.modal else {
            return;
        };
        if !matches!(popup.stage, Stage::List) {
            return;
        }
        let items = self.bookmarks.store.items();
        let shown = if popup.place.page == 0 {
            FETCH_FIRST
        } else {
            popup.place.page + FETCH_AHEAD
        };
        let rows = popup.place.scroll..popup.place.scroll + shown;
        // The selected row may not be in view yet: the next draw brings it there.
        let selected = Some(popup.place.selected).filter(|index| !rows.contains(index));
        let wanted: Vec<SavedItem> = rows
            .chain(selected)
            .filter_map(|index| items.get(index))
            .filter(|item| popup.details_of(&item.room_id, &item.event_id).is_none())
            .filter(|item| {
                !popup
                    .asked
                    .contains(&(item.room_id.clone(), item.event_id.clone()))
            })
            .take(SAVED_MAX_FETCH)
            .cloned()
            .collect();
        if wanted.is_empty() {
            return;
        }
        if self.is_demo() {
            let found: Vec<SavedDetails> = wanted
                .iter()
                .map(|item| self.demo_saved_details(item))
                .collect();
            if let Some(Modal::Saved(popup)) = &mut self.modal {
                for details in found {
                    popup.put_details(details);
                }
            }
            return;
        }
        // Before the session is up, and while the worker starts anew, there is nobody to
        // ask, and before the rooms are known the worker could not tell a room that was
        // left from one that has not come yet; the tick asks again.
        if self.user_id.is_none() || self.logged_out || !self.rooms_received || !self.worker_live()
        {
            return;
        }
        let keys: Vec<(String, String)> = wanted
            .into_iter()
            .map(|item| (item.room_id, item.event_id))
            .collect();
        if let Some(Modal::Saved(popup)) = &mut self.modal {
            popup.asked.extend(keys.iter().cloned());
        }
        self.bookmarks.next_request += 1;
        self.send_matrix(MatrixCmd::Saved(SavedCmd::Fetch {
            request: self.bookmarks.next_request,
            items: keys,
        }));
    }

    /// What the demo knows about a saved message: it is among the room's messages.
    fn demo_saved_details(&self, item: &SavedItem) -> SavedDetails {
        let mut details = SavedDetails {
            room_id: item.room_id.clone(),
            event_id: item.event_id.clone(),
            sender: String::new(),
            sender_id: None,
            snippet: String::new(),
            text: SavedText::Unavailable,
        };
        let Some(room) = self.rooms.iter().find(|room| room.id == item.room_id) else {
            details.text = SavedText::RoomGone;
            return details;
        };
        let found = find_target_message(&room.messages, &item.event_id, true, false)
            .and_then(|index| room.messages.get(index));
        if let Some(message) = found {
            // As the timeline names them, and as the worker does for the others.
            details.sender = message.sender_name().into_owned();
            details.sender_id = message.sender_id.clone();
            if message.kind == MsgKind::Redacted {
                details.text = SavedText::Redacted;
            } else {
                details.snippet = truncate(sanitize_line(&message.body).trim(), SNIPPET_MAX);
                details.text = SavedText::Text;
            }
        }
        hide_ignored(details, &self.ignored_users)
    }

    /// What the worker found about some of the messages of a request; the rest
    /// follows in answers of its own.
    pub(super) fn on_saved_event(&mut self, event: SavedEvent) {
        let SavedEvent::Details { request, items } = event;
        // For reminders that waited for their messages' text.
        if let Some(at) = self
            .bookmarks
            .waiting
            .iter()
            .position(|waiting| waiting.request == request)
        {
            for found in items {
                let waiting = &mut self.bookmarks.waiting[at];
                let Some(index) = waiting
                    .items
                    .iter()
                    .position(|item| item.is(&found.room_id, &found.event_id))
                else {
                    continue;
                };
                let item = waiting.items.remove(index);
                let found = hide_ignored(found, &self.ignored_users);
                self.notify_reminder(&item, Some(&found));
            }
            if self.bookmarks.waiting[at].items.is_empty() {
                self.bookmarks.waiting.remove(at);
            }
            return;
        }
        let ignored = &self.ignored_users;
        let rooms = &self.rooms;
        if let Some(Modal::Saved(popup)) = &mut self.modal {
            for details in items {
                // Of a room that is not joined (yet) the worker may know more later.
                if details.text == SavedText::Unavailable
                    && !rooms
                        .iter()
                        .any(|room| room.id == details.room_id && !room.is_pending())
                {
                    popup
                        .retry
                        .insert((details.room_id.clone(), details.event_id.clone()));
                }
                popup.put_details(hide_ignored(details, ignored));
            }
        }
    }

    /// The room list arrived: what could not be loaded because its room was not
    /// joined then is asked again (by the next tick) where the room is joined now.
    pub(super) fn saved_rooms_arrived(&mut self) {
        let rooms = &self.rooms;
        if let Some(Modal::Saved(popup)) = &mut self.modal
            && !popup.retry.is_empty()
        {
            let here: Vec<(String, String)> = popup
                .retry
                .iter()
                .filter(|(room_id, _)| {
                    rooms
                        .iter()
                        .any(|room| room.id == *room_id && !room.is_pending())
                })
                .cloned()
                .collect();
            for key in here {
                popup.retry.remove(&key);
                popup
                    .details
                    .retain(|known| !(known.room_id == key.0 && known.event_id == key.1));
            }
        }
    }

    pub(super) fn on_saved_key(&mut self, code: KeyCode, mods: KeyModifiers) {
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
    pub(super) fn saved_escape(&mut self) {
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
    fn saved_at(&mut self, index: Option<usize>) -> Option<SavedItem> {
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
    pub(super) fn activate_saved(&mut self, index: Option<usize>) {
        let Some(item) = self.saved_at(index) else {
            return;
        };
        self.modal = None;
        self.go_to_saved(&item);
    }

    /// Del or a click on "remove": the message is saved no more. The highlight stays with its
    /// own message: with another one than was clicked, and with none where that one went.
    pub(super) fn remove_saved(&mut self, index: Option<usize>) {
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

    /// `r` or a click on "remind": the reminder form for that entry.
    pub(super) fn open_saved_form(&mut self, index: Option<usize>) {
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
    pub(super) fn click_reminder_choice(&mut self, row: usize) {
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
    fn accept_reminder(&mut self) {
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

    // ----- going to a saved message --------------------------------------------------

    /// Goes to the message, in its room (and thread). A reminder that was due is done
    /// with that, if there is a room to go to: of a room that is gone the jump says
    /// so, and the reminder stays due until the entry is removed.
    fn go_to_saved(&mut self, item: &SavedItem) {
        let now = self.bookmarks.clock.now_secs();
        let room_there = self
            .rooms
            .iter()
            .any(|room| room.id == item.room_id && !room.is_pending());
        if room_there
            && self
                .bookmarks
                .store
                .visited(&item.room_id, &item.event_id, now)
        {
            self.persist_saved();
        }
        self.jump_to_event(
            item.room_id.clone(),
            item.event_id.clone(),
            item.thread.clone(),
        );
    }

    /// A click on "reminder due" in the status line: with one due, to its message;
    /// with several, to the list.
    pub(super) fn click_due_reminder(&mut self) {
        let now = self.bookmarks.clock.now_secs();
        let (first, more) = {
            let mut due = self.bookmarks.store.due(now);
            (due.next().cloned(), due.next().is_some())
        };
        match (first, more) {
            (Some(item), false) => {
                self.modal = None;
                self.go_to_saved(&item);
            }
            (Some(_), true) => self.open_saved_list(),
            (None, _) => {}
        }
    }

    /// A click on the desktop notification of a reminder for that message: true if
    /// the message is saved still, and is where we went.
    pub(super) fn reminder_clicked(&mut self, room_id: &str, event_id: &str) -> bool {
        let Some(item) = self.bookmarks.store.get(room_id, event_id).cloned() else {
            return false;
        };
        self.go_to_saved(&item);
        true
    }

    // ----- reminders coming due ------------------------------------------------------

    /// Called a few times a second: tells of the reminders that came due, sends out
    /// the notifications that waited `wait` for their text in vain, and fills the
    /// rows of the open list.
    pub(super) fn saved_tick(&mut self, wait: Duration) {
        let now = self.bookmarks.clock.now_secs();
        let due = self.bookmarks.store.take_newly_due(now);
        if !due.is_empty() {
            self.reminders_came_due(due);
        }
        if !self.bookmarks.waiting.is_empty() {
            let (late, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.bookmarks.waiting)
                .into_iter()
                .partition(|waiting| waiting.since.elapsed() >= wait);
            self.bookmarks.waiting = waiting;
            for item in late.into_iter().flat_map(|waiting| waiting.items) {
                self.notify_reminder(&item, None);
            }
        }
        self.saved_fetch_visible();
    }

    /// Reminders came due in the same moment (several: after the machine slept, say).
    /// Said in the app at once, and on the desktop unless notifications are off or
    /// held back: each with its own notification up to a few, beyond that one for
    /// all, which names none of them.
    fn reminders_came_due(&mut self, due: Vec<SavedItem>) {
        self.dirty = true;
        self.show_toast(match due.len() {
            1 => "A reminder is due".to_owned(),
            count => format!("{count} reminders are due"),
        });
        if !self.reminders_notify() {
            return;
        }
        if due.len() > NOTIFY_EACH_MOST {
            self.bookmarks.notices.push(crate::notify::DueReminder {
                notice: Notice {
                    room_id: String::new(),
                    room: String::new(),
                    sender: String::new(),
                    body: String::new(),
                    highlight: false,
                    thread: None,
                },
                event: None,
                count: due.len(),
            });
            return;
        }
        // With previews off nothing of the messages is shown, so nothing is asked.
        if self.notification_preview {
            if self.is_demo() {
                for item in &due {
                    let details = self.demo_saved_details(item);
                    self.notify_reminder(item, Some(&details));
                }
                return;
            }
            // (One that waits for its text is told without it when no answer comes in time, so
            // it outlasts a worker.)
            if self.user_id.is_some() && self.rooms_received && self.worker_live() {
                // One question for all of them.
                self.bookmarks.next_request += 1;
                let request = self.bookmarks.next_request;
                self.send_matrix(MatrixCmd::Saved(SavedCmd::Fetch {
                    request,
                    items: due
                        .iter()
                        .map(|item| (item.room_id.clone(), item.event_id.clone()))
                        .collect(),
                }));
                self.bookmarks.waiting.push(crate::saved::Waiting {
                    request,
                    items: due,
                    since: Instant::now(),
                });
                return;
            }
        }
        for item in &due {
            self.notify_reminder(item, None);
        }
    }

    fn reminders_notify(&self) -> bool {
        self.notify_mode != crate::notify::NotifyMode::Off
            && self.notifications_allowed()
            && !self.do_not_disturb
            && !self.logged_out
    }

    /// Hands the reminder's notification to the event loop, with the message's text
    /// where it is known and may be shown. The notification knows its message: a
    /// click on it goes there.
    fn notify_reminder(&mut self, item: &SavedItem, details: Option<&SavedDetails>) {
        // While the text was waited for, do not disturb may have been turned on, and the
        // reminder set to another time or taken away.
        let kept = self.bookmarks.store.get(&item.room_id, &item.event_id);
        let holds = kept.is_some_and(|kept| !kept.done && kept.remind_at == item.remind_at);
        if !holds || !self.reminders_notify() {
            return;
        }
        let room = match self.saved_room_label(&item.room_id) {
            // A room's name is what somebody in the room made it.
            RoomLabel::Name(name) => sanitize_line(&name),
            RoomLabel::Unknown | RoomLabel::Gone => String::new(),
        };
        let (sender, body) = match details {
            Some(found) if found.text == SavedText::Text && self.notification_preview => {
                (sanitize_line(&found.sender), sanitize_line(&found.snippet))
            }
            _ => (String::new(), String::new()),
        };
        self.bookmarks.notices.push(crate::notify::DueReminder {
            notice: Notice {
                room_id: item.room_id.clone(),
                room,
                sender,
                body,
                highlight: false,
                thread: item.thread.clone(),
            },
            event: Some((item.event_id.clone(), item.thread.clone())),
            count: 1,
        });
    }
}

#[cfg(test)]
mod tests;
