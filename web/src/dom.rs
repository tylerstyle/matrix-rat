//! Small wrappers around the page: its elements, the overlay, the top bar, the title, the
//! colour scheme, the font, links, the clipboard and the console. Our own text goes into
//! the page with `textContent` only (docs/WEB-PHASE-2.md §8: script on the page is the
//! whole account).

use js_sys::{Array, Function, Promise, Reflect};
use matrix_rat_engine::engine::ColorScheme;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Document, Element, Event, HtmlElement, VisualViewport, Window};

use crate::keybar::{LatchState, ModifierLatch};
use crate::page;
use crate::viewport::{ViewportPin, VisualViewportMetrics};

pub(crate) fn window() -> Option<Window> {
    web_sys::window()
}

pub(crate) fn document() -> Option<Document> {
    window()?.document()
}

pub(crate) fn element(id: &str) -> Option<Element> {
    document()?.get_element_by_id(id)
}

/// Puts `text` into the element `id`, as text.
pub(crate) fn set_text(id: &str, text: &str) {
    if let Some(element) = element(id) {
        element.set_text_content(Some(text));
    }
}

/// A line on the browser's console. Kinds of events only: never message text, names,
/// ids, addresses or an error's own text (the engine's log rule, §2).
pub(crate) fn log_kind(kind: &str) {
    web_sys::console::log_1(&JsValue::from_str(&format!("matrix-rat: {kind}")));
}

/// The page's address as it is now (`location.href`) without its `#fragment`, to load
/// it again: a link to the same address with a fragment would only scroll.
pub(crate) fn address() -> String {
    let href = window()
        .and_then(|window| window.location().href().ok())
        .unwrap_or_default();
    match href.split_once('#') {
        Some((page, _)) => page.to_owned(),
        None => href,
    }
}

/// The address's query, with its `?` (`location.search`).
pub(crate) fn search() -> String {
    window()
        .and_then(|window| window.location().search().ok())
        .unwrap_or_default()
}

/// The page's path with `?demo`: where the demo runs.
pub(crate) fn demo_address() -> String {
    let path = window()
        .and_then(|window| window.location().pathname().ok())
        .unwrap_or_default();
    format!("{path}?demo")
}

/// The content of `<meta name="…">`, if there is one with some.
pub(crate) fn meta(name: &str) -> Option<String> {
    document()?
        .query_selector(&format!("meta[name=\"{name}\"]"))
        .ok()??
        .get_attribute("content")
        .filter(|content| !content.trim().is_empty())
}

/// Shows the overlay over the whole page: `text`, and a link under it. A link, not a
/// button with a listener: it works whatever state the module is in (after a panic the
/// module runs no more).
pub(crate) fn show_overlay(text: &str, link: Option<(&str, &str)>) {
    set_text("overlay-text", text);
    if let Some(anchor) = element("overlay-link") {
        match link {
            Some((label, href)) => {
                anchor.set_text_content(Some(label));
                let _ = anchor.set_attribute("href", href);
                let _ = anchor.remove_attribute("hidden");
            }
            None => {
                let _ = anchor.set_attribute("hidden", "");
            }
        }
    }
    if let Some(overlay) = element("overlay") {
        let _ = overlay.remove_attribute("hidden");
    }
}

/// The overlay's words and a link that loads the page again.
pub(crate) fn show_stopped(text: &str) {
    show_overlay(text, Some(("Reload", &address())));
}

/// The tab's title.
pub(crate) fn set_title(title: &str) {
    if let Some(document) = document() {
        document.set_title(title);
    }
}

/// Whether the page runs inside a frame of another page. A `<meta>` content security
/// policy cannot forbid that (no `frame-ancestors`), and GitHub Pages sends no header
/// that would, so the page refuses to start in one (no clickjacking of its buttons). No
/// access to the top window at all counts as a frame.
pub(crate) fn is_framed() -> bool {
    let Some(this) = window() else {
        return true;
    };
    match this.top() {
        Ok(Some(top)) => !js_sys::Object::is(top.as_ref(), this.as_ref()),
        _ => true,
    }
}

/// The media query of a light system scheme; `None` where the browser has none.
pub(crate) fn light_query() -> Option<web_sys::MediaQueryList> {
    window()?
        .match_media("(prefers-color-scheme: light)")
        .ok()
        .flatten()
}

/// The system's colour scheme: light when it says so, else dark (the default theme's).
pub(crate) fn color_scheme() -> ColorScheme {
    if light_query().is_some_and(|query| query.matches()) {
        ColorScheme::Light
    } else {
        ColorScheme::Dark
    }
}

/// Reads a single key from `localStorage`, returning `None` when storage is missing,
/// refused, or the key is unset.
pub(crate) fn local_get(key: &str) -> Option<String> {
    window()?
        .local_storage()
        .ok()??
        .get_item(key)
        .ok()
        .flatten()
}

/// The media query of a coarse primary pointer (phone / tablet touch screen).
pub(crate) fn coarse_query() -> Option<web_sys::MediaQueryList> {
    window()?.match_media("(pointer: coarse)").ok().flatten()
}

/// Whether the primary pointer is coarse.
pub(crate) fn coarse_pointer() -> bool {
    coarse_query().is_some_and(|query| query.matches())
}

/// Shows or hides `#keybar`, returning `true` if its visibility changed.
pub(crate) fn set_keybar_visible(visible: bool) -> bool {
    let Some(bar) = element("keybar") else {
        return false;
    };
    let was_hidden = bar.has_attribute("hidden");
    if visible && was_hidden {
        let _ = bar.remove_attribute("hidden");
        true
    } else if !visible && !was_hidden {
        let _ = bar.set_attribute("hidden", "");
        true
    } else {
        false
    }
}

/// Mirrors the `Ctrl` and `Alt` latch state onto `#key-ctrl` and `#key-alt`.
pub(crate) fn sync_keybar(latch: ModifierLatch) {
    sync_modifier_button("key-ctrl", latch.ctrl);
    sync_modifier_button("key-alt", latch.alt);
}

fn sync_modifier_button(id: &str, state: LatchState) {
    let Some(button) = element(id) else {
        return;
    };
    let _ = button.set_attribute("data-state", state.data_state());
    let _ = button.set_attribute("aria-pressed", state.aria_pressed());
}

/// Reads the current `window.visualViewport` dimensions and offsets.
pub(crate) fn visual_viewport_metrics(viewport: &VisualViewport) -> VisualViewportMetrics {
    VisualViewportMetrics {
        width: viewport.width(),
        height: viewport.height(),
        offset_top: viewport.offset_top(),
        offset_left: viewport.offset_left(),
        scale: viewport.scale(),
    }
}

/// Pins `body` to the visual viewport via CSS custom properties on `:root`, or removes
/// them while pinch-zoomed so `body` keeps its full layout size (docs/WEB-PHASE-2.md §3).
pub(crate) fn apply_viewport_pin(pin: Option<ViewportPin>) {
    let Some(root) = document()
        .and_then(|document| document.document_element())
        .and_then(|element| element.dyn_into::<HtmlElement>().ok())
    else {
        return;
    };
    let style = root.style();
    match pin {
        Some(pin) => {
            let _ = style.set_property("--vv-width", &format!("{}px", pin.width));
            let _ = style.set_property("--vv-height", &format!("{}px", pin.height));
            let _ = style.set_property("--vv-top", &format!("{}px", pin.top));
            let _ = style.set_property("--vv-left", &format!("{}px", pin.left));
        }
        None => {
            let _ = style.remove_property("--vv-width");
            let _ = style.remove_property("--vv-height");
            let _ = style.remove_property("--vv-top");
            let _ = style.remove_property("--vv-left");
        }
    }
}

/// Dispatches a `resize` event on `window` so ratzilla's `DomBackend` re-measures
/// `#term` (docs/WEB-PHASE-2.md §3).
pub(crate) fn dispatch_resize() {
    if let Some(window) = window()
        && let Ok(resize) = Event::new("resize")
    {
        let _ = window.dispatch_event(&resize);
    }
}

/// The bundled font, as style.css names it, in the size the grid is drawn in.
const FONTS: [&str; 2] = ["15px MatrixRatMono", "bold 15px MatrixRatMono"];

/// Waits until the bundled font (regular and bold) is loaded, so that ratzilla measures
/// a cell of it, not of a fallback font (the grid would be off). Done also when a face
/// fails to load: the grid is then measured in the fallback, as it is drawn.
pub(crate) async fn fonts_loaded() {
    let Some(document) = document() else {
        return;
    };
    // Every browser that runs the module has `document.fonts`; still, a missing one
    // must not stop the start.
    if !Reflect::has(&document, &JsValue::from_str("fonts")).unwrap_or(false) {
        return;
    }
    let fonts = document.fonts();
    let loads: Array = FONTS.iter().map(|font| fonts.load(font)).collect();
    let _ = JsFuture::from(Promise::all(&loads)).await;
}

/// Opens a link in a new tab, inside the user's gesture (the click or key that asked):
/// only `https:`, `http:` and `mailto:`.
pub(crate) fn open(url: &str) {
    if !page::openable(url) {
        // Step 18: the note "This link cannot be opened here".
        log_kind("a link that cannot be opened here was not opened");
        return;
    }
    if let Some(window) = window() {
        let _ = window.open_with_url_and_target_and_features(url, "_blank", "noopener,noreferrer");
    }
}

/// Asks for this window to come to the front (a notification was clicked). Browsers
/// mostly ignore it.
pub(crate) fn raise() {
    if let Some(window) = window() {
        let _ = window.focus();
    }
}

/// Asks the browser to allow notifications: `Notification.requestPermission()`, called
/// while the key or the tap that asked is still being handled, as browsers want. The
/// answer comes later.
pub(crate) fn ask_notifications() {
    let Some(window) = window() else {
        return;
    };
    let notification = Reflect::get(&window, &JsValue::from_str("Notification"))
        .ok()
        .filter(|notification| notification.is_function());
    let request = notification.as_ref().and_then(|notification| {
        Reflect::get(notification, &JsValue::from_str("requestPermission"))
            .ok()?
            .dyn_into::<Function>()
            .ok()
    });
    let (Some(notification), Some(request)) = (notification, request) else {
        // iOS has them only for the app on the home screen.
        log_kind("no notifications here");
        return;
    };
    match request.call0(&notification) {
        Ok(answer) => {
            // `resolve`, in case a browser gives no promise back.
            let answer = Promise::resolve(&answer);
            wasm_bindgen_futures::spawn_local(async move {
                match JsFuture::from(answer).await {
                    // Step 18: the app hears the answer ("granted", "denied" or
                    // "default"); the notices are shown only after a "granted".
                    Ok(answer) => {
                        if answer.as_string().as_deref() != Some("granted") {
                            log_kind("notifications were not allowed");
                        }
                    }
                    Err(_) => log_kind("the browser refused to ask about notifications"),
                }
            });
        }
        Err(_) => log_kind("the browser refused to ask about notifications"),
    }
}

/// Puts `text` on the clipboard, inside the user's gesture. Best effort, as the
/// terminal's: plain http has no clipboard (`navigator.clipboard` is missing), and the
/// browser may refuse (step 18 says so with the engine's "could not copy").
pub(crate) fn copy(text: &str) {
    let Some(window) = window() else {
        return;
    };
    let navigator = window.navigator();
    let clipboard = Reflect::get(&navigator, &JsValue::from_str("clipboard")).ok();
    let write = clipboard.as_ref().and_then(|clipboard| {
        Reflect::get(clipboard, &JsValue::from_str("writeText"))
            .ok()?
            .dyn_into::<Function>()
            .ok()
    });
    let (Some(clipboard), Some(write)) = (clipboard, write) else {
        log_kind("no clipboard here");
        return;
    };
    match write.call1(&clipboard, &JsValue::from_str(text)) {
        Ok(promise) => {
            // `resolve`, in case a browser gives no promise back.
            let promise = Promise::resolve(&promise);
            wasm_bindgen_futures::spawn_local(async move {
                if JsFuture::from(promise).await.is_err() {
                    log_kind("the browser refused to copy");
                }
            });
        }
        Err(_) => log_kind("the browser refused to copy"),
    }
}
