//! Pictures in the app: fetching what the timeline shows, and the viewer.

use std::fmt;

#[cfg(not(target_family = "wasm"))]
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::*;
#[cfg(not(target_family = "wasm"))]
use crate::images::{EncodeDone, Graphics, ImageStore};
use crate::input::KeyEvent;
use crate::keymap::Context;
use crate::model::{Attachment, ImageInfo, Message, MsgKind};

/// Rounds of loading older history for one viewer dig before pausing, matching
/// `app/search.rs::MAX_DIG`.
const MAX_VIEWER_DIG: u8 = 15;

pub(super) const PALETTE_MESSAGE_GONE: &str = "That message is no longer available";
pub(super) const PALETTE_MESSAGE_CHANGED: &str = "That message changed · open the palette again";
const VIEWER_DELETED: &str = "That message was deleted or changed";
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

/// Direction a timeline-viewer pagination dig will step once older pages arrive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DigDir {
    /// Stepping `←` from the oldest loaded picture (or oldest loaded reply in a thread).
    Older,
    /// Stepping `→` from an unbridged thread-root stand-in: load back to the thread's
    /// start first so the viewer lands on the earliest reply rather than skipping replies.
    NewerFromRoot,
}

/// Navigation metadata for the full-window picture viewer, shared between the gallery
/// viewer and the timeline picture viewer (`ui::image::draw_viewer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ViewerNav {
    /// 1-based chronological place (`1` = oldest, `of` = newest).
    pub at: usize,
    pub of: usize,
    /// Whether there is an older entry (or older history left to load: `←` / left `‹`).
    pub older: bool,
    /// Whether there is a newer entry (`→` / right `›`).
    pub newer: bool,
    /// True for a gallery video entry (shows `▶ Play` and `Enter play`).
    pub video: bool,
    /// True when opened from the gallery (`Esc back` instead of `Esc close`).
    pub from_gallery: bool,
}

/// Stable identity of a timeline picture across live updates and resets.
#[derive(Clone, PartialEq, Eq)]
enum PictureKey {
    /// Confirmed server event (survives timeline resets and thread root loading).
    Event(String),
    /// Non-empty local timeline id when there is no event id.
    Local(String),
    /// Fallback for demo/synthetic messages without an event id or local id.
    Demo { index: usize, media_key: String },
}

impl PictureKey {
    fn of(msg_index: usize, message: &Message, media_key: &str) -> Self {
        if let Some(event_id) = message.event_id() {
            Self::Event(event_id.to_owned())
        } else if !message.id.is_empty() {
            Self::Local(message.id.clone())
        } else {
            Self::Demo {
                index: msg_index,
                media_key: media_key.to_owned(),
            }
        }
    }

    /// Borrowed match against a message in `messages()`, allocating nothing.
    fn matches(&self, msg_index: usize, message: &Message) -> bool {
        match self {
            Self::Event(id) => message.event_id() == Some(id.as_str()),
            Self::Local(id) => message.event_id().is_none() && message.id == *id,
            Self::Demo { index, media_key } => {
                message.event_id().is_none()
                    && message.id.is_empty()
                    && *index == msg_index
                    && message
                        .image
                        .as_ref()
                        .is_some_and(|img| img.key == *media_key)
            }
        }
    }
}

/// State while the picture viewer is stepping through the open room's or thread's
/// pictures (never videos, audio, files, stickers, redacted or undecryptable messages).
#[derive(Clone)]
pub(crate) struct TimelineViewer {
    /// Room whose timeline (or open thread) the viewer was opened from.
    room_id: String,
    /// Open thread key when opened inside a thread, else `None` (main room).
    thread_key: Option<String>,
    /// Currently viewed message identity.
    current: PictureKey,
    /// Server timestamp of the currently viewed picture, for neighbour lookup if a
    /// `TimelineReset` (gappy sync) drops the event outside the loaded window.
    sent_at: Option<u64>,
    /// Last `(media_key, name)` opened in `ImageStore`, to detect in-place edits.
    shown_media: (String, String),
    /// Rounds of older history still allowed while paging back.
    digging: u8,
    /// Which direction the active (or tail) dig should step once history arrives.
    dig_dir: DigDir,
    /// True right after a dig ended without finding a picture (when `Paginated` arrived
    /// ahead of its trailing `Timeline` diff), allowing the next timeline update to step once.
    dig_tail: bool,
    /// Set when the command palette just refused a message action on a vanished or changed
    /// target, so the immediate fallback sync preserves that refusal toast.
    palette_refused: bool,
    /// Attachment of the currently viewed picture (keeps Save/Open working even if a
    /// `TimelineReset` temporarily drops the message outside the loaded window).
    pub(crate) attachment: Option<Attachment>,
    /// Filename and stated size of the currently viewed picture.
    pub(crate) name: String,
    pub(crate) size: Option<u64>,
}

/// Hand-written: room IDs, thread IDs, event IDs, media URLs and filenames stay out of logs.
impl fmt::Debug for TimelineViewer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TimelineViewer")
            .field("in_thread", &self.thread_key.is_some())
            .field("digging", &self.digging)
            .field("dig_dir", &self.dig_dir)
            .field("dig_tail", &self.dig_tail)
            .field("has_attachment", &self.attachment.is_some())
            .finish_non_exhaustive()
    }
}

/// Borrowed view of a steppable timeline picture: sent, regular `m.image` (not a sticker,
/// not a video/file/audio attachment, not redacted, undecryptable, system or read-marker).
fn timeline_image(message: &Message) -> Option<&ImageInfo> {
    if message.state != SendState::Sent
        || message.file.is_some()
        || matches!(
            message.kind,
            MsgKind::Redacted | MsgKind::Undecryptable | MsgKind::System | MsgKind::ReadMarker
        )
    {
        return None;
    }
    message.image.as_ref().filter(|img| !img.sticker)
}

impl App {
    /// Sets up pictures for the real terminal. The receiver delivers viewer pictures
    /// that were prepared on another thread; pass them to [`App::on_image_encoded`].
    /// The terminal's alone: the browser has no thread to encode on, and draws no
    /// pictures into cells yet.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn start_images(&mut self, graphics: Graphics) -> UnboundedReceiver<EncodeDone> {
        let (sender, receiver) = unbounded_channel();
        self.images = ImageStore::new(graphics);
        self.images.set_animated_images(self.animated_images);
        self.images.set_encoder(sender);
        receiver
    }

    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn on_image_encoded(&mut self, done: EncodeDone) {
        if let Some(why) = self.images.on_encoded(done) {
            self.say_why_still(why);
        }
        self.dirty = true;
    }

    /// Outcome of a browser `createImageBitmap` decode (`OsRequest::DecodeImage`).
    pub fn on_browser_image_decoded(&mut self, id: u64, result: Result<(u32, u32), String>) {
        if self.images.on_browser_image_decoded(id, result) {
            self.dirty = true;
        }
    }

    /// Sampled RGBA pixels returned by the browser shell for half-block rendering
    /// (`OsRequest::SampleBitmapRgba`). An empty or zero-sized buffer marks failure.
    pub fn on_browser_image_rgba(&mut self, id: u64, width: u32, height: u32, rgba: Vec<u8>) {
        if self.images.on_browser_image_rgba(id, width, height, rgba) {
            self.dirty = true;
        }
    }

    /// Hands any pending room picture and custom emoji picture requests to the worker
    /// immediately.
    pub(super) fn send_avatar_requests(&mut self) {
        for url in self.images.take_avatar_requests() {
            self.send_matrix(MatrixCmd::FetchAvatar { url });
        }
        for url in self.images.take_emote_requests() {
            self.send_matrix(MatrixCmd::FetchEmotePicture { url });
        }
    }

    /// Hands the picture requests of the last frame to the worker.
    pub(super) fn send_image_requests(&mut self) {
        for request in self.images.take_requests() {
            self.send_matrix(MatrixCmd::FetchImage {
                key: request.key,
                media: request.media,
                size: request.size,
                full: request.full,
                max_pixels: request.max_pixels,
            });
        }
        for request in self.images.take_animation_requests() {
            self.send_matrix(MatrixCmd::FetchAnimation {
                key: request.key,
                media: request.media,
                size: request.size,
                viewer: request.viewer,
                job: request.job,
            });
        }
        for request in self.images.take_browser_anim_requests() {
            self.send_matrix(MatrixCmd::FetchBrowserAnim {
                key: request.key,
                media: request.media,
                size: request.size,
                max_bytes: request.max_bytes,
            });
        }
        self.send_avatar_requests();
    }

    /// The frames of a picture that moves are ready, or there will be none: said only to
    /// somebody who clicked it to see them.
    pub(super) fn on_animation(
        &mut self,
        key: &str,
        viewer: bool,
        job: crate::images::Job,
        result: Result<Box<crate::images::Animation>, crate::images::Refused>,
    ) {
        if let Some(why) = self.images.on_animation(key, viewer, job, result) {
            self.say_why_still(why);
        }
    }

    fn say_why_still(&mut self, why: crate::images::Refused) {
        use crate::images::Refused;
        self.show_toast(match why {
            Refused::Still => "This picture does not move",
            Refused::TooMuch => "Too long or too large to play in the terminal",
            Refused::NoRoom => "No room to play it beside the ones that play",
            Refused::Failed => "The picture could not be played",
        });
    }

    /// What tells the terminal to free the pictures that are no longer shown (`all`:
    /// every picture, before quitting), for the event loop to write between frames.
    #[cfg(any(not(target_family = "wasm"), test))]
    pub(crate) fn image_cleanup(&mut self, all: bool) -> String {
        let mut out = self.images.cleanup_sequence(all);
        if !all {
            let covered = crate::ui::image::background_covered(self);
            let viewer_covered = self.modal.is_some() || self.help_open;
            out.push_str(&self.images.motion_commands(
                self.window_focused,
                covered,
                viewer_covered,
            ));
        }
        out
    }

    /// Whether the active room or open thread can ask the worker for older messages.
    pub(super) fn viewer_can_paginate_older(&self) -> bool {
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
    fn picture_counts(&self, current: &PictureKey) -> (usize, Option<usize>, bool) {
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

    /// Plays the picture of a message where it is, with "Animated pictures" set to "On
    /// click". False if there is nothing to play, or it plays already: the viewer opens.
    pub(super) fn play_image(&mut self, index: usize) -> bool {
        let Some(info) = self
            .messages()
            .get(index)
            .and_then(|message| message.image.clone())
        else {
            return false;
        };
        let plays = self.images.start_on_click(&info);
        // It is asked for with the next frame.
        self.dirty |= plays;
        plays
    }

    /// Opens the viewer for the picture of a message. False if it has none.
    pub(super) fn open_image(&mut self, index: usize) -> bool {
        let Some((info, steppable)) = ({
            let msgs = self.messages();
            let Some(message) = msgs.get(index) else {
                return false;
            };
            let Some(info) = message.image.clone() else {
                return false;
            };
            let steppable = timeline_image(message).map(|img| {
                (
                    PictureKey::of(index, message, &img.key),
                    message.sent_at,
                    img.attachment(),
                    img.name.clone(),
                    img.size,
                )
            });
            Some((info, steppable))
        }) else {
            return false;
        };
        if !self.images.enabled() {
            // No pictures in here: the system's viewer shows it instead.
            self.timeline.selected = Some(index);
            return self.save_attachment(true);
        }
        self.cancel_pending_jump();
        self.composer.set_selection(None);
        self.help_open = false;
        self.drop_video();
        // Not one of the gallery's: Esc returns straight to the chat (never opens Gallery).
        self.gallery_behind = None;
        self.confirm_large = None;
        if self.selectable(index) {
            self.timeline.selected = Some(index);
        }
        self.timeline_viewer = steppable.and_then(|(key, sent_at, attachment, name, size)| {
            let room_id = self.room_id()?;
            let thread_key = self.thread_key().map(str::to_owned);
            Some(TimelineViewer {
                room_id,
                thread_key,
                current: key,
                sent_at,
                shown_media: (info.key.clone(), name.clone()),
                digging: 0,
                dig_dir: DigDir::Older,
                dig_tail: false,
                palette_refused: false,
                attachment,
                name,
                size,
            })
        });
        self.images.open_viewer(&info);
        // The request goes out with the next frame.
        self.dirty = true;
        true
    }

    /// A click on a picture or playable media selects its message and opens/plays it.
    pub(super) fn click_image(&mut self, index: usize) {
        self.cancel_pending_jump();
        self.set_focus(Pane::Timeline);
        if self.selectable(index) {
            self.timeline.selected = Some(index);
        }
        // Voice, audio, and video play in the browser directly.
        if self.platform.is_browser()
            && self
                .messages()
                .get(index)
                .is_some_and(crate::model::Message::is_video)
        {
            self.open_video(index);
            return;
        }
        let sound = self.messages().get(index).is_some_and(|m| m.is_sound());
        let audio = self.audio_caps();
        let has_file = self.messages().get(index).is_some_and(|m| m.file.is_some());
        if sound && self.timeline.selected == Some(index) && (audio.can_play || audio.selected) {
            // Played (or stopped) in here, as `x` does; where it cannot be (over SSH,
            // without a player), the system's player as before.
            self.perform(crate::action::Action::PlayAudio);
        } else if has_file {
            self.save_attachment(true);
        } else if !self.play_image(index) {
            self.open_image(index);
        }
    }

    /// The active timeline picture viewer entry, if open from a message.
    pub(crate) fn timeline_viewed(&self) -> Option<&TimelineViewer> {
        if !self.images.viewer_open() {
            return None;
        }
        self.timeline_viewer.as_ref()
    }

    /// Whether the timeline picture viewer is currently paging back for older pictures.
    pub(crate) fn viewer_loading_older(&self) -> bool {
        self.images.viewer_open()
            && self
                .timeline_viewer
                .as_ref()
                .is_some_and(|tv| tv.digging > 0)
    }

    /// True when the active timeline viewer matches message `index` in the active room and
    /// thread, so the command palette never exposes an unrelated selection.
    pub(super) fn timeline_viewer_matches_index(&self, index: usize) -> bool {
        let Some(tv) = self.timeline_viewed() else {
            return false;
        };
        if self.chat_closed
            || self.room_id().as_deref() != Some(tv.room_id.as_str())
            || self.thread_key() != tv.thread_key.as_deref()
        {
            return false;
        }
        self.messages()
            .get(index)
            .is_some_and(|m| tv.current.matches(index, m))
    }

    /// True when the active timeline viewer's message is still present in `messages()`
    /// but is no longer a picture (redacted, undecryptable, or edited into non-picture
    /// media while a covering popup held the fallback). False when the message merely left
    /// the loaded window after a timeline reset.
    pub(super) fn timeline_viewer_redacted_or_changed(&self) -> bool {
        let Some(tv) = self.timeline_viewed() else {
            return false;
        };
        if self.chat_closed
            || self.room_id().as_deref() != Some(tv.room_id.as_str())
            || self.thread_key() != tv.thread_key.as_deref()
        {
            return false;
        }
        self.messages()
            .iter()
            .enumerate()
            .find(|(i, m)| tv.current.matches(*i, m))
            .is_some_and(|(_, m)| timeline_image(m).is_none())
    }

    /// Notes that the command palette just refused an action on a vanished or changed
    /// message so the immediate fallback sync preserves that refusal toast.
    pub(super) fn mark_timeline_viewer_palette_refused(&mut self) {
        if let Some(tv) = self.timeline_viewer.as_mut() {
            tv.palette_refused = true;
        }
    }

    /// Whether the timeline picture viewer is open for `room_id`.
    pub(super) fn timeline_viewer_in(&self, room_id: &str) -> bool {
        self.timeline_viewer
            .as_ref()
            .is_some_and(|tv| tv.room_id == room_id)
    }

    /// Cancels any active on-demand pagination dig for the timeline viewer and clears the
    /// "Looking for older pictures…" toast.
    pub(super) fn cancel_viewer_dig(&mut self) {
        if let Some(tv) = self.timeline_viewer.as_mut() {
            tv.digging = 0;
            tv.dig_tail = false;
        }
        self.clear_looking_toast();
    }

    /// Cancels an active dig on `TimelineReset`: if a dig was running, clears "Looking…"
    /// and tells the user so; if not digging, leaves the toast untouched.
    pub(super) fn cancel_viewer_dig_on_reset(&mut self) {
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

    /// Closes the picture viewer if it belongs to the chat timeline (leaves a gallery
    /// viewer alone, since the gallery belongs to its own room).
    pub(super) fn close_timeline_viewer(&mut self) {
        if self.timeline_viewer.take().is_some() {
            self.clear_looking_toast();
            self.images.close_viewer();
            self.dirty = true;
        }
    }

    /// Closes the picture viewer when a palette action takes over: clears any "Looking…"
    /// toast and asks the timeline to reveal the selected message if off-screen.
    pub(super) fn close_viewer_for_palette(&mut self) {
        if self.timeline_viewer.take().is_some() {
            self.timeline.reveal_selected = true;
            self.clear_looking_toast();
        }
        self.images.close_viewer();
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
    fn clear_looking_toast(&mut self) {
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

    /// Navigation state for `draw_viewer` and key/click/swipe dispatch (zero clones):
    /// - Gallery viewer: always `Some` (`from_gallery = true`, `1..=of` oldest -> newest).
    /// - Timeline viewer: `Some` when there are `>= 2` loaded pictures OR older history can
    ///   still be paged back (`!reached_start`); `None` when only 1 picture exists at start,
    ///   for a standalone sticker/local echo, or while detached after a `TimelineReset`.
    pub(crate) fn viewer_nav(&self) -> Option<ViewerNav> {
        if !self.images.viewer_open() {
            return None;
        }
        if let Some(view) = self.gallery_view() {
            return Some(ViewerNav {
                at: view.at,
                of: view.of,
                older: view.older,
                newer: view.newer,
                video: view.video,
                from_gallery: true,
            });
        }
        let tv = self.timeline_viewer.as_ref()?;
        if self.chat_closed
            || self.room_id().as_deref() != Some(tv.room_id.as_str())
            || self.thread_key() != tv.thread_key.as_deref()
        {
            return None;
        }
        let (total, current_pos, on_unbridged_root) = self.picture_counts(&tv.current);
        let pos = current_pos?;
        // Nothing can be older than the thread's own root stand-in, whereas `→` from it
        // can still page back to discover older replies before the loaded slice.
        let can_load_older = !on_unbridged_root && self.viewer_can_paginate_older();
        let can_load_newer_from_root = on_unbridged_root && self.viewer_can_paginate_older();
        if total < 2 && !can_load_older && !can_load_newer_from_root && tv.digging == 0 {
            return None;
        }
        Some(ViewerNav {
            at: pos + 1,
            of: total,
            older: pos > 0 || can_load_older,
            newer: pos + 1 < total || can_load_newer_from_root,
            video: false,
            from_gallery: false,
        })
    }

    /// Called from `apply_timeline` when fresh messages arrive (allows a post-dig tail to
    /// consume one trailing diff that arrived after its `Paginated` reply).
    pub(super) fn sync_timeline_viewer_on_timeline(&mut self) {
        self.sync_timeline_viewer_inner(true);
    }

    /// Called after any modal/Help closes or on tick: applies any deferred sync or resumes
    /// a dig whose `Paginated` arrived while a popup covered the viewer.
    pub(super) fn resume_timeline_viewer(&mut self) {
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
                        self.offline_or_demo_reason()
                    } else {
                        VIEWER_NO_OLDER
                    };
                    self.show_toast(msg);
                }
                DigDir::NewerFromRoot if !has_newer => {
                    let msg = if offline {
                        self.offline_or_demo_reason()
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
    pub(super) fn viewer_after_load(&mut self) {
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

    /// A pagination request failed (network/server error): stop digging without setting
    /// `reached_start`, leaving `‹` live so `←` can try again.
    pub(super) fn viewer_after_load_failed(&mut self) {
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
    pub(super) fn step_viewer(&mut self, older: bool) {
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
                self.viewer_dig(MAX_VIEWER_DIG, DigDir::Older, false);
            }
        } else if on_unbridged_root && self.viewer_can_paginate_older() {
            self.viewer_dig(MAX_VIEWER_DIG, DigDir::NewerFromRoot, false);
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

    /// What `key` is bound to that the picture viewer has for it.
    pub(super) fn viewer_action(&self, key: KeyEvent) -> Option<Action> {
        let action = self.keymap.lookup(Context::Timeline, key)?;
        let has = matches!(
            action,
            Action::Save | Action::OpenExternal | Action::ToggleHelp | Action::OpenPalette
        );
        (has && action.available_on(self.platform)).then_some(action)
    }

    pub(super) fn on_viewer_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        if let Some(action) = self
            .keymap
            .lookup_popup_global(code, mods)
            .filter(|a| a.available_on(self.platform))
        {
            #[expect(
                clippy::wildcard_enum_match_arm,
                reason = "lookup_popup_global only returns Action::Quit or Action::Suspend"
            )]
            match action {
                crate::action::Action::Quit => self.quit_asked(),
                crate::action::Action::Suspend => {
                    // As everywhere: the player is its own process group and would
                    // play on while the app is stopped.
                    self.stop_audio();
                    self.stop_recording();
                    self.suspend_requested = true;
                }
                _ => {}
            }
            return;
        }
        let key_event = crate::input::KeyEvent::new(code, mods);
        let timeline_action = self
            .keymap
            .lookup(crate::keymap::Context::Timeline, key_event);
        if timeline_action == Some(crate::action::Action::ToggleHelp) {
            self.perform(crate::action::Action::ToggleHelp);
            return;
        }
        if timeline_action == Some(crate::action::Action::OpenPalette) {
            self.perform(crate::action::Action::OpenPalette);
            return;
        }
        if timeline_action == Some(crate::action::Action::Save) {
            if !self.save_attachment(false) {
                self.show_toast("This picture cannot be saved");
            }
            return;
        }
        if crate::action::Action::OpenExternal.available_on(self.platform)
            && timeline_action == Some(crate::action::Action::OpenExternal)
        {
            if !self.save_attachment_for(true, crate::action::Action::OpenExternal) {
                self.show_toast("This picture cannot be opened in another program");
            }
            return;
        }
        if (self.gallery_behind.is_some() || self.timeline_viewer.is_some())
            && let Some(older) = viewer_step(code, mods)
        {
            self.step_viewer(older);
            return;
        }
        if self.gallery_behind.is_some() && self.on_gallery_viewer_key(code, mods) {
            return;
        }
        match (code, mods) {
            (KeyCode::Esc | KeyCode::Enter, _) => self.close_viewer(),
            (KeyCode::Char('q' | 'o' | ' '), KeyModifiers::NONE) => self.close_viewer(),
            _ => {}
        }
    }

    /// Closes the picture viewer. Opened from the gallery, the gallery's list comes
    /// back, its selection on the entry that was shown last: at once, or, while a
    /// window or the help is over the viewer, once that closes. Opened from a chat
    /// message, returns straight to the chat (or open thread) with the last shown
    /// picture selected, revealing it once on close (a no-op when already visible).
    pub(super) fn close_viewer(&mut self) {
        if self.timeline_viewer.take().is_some() {
            self.timeline.reveal_selected = true;
            self.clear_looking_toast();
        }
        self.images.close_viewer();
        if let Some(list) = &mut self.gallery_behind {
            list.viewing = None;
            list.place.reveal = true;
        }
        self.gallery_back();
    }
}

/// Where this key goes from the picture that the viewer shows: to the older one (`true`) or
/// the newer one.
pub(super) fn viewer_step(code: KeyCode, mods: KeyModifiers) -> Option<bool> {
    let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    match (code, mods) {
        (KeyCode::Left, _) if plain => Some(true),
        (KeyCode::Right, _) if plain => Some(false),
        (KeyCode::Char('h'), KeyModifiers::NONE) => Some(true),
        (KeyCode::Char('l'), KeyModifiers::NONE) => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
