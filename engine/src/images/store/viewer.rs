//! The full-window view of one picture: which one it shows, the whole file once it is there,
//! and its encoding for the terminal, made on a thread of its own.

use std::sync::Arc;

use super::encoding::{Encoded, encode};
use super::{Entry, ImageStore, State};
use crate::app::OsRequest;
#[cfg(target_family = "wasm")]
use crate::images::BROWSER_THUMBNAIL_PIXELS;
#[cfg(not(target_family = "wasm"))]
use crate::images::THUMBNAIL_PIXELS;
use crate::images::demo::demo_still;
use crate::images::{
    Decoded, Pixels, Request, browser_bitmap_target, browser_skip_download_reason,
};
use crate::model::{ImageInfo, ImageSource};

pub(super) enum ViewerState {
    Loading,
    Failed(String),
    Ready {
        pixels: Option<Pixels>,
        bitmap_id: Option<u64>,
        bitmap_size: Option<(u32, u32)>,
        sample_requested: bool,
    },
}

/// The full-window view of one picture.
pub struct Viewer {
    pub info: ImageInfo,
    pub(super) state: ViewerState,
    /// Pixel size of the file, once known.
    pub original: Option<(u32, u32)>,
    pub(super) encoded: Option<Encoded>,
    /// The size an encoding is under way for on another thread.
    pub(super) encoding: Option<(u16, u16)>,
    /// That encoding is to be thrown away when it arrives.
    pub(super) encoding_stale: bool,
}

/// What the viewer has to show right now.
pub enum ViewerContent<'a> {
    Loading,
    /// The picture is being prepared for this window size.
    Preparing,
    Failed(&'a str),
    Ready(&'a mut Encoded),
}

/// A viewer encoding (or a demo's animation) finished on another thread. The terminal's
/// alone: the browser has no thread to encode on (`App::start_images` is the terminal's).
#[cfg(any(not(target_family = "wasm"), test))]
pub enum EncodeDone {
    Viewer {
        key: String,
        size: (u16, u16),
        encoded: Option<Encoded>,
    },
    /// The frames of one of the demo's pictures: others come from the worker.
    Animation {
        key: String,
        viewer: bool,
        job: crate::images::Job,
        result: Result<Box<crate::images::Animation>, crate::images::Refused>,
    },
}

impl ImageStore {
    pub(super) fn on_full_loaded(&mut self, key: &str, result: Result<Decoded, String>) {
        if !self
            .viewer
            .as_ref()
            .is_some_and(|viewer| viewer.info.key == key)
        {
            return;
        }
        let old_id = self.viewer.as_ref().and_then(|viewer| match viewer.state {
            ViewerState::Ready { bitmap_id, .. } => bitmap_id,
            ViewerState::Loading | ViewerState::Failed(_) => None,
        });
        if let Some(old_id) = old_id {
            self.release_bitmap_id(old_id);
        }
        if let Ok(decoded) = &result {
            self.note_moves(key, decoded.moves);
        }
        let Some(viewer) = self.viewer.as_mut() else {
            return;
        };
        match result {
            Ok(decoded) => {
                // On the terminal `full` always fetches the original file; in the browser
                // it may fetch a bounded server thumbnail, so preserve known original
                // dimensions when larger.
                #[cfg(not(target_family = "wasm"))]
                {
                    viewer.original = Some(decoded.original);
                }
                #[cfg(target_family = "wasm")]
                {
                    viewer.original = Some(match viewer.original {
                        Some(known)
                            if known.0 >= decoded.original.0 && known.1 >= decoded.original.1 =>
                        {
                            known
                        }
                        _ => decoded.original,
                    });
                }
                viewer.state = ViewerState::Ready {
                    pixels: Some(decoded.pixels.clone()),
                    bitmap_id: None,
                    bitmap_size: None,
                    sample_requested: false,
                };
                // A picture that failed between the messages gets a second chance.
                if matches!(
                    self.entries.get(key),
                    Some(Entry {
                        state: State::Failed(_),
                        ..
                    })
                ) {
                    #[cfg(not(target_family = "wasm"))]
                    let (width, height) = THUMBNAIL_PIXELS;
                    #[cfg(target_family = "wasm")]
                    let (width, height) = BROWSER_THUMBNAIL_PIXELS;
                    let small = Arc::new(decoded.pixels.thumbnail(width, height));
                    self.learn(key, decoded.original);
                    self.layout_rev += 1;
                    self.insert(
                        key,
                        State::Ready {
                            pixels: Some(small),
                            encoded: None,
                            bitmap_id: None,
                            bitmap_size: None,
                            sample_requested: false,
                        },
                    );
                }
            }
            Err(reason) => {
                viewer.state = ViewerState::Failed(reason);
            }
        }
    }

    /// The picture the viewer is showing.
    pub fn viewer_info(&self) -> Option<&ImageInfo> {
        self.viewer.as_ref().map(|viewer| &viewer.info)
    }

    pub fn viewer_open(&self) -> bool {
        self.viewer.is_some()
    }

    /// Monotonic generation of the currently open viewer entry, or `None` when closed.
    pub fn viewer_generation(&self) -> Option<u64> {
        self.viewer.is_some().then_some(self.viewer_seq)
    }

    /// Opens the full-window view and asks for the whole file.
    pub fn open_viewer(&mut self, info: &ImageInfo) {
        self.close_viewer();
        self.viewer_seq = self.viewer_seq.wrapping_add(1).max(1);
        self.playing.clear_browser_anim_for_viewer(&info.key);
        let mut viewer = Viewer {
            info: info.clone(),
            state: ViewerState::Loading,
            original: info.dimensions,
            encoded: None,
            encoding: None,
            encoding_stale: false,
        };
        if let Some(reason) = browser_skip_download_reason(self.platform, info) {
            viewer.state = ViewerState::Failed(reason.to_owned());
            self.viewer = Some(viewer);
            return;
        }
        match &info.source {
            ImageSource::Demo => {
                #[cfg(target_family = "wasm")]
                if self.browser_pictures() && info.key == crate::model::DEMO_ANIMATION {
                    let bytes = crate::images::demo::demo_animation(&info.key);
                    if !bytes.is_empty() {
                        viewer.original = Some((240, 160));
                        self.viewer = Some(viewer);
                        self.on_image_bytes(
                            &info.key,
                            true,
                            bytes,
                            "image/gif",
                            (240, 160),
                            (240, 160),
                            true,
                            true,
                        );
                        return;
                    }
                }
                // The demo picture is drawn at any size; natively make it worth a large
                // window, while in the browser half-blocks need far fewer pixels.
                #[cfg(not(target_family = "wasm"))]
                let size = (1280, 720);
                #[cfg(target_family = "wasm")]
                let size = (320, 180);
                viewer.state = ViewerState::Ready {
                    pixels: Some(Arc::new(demo_still(&info.key, size))),
                    bitmap_id: None,
                    bitmap_size: None,
                    sample_requested: false,
                };
                viewer.original =
                    Some(crate::images::demo_animation_pixels(&info.key).unwrap_or((1280, 720)));
            }
            ImageSource::Matrix(media) => self.requests.push(Request {
                key: info.key.clone(),
                media: media.clone(),
                size: info.size,
                full: true,
                max_pixels: self
                    .platform
                    .is_browser()
                    .then(|| self.browser_decode_target(true)),
            }),
        }
        self.viewer = Some(viewer);
    }

    /// Opens the full-window view for something without a picture to load (a video
    /// without a still picture): it shows its name and `why`.
    pub fn open_viewer_without_picture(&mut self, info: &ImageInfo, why: &str) {
        self.close_viewer();
        self.viewer_seq = self.viewer_seq.wrapping_add(1).max(1);
        self.viewer = Some(Viewer {
            info: info.clone(),
            state: ViewerState::Failed(why.to_owned()),
            original: None,
            encoded: None,
            encoding: None,
            encoding_stale: false,
        });
    }

    pub fn close_viewer(&mut self) {
        if let Some(viewer) = self.viewer.take() {
            Self::discard(&mut self.garbage, viewer.encoded);
            if let ViewerState::Ready {
                bitmap_id: Some(id),
                ..
            } = viewer.state
            {
                self.release_bitmap_id(id);
            }
        }
        let cancelled: Vec<u64> = self
            .pending_decodes
            .iter()
            .filter_map(|(&id, p)| p.full.then_some(id))
            .collect();
        for id in cancelled {
            self.pending_decodes.remove(&id);
            self.release_bitmap_id(id);
        }
    }

    /// The pixel size of the picture in the viewer, once it is loaded.
    /// In the browser, half-block cells need far fewer source pixels than kitty graphics,
    /// so we size the viewer to the picture's original dimensions rather than the smaller
    /// decoded thumbnail buffer.
    pub fn viewer_pixels(&self) -> Option<(u32, u32)> {
        let viewer = self.viewer.as_ref()?;
        match &viewer.state {
            #[cfg(not(target_family = "wasm"))]
            ViewerState::Ready {
                pixels: Some(pixels),
                ..
            } => Some((pixels.width(), pixels.height())),
            #[cfg(not(target_family = "wasm"))]
            ViewerState::Ready {
                pixels: None,
                bitmap_size,
                ..
            } => viewer.original.or(*bitmap_size),
            #[cfg(target_family = "wasm")]
            ViewerState::Ready {
                pixels,
                bitmap_size,
                ..
            } => viewer
                .original
                .or(*bitmap_size)
                .or_else(|| pixels.as_ref().map(|p| (p.width(), p.height()))),
            ViewerState::Loading | ViewerState::Failed(_) => None,
        }
    }

    /// What the viewer shows at `size` cells. Starts the encoding for that size if it
    /// is missing; `covered` as for [`ImageStore::inline`].
    pub fn viewer_content(&mut self, size: (u16, u16), covered: bool) -> ViewerContent<'_> {
        let graphics = self.graphics;
        let hold = covered && self.is_kitty();
        let (needs_encoding, need_sample) = match self.viewer.as_ref() {
            Some(Viewer {
                state:
                    ViewerState::Ready {
                        pixels: Some(_), ..
                    },
                encoded,
                encoding,
                ..
            }) => {
                // One encoding at a time: while a window is dragged through many
                // sizes, the next starts when the running one is done.
                (
                    encoded.as_ref().is_none_or(|e| e.size != size) && encoding.is_none() && !hold,
                    None,
                )
            }
            Some(Viewer {
                state:
                    ViewerState::Ready {
                        pixels: None,
                        bitmap_id: Some(id),
                        sample_requested,
                        ..
                    },
                ..
            }) => (false, (!*sample_requested).then_some(*id)),
            _ => (false, None),
        };
        if let Some(bmp_id) = need_sample {
            if let Some(Viewer {
                state:
                    ViewerState::Ready {
                        sample_requested, ..
                    },
                ..
            }) = self.viewer.as_mut()
            {
                *sample_requested = true;
            }
            self.bitmap_requests.push(OsRequest::SampleBitmapRgba {
                id: bmp_id,
                max: browser_bitmap_target(true),
            });
            return ViewerContent::Preparing;
        }
        let id = if needs_encoding { self.fresh_id() } else { 0 };
        #[cfg(any(not(target_family = "wasm"), test))]
        let encoder = self.encoder.clone();
        let Some(viewer) = self.viewer.as_mut() else {
            return ViewerContent::Loading;
        };
        let ready_pixels = match &viewer.state {
            ViewerState::Ready { pixels, .. } => pixels.clone(),
            ViewerState::Loading | ViewerState::Failed(_) => None,
        };
        if let Some(pixels) = ready_pixels
            && needs_encoding
        {
            Self::discard(&mut self.garbage, viewer.encoded.take());
            #[cfg(any(not(target_family = "wasm"), test))]
            match encoder {
                Some(sender) => {
                    viewer.encoding = Some(size);
                    let key = viewer.info.key.clone();
                    spawn_viewer_encode(sender, key, size, move || {
                        encode(&pixels, size, graphics, id)
                    });
                }
                None => {
                    viewer.encoded = encode(&pixels, size, graphics, id);
                    if viewer.encoded.is_none() {
                        viewer.state = ViewerState::Failed("could not be prepared".to_owned());
                    }
                }
            }
            // No thread to encode on in the browser: encode half blocks in place.
            #[cfg(all(target_family = "wasm", not(test)))]
            {
                viewer.encoded = encode(&pixels, size, graphics, id);
                if viewer.encoded.is_none() {
                    viewer.state = ViewerState::Failed("could not be prepared".to_owned());
                }
            }
        }
        match &viewer.state {
            ViewerState::Loading => return ViewerContent::Loading,
            ViewerState::Failed(reason) => return ViewerContent::Failed(reason),
            ViewerState::Ready { .. } => {}
        }
        match viewer.encoded.as_mut() {
            Some(encoded) if encoded.size == size && (encoded.shown || !hold) => {
                ViewerContent::Ready(encoded)
            }
            _ => ViewerContent::Preparing,
        }
    }

    /// An encoding for the viewer (or a demo's animation) arrived from its thread. Returns
    /// what [`ImageStore::on_animation`] does.
    #[cfg(any(not(target_family = "wasm"), test))]
    pub fn on_encoded(&mut self, done: EncodeDone) -> Option<crate::images::Refused> {
        match done {
            EncodeDone::Viewer { key, size, encoded } => {
                self.on_viewer_encoded(&key, size, encoded);
                None
            }
            EncodeDone::Animation {
                key,
                viewer,
                job,
                result,
            } => self.on_animation(&key, viewer, job, result),
        }
    }

    #[cfg(any(not(target_family = "wasm"), test))]
    fn on_viewer_encoded(&mut self, key: &str, size: (u16, u16), made: Option<Encoded>) {
        match self.viewer.as_mut() {
            Some(viewer) if viewer.info.key == key && viewer.encoding == Some(size) => {
                viewer.encoding = None;
                if std::mem::take(&mut viewer.encoding_stale) {
                    // Made before the terminal forgot its pictures; the next draw
                    // starts over.
                    Self::discard(&mut self.garbage, made);
                    return;
                }
                Self::discard(&mut self.garbage, viewer.encoded.take());
                viewer.encoded = made;
                if viewer.encoded.is_none() {
                    viewer.state = ViewerState::Failed("could not be prepared".to_owned());
                }
            }
            // For a viewer that is closed by now.
            _ => Self::discard(&mut self.garbage, made),
        }
    }
}

/// Runs a viewer image-encoding job on its own OS thread with
/// [`crate::crash::catch_unwind_sync`] so a panic inside image encoding never wedges
/// `Viewer::encoding` in `"Preparing…"` or pollutes `WORKER_PANIC_SLOT`.
#[cfg(any(not(target_family = "wasm"), test))]
fn spawn_viewer_encode(
    sender: tokio::sync::mpsc::UnboundedSender<EncodeDone>,
    key: String,
    size: (u16, u16),
    work: impl FnOnce() -> Option<Encoded> + Send + 'static,
) {
    std::thread::spawn(move || {
        let encoded = match crate::crash::catch_unwind_sync(work) {
            Ok(encoded) => encoded,
            Err(_) => {
                tracing::warn!("viewer image encoder panicked");
                None
            }
        };
        let _ = sender.send(EncodeDone::Viewer { key, size, encoded });
    });
}

#[cfg(test)]
mod tests;
