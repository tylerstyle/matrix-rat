//! The page, as the browser's session needs it: random bytes, the page's own address,
//! the IndexedDB databases, and a line on the console.

use std::cell::Cell;
use std::time::Duration;

use js_sys::{Array, Function, Object, Promise, Reflect};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use zeroize::Zeroizing;

use super::record::DeleteOutcome;
use crate::time::Instant;

/// How long the browser is given to delete a database, or to say whether one is there:
/// a start never hangs on a wedged IndexedDB (`M2`).
pub(crate) const DATABASE_WAIT: Duration = Duration::from_secs(5);

/// Shared Web Lock held for the lifetime of any tab that opened IndexedDB stores
/// (released automatically by the browser only when the tab closes or navigates away,
/// matching when the browser closes its IndexedDB connections). Probed exclusively with
/// `ifAvailable: true` before deleting `{store}::event_cache` so a reset never queues a
/// permanently blocking `deleteDatabase` behind another open/stopped/crashed tab (`M2`).
const IDB_LOCK: &str = "mr.idb";

thread_local! {
    static IDB_SHARED_HELD: Cell<bool> = const { Cell::new(false) };
}

/// Tells the pure-JS crash overlay helper that the active worker has finished abandoning
/// after a browser panic, so deferred Web Locks can be released immediately.
pub(crate) fn notify_crash_worker_stopped() {
    let Some(window) = web_sys::window() else {
        return;
    };
    let Ok(api) = Reflect::get(&window, &JsValue::from_str("__mrCrashOverlay")) else {
        return;
    };
    if let Ok(func) = Reflect::get(&api, &JsValue::from_str("notifyWorkerStopped"))
        && let Some(func) = func.dyn_ref::<Function>()
    {
        let _ = func.call0(&api);
    }
}

/// A line on the browser's console, as the shell's: a fixed kind of event only (the
/// engine's log rule), never a name, an id, an address, a token or an error's text.
pub(crate) fn log_kind(kind: &'static str) {
    web_sys::console::log_1(&JsValue::from_str(&format!("matrix-rat: {kind}")));
}

/// As [`log_kind`], with a number: how many there were of that kind.
pub(crate) fn log_count(kind: &'static str, count: usize) {
    web_sys::console::log_1(&JsValue::from_str(&format!("matrix-rat: {kind}: {count}")));
}

/// `N` random bytes from the browser (`crypto.getRandomValues`).
pub(crate) fn random<const N: usize>() -> Option<[u8; N]> {
    let mut bytes = [0u8; N];
    web_sys::window()?
        .crypto()
        .ok()?
        .get_random_values_with_u8_array(&mut bytes)
        .ok()?;
    Some(bytes)
}

/// Where the page is.
pub(crate) struct Here {
    /// `location.protocol`, with its colon.
    pub protocol: String,
    pub hostname: String,
    origin: String,
    pathname: String,
    /// The app's address (`document.baseURI`, which trunk's public URL sets): a web
    /// client's `client_uri`.
    pub base: String,
}

impl Here {
    /// The page's address without its query: where the account service sends the
    /// browser back to.
    pub(crate) fn redirect_uri(&self) -> String {
        format!("{}{}", self.origin, self.pathname)
    }
}

pub(crate) fn here() -> Option<Here> {
    let window = web_sys::window()?;
    let location = window.location();
    let origin = location.origin().ok()?;
    let base = window
        .document()
        .and_then(|document| document.base_uri().ok().flatten())
        .unwrap_or_else(|| format!("{origin}/"));
    Some(Here {
        protocol: location.protocol().ok()?,
        hostname: location.hostname().ok()?,
        pathname: location.pathname().ok()?,
        origin,
        base,
    })
}

/// The names of the origin's IndexedDB databases (`indexedDB.databases()`); None where
/// the browser cannot list them, or does not answer in [`DATABASE_WAIT`].
pub(crate) async fn database_names() -> Option<Vec<String>> {
    let factory = web_sys::window()?.indexed_db().ok()??;
    let databases = Reflect::get(&factory, &JsValue::from_str("databases")).ok()?;
    let databases = databases.dyn_ref::<Function>()?;
    let promise = databases.call0(&factory).ok()?;
    // `resolve`, in case a browser gives no promise back.
    let list = crate::rt::timeout(DATABASE_WAIT, JsFuture::from(Promise::resolve(&promise)))
        .await
        .ok()?
        .ok()?;
    Some(
        Array::from(&list)
            .iter()
            .filter_map(|info| Reflect::get(&info, &JsValue::from_str("name")).ok())
            .filter_map(|name| name.as_string())
            .collect(),
    )
}

/// A handler for an IndexedDB request's event that belongs to the page, not to the
/// future waiting for it: the page frees it once it has run. A future that stops
/// waiting (its time is up, or it is dropped) leaves nothing the browser could call
/// after it was freed, and the handler still does its part when the event comes late.
/// One that never runs stays (a few bytes, once per request).
fn page_handler(run: impl FnOnce() + 'static) -> JsValue {
    Closure::once_into_js(run)
}

fn locks_manager() -> Option<(JsValue, Function)> {
    let navigator = web_sys::window()?.navigator();
    let locks = Reflect::get(&navigator, &JsValue::from_str("locks")).ok()?;
    if locks.is_undefined() || locks.is_null() {
        return None;
    }
    let request = Reflect::get(&locks, &JsValue::from_str("request"))
        .ok()?
        .dyn_into::<Function>()
        .ok()?;
    Some((locks, request))
}

fn resolvable() -> Option<(Promise, Function)> {
    let mut resolve = None;
    let promise = Promise::new(&mut |done, _| resolve = Some(done));
    Some((promise, resolve?))
}

/// Acquires a page-lifetime shared [`IDB_LOCK`] Web Lock before opening IndexedDB stores
/// (idempotent). Never released while the page stays open, so another tab probing
/// exclusive [`IDB_LOCK`] with `ifAvailable: true` detects open connections without
/// queueing a blocking `deleteDatabase` (`M2`).
pub(crate) async fn hold_idb_shared_lock() {
    if IDB_SHARED_HELD.with(Cell::get) {
        return;
    }
    let Some((locks, request)) = locks_manager() else {
        return;
    };
    let Some((granted, tell)) = resolvable() else {
        return;
    };
    let callback = Closure::once_into_js(move |lock: JsValue| -> JsValue {
        let _ = tell.call0(&JsValue::NULL);
        if lock.is_null() || lock.is_undefined() {
            JsValue::UNDEFINED
        } else {
            // Intentionally never resolved: released only by the browser when this tab
            // closes or reloads (the exact moment IndexedDB connections close).
            Promise::new(&mut |_, _| {}).into()
        }
    });
    let options = Object::new();
    let _ = Reflect::set(
        &options,
        &JsValue::from_str("mode"),
        &JsValue::from_str("shared"),
    );
    let Ok(ends) = request.call3(&locks, &JsValue::from_str(IDB_LOCK), &options, &callback) else {
        return;
    };
    let ends = Promise::resolve(&ends);
    let noop = Closure::once_into_js(|_: JsValue| {});
    if let Some(catch) = Reflect::get(&ends, &JsValue::from_str("catch"))
        .ok()
        .and_then(|c| c.dyn_into::<Function>().ok())
    {
        let _ = catch.call1(&ends, &noop);
    }
    if crate::rt::timeout(Duration::from_secs(2), JsFuture::from(granted))
        .await
        .is_ok()
    {
        IDB_SHARED_HELD.with(|held| held.set(true));
    }
}

/// RAII release guard for an exclusive [`IDB_LOCK`] acquired around an event-cache delete.
pub(crate) struct ExclusiveIdbGuard(Option<Function>);

impl Drop for ExclusiveIdbGuard {
    fn drop(&mut self) {
        if let Some(release) = self.0.take() {
            let _ = release.call0(&JsValue::NULL);
        }
    }
}

/// Result of probing exclusive [`IDB_LOCK`] before deleting `{store}::event_cache`.
pub(crate) enum ExclusiveIdb {
    /// No other matrix-rat tab holds IndexedDB open; safe to run `deleteDatabase`.
    Held(ExclusiveIdbGuard),
    /// Another matrix-rat tab (open, stopped, frozen, or crashed) still holds IndexedDB.
    Busy,
    /// `navigator.locks` is absent or refused on this origin.
    Unsupported,
    /// Probing `navigator.locks` did not answer in time.
    TimedOut,
}

async fn try_exclusive_idb_once() -> ExclusiveIdb {
    let Some((locks, request)) = locks_manager() else {
        return ExclusiveIdb::Unsupported;
    };
    let (Some((answer, tell)), Some((hold, release))) = (resolvable(), resolvable()) else {
        return ExclusiveIdb::Unsupported;
    };
    // Shared flag set when this probe times out or is cancelled before returning `Held`,
    // so a late lock grant releases immediately instead of holding `mr.idb` for life.
    let abandoned = std::rc::Rc::new(Cell::new(false));
    struct AbandonGuard {
        abandoned: std::rc::Rc<Cell<bool>>,
        release: Option<Function>,
        disarmed: bool,
    }
    impl Drop for AbandonGuard {
        fn drop(&mut self) {
            if !self.disarmed {
                self.abandoned.set(true);
                if let Some(release) = self.release.take() {
                    let _ = release.call0(&JsValue::NULL);
                }
            }
        }
    }
    let mut guard = AbandonGuard {
        abandoned: abandoned.clone(),
        release: Some(release),
        disarmed: false,
    };
    let told = tell.clone();
    let callback = Closure::once_into_js(move |lock: JsValue| -> JsValue {
        let ok = !lock.is_null() && !lock.is_undefined();
        if ok && abandoned.get() {
            return JsValue::UNDEFINED;
        }
        let state = if ok { "held" } else { "busy" };
        let _ = told.call1(&JsValue::NULL, &JsValue::from_str(state));
        if ok { hold.into() } else { JsValue::UNDEFINED }
    });
    let options = Object::new();
    let _ = Reflect::set(
        &options,
        &JsValue::from_str("mode"),
        &JsValue::from_str("exclusive"),
    );
    let _ = Reflect::set(&options, &JsValue::from_str("ifAvailable"), &JsValue::TRUE);
    let Ok(ends) = request.call3(&locks, &JsValue::from_str(IDB_LOCK), &options, &callback) else {
        return ExclusiveIdb::Unsupported;
    };
    let ends = Promise::resolve(&ends);
    let failed = Closure::once_into_js(move |_: JsValue| {
        let _ = tell.call1(&JsValue::NULL, &JsValue::from_str("unsupported"));
    });
    if let Some(catch) = Reflect::get(&ends, &JsValue::from_str("catch"))
        .ok()
        .and_then(|c| c.dyn_into::<Function>().ok())
    {
        let _ = catch.call1(&ends, &failed);
    }
    let status = match crate::rt::timeout(Duration::from_secs(1), JsFuture::from(answer)).await {
        Ok(Ok(value)) => value.as_string(),
        Ok(Err(_)) => return ExclusiveIdb::Unsupported,
        Err(_) => return ExclusiveIdb::TimedOut,
    };
    match status.as_deref() {
        Some("held") => {
            guard.disarmed = true;
            ExclusiveIdb::Held(ExclusiveIdbGuard(guard.release.take()))
        }
        Some("busy") => ExclusiveIdb::Busy,
        Some("unsupported") => ExclusiveIdb::Unsupported,
        _ => ExclusiveIdb::TimedOut,
    }
}

/// Probes exclusive [`IDB_LOCK`] with short retries so a same-tab reload cleanly waits
/// for its unloading predecessor to release IndexedDB while another live/stopped tab is
/// detected within ~600 ms without queueing a blocking `deleteDatabase`.
pub(crate) async fn try_exclusive_idb_lock() -> ExclusiveIdb {
    for attempt in 0..5 {
        match try_exclusive_idb_once().await {
            ExclusiveIdb::Busy if attempt < 4 => {
                crate::rt::sleep(Duration::from_millis(150)).await;
            }
            outcome @ (ExclusiveIdb::Held(_)
            | ExclusiveIdb::Busy
            | ExclusiveIdb::Unsupported
            | ExclusiveIdb::TimedOut) => {
                return outcome;
            }
        }
    }
    ExclusiveIdb::Busy
}

/// Deletes an IndexedDB database within [`DATABASE_WAIT`], reporting the real outcome
/// (`Deleted`, `Blocked`, `Failed`, or `TimedOut`) so startup never hangs indefinitely
/// or misreports a failed/blocked delete as succeeded (`M2`).
pub(crate) async fn delete_database(name: &str) -> DeleteOutcome {
    let Some(factory) = web_sys::window().and_then(|window| window.indexed_db().ok().flatten())
    else {
        return DeleteOutcome::Failed;
    };
    let Ok(request) = factory.delete_database(name) else {
        return DeleteOutcome::Failed;
    };
    let Some((done, resolve)) = resolvable() else {
        return DeleteOutcome::Failed;
    };
    let answer = |resolve: Function, kind: &'static str| {
        page_handler(move || {
            let _ = resolve.call1(&JsValue::NULL, &JsValue::from_str(kind));
        })
    };
    request.set_onsuccess(Some(answer(resolve.clone(), "deleted").unchecked_ref()));
    request.set_onerror(Some(answer(resolve.clone(), "failed").unchecked_ref()));
    request.set_onblocked(Some(answer(resolve, "blocked").unchecked_ref()));
    match crate::rt::timeout(DATABASE_WAIT, JsFuture::from(done)).await {
        Ok(Ok(val)) => match val.as_string().as_deref() {
            Some("deleted") => DeleteOutcome::Deleted,
            Some("blocked") => DeleteOutcome::Blocked,
            _ => DeleteOutcome::Failed,
        },
        Ok(Err(_)) => DeleteOutcome::Failed,
        Err(_) => {
            log_kind("a database was not deleted in time: left to the browser");
            DeleteOutcome::TimedOut
        }
    }
}

/// How [`database_exists`]'s request ended.
const THERE: &str = "there";
const NOT_THERE: &str = "not there";
const FAILED: &str = "failed";

/// Whether the database `name` is there, without making it, for a browser that cannot
/// list its databases: opened without a version, a database that is not there asks to
/// be made (`upgradeneeded`), and that is undone (its transaction aborted), so the open
/// fails and nothing is left. `None` when the browser did not answer in
/// [`DATABASE_WAIT`] or failed otherwise. An open that comes after that is still undone
/// (or, for a database that was there, closed again): the handlers are the page's.
pub(crate) async fn database_exists(name: &str) -> Option<bool> {
    let factory = web_sys::window()?.indexed_db().ok()??;
    let request = factory.open(name).ok()?;
    let mut resolve = None;
    let done = Promise::new(&mut |res, _reject| resolve = Some(res));
    let resolve = resolve?;
    let made = std::rc::Rc::new(std::cell::Cell::new(false));
    let on_upgrade = page_handler({
        let (request, made) = (request.clone(), made.clone());
        move || {
            made.set(true);
            if let Some(transaction) = request.transaction() {
                let _ = transaction.abort();
            }
        }
    });
    let on_success = page_handler({
        let (request, resolve) = (request.clone(), resolve.clone());
        move || {
            // It was there: closed again at once.
            if let Some(database) = request
                .result()
                .ok()
                .and_then(|result| result.dyn_into::<web_sys::IdbDatabase>().ok())
            {
                database.close();
            }
            let _ = resolve.call1(&JsValue::NULL, &JsValue::from_str(THERE));
        }
    });
    let on_error = page_handler(move || {
        let how = if made.get() { NOT_THERE } else { FAILED };
        let _ = resolve.call1(&JsValue::NULL, &JsValue::from_str(how));
    });
    request.set_onupgradeneeded(Some(on_upgrade.unchecked_ref()));
    request.set_onsuccess(Some(on_success.unchecked_ref()));
    request.set_onerror(Some(on_error.unchecked_ref()));
    let how = crate::rt::timeout(DATABASE_WAIT, JsFuture::from(done))
        .await
        .ok()?
        .ok()?
        .as_string()?;
    match how.as_str() {
        THERE => Some(true),
        NOT_THERE => Some(false),
        _ => None,
    }
}

/// Answer of [`fetch_no_redirect`]. Never implements `Debug` (the body may contain
/// endpoints or metadata).
pub(crate) struct FetchResponse {
    pub(crate) status: u16,
    pub(crate) body: Zeroizing<String>,
}

/// Sends a best-effort HTTP request via `window.fetch` that never follows redirects
/// (`redirect: "error"`), sends no cookies or referrer, and aborts via `AbortController`
/// once `deadline` elapses or the future is dropped.
pub(crate) async fn fetch_no_redirect(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
    deadline: Instant,
) -> Option<FetchResponse> {
    if Instant::now() >= deadline {
        return None;
    }
    let window = web_sys::window()?;
    let controller = web_sys::AbortController::new().ok()?;
    let signal = controller.signal();

    struct AbortOnDrop {
        controller: web_sys::AbortController,
        done: bool,
    }
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            if !self.done {
                self.controller.abort();
            }
        }
    }
    let mut guard = AbortOnDrop {
        controller,
        done: false,
    };

    let init = web_sys::RequestInit::new();
    init.set_method(method);
    init.set_redirect(web_sys::RequestRedirect::Error);
    init.set_credentials(web_sys::RequestCredentials::Omit);
    init.set_referrer_policy(web_sys::ReferrerPolicy::NoReferrer);
    init.set_signal(Some(&signal));

    let js_headers = web_sys::Headers::new().ok()?;
    for (name, value) in headers {
        js_headers.set(name, value).ok()?;
    }
    init.set_headers(&js_headers);
    if let Some(body) = body {
        init.set_body(&JsValue::from_str(body));
    }

    let request = web_sys::Request::new_with_str_and_init(url, &init).ok()?;
    let fetch_promise = window.fetch_with_request(&request);
    let result = crate::rt::timeout_at(deadline, async {
        let response = JsFuture::from(fetch_promise).await.ok()?;
        let response: web_sys::Response = response.dyn_into().ok()?;
        let status = response.status();
        let text_promise = response.text().ok()?;
        let text = JsFuture::from(text_promise)
            .await
            .ok()?
            .as_string()
            .unwrap_or_default();
        Some(FetchResponse {
            status,
            body: Zeroizing::new(text),
        })
    })
    .await;

    match result {
        Ok(Some(response)) => {
            guard.done = true;
            Some(response)
        }
        Ok(None) | Err(_) => None,
    }
}
