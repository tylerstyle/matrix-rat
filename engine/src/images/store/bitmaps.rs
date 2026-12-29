//! The pictures of messages in the browser: the page decodes them into bitmaps that stay on its
//! side, and the store only knows their numbers and sizes. What size to ask for, what comes
//! back, and which bitmaps the page may free. Where they are drawn is in [`super::placements`].

use std::sync::Arc;

use image::{DynamicImage, RgbaImage};

use super::viewer::ViewerState;
use super::{Entry, ImageStore, State};
use crate::app::OsRequest;
use crate::images::{
    BROWSER_MAX_DECODE_SIDE, BROWSER_THUMBNAIL_PIXELS, DecodeLimits, MAX_COLS, MAX_ROWS,
    browser_bitmap_target,
};

pub(super) struct PendingBrowserDecode {
    pub(super) key: String,
    pub(super) full: bool,
    pub(super) original: (u32, u32),
    pub(super) anim_id: Option<u64>,
}

/// Measured browser cell dimensions, device pixel ratio, and viewport CSS size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct BrowserMetrics {
    pub(super) cell_w: f32,
    pub(super) cell_h: f32,
    pub(super) dpr: f64,
    pub(super) viewport_px: (f64, f64),
}

impl ImageStore {
    /// Updates measured browser cell size, device pixel ratio, and viewport CSS pixel
    /// dimensions. Updates `graphics.font` (bumping `layout_rev` when changed) so
    /// `fit_cells` gives every picture its true aspect-ratio cell box.
    pub fn set_browser_metrics(
        &mut self,
        cell_w: f32,
        cell_h: f32,
        dpr: f64,
        viewport_px: (f64, f64),
    ) {
        if !(cell_w.is_finite() && cell_h.is_finite() && cell_w > 0.0 && cell_h > 0.0) {
            return;
        }
        let dpr = if dpr.is_finite() && dpr > 0.0 {
            dpr
        } else {
            1.0
        };
        let vw = if viewport_px.0.is_finite() && viewport_px.0 > 0.0 {
            viewport_px.0
        } else {
            f64::from(MAX_COLS) * f64::from(cell_w)
        };
        let vh = if viewport_px.1.is_finite() && viewport_px.1 > 0.0 {
            viewport_px.1
        } else {
            f64::from(MAX_ROWS) * f64::from(cell_h)
        };
        let font = (
            cell_w.round().clamp(1.0, f32::from(u16::MAX)) as u16,
            cell_h.round().clamp(1.0, f32::from(u16::MAX)) as u16,
        );
        if self.graphics.font != font {
            self.graphics.font = font;
            self.layout_rev += 1;
        }
        self.browser_metrics = Some(BrowserMetrics {
            cell_w,
            cell_h,
            dpr,
            viewport_px: (vw, vh),
        });
    }

    /// Device-pixel ceiling for browser `createImageBitmap` decoding and server
    /// thumbnails: half-block ceilings when `images = "halfblocks"`, or real cell-box /
    /// window device pixels (capped at [`BROWSER_MAX_DECODE_SIDE`]) when real `<canvas>`
    /// pictures are enabled.
    pub fn browser_decode_target(&self, full: bool) -> (u32, u32) {
        if !self.browser_pictures() {
            return browser_bitmap_target(full);
        }
        let max_side = f64::from(BROWSER_MAX_DECODE_SIDE);
        match self.browser_metrics {
            Some(m) if full => (
                (m.viewport_px.0 * m.dpr).round().clamp(1.0, max_side) as u32,
                (m.viewport_px.1 * m.dpr).round().clamp(1.0, max_side) as u32,
            ),
            Some(m) => (
                (f64::from(MAX_COLS) * f64::from(m.cell_w) * m.dpr)
                    .round()
                    .clamp(1.0, max_side) as u32,
                (f64::from(MAX_ROWS) * f64::from(m.cell_h) * m.dpr)
                    .round()
                    .clamp(1.0, max_side) as u32,
            ),
            None if full => (1280, 720),
            None => (
                (u32::from(MAX_COLS) * u32::from(self.graphics.font.0.max(1)))
                    .min(BROWSER_MAX_DECODE_SIDE),
                (u32::from(MAX_ROWS) * u32::from(self.graphics.font.1.max(1)))
                    .min(BROWSER_MAX_DECODE_SIDE),
            ),
        }
    }

    pub(super) fn release_bitmap_id(&mut self, id: u64) {
        self.released_bitmaps.push(id);
        self.picture_retries.remove(&id);
    }

    /// Releases cached inline browser bitmaps (and halfblocks-sampled inline entries in the
    /// browser) and drops in-flight inline fetches when leaving a room, keeping learned
    /// dimensions, avatars, emotes, and any open viewer intact.
    pub fn release_inline_bitmaps(&mut self) {
        let mut dropped_ids = std::collections::HashSet::new();
        self.pending_decodes.retain(|&id, pending| {
            if !pending.full {
                dropped_ids.insert(id);
                self.released_bitmaps.push(id);
                self.picture_retries.remove(&id);
                if let Some(aid) = pending.anim_id {
                    self.playing.end_browser_anim_decode(aid);
                }
                false
            } else {
                true
            }
        });
        if !dropped_ids.is_empty() {
            self.bitmap_requests.retain(|req| {
                !matches!(
                    req,
                    OsRequest::DecodeImage { id, .. } | OsRequest::SampleBitmapRgba { id, .. }
                        if dropped_ids.contains(id)
                )
            });
        }
        self.requests.retain(|req| req.full);
        let browser = self.platform.is_browser();
        self.entries.retain(|_, entry| match &mut entry.state {
            State::Ready {
                bitmap_id: Some(id),
                encoded,
                ..
            } => {
                let id = *id;
                Self::discard(&mut self.garbage, encoded.take());
                self.released_bitmaps.push(id);
                self.picture_retries.remove(&id);
                false
            }
            State::Ready {
                bitmap_id: None,
                encoded,
                ..
            } if browser => {
                Self::discard(&mut self.garbage, encoded.take());
                false
            }
            State::Loading { .. } => false,
            State::Ready {
                bitmap_id: None, ..
            }
            | State::Failed(_) => true,
        });
    }

    /// Decoded `ImageBitmap` dimensions `(width, height)` for an active browser picture
    /// `id` from [`Self::picture_placements`], or `None` if evicted or unknown.
    pub fn picture_bitmap_size(&self, id: u64) -> Option<(u32, u32)> {
        if id == 0 {
            return None;
        }
        if let Some(viewer) = &self.viewer
            && let ViewerState::Ready {
                bitmap_id: Some(vid),
                bitmap_size,
                ..
            } = viewer.state
            && vid == id
        {
            return bitmap_size;
        }
        self.entries.values().find_map(|entry| match entry.state {
            State::Ready {
                bitmap_id: Some(eid),
                bitmap_size,
                ..
            } if eid == id => bitmap_size,
            State::Loading { .. } | State::Failed(_) | State::Ready { .. } => None,
        })
    }

    /// Receives verified compressed image bytes from the browser worker and emits
    /// `OsRequest::DecodeImage` if the inline or viewer slot is still waiting for `(key, full)`.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors MatrixEvent::ImageBytes fields"
    )]
    pub fn on_image_bytes(
        &mut self,
        key: &str,
        full: bool,
        bytes: Vec<u8>,
        mime: &'static str,
        original: (u32, u32),
        target: (u32, u32),
        moves: bool,
        from_full: bool,
    ) {
        let waiting = if full {
            self.viewer
                .as_ref()
                .is_some_and(|v| v.info.key == key && matches!(v.state, ViewerState::Loading))
        } else {
            matches!(
                self.entries.get(key),
                Some(Entry {
                    state: State::Loading { .. },
                    ..
                })
            )
        };
        if !waiting {
            return;
        }
        let anim_id = if moves {
            self.note_moves(key, true);
            if !self.within_browser_anim_limit(bytes.len()) {
                self.note_browser_too_large(key);
                None
            } else if self.is_browser_anim_unplayable(key) {
                None
            } else {
                let aid = self.anim_id_for(key);
                if self.has_browser_anim_blob(aid) || self.is_browser_anim_no_room(aid) {
                    None
                } else {
                    self.begin_browser_anim_decode(aid);
                    Some(aid)
                }
            }
        } else {
            if from_full {
                self.note_still(key);
            }
            None
        };
        let id = self.next_bitmap_id;
        self.next_bitmap_id = self.next_bitmap_id.wrapping_add(1).max(1);
        self.pending_decodes.insert(
            id,
            PendingBrowserDecode {
                key: key.to_owned(),
                full,
                original,
                anim_id,
            },
        );
        self.bitmap_requests.push(OsRequest::DecodeImage {
            id,
            bytes,
            mime,
            original,
            target,
            anim_id,
        });
    }

    /// Handles the outcome of `OsRequest::DecodeImage` from the browser shell.
    /// Returns `true` when visible store state changed and a redraw is due.
    pub fn on_browser_image_decoded(
        &mut self,
        id: u64,
        result: Result<(u32, u32), String>,
    ) -> bool {
        let Some(pending) = self.pending_decodes.remove(&id) else {
            if result.is_ok() {
                self.released_bitmaps.push(id);
            }
            return false;
        };
        if let Some(aid) = pending.anim_id {
            self.end_browser_anim_decode(aid);
        }
        if pending.full {
            let waiting = self.viewer.as_ref().is_some_and(|v| {
                v.info.key == pending.key && matches!(v.state, ViewerState::Loading)
            });
            if !waiting {
                if result.is_ok() {
                    self.released_bitmaps.push(id);
                }
                return false;
            }
            match result {
                Ok(bitmap_size) => {
                    let reconciled = reconcile_oriented_size(pending.original, bitmap_size);
                    let need_sample = !self.browser_pictures();
                    let old_id = self.viewer.as_ref().and_then(|v| match v.state {
                        ViewerState::Ready { bitmap_id, .. } => bitmap_id,
                        ViewerState::Loading | ViewerState::Failed(_) => None,
                    });
                    if let Some(old_id) = old_id {
                        self.release_bitmap_id(old_id);
                    }
                    let Some(viewer) = self.viewer.as_mut() else {
                        self.release_bitmap_id(id);
                        return false;
                    };
                    viewer.original = Some(match viewer.original {
                        Some(known) if known.0 >= reconciled.0 && known.1 >= reconciled.1 => {
                            reconcile_oriented_size(known, bitmap_size)
                        }
                        _ => reconciled,
                    });
                    viewer.state = ViewerState::Ready {
                        pixels: None,
                        bitmap_id: Some(id),
                        bitmap_size: Some(bitmap_size),
                        sample_requested: need_sample,
                    };
                    if need_sample {
                        self.bitmap_requests.push(OsRequest::SampleBitmapRgba {
                            id,
                            max: browser_bitmap_target(true),
                        });
                    }
                    if matches!(
                        self.entries.get(&pending.key),
                        Some(Entry {
                            state: State::Failed(_),
                            ..
                        })
                    ) {
                        self.entries.remove(&pending.key);
                        self.layout_rev += 1;
                    }
                    true
                }
                Err(reason) => {
                    if let Some(viewer) = self.viewer.as_mut() {
                        viewer.state = ViewerState::Failed(reason);
                    }
                    true
                }
            }
        } else {
            let waiting = matches!(
                self.entries.get(&pending.key),
                Some(Entry {
                    state: State::Loading { .. },
                    ..
                })
            );
            if !waiting {
                if result.is_ok() {
                    self.released_bitmaps.push(id);
                }
                return false;
            }
            self.layout_rev += 1;
            match result {
                Ok(bitmap_size) => {
                    let reconciled = reconcile_oriented_size(pending.original, bitmap_size);
                    let need_sample = !self.browser_pictures();
                    self.learn(&pending.key, reconciled);
                    self.insert(
                        &pending.key,
                        State::Ready {
                            pixels: None,
                            encoded: None,
                            bitmap_id: Some(id),
                            bitmap_size: Some(bitmap_size),
                            sample_requested: need_sample,
                        },
                    );
                    if need_sample {
                        self.bitmap_requests.push(OsRequest::SampleBitmapRgba {
                            id,
                            max: browser_bitmap_target(false),
                        });
                    }
                    true
                }
                Err(reason) => {
                    self.insert(&pending.key, State::Failed(reason));
                    true
                }
            }
        }
    }

    /// Receives small sampled RGBA pixels from the shell (`OsRequest::SampleBitmapRgba`)
    /// for half-block rendering. Returns `true` when an active entry or viewer updated.
    pub fn on_browser_image_rgba(
        &mut self,
        id: u64,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) -> bool {
        let valid_img =
            (width > 0 && height > 0 && !DecodeLimits::BROWSER.exceeds_dimensions(width, height))
                .then(|| RgbaImage::from_raw(width, height, rgba))
                .flatten()
                .map(|img| Arc::new(DynamicImage::ImageRgba8(img)));

        // In halfblocks mode (`!browser_pictures`), the browser `ImageBitmap` was only
        // decoded so it could be sampled into RGBA; release it immediately once sampled
        // so bitmaps do not stay pinned in GPU/browser memory.
        let release_bitmap = !self.browser_pictures();
        if let Some(viewer) = self.viewer.as_mut()
            && let ViewerState::Ready {
                pixels,
                bitmap_id,
                bitmap_size,
                ..
            } = &mut viewer.state
            && *bitmap_id == Some(id)
        {
            let Some(arc) = valid_img else {
                *bitmap_id = None;
                *bitmap_size = None;
                self.released_bitmaps.push(id);
                viewer.state = ViewerState::Failed("could not be loaded".to_owned());
                return true;
            };
            *pixels = Some(Arc::clone(&arc));
            if release_bitmap {
                *bitmap_id = None;
                *bitmap_size = None;
                self.released_bitmaps.push(id);
            }
            viewer.encoded = None;
            let key = viewer.info.key.clone();
            let orig = viewer.original.unwrap_or((width, height));
            if matches!(
                self.entries.get(&key),
                Some(Entry {
                    state: State::Failed(_),
                    ..
                })
            ) {
                let small =
                    Arc::new(arc.thumbnail(BROWSER_THUMBNAIL_PIXELS.0, BROWSER_THUMBNAIL_PIXELS.1));
                self.learn(&key, orig);
                self.layout_rev += 1;
                self.insert(
                    &key,
                    State::Ready {
                        pixels: Some(small),
                        encoded: None,
                        bitmap_id: None,
                        bitmap_size: None,
                        sample_requested: false,
                    },
                );
            }
            return true;
        }

        let matched_key = self
            .entries
            .iter()
            .find_map(|(key, entry)| match &entry.state {
                State::Ready {
                    bitmap_id: Some(eid),
                    ..
                } if *eid == id => Some(key.clone()),
                State::Loading { .. } | State::Failed(_) | State::Ready { .. } => None,
            });
        let Some(key) = matched_key else {
            return false;
        };
        let Some(arc) = valid_img else {
            self.layout_rev += 1;
            self.insert(&key, State::Failed("could not be loaded".to_owned()));
            return true;
        };
        if let Some(Entry {
            state:
                State::Ready {
                    pixels,
                    encoded,
                    bitmap_id,
                    bitmap_size,
                    ..
                },
            ..
        }) = self.entries.get_mut(&key)
        {
            Self::discard(&mut self.garbage, encoded.take());
            *pixels = Some(arc);
            if release_bitmap {
                *bitmap_id = None;
                *bitmap_size = None;
                self.released_bitmaps.push(id);
            }
            self.evict();
            return true;
        }
        false
    }

    /// Drains pending `DecodeImage`, `SampleBitmapRgba`, and `ReleaseImages` requests for
    /// the browser shell.
    pub fn take_os_requests(&mut self) -> Vec<OsRequest> {
        let mut out = std::mem::take(&mut self.bitmap_requests);
        if !self.released_bitmaps.is_empty() {
            out.push(OsRequest::ReleaseImages(std::mem::take(
                &mut self.released_bitmaps,
            )));
        }
        out
    }
}

/// Reconciles header-derived `original` dimensions with the decoded `bitmap_size`
/// returned by `createImageBitmap`: if non-square aspect orientations disagree (e.g. an
/// EXIF-rotated WebP or HEIC whose orientation wasn't parsed in Rust), swaps `original`.
pub fn reconcile_oriented_size(original: (u32, u32), bitmap_size: (u32, u32)) -> (u32, u32) {
    let (ow, oh) = original;
    let (bw, bh) = bitmap_size;
    if (ow > oh && bw < bh) || (ow < oh && bw > bh) {
        (oh, ow)
    } else {
        (ow, oh)
    }
}

#[cfg(test)]
mod tests;
