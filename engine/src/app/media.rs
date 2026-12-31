//! Pictures in the app: fetching what the timeline shows, and the viewer.
//!
//! In here is what goes between the pictures' store (`images.rs` at the root of the engine), the
//! worker, which fetches them, and the shell, which shows them. The viewer over the whole window is
//! in `viewer.rs`, and going from one picture to the next in it in `stepping.rs`.

mod stepping;
mod viewer;

#[cfg(not(target_family = "wasm"))]
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::*;
#[cfg(not(target_family = "wasm"))]
use crate::images::{EncodeDone, Graphics, ImageStore};
use crate::model::{ImageInfo, Message, MsgKind, SendState};

pub(super) use viewer::{PALETTE_MESSAGE_CHANGED, PALETTE_MESSAGE_GONE, viewer_step};
pub(crate) use viewer::{TimelineViewer, ViewerNav};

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
}

#[cfg(test)]
mod tests;
