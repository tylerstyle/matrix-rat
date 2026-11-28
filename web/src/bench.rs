//! Opt-in headless measurement harness for browser half-block pictures
//! (`--features bench-pictures`, opened with `?bench-pictures`). Compiled out of normal
//! builds so the shipped wasm carries zero extra bytes.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use js_sys::Promise;
use matrix_rat_engine::engine::bench_pictures;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen_futures::JsFuture;

use crate::dom;
use crate::shell::Shell;

thread_local! {
    static SHELL: RefCell<Weak<Shell>> = const { RefCell::new(Weak::new()) };
    static DRAW_MS: RefCell<Vec<f64>> = const { RefCell::new(Vec::new()) };
    static KEYS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static PAYLOADS: RefCell<Vec<Vec<u8>>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn register(shell: &Rc<Shell>) {
    SHELL.with(|slot| *slot.borrow_mut() = Rc::downgrade(shell));
}

pub(crate) fn now_ms() -> f64 {
    dom::window()
        .and_then(|w| w.performance())
        .map_or(0.0, |p| p.now())
}

pub(crate) fn record_draw(ms: f64) {
    DRAW_MS.with(|log| log.borrow_mut().push(ms));
}

async fn next_animation_frame() {
    let Some(window) = dom::window() else {
        return;
    };
    let promise = Promise::new(&mut |resolve, _| {
        let cb = Closure::once_into_js(move || {
            let _ = resolve.call0(&wasm_bindgen::JsValue::NULL);
        });
        let _ = window.request_animation_frame(cb.unchecked_ref());
    });
    let _ = JsFuture::from(promise).await;
}

fn fmt_f64_list(values: &[f64]) -> String {
    let items: Vec<String> = values.iter().map(|v| format!("{v:.3}")).collect();
    format!("[{}]", items.join(","))
}

fn shell_rc() -> Option<Rc<Shell>> {
    SHELL.with(|slot| slot.borrow().upgrade())
}

/// Sets up a `#bench` room with `count` picture messages of `dims = (width, height)` and
/// pre-encodes `count` realistic thumbnails (`thumb_w` × `thumb_h`, JPEG or PNG) outside
/// the measured window.
#[wasm_bindgen]
pub async fn bench_prepare(
    count: usize,
    disp_w: u32,
    disp_h: u32,
    thumb_w: u32,
    thumb_h: u32,
    sticker: bool,
    png: bool,
) -> String {
    let Some(shell) = shell_rc() else {
        return "{\"error\":\"no shell\"}".to_owned();
    };
    let payloads: Vec<Vec<u8>> = (0..count)
        .map(|i| bench_pictures::synthetic_thumbnail(i, thumb_w, thumb_h, png))
        .collect();
    let sizes: Vec<String> = payloads.iter().map(|b| b.len().to_string()).collect();
    let keys = shell.with_app_mut(|app| {
        bench_pictures::setup_picture_room(app, count, (disp_w, disp_h), sticker)
    });
    KEYS.with(|slot| *slot.borrow_mut() = keys);
    PAYLOADS.with(|slot| *slot.borrow_mut() = payloads);
    shell.kick_frame();
    // Let the placeholder frame draw and settle before measurements start.
    next_animation_frame().await;
    next_animation_frame().await;
    DRAW_MS.with(|log| log.borrow_mut().clear());
    format!("{{\"count\":{count},\"bytes\":[{}]}}", sizes.join(","))
}

/// Runs the real single-thread browser decode + progressive half-block encode + DOM draw
/// pipeline for all prepared thumbnails, yielding one macrotask (`setTimeout(0)`) before
/// each decode just like `matrix::media::Media::fetch` on wasm.
#[wasm_bindgen]
pub async fn bench_decode_and_draw() -> String {
    let Some(shell) = shell_rc() else {
        return "{\"error\":\"no shell\"}".to_owned();
    };
    let keys = KEYS.with(|slot| slot.borrow().clone());
    let payloads = PAYLOADS.with(|slot| slot.borrow().clone());
    DRAW_MS.with(|log| log.borrow_mut().clear());

    let start = now_ms();
    let mut decode_ms = Vec::with_capacity(payloads.len());

    for (key, bytes) in keys.iter().zip(payloads.iter()) {
        // Same macrotask yield as `matrix::media::decode_on_browser`.
        bench_pictures::yield_turn().await;
        let t0 = now_ms();
        let decoded = bench_pictures::decode_thumbnail(bytes);
        let t1 = now_ms();
        decode_ms.push(t1 - t0);
        if let Ok(decoded) = decoded {
            shell.with_app_mut(|app| bench_pictures::deliver_thumbnail(app, key, decoded));
            shell.kick_frame();
        }
    }

    // Wait until progressive encoding (`BROWSER_ENCODE_PER_FRAME`) finishes drawing every
    // visible picture (no more frames recorded over two consecutive animation frames).
    let mut idle_frames = 0u32;
    let mut last_draws = DRAW_MS.with(|log| log.borrow().len());
    let mut end_ms = now_ms();
    for _ in 0..120 {
        next_animation_frame().await;
        let cur = DRAW_MS.with(|log| log.borrow().len());
        if cur > last_draws {
            last_draws = cur;
            idle_frames = 0;
            end_ms = now_ms();
        } else {
            idle_frames += 1;
            if idle_frames >= 2 {
                break;
            }
        }
    }
    let draw_ms = DRAW_MS.with(|log| std::mem::take(&mut *log.borrow_mut()));
    let total_ms = end_ms - start;
    format!(
        "{{\"totalMs\":{total_ms:.3},\"decodeMs\":{},\"drawMs\":{}}}",
        fmt_f64_list(&decode_ms),
        fmt_f64_list(&draw_ms),
    )
}

#[wasm_bindgen]
pub fn bench_reset_draws() {
    DRAW_MS.with(|log| log.borrow_mut().clear());
}

#[wasm_bindgen]
pub fn bench_take_draws() -> String {
    let draw_ms = DRAW_MS.with(|log| std::mem::take(&mut *log.borrow_mut()));
    fmt_f64_list(&draw_ms)
}
