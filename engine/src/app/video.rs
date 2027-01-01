//! Browser video playback overlay state, rules, and key handling.
//!
//! Mirrors [`super::playback`] for the browser `<video>` element: one long-lived element
//! lives in the page over the chat (`#video-overlay`) and is unlocked synchronously inside
//! the user's tap or key gesture (`OsRequest::UnlockVideo`), so iOS Safari allows playback
//! with sound once the video has been downloaded and decrypted.
//!
//! Any over-cap size, unsupported stated or sniffed container/codec, download error,
//! timeout, or runtime decode/`0x0` failure keeps the overlay open in [`Phase::Failed`]
//! with a clear message — offering `"Download original"` when saving fits the browser
//! download cap, or advising the terminal app / another Matrix client when over cap —
//! never a silent black box.
//!
//! A video plays from a message of the open room's timeline ([`App::open_video`]) or
//! from an entry of the gallery (`app::gallery`), which may be of a room that is not
//! open, or of none: the same overlay, caps and checks for both. The timeline's goes
//! with the open room; the gallery's with the gallery, and closing it goes back to
//! where Play was pressed there. Either closes when its message is deleted.

use std::fmt;

use super::{App, OsRequest};
use crate::action::Action;
use crate::files::{self, Content};
use crate::images::{human_size_down, human_size_up};
use crate::input::{KeyCode, KeyEvent, KeyModifiers};
use crate::keymap::Context;
use crate::matrix::MatrixCmd;
use crate::model::{Attachment, Message};
use crate::video::{self, Event, FetchError, Format, Formats, Overlay, Phase, Update};

/// Video playback state held on [`App`].
#[derive(Default)]
pub struct VideoState {
    /// What the browser's `<video>` element said it plays (`canPlayType` at page start);
    /// `None` on the terminal or in a browser whose page has no `<video>` element.
    pub(super) browser: Option<Formats>,
    next_id: u64,
    current: Option<Video>,
}

impl VideoState {
    /// What is left of the session goes with it, once [`App::drop_video`] has closed the
    /// video. That is all there is so far: this is where a new field has to be placed.
    pub(super) fn reset_session(&mut self) {
        let Self {
            // Closed before.
            current: _,
            // What this browser plays.
            browser: _,
            // Counts on, so that nothing late is taken for the next video's.
            next_id: _,
        } = self;
    }
}

/// Hand-written: the open video's file name, MXC address, and error prose stay out of logs.
impl fmt::Debug for VideoState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoState")
            .field("browser", &self.browser)
            .field("next_id", &self.next_id)
            .field("current", &self.current)
            .finish()
    }
}

struct Video {
    id: u64,
    room_id: String,
    /// Its message's event, for a deletion to close it; `None` for one that is not on
    /// the server yet.
    event: Option<String>,
    origin: Origin,
    file: Attachment,
    stated: Option<Format>,
    max_bytes: u64,
    phone: bool,
    stage: Stage,
}

impl fmt::Debug for Video {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Video")
            .field("id", &self.id)
            .field("gallery", &matches!(self.origin, Origin::Gallery { .. }))
            .field("file", &self.file)
            .field("stated", &self.stated)
            .field("max_bytes", &self.max_bytes)
            .field("phone", &self.phone)
            .field("stage", &self.stage)
            .finish()
    }
}

/// Where a video was played from: what closes it, and where closing it goes back to.
enum Origin {
    /// A message of the open room's timeline, by its ID there: the video goes with the
    /// room.
    Timeline { message_id: String },
    /// An entry of the gallery, played from its viewer (`viewer`) or its list: the
    /// video goes with the gallery, and closing it goes back there.
    Gallery { viewer: bool },
}

enum Stage {
    /// `UnlockVideo` sent and `MatrixCmd::FetchVideo` is in flight.
    Fetching,
    /// `PlayVideo` sent; waiting for `<video>` to decode a non-zero frame (kept visually
    /// hidden in the DOM until then so an unplayable clip never flashes a black box).
    Decoding,
    /// At least one visible video frame decoded; native controls are shown.
    Playing,
    /// Autoplay was blocked (`NotAllowedError`); native controls stay visible with a short
    /// prompt to tap Play without re-downloading.
    TapToPlay,
    /// Refused or failed with a plain-language message for the user. `can_download` is
    /// `false` for over-cap files because the browser download cap equals the playback cap.
    Failed { reason: String, can_download: bool },
}

impl fmt::Debug for Stage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Fetching => "Fetching",
            Self::Decoding => "Decoding",
            Self::Playing => "Playing",
            Self::TapToPlay => "TapToPlay",
            Self::Failed { .. } => "Failed",
        })
    }
}

const NO_BROWSER_VIDEO_TOAST: &str = "This browser cannot play videos here; use Download original";

fn cannot_play_format(format: Format) -> String {
    format!(
        "This browser cannot play {} videos. Use Download original to save it.",
        format.name()
    )
}

/// The size rounded up and the limit down (`upload::too_large_for_limit`): the one never
/// reads as the other.
fn too_large_message(name: &str, size: Option<u64>, max_bytes: u64, phone: bool) -> String {
    let scope = if phone { " on phones" } else { "" };
    match size {
        Some(size) => format!(
            "{name} is {}, too large for the browser (limit {}{scope}). Open it in the terminal app or another Matrix client instead.",
            human_size_up(size),
            human_size_down(max_bytes),
        ),
        None => format!(
            "{name} is too large for the browser (over {}{scope}). Open it in the terminal app or another Matrix client instead.",
            human_size_down(max_bytes),
        ),
    }
}

impl App {
    /// Records the video container/codec kinds the browser shell's `<video>` element
    /// reported via `canPlayType` at page start.
    pub fn set_video_formats(&mut self, formats: Formats) {
        self.video.browser = Some(formats);
        self.dirty = true;
    }

    /// Whether the browser shell registered a `<video>` element.
    pub(crate) fn video_offered(&self) -> bool {
        self.video.browser.is_some()
    }

    /// Whether the browser video overlay is currently open (even if temporarily covered by
    /// Help or a modal popup such as the Command Palette).
    pub fn video_open(&self) -> bool {
        self.video.current.is_some()
    }

    /// Whether the browser video overlay is open and topmost (not covered by Help or a
    /// modal popup), so keys and touch gestures belong to it.
    pub fn video_interactive(&self) -> bool {
        self.video.current.is_some() && self.modal.is_none() && !self.help_open
    }

    /// Snapshot of the open browser video overlay for the web shell to mirror into DOM.
    pub fn video_overlay(&self) -> Option<Overlay> {
        let video = self.video.current.as_ref()?;
        let (phase, message, can_download) = match &video.stage {
            // Hide Download while fetching/decoding so a second copy is never downloaded
            // and decrypted in parallel.
            Stage::Fetching | Stage::Decoding => {
                (Phase::Loading, Some("Loading video…".to_owned()), false)
            }
            Stage::Playing => (Phase::Playing, None, true),
            Stage::TapToPlay => (
                Phase::TapToPlay,
                Some("Tap Play to start the video.".to_owned()),
                true,
            ),
            Stage::Failed {
                reason,
                can_download,
            } => (Phase::Failed, Some(reason.clone()), *can_download),
        };
        let title = if video.file.name.trim().is_empty() {
            "video".to_owned()
        } else {
            video.file.name.clone()
        };
        Some(Overlay {
            id: video.id,
            phase,
            title,
            message,
            can_download,
            notice: self.toast.as_ref().map(|(text, _)| text.clone()),
        })
    }

    /// Rows reserved below the overlay area on the last frame (phone key bar + composer +
    /// status area), so the web shell keeps the phone key bar uncovered and tappable.
    pub fn video_bottom_rows(&self) -> u16 {
        self.video_bottom_rows
    }

    /// Whether the open video overlay already has its decrypted `Blob` held by the shell
    /// (`Stage::Playing` or `Stage::TapToPlay`), so saving reuses that `Blob` directly.
    pub(super) fn video_has_blob(&self) -> bool {
        self.video
            .current
            .as_ref()
            .is_some_and(|video| matches!(video.stage, Stage::Playing | Stage::TapToPlay))
    }

    /// The open video's attachment, so `Action::Save` / `"Download original"` always saves
    /// the video currently shown in the overlay even if timeline selection moved. Returns
    /// `None` while loading (no parallel second fetch/decrypt) and on over-cap failure cards.
    pub(super) fn video_attachment(&self) -> Option<Attachment> {
        let video = self.video.current.as_ref()?;
        match video.stage {
            Stage::Fetching
            | Stage::Decoding
            | Stage::Failed {
                can_download: false,
                ..
            } => None,
            Stage::Playing
            | Stage::TapToPlay
            | Stage::Failed {
                can_download: true, ..
            } => Some(video.file.clone()),
        }
    }

    /// Triggers `"Download original"` for the currently open browser video overlay.
    ///
    /// While `Playing` or `TapToPlay`, reuses the decrypted `Blob` already held by the web
    /// shell (`OsRequest::DownloadVideo`, zero extra fetch/copy). While `Fetching` or
    /// `Decoding`, does nothing so that no second fetch runs beside it. On a retryable
    /// `Failed` card, falls back to `save_attachment(false)`.
    pub fn save_video_original(&mut self) {
        let Some(video) = self.video.current.as_ref() else {
            return;
        };
        match video.stage {
            Stage::Fetching
            | Stage::Decoding
            | Stage::Failed {
                can_download: false,
                ..
            } => {}
            Stage::Playing | Stage::TapToPlay => {
                let name = files::safe_name(&video.file.name);
                self.show_toast(format!("Downloading {name}"));
                self.os_requests.push(OsRequest::DownloadVideo { name });
                self.dirty = true;
            }
            Stage::Failed {
                can_download: true, ..
            } => {
                self.save_attachment(false);
                self.dirty = true;
            }
        }
    }

    /// Opens the browser video overlay for message `index`. Returns `false` if `index` is
    /// not a playable video message or no room is open.
    pub(super) fn open_video(&mut self, index: usize) -> bool {
        let Some(room_id) = self.room_id() else {
            return false;
        };
        let Some(message) = self.messages().get(index) else {
            return false;
        };
        if !message.is_video() {
            return false;
        }
        let Some(file) = message.file.clone() else {
            return false;
        };
        let event = message.event_id().map(str::to_owned);
        let origin = Origin::Timeline {
            message_id: message.id.clone(),
        };
        self.start_video(room_id, event, origin, file);
        true
    }

    /// Opens the browser video overlay for the video `file` of the gallery's entry
    /// `event` in room `room_id`, played from the gallery's viewer (`viewer`) or its
    /// list. False if it did not open (the demo, a page without a `<video>` element):
    /// a notice says why.
    pub(super) fn open_gallery_video(
        &mut self,
        room_id: String,
        event: String,
        file: Attachment,
        viewer: bool,
    ) -> bool {
        self.start_video(room_id, Some(event), Origin::Gallery { viewer }, file)
    }

    /// The event of the gallery's entry the open video was played from, if it was.
    pub(super) fn video_from_gallery(&self) -> Option<&str> {
        let video = self.video.current.as_ref()?;
        match video.origin {
            Origin::Gallery { .. } => video.event.as_deref(),
            Origin::Timeline { .. } => None,
        }
    }

    /// Opens the overlay for video `file` of the message `event` in room `room_id`:
    /// refused at once where it is too large or a kind the browser cannot play, else
    /// fetched and played. False if it did not open: a notice says why.
    fn start_video(
        &mut self,
        room_id: String,
        event: Option<String>,
        origin: Origin,
        file: Attachment,
    ) -> bool {
        if self.is_demo() {
            self.show_toast("The demo has no account to play videos with");
            return false;
        }
        if !self.worker_live() {
            self.show_toast("Not connected; cannot play video right now");
            return false;
        }
        let Some(formats) = self.video.browser else {
            // No `#video-overlay` DOM registered in the page: keep the toast behaviour
            // instead of opening an invisible dimmed overlay that captures keys.
            self.close_video();
            self.show_toast(NO_BROWSER_VIDEO_TOAST);
            return false;
        };

        self.cancel_pending_jump();
        self.composer.set_selection(None);
        self.help_open = false;
        self.timeline_viewer = None;
        self.images.close_viewer();
        // A video of the timeline is none of the gallery's: closing it does not go back
        // to a gallery waiting behind the viewer, which goes (as for a picture of the
        // timeline, `open_image`) and ends its walk.
        if matches!(origin, Origin::Timeline { .. }) {
            self.gallery_behind = None;
        }
        // Mutually exclusive with audio playback and voice recording so only one medium
        // plays/records and holds Media Session metadata at a time. Drain their Stop
        // controls before pushing `UnlockVideo` so old audio/mic stops strictly precede
        // the video unlock and cannot clobber video Media Session metadata.
        self.stop_audio();
        self.stop_recording();
        self.drain_audio_controls();
        self.drain_record_controls();

        let prev = self.video.current.take();
        self.video.next_id += 1;
        let id = self.video.next_id;
        let phone = self.coarse_pointer;
        let max_bytes = video::max_file(phone);
        let stated = file.mime.as_deref().and_then(Format::of);

        let refusal = if let Some(size) = file.size.filter(|size| *size > max_bytes) {
            Some((
                too_large_message(&file.name, Some(size), max_bytes, phone),
                false,
            ))
        } else {
            stated
                .filter(|format| format.playback_mime(formats).is_none())
                .map(|format| (cannot_play_format(format), true))
        };

        if let Some((reason, can_download)) = refusal {
            if let Some(old) = prev {
                self.finish_replaced_video(old, false);
            }
            self.video.current = Some(Video {
                id,
                room_id,
                event,
                origin,
                file,
                stated,
                max_bytes,
                phone,
                stage: Stage::Failed {
                    reason,
                    can_download,
                },
            });
            self.dirty = true;
            return true;
        }

        if let Some(old) = prev {
            self.finish_replaced_video(old, true);
        }
        self.video.current = Some(Video {
            id,
            room_id,
            event,
            origin,
            file: file.clone(),
            stated,
            max_bytes,
            phone,
            stage: Stage::Fetching,
        });
        // Synchronously inside the user's tap or key gesture so iOS Safari unlocks sound.
        self.os_requests.push(OsRequest::UnlockVideo);
        self.send_matrix(MatrixCmd::FetchVideo {
            id,
            file,
            max_bytes,
        });
        self.dirty = true;
        true
    }

    fn finish_replaced_video(&mut self, old: Video, starting_new_fetch: bool) {
        match old.stage {
            Stage::Fetching => {
                if !starting_new_fetch {
                    self.send_matrix(MatrixCmd::CancelVideo);
                    self.os_requests.push(OsRequest::ReleaseVideo);
                }
            }
            Stage::Decoding | Stage::Playing | Stage::TapToPlay => {
                self.os_requests.push(OsRequest::CloseVideo);
            }
            Stage::Failed { .. } => {}
        }
    }

    /// The worker has stopped: a video that it was fetching does not come any more.
    pub(super) fn no_video_comes(&mut self) {
        let video = self.video.current.as_mut();
        if let Some(video) = video.filter(|video| matches!(video.stage, Stage::Fetching)) {
            video.stage = Stage::Failed {
                reason: "The connection stopped before the video was here. Open it again, or \
                         use Download original."
                    .to_owned(),
                can_download: true,
            };
            self.os_requests.push(OsRequest::ReleaseVideo);
            self.dirty = true;
        }
    }

    /// Worker response for [`MatrixCmd::FetchVideo`]. Late responses for closed or replaced
    /// attempts are ignored.
    pub(super) fn on_video_fetched(&mut self, id: u64, result: Result<Content, FetchError>) {
        let Some(current) = self
            .video
            .current
            .as_mut()
            .filter(|c| c.id == id && matches!(c.stage, Stage::Fetching))
        else {
            return;
        };
        self.dirty = true;
        match result {
            Err(FetchError::TooLarge) => {
                current.stage = Stage::Failed {
                    reason: too_large_message(
                        &current.file.name,
                        None,
                        current.max_bytes,
                        current.phone,
                    ),
                    can_download: false,
                };
                self.os_requests.push(OsRequest::ReleaseVideo);
            }
            Err(FetchError::LargerThanDeclared) => {
                current.stage = Stage::Failed {
                    reason: "This video is larger than its sender declared.".to_owned(),
                    can_download: false,
                };
                self.os_requests.push(OsRequest::ReleaseVideo);
            }
            Err(FetchError::TimedOut) => {
                current.stage = Stage::Failed {
                    reason:
                        "The video download took too long. Use Download original to try saving it."
                            .to_owned(),
                    can_download: true,
                };
                self.os_requests.push(OsRequest::ReleaseVideo);
            }
            Err(FetchError::Busy) => {
                current.stage = Stage::Failed {
                    reason:
                        "Another large download is still running. Try again shortly or use Download original."
                            .to_owned(),
                    can_download: true,
                };
                self.os_requests.push(OsRequest::ReleaseVideo);
            }
            Err(FetchError::Empty) => {
                current.stage = Stage::Failed {
                    reason: "The file of this video is empty.".to_owned(),
                    can_download: true,
                };
                self.os_requests.push(OsRequest::ReleaseVideo);
            }
            Err(FetchError::Failed) => {
                current.stage = Stage::Failed {
                    reason:
                        "Could not download or decrypt this video. Use Download original to try saving it."
                            .to_owned(),
                    can_download: true,
                };
                self.os_requests.push(OsRequest::ReleaseVideo);
            }
            Ok(content) => {
                let Some(formats) = self.video.browser else {
                    let origin = self.video.current.take().map(|video| video.origin);
                    self.os_requests.push(OsRequest::ReleaseVideo);
                    if let Some(Origin::Gallery { viewer }) = origin {
                        self.back_to_gallery(viewer);
                    }
                    self.show_toast(NO_BROWSER_VIDEO_TOAST);
                    return;
                };
                if content.size() > current.max_bytes {
                    current.stage = Stage::Failed {
                        reason: too_large_message(
                            &current.file.name,
                            Some(content.size()),
                            current.max_bytes,
                            current.phone,
                        ),
                        can_download: false,
                    };
                    self.os_requests.push(OsRequest::ReleaseVideo);
                    return;
                }
                let format = Format::resolve(current.stated, content.head());
                let mime = match format {
                    Some(format) => match format.playback_mime(formats) {
                        Some(mime) => mime,
                        None => {
                            current.stage = Stage::Failed {
                                reason: cannot_play_format(format),
                                can_download: true,
                            };
                            self.os_requests.push(OsRequest::ReleaseVideo);
                            return;
                        }
                    },
                    None => "",
                };
                current.stage = Stage::Decoding;
                let gif_loop = current.file.gif_loop;
                self.os_requests.push(OsRequest::PlayVideo {
                    id,
                    content,
                    mime,
                    gif_loop,
                });
            }
        }
    }

    /// Reports an event from the browser `<video>` overlay back to the engine. Late
    /// updates for closed or replaced videos are ignored.
    pub fn on_video(&mut self, update: Update) {
        let Some(current) = self.video.current.as_mut() else {
            return;
        };
        if current.id != update.id {
            return;
        }
        match update.event {
            Event::Closed => self.close_video(),
            Event::Ready => {
                if matches!(current.stage, Stage::Decoding | Stage::TapToPlay) {
                    current.stage = Stage::Playing;
                    self.dirty = true;
                }
            }
            Event::Refused => {
                if matches!(current.stage, Stage::Decoding | Stage::Playing) {
                    current.stage = Stage::TapToPlay;
                    self.dirty = true;
                }
            }
            Event::Unsupported => {
                if matches!(
                    current.stage,
                    Stage::Decoding | Stage::Playing | Stage::TapToPlay
                ) {
                    current.stage = Stage::Failed {
                        reason:
                            "This browser cannot play this video. Use Download original to save it."
                                .to_owned(),
                        can_download: true,
                    };
                    self.os_requests.push(OsRequest::CloseVideo);
                    self.dirty = true;
                }
            }
        }
    }

    /// Closes the browser video overlay, aborting any in-flight download and asking the
    /// browser shell to stop playback and revoke its `blob:` URL. One played from the
    /// gallery goes back to where Play was pressed there: its viewer, or its list.
    pub fn close_video(&mut self) {
        if let Some(Origin::Gallery { viewer }) = self.end_video() {
            self.back_to_gallery(viewer);
        }
    }

    /// Closes the video overlay for what takes its place (another picture, a pick in
    /// the palette, a logout): nothing comes back.
    pub(super) fn drop_video(&mut self) {
        self.end_video();
    }

    /// Closes the video overlay of a message of the timeline, as the open room is
    /// left. One played from the gallery is the gallery's, which stays over a room
    /// change: it plays on.
    pub(super) fn close_room_video(&mut self) {
        if self
            .video
            .current
            .as_ref()
            .is_some_and(|video| matches!(video.origin, Origin::Timeline { .. }))
        {
            self.drop_video();
        }
    }

    /// Closes the video overlay; where it was played from, if it was open.
    fn end_video(&mut self) -> Option<Origin> {
        let video = self.video.current.take()?;
        match video.stage {
            Stage::Fetching => {
                self.send_matrix(MatrixCmd::CancelVideo);
                self.os_requests.push(OsRequest::ReleaseVideo);
            }
            Stage::Decoding | Stage::Playing | Stage::TapToPlay => {
                self.os_requests.push(OsRequest::CloseVideo);
            }
            Stage::Failed { .. } => {}
        }
        self.dirty = true;
        Some(video.origin)
    }

    /// Handles a key press while the browser video overlay is topmost.
    pub(super) fn on_video_key(&mut self, code: KeyCode, mods: KeyModifiers) {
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
                Action::Quit => self.quit_asked(),
                Action::Suspend => {
                    self.stop_audio();
                    self.stop_recording();
                    self.close_video();
                    self.suspend_requested = true;
                }
                _ => {}
            }
            return;
        }
        let key_event = KeyEvent::new(code, mods);
        let timeline_action = self.keymap.lookup(Context::Timeline, key_event);
        if timeline_action == Some(Action::ToggleHelp) {
            self.perform(Action::ToggleHelp);
            return;
        }
        if timeline_action == Some(Action::OpenPalette) {
            self.perform(Action::OpenPalette);
            return;
        }
        if timeline_action == Some(Action::Save) {
            self.save_video_original();
            return;
        }
        if matches!(
            (code, mods),
            (KeyCode::Esc | KeyCode::Char('q'), KeyModifiers::NONE)
        ) {
            self.close_video();
        }
    }

    /// Closes the video overlay of a message of the timeline if the room changed, the
    /// chat closed, or the message was deleted/redacted while open. One played from
    /// the gallery goes with the gallery (whatever room is open, if any) and closes
    /// when its message was deleted, which the gallery then leaves out.
    pub(super) fn video_tick(&mut self) {
        let Some(video) = &self.video.current else {
            return;
        };
        match video.origin {
            Origin::Timeline { .. } => {
                let still_here =
                    !self.chat_closed && self.room_id().as_deref() == Some(video.room_id.as_str());
                if !still_here || self.video_deleted() {
                    self.close_video();
                }
            }
            Origin::Gallery { .. } => {
                let with_gallery = self
                    .gallery_behind
                    .as_ref()
                    .is_some_and(|list| list.room_id == video.room_id);
                if !with_gallery {
                    self.drop_video();
                } else if self.video_deleted() {
                    self.gallery_video_deleted();
                }
            }
        }
    }

    /// Whether the open video's message, as the app holds it, was deleted or is no
    /// longer a video.
    fn video_deleted(&self) -> bool {
        let Some(video) = &self.video.current else {
            return false;
        };
        let same = |message: &&Message| {
            matches!(&video.origin, Origin::Timeline { message_id } if message.id == *message_id)
                || video
                    .event
                    .as_deref()
                    .is_some_and(|event| message.event_id() == Some(event))
        };
        let open_messages = if self.room().is_some_and(|room| room.id == video.room_id) {
            self.messages()
        } else {
            &[]
        };
        self.rooms
            .iter()
            .filter(|room| room.id == video.room_id)
            .flat_map(|room| room.messages.iter())
            .chain(open_messages.iter())
            .filter(same)
            .any(|message| !message.is_video())
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(VideoState {
    browser,
    next_id,
    current,
});

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::events::room::MediaSource;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::action::Pane;
    use crate::files::HeldDownload;
    use crate::input::{InputEvent, KeyEventKind};
    use crate::matrix::{Checked, MatrixEvent, MatrixHandle, SyncStatus};
    use crate::model::{ItemRef, MediaKind, MsgKind, Room, RoomKind, SendState};
    use crate::platform::Platform;

    fn video_msg(id: &str, name: &str, size: Option<u64>, mime: Option<&str>) -> Message {
        let key = format!("mxc://example.org/{id}");
        Message {
            id: id.to_owned(),
            item: Some(ItemRef::Event(format!("${id}"))),
            sender: "alice".to_owned(),
            time: "10:00".to_owned(),
            day: "Today".to_owned(),
            body: format!("🎞 {name}"),
            state: SendState::Sent,
            file: Some(Attachment {
                key: key.clone(),
                name: name.to_owned(),
                size,
                kind: MediaKind::Video,
                source: Box::new(MediaSource::Plain(key.into())),
                audio: None,
                mime: mime.map(str::to_owned),
                gif_loop: false,
            }),
            ..Message::default()
        }
    }

    fn browser_app(messages: Vec<Message>, phone: bool) -> (App, UnboundedReceiver<MatrixCmd>) {
        let mut app = App::demo();
        let (handle, commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.sync = Some(SyncStatus::Synced);
        let mut alpha = Room::new("!alpha", "Alpha", RoomKind::Room);
        alpha.messages = messages;
        app.rooms = vec![alpha, Room::new("!beta", "Beta", RoomKind::Room)];
        app.active = 0;
        app.focus = Pane::Timeline;
        app.timeline.selected = Some(0);
        app.set_platform(Platform::Browser);
        app.set_coarse_pointer(phone);
        app.set_video_formats(Formats::ALL);
        (app, commands)
    }

    fn video_cmds(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(cmd) = commands.try_recv() {
            if matches!(
                cmd,
                MatrixCmd::FetchVideo { .. } | MatrixCmd::CancelVideo | MatrixCmd::SaveFile { .. }
            ) {
                out.push(cmd.describe());
            }
        }
        out
    }

    #[test]
    fn opens_unlocks_fetches_decodes_plays_and_closes_on_esc() {
        let (mut app, mut cmds) = browser_app(
            vec![video_msg("v1", "clip.mp4", Some(4096), Some("video/mp4"))],
            false,
        );
        app.take_os_requests();

        app.perform(Action::Open);
        assert!(app.video_open());
        assert!(app.video_interactive());
        assert_eq!(app.video_overlay().unwrap().phase, Phase::Loading);
        assert_eq!(app.take_os_requests(), vec![OsRequest::UnlockVideo]);
        assert_eq!(
            video_cmds(&mut cmds),
            vec!["FetchVideo(video 1, max 250000000)"]
        );

        let mp4 = b"\0\0\0\x18ftypisom\0\0\x02\0".to_vec();
        app.on_matrix(MatrixEvent::VideoFetched {
            id: 1,
            result: Ok(mp4.clone().into()),
        });
        assert_eq!(app.video_overlay().unwrap().phase, Phase::Loading);
        assert_eq!(
            app.take_os_requests(),
            vec![OsRequest::PlayVideo {
                id: 1,
                content: mp4.into(),
                mime: "video/mp4",
                gif_loop: false,
            }]
        );

        app.on_video(Update {
            id: 1,
            event: Event::Ready,
        });
        let overlay = app.video_overlay().unwrap();
        assert_eq!(overlay.phase, Phase::Playing);
        assert_eq!(overlay.message, None);

        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )));
        assert!(!app.video_open());
        assert_eq!(app.take_os_requests(), vec![OsRequest::CloseVideo]);
    }

    #[test]
    fn a_video_that_the_worker_was_fetching_as_it_stopped_does_not_load_for_good() {
        let clip = video_msg("v1", "clip.mp4", Some(4096), Some("video/mp4"));
        let (mut app, _commands) = browser_app(vec![clip], false);
        app.perform(Action::Open);
        assert_eq!(app.video_overlay().unwrap().phase, Phase::Loading);
        app.on_worker_crashed(false);
        let overlay = app.video_overlay().unwrap();
        assert_eq!(overlay.phase, Phase::Failed);
        assert!(overlay.message.unwrap().contains("connection stopped"));
    }

    #[test]
    fn phone_and_desktop_size_caps_refuse_before_and_after_fetch() {
        let mid = 150_000_000;
        let huge = 300_000_000;

        // Phone: 150 MB refused before fetch, no unlock, Download original hidden.
        let (mut phone_app, mut phone_cmds) = browser_app(
            vec![video_msg("v1", "big.mp4", Some(mid), Some("video/mp4"))],
            true,
        );
        phone_app.take_os_requests();
        phone_app.click_image(0);
        let ov = phone_app.video_overlay().unwrap();
        assert_eq!(ov.phase, Phase::Failed);
        assert!(!ov.can_download);
        let msg = ov.message.unwrap();
        assert!(
            msg.contains("on phones")
                && msg.contains("terminal app")
                && !msg.contains("Download original"),
            "{msg}"
        );
        assert!(phone_app.take_os_requests().is_empty());
        assert!(video_cmds(&mut phone_cmds).is_empty());
        // Pressing `s` or calling save_video_original on an over-cap card is a no-op and
        // does not fall through to saving the underlying message.
        assert!(!phone_app.can_save());
        phone_app.save_video_original();
        phone_app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('s'),
            KeyModifiers::NONE,
        )));
        assert!(video_cmds(&mut phone_cmds).is_empty());

        // Desktop: 150 MB allowed (limit 250 MB).
        let (mut desk_app, mut desk_cmds) = browser_app(
            vec![
                video_msg("v1", "mid.mp4", Some(mid), Some("video/mp4")),
                video_msg("v2", "huge.mp4", Some(huge), Some("video/mp4")),
                video_msg("v3", "liar.mp4", None, Some("video/mp4")),
            ],
            false,
        );
        desk_app.take_os_requests();
        desk_app.click_image(0);
        assert_eq!(desk_app.video_overlay().unwrap().phase, Phase::Loading);
        assert!(!desk_app.video_overlay().unwrap().can_download);
        assert_eq!(desk_app.take_os_requests(), vec![OsRequest::UnlockVideo]);
        assert_eq!(
            video_cmds(&mut desk_cmds),
            vec!["FetchVideo(video 1, max 250000000)"]
        );
        // While loading, saving does nothing (no parallel second download/decrypt).
        desk_app.save_video_original();
        desk_app.perform(Action::Save);
        assert!(desk_app.take_os_requests().is_empty());
        assert!(video_cmds(&mut desk_cmds).is_empty());

        // Desktop: 300 MB refused before fetch; replaces loading video 1 cleanly.
        desk_app.click_image(1);
        let ov = desk_app.video_overlay().unwrap();
        assert_eq!(ov.phase, Phase::Failed);
        assert!(!ov.can_download);
        let msg = ov.message.unwrap();
        assert!(
            msg.contains("terminal app") && !msg.contains("Download original"),
            "{msg}"
        );
        assert_eq!(desk_app.take_os_requests(), vec![OsRequest::ReleaseVideo]);
        assert_eq!(video_cmds(&mut desk_cmds), vec!["CancelVideo"]);
        desk_app.save_video_original();
        assert!(video_cmds(&mut desk_cmds).is_empty());

        // Unstated size hitting FetchError::TooLarge after download starts releases element.
        desk_app.click_image(2);
        desk_app.take_os_requests();
        video_cmds(&mut desk_cmds);
        desk_app.on_matrix(MatrixEvent::VideoFetched {
            id: 3,
            result: Err(FetchError::TooLarge),
        });
        let ov = desk_app.video_overlay().unwrap();
        assert_eq!(ov.phase, Phase::Failed);
        assert!(!ov.can_download);
        let msg = ov.message.unwrap();
        assert!(
            msg.contains("too large")
                && msg.contains("terminal app")
                && !msg.contains("Download original"),
            "{msg}"
        );
        assert_eq!(desk_app.take_os_requests(), vec![OsRequest::ReleaseVideo]);

        // Under-declared video reports honest "larger than its sender declared" message
        // without falsely blaming the platform size cap.
        desk_app.click_image(2);
        desk_app.take_os_requests();
        video_cmds(&mut desk_cmds);
        desk_app.on_matrix(MatrixEvent::VideoFetched {
            id: 4,
            result: Err(FetchError::LargerThanDeclared),
        });
        let ov = desk_app.video_overlay().unwrap();
        assert_eq!(ov.phase, Phase::Failed);
        assert!(!ov.can_download);
        let msg = ov.message.unwrap();
        assert!(
            msg.contains("larger than its sender declared")
                && !msg.contains("250 MB")
                && !msg.contains("100 MB"),
            "{msg}"
        );
        assert_eq!(desk_app.take_os_requests(), vec![OsRequest::ReleaseVideo]);

        // Busy budget wait bound reports a retryable message.
        desk_app.click_image(2);
        desk_app.take_os_requests();
        video_cmds(&mut desk_cmds);
        desk_app.on_matrix(MatrixEvent::VideoFetched {
            id: 5,
            result: Err(FetchError::Busy),
        });
        let ov = desk_app.video_overlay().unwrap();
        assert_eq!(ov.phase, Phase::Failed);
        assert!(ov.can_download);
        let msg = ov.message.unwrap();
        assert!(msg.contains("Another large download"), "{msg}");
        assert_eq!(desk_app.take_os_requests(), vec![OsRequest::ReleaseVideo]);

        // One without content says so, and may be tried again.
        desk_app.click_image(2);
        desk_app.take_os_requests();
        video_cmds(&mut desk_cmds);
        desk_app.on_matrix(MatrixEvent::VideoFetched {
            id: 6,
            result: Err(FetchError::Empty),
        });
        let ov = desk_app.video_overlay().unwrap();
        assert_eq!(ov.phase, Phase::Failed);
        assert!(ov.can_download);
        assert_eq!(
            ov.message.as_deref(),
            Some("The file of this video is empty.")
        );
        assert_eq!(desk_app.take_os_requests(), vec![OsRequest::ReleaseVideo]);
    }

    #[test]
    fn quicktime_and_matroska_fall_back_to_mp4_and_webm_blobs() {
        let mp4_webm_only = Formats::default()
            .with(Format::Mp4, true)
            .with(Format::Webm, true);
        let (mut app, mut cmds) = browser_app(
            vec![
                video_msg("qt", "iphone.mov", Some(2048), Some("video/quicktime")),
                video_msg("mkv", "clip.mkv", Some(2048), Some("video/x-matroska")),
                video_msg("qt_as_mp4", "relabelled.mov", Some(2048), Some("video/mp4")),
            ],
            false,
        );
        app.set_video_formats(mp4_webm_only);
        app.take_os_requests();

        // Stated QuickTime + sniffed ftypqt  -> allowed and labelled video/mp4.
        app.click_image(0);
        assert_eq!(app.video_overlay().unwrap().phase, Phase::Loading);
        assert_eq!(app.take_os_requests(), vec![OsRequest::UnlockVideo]);
        let mov = b"\0\0\0\x14ftypqt  \x20\x05\x03\x00qt  ".to_vec();
        app.on_matrix(MatrixEvent::VideoFetched {
            id: 1,
            result: Ok(mov.clone().into()),
        });
        assert_eq!(
            app.take_os_requests(),
            vec![OsRequest::PlayVideo {
                id: 1,
                content: mov.clone().into(),
                mime: "video/mp4",
                gif_loop: false,
            }]
        );

        // Stated Matroska + sniffed EBML matroska -> allowed and labelled video/webm.
        app.click_image(1);
        app.take_os_requests();
        let mkv = b"\x1a\x45\xdf\xa3\x42\x82\x88matroska".to_vec();
        app.on_matrix(MatrixEvent::VideoFetched {
            id: 2,
            result: Ok(mkv.clone().into()),
        });
        assert_eq!(
            app.take_os_requests(),
            vec![OsRequest::PlayVideo {
                id: 2,
                content: mkv.into(),
                mime: "video/webm",
                gif_loop: false,
            }]
        );

        // Stated MP4, sniffed ftypqt  -> still labelled video/mp4 on Chrome/Firefox.
        app.click_image(2);
        app.take_os_requests();
        app.on_matrix(MatrixEvent::VideoFetched {
            id: 3,
            result: Ok(mov.clone().into()),
        });
        assert_eq!(
            app.take_os_requests(),
            vec![OsRequest::PlayVideo {
                id: 3,
                content: mov.into(),
                mime: "video/mp4",
                gif_loop: false,
            }]
        );

        // Without MP4 or WebM support, both are refused before fetch with can_download: true.
        video_cmds(&mut cmds);
        app.set_video_formats(Formats::default());
        app.close_video();
        app.take_os_requests();
        app.click_image(0);
        let ov = app.video_overlay().unwrap();
        assert_eq!(ov.phase, Phase::Failed);
        assert!(ov.can_download);
        assert!(ov.message.unwrap().contains("QuickTime"));
        assert!(video_cmds(&mut cmds).is_empty());

        app.click_image(1);
        let ov = app.video_overlay().unwrap();
        assert_eq!(ov.phase, Phase::Failed);
        assert!(ov.can_download);
        assert!(ov.message.unwrap().contains("Matroska"));
        assert!(video_cmds(&mut cmds).is_empty());
    }

    #[test]
    fn stated_and_sniffed_unsupported_codecs_fail_clearly_without_black_box() {
        let formats = Formats::default()
            .with(Format::Mp4, true)
            .with(Format::Webm, true);
        let (mut app, mut cmds) = browser_app(
            vec![
                video_msg("avi", "old.avi", Some(1024), Some("video/x-msvideo")),
                video_msg(
                    "hevc",
                    "hdr.mp4",
                    Some(1024),
                    Some("video/mp4; codecs=\"hvc1.1.6.L93.B0\""),
                ),
                video_msg("disguised", "fake.mp4", Some(1024), Some("video/mp4")),
            ],
            false,
        );
        app.set_video_formats(formats);
        app.take_os_requests();

        // Stated AVI: refused before fetch.
        app.click_image(0);
        let ov = app.video_overlay().unwrap();
        assert_eq!(ov.phase, Phase::Failed);
        assert!(ov.message.unwrap().contains("AVI"));
        assert!(app.take_os_requests().is_empty());
        assert!(video_cmds(&mut cmds).is_empty());

        // Stated HEVC: refused before fetch.
        app.click_image(1);
        let ov = app.video_overlay().unwrap();
        assert_eq!(ov.phase, Phase::Failed);
        assert!(ov.message.unwrap().contains("HEVC"));
        assert!(app.take_os_requests().is_empty());

        // Stated MP4, sniffed AVI bytes: released after fetch, no PlayVideo emitted.
        app.click_image(2);
        app.take_os_requests();
        app.on_matrix(MatrixEvent::VideoFetched {
            id: 3,
            result: Ok(b"RIFF\0\0\0\0AVI LIST".to_vec().into()),
        });
        let ov = app.video_overlay().unwrap();
        assert_eq!(ov.phase, Phase::Failed);
        assert!(ov.message.unwrap().contains("AVI"));
        assert_eq!(app.take_os_requests(), vec![OsRequest::ReleaseVideo]);
    }

    /// A video that lies outside the app's memory is let go of with the last that names it:
    /// one that nobody waits for any more, or that will not be played, leaves nothing.
    #[test]
    fn a_video_nobody_waits_for_is_let_go_of() {
        const MP4: &[u8] = b"\0\0\0\x18ftypisom\0\0\x02\0";
        const AVI: &[u8] = b"RIFF\0\0\0\0AVI LIST";
        type Meanwhile = fn(&mut App);
        struct Case {
            name: &'static str,
            on_phone: bool,
            /// What happened between the click and the answer.
            meanwhile: Meanwhile,
            /// How the answer begins, its size, and the number it answers.
            bytes: &'static [u8],
            size: u64,
            id: u64,
        }
        fn case(name: &'static str, meanwhile: Meanwhile) -> Case {
            Case {
                name,
                on_phone: false,
                meanwhile,
                bytes: MP4,
                size: MP4.len() as u64,
                id: 1,
            }
        }
        let nothing: Meanwhile = |_| {};
        // The same answer once more: the video is with the player already.
        let answered: Meanwhile = |app| {
            app.on_matrix(MatrixEvent::VideoFetched {
                id: 1,
                result: Ok(MP4.to_vec().into()),
            });
            assert!(!matches!(
                app.video.current.as_ref().unwrap().stage,
                Stage::Fetching
            ));
        };
        for Case {
            name,
            on_phone,
            meanwhile,
            bytes,
            size,
            id,
        } in [
            case("closed", |app| app.close_video()),
            case("another is played", |app| app.click_image(1)),
            case("logged out", |app| app.reset_session()),
            case("came already", answered),
            case("no player", |app| app.video.browser = None),
            Case {
                id: 99,
                ..case("never asked for", nothing)
            },
            Case {
                size: crate::video::max_file(false) + 1,
                ..case("too large", nothing)
            },
            Case {
                on_phone: true,
                size: crate::video::max_file(true) + 1,
                ..case("too large for a phone", nothing)
            },
            Case {
                bytes: AVI,
                ..case("a kind that is not played", |app| {
                    app.set_video_formats(Formats::default().with(Format::Mp4, true));
                })
            },
        ] {
            let (mut app, _cmds) = browser_app(
                vec![
                    video_msg("v1", "clip.mp4", Some(4096), Some("video/mp4")),
                    video_msg("v2", "other.mp4", Some(4096), Some("video/mp4")),
                ],
                on_phone,
            );
            app.click_image(0);
            meanwhile(&mut app);
            app.take_os_requests();
            let held = HeldDownload::new(Checked::of_size(bytes, size));
            let is_held = held.watch();
            app.on_matrix(MatrixEvent::VideoFetched {
                id,
                result: Ok(Content::Held(held)),
            });
            assert!(!is_held(), "{name}");
            assert!(
                !app.take_os_requests()
                    .iter()
                    .any(|request| matches!(request, OsRequest::PlayVideo { .. })),
                "{name}"
            );
        }

        // One that is played goes with the request the page takes.
        let (mut app, _cmds) = browser_app(
            vec![video_msg("v1", "clip.mp4", Some(4096), Some("video/mp4"))],
            false,
        );
        app.click_image(0);
        app.take_os_requests();
        let held = HeldDownload::new(Checked::of(MP4));
        let is_held = held.watch();
        app.on_matrix(MatrixEvent::VideoFetched {
            id: 1,
            result: Ok(Content::Held(held)),
        });
        let requests = app.take_os_requests();
        assert!(matches!(
            requests[..],
            [OsRequest::PlayVideo {
                mime: "video/mp4",
                ..
            }]
        ));
        assert!(is_held());
        drop(requests);
        assert!(!is_held());
    }

    /// The player's `Blob` is of the page's own origin: its type is one of ours, or none
    /// where neither the first bytes nor the sender name a kind of video.
    #[test]
    fn a_video_gets_no_type_its_sender_made_up() {
        for (says, expected) in [
            (Some("text/html"), ""),
            (Some("image/svg+xml"), ""),
            (Some("application/xhtml+xml"), ""),
            (Some("video/html"), ""),
            (None, ""),
            (Some("video/mp4; codecs=\"<script>\""), "video/mp4"),
        ] {
            let (mut app, _cmds) =
                browser_app(vec![video_msg("v1", "clip.mp4", Some(4096), says)], false);
            app.click_image(0);
            app.take_os_requests();
            app.on_matrix(MatrixEvent::VideoFetched {
                id: 1,
                result: Ok(Content::Held(HeldDownload::new(Checked::of(
                    b"<html><script>alert(1)</script></html>",
                )))),
            });
            let requests = app.take_os_requests();
            let [OsRequest::PlayVideo { mime, .. }] = requests[..] else {
                panic!("not played: {requests:?}");
            };
            assert_eq!(mime, expected, "says {says:?}");
        }
    }

    #[test]
    fn runtime_refused_and_unsupported_events_and_download_original() {
        let (mut app, mut cmds) = browser_app(
            vec![video_msg("v1", "clip.webm", Some(2048), Some("video/webm"))],
            false,
        );
        app.click_image(0);
        app.on_matrix(MatrixEvent::VideoFetched {
            id: 1,
            result: Ok(b"\x1a\x45\xdf\xa3\x42\x82\x84webm".to_vec().into()),
        });
        app.take_os_requests();

        // Autoplay refused -> TapToPlay (controls stay visible).
        app.on_video(Update {
            id: 1,
            event: Event::Refused,
        });
        assert_eq!(app.video_overlay().unwrap().phase, Phase::TapToPlay);

        // User taps Play -> Ready -> Playing.
        app.on_video(Update {
            id: 1,
            event: Event::Ready,
        });
        assert_eq!(app.video_overlay().unwrap().phase, Phase::Playing);
        assert!(app.video_overlay().unwrap().can_download);

        // While Playing, Download original / Action::Save reuses the existing Blob
        // without triggering a second MatrixCmd::SaveFile fetch/decrypt.
        video_cmds(&mut cmds);
        app.take_os_requests();
        app.save_video_original();
        assert!(video_cmds(&mut cmds).is_empty());
        assert_eq!(
            app.take_os_requests(),
            vec![OsRequest::DownloadVideo {
                name: "clip.webm".to_owned(),
            }]
        );
        assert!(
            app.video_overlay()
                .unwrap()
                .notice
                .unwrap()
                .contains("Downloading clip.webm")
        );
        app.perform(Action::Save);
        assert!(video_cmds(&mut cmds).is_empty());
        assert_eq!(
            app.take_os_requests(),
            vec![OsRequest::DownloadVideo {
                name: "clip.webm".to_owned(),
            }]
        );

        // Runtime decode/0x0 error -> Failed + CloseVideo.
        app.on_video(Update {
            id: 1,
            event: Event::Unsupported,
        });
        let ov = app.video_overlay().unwrap();
        assert_eq!(ov.phase, Phase::Failed);
        assert!(ov.message.unwrap().contains("Download original"));
        assert_eq!(app.take_os_requests(), vec![OsRequest::CloseVideo]);

        // Download original saves the open video and mirrors toast into Overlay::notice.
        video_cmds(&mut cmds);
        app.timeline.selected = None;
        app.save_video_original();
        assert_eq!(
            video_cmds(&mut cmds),
            vec!["SaveFile(Download, open: false)"]
        );
        assert!(
            app.video_overlay()
                .unwrap()
                .notice
                .unwrap()
                .contains("Saving clip.webm")
        );
    }

    #[test]
    fn second_video_replaces_first_and_late_answers_are_ignored() {
        let (mut app, mut cmds) = browser_app(
            vec![
                video_msg("v1", "one.mp4", Some(1024), Some("video/mp4")),
                video_msg("v2", "two.mp4", Some(1024), Some("video/mp4")),
            ],
            false,
        );
        app.click_image(0);
        app.take_os_requests();
        video_cmds(&mut cmds);

        // Replacing loading video 1 with loading video 2.
        app.click_image(1);
        assert_eq!(app.video_overlay().unwrap().id, 2);
        assert_eq!(app.take_os_requests(), vec![OsRequest::UnlockVideo]);
        assert_eq!(
            video_cmds(&mut cmds),
            vec!["FetchVideo(video 2, max 250000000)"]
        );

        // Late fetch result for video 1 is ignored.
        app.on_matrix(MatrixEvent::VideoFetched {
            id: 1,
            result: Ok(b"\0\0\0\x18ftypisom".to_vec().into()),
        });
        assert!(app.take_os_requests().is_empty());
        assert_eq!(app.video_overlay().unwrap().id, 2);

        // Video 2 arrives and plays.
        app.on_matrix(MatrixEvent::VideoFetched {
            id: 2,
            result: Ok(b"\0\0\0\x18ftypisom".to_vec().into()),
        });
        app.take_os_requests();
        app.on_video(Update {
            id: 2,
            event: Event::Ready,
        });

        // Replacing playing video 2 with video 1 emits CloseVideo before UnlockVideo.
        app.click_image(0);
        assert_eq!(
            app.take_os_requests(),
            vec![OsRequest::CloseVideo, OsRequest::UnlockVideo]
        );
        // Late error for video 2 is ignored.
        app.on_video(Update {
            id: 2,
            event: Event::Unsupported,
        });
        assert_eq!(app.video_overlay().unwrap().phase, Phase::Loading);

        // Closing loading video 3 cancels fetch and releases element.
        video_cmds(&mut cmds);
        app.close_video();
        assert!(!app.video_open());
        assert_eq!(video_cmds(&mut cmds), vec!["CancelVideo"]);
        assert_eq!(app.take_os_requests(), vec![OsRequest::ReleaseVideo]);

        // Late fetch for closed video 3 is ignored.
        app.on_matrix(MatrixEvent::VideoFetched {
            id: 3,
            result: Ok(b"\0\0\0\x18ftypisom".to_vec().into()),
        });
        assert!(!app.video_open());
        assert!(app.take_os_requests().is_empty());
    }

    #[test]
    fn closes_on_room_change_deleted_message_and_logout_and_redacts_debug() {
        let (mut app, _) = browser_app(
            vec![video_msg(
                "v1",
                "private-family.mp4",
                Some(1024),
                Some("video/mp4"),
            )],
            false,
        );
        app.click_image(0);
        let dbg = format!("{:?}", app.video);
        assert!(!dbg.contains("private-family"), "{dbg}");
        assert!(!dbg.contains("mxc://"), "{dbg}");

        // Switching rooms closes video.
        app.perform(Action::OpenRoom(1));
        assert!(!app.video_open());

        // Deleting message closes video on tick.
        app.perform(Action::OpenRoom(0));
        app.click_image(0);
        assert!(app.video_open());
        app.rooms[0].messages[0].kind = MsgKind::Redacted;
        app.rooms[0].messages[0].file = None;
        app.on_tick();
        assert!(!app.video_open());

        // Logout / session reset closes video.
        app.rooms[0].messages[0] = video_msg("v2", "two.mp4", Some(1024), Some("video/mp4"));
        app.click_image(0);
        assert!(app.video_open());
        app.reset_session();
        assert!(!app.video_open());
    }

    /// The page may not have had its turn since it was last asked for something: it closes the
    /// session's video, and begins or saves none.
    #[test]
    fn a_session_that_ends_leaves_no_video_to_play() {
        type Asked = fn(&mut App);
        fn come(app: &mut App) {
            app.take_os_requests();
            app.on_matrix(MatrixEvent::VideoFetched {
                id: 1,
                result: Ok(b"\0\0\0\x18ftypisom\0\0\x02\0".to_vec().into()),
            });
        }
        let clicked: Asked = |_| {};
        let saved: Asked = |app| {
            come(app);
            app.take_os_requests();
            app.on_video(Update {
                id: 1,
                event: Event::Ready,
            });
            app.save_video_original();
        };
        for (asked, then) in [
            (clicked, OsRequest::ReleaseVideo),
            (come, OsRequest::CloseVideo),
            (saved, OsRequest::CloseVideo),
        ] {
            let message = video_msg("v1", "clip.mp4", Some(4096), Some("video/mp4"));
            let (mut app, _commands) = browser_app(vec![message], false);
            app.click_image(0);
            asked(&mut app);
            app.on_matrix(MatrixEvent::NeedLogin { reason: None });
            let mut told = app.take_os_requests();
            told.retain(|it| *it != OsRequest::ClearNoticeIcons);
            assert_eq!(told, [then]);
        }
    }

    /// A click on a notification shows what it is about: a video of the timeline
    /// playing over the room makes way, as a picture does, also when the room is the
    /// open one (nothing else moves then) and for the list of saved messages.
    #[test]
    fn a_notification_clicked_closes_a_video_of_the_timeline() {
        let (mut app, _) = browser_app(
            vec![video_msg("v1", "clip.mp4", Some(1024), Some("video/mp4"))],
            false,
        );
        app.click_image(0);
        assert!(app.video_open());
        app.take_os_requests();
        app.on_notice_click("!alpha", None);
        assert!(!app.video_open());
        assert!(app.take_os_requests().contains(&OsRequest::ReleaseVideo));
        assert_eq!(app.room_id().as_deref(), Some("!alpha"));

        // The notification that stood for several reminders.
        app.click_image(0);
        assert!(app.video_open());
        app.on_notice_click("", None);
        assert!(!app.video_open());
        assert!(matches!(app.modal, Some(crate::modal::Modal::Saved(_))));
    }

    #[test]
    fn demo_mode_and_missing_video_element_behave_cleanly() {
        let mut demo = App::demo();
        demo.set_platform(Platform::Browser);
        demo.set_video_formats(Formats::ALL);
        demo.rooms[0]
            .messages
            .push(video_msg("v1", "clip.mp4", Some(1024), Some("video/mp4")));
        let idx = demo.rooms[0].messages.len() - 1;
        demo.click_image(idx);
        assert!(!demo.video_open());
        assert!(demo.toast.unwrap().0.contains("demo"));

        let (mut no_el, mut cmds) = browser_app(
            vec![video_msg("v1", "clip.mp4", Some(1024), Some("video/mp4"))],
            false,
        );
        no_el.video.browser = None;
        no_el.take_os_requests();
        no_el.click_image(0);
        assert!(!no_el.video_open());
        assert!(no_el.video_overlay().is_none());
        assert_eq!(
            no_el.toast.as_ref().map(|(t, _)| t.as_str()),
            Some(NO_BROWSER_VIDEO_TOAST)
        );
        assert!(no_el.take_os_requests().is_empty());
        assert!(video_cmds(&mut cmds).is_empty());
    }

    #[test]
    fn video_overlay_and_os_request_debug_redact_bytes_and_names() {
        for content in [
            b"secret-video-bytes".to_vec().into(),
            Content::Held(HeldDownload::new(Checked::of(b"secret-video-bytes"))),
        ] {
            let req = OsRequest::PlayVideo {
                id: 5,
                content,
                mime: "video/webm",
                gif_loop: false,
            };
            assert_eq!(
                format!("{req:?}"),
                "PlayVideo { id: 5, bytes_len: 18, mime: \"video/webm\", gif_loop: false }"
            );
        }
        assert_eq!(format!("{:?}", OsRequest::UnlockVideo), "UnlockVideo");
        assert_eq!(format!("{:?}", OsRequest::ReleaseVideo), "ReleaseVideo");
        assert_eq!(
            format!(
                "{:?}",
                OsRequest::DownloadVideo {
                    name: "secret-clip.mp4".to_owned(),
                }
            ),
            "DownloadVideo"
        );
        assert_eq!(format!("{:?}", OsRequest::CloseVideo), "CloseVideo");
    }

    #[test]
    fn timeline_video_closes_when_edited_to_file_or_picture_but_not_another_video() {
        let (mut app, _) = browser_app(
            vec![video_msg("v1", "clip.mp4", Some(1024), Some("video/mp4"))],
            false,
        );
        app.click_image(0);
        assert!(app.video_open());

        // Edited into another video: stays open.
        app.rooms[0].messages[0]
            .file
            .as_mut()
            .expect("video file")
            .name = "clip-v2.mp4".to_owned();
        app.on_tick();
        assert!(app.video_open());

        // Edited into a non-video file (m.file): file is still Some, but !is_video() closes it.
        app.rooms[0].messages[0]
            .file
            .as_mut()
            .expect("attachment")
            .kind = MediaKind::File;
        app.on_tick();
        assert!(!app.video_open());

        // Edited into a picture (m.image): closes it as well.
        app.rooms[0].messages[0] = video_msg("v2", "two.mp4", Some(1024), Some("video/mp4"));
        app.click_image(0);
        assert!(app.video_open());
        let mut picture = crate::gallery::testing::with_picture("$v2", 1_796_731_200_000);
        picture.id = "v2".to_owned();
        app.rooms[0].messages[0] = picture;
        app.on_tick();
        assert!(!app.video_open());
    }

    #[test]
    fn browser_voice_and_video_are_mutually_exclusive() {
        use std::time::Duration;

        use crate::audio::record::{RecordControl, RecordEvent, RecordUpdate, Recording};
        use crate::audio::{Control as AudioControl, Formats as AudioFormats};
        use crate::modal::Setting;

        let (mut app, _cmds) = browser_app(
            vec![video_msg("v1", "clip.mp4", Some(1024), Some("video/mp4"))],
            false,
        );
        app.set_audio_formats(AudioFormats::default().with(crate::audio::Format::OggOpus, true));
        app.set_voice_recording_supported(true);
        app.change_setting(Setting::RecordVoice, 0);
        app.take_os_requests();

        // 1. Opening a video while recording stops the recording cleanly (keeps draft),
        //    drains RecordControl::Stop strictly BEFORE UnlockVideo, and does NOT
        //    steal focus back to Composer when the saved recording finishes under video.
        app.set_focus(Pane::Timeline);
        app.timeline.selected = Some(0);
        app.perform(Action::RecordVoice);
        let rec_id = match app.take_os_requests().as_slice() {
            [OsRequest::StartRecording { id, .. }] => *id,
            other => panic!("expected StartRecording, got {other:?}"),
        };
        app.on_recording(RecordUpdate {
            id: rec_id,
            event: RecordEvent::Started,
        });
        assert!(app.open_video(0));
        assert!(app.video_open());
        let reqs = app.take_os_requests();
        let stop_rec_pos = reqs
            .iter()
            .position(|r| {
                *r == OsRequest::RecordControl {
                    id: rec_id,
                    control: RecordControl::Stop,
                }
            })
            .expect("RecordControl::Stop emitted");
        let unlock_pos = reqs
            .iter()
            .position(|r| *r == OsRequest::UnlockVideo)
            .expect("UnlockVideo emitted");
        assert!(
            stop_rec_pos < unlock_pos,
            "must stop before UnlockVideo: {reqs:?}"
        );

        // Deliver finished voice draft while video overlay is still open.
        let mut ogg = b"OggS".to_vec();
        ogg.resize(40, 0);
        app.on_recording(RecordUpdate {
            id: rec_id,
            event: RecordEvent::Done(Recording::from_bytes(
                ogg,
                Duration::from_secs(2),
                vec![100, 400],
                false,
                false,
            )),
        });
        assert_eq!(app.attachments().len(), 1);
        assert_eq!(app.focus, Pane::Timeline);
        assert_eq!(app.timeline.selected, Some(0));

        // Pre-frame stale clicks on mic / waiting voice play are ignored while video is open.
        app.press_mic();
        assert!(app.video_open() && app.recording().is_none());
        app.play_voice_note_at(0);
        assert!(app.video_open() && app.playback_bar().is_none());
        assert!(app.take_os_requests().is_empty());

        // 2. Previewing the waiting voice draft closes the open video overlay (dropping it
        //    without popping Gallery back up).
        app.perform(Action::PlayVoiceNote);
        assert!(!app.video_open());
        let reqs = app.take_os_requests();
        assert!(reqs.contains(&OsRequest::ReleaseVideo));
        let preview_id = reqs
            .iter()
            .find_map(|r| match r {
                OsRequest::PlayVoicePreview { id, .. } => Some(*id),
                _ => None,
            })
            .expect("expected PlayVoicePreview");

        // 3. Opening a video while a voice draft preview plays stops the preview
        //    strictly BEFORE UnlockVideo.
        assert!(app.open_video(0));
        assert!(app.video_open());
        let reqs = app.take_os_requests();
        let stop_audio_pos = reqs
            .iter()
            .position(|r| {
                *r == OsRequest::AudioControl {
                    id: preview_id,
                    control: AudioControl::Stop,
                }
            })
            .expect("AudioControl::Stop emitted");
        let unlock_pos2 = reqs
            .iter()
            .position(|r| *r == OsRequest::UnlockVideo)
            .expect("UnlockVideo emitted");
        assert!(
            stop_audio_pos < unlock_pos2,
            "must stop before UnlockVideo: {reqs:?}"
        );

        // 4. Direct Action::RecordVoice while a video overlay is open (e.g. phone key
        //    bar Rec tap) does NOT kill the video or start recording behind it; closing
        //    the video first (or via Command Palette) lets recording start cleanly.
        app.perform(Action::RecordVoice);
        assert!(app.video_open());
        assert!(app.recording().is_none());
        assert!(app.take_os_requests().is_empty());
        app.close_video();
        app.take_os_requests();

        app.perform(Action::RecordVoice);
        let reqs = app.take_os_requests();
        let rec_id2 = reqs
            .iter()
            .find_map(|r| match r {
                OsRequest::StartRecording { id, .. } => Some(*id),
                _ => None,
            })
            .expect("expected StartRecording");
        app.on_recording(RecordUpdate {
            id: rec_id2,
            event: RecordEvent::Started,
        });

        // 5. Playing a video from the gallery (`open_gallery_video` -> `start_video`)
        //    stops any running voice recording strictly BEFORE UnlockVideo.
        let gallery_file = video_msg("v2", "gal.mp4", Some(2048), Some("video/mp4"))
            .file
            .unwrap();
        assert!(app.open_gallery_video("!beta".to_owned(), "$v2".to_owned(), gallery_file, true));
        assert!(app.video_open());
        let reqs = app.take_os_requests();
        let stop_rec2_pos = reqs
            .iter()
            .position(|r| {
                *r == OsRequest::RecordControl {
                    id: rec_id2,
                    control: RecordControl::Stop,
                }
            })
            .expect("RecordControl::Stop emitted");
        let unlock_gal_pos = reqs
            .iter()
            .position(|r| *r == OsRequest::UnlockVideo)
            .expect("UnlockVideo emitted");
        assert!(
            stop_rec2_pos < unlock_gal_pos,
            "must stop before UnlockVideo: {reqs:?}"
        );

        // Finish the stopped recording so `audio.take` clears before starting draft playback.
        app.on_recording(RecordUpdate {
            id: rec_id2,
            event: RecordEvent::Cancelled,
        });

        // Starting audio playback while a Gallery video is open drops the video and
        // clears `gallery_behind` without bouncing back into Gallery.
        app.gallery_behind = Some(Box::new(crate::gallery::GalleryPopup::new(
            "!beta".to_owned(),
            "Beta".to_owned(),
            Vec::new(),
            crate::gallery::Walk::Start,
        )));
        app.perform(Action::PlayVoiceNote);
        assert!(!app.video_open());
        assert!(app.gallery_behind.is_none());
        assert!(app.modal.is_none() && !app.images.viewer_open());
        assert!(app.take_os_requests().contains(&OsRequest::ReleaseVideo));
    }

    /// `App::binds` in video mode follows a rebound `Action::Save` key (true for the
    /// new key, false for the old default `s`, and false for native `<video>` controls).
    #[test]
    fn video_binds_follows_rebound_save_key() {
        let (mut app, _cmds) = browser_app(
            vec![video_msg("v1", "clip.mp4", Some(4096), Some("video/mp4"))],
            false,
        );
        assert!(app.open_video(0));
        let id = app.video.current.as_ref().unwrap().id;
        app.on_video_fetched(id, Ok(b"\0\0\0\x18ftypisom\0\0\x02\0".to_vec().into()));
        app.on_video(Update {
            id,
            event: Event::Ready,
        });
        app.take_os_requests();

        let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        assert!(app.binds(key('s')));
        assert!(!app.binds(key('d')));
        assert!(!app.binds(key(' ')));

        app.keymap.apply_rebind(
            Context::Timeline,
            Action::Save,
            KeyCode::Char('d'),
            KeyModifiers::NONE,
        );
        assert!(app.binds(key('d')));
        assert!(!app.binds(key('s')));
        assert!(!app.binds(key(' ')));

        // Once, however long it is held.
        app.on_event(InputEvent::Key(key('d')));
        for _ in 0..3 {
            let kind = KeyEventKind::Repeat;
            app.on_event(InputEvent::Key(KeyEvent { kind, ..key('d') }));
        }
        let requests = app.take_os_requests();
        let saves = |req: &&OsRequest| matches!(req, OsRequest::DownloadVideo { .. });
        assert_eq!(requests.iter().filter(saves).count(), 1);
    }

    #[test]
    fn a_held_key_that_opened_a_video_leaves_it_open_and_the_next_press_closes_it() {
        let clip = video_msg("v1", "clip.mp4", Some(4096), Some("video/mp4"));
        let (mut app, _cmds) = browser_app(vec![clip], false);
        let q = KeyCode::Char('q');
        app.keymap
            .apply_rebind(Context::Timeline, Action::Open, q, KeyModifiers::NONE);
        app.focus = Pane::Timeline;
        app.timeline.selected = Some(0);
        let press = KeyEvent::new(q, KeyModifiers::NONE);
        let held = KeyEvent {
            kind: KeyEventKind::Repeat,
            ..press
        };
        let hold = |app: &mut App| {
            for key in [press, held, held, held] {
                app.on_event(InputEvent::Key(key));
            }
        };
        hold(&mut app);
        assert!(app.video_open());
        hold(&mut app);
        assert!(!app.video_open());
        // One that is held says nothing to a video that something else opened, either.
        assert!(app.open_video(0));
        app.on_event(InputEvent::Key(held));
        assert!(app.video_open());
    }

    #[test]
    fn over_a_video_the_help_opens_by_the_key_it_is_bound_to() {
        let clip = video_msg("v1", "clip.mp4", Some(4096), Some("video/mp4"));
        let (mut app, _cmds) = browser_app(vec![clip], false);
        assert!(app.open_video(0));
        let key = |n| KeyEvent::new(KeyCode::F(n), KeyModifiers::NONE);
        assert!(app.binds(key(1)));
        let help = (Context::Global, Action::ToggleHelp);
        app.keymap
            .apply_rebind(help.0, help.1, KeyCode::F(5), KeyModifiers::NONE);
        assert!(!app.binds(key(1)) && app.binds(key(5)));
        app.on_event(InputEvent::Key(key(1)));
        assert!(!app.help_open);
        app.on_event(InputEvent::Key(key(5)));
        assert!(app.help_open);
    }
}
