//! A reminder comes due ([`App::saved_tick`]): the app says so, and so does a notification of the
//! desktop, unless notifications are off or held back. If it may show the message's text, that is
//! asked for first, and waited for only so long ([`TEXT_WAIT`]). Of more than a few that come due
//! together ([`NOTIFY_EACH_MOST`]) one notification tells at once, with their number alone.
//!
//! A click on the notification goes to the message, and with that the reminder is done, if its room
//! is still there. So does a click on the status line; with several due it opens the list instead.

use std::time::Duration;

use crate::app::App;
use crate::matrix::{MatrixCmd, Notice, SavedCmd};
use crate::saved::{RoomLabel, SavedDetails, SavedItem, SavedText};
use crate::text::sanitize_line;
use crate::time::Instant;

/// How long a due reminder waits for its message's text before its notification goes
/// out without it (offline, say).
pub(in crate::app) const TEXT_WAIT: Duration = Duration::from_secs(8);

/// Up to this many reminders that come due together are each notified of.
const NOTIFY_EACH_MOST: usize = 3;

impl App {
    /// Called a few times a second: tells of the reminders that came due, sends out
    /// the notifications that waited `wait` for their text in vain, and fills the
    /// rows of the open list.
    pub(in crate::app) fn saved_tick(&mut self, wait: Duration) {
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
    pub(super) fn notify_reminder(&mut self, item: &SavedItem, details: Option<&SavedDetails>) {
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

    /// Goes to the message, in its room (and thread). A reminder that was due is done
    /// with that, if there is a room to go to: of a room that is gone the jump says
    /// so, and the reminder stays due until the entry is removed.
    pub(super) fn go_to_saved(&mut self, item: &SavedItem) {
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
    pub(in crate::app) fn click_due_reminder(&mut self) {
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
    pub(in crate::app) fn reminder_clicked(&mut self, room_id: &str, event_id: &str) -> bool {
        let Some(item) = self.bookmarks.store.get(room_id, event_id).cloned() else {
            return false;
        };
        self.go_to_saved(&item);
        true
    }
}

#[cfg(test)]
mod tests;
