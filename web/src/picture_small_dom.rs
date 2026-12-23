//! DOM making of a large picture's small version on upload (wasm32 only; the rules in
//! `picture_small`). `createImageBitmap` of the picked `File`, scaled as it is decoded
//! where the browser can (`bitmaps::decode_blob_bitmap`, with the Safari < 17 fallback),
//! drawn once on an off-screen `<canvas>` and encoded there. The bitmap is closed and the
//! canvas emptied on every way out.
//!
//! Privacy: nothing about the picture (name, size, dimensions or raw browser errors) is
//! ever logged.

use js_sys::{Object, Reflect};
use matrix_rat_engine::engine::{
    BlurHash, BrowserThumbnail, Instant, SmallVersionBox, fit_within, timeout,
};
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{CanvasRenderingContext2d, File, HtmlCanvasElement, ImageBitmap};

use crate::bitmaps;
use crate::dom;
use crate::picture_small::{self, BLUR_SIDE, JPEG_QUALITY, SMALL_TIMEOUT};
use crate::video_poster_dom::canvas_to_bytes;

/// Closes the bitmap and empties the canvas on every way out (done, failed, timed out
/// or dropped).
#[derive(Default)]
struct Release {
    bitmap: Option<ImageBitmap>,
    canvas: Option<HtmlCanvasElement>,
}

impl Drop for Release {
    fn drop(&mut self) {
        if let Some(bitmap) = self.bitmap.take() {
            bitmap.close();
        }
        if let Some(canvas) = self.canvas.take() {
            canvas.set_width(0);
            canvas.set_height(0);
        }
    }
}

/// The small version of the picture in `file` at `wanted` (what
/// `upload::small_version_box` read from its header), for a picture of `original_len`
/// bytes, within [`SMALL_TIMEOUT`]. `None` whenever the browser cannot make it in time,
/// or it is not worth sending along: the picture then goes without one.
///
/// Note on Safari < 17 fallback (`L1`): if [`SMALL_TIMEOUT`] fires while an unresized
/// `createImageBitmap(blob)` promise is still running, the inner `FallbackGuard` drops
/// when the future is cancelled while the uncancellable browser promise finishes on its
/// own — an accepted best-effort trade-off on timeout.
pub(crate) async fn extract(
    file: &File,
    wanted: SmallVersionBox,
    original_len: usize,
) -> Option<BrowserThumbnail> {
    let deadline = Instant::now() + SMALL_TIMEOUT;
    let mut release = Release::default();
    let bitmap = timeout(
        SMALL_TIMEOUT,
        bitmaps::decode_blob_bitmap(file, wanted.original, (wanted.width, wanted.height)),
    )
    .await
    .ok()?
    .ok()?;
    release.bitmap = Some(bitmap.clone());
    let size = (bitmap.width(), bitmap.height());

    let document = dom::document()?;
    let canvas: HtmlCanvasElement = document.create_element("canvas").ok()?.dyn_into().ok()?;
    release.canvas = Some(canvas.clone());
    canvas.set_width(size.0);
    canvas.set_height(size.1);
    let ctx: CanvasRenderingContext2d = canvas.get_context("2d").ok()??.dyn_into().ok()?;
    ctx.draw_image_with_image_bitmap(&bitmap, 0.0, 0.0).ok()?;
    // Drawn: the bitmap goes before the encoding.
    if let Some(bitmap) = release.bitmap.take() {
        bitmap.close();
    }

    let blurhash = blurhash(&canvas);
    let mime = picture_small::small_mime(wanted);
    let bytes = canvas_to_bytes(&canvas, mime, JPEG_QUALITY, deadline).await?;
    drop(release);
    picture_small::build_small(size, mime, bytes, blurhash, original_len)
}

/// The blurred preview of what is drawn on `canvas`: drawn once more on a canvas of its
/// own, some thirty pixels wide and kept in memory, whose pixels are read back. `None`
/// whenever the browser gives none: the picture then goes without.
pub(crate) fn blurhash(canvas: &HtmlCanvasElement) -> Option<BlurHash> {
    let (width, height) = fit_within((canvas.width(), canvas.height()), (BLUR_SIDE, BLUR_SIDE));
    let mut release = Release::default();
    let tiny: HtmlCanvasElement = dom::document()?
        .create_element("canvas")
        .ok()?
        .dyn_into()
        .ok()?;
    release.canvas = Some(tiny.clone());
    tiny.set_width(width);
    tiny.set_height(height);
    let options = Object::new();
    let _ = Reflect::set(
        &options,
        &JsValue::from_str("willReadFrequently"),
        &JsValue::TRUE,
    );
    let ctx: CanvasRenderingContext2d = tiny
        .get_context_with_context_options("2d", &options)
        .ok()??
        .dyn_into()
        .ok()?;
    // Scaled down this far, the pixels are averaged, not picked.
    let _ = Reflect::set(
        ctx.as_ref(),
        &JsValue::from_str("imageSmoothingQuality"),
        &JsValue::from_str("high"),
    );
    let (w, h) = (f64::from(width), f64::from(height));
    ctx.draw_image_with_html_canvas_element_and_dw_and_dh(canvas, 0.0, 0.0, w, h)
        .ok()?;
    let pixels = ctx.get_image_data(0.0, 0.0, w, h).ok()?;
    BlurHash::of_rgba(width, height, pixels.data().0)
}
