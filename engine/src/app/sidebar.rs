//! The room list at the side: which rooms stand in it and in what order, the filter that is typed
//! into it, the chosen space, and the keyboard's cursor. A new list from the server comes in here
//! too (`App::apply_rooms`). It is drawn in `ui/sidebar.rs`; what opening a room does is in
//! `open_room.rs`, and joining, inviting and leaving in `rooms.rs`.

use super::App;
use super::composer::ComposeMode;
use super::timeline::TimelineState;
use crate::action::Pane;
use crate::app::notices::SESSION_SETTLE;
use crate::lineedit::LineEdit;
use crate::matrix::{RoomCategory, RoomSummary};
use crate::modal::Modal;
use crate::model::{Room, RoomKind};
use crate::time::Instant;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SideRow {
    Section(RoomKind),
    /// Index into `App::rooms`.
    Room(usize),
    /// The second line of a room: its latest message.
    Preview(usize),
}

#[derive(Debug, Default)]
pub struct SidebarState {
    /// Position of the keyboard cursor among the visible rooms.
    pub cursor: usize,
    pub filter: LineEdit,
    /// Whether the room filter was explicitly activated for typing (via
    /// `Action::FocusRoomFilter` / `"Find a room"`, tapping `HitId::RoomFilter`,
    /// typing/pasting/editing into the filter, or DOM focus arriving on `RoomFilter`).
    /// Stays `false` when passively landing on the room list to browse (`< Rooms`,
    /// `CloseChat`, `set_focus`, empty sidebar tap, session reset, or when the shell's
    /// native field loses DOM focus).
    pub filter_active: bool,
    /// Whether the room filter was opened to type into (`Action::FocusRoomFilter`, a click on
    /// it) and nothing was typed there since. After that its text says whether the keys are
    /// the filter's or the list's ([`TextPlace::RoomList`](super::TextPlace::RoomList)).
    pub filter_opened: bool,
    /// Session-only quick filter: only show unread rooms (plus the open room).
    pub unread_only: bool,
    /// Session-only quick filter: only show direct chats (plus the open room).
    pub people_only: bool,
    pub width: u16,
    /// Put away by the user: one pane fills the window, the list when it has the focus.
    pub hidden: bool,
    pub scroll: usize,
    pub reveal_cursor: bool,
}

impl SidebarState {
    /// Whether the filter is being typed into: it has text, or was opened for some. The
    /// letters are the filter's then, and else the list's.
    pub(crate) fn typing_in_filter(&self) -> bool {
        self.filter_opened || !self.filter.is_empty()
    }

    /// The rooms are looked for with this: what stands in the filter, without the spaces around it.
    /// (A phone's keyboard puts one after a word that it offers.)
    pub(crate) fn looks_for(&self) -> &str {
        self.filter.trim()
    }

    /// The session ended: what was looked for in the list, and the place in it, are not the
    /// next one's. The look of the list stays.
    pub(super) fn reset_session(&mut self) {
        let Self {
            cursor,
            filter,
            filter_active,
            filter_opened,
            unread_only,
            people_only,
            scroll,
            // The settings.
            width: _,
            hidden: _,
            // Only asks the next draw for the cursor's row.
            reveal_cursor: _,
        } = self;
        *cursor = 0;
        filter.clear();
        *filter_active = false;
        *filter_opened = false;
        *unread_only = false;
        *people_only = false;
        *scroll = 0;
    }
}

impl App {
    /// Rooms that pass the filter, in the order the sidebar shows them.
    pub(crate) fn visible_rooms(&self) -> Vec<usize> {
        let wanted = self.sidebar.looks_for();
        let needle = (!wanted.is_empty()).then(|| wanted.to_lowercase());
        let open = self.open_index();
        let mut out = Vec::with_capacity(if needle.is_none() {
            self.rooms.len()
        } else {
            0
        });
        let mut lower_buf = String::new();
        for kind in RoomKind::SECTIONS {
            for (i, room) in self.rooms.iter().enumerate() {
                if room.kind != kind {
                    continue;
                }
                // Invitations and pending knocks are shown in every space: they belong to none yet.
                if self.space.is_some()
                    && !room.is_pending()
                    && !self.space_rooms.contains(&room.id)
                {
                    continue;
                }
                // The open room stays in the list whatever the quick filters say.
                if Some(i) != open
                    && ((self.sidebar.unread_only && !room.shows_unread())
                        || (self.sidebar.people_only && !room.direct))
                {
                    continue;
                }
                if let Some(needle) = &needle {
                    lower_buf.clear();
                    if room.name.is_ascii() {
                        lower_buf.push_str(&room.name);
                        lower_buf.make_ascii_lowercase();
                    } else {
                        lower_buf.push_str(&room.name.to_lowercase());
                    }
                    if !lower_buf.contains(needle.as_str()) {
                        continue;
                    }
                }
                out.push(i);
            }
        }
        out
    }

    pub(crate) fn sidebar_rows(&self) -> Vec<SideRow> {
        let mut rows = Vec::new();
        let mut section = None;
        for index in self.visible_rooms() {
            let kind = self.rooms[index].kind;
            if section != Some(kind) {
                section = Some(kind);
                rows.push(SideRow::Section(kind));
            }
            rows.push(SideRow::Room(index));
            if self.room_previews {
                rows.push(SideRow::Preview(index));
            }
        }
        rows
    }

    /// The room under the sidebar's keyboard cursor.
    pub(crate) fn cursor_room(&self) -> Option<usize> {
        let visible = self.visible_rooms();
        visible
            .get(self.sidebar.cursor.min(visible.len().saturating_sub(1)))
            .copied()
    }

    /// The display label of the space at `at` ("Parent › Child" for sub-spaces).
    pub(crate) fn space_display_name(&self, at: usize) -> Option<String> {
        let space = self.spaces.get(at)?;
        if space.level == 0 {
            return Some(space.name.clone());
        }
        match self.spaces[..at].iter().rev().find(|s| s.level == 0) {
            Some(parent) => Some(format!("{} › {}", parent.name, space.name)),
            None => Some(space.name.clone()),
        }
    }

    /// The name of the selected space, for the room list's header. A space inside
    /// another is shown with its parent, so it is clear where it sits.
    pub(crate) fn space_name(&self) -> Option<String> {
        self.space_display_name(self.space_at?)
    }

    fn space_room_ids(&self, at: usize) -> std::collections::HashSet<&str> {
        let mut ids = std::collections::HashSet::new();
        let Some(space) = self.spaces.get(at) else {
            return ids;
        };
        ids.extend(space.rooms.iter().map(String::as_str));
        // A top-level space lists only what is directly in it; the rooms of the
        // spaces inside it follow in the list and belong to the view as well,
        // deduplicated so shared rooms inside the tree count once.
        if space.level == 0 {
            for inner in self.spaces[at + 1..].iter().take_while(|s| s.level > 0) {
                ids.extend(inner.rooms.iter().map(String::as_str));
            }
        }
        ids
    }

    fn aggregate_space_unread(&self, include: impl Fn(&Room) -> bool) -> crate::model::SpaceUnread {
        let mut out = crate::model::SpaceUnread::default();
        for room in &self.rooms {
            if room.muted || !include(room) {
                continue;
            }
            if room.shows_unread() {
                out.unread = true;
            }
            out.notifications = out.notifications.saturating_add(u64::from(room.unread));
            out.mention |= room.mention;
        }
        out
    }

    /// Aggregated unread state across all non-muted rooms.
    pub(crate) fn all_spaces_unread(&self) -> crate::model::SpaceUnread {
        self.aggregate_space_unread(|_| true)
    }

    /// Unread state for the space at `at` (sub-spaces count into their level-0 parent
    /// without internal double-counting; muted rooms excluded).
    pub(crate) fn space_unread(&self, at: usize) -> crate::model::SpaceUnread {
        let ids = self.space_room_ids(at);
        self.aggregate_space_unread(|room| ids.contains(room.id.as_str()))
    }

    /// Aggregated unread state for the currently selected space, if any.
    pub(crate) fn selected_space_unread(&self) -> Option<crate::model::SpaceUnread> {
        self.space_at.map(|at| self.space_unread(at))
    }

    /// Unread state for rooms in other spaces outside the currently selected space
    /// (muted rooms excluded). Empty when "All rooms" is active.
    pub(crate) fn other_spaces_unread(&self) -> crate::model::SpaceUnread {
        if self.space_at.is_none() {
            return crate::model::SpaceUnread::default();
        }
        let mut other_ids = std::collections::HashSet::new();
        for space in &self.spaces {
            for id in &space.rooms {
                if !self.space_rooms.contains(id.as_str()) {
                    other_ids.insert(id.as_str());
                }
            }
        }
        self.aggregate_space_unread(|room| other_ids.contains(room.id.as_str()))
    }

    /// Narrows the room list to the space at this position in `spaces` (`None`: all
    /// rooms). By position, not id: a space inside two others is listed twice.
    pub(crate) fn select_space(&mut self, at: Option<usize>) {
        self.set_space(at);
        self.sidebar.cursor = 0;
        self.sidebar.scroll = 0;
        self.sidebar.reveal_cursor = true;
    }

    pub(super) fn set_space(&mut self, at: Option<usize>) {
        self.space_rooms.clear();
        self.space = None;
        self.space_at = None;
        let Some(at) = at.filter(|at| *at < self.spaces.len()) else {
            return;
        };
        self.space_rooms = self
            .space_room_ids(at)
            .into_iter()
            .map(str::to_owned)
            .collect();
        self.space = Some(self.spaces[at].id.clone());
        self.space_at = Some(at);
    }

    pub(super) fn toggle_sidebar_filter(&mut self, unread: bool) {
        let cursor_id = self.cursor_room().map(|r| self.rooms[r].id.clone());
        if unread {
            self.sidebar.unread_only = !self.sidebar.unread_only;
        } else {
            self.sidebar.people_only = !self.sidebar.people_only;
        }
        let visible = self.visible_rooms();
        if let Some(id) = cursor_id
            && let Some(pos) = visible.iter().position(|&i| self.rooms[i].id == id)
        {
            self.sidebar.cursor = pos;
        } else {
            self.sidebar.cursor = self.sidebar.cursor.min(visible.len().saturating_sub(1));
        }
        self.sidebar.reveal_cursor = true;
    }

    /// Alt-S and the arrows in the room list: all rooms, then each space in turn.
    pub(super) fn step_space(&mut self, delta: isize) {
        if self.spaces.is_empty() {
            self.show_toast("You are not in any space");
            return;
        }
        // Position 0 is "all rooms".
        let count = self.spaces.len() as isize + 1;
        let at = self.space_at.map_or(0, |i| i as isize + 1);
        let next = (at + delta).rem_euclid(count);
        self.select_space((next > 0).then(|| next as usize - 1));
    }

    pub(super) fn apply_spaces(&mut self, spaces: Vec<crate::matrix::SpaceSummary>) {
        // The selected space again, where it is now: at the same place if it still
        // is that space, else wherever it went. Gone means all rooms.
        let selected = self.space.take();
        let was_at = self.space_at.take();
        let shown_listed = match &self.modal {
            Some(Modal::RoomInfo(info)) => self.spaces.iter().any(|s| s.id == info.room_id),
            _ => false,
        };
        self.spaces = spaces;
        let at = selected.and_then(|id| {
            was_at
                .filter(|at| self.spaces.get(*at).is_some_and(|s| s.id == id))
                .or_else(|| self.spaces.iter().position(|s| s.id == id))
        });
        // A background update does not move the list under the user.
        self.set_space(at);
        let last = self.visible_rooms().len().saturating_sub(1);
        self.sidebar.cursor = self.sidebar.cursor.min(last);
        // First the new selection, which an open room info then follows.
        self.select_pending_space();
        self.follow_spaces(shown_listed);
    }

    /// Ctrl-↑/↓: opens the neighbouring room in the list, wrapping at the ends, and
    /// leaves the focus where it was.
    pub(super) fn step_room(&mut self, delta: isize) {
        let rooms = self.visible_rooms();
        if rooms.is_empty() {
            return;
        }
        // With no chat open the list's cursor is what there is to step from.
        let from = match self.open_index() {
            Some(open) => rooms.iter().position(|index| *index == open),
            None => Some(self.sidebar.cursor.min(rooms.len() - 1)),
        };
        let next = match from {
            Some(at) => (at as isize + delta).rem_euclid(rooms.len() as isize) as usize,
            None => 0,
        };
        // The focus the user chose stays; the one the closed chat left in the room
        // list was not chosen, and the room that opens is to be seen.
        let focus = (!self.chat_closed).then_some(self.focus);
        let opened = rooms[next];
        self.open_room(opened);
        // The list follows, so the open room is always in view.
        self.sidebar.cursor = self
            .visible_rooms()
            .iter()
            .position(|index| *index == opened)
            .unwrap_or(0);
        self.sidebar.reveal_cursor = true;
        if let Some(focus) = focus
            && focus != Pane::Composer
        {
            self.set_focus(focus);
        }
    }

    pub(super) fn move_sidebar_cursor(&mut self, delta: isize) {
        let count = self.visible_rooms().len();
        if count == 0 {
            return;
        }
        let current = self.sidebar.cursor.min(count - 1) as isize;
        self.sidebar.cursor = (current + delta).clamp(0, count as isize - 1) as usize;
        self.sidebar.reveal_cursor = true;
    }

    /// Replaces the room list with the server's, keeping what belongs to the UI (drafts,
    /// loaded messages) and keeping the same room open even if its position changed.
    pub(super) fn apply_rooms(&mut self, summaries: Vec<RoomSummary>) {
        // An old room whose new room is joined is not listed (see `replaced`).
        let summaries = self.leave_out_replaced(summaries);
        let mut open_id = self.room().map(|room| room.id.clone());
        let prev_open_id = open_id.clone();
        // With no chat open, `active` is the room that was left: followed to its new
        // place like the open one, but never opened.
        let left_id = self
            .chat_closed
            .then(|| self.rooms.get(self.active))
            .flatten()
            .map(|room| room.id.clone());
        // Rooms arrive in batches. If all we could show so far was a pending invite or
        // knock, look again: a real conversation is the better default.
        let mut switched_from_pending = false;
        if self.auto_opened && self.room().is_some_and(|room| room.is_pending()) {
            open_id = None;
            switched_from_pending = true;
        }
        let cursor_id = self
            .cursor_room()
            .and_then(|i| self.rooms.get(i))
            .map(|room| room.id.clone());
        let old_kinds: std::collections::HashMap<String, RoomKind> = self
            .rooms
            .iter()
            .map(|room| (room.id.clone(), room.kind))
            .collect();
        let drawn_rooms = self.drawn_rooms();
        // Before the first list there is nothing to compare with: no news then.
        let had_rooms = !self.rooms.is_empty();
        let mut risen = Vec::new();
        let mut ended_calls = Vec::new();
        let mut chat_came = false;
        let mut old: std::collections::HashMap<String, Room> = self
            .rooms
            .drain(..)
            .map(|room| (room.id.clone(), room))
            .collect();
        self.rooms = summaries
            .into_iter()
            .map(|summary| {
                let kind = match summary.category {
                    RoomCategory::Invite => RoomKind::Invite,
                    RoomCategory::Knock => RoomKind::Knock,
                    RoomCategory::Favourite => RoomKind::Favourite,
                    RoomCategory::Person => RoomKind::Person,
                    RoomCategory::Room => RoomKind::Room,
                    RoomCategory::LowPriority => RoomKind::LowPriority,
                };
                let known = old.remove(&summary.id);
                // The server counts what the account's rules say deserves a
                // notification. A count that went up is news, on any server.
                if let Some(room) = &known
                    && had_rooms
                    && !kind.is_pending()
                    && summary.server_notifications > room.server_count
                    && self
                        .session_started
                        .is_some_and(|at| at.elapsed() >= SESSION_SETTLE)
                {
                    risen.push(crate::matrix::Notice {
                        room_id: summary.id.clone(),
                        room: summary.name.clone(),
                        sender: String::new(),
                        thread: None,
                        body: match summary.server_notifications {
                            1 => "New message".to_owned(),
                            n => format!("{n} new messages"),
                        },
                        highlight: summary.mention,
                    });
                }
                let had_call = known.as_ref().is_some_and(|r| r.call_participants > 0);
                chat_came |= summary.direct && !known.as_ref().is_some_and(|r| r.direct);
                let mut room = known.unwrap_or_else(|| {
                    let mut room = Room::new(&summary.id, &summary.name, kind);
                    room.draft = self.take_left_out_draft(&summary.id).unwrap_or_default();
                    room
                });
                room.server_count = summary.server_notifications;
                room.name = summary.name;
                room.kind = kind;
                room.unread = summary.notifications.min(u32::MAX as u64) as u32;
                room.marked_unread = self.unread.settle(&summary.id, summary.marked_unread);
                room.bold = summary.unread;
                room.mention = summary.mention;
                room.mentions = summary.mentions.min(u32::MAX as u64) as u32;
                room.avatar = summary.avatar;
                room.preview = summary.preview;
                room.alias = summary.alias;
                room.direct = summary.direct;
                room.muted = summary.muted;
                room.encrypted = summary.encrypted;
                room.call_participants = summary.call_participants;
                room.lineage = summary.lineage;
                if had_call && summary.call_participants == 0 {
                    ended_calls.push(room.id.clone());
                }
                room
            })
            .collect();
        self.places_follow_rooms(drawn_rooms);

        if chat_came {
            self.direct_chat_came();
        }

        // What is left over is gone from the list, and its drafts with it. An old room
        // left out as replaced is not gone: it keeps its drafts. The gallery of either
        // closes, and a recording for a room that is gone ends (see `end_work_in`).
        for (room_id, room) in &mut old {
            let replaced = self.is_left_out(room_id);
            if replaced {
                self.keep_draft_of(room_id, std::mem::take(&mut room.draft));
            } else {
                self.forget_what_is_written_in(room_id);
            }
            self.end_work_in(room_id, replaced);
        }
        if self.ringing_call.as_ref().is_some_and(|ring| {
            ended_calls.contains(&ring.room_id) || old.contains_key(&ring.room_id)
        }) {
            self.ringing_call = None;
        }

        // Held back for a moment: if the full notification (with sender and text)
        // arrives for the same room, it is shown instead.
        let now = Instant::now();
        self.count_notices
            .extend(risen.into_iter().map(|notice| (now, notice)));

        let position = |rooms: &[Room], id: &Option<String>| {
            id.as_ref()
                .and_then(|id| rooms.iter().position(|room| room.id == *id))
        };
        let was_pending = open_id
            .as_ref()
            .and_then(|id| old_kinds.get(id))
            .is_some_and(|kind| kind.is_pending());
        let mut reopened = None;
        match position(&self.rooms, &open_id) {
            Some(index) => {
                self.active = index;
                if self
                    .rooms
                    .get(index)
                    .is_some_and(|r| r.unread == 0 && !r.bold && !r.mention)
                {
                    self.timeline.hidden_read_state = None;
                }
                // An accepted invitation or approved knock becomes a room with messages to load.
                if was_pending && !self.rooms[index].is_pending() {
                    let id = self.rooms[index].id.clone();
                    self.clear_room_notice_cooldown(&id);
                    self.timeline = TimelineState::default();
                    self.begin_unread_line();
                    self.request_timeline();
                    self.request_members_for_open_room();
                }
            }
            // The user closed the chat: a new list opens none, whatever became of the
            // room that was left (its place is found below, with the cursor's).
            None if self.chat_closed => {}
            None => {
                // The open room is gone (or this is the first list): show the first one
                // that is a real conversation, with its own draft. A draft for the
                // vanished room has nowhere to go.
                self.auto_opened = true;
                self.threads.open = None;
                self.close_timeline_viewer();
                // (An empty list decides nothing about the room to open again.)
                let again = (!self.rooms.is_empty())
                    .then(|| self.reopen_room.take())
                    .flatten()
                    .and_then(|id| {
                        self.rooms
                            .iter()
                            .position(|room| room.id == id && !room.is_pending())
                    });
                self.active = again
                    .or_else(|| self.rooms.iter().position(|room| !room.is_pending()))
                    .unwrap_or(0);
                reopened = again;
                if open_id.is_none() {
                    self.first_room_opened(again.is_some());
                }
                self.timeline = TimelineState::default();
                self.row_cache = None;
                self.places_leave_messages();
                if matches!(self.compose_mode, ComposeMode::Edit(_)) {
                    self.end_edit();
                }
                self.compose_mode = ComposeMode::Normal;
                self.typing_sent = None;
                if open_id.is_some() {
                    let (draft, new_id) = self
                        .rooms
                        .get_mut(self.active)
                        .map(|room| (std::mem::take(&mut room.draft), Some(room.id.clone())))
                        .unwrap_or((String::new(), None));
                    self.composer.set_text(&draft);
                    if let Some(id) = new_id {
                        self.restore_room_marks(&id);
                    } else {
                        self.clear_completion_marks();
                    }
                } else {
                    // First list or auto-switched off a pending invite or knock: restore
                    // the newly opened room's draft when nothing was typed yet; merge
                    // when both early typing and an in-memory draft exist (a stored one
                    // that arrives after `OpenRoom` is merged then); clear stale text when
                    // an auto-opened pending room vanished leaving no rooms.
                    match self.rooms.get_mut(self.active) {
                        Some(room) if room.is_pending() => {}
                        Some(room) => {
                            let draft = std::mem::take(&mut room.draft);
                            let id = room.id.clone();
                            let scope = (id.clone(), None);
                            if self.composer.text().trim().is_empty() {
                                self.composer.set_text(&draft);
                                self.restore_room_marks(&id);
                            } else {
                                self.merge_saved_draft(&scope, &draft, true);
                            }
                        }
                        None => {
                            if switched_from_pending {
                                self.composer.set_text("");
                                self.clear_completion_marks();
                            }
                        }
                    }
                }
                self.begin_unread_line();
                self.request_timeline();
                self.request_members_for_open_room();
                if let Some(id) = self.open_room_id().map(str::to_owned)
                    && prev_open_id.as_deref() != Some(id.as_str())
                {
                    self.clear_room_notice_cooldown(&id);
                }
            }
        }
        if let Some(index) = reopened.or_else(|| position(&self.rooms, &cursor_id))
            && let Some(at) = self.visible_rooms().iter().position(|i| *i == index)
        {
            self.sidebar.cursor = at;
            // It may be far down the list.
            self.sidebar.reveal_cursor |= reopened.is_some();
        }
        if self.chat_closed {
            // The room that was left, where it is now; if it is gone, the one under
            // the cursor is as good a place to remember.
            self.active = position(&self.rooms, &left_id)
                .or_else(|| self.cursor_room())
                .unwrap_or(0);
        }
    }
}

#[cfg(test)]
mod tests;
