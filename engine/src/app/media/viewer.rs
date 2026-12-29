//! The picture viewer, which shows one picture over the whole window: opening it from a message,
//! its keys, what is under the picture, and closing it. The gallery opens the same viewer for its
//! own pictures.
//!
//! Going from one picture to the next is in `stepping.rs`.

use std::fmt;

use super::stepping::DigDir;
use super::timeline_image;
use crate::action::{Action, Pane};
use crate::app::App;
use crate::input::{KeyCode, KeyEvent, KeyModifiers};
use crate::keymap::Context;
use crate::model::{Attachment, Message};

pub(in crate::app) const PALETTE_MESSAGE_GONE: &str = "That message is no longer available";

pub(in crate::app) const PALETTE_MESSAGE_CHANGED: &str =
    "That message changed · open the palette again";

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
pub(super) enum PictureKey {
    /// Confirmed server event (survives timeline resets and thread root loading).
    Event(String),
    /// Non-empty local timeline id when there is no event id.
    Local(String),
    /// Fallback for demo/synthetic messages without an event id or local id.
    Demo { index: usize, media_key: String },
}

impl PictureKey {
    pub(super) fn of(msg_index: usize, message: &Message, media_key: &str) -> Self {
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
    pub(super) fn matches(&self, msg_index: usize, message: &Message) -> bool {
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
    pub(super) room_id: String,
    /// Open thread key when opened inside a thread, else `None` (main room).
    pub(super) thread_key: Option<String>,
    /// Currently viewed message identity.
    pub(super) current: PictureKey,
    /// Server timestamp of the currently viewed picture, for neighbour lookup if a
    /// `TimelineReset` (gappy sync) drops the event outside the loaded window.
    pub(super) sent_at: Option<u64>,
    /// Last `(media_key, name)` opened in `ImageStore`, to detect in-place edits.
    pub(super) shown_media: (String, String),
    /// Rounds of older history still allowed while paging back.
    pub(super) digging: u8,
    /// Which direction the active (or tail) dig should step once history arrives.
    pub(super) dig_dir: DigDir,
    /// True right after a dig ended without finding a picture (when `Paginated` arrived
    /// ahead of its trailing `Timeline` diff), allowing the next timeline update to step once.
    pub(super) dig_tail: bool,
    /// Set when the command palette just refused a message action on a vanished or changed
    /// target, so the immediate fallback sync preserves that refusal toast.
    pub(super) palette_refused: bool,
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

impl App {
    /// Opens the viewer for the picture of a message. False if it has none.
    pub(in crate::app) fn open_image(&mut self, index: usize) -> bool {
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
    pub(in crate::app) fn click_image(&mut self, index: usize) {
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

    /// True when the active timeline viewer matches message `index` in the active room and
    /// thread, so the command palette never exposes an unrelated selection.
    pub(in crate::app) fn timeline_viewer_matches_index(&self, index: usize) -> bool {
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
    pub(in crate::app) fn timeline_viewer_redacted_or_changed(&self) -> bool {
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
    pub(in crate::app) fn mark_timeline_viewer_palette_refused(&mut self) {
        if let Some(tv) = self.timeline_viewer.as_mut() {
            tv.palette_refused = true;
        }
    }

    /// Whether the timeline picture viewer is open for `room_id`.
    pub(in crate::app) fn timeline_viewer_in(&self, room_id: &str) -> bool {
        self.timeline_viewer
            .as_ref()
            .is_some_and(|tv| tv.room_id == room_id)
    }

    /// Closes the picture viewer if it belongs to the chat timeline (leaves a gallery
    /// viewer alone, since the gallery belongs to its own room).
    pub(in crate::app) fn close_timeline_viewer(&mut self) {
        if self.timeline_viewer.take().is_some() {
            self.clear_looking_toast();
            self.images.close_viewer();
            self.dirty = true;
        }
    }

    /// Closes the picture viewer when a palette action takes over: clears any "Looking…"
    /// toast and asks the timeline to reveal the selected message if off-screen.
    pub(in crate::app) fn close_viewer_for_palette(&mut self) {
        if self.timeline_viewer.take().is_some() {
            self.timeline.reveal_selected = true;
            self.clear_looking_toast();
        }
        self.images.close_viewer();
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

    /// What `key` is bound to that the picture viewer has for it.
    pub(in crate::app) fn viewer_action(&self, key: KeyEvent) -> Option<Action> {
        let action = self.keymap.lookup(Context::Timeline, key)?;
        let has = matches!(
            action,
            Action::Save | Action::OpenExternal | Action::ToggleHelp | Action::OpenPalette
        );
        (has && action.available_on(self.platform)).then_some(action)
    }

    pub(in crate::app) fn on_viewer_key(&mut self, code: KeyCode, mods: KeyModifiers) {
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
    pub(in crate::app) fn close_viewer(&mut self) {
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
pub(in crate::app) fn viewer_step(code: KeyCode, mods: KeyModifiers) -> Option<bool> {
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
