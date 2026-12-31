//! From one picture of the chat to the next older or newer one in the viewer. Where no more are
//! loaded, older messages are asked for, a few times, until a picture comes. And the viewer keeps
//! up with the chat meanwhile: the picture shown may be changed or deleted, or the list may be
//! loaded anew.

use super::timeline_image;
use super::viewer::PictureKey;
use crate::app::App;
use crate::app::search::MAX_DIG;
use crate::matrix::MatrixCmd;
use crate::model::{Attachment, ImageInfo, Message};

pub(super) const VIEWER_DELETED: &str = "That message was deleted or changed";

const VIEWER_LOOKING: &str = "Looking for older pictures…";

const VIEWER_LOOKING_NEWER: &str = "Looking for newer pictures…";

const VIEWER_NO_OLDER: &str = "No older pictures";

const VIEWER_NO_NEWER: &str = "This is the newest picture";

const VIEWER_NO_NEWER_LOADED: &str = "This is the newest picture in the loaded messages";

const VIEWER_DIG_PAUSED: &str = "No older pictures found further back · ← keeps looking";

const VIEWER_DIG_NEWER_PAUSED: &str = "Earlier replies not loaded yet · → keeps looking";

const VIEWER_LOAD_FAILED: &str = "Could not load older messages · ← tries again";

const VIEWER_LOAD_NEWER_FAILED: &str = "Could not load earlier replies · → tries again";

const VIEWER_RESET_DIG: &str = "Timeline refreshed · ← keeps looking";

const VIEWER_RESET_NEWER_DIG: &str = "Timeline refreshed · → keeps looking";

/// What to do after one of these notices, for a viewer that has no room for why.
fn what_to_do(notice: &str) -> Option<&'static str> {
    match notice {
        VIEWER_DIG_PAUSED | VIEWER_RESET_DIG => Some("← keeps looking"),
        VIEWER_DIG_NEWER_PAUSED | VIEWER_RESET_NEWER_DIG => Some("→ keeps looking"),
        VIEWER_LOAD_FAILED => Some("← tries again"),
        VIEWER_LOAD_NEWER_FAILED => Some("→ tries again"),
        _ => None,
    }
}

/// Direction a timeline-viewer pagination dig will step once older pages arrive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DigDir {
    /// Stepping `←` from the oldest loaded picture (or oldest loaded reply in a thread).
    Older,
    /// Stepping `→` from an unbridged thread-root stand-in: load back to the thread's
    /// start first so the viewer lands on the earliest reply rather than skipping replies.
    NewerFromRoot,
}

impl App {
    /// Whether the active room or open thread can ask the worker for older messages.
    pub(in crate::app) fn viewer_can_paginate_older(&self) -> bool {
        self.worker_live()
            && !self.timeline.reached_start
            && self.room().is_some_and(|room| !room.is_pending())
    }

    /// Whether `message` is a picture that can be stepped onto without crossing an
    /// unbridged gap at the thread's stand-in root message.
    fn is_steppable_picture(&self, message: &Message) -> bool {
        timeline_image(message).is_some() && !self.is_unbridged_thread_root(message)
    }

    /// True when any picture follows the currently shown timeline picture in `messages()`.
    fn has_newer_loaded_picture(&self) -> bool {
        let Some(tv) = self.timeline_viewer.as_ref() else {
            return false;
        };
        let msgs = self.messages();
        let Some(cur) = msgs
            .iter()
            .enumerate()
            .find(|(i, m)| tv.current.matches(*i, m))
            .map(|(i, _)| i)
        else {
            return false;
        };
        msgs[cur + 1..].iter().any(|m| timeline_image(m).is_some())
    }

    /// Zero-clone summary of every picture in `messages()` around `current`:
    /// `(total_pictures, current_picture_position_if_present, current_is_unbridged_root)`.
    /// Counts the thread-root stand-in consistently whether viewing it or viewing a reply.
    pub(super) fn picture_counts(&self, current: &PictureKey) -> (usize, Option<usize>, bool) {
        let mut total = 0usize;
        let mut current_pos = None;
        let mut on_unbridged_root = false;
        for (i, message) in self.messages().iter().enumerate() {
            if timeline_image(message).is_none() {
                continue;
            }
            if current.matches(i, message) {
                current_pos = Some(total);
                on_unbridged_root = self.is_unbridged_thread_root(message);
            }
            total += 1;
        }
        (total, current_pos, on_unbridged_root)
    }

    /// Message index of the newest steppable picture strictly older than `sent_at` (for
    /// stepping older while the currently shown picture is outside the loaded window).
    fn older_picture_by_time(&self, sent_at: Option<u64>) -> Option<usize> {
        let cutoff = sent_at?;
        self.messages()
            .iter()
            .enumerate()
            .rev()
            .find(|(_, m)| self.is_steppable_picture(m) && m.sent_at.is_some_and(|t| t < cutoff))
            .map(|(i, _)| i)
    }

    /// Message index of the oldest steppable picture strictly newer than `sent_at` (or the
    /// oldest loaded picture if `sent_at` is unknown), for stepping newer while detached.
    fn newer_picture_by_time(&self, sent_at: Option<u64>) -> Option<usize> {
        self.messages()
            .iter()
            .enumerate()
            .find(|(_, m)| {
                self.is_steppable_picture(m)
                    && match sent_at {
                        Some(cutoff) => m.sent_at.is_some_and(|t| t > cutoff),
                        None => true,
                    }
            })
            .map(|(i, _)| i)
    }

    /// Whether the timeline picture viewer is currently paging back for older pictures.
    pub(crate) fn viewer_loading_older(&self) -> bool {
        self.images.viewer_open()
            && self
                .timeline_viewer
                .as_ref()
                .is_some_and(|tv| tv.digging > 0)
    }

    /// Cancels any active on-demand pagination dig for the timeline viewer and clears the
    /// "Looking for older pictures…" toast.
    pub(in crate::app) fn cancel_viewer_dig(&mut self) {
        if let Some(tv) = self.timeline_viewer.as_mut() {
            tv.digging = 0;
            tv.dig_tail = false;
        }
        self.clear_looking_toast();
    }

    /// Cancels an active dig on `TimelineReset`: if a dig was running, clears "Looking…"
    /// and tells the user so; if not digging, leaves the toast untouched.
    pub(in crate::app) fn cancel_viewer_dig_on_reset(&mut self) {
        let active_dir = self
            .timeline_viewer
            .as_ref()
            .and_then(|tv| (tv.digging > 0).then_some(tv.dig_dir));
        if let Some(tv) = self.timeline_viewer.as_mut() {
            tv.digging = 0;
            tv.dig_tail = false;
        }
        if let Some(dir) = active_dir {
            self.clear_looking_toast();
            let msg = match dir {
                DigDir::Older => VIEWER_RESET_DIG,
                DigDir::NewerFromRoot => VIEWER_RESET_NEWER_DIG,
            };
            self.show_toast(msg);
            self.dirty = true;
        }
    }

    /// Switches the open timeline viewer to the picture at `msg_idx`, cloning only that
    /// single picture's metadata and moving timeline selection to match without scrolling
    /// the hidden timeline underneath (the viewer reveals once when closing).
    fn select_timeline_picture(&mut self, msg_idx: usize) -> bool {
        let Some((key, info, attachment, name, size, sent_at)) = ({
            let msgs = self.messages();
            let Some(msg) = msgs.get(msg_idx) else {
                return false;
            };
            let Some(img) = timeline_image(msg) else {
                return false;
            };
            Some((
                PictureKey::of(msg_idx, msg, &img.key),
                img.clone(),
                img.attachment(),
                img.name.clone(),
                img.size,
                msg.sent_at,
            ))
        }) else {
            return false;
        };
        if let Some(tv) = self.timeline_viewer.as_mut() {
            tv.current = key;
            tv.sent_at = sent_at;
            tv.shown_media = (info.key.clone(), name.clone());
            tv.digging = 0;
            tv.dig_dir = DigDir::Older;
            tv.dig_tail = false;
            tv.attachment = attachment;
            tv.name = name;
            tv.size = size;
        }
        if self.selectable(msg_idx) {
            self.timeline.selected = Some(msg_idx);
        }
        self.confirm_large = None;
        self.images.open_viewer(&info);
        self.dirty = true;
        true
    }

    /// Clears the "Looking for older/newer pictures…" toast if it is currently showing.
    pub(super) fn clear_looking_toast(&mut self) {
        if self
            .toast
            .as_ref()
            .is_some_and(|(text, _)| text == VIEWER_LOOKING || text == VIEWER_LOOKING_NEWER)
        {
            self.toast = None;
        }
    }

    /// Clears any dig-outcome toast ("Looking…", "No older pictures", "This is the newest
    /// picture", or dig pause) when a step or late timeline update delivers a picture.
    fn clear_dig_toasts(&mut self) {
        if self.toast.as_ref().is_some_and(|(text, _)| {
            text == VIEWER_LOOKING
                || text == VIEWER_LOOKING_NEWER
                || text == VIEWER_NO_OLDER
                || text == VIEWER_NO_NEWER
                || text == VIEWER_NO_NEWER_LOADED
                || text == VIEWER_DIG_PAUSED
                || text == VIEWER_DIG_NEWER_PAUSED
        }) {
            self.toast = None;
        }
    }

    /// Called from `apply_timeline` when fresh messages arrive (allows a post-dig tail to
    /// consume one trailing diff that arrived after its `Paginated` reply).
    pub(in crate::app) fn sync_timeline_viewer_on_timeline(&mut self) {
        self.sync_timeline_viewer_inner(true);
    }

    /// Called after any modal/Help closes or on tick: applies any deferred sync or resumes
    /// a dig whose `Paginated` arrived while a popup covered the viewer.
    pub(in crate::app) fn resume_timeline_viewer(&mut self) {
        self.sync_timeline_viewer_inner(false);
        if self.viewer_interactive()
            && !self.timeline.loading_older
            && self
                .timeline_viewer
                .as_ref()
                .is_some_and(|tv| tv.digging > 0)
        {
            self.viewer_after_load();
        }
    }

    /// Keeps the timeline picture viewer aligned with live room/thread timeline updates
    /// without cloning unrelated pictures:
    /// - While covered by a popup/Help (`!viewer_interactive()`): holds automatic steps
    ///   and fallbacks until the covering overlay closes.
    /// - Present and still a picture: keeps `timeline.selected` on the shown picture,
    ///   reloads on in-place edit, and steps immediately if a dig or post-dig tail brought
    ///   the next picture in the dig's direction.
    /// - Present in `messages()` but no longer a picture (redacted, undecryptable, or edited
    ///   to non-picture): steps to the immediate neighbour by `msg_idx` (including the
    ///   thread's first message if it is the only other picture), or closes if none remain.
    /// - Missing altogether from `messages()` (e.g. `TimelineReset` / gappy sync): keeps
    ///   showing the loaded picture with no toast and keeps Save working.
    fn sync_timeline_viewer_inner(&mut self, on_timeline: bool) {
        if !self.images.viewer_open() {
            self.timeline_viewer = None;
            return;
        }
        let Some(tv) = self.timeline_viewer.as_ref() else {
            return;
        };
        if self.chat_closed
            || self.room_id().as_deref() != Some(tv.room_id.as_str())
            || self.thread_key() != tv.thread_key.as_deref()
        {
            self.close_timeline_viewer();
            return;
        }
        // Never automatically step, fall back, or shift timeline selection while a popup
        // (palette, Help, settings) covers the viewer — wait until it closes.
        if !self.viewer_interactive() {
            return;
        }

        struct ReloadPicture {
            info: ImageInfo,
            attachment: Option<Attachment>,
            name: String,
            size: Option<u64>,
        }

        enum SyncAction {
            Keep {
                msg_idx: usize,
                sent_at: Option<u64>,
                reload: Option<Box<ReloadPicture>>,
                step_to: Option<usize>,
                no_newer_after_root: bool,
                consume_tail: bool,
            },
            RedactedOrChanged {
                fallback_msg: Option<usize>,
            },
            OutsideWindow {
                step_to: Option<usize>,
                consume_tail: bool,
            },
        }

        let action = {
            let msgs = self.messages();
            let want_step = tv.digging > 0 || tv.dig_tail;
            let dig_dir = tv.dig_dir;
            let consume_tail = on_timeline && tv.dig_tail;
            let found_msg = msgs
                .iter()
                .enumerate()
                .find(|(i, m)| tv.current.matches(*i, m))
                .map(|(i, _)| i);
            match found_msg {
                Some(msg_idx) => {
                    let msg = &msgs[msg_idx];
                    if let Some(img) = timeline_image(msg) {
                        let (step_to, no_newer_after_root) = if !want_step {
                            (None, false)
                        } else {
                            match dig_dir {
                                DigDir::Older => {
                                    let older = msgs[..msg_idx]
                                        .iter()
                                        .enumerate()
                                        .rev()
                                        .find(|(_, m)| self.is_steppable_picture(m))
                                        .map(|(i, _)| i);
                                    (older, false)
                                }
                                DigDir::NewerFromRoot => {
                                    // Wait until a Timeline update bridges the stand-in gap,
                                    // then step to the oldest reply picture after the root.
                                    if self.is_unbridged_thread_root(msg) {
                                        (None, false)
                                    } else {
                                        let first_reply = msgs[msg_idx + 1..]
                                            .iter()
                                            .enumerate()
                                            .find(|(_, m)| timeline_image(m).is_some())
                                            .map(|(offset, _)| msg_idx + 1 + offset);
                                        (first_reply, first_reply.is_none())
                                    }
                                }
                            }
                        };
                        let changed = img.key != tv.shown_media.0 || img.name != tv.shown_media.1;
                        let reload = changed.then(|| {
                            Box::new(ReloadPicture {
                                info: img.clone(),
                                attachment: img.attachment(),
                                name: img.name.clone(),
                                size: img.size,
                            })
                        });
                        SyncAction::Keep {
                            msg_idx,
                            sent_at: msg.sent_at,
                            reload,
                            step_to,
                            no_newer_after_root,
                            consume_tail,
                        }
                    } else {
                        // Event is still in `messages()` (redacted, undecryptable, or edited
                        // into non-picture media): pick immediate neighbour by `msg_idx`,
                        // allowing fallback onto the thread's first message if needed.
                        let older_neighbor = msgs[..msg_idx]
                            .iter()
                            .enumerate()
                            .rev()
                            .find(|(_, m)| timeline_image(m).is_some())
                            .map(|(i, _)| i);
                        let newer_neighbor = msgs[msg_idx + 1..]
                            .iter()
                            .enumerate()
                            .find(|(_, m)| timeline_image(m).is_some())
                            .map(|(offset, _)| msg_idx + 1 + offset);
                        SyncAction::RedactedOrChanged {
                            fallback_msg: older_neighbor.or(newer_neighbor),
                        }
                    }
                }
                None => {
                    // Missing altogether from `messages()` (e.g. `TimelineReset` / gappy
                    // sync reloaded only the latest page): not a deletion.
                    let step_to = (want_step && dig_dir == DigDir::Older)
                        .then(|| self.older_picture_by_time(tv.sent_at))
                        .flatten();
                    SyncAction::OutsideWindow {
                        step_to,
                        consume_tail,
                    }
                }
            }
        };

        let keep_refusal = self
            .timeline_viewer
            .as_mut()
            .is_some_and(|tv| std::mem::take(&mut tv.palette_refused));

        match action {
            SyncAction::Keep {
                msg_idx,
                sent_at,
                reload,
                step_to,
                no_newer_after_root,
                consume_tail,
            } => {
                if let Some(target_idx) = step_to {
                    self.clear_dig_toasts();
                    self.select_timeline_picture(target_idx);
                    return;
                }
                if no_newer_after_root {
                    if let Some(tv) = self.timeline_viewer.as_mut() {
                        tv.digging = 0;
                        tv.dig_tail = false;
                    }
                    self.clear_looking_toast();
                    let msg = if self.timeline.detached && !self.timeline.reached_end {
                        VIEWER_NO_NEWER_LOADED
                    } else {
                        VIEWER_NO_NEWER
                    };
                    self.show_toast(msg);
                    self.dirty = true;
                }
                if let Some(tv) = self.timeline_viewer.as_mut() {
                    tv.sent_at = sent_at;
                    if consume_tail {
                        tv.dig_tail = false;
                    }
                }
                // Re-establish the selection invariant whenever the shown picture is in
                // the loaded list (e.g. after a reset refill or an empty dig reload).
                if self.timeline.selected != Some(msg_idx) && self.selectable(msg_idx) {
                    self.timeline.selected = Some(msg_idx);
                }
                if let Some(reloaded) = reload {
                    let ReloadPicture {
                        info,
                        attachment,
                        name,
                        size,
                    } = *reloaded;
                    if let Some(tv) = self.timeline_viewer.as_mut() {
                        tv.shown_media = (info.key.clone(), name.clone());
                        tv.attachment = attachment;
                        tv.name = name;
                        tv.size = size;
                    }
                    self.confirm_large = None;
                    self.images.open_viewer(&info);
                    self.dirty = true;
                }
            }
            SyncAction::RedactedOrChanged { fallback_msg } => match fallback_msg {
                Some(next_msg_idx) => {
                    self.select_timeline_picture(next_msg_idx);
                    if !keep_refusal {
                        self.show_toast(VIEWER_DELETED);
                    }
                }
                None => {
                    self.timeline_viewer = None;
                    self.images.close_viewer();
                    if !keep_refusal {
                        self.show_toast(VIEWER_DELETED);
                    }
                    self.dirty = true;
                }
            },
            SyncAction::OutsideWindow {
                step_to,
                consume_tail,
            } => {
                if let Some(target_idx) = step_to {
                    self.clear_dig_toasts();
                    self.select_timeline_picture(target_idx);
                } else if consume_tail && let Some(tv) = self.timeline_viewer.as_mut() {
                    tv.dig_tail = false;
                }
            }
        }
    }

    /// Asks the worker for older messages while paging back for the viewer, bounded by
    /// `rounds` (matching `app/search.rs::search_dig`). `from_load`: true when continuing
    /// after a finished `Paginated` reply (arms `dig_tail` for late trailing diffs).
    fn viewer_dig(&mut self, rounds: u8, dir: DigDir, from_load: bool) {
        let can_load = self.viewer_can_paginate_older();
        if !can_load {
            let offline = !self.is_demo()
                && !self.worker_live()
                && !self.timeline.reached_start
                && self.room().is_some_and(|room| !room.is_pending());
            let has_newer = dir == DigDir::NewerFromRoot && self.has_newer_loaded_picture();
            if let Some(tv) = self.timeline_viewer.as_mut() {
                tv.digging = 0;
                tv.dig_dir = dir;
                tv.dig_tail = from_load;
            }
            match dir {
                DigDir::Older => {
                    let msg = if offline {
                        self.offline_or_demo_notice()
                    } else {
                        VIEWER_NO_OLDER
                    };
                    self.show_toast(msg);
                }
                DigDir::NewerFromRoot if !has_newer => {
                    let msg = if offline {
                        self.offline_or_demo_notice()
                    } else if self.timeline.detached && !self.timeline.reached_end {
                        VIEWER_NO_NEWER_LOADED
                    } else {
                        VIEWER_NO_NEWER
                    };
                    self.show_toast(msg);
                }
                DigDir::NewerFromRoot => {
                    // Newer pictures already follow in the loaded replies: keep
                    // "Looking for newer pictures…" while waiting for the bridging
                    // Timeline update instead of falsely claiming this is the newest.
                }
            }
            self.dirty = true;
            return;
        }
        if rounds == 0 {
            if let Some(tv) = self.timeline_viewer.as_mut() {
                tv.digging = 0;
                tv.dig_dir = dir;
                tv.dig_tail = from_load;
            }
            let msg = match dir {
                DigDir::Older => VIEWER_DIG_PAUSED,
                DigDir::NewerFromRoot => VIEWER_DIG_NEWER_PAUSED,
            };
            self.show_toast(msg);
            self.dirty = true;
            return;
        }
        let waiting = self.timeline.loading_older
            && self
                .timeline_viewer
                .as_ref()
                .is_some_and(|tv| tv.digging > 0 && tv.dig_dir == dir);
        if let Some(tv) = self.timeline_viewer.as_mut() {
            // Repeating the key while a page is already in flight does not refill rounds.
            tv.digging = if waiting {
                tv.digging.min(rounds)
            } else {
                rounds
            };
            tv.dig_dir = dir;
            tv.dig_tail = false;
        }
        let looking = match dir {
            DigDir::Older => VIEWER_LOOKING,
            DigDir::NewerFromRoot => VIEWER_LOOKING_NEWER,
        };
        self.show_toast(looking);
        self.dirty = true;
        if self.timeline.loading_older {
            return;
        }
        self.timeline.loading_older = true;
        self.timeline.count_at_request = self.messages().len();
        if let Some(room_id) = self.room_id() {
            self.send_matrix(MatrixCmd::Paginate {
                room_id,
                generation: self.generation,
            });
        }
    }

    /// Older history arrived (or the room's start was reached): carry on with a timeline
    /// viewer that was digging. Held while covered by a popup or Help.
    pub(in crate::app) fn viewer_after_load(&mut self) {
        if !self.images.viewer_open() {
            self.timeline_viewer = None;
            return;
        }
        if !self.viewer_interactive() {
            return;
        }
        let Some(digging) = self.timeline_viewer.as_ref().map(|tv| tv.digging) else {
            return;
        };
        if digging == 0 {
            return;
        }
        self.sync_timeline_viewer_inner(false);
        // If `sync_timeline_viewer_inner` already stepped (or closed the viewer),
        // `digging` is now 0.
        let Some((digging, dir)) = self
            .timeline_viewer
            .as_ref()
            .map(|tv| (tv.digging, tv.dig_dir))
        else {
            return;
        };
        if digging == 0 {
            return;
        }
        let rounds = digging - 1;
        self.viewer_dig(rounds, dir, true);
    }

    /// A notice of the viewer in `room` columns: where it does not fit, what to do alone, if it
    /// says that.
    pub(crate) fn viewer_notice(notice: &str, room: usize) -> &str {
        if crate::text::width(notice) <= room {
            return notice;
        }
        what_to_do(notice).unwrap_or(notice)
    }

    /// A pagination request failed (network/server error): stop digging without setting
    /// `reached_start`, leaving `‹` live so `←` can try again.
    pub(in crate::app) fn viewer_after_load_failed(&mut self) {
        if !self.images.viewer_open() {
            self.timeline_viewer = None;
            return;
        }
        let Some(tv) = self.timeline_viewer.as_mut() else {
            return;
        };
        if tv.digging == 0 {
            return;
        }
        let dir = tv.dig_dir;
        tv.digging = 0;
        tv.dig_tail = false;
        let msg = match dir {
            DigDir::Older => VIEWER_LOAD_FAILED,
            DigDir::NewerFromRoot => VIEWER_LOAD_NEWER_FAILED,
        };
        self.show_toast(msg);
        self.dirty = true;
    }

    /// Unified stepping entry point for keys (`←`/`→`, `h`/`l`), on-screen side clicks
    /// (`HitId::ViewerStep`), and browser horizontal swipes (`ShellCommand::ViewerStep`).
    /// `older = true` steps LEFT (older); `older = false` steps RIGHT (newer).
    pub(in crate::app) fn step_viewer(&mut self, older: bool) {
        if self.gallery_behind.is_some() {
            self.step_gallery_viewer(older);
        } else {
            self.step_timeline_viewer(older);
        }
    }

    /// Steps the timeline picture viewer to the next older (`older = true`) or newer
    /// (`older = false`) picture in the active room or open thread, paging back on demand
    /// when reaching the oldest loaded picture or crossing an unbridged thread-root gap.
    fn step_timeline_viewer(&mut self, older: bool) {
        // Explicit user step cancels any pending post-dig tail.
        if let Some(tv) = self.timeline_viewer.as_mut() {
            tv.dig_tail = false;
        }
        self.sync_timeline_viewer_inner(false);
        let Some(tv) = self.timeline_viewer.as_ref() else {
            return;
        };
        let (target, on_unbridged_root) = {
            let msgs = self.messages();
            let current_msg = msgs
                .iter()
                .enumerate()
                .find(|(i, m)| timeline_image(m).is_some() && tv.current.matches(*i, m))
                .map(|(i, _)| i);
            let on_unbridged_root =
                current_msg.is_some_and(|cur| self.is_unbridged_thread_root(&msgs[cur]));
            let target = match (current_msg, older) {
                (Some(_), true) if on_unbridged_root => None,
                // Stepping newer from an unbridged thread-root stand-in pages back to
                // bridge the gap first when connected, instead of skipping unloaded replies.
                (Some(_), false) if on_unbridged_root && self.viewer_can_paginate_older() => None,
                (Some(cur), true) => msgs[..cur]
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, m)| {
                        timeline_image(m).is_some()
                            && (!self.is_unbridged_thread_root(m)
                                || !self.viewer_can_paginate_older())
                    })
                    .map(|(i, _)| i),
                (Some(cur), false) => msgs[cur + 1..]
                    .iter()
                    .enumerate()
                    .find(|(_, m)| self.is_steppable_picture(m))
                    .map(|(offset, _)| cur + 1 + offset),
                // Detached after `TimelineReset`: pick neighbour by timestamp, never index.
                (None, true) => self.older_picture_by_time(tv.sent_at),
                (None, false) => self.newer_picture_by_time(tv.sent_at),
            };
            (target, on_unbridged_root)
        };
        if let Some(next_msg_idx) = target {
            self.clear_dig_toasts();
            self.select_timeline_picture(next_msg_idx);
            return;
        }
        if older {
            if on_unbridged_root {
                self.cancel_viewer_dig();
                self.show_toast(VIEWER_NO_OLDER);
                self.dirty = true;
            } else {
                self.viewer_dig(MAX_DIG, DigDir::Older, false);
            }
        } else if on_unbridged_root && self.viewer_can_paginate_older() {
            self.viewer_dig(MAX_DIG, DigDir::NewerFromRoot, false);
        } else {
            // Turning around calls off any active older-history dig.
            self.cancel_viewer_dig();
            let msg = if self.timeline.detached && !self.timeline.reached_end {
                VIEWER_NO_NEWER_LOADED
            } else {
                VIEWER_NO_NEWER
            };
            self.show_toast(msg);
            self.dirty = true;
        }
    }
}

#[cfg(test)]
mod tests;
