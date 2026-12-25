//! Browser off-thread canvas encoder (wasm32 only): sends an `ImageBitmap` snapshot of
//! an `HtmlCanvasElement` to the dedicated `encode_worker.js` (`OffscreenCanvas.convertToBlob`),
//! avoiding the multi-second main-thread `HTMLCanvasElement.toBlob` stalls seen on mobile
//! Chromium. Falls back to bounded `HTMLCanvasElement.toDataURL` when the worker is
//! unsupported or fails before `deadline`. Never calls `HTMLCanvasElement.toBlob`.
//!
//! Privacy: image dimensions, MIME types, sizes, and raw browser errors are never logged.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;

use js_sys::{Array, ArrayBuffer, Function, Object, Promise, Reflect, Uint8Array};
use matrix_rat_engine::engine::{Instant, MAX_VIDEO_THUMBNAIL_BYTES, sleep_until, timeout};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Event, HtmlCanvasElement, ImageBitmap, MessageEvent, Url, Worker};

use crate::canvas_encode::{
    self, EncodeOutcome, WorkerHealth, WorkerReply, WorkerStatus, classify_worker_reply,
    parse_worker_status,
};
use crate::{bitmaps, dom};

/// Idle delay before shutting down the shared encode worker when no jobs are pending.
const IDLE_SHUTDOWN: Duration = Duration::from_secs(15);

/// IEEE 754 safe integer ceiling for worker message correlation IDs.
const MAX_SAFE_JOB_ID: u64 = (1u64 << 53) - 1;

struct LiveWorker {
    worker: Worker,
    generation: u64,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_error: Closure<dyn FnMut(Event)>,
    _on_message_error: Closure<dyn FnMut(Event)>,
}

impl LiveWorker {
    fn shutdown(self) {
        self.worker.set_onmessage(None);
        self.worker.set_onerror(None);
        self.worker.set_onmessageerror(None);
        self.worker.terminate();
    }
}

#[derive(Default)]
struct EncoderPool {
    worker: Option<LiveWorker>,
    health: WorkerHealth,
    next_worker_gen: u64,
    next_id: u64,
    pending: HashMap<u64, Function>,
    idle_gen: u64,
    terminate_gen: u64,
}

thread_local! {
    static POOL: RefCell<EncoderPool> = RefCell::new(EncoderPool::default());
}

enum WorkerAttempt {
    Reply(WorkerReply),
    /// Terminated deliberately (`stop_inner` / `pagehide`) or job `deadline` exhausted:
    /// do not fall back to `toDataURL`.
    Stop,
}

/// Restarts the idle shutdown timer if `encode_via_worker` exits or is cancelled between
/// `ensure_worker` (which cancels the previous idle timer) and registering the job in
/// `pending`. Disarmed once [`PendingJobGuard`] takes over.
struct IdleRearmGuard {
    worker_gen: Option<u64>,
}

impl Drop for IdleRearmGuard {
    fn drop(&mut self) {
        let Some(worker_gen) = self.worker_gen.take() else {
            return;
        };
        let idle_gen = POOL.with(|slot| {
            let mut pool = slot.borrow_mut();
            if pool
                .worker
                .as_ref()
                .is_some_and(|w| w.generation == worker_gen)
                && pool.pending.is_empty()
            {
                Some(bump_idle_gen(&mut pool))
            } else {
                None
            }
        });
        if let Some(idle_gen) = idle_gen {
            spawn_idle_shutdown(idle_gen);
        }
    }
}

/// Ensures a cancelled or dropped job removes its entry from `pending` and restarts the
/// idle shutdown timer when nothing else is in flight.
struct PendingJobGuard {
    id: Option<u64>,
    worker_gen: u64,
}

impl Drop for PendingJobGuard {
    fn drop(&mut self) {
        let Some(id) = self.id.take() else {
            return;
        };
        let idle_gen = POOL.with(|slot| {
            let mut pool = slot.borrow_mut();
            if pool
                .worker
                .as_ref()
                .is_some_and(|w| w.generation == self.worker_gen)
            {
                pool.pending.remove(&id);
                if pool.pending.is_empty() {
                    return Some(bump_idle_gen(&mut pool));
                }
            }
            None
        });
        if let Some(idle_gen) = idle_gen {
            spawn_idle_shutdown(idle_gen);
        }
    }
}

fn bump_idle_gen(pool: &mut EncoderPool) -> u64 {
    pool.idle_gen = pool.idle_gen.wrapping_add(1);
    pool.idle_gen
}

fn alloc_job_id(pool: &mut EncoderPool) -> u64 {
    pool.next_id = if pool.next_id >= MAX_SAFE_JOB_ID {
        1
    } else {
        pool.next_id + 1
    };
    pool.next_id
}

fn make_status_obj(status: &str) -> JsValue {
    let obj = Object::new();
    let _ = Reflect::set(
        &obj,
        &JsValue::from_str("status"),
        &JsValue::from_str(status),
    );
    obj.into()
}

fn resolve_pending(pending: Vec<Function>, status: &str) {
    if pending.is_empty() {
        return;
    }
    let payload = make_status_obj(status);
    for resolve in pending {
        let _ = resolve.call1(&JsValue::NULL, &payload);
    }
}

fn spawn_idle_shutdown(idle_gen: u64) {
    let until = Instant::now() + IDLE_SHUTDOWN;
    wasm_bindgen_futures::spawn_local(async move {
        sleep_until(until).await;
        let live = POOL.with(|slot| {
            let mut pool = slot.borrow_mut();
            if pool.idle_gen == idle_gen && pool.pending.is_empty() {
                pool.worker.take()
            } else {
                None
            }
        });
        if let Some(live) = live {
            live.shutdown();
        }
    });
}

fn handle_worker_failure(worker_gen: u64) {
    let action = POOL.with(|slot| {
        let mut pool = slot.borrow_mut();
        if pool
            .worker
            .as_ref()
            .is_none_or(|w| w.generation != worker_gen)
        {
            return None;
        }
        let live = pool.worker.take();
        let pending: Vec<Function> = pool.pending.drain().map(|(_, f)| f).collect();
        bump_idle_gen(&mut pool);
        let status = if pool.health.on_worker_error() {
            "unsupported"
        } else {
            "error"
        };
        Some((live, pending, status))
    });
    if let Some((live, pending, status)) = action {
        if let Some(live) = live {
            live.shutdown();
        }
        resolve_pending(pending, status);
    }
}

fn terminate_worker_if_gen(worker_gen: u64, status: &str) {
    let action = POOL.with(|slot| {
        let mut pool = slot.borrow_mut();
        if pool
            .worker
            .as_ref()
            .is_none_or(|w| w.generation != worker_gen)
        {
            return None;
        }
        let live = pool.worker.take();
        let pending: Vec<Function> = pool.pending.drain().map(|(_, f)| f).collect();
        bump_idle_gen(&mut pool);
        Some((live, pending))
    });
    if let Some((live, pending)) = action {
        if let Some(live) = live {
            live.shutdown();
        }
        resolve_pending(pending, status);
    }
}

fn worker_script_url() -> Option<String> {
    let raw = dom::meta("encode-worker")?;
    let rel = canvas_encode::parse_encode_worker_meta(&raw)?;
    let base = dom::document()?.base_uri().ok().flatten()?;
    Some(Url::new_with_base(rel, &base).ok()?.href())
}

fn spawn_worker(generation: u64) -> Option<LiveWorker> {
    let url = worker_script_url()?;
    let worker = Worker::new(&url).ok()?;
    let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
        let data = event.data();
        let id = Reflect::get(&data, &JsValue::from_str("id"))
            .ok()
            .and_then(|v| v.as_f64())
            .filter(|v| v.is_finite() && *v >= 1.0 && *v <= MAX_SAFE_JOB_ID as f64)
            .map(|v| v as u64);
        let Some(id) = id else {
            return;
        };
        let (resolve, idle_gen) = POOL.with(|slot| {
            let mut pool = slot.borrow_mut();
            if pool
                .worker
                .as_ref()
                .is_none_or(|w| w.generation != generation)
            {
                return (None, None);
            }
            let resolve = pool.pending.remove(&id);
            let idle_gen = if resolve.is_some() && pool.pending.is_empty() {
                Some(bump_idle_gen(&mut pool))
            } else {
                None
            };
            (resolve, idle_gen)
        });
        if let Some(idle_gen) = idle_gen {
            spawn_idle_shutdown(idle_gen);
        }
        if let Some(resolve) = resolve {
            let _ = resolve.call1(&JsValue::NULL, &data);
        }
    });
    let on_error = Closure::<dyn FnMut(Event)>::new(move |event: Event| {
        event.prevent_default();
        handle_worker_failure(generation);
    });
    let on_message_error = Closure::<dyn FnMut(Event)>::new(move |_| {
        handle_worker_failure(generation);
    });
    worker.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    worker.set_onerror(Some(on_error.as_ref().unchecked_ref()));
    worker.set_onmessageerror(Some(on_message_error.as_ref().unchecked_ref()));
    Some(LiveWorker {
        worker,
        generation,
        _on_message: on_message,
        _on_error: on_error,
        _on_message_error: on_message_error,
    })
}

fn ensure_worker() -> Result<(Worker, u64, u64), WorkerReply> {
    let existing = POOL.with(|slot| {
        let mut pool = slot.borrow_mut();
        if !pool.health.can_use_worker() {
            return Err(WorkerReply::Unsupported);
        }
        bump_idle_gen(&mut pool);
        let term_gen = pool.terminate_gen;
        if let Some(live) = &pool.worker {
            return Ok(Some((live.worker.clone(), live.generation, term_gen)));
        }
        pool.next_worker_gen = pool.next_worker_gen.wrapping_add(1);
        Ok(None)
    });
    let generation = match existing {
        Ok(Some(triple)) => return Ok(triple),
        Ok(None) => POOL.with(|slot| slot.borrow().next_worker_gen),
        Err(reply) => return Err(reply),
    };
    let Some(live) = spawn_worker(generation) else {
        let became_unsupported = POOL.with(|slot| slot.borrow_mut().health.on_worker_error());
        return Err(if became_unsupported {
            WorkerReply::Unsupported
        } else {
            WorkerReply::Error
        });
    };
    let handle = live.worker.clone();
    let displaced = POOL.with(|slot| {
        let mut pool = slot.borrow_mut();
        if !pool.health.can_use_worker() {
            return Err(live);
        }
        let term_gen = pool.terminate_gen;
        if let Some(current) = &pool.worker {
            return Ok((
                current.worker.clone(),
                current.generation,
                term_gen,
                Some(live),
            ));
        }
        bump_idle_gen(&mut pool);
        pool.worker = Some(live);
        Ok((handle.clone(), generation, term_gen, None))
    });
    match displaced {
        Ok((worker, cur_gen, term_gen, extra)) => {
            if let Some(extra) = extra {
                extra.shutdown();
            }
            Ok((worker, cur_gen, term_gen))
        }
        Err(extra) => {
            extra.shutdown();
            Err(WorkerReply::Unsupported)
        }
    }
}

fn decode_worker_message(val: &JsValue) -> WorkerAttempt {
    let status_raw = Reflect::get(val, &JsValue::from_str("status"))
        .ok()
        .and_then(|v| v.as_string());
    let Some(status_raw) = status_raw else {
        return WorkerAttempt::Reply(WorkerReply::Error);
    };
    if status_raw == "cancelled" {
        return WorkerAttempt::Stop;
    }
    match parse_worker_status(&status_raw) {
        WorkerStatus::Ok => {
            let Ok(buf_val) = Reflect::get(val, &JsValue::from_str("buf")) else {
                return WorkerAttempt::Reply(WorkerReply::Error);
            };
            let Ok(ab) = buf_val.dyn_into::<ArrayBuffer>() else {
                return WorkerAttempt::Reply(WorkerReply::Error);
            };
            let byte_len = ab.byte_length() as usize;
            if byte_len == 0 {
                return WorkerAttempt::Reply(WorkerReply::Error);
            }
            if byte_len > MAX_VIDEO_THUMBNAIL_BYTES {
                return WorkerAttempt::Reply(WorkerReply::Oversized);
            }
            WorkerAttempt::Reply(WorkerReply::Ok(Uint8Array::new(&ab).to_vec()))
        }
        WorkerStatus::Oversized => WorkerAttempt::Reply(WorkerReply::Oversized),
        WorkerStatus::Unsupported => WorkerAttempt::Reply(WorkerReply::Unsupported),
        WorkerStatus::Error => WorkerAttempt::Reply(WorkerReply::Error),
    }
}

async fn create_canvas_bitmap(
    canvas: &HtmlCanvasElement,
    deadline: Instant,
) -> Option<ImageBitmap> {
    let now = Instant::now();
    if now >= deadline {
        return None;
    }
    let remaining = deadline.saturating_duration_since(now);
    let window = dom::window()?;
    let promise = window
        .create_image_bitmap_with_html_canvas_element(canvas)
        .ok()?;
    bitmaps::await_image_bitmap_opt(promise, remaining).await
}

async fn encode_via_worker(
    canvas: &HtmlCanvasElement,
    mime: &str,
    quality: f64,
    deadline: Instant,
) -> WorkerAttempt {
    let now = Instant::now();
    if now >= deadline {
        return WorkerAttempt::Stop;
    }
    let worker_deadline =
        now + canvas_encode::worker_budget(deadline.saturating_duration_since(now));
    let (worker, worker_gen, term_gen) = match ensure_worker() {
        Ok(triple) => triple,
        Err(reply) => return WorkerAttempt::Reply(reply),
    };
    let mut idle_rearm = IdleRearmGuard {
        worker_gen: Some(worker_gen),
    };
    let Some(bitmap) = create_canvas_bitmap(canvas, worker_deadline).await else {
        if POOL.with(|slot| slot.borrow().terminate_gen != term_gen) {
            return WorkerAttempt::Stop;
        }
        let now = Instant::now();
        if now >= deadline {
            return WorkerAttempt::Stop;
        }
        if now >= worker_deadline {
            idle_rearm.worker_gen = None;
            handle_worker_failure(worker_gen);
            return WorkerAttempt::Reply(WorkerReply::TimedOut);
        }
        return WorkerAttempt::Reply(WorkerReply::Error);
    };
    let now = Instant::now();
    if now >= deadline {
        bitmap.close();
        return WorkerAttempt::Stop;
    }
    if now >= worker_deadline {
        bitmap.close();
        idle_rearm.worker_gen = None;
        handle_worker_failure(worker_gen);
        return WorkerAttempt::Reply(WorkerReply::TimedOut);
    }
    let wait = worker_deadline.saturating_duration_since(now);
    let mut resolve_fn: Option<Function> = None;
    let promise = Promise::new(&mut |resolve, _reject| {
        resolve_fn = Some(resolve);
    });
    let Some(resolve) = resolve_fn else {
        bitmap.close();
        return WorkerAttempt::Reply(WorkerReply::Error);
    };
    let registered = POOL.with(|slot| {
        let mut pool = slot.borrow_mut();
        if pool.terminate_gen != term_gen {
            return Err(WorkerAttempt::Stop);
        }
        if pool
            .worker
            .as_ref()
            .is_none_or(|w| w.generation != worker_gen)
        {
            return Err(WorkerAttempt::Reply(WorkerReply::Error));
        }
        bump_idle_gen(&mut pool);
        let id = alloc_job_id(&mut pool);
        pool.pending.insert(id, resolve);
        Ok(id)
    });
    let id = match registered {
        Ok(id) => id,
        Err(attempt) => {
            bitmap.close();
            return attempt;
        }
    };
    idle_rearm.worker_gen = None;
    let mut guard = PendingJobGuard {
        id: Some(id),
        worker_gen,
    };
    let msg = Object::new();
    let _ = Reflect::set(
        &msg,
        &JsValue::from_str("id"),
        &JsValue::from_f64(id as f64),
    );
    let _ = Reflect::set(&msg, &JsValue::from_str("bitmap"), &bitmap);
    let _ = Reflect::set(&msg, &JsValue::from_str("mime"), &JsValue::from_str(mime));
    let _ = Reflect::set(
        &msg,
        &JsValue::from_str("quality"),
        &JsValue::from_f64(quality),
    );
    let _ = Reflect::set(
        &msg,
        &JsValue::from_str("maxBytes"),
        &JsValue::from_f64(MAX_VIDEO_THUMBNAIL_BYTES as f64),
    );
    let transfer = Array::of1(&bitmap);
    if worker.post_message_with_transfer(&msg, &transfer).is_err() {
        bitmap.close();
        drop(guard);
        return WorkerAttempt::Reply(WorkerReply::Error);
    }
    match timeout(wait, JsFuture::from(promise)).await {
        Ok(Ok(val)) => {
            guard.id = None;
            let attempt = decode_worker_message(&val);
            if matches!(attempt, WorkerAttempt::Reply(WorkerReply::Unsupported)) {
                terminate_worker_if_gen(worker_gen, "unsupported");
            }
            attempt
        }
        Ok(Err(_)) => {
            drop(guard);
            WorkerAttempt::Reply(WorkerReply::Error)
        }
        Err(_) => {
            guard.id = None;
            handle_worker_failure(worker_gen);
            WorkerAttempt::Reply(WorkerReply::TimedOut)
        }
    }
}

fn encode_via_data_url(canvas: &HtmlCanvasElement, mime: &str, quality: f64) -> Option<Vec<u8>> {
    let options =
        if mime.eq_ignore_ascii_case("image/jpeg") || mime.eq_ignore_ascii_case("image/webp") {
            JsValue::from_f64(quality)
        } else {
            JsValue::UNDEFINED
        };
    let url = canvas
        .to_data_url_with_type_and_encoder_options(mime, &options)
        .ok()?;
    canvas_encode::parse_data_url(&url, mime, MAX_VIDEO_THUMBNAIL_BYTES)
}

/// Encodes `canvas` as `mime` (`quality` for JPEG/WebP) within `deadline`; returns `None`
/// past `deadline`, when the output exceeds [`MAX_VIDEO_THUMBNAIL_BYTES`], or when the
/// page stops. Uses a dedicated Worker with `OffscreenCanvas.convertToBlob` and falls
/// back to bounded `HTMLCanvasElement.toDataURL`. Never calls `HTMLCanvasElement.toBlob`.
pub(crate) async fn canvas_to_bytes(
    canvas: &HtmlCanvasElement,
    mime: &str,
    quality: f64,
    deadline: Instant,
) -> Option<Vec<u8>> {
    if Instant::now() >= deadline
        || crate::shell::STOPPED.load(std::sync::atomic::Ordering::Relaxed)
    {
        return None;
    }
    let use_worker = POOL.with(|slot| slot.borrow().health.can_use_worker());
    if !use_worker {
        return encode_via_data_url(canvas, mime, quality);
    }
    let reply = match encode_via_worker(canvas, mime, quality, deadline).await {
        WorkerAttempt::Reply(reply) => reply,
        WorkerAttempt::Stop => return None,
    };
    if crate::shell::STOPPED.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let has_time_left = Instant::now() < deadline;
    let outcome = POOL.with(|slot| {
        let mut pool = slot.borrow_mut();
        classify_worker_reply(reply, &mut pool.health, has_time_left)
    });
    match outcome {
        EncodeOutcome::Bytes(bytes) => Some(bytes),
        EncodeOutcome::Stop => None,
        EncodeOutcome::FallbackDataUrl => encode_via_data_url(canvas, mime, quality),
    }
}

/// Terminates any live encode worker, cancels its idle timer, and wakes pending jobs so
/// they exit immediately without running the `toDataURL` fallback.
pub(crate) fn terminate() {
    let action = POOL.with(|slot| {
        let mut pool = slot.borrow_mut();
        pool.terminate_gen = pool.terminate_gen.wrapping_add(1);
        let live = pool.worker.take();
        let pending: Vec<Function> = pool.pending.drain().map(|(_, f)| f).collect();
        bump_idle_gen(&mut pool);
        (live, pending)
    });
    if let Some(live) = action.0 {
        live.shutdown();
    }
    resolve_pending(action.1, "cancelled");
}
