//! Which chat is open: opening one, going from one to another, closing it, and the way back to the
//! one before. What was being written stays with its room, and the browser lets go of the
//! messages of rooms not seen for a while. The room that opens by itself after a login is in
//! `first_room.rs`.

use super::App;
use super::timeline::TimelineState;
use crate::action::Pane;
use crate::matrix::MatrixCmd;
use crate::model::SendState;

/// Whether a room (by its id) is the one sought: `App::set_startup_room`.
pub type RoomTest = Box<dyn Fn(&str) -> bool>;

impl App {
    /// The user closed the chat and has not opened one since: the chat area shows no
    /// room, and the room list has the focus.
    pub(crate) fn chat_closed(&self) -> bool {
        self.chat_closed
    }

    /// Whether the open chat is on the screen, with nothing over it: also what is part of it, as
    /// its call banner and its message box.
    pub(super) fn chat_in_sight(&self) -> bool {
        !self.chat_closed
            && self.room_id().is_some()
            && !(crate::ui::one_pane(self, self.screen.width) && self.focus == Pane::Sidebar)
            && !self.images.viewer_open()
            && !self.video_open()
            && !self.help_open
            && self.modal.is_none()
    }

    /// Makes the room at `index` the open one. `opened`: the user opens the room,
    /// which starts its "new" line afresh also if it is the open one already; a
    /// jump to a message leaves the line of the room it stays in alone.
    pub(crate) fn switch_room_state(&mut self, index: usize, opened: bool) {
        if index >= self.rooms.len() {
            return;
        }
        self.composer.set_selection(None);
        self.auto_opened = false;
        // Whatever opens a room: the key for the newest active room starts afresh
        // (it notes its own room after this).
        self.active_from = None;
        self.mention_from = None;
        // With no chat open every room is another one, the one that was left too.
        let other = Some(index) != self.open_index();
        let fresh = opened || other;
        if other {
            self.pending_date_jump = None;
            if let Some(open) = self.open_index()
                && let Some(prev) = self.rooms.get(open)
                && prev.id != self.rooms[index].id
            {
                let prev_id = prev.id.clone();
                self.record_room_history(prev_id);
            }
            self.leave_open_room();
            let new_id = self.rooms[index].id.clone();
            let draft = std::mem::take(&mut self.rooms[index].draft);
            self.composer.set_text(&draft);
            self.restore_room_marks(&new_id);
        }
        self.active = index;
        self.chat_closed = false;
        // Before the count is cleared: it helps to place the "new" line.
        if fresh {
            self.places_leave_messages();
            self.begin_unread_line();
        }
        self.rooms[index].unread = 0;
        self.rooms[index].bold = false;
        self.rooms[index].mention = false;
        self.rooms[index].mentions = 0;
        // Opening a room that was marked as unread by hand is reading it.
        self.clear_marked_unread(index);
        let opened_id = self.rooms[index].id.clone();
        self.clear_room_notice_cooldown(&opened_id);
        self.sidebar.filter.clear();
        self.evict_inactive_room_messages();
        self.request_members_for_open_room();
    }

    /// What is being written in the open room stays with it when the room is left,
    /// for another room or for none: the typing notice is taken back, the unsent text
    /// goes to the store and waits with the room, an edit is given up.
    fn leave_open_room(&mut self) {
        self.fs_queries.pending_send = None;
        // What plays belongs to the room (a video played from the gallery is the
        // gallery's). A recording ends here and waits in the conversation it was
        // begun in.
        self.stop_audio();
        self.close_room_video();
        self.close_timeline_viewer();
        self.stop_recording();
        if self.typing_sent.take().is_some()
            && let Some(room_id) = self.room_id()
        {
            self.send_matrix(MatrixCmd::Typing {
                room_id,
                typing: false,
            });
        }
        self.settle_draft();
        let draft = self.composer.take();
        if let Some(room) = self.open_index().and_then(|open| self.rooms.get_mut(open)) {
            let old_id = room.id.clone();
            room.draft = draft;
            self.save_room_marks(&old_id);
        }
        if self.images.browser_pictures() {
            self.images.release_inline_bitmaps();
        }
    }

    /// Closes the chat: no room is open afterwards, and the room list has the focus
    /// with its cursor on the room that was left. What was being written there waits
    /// for the return as after a room switch. Nothing of the room is on screen from
    /// here on, so nothing in it is read (no receipt goes out, and a message there
    /// notifies like one anywhere else) until a room is opened again.
    pub(super) fn close_chat(&mut self) {
        let Some(left) = self.open_index() else {
            return;
        };
        if let Some(room) = self.rooms.get(left) {
            let left_id = room.id.clone();
            self.record_room_history(left_id);
        }
        self.cancel_pending_jump();
        self.pending_date_jump = None;
        // A thread belongs to its room.
        self.leave_thread();
        self.leave_open_room();
        self.chat_closed = true;
        self.auto_opened = false;
        self.active_from = None;
        self.mention_from = None;
        self.timeline = TimelineState::default();
        self.row_cache = None;
        self.places_leave_messages();
        self.timeline_rev += 1;
        self.no_unread_line();
        // A new generation: late updates for the room are dropped from here on. The
        // worker stops making them.
        self.generation = self.allocate_gen();
        self.send_matrix(MatrixCmd::CloseRoom);
        // The room list is shown also where it was put away or the window is narrow:
        // with the focus, it is the one pane there is.
        self.set_focus(Pane::Sidebar);
        if let Some(at) = self.visible_rooms().iter().position(|i| *i == left) {
            self.sidebar.cursor = at;
        }
        // Everything moves: the chat makes way.
        self.repaint = true;
        // A replaced room kept in the list while it was open is left now.
        self.hide_left_replaced();
        self.evict_inactive_room_messages();
    }

    pub(super) fn open_room(&mut self, index: usize) {
        if index >= self.rooms.len() {
            return;
        }
        self.cancel_pending_jump();
        // A thread belongs to its room; picking a room (even the same one) leaves it.
        self.leave_thread();
        self.switch_room_state(index, true);
        self.timeline = TimelineState::default();
        self.row_cache = None;
        self.timeline_rev += 1;
        // Its big uploads show at once, before its timeline comes again: their stand-ins
        // were taken out of its messages while another room was open.
        self.show_big_uploads();
        self.request_timeline();
        // Also if it was the open one: it is picked to be read, and the keyboard covers half of it.
        self.writing = false;
        self.set_focus(Pane::Composer);
    }

    /// Opens room `index` of the list, leaving a space that does not hold it, with the
    /// list's cursor on it.
    pub(crate) fn show_room(&mut self, index: usize) {
        let Some(room_id) = self.rooms.get(index).map(|room| room.id.clone()) else {
            return;
        };
        if self.space.is_some() && !self.space_rooms.contains(&room_id) {
            self.select_space(None);
        }
        self.open_room(index);
        if let Some(at) = self.visible_rooms().iter().position(|i| *i == index) {
            self.sidebar.cursor = at;
            self.sidebar.reveal_cursor = true;
        }
    }

    const MAX_ROOM_HISTORY: usize = 32;
    /// Maximum number of rooms whose `Room::messages` vectors stay populated in browser
    /// memory (matching the worker's `KEEP_TIMELINES = 3` on wasm32). Native terminals
    /// retain room messages across switches so reopening a room shows its cached lines
    /// immediately while the worker refreshes.
    const BROWSER_KEPT_ROOM_MESSAGES: usize = 3;

    /// Evicts cached `Room::messages` from least-recently-visited inactive rooms in the
    /// browser when connected to a live worker (never on native terminals or in demo
    /// mode), keeping the currently open room and the most recently visited rooms up to
    /// [`Self::BROWSER_KEPT_ROOM_MESSAGES`]. Inactive rooms left mid-upload drop their
    /// regular timeline messages and retain only active outgoing upload messages.
    pub(super) fn evict_inactive_room_messages(&mut self) {
        if !self.platform.is_browser() || self.matrix.is_none() {
            return;
        }
        let limit = Self::BROWSER_KEPT_ROOM_MESSAGES;
        let mut keep = std::collections::HashSet::with_capacity(limit);
        if let Some(open) = self.open_index()
            && let Some(room) = self.rooms.get(open)
        {
            keep.insert(room.id.clone());
        }
        for id in self.room_history.iter().rev() {
            if keep.len() >= limit {
                break;
            }
            if self.rooms.iter().any(|room| room.id == *id) {
                keep.insert(id.clone());
            }
        }
        for room in &mut self.rooms {
            if room.messages.is_empty() || keep.contains(&room.id) {
                continue;
            }
            room.messages.retain(|m| {
                m.state == SendState::Sending
                    && m.local.is_none()
                    && (m.upload.is_some() || m.file.is_some() || m.image.is_some())
            });
            room.messages.shrink_to_fit();
        }
    }

    /// Records `room_id` at the back of the visited-room history, deduplicated and capped.
    pub(crate) fn record_room_history(&mut self, room_id: String) {
        self.room_history.retain(|id| id != &room_id);
        self.room_history.push(room_id);
        if self.room_history.len() > Self::MAX_ROOM_HISTORY {
            let excess = self.room_history.len() - Self::MAX_ROOM_HISTORY;
            self.room_history.drain(..excess);
        }
    }

    /// Index in `self.rooms` of the most recently visited room other than the open one,
    /// automatically skipping left/missing rooms.
    pub(crate) fn last_room_index(&self) -> Option<usize> {
        let current = self.room_id();
        self.room_history.iter().rev().find_map(|id| {
            if current.as_deref() == Some(id.as_str()) {
                return None;
            }
            self.rooms.iter().position(|room| room.id == *id)
        })
    }

    /// Switches back to the last visited room, exiting any space filter that hides it.
    pub(crate) fn open_last_room(&mut self) {
        match self.last_room_index() {
            Some(index) => self.show_room(index),
            None => self.show_toast("No previous room"),
        }
    }

    pub(crate) fn find_joined_room(&self, target: &str) -> Option<usize> {
        self.rooms.iter().position(|room| {
            !room.is_pending() && (room.id == target || room.alias.as_deref() == Some(target))
        })
    }
}

#[cfg(test)]
mod tests;
