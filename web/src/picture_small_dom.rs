//! DOM making of a large picture's small version on upload (wasm32 only; the rules in
//! `picture_small`). `createImageBitmap` of the picked `File`, scaled as it is decoded
//! where the browser can (`bitmaps::decode_blob_bitmap`, with the Safari < 17 fallback),
//! drawn once on an off-screen `<canvas>` and encoded there. The bitmap is closed and the
//! canvas emptied on every way out.
//!
//! Privacy: nothing about the picture (name, size, dimensions or raw browser errors) is
//! ever logged.

use matrix_rat_engine::engine::{BrowserThumbnail, Instant, SmallVersionBox, timeout};
use wasm_bindgen::JsCast;
use web_sys::{CanvasRenderingContext2d, File, HtmlCanvasElement, ImageBitmap};

use crate::bitmaps;
use crate::dom;
use crate::picture_small::{self, JPEG_QUALITY, SMALL_TIMEOUT};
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

    let mime = picture_small::small_mime(wanted);
    let bytes = canvas_to_bytes(&canvas, mime, JPEG_QUALITY, deadline).await?;
    drop(release);
    picture_small::build_small(size, mime, bytes, original_len)
}
