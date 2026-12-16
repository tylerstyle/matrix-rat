//! One page of matrix-rat runs the session on an origin (docs/WEB-PHASE-2.md §2, "One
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
//!   tokens) before its own opens the stores.
//!
//! A browser without Web Locks (an old one, or a page on plain http, which is not a
//! secure context) runs as before, and the bar asks for one tab only. A lock request
//! that fails stops the page: it runs the session only where it can tell.
//!
//! A page lets go of its locks when its start fails (once its worker has ended), and
//! when it panics.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use js_sys::{Function, Object, Promise, Reflect};
use matrix_rat_engine::engine::{Instant, sleep_until};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

use matrix_rat_engine::engine::MatrixHandle;

use crate::shell::{STOPPED, Shell};
use crate::{dom, notify_dom, page, service_worker};

/// Held by the page that runs the session, for its whole life.
const PAGE: &str = "mr.page";
/// Held while the page's worker runs.
const WORKER: &str = "mr.worker";

/// How a lock is asked for.
#[derive(Clone, Copy)]
enum Mode {
    /// Only if no page holds it.
    IfAvailable,
    /// Taken from the page that holds it ("Use here").
    Steal,
    /// Once the page that holds it lets go.
    Wait,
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

thread_local! {
    /// The `release` of every lock this page was granted, for the panic hook
    /// ([`let_go_of_all`]).
    static GRANTED: RefCell<Vec<Function>> = const { RefCell::new(Vec::new()) };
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

/// The panic hook's: lets go of every lock this page holds, so that another page (or this
/// one, reloaded) can run the session. The module runs nothing more after a panic.
pub(crate) fn let_go_of_all() {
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

    fn release(self) {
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

/// Asks for the lock `name`.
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
    // What the request's callback found, and the promise the lock is held by.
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
        Mode::IfAvailable => Some("ifAvailable"),
        Mode::Steal => Some("steal"),
        Mode::Wait => None,
    };
    if let Some(flag) = flag {
        let _ = Reflect::set(&options, &JsValue::from_str(flag), &JsValue::TRUE);
    }
    let Ok(ends) = request.call3(&locks, &JsValue::from_str(name), &options, &callback) else {
        dom::log_kind("a lock could not be asked for");
        return Taken::Failed;
    };
    let ends = Promise::resolve(&ends);
    // A request that fails before its callback (the page is going) is answered too; a
    // later rejection (taken away) changes nothing here.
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
    /// [`PAGE`]'s `release`, for a start that fails.
    page: RefCell<Option<Function>>,
    worker: RefCell<Option<Held>>,
    shell: RefCell<Option<Rc<Shell>>>,
}

impl Here {
    /// Lets go of [`PAGE`]: its watch ends without a word.
    fn let_go_of_page(&self) {
        let release = self.page.borrow_mut().take();
        if let Some(release) = release {
            untrack_granted(&release);
            let _ = release.call0(&JsValue::NULL);
        }
    }
}

/// The page's start, for a session: the shell runs if this is the one page that does.
/// `fonts` holds the eagerly started bundled-font load promise, awaited only once locks
/// are held and immediately before [`start_shell`] builds the ratzilla grid.
pub(crate) async fn run_here(fonts: Option<Promise>) {
    match take_soon(PAGE).await {
        Taken::Held(page) => go(page, fonts).await,
        Taken::Elsewhere => offer(fonts),
        Taken::Unsupported => {
            dom::log_kind("no Web Locks here: other pages of matrix-rat are not noticed");
            dom::set_text("bar-note", page::ONE_TAB);
            dom::wait_font_loads(fonts).await;
            if let Ok(shell) = start_shell(false) {
                shell.set_page_note_if_none(page::ONE_TAB);
            }
        }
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
        wasm_bindgen_futures::spawn_local(async move {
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
        });
    });
}

/// This page holds [`PAGE`]: once the worker of a page it was taken from has stopped, the
/// shell starts. Taken away again meanwhile, the page says nothing more here: its watch
/// shows that it stopped, with Reload.
async fn go(page: Held, fonts: Option<Promise>) {
    let here = Rc::new(Here::default());
    *here.page.borrow_mut() = Some(page.release.clone());
    wasm_bindgen_futures::spawn_local(watch(page, here.clone()));
    let worker = match take_soon(WORKER).await {
        Taken::Held(worker) => Some(worker),
        Taken::Elsewhere if !here.lost.get() => {
            dom::log_kind("waiting for the other page's worker to stop");
            dom::show_overlay(page::WAITING, None);
            let still_waiting = Rc::new(Cell::new(true));
            {
                let still_waiting = still_waiting.clone();
                let here = here.clone();
                wasm_bindgen_futures::spawn_local(async move {
                    sleep_until(Instant::now() + Duration::from_secs(3)).await;
                    if still_waiting.get() && !here.lost.get() {
                        dom::show_overlay(page::WAITING_LONG, None);
                    }
                });
            }
            let taken = take(WORKER, Mode::Wait).await;
            still_waiting.set(false);
            match taken {
                Taken::Held(worker) => Some(worker),
                Taken::Elsewhere | Taken::Unsupported | Taken::Failed => None,
            }
        }
        Taken::Elsewhere | Taken::Unsupported | Taken::Failed => None,
    };
    // Taken away again meanwhile: the page that took it waits for this lock next.
    if here.lost.get() {
        notify_dom::set_ownership_pending(false);
        if let Some(worker) = worker {
            worker.release();
        }
        return;
    }
    let Some(worker) = worker else {
        notify_dom::set_ownership_pending(false);
        dom::show_stopped(page::NO_LOCK);
        service_worker::on_stopped();
        here.let_go_of_page();
        return;
    };
    dom::wait_font_loads(fonts).await;
    // Re-check after awaiting fonts in case another tab took `PAGE` while waiting.
    if here.lost.get() {
        notify_dom::set_ownership_pending(false);
        worker.release();
        return;
    }
    dom::hide_overlay();
    match start_shell(false) {
        Ok(shell) => {
            *here.worker.borrow_mut() = Some(worker);
            *here.shell.borrow_mut() = Some(shell);
        }
        Err(handle) => {
            // The page says it could not start. Another may run the session once this
            // one's worker has ended.
            if let Some(handle) = handle {
                handle.stopped().await;
            }
            worker.release();
            here.let_go_of_page();
        }
    }
}

/// Waits until [`PAGE`] is taken from this page ("Use here" in another): the page stops,
/// its worker first, then lets the other page's worker start.
async fn watch(page: Held, here: Rc<Here>) {
    if !page.taken_away().await {
        return;
    }
    here.lost.set(true);
    dom::log_kind("matrix-rat was opened in another tab or window: this page stopped");
    let shell = here.shell.borrow_mut().take();
    match shell {
        Some(shell) => {
            shell.lose(page::TAKEN_OVER);
            shell.worker_stopped().await;
        }
        None => {
            notify_dom::set_ownership_pending(false);
            dom::show_stopped(page::TAKEN_OVER);
            service_worker::on_stopped();
        }
    }
    let worker = here.worker.borrow_mut().take();
    if let Some(worker) = worker {
        worker.release();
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
