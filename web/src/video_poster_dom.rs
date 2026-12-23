//! DOM extraction of a video poster frame on upload (Task 199, wasm32 only).
//!
//! Creates a detached `<video>` bound to a temporary `URL.createObjectURL(file)` (zero
//! extra byte copy of the video), races metadata + seek + first-frame decode + off-screen
//! `<canvas>` JPEG encode against [`video_poster::POSTER_TIMEOUT`] (3 s), and cleans up
//! the `<video>`, `<canvas>`, event listeners and object URL via an RAII `Drop` guard on
//! every exit path (success, decode error, unsupported codec, timeout, or cancellation).
//!
//! Strictly fail-open: a video whose metadata does not load gives `None` and uploads as
//! before; one whose frame cannot be drawn in time keeps its size and length, without a
//! poster.
//! Privacy: nothing about the video (name, size, dimensions, duration, URL or raw browser
//! errors) is ever logged.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use js_sys::{Function, Object, Promise, Reflect, Uint8Array};
use matrix_rat_engine::engine::{
    BlurHash, Instant, MAX_VIDEO_THUMBNAIL_BYTES, VideoMeta, sleep_until, timeout,
};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    Blob, CanvasRenderingContext2d, Document, EventTarget, File, HtmlCanvasElement,
    HtmlVideoElement, Url,
};

use crate::dom;
use crate::video_poster::{
    self, ENCODE_RESERVE, FRAME_WAIT, JPEG_QUALITY, POSTER_MIME, POSTER_TIMEOUT, PROBE,
};

/// `HTMLMediaElement.HAVE_METADATA` (`readyState >= 1`).
const HAVE_METADATA: u16 = 1;
/// `HTMLMediaElement.HAVE_CURRENT_DATA` (`readyState >= 2`).
const HAVE_CURRENT_DATA: u16 = 2;

/// RAII cleanup guard guaranteeing `<video>` teardown, `<canvas>` backing release, and
/// `URL.revokeObjectURL` on every exit path (success, error, timeout, or drop).
struct VideoCleanup {
    url: Option<String>,
    video: Option<HtmlVideoElement>,
    canvas: Option<HtmlCanvasElement>,
    probe: Option<HtmlCanvasElement>,
}

impl Drop for VideoCleanup {
    fn drop(&mut self) {
        if let Some(video) = self.video.take() {
            let _ = video.pause();
            if video.has_attribute("src") {
                let _ = video.remove_attribute("src");
                video.load();
            }
        }
        for canvas in [self.canvas.take(), self.probe.take()]
            .into_iter()
            .flatten()
        {
            canvas.set_width(0);
            canvas.set_height(0);
        }
        if let Some(url) = self.url.take() {
            let _ = Url::revoke_object_url(&url);
        }
    }
}

type EventClosure = Closure<dyn FnMut(web_sys::Event)>;

/// Scoped DOM event listener guard: removes all attached callbacks on `Drop` BEFORE the
/// Rust `Closure`s are freed, preventing both leaks and callbacks firing into dropped
/// closures after a timeout.
struct ListenerGuard<'a> {
    target: &'a EventTarget,
    listeners: Vec<(&'static str, EventClosure)>,
}

impl Drop for ListenerGuard<'_> {
    fn drop(&mut self) {
        for (kind, closure) in self.listeners.drain(..) {
            let _ = self
                .target
                .remove_event_listener_with_callback(kind, closure.as_ref().unchecked_ref());
        }
    }
}

/// Registers listeners for `ok_events` (resolve `true`) and `"error"` (resolve `false`) on
/// `video`, then runs `trigger` synchronously before awaiting the promise until `deadline`.
async fn wait_video_event(
    video: &HtmlVideoElement,
    ok_events: &[&'static str],
    deadline: Instant,
    trigger: impl FnOnce(),
) -> bool {
    let now = Instant::now();
    if now >= deadline {
        return false;
    }
    let remaining = deadline.saturating_duration_since(now);
    let mut resolve_fn: Option<Function> = None;
    let promise = Promise::new(&mut |resolve, _reject| {
        resolve_fn = Some(resolve);
    });
    let resolve_cell = Rc::new(RefCell::new(resolve_fn));
    let mut guard = ListenerGuard {
        target: video.as_ref(),
        listeners: Vec::with_capacity(ok_events.len() + 1),
    };
    for &kind in ok_events {
        let cell = resolve_cell.clone();
        let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            if let Some(resolve) = cell.borrow_mut().take() {
                let _ = resolve.call1(&JsValue::NULL, &JsValue::TRUE);
            }
        });
        if video
            .add_event_listener_with_callback(kind, closure.as_ref().unchecked_ref())
            .is_err()
        {
            return false;
        }
        guard.listeners.push((kind, closure));
    }
    {
        let cell = resolve_cell.clone();
        let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            if let Some(resolve) = cell.borrow_mut().take() {
                let _ = resolve.call1(&JsValue::NULL, &JsValue::FALSE);
            }
        });
        if video
            .add_event_listener_with_callback("error", closure.as_ref().unchecked_ref())
            .is_err()
        {
            return false;
        }
        guard.listeners.push(("error", closure));
    }
    trigger();
    let result = timeout(remaining, JsFuture::from(promise)).await;
    drop(guard);
    matches!(result, Ok(Ok(val)) if val.as_bool() == Some(true))
}

/// Encodes `canvas` as JPEG within `deadline`: [`canvas_to_bytes`].
async fn canvas_to_jpeg(canvas: &HtmlCanvasElement, deadline: Instant) -> Option<Vec<u8>> {
    canvas_to_bytes(canvas, POSTER_MIME, JPEG_QUALITY, deadline).await
}

/// Encodes `canvas` as `mime` (`quality` for a JPEG) within `deadline`; `None` past it,
/// and for an encoding larger than a small version may be
/// ([`MAX_VIDEO_THUMBNAIL_BYTES`]), which is then never copied into wasm memory. Uses
/// `Closure::once_into_js` so that even if `timeout` fires before `toBlob`'s browser
/// callback runs, the eventual invocation is a safe no-op that frees itself without
/// panicking.
pub(crate) async fn canvas_to_bytes(
    canvas: &HtmlCanvasElement,
    mime: &str,
    quality: f64,
    deadline: Instant,
) -> Option<Vec<u8>> {
    let now = Instant::now();
    if now >= deadline {
        return None;
    }
    let remaining = deadline.saturating_duration_since(now);
    let mut resolve_fn: Option<Function> = None;
    let promise = Promise::new(&mut |resolve, _reject| {
        resolve_fn = Some(resolve);
    });
    let resolve = resolve_fn?;
    let callback = Closure::once_into_js(move |blob: JsValue| {
        let _ = resolve.call1(&JsValue::NULL, &blob);
    });
    canvas
        .to_blob_with_type_and_encoder_options(
            callback.unchecked_ref(),
            mime,
            &JsValue::from_f64(quality),
        )
        .ok()?;
    let blob_val = timeout(remaining, JsFuture::from(promise))
        .await
        .ok()?
        .ok()?;
    let blob: Blob = blob_val.dyn_into().ok()?;
    if blob.size() > MAX_VIDEO_THUMBNAIL_BYTES as f64 {
        return None;
    }
    let now = Instant::now();
    if now >= deadline {
        return None;
    }
    let remaining = deadline.saturating_duration_since(now);
    let buffer = timeout(remaining, JsFuture::from(blob.array_buffer()))
        .await
        .ok()?
        .ok()?;
    Some(Uint8Array::new(&buffer).to_vec())
}

/// Attempts to extract video dimensions, duration, and a JPEG poster frame (capped at
/// `UPLOAD_THUMBNAIL`) from `file` within [`POSTER_TIMEOUT`] (3 s). Fail-open: `None` when
/// the metadata does not load; without a frame (decode error, unsupported codec, timeout)
/// the size and length are still returned.
pub(crate) async fn extract(file: &File) -> Option<VideoMeta> {
    let document = dom::document()?;
    let video: HtmlVideoElement = document.create_element("video").ok()?.dyn_into().ok()?;
    let url = Url::create_object_url_with_blob(file).ok()?;
    let mut cleanup = VideoCleanup {
        url: Some(url.clone()),
        video: Some(video.clone()),
        canvas: None,
        probe: None,
    };

    // Detached muted inline video: required by iOS Safari to decode frames off-screen
    // without sound or fullscreen takeover.
    video.set_muted(true);
    let _ = video.set_attribute("muted", "");
    let _ = video.set_attribute("playsinline", "");
    let _ = video.set_attribute("webkit-playsinline", "");
    // It may play (muted) to get a frame: never offer it to Cast or AirPlay meanwhile.
    let _ = video.set_attribute("disableremoteplayback", "");
    let _ = video.set_attribute("x-webkit-airplay", "deny");
    video.set_preload("auto");

    let deadline = Instant::now() + POSTER_TIMEOUT;

    let loaded_meta = wait_video_event(&video, &["loadedmetadata"], deadline, || {
        video.set_src(&url);
        video.load();
    })
    .await;
    if (!loaded_meta && video.ready_state() < HAVE_METADATA) || video.error().is_some() {
        return None;
    }

    let raw_w = video.video_width();
    let raw_h = video.video_height();
    let size = video_poster::poster_size(raw_w, raw_h)?;
    let raw_duration = video.duration();

    let poster = poster_frame(
        &document,
        &video,
        &mut cleanup,
        size,
        raw_duration,
        deadline,
    )
    .await;
    // `cleanup` drops here: pauses `<video>`, removes `src`, calls `load()`, zeroes
    // `<canvas>` dimensions, and revokes the `blob:` URL.
    drop(cleanup);

    video_poster::build_video_meta(raw_w, raw_h, raw_duration, poster)
}

/// A method of `video` by name, where the browser has it.
fn video_method(video: &HtmlVideoElement, name: &str) -> Option<Function> {
    Reflect::get(video, &JsValue::from_str(name))
        .ok()
        .and_then(|f| f.dyn_into::<Function>().ok())
}

/// A registered `requestVideoFrameCallback`. On drop, one that has not fired is
/// cancelled before its closure is freed; if it cannot be cancelled the closure is kept
/// (a few bytes) rather than freed while the browser may still call it.
struct FrameRequest<'a> {
    video: &'a HtmlVideoElement,
    handle: Option<JsValue>,
    callback: Option<Closure<dyn FnMut(JsValue, JsValue)>>,
}

impl Drop for FrameRequest<'_> {
    fn drop(&mut self) {
        let Some(callback) = self.callback.take() else {
            return;
        };
        if let Some(handle) = self.handle.take() {
            let cancelled = video_method(self.video, "cancelVideoFrameCallback")
                .is_some_and(|cancel| cancel.call1(self.video, &handle).is_ok());
            if !cancelled {
                callback.forget();
                return;
            }
        }
        drop(callback);
    }
}

/// Waits for `video` to present its next frame (`requestVideoFrameCallback`: Chrome,
/// Safari 15.4+), at most until `until`. Without it, or when no frame comes (a paused
/// video), this just waits until `until`.
async fn wait_frame(video: &HtmlVideoElement, until: Instant) {
    let now = Instant::now();
    if now >= until {
        return;
    }
    let Some(request) = video_method(video, "requestVideoFrameCallback") else {
        sleep_until(until).await;
        return;
    };
    let mut resolve_fn: Option<Function> = None;
    let promise = Promise::new(&mut |resolve, _reject| {
        resolve_fn = Some(resolve);
    });
    let Some(resolve) = resolve_fn else {
        return;
    };
    let callback = Closure::<dyn FnMut(JsValue, JsValue)>::new(move |_now, _meta| {
        let _ = resolve.call0(&JsValue::NULL);
    });
    let Ok(handle) = request.call1(video, callback.as_ref().unchecked_ref()) else {
        // Not registered, so nothing can call it: wait out the step so callers poll slowly.
        drop(callback);
        sleep_until(until).await;
        return;
    };
    let mut pending = FrameRequest {
        video,
        handle: Some(handle),
        callback: Some(callback),
    };
    if timeout(
        until.saturating_duration_since(now),
        JsFuture::from(promise),
    )
    .await
    .is_ok()
    {
        // It fired: nothing left to cancel.
        pending.handle = None;
    }
}

/// Draws the current frame of `video` on `ctx` at `w`×`h` and tells whether it shows a
/// picture (not blank; see [`video_poster::is_blank_frame`]).
fn draw_picture(ctx: &CanvasRenderingContext2d, video: &HtmlVideoElement, w: f64, h: f64) -> bool {
    if video.ready_state() < HAVE_CURRENT_DATA || video.error().is_some() {
        return false;
    }
    ctx.clear_rect(0.0, 0.0, w, h);
    if ctx
        .draw_image_with_html_video_element_and_dw_and_dh(video, 0.0, 0.0, w, h)
        .is_err()
    {
        return false;
    }
    ctx.get_image_data(0.0, 0.0, w, h)
        .is_ok_and(|img| !video_poster::is_blank_frame(&img.data()))
}

/// Whether the current frame of `video` shows a picture, checked small on `probe`
/// ([`PROBE`]); if it does, it is drawn on `poster` at `w`×`h` at once: the same frame,
/// as nothing else runs in between.
fn take_frame(
    probe: &CanvasRenderingContext2d,
    poster: &CanvasRenderingContext2d,
    video: &HtmlVideoElement,
    (w, h): (f64, f64),
) -> bool {
    draw_picture(probe, video, f64::from(PROBE.0), f64::from(PROBE.1))
        && poster
            .draw_image_with_html_video_element_and_dw_and_dh(video, 0.0, 0.0, w, h)
            .is_ok()
}

/// Seeks a frame of the loaded `video`, draws it at `size` on an off-screen `<canvas>`
/// (handed to `cleanup`) and encodes it as JPEG, with its blurred preview, all before
/// `deadline`; `None` on any failure, and when no frame with a picture came in time (a
/// black poster is worse than none).
///
/// A browser may have no paintable frame yet after `seeked`: iOS Safari for a video
/// that never played (always), Chrome on Android now and then. So the frame is checked,
/// and while it is blank the video plays muted (allowed without a gesture for a muted
/// inline video) until one with a picture is presented.
async fn poster_frame(
    document: &Document,
    video: &HtmlVideoElement,
    cleanup: &mut VideoCleanup,
    (thumb_w, thumb_h): (u32, u32),
    raw_duration: f64,
    deadline: Instant,
) -> Option<(Vec<u8>, Option<BlurHash>)> {
    // Frames are tried until the encode's reserve begins.
    let frames_until = deadline.checked_sub(ENCODE_RESERVE).unwrap_or(deadline);

    // Seek slightly past t = 0 when duration allows to skip black fade-in frames. Both
    // waits are short: a browser that loads no data for a paused video (iOS) gets it
    // from the muted playback below, which needs the rest of the budget.
    let short = |ms: u64| (Instant::now() + std::time::Duration::from_millis(ms)).min(frames_until);
    let seeked = match video_poster::seek_time(raw_duration) {
        Some(target) => {
            wait_video_event(video, &["seeked"], short(1000), || {
                video.set_current_time(target);
            })
            .await
        }
        None => true,
    };
    if video.error().is_some() {
        return None;
    }
    // A seek that did not end in time will not bring data either: play at once.
    if seeked && video.ready_state() < HAVE_CURRENT_DATA {
        let _ = wait_video_event(video, &["loadeddata", "canplay"], short(500), || {}).await;
    }

    // Each check reads a frame's pixels back: on a small canvas kept in memory, which
    // does that fastest. A frame with a picture is then drawn once at the poster's size.
    let probe: HtmlCanvasElement = document.create_element("canvas").ok()?.dyn_into().ok()?;
    cleanup.probe = Some(probe.clone());
    probe.set_width(PROBE.0);
    probe.set_height(PROBE.1);
    let options = Object::new();
    let _ = Reflect::set(
        &options,
        &JsValue::from_str("willReadFrequently"),
        &JsValue::TRUE,
    );
    let probe_ctx: CanvasRenderingContext2d = probe
        .get_context_with_context_options("2d", &options)
        .ok()??
        .dyn_into()
        .ok()?;
    // Scaled down this far, the frame's pixels are averaged, not picked.
    let _ = Reflect::set(
        probe_ctx.as_ref(),
        &JsValue::from_str("imageSmoothingQuality"),
        &JsValue::from_str("high"),
    );
    let canvas: HtmlCanvasElement = document.create_element("canvas").ok()?.dyn_into().ok()?;
    cleanup.canvas = Some(canvas.clone());
    canvas.set_width(thumb_w);
    canvas.set_height(thumb_h);
    let ctx: CanvasRenderingContext2d = canvas.get_context("2d").ok()??.dyn_into().ok()?;
    let size = (f64::from(thumb_w), f64::from(thumb_h));

    // First the seeked frame, once the browser says it is presented (or a short wait);
    // without data there is nothing to draw, so straight on to playing.
    let mut found = false;
    if video.ready_state() >= HAVE_CURRENT_DATA {
        wait_frame(video, (Instant::now() + FRAME_WAIT).min(frames_until)).await;
        found = take_frame(&probe_ctx, &ctx, video, size);
    }

    if !found && video.error().is_none() && Instant::now() < frames_until {
        // Muted playback makes the browser decode and present frames. A refused play()
        // (iOS Low Power Mode, for one) or a clip that ends black means no frame will
        // come: stop at once, no poster.
        if let Ok(play) = video.play() {
            let refused = Rc::new(Cell::new(false));
            let flag = refused.clone();
            wasm_bindgen_futures::spawn_local(async move {
                if JsFuture::from(play).await.is_err() {
                    flag.set(true);
                }
            });
            while !found
                && !refused.get()
                && !video.ended()
                && video.error().is_none()
                && Instant::now() < frames_until
            {
                wait_frame(video, (Instant::now() + FRAME_WAIT).min(frames_until)).await;
                found = take_frame(&probe_ctx, &ctx, video, size);
            }
            let _ = video.pause();
        }
    }

    if !found {
        return None;
    }
    let blurhash = crate::picture_small_dom::blurhash(&canvas);
    let jpeg = canvas_to_jpeg(&canvas, deadline).await?;
    Some((jpeg, blurhash))
}
