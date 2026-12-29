//! Desktop notifications: which message deserves one, how many may come at once, whose picture
//! is on it, and what a click on it opens. The shell shows them (`notify.rs`, or the page). The
//! short messages in the app's own status line are in `status.rs`.

use std::time::Duration;

use super::os_request::OsRequest;
use super::{App, begun};
use crate::modal::Modal;
use crate::time::Instant;

/// How long a count-based notification waits for a detailed one to take its place,
/// and for how long a detailed one stands for its room.
pub(super) const COUNT_NOTICE_WAIT: Duration = Duration::from_millis(1500);
const DETAILED_COVERS: Duration = Duration::from_secs(10);
/// For how long a count-based one stands for a detailed one that comes late: that one is
/// for a message no older than this.
const COUNTED_COVERS: Duration = crate::matrix::NOTICE_FRESH;
/// Notification limits: per room, and in all within a window.
const NOTICE_PER_ROOM: Duration = Duration::from_secs(5);
const NOTICE_WINDOW: Duration = Duration::from_secs(30);
const NOTICE_MOST: usize = 6;
/// Unread counts that rise right after login are the backlog arriving, not news.
pub(super) const SESSION_SETTLE: Duration = Duration::from_secs(20);

pub struct ReadyNotices {
    pub items: Vec<(crate::matrix::Notice, crate::notify::NotifyIcon)>,
    pub mode: crate::notify::NotifyMode,
    pub preview: bool,
    /// Reminders that came due: shown under a title and text of their own.
    pub reminders: Vec<(crate::notify::DueReminder, crate::notify::NotifyIcon)>,
}

impl App {
    /// The browser could not show a notification (either service worker registration failed,
    /// `navigator.serviceWorker.ready` timed out while installing, or this browser has no
    /// service worker and `new Notification` failed): reported once by the shell.
    pub fn on_notification_failed(&mut self, failure: crate::notify::NotificationFailure) {
        let text = match failure {
            crate::notify::NotificationFailure::WorkerFailed => {
                "Notifications could not start the app's worker"
            }
            crate::notify::NotificationFailure::WorkerNotReady => {
                "Notifications are not available yet; try again in a moment"
            }
            crate::notify::NotificationFailure::Unavailable => {
                "Notifications are not available in this browser"
            }
        };
        self.show_toast(text);
        self.dirty = true;
    }

    /// Ends any active per-room notification cooldown (`NOTICE_PER_ROOM`) for `room_id`
    /// while preserving the entry timestamps for the global `NOTICE_WINDOW`/`NOTICE_MOST`
    /// burst limit.
    pub fn clear_room_notice_cooldown(&mut self, room_id: &str) {
        for (_, room) in &mut self.shown_notices {
            if room.as_deref() == Some(room_id) {
                *room = None;
            }
        }
    }

    /// Whether this session is ready to act on a clicked notification (either the room
    /// list has arrived from store/sync, or the session is on the login screen / logged
    /// out).
    pub fn notice_click_ready(&self) -> bool {
        self.rooms_received || self.logged_out || matches!(self.modal, Some(Modal::Login(_)))
    }

    /// What the browser says about notifications now (at start, when the window gets
    /// the focus, and as the answer to the permission it was asked for). Only
    /// [`Platform::Browser`](crate::platform::Platform::Browser) asks: what waits to be
    /// shown is dropped once they are not allowed.
    pub fn on_notification_permission(
        &mut self,
        permission: crate::notify::NotificationPermission,
    ) {
        if self.notification_permission == permission {
            return;
        }
        let was = std::mem::replace(&mut self.notification_permission, permission);
        if self.platform.is_browser()
            && permission != crate::notify::NotificationPermission::Granted
        {
            self.pending_notices.clear();
            self.count_notices.clear();
            self.bookmarks.notices.clear();
            if was == crate::notify::NotificationPermission::Granted {
                self.on_push_permission_lost();
            }
        }
        self.dirty = true;
    }

    /// Whether notifications may be shown at all: natively always (the mode says), in the
    /// browser only once it has allowed them.
    pub(crate) fn notifications_allowed(&self) -> bool {
        !self.platform.is_browser()
            || self.notification_permission == crate::notify::NotificationPermission::Granted
    }

    /// A message that deserves a notification arrived. It is shown unless the user is
    /// looking right at it: the window has the focus and that room is open.
    pub(super) fn on_notice(&mut self, notice: crate::matrix::Notice) {
        // Watching means the message is on screen right now: this room and this
        // thread (or the room itself), at the newest message, nothing covering it.
        let watching = self.window_focused
            && self.modal.is_none()
            && !self.help_open
            && !self.images.viewer_open()
            && !self.video_open()
            && self.timeline.scroll == 0
            && !self.timeline.detached
            && self.room().is_some_and(|room| room.id == notice.room_id)
            && self.threads.open_root() == notice.thread.as_deref();
        if self.notify_mode == crate::notify::NotifyMode::Off
            || !self.notifications_allowed()
            || self.do_not_disturb
            || watching
            || self.logged_out
        {
            return;
        }
        // A burst (a busy room, catching up after sleep) must not flood the desktop:
        // one notification per room every few seconds, and a few per half minute in all.
        let now = Instant::now();
        self.shown_notices
            .retain(|(at, _)| now.duration_since(*at) < NOTICE_WINDOW);
        let same_room = self.shown_notices.iter().any(|(at, room)| {
            room.as_deref() == Some(notice.room_id.as_str())
                && now.duration_since(*at) < NOTICE_PER_ROOM
        });
        if same_room || self.shown_notices.len() >= NOTICE_MOST {
            return;
        }
        self.shown_notices.push((now, Some(notice.room_id.clone())));
        self.pending_notices.push(notice);
    }

    /// A notification with sender and text: it is shown in place of one of the count that
    /// waits for the same room.
    pub(super) fn on_detailed_notice(&mut self, notice: crate::matrix::Notice) {
        self.detailed_notices
            .insert(notice.room_id.clone(), Instant::now());
        self.count_notices
            .retain(|(_, waiting)| waiting.room_id != notice.room_id);
        self.on_notice(notice);
    }

    /// One that comes some time after its message. If the count of its room was told
    /// meanwhile, the message was: not again. If one of the count still waits, that is this
    /// message or a newer one.
    pub(super) fn on_late_notice(&mut self, notice: crate::matrix::Notice) {
        let waits = self
            .count_notices
            .iter()
            .any(|(_, waiting)| waiting.room_id == notice.room_id);
        let told = self
            .counted_notices
            .get(&notice.room_id)
            .is_some_and(|at| at.elapsed() < COUNTED_COVERS);
        if waits || !told {
            self.on_detailed_notice(notice);
        }
    }

    /// The user clicked the desktop notification of a room: that room is opened, as
    /// if picked in the room list. Not while a question is open that has to be
    /// answered first (logging in, the recovery key, a device verification), and not
    /// for a room that is gone; what was merely being looked at (a menu, the command
    /// palette, the settings, a picture) makes way.
    ///
    /// A reminder's notification carries its message (`event`): that is where to go,
    /// if it is saved still. The notification that stood for several reminders
    /// names no room, and opens the list of saved messages.
    pub(super) fn on_notice_click(
        &mut self,
        room_id: &str,
        event: Option<(String, Option<String>)>,
    ) {
        if self.logged_out
            || self.recovery_key_shown()
            || self.grant_running()
            || matches!(
                self.modal,
                Some(Modal::Login(_) | Modal::Recovery(_) | Modal::Verify(_))
            )
        {
            return;
        }
        let several_reminders = room_id.is_empty();
        let index = (!several_reminders)
            .then(|| self.rooms.iter().position(|room| room.id == room_id))
            .flatten();
        if index.is_none() && !several_reminders {
            return;
        }
        // The click was on the desktop, maybe with another window in front: ask for
        // ours to be shown.
        if let Some(command) = &self.notification_click_command {
            self.os_requests
                .push(OsRequest::RaiseWindow(command.clone()));
        }
        // (Nor is it opened over a message that was begun: that is said instead.)
        if self.message_written() {
            self.show_toast(begun::CHAT_BEGUN);
            return;
        }
        // A jump to a message that is still on its way would take the view
        // somewhere else afterwards.
        self.cancel_pending_jump();
        // Also if it is the room the app opened by itself: it is wanted now.
        self.keep_first_room();
        match self.modal {
            Some(Modal::Search(_)) => self.close_search(),
            Some(Modal::GlobalSearch(_)) => self.close_global_search(),
            Some(Modal::New(_) | Modal::RoomInfo(_)) => self.close_manage(),
            Some(Modal::Gallery(_)) => self.close_gallery(),
            _ => self.modal = None,
        }
        self.help_open = false;
        self.images.close_viewer();
        // The jump goes to the room: the gallery does not come back, and its walk ends.
        // A video makes way too, the gallery's or one of the timeline's (playing over
        // the room the notification is about, or over the saved messages it opens).
        self.gallery_behind = None;
        self.timeline_viewer = None;
        self.end_lost_gallery_walk();
        self.drop_video();
        if let Some((event_id, _)) = &event
            && self.reminder_clicked(room_id, event_id)
        {
            return;
        }
        let Some(index) = index else {
            self.open_saved_list();
            return;
        };
        // Already there: nothing moves, a thread stays open, the place in the
        // messages is kept. Only a view of some older part of the room (after a
        // jump to a message) goes back to the newest messages, where the news is.
        if Some(index) == self.open_index() {
            if self.timeline.detached {
                self.return_to_live();
            }
            if let Some(open_id) = self.open_room_at_main_bottom().map(str::to_owned) {
                self.clear_room_notice_cooldown(&open_id);
            }
            return;
        }
        // The room list shows where we went, also when a space hid that room.
        if self.space.is_some() && !self.space_rooms.contains(room_id) {
            self.select_space(None);
        }
        self.open_room(index);
        if let Some(at) = self.visible_rooms().iter().position(|i| *i == index) {
            self.sidebar.cursor = at;
            self.sidebar.reveal_cursor = true;
        }
    }

    /// Shows the count-based notifications that have waited long enough, unless a
    /// detailed one covered the room in the meantime.
    pub(super) fn release_count_notices(&mut self, wait: Duration) {
        if self.count_notices.is_empty() {
            return;
        }
        let (due, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.count_notices)
            .into_iter()
            .partition(|(since, _)| since.elapsed() >= wait);
        self.count_notices = waiting;
        self.detailed_notices
            .retain(|_, at| at.elapsed() < DETAILED_COVERS);
        self.counted_notices
            .retain(|_, at| at.elapsed() < COUNTED_COVERS);
        for (_, notice) in due {
            let covered = self
                .detailed_notices
                .get(&notice.room_id)
                .is_some_and(|at| at.elapsed() < DETAILED_COVERS);
            if !covered {
                self.counted_notices
                    .insert(notice.room_id.clone(), Instant::now());
                self.on_notice(notice);
            }
        }
    }

    /// Hands the waiting notifications to the event loop (test helper).
    #[cfg(test)]
    pub(crate) fn take_notices(
        &mut self,
    ) -> (Vec<crate::matrix::Notice>, crate::notify::NotifyMode, bool) {
        (
            std::mem::take(&mut self.pending_notices),
            self.notify_mode,
            self.notification_preview,
        )
    }

    fn resolve_notice_icon(&mut self, notice: &crate::matrix::Notice) -> crate::notify::NotifyIcon {
        let mode = match self.notify_mode {
            crate::notify::NotifyMode::Auto => self.notify_auto,
            mode @ (crate::notify::NotifyMode::Desktop
            | crate::notify::NotifyMode::Terminal
            | crate::notify::NotifyMode::Off) => mode,
        };
        if !self.notification_preview || mode != crate::notify::NotifyMode::Desktop {
            return crate::notify::NotifyIcon::Generic;
        }
        let room = self.rooms.iter().find(|r| r.id == notice.room_id);
        // Never download media for unaccepted invitations or pending knocks.
        let is_pending = room.is_some_and(|r| r.is_pending());
        let avatar = if is_pending {
            None
        } else {
            room.and_then(|r| r.avatar.clone())
        };
        if let Some(url) = avatar
            && let Some(pixels) = self.images.request_avatar(&url)
        {
            return crate::notify::NotifyIcon::Picture { key: url, pixels };
        }
        let tile_name = room
            .map(|r| r.name.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&notice.room);
        crate::notify::tile_icon(&self.theme, tile_name)
    }

    /// Notifications ready for delivery together with their resolved desktop icons (the
    /// shell writes the icon files).
    pub fn take_notices_with_icons(&mut self) -> ReadyNotices {
        let waiting = std::mem::take(&mut self.pending_notices);
        if !self.notifications_allowed() {
            // The browser has not allowed them: nothing waits for later.
            self.bookmarks.notices.clear();
            return ReadyNotices {
                items: Vec::new(),
                mode: self.notify_mode,
                preview: self.notification_preview,
                reminders: Vec::new(),
            };
        }
        let mut items = Vec::with_capacity(waiting.len());
        for notice in waiting {
            let icon = self.resolve_notice_icon(&notice);
            items.push((notice, icon));
        }
        let due = std::mem::take(&mut self.bookmarks.notices);
        let mut reminders = Vec::with_capacity(due.len());
        for reminder in due {
            // The one that stands for several is of no room.
            let icon = if reminder.count > 1 {
                crate::notify::NotifyIcon::Generic
            } else {
                self.resolve_notice_icon(&reminder.notice)
            };
            reminders.push((reminder, icon));
        }
        self.send_avatar_requests();
        ReadyNotices {
            items,
            mode: self.notify_mode,
            preview: self.notification_preview,
            reminders,
        }
    }
}

#[cfg(test)]
mod tests;
