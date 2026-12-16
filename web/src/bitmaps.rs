//! Browser picture decoding via `createImageBitmap` and offscreen `<canvas>` sampling.
//!
//! Message pictures stay out of wasm linear memory: the worker verifies headers with
//! `imagesize`, the shell decodes compressed bytes into an `ImageBitmap` sized to
//! `target` via single-axis resize options (with a Safari < 17 / EXIF offscreen-canvas
//! fallback), stores bitmaps by opaque `u64` id, samples tiny RGBA buffers on demand for
//! half-blocks, and `.close()`s bitmaps immediately on eviction, close, or logout.

#[cfg(any(target_family = "wasm", test))]
use std::collections::{HashSet, VecDeque};

use matrix_rat_engine::engine::fit_within;

#[cfg(any(target_family = "wasm", test))]
pub(crate) const MAX_CONCURRENT_DECODES: usize = 2;

/// Reduced decode concurrency when the browser ignores or rejects `ImageBitmapOptions`
/// resize (Safari 16.4–16.6), preventing two unresized full-frame bitmaps from coexisting.
#[cfg(any(target_family = "wasm", test))]
pub(crate) const FALLBACK_CONCURRENT_DECODES: usize = 1;

/// Maximum unresized source pixels allowed when falling back to bare
/// `createImageBitmap(blob)` without resize options (12 MP ≈ 48 MiB RGBA). Photos larger
/// than this on Safari < 17 are refused cleanly rather than risking a WebKit OOM reload.
pub const UNRESIZED_FALLBACK_MAX_PIXELS: u64 = 12_000_000;

/// Whether a picture with header-parsed dimensions `original` is small enough to decode
/// safely through the unresized `createImageBitmap(blob)` fallback path.
pub fn can_decode_unresized_fallback(original: (u32, u32)) -> bool {
    original.0 > 0
        && original.1 > 0
        && u64::from(original.0).saturating_mul(u64::from(original.1))
            <= UNRESIZED_FALLBACK_MAX_PIXELS
}

#[cfg(any(target_family = "wasm", test))]
pub(crate) struct DecodeJob {
    pub id: u64,
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub original: (u32, u32),
    pub target: (u32, u32),
}

#[cfg(any(target_family = "wasm", test))]
#[derive(Default)]
pub(crate) struct DecodeQueue {
    active: HashSet<u64>,
    cancelled: HashSet<u64>,
    pending: VecDeque<DecodeJob>,
    generation: u64,
    resize_supported: Option<bool>,
}

#[cfg(any(target_family = "wasm", test))]
impl DecodeQueue {
    pub(crate) fn enqueue(&mut self, job: DecodeJob) {
        self.cancelled.remove(&job.id);
        self.pending.push_back(job);
    }

    /// Records whether the browser honours `ImageBitmapOptions` resize. When `false`,
    /// concurrency drops to [`FALLBACK_CONCURRENT_DECODES`] (`1`).
    pub(crate) fn set_resize_supported(&mut self, supported: bool) {
        self.resize_supported = Some(supported);
    }

    fn concurrency_limit(&self) -> usize {
        if self.resize_supported == Some(false) {
            FALLBACK_CONCURRENT_DECODES
        } else {
            MAX_CONCURRENT_DECODES
        }
    }

    pub(crate) fn pop_ready(&mut self) -> Option<(u64, DecodeJob)> {
        if self.active.len() >= self.concurrency_limit() {
            return None;
        }
        let job = self.pending.pop_front()?;
        self.active.insert(job.id);
        Some((self.generation, job))
    }

    pub(crate) fn cancel(&mut self, ids: &[u64]) {
        if ids.is_empty() {
            return;
        }
        if !self.pending.is_empty() {
            self.pending.retain(|job| !ids.contains(&job.id));
        }
        for &id in ids {
            if self.active.contains(&id) {
                self.cancelled.insert(id);
            }
        }
    }

    pub(crate) fn finish_one(&mut self, id: u64) -> bool {
        self.active.remove(&id);
        self.cancelled.remove(&id)
    }

    pub(crate) fn clear(&mut self) {
        self.pending.clear();
        self.cancelled.clear();
        self.generation = self.generation.wrapping_add(1);
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }
}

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
    use std::cell::{Cell, RefCell};
    use std::collections::{HashMap, VecDeque};
    use std::future::Future;
    use std::pin::Pin;
    use std::rc::Rc;
    use std::task::{Context, Poll, Waker};

    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{
        Blob, CanvasRenderingContext2d, HtmlCanvasElement, ImageBitmap, ImageBitmapOptions,
        ResizeQuality, Window,
    };

    use super::{
        ResizeAxis, can_decode_unresized_fallback, needs_rescale, rescale_size, single_axis_resize,
    };
    use crate::audio_dom::blob_from_bytes;
    use crate::dom;

    /// Single-threaded cancel-safe serialization gate for unresized fallback decodes on
    /// browsers lacking `ImageBitmapOptions` resize support (Safari < 17).
    #[derive(Default)]
    struct FallbackGate {
        busy: Cell<bool>,
        waiters: RefCell<VecDeque<Waker>>,
    }

    struct FallbackGuard(Rc<FallbackGate>);

    impl Drop for FallbackGuard {
        fn drop(&mut self) {
            self.0.busy.set(false);
            for waker in self.0.waiters.borrow_mut().drain(..) {
                waker.wake();
            }
        }
    }

    struct FallbackAcquire(Rc<FallbackGate>);

    impl Future for FallbackAcquire {
        type Output = FallbackGuard;

        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            if !self.0.busy.replace(true) {
                Poll::Ready(FallbackGuard(Rc::clone(&self.0)))
            } else {
                self.0.waiters.borrow_mut().push_back(cx.waker().clone());
                Poll::Pending
            }
        }
    }

    thread_local! {
        static RESIZE_SUPPORTED: Cell<Option<bool>> = const { Cell::new(None) };
        static FALLBACK_GATE: Rc<FallbackGate> = Rc::new(FallbackGate::default());
    }

    /// Cached outcome of the one-time `ImageBitmapOptions` resize capability probe.
    pub(crate) fn resize_supported() -> Option<bool> {
        RESIZE_SUPPORTED.with(Cell::get)
    }

    fn record_resize_supported(supported: bool) {
        RESIZE_SUPPORTED.with(|slot| slot.set(Some(supported)));
    }

    /// Probes once per page whether `createImageBitmap(canvas, { resizeWidth })` actually
    /// resizes a tiny 4×4 canvas to 2 px wide, catching both Safari < 17 rejecting options
    /// and older WebKit silently ignoring them before any large photo is decoded.
    async fn probe_resize_support(window: &Window) -> bool {
        if let Some(known) = resize_supported() {
            return known;
        }
        let supported = async {
            let doc = dom::document()?;
            let canvas: HtmlCanvasElement = doc.create_element("canvas").ok()?.dyn_into().ok()?;
            canvas.set_width(4);
            canvas.set_height(4);
            let opts = ImageBitmapOptions::new();
            opts.set_resize_width(2);
            let promise = window
                .create_image_bitmap_with_html_canvas_element_and_image_bitmap_options(
                    &canvas, &opts,
                )
                .ok();
            let result = match promise {
                Some(p) => JsFuture::from(p).await.ok(),
                None => None,
            };
            canvas.set_width(0);
            canvas.set_height(0);
            let bitmap = result?.dyn_into::<ImageBitmap>().ok()?;
            let resized = bitmap.width() == 2;
            bitmap.close();
            Some(resized)
        }
        .await
        .unwrap_or(false);
        record_resize_supported(supported);
        supported
    }

    #[derive(Default)]
    pub(crate) struct BitmapStore {
        bitmaps: HashMap<u64, ImageBitmap>,
        scratch: Option<HtmlCanvasElement>,
    }

    impl BitmapStore {
        pub(crate) fn get(&self, id: u64) -> Option<&ImageBitmap> {
            self.bitmaps.get(&id)
        }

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
        original: (u32, u32),
        target: (u32, u32),
    ) -> Result<ImageBitmap, String> {
        let blob = make_blob(&bytes, mime)?;
        drop(bytes);
        decode_blob_bitmap(&blob, original, target).await
    }

    /// [`decode_bitmap`] for a `Blob` the page holds already (a picked `File`): nothing of
    /// it passes through wasm memory, and the browser reads it where it keeps it.
    pub(crate) async fn decode_blob_bitmap(
        blob: &Blob,
        original: (u32, u32),
        target: (u32, u32),
    ) -> Result<ImageBitmap, String> {
        let window = dom::window().ok_or_else(|| "could not be loaded".to_owned())?;
        let resize_ok = probe_resize_support(&window).await;
        let (_fallback_guard, bitmap) = if resize_ok {
            match decode_blob_with_options(&window, blob, target).await {
                Ok(bitmap) => (None, bitmap),
                Err(()) => {
                    record_resize_supported(false);
                    decode_blob_unresized_guarded(&window, blob, original).await?
                }
            }
        } else {
            decode_blob_unresized_guarded(&window, blob, original).await?
        };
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
        blob_from_bytes(bytes, mime).ok_or_else(|| "could not be loaded".to_owned())
    }

    async fn decode_blob_with_options(
        window: &Window,
        blob: &Blob,
        target: (u32, u32),
    ) -> Result<ImageBitmap, ()> {
        let opts = ImageBitmapOptions::new();
        opts.set_resize_quality(ResizeQuality::High);
        match single_axis_resize(target) {
            ResizeAxis::Width(w) => opts.set_resize_width(w),
            ResizeAxis::Height(h) => opts.set_resize_height(h),
        }
        let promise = window
            .create_image_bitmap_with_blob_and_image_bitmap_options(blob, &opts)
            .map_err(|_| ())?;
        let val = JsFuture::from(promise).await.map_err(|_| ())?;
        val.dyn_into::<ImageBitmap>().map_err(|_| ())
    }

    /// Fallback for browsers lacking `ImageBitmapOptions` resize support (Safari < 17):
    /// refuses images larger than [`UNRESIZED_FALLBACK_MAX_PIXELS`] (12 MP) before
    /// decoding and serializes fallback decodes one at a time until canvas rescaling
    /// closes the full-size bitmap.
    async fn decode_blob_unresized_guarded(
        window: &Window,
        blob: &Blob,
        original: (u32, u32),
    ) -> Result<(Option<FallbackGuard>, ImageBitmap), String> {
        if !can_decode_unresized_fallback(original) {
            return Err("too large to display in this browser".to_owned());
        }
        let gate = FALLBACK_GATE.with(Rc::clone);
        let guard = FallbackAcquire(gate).await;
        let promise = window
            .create_image_bitmap_with_blob(blob)
            .map_err(|_| "could not be loaded".to_owned())?;
        let val = JsFuture::from(promise)
            .await
            .map_err(|_| "could not be loaded".to_owned())?;
        let bitmap = val
            .dyn_into::<ImageBitmap>()
            .map_err(|_| "could not be loaded".to_owned())?;
        Ok((Some(guard), bitmap))
    }

    /// The oversized bitmap and the canvas it is drawn smaller on: closed and emptied on
    /// every way out, a dropped future's too (an upload's small version is made under a
    /// timeout).
    struct Scratch {
        source: ImageBitmap,
        canvas: Option<HtmlCanvasElement>,
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            self.source.close();
            if let Some(canvas) = &self.canvas {
                canvas.set_width(0);
                canvas.set_height(0);
            }
        }
    }

    /// Decodes an oversized (`> 512×512`) fallback avatar via [`decode_bitmap`] (respecting
    /// Safari < 17's 12 MP unresized fallback cap and serialization), center-crops it to a
    /// square `96×96` offscreen `<canvas>`, and encodes PNG bytes so the `<img>` layer never
    /// binds a multi-megapixel texture to a tiny sidebar slot.
    pub(crate) async fn downscale_avatar_bytes(
        bytes: Vec<u8>,
        mime: &'static str,
        original: (u32, u32),
    ) -> Result<(Vec<u8>, &'static str), String> {
        const AVATAR_SIDE: u32 = 96;
        let bitmap =
            decode_bitmap(bytes, mime, original, (AVATAR_SIDE * 2, AVATAR_SIDE * 2)).await?;
        let mut scratch = Scratch {
            source: bitmap,
            canvas: None,
        };
        let (bw, bh) = (scratch.source.width(), scratch.source.height());
        if bw == 0 || bh == 0 {
            return Err("the file is damaged".to_owned());
        }
        let side = bw.min(bh);
        let sx = (bw - side) / 2;
        let sy = (bh - side) / 2;
        let out = side.clamp(1, AVATAR_SIDE);
        let canvas = dom::document()
            .and_then(|doc| doc.create_element("canvas").ok())
            .and_then(|el| el.dyn_into::<HtmlCanvasElement>().ok())
            .ok_or_else(|| "could not be loaded".to_owned())?;
        scratch.canvas = Some(canvas.clone());
        canvas.set_width(out);
        canvas.set_height(out);
        let drew = (|| -> Option<()> {
            let ctx: CanvasRenderingContext2d = canvas.get_context("2d").ok()??.dyn_into().ok()?;
            ctx.set_image_smoothing_enabled(true);
            let _ = js_sys::Reflect::set(
                ctx.as_ref(),
                &JsValue::from_str("imageSmoothingQuality"),
                &JsValue::from_str("high"),
            );
            ctx.draw_image_with_image_bitmap_and_sw_and_sh_and_dx_and_dy_and_dw_and_dh(
                &scratch.source,
                f64::from(sx),
                f64::from(sy),
                f64::from(side),
                f64::from(side),
                0.0,
                0.0,
                f64::from(out),
                f64::from(out),
            )
            .ok()
        })();
        if drew.is_none() {
            return Err("could not be loaded".to_owned());
        }
        let deadline =
            matrix_rat_engine::engine::Instant::now() + std::time::Duration::from_secs(10);
        let encoded = crate::video_poster_dom::canvas_to_bytes(&canvas, "image/png", 0.9, deadline)
            .await
            .ok_or_else(|| "could not be loaded".to_owned())?;
        drop(scratch);
        Ok((encoded, "image/png"))
    }

    async fn rescale_bitmap_via_canvas(
        window: &Window,
        source: ImageBitmap,
        (rw, rh): (u32, u32),
    ) -> Result<ImageBitmap, String> {
        let mut scratch = Scratch {
            source,
            canvas: None,
        };
        let canvas = dom::document()
            .and_then(|doc| doc.create_element("canvas").ok())
            .and_then(|el| el.dyn_into::<HtmlCanvasElement>().ok())
            .ok_or_else(|| "could not be loaded".to_owned())?;
        scratch.canvas = Some(canvas.clone());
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
                &scratch.source,
                0.0,
                0.0,
                f64::from(rw),
                f64::from(rh),
            )
            .ok()
        })();
        if drew.is_none() {
            return Err("could not be loaded".to_owned());
        }
        let val_res = match window.create_image_bitmap_with_html_canvas_element(&canvas) {
            Ok(promise) => JsFuture::from(promise).await,
            Err(err) => Err(err),
        };
        // Close the oversized source bitmap and zero the temporary canvas only after
        // `createImageBitmap(&canvas)` finishes reading it.
        drop(scratch);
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
pub(crate) use dom_impl::{
    BitmapStore, decode_bitmap, decode_blob_bitmap, downscale_avatar_bytes, resize_supported,
};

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

    #[test]
    fn decode_queue_cancel_prunes_pending_and_marks_active() {
        let mut queue = DecodeQueue::default();
        for id in [1, 2, 3, 4] {
            queue.enqueue(DecodeJob {
                id,
                bytes: vec![id as u8],
                mime: "image/png",
                original: (640, 480),
                target: (100, 100),
            });
        }
        // Pop 1 and 2 (active limit = 2).
        let (_, j1) = queue.pop_ready().unwrap();
        let (_, j2) = queue.pop_ready().unwrap();
        assert_eq!((j1.id, j2.id), (1, 2));
        assert!(queue.pop_ready().is_none());

        // Cancel pending job 3 and in-flight job 2.
        queue.cancel(&[2, 3]);
        assert!(queue.finish_one(2)); // was cancelled while active
        assert!(!queue.finish_one(1)); // completed normally

        // Next ready job is 4 (3 was pruned before decode).
        let (gen0, j4) = queue.pop_ready().unwrap();
        assert_eq!(j4.id, 4);
        assert_eq!(
            (j4.bytes.as_slice(), j4.mime, j4.original, j4.target),
            (&[4][..], "image/png", (640, 480), (100, 100))
        );
        assert!(queue.pop_ready().is_none());

        // `clear()` drops queued jobs and bumps generation so in-flight completions are ignored.
        queue.enqueue(DecodeJob {
            id: 5,
            bytes: vec![5],
            mime: "image/png",
            original: (640, 480),
            target: (100, 100),
        });
        queue.clear();
        assert_ne!(queue.generation(), gen0);
        assert!(queue.pop_ready().is_none());
    }

    #[test]
    fn unresized_fallback_caps_pixels_and_serializes_queue() {
        // Up to 12 MP is allowed on Safari < 17 unresized fallback; 48 MP and 0 are refused.
        assert!(can_decode_unresized_fallback((4000, 3000)));
        assert!(!can_decode_unresized_fallback((4001, 3000)));
        assert!(!can_decode_unresized_fallback((8064, 6048)));
        assert!(!can_decode_unresized_fallback((0, 100)));
        assert!(!can_decode_unresized_fallback((100, 0)));

        // When resize support is reported false, queue concurrency drops from 2 to 1.
        let mut queue = DecodeQueue::default();
        queue.set_resize_supported(false);
        for id in [10, 11] {
            queue.enqueue(DecodeJob {
                id,
                bytes: vec![id as u8],
                mime: "image/jpeg",
                original: (2000, 1500),
                target: (160, 120),
            });
        }
        let (_, first) = queue.pop_ready().expect("first job starts");
        assert_eq!(first.id, 10);
        assert!(
            queue.pop_ready().is_none(),
            "second fallback decode must wait while first is active"
        );
        assert!(!queue.finish_one(10));
        let (_, second) = queue
            .pop_ready()
            .expect("second starts once first finishes");
        assert_eq!(second.id, 11);
    }
}
