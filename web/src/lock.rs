//! One page of matrix-rat runs the session on an origin (docs/developers/WEB-PHASE-2.md §2, "One
//! page"): two tabs or windows (or a tab and the installed app) on one record, one
//! rotating refresh token and one crypto store would spend each other's tokens and fork
//! the device's keys. The Web Locks API keeps them apart:
//!
//! - [`PAGE`] is held by the page that runs the session, for its whole life. A page
//!   that does not get it says that matrix-rat is open elsewhere, and offers "Use
//!   here", which takes it (`steal`); the page it was taken from stops (its overlay says
//!   so, with Reload) and runs nothing more.
//! - [`WORKER`] is held while the page's worker runs: a page that took over waits for
//!   the one it took over from to stop its worker (whose last act saves the session's
//!   tokens) before its own opens the stores. On Page Lifecycle `freeze`, the frozen tab
//!   arms the session write fence synchronously, pauses sync, and releases [`WORKER`]
//!   while keeping [`PAGE`], so another tab's `"Use here"` never deadlocks (`A1-8`,
//!   `A1-9`, `H1`). Note: Chromium's desktop automatic background-tab `FreezingPolicy`
//!   ordinarily exempts pages holding Web Locks or blocking IndexedDB locks, though
//!   explicit freezing (CDP, `chrome://discards`, Android background suspension) can
//!   still fire `freeze`, and the write fence is required either way. On `resume`, the
//!   tab checks [`PAGE`] before disarming the fence; if another tab took over, it
//!   abandons its worker without touching IndexedDB or `mr.session`.
//! - Waiting for [`WORKER`] (`Mode::Wait`) is bounded with `AbortController` + timeout,
//!   offering Retry / Cancel instead of hanging forever (`A1-8`).
//!
//! Where `navigator.locks` is unavailable (plain LAN HTTP or restricted WebView), a
//! lightweight `BroadcastChannel("mr.tab")` (with `storage`-event fallback) peer probe
//! and takeover handshake coordinates single-tab ownership before opening IndexedDB.
//!
//! A page lets go of its locks when its start fails (once its worker has ended), when
//! it panics, and via pure-JS teardown if Wasm traps (`A7-8`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use js_sys::{Array, Function, Object, Promise, Reflect};
use matrix_rat_engine::engine::{
    Instant, MatrixHandle, is_browser_write_fenced, set_browser_write_fenced, sleep_until,
    yield_turn,
};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{AbortController, BroadcastChannel, Event, MessageEvent, StorageEvent, Window};

use crate::dom::GateShut;
use crate::shell::{STOPPED, Shell, Work};
use crate::tab_lock::{
    self, FreezeAction, FreezeTracker, Heartbeat, OwnerReaction, PEER_CHANNEL,
    PEER_HEARTBEAT_INTERVAL_MS, PEER_PROBE_WAIT_MS, PEER_STEAL_ACK_MS, PEER_STEAL_STOP_TIMEOUT_MS,
    PEER_STORAGE_BUS, PEER_STORAGE_OWNER, PeerMsg, ReacquireDecision, ResumeAction, StealReaction,
    WORKER_WAIT_LONG_MS, WORKER_WAIT_TIMEOUT_MS, WaitOutcome, WaitResult,
};
use crate::{dom, notify_dom, page, service_worker, start};

/// Held by the page that runs the session, for its whole life.
const PAGE: &str = "mr.page";
/// Held while the page's worker runs (released on `freeze`, re-acquired on `resume`).
const WORKER: &str = "mr.worker";

/// How a lock is asked for.
#[derive(Clone, Copy)]
enum Mode {
    /// Only if no page holds it.
    IfAvailable,
    /// Taken from the page that holds it ("Use here").
    Steal,
}

enum Taken {
    Held(Held),
    /// Another page holds it.
    Elsewhere,
    /// No Web Locks here (`navigator.locks`).
    Unsupported,
    /// Web Locks are here, but the request failed.
    Failed,
}

enum WaitTaken {
    Held(Held),
    TimedOut,
    Failed,
}

enum ActiveLock {
    WebLocks(Rc<Here>),
    Peer(Rc<PeerSession>),
}

thread_local! {
    /// The `release` of every lock this page was granted, for the panic hook
    /// ([`let_go_of_all`]).
    static GRANTED: RefCell<Vec<Function>> = const { RefCell::new(Vec::new()) };
    /// Active session ownership handle for Page Lifecycle `freeze` / `resume` (`A1-8`, `A1-9`).
    static ACTIVE_SESSION: RefCell<Option<ActiveLock>> = const { RefCell::new(None) };
    /// JS-callable stop callback registered with `__mrCrashOverlay.registerStop` (`M1`).
    static STOP_HANDLER: RefCell<Option<Closure<dyn FnMut() -> JsValue>>> = const { RefCell::new(None) };
    /// Monotonic sequence counter for `localStorage` peer-bus frames.
    static STORAGE_SEQ: Cell<u64> = const { Cell::new(0) };
}

fn clear_trap_stop_handler() {
    dom::unregister_crash_stop();
    STOP_HANDLER.with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut() {
            *slot = None;
        }
    });
}

fn install_trap_stop_handler_web_locks(here: &Rc<Here>) {
    clear_trap_stop_handler();
    let weak = Rc::downgrade(here);
    let closure = Closure::<dyn FnMut() -> JsValue>::new(move || {
        STOPPED.store(true, Ordering::SeqCst);
        set_browser_write_fenced(true);
        let Some(here) = weak.upgrade() else {
            return JsValue::UNDEFINED;
        };
        here.lost.set(true);
        here.lose_started.set(true);
        here.abort_pending_wait();
        let shell = here.shell.try_borrow_mut().ok().and_then(|mut s| s.take());
        let Some(shell) = shell else {
            return JsValue::UNDEFINED;
        };
        shell.abandon_for_trap();
        let Some((done, resolve)) = resolvable() else {
            return JsValue::UNDEFINED;
        };
        wasm_bindgen_futures::spawn_local(async move {
            shell.worker_stopped().await;
            let _ = resolve.call0(&JsValue::NULL);
        });
        done.into()
    });
    dom::register_crash_stop(closure.as_ref().unchecked_ref());
    STOP_HANDLER.with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut() {
            *slot = Some(closure);
        }
    });
}

fn install_trap_stop_handler_peer(peer: &Rc<PeerSession>) {
    clear_trap_stop_handler();
    let weak = Rc::downgrade(peer);
    let closure = Closure::<dyn FnMut() -> JsValue>::new(move || {
        STOPPED.store(true, Ordering::SeqCst);
        set_browser_write_fenced(true);
        let Some(peer) = weak.upgrade() else {
            return JsValue::UNDEFINED;
        };
        // Its entry in `mr.tab_owner` goes as a lock does: by the loader, once the worker has
        // ended and the gate is shut for good (`dom::note_peer_tab`).
        peer.lost.set(true);
        let shell = peer.shell.try_borrow_mut().ok().and_then(|mut s| s.take());
        peer.transport.close();
        let Some(shell) = shell else {
            return JsValue::UNDEFINED;
        };
        shell.abandon_for_trap();
        let Some((done, resolve)) = resolvable() else {
            return JsValue::UNDEFINED;
        };
        wasm_bindgen_futures::spawn_local(async move {
            shell.worker_stopped().await;
            let _ = resolve.call0(&JsValue::NULL);
        });
        done.into()
    });
    dom::register_crash_stop(closure.as_ref().unchecked_ref());
    STOP_HANDLER.with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut() {
            *slot = Some(closure);
        }
    });
}

fn track_granted(release: &Function) {
    dom::register_crash_lock(release);
    GRANTED.with(|granted| {
        if let Ok(mut granted) = granted.try_borrow_mut() {
            granted.push(release.clone());
        }
    });
}

fn untrack_granted(release: &Function) {
    dom::unregister_crash_lock(release);
    GRANTED.with(|granted| {
        if let Ok(mut granted) = granted.try_borrow_mut() {
            granted.retain(|f| !js_sys::Object::is(f.as_ref(), release.as_ref()));
        }
    });
}

/// The panic hook's: what this page says where it must not load again by itself
/// ([`Shell::reload_by_hand`]). Nor where the panic left something in use: nobody can tell.
pub(crate) fn reload_by_hand() -> Option<String> {
    ACTIVE_SESSION.with(|slot| {
        let unknown = || Some(page::RELOAD_TO_CONTINUE.to_owned());
        let Ok(slot) = slot.try_borrow() else {
            return unknown();
        };
        let shell = match slot.as_ref() {
            Some(ActiveLock::WebLocks(here)) => &here.shell,
            Some(ActiveLock::Peer(peer)) => &peer.shell,
            None => return unknown(),
        };
        match shell.try_borrow().as_deref() {
            Ok(Some(shell)) => shell.reload_by_hand(),
            _ => unknown(),
        }
    })
}

/// Lets the page load again by itself within `ms`, or gives back what it says instead:
/// `by_hand`, or that it did so too often just now.
pub(crate) fn load_again_or_say(ms: u32, by_hand: Option<String>) -> Option<String> {
    by_hand.or_else(|| (!dom::load_again_within(ms)).then(|| page::RELOAD_TO_CONTINUE.to_owned()))
}

/// The panic hook's: lets go of every lock this page holds, so that another page (or this
/// one, reloaded) can run the session. The module runs nothing more after a panic.
pub(crate) fn let_go_of_all() {
    clear_trap_stop_handler();
    let shut = dom::shut_db_gate_for_good();
    ACTIVE_SESSION.with(|slot| {
        if let Ok(slot) = slot.try_borrow()
            && let Some(ActiveLock::Peer(peer)) = slot.as_ref()
        {
            peer.cleanup_storage_keys(shut);
        }
    });
    GRANTED.with(|granted| {
        if let Ok(mut granted) = granted.try_borrow_mut() {
            for release in granted.drain(..) {
                dom::unregister_crash_lock(&release);
                let _ = release.call0(&JsValue::NULL);
            }
        }
    });
}

/// A lock this page holds, until it lets go ([`Held::release`]), it is taken from it,
/// or the page goes.
struct Held {
    /// Resolves the promise the lock is held by.
    release: Function,
    /// The request's promise: resolved once let go, rejected once taken away.
    ends: Promise,
}

impl Held {
    /// Waits until the lock is no longer this page's; whether another page took it.
    async fn taken_away(&self) -> bool {
        let taken = JsFuture::from(self.ends.clone()).await.is_err();
        untrack_granted(&self.release);
        taken
    }

    fn release(self, _shut: GateShut) {
        untrack_granted(&self.release);
        let _ = self.release.call0(&JsValue::NULL);
    }
}

/// `navigator.locks`, where there is one (web-sys has it only as an unstable API).
fn manager() -> Option<JsValue> {
    let navigator = web_sys::window()?.navigator();
    let locks = Reflect::get(&navigator, &JsValue::from_str("locks")).ok()?;
    (!locks.is_undefined() && !locks.is_null()).then_some(locks)
}

/// A resolvable promise: the promise and its `resolve`.
fn resolvable() -> Option<(Promise, Function)> {
    let mut resolve = None;
    let promise = Promise::new(&mut |done, _| resolve = Some(done));
    Some((promise, resolve?))
}

/// Non-blocking microtask probe checking whether `ends` (the `mr.page` lock promise) has
/// ALREADY rejected (i.e. stolen by another tab while this tab was frozen). Uses native
/// `Promise.race([ends, Promise.resolve("pending")])` so zero Rust closures attach to `ends`.
async fn probe_promise_rejected(ends: Promise) -> bool {
    let items = Array::new();
    items.push(&ends);
    items.push(&Promise::resolve(&JsValue::from_str("pending")));
    JsFuture::from(Promise::race(&items)).await.is_err()
}

/// Asks for the lock `name` with `ifAvailable` or `steal`.
async fn take(name: &str, mode: Mode) -> Taken {
    let Some(locks) = manager() else {
        return Taken::Unsupported;
    };
    let Some(request) = Reflect::get(&locks, &JsValue::from_str("request"))
        .ok()
        .and_then(|request| request.dyn_into::<Function>().ok())
    else {
        dom::log_kind("a lock could not be asked for");
        return Taken::Failed;
    };
    let (Some((answer, tell)), Some((hold, release))) = (resolvable(), resolvable()) else {
        dom::log_kind("a lock could not be asked for");
        return Taken::Failed;
    };
    let told = tell.clone();
    let callback = Closure::once_into_js(move |lock: JsValue| -> JsValue {
        let granted = !lock.is_null() && !lock.is_undefined();
        let found = if granted { "held" } else { "elsewhere" };
        let _ = told.call1(&JsValue::NULL, &JsValue::from_str(found));
        if granted {
            hold.into()
        } else {
            JsValue::UNDEFINED
        }
    });
    let options = Object::new();
    let flag = match mode {
        Mode::IfAvailable => "ifAvailable",
        Mode::Steal => "steal",
    };
    let _ = Reflect::set(&options, &JsValue::from_str(flag), &JsValue::TRUE);
    let Ok(ends) = request.call3(&locks, &JsValue::from_str(name), &options, &callback) else {
        dom::log_kind("a lock could not be asked for");
        return Taken::Failed;
    };
    let ends = Promise::resolve(&ends);
    let failed = Closure::once_into_js(move |_: JsValue| {
        let _ = tell.call1(&JsValue::NULL, &JsValue::from_str("failed"));
    });
    if let Some(catch) = Reflect::get(&ends, &JsValue::from_str("catch"))
        .ok()
        .and_then(|catch| catch.dyn_into::<Function>().ok())
    {
        let _ = catch.call1(&ends, &failed);
    }
    let found = JsFuture::from(answer)
        .await
        .ok()
        .and_then(|found| found.as_string());
    match found.as_deref() {
        Some("held") => {
            track_granted(&release);
            Taken::Held(Held { release, ends })
        }
        Some("elsewhere") => Taken::Elsewhere,
        _ => {
            dom::log_kind("a lock could not be asked for");
            Taken::Failed
        }
    }
}

/// Waits for `name` (`Mode::Wait`) up to `timeout_ms` using `AbortController` so takeover
/// can never hang indefinitely if another tab fails to release its worker lock (`A1-8`).
async fn take_wait_bounded(
    name: &str,
    timeout_ms: u64,
    abort_slot: &RefCell<Option<AbortController>>,
) -> WaitTaken {
    let Some(locks) = manager() else {
        return WaitTaken::Failed;
    };
    let Some(request) = Reflect::get(&locks, &JsValue::from_str("request"))
        .ok()
        .and_then(|request| request.dyn_into::<Function>().ok())
    else {
        dom::log_kind("a lock could not be asked for");
        return WaitTaken::Failed;
    };
    let (Some((answer, tell)), Some((hold, release))) = (resolvable(), resolvable()) else {
        dom::log_kind("a lock could not be asked for");
        return WaitTaken::Failed;
    };
    let cancelled = Rc::new(Cell::new(false));
    let settled = Rc::new(Cell::new(false));
    let controller = AbortController::new().ok();
    if let Some(ctrl) = controller.as_ref() {
        *abort_slot.borrow_mut() = Some(ctrl.clone());
    }

    let told = tell.clone();
    let cancelled_cb = cancelled.clone();
    let settled_cb = settled.clone();
    let release_cb = release.clone();
    let callback = Closure::once_into_js(move |lock: JsValue| -> JsValue {
        let granted = !lock.is_null() && !lock.is_undefined();
        if cancelled_cb.get() {
            // Timed out before callback fired: release immediately rather than leaking lock.
            if granted {
                let _ = release_cb.call0(&JsValue::NULL);
            }
            return JsValue::UNDEFINED;
        }
        settled_cb.set(true);
        let found = if granted { "held" } else { "failed" };
        let _ = told.call1(&JsValue::NULL, &JsValue::from_str(found));
        if granted {
            hold.into()
        } else {
            JsValue::UNDEFINED
        }
    });

    let options = Object::new();
    if let Some(ctrl) = controller.as_ref() {
        let _ = Reflect::set(&options, &JsValue::from_str("signal"), &ctrl.signal());
    }
    let Ok(ends) = request.call3(&locks, &JsValue::from_str(name), &options, &callback) else {
        *abort_slot.borrow_mut() = None;
        dom::log_kind("a lock could not be asked for");
        return WaitTaken::Failed;
    };
    let ends = Promise::resolve(&ends);
    let tell_err = tell.clone();
    let cancelled_err = cancelled.clone();
    let settled_err = settled.clone();
    let failed = Closure::once_into_js(move |_: JsValue| {
        if !settled_err.replace(true) {
            let reason = if cancelled_err.get() {
                "timeout"
            } else {
                "failed"
            };
            let _ = tell_err.call1(&JsValue::NULL, &JsValue::from_str(reason));
        }
    });
    if let Some(catch) = Reflect::get(&ends, &JsValue::from_str("catch"))
        .ok()
        .and_then(|catch| catch.dyn_into::<Function>().ok())
    {
        let _ = catch.call1(&ends, &failed);
    }

    // Bounded timeout timer: aborts the queued lock request and wakes `answer`.
    {
        let cancelled = cancelled.clone();
        let settled = settled.clone();
        let tell = tell.clone();
        let ctrl = controller.clone();
        wasm_bindgen_futures::spawn_local(async move {
            sleep_until(Instant::now() + Duration::from_millis(timeout_ms)).await;
            if !settled.replace(true) {
                cancelled.set(true);
                if let Some(ctrl) = ctrl {
                    ctrl.abort();
                }
                let _ = tell.call1(&JsValue::NULL, &JsValue::from_str("timeout"));
            }
        });
    }

    let found = JsFuture::from(answer)
        .await
        .ok()
        .and_then(|found| found.as_string());
    *abort_slot.borrow_mut() = None;
    match found.as_deref() {
        Some("held") => {
            track_granted(&release);
            WaitTaken::Held(Held { release, ends })
        }
        Some("timeout") => {
            dom::log_kind("timed out waiting for the other page's worker to stop");
            WaitTaken::TimedOut
        }
        _ => {
            dom::log_kind("a lock could not be asked for");
            WaitTaken::Failed
        }
    }
}

/// The lock `name`, if no page holds it. A few times: a page that reloads asks for its
/// locks while the page before it (in the same tab) may still be letting go of them.
async fn take_soon(name: &str) -> Taken {
    for _ in 0..4 {
        match take(name, Mode::IfAvailable).await {
            Taken::Elsewhere => sleep_until(Instant::now() + Duration::from_millis(250)).await,
            taken @ (Taken::Held(_) | Taken::Unsupported | Taken::Failed) => return taken,
        }
    }
    take(name, Mode::IfAvailable).await
}

/// What a page that runs the session has to let go of if it loses [`PAGE`].
#[derive(Default)]
struct Here {
    lost: Cell<bool>,
    /// Ensures `lose_taken_over` stops the shell at most once across `watch()` and `resume`.
    lose_started: Cell<bool>,
    freeze: Cell<FreezeTracker>,
    /// [`PAGE`]'s `release`, for a start that fails or times out.
    page: RefCell<Option<Function>>,
    /// [`PAGE`]'s `ends` promise, probed on `resume` to detect takeover while frozen.
    page_ends: RefCell<Option<Promise>>,
    /// Pending `AbortController` while waiting on `take_wait_bounded(WORKER)`.
    wait_abort: RefCell<Option<AbortController>>,
    worker: RefCell<Option<Held>>,
    shell: RefCell<Option<Rc<Shell>>>,
}

impl Here {
    /// Lets go of [`PAGE`]: its watch ends without a word.
    fn let_go_of_page(&self, _shut: GateShut) {
        let release = self.page.borrow_mut().take();
        if let Some(release) = release {
            untrack_granted(&release);
            let _ = release.call0(&JsValue::NULL);
        }
    }

    fn abort_pending_wait(&self) {
        if let Some(ctrl) = self.wait_abort.borrow_mut().take() {
            ctrl.abort();
        }
    }

    /// Stops this page cleanly after [`PAGE`] was stolen (idempotent across `watch()` and
    /// `on_resume()`). If this page already gave up `mr.worker` (e.g. on `freeze`), it
    /// stays write-fenced and abandons its worker WITHOUT saving drafts or tokens (`H1`).
    async fn stop_taken_over(&self) {
        self.lost.set(true);
        let prev_state = self.freeze.get().state();
        let already_released_worker =
            self.worker.borrow().is_none() || !matches!(prev_state, tab_lock::FreezeState::Running);
        let mut tracker = self.freeze.get();
        let _ = tracker.on_page_stolen();
        self.freeze.set(tracker);
        self.abort_pending_wait();
        if self.lose_started.replace(true) {
            return;
        }
        clear_trap_stop_handler();
        dom::mark_clean_stopped();
        let message = if already_released_worker {
            set_browser_write_fenced(true);
            page::MOVED_TO_ANOTHER_TAB
        } else {
            page::TAKEN_OVER
        };
        dom::log_kind("matrix-rat was opened in another tab or window: this page stopped");
        let shell = self.shell.borrow_mut().take();
        match shell {
            Some(shell) => {
                let message = shell.taken_over(message);
                if already_released_worker {
                    shell.abandon(&message);
                } else {
                    shell.lose(&message);
                }
                shell.worker_stopped().await;
            }
            None => {
                notify_dom::set_ownership_pending(false);
                dom::show_stopped(message);
                start::note_ended_well();
                service_worker::on_stopped();
            }
        }
        let shut = dom::shut_db_gate_for_good();
        let worker = self.worker.borrow_mut().take();
        if let Some(worker) = worker {
            worker.release(shut);
        }
    }
}

/// How long the worker of a page that loads again may take to end: its last act saves the
/// login's tokens. The gate before the stores is shut meanwhile.
const LOAD_AGAIN_WAIT_MS: u32 = 3_000;

/// Ends a page that is still the session's, but was refused a write while it was frozen
/// (the gate, [`dom::shut_db_gate`]): what the SDK has in memory is ahead of its stores, and
/// going on with that would lose keys. The page loads again, and its new start reads what is
/// stored: the room that was open, its draft, and what waits to be sent. Where that would
/// lose something, or just happened again and again, the page says so and leaves it to the
/// user ([`Shell::reload_by_hand`]).
async fn load_again(shell: Rc<Shell>, active: Option<ActiveLock>) {
    let stopped_before = match &active {
        Some(ActiveLock::WebLocks(here)) => {
            here.shell.borrow_mut().take();
            here.lose_started.replace(true)
        }
        Some(ActiveLock::Peer(peer)) => {
            peer.shell.borrow_mut().take();
            peer.lost.replace(true)
        }
        None => false,
    };
    if stopped_before {
        return;
    }
    clear_trap_stop_handler();
    let shut = dom::shut_db_gate_for_good();
    let by_hand = load_again_or_say(LOAD_AGAIN_WAIT_MS, shell.reload_by_hand());
    let by_itself = by_hand.is_none();
    dom::log_kind(if by_itself {
        "a write was refused while the page was frozen: this page loads again"
    } else {
        "a write was refused while the page was frozen: this page stopped"
    });
    // The login's record is apart from the stores, and this page's: tokens refreshed
    // meanwhile are saved now. The worker may take longer to end than this page waits.
    shell.disarm_write_fence();
    shell.lose(by_hand.as_deref().unwrap_or(page::LOADING_AGAIN));
    shell.worker_stopped().await;
    if by_itself {
        // What the worker said last is heard first.
        yield_turn().await;
        let Some(by_hand) = shell.reload_by_hand() else {
            // The locks go with the page, and the loader removes this tab's entry in
            // `mr.tab_owner`.
            dom::load_again_now();
            return;
        };
        dom::call_off_load_again();
        dom::show_stopped(&by_hand);
    }
    match active {
        Some(ActiveLock::WebLocks(here)) => {
            let worker = here.worker.borrow_mut().take();
            if let Some(worker) = worker {
                worker.release(shut);
            }
            here.let_go_of_page(shut);
        }
        Some(ActiveLock::Peer(peer)) => {
            peer.cleanup_storage_keys(shut);
            peer.transport.close();
        }
        None => {}
    }
}

/// Called synchronously from `document`'s `"freeze"` listener (`A1-8`, `A1-9`, `H1`).
/// Arms the session write fence synchronously (preventing `token_saver`, `SaveDraft`,
/// `UnknownToken`, or shutdown from mutating shared `mr.session`/IndexedDB), shuts the gate
/// before the SDK's own writes, pauses sync, and releases `mr.worker` while keeping `mr.page`
/// so another tab's `"Use here"` never deadlocks. (Drafts were already flushed on
/// `visibilitychange:hidden` before freeze.)
pub(crate) fn on_freeze(shell: &Rc<Shell>) {
    if shell.stopped() {
        return;
    }
    shell.arm_write_fence();
    let shut = dom::shut_db_gate();
    shell.run(Work::PauseSync);
    let active = ACTIVE_SESSION.with(|slot| {
        slot.try_borrow().ok().and_then(|slot| {
            slot.as_ref().map(|a| match a {
                ActiveLock::WebLocks(h) => ActiveLock::WebLocks(h.clone()),
                ActiveLock::Peer(p) => ActiveLock::Peer(p.clone()),
            })
        })
    });
    match active {
        Some(ActiveLock::WebLocks(here)) => {
            let mut tracker = here.freeze.get();
            let action = tracker.on_freeze();
            here.freeze.set(tracker);
            match action {
                FreezeAction::PauseAndReleaseWorker => {
                    let worker = here.worker.borrow_mut().take();
                    if let Some(worker) = worker {
                        worker.release(shut);
                    }
                    dom::log_kind("page frozen: paused sync and released worker lock");
                }
                FreezeAction::AbortPendingResume => {
                    dom::log_kind("page frozen: aborted pending worker lock reacquire");
                }
                FreezeAction::None => {}
            }
        }
        Some(ActiveLock::Peer(_)) => {
            dom::log_kind("page frozen: paused sync");
        }
        None => {}
    }
}

/// Called from `document`'s `"resume"` listener (`A1-8`, `A1-9`).
/// Checks whether another tab stole `mr.page` while frozen before touching IndexedDB;
/// only re-acquires `mr.worker` and resumes sync when this tab still owns the session.
pub(crate) fn on_resume(shell: &Rc<Shell>) {
    if shell.stopped() {
        return;
    }
    let active = ACTIVE_SESSION.with(|slot| {
        slot.try_borrow().ok().and_then(|slot| {
            slot.as_ref().map(|a| match a {
                ActiveLock::WebLocks(h) => ActiveLock::WebLocks(h.clone()),
                ActiveLock::Peer(p) => ActiveLock::Peer(p.clone()),
            })
        })
    });
    match active {
        Some(ActiveLock::WebLocks(here)) => {
            let shell = shell.clone();
            wasm_bindgen_futures::spawn_local(async move {
                if shell.stopped() {
                    return;
                }
                let ends = here.page_ends.borrow().clone();
                let stolen = here.lost.get()
                    || match ends {
                        Some(ends) => probe_promise_rejected(ends).await,
                        None => true,
                    };
                let action = {
                    let mut tracker = here.freeze.get();
                    let action = tracker.on_resume(stolen);
                    here.freeze.set(tracker);
                    action
                };
                match action {
                    ResumeAction::StopTakenOver => {
                        here.stop_taken_over().await;
                    }
                    ResumeAction::ReacquireWorker { generation } => {
                        let taken = take(WORKER, Mode::IfAvailable).await;
                        let worker = match taken {
                            Taken::Held(w) => Some(w),
                            Taken::Elsewhere | Taken::Unsupported | Taken::Failed => None,
                        };
                        let ends = here.page_ends.borrow().clone();
                        let stolen_now = here.lost.get()
                            || match ends {
                                Some(ends) => probe_promise_rejected(ends).await,
                                None => true,
                            };
                        let decision = {
                            let mut tracker = here.freeze.get();
                            let decision = tracker.on_worker_reacquired(
                                generation,
                                worker.is_some(),
                                stolen_now,
                                shell.stopped(),
                            );
                            here.freeze.set(tracker);
                            decision
                        };
                        match decision {
                            ReacquireDecision::KeepAndResumeSync => {
                                if let Some(worker) = worker {
                                    if shell.stopped() {
                                        worker.release(dom::shut_db_gate());
                                    } else {
                                        *here.worker.borrow_mut() = Some(worker);
                                        if !dom::reopen_db_gate() {
                                            let active = Some(ActiveLock::WebLocks(here));
                                            load_again(shell, active).await;
                                            return;
                                        }
                                        shell.disarm_write_fence();
                                        dom::log_kind(
                                            "page resumed: re-acquired worker lock and resumed sync",
                                        );
                                        shell.run(Work::ResumeSync);
                                        shell.nudge_sync();
                                    }
                                }
                            }
                            ReacquireDecision::ReleaseStale => {
                                if let Some(worker) = worker {
                                    worker.release(dom::shut_db_gate());
                                }
                            }
                            ReacquireDecision::Ignore => {}
                            ReacquireDecision::ReleaseAndStopTakenOver
                            | ReacquireDecision::StopTakenOver => {
                                if let Some(worker) = worker {
                                    worker.release(dom::shut_db_gate());
                                }
                                here.stop_taken_over().await;
                            }
                        }
                    }
                    ResumeAction::None => {}
                }
            });
        }
        Some(ActiveLock::Peer(peer)) => {
            if peer.was_stolen() {
                let peer = peer.clone();
                wasm_bindgen_futures::spawn_local(async move {
                    peer.stop_taken_over(false, true).await;
                });
            } else if dom::reopen_db_gate() {
                shell.disarm_write_fence();
                shell.run(Work::ResumeSync);
                shell.nudge_sync();
            } else {
                let active = Some(ActiveLock::Peer(peer));
                wasm_bindgen_futures::spawn_local(load_again(shell.clone(), active));
            }
        }
        None if !dom::reopen_db_gate() => {
            wasm_bindgen_futures::spawn_local(load_again(shell.clone(), None));
        }
        None => {
            // `?demo` or unsupported single-tab mode: safe to resume/nudge sync directly.
            shell.disarm_write_fence();
            shell.run(Work::ResumeSync);
            shell.nudge_sync();
        }
    }
}

/// The page's start, for a session: the shell runs if this is the one page that does.
/// `fonts` holds the eagerly started bundled-font load promise, awaited only once locks
/// are held and immediately before [`start_shell`] builds the ratzilla grid.
///
/// Where the user tapped Reload on a page that another tab had taken the session from, this
/// is the start it led to, and it takes the session back as "Use here" does.
pub(crate) async fn run_here(fonts: Option<Promise>) {
    // Asked before anything is awaited: the tap counts for a few seconds.
    let take_back = dom::take_back_asked();
    if take_back && manager().is_some() {
        steal(fonts).await;
        return;
    }
    match take_soon(PAGE).await {
        Taken::Held(page) => go(page, fonts).await,
        Taken::Elsewhere => offer(fonts),
        Taken::Unsupported => run_peer_fallback(fonts, take_back).await,
        Taken::Failed => {
            notify_dom::set_ownership_pending(false);
            dom::show_stopped(page::NO_LOCK);
            service_worker::on_stopped();
        }
    }
}

/// Another page runs the session: this one says so, and offers to take it over.
fn offer(fonts: Option<Promise>) {
    notify_dom::set_ownership_pending(false);
    dom::log_kind("matrix-rat is open in another tab or window");
    dom::show_choice(page::OPEN_ELSEWHERE, page::USE_HERE, move || {
        steal_and_go(fonts);
    });
}

fn steal_and_go(fonts: Option<Promise>) {
    wasm_bindgen_futures::spawn_local(steal(fonts));
}

/// Takes [`PAGE`] from the page that has it, and goes on as one that holds it.
async fn steal(fonts: Option<Promise>) {
    notify_dom::set_ownership_pending(true);
    dom::show_overlay(page::TAKING_OVER, None);
    match take(PAGE, Mode::Steal).await {
        Taken::Held(page) => go(page, fonts).await,
        Taken::Elsewhere | Taken::Unsupported | Taken::Failed => {
            notify_dom::set_ownership_pending(false);
            dom::show_stopped(page::NOT_TAKEN_OVER);
            service_worker::on_stopped();
        }
    }
}

/// This page holds [`PAGE`]: once the worker of a page it was taken from has stopped, the
/// shell starts. Taken away again meanwhile, the page says nothing more here: its watch
/// shows that it stopped, with Reload.
async fn go(page: Held, fonts: Option<Promise>) {
    let here = Rc::new(Here::default());
    *here.page.borrow_mut() = Some(page.release.clone());
    *here.page_ends.borrow_mut() = Some(page.ends.clone());
    wasm_bindgen_futures::spawn_local(watch(page, here.clone()));
    let (worker, wait_result) = match take_soon(WORKER).await {
        Taken::Held(worker) => (Some(worker), WaitResult::Held),
        Taken::Elsewhere if !here.lost.get() => {
            dom::log_kind("waiting for the other page's worker to stop");
            dom::show_overlay(page::WAITING, None);
            let still_waiting = Rc::new(Cell::new(true));
            {
                let still_waiting = still_waiting.clone();
                let here = here.clone();
                wasm_bindgen_futures::spawn_local(async move {
                    sleep_until(Instant::now() + Duration::from_millis(WORKER_WAIT_LONG_MS)).await;
                    if still_waiting.get() && !here.lost.get() {
                        dom::show_overlay(page::WAITING_LONG, None);
                    }
                });
            }
            let taken = take_wait_bounded(WORKER, WORKER_WAIT_TIMEOUT_MS, &here.wait_abort).await;
            still_waiting.set(false);
            match taken {
                WaitTaken::Held(worker) => (Some(worker), WaitResult::Held),
                WaitTaken::TimedOut => (None, WaitResult::TimedOut),
                WaitTaken::Failed => (None, WaitResult::Failed),
            }
        }
        Taken::Elsewhere | Taken::Unsupported | Taken::Failed => (None, WaitResult::Failed),
    };
    match tab_lock::wait_worker_outcome(here.lost.get(), wait_result) {
        WaitOutcome::AlreadyLostRelease => {
            notify_dom::set_ownership_pending(false);
            if let Some(worker) = worker {
                worker.release(GateShut::nothing_open());
            }
            return;
        }
        WaitOutcome::AlreadyLostNoLock => {
            notify_dom::set_ownership_pending(false);
            return;
        }
        WaitOutcome::TimedOutOfferRetry => {
            notify_dom::set_ownership_pending(false);
            here.let_go_of_page(GateShut::nothing_open());
            service_worker::on_stopped();
            dom::show_two_choices(
                page::WAITING_TIMED_OUT,
                page::RETRY,
                page::CANCEL,
                move || steal_and_go(fonts),
                || {
                    dom::show_stopped(page::TAKEOVER_CANCELLED);
                    service_worker::on_stopped();
                },
            );
            return;
        }
        WaitOutcome::FailedStop => {
            notify_dom::set_ownership_pending(false);
            dom::show_stopped(page::NO_LOCK);
            service_worker::on_stopped();
            here.let_go_of_page(GateShut::nothing_open());
            return;
        }
        WaitOutcome::StartShell => {}
    }
    let Some(worker) = worker else {
        notify_dom::set_ownership_pending(false);
        dom::show_stopped(page::NO_LOCK);
        service_worker::on_stopped();
        here.let_go_of_page(GateShut::nothing_open());
        return;
    };
    dom::wait_font_loads(fonts).await;
    // Re-check after awaiting fonts in case another tab took `PAGE` while waiting.
    if here.lost.get() {
        notify_dom::set_ownership_pending(false);
        worker.release(GateShut::nothing_open());
        return;
    }
    dom::hide_overlay();
    match start_shell(false) {
        Ok(shell) => {
            *here.worker.borrow_mut() = Some(worker);
            *here.shell.borrow_mut() = Some(shell);
            install_trap_stop_handler_web_locks(&here);
            ACTIVE_SESSION.with(|slot| {
                *slot.borrow_mut() = Some(ActiveLock::WebLocks(here.clone()));
            });
        }
        Err(handle) => {
            // The page says it could not start. Another may run the session once this
            // one's worker has ended.
            if let Some(handle) = handle {
                handle.stopped().await;
            }
            // A task of the SDK's can still run then.
            let shut = dom::shut_db_gate_for_good();
            worker.release(shut);
            here.let_go_of_page(shut);
        }
    }
}

/// Waits until [`PAGE`] is taken from this page ("Use here" in another): the page stops,
/// its worker first, then lets the other page's worker start.
async fn watch(page: Held, here: Rc<Here>) {
    if !page.taken_away().await {
        return;
    }
    here.stop_taken_over().await;
}

// --- Fallback peer lock when `navigator.locks` is absent (`A1-8`) -----------------------

fn random_tab_id() -> String {
    let mut bytes = [0u8; 8];
    let filled = dom::window()
        .and_then(|w| w.crypto().ok())
        .is_some_and(|c| c.get_random_values_with_u8_array(&mut bytes).is_ok());
    if !filled {
        let fallback =
            (js_sys::Date::now().to_bits()) ^ (js_sys::Math::random().to_bits().rotate_left(17));
        bytes = fallback.to_le_bytes();
    }
    tab_lock::format_tab_id(bytes)
}

type EventListenerSlot = RefCell<Option<Closure<dyn FnMut(Event)>>>;

enum PeerTransport {
    Broadcast {
        channel: BroadcastChannel,
        on_msg: EventListenerSlot,
    },
    Storage {
        window: Window,
        on_storage: EventListenerSlot,
    },
}

impl PeerTransport {
    fn open() -> Option<Self> {
        let window = dom::window()?;
        let has_bc = Reflect::get(&window, &JsValue::from_str("BroadcastChannel"))
            .ok()
            .is_some_and(|v| v.is_function());
        if has_bc && let Ok(channel) = BroadcastChannel::new(PEER_CHANNEL) {
            return Some(Self::Broadcast {
                channel,
                on_msg: RefCell::new(None),
            });
        }
        // Fallback for browsers without BroadcastChannel: `localStorage` + `storage` event.
        if window.local_storage().ok().flatten().is_some() {
            return Some(Self::Storage {
                window,
                on_storage: RefCell::new(None),
            });
        }
        None
    }

    fn send(&self, msg: &PeerMsg) {
        match self {
            Self::Broadcast { channel, .. } => {
                let _ = channel.post_message(&JsValue::from_str(&msg.encode()));
            }
            Self::Storage { .. } => {
                let seq = STORAGE_SEQ.with(|s| {
                    let next = s.get().wrapping_add(1);
                    s.set(next);
                    next
                });
                let frame = tab_lock::encode_storage_frame(seq, msg);
                let _ = dom::local_set(PEER_STORAGE_BUS, &frame);
            }
        }
    }

    fn set_handler(&self, mut handler: impl FnMut(PeerMsg) + 'static) {
        self.clear_handler();
        match self {
            Self::Broadcast { channel, on_msg } => {
                let closure = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                    if let Some(raw) = ev
                        .dyn_ref::<MessageEvent>()
                        .and_then(|me| me.data().as_string())
                        && let Some(msg) = PeerMsg::parse(&raw)
                    {
                        handler(msg);
                    }
                });
                if channel
                    .add_event_listener_with_callback("message", closure.as_ref().unchecked_ref())
                    .is_ok()
                {
                    *on_msg.borrow_mut() = Some(closure);
                }
            }
            Self::Storage { window, on_storage } => {
                let closure = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                    if let Some(se) = ev.dyn_ref::<StorageEvent>()
                        && se.key().as_deref() == Some(PEER_STORAGE_BUS)
                        && let Some(raw) = se.new_value()
                        && let Some(msg) = tab_lock::parse_storage_frame(&raw)
                    {
                        handler(msg);
                    }
                });
                if window
                    .add_event_listener_with_callback("storage", closure.as_ref().unchecked_ref())
                    .is_ok()
                {
                    *on_storage.borrow_mut() = Some(closure);
                }
            }
        }
    }

    fn clear_handler(&self) {
        match self {
            Self::Broadcast { channel, on_msg } => {
                if let Some(prev) = on_msg.borrow_mut().take() {
                    let _ = channel.remove_event_listener_with_callback(
                        "message",
                        prev.as_ref().unchecked_ref(),
                    );
                }
            }
            Self::Storage { window, on_storage } => {
                if let Some(prev) = on_storage.borrow_mut().take() {
                    let _ = window.remove_event_listener_with_callback(
                        "storage",
                        prev.as_ref().unchecked_ref(),
                    );
                }
            }
        }
    }

    fn close(&self) {
        self.clear_handler();
        if let Self::Broadcast { channel, .. } = self {
            channel.close();
        }
    }
}

impl Drop for PeerTransport {
    fn drop(&mut self) {
        self.close();
    }
}

struct PeerSession {
    tab_id: String,
    lost: Cell<bool>,
    /// Whether this tab ever wrote its entry in `mr.tab_owner` (a full storage refuses it).
    named: Cell<bool>,
    transport: PeerTransport,
    shell: RefCell<Option<Rc<Shell>>>,
}

impl PeerSession {
    /// Whether this tab, awake again, no longer has the session: also if `mr.tab_owner` names
    /// nobody, as after a tab that took over and was closed. Stricter than the heartbeat
    /// (`tab_lock::heartbeat`) on purpose, also for a tab that could never write its entry:
    /// after a sleep nothing proves that no other tab took over.
    fn was_stolen(&self) -> bool {
        self.lost.get()
            || tab_lock::peer_owner_stolen(
                &self.tab_id,
                dom::local_get(PEER_STORAGE_OWNER).as_deref(),
            )
    }

    /// Writes this tab's heartbeat into `mr.tab_owner` where that is its own to write
    /// (`tab_lock::heartbeat`): not over another tab's entry, even a stale one, and not while
    /// this page is frozen. The caller stops the page when it was taken over.
    fn heartbeat(&self) -> Heartbeat {
        if self.lost.get() {
            return Heartbeat::TakenOver;
        }
        let beat = tab_lock::heartbeat(
            &self.tab_id,
            dom::local_get(PEER_STORAGE_OWNER).as_deref(),
            self.named.get(),
            is_browser_write_fenced(),
        );
        if beat == Heartbeat::Write {
            self.write_entry();
        }
        beat
    }

    /// Writes the initial heartbeat unconditionally when taking ownership as a new owner.
    fn claim_heartbeat(&self) {
        if !self.lost.get() {
            self.write_entry();
        }
    }

    fn write_entry(&self) {
        let value = tab_lock::format_peer_owner(&self.tab_id, js_sys::Date::now());
        if dom::local_set(PEER_STORAGE_OWNER, &value) {
            self.named.set(true);
        }
    }

    /// Removes `mr.tab_owner` (if still ours) and `mr.tab_bus` on stop or exit (Nit 5):
    /// what the locks are elsewhere, so not before the gate is shut.
    fn cleanup_storage_keys(&self, _shut: GateShut) {
        if tab_lock::is_own_peer_owner(&self.tab_id, dom::local_get(PEER_STORAGE_OWNER).as_deref())
        {
            let _ = dom::local_remove(PEER_STORAGE_OWNER);
        }
        let _ = dom::local_remove(PEER_STORAGE_BUS);
    }

    async fn stop_taken_over(&self, notify_stealer: bool, abandon: bool) {
        if self.lost.replace(true) {
            return;
        }
        clear_trap_stop_handler();
        dom::mark_clean_stopped();
        dom::log_kind("matrix-rat was opened in another tab or window: this page stopped");
        if notify_stealer {
            self.transport.send(&PeerMsg::Stopping(self.tab_id.clone()));
        }
        let message = if abandon {
            set_browser_write_fenced(true);
            page::MOVED_TO_ANOTHER_TAB
        } else {
            page::TAKEN_OVER
        };
        let shell = self.shell.borrow_mut().take();
        match shell {
            Some(shell) => {
                let message = shell.taken_over(message);
                if abandon {
                    shell.abandon(&message);
                } else {
                    shell.lose(&message);
                }
                shell.worker_stopped().await;
            }
            None => {
                notify_dom::set_ownership_pending(false);
                dom::show_stopped(message);
                start::note_ended_well();
                service_worker::on_stopped();
            }
        }
        let shut = dom::shut_db_gate_for_good();
        self.cleanup_storage_keys(shut);
        if notify_stealer {
            self.transport.send(&PeerMsg::Stopped(self.tab_id.clone()));
        }
        self.transport.close();
    }
}

/// The page goes (`pagehide`), into the back-forward cache with `kept`. There it begins no
/// other write; nor does one that cleans up its fallback peer-channel `localStorage` keys
/// (`mr.tab_owner`, `mr.tab_bus`, Nit 5), as another tab may start from then on. The locks go
/// with the page.
pub(crate) fn on_pagehide(kept: bool) {
    let peer = ACTIVE_SESSION.with(|slot| {
        slot.try_borrow().ok().and_then(|slot| match slot.as_ref() {
            Some(ActiveLock::Peer(p)) => Some(p.clone()),
            Some(ActiveLock::WebLocks(_)) | None => None,
        })
    });
    if !kept && peer.is_none() {
        return;
    }
    let shut = dom::shut_db_gate_for_new();
    if let Some(peer) = peer {
        peer.cleanup_storage_keys(shut);
    }
}

/// The start without Web Locks. With `take_back` the user has said already that the session is
/// to run here ([`run_here`]).
async fn run_peer_fallback(fonts: Option<Promise>, take_back: bool) {
    // Always keep the "one tab only" warning when `navigator.locks` is unavailable (`L1`):
    // BroadcastChannel/storage coordination is best-effort, not true mutual exclusion.
    dom::set_text("bar-note", page::ONE_TAB);
    let Some(transport) = PeerTransport::open() else {
        dom::log_kind("no Web Locks here: other pages of matrix-rat are not noticed");
        dom::wait_font_loads(fonts).await;
        if let Ok(shell) = start_shell(false) {
            shell.set_page_note_if_none(page::ONE_TAB);
        }
        return;
    };
    dom::log_kind("no Web Locks here: using tab channel fallback");
    let tab_id = random_tab_id();
    let other_alive = probe_peer(&transport, &tab_id).await;
    if other_alive {
        transport.close();
        if take_back {
            steal_peer_and_go(tab_id, fonts);
        } else {
            offer_peer_takeover(tab_id, fonts);
        }
    } else {
        start_peer_owner(tab_id, transport, fonts).await;
    }
}

async fn probe_peer(transport: &PeerTransport, tab_id: &str) -> bool {
    let Some((done, resolve)) = resolvable() else {
        return tab_lock::has_fresh_peer_owner(
            tab_id,
            dom::local_get(PEER_STORAGE_OWNER).as_deref(),
            js_sys::Date::now(),
        );
    };
    let found = Rc::new(Cell::new(false));
    let own = tab_id.to_owned();
    let found_cb = found.clone();
    let resolve_cb = resolve.clone();
    transport.set_handler(move |msg| {
        if let PeerMsg::Alive(sender) = msg
            && sender != own
            && !found_cb.replace(true)
        {
            let _ = resolve_cb.call1(&JsValue::NULL, &JsValue::TRUE);
        }
    });
    transport.send(&PeerMsg::Probe(tab_id.to_owned()));
    {
        let found = found.clone();
        wasm_bindgen_futures::spawn_local(async move {
            sleep_until(Instant::now() + Duration::from_millis(PEER_PROBE_WAIT_MS)).await;
            if !found.get() {
                let _ = resolve.call1(&JsValue::NULL, &JsValue::FALSE);
            }
        });
    }
    let alive = JsFuture::from(done)
        .await
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    transport.clear_handler();
    alive
        || tab_lock::has_fresh_peer_owner(
            tab_id,
            dom::local_get(PEER_STORAGE_OWNER).as_deref(),
            js_sys::Date::now(),
        )
}

fn offer_peer_takeover(tab_id: String, fonts: Option<Promise>) {
    notify_dom::set_ownership_pending(false);
    dom::log_kind("matrix-rat is open in another tab or window");
    dom::show_choice(page::OPEN_ELSEWHERE, page::USE_HERE, move || {
        steal_peer_and_go(tab_id, fonts);
    });
}

fn steal_peer_and_go(tab_id: String, fonts: Option<Promise>) {
    wasm_bindgen_futures::spawn_local(async move {
        notify_dom::set_ownership_pending(true);
        dom::show_overlay(page::TAKING_OVER, None);
        let Some(transport) = PeerTransport::open() else {
            notify_dom::set_ownership_pending(false);
            dom::show_stopped(page::NOT_TAKEN_OVER);
            service_worker::on_stopped();
            return;
        };
        let Some((done, resolve)) = resolvable() else {
            transport.close();
            notify_dom::set_ownership_pending(false);
            dom::show_stopped(page::NOT_TAKEN_OVER);
            service_worker::on_stopped();
            return;
        };
        let saw_stopping = Rc::new(Cell::new(false));
        let finished = Rc::new(Cell::new(false));
        let own = tab_id.clone();
        let saw_stopping_cb = saw_stopping.clone();
        let finished_cb = finished.clone();
        let resolve_cb = resolve.clone();
        transport.set_handler(move |msg| match tab_lock::steal_reaction(&own, &msg) {
            StealReaction::Ignore => {}
            StealReaction::PeerStopping => {
                if !saw_stopping_cb.replace(true) && !finished_cb.get() {
                    dom::show_overlay(page::WAITING, None);
                }
            }
            StealReaction::PeerStopped => {
                if !finished_cb.replace(true) {
                    let _ = resolve_cb.call1(&JsValue::NULL, &JsValue::from_str("stopped"));
                }
            }
        });
        transport.send(&PeerMsg::Steal(tab_id.clone()));

        // Short ack window: if no peer answers `stopping`/`stopped`, the prior tab is gone.
        {
            let saw_stopping = saw_stopping.clone();
            let finished = finished.clone();
            let resolve = resolve.clone();
            wasm_bindgen_futures::spawn_local(async move {
                sleep_until(Instant::now() + Duration::from_millis(PEER_STEAL_ACK_MS)).await;
                if !saw_stopping.get() && !finished.replace(true) {
                    let _ = resolve.call1(&JsValue::NULL, &JsValue::from_str("gone"));
                }
            });
        }
        // Bounded stop wait if the peer acknowledged `stopping`.
        {
            let finished = finished.clone();
            let resolve = resolve.clone();
            wasm_bindgen_futures::spawn_local(async move {
                sleep_until(Instant::now() + Duration::from_millis(WORKER_WAIT_LONG_MS)).await;
                if !finished.get() {
                    dom::show_overlay(page::WAITING_LONG, None);
                }
                sleep_until(
                    Instant::now()
                        + Duration::from_millis(
                            PEER_STEAL_STOP_TIMEOUT_MS.saturating_sub(WORKER_WAIT_LONG_MS),
                        ),
                )
                .await;
                if !finished.replace(true) {
                    let _ = resolve.call1(&JsValue::NULL, &JsValue::from_str("timeout"));
                }
            });
        }

        let status = JsFuture::from(done).await.ok().and_then(|v| v.as_string());
        transport.clear_handler();
        // On timeout OR an unacknowledged steal while another tab still has a fresh
        // heartbeat (`L1`), offer Retry / Cancel rather than starting concurrently!
        let should_retry = status.as_deref() == Some("timeout")
            || (status.as_deref() == Some("gone")
                && tab_lock::peer_unacked_steal_should_retry(
                    &tab_id,
                    dom::local_get(PEER_STORAGE_OWNER).as_deref(),
                    js_sys::Date::now(),
                ));
        if should_retry {
            transport.close();
            notify_dom::set_ownership_pending(false);
            service_worker::on_stopped();
            dom::show_two_choices(
                page::WAITING_TIMED_OUT,
                page::RETRY,
                page::CANCEL,
                move || steal_peer_and_go(tab_id, fonts),
                || {
                    dom::show_stopped(page::TAKEOVER_CANCELLED);
                    service_worker::on_stopped();
                },
            );
            return;
        }
        start_peer_owner(tab_id, transport, fonts).await;
    });
}

async fn start_peer_owner(tab_id: String, transport: PeerTransport, fonts: Option<Promise>) {
    let session = Rc::new(PeerSession {
        tab_id: tab_id.clone(),
        lost: Cell::new(false),
        named: Cell::new(false),
        transport,
        shell: RefCell::new(None),
    });
    session.claim_heartbeat();
    dom::note_peer_tab(&session.tab_id);
    {
        let weak = Rc::downgrade(&session);
        session.transport.set_handler(move |msg| {
            let Some(peer) = weak.upgrade() else {
                return;
            };
            match tab_lock::owner_reaction(&peer.tab_id, peer.lost.get(), &msg) {
                OwnerReaction::Ignore => {}
                OwnerReaction::ReplyAlive => match peer.heartbeat() {
                    Heartbeat::Write => {
                        peer.transport.send(&PeerMsg::Alive(peer.tab_id.clone()));
                    }
                    Heartbeat::Skip => {}
                    Heartbeat::TakenOver => {
                        let peer = peer.clone();
                        wasm_bindgen_futures::spawn_local(async move {
                            peer.stop_taken_over(false, true).await;
                        });
                    }
                },
                OwnerReaction::YieldToStealer => {
                    let peer = peer.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        peer.stop_taken_over(true, false).await;
                    });
                }
            }
        });
    }
    dom::wait_font_loads(fonts).await;
    if session.lost.get() {
        notify_dom::set_ownership_pending(false);
        return;
    }
    dom::hide_overlay();
    match start_shell(false) {
        Ok(shell) => {
            shell.set_page_note_if_none(page::ONE_TAB);
            *session.shell.borrow_mut() = Some(shell);
            install_trap_stop_handler_peer(&session);
            ACTIVE_SESSION.with(|slot| {
                *slot.borrow_mut() = Some(ActiveLock::Peer(session.clone()));
            });
            // Refresh `mr.tab_owner` heartbeat every few seconds while active (`L1`).
            let weak = Rc::downgrade(&session);
            wasm_bindgen_futures::spawn_local(async move {
                loop {
                    sleep_until(Instant::now() + Duration::from_millis(PEER_HEARTBEAT_INTERVAL_MS))
                        .await;
                    let Some(peer) = weak.upgrade() else {
                        return;
                    };
                    let running = !peer.lost.get()
                        && peer
                            .shell
                            .try_borrow()
                            .ok()
                            .and_then(|s| s.as_ref().map(|sh| !sh.stopped()))
                            .unwrap_or(false);
                    if !running {
                        return;
                    }
                    if peer.heartbeat() == Heartbeat::TakenOver {
                        peer.stop_taken_over(false, true).await;
                        return;
                    }
                }
            });
        }
        Err(handle) => {
            if let Some(handle) = handle {
                handle.stopped().await;
            }
            // As in `go`.
            session.cleanup_storage_keys(dom::shut_db_gate_for_good());
            session.transport.close();
        }
    }
}

/// The shell, on the demo's data with `demo` or with the session. If it could not start
/// (the page says so): the handle of its worker, if one was started, which is told to
/// end.
pub(crate) fn start_shell(demo: bool) -> Result<Rc<Shell>, Option<MatrixHandle>> {
    Shell::start(demo).map_err(|(kind, worker)| {
        // The listeners installed before it failed do nothing more.
        STOPPED.store(true, Ordering::Relaxed);
        notify_dom::set_ownership_pending(false);
        dom::log_kind(kind);
        dom::show_stopped("matrix-rat could not start.");
        service_worker::on_stopped();
        worker
    })
}
