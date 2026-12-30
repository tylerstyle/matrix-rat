//! The messages of the open chat: asking the worker for them, taking in what comes, loading older
//! and newer ones as the view reaches them, and telling the server what was read. The view may
//! also stand at an older message, apart from the newest (`detached`). They are laid out and
//! drawn in `ui/timeline.rs`; a thread's own part is in `thread.rs`.

use std::time::Duration;

use super::App;
use crate::action::Pane;
use crate::matrix::MatrixCmd;
use crate::model::{ItemRef, Message, MsgKind};

/// Requests for newer messages of a slice that brought nothing to show (only hidden
/// events) before giving up on filling the view by ourselves.
pub(super) const MAX_EMPTY_FORWARD: u8 = 5;

#[derive(Default)]
pub struct TimelineState {
    pub selected: Option<usize>,
    /// Rows scrolled up from the newest message.
    pub scroll: usize,
    /// Ask the next draw to bring the selected message into view.
    pub reveal_selected: bool,
    /// Ask the next draw to put the "new" line at the top of the view, if what is
    /// below it does not fit (else the newest message stays at the bottom).
    pub reveal_unread: bool,
    /// Visible rows, as of the last draw.
    pub page: usize,
    /// The selected message was drawn in the last frame (used by the height refit).
    pub selected_in_view: bool,
    /// Set by the draw when the oldest loaded message is on screen.
    pub want_older: bool,
    /// The oldest loaded message was on screen in the last draw (kept, where
    /// `want_older` is taken by the request it brings).
    pub at_top: bool,
    pub loading_older: bool,
    /// When the last request for older history could not be loaded (not the start). It
    /// is asked again once the sync is back, when the user scrolls up, or after a pause
    /// that grows with each failure in a row ([`older_retry_pause`]); not at once by itself
    /// while the view is not full, which would ask a server that is down over and over.
    pub older_failed: Option<crate::time::Instant>,
    /// Requests for older history in a row that could not be loaded.
    pub older_failures: u8,
    /// There is no older history to load.
    pub reached_start: bool,
    /// The user scrolled towards older messages since the last request.
    pub older_armed: bool,
    /// The rows do not fill the view (as of the last draw).
    pub view_full: bool,
    /// Message count when the running request for history was made.
    pub count_at_request: usize,
    /// Consecutive history requests that added nothing visible.
    pub empty_batches: u8,
    /// A history request failed: stop automatic viewport filling from looping, while
    /// leaving `reached_start == false` so explicit user retries still work.
    pub auto_fill_failed: bool,
    /// The messages were drawn in the last frame.
    pub drawn: bool,
    /// Event id of the newest message a read receipt was sent for.
    pub marked_read: Option<String>,
    /// Server unread state last marked as read for the open room, to avoid resending
    /// `MarkRead` every frame when unread messages are all ignored/hidden.
    pub hidden_read_state: Option<(String, u64, u32, bool, bool)>,
    /// Set when viewing an event-focused `/context` slice instead of the live tail.
    pub detached: bool,
    /// Set by the draw when the newest loaded row of a detached slice is on screen.
    pub want_newer: bool,
    pub loading_newer: bool,
    /// The forward end of the detached slice has reached the live tail.
    pub reached_end: bool,
    /// The user scrolled towards newer messages since the last forward request.
    pub newer_armed: bool,
    /// Message count when the running forward-pagination request was made.
    pub forward_count_at_request: usize,
    /// Consecutive forward-pagination requests that added nothing visible.
    pub empty_forward_batches: u8,
    /// New remote messages arrived on the room/thread's live timeline while detached.
    pub detached_new: u32,
    /// Which timeline generation last supplied the shown messages. Cleared on reset
    /// or when another timeline is requested so the next snapshot matches selection
    /// and pending replies or edits by event id instead of local timeline id.
    pub generation: Option<u64>,
}

/// Hand-written: what was marked read names an event and a room; only whether there is
/// one is shown.
impl std::fmt::Debug for TimelineState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TimelineState")
            .field("selected", &self.selected)
            .field("scroll", &self.scroll)
            .field("reveal_selected", &self.reveal_selected)
            .field("reveal_unread", &self.reveal_unread)
            .field("page", &self.page)
            .field("selected_in_view", &self.selected_in_view)
            .field("want_older", &self.want_older)
            .field("loading_older", &self.loading_older)
            .field("older_failed", &self.older_failed.is_some())
            .field("older_failures", &self.older_failures)
            .field("reached_start", &self.reached_start)
            .field("older_armed", &self.older_armed)
            .field("view_full", &self.view_full)
            .field("at_top", &self.at_top)
            .field("count_at_request", &self.count_at_request)
            .field("empty_batches", &self.empty_batches)
            .field("auto_fill_failed", &self.auto_fill_failed)
            .field("drawn", &self.drawn)
            .field("marked_read", &self.marked_read.is_some())
            .field("hidden_read_state", &self.hidden_read_state.is_some())
            .field("detached", &self.detached)
            .field("want_newer", &self.want_newer)
            .field("loading_newer", &self.loading_newer)
            .field("reached_end", &self.reached_end)
            .field("newer_armed", &self.newer_armed)
            .field("forward_count_at_request", &self.forward_count_at_request)
            .field("empty_forward_batches", &self.empty_forward_batches)
            .field("detached_new", &self.detached_new)
            .field("generation", &self.generation)
            .finish()
    }
}

impl App {
    /// Leaves a detached `/context` slice and reloads the live timeline for the active room
    /// (or open thread).
    pub(crate) fn return_to_live(&mut self) {
        self.cancel_pending_jump();
        let keep_selection = (self.focus == Pane::Timeline)
            .then_some(self.timeline.selected)
            .flatten();
        self.timeline = TimelineState::default();
        self.timeline.selected = keep_selection;
        self.row_cache = None;
        self.timeline_rev += 1;
        self.repaint = true;
        if let Some(root) = self.threads.open_root().map(str::to_owned) {
            self.generation = self.allocate_gen();
            if let Some(room_id) = self.room_id() {
                self.send_matrix(MatrixCmd::OpenThread {
                    room_id,
                    root,
                    generation: self.generation,
                });
            }
        } else {
            self.request_timeline();
        }
    }

    /// System lines and the "new" marker cannot be selected.
    pub(super) fn selectable(&self, index: usize) -> bool {
        self.messages()
            .get(index)
            .is_some_and(|m| !matches!(m.kind, MsgKind::System | MsgKind::ReadMarker))
    }

    /// The nearest selectable message from `from` in the given direction, inclusive.
    pub(super) fn find_selectable(&self, from: usize, forward: bool) -> Option<usize> {
        if forward {
            (from..self.messages().len()).find(|i| self.selectable(*i))
        } else {
            (0..=from.min(self.messages().len().checked_sub(1)?))
                .rev()
                .find(|i| self.selectable(*i))
        }
    }

    /// Allocates a strictly increasing timeline/jump generation id so late worker
    /// events for a superseded view or cancelled jump are dropped.
    pub(crate) fn allocate_gen(&mut self) -> u64 {
        self.next_gen = self.next_gen.max(self.generation).wrapping_add(1).max(1);
        self.next_gen
    }

    /// Asks the worker for the open room's timeline. Every call starts a new
    /// generation, so late updates for an earlier room are recognised and dropped.
    pub(super) fn request_timeline(&mut self) {
        self.generation = self.allocate_gen();
        if let Some(room_id) = self.room_id() {
            self.send_matrix(MatrixCmd::OpenRoom {
                room_id,
                generation: self.generation,
            });
        }
        self.follow_room_emotes();
    }

    /// Called after each draw: loads older messages when the view shows the oldest
    /// loaded one, and newer ones when at the bottom of a detached slice.
    pub fn after_draw(&mut self) {
        // A custom emoji's picture travelled in a cell that was painted over: drawn
        // again, with another copy carrying it (see `ImageStore::verify`).
        if self.images.take_redraw() {
            self.dirty = true;
        }
        // Drawing the messages changed what they are laid out from.
        if crate::ui::outdated_by_drawing(self) {
            self.dirty = true;
        }
        self.maybe_mark_read();
        self.maybe_load_older();
        self.maybe_load_newer();
        self.send_image_requests();
        self.send_preview_requests();
        self.identity_watch();
    }

    /// Sends a read receipt, but only for what the user can actually be looking at:
    /// the messages are on screen, at the newest live message, nothing covers them and the
    /// terminal window has the focus. Once per newest message.
    fn maybe_mark_read(&mut self) {
        // No chat is open: nothing is on screen to have been read.
        if self.chat_closed {
            self.timeline.drawn = false;
            return;
        }
        let seen = std::mem::take(&mut self.timeline.drawn)
            && !self.timeline.detached
            && self.timeline.scroll == 0
            && self.modal.is_none()
            && !self.help_open
            && !self.images.viewer_open()
            && !self.video_open()
            && self.window_focused;
        // A thread whose replies have not arrived yet shows nothing to have read.
        if !seen || !self.worker_live() || self.thread_loading() {
            return;
        }
        // Where the "new" line goes is read from the room's first messages after
        // opening it; a receipt sent before that would move what it is read from. And a
        // room the app may still change for another was not chosen to be read.
        if self.unread_line_pending() || self.first_room_may_change() {
            return;
        }
        let newest = self.messages().iter().rev().find_map(|m| match &m.item {
            Some(ItemRef::Event(id)) => Some(id.clone()),
            _ => None,
        });
        let hidden_unread = self.room().is_some_and(|r| {
            !r.is_pending() && !r.marked_unread && (r.unread > 0 || r.bold || r.mention)
        });
        let unread_state = self
            .room()
            .map(|r| (r.id.clone(), r.server_count, r.unread, r.bold, r.mention));
        if newest.is_some() && newest != self.timeline.marked_read {
            self.note_read(newest.as_deref());
            self.timeline.marked_read = newest;
            self.timeline.hidden_read_state = unread_state;
        } else if self.has_pending_unread_mark()
            || (hidden_unread && unread_state != self.timeline.hidden_read_state)
        {
            // The bottom of the room is on screen with no new visible messages, yet the
            // room opened unread, settled at a trailing marker, or the server still counts
            // unread messages (e.g. from ignored senders): send a read receipt to clear them.
            self.note_read(newest.as_deref());
            self.timeline.hidden_read_state = unread_state;
        } else {
            return;
        }
        if let Some(room_id) = self.room_id() {
            self.send_matrix(MatrixCmd::MarkRead {
                room_id,
                public: self.read_receipts,
            });
        }
    }

    /// Loads older messages when the oldest loaded one is on screen. A request is only
    /// made to fill a view that is not full yet, or after the user scrolled up; a
    /// finished request alone never triggers the next one once the view is full.
    pub(super) fn maybe_load_older(&mut self) {
        /// Requests that brought nothing to show (only hidden events) before giving
        /// up on filling the view by ourselves.
        const MAX_EMPTY: u8 = 5;
        let count = self.messages().len();
        let view = &mut self.timeline;
        if !std::mem::take(&mut view.want_older) || view.loading_older || view.reached_start {
            return;
        }
        // A failed page stops it (`auto_fill_failed`) until its pause is over, the sync is
        // back, or a page loads (see `older_retry_tick`).
        let filling = !view.view_full && !view.auto_fill_failed && view.empty_batches < MAX_EMPTY;
        if !(view.older_armed || filling) {
            return;
        }
        if !self.worker_live() || self.room().is_none_or(|r| r.is_pending()) {
            return;
        }
        self.timeline.older_armed = false;
        self.timeline.older_failed = None;
        self.timeline.loading_older = true;
        self.timeline.count_at_request = count;
        if let Some(room_id) = self.room_id() {
            self.send_matrix(MatrixCmd::Paginate {
                room_id,
                generation: self.generation,
            });
        }
    }

    /// Loads newer messages when the newest loaded message of a detached `/context` slice
    /// is on screen and either the view is not full yet or the user scrolled downward.
    fn maybe_load_newer(&mut self) {
        let count = self.messages().len();
        let view = &mut self.timeline;
        if !view.detached {
            view.want_newer = false;
            return;
        }
        if !std::mem::take(&mut view.want_newer) || view.loading_newer || view.reached_end {
            return;
        }
        let filling = !view.view_full && view.empty_forward_batches < MAX_EMPTY_FORWARD;
        if !(view.newer_armed || filling) {
            return;
        }
        if !self.worker_live() || self.room().is_none_or(|r| r.is_pending()) {
            return;
        }
        self.timeline.newer_armed = false;
        self.timeline.loading_newer = true;
        self.timeline.forward_count_at_request = count;
        if let Some(room_id) = self.room_id() {
            self.send_matrix(MatrixCmd::PaginateForwards {
                room_id,
                generation: self.generation,
            });
        }
    }

    /// Asks for image packs if any shown message has a custom emoji reaction.
    pub(crate) fn request_custom_reaction_emotes(&mut self) {
        let custom_reaction = self.messages().iter().any(|m| {
            m.reactions.iter().any(|r| {
                r.key
                    .get(..6)
                    .is_some_and(|scheme| scheme.eq_ignore_ascii_case("mxc://"))
            })
        });
        if custom_reaction {
            self.want_emotes();
        }
    }

    /// Replaces the open conversation's messages with `messages`, keeping the selection
    /// and any pending reply or edit on the same messages. On updates from the same
    /// timeline, messages match by their local timeline id (falling back to `ItemRef` if
    /// rebuilt in place); across a timeline change or reset, they match by `ItemRef`
    /// (covering both server event ids and in-flight transaction ids) so local ids from
    /// another timeline can never collide.
    pub(super) fn apply_timeline(&mut self, mut messages: Vec<Message>, same_timeline: bool) {
        // The worker told apart who shares a name among the messages; the room's
        // members, where the app holds them, may know of more.
        if let Some(room_id) = self.room_id() {
            self.complete.mark_namesakes(&room_id, &mut messages);
        }
        if let Some(security) = &self.verify.security {
            for message in &mut messages {
                message.say_what_helps(security);
            }
        }
        let selected_id = same_timeline
            .then(|| {
                self.timeline
                    .selected
                    .and_then(|i| self.messages().get(i).map(|m| m.id.clone()))
            })
            .flatten();
        let selected_item = self
            .timeline
            .selected
            .and_then(|i| self.messages().get(i))
            .and_then(|m| m.item.clone());
        let compose_id = same_timeline.then(|| self.compose_target_id()).flatten();
        let compose_item = self.compose_target_item();
        let before = self
            .messages_mut()
            .map(|target| std::mem::replace(target, messages))
            .unwrap_or_default();
        self.places_follow_messages(&before, same_timeline);
        self.request_custom_reaction_emotes();
        let find = |id: Option<&str>, item: Option<&ItemRef>| {
            id.and_then(|id| self.messages().iter().position(|m| m.id == id))
                .or_else(|| {
                    item.and_then(|wanted| {
                        self.messages()
                            .iter()
                            .position(|m| m.item.as_ref() == Some(wanted))
                    })
                })
        };
        let selected_at = find(selected_id.as_deref(), selected_item.as_ref());
        let compose_at = same_timeline.then(|| find(compose_id.as_deref(), compose_item.as_ref()));

        if self.timeline.selected.is_some() {
            self.timeline.selected =
                selected_at.or_else(|| self.find_selectable(usize::MAX, false));
            if self.timeline.selected.is_none() && self.focus == Pane::Timeline {
                self.set_focus(Pane::Composer);
            }
        }
        if let Some(compose_at) = compose_at {
            self.apply_remapped_compose(compose_at);
        } else {
            self.remap_compose_mode_by_item(compose_item.as_ref());
        }
        self.sync_timeline_viewer_on_timeline();
    }
}

/// How long after the `failures`th failure in a row older history is asked for again by
/// itself: 5 s, 15 s, 45 s, then a minute each time.
pub(super) fn older_retry_pause(failures: u8) -> Duration {
    const FIRST: Duration = Duration::from_secs(5);
    const LONGEST: Duration = Duration::from_secs(60);
    let steps = u32::from(failures.saturating_sub(1)).min(8);
    FIRST
        .saturating_mul(3u32.saturating_pow(steps))
        .min(LONGEST)
}

#[cfg(test)]
mod tests;
