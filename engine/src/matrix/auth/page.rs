//! The page, as the browser's session needs it: random bytes, the page's own address,
//! the IndexedDB databases, and a line on the console.

use js_sys::{Array, Function, Promise, Reflect};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use zeroize::Zeroizing;

use crate::time::Instant;

/// A line on the browser's console, as the shell's: a fixed kind of event only (the
/// engine's log rule), never a name, an id, an address, a token or an error's text.
pub(crate) fn log_kind(kind: &'static str) {
    web_sys::console::log_1(&JsValue::from_str(&format!("matrix-rat: {kind}")));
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
/// the browser cannot list them.
pub(crate) async fn database_names() -> Option<Vec<String>> {
    let factory = web_sys::window()?.indexed_db().ok()??;
    let databases = Reflect::get(&factory, &JsValue::from_str("databases")).ok()?;
    let databases = databases.dyn_ref::<Function>()?;
    let promise = databases.call0(&factory).ok()?;
    // `resolve`, in case a browser gives no promise back.
    let list = JsFuture::from(Promise::resolve(&promise)).await.ok()?;
    Some(
        Array::from(&list)
            .iter()
            .filter_map(|info| Reflect::get(&info, &JsValue::from_str("name")).ok())
            .filter_map(|name| name.as_string())
            .collect(),
    )
}

/// Deletes a database and waits until the browser has done so, refused, or found it
/// open elsewhere (`blocked`: then it goes once that page has closed it).
pub(crate) async fn delete_database(name: &str) {
    let Some(factory) = web_sys::window().and_then(|window| window.indexed_db().ok().flatten())
    else {
        return;
    };
    let Ok(request) = factory.delete_database(name) else {
        return;
    };
    let mut resolve = None;
    let done = Promise::new(&mut |res, _reject| resolve = Some(res));
    let Some(resolve) = resolve else {
        return;
    };
    // One closure for the three events, unhooked and freed once the first has come.
    let on_event = Closure::<dyn FnMut()>::new(move || {
        let _ = resolve.call0(&JsValue::NULL);
    });
    request.set_onsuccess(Some(on_event.as_ref().unchecked_ref()));
    request.set_onerror(Some(on_event.as_ref().unchecked_ref()));
    request.set_onblocked(Some(on_event.as_ref().unchecked_ref()));
    let _ = JsFuture::from(done).await;
    request.set_onsuccess(None);
    request.set_onerror(None);
    request.set_onblocked(None);
    drop(on_event);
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
