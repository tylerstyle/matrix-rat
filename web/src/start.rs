//! The module's start (docs/developers/WEB-PHASE-2.md §2, "Start"): the panic hook, the frame
//! check, the top bar, then the font and the shell.

use std::sync::atomic::{AtomicBool, Ordering};

use matrix_rat_engine::engine::crash;
use matrix_rat_engine::engine::{hand_over_oauth_answer, is_oauth_answer};
use wasm_bindgen::prelude::wasm_bindgen;

use crate::shell::STOPPED;
use crate::{dom, lock, notify_dom, page, service_worker};

/// Called by wasm-bindgen's loader once the module is instantiated.
#[wasm_bindgen(start)]
pub fn start() {
    install_panic_hook();
    if dom::is_framed() {
        dom::log_kind("refused to run inside another page");
        dom::show_overlay(
            "matrix-rat runs only as a page of its own, not inside another page.",
            None,
        );
        return;
    }
    let search = dom::search();
    #[cfg(feature = "bench-pictures")]
    let demo = page::wants_demo(&search) || search.contains("bench-pictures");
    #[cfg(not(feature = "bench-pictures"))]
    let demo = page::wants_demo(&search);
    // Answer `sw.js`'s `notice-probe` from the very start (before fonts or Web Locks):
    // non-demo pages report `{ owns: false, pending: true }` until the Web Lock / shell
    // startup decides ownership (so `sw.js` focuses and waits instead of opening a
    // duplicate window), while `?demo` reports `{ owns: false, pending: false }` at once.
    notify_dom::set_ownership_pending(!demo);
    notify_dom::install_worker_message_listener();
    let version = env!("CARGO_PKG_VERSION");
    dom::set_text(
        "bar-version",
        &page::bar_text(version, dom::meta("preview").as_deref()),
    );
    // A page shown again from the back-forward cache is not the page it was: another of
    // the origin may have run since, and a login by the browser it sent away did not come
    // back. It loads anew, and its start finds out.
    dom::reload_when_shown_again();
    if !demo && is_oauth_answer(&search) {
        // An account service's answer (a login by the browser, or what is left of
        // one): to the worker's start, which checks it against the login under way in
        // this tab; out of the address bar and the history at once.
        hand_over_oauth_answer(search);
        dom::clean_address();
    }
    // From here the worker may be registered, even if the start panics (the hook does).
    service_worker::allow_register();
    wasm_bindgen_futures::spawn_local(async move {
        // Kick off both bundled font loads eagerly so they overlap with Web Lock
        // acquisition; ratzilla still awaits them before measuring the cell grid.
        let fonts = dom::start_font_loads();
        // The page's listeners hold the shell from here on, for the page's whole life.
        // The demo keeps nothing, and runs in any number of pages; the session in one.
        if demo {
            dom::wait_font_loads(fonts).await;
            let _ = lock::start_shell(true);
        } else {
            lock::run_here(fonts).await;
        }
        // After the start, never before it: the worker keeps the build's files for a
        // start without the network, and offers a new build in the bar. Also after a
        // failed start, so a build that mends it can come in.
        service_worker::register();
    });
}

/// Dedicated first-panic latch separate from [`STOPPED`] (Browser N1): a failed startup
/// sets `STOPPED` before waiting for worker shutdown, so a panic during shutdown must
/// still record the note and release all Web Locks.
static PANICKED: AtomicBool = AtomicBool::new(false);

/// Whether this page has stopped as it should and says so on its overlay: its session went
/// to another tab, or the app was closed. Not [`STOPPED`], which a failed start and a trap
/// set as well: a panic after those is a crash like any other.
static ENDED_WELL: AtomicBool = AtomicBool::new(false);

/// Called once the overlay says why the page has stopped as it should. A task of the SDK's
/// can still run then; a panic of it is no crash of a page that had already stopped.
pub(crate) fn note_ended_well() {
    ENDED_WELL.store(true, Ordering::SeqCst);
}

/// A panic ends the module: on wasm32 there is no unwinding, so nothing catches it (not
/// even the `catch_unwind` around matrix-sdk #5416, `matrix::paging`). The hook says
/// where it happened, never what (its message can quote the text it failed on), and the
/// page says that the app stopped and how to start it again. Drafts are in the storage
/// already. A page that had ended well keeps its overlay's words and records nothing, and one
/// that was refused a write while it was frozen loads again.
fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        // Always arm the permanent panic fence so any still-running worker task wakes,
        // stops sync and the send queue, and exits as abandoned before Web Locks are
        // released, and run safe DOM/media/secret teardown before any first-note-wins
        // early return.
        STOPPED.store(true, Ordering::SeqCst);
        // Asked before anything shuts the gate for good.
        let refused = dom::db_gate_refused();
        matrix_rat_engine::engine::abandon_browser_on_panic();
        dom::unregister_crash_stop();
        if matrix_rat_engine::engine::has_active_worker() {
            // Defer Web Lock release until the worker finishes abandoning (notifying
            // JS via `notifyWorkerStopped`), bounded by a pure-JS 3 s timer if the
            // panic happened inside the worker task itself.
            if !dom::js_defer_crash_lock_release(3000) {
                lock::let_go_of_all();
            }
        } else {
            // No worker is running: another page (or this one, reloaded) may run now.
            lock::let_go_of_all();
        }
        dom::js_crash_teardown();
        // Symmetric first-note-wins (Finding #3, Browser N1 & N4): neither a secondary
        // Rust panic nor a panic after an earlier JS trap may overwrite `mr.crash_note`,
        // `#overlay-note`, or emit a duplicate panic console line.
        let already_recorded = dom::is_crash_recorded();
        let ended_well = ENDED_WELL.load(Ordering::SeqCst);
        let file = info.location().map(std::panic::Location::file);
        let line = info.location().map(std::panic::Location::line);
        let report = page::panic_report(&PANICKED, already_recorded, ended_well, refused);
        if let Some(said) = page::panic_line(report, file, line) {
            dom::log_kind(&said);
        }
        match report {
            page::PanicReport::Record => {}
            page::PanicReport::LoadAgain => {
                if let Some(by_hand) = lock::load_again_or_say(0, lock::reload_by_hand()) {
                    dom::show_stopped(&by_hand);
                    service_worker::on_panicked();
                }
                return;
            }
            page::PanicReport::LeftOver | page::PanicReport::Ignore => return,
        }
        let now = crash::now_utc_secs();
        let demo = page::wants_demo(&dom::search());
        // Record this crash timestamp in `sessionStorage` (`mr.crash_loop`) for non-demo
        // runs so a second crash within 60 s triggers a safe event-cache-only reset on
        // next load (`A1-7`, `L5`).
        if !demo && let Some(now_secs) = now {
            let updated = crash::record_crash_loop(
                dom::session_get(crash::CRASH_LOOP_KEY).as_deref(),
                now_secs,
            );
            let _ = dom::session_set(crash::CRASH_LOOP_KEY, &updated);
        }
        let note = page::format_crash_note(dom::meta("build").as_deref(), file, line, now);
        // Quota/private-mode safe: returns `false` on `localStorage` error so the overlay
        // tells the user the note was not saved and to copy it now (Finding #18).
        let saved = dom::local_set(crash::STORAGE_KEY, &note);
        let offer_reset = page::can_offer_cache_reset(
            demo,
            dom::local_get("mr.session").is_some(),
            dom::session_storage_writable(),
        );
        dom::show_stopped_with_note("matrix-rat stopped.", &note, saved, offer_reset);
        // Flip `#bar` synchronously without spawning a future into dead Wasm (`A7-9`).
        service_worker::on_panicked();
    }));
}

/// Opt-in headless smoke hook (`--features test-crash-hook`, forbidden in release builds
/// by `tools/check_dist.py`) to exercise the real Wasm panic hook end-to-end with a canary
/// payload that must never appear in `#overlay-note`, `mr.crash_note`, or the console.
#[cfg(feature = "test-crash-hook")]
#[wasm_bindgen]
pub fn test_crash_hook_panic() {
    panic!("CANARY_WASM_PANIC_SECRET @alice:secret.org /home/alice/private.key");
}

/// Opt-in headless smoke hook (`--features test-crash-hook`, forbidden in release builds
/// by `tools/check_dist.py`) that sets `STOPPED = true` while this page still holds its
/// `mr.page`/`mr.worker` Web Locks (simulating a failed start awaiting worker shutdown),
/// proving a subsequent panic still writes `mr.crash_note` and calls `lock::let_go_of_all()`
/// because the hook latches on [`PANICKED`] rather than [`STOPPED`] (Browser N1 / L2).
#[cfg(feature = "test-crash-hook")]
#[wasm_bindgen]
pub fn test_crash_hook_mark_stopped() {
    STOPPED.store(true, Ordering::SeqCst);
}

/// Opt-in headless smoke hook (`--features test-crash-hook`, forbidden in release builds
/// by `tools/check_dist.py`) that executes a real non-panic WebAssembly `unreachable` trap
/// from a `requestAnimationFrame` callback. Bypasses Rust's panic hook completely, proving
/// the pure-JS `window` `"error"` guard catches a genuine Wasm trap, writes a sanitized
/// `wasm-oom-or-trap` crash note, and releases Web Locks cleanly (`L4`).
#[cfg(feature = "test-crash-hook")]
#[wasm_bindgen]
pub fn test_crash_hook_unreachable_async() {
    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;

    if let Some(window) = dom::window() {
        let cb = Closure::<dyn FnMut()>::once_into_js(|| -> () {
            core::arch::wasm32::unreachable();
        });
        let _ = window.request_animation_frame(cb.unchecked_ref());
    }
}
