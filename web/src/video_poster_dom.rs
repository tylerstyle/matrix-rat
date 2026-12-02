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

use std::cell::RefCell;
use std::rc::Rc;

use js_sys::{Function, Promise, Uint8Array};
use matrix_rat_engine::engine::{Instant, VideoMeta, timeout};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    Blob, CanvasRenderingContext2d, Document, EventTarget, File, HtmlCanvasElement,
    HtmlVideoElement, Url,
};

use crate::dom;
use crate::video_poster::{self, JPEG_QUALITY, POSTER_MIME, POSTER_TIMEOUT};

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
        if let Some(canvas) = self.canvas.take() {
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

/// Encodes `canvas` as JPEG within `deadline`. Uses `Closure::once_into_js` so that even
/// if `timeout` fires before `toBlob`'s browser callback runs, the eventual invocation is
/// a safe no-op that frees itself without panicking.
async fn canvas_to_jpeg(canvas: &HtmlCanvasElement, deadline: Instant) -> Option<Vec<u8>> {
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
            POSTER_MIME,
            &JsValue::from_f64(JPEG_QUALITY),
        )
        .ok()?;
    let blob_val = timeout(remaining, JsFuture::from(promise))
        .await
        .ok()?
        .ok()?;
    let blob: Blob = blob_val.dyn_into().ok()?;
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
    };

    // Detached muted inline video: required by iOS Safari to decode frames off-screen
    // without sound or fullscreen takeover.
    video.set_muted(true);
    let _ = video.set_attribute("muted", "");
    let _ = video.set_attribute("playsinline", "");
    let _ = video.set_attribute("webkit-playsinline", "");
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

    let jpeg_bytes = poster_frame(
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

    video_poster::build_video_meta(raw_w, raw_h, raw_duration, jpeg_bytes)
}

/// Seeks a frame of the loaded `video`, draws it at `size` on an off-screen `<canvas>`
/// (handed to `cleanup`) and encodes it as JPEG, all before `deadline`; `None` on any
/// failure.
async fn poster_frame(
    document: &Document,
    video: &HtmlVideoElement,
    cleanup: &mut VideoCleanup,
    (thumb_w, thumb_h): (u32, u32),
    raw_duration: f64,
    deadline: Instant,
) -> Option<Vec<u8>> {
    // Seek slightly past t = 0 when duration allows to skip black fade-in frames,
    // leaving headroom inside the 3 s budget to encode the JPEG.
    if let Some(target) = video_poster::seek_time(raw_duration) {
        let seek_deadline = (Instant::now() + std::time::Duration::from_secs(2)).min(deadline);
        let seeked = wait_video_event(video, &["seeked"], seek_deadline, || {
            video.set_current_time(target);
        })
        .await;
        if video.error().is_some() {
            return None;
        }
        if seeked && video.ready_state() < HAVE_CURRENT_DATA {
            let _ = wait_video_event(video, &["loadeddata", "canplay"], deadline, || {}).await;
        }
    } else if video.ready_state() < HAVE_CURRENT_DATA {
        let _ = wait_video_event(video, &["loadeddata", "canplay"], deadline, || {}).await;
    }

    if video.ready_state() < HAVE_CURRENT_DATA || video.error().is_some() {
        return None;
    }

    let canvas: HtmlCanvasElement = document.create_element("canvas").ok()?.dyn_into().ok()?;
    cleanup.canvas = Some(canvas.clone());
    canvas.set_width(thumb_w);
    canvas.set_height(thumb_h);
    let ctx: CanvasRenderingContext2d = canvas.get_context("2d").ok()??.dyn_into().ok()?;
    ctx.draw_image_with_html_video_element_and_dw_and_dh(
        video,
        0.0,
        0.0,
        f64::from(thumb_w),
        f64::from(thumb_h),
    )
    .ok()?;

    canvas_to_jpeg(&canvas, deadline).await
}
