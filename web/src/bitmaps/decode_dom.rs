//! The decoding itself. The first picture is preceded by a tiny one, which shows whether the
//! browser can make a picture smaller while it decodes it (`probe_resize_support`). That is
//! remembered for as long as the page lives; only a yes turns into a no, if a picture comes back in
//! its full size after all. A picture that is too large still is drawn smaller on a canvas.
//! Afterwards the large one is closed and the canvas emptied, on every way out, also when the work
//! is dropped half way (`Scratch`).

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use matrix_rat_engine::engine::{Instant, sleep_until, timeout};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    Blob, CanvasRenderingContext2d, HtmlCanvasElement, ImageBitmap, ImageBitmapOptions,
    ResizeQuality, Window,
};

use super::fallback::{FallbackGate, FallbackGuard, bitmap_handoff, run_guarded_fallback_with};
use super::{
    DecodeBlobError, FALLBACK_DECODE_TIMEOUT, PROBE_PNG_4X4, ResizeAxis,
    can_decode_unresized_fallback, handle_options_decode_outcome, needs_rescale, rescale_size,
    single_axis_resize,
};
use crate::audio_dom::blob_from_bytes;
use crate::dom;

fn close_bitmap(bitmap: ImageBitmap) {
    bitmap.close();
}

/// Awaits a `Promise<ImageBitmap>` in a background task wired to [`bitmap_handoff`] so
/// if the caller times out or is dropped first, any late-resolving `ImageBitmap` is
/// `.close()`d immediately instead of waiting for GC (`L1`, `images N2`).
fn watch_image_bitmap(promise: js_sys::Promise) -> super::BitmapReceiver<ImageBitmap> {
    let (tx, rx) = bitmap_handoff(close_bitmap);
    wasm_bindgen_futures::spawn_local(async move {
        let res = JsFuture::from(promise)
            .await
            .ok()
            .and_then(|val| val.dyn_into::<ImageBitmap>().ok())
            .ok_or(());
        tx.deliver(res);
    });
    rx
}

pub(crate) async fn await_image_bitmap_opt(
    promise: js_sys::Promise,
    limit: Duration,
) -> Option<ImageBitmap> {
    await_image_bitmap(promise, limit).await.ok()
}

async fn await_image_bitmap(
    promise: js_sys::Promise,
    limit: Duration,
) -> Result<ImageBitmap, DecodeBlobError> {
    let rx = watch_image_bitmap(promise);
    match timeout(limit, rx).await {
        Ok(Ok(bitmap)) => Ok(bitmap),
        Ok(Err(())) => Err(DecodeBlobError::Failed),
        Err(_) => Err(DecodeBlobError::TimedOut),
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

/// Probes once per page whether `createImageBitmap(blob, { resizeWidth: 2 })` actually
/// resizes a tiny 4×4 PNG `Blob` to 2 px wide, exercising the exact `Blob` overload
/// used by real decodes (`L2`) and catching both Safari < 17 rejecting options and
/// older WebKit silently ignoring them before any large photo is decoded.
async fn probe_resize_support(window: &Window) -> bool {
    if let Some(known) = resize_supported() {
        return known;
    }
    let supported = async {
        let blob = blob_from_bytes(PROBE_PNG_4X4, "image/png")?;
        let opts = ImageBitmapOptions::new();
        opts.set_resize_width(2);
        let promise = window
            .create_image_bitmap_with_blob_and_image_bitmap_options(&blob, &opts)
            .ok()?;
        let result = timeout(Duration::from_secs(5), JsFuture::from(promise))
            .await
            .ok()?
            .ok()?;
        let bitmap = result.dyn_into::<ImageBitmap>().ok()?;
        let resized = bitmap.width() == 2;
        bitmap.close();
        Some(resized)
    }
    .await
    .unwrap_or(false);
    record_resize_supported(supported);
    supported
}

pub(crate) async fn decode_bitmap_keeping_blob(
    bytes: Vec<u8>,
    mime: &'static str,
    original: (u32, u32),
    target: (u32, u32),
    keep_anim: bool,
) -> Result<(ImageBitmap, Option<(Blob, usize)>), String> {
    let byte_len = bytes.len();
    let blob = make_blob(&bytes, mime)?;
    drop(bytes);
    let bitmap = decode_blob_bitmap(&blob, original, target)
        .await
        .map_err(|err| err.message().to_owned())?;
    let kept = keep_anim.then_some((blob, byte_len));
    Ok((bitmap, kept))
}

/// Decodes a `Blob` that the page holds already (a picked `File`): nothing of it passes
/// through wasm memory, and the browser reads it where it keeps it.
pub(crate) async fn decode_blob_bitmap(
    blob: &Blob,
    original: (u32, u32),
    target: (u32, u32),
) -> Result<ImageBitmap, DecodeBlobError> {
    let window = dom::window().ok_or(DecodeBlobError::Failed)?;
    let resize_ok = probe_resize_support(&window).await;
    let (_fallback_guard, bitmap) = if resize_ok {
        // Trust the Blob capability probe: a decode error on one corrupt or unsupported
        // file (e.g. HEIC on Chrome) must not flip the page into fallback mode or retry
        // unresized; only a silently ignored resize flips it.
        let decoded = decode_blob_with_options(&window, blob, target)
            .await
            .map(|bmp| ((bmp.width(), bmp.height()), bmp));
        let mut still_supported = true;
        let bitmap =
            handle_options_decode_outcome(decoded, original, target, &mut still_supported)?;
        if !still_supported {
            record_resize_supported(false);
        }
        (None, bitmap)
    } else {
        decode_blob_unresized_guarded(&window, blob, original).await?
    };
    let (bw, bh) = (bitmap.width(), bitmap.height());
    if bw == 0 || bh == 0 {
        bitmap.close();
        return Err(DecodeBlobError::Damaged);
    }
    if needs_rescale((bw, bh), target) {
        let scaled = rescale_size((bw, bh), target);
        return rescale_bitmap_via_canvas(&window, bitmap, scaled).await;
    }
    Ok(bitmap)
}

pub(crate) fn make_blob(bytes: &[u8], mime: &'static str) -> Result<Blob, String> {
    blob_from_bytes(bytes, mime).ok_or_else(|| "could not be loaded".to_owned())
}

async fn decode_blob_with_options(
    window: &Window,
    blob: &Blob,
    target: (u32, u32),
) -> Result<ImageBitmap, DecodeBlobError> {
    let opts = ImageBitmapOptions::new();
    opts.set_resize_quality(ResizeQuality::High);
    match single_axis_resize(target) {
        ResizeAxis::Width(w) => opts.set_resize_width(w),
        ResizeAxis::Height(h) => opts.set_resize_height(h),
    }
    let promise = window
        .create_image_bitmap_with_blob_and_image_bitmap_options(blob, &opts)
        .map_err(|_| DecodeBlobError::Failed)?;
    await_image_bitmap(promise, FALLBACK_DECODE_TIMEOUT).await
}

/// Fallback for browsers lacking `ImageBitmapOptions` resize support (Safari < 17):
/// refuses images larger than [`UNRESIZED_FALLBACK_MAX_PIXELS`] (12 MP) before
/// decoding and serializes fallback decodes one at a time until canvas rescaling
/// closes the full-size bitmap.
///
/// Bounded by [`FALLBACK_DECODE_TIMEOUT`] so a hung `createImageBitmap` promise cannot
/// lock [`FallbackGate`] for the session, and closes any late-resolving bitmap
/// immediately via [`watch_image_bitmap`] so it does not sit waiting for GC.
async fn decode_blob_unresized_guarded(
    window: &Window,
    blob: &Blob,
    original: (u32, u32),
) -> Result<(Option<FallbackGuard>, ImageBitmap), DecodeBlobError> {
    if !can_decode_unresized_fallback(original) {
        return Err(DecodeBlobError::TooLarge);
    }
    let gate = FALLBACK_GATE.with(Rc::clone);
    let (guard, bitmap) = run_guarded_fallback_with(
        &gate,
        || sleep_until(Instant::now() + FALLBACK_DECODE_TIMEOUT),
        || async {
            let promise = window
                .create_image_bitmap_with_blob(blob)
                .map_err(|_| DecodeBlobError::Failed)?;
            watch_image_bitmap(promise)
                .await
                .map_err(|()| DecodeBlobError::Failed)
        },
        || DecodeBlobError::TimedOut,
    )
    .await?;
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

/// Decodes an oversized (`> 512×512`), padded (`> 64 KiB`), or animated avatar/emote
/// `Blob` via [`decode_blob_bitmap`] (zero wasm bytes held while queued; `images N1`),
/// either center-cropping square to `96×96` (`crop = true`, avatars) or scaling to fit
/// within `128×128` preserving aspect ratio (`crop = false`, custom emoji), and
/// encodes compact static PNG bytes.
pub(crate) async fn downscale_avatar_blob(
    blob: Blob,
    original: (u32, u32),
    crop: bool,
) -> Result<(Vec<u8>, &'static str), matrix_rat_engine::engine::AvatarScaleError> {
    use matrix_rat_engine::engine::AvatarScaleError;
    const AVATAR_SIDE: u32 = 96;
    const EMOTE_SIDE: u32 = 128;
    let decode_max = if crop {
        AVATAR_SIDE * 2
    } else {
        EMOTE_SIDE * 2
    };
    let bitmap = decode_blob_bitmap(&blob, original, (decode_max, decode_max))
        .await
        .map_err(DecodeBlobError::into_avatar_scale_error)?;
    drop(blob);
    let mut scratch = Scratch {
        source: bitmap,
        canvas: None,
    };
    let (bw, bh) = (scratch.source.width(), scratch.source.height());
    if bw == 0 || bh == 0 {
        return Err(AvatarScaleError::Failed);
    }
    let (sx, sy, sw, sh, dw, dh) = if crop {
        let side = bw.min(bh);
        let out = side.clamp(1, AVATAR_SIDE);
        ((bw - side) / 2, (bh - side) / 2, side, side, out, out)
    } else {
        let (out_w, out_h) = super::fit_dimensions(bw, bh, EMOTE_SIDE);
        (0, 0, bw, bh, out_w, out_h)
    };
    let canvas = dom::document()
        .and_then(|doc| doc.create_element("canvas").ok())
        .and_then(|el| el.dyn_into::<HtmlCanvasElement>().ok())
        .ok_or(AvatarScaleError::RetryLater)?;
    scratch.canvas = Some(canvas.clone());
    canvas.set_width(dw);
    canvas.set_height(dh);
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
            f64::from(sw),
            f64::from(sh),
            0.0,
            0.0,
            f64::from(dw),
            f64::from(dh),
        )
        .ok()
    })();
    if drew.is_none() {
        return Err(AvatarScaleError::RetryLater);
    }
    let deadline = matrix_rat_engine::engine::Instant::now() + std::time::Duration::from_secs(10);
    let encoded = crate::encode_dom::canvas_to_bytes(&canvas, "image/png", 0.9, deadline)
        .await
        .ok_or(AvatarScaleError::RetryLater)?;
    drop(scratch);
    Ok((encoded, "image/png"))
}

async fn rescale_bitmap_via_canvas(
    window: &Window,
    source: ImageBitmap,
    (rw, rh): (u32, u32),
) -> Result<ImageBitmap, DecodeBlobError> {
    let mut scratch = Scratch {
        source,
        canvas: None,
    };
    let canvas = dom::document()
        .and_then(|doc| doc.create_element("canvas").ok())
        .and_then(|el| el.dyn_into::<HtmlCanvasElement>().ok())
        .ok_or(DecodeBlobError::TransientCanvas)?;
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
        return Err(DecodeBlobError::TransientCanvas);
    }
    let bitmap_res = match window.create_image_bitmap_with_html_canvas_element(&canvas) {
        Ok(promise) => await_image_bitmap(promise, FALLBACK_DECODE_TIMEOUT).await,
        Err(_) => Err(DecodeBlobError::TransientCanvas),
    };
    // Close the oversized source bitmap and zero the temporary canvas only after
    // `createImageBitmap(&canvas)` finishes reading it (or times out).
    drop(scratch);
    let bitmap = bitmap_res?;
    if bitmap.width() == 0 || bitmap.height() == 0 {
        bitmap.close();
        return Err(DecodeBlobError::Damaged);
    }
    Ok(bitmap)
}
