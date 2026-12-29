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
mod tests {
    use super::*;
    use crate::images::testing::{decoded, kitty, remote_image};
    use crate::input::{InputEvent, KeyEventKind, MouseButton, MouseEvent, MouseEventKind};
    use crate::matrix::{MatrixEvent, RoomCategory, RoomSummary};
    use crate::model::{ImageInfo, ItemRef, MediaKind, RoomKind};
    use crate::ui;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use tokio::sync::mpsc::UnboundedReceiver;

    const KEY: &str = "mxc://example.org/cat";

    fn key(code: KeyCode) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn click(column: u16, row: u16) -> InputEvent {
        InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn text(id: &str, body: &str) -> Message {
        Message {
            id: id.into(),
            item: Some(ItemRef::Event(format!("$ev{id}"))),
            sender: "alice".into(),
            time: "10:00".into(),
            day: "Today".into(),
            body: body.into(),
            ..Message::default()
        }
    }

    fn picture(id: &str, info: ImageInfo) -> Message {
        Message {
            body: format!("🖼  {}", info.name),
            image: Some(info),
            ..text(id, "")
        }
    }

    /// An app with one room, connected to a fake worker, showing `messages`.
    fn app_with(
        graphics: Graphics,
        messages: Vec<Message>,
    ) -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
        let mut app = App::demo();
        let (handle, commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.sync = Some(SyncStatus::Synced);
        app.images = ImageStore::new(graphics);
        app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
        app.active = 0;
        app.rooms[0].messages = messages;
        app.timeline.reached_start = true;
        let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
        frame(&mut app, &mut terminal);
        (app, terminal, commands)
    }

    /// One turn of the event loop's drawing.
    fn frame(app: &mut App, terminal: &mut Terminal<TestBackend>) {
        terminal.draw(|f| ui::draw(f, app)).unwrap();
        app.after_draw();
    }

    fn fetches(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
        let mut seen = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if matches!(command, MatrixCmd::FetchImage { .. }) {
                seen.push(command.describe());
            }
        }
        seen
    }

    fn screen(terminal: &Terminal<TestBackend>) -> String {
        format!("{}", terminal.backend())
    }

    /// Row of the first screen line containing `needle`.
    fn row_of(terminal: &Terminal<TestBackend>, needle: &str) -> usize {
        screen(terminal)
            .lines()
            .position(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("{needle:?} not on screen:\n{}", screen(terminal)))
    }

    /// Cells that hold part of a half-block picture, row by row. The test pictures
    /// change colour from every pixel row to the next, so each cell is a half block.
    fn picture_cells(buffer: &Buffer) -> Vec<(u16, u16)> {
        let mut cells = Vec::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                if matches!(buffer[(x, y)].symbol(), "▀" | "▄") {
                    cells.push((x, y));
                }
            }
        }
        cells
    }

    fn loaded(width: u32, height: u32) -> MatrixEvent {
        MatrixEvent::Image {
            key: KEY.into(),
            full: false,
            result: Ok(decoded(width, height)),
        }
    }

    #[test]
    fn placeholder_then_picture_without_moving_anything() {
        let (mut app, mut terminal, mut commands) = app_with(
            Graphics::halfblocks(),
            vec![
                text("1", "before"),
                picture("2", remote_image(KEY, Some((320, 200)))),
                text("3", "after"),
            ],
        );
        // The space is kept from the start, framed and named, and the file is asked for
        // exactly once however often the screen is drawn.
        let before = row_of(&terminal, "before");
        let after = row_of(&terminal, "after");
        let label = row_of(&terminal, "cat.png");
        assert_eq!(after - before, 11, "{}", screen(&terminal));
        assert!(before < label && label < after);
        // The frame of the placeholder starts right under the message before.
        let framed = screen(&terminal)
            .lines()
            .nth(before + 1)
            .unwrap()
            .to_owned();
        assert!(framed.contains('╭') && framed.contains('╮'), "{framed}");
        assert!(picture_cells(terminal.backend().buffer()).is_empty());
        frame(&mut app, &mut terminal);
        assert_eq!(fetches(&mut commands), ["FetchImage(full: false)"]);

        // The indicator moves with the clock.
        let first = screen(&terminal);
        app.dirty = false;
        app.on_tick();
        assert!(app.dirty);
        frame(&mut app, &mut terminal);
        assert_ne!(first, screen(&terminal));

        app.on_matrix(loaded(320, 200));
        frame(&mut app, &mut terminal);
        assert_eq!(row_of(&terminal, "before"), before);
        assert_eq!(row_of(&terminal, "after"), after);
        assert!(!screen(&terminal).contains("cat.png"));
        // 320x200 pixels at 10x20 per cell: 32 columns, 10 rows, two columns in.
        let cells = picture_cells(terminal.backend().buffer());
        assert_eq!(cells.len(), 32 * 10);
        let (left, top) = cells[0];
        assert_eq!(top as usize, before + 1);
        assert!(
            cells
                .iter()
                .all(|(x, y)| { (left..left + 32).contains(x) && (top..top + 10).contains(y) })
        );
        // Nothing left to animate, nothing more to fetch.
        app.dirty = false;
        app.on_tick();
        assert!(!app.dirty);
        frame(&mut app, &mut terminal);
        assert!(fetches(&mut commands).is_empty());
    }

    #[test]
    fn a_picture_that_cannot_be_loaded_becomes_one_line() {
        let (mut app, mut terminal, _commands) = app_with(
            Graphics::halfblocks(),
            vec![
                picture("1", remote_image(KEY, Some((320, 200)))),
                text("2", "after"),
            ],
        );
        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: false,
            result: Err("could not be loaded".into()),
        });
        frame(&mut app, &mut terminal);
        let line = row_of(&terminal, "cat.png — could not be loaded");
        assert_eq!(row_of(&terminal, "after"), line + 1);
    }

    #[test]
    fn caption_goes_under_the_picture_and_off_shows_text_only() {
        let mut info = remote_image(KEY, Some((320, 200)));
        info.caption = Some("Look at this".into());
        let message = Message {
            body: "🖼  cat.png\nLook at this".into(),
            ..picture("1", info)
        };
        let (mut app, mut terminal, _commands) =
            app_with(Graphics::halfblocks(), vec![message.clone()]);
        app.on_matrix(loaded(320, 200));
        frame(&mut app, &mut terminal);
        let caption = row_of(&terminal, "Look at this");
        let cells = picture_cells(terminal.backend().buffer());
        assert_eq!(cells.last().unwrap().1 as usize + 1, caption);
        assert!(!screen(&terminal).contains("cat.png"));

        // Off: the file name and the caption as text, nothing fetched, no viewer in here;
        // opening hands the picture to the system's viewer instead.
        let (mut app, mut terminal, mut commands) = app_with(Graphics::off(), vec![message]);
        assert_eq!(
            row_of(&terminal, "cat.png") + 1,
            row_of(&terminal, "Look at this")
        );
        assert!(fetches(&mut commands).is_empty());
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Char('o')));
        frame(&mut app, &mut terminal);
        assert!(!app.images.viewer_open());
        assert!(screen(&terminal).contains("Saving cat.png"));
        let sent: Vec<MatrixCmd> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(
            sent.iter()
                .any(|command| matches!(command, MatrixCmd::SaveFile { open: true, .. })),
            "the picture is saved and opened"
        );
        assert!(
            !sent
                .iter()
                .any(|command| matches!(command, MatrixCmd::FetchImage { .. })),
            "nothing is fetched to be drawn in here"
        );
    }

    #[test]
    fn viewer_opens_by_key_and_closes_with_escape() {
        let (mut app, mut terminal, mut commands) = app_with(
            Graphics::halfblocks(),
            vec![
                text("1", "before"),
                picture("2", remote_image(KEY, Some((320, 200)))),
            ],
        );
        app.on_matrix(loaded(320, 200));
        frame(&mut app, &mut terminal);
        fetches(&mut commands);

        // A message without a picture has nothing to open.
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Up));
        assert_eq!(app.timeline.selected, Some(0));
        app.on_event(key(KeyCode::Char('o')));
        assert!(!app.images.viewer_open());

        app.on_event(key(KeyCode::Down));
        assert_eq!(app.timeline.selected, Some(1));
        app.on_event(key(KeyCode::Char('o')));
        assert!(app.images.viewer_open());
        frame(&mut app, &mut terminal);
        // The whole file is fetched; meanwhile the viewer says so and covers the rest.
        assert_eq!(fetches(&mut commands), ["FetchImage(full: true)"]);
        let shown = screen(&terminal);
        assert!(shown.contains("Loading cat.png"), "{shown}");
        assert!(shown.contains("cat.png · 320×200 · 2.0 kB"), "{shown}");
        assert!(!shown.contains("before"));
        assert!(picture_cells(terminal.backend().buffer()).is_empty());
        // Keys belong to the viewer while it is open.
        app.on_event(key(KeyCode::Char('r')));
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert!(app.images.viewer_open());

        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: true,
            result: Ok(decoded(1600, 1000)),
        });
        frame(&mut app, &mut terminal);
        let shown = screen(&terminal);
        assert!(!shown.contains("Loading"));
        assert!(shown.contains("cat.png · 1600×1000 · 2.0 kB"), "{shown}");
        // As large as fits into 78x28 cells: limited by the height, 1600x1000 at
        // 10x20 per cell is 78x25 after scaling by the width.
        let cells = picture_cells(terminal.backend().buffer());
        assert_eq!(cells.len(), 78 * 25, "{shown}");

        app.on_event(key(KeyCode::Esc));
        assert!(!app.images.viewer_open());
        frame(&mut app, &mut terminal);
        assert!(screen(&terminal).contains("before"));
        // Back in the timeline, with the message still selected.
        assert_eq!(app.focus, Pane::Timeline);
        assert_eq!(app.timeline.selected, Some(1));
        assert_eq!(picture_cells(terminal.backend().buffer()).len(), 32 * 10);
    }

    #[test]
    fn viewer_opens_and_closes_by_click_and_reports_failure() {
        let (mut app, mut terminal, mut commands) = app_with(
            Graphics::halfblocks(),
            vec![picture("1", remote_image(KEY, Some((320, 200))))],
        );
        app.on_matrix(loaded(320, 200));
        frame(&mut app, &mut terminal);
        fetches(&mut commands);
        let (x, y) = picture_cells(terminal.backend().buffer())[40];
        app.on_event(click(x, y));
        assert!(app.images.viewer_open());
        assert_eq!(app.timeline.selected, Some(0));
        frame(&mut app, &mut terminal);
        assert_eq!(fetches(&mut commands), ["FetchImage(full: true)"]);

        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: true,
            result: Err("too large to show (34 MB)".into()),
        });
        frame(&mut app, &mut terminal);
        assert!(screen(&terminal).contains("cat.png: too large to show (34 MB)"));

        // The wheel does not scroll what is behind; a click anywhere closes.
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 40,
            row: 10,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(app.timeline.scroll, 0);
        app.on_event(click(40, 10));
        assert!(!app.images.viewer_open());
    }

    #[test]
    fn clicking_a_failed_picture_tries_again() {
        let (mut app, mut terminal, mut commands) = app_with(
            Graphics::halfblocks(),
            vec![picture("1", remote_image(KEY, Some((320, 200))))],
        );
        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: false,
            result: Err("could not be loaded".into()),
        });
        frame(&mut app, &mut terminal);
        fetches(&mut commands);
        let row = row_of(&terminal, "could not be loaded") as u16;
        app.on_event(click(40, row));
        assert!(app.images.viewer_open());
        frame(&mut app, &mut terminal);
        assert_eq!(fetches(&mut commands), ["FetchImage(full: true)"]);
        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: true,
            result: Ok(decoded(320, 200)),
        });
        app.on_event(key(KeyCode::Esc));
        frame(&mut app, &mut terminal);
        assert!(!screen(&terminal).contains("could not be loaded"));
        assert_eq!(picture_cells(terminal.backend().buffer()).len(), 32 * 10);
    }

    #[test]
    fn pictures_scrolled_half_out_are_cropped_and_only_near_ones_are_fetched() {
        let mut messages: Vec<Message> = (0..60)
            .map(|n| text(&format!("t{n}"), &format!("line {n}")))
            .collect();
        // One far up, one a little above the newest screenful.
        messages[2] = picture(
            "far",
            remote_image("mxc://example.org/far", Some((320, 200))),
        );
        messages[30] = picture("near", remote_image(KEY, Some((320, 200))));
        let (mut app, mut terminal, mut commands) = app_with(Graphics::halfblocks(), messages);
        // Not on screen yet, but within a page of it: fetched ahead. The far one is not.
        assert!(picture_cells(terminal.backend().buffer()).is_empty());
        assert_eq!(fetches(&mut commands), ["FetchImage(full: false)"]);
        assert!(app.images.is_loading(KEY));
        app.on_matrix(loaded(320, 200));
        let timeline_rows = 1..row_of(&terminal, "Type a message") as u16 - 1;

        // Scroll up row by row: the picture comes in over the top edge, is shown in
        // full, and leaves over the bottom edge.
        let mut seen = Vec::new();
        let mut frames = Vec::new();
        for _ in 0..45 {
            app.timeline.scroll += 1;
            frame(&mut app, &mut terminal);
            let buffer = terminal.backend().buffer();
            let cells = picture_cells(buffer);
            assert_eq!(cells.len() % 32, 0);
            // Never outside the timeline.
            assert!(cells.iter().all(|(_, y)| timeline_rows.contains(y)));
            seen.push(cells.len() / 32);
            // The colours down the left edge tell which rows of the picture these are.
            let left: Vec<_> = cells
                .iter()
                .step_by(32)
                .map(|(x, y)| (buffer[(*x, *y)].fg, buffer[(*x, *y)].bg))
                .collect();
            frames.push(left);
        }
        assert!(
            seen.windows(2).all(|pair| pair[0].abs_diff(pair[1]) <= 1),
            "{seen:?}"
        );
        let full = seen
            .iter()
            .position(|rows| *rows == 10)
            .expect("shown in full");
        let entering = seen.iter().position(|rows| *rows == 4).unwrap();
        let leaving = seen.iter().rposition(|rows| *rows == 4).unwrap();
        assert!(entering < full && full < leaving, "{seen:?}");
        assert_eq!(seen.last(), Some(&0), "{seen:?}");
        // Cut by the top edge, its lower rows are shown; cut by the bottom edge, its
        // upper rows.
        assert_eq!(frames[entering][..], frames[full][6..]);
        assert_eq!(frames[leaving][..], frames[full][..4]);
        assert_ne!(frames[entering], frames[leaving]);

        // Only far up is the other picture wanted.
        app.timeline.scroll = usize::MAX;
        frame(&mut app, &mut terminal);
        assert_eq!(fetches(&mut commands), ["FetchImage(full: false)"]);
    }

    #[test]
    fn the_view_stays_put_when_a_picture_below_turns_out_smaller() {
        let mut messages: Vec<Message> = (0..60)
            .map(|n| text(&format!("t{n}"), &format!("line {n}")))
            .collect();
        // The sender did not say how large the picture is.
        messages[57] = picture("p", remote_image(KEY, None));
        let (mut app, mut terminal, _commands) = app_with(Graphics::halfblocks(), messages);
        // Scrolled up so that the picture is just below the view, but near enough to
        // have been asked for.
        app.timeline.scroll = 14;
        frame(&mut app, &mut terminal);
        let before = (row_of(&terminal, "line 40"), row_of(&terminal, "line 52"));
        assert!(!screen(&terminal).contains("cat.png"));
        assert!(!screen(&terminal).contains("line 53"));
        assert!(app.images.is_loading(KEY));

        // Much flatter than the space that was kept for it.
        app.on_matrix(loaded(400, 40));
        frame(&mut app, &mut terminal);
        let after = (row_of(&terminal, "line 40"), row_of(&terminal, "line 52"));
        assert_eq!(before, after);
        assert!(!screen(&terminal).contains("line 53"));
        // At the bottom the picture now takes two rows instead of eight.
        app.timeline.scroll = 0;
        frame(&mut app, &mut terminal);
        assert_eq!(picture_cells(terminal.backend().buffer()).len(), 40 * 2);
    }

    #[test]
    fn switching_rooms_resizing_and_themes_leave_no_picture_behind() {
        let (mut app, mut terminal, _commands) = app_with(
            Graphics::halfblocks(),
            vec![picture("1", remote_image(KEY, Some((320, 200))))],
        );
        app.rooms.push(Room::new("!b", "Beta", RoomKind::Room));
        app.rooms[1].messages = vec![text("b1", "nothing to see")];
        app.on_matrix(loaded(320, 200));
        frame(&mut app, &mut terminal);
        assert_eq!(picture_cells(terminal.backend().buffer()).len(), 320);

        app.perform(Action::CycleTheme);
        frame(&mut app, &mut terminal);
        assert_eq!(picture_cells(terminal.backend().buffer()).len(), 320);

        // Narrower than the picture: it is fitted to the pane again.
        terminal.backend_mut().resize(36, 20);
        app.on_event(InputEvent::Resize(36, 20));
        frame(&mut app, &mut terminal);
        let cells = picture_cells(terminal.backend().buffer());
        assert!(!cells.is_empty() && cells.len() < 320);
        assert!(cells.iter().all(|(x, _)| *x < 35));

        terminal.backend_mut().resize(80, 30);
        app.on_event(InputEvent::Resize(80, 30));
        app.open_room(1);
        frame(&mut app, &mut terminal);
        assert!(screen(&terminal).contains("nothing to see"));
        assert!(picture_cells(terminal.backend().buffer()).is_empty());
    }

    /// The symbol of the first cell of a kitty picture, if one is on screen.
    fn kitty_cells(buffer: &Buffer) -> Vec<(u16, u16, String)> {
        let mut cells = Vec::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                let symbol = buffer[(x, y)].symbol();
                if symbol.contains('\u{10EEEE}') {
                    cells.push((x, y, symbol.to_owned()));
                }
            }
        }
        cells
    }

    #[test]
    fn kitty_pictures_are_sent_once_and_live_in_cells() {
        let (mut app, mut terminal, _commands) = app_with(
            kitty(),
            vec![
                text("0", "before"),
                picture("1", remote_image(KEY, Some((320, 200)))),
            ],
        );
        app.on_matrix(loaded(320, 200));
        frame(&mut app, &mut terminal);
        let cells = kitty_cells(terminal.backend().buffer());
        assert_eq!(cells.len(), 32 * 10);
        // The first cell carries the picture itself to the terminal, once.
        assert!(cells[0].2.starts_with("\x1b_G"));
        assert!(
            cells[1..]
                .iter()
                .all(|(_, _, symbol)| !symbol.contains('\x1b'))
        );
        frame(&mut app, &mut terminal);
        let again = kitty_cells(terminal.backend().buffer());
        assert_eq!(again.len(), 320);
        assert!(again.iter().all(|(_, _, symbol)| !symbol.contains('\x1b')));
        assert!(app.images.cleanup_sequence(false).is_empty());

        // A popup on top simply replaces the cells it covers.
        app.perform(Action::ToggleHelp);
        frame(&mut app, &mut terminal);
        assert!(kitty_cells(terminal.backend().buffer()).len() < 320);
        app.perform(Action::ToggleHelp);

        // Scrolled half out: the remaining rows, and nothing is sent again.
        for n in 0..40 {
            app.rooms[0]
                .messages
                .push(text(&format!("x{n}"), &format!("more {n}")));
        }
        app.timeline_rev += 1;
        app.timeline.scroll = usize::MAX;
        frame(&mut app, &mut terminal);
        // Day line, name and "before" are above the picture: this hides four of its rows.
        app.timeline.scroll -= 7;
        frame(&mut app, &mut terminal);
        let cropped = kitty_cells(terminal.backend().buffer());
        assert_eq!(cropped.len(), 32 * 6, "{}", screen(&terminal));
        assert!(
            cropped
                .iter()
                .all(|(_, _, symbol)| !symbol.contains('\x1b'))
        );

        // After a resize the terminal may have forgotten it: sent again, old one freed.
        app.timeline.scroll = usize::MAX;
        app.on_event(InputEvent::Resize(80, 30));
        frame(&mut app, &mut terminal);
        let cells = kitty_cells(terminal.backend().buffer());
        assert!(cells[0].2.starts_with("\x1b_G"));
        assert!(
            app.images
                .cleanup_sequence(false)
                .starts_with("\x1b_Ga=d,d=I,i=")
        );
    }

    #[test]
    fn a_kitty_picture_arriving_under_a_popup_is_sent_when_the_popup_is_gone() {
        let (mut app, mut terminal, _commands) = app_with(
            kitty(),
            vec![picture("1", remote_image(KEY, Some((320, 200))))],
        );
        app.perform(Action::ToggleHelp);
        app.on_matrix(loaded(320, 200));
        frame(&mut app, &mut terminal);
        // Nothing was transmitted into cells the popup might cover.
        assert!(kitty_cells(terminal.backend().buffer()).is_empty());
        app.perform(Action::ToggleHelp);
        frame(&mut app, &mut terminal);
        let cells = kitty_cells(terminal.backend().buffer());
        assert_eq!(cells.len(), 320);
        assert!(cells[0].2.starts_with("\x1b_G"));
    }

    /// A message with a GIF, in a terminal that plays them, and its still picture there.
    fn app_with_a_gif(
        mode: crate::config::AnimatedImages,
    ) -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
        let gif = ImageInfo {
            name: "cat.gif".into(),
            mime: Some("image/gif".into()),
            animated: Some(true),
            ..remote_image(KEY, Some((320, 200)))
        };
        let (mut app, mut terminal, commands) = app_with(
            crate::images::testing::kitty_that_plays(),
            vec![text("0", "before"), picture("1", gif)],
        );
        app.animated_images = mode;
        app.images.set_animated_images(mode);
        app.on_matrix(loaded(320, 200));
        frame(&mut app, &mut terminal);
        frame(&mut app, &mut terminal);
        (app, terminal, commands)
    }

    /// The frames that were asked for: for the viewer or not, and for which job.
    fn asked_frames(
        commands: &mut UnboundedReceiver<MatrixCmd>,
    ) -> Vec<(bool, crate::images::Job)> {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                MatrixCmd::FetchAnimation { viewer, job, .. } => Some((viewer, job)),
                _ => None,
            })
            .collect()
    }

    fn frames_for(viewer: bool, job: crate::images::Job) -> MatrixEvent {
        let file = crate::images::demo::demo_animation(crate::model::DEMO_ANIMATION);
        MatrixEvent::Animation {
            key: KEY.into(),
            viewer,
            job,
            result: crate::images::prepare_animation(&file, job).map(Box::new),
        }
    }

    /// "On click": the first press (a click, or `o` on the message) plays the picture
    /// where it is, the next one opens the viewer, and the hint says which it is.
    #[test]
    fn with_on_click_the_first_press_plays_a_gif_and_the_next_opens_the_viewer() {
        use crate::config::AnimatedImages;
        for by_key in [false, true] {
            let (mut app, mut terminal, mut commands) = app_with_a_gif(AnimatedImages::Click);
            assert!(asked_frames(&mut commands).is_empty());
            assert!(screen(&terminal).contains(" GIF "));
            let press = |app: &mut App, terminal: &Terminal<TestBackend>| {
                if by_key {
                    app.on_event(key(KeyCode::Char('o')));
                } else {
                    let (x, y, _) = kitty_cells(terminal.backend().buffer())[40];
                    app.on_event(click(x, y));
                }
            };
            app.set_focus(Pane::Timeline);
            app.timeline.selected = Some(1);
            frame(&mut app, &mut terminal);
            let hint = |app: &App| {
                let message = &app.messages()[1];
                crate::ui::timeline_open_hint(app, message, false)
            };
            assert_eq!(hint(&app), Some("play"));

            app.take_dirty();
            press(&mut app, &terminal);
            assert!(!app.images.viewer_open(), "by key: {by_key}");
            assert!(app.take_dirty());
            frame(&mut app, &mut terminal);
            let asked = asked_frames(&mut commands);
            assert_eq!(asked.len(), 1);
            assert!(!asked[0].0);
            // On its way: the badge says that it is.
            assert!(screen(&terminal).contains("⠋ GIF "));
            assert_eq!(hint(&app), Some("view"));

            app.on_matrix(frames_for(false, asked[0].1));
            frame(&mut app, &mut terminal);
            let _ = app.image_cleanup(false);
            assert!(app.images.has_frame_of_motion());
            assert!(app.toast.is_none());

            press(&mut app, &terminal);
            assert!(app.images.viewer_open(), "by key: {by_key}");
        }
    }

    #[test]
    fn a_gif_plays_by_itself_with_auto_and_a_press_opens_the_viewer() {
        use crate::config::AnimatedImages;
        let (mut app, mut terminal, mut commands) = app_with_a_gif(AnimatedImages::Auto);
        let mut asked = asked_frames(&mut commands);
        // Nobody scrolled past it: the clock has it asked for. (On a very busy machine the
        // moment may be over already.)
        if asked.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(250));
            app.take_dirty();
            app.on_tick();
            assert!(app.take_dirty());
            frame(&mut app, &mut terminal);
            asked = asked_frames(&mut commands);
        }
        assert_eq!(asked.len(), 1);
        app.on_matrix(frames_for(false, asked[0].1));
        frame(&mut app, &mut terminal);
        assert!(!screen(&terminal).contains("GIF "));

        // The viewer has one of its own, of the whole file.
        app.set_focus(Pane::Timeline);
        app.timeline.selected = Some(1);
        app.on_event(key(KeyCode::Char('o')));
        assert!(app.images.viewer_open());
        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: true,
            result: Ok(decoded(320, 200)),
        });
        frame(&mut app, &mut terminal);
        frame(&mut app, &mut terminal);
        let asked = asked_frames(&mut commands);
        assert_eq!(asked.len(), 1);
        assert!(asked[0].0);

        // Off: neither.
        let (mut app, mut terminal, mut commands) = app_with_a_gif(AnimatedImages::Off);
        std::thread::sleep(std::time::Duration::from_millis(250));
        app.on_tick();
        frame(&mut app, &mut terminal);
        assert!(asked_frames(&mut commands).is_empty());
        assert!(!screen(&terminal).contains("GIF "));
        app.set_focus(Pane::Timeline);
        app.timeline.selected = Some(1);
        app.on_event(key(KeyCode::Char('o')));
        assert!(app.images.viewer_open());
    }

    /// Who clicked is told why it does not play, in words, and gets the viewer next.
    #[test]
    fn a_gif_that_cannot_play_says_why_to_who_clicked_it() {
        use crate::config::AnimatedImages;
        use crate::images::Refused;
        for (why, said) in [
            (Refused::Still, "This picture does not move"),
            (Refused::TooMuch, "Too long or too large"),
            (Refused::NoRoom, "No room to play it"),
            (Refused::Failed, "could not be played"),
        ] {
            let (mut app, mut terminal, mut commands) = app_with_a_gif(AnimatedImages::Click);
            app.set_focus(Pane::Timeline);
            app.timeline.selected = Some(1);
            app.on_event(key(KeyCode::Char('o')));
            frame(&mut app, &mut terminal);
            let (viewer, job) = asked_frames(&mut commands)[0];
            app.on_matrix(MatrixEvent::Animation {
                key: KEY.into(),
                viewer,
                job,
                result: Err(why),
            });
            let (toast, _) = app.toast.as_ref().unwrap();
            assert!(toast.contains(said), "{why:?}: {toast}");
            app.on_event(key(KeyCode::Char('o')));
            assert!(app.images.viewer_open(), "{why:?}");
        }
    }

    /// The badge is in the lower right corner, beside the picture's own cells, in a
    /// usual window and in a narrow one; and there is none where it would not fit.
    #[test]
    fn a_gif_that_waits_for_a_click_says_what_it_is() {
        use crate::config::AnimatedImages;
        for width in [80, 41] {
            let (mut app, _, _commands) = app_with_a_gif(AnimatedImages::Click);
            let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
            app.on_event(InputEvent::Resize(width, 24));
            frame(&mut app, &mut terminal);
            frame(&mut app, &mut terminal);
            // A kitty picture's cells say nothing to a reader: a sign for each of them.
            let buffer = terminal.backend_mut().buffer().clone();
            let shown: String = (0..24)
                .map(|y| {
                    let row = (0..width).map(|x| {
                        let symbol = buffer[(x, y)].symbol();
                        if symbol.contains('\u{10EEEE}') {
                            "▒"
                        } else {
                            symbol
                        }
                    });
                    row.collect::<String>().trim_end().to_owned() + "\n"
                })
                .collect();
            insta::assert_snapshot!(format!("gif_badge_{width}x24"), shown);
        }
    }

    #[test]
    fn a_failure_dropped_from_the_cache_is_tried_again() {
        let (mut app, mut terminal, mut commands) = app_with(
            Graphics::halfblocks(),
            vec![
                picture("1", remote_image(KEY, Some((320, 200)))),
                text("2", "after"),
            ],
        );
        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: false,
            result: Err("could not be loaded".into()),
        });
        frame(&mut app, &mut terminal);
        let line = row_of(&terminal, "could not be loaded");
        assert_eq!(row_of(&terminal, "after"), line + 1);
        fetches(&mut commands);

        // Many other pictures come and go until the cache drops the failure.
        for n in 0..300 {
            let other = remote_image(&format!("mxc://example.org/other{n}"), None);
            app.images.begin_frame();
            app.images.request(&other);
            app.images.on_loaded(&other.key, false, Err("no".into()));
        }
        app.images.take_requests();
        assert!(!app.images.is_loading(KEY));
        // The row does not keep saying "could not be loaded" for a picture nobody
        // remembers failing: its space is back and it is asked for again.
        frame(&mut app, &mut terminal);
        assert!(!screen(&terminal).contains("could not be loaded"));
        assert!(row_of(&terminal, "after") - row_of(&terminal, "cat.png") > 2);
        assert_eq!(fetches(&mut commands), ["FetchImage(full: false)"]);
    }

    #[test]
    fn logging_out_forgets_all_pictures_and_closes_the_viewer() {
        let (mut app, mut terminal, mut commands) = app_with(
            kitty(),
            vec![picture("1", remote_image(KEY, Some((320, 200))))],
        );
        app.on_matrix(loaded(320, 200));
        frame(&mut app, &mut terminal);
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Char('o')));
        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: true,
            result: Ok(decoded(640, 400)),
        });
        frame(&mut app, &mut terminal);
        assert!(app.images.viewer_open());
        assert!(!kitty_cells(terminal.backend().buffer()).is_empty());
        app.images.cleanup_sequence(false);
        fetches(&mut commands);

        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        assert!(!app.images.viewer_open());
        frame(&mut app, &mut terminal);
        assert!(kitty_cells(terminal.backend().buffer()).is_empty());
        // The terminal is told to free both pictures it was sent.
        assert_eq!(
            app.images
                .cleanup_sequence(false)
                .matches("a=d,d=I")
                .count(),
            2
        );

        // The next account starts from nothing: a result that was still on its way
        // is ignored, and the same picture would be fetched anew.
        app.on_matrix(loaded(320, 200));
        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: true,
            result: Ok(decoded(640, 400)),
        });
        assert!(!app.images.viewer_open());
        let info = remote_image(KEY, None);
        assert_eq!(
            app.images.slot(&info, 80),
            crate::images::Slot::Cells(24, 8)
        );
        app.images.begin_frame();
        app.images.request(&info);
        assert_eq!(app.images.take_requests().len(), 1);
    }

    fn emote_fetches(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
        let mut seen = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::FetchEmotePicture { url } = command {
                seen.push(url);
            }
        }
        seen
    }

    /// A message with custom emoji `names` in its text (their pictures at
    /// `mxc://example.org/<name>`) and a reaction made with `:party:`.
    fn with_emoji(id: &str, names: &[&str]) -> Message {
        let html: String = names
            .iter()
            .map(|name| {
                format!("<img data-mx-emoticon src=\"mxc://example.org/{name}\" alt=\":{name}:\"> ")
            })
            .collect();
        Message {
            html: Some(format!("look {html}here")),
            reactions: vec![crate::model::Reaction {
                key: "mxc://example.org/party".into(),
                count: 3,
                own: false,
                failed: false,
            }],
            ..text(id, "look here")
        }
    }

    #[test]
    fn custom_emoji_become_pictures_when_they_arrive() {
        let (mut app, mut terminal, mut commands) =
            app_with(kitty(), vec![with_emoji("1", &["blob"])]);
        // Their names until the pictures are there; both are asked for, once.
        assert!(screen(&terminal).contains("look :blob: here"));
        assert!(screen(&terminal).contains(" :?: 3 "));
        assert_eq!(
            emote_fetches(&mut commands),
            ["mxc://example.org/blob", "mxc://example.org/party"]
        );
        frame(&mut app, &mut terminal);
        assert!(emote_fetches(&mut commands).is_empty());
        assert!(kitty_cells(terminal.backend().buffer()).is_empty());

        // One arrives: the rows are laid out again, two cells kept for it and the
        // picture in them, the data travelling in the first.
        app.on_matrix(MatrixEvent::EmotePicture {
            url: "mxc://example.org/blob".into(),
            result: Ok(decoded(64, 64)),
        });
        frame(&mut app, &mut terminal);
        let row = row_of(&terminal, "look") as u16;
        assert!(!screen(&terminal).contains(":blob:"));
        let buffer = terminal.backend().buffer();
        let look = (0..buffer.area.width - 4)
            .find(|&x| (0..4).all(|n| buffer[(x + n, row)].symbol() == &"look"[n as usize..][..1]))
            .unwrap();
        // Right after "look ", where the name was.
        let cells = kitty_cells(buffer);
        assert_eq!(cells.len(), 2);
        assert_eq!((cells[0].0, cells[0].1), (look + 5, row));
        assert_eq!((cells[1].0, cells[1].1), (look + 6, row));
        assert!(cells[0].2.starts_with("\x1b_G"));
        assert_eq!(buffer[(look + 7, row)].symbol(), " ");
        assert_eq!(buffer[(look + 8, row)].symbol(), "h");
        // The reaction's picture failed: it keeps its name.
        app.on_matrix(MatrixEvent::EmotePicture {
            url: "mxc://example.org/party".into(),
            result: Err("could not be loaded".into()),
        });
        frame(&mut app, &mut terminal);
        assert!(screen(&terminal).contains(" :?: 3 "));
        assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 2);
        assert!(emote_fetches(&mut commands).is_empty());
    }

    #[test]
    fn a_screen_of_new_custom_emoji_is_fetched_a_few_at_a_time() {
        let names: Vec<String> = (0..20).map(|n| format!("e{n}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let (mut app, mut terminal, mut commands) =
            app_with(kitty(), vec![with_emoji("1", &names)]);
        let first = emote_fetches(&mut commands);
        assert_eq!(first.len(), crate::images::EMOTE_IN_FLIGHT);
        frame(&mut app, &mut terminal);
        assert!(emote_fetches(&mut commands).is_empty());
        // Each answer lets one more go.
        app.on_matrix(MatrixEvent::EmotePicture {
            url: first[0].clone(),
            result: Ok(decoded(64, 64)),
        });
        frame(&mut app, &mut terminal);
        assert_eq!(emote_fetches(&mut commands).len(), 1);

        // Without kitty's protocol, none at all.
        for graphics in [Graphics::halfblocks(), Graphics::off()] {
            let (_app, terminal, mut commands) = app_with(graphics, vec![with_emoji("1", &names)]);
            assert!(emote_fetches(&mut commands).is_empty());
            assert!(screen(&terminal).contains(":e0:"));
        }
    }

    #[test]
    fn a_custom_emoji_arriving_under_a_popup_is_sent_when_the_popup_is_gone() {
        let (mut app, mut terminal, _commands) =
            app_with(kitty(), vec![with_emoji("1", &["blob"])]);
        app.perform(Action::ToggleHelp);
        app.on_matrix(MatrixEvent::EmotePicture {
            url: "mxc://example.org/blob".into(),
            result: Ok(decoded(64, 64)),
        });
        frame(&mut app, &mut terminal);
        // Its cells are kept, but nothing went to the terminal under the popup.
        assert!(kitty_cells(terminal.backend().buffer()).is_empty());
        app.perform(Action::ToggleHelp);
        frame(&mut app, &mut terminal);
        let cells = kitty_cells(terminal.backend().buffer());
        assert_eq!(cells.len(), 2);
        assert!(cells[0].2.starts_with("\x1b_G"));
    }

    const BLOB: &str = "<img data-mx-emoticon src=\"mxc://example.org/blob\" alt=\":blob:\">";

    /// A message whose text is `html`.
    fn formatted(id: &str, html: String) -> Message {
        Message {
            html: Some(html),
            ..text(id, "text")
        }
    }

    fn blob_arrives(app: &mut App) {
        app.on_matrix(MatrixEvent::EmotePicture {
            url: "mxc://example.org/blob".into(),
            result: Ok(decoded(64, 64)),
        });
    }

    /// Cells that carry a picture's data to the terminal.
    fn transmissions(terminal: &Terminal<TestBackend>) -> Vec<(u16, u16)> {
        kitty_cells(terminal.backend().buffer())
            .into_iter()
            .filter(|cell| cell.2.starts_with("\x1b_G"))
            .map(|(x, y, _)| (x, y))
            .collect()
    }

    /// Draws a few more frames with nothing changed, as a clock or a sync would: the
    /// picture neither goes to the terminal again nor is freed there, the cells in
    /// view keep showing it, and no frame asks for another.
    fn stays_put(app: &mut App, terminal: &mut Terminal<TestBackend>, shown: &[(u16, u16)]) {
        for _ in 0..3 {
            app.dirty = false;
            frame(app, terminal);
            assert!(!app.dirty);
            assert!(transmissions(terminal).is_empty());
            assert!(app.images.cleanup_sequence(false).is_empty());
            let cells: Vec<(u16, u16)> = kitty_cells(terminal.backend().buffer())
                .into_iter()
                .map(|(x, y, _)| (x, y))
                .collect();
            assert_eq!(cells, shown);
        }
    }

    /// The popup's rectangle on screen.
    fn completion_popup(app: &App, terminal: &Terminal<TestBackend>) -> ratatui::layout::Rect {
        let area = terminal.backend().buffer().area;
        (0..area.height)
            .flat_map(|y| (0..area.width).map(move |x| (x, y)))
            .find_map(|(x, y)| match app.hits.at_rect(x, y) {
                Some((rect, crate::ui::hit::HitId::Overlay)) => Some(rect),
                _ => None,
            })
            .expect("the completion popup is open")
    }

    #[test]
    fn a_custom_emoji_under_the_completion_popup_leaves_its_data_to_a_copy_in_view() {
        // The same emoji twice: on the right of a line, and at the start of the next.
        let (mut app, mut terminal, _commands) = app_with(
            kitty(),
            vec![
                formatted("1", format!("{} {BLOB}", "a".repeat(30))),
                formatted("2", format!("{BLOB} and more")),
            ],
        );
        blob_arrives(&mut app);
        // A mention typed far to the right: the popup opens over the first one.
        app.on_matrix(MatrixEvent::RoomMembers {
            room_id: "!a".into(),
            members: vec![crate::complete::Member {
                user_id: "@alice:example.org".into(),
                display_name: "Alice".into(),
            }],
            can_mention_room: false,
        });
        app.perform(Action::Focus(Pane::Composer));
        for c in format!("{} @al", "b".repeat(28)).chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        app.dirty = false;
        frame(&mut app, &mut terminal);
        assert!(!app.dirty);
        let popup = completion_popup(&app, &terminal);
        let first = (
            row_of(&terminal, "aaaa") as u16,
            row_of(&terminal, "and more") as u16,
        );
        let cells = kitty_cells(terminal.backend().buffer());
        // Only the second one is in view, and it carries the data itself.
        assert_eq!(cells.len(), 2, "{}", screen(&terminal));
        assert_eq!(cells[0].1, first.1);
        assert!(!popup.contains(ratatui::layout::Position::new(cells[0].0, cells[0].1)));
        assert!(popup.y <= first.0 && first.0 < popup.bottom());
        assert_eq!(transmissions(&terminal), [(cells[0].0, cells[0].1)]);
        // Nothing was painted over, nothing is freed, nothing is sent again while
        // the popup stays.
        assert!(app.images.cleanup_sequence(false).is_empty());
        let shown = [(cells[0].0, cells[0].1), (cells[1].0, cells[1].1)];
        stays_put(&mut app, &mut terminal, &shown);

        // Closed: the first one shows too, without being sent again.
        app.on_event(key(KeyCode::Esc));
        app.dirty = false;
        frame(&mut app, &mut terminal);
        assert!(!app.dirty);
        assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 4);
        assert!(transmissions(&terminal).is_empty());
        assert!(app.images.cleanup_sequence(false).is_empty());
    }

    #[test]
    fn someone_newly_ignored_in_place_of_another_shows_no_emoji_pictures() {
        let message = Message {
            sender_id: Some("@alice:example.org".into()),
            ..formatted("1", format!("look {BLOB} here"))
        };
        let (mut app, mut terminal, _commands) = app_with(kitty(), vec![message]);
        app.ignored_users = ["@bob:example.org".to_owned()].into();
        blob_arrives(&mut app);
        frame(&mut app, &mut terminal);
        assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 2);
        // The list changes with its length kept: Bob is not ignored any more, Alice is.
        app.ignored_users = ["@alice:example.org".to_owned()].into();
        frame(&mut app, &mut terminal);
        assert!(kitty_cells(terminal.backend().buffer()).is_empty());
        assert!(screen(&terminal).contains("look :blob: here"));
    }

    #[test]
    fn a_custom_emoji_under_a_corner_pill_leaves_its_data_to_a_copy_in_view() {
        // The same emoji twice in the bottom line: at its start, where the pill of
        // newer messages being loaded goes, and further on.
        let (mut app, mut terminal, _commands) = app_with(
            kitty(),
            vec![formatted("1", format!("{BLOB} {} {BLOB}", "a".repeat(30)))],
        );
        app.timeline.loading_newer = true;
        blob_arrives(&mut app);
        app.dirty = false;
        frame(&mut app, &mut terminal);
        assert!(!app.dirty);
        let row = row_of(&terminal, "aaaa") as u16;
        assert!(screen(&terminal).contains("loading newer messages"));
        assert_eq!(
            row,
            row_of(&terminal, "loading newer messages") as u16,
            "{}",
            screen(&terminal)
        );
        let cells = kitty_cells(terminal.backend().buffer());
        // The first one is under the pill; the second one carries the data.
        assert_eq!(cells.len(), 2, "{}", screen(&terminal));
        assert!(cells.iter().all(|cell| cell.1 == row));
        assert_eq!(transmissions(&terminal), [(cells[0].0, row)]);
        assert!(app.images.cleanup_sequence(false).is_empty());
        let shown = [(cells[0].0, row), (cells[1].0, row)];
        stays_put(&mut app, &mut terminal, &shown);

        // Loaded: the first one shows too, without being sent again.
        app.timeline.loading_newer = false;
        app.dirty = false;
        frame(&mut app, &mut terminal);
        assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 4);
        assert!(transmissions(&terminal).is_empty());
        assert!(app.images.cleanup_sequence(false).is_empty());
    }

    #[test]
    fn a_picture_whose_corner_is_under_the_completion_popup_waits_for_it_to_close() {
        // Five rows high, at the bottom of the view; its data travels in its top left
        // corner.
        let (mut app, mut terminal, _commands) = app_with(
            kitty(),
            vec![picture("1", remote_image(KEY, Some((320, 100))))],
        );
        app.on_matrix(loaded(320, 100));
        frame(&mut app, &mut terminal);
        let corner = transmissions(&terminal);
        assert_eq!(corner.len(), 1);
        let corner = corner[0];
        // The terminal forgets it (as after a resize), and a shortcode at the start of
        // the draft opens the popup over that corner.
        app.images.forget_encoded();
        app.images.cleanup_sequence(false);
        app.perform(Action::Focus(Pane::Composer));
        for c in ":sm".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        frame(&mut app, &mut terminal);
        let popup = completion_popup(&app, &terminal);
        assert!(
            popup.contains(ratatui::layout::Position::new(corner.0, corner.1)),
            "{}",
            screen(&terminal)
        );
        // Nothing went to the terminal to be painted over, so nothing has to be freed
        // or sent again.
        for _ in 0..2 {
            assert!(transmissions(&terminal).is_empty());
            assert!(app.images.cleanup_sequence(false).is_empty());
            frame(&mut app, &mut terminal);
        }

        app.on_event(key(KeyCode::Esc));
        frame(&mut app, &mut terminal);
        assert_eq!(transmissions(&terminal), [corner]);
        assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 32 * 5);
    }

    /// An app connected to a fake worker with `count` rooms, each with a picture.
    fn app_with_rooms(
        graphics: Graphics,
        count: usize,
    ) -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
        let (mut app, mut terminal, commands) = app_with(graphics, Vec::new());
        let rooms = (0..count)
            .map(|n| RoomSummary {
                encrypted: false,
                id: format!("!r{n}"),
                name: format!("Room {n:02}"),
                category: RoomCategory::Room,
                notifications: 0,
                server_notifications: 0,
                mention: false,
                mentions: 0,
                unread: false,
                marked_unread: false,
                preview: None,
                avatar: Some(format!("mxc://example.org/avatar{n}")),
                alias: None,
                direct: false,
                muted: false,
                call_participants: 0,
                lineage: Default::default(),
            })
            .collect();
        app.on_matrix(MatrixEvent::Rooms(rooms));
        frame(&mut app, &mut terminal);
        (app, terminal, commands)
    }

    fn avatar_fetches(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
        let mut seen = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::FetchAvatar { url } = command {
                seen.push(url);
            }
        }
        seen
    }

    fn avatar(n: usize, ok: bool) -> MatrixEvent {
        MatrixEvent::Avatar {
            url: format!("mxc://example.org/avatar{n}"),
            result: if ok {
                Ok(decoded(96, 96))
            } else {
                Err("could not be loaded".into())
            },
        }
    }

    #[test]
    fn a_room_cut_by_the_edge_of_the_list_shows_half_its_picture() {
        let (mut app, mut terminal, _commands) = app_with_rooms(kitty(), 40);
        app.room_previews = true;
        frame(&mut app, &mut terminal);
        for n in 0..40 {
            app.on_matrix(avatar(n, true));
        }
        // Rows of picture cells per screen line, top to bottom.
        let lines = |terminal: &Terminal<TestBackend>| -> Vec<(u16, usize)> {
            let mut per_line: std::collections::BTreeMap<u16, usize> = Default::default();
            for (_, y, _) in kitty_cells(terminal.backend().buffer()) {
                *per_line.entry(y).or_default() += 1;
            }
            per_line.into_iter().collect()
        };
        // Whole rooms: every picture line has the four cells of one picture, and
        // lines come in pairs. Then scroll by a single line, so that the first room
        // loses its upper line and the last one its lower line.
        app.sidebar.scroll = 1;
        frame(&mut app, &mut terminal);
        let even = lines(&terminal);
        app.sidebar.scroll = 2;
        frame(&mut app, &mut terminal);
        let odd = lines(&terminal);
        for shown in [&even, &odd] {
            assert!(shown.iter().all(|(_, cells)| *cells == 4), "{shown:?}");
        }
        // Every line of the list below the heading carries a picture in both cases:
        // a half picture at an edge, not a blank or a bare tile.
        let list_lines = |shown: &Vec<(u16, usize)>| shown.len();
        assert_eq!(list_lines(&even), list_lines(&odd));
        let first_even = even.first().unwrap().0;
        let first_odd = odd.first().unwrap().0;
        assert_eq!(
            first_even, first_odd,
            "the top line has a picture either way"
        );
    }

    #[test]
    fn room_pictures_replace_the_tile_for_visible_rows_only() {
        let (mut app, mut terminal, mut commands) = app_with_rooms(kitty(), 60);
        // Asked for once, and only for the rooms on screen: 25 rows of list below
        // the filter line and quick-filter chips, one of them the section title.
        let wanted = avatar_fetches(&mut commands);
        assert_eq!(wanted.len(), 24, "{wanted:?}");
        assert!(wanted.contains(&"mxc://example.org/avatar0".to_owned()));
        assert!(!wanted.contains(&"mxc://example.org/avatar40".to_owned()));
        frame(&mut app, &mut terminal);
        assert!(avatar_fetches(&mut commands).is_empty());

        // Until it is there, the tile with the initial.
        let row = row_of(&terminal, "Room 03") as u16;
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(2, row)].symbol(), "R");
        assert!(kitty_cells(buffer).is_empty());

        app.on_matrix(avatar(3, true));
        frame(&mut app, &mut terminal);
        let cells = kitty_cells(terminal.backend().buffer());
        // Exactly the tile's two cells, the picture itself travelling in the first.
        assert_eq!(cells.len(), 2);
        assert_eq!((cells[0].0, cells[0].1), (2, row));
        assert_eq!((cells[1].0, cells[1].1), (3, row));
        assert!(cells[0].2.starts_with("\x1b_G"));
        // The row is otherwise as before, and the others keep their tiles.
        assert!(screen(&terminal).contains("Room 03"));
        assert_eq!(terminal.backend().buffer()[(2, row + 1)].symbol(), "R");
        frame(&mut app, &mut terminal);
        let cells = kitty_cells(terminal.backend().buffer());
        assert_eq!(cells.len(), 2);
        assert!(!cells[0].2.contains('\x1b'));

        // A failure keeps the tile and says nothing.
        app.on_matrix(avatar(4, false));
        frame(&mut app, &mut terminal);
        assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 2);
        assert!(!screen(&terminal).contains("could not"));
        assert_eq!(terminal.backend().buffer()[(2, row + 1)].symbol(), "R");
        assert!(avatar_fetches(&mut commands).is_empty());

        // Scrolled: the picture moves with its row or leaves with it, and the rows
        // that come into view are asked for.
        app.sidebar.scroll = 2;
        frame(&mut app, &mut terminal);
        let cells = kitty_cells(terminal.backend().buffer());
        assert_eq!((cells.len(), cells[0].1), (2, row - 2));
        assert_eq!(avatar_fetches(&mut commands).len(), 2);
        app.sidebar.scroll = 30;
        frame(&mut app, &mut terminal);
        assert!(kitty_cells(terminal.backend().buffer()).is_empty());

        // Filtered down to that room, it is shown again without being sent again.
        app.sidebar.scroll = 0;
        app.sidebar.filter = "Room 03".into();
        frame(&mut app, &mut terminal);
        let cells = kitty_cells(terminal.backend().buffer());
        assert_eq!(cells.len(), 2);
        assert!(!cells[0].2.contains('\x1b'));
        app.sidebar.filter.clear();
        avatar_fetches(&mut commands);

        // The room list hidden in a narrow window: nothing of it stays.
        terminal.backend_mut().resize(50, 20);
        app.on_event(InputEvent::Resize(50, 20));
        frame(&mut app, &mut terminal);
        assert!(kitty_cells(terminal.backend().buffer()).is_empty());
        // Back: after a resize it is sent to the terminal again.
        terminal.backend_mut().resize(80, 30);
        app.on_event(InputEvent::Resize(80, 30));
        frame(&mut app, &mut terminal);
        let cells = kitty_cells(terminal.backend().buffer());
        assert_eq!(cells.len(), 2);
        assert!(cells[0].2.starts_with("\x1b_G"));
        app.images.cleanup_sequence(false);

        // Logging out forgets them and has the terminal free its copy.
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        assert_eq!(
            app.images
                .cleanup_sequence(false)
                .matches("a=d,d=I")
                .count(),
            1
        );
        // One that was still on its way is ignored.
        app.on_matrix(avatar(5, true));
        assert!(app.images.take_avatar_requests().is_empty());
    }

    #[test]
    fn a_room_picture_arriving_under_a_popup_waits_for_it_to_close() {
        let (mut app, mut terminal, _commands) = app_with_rooms(kitty(), 3);
        app.perform(Action::ToggleHelp);
        app.on_matrix(avatar(0, true));
        frame(&mut app, &mut terminal);
        assert!(kitty_cells(terminal.backend().buffer()).is_empty());
        app.perform(Action::ToggleHelp);
        frame(&mut app, &mut terminal);
        let cells = kitty_cells(terminal.backend().buffer());
        assert_eq!(cells.len(), 2);
        assert!(cells[0].2.starts_with("\x1b_G"));
        // The highlight of the open room is still there around the picture.
        let row = cells[0].1;
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(1, row)].bg, buffer[(8, row)].bg);
        assert_eq!(
            buffer[(1, row)].bg,
            app.theme.style(crate::theme::Role::RoomActive).bg.unwrap()
        );
    }

    #[test]
    fn two_rooms_sharing_a_picture_send_it_once() {
        let (mut app, mut terminal, _commands) = app_with_rooms(kitty(), 3);
        app.rooms[1].avatar = app.rooms[0].avatar.clone();
        app.on_matrix(avatar(0, true));
        frame(&mut app, &mut terminal);
        let transmissions = |terminal: &Terminal<TestBackend>| {
            kitty_cells(terminal.backend().buffer())
                .iter()
                .filter(|cell| cell.2.starts_with("\x1b_G"))
                .count()
        };
        // Both rooms show it (4 cells), the data travels in one of them.
        assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 4);
        assert_eq!(transmissions(&terminal), 1);
        // And it stays sent: later frames neither delete nor repeat it.
        for _ in 0..3 {
            app.dirty = true;
            frame(&mut app, &mut terminal);
            assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 4);
            assert_eq!(transmissions(&terminal), 0);
            assert!(app.images.cleanup_sequence(false).is_empty());
        }
    }

    #[test]
    fn without_real_graphics_rooms_keep_their_tiles() {
        for graphics in [Graphics::halfblocks(), Graphics::off()] {
            let (mut app, mut terminal, mut commands) = app_with_rooms(graphics, 5);
            assert!(avatar_fetches(&mut commands).is_empty());
            app.on_matrix(avatar(0, true));
            frame(&mut app, &mut terminal);
            let row = row_of(&terminal, "Room 01") as u16;
            assert_eq!(terminal.backend().buffer()[(2, row)].symbol(), "R");
            assert!(picture_cells(terminal.backend().buffer()).is_empty());
        }
    }

    #[test]
    fn image_messages_cannot_be_edited_into_text() {
        let mut message = picture("1", remote_image(KEY, Some((320, 200))));
        message.own = true;
        let (mut app, mut terminal, _commands) = app_with(Graphics::halfblocks(), vec![message]);
        app.on_event(key(KeyCode::Up));
        app.perform(Action::Edit);
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        frame(&mut app, &mut terminal);
        assert!(screen(&terminal).contains("cannot be edited"));
    }

    #[test]
    fn demo_has_a_picture() {
        let mut app = App::demo();
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let design = app.rooms.iter().position(|r| r.name == "design").unwrap();
        app.open_room(design);
        frame(&mut app, &mut terminal);
        // Drawn at once, without a server: 480x270 fits into 40x12 as 40x12.
        assert_eq!(picture_cells(terminal.backend().buffer()).len(), 40 * 12);
        insta::assert_snapshot!(screen(&terminal));
        // The viewer works too.
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Char('o')));
        frame(&mut app, &mut terminal);
        assert!(app.images.viewer_open());
        assert!(screen(&terminal).contains("palette.png · 1280×720"));
        assert!(picture_cells(terminal.backend().buffer()).len() > 40 * 12);
    }

    #[test]
    fn browser_progressively_encodes_pictures_and_keeps_cache_on_height_resize() {
        let messages: Vec<Message> = (0..5)
            .map(|n| {
                picture(
                    &format!("p{n}"),
                    remote_image(&format!("mxc://example.org/p{n}"), Some((160, 60))),
                )
            })
            .collect();
        let (mut app, mut terminal, _commands) = app_with(Graphics::halfblocks(), messages);
        app.set_platform(crate::platform::Platform::Browser);
        terminal.backend_mut().resize(80, 45);
        app.on_event(InputEvent::Resize(80, 45));
        frame(&mut app, &mut terminal);
        for n in 0..5 {
            app.on_matrix(MatrixEvent::Image {
                key: format!("mxc://example.org/p{n}"),
                full: false,
                result: Ok(decoded(160, 60)),
            });
        }
        // First frame encodes at most BROWSER_ENCODE_PER_FRAME pictures and marks dirty
        // so the shell schedules the next animation frame.
        app.dirty = false;
        frame(&mut app, &mut terminal);
        let first_cells = picture_cells(terminal.backend().buffer()).len();
        assert!(first_cells > 0);
        assert!(
            app.dirty,
            "remaining pictures should schedule another frame"
        );

        // Subsequent frames fill in all remaining pictures and settle cleanly.
        let mut frames = 1;
        while app.take_dirty() {
            frame(&mut app, &mut terminal);
            frames += 1;
            assert!(frames <= 5, "progressive encoding did not settle");
        }
        let all_cells = picture_cells(terminal.backend().buffer()).len();
        assert!(all_cells > first_cells);

        // A height-only resize (like opening a phone keyboard) keeps the timeline width
        // unchanged, so cached half-block encodings stay warm and do not re-encode.
        terminal.backend_mut().resize(80, 35);
        app.on_event(InputEvent::Resize(80, 35));
        app.dirty = false;
        frame(&mut app, &mut terminal);
        assert!(
            !app.dirty,
            "cached half-block encodings should not trigger progressive re-encode on height-only resize"
        );
    }

    #[test]
    fn browser_oversized_picture_shows_placeholder_and_still_allows_save() {
        let mut info = remote_image(KEY, Some((4032, 3024)));
        info.name = "phone-photo.jpg".into();
        info.size = Some(2_200_000);
        let (mut app, mut terminal, mut commands) =
            app_with(Graphics::halfblocks(), vec![picture("1", info)]);
        app.set_platform(crate::platform::Platform::Browser);
        frame(&mut app, &mut terminal);
        fetches(&mut commands);

        // Simulated browser decode limit refusal (e.g. encrypted 12 MP photo without thumbnail).
        let reason = crate::images::DecodeLimits::BROWSER.too_large_reason;
        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: false,
            result: Err(reason.to_owned()),
        });
        frame(&mut app, &mut terminal);
        assert!(
            screen(&terminal).contains("phone-photo.jpg — too large to show here"),
            "{}",
            screen(&terminal)
        );
        assert!(picture_cells(terminal.backend().buffer()).is_empty());

        // Save still downloads the original file from the timeline.
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Char('s')));
        frame(&mut app, &mut terminal);
        assert!(screen(&terminal).contains("Saving phone-photo.jpg"));
        let sent: Vec<MatrixCmd> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(
            sent.iter()
                .any(|cmd| matches!(cmd, MatrixCmd::SaveFile { open: false, .. })),
            "Save must still work when inline decode was refused"
        );

        // Opening the viewer also reports "too large to show here" when full decode is refused,
        // and Save inside the viewer still works once the previous save completes.
        app.saving.clear();
        app.on_event(key(KeyCode::Char('o')));
        assert!(app.images.viewer_open());
        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: true,
            result: Err(reason.to_owned()),
        });
        frame(&mut app, &mut terminal);
        assert!(
            screen(&terminal).contains("phone-photo.jpg: too large to show here"),
            "{}",
            screen(&terminal)
        );
        app.on_event(key(KeyCode::Char('s')));
        let sent: Vec<MatrixCmd> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(
            sent.iter()
                .any(|cmd| matches!(cmd, MatrixCmd::SaveFile { open: false, .. })),
            "Save must still work from the viewer when decode was refused"
        );
    }

    #[test]
    fn browser_skips_download_for_oversized_encrypted_picture_without_thumbnail_and_allows_save() {
        use std::io::{Cursor, Read};

        use matrix_sdk::ruma::MxcUri;
        use matrix_sdk::ruma::events::room::{EncryptedFile, MediaSource};
        use matrix_sdk_base::crypto::AttachmentEncryptor;

        let encrypted = |url: &str| {
            let mut input = Cursor::new(b"x");
            let mut enc = AttachmentEncryptor::new(&mut input);
            let mut cipher = Vec::new();
            enc.read_to_end(&mut cipher).unwrap();
            let keys = enc.finish();
            MediaSource::Encrypted(Box::new(EncryptedFile::new(
                <&MxcUri>::from(url).to_owned(),
                keys.encryption_info,
                keys.hashes,
            )))
        };
        let make_encrypted = |key: &str,
                              name: &str,
                              mime: Option<&str>,
                              dims: Option<(u32, u32)>,
                              has_thumb: bool| ImageInfo {
            key: key.into(),
            source: crate::model::ImageSource::Matrix(Box::new(crate::model::MediaRef {
                full: encrypted(key),
                thumbnail: has_thumb.then(|| (encrypted(&format!("{key}-t")), Some(90_000))),
            })),
            name: name.into(),
            caption: None,
            dimensions: dims,
            size: Some(2_200_000),
            mime: mime.map(str::to_owned),
            sticker: false,
            blurhash: None,
            animated: None,
        };
        let app_on_platform = |platform: crate::platform::Platform, messages: Vec<Message>| {
            let mut app = App::demo();
            let (handle, commands) = MatrixHandle::for_test();
            app.matrix = Some(handle);
            app.sync = Some(SyncStatus::Synced);
            app.images = ImageStore::new(Graphics::halfblocks());
            app.set_platform(platform);
            app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
            app.active = 0;
            app.rooms[0].messages = messages;
            app.timeline.reached_start = true;
            let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
            frame(&mut app, &mut terminal);
            (app, terminal, commands)
        };

        // 1. Browser: encrypted >50 MP PNG without thumbnail exceeds `DecodeLimits::BROWSER_BITMAP`
        //    and skips download immediately, showing "too large to show here" inline and
        //    in the viewer, while Save still works.
        let huge = make_encrypted(
            "mxc://example.org/huge",
            "screenshot.png",
            Some("image/png"),
            Some((8000, 8000)),
            false,
        );
        let (mut app, mut terminal, mut commands) = app_on_platform(
            crate::platform::Platform::Browser,
            vec![picture("1", huge.clone())],
        );
        assert!(
            fetches(&mut commands).is_empty(),
            "browser must not download oversized encrypted PNG without thumbnail"
        );
        assert!(
            screen(&terminal).contains("screenshot.png — too large to show here"),
            "{}",
            screen(&terminal)
        );
        assert!(picture_cells(terminal.backend().buffer()).is_empty());

        // Clicking the placeholder opens the viewer showing "too large to show here"
        // without issuing any FetchImage command either.
        let row = row_of(&terminal, "too large to show here") as u16;
        app.on_event(click(40, row));
        assert!(app.images.viewer_open());
        frame(&mut app, &mut terminal);
        assert!(
            fetches(&mut commands).is_empty(),
            "opening viewer must not download oversized encrypted PNG without thumbnail"
        );
        assert!(
            screen(&terminal).contains("screenshot.png: too large to show here"),
            "{}",
            screen(&terminal)
        );

        // Save still works from the viewer AND from the timeline.
        app.on_event(key(KeyCode::Char('s')));
        let sent: Vec<MatrixCmd> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(
            sent.iter()
                .any(|cmd| matches!(cmd, MatrixCmd::SaveFile { open: false, .. })),
            "Save from viewer must still download original"
        );
        app.saving.clear();
        app.on_event(key(KeyCode::Esc));
        assert!(!app.images.viewer_open());
        app.on_event(key(KeyCode::Char('s')));
        let sent: Vec<MatrixCmd> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(
            sent.iter()
                .any(|cmd| matches!(cmd, MatrixCmd::SaveFile { open: false, .. })),
            "Save from timeline must still download original"
        );

        // 2. Browser: colossal 100 MP encrypted JPEG without thumbnail (exceeds even 1/8
        //    DCT scaling) also skips.
        let mega = make_encrypted(
            "mxc://example.org/mega",
            "mega.jpg",
            Some("image/jpeg"),
            Some((12000, 9000)),
            false,
        );
        let (_, terminal, mut commands) =
            app_on_platform(crate::platform::Platform::Browser, vec![picture("1", mega)]);
        assert!(fetches(&mut commands).is_empty());
        assert!(screen(&terminal).contains("mega.jpg — too large to show here"));

        // 3. Browser: cases that MUST still download (plain huge, encrypted 12 MP camera
        //    JPEG/PNG without thumbnail under BROWSER_BITMAP 50 MP, encrypted with sender
        //    thumb, encrypted PNG within limit, encrypted with missing dimensions).
        let cases = vec![
            remote_image("mxc://example.org/plain-huge", Some((4032, 3024))),
            make_encrypted(
                "mxc://example.org/enc-cam",
                "phone-photo.jpg",
                Some("image/jpeg"),
                Some((4032, 3024)),
                false,
            ),
            make_encrypted(
                "mxc://example.org/enc-png-12mp",
                "photo-12mp.png",
                Some("image/png"),
                Some((4032, 3024)),
                false,
            ),
            make_encrypted(
                "mxc://example.org/enc-thumb",
                "with-thumb.png",
                Some("image/png"),
                Some((4032, 3024)),
                true,
            ),
            make_encrypted(
                "mxc://example.org/enc-cap",
                "cap.png",
                Some("image/png"),
                Some((1200, 1000)),
                false,
            ),
            make_encrypted(
                "mxc://example.org/enc-none",
                "unknown.png",
                Some("image/png"),
                None,
                false,
            ),
        ];
        for info in cases {
            let name = info.name.clone();
            let (_, _, mut commands) =
                app_on_platform(crate::platform::Platform::Browser, vec![picture("1", info)]);
            assert_eq!(
                fetches(&mut commands),
                ["FetchImage(full: false)"],
                "{name} must not be skipped on Browser"
            );
        }

        // 4. Native Terminal: same huge encrypted photo without thumbnail is fetched normally.
        let (mut term_app, mut term_ui, mut term_commands) = app_on_platform(
            crate::platform::Platform::Terminal,
            vec![picture("1", huge)],
        );
        assert_eq!(
            fetches(&mut term_commands),
            ["FetchImage(full: false)"],
            "Terminal must not skip download for browser limits"
        );
        term_app.on_event(key(KeyCode::Up));
        term_app.on_event(key(KeyCode::Char('o')));
        frame(&mut term_app, &mut term_ui);
        assert_eq!(fetches(&mut term_commands), ["FetchImage(full: true)"]);
    }

    fn named_image(key: &str, name: &str) -> ImageInfo {
        let mut info = remote_image(key, Some((640, 480)));
        info.name = name.to_owned();
        info
    }

    fn media_file(key: &str, name: &str, kind: MediaKind) -> Attachment {
        Attachment {
            key: key.to_owned(),
            name: name.to_owned(),
            size: Some(4_096),
            kind,
            source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
                matrix_sdk::ruma::OwnedMxcUri::from(key),
            )),
            audio: None,
            mime: None,
            gif_loop: false,
        }
    }

    fn saved_files(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<(String, String, bool)> {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|cmd| match cmd {
                MatrixCmd::SaveFile { file, open, .. } => Some((file.key, file.name, open)),
                _ => None,
            })
            .collect()
    }

    fn count_paginates(commands: &mut UnboundedReceiver<MatrixCmd>) -> usize {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter(|cmd| match cmd {
                MatrixCmd::Paginate { .. } => true,
                MatrixCmd::InThread { command, .. } => {
                    matches!(command.as_ref(), MatrixCmd::Paginate { .. })
                }
                _ => false,
            })
            .count()
    }

    fn viewer_toast(app: &App) -> &str {
        app.toast.as_ref().map_or("", |(text, _)| text.as_str())
    }

    /// A key that stays down as a browser tells it: the press, and then that it is held. What
    /// was saved meanwhile, each file being there before the key comes again.
    fn hold(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>, code: KeyCode) -> usize {
        let mut saved = 0;
        for time in 0..6 {
            let kind = match time {
                0 => KeyEventKind::Press,
                _ => KeyEventKind::Repeat,
            };
            let plain = KeyEvent::new(code, KeyModifiers::NONE);
            app.on_event(InputEvent::Key(KeyEvent { kind, ..plain }));
            saved += saved_files(commands).len();
            app.saving.clear();
        }
        saved
    }

    #[test]
    fn a_held_key_opens_or_closes_a_picture_and_saves_it_once() {
        let messages = [("1", "p1"), ("2", "p2"), ("3", "p3")]
            .map(|(id, key)| picture(id, named_image(&format!("mxc://example.org/{key}"), key)));
        let (mut app, _terminal, mut commands) =
            app_with(Graphics::halfblocks(), messages.to_vec());
        app.download_dir = "/tmp/matrix-rat-never-written".to_owned();
        app.focus = Pane::Timeline;
        app.timeline.selected = Some(2);

        let mut hold = |app: &mut App, code| hold(app, &mut commands, code);
        assert_eq!(hold(&mut app, KeyCode::Char('s')), 1);
        assert_eq!(hold(&mut app, KeyCode::Char('O')), 1);
        assert_eq!(hold(&mut app, KeyCode::Char('o')), 0);
        assert!(app.images.viewer_open());
        assert_eq!(hold(&mut app, KeyCode::Char('s')), 1);
        assert_eq!(hold(&mut app, KeyCode::Char('O')), 1);
        // On through the pictures, as far as they go.
        hold(&mut app, KeyCode::Left);
        let shown = app.images.viewer_info().map(|info| info.name.clone());
        assert_eq!(shown.as_deref(), Some("p1"));
        hold(&mut app, KeyCode::Char('o'));
        assert!(!app.images.viewer_open());
    }

    #[test]
    fn timeline_viewer_steps_through_pictures_only_saves_current_and_esc_returns_to_chat() {
        let mut sticker_info = named_image("mxc://example.org/stick", "wave.png");
        sticker_info.sticker = true;

        let mut video = text("3", "🎞  clip.mp4");
        video.file = Some(media_file(
            "mxc://example.org/vid",
            "clip.mp4",
            MediaKind::Video,
        ));
        video.image = Some(named_image("mxc://example.org/vposter", "poster.jpg"));

        let mut doc = text("5", "📎 report.pdf");
        doc.file = Some(media_file(
            "mxc://example.org/doc",
            "report.pdf",
            MediaKind::File,
        ));

        let mut audio = text("6", "🔊 tune.ogg");
        audio.file = Some(media_file(
            "mxc://example.org/aud",
            "tune.ogg",
            MediaKind::Audio,
        ));

        let mut voice = text("7", "🎤 voice.ogg");
        voice.file = Some(media_file(
            "mxc://example.org/vox",
            "voice.ogg",
            MediaKind::Voice,
        ));

        let mut redacted = picture("8", named_image("mxc://example.org/red", "gone.png"));
        redacted.kind = MsgKind::Redacted;

        let mut undecryptable = picture("9", named_image("mxc://example.org/und", "lock.png"));
        undecryptable.kind = MsgKind::Undecryptable;

        let messages = vec![
            text("0", "hello"),
            picture("1", named_image("mxc://example.org/p1", "first.png")),
            picture("2", sticker_info),
            video,
            picture("4", named_image("mxc://example.org/p2", "second.jpg")),
            doc,
            audio,
            voice,
            redacted,
            undecryptable,
            picture("10", named_image("mxc://example.org/p3", "third.png")),
        ];
        let (mut app, mut terminal, mut commands) = app_with(Graphics::halfblocks(), messages);
        app.download_dir = "/tmp/matrix-rat-never-written".to_owned();
        let _ = fetches(&mut commands);

        // Open middle picture (index 4: "second.jpg") -> 2/3, Esc returns to chat (not gallery).
        assert!(app.open_image(4));
        assert!(app.images.viewer_open());
        assert!(app.gallery_behind.is_none());
        assert_eq!(app.timeline.selected, Some(4));
        assert_eq!(
            app.viewer_nav(),
            Some(ViewerNav {
                at: 2,
                of: 3,
                older: true,
                newer: true,
                video: false,
                from_gallery: false,
            })
        );
        frame(&mut app, &mut terminal);
        let shown = screen(&terminal);
        assert!(shown.contains("2/3 · second.jpg"), "{shown}");
        assert!(shown.contains("Esc close"), "{shown}");
        assert!(!shown.contains("Esc back"), "{shown}");
        assert!(!shown.contains("▶ Play"), "{shown}");

        // Save on second.jpg saves second.jpg.
        app.on_event(key(KeyCode::Char('s')));
        assert_eq!(
            saved_files(&mut commands),
            vec![(
                "mxc://example.org/p2".to_owned(),
                "second.jpg".to_owned(),
                false
            )]
        );

        // Left / ← steps to OLDER picture (first.png, index 1, skipping video and sticker!).
        app.on_event(key(KeyCode::Left));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p1")
        );
        assert_eq!(app.timeline.selected, Some(1));
        assert_eq!(
            app.viewer_nav(),
            Some(ViewerNav {
                at: 1,
                of: 3,
                older: false,
                newer: true,
                video: false,
                from_gallery: false,
            })
        );
        // Save on first.png saves first.png.
        app.on_event(key(KeyCode::Char('s')));
        assert_eq!(
            saved_files(&mut commands),
            vec![(
                "mxc://example.org/p1".to_owned(),
                "first.png".to_owned(),
                false
            )]
        );
        // Stepping left at the oldest picture stays and shows the boundary toast.
        app.on_event(key(KeyCode::Left));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p1")
        );
        assert_eq!(viewer_toast(&app), "No older pictures");

        // Right / → (and vim `l`, browser swipe `ShellCommand::ViewerStep(false)`) step NEWER.
        app.on_event(key(KeyCode::Char('l')));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p2")
        );
        assert_eq!(app.timeline.selected, Some(4));
        app.on_event(InputEvent::Shell(crate::input::ShellCommand::ViewerStep(
            false,
        )));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p3")
        );
        assert_eq!(app.timeline.selected, Some(10));
        assert_eq!(
            app.viewer_nav(),
            Some(ViewerNav {
                at: 3,
                of: 3,
                older: true,
                newer: false,
                video: false,
                from_gallery: false,
            })
        );
        app.on_event(key(KeyCode::Char('s')));
        assert_eq!(
            saved_files(&mut commands),
            vec![(
                "mxc://example.org/p3".to_owned(),
                "third.png".to_owned(),
                false
            )]
        );
        // Stepping right at the newest picture stays and shows the boundary toast.
        app.on_event(key(KeyCode::Right));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p3")
        );
        assert_eq!(viewer_toast(&app), "This is the newest picture");

        // On-screen side click (`‹` = older) steps back to second.jpg (index 4).
        frame(&mut app, &mut terminal);
        assert_eq!(
            app.hits.at(2, 15),
            Some(crate::ui::hit::HitId::ViewerStep(true))
        );
        assert_eq!(
            app.hits.at(77, 15),
            Some(crate::ui::hit::HitId::ViewerStep(false))
        );
        app.on_event(click(2, 15));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p2")
        );
        assert_eq!(app.timeline.selected, Some(4));

        // Privacy: Debug of App with TimelineViewer active never exposes room/event/url/filename.
        let dbg = format!("{app:?}");
        for secret in ["!a", "$ev4", "mxc://example.org/p2", "second.jpg"] {
            assert!(!dbg.contains(secret), "leaked {secret} in {dbg}");
        }

        // Esc closes viewer straight back to chat (never opens Gallery!), with last shown selected.
        app.on_event(key(KeyCode::Esc));
        assert!(!app.images.viewer_open());
        assert!(app.modal.is_none());
        assert!(app.gallery_behind.is_none());
        assert_eq!(app.timeline.selected, Some(4));

        // Opening a sticker directly opens standalone with no stepping arrows or nav.
        assert!(app.open_image(2));
        assert!(app.images.viewer_open());
        assert_eq!(app.viewer_nav(), None);
        app.on_event(key(KeyCode::Esc));
        assert!(!app.images.viewer_open());
    }

    #[test]
    fn timeline_viewer_stepping_moves_selection_for_palette_delete_and_esc() {
        let mut pic_b = picture("b", named_image("mxc://example.org/b", "older-b.png"));
        pic_b.own = true;
        let mut pic_a = picture("a", named_image("mxc://example.org/a", "newer-a.png"));
        pic_a.own = true;
        let (mut app, _terminal, mut commands) =
            app_with(Graphics::halfblocks(), vec![pic_b, pic_a]);
        let _ = fetches(&mut commands);

        // Open newer picture A (index 1), then step left to older picture B (index 0).
        assert!(app.open_image(1));
        assert_eq!(app.timeline.selected, Some(1));
        app.on_event(key(KeyCode::Left));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/b")
        );
        assert_eq!(app.timeline.selected, Some(0));
        // Intermediate steps do not scroll the hidden timeline; Esc reveals once.
        assert!(!app.timeline.reveal_selected);

        // Esc returns straight to the chat with B (not A!) selected and revealed.
        app.on_event(key(KeyCode::Esc));
        assert!(!app.images.viewer_open());
        assert_eq!(app.timeline.selected, Some(0));
        assert!(app.timeline.reveal_selected);

        // Re-open A, step via swipe to B, open Command Palette, pick "Delete message":
        // MatrixCmd::Redact MUST target B (`$evb`), NEVER A (`$eva`)!
        assert!(app.open_image(1));
        app.on_event(InputEvent::Shell(crate::input::ShellCommand::ViewerStep(
            true,
        )));
        assert_eq!(app.timeline.selected, Some(0));
        app.perform(crate::action::Action::OpenPalette);
        assert!(matches!(app.modal, Some(crate::modal::Modal::Palette(_))));
        for ch in "delete message".chars() {
            app.on_event(key(KeyCode::Char(ch)));
        }
        app.on_event(key(KeyCode::Enter));
        let redacted: Vec<ItemRef> = std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|cmd| match cmd {
                MatrixCmd::Redact { item, .. } => Some(item),
                _ => None,
            })
            .collect();
        assert_eq!(redacted, vec![ItemRef::Event("$evb".to_owned())]);
    }

    #[test]
    fn timeline_viewer_inside_thread_steps_only_through_that_threads_pictures() {
        let (mut app, mut terminal, mut commands) = app_with(
            Graphics::halfblocks(),
            vec![
                picture("r1", named_image("mxc://example.org/room1", "room-old.png")),
                text("root", "thread starter"),
                picture("r2", named_image("mxc://example.org/room2", "room-new.png")),
            ],
        );
        // Open thread on message 1 ("$evroot").
        app.open_thread(1);
        assert!(app.thread_open());
        let generation = app.generation;
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![
                text("root", "thread starter"),
                picture("t1", named_image("mxc://example.org/th1", "thread-1.png")),
                {
                    let mut v = text("tv", "🎞  thread-clip.mp4");
                    v.file = Some(media_file(
                        "mxc://example.org/thvid",
                        "thread-clip.mp4",
                        MediaKind::Video,
                    ));
                    v
                },
                picture("t2", named_image("mxc://example.org/th2", "thread-2.png")),
            ],
            reached_start: true,
            detached: None,
        });
        let _ = fetches(&mut commands);

        // Open newest thread picture (index 3: thread-2.png).
        assert!(app.open_image(3));
        assert_eq!(app.timeline.selected, Some(3));
        assert_eq!(
            app.viewer_nav(),
            Some(ViewerNav {
                at: 2,
                of: 2,
                older: true,
                newer: false,
                video: false,
                from_gallery: false,
            })
        );
        // Step older -> thread-1.png (index 1, skipping thread video).
        app.on_event(key(KeyCode::Left));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/th1")
        );
        assert_eq!(app.timeline.selected, Some(1));
        // Another Left stays at thread-1.png — NEVER jumps into main room's room-old.png!
        app.on_event(key(KeyCode::Left));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/th1")
        );
        assert_eq!(viewer_toast(&app), "No older pictures");

        // Step newer -> thread-2.png; another Right NEVER jumps to room-new.png!
        app.on_event(key(KeyCode::Right));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/th2")
        );
        assert_eq!(app.timeline.selected, Some(3));
        app.on_event(key(KeyCode::Right));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/th2")
        );
        assert_eq!(viewer_toast(&app), "This is the newest picture");
        frame(&mut app, &mut terminal);
        assert!(screen(&terminal).contains("2/2 · thread-2.png"));

        // Step back to thread-1.png, then Esc returns straight to the open thread with
        // thread-1.png (index 1) selected!
        app.on_event(key(KeyCode::Left));
        app.on_event(key(KeyCode::Esc));
        assert!(!app.images.viewer_open());
        assert!(app.thread_open());
        assert!(app.modal.is_none());
        assert_eq!(app.timeline.selected, Some(1));
    }

    #[test]
    fn timeline_viewer_handles_live_updates_redaction_edits_and_room_switch_safely() {
        let (mut app, _terminal, _commands) = app_with(
            Graphics::halfblocks(),
            vec![
                picture("p1", named_image("mxc://example.org/p1", "one.png")),
                picture("p2", named_image("mxc://example.org/p2", "two.png")),
            ],
        );
        app.rooms.push(Room::new("!b", "Beta", RoomKind::Room));
        let generation = app.generation;

        assert!(app.open_image(1));
        assert_eq!(
            app.viewer_nav().map(|n| (n.at, n.of, n.newer)),
            Some((2, 2, false))
        );

        // 1. New picture arrives while viewer is open -> counter grows and → becomes enabled.
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![
                picture("p1", named_image("mxc://example.org/p1", "one.png")),
                picture("p2", named_image("mxc://example.org/p2", "two.png")),
                picture("p3", named_image("mxc://example.org/p3", "three.png")),
            ],
            reached_start: true,
            detached: None,
        });
        assert_eq!(
            app.viewer_nav().map(|n| (n.at, n.of, n.newer)),
            Some((2, 3, true))
        );
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p2")
        );

        // 2. Current picture is edited in-place -> viewer reloads with updated media/name.
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![
                picture("p1", named_image("mxc://example.org/p1", "one.png")),
                picture(
                    "p2",
                    named_image("mxc://example.org/p2-v2", "two-edited.png"),
                ),
                picture("p3", named_image("mxc://example.org/p3", "three.png")),
            ],
            reached_start: true,
            detached: None,
        });
        assert_eq!(
            app.images
                .viewer_info()
                .map(|i| (i.key.as_str(), i.name.as_str())),
            Some(("mxc://example.org/p2-v2", "two-edited.png"))
        );

        // 3. Current picture (p2) is redacted in place -> moves cleanly to older neighbor (p1)
        //    and moves timeline selection to p1 (index 0) with toast.
        let mut redacted_p2 = text("p2", "Message deleted");
        redacted_p2.kind = MsgKind::Redacted;
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![
                picture("p1", named_image("mxc://example.org/p1", "one.png")),
                redacted_p2.clone(),
                picture("p3", named_image("mxc://example.org/p3", "three.png")),
            ],
            reached_start: true,
            detached: None,
        });
        assert!(app.images.viewer_open());
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p1")
        );
        assert_eq!(app.timeline.selected, Some(0));
        assert_eq!(app.viewer_nav().map(|n| (n.at, n.of)), Some((1, 2)));
        assert_eq!(viewer_toast(&app), "That message was deleted or changed");

        // 4. Oldest picture (p1) is redacted in place -> moves to newer neighbor (p3, index 2);
        //    now 1 picture left at room start (no nav arrows).
        let mut redacted_p1 = text("p1", "Message deleted");
        redacted_p1.kind = MsgKind::Redacted;
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![
                redacted_p1.clone(),
                redacted_p2.clone(),
                picture("p3", named_image("mxc://example.org/p3", "three.png")),
            ],
            reached_start: true,
            detached: None,
        });
        assert!(app.images.viewer_open());
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p3")
        );
        assert_eq!(app.timeline.selected, Some(2));
        assert_eq!(app.viewer_nav(), None);

        // 5. Last picture (p3) is redacted in place -> viewer closes cleanly with toast.
        let mut redacted_p3 = text("p3", "Message deleted");
        redacted_p3.kind = MsgKind::Redacted;
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![redacted_p1, redacted_p2, redacted_p3],
            reached_start: true,
            detached: None,
        });
        assert!(!app.images.viewer_open());
        assert_eq!(viewer_toast(&app), "That message was deleted or changed");

        // 6. Switching rooms while timeline viewer is open closes it cleanly.
        app.rooms[0].messages = vec![
            picture("p1", named_image("mxc://example.org/p1", "one.png")),
            picture("p2", named_image("mxc://example.org/p2", "two.png")),
        ];
        assert!(app.open_image(0));
        assert!(app.images.viewer_open());
        app.open_room(1);
        assert!(!app.images.viewer_open());
        assert!(app.timeline_viewer.is_none());
    }

    #[test]
    fn timeline_viewer_pages_back_on_demand_at_oldest_loaded_picture_and_stops_at_start() {
        let (mut app, mut terminal, mut commands) = app_with(
            Graphics::halfblocks(),
            vec![
                picture("p2", named_image("mxc://example.org/p2", "second.png")),
                picture("p3", named_image("mxc://example.org/p3", "third.png")),
            ],
        );
        app.timeline.reached_start = false;
        let generation = app.generation;
        let _ = count_paginates(&mut commands);

        // Open oldest currently loaded picture (p2, index 0): `‹` stays LIVE while !reached_start!
        assert!(app.open_image(0));
        assert_eq!(
            app.viewer_nav(),
            Some(ViewerNav {
                at: 1,
                of: 2,
                older: true,
                newer: true,
                video: false,
                from_gallery: false,
            })
        );

        // Pressing `←` at oldest loaded picture asks worker for older history and shows looking state.
        app.on_event(key(KeyCode::Left));
        assert_eq!(count_paginates(&mut commands), 1);
        assert!(app.viewer_loading_older());
        assert_eq!(viewer_toast(&app), VIEWER_LOOKING);
        frame(&mut app, &mut terminal);
        assert!(screen(&terminal).contains(VIEWER_LOOKING));
        // Even after the toast expires, the ongoing pagination keeps showing the notice.
        app.toast = None;
        frame(&mut app, &mut terminal);
        assert!(screen(&terminal).contains(VIEWER_LOOKING));

        // Round 1 brings only text -> viewer automatically digs another page!
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![
                text("t0", "chat only"),
                picture("p2", named_image("mxc://example.org/p2", "second.png")),
                picture("p3", named_image("mxc://example.org/p3", "third.png")),
            ],
            reached_start: false,
            detached: None,
        });
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: false,
        });
        assert_eq!(count_paginates(&mut commands), 1);
        assert!(app.viewer_loading_older());

        // Round 2 brings an older picture (p1) -> viewer steps straight into p1, moves selection
        // to p1 (index 0), and clears the loading state!
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![
                picture("p1", named_image("mxc://example.org/p1", "first.png")),
                text("t0", "chat only"),
                picture("p2", named_image("mxc://example.org/p2", "second.png")),
                picture("p3", named_image("mxc://example.org/p3", "third.png")),
            ],
            reached_start: false,
            detached: None,
        });
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: false,
        });
        assert_eq!(count_paginates(&mut commands), 0);
        assert!(!app.viewer_loading_older());
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p1")
        );
        assert_eq!(app.timeline.selected, Some(0));
        assert_eq!(
            app.viewer_nav().map(|n| (n.at, n.of, n.older)),
            Some((1, 3, true))
        );

        // Exhausting MAX_VIEWER_DIG text-only pages pauses digging without looping forever.
        app.on_event(key(KeyCode::Left));
        assert_eq!(count_paginates(&mut commands), 1);
        for round in 1..MAX_VIEWER_DIG {
            app.on_matrix(MatrixEvent::Paginated {
                generation,
                reached_start: false,
            });
            assert_eq!(
                count_paginates(&mut commands),
                1,
                "expected paginate on round {round}"
            );
            assert!(app.viewer_loading_older());
        }
        // Final round completes with no picture found -> pauses with clear hint.
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: false,
        });
        assert_eq!(count_paginates(&mut commands), 0);
        assert!(!app.viewer_loading_older());
        assert_eq!(viewer_toast(&app), VIEWER_DIG_PAUSED);

        // Pressing `←` again digs again; when room start is reached -> "No older pictures" and ‹ greys!
        app.on_event(key(KeyCode::Left));
        assert_eq!(count_paginates(&mut commands), 1);
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: true,
        });
        assert!(!app.viewer_loading_older());
        assert_eq!(viewer_toast(&app), VIEWER_NO_OLDER);
        assert_eq!(
            app.viewer_nav().map(|n| (n.at, n.of, n.older, n.newer)),
            Some((1, 3, false, true))
        );
    }

    #[test]
    fn timeline_viewer_with_single_loaded_picture_pages_back_and_reports_ends() {
        let (mut app, mut terminal, mut commands) = app_with(
            Graphics::halfblocks(),
            vec![picture(
                "only",
                named_image("mxc://example.org/only", "solo.png"),
            )],
        );
        app.timeline.reached_start = false;
        let generation = app.generation;
        let _ = count_paginates(&mut commands);

        // Only 1 picture loaded, but !reached_start -> `‹` is live and swipe/keys try paging back!
        assert!(app.open_image(0));
        assert_eq!(
            app.viewer_nav(),
            Some(ViewerNav {
                at: 1,
                of: 1,
                older: true,
                newer: false,
                video: false,
                from_gallery: false,
            })
        );
        app.on_event(InputEvent::Shell(crate::input::ShellCommand::ViewerStep(
            true,
        )));
        assert_eq!(count_paginates(&mut commands), 1);
        assert!(app.viewer_loading_older());
        assert_eq!(viewer_toast(&app), VIEWER_LOOKING);

        // If room start is reached with no older picture -> says "No older pictures" and hides arrows.
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: true,
        });
        assert!(!app.viewer_loading_older());
        assert_eq!(viewer_toast(&app), VIEWER_NO_OLDER);
        assert_eq!(app.viewer_nav(), None);
        frame(&mut app, &mut terminal);
        assert!(screen(&terminal).contains("solo.png"));

        // Keys and swipe still report clear end toasts even with 1 picture at room start.
        app.toast = None;
        app.on_event(key(KeyCode::Left));
        assert_eq!(viewer_toast(&app), VIEWER_NO_OLDER);
        app.on_event(key(KeyCode::Right));
        assert_eq!(viewer_toast(&app), VIEWER_NO_NEWER);

        // Detached timeline (`!reached_end`) reports "in the loaded messages" on newest end.
        app.timeline.detached = true;
        app.timeline.reached_end = false;
        app.on_event(key(KeyCode::Right));
        assert_eq!(viewer_toast(&app), VIEWER_NO_NEWER_LOADED);

        // When 1 loaded picture pages back and DOES find an older picture, it steps straight into it!
        app.timeline.detached = false;
        app.timeline.reached_start = false;
        app.on_event(key(KeyCode::Left));
        assert_eq!(count_paginates(&mut commands), 1);
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![
                picture(
                    "earlier",
                    named_image("mxc://example.org/earlier", "old.png"),
                ),
                picture("only", named_image("mxc://example.org/only", "solo.png")),
            ],
            reached_start: true,
            detached: None,
        });
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: true,
        });
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/earlier")
        );
        assert_eq!(app.timeline.selected, Some(0));
        assert_eq!(app.viewer_nav().map(|n| (n.at, n.of)), Some((1, 2)));

        // Stepping away clears the detached-newest end toast.
        app.on_event(key(KeyCode::Right));
        app.timeline.detached = true;
        app.timeline.reached_end = false;
        app.on_event(key(KeyCode::Right));
        assert_eq!(viewer_toast(&app), VIEWER_NO_NEWER_LOADED);
        app.on_event(key(KeyCode::Left));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/earlier")
        );
        assert_eq!(viewer_toast(&app), "");
    }

    #[test]
    fn timeline_viewer_survives_timeline_reset_without_false_deletion() {
        let mut p1 = picture("p1", named_image("mxc://example.org/p1", "one.png"));
        p1.sent_at = Some(1_000);
        let mut p2 = picture("p2", named_image("mxc://example.org/p2", "two.png"));
        p2.sent_at = Some(2_000);
        let mut p3 = picture("p3", named_image("mxc://example.org/p3", "three.png"));
        p3.sent_at = Some(3_000);
        let mut p4 = picture("p4", named_image("mxc://example.org/p4", "four.png"));
        p4.sent_at = Some(4_000);
        p4.own = true;

        let (mut app, _terminal, mut commands) = app_with(
            Graphics::halfblocks(),
            vec![p1.clone(), p2.clone(), p3.clone()],
        );
        app.download_dir = "/tmp/matrix-rat-never-written".to_owned();
        let generation = app.generation;
        let _ = fetches(&mut commands);

        assert!(app.open_image(1));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p2")
        );

        // Gappy sync (`TimelineReset` + only newer messages [p3, p4]): p2 is NOT deleted!
        app.on_matrix(MatrixEvent::TimelineReset {
            room_id: "!a".into(),
            generation,
        });
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![p3.clone(), p4.clone()],
            reached_start: false,
            detached: None,
        });
        assert!(app.images.viewer_open());
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p2")
        );
        assert_eq!(
            viewer_toast(&app),
            "",
            "reset must NOT emit a deletion toast"
        );
        assert_eq!(app.viewer_nav(), None);

        // Save still downloads p2's exact attachment!
        app.on_event(key(KeyCode::Char('s')));
        assert_eq!(
            saved_files(&mut commands),
            vec![(
                "mxc://example.org/p2".to_owned(),
                "two.png".to_owned(),
                false
            )]
        );
        // Palette disables timeline message actions (cannot accidentally delete p4!), while
        // keeping `viewer_saves` enabled for p2.
        let ctx = app.palette_context();
        assert!(!ctx.selection.has_selection);
        assert!(ctx.viewer_saves);

        // Stepping right picks the next newer picture by `sent_at` (p3 at 3000, NOT stale index!).
        app.on_event(key(KeyCode::Right));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p3")
        );
        assert_eq!(app.timeline.selected, Some(0));
        assert_eq!(app.viewer_nav().map(|n| (n.at, n.of)), Some((1, 2)));

        // Re-test detached stepping left: open p2, reset to [p3, p4], press ← -> paginates back
        // and steps to p1 once history reloads!
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![p1.clone(), p2.clone(), p3.clone(), p4.clone()],
            reached_start: false,
            detached: None,
        });
        assert!(app.open_image(1));
        app.on_matrix(MatrixEvent::TimelineReset {
            room_id: "!a".into(),
            generation,
        });
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![p3.clone(), p4.clone()],
            reached_start: false,
            detached: None,
        });
        let _ = count_paginates(&mut commands);
        app.on_event(key(KeyCode::Left));
        assert_eq!(count_paginates(&mut commands), 1);
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![p1, p2, p3, p4],
            reached_start: true,
            detached: None,
        });
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: true,
        });
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p1")
        );
        assert_eq!(app.timeline.selected, Some(0));
    }

    #[test]
    fn viewer_step_shell_command_ignored_when_help_or_palette_covers_viewer() {
        let (mut app, _terminal, _commands) = app_with(
            Graphics::halfblocks(),
            vec![
                picture("p1", named_image("mxc://example.org/p1", "one.png")),
                picture("p2", named_image("mxc://example.org/p2", "two.png")),
            ],
        );
        assert!(app.open_image(1));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p2")
        );

        // Help (F1) covers viewer -> ShellCommand::ViewerStep does nothing!
        app.on_event(key(KeyCode::F(1)));
        assert!(app.help_open);
        assert!(!app.viewer_interactive());
        app.on_event(InputEvent::Shell(crate::input::ShellCommand::ViewerStep(
            true,
        )));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p2")
        );
        app.on_event(key(KeyCode::Esc));
        assert!(!app.help_open);

        // Command Palette (Ctrl-P) covers viewer -> ShellCommand::ViewerStep does nothing!
        app.perform(crate::action::Action::OpenPalette);
        assert!(app.modal.is_some());
        assert!(!app.viewer_interactive());
        app.on_event(InputEvent::Shell(crate::input::ShellCommand::ViewerStep(
            true,
        )));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p2")
        );
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());

        // Once uncovered, ShellCommand::ViewerStep steps cleanly to p1!
        assert!(app.viewer_interactive());
        app.on_event(InputEvent::Shell(crate::input::ShellCommand::ViewerStep(
            true,
        )));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p1")
        );
    }

    fn take_redacts(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<ItemRef> {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|cmd| match cmd {
                MatrixCmd::Redact { item, .. } => Some(item),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn palette_freezes_target_and_holds_automatic_steps_under_popups() {
        let mut p1 = picture("p1", named_image("mxc://example.org/p1", "one.png"));
        p1.own = true;
        let mut p2 = picture("p2", named_image("mxc://example.org/p2", "two.png"));
        p2.own = true;
        let p3 = picture("p3", named_image("mxc://example.org/p3", "three.png"));

        // (a) Dig completes while Command Palette is open over own p2: viewer must NOT
        //     auto-step to own p1 under the palette, and Delete MUST target $evp2, NEVER $evp1!
        let (mut app, _terminal, mut commands) =
            app_with(Graphics::halfblocks(), vec![p2.clone(), p3.clone()]);
        app.timeline.reached_start = false;
        let generation = app.generation;
        assert!(app.open_image(0));
        let _ = count_paginates(&mut commands);

        app.on_event(key(KeyCode::Left));
        assert_eq!(count_paginates(&mut commands), 1);
        assert!(app.viewer_loading_older());

        app.perform(crate::action::Action::OpenPalette);
        assert!(matches!(app.modal, Some(crate::modal::Modal::Palette(_))));

        // Older page arrives with own p1 while palette is open.
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![p1.clone(), p2.clone(), p3.clone()],
            reached_start: false,
            detached: None,
        });
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: false,
        });
        // Viewer stayed on p2 (held under palette), selection stayed on p2 (index 1).
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p2")
        );
        assert_eq!(app.timeline.selected, Some(1));

        for ch in "delete message".chars() {
            app.on_event(key(KeyCode::Char(ch)));
        }
        app.on_event(key(KeyCode::Enter));
        assert_eq!(
            take_redacts(&mut commands),
            vec![ItemRef::Event("$evp2".to_owned())],
            "Delete must target the captured p2, never p1!"
        );

        // (b) Moderator redacts p2 in place while palette is open: fallback is held under
        //     the palette, and running Delete is REFUSED with the "changed" toast (never
        //     deletes p1!). Once the palette closes, fallback runs and preserves the toast.
        let (mut app, _terminal, mut commands) = app_with(
            Graphics::halfblocks(),
            vec![p1.clone(), p2.clone(), p3.clone()],
        );
        let generation = app.generation;
        assert!(app.open_image(1));
        app.perform(crate::action::Action::OpenPalette);
        let mut redacted_p2 = text("p2", "Message deleted");
        redacted_p2.kind = MsgKind::Redacted;
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![p1.clone(), redacted_p2, p3.clone()],
            reached_start: true,
            detached: None,
        });
        // Held while palette is open!
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p2")
        );
        for ch in "delete message".chars() {
            app.on_event(key(KeyCode::Char(ch)));
        }
        app.on_event(key(KeyCode::Enter));
        assert!(
            take_redacts(&mut commands).is_empty(),
            "Delete on a message redacted under palette must be refused, never hit p1!"
        );
        assert_eq!(viewer_toast(&app), PALETTE_MESSAGE_CHANGED);
        // Once palette closed, fallback ran cleanly to p1.
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p1")
        );

        // (c) Closing palette with Esc after a dig arrived resumes the deferred step to p1!
        let (mut app, _terminal, mut commands) =
            app_with(Graphics::halfblocks(), vec![p2.clone(), p3.clone()]);
        app.timeline.reached_start = false;
        let generation = app.generation;
        assert!(app.open_image(0));
        let _ = count_paginates(&mut commands);
        app.on_event(key(KeyCode::Left));
        app.perform(crate::action::Action::OpenPalette);
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![p1, p2, p3],
            reached_start: true,
            detached: None,
        });
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: true,
        });
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p2")
        );
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p1")
        );
        assert_eq!(app.timeline.selected, Some(0));
    }

    fn run_palette_action(app: &mut App, action: crate::action::Action) {
        let idx = match &app.modal {
            Some(crate::modal::Modal::Palette(palette)) => palette
                .filtered
                .iter()
                .position(|&entry_idx| {
                    palette.entries[entry_idx].target == crate::palette::Target::Action(action)
                })
                .expect("action present in palette"),
            _ => panic!("palette not open"),
        };
        if let Some(crate::modal::Modal::Palette(palette)) = &mut app.modal {
            palette.place.selected = idx;
        }
        app.after_a_pause();
        app.on_event(key(KeyCode::Enter));
    }

    #[test]
    fn palette_distinguishes_gone_changed_missing_target_and_redacted_viewer_save() {
        let mut p1 = picture("p1", named_image("mxc://example.org/p1", "one.png"));
        p1.own = true;
        let mut p2 = picture("p2", named_image("mxc://example.org/p2", "two.png"));
        p2.own = true;
        let mut p3 = picture("p3", named_image("mxc://example.org/p3", "three.png"));
        p3.own = true;

        // (a) Message vanishes (reset drops p2 outside the loaded window) while palette is
        //     open: Delete refuses with "no longer available", Save still works on p2's
        //     cached attachment, and the refusal flag does NOT leak to a later redaction.
        let (mut app, _terminal, mut commands) = app_with(
            Graphics::halfblocks(),
            vec![p1.clone(), p2.clone(), p3.clone()],
        );
        let generation = app.generation;
        assert!(app.open_image(1));
        app.perform(crate::action::Action::OpenPalette);
        app.on_matrix(MatrixEvent::TimelineReset {
            room_id: "!a".into(),
            generation,
        });
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![p3.clone()],
            reached_start: false,
            detached: None,
        });
        run_palette_action(&mut app, crate::action::Action::Delete);
        assert!(take_redacts(&mut commands).is_empty());
        assert_eq!(viewer_toast(&app), PALETTE_MESSAGE_GONE);

        // Save over the still-shown detached p2 continues to work after a reset.
        app.perform(crate::action::Action::OpenPalette);
        run_palette_action(&mut app, crate::action::Action::Save);
        let saved: Vec<String> = std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|cmd| match cmd {
                MatrixCmd::SaveFile { file, .. } => Some(file.name),
                _ => None,
            })
            .collect();
        assert_eq!(saved, vec!["two.png"]);

        // Later when p2 comes back and gets redacted, the earlier refusal flag was already
        // consumed so the real "deleted or changed" toast is shown normally.
        let mut redacted_p2 = text("p2", "Message deleted");
        redacted_p2.kind = MsgKind::Redacted;
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![p1.clone(), redacted_p2.clone(), p3.clone()],
            reached_start: true,
            detached: None,
        });
        assert_eq!(viewer_toast(&app), VIEWER_DELETED);

        // (b) Save from the palette over a timeline picture redacted in place under the
        //     palette is refused with the "changed" toast and emits zero SaveFile commands.
        let (mut app, _terminal, mut commands) = app_with(
            Graphics::halfblocks(),
            vec![p1.clone(), p2.clone(), p3.clone()],
        );
        let generation = app.generation;
        assert!(app.open_image(1));
        app.perform(crate::action::Action::OpenPalette);
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![p1.clone(), redacted_p2, p3.clone()],
            reached_start: true,
            detached: None,
        });
        run_palette_action(&mut app, crate::action::Action::Save);
        let saves: usize = std::iter::from_fn(|| commands.try_recv().ok())
            .filter(|cmd| matches!(cmd, MatrixCmd::SaveFile { .. }))
            .count();
        assert_eq!(saves, 0, "redacted picture must not be saved via palette");
        assert_eq!(viewer_toast(&app), PALETTE_MESSAGE_CHANGED);
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p1")
        );

        // (c) Message still present whose send state changed (Sending echo -> Sent event
        //     with same id) or kind changed (Undecryptable -> Text) reports "changed",
        //     not "no longer available".
        let mut sending = text("echo", "still sending");
        sending.own = true;
        sending.state = SendState::Sending;
        sending.item = Some(ItemRef::Transaction("local-echo".to_owned()));
        let mut undecrypt = text("enc", "Unable to decrypt");
        undecrypt.kind = MsgKind::Undecryptable;
        let (mut app, _terminal, _commands) =
            app_with(Graphics::halfblocks(), vec![sending, undecrypt]);
        let generation = app.generation;
        app.focus = Pane::Timeline;
        app.timeline.selected = Some(0);
        app.perform(crate::action::Action::OpenPalette);
        let mut sent = text("echo", "still sending");
        sent.own = true;
        sent.state = SendState::Sent;
        sent.item = Some(ItemRef::Event("$ev-echo".to_owned()));
        let decrypted = text("enc", "hello decrypted");
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![sent, decrypted],
            reached_start: true,
            detached: None,
        });
        run_palette_action(&mut app, crate::action::Action::Copy);
        assert_eq!(viewer_toast(&app), PALETTE_MESSAGE_CHANGED);

        // Undecryptable -> Text under the palette also says "changed".
        let mut undecrypt2 = text("enc2", "Unable to decrypt");
        undecrypt2.kind = MsgKind::Undecryptable;
        let (mut app, _terminal, _commands) = app_with(Graphics::halfblocks(), vec![undecrypt2]);
        let generation = app.generation;
        app.focus = Pane::Timeline;
        app.timeline.selected = Some(0);
        app.perform(crate::action::Action::OpenPalette);
        let decrypted2 = text("enc2", "plaintext now");
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![decrypted2],
            reached_start: true,
            detached: None,
        });
        run_palette_action(&mut app, crate::action::Action::MessageDetails);
        assert_eq!(viewer_toast(&app), PALETTE_MESSAGE_CHANGED);
        assert!(app.modal.is_none());

        // (d) Any message-targeting action with no captured target (`message_target == None`)
        //     is refused with "no longer available", never falling through to timeline.selected.
        let (mut app, _terminal, mut commands) = app_with(Graphics::halfblocks(), vec![p1.clone()]);
        app.focus = Pane::Timeline;
        app.timeline.selected = Some(0);
        app.perform(crate::action::Action::OpenPalette);
        if let Some(crate::modal::Modal::Palette(palette)) = &mut app.modal {
            palette.message_target = None;
        }
        run_palette_action(&mut app, crate::action::Action::Delete);
        assert!(take_redacts(&mut commands).is_empty());
        assert_eq!(viewer_toast(&app), PALETTE_MESSAGE_GONE);

        // ContextMenu while timeline is focused is also message-targeting and refused when
        // no target was captured (does not open a message menu on the raw selection).
        app.perform(crate::action::Action::OpenPalette);
        if let Some(crate::modal::Modal::Palette(palette)) = &mut app.modal {
            palette.message_target = None;
        }
        run_palette_action(&mut app, crate::action::Action::ContextMenu);
        assert!(app.modal.is_none());
        assert_eq!(viewer_toast(&app), PALETTE_MESSAGE_GONE);
        let _ = &mut commands;
    }

    #[test]
    fn palette_refusal_flag_does_not_suppress_later_redaction_toast() {
        let mut p1 = picture("p1", named_image("mxc://example.org/p1", "one.png"));
        p1.own = true;
        let mut p2 = picture("p2", named_image("mxc://example.org/p2", "two.png"));
        p2.own = true;
        let p3 = picture("p3", named_image("mxc://example.org/p3", "three.png"));

        let (mut app, _terminal, mut commands) = app_with(
            Graphics::halfblocks(),
            vec![p1.clone(), p2.clone(), p3.clone()],
        );
        let generation = app.generation;
        assert!(app.open_image(1));
        app.perform(crate::action::Action::OpenPalette);

        // Reset drops p2 outside the loaded window (it stays shown as a picture), then
        // Delete refuses with PALETTE_MESSAGE_GONE while leaving that toast on screen.
        app.on_matrix(MatrixEvent::TimelineReset {
            room_id: "!a".into(),
            generation,
        });
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![p3.clone()],
            reached_start: false,
            detached: None,
        });
        run_palette_action(&mut app, crate::action::Action::Delete);
        assert!(take_redacts(&mut commands).is_empty());
        assert_eq!(viewer_toast(&app), PALETTE_MESSAGE_GONE);

        // Immediately deliver a redaction Timeline with no intermediate toast: because the
        // one-shot refusal flag was already consumed when the palette closed, the real
        // redaction fallback MUST replace the old refusal toast with VIEWER_DELETED.
        let mut redacted_p2 = text("p2", "Message deleted");
        redacted_p2.kind = MsgKind::Redacted;
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![p1, redacted_p2, p3],
            reached_start: true,
            detached: None,
        });
        assert_eq!(viewer_toast(&app), VIEWER_DELETED);
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p1")
        );
    }

    #[test]
    fn reset_refill_and_empty_dig_restore_selection_invariant() {
        let mut p1 = picture("p1", named_image("mxc://example.org/p1", "one.png"));
        p1.sent_at = Some(1_000);
        let mut p2 = picture("p2", named_image("mxc://example.org/p2", "two.png"));
        p2.sent_at = Some(2_000);
        p2.own = true;
        let mut p3 = picture("p3", named_image("mxc://example.org/p3", "three.png"));
        p3.sent_at = Some(3_000);
        let mut p4 = picture("p4", named_image("mxc://example.org/p4", "four.png"));
        p4.sent_at = Some(4_000);
        p4.own = true;

        // (a) Open own p2, reset to [p3, own p4] (selection shifts to p4), then refill
        //     [p1, p2, p3, p4] with no user step: selection MUST return to p2 (index 1)
        //     and palette Delete MUST redact $evp2, never $evp4!
        let (mut app, _terminal, mut commands) = app_with(
            Graphics::halfblocks(),
            vec![p1.clone(), p2.clone(), p3.clone()],
        );
        let generation = app.generation;
        assert!(app.open_image(1));
        app.on_matrix(MatrixEvent::TimelineReset {
            room_id: "!a".into(),
            generation,
        });
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![p3.clone(), p4.clone()],
            reached_start: false,
            detached: None,
        });
        // While detached, selection moved to p4 (index 1), so palette greys message actions.
        assert_eq!(app.timeline.selected, Some(1));
        assert!(!app.palette_context().selection.has_selection);

        // Refill restores p2 into the timeline without any key pressed.
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![p1.clone(), p2.clone(), p3.clone(), p4.clone()],
            reached_start: true,
            detached: None,
        });
        assert_eq!(app.timeline.selected, Some(1));
        assert!(app.palette_context().selection.has_selection);
        app.perform(crate::action::Action::OpenPalette);
        for ch in "delete message".chars() {
            app.on_event(key(KeyCode::Char(ch)));
        }
        app.on_event(key(KeyCode::Enter));
        assert_eq!(
            take_redacts(&mut commands),
            vec![ItemRef::Event("$evp2".to_owned())]
        );

        // (b) Reset to [p3, own p4], then `←` dig brings back [p2, p3, p4] at room start
        //     (no older picture than p2): selection MUST return to p2 (index 0), not p4!
        let (mut app, _terminal, mut commands) =
            app_with(Graphics::halfblocks(), vec![p2.clone(), p3.clone()]);
        let generation = app.generation;
        assert!(app.open_image(0));
        app.on_matrix(MatrixEvent::TimelineReset {
            room_id: "!a".into(),
            generation,
        });
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![p3.clone(), p4.clone()],
            reached_start: false,
            detached: None,
        });
        let _ = count_paginates(&mut commands);
        app.on_event(key(KeyCode::Left));
        assert_eq!(count_paginates(&mut commands), 1);
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![p2, p3, p4],
            reached_start: true,
            detached: None,
        });
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: true,
        });
        assert_eq!(app.timeline.selected, Some(0));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p2")
        );
        // Even if selection were hypothetically forced elsewhere, palette_context refuses it.
        app.timeline.selected = Some(2);
        assert!(!app.palette_context().selection.has_selection);
    }

    #[test]
    fn thread_root_standin_digs_before_crossing_gap_in_both_directions() {
        let root_pic = picture("root", named_image("mxc://example.org/root", "root.png"));
        let r_first = picture(
            "rfirst",
            named_image("mxc://example.org/rfirst", "reply-first.png"),
        );
        let r0 = picture("r0", named_image("mxc://example.org/r0", "reply0.png"));
        let r1 = picture("r1", named_image("mxc://example.org/r1", "reply1.png"));
        let r2 = picture("r2", named_image("mxc://example.org/r2", "reply2.png"));

        let count_in_thread_paginates = |commands: &mut UnboundedReceiver<MatrixCmd>| -> usize {
            std::iter::from_fn(|| commands.try_recv().ok())
                .filter(|cmd| {
                    matches!(
                        cmd,
                        MatrixCmd::InThread { root, command }
                            if root == "$evroot"
                                && matches!(command.as_ref(), MatrixCmd::Paginate { .. })
                    )
                })
                .count()
        };

        // (a) Stepping `←` from oldest loaded reply digs via InThread(Paginate) before
        //     crossing the unbridged stand-in gap, while counting the stand-in consistently.
        let (mut app, _terminal, mut commands) =
            app_with(Graphics::halfblocks(), vec![root_pic.clone()]);
        app.open_thread(0);
        assert!(app.thread_open());
        let generation = app.generation;
        let _ = count_in_thread_paginates(&mut commands);

        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![r1.clone(), r2.clone()],
            reached_start: false,
            detached: None,
        });
        assert_eq!(app.messages().len(), 3);
        assert_eq!(app.messages()[0].id, "thread-root");

        // Open oldest loaded reply r1 (index 1): counter includes stand-in (2/3).
        assert!(app.open_image(1));
        assert_eq!(
            app.viewer_nav(),
            Some(ViewerNav {
                at: 2,
                of: 3,
                older: true,
                newer: true,
                video: false,
                from_gallery: false,
            })
        );

        app.on_event(key(KeyCode::Left));
        assert_eq!(count_in_thread_paginates(&mut commands), 1);
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/r1")
        );

        // Intermediate page brings r0 (still unbridged) -> steps to r0 (2/4).
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![r0.clone(), r1.clone(), r2.clone()],
            reached_start: false,
            detached: None,
        });
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: false,
        });
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/r0")
        );
        assert_eq!(app.timeline.selected, Some(1));
        assert_eq!(
            app.viewer_nav().map(|n| (n.at, n.of, n.older, n.newer)),
            Some((2, 4, true, true))
        );

        // Final page reaches thread start -> NOW steps onto thread root (1/4).
        app.on_event(key(KeyCode::Left));
        assert_eq!(count_in_thread_paginates(&mut commands), 1);
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![root_pic.clone(), r0.clone(), r1.clone(), r2.clone()],
            reached_start: true,
            detached: None,
        });
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: true,
        });
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/root")
        );
        assert_eq!(app.timeline.selected, Some(0));
        assert_eq!(
            app.viewer_nav().map(|n| (n.at, n.of, n.older, n.newer)),
            Some((1, 4, false, true))
        );
        app.on_event(key(KeyCode::Left));
        assert_eq!(viewer_toast(&app), VIEWER_NO_OLDER);

        // (b) Paginated{reached_start:true} arriving BEFORE its trailing Timeline diff in a
        //     thread MUST NOT prematurely jump onto the stand-in root and skip older replies!
        let (mut app, _terminal, mut commands) =
            app_with(Graphics::halfblocks(), vec![root_pic.clone()]);
        app.open_thread(0);
        let generation = app.generation;
        let _ = count_in_thread_paginates(&mut commands);
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![r1.clone(), r2.clone()],
            reached_start: false,
            detached: None,
        });
        assert!(app.open_image(1));
        app.on_event(key(KeyCode::Left));
        assert_eq!(count_in_thread_paginates(&mut commands), 1);

        // Paginated arrives first — stand-in is STILL unbridged until Timeline arrives.
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: true,
        });
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/r1"),
            "must not jump onto unbridged root stand-in before the trailing Timeline diff"
        );
        assert_eq!(viewer_toast(&app), VIEWER_NO_OLDER);

        // Trailing Timeline delivers r0 and bridges the root -> steps straight to r0!
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![root_pic.clone(), r0.clone(), r1.clone(), r2.clone()],
            reached_start: true,
            detached: None,
        });
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/r0")
        );
        assert_eq!(app.timeline.selected, Some(1));
        assert_eq!(viewer_toast(&app), "");

        // (c) Stepping `→` from the unbridged thread-root stand-in pages back to the start
        //     first and lands on the earliest reply rather than skipping unloaded replies,
        //     and the counter stays consistent across both states.
        let (mut app, _terminal, mut commands) =
            app_with(Graphics::halfblocks(), vec![root_pic.clone()]);
        app.open_thread(0);
        let generation = app.generation;
        let _ = count_in_thread_paginates(&mut commands);
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![r1.clone(), r2.clone()],
            reached_start: false,
            detached: None,
        });
        assert!(app.open_image(0));
        assert_eq!(
            app.viewer_nav().map(|n| (n.at, n.of, n.older, n.newer)),
            Some((1, 3, false, true))
        );

        // `→` digs via InThread(Paginate) instead of jumping over unloaded replies to r1.
        app.on_event(key(KeyCode::Right));
        assert_eq!(count_in_thread_paginates(&mut commands), 1);
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/root")
        );

        // Intermediate page adds r0 while still !reached_start: stays on root (1/4, never
        // drops backwards!) and requests the next page back.
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![r0.clone(), r1.clone(), r2.clone()],
            reached_start: false,
            detached: None,
        });
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: false,
        });
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/root")
        );
        assert_eq!(
            app.viewer_nav().map(|n| (n.at, n.of, n.older, n.newer)),
            Some((1, 4, false, true))
        );
        assert_eq!(count_in_thread_paginates(&mut commands), 1);

        // Final page bridges the stand-in gap -> steps straight to earliest reply r_first (2/5)!
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![
                root_pic.clone(),
                r_first.clone(),
                r0.clone(),
                r1.clone(),
                r2.clone(),
            ],
            reached_start: true,
            detached: None,
        });
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/rfirst")
        );
        assert_eq!(app.timeline.selected, Some(1));
        assert_eq!(
            app.viewer_nav().map(|n| (n.at, n.of, n.older, n.newer)),
            Some((2, 5, true, true))
        );
        assert_eq!(viewer_toast(&app), "");

        // (d) Deleted/changed fallback in a thread whose only other picture is the unbridged
        //     first message falls back onto the first message instead of closing the viewer.
        let (mut app, _terminal, _commands) =
            app_with(Graphics::halfblocks(), vec![root_pic.clone()]);
        app.open_thread(0);
        let generation = app.generation;
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![r1.clone()],
            reached_start: false,
            detached: None,
        });
        assert!(app.open_image(1));
        let mut redacted_r1 = text("r1", "Message deleted");
        redacted_r1.kind = MsgKind::Redacted;
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![redacted_r1],
            reached_start: false,
            detached: None,
        });
        assert!(app.images.viewer_open());
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/root")
        );
        assert_eq!(app.timeline.selected, Some(0));

        // (e) Thread start reported by Paginated{reached_start:true} without ever delivering
        //     the root item in a Timeline still ends the `←` dig cleanly with "No older pictures".
        let (mut app, _terminal, mut commands) = app_with(Graphics::halfblocks(), vec![root_pic]);
        app.open_thread(0);
        let generation = app.generation;
        let _ = count_in_thread_paginates(&mut commands);
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![r1.clone(), r2.clone()],
            reached_start: false,
            detached: None,
        });
        assert!(app.open_image(1));
        app.on_event(key(KeyCode::Left));
        assert_eq!(count_in_thread_paginates(&mut commands), 1);
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: true,
        });
        assert_eq!(viewer_toast(&app), VIEWER_NO_OLDER);
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/r1")
        );
        // Even if a trailing Timeline arrives with no root item and no older picture,
        // the viewer stays on r1 with "No older pictures" still reported.
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![text("tr0", "older text reply"), r1, r2],
            reached_start: false,
            detached: None,
        });
        assert_eq!(viewer_toast(&app), VIEWER_NO_OLDER);
    }

    #[test]
    fn thread_root_newer_dig_paginated_before_timeline_does_not_claim_newest() {
        let root_pic = picture("root", named_image("mxc://example.org/root", "root.png"));
        let r0 = picture("r0", named_image("mxc://example.org/r0", "reply0.png"));
        let r1 = picture("r1", named_image("mxc://example.org/r1", "reply1.png"));
        let r2 = picture("r2", named_image("mxc://example.org/r2", "reply2.png"));

        // (a) Newer reply pictures (r1, r2) already follow the unbridged root: when
        //     Paginated{reached_start:true} beats the bridging Timeline, keep showing
        //     "Looking for newer pictures…" (never claim "This is the newest picture"),
        //     and step straight to r0 once the bridging Timeline arrives.
        let (mut app, _terminal, mut commands) =
            app_with(Graphics::halfblocks(), vec![root_pic.clone()]);
        app.open_thread(0);
        let generation = app.generation;
        let _ = count_paginates(&mut commands);
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![r1.clone(), r2.clone()],
            reached_start: false,
            detached: None,
        });
        assert!(app.open_image(0));
        app.on_event(key(KeyCode::Right));
        assert_eq!(count_paginates(&mut commands), 1);
        assert_eq!(viewer_toast(&app), VIEWER_LOOKING_NEWER);

        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: true,
        });
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/root")
        );
        assert_ne!(viewer_toast(&app), VIEWER_NO_NEWER);
        assert_eq!(viewer_toast(&app), VIEWER_LOOKING_NEWER);

        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![root_pic.clone(), r0, r1, r2],
            reached_start: true,
            detached: None,
        });
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/r0")
        );
        assert_eq!(app.timeline.selected, Some(1));
        assert_eq!(viewer_toast(&app), "");

        // (b) When NO picture follows the root in loaded replies and the thread reaches
        //     start at live end, "This is the newest picture" IS reported.
        let (mut app, _terminal, mut commands) = app_with(Graphics::halfblocks(), vec![root_pic]);
        app.open_thread(0);
        let generation = app.generation;
        let _ = count_paginates(&mut commands);
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![text("tr1", "text-only reply")],
            reached_start: false,
            detached: None,
        });
        assert!(app.open_image(0));
        app.on_event(key(KeyCode::Right));
        assert_eq!(count_paginates(&mut commands), 1);
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: true,
        });
        assert_eq!(viewer_toast(&app), VIEWER_NO_NEWER);
    }

    #[test]
    fn stepping_away_and_back_preserves_visible_scroll_and_reveals_offscreen() {
        let mut msgs = vec![picture(
            "b",
            named_image("mxc://example.org/b", "older.png"),
        )];
        // Push older picture B far off-screen while keeping newer picture A visible at scroll 0.
        for i in 0..35 {
            msgs.push(text(&format!("m{i}"), &format!("middle line {i}")));
        }
        let idx_a = msgs.len();
        msgs.push(picture(
            "a",
            named_image("mxc://example.org/a", "newer.png"),
        ));
        for i in 0..3 {
            msgs.push(text(&format!("t{i}"), &format!("trailing line {i}")));
        }
        let (mut app, mut terminal, _commands) = app_with(Graphics::halfblocks(), msgs);
        frame(&mut app, &mut terminal);
        assert_eq!(app.timeline.scroll, 0);

        // Open visible A, step ← to off-screen B, render frames, step → back to A, press Esc:
        // intermediate steps do not scroll, and plain reveal on close is a no-op when A is
        // already in view, so live scroll (`0`) stays `0`!
        assert!(app.open_image(idx_a));
        frame(&mut app, &mut terminal);
        app.on_event(key(KeyCode::Left));
        assert!(!app.timeline.reveal_selected);
        frame(&mut app, &mut terminal);
        assert_eq!(app.timeline.scroll, 0);
        app.on_event(key(KeyCode::Right));
        frame(&mut app, &mut terminal);
        app.on_event(key(KeyCode::Esc));
        assert!(app.timeline.reveal_selected);
        frame(&mut app, &mut terminal);
        assert_eq!(app.timeline.scroll, 0);

        // Stepping A -> off-screen B and pressing Esc DOES reveal B once on close!
        assert!(app.open_image(idx_a));
        app.on_event(key(KeyCode::Left));
        app.on_event(key(KeyCode::Esc));
        assert!(app.timeline.reveal_selected);
        assert_eq!(app.timeline.selected, Some(0));
        frame(&mut app, &mut terminal);
        assert!(app.timeline.scroll > 0);
    }

    #[test]
    fn late_timeline_after_paginated_still_steps_via_dig_tail() {
        let p1 = picture("p1", named_image("mxc://example.org/p1", "one.png"));
        let p2 = picture("p2", named_image("mxc://example.org/p2", "two.png"));
        let (mut app, _terminal, mut commands) = app_with(Graphics::halfblocks(), vec![p2.clone()]);
        app.timeline.reached_start = false;
        let generation = app.generation;
        let _ = count_paginates(&mut commands);

        assert!(app.open_image(0));
        app.on_event(key(KeyCode::Left));
        assert_eq!(count_paginates(&mut commands), 1);

        // Paginated arrives BEFORE the trailing Timeline diff!
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: true,
        });
        assert_eq!(viewer_toast(&app), VIEWER_NO_OLDER);

        // Now the trailing Timeline diff arrives with older picture p1: viewer MUST step
        // straight to p1 and clear the stale "No older pictures" toast!
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![p1, p2],
            reached_start: true,
            detached: None,
        });
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p1")
        );
        assert_eq!(app.timeline.selected, Some(0));
        assert_eq!(viewer_toast(&app), "");
    }

    #[test]
    fn paginate_failed_keeps_reached_start_false_and_allows_retry() {
        let p2 = picture("p2", named_image("mxc://example.org/p2", "two.png"));
        let p3 = picture("p3", named_image("mxc://example.org/p3", "three.png"));
        let (mut app, _terminal, mut commands) = app_with(Graphics::halfblocks(), vec![p2, p3]);
        app.timeline.reached_start = false;
        let generation = app.generation;
        let _ = count_paginates(&mut commands);

        assert!(app.open_image(0));
        app.on_event(key(KeyCode::Left));
        assert_eq!(count_paginates(&mut commands), 1);
        assert!(app.viewer_loading_older());

        // Network/server error -> PaginateFailed MUST NOT set reached_start or grey `‹`!
        app.on_matrix(MatrixEvent::PaginateFailed {
            generation,
            newer: false,
        });
        assert!(!app.timeline.reached_start);
        assert!(!app.timeline.loading_older);
        assert!(!app.viewer_loading_older());
        assert_eq!(viewer_toast(&app), VIEWER_LOAD_FAILED);
        assert_eq!(
            app.viewer_nav().map(|n| (n.at, n.of, n.older, n.newer)),
            Some((1, 2, true, true))
        );

        // Pressing `←` again cleanly retries pagination, and receiving an empty page
        // afterward must NOT overflow `empty_batches` or falsely set `reached_start`.
        app.on_event(key(KeyCode::Left));
        assert_eq!(count_paginates(&mut commands), 1);
        assert!(app.viewer_loading_older());
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: false,
        });
        assert!(!app.timeline.reached_start);
        assert!(app.viewer_loading_older());
        assert_eq!(count_paginates(&mut commands), 1);
    }

    #[test]
    fn cancel_close_and_reset_clear_looking_toast() {
        let p2 = picture("p2", named_image("mxc://example.org/p2", "two.png"));
        let (mut app, _terminal, mut commands) = app_with(Graphics::halfblocks(), vec![p2]);
        app.timeline.reached_start = false;
        let generation = app.generation;
        let _ = count_paginates(&mut commands);

        // Esc mid-dig clears "Looking for older pictures…" so it does not linger in chat.
        assert!(app.open_image(0));
        app.on_event(key(KeyCode::Left));
        assert_eq!(viewer_toast(&app), VIEWER_LOOKING);
        app.on_event(key(KeyCode::Esc));
        assert!(!app.images.viewer_open());
        assert_eq!(viewer_toast(&app), "");

        // TimelineReset mid-dig clears "Looking…" and tells the user the dig stopped.
        app.timeline.loading_older = false;
        assert!(app.open_image(0));
        app.on_event(key(KeyCode::Left));
        assert_eq!(viewer_toast(&app), VIEWER_LOOKING);
        app.on_matrix(MatrixEvent::TimelineReset {
            room_id: "!a".into(),
            generation,
        });
        assert!(!app.viewer_loading_older());
        assert_eq!(viewer_toast(&app), VIEWER_RESET_DIG);
    }

    #[test]
    fn redacted_fallback_uses_msg_idx_when_older_pages_arrive_together() {
        let p0 = picture("p0", named_image("mxc://example.org/p0", "zero.png"));
        let p1 = picture("p1", named_image("mxc://example.org/p1", "one.png"));
        let p2 = picture("p2", named_image("mxc://example.org/p2", "two.png"));
        let p3 = picture("p3", named_image("mxc://example.org/p3", "three.png"));
        let (mut app, _terminal, _commands) =
            app_with(Graphics::halfblocks(), vec![p2, p3.clone()]);
        let generation = app.generation;

        // Open p2 when it is at index 0.
        assert!(app.open_image(0));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p2")
        );

        // Older pages [p0, p1] arrive in the SAME Timeline batch as p2 being redacted!
        let mut redacted_p2 = text("p2", "Message deleted");
        redacted_p2.kind = MsgKind::Redacted;
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![p0, p1, redacted_p2, p3],
            reached_start: true,
            detached: None,
        });
        // Immediate older neighbour of msg_idx=2 is p1 (index 1), NOT oldest p0 (index 0)!
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p1")
        );
        assert_eq!(app.timeline.selected, Some(1));
        assert_eq!(viewer_toast(&app), VIEWER_DELETED);
    }

    /// Discriminates `R3-2` at the `App` level: delivering an overflow/timeout
    /// `AvatarScaleError::RetryLater` via `App::on_browser_avatar_scaled` keeps the room
    /// avatar retryable so drawing after the backoff elapses emits a fresh
    /// `MatrixCmd::FetchAvatar` (instead of staying Failed for the session).
    #[test]
    fn avatar_downscale_overflow_retries_at_app_level_after_backoff() {
        let mut app = App::demo();
        let (handle, mut commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.sync = Some(SyncStatus::Synced);
        app.images = ImageStore::new(Graphics::halfblocks());
        app.set_platform(crate::platform::Platform::Browser);
        let url = "mxc://example.org/bridged-gif";
        let mut room = Room::new("!a:example.org", "Bridged", RoomKind::Room);
        room.avatar = Some(url.to_owned());
        app.rooms = vec![room];
        app.active = 0;
        let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();

        // 1. Initial draw requests the room's avatar.
        frame(&mut app, &mut terminal);
        let avatar_fetches = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
            std::iter::from_fn(|| rx.try_recv().ok())
                .filter_map(|cmd| match cmd {
                    MatrixCmd::FetchAvatar { url } => Some(url),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(avatar_fetches(&mut commands), vec![url.to_owned()]);

        // 2. Worker delivers an animated GIF avatar -> App emits `OsRequest::DownscaleAvatar`.
        app.on_matrix(MatrixEvent::AvatarBytes {
            url: url.to_owned(),
            bytes: vec![0x47, 0x49, 0x46, 0x38, 0x39, 0x61],
            mime: "image/gif",
            original: (96, 96),
        });
        let scale_id = app
            .take_os_requests()
            .into_iter()
            .find_map(|req| match req {
                crate::app::OsRequest::DownscaleAvatar { id, .. } => Some(id),
                _ => None,
            })
            .expect("animated GIF avatar must request browser downscale");

        // 3. Browser shell reports queue overflow / job timeout (`RetryLater`).
        app.on_browser_avatar_scaled(scale_id, Err(crate::images::AvatarScaleError::RetryLater));
        assert!(!app.has_pending_avatar_rescale(scale_id));

        // Still in cooldown -> redraw does not re-fetch immediately.
        frame(&mut app, &mut terminal);
        assert!(avatar_fetches(&mut commands).is_empty());

        // 4. Once backoff elapses, tick marks dirty and the next draw re-fetches the avatar!
        app.images.expire_avatar_retry_for_test(url);
        app.dirty = false;
        app.on_tick();
        assert!(app.dirty, "elapsed avatar retry deadline must wake redraw");
        frame(&mut app, &mut terminal);
        assert_eq!(
            avatar_fetches(&mut commands),
            vec![url.to_owned()],
            "R3-2: overflow/timeout avatar must be fetched again after backoff"
        );
    }
}
