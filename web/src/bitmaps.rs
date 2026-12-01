//! Browser picture decoding via `createImageBitmap` and offscreen `<canvas>` sampling.
//!
//! Message pictures stay out of wasm linear memory: the worker verifies headers with
//! `imagesize`, the shell decodes compressed bytes into an `ImageBitmap` sized to
//! `target` via single-axis resize options (with a Safari < 17 / EXIF offscreen-canvas
//! fallback), stores bitmaps by opaque `u64` id, samples tiny RGBA buffers on demand for
//! half-blocks, and `.close()`s bitmaps immediately on eviction, close, or logout.

use matrix_rat_engine::engine::fit_within;

/// Single-axis resize instruction passed to `ImageBitmapOptions` so `createImageBitmap`
/// preserves aspect ratio even if EXIF orientation swaps width and height.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeAxis {
    Width(u32),
    Height(u32),
}

/// Chooses the single dominant resize axis for `createImageBitmap(..., opts)`.
pub fn single_axis_resize(target: (u32, u32)) -> ResizeAxis {
    let (w, h) = (target.0.max(1), target.1.max(1));
    if w >= h {
        ResizeAxis::Width(w)
    } else {
        ResizeAxis::Height(h)
    }
}

/// Whether a decoded bitmap `(bw, bh)` exceeds `target` on either axis (e.g. Safari < 17
/// ignoring `ImageBitmapOptions`, or an EXIF-rotated image whose axes swapped).
pub fn needs_rescale(actual: (u32, u32), target: (u32, u32)) -> bool {
    actual.0 > target.0.max(1) || actual.1 > target.1.max(1)
}

/// Computes the exact aspect-preserving dimensions fitting `actual` inside `target`.
pub fn rescale_size(actual: (u32, u32), target: (u32, u32)) -> (u32, u32) {
    fit_within(actual, target)
}

#[cfg(target_family = "wasm")]
mod dom_impl {
    use std::collections::{HashMap, VecDeque};

    use js_sys::{Array, Uint8Array};
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{
        Blob, BlobPropertyBag, CanvasRenderingContext2d, HtmlCanvasElement, ImageBitmap,
        ImageBitmapOptions, ResizeQuality, Window,
    };

    use super::{ResizeAxis, needs_rescale, rescale_size, single_axis_resize};
    use crate::dom;

    pub(crate) const MAX_CONCURRENT_DECODES: usize = 2;

    pub(crate) struct DecodeJob {
        pub id: u64,
        pub bytes: Vec<u8>,
        pub mime: &'static str,
        pub target: (u32, u32),
    }

    #[derive(Default)]
    pub(crate) struct DecodeQueue {
        active: usize,
        pending: VecDeque<DecodeJob>,
        generation: u64,
    }

    impl DecodeQueue {
        pub(crate) fn enqueue(&mut self, job: DecodeJob) {
            self.pending.push_back(job);
        }

        pub(crate) fn pop_ready(&mut self) -> Option<(u64, DecodeJob)> {
            if self.active >= MAX_CONCURRENT_DECODES {
                return None;
            }
            let job = self.pending.pop_front()?;
            self.active += 1;
            Some((self.generation, job))
        }

        pub(crate) fn finish_one(&mut self) {
            self.active = self.active.saturating_sub(1);
        }

        pub(crate) fn clear(&mut self) {
            self.pending.clear();
            self.generation = self.generation.wrapping_add(1);
        }

        pub(crate) fn generation(&self) -> u64 {
            self.generation
        }
    }

    #[derive(Default)]
    pub(crate) struct BitmapStore {
        bitmaps: HashMap<u64, ImageBitmap>,
        scratch: Option<HtmlCanvasElement>,
    }

    impl BitmapStore {
        pub(crate) fn insert(&mut self, id: u64, bitmap: ImageBitmap) {
            if let Some(old) = self.bitmaps.insert(id, bitmap) {
                old.close();
            }
        }

        pub(crate) fn sample_rgba(
            &mut self,
            id: u64,
            max: (u32, u32),
        ) -> Option<(u32, u32, Vec<u8>)> {
            let bitmap = self.bitmaps.get(&id)?;
            let (bw, bh) = (bitmap.width(), bitmap.height());
            if bw == 0 || bh == 0 {
                return None;
            }
            let (sw, sh) = rescale_size((bw, bh), max);
            let canvas = match self.scratch.as_ref() {
                Some(el) => el,
                None => {
                    let doc = dom::document()?;
                    let el: HtmlCanvasElement =
                        doc.create_element("canvas").ok()?.dyn_into().ok()?;
                    self.scratch.insert(el)
                }
            };
            canvas.set_width(sw);
            canvas.set_height(sh);
            let sampled = (|| -> Option<(u32, u32, Vec<u8>)> {
                let ctx_opts = js_sys::Object::new();
                let _ = js_sys::Reflect::set(
                    &ctx_opts,
                    &JsValue::from_str("willReadFrequently"),
                    &JsValue::TRUE,
                );
                let ctx: CanvasRenderingContext2d = canvas
                    .get_context_with_context_options("2d", &ctx_opts)
                    .ok()??
                    .dyn_into()
                    .ok()?;
                ctx.clear_rect(0.0, 0.0, f64::from(sw), f64::from(sh));
                ctx.set_image_smoothing_enabled(true);
                let _ = js_sys::Reflect::set(
                    ctx.as_ref(),
                    &JsValue::from_str("imageSmoothingQuality"),
                    &JsValue::from_str("high"),
                );
                ctx.draw_image_with_image_bitmap_and_dw_and_dh(
                    bitmap,
                    0.0,
                    0.0,
                    f64::from(sw),
                    f64::from(sh),
                )
                .ok()?;
                let img = ctx
                    .get_image_data(0.0, 0.0, f64::from(sw), f64::from(sh))
                    .ok()?;
                Some((sw, sh, img.data().0))
            })();
            // Immediately drop the temporary 2D canvas backing buffer.
            canvas.set_width(0);
            canvas.set_height(0);
            sampled
        }

        pub(crate) fn release(&mut self, ids: &[u64]) {
            for id in ids {
                if let Some(bitmap) = self.bitmaps.remove(id) {
                    bitmap.close();
                }
            }
        }

        pub(crate) fn clear(&mut self) {
            for (_, bitmap) in self.bitmaps.drain() {
                bitmap.close();
            }
            if let Some(scratch) = self.scratch.take() {
                scratch.set_width(0);
                scratch.set_height(0);
            }
        }
    }

    pub(crate) async fn decode_bitmap(
        bytes: Vec<u8>,
        mime: &'static str,
        target: (u32, u32),
    ) -> Result<ImageBitmap, String> {
        let window = dom::window().ok_or_else(|| "could not be loaded".to_owned())?;
        let blob = make_blob(&bytes, mime)?;
        drop(bytes);

        let bitmap = decode_blob_with_options(&window, &blob, target).await?;
        let (bw, bh) = (bitmap.width(), bitmap.height());
        if bw == 0 || bh == 0 {
            bitmap.close();
            return Err("the file is damaged".to_owned());
        }
        if needs_rescale((bw, bh), target) {
            let scaled = rescale_size((bw, bh), target);
            return rescale_bitmap_via_canvas(&window, bitmap, scaled).await;
        }
        Ok(bitmap)
    }

    fn make_blob(bytes: &[u8], mime: &'static str) -> Result<Blob, String> {
        let parts = Array::of1(&Uint8Array::from(bytes));
        let bag = BlobPropertyBag::new();
        bag.set_type(mime);
        Blob::new_with_u8_array_sequence_and_options(&parts, &bag)
            .map_err(|_| "could not be loaded".to_owned())
    }

    async fn decode_blob_with_options(
        window: &Window,
        blob: &Blob,
        target: (u32, u32),
    ) -> Result<ImageBitmap, String> {
        let opts = ImageBitmapOptions::new();
        opts.set_resize_quality(ResizeQuality::High);
        match single_axis_resize(target) {
            ResizeAxis::Width(w) => opts.set_resize_width(w),
            ResizeAxis::Height(h) => opts.set_resize_height(h),
        }
        if let Ok(promise) =
            window.create_image_bitmap_with_blob_and_image_bitmap_options(blob, &opts)
            && let Ok(val) = JsFuture::from(promise).await
            && let Ok(bitmap) = val.dyn_into::<ImageBitmap>()
        {
            return Ok(bitmap);
        }
        // Fallback for browsers lacking `ImageBitmapOptions` resize support (Safari < 17).
        let promise = window
            .create_image_bitmap_with_blob(blob)
            .map_err(|_| "could not be loaded".to_owned())?;
        let val = JsFuture::from(promise)
            .await
            .map_err(|_| "could not be loaded".to_owned())?;
        val.dyn_into::<ImageBitmap>()
            .map_err(|_| "could not be loaded".to_owned())
    }

    async fn rescale_bitmap_via_canvas(
        window: &Window,
        source: ImageBitmap,
        (rw, rh): (u32, u32),
    ) -> Result<ImageBitmap, String> {
        let Some(doc) = dom::document() else {
            source.close();
            return Err("could not be loaded".to_owned());
        };
        let Ok(el) = doc.create_element("canvas") else {
            source.close();
            return Err("could not be loaded".to_owned());
        };
        let Ok(canvas) = el.dyn_into::<HtmlCanvasElement>() else {
            source.close();
            return Err("could not be loaded".to_owned());
        };
        canvas.set_width(rw);
        canvas.set_height(rh);
        let drew = (|| -> Option<()> {
            let ctx: CanvasRenderingContext2d = canvas.get_context("2d").ok()??.dyn_into().ok()?;
            ctx.set_image_smoothing_enabled(true);
            let _ = js_sys::Reflect::set(
                ctx.as_ref(),
                &JsValue::from_str("imageSmoothingQuality"),
                &JsValue::from_str("high"),
            );
            ctx.draw_image_with_image_bitmap_and_dw_and_dh(
                &source,
                0.0,
                0.0,
                f64::from(rw),
                f64::from(rh),
            )
            .ok()
        })();
        // Close the oversized source bitmap immediately regardless of draw outcome.
        source.close();
        if drew.is_none() {
            canvas.set_width(0);
            canvas.set_height(0);
            return Err("could not be loaded".to_owned());
        }
        let promise_res = window.create_image_bitmap_with_html_canvas_element(&canvas);
        let val_res = match promise_res {
            Ok(promise) => JsFuture::from(promise).await,
            Err(err) => Err(err),
        };
        // Zero the temporary canvas immediately after copying to ImageBitmap.
        canvas.set_width(0);
        canvas.set_height(0);
        let val = val_res.map_err(|_| "could not be loaded".to_owned())?;
        let bitmap = val
            .dyn_into::<ImageBitmap>()
            .map_err(|_| "could not be loaded".to_owned())?;
        if bitmap.width() == 0 || bitmap.height() == 0 {
            bitmap.close();
            return Err("the file is damaged".to_owned());
        }
        Ok(bitmap)
    }
}

#[cfg(target_family = "wasm")]
pub(crate) use dom_impl::{BitmapStore, DecodeJob, DecodeQueue, decode_bitmap};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_axis_resize_picks_dominant_dimension() {
        assert_eq!(single_axis_resize((160, 120)), ResizeAxis::Width(160));
        assert_eq!(single_axis_resize((90, 120)), ResizeAxis::Height(120));
        assert_eq!(single_axis_resize((120, 120)), ResizeAxis::Width(120));
        assert_eq!(single_axis_resize((0, 0)), ResizeAxis::Width(1));
    }

    #[test]
    fn rescale_check_catches_safari_fallback_and_exif_swapped_axes() {
        // Exact match or smaller needs no rescale.
        assert!(!needs_rescale((160, 120), (160, 120)));
        assert!(!needs_rescale((80, 60), (160, 120)));

        // Safari < 17 returned unresized 4032x3024 -> needs rescale to 160x120.
        assert!(needs_rescale((4032, 3024), (160, 120)));
        assert_eq!(rescale_size((4032, 3024), (160, 120)), (160, 120));

        // EXIF-rotated WebP/HEIC produced 480x960 for target (480, 240) -> rescales to (120, 240).
        assert!(needs_rescale((480, 960), (480, 240)));
        assert_eq!(rescale_size((480, 960), (480, 240)), (120, 240));
    }
}
