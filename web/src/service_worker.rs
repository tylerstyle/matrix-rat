//! The service worker (`sw.js`, docs/developers/WEB-PHASE-2.md §5): registered once the app has
//! started, and the update prompt in the status line (and `#bar` while stopped) fed from
//! it ([`crate::update`]).
//!
//! A page the worker controls runs the build in the worker's cache. When the browser
//! finds a new build (at a page load, and here once an hour while the page is visible),
//! its worker installs and waits; the status line (and `#bar` while stopped) offers it.
//! Reload tells it to take over ("activate"), and `controllerchange` loads the page again,
//! unless something is being sent: then both wait until sending is done (the shell says so
//! after each piece of work, [`sending`]).

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use js_sys::Reflect;
use matrix_rat_engine::engine::{MissedTickBehavior, UpdateBanner, interval, timeout};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    Event, EventTarget, RegistrationOptions, ServiceWorker, ServiceWorkerContainer,
    ServiceWorkerRegistration, ServiceWorkerState, ServiceWorkerUpdateViaCache,
};

use crate::dom;
use crate::update::{
    CHECK_EVERY, Prompt, Step, Update, check_due, is_waiting_update, should_reload_uncontrolled,
};

/// The worker's file, next to the page (the page's base is its directory).
const SCRIPT: &str = "sw.js";

thread_local! {
    /// The wall clock (`Date.now()`, milliseconds) when the browser was last asked for a
    /// new build: at the page's load, then at each hourly check.
    static LAST_ASKED: Cell<Option<f64>> = const { Cell::new(None) };
    /// What is known about an update.
    static UPDATE: RefCell<Update> = RefCell::new(Update::default());
    /// What the update prompt in the status line (and `#bar` while stopped) says now.
    static SHOWN: Cell<Prompt> = const { Cell::new(Prompt::Nothing) };
    /// The page's registration, once registered (`notify_dom` sends `showNotification`
    /// through it).
    static REGISTRATION: RefCell<Option<ServiceWorkerRegistration>> = const { RefCell::new(None) };
    /// Initial `navigator.serviceWorker.controller` captured at `register()` so `activate()`
    /// can detect a controller switch even if `controllerchange` fired before/without notice.
    static INITIAL_CONTROLLER: RefCell<Option<ServiceWorker>> = const { RefCell::new(None) };
    /// Initial active worker seen for this page's registration (recorded at registration or
    /// when the very first service worker activates on a cold first visit), so an
    /// uncontrolled page can detect when a *newer* build has auto-activated without waiting.
    static INITIAL_ACTIVE: RefCell<Option<ServiceWorker>> = const { RefCell::new(None) };
    /// The installing worker whose `statechange` is followed, so that `watch` and an
    /// `updatefound` that both see it attach one listener.
    static FOLLOWED: RefCell<Option<ServiceWorker>> = const { RefCell::new(None) };
    /// Waiting worker already being watched for activation on an uncontrolled page so
    /// repeated Reload clicks attach at most one `statechange` listener per worker.
    static ACTIVATING_WATCHED: RefCell<Option<ServiceWorker>> = const { RefCell::new(None) };
    /// Running shell listener notified whenever [`SHOWN`] changes.
    static BANNER_LISTENER: RefCell<Option<BannerListener>> = const { RefCell::new(None) };
}

pub(crate) type BannerListener = Box<dyn FnMut(UpdateBanner)>;

fn banner_for(prompt: Prompt) -> UpdateBanner {
    match prompt {
        Prompt::Nothing => UpdateBanner::None,
        Prompt::Offer => UpdateBanner::Offer,
        Prompt::AfterSending => UpdateBanner::AfterSending,
        Prompt::Updating => UpdateBanner::Updating,
    }
}

/// Registers or clears the running shell's update-banner listener and returns the
/// current banner state.
pub(crate) fn set_listener(listener: Option<BannerListener>) -> UpdateBanner {
    BANNER_LISTENER.with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut() {
            *slot = listener;
        }
    });
    banner_for(SHOWN.get())
}

/// Triggers the waiting service worker to activate and reload the page (called when the
/// user clicks or runs `Reload` from the engine's status line or command palette).
pub(crate) fn choose_update() {
    act(Update::choose);
}

/// The start's gate is passed (the page is not framed and it starts): the worker may be
/// registered, also from the panic hook if the start panics before it gets there.
static REGISTER_ALLOWED: AtomicBool = AtomicBool::new(false);
/// [`register`] has run: it never runs twice (the panic hook may ask after the start did).
static REGISTERED: AtomicBool = AtomicBool::new(false);
/// `navigator.serviceWorker.register` rejected or failed.
static REGISTER_FAILED: AtomicBool = AtomicBool::new(false);

/// Lets [`on_stopped`] register the worker, from here on.
pub(crate) fn allow_register() {
    REGISTER_ALLOWED.store(true, Ordering::Relaxed);
}

/// Registers the worker, once the app has started; never waited for. Where the browser
/// has no service workers (plain http anywhere but on this machine, some private
/// windows), the app runs as before, only not offline.
pub(crate) fn register() {
    if REGISTERED.swap(true, Ordering::Relaxed) {
        return;
    }
    let Some(container) = container() else {
        dom::log_kind("no service worker here: the app is not kept for offline use");
        return;
    };
    // Track whether this page started controlled (`controller.is_some()`). Even on an
    // uncontrolled first visit / fresh PWA install (`A1-10`), we still wire the update
    // listeners and watch `registration`: the initial SW activates straight to `active`
    // (never `waiting`) and `Update::for_page(false)` ignores any initial activation,
    // while any *subsequent* newer build installing into `registration.waiting` surfaces
    // the update banner cleanly.
    let initial_controller = container.controller();
    let controlled = initial_controller.is_some();
    UPDATE.with(|update| {
        if let Ok(mut update) = update.try_borrow_mut() {
            update.set_controlled(controlled);
        }
    });
    INITIAL_CONTROLLER.with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut() {
            *slot = initial_controller;
        }
    });
    let installed =
        on(&container, "controllerchange", |_| act(Update::taken_over)).and_then(|()| {
            match dom::element("bar-reload") {
                Some(button) => on(&button, "click", |_| act(Update::choose)),
                None => Err(()),
            }
        });
    if installed.is_err() {
        dom::log_kind("the update prompt could not be set up");
    }
    let options = RegistrationOptions::new();
    options.set_scope("./");
    // The worker's file never from the HTTP cache: a new build is seen at once.
    options.set_update_via_cache(ServiceWorkerUpdateViaCache::None);
    let registered = container.register_with_options(SCRIPT, &options);
    wasm_bindgen_futures::spawn_local(async move {
        let Some(registration) = JsFuture::from(registered)
            .await
            .ok()
            .and_then(|registration| registration.dyn_into::<ServiceWorkerRegistration>().ok())
        else {
            REGISTER_FAILED.store(true, Ordering::Relaxed);
            dom::log_kind("the service worker could not be registered");
            return;
        };
        REGISTRATION.with(|kept| {
            if let Ok(mut kept) = kept.try_borrow_mut() {
                *kept = Some(registration.clone());
            }
        });
        if !controlled {
            let baseline = registration.active().or_else(|| registration.waiting());
            if let Some(worker) = baseline {
                INITIAL_ACTIVE.with(|slot| {
                    if let Ok(mut slot) = slot.try_borrow_mut()
                        && slot.is_none()
                    {
                        *slot = Some(worker);
                    }
                });
            }
        }
        watch(&registration);
        check_now_and_then(registration).await;
    });
}

/// Whether something is being sent: after every piece of the app's work.
pub(crate) fn sending(sending: bool) {
    act(|update| update.sending(sending));
}

/// The app stopped (a panic, or it quit): no piece of work will say that sending is
/// over, so `#bar` must not wait for it, and Reload activates at once (it never reloads
/// by itself here: a build that panics at every start would loop). If the start panicked
/// before the worker was registered, it is registered now, so that a build that mends it
/// is still offered in `#bar`. Never panics itself: a state that is borrowed is left as
/// it is.
pub(crate) fn on_stopped() {
    let prompt = UPDATE.with(|update| {
        let mut update = update.try_borrow_mut().ok()?;
        update.stopped();
        Some(update.prompt())
    });
    if let Some(prompt) = prompt
        && SHOWN.replace(prompt) != prompt
    {
        show(prompt);
    }
    if REGISTER_ALLOWED.load(Ordering::Relaxed) {
        register();
    }
}

/// Like [`on_stopped`], for the Wasm panic hook: flips `#bar` synchronously without
/// spawning `register()` into a Wasm module that is about to abort (`A7-9`).
pub(crate) fn on_panicked() {
    let prompt = UPDATE.with(|update| {
        let mut update = update.try_borrow_mut().ok()?;
        update.stopped();
        Some(update.prompt())
    });
    if let Some(prompt) = prompt
        && SHOWN.replace(prompt) != prompt
    {
        show(prompt);
    }
}

/// `navigator.serviceWorker`, where there is one (a secure context; not every private
/// window).
pub(crate) fn container() -> Option<ServiceWorkerContainer> {
    let navigator = dom::window()?.navigator();
    let container = Reflect::get(&navigator, &JsValue::from_str("serviceWorker")).ok()?;
    if container.is_undefined() || container.is_null() {
        return None;
    }
    container.dyn_into().ok()
}

/// Whether this browser/context exposes `navigator.serviceWorker`.
pub(crate) fn supported() -> bool {
    container().is_some()
}

/// Whether `navigator.serviceWorker.register` already rejected.
pub(crate) fn registration_failed() -> bool {
    REGISTER_FAILED.load(Ordering::Relaxed)
}

fn has_active_worker(reg: &ServiceWorkerRegistration) -> bool {
    Reflect::get(reg, &JsValue::from_str("active"))
        .ok()
        .is_some_and(|v| !v.is_null() && !v.is_undefined())
}

/// The page's service worker registration once its worker is active (for
/// `ServiceWorkerRegistration.showNotification`). Returns `None` before registration
/// completes or while the first worker is still installing.
pub(crate) fn active_registration() -> Option<ServiceWorkerRegistration> {
    REGISTRATION.with(|kept| {
        kept.try_borrow()
            .ok()
            .and_then(|kept| kept.as_ref().filter(|reg| has_active_worker(reg)).cloned())
    })
}

/// The registration the browser keeps for this page's own scope, also before this page
/// has registered its worker. `None` where there is none: a wider one that covers this
/// page is another app's of the same origin.
pub(crate) async fn kept_registration() -> Option<ServiceWorkerRegistration> {
    let container = container()?;
    let base = dom::document()?.base_uri().ok().flatten()?;
    let scope = web_sys::Url::new_with_base("./", &base).ok()?.href();
    let found = JsFuture::from(container.get_registration_with_document_url(&scope));
    let registration = found
        .await
        .ok()?
        .dyn_into::<ServiceWorkerRegistration>()
        .ok()?;
    (registration.scope() == scope).then_some(registration)
}

/// Waits up to `wait` for `navigator.serviceWorker.ready` to resolve to an active
/// registration (e.g. Android Chrome's first visit while `sw.js` finishes installing).
/// Returns `None` immediately if service workers are unsupported or registration failed.
pub(crate) async fn wait_ready(wait: Duration) -> Option<ServiceWorkerRegistration> {
    if let Some(reg) = active_registration() {
        return Some(reg);
    }
    if registration_failed() {
        return None;
    }
    let container = container()?;
    let ready = container.ready().ok()?;
    let reg = timeout(wait, JsFuture::from(ready))
        .await
        .ok()?
        .ok()?
        .dyn_into::<ServiceWorkerRegistration>()
        .ok()?;
    if !has_active_worker(&reg) {
        return None;
    }
    REGISTRATION.with(|kept| {
        if let Ok(mut kept) = kept.try_borrow_mut() {
            *kept = Some(reg.clone());
        }
    });
    Some(reg)
}

/// Whether `source` from a `navigator.serviceWorker` `message` event is our active
/// service worker (the page's controller, the active worker of our registration, or — on
/// an uncontrolled page during early startup before `register()` completes — a genuine
/// `ServiceWorker` whose `scriptURL` matches our own `sw.js` URL).
pub(crate) fn is_our_worker(source: &JsValue) -> bool {
    let Ok(sw) = source.clone().dyn_into::<ServiceWorker>() else {
        return false;
    };
    let controller = container().and_then(|container| container.controller());
    if controller
        .as_ref()
        .is_some_and(|controller| js_sys::Object::is(controller.as_ref(), source))
    {
        return true;
    }
    let reg_active = REGISTRATION.with(|kept| {
        kept.try_borrow()
            .ok()
            .and_then(|kept| kept.as_ref().and_then(ServiceWorkerRegistration::active))
    });
    if reg_active
        .as_ref()
        .is_some_and(|active| js_sys::Object::is(active.as_ref(), source))
    {
        return true;
    }
    if controller.is_none()
        && reg_active.is_none()
        && let Some(expected) = dom::document()
            .and_then(|doc| doc.base_uri().ok().flatten())
            .and_then(|base| web_sys::Url::new_with_base(SCRIPT, &base).ok())
            .map(|url| url.href())
    {
        return sw.script_url() == expected;
    }
    false
}

/// Adds `handler` as the listener of `kind` on `target`, for the page's whole life.
fn on(target: &EventTarget, kind: &str, handler: impl FnMut(Event) + 'static) -> Result<(), ()> {
    let closure = Closure::<dyn FnMut(Event)>::new(handler);
    target
        .add_event_listener_with_callback(kind, closure.as_ref().unchecked_ref())
        .map_err(|_| ())?;
    closure.forget();
    Ok(())
}

/// Follows the registration's new builds: one that waits already, one still installing
/// (found before this page watched, as on a real network, where a build's files take
/// seconds to come), and each one found later, once it has installed.
fn watch(registration: &ServiceWorkerRegistration) {
    follow(registration);
    let found = {
        let registration = registration.clone();
        move |_| follow(&registration)
    };
    if on(registration, "updatefound", found).is_err() {
        dom::log_kind("new builds could not be followed");
    }
}

/// Looks at a build that waits, and follows the one that installs until it waits (or
/// fails, and nothing waits). Called when the page starts watching and at every
/// `updatefound`: an installing worker is followed once, whichever comes first, and one
/// that has moved on to waiting before the event ran is seen by `look`.
fn follow(registration: &ServiceWorkerRegistration) {
    look(registration);
    let Some(installing) = registration.installing() else {
        return;
    };
    let followed = FOLLOWED.with(|followed| {
        followed.try_borrow().is_ok_and(|followed| {
            followed
                .as_ref()
                .is_some_and(|before| js_sys::Object::is(before.as_ref(), installing.as_ref()))
        })
    });
    if followed {
        return;
    }
    let registration = registration.clone();
    if on(&installing, "statechange", move |_| look(&registration)).is_err() {
        dom::log_kind("a new build could not be followed");
        return;
    }
    FOLLOWED.with(|followed| {
        if let Ok(mut followed) = followed.try_borrow_mut() {
            *followed = Some(installing);
        }
    });
}

/// Records the initial active worker the first time one appears on this registration,
/// and returns `true` once a *different* newer worker has become `registration.active()`.
fn active_worker_changed(registration: &ServiceWorkerRegistration) -> bool {
    let Some(active) = registration.active() else {
        return false;
    };
    INITIAL_ACTIVE.with(|slot| {
        let Ok(mut slot) = slot.try_borrow_mut() else {
            return false;
        };
        match slot.as_ref() {
            Some(initial) => !js_sys::Object::is(initial.as_ref(), active.as_ref()),
            None => {
                *slot = Some(active);
                false
            }
        }
    })
}

/// A new build waits beside an already-active worker, or (on an uncontrolled page whose
/// newer build auto-activated because no clients are controlled) `registration.active()`
/// has switched to a newer worker: surface the update prompt in the status line / `#bar`.
fn look(registration: &ServiceWorkerRegistration) {
    let uncontrolled = container().and_then(|c| c.controller()).is_none();
    let active_changed = active_worker_changed(registration);
    if is_waiting_update(
        registration.active().is_some(),
        registration.waiting().is_some(),
    ) {
        act(Update::waiting);
    } else if uncontrolled && active_changed {
        act(Update::uncontrolled_active_update);
    }
}

/// Asks the browser for a new build now and then, while the page is visible: once an hour
/// ([`CHECK_EVERY`]), and on the return to a page that was hidden when the hour came (a
/// phone's page may sit in the background for days). The page's load has asked already.
/// Offline the question fails, and nothing is said.
async fn check_now_and_then(registration: ServiceWorkerRegistration) {
    LAST_ASKED.set(Some(js_sys::Date::now()));
    if let Some(document) = dom::document() {
        let registration = registration.clone();
        let back = move |_: Event| {
            if !dom::document().is_some_and(|document| document.hidden()) && check_due_now() {
                ask(&registration);
            }
        };
        if on(&document, "visibilitychange", back).is_err() {
            dom::log_kind("checks for a new build on return could not be set up");
        }
    }
    let mut every = interval(CHECK_EVERY);
    every.set_missed_tick_behavior(MissedTickBehavior::Skip);
    // The first tick is at once.
    every.tick().await;
    loop {
        every.tick().await;
        // A hidden page asks when it is shown again (`visibilitychange`).
        if dom::document().is_some_and(|document| document.hidden()) {
            continue;
        }
        if check_due_now() {
            ask(&registration);
        }
    }
}

/// Whether the hour is over since the browser was last asked.
fn check_due_now() -> bool {
    check_due(LAST_ASKED.get(), js_sys::Date::now())
}

/// Asks the browser for a new build; the answer (a rejection, offline) is dropped.
fn ask(registration: &ServiceWorkerRegistration) {
    LAST_ASKED.set(Some(js_sys::Date::now()));
    if let Ok(asked) = registration.update() {
        wasm_bindgen_futures::spawn_local(async move {
            let _ = JsFuture::from(asked).await;
        });
    }
}

/// Changes what is known, shows it, and does the next step.
fn act(change: impl FnOnce(&mut Update) -> Step) {
    // Never a second panic from here (the panic hook calls in): a state that is
    // borrowed is left alone.
    let Some((step, prompt)) = UPDATE.with(|update| {
        let mut update = update.try_borrow_mut().ok()?;
        let step = change(&mut update);
        Some((step, update.prompt()))
    }) else {
        return;
    };
    if SHOWN.replace(prompt) != prompt {
        show(prompt);
    }
    match step {
        Step::Wait => {}
        Step::Activate => activate(),
        Step::Reload => reload(),
    }
}

/// Updates `#bar` (for when stopped) and notifies the running shell's status-line listener.
fn show(prompt: Prompt) {
    dom::set_text("bar-update-text", prompt.text());
    dom::set_text("bar-reload", prompt.button().unwrap_or_default());
    for (id, shown) in [
        ("bar-update", prompt != Prompt::Nothing),
        ("bar-reload", prompt.button().is_some()),
    ] {
        if let Some(element) = dom::element(id) {
            let _ = if shown {
                element.remove_attribute("hidden")
            } else {
                element.set_attribute("hidden", "")
            };
        }
    }
    BANNER_LISTENER.with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut()
            && let Some(cb) = slot.as_mut()
        {
            cb(banner_for(prompt));
        }
    });
}

/// Tells the waiting build to take over, or returns to offering `Reload` if no waiting
/// worker is available or posting fails (and triggers a registration update check).
fn activate() {
    let current_controller = container().and_then(|c| c.controller());
    let controller_changed = current_controller.as_ref().is_some_and(|cur| {
        INITIAL_CONTROLLER.with(|initial| {
            initial.try_borrow().ok().is_some_and(|initial| {
                initial
                    .as_ref()
                    .is_some_and(|init| !js_sys::Object::is(init.as_ref(), cur.as_ref()))
            })
        })
    });
    if controller_changed {
        act(Update::taken_over);
        return;
    }
    let reg = REGISTRATION.with(|registration| {
        registration
            .try_borrow()
            .ok()
            .and_then(|registration| registration.clone())
    });
    let waiting = reg.as_ref().and_then(ServiceWorkerRegistration::waiting);
    let uncontrolled = current_controller.is_none();
    let active_changed = reg.as_ref().is_some_and(active_worker_changed);
    // On an uncontrolled page (first visit / fresh PWA install), a newer build with no
    // controlled clients auto-activates via Try Activate (leaving `waiting()` empty while
    // `registration.active()` is already the newer worker). Reload directly instead of
    // failing on missing `waiting()`.
    if should_reload_uncontrolled(!uncontrolled, waiting.is_some(), active_changed) {
        act(Update::taken_over);
        return;
    }
    // When a waiting worker IS present on an uncontrolled page (another controlled tab is
    // holding it back), `skipWaiting()` without `clients.claim()` activates it without
    // firing `controllerchange`, so attach at most ONE `statechange` listener per waiting
    // worker to reload once it reaches `Activated`.
    let told = waiting.as_ref().is_some_and(|worker| {
        if uncontrolled {
            if worker.state() == ServiceWorkerState::Activated {
                act(Update::taken_over);
                return true;
            }
            let already_watched = ACTIVATING_WATCHED.with(|slot| {
                slot.try_borrow().is_ok_and(|slot| {
                    slot.as_ref()
                        .is_some_and(|before| js_sys::Object::is(before.as_ref(), worker.as_ref()))
                })
            });
            if !already_watched {
                let watched = worker.clone();
                if on(worker, "statechange", move |_| {
                    let state = watched.state();
                    if state == ServiceWorkerState::Activated {
                        act(Update::taken_over);
                    } else if state == ServiceWorkerState::Redundant {
                        act(|update| {
                            update.activation_failed();
                            Step::Wait
                        });
                    }
                })
                .is_ok()
                {
                    ACTIVATING_WATCHED.with(|slot| {
                        if let Ok(mut slot) = slot.try_borrow_mut() {
                            *slot = Some(worker.clone());
                        }
                    });
                }
            }
        }
        worker.post_message(&JsValue::from_str("activate")).is_ok()
    });
    if !told {
        dom::log_kind("the new build could not be told to take over");
        act(|update| {
            update.activation_failed();
            Step::Wait
        });
        if let Some(reg) = reg {
            ask(&reg);
        }
    }
}

/// Loads the page again, now from the new build.
fn reload() {
    if let Some(window) = dom::window()
        && window.location().reload().is_err()
    {
        dom::log_kind("the page could not be loaded again");
    }
}
