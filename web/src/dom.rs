//! Small wrappers around the page: its elements, the overlay, the top bar, the title, the
//! colour scheme, the font, links, the clipboard and the console. Our own text goes into
//! the page with `textContent` only (docs/developers/WEB-PHASE-2.md §7: script on the page is the
//! whole account).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use js_sys::{Array, Function, Object, Promise, Reflect};
use matrix_rat_engine::engine::{
    ColorScheme, CursorHint, Instant, NotificationPermission, PageColors, StorageEstimate,
    sleep_until,
};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    Document, Element, Event, EventTarget, FocusOptions, HtmlElement, HtmlInputElement,
    HtmlMediaElement, HtmlTextAreaElement, MediaStream, PageTransitionEvent, VisualViewport,
    Window,
};

use crate::page;
use crate::viewport::{self, KeyboardSample, ViewportPin, VisualViewportMetrics};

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

/// The content of `<meta name="…">`, if there is one with some.
pub(crate) fn meta(name: &str) -> Option<String> {
    document()?
        .query_selector(&format!("meta[name=\"{name}\"]"))
        .ok()??
        .get_attribute("content")
        .filter(|content| !content.trim().is_empty())
}

/// Shows or hides `#bar` (kept hidden while the app runs so the grid fills the
/// viewport, and unhidden while stopped or showing `#overlay`).
pub(crate) fn show_bar(shown: bool) {
    if let Some(bar) = element("bar") {
        let _ = if shown {
            bar.remove_attribute("hidden")
        } else {
            bar.set_attribute("hidden", "")
        };
    }
}

/// Hides and clears the crash-note block on `#overlay` so non-crash overlays (e.g.
/// "Open elsewhere" or framed refusal) never show a stale crash note.
fn hide_overlay_crash_note() {
    if let Some(overlay) = element("overlay") {
        let _ = overlay.remove_attribute("data-crash-recorded");
    }
    if let Some(note) = element("overlay-note") {
        note.set_text_content(Some(""));
        let _ = note.set_attribute("hidden", "");
    }
    for id in ["overlay-hint", "overlay-actions", "overlay-reset-cache"] {
        if let Some(el) = element(id) {
            let _ = el.set_attribute("hidden", "");
        }
    }
    set_text("overlay-copy", "Copy note");
}

type OverlayButtonSlot = RefCell<Option<(Element, Closure<dyn FnMut(JsValue)>)>>;

thread_local! {
    static OVERLAY_BUTTON_HANDLER: OverlayButtonSlot = const { RefCell::new(None) };
    static OVERLAY_SECONDARY_HANDLER: OverlayButtonSlot = const { RefCell::new(None) };
    static SPLASH_HIDDEN: Cell<bool> = const { Cell::new(false) };
}

/// Hides the static pre-Wasm `#splash` overlay once (idempotent; zero DOM writes after
/// the first call).
pub(crate) fn hide_splash() {
    SPLASH_HIDDEN.with(|hidden| {
        if hidden.replace(true) {
            return;
        }
        if let Some(splash) = element("splash") {
            let _ = splash.set_attribute("hidden", "");
        }
    });
}

fn clear_overlay_button_handlers() {
    for slot in [&OVERLAY_BUTTON_HANDLER, &OVERLAY_SECONDARY_HANDLER] {
        slot.with(|cell| {
            if let Ok(mut cell) = cell.try_borrow_mut()
                && let Some((el, handler)) = cell.take()
            {
                let _ = el
                    .remove_event_listener_with_callback("click", handler.as_ref().unchecked_ref());
            }
        });
    }
}

/// Shows the overlay over the whole page: `text`, and a link under it. A link, not a
/// button with a listener: it works whatever state the module is in (after a panic the
/// module runs no more).
pub(crate) fn show_overlay(text: &str, link: Option<(&str, &str)>) {
    hide_splash();
    clear_overlay_button_handlers();
    show_bar(true);
    set_text("overlay-text", text);
    hide_overlay_crash_note();
    crate::unsent::hide();
    for id in ["overlay-button", "overlay-secondary"] {
        if let Some(button) = element(id) {
            let _ = button.set_attribute("hidden", "");
        }
    }
    if let Some(anchor) = element("overlay-link") {
        match link {
            Some((label, href)) => {
                anchor.set_text_content(Some(label));
                let _ = anchor.set_attribute("href", href);
                // Read by the loader's listener, which leaves the mark (`takeBackAsked`).
                let _ = if page::reload_takes_back(text) {
                    anchor.set_attribute("data-take-back", "")
                } else {
                    anchor.remove_attribute("data-take-back")
                };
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
    mark_clean_stopped();
    show_overlay(text, Some(("Reload", &address())));
    // What was being written, if the store may not have it: only behind a button.
    crate::unsent::offer();
}

/// Marks the pure-JS crash-overlay guard as cleanly stopped (takeover, logout, quit, or
/// failed start) so late browser `error`/`unhandledrejection` events never overwrite the
/// stopped screen with a crash note or bump `mr.crash_loop`.
pub(crate) fn mark_clean_stopped() {
    let _ = call_crash_overlay("markCleanStopped", None);
}

/// The page loads again after `ms` at the latest, by the loader's own timer, or sooner
/// ([`load_again_now`]); from here on it does not ask whether to leave. `false` where it does
/// not load by itself: it did so twice within half a minute, or nothing can be kept for this
/// tab, so that nobody could tell.
#[must_use]
pub(crate) fn load_again_within(ms: u32) -> bool {
    call_crash_overlay("loadAgainWithin", Some(&JsValue::from(ms)))
        .is_some_and(|will| will.as_bool() == Some(true))
}

/// Whether the page may load again by itself after a trap: nothing would be lost
/// (`Shell::reload_by_hand`). The loader takes it that it may until it is told.
pub(crate) fn note_by_itself(may: bool) {
    let _ = call_crash_overlay("noteByItself", Some(&JsValue::from_bool(may)));
}

/// Loads the page again now, after [`load_again_within`].
pub(crate) fn load_again_now() {
    let _ = call_crash_overlay("loadAgainNow", None);
}

/// Whether the user tapped Reload on the page before this one, in this tab, after another tab
/// had taken the session from it: the answer "Use here", given a few seconds ago. `true` once.
pub(crate) fn take_back_asked() -> bool {
    call_crash_overlay("takeBackAsked", None).is_some_and(|asked| asked.as_bool() == Some(true))
}

/// The page does not load again by itself after all.
pub(crate) fn call_off_load_again() {
    let _ = call_crash_overlay("callOffLoadAgain", None);
}

/// Tells the loader that a login runs on this page now, or that it has ended here: once the
/// page has stopped, it loads itself again when that login ends in another tab.
pub(crate) fn note_own_login(runs: bool) {
    let _ = call_crash_overlay("noteOwnLogin", Some(&JsValue::from_bool(runs)));
}

/// The class of `#field` where it is a computer's
/// ([`FieldPresentation::Desktop`](crate::field::FieldPresentation::Desktop)).
pub(crate) const DESKTOP_FIELD: &str = "mr-field-desktop";

/// Whether a text field can keep input methods away as a password field does (`ime-mode` in the
/// style sheet; of today's browsers only Firefox knows it).
pub(crate) fn text_can_be_private() -> bool {
    thread_local! {
        static KNOWN: bool = web_sys::css::supports_with_value("ime-mode", "disabled").unwrap_or(false);
    }
    KNOWN.with(|known| *known)
}

/// What on the page has the focus: `None` when nothing has it but the page itself.
pub(crate) fn focused_element() -> Option<Element> {
    let active = document().and_then(|doc| doc.active_element())?;
    (!matches!(active.tag_name().as_str(), "BODY" | "HTML")).then_some(active)
}

/// Whether the user has marked some of the page's own text (the top bar's).
pub(crate) fn page_text_selected() -> bool {
    document()
        .and_then(|doc| doc.get_selection().ok().flatten())
        .is_some_and(|selection| !selection.is_collapsed())
}

/// Focuses `el` with `{ preventScroll: true }` (falling back to plain `focus()`) so tall
/// landscape phone overlays do not scroll "matrix-rat stopped." off the top (`#21`).
pub(crate) fn focus_no_scroll(el: &HtmlElement) {
    let opts = FocusOptions::new();
    opts.set_prevent_scroll(true);
    if el.focus_with_options(&opts).is_err() {
        let _ = el.focus();
    }
}

fn call_crash_overlay(method: &str, arg: Option<&JsValue>) -> Option<JsValue> {
    let window = window()?;
    let api = Reflect::get(&window, &JsValue::from_str("__mrCrashOverlay")).ok()?;
    if api.is_undefined() || api.is_null() {
        return None;
    }
    let func = Reflect::get(&api, &JsValue::from_str(method))
        .ok()?
        .dyn_into::<Function>()
        .ok()?;
    match arg {
        Some(arg) => func.call1(&api, arg).ok(),
        None => func.call0(&api).ok(),
    }
}

/// Calls the gate before this page's writes to its databases (`web/db_gate.js`, where its
/// rules are).
fn call_db_gate(method: &str) -> Option<JsValue> {
    let window = window()?;
    let gate = Reflect::get(&window, &JsValue::from_str("__mrDbGate")).ok()?;
    let func = Reflect::get(&gate, &JsValue::from_str(method))
        .ok()?
        .dyn_into::<Function>()
        .ok()?;
    func.call0(&gate).ok()
}

/// From here on the gate can be shut: before the worker opens its stores.
pub(crate) fn arm_db_gate() {
    if call_db_gate("arm").is_none() {
        log_kind("no gate before the stores in this page");
    }
}

/// Says that this page writes nothing new to its databases. Whoever lets go of what keeps
/// another page from running the session (a lock, the entry in `mr.tab_owner`) has to have
/// it: that page may write from then on.
#[derive(Clone, Copy)]
pub(crate) struct GateShut(());

impl GateShut {
    /// For a page that has not started its worker: it has no database open.
    pub(crate) const fn nothing_open() -> Self {
        Self(())
    }
}

/// The page is about to be frozen: nothing is written from here on, and writes under way
/// are undone.
pub(crate) fn shut_db_gate() -> GateShut {
    let _ = call_db_gate("shut");
    GateShut(())
}

/// The page is about to go, or into the back-forward cache: nothing new is written.
pub(crate) fn shut_db_gate_for_new() -> GateShut {
    let _ = call_db_gate("shutForNew");
    GateShut(())
}

/// This page writes no more, whatever comes: before another one may.
pub(crate) fn shut_db_gate_for_good() -> GateShut {
    let _ = call_db_gate("shutForGood");
    GateShut(())
}

/// Opens the gate again for a page that still has the session. `false` if something was
/// refused meanwhile: it stays shut then, for the SDK's memory is ahead of its stores.
#[must_use]
pub(crate) fn reopen_db_gate() -> bool {
    call_db_gate("reopen").is_none_or(|open| open.as_bool() != Some(false))
}

/// Whether the page was refused something while it was frozen, and still is.
pub(crate) fn db_gate_refused() -> bool {
    call_db_gate("refused").is_some_and(|refused| refused.as_bool() == Some(true))
}

/// Whether a crash note was already recorded for this page run (either by a prior JS trap
/// or by Rust's panic hook), checked symmetrically before recording a new note (Browser N4).
pub(crate) fn is_crash_recorded() -> bool {
    if element("overlay")
        .and_then(|el| el.get_attribute("data-crash-recorded"))
        .as_deref()
        == Some("1")
    {
        return true;
    }
    call_crash_overlay("isCrashRecorded", None)
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// Defers releasing registered Web Locks in pure JS until the running worker signals that
/// it has stopped (or `timeout_ms` elapses). Returns `true` when the JS crash helper
/// accepted the deferral; returns `false` when running unwrapped so the caller can release
/// locks synchronously.
pub(crate) fn js_defer_crash_lock_release(timeout_ms: u32) -> bool {
    call_crash_overlay(
        "deferLockRelease",
        Some(&JsValue::from_f64(f64::from(timeout_ms))),
    )
    .and_then(|v| v.as_bool())
    .unwrap_or(false)
}

/// Invokes the pure-JS crash teardown helper (releasing registered Web Locks, pausing media,
/// stopping active mic tracks, taking all but the crash window out of the page, suppressing
/// `beforeunload`, and refreshing any waiting SW in `#bar`), and empties the page itself where
/// it runs without that script (`trunk serve` without post_build) (`A7-8`, `A7-9`).
pub(crate) fn js_crash_teardown() {
    let _ = call_crash_overlay("teardown", None);
    empty_page();
}

/// What stays of the page's body when the app stops (`web/crash_overlay.js` has the same rule).
const KEPT_WHEN_STOPPED: [&str; 2] = ["bar", "overlay"];

/// Takes everything else off the page, as `emptyPage` in `web/crash_overlay.js` does.
fn empty_page() {
    let Some(doc) = document() else { return };
    let Some(body) = doc.body() else { return };
    let _ = body.class_list().add_1("mr-stopped");
    let mut gone = Vec::new();
    let mut next = body.first_child();
    while let Some(node) = next {
        next = node.next_sibling();
        let kept = node
            .dyn_ref::<Element>()
            .is_some_and(|el| KEPT_WHEN_STOPPED.contains(&el.id().as_str()));
        if !kept {
            gone.push(node);
        }
    }
    // Before its field goes, so that a phone puts the keyboard away.
    if let Some(active) = doc.active_element()
        && gone.iter().any(|node| node.contains(Some(&active)))
        && let Some(active) = active.dyn_ref::<HtmlElement>()
    {
        let _ = active.blur();
    }
    for node in gone {
        if let Some(el) = node.dyn_ref::<Element>() {
            empty_field(el);
            let inside = el.get_elements_by_tag_name("*");
            for el in (0..inside.length()).filter_map(|i| inside.item(i)) {
                empty_field(&el);
            }
        }
        let _ = body.remove_child(&node);
    }
}

/// What was typed into `el` goes, and what plays in it stops: the module may hold on to it.
fn empty_field(el: &Element) {
    if let Some(field) = el.dyn_ref::<HtmlInputElement>() {
        field.set_value("");
    } else if let Some(field) = el.dyn_ref::<HtmlTextAreaElement>() {
        field.set_value("");
    } else if let Some(media) = el.dyn_ref::<HtmlMediaElement>() {
        let _ = media.pause();
    }
}

/// Registers a Web Lock's JS `resolve` callback in the pure-JS teardown registry so a
/// Wasm OOM/trap releases locks without calling into dead Wasm (`A7-8`).
pub(crate) fn register_crash_lock(release: &Function) {
    let _ = call_crash_overlay("registerLock", Some(release.as_ref()));
}

/// Removes a Web Lock's JS `resolve` callback once released normally.
pub(crate) fn unregister_crash_lock(release: &Function) {
    let _ = call_crash_overlay("unregisterLock", Some(release.as_ref()));
}

/// Tells the loader by which `mr.tab_owner` entry this tab has the session, where the
/// browser has no Web Locks: where the module is gone, or the page loads again before the
/// worker has ended, the loader removes it, once the gate is shut for good.
pub(crate) fn note_peer_tab(tab_id: &str) {
    let _ = call_crash_overlay("notePeerTab", Some(&JsValue::from_str(tab_id)));
}

/// Registers a JS-callable Rust stop callback invoked BEFORE pure-JS trap teardown
/// releases Web Locks (`M1`), so a JS-only error/rejection fences and stops the live
/// worker before another tab can take `mr.worker`.
pub(crate) fn register_crash_stop(handler: &Function) {
    let _ = call_crash_overlay("registerStop", Some(handler.as_ref()));
}

/// Clears the JS-callable Rust stop callback (e.g. on normal stop or inside Rust's panic
/// hook so teardown never re-enters a panicking Wasm instance).
pub(crate) fn unregister_crash_stop() {
    let _ = call_crash_overlay("unregisterStop", None);
}

/// Registers an active microphone `MediaStream` in the pure-JS teardown registry (`A7-9`).
pub(crate) fn register_crash_media_stream(stream: &MediaStream) {
    let _ = call_crash_overlay("registerMediaStream", Some(stream.as_ref()));
}

/// Removes a microphone `MediaStream` from the pure-JS teardown registry once stopped.
pub(crate) fn unregister_crash_media_stream(stream: &MediaStream) {
    let _ = call_crash_overlay("unregisterMediaStream", Some(stream.as_ref()));
}

/// Registers an off-DOM media element (such as `AudioOut`'s `new Audio()`) so pure-JS
/// crash teardown pauses it even after Wasm aborts (`A7-9`).
pub(crate) fn register_crash_media_element(el: &HtmlMediaElement) {
    let _ = call_crash_overlay("registerMediaElement", Some(el.as_ref()));
}

/// Removes an off-DOM media element from the pure-JS teardown registry on drop (Nit 4).
pub(crate) fn unregister_crash_media_element(el: &HtmlMediaElement) {
    let _ = call_crash_overlay("unregisterMediaElement", Some(el.as_ref()));
}

/// Like [`show_stopped`], also revealing the sanitized local crash note (`#overlay-note`,
/// `#overlay-hint`, `#overlay-actions`). `#overlay-copy` and `#overlay-clear` are wired in
/// pure JS by the external loader (`web/crash_overlay.js`), so they continue working even
/// after Wasm aborts. `saved` reflects whether `localStorage.setItem` succeeded: when
/// `false` (quota / private mode), `#overlay-hint` tells the user to copy the note now.
/// `offer_reset_cache` gates `#overlay-reset-cache` (`L5`: only for session crashes with
/// writable `sessionStorage`).
pub(crate) fn show_stopped_with_note(
    text: &str,
    note_text: &str,
    saved: bool,
    offer_reset_cache: bool,
) {
    show_stopped(text);
    if note_text.is_empty() {
        return;
    }
    if let Some(overlay) = element("overlay") {
        let _ = overlay.set_attribute("data-crash-recorded", "1");
    }
    if let Some(note) = element("overlay-note") {
        note.set_text_content(Some(note_text));
        let _ = note.remove_attribute("hidden");
    }
    set_text(
        "overlay-hint",
        if saved {
            matrix_rat_engine::engine::crash::BROWSER_HINT
        } else {
            matrix_rat_engine::engine::crash::BROWSER_UNSAVED_HINT
        },
    );
    for id in ["overlay-hint", "overlay-actions"] {
        if let Some(el) = element(id) {
            let _ = el.remove_attribute("hidden");
        }
    }
    if let Some(reset_btn) = element("overlay-reset-cache") {
        let _ = if offer_reset_cache {
            reset_btn.remove_attribute("hidden")
        } else {
            reset_btn.set_attribute("hidden", "")
        };
    }
    set_text("overlay-copy", "Copy note");
    if let Some(copy_btn) =
        element("overlay-copy").and_then(|el| el.dyn_into::<web_sys::HtmlElement>().ok())
    {
        focus_no_scroll(&copy_btn);
    }
}

fn attach_overlay_button(
    id: &str,
    slot: &'static std::thread::LocalKey<OverlayButtonSlot>,
    label: &str,
    chosen: impl FnOnce() + 'static,
) -> Option<Element> {
    let button = element(id)?;
    button.set_text_content(Some(label));
    let mut chosen = Some(chosen);
    let handler = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
        clear_overlay_button_handlers();
        for btn_id in ["overlay-button", "overlay-secondary"] {
            if let Some(btn) = element(btn_id) {
                let _ = btn.set_attribute("hidden", "");
            }
        }
        if let Some(cb) = chosen.take() {
            cb();
        }
    });
    if button
        .add_event_listener_with_callback("click", handler.as_ref().unchecked_ref())
        .is_err()
    {
        log_kind("the overlay's button could not be made");
        return None;
    }
    let _ = button.remove_attribute("hidden");
    slot.with(|cell| {
        if let Ok(mut cell) = cell.try_borrow_mut() {
            *cell = Some((button.clone(), handler));
        }
    });
    Some(button)
}

/// The overlay's words and a button (`label`) that does `chosen`, once.
pub(crate) fn show_choice(text: &str, label: &str, chosen: impl FnOnce() + 'static) {
    show_overlay(text, None);
    if let Some(button) =
        attach_overlay_button("overlay-button", &OVERLAY_BUTTON_HANDLER, label, chosen)
        && let Some(button) = button.dyn_ref::<HtmlElement>()
    {
        focus_no_scroll(button);
    }
}

/// Shows two mutually exclusive choice buttons on `#overlay` (e.g. `"Retry"` and `"Cancel"`
/// after a bounded takeover timeout, `A1-8` / `L2`): clicking either hides both buttons,
/// removes both listeners, and runs its action without reloading into a loop.
pub(crate) fn show_two_choices(
    text: &str,
    primary_label: &str,
    secondary_label: &str,
    on_primary: impl FnOnce() + 'static,
    on_secondary: impl FnOnce() + 'static,
) {
    show_overlay(text, None);
    let primary = attach_overlay_button(
        "overlay-button",
        &OVERLAY_BUTTON_HANDLER,
        primary_label,
        on_primary,
    );
    let _ = attach_overlay_button(
        "overlay-secondary",
        &OVERLAY_SECONDARY_HANDLER,
        secondary_label,
        on_secondary,
    );
    if let Some(button) = primary
        && let Some(button) = button.dyn_ref::<HtmlElement>()
    {
        focus_no_scroll(button);
    }
}

/// The overlay goes (the app runs under it).
pub(crate) fn hide_overlay() {
    clear_overlay_button_handlers();
    hide_overlay_crash_note();
    crate::unsent::hide();
    if let Some(overlay) = element("overlay") {
        let _ = overlay.set_attribute("hidden", "");
    }
    show_bar(false);
}

/// A page shown again from the back-forward cache (`pageshow`, persisted) loads anew without
/// asking whether to leave, and writes nothing until then: it could not go on if the user
/// said no.
pub(crate) fn reload_when_shown_again() {
    let Some(window) = window() else {
        return;
    };
    let handler = Closure::<dyn FnMut(Event)>::new(|event: Event| {
        if event
            .dyn_ref::<PageTransitionEvent>()
            .is_some_and(PageTransitionEvent::persisted)
        {
            mark_clean_stopped();
            shut_db_gate_for_good();
            reload();
        }
    });
    if window
        .add_event_listener_with_callback("pageshow", handler.as_ref().unchecked_ref())
        .is_err()
    {
        log_kind("a listener could not be added");
    }
    handler.forget();
}

/// The tab's title.
pub(crate) fn set_title(title: &str) {
    if let Some(document) = document() {
        document.set_title(title);
    }
}

fn call_navigator_badge(method: &str, arg: Option<&JsValue>) {
    let Some(window) = window() else {
        return;
    };
    let navigator = window.navigator();
    let Ok(Some(func)) =
        Reflect::get(&navigator, &JsValue::from_str(method)).map(|v| v.dyn_into::<Function>().ok())
    else {
        return;
    };
    let result = match arg {
        Some(arg) => func.call1(&navigator, arg),
        None => func.call0(&navigator),
    };
    if let Ok(result) = result
        && let Ok(promise) = result.dyn_into::<Promise>()
    {
        wasm_bindgen_futures::spawn_local(async move {
            let _ = JsFuture::from(promise).await;
        });
    }
}

/// Updates the installed app's badge (`navigator.setAppBadge(count)`), silently ignoring
/// browsers without the Badging API or rejected promises.
pub(crate) fn set_app_badge(count: u32) {
    call_navigator_badge("setAppBadge", Some(&JsValue::from(count)));
}

/// Clears the installed app's badge (`navigator.clearAppBadge()`), silently ignoring
/// browsers without the Badging API or rejected promises.
pub(crate) fn clear_app_badge() {
    call_navigator_badge("clearAppBadge", None);
}

/// Monotonic millisecond timestamp from `performance.now()` (falling back to `Date.now()`).
pub(crate) fn now_ms() -> f64 {
    window()
        .and_then(|w| w.performance())
        .map(|p| p.now())
        .filter(|t| t.is_finite() && *t >= 0.0)
        .unwrap_or_else(js_sys::Date::now)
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

/// Writes a single key to `localStorage`, returning `true` iff `set_item` succeeded.
/// Never throws or panics on quota, security, or private-mode refusals (panic-hook safe).
pub(crate) fn local_set(key: &str, value: &str) -> bool {
    window()
        .and_then(|w| w.local_storage().ok())
        .flatten()
        .is_some_and(|storage| storage.set_item(key, value).is_ok())
}

/// Removes a single key from `localStorage`, returning `true` iff `remove_item` succeeded.
pub(crate) fn local_remove(key: &str) -> bool {
    window()
        .and_then(|w| w.local_storage().ok())
        .flatten()
        .is_some_and(|storage| storage.remove_item(key).is_ok())
}

/// Reads a single key from `sessionStorage`, returning `None` when storage is missing,
/// refused, or the key is unset.
pub(crate) fn session_get(key: &str) -> Option<String> {
    window()?
        .session_storage()
        .ok()??
        .get_item(key)
        .ok()
        .flatten()
}

/// Writes a single key to `sessionStorage`, returning `true` iff `set_item` succeeded.
/// Never throws or panics on quota, security, or private-mode refusals (panic-hook safe).
pub(crate) fn session_set(key: &str, value: &str) -> bool {
    window()
        .and_then(|w| w.session_storage().ok())
        .flatten()
        .is_some_and(|storage| storage.set_item(key, value).is_ok())
}

/// Removes a single key from `sessionStorage`, if it can.
pub(crate) fn session_remove(key: &str) {
    if let Some(storage) = window().and_then(|w| w.session_storage().ok()).flatten() {
        let _ = storage.remove_item(key);
    }
}

/// Tests whether `sessionStorage` is currently writable via a tiny probe write/remove (`L5`).
pub(crate) fn session_storage_writable() -> bool {
    const PROBE: &str = "mr._probe";
    let Some(storage) = window().and_then(|w| w.session_storage().ok()).flatten() else {
        return false;
    };
    if storage.set_item(PROBE, "1").is_err() {
        return false;
    }
    let _ = storage.remove_item(PROBE);
    true
}

/// The media query of a coarse primary pointer (phone / tablet touch screen).
pub(crate) fn coarse_query() -> Option<web_sys::MediaQueryList> {
    window()?.match_media("(pointer: coarse)").ok().flatten()
}

/// Whether the primary pointer is coarse.
pub(crate) fn coarse_pointer() -> bool {
    coarse_query().is_some_and(|query| query.matches())
}

/// The media query for `prefers-reduced-motion: reduce`.
pub(crate) fn reduced_motion_query() -> Option<web_sys::MediaQueryList> {
    window()?
        .match_media("(prefers-reduced-motion: reduce)")
        .ok()
        .flatten()
}

/// Whether the user prefers reduced motion in system/browser settings.
pub(crate) fn prefers_reduced_motion() -> bool {
    reduced_motion_query().is_some_and(|query| query.matches())
}

/// Whether the document is currently hidden (`document.hidden`).
pub(crate) fn document_hidden() -> bool {
    document().is_some_and(|doc| doc.hidden())
}

/// Whether the document currently has focus (`document.hasFocus()`).
pub(crate) fn has_document_focus() -> bool {
    document()
        .and_then(|doc| doc.has_focus().ok())
        .unwrap_or(true)
}

/// Whether this browser is desktop Safari (`safari && !ios`), used to scope Safari's
/// 50 ms post-`compositionend` Enter guard away from Chromium / Android Gboard.
pub(crate) fn is_desktop_safari() -> bool {
    let Some(win) = window() else {
        return false;
    };
    let nav = win.navigator();
    let ua = nav.user_agent().unwrap_or_default();
    crate::field::is_desktop_safari_ua(&ua, nav.max_touch_points())
}

/// Whether the browser runs on a Mac ([`crate::typing::is_mac_ua`]).
pub(crate) fn is_mac() -> bool {
    window().is_some_and(|window| {
        let nav = window.navigator();
        let agent = nav.user_agent().unwrap_or_default();
        crate::typing::is_mac_ua(&agent, nav.max_touch_points())
    })
}

/// Positions the invisible phone text-field overlay (`#field.mr-field-overlay`) over the
/// focused text's grid cells using CSSOM custom properties scoped to `#field` (avoiding
/// inherited custom-property invalidation across `#term_ratzilla_grid`).
pub(crate) fn apply_field_rect(left: f64, top: f64, width: f64, height: f64) {
    let Some(field) = element("field").and_then(|element| element.dyn_into::<HtmlElement>().ok())
    else {
        return;
    };
    let style = field.style();
    let _ = style.set_property("--mr-field-left", &format!("{left:.2}px"));
    let _ = style.set_property("--mr-field-top", &format!("{top:.2}px"));
    let _ = style.set_property("--mr-field-width", &format!("{width:.2}px"));
    let _ = style.set_property("--mr-field-height", &format!("{height:.2}px"));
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

/// What [`crate::viewport::KeyboardTracker`] needs to know about the page as it is now.
pub(crate) fn keyboard_sample(metrics: VisualViewportMetrics) -> KeyboardSample {
    let screen = window()
        .and_then(|window| window.screen().ok())
        .and_then(|screen| Some((screen.width().ok()?, screen.height().ok()?)));
    KeyboardSample {
        layout_h: layout_viewport_height(),
        metrics,
        text_focused: text_control_focused(),
        screen: screen.map(|(width, height)| (f64::from(width), f64::from(height))),
        scroll_y: window()
            .and_then(|window| window.scroll_y().ok())
            .unwrap_or(0.0),
    }
}

/// Scrolls the page back to its start if the browser moved it, without firing `resize`.
pub(crate) fn reset_page_scroll() {
    let Some(window) = window() else {
        return;
    };
    let x = window.scroll_x().unwrap_or(0.0);
    let y = window.scroll_y().unwrap_or(0.0);
    if x != 0.0 || y != 0.0 {
        window.scroll_to_with_x_and_y(0.0, 0.0);
    }
}

/// Whether the focused element is one that brings up the on-screen keyboard. The field of a
/// computer ([`crate::typing`]) is none: it has the focus nearly always.
fn text_control_focused() -> bool {
    let Some(active) = document().and_then(|document| document.active_element()) else {
        return false;
    };
    let on_a_computer = |field: Element| field.class_list().contains(DESKTOP_FIELD);
    if active.parent_element().is_some_and(on_a_computer) {
        return false;
    }
    if let Some(input) = active.dyn_ref::<HtmlInputElement>() {
        return matches!(
            input.type_().as_str(),
            "text" | "password" | "search" | "email" | "url" | "tel" | "number"
        );
    }
    active.tag_name().eq_ignore_ascii_case("textarea")
}

/// Layout viewport height in CSS pixels (stays at full height where the soft keyboard
/// shrinks only `visualViewport.height`, as in iOS Safari).
fn layout_viewport_height() -> f64 {
    let doc_h = document()
        .and_then(|d| d.document_element())
        .map(|el| f64::from(el.client_height()))
        .unwrap_or(0.0);
    if doc_h.is_finite() && doc_h > 0.0 {
        return doc_h;
    }
    window()
        .and_then(|w| w.inner_height().ok())
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0)
}

/// Toggles `body.mr-kbd-open` so `padding-bottom` drops while the soft keyboard covers
/// the bottom safe-area inset.
pub(crate) fn set_kbd_open(open: bool) {
    let Some(body) = document().and_then(|d| d.body()) else {
        return;
    };
    let classes = body.class_list();
    let _ = if open {
        classes.add_1("mr-kbd-open")
    } else {
        classes.remove_1("mr-kbd-open")
    };
}

/// Applies the hover cursor CSS class for `#term` (fine pointer only).
pub(crate) fn set_term_cursor(hint: CursorHint) {
    let Some(term) = element("term") else {
        return;
    };
    let classes = term.class_list();
    let _ = classes.remove_3(
        "mr-cursor-pointer",
        "mr-cursor-text",
        "mr-cursor-col-resize",
    );
    match hint {
        CursorHint::Default => {}
        CursorHint::Pointer => {
            let _ = classes.add_1("mr-cursor-pointer");
        }
        CursorHint::Text => {
            let _ = classes.add_1("mr-cursor-text");
        }
        CursorHint::ColResize => {
            let _ = classes.add_1("mr-cursor-col-resize");
        }
    }
}

/// Pins `body` to the visual viewport via CSS custom properties on `:root`, or removes
/// them while pinch-zoomed so `body` keeps its full layout size
/// (docs/developers/WEB-PHASE-2.md §3).
pub(crate) fn apply_viewport_pin(pin: Option<ViewportPin>) {
    set_page_zoomed(is_page_zoomed());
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

/// Applies the active theme's palette colours to `:root` (`--mr-*`, `color-scheme`) and
/// `<meta name="theme-color">`, removing any slot left as `Color::Reset` so CSS defaults
/// take over.
pub(crate) fn apply_page_colors(colors: PageColors) {
    if let Some(root) = document()
        .and_then(|document| document.document_element())
        .and_then(|element| element.dyn_into::<HtmlElement>().ok())
    {
        let style = root.style();
        for (name, color) in page::color_properties(colors) {
            match color {
                Some(color) => {
                    let _ = style.set_property(name, &color);
                }
                None => {
                    let _ = style.remove_property(name);
                }
            }
        }
        match colors.is_light() {
            Some(true) => {
                let _ = style.set_property("color-scheme", "light");
            }
            Some(false) => {
                let _ = style.set_property("color-scheme", "dark");
            }
            None => {
                let _ = style.remove_property("color-scheme");
            }
        }
    }
    let meta_rgb = colors.bg.or(colors.surface);
    for (id, fallback) in [
        ("theme-color-dark", "#16161d"),
        ("theme-color-light", "#f4f1ea"),
    ] {
        if let Some(meta) = element(id) {
            let value = match meta_rgb {
                Some(rgb) => page::css_color(rgb),
                None => fallback.to_owned(),
            };
            let _ = meta.set_attribute("content", &value);
        }
    }
}

/// Measures fallback emoji glyphs (`😀` and `🖼`) once against two terminal cells
/// (`2 * cell_w × cell_h`) using a hidden CSS-classed probe inside `#term` (no inline
/// styles) and publishes `--mr-cell-w`, `--mr-cell-h`, and `--mr-wide-scale` on `:root`.
pub(crate) fn sync_grid_metrics(cell_w: f32, cell_h: f32) {
    if !(cell_w.is_finite() && cell_h.is_finite() && cell_w > 0.0 && cell_h > 0.0) {
        return;
    }
    let scale = measure_wide_scale(cell_w, cell_h);
    if let Some(root) = document()
        .and_then(|document| document.document_element())
        .and_then(|element| element.dyn_into::<HtmlElement>().ok())
    {
        let style = root.style();
        let _ = style.set_property("--mr-cell-w", &format!("{cell_w}px"));
        let _ = style.set_property("--mr-cell-h", &format!("{cell_h}px"));
        let _ = style.set_property("--mr-wide-scale", &format!("{scale:.4}"));
    }
}

/// Current `window.devicePixelRatio`, defaulting to `1.0` if missing or non-positive.
pub(crate) fn device_pixel_ratio() -> f64 {
    window()
        .map(|w| w.device_pixel_ratio())
        .filter(|dpr| dpr.is_finite() && *dpr > 0.0)
        .unwrap_or(1.0)
}

/// Current `#term` bounding rect `(left, top, width, height)` in CSS pixels, when valid.
pub(crate) fn term_rect() -> Option<(f64, f64, f64, f64)> {
    let term = element("term")?;
    let rect = term.get_bounding_client_rect();
    let (left, top, w, h) = (rect.left(), rect.top(), rect.width(), rect.height());
    (left.is_finite() && top.is_finite() && w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0)
        .then_some((left, top, w, h))
}

/// Current `#term` (or window inner) CSS pixel size `(width, height)`.
pub(crate) fn viewport_css_px() -> (f64, f64) {
    if let Some((_, _, w, h)) = term_rect() {
        return (w, h);
    }
    if let Some(win) = window() {
        let w = win
            .inner_width()
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let h = win
            .inner_height()
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
            return (w, h);
        }
    }
    (800.0, 600.0)
}

/// Toggles the `.mr-viewer-open` class on `#term` so browser pinch-zoom stays enabled
/// on the picture viewer while `#term` uses `touch-action: none` over the chat.
pub(crate) fn set_viewer_open(open: bool) {
    let Some(term) = element("term") else {
        return;
    };
    let classes = term.class_list();
    if open {
        let _ = classes.add_1("mr-viewer-open");
    } else {
        let _ = classes.remove_1("mr-viewer-open");
    }
}

/// Whether the browser's visual viewport is currently pinch-zoomed in past `1.0`.
pub(crate) fn is_page_zoomed() -> bool {
    window()
        .and_then(|w| w.visual_viewport())
        .is_some_and(|vv| {
            let scale = vv.scale();
            scale.is_finite() && scale > 1.0 + viewport::ZOOM_EPSILON
        })
}

/// Toggles the `.mr-page-zoomed` class on `#term` so closing the viewer while zoomed
/// keeps native `touch-action: pinch-zoom` active until the user zooms back out.
pub(crate) fn set_page_zoomed(zoomed: bool) {
    let Some(term) = element("term") else {
        return;
    };
    let classes = term.class_list();
    if zoomed {
        let _ = classes.add_1("mr-page-zoomed");
    } else {
        let _ = classes.remove_1("mr-page-zoomed");
    }
}

/// Sets `--mr-font-size`, `--mr-field-font-size`, `--mr-field-scale`, and
/// `--mr-field-inv-scale` on `:root` (`10px`..`24px`) so ratzilla measures and draws the
/// grid at `px` while `#field.mr-field-overlay` keeps computed `font-size >= 16px`.
pub(crate) fn apply_text_size(px: u8) {
    let (field_font_px, scale, inv_scale) = crate::field::overlay_field_scale(px);
    if let Some(root) = document()
        .and_then(|document| document.document_element())
        .and_then(|element| element.dyn_into::<HtmlElement>().ok())
    {
        let style = root.style();
        let _ = style.set_property("--mr-font-size", &format!("{px}px"));
        let _ = style.set_property("--mr-field-font-size", &format!("{field_font_px}px"));
        let _ = style.set_property("--mr-field-scale", &format!("{scale:.6}"));
        let _ = style.set_property("--mr-field-inv-scale", &format!("{inv_scale:.6}"));
    }
}

/// Media query watching for a change away from `dpr` (e.g. moving a window between
/// monitors or changing browser zoom without resizing the viewport).
pub(crate) fn resolution_query(dpr: f64) -> Option<web_sys::MediaQueryList> {
    window()?
        .match_media(&format!("(resolution: {dpr}dppx)"))
        .ok()
        .flatten()
}

fn measure_wide_scale(cell_w: f32, cell_h: f32) -> f32 {
    let (Some(document), Some(term)) = (document(), element("term")) else {
        return 1.0;
    };
    let Ok(pre) = document.create_element("pre") else {
        return 1.0;
    };
    let _ = pre.class_list().add_1("mr-probe");
    let mut max_w = 0.0f32;
    let mut max_h = 0.0f32;
    let mut spans = Vec::with_capacity(2);
    for sample in ["😀", "🖼"] {
        if let Ok(span) = document.create_element("span") {
            span.set_text_content(Some(sample));
            let _ = pre.append_child(&span);
            spans.push(span);
        }
    }
    if term.append_child(&pre).is_ok() {
        for span in &spans {
            let rect = span.get_bounding_client_rect();
            max_w = max_w.max(rect.width() as f32);
            max_h = max_h.max(rect.height() as f32);
        }
        let _ = term.remove_child(&pre);
    }
    viewport::wide_glyph_scale(cell_w, cell_h, max_w, max_h)
}

/// Marks the active cursor cell in ratzilla's DOM grid with the `mr-cursor` CSS class
/// (and removes it from the previous cell). Uses a class rather than inline styles so it
/// stays CSP-clean and follows the active theme (`--mr-fg` / `--mr-bg`).
pub(crate) fn sync_grid_cursor(prev: &mut Option<Element>, next: Option<&HtmlElement>) {
    let next_el: Option<&Element> = next.map(AsRef::as_ref);
    if prev.as_ref() == next_el {
        return;
    }
    if let Some(old) = prev.take() {
        let _ = old.class_list().remove_1("mr-cursor");
    }
    if let Some(el) = next_el {
        let _ = el.class_list().add_1("mr-cursor");
        *prev = Some(el.clone());
    }
}

/// Dispatches a `resize` event on `window` so ratzilla's `DomBackend` re-measures
/// `#term` (docs/developers/WEB-PHASE-2.md §3).
pub(crate) fn dispatch_resize() {
    if let Some(window) = window()
        && let Ok(resize) = Event::new("resize")
    {
        let _ = window.dispatch_event(&resize);
    }
}

/// The bundled font, as style.css names it, in the size the grid is drawn in.
const FONTS: [&str; 2] = ["15px MatrixRatMono", "bold 15px MatrixRatMono"];

/// Starts loading the bundled font (regular and bold) eagerly so downloads and decoding
/// overlap with Web Lock acquisition before ratzilla measures the cell grid.
pub(crate) fn start_font_loads() -> Option<Promise> {
    let document = document()?;
    // Every browser that runs the module has `document.fonts`; still, a missing one
    // must not stop the start.
    if !Reflect::has(&document, &JsValue::from_str("fonts")).unwrap_or(false) {
        return None;
    }
    let fonts = document.fonts();
    let loads: Array = FONTS.iter().map(|font| fonts.load(font)).collect();
    Some(Promise::all(&loads))
}

/// Waits until the bundled font loads started by [`start_font_loads`] settle, so that
/// ratzilla measures a cell of the bundled font, not of a fallback font (the grid would
/// be off). Done also when a face fails to load: the grid is then measured in the
/// fallback, as it is drawn.
pub(crate) async fn wait_font_loads(pending: Option<Promise>) {
    if let Some(all) = pending {
        let _ = JsFuture::from(all).await;
    }
}

/// Opens a link in a new tab, inside the user's gesture (the click or key that asked):
/// only `https:`, `http:` and `mailto:`. Whether it was: a link refused is for the app
/// to say (`App::on_open_refused`).
pub(crate) fn open(url: &str) -> bool {
    if !page::openable(url) {
        log_kind("a link that cannot be opened here was not opened");
        return false;
    }
    if let Some(window) = window() {
        let _ = window.open_with_url_and_target_and_features(url, "_blank", "noopener,noreferrer");
    }
    true
}

/// The page goes to `url` (a login by the browser: the account service), as a link
/// followed would: Back comes back here. Only `https:` ([`page::navigable`]).
pub(crate) fn navigate(url: &str) {
    if !page::navigable(url) {
        log_kind("the page was not sent to an address that is not https");
        return;
    }
    if let Some(window) = window()
        && window.location().assign(url).is_err()
    {
        log_kind("the page could not go to the login page");
    }
}

/// Loads the page anew (after a logout: its start deletes the stores).
pub(crate) fn reload() {
    if let Some(window) = window() {
        let _ = window.location().reload();
    }
}

/// Takes the query (an account service's answer) out of the address bar and the
/// history, without loading the page again: the address keeps only its path.
pub(crate) fn clean_address() {
    let Some(window) = window() else {
        return;
    };
    let path = window
        .location()
        .pathname()
        .unwrap_or_else(|_| "/".to_owned());
    let cleaned = window
        .history()
        .and_then(|history| history.replace_state_with_url(&JsValue::NULL, "", Some(&path)));
    if cleaned.is_err() {
        log_kind("the address could not be cleaned");
    }
}

/// The address's fragment (`location.hash`, with its `#`), empty where there is none.
pub(crate) fn hash() -> String {
    window()
        .and_then(|window| window.location().hash().ok())
        .unwrap_or_default()
}

/// Takes the fragment out of the address bar and the history, without loading the page
/// again: the path and the query stay.
pub(crate) fn clean_hash() {
    let Some(window) = window() else {
        return;
    };
    let location = window.location();
    let path = location.pathname().unwrap_or_else(|_| "/".to_owned());
    let query = location.search().unwrap_or_default();
    let cleaned = window.history().and_then(|history| {
        history.replace_state_with_url(&JsValue::NULL, "", Some(&format!("{path}{query}")))
    });
    if cleaned.is_err() {
        log_kind("the address could not be cleaned");
    }
}

/// Whether `window.CloseWatcher` is available at runtime (Chrome 126+).
pub(crate) fn has_close_watcher() -> bool {
    window()
        .and_then(|w| Reflect::get(&w, &JsValue::from_str("CloseWatcher")).ok())
        .is_some_and(|ctor| ctor.is_function())
}

/// Active `window.CloseWatcher` instance and its `"close"` event listener.
/// Dropping removes the listener and calls `destroy()` (never `close()`, which emits
/// `"close"`).
pub(crate) struct ActiveCloseWatcher {
    watcher: Object,
    target: EventTarget,
    on_close: Closure<dyn FnMut(Event)>,
}

impl ActiveCloseWatcher {
    /// Constructs `new window.CloseWatcher()` via `Reflect::construct` and listens for
    /// `"close"`. Returns `None` if unsupported, construction throws, or listening fails.
    pub(crate) fn create(mut on_close: impl FnMut() + 'static) -> Option<Self> {
        let window = window()?;
        let ctor = Reflect::get(&window, &JsValue::from_str("CloseWatcher"))
            .ok()?
            .dyn_into::<Function>()
            .ok()?;
        let instance = Reflect::construct(&ctor, &Array::new()).ok()?;
        let watcher: Object = instance.dyn_into().ok()?;
        let target: EventTarget = watcher.clone().dyn_into().ok()?;
        let closure = Closure::<dyn FnMut(Event)>::new(move |_| on_close());
        if target
            .add_event_listener_with_callback("close", closure.as_ref().unchecked_ref())
            .is_err()
        {
            Self::call_destroy(&watcher);
            return None;
        }
        Some(Self {
            watcher,
            target,
            on_close: closure,
        })
    }

    fn call_destroy(watcher: &Object) {
        if let Ok(destroy) = Reflect::get(watcher, &JsValue::from_str("destroy"))
            && let Ok(func) = destroy.dyn_into::<Function>()
        {
            let _ = func.call0(watcher);
        }
    }
}

impl Drop for ActiveCloseWatcher {
    fn drop(&mut self) {
        let _ = self
            .target
            .remove_event_listener_with_callback("close", self.on_close.as_ref().unchecked_ref());
        Self::call_destroy(&self.watcher);
    }
}

const OVERLAY_HISTORY_KEY: &str = "mrOverlay";

fn is_overlay_history_state(state: &JsValue) -> bool {
    if !state.is_object() || state.is_null() {
        return false;
    }
    Reflect::get(state, &JsValue::from_str(OVERLAY_HISTORY_KEY))
        .ok()
        .and_then(|v| v.as_f64())
        == Some(1.0)
}

/// Whether a `popstate` event's `state` carries the overlay history sentinel marker.
pub(crate) fn is_overlay_history_event(event: &Event) -> bool {
    let Ok(state) = Reflect::get(event, &JsValue::from_str("state")) else {
        return false;
    };
    is_overlay_history_state(&state)
}

/// Scrubs a stale `{ mrOverlay: 1 }` left in `history.state` if the page was reloaded
/// while an overlay was open, so a later Back press never lands on a sentinel state and
/// gets ignored.
pub(crate) fn clear_stale_overlay_history_sentinel() {
    let Some(history) = window().and_then(|w| w.history().ok()) else {
        return;
    };
    if history
        .state()
        .is_ok_and(|state| is_overlay_history_state(&state))
    {
        let _ = history.replace_state_with_url(&JsValue::NULL, "", None);
    }
}

/// Pushes the single overlay history sentinel (`{ mrOverlay: 1 }`) without changing the
/// URL. Returns `false` if `window.history` is unavailable or `pushState` throws.
pub(crate) fn push_overlay_history_sentinel() -> bool {
    let Some(history) = window().and_then(|w| w.history().ok()) else {
        return false;
    };
    let state = Object::new();
    if Reflect::set(
        &state,
        &JsValue::from_str(OVERLAY_HISTORY_KEY),
        &JsValue::from_f64(1.0),
    )
    .is_err()
    {
        return false;
    }
    history.push_state_with_url(&state, "", None).is_ok()
}

/// Pops the overlay history sentinel (`history.back()`). Returns `false` if
/// `window.history` is unavailable or `back()` throws.
pub(crate) fn pop_overlay_history_sentinel() -> bool {
    let Some(history) = window().and_then(|w| w.history().ok()) else {
        return false;
    };
    history.back().is_ok()
}

/// Asks the browser to keep the page's storage (the session, the stores) when it runs
/// short of space: `navigator.storage.persist()`, unless it is kept already. Browsers
/// decide themselves (Firefox may ask the user); the answer is only logged.
pub(crate) async fn keep_storage() {
    let Some(storage) = window().map(|window| window.navigator().storage()) else {
        return;
    };
    let kept = |promise: Result<Promise, JsValue>| async move {
        match promise {
            Ok(promise) => JsFuture::from(promise)
                .await
                .ok()
                .and_then(|kept| kept.as_bool()),
            Err(_) => None,
        }
    };
    if kept(storage.persisted()).await == Some(true) {
        return;
    }
    match kept(storage.persist()).await {
        Some(true) => log_kind("the browser keeps this page's storage"),
        Some(false) => log_kind("the browser may clear this page's storage when short of space"),
        None => log_kind("the browser was not asked to keep this page's storage"),
    }
}

/// What the browser says the origin's storage takes and may take
/// (`navigator.storage.estimate()`, for the doctor): bytes, or `None` where the browser has
/// no such call, refuses it, or says neither number.
pub(crate) async fn storage_estimate() -> Option<StorageEstimate> {
    // Beyond this a number of bytes is no longer exact in a `f64`.
    const EXACT: f64 = 9_007_199_254_740_991.0;
    let promise = window()?.navigator().storage().estimate().ok()?;
    let value = JsFuture::from(promise).await.ok()?;
    if !value.is_object() {
        return None;
    }
    let estimate: web_sys::StorageEstimate = value.unchecked_into();
    let bytes = |number: Option<f64>| {
        number
            .filter(|n| n.is_finite() && (0.0..=EXACT).contains(n))
            .map(|n| n as u64)
    };
    let (usage, quota) = (bytes(estimate.get_usage()), bytes(estimate.get_quota()));
    (usage.is_some() || quota.is_some()).then_some(StorageEstimate { usage, quota })
}

/// Asks for this window to come to the front (a notification was clicked). Browsers
/// mostly ignore it.
pub(crate) fn raise() {
    if let Some(window) = window() {
        let _ = window.focus();
    }
}

/// `Notification` and its `requestPermission`, where the browser has them (iOS has them
/// only for the app on the home screen).
fn notification_api() -> Option<(JsValue, Function)> {
    let window = window()?;
    let notification = Reflect::get(&window, &JsValue::from_str("Notification"))
        .ok()
        .filter(|notification| notification.is_function())?;
    let request = Reflect::get(&notification, &JsValue::from_str("requestPermission"))
        .ok()?
        .dyn_into::<Function>()
        .ok()?;
    Some((notification, request))
}

/// What the browser says about notifications now (`Notification.permission`), without
/// asking; `Unavailable` where it has none.
pub(crate) fn notification_permission() -> NotificationPermission {
    let Some((notification, _)) = notification_api() else {
        return NotificationPermission::Unavailable;
    };
    let answer = Reflect::get(&notification, &JsValue::from_str("permission"))
        .ok()
        .and_then(|permission| permission.as_string());
    page::notification_permission(answer.as_deref())
}

/// Asks the browser to allow notifications: `Notification.requestPermission()`, called
/// while the key or the tap that asked is still being handled, as browsers want. The
/// answer comes later, to `on_answer` (at once where the browser has no such call).
pub(crate) fn ask_notifications(on_answer: impl FnOnce(NotificationPermission) + 'static) {
    let Some((notification, request)) = notification_api() else {
        // iOS has them only for the app on the home screen.
        log_kind("no notifications here");
        on_answer(NotificationPermission::Unavailable);
        return;
    };
    match request.call0(&notification) {
        Ok(answer) => {
            // `resolve`, in case a browser gives no promise back.
            let answer = Promise::resolve(&answer);
            wasm_bindgen_futures::spawn_local(async move {
                match JsFuture::from(answer).await {
                    Ok(answer) => {
                        let permission =
                            page::notification_permission(answer.as_string().as_deref());
                        if permission != NotificationPermission::Granted {
                            log_kind("notifications were not allowed");
                        }
                        on_answer(permission);
                    }
                    Err(_) => {
                        log_kind("the browser refused to ask about notifications");
                        on_answer(notification_permission());
                    }
                }
            });
        }
        Err(_) => {
            log_kind("the browser refused to ask about notifications");
            on_answer(notification_permission());
        }
    }
}

/// Puts `text` on the clipboard, inside the user's gesture. Plain http has no clipboard
/// (`navigator.clipboard` is missing) and the browser may refuse: then `on_failed`, for
/// the app to say so.
pub(crate) fn copy(text: &str, on_failed: impl FnOnce() + 'static) {
    let Some(window) = window() else {
        on_failed();
        return;
    };
    let navigator = window.navigator();
    let clipboard = Reflect::get(&navigator, &JsValue::from_str("clipboard"))
        .ok()
        .filter(|clipboard| clipboard.is_object());
    let write = clipboard.as_ref().and_then(|clipboard| {
        Reflect::get(clipboard, &JsValue::from_str("writeText"))
            .ok()?
            .dyn_into::<Function>()
            .ok()
    });
    let (Some(clipboard), Some(write)) = (clipboard, write) else {
        log_kind("no clipboard here");
        on_failed();
        return;
    };
    match write.call1(&clipboard, &JsValue::from_str(text)) {
        Ok(promise) => {
            // `resolve`, in case a browser gives no promise back.
            let promise = Promise::resolve(&promise);
            wasm_bindgen_futures::spawn_local(async move {
                if JsFuture::from(promise).await.is_err() {
                    log_kind("the browser refused to copy");
                    on_failed();
                }
            });
        }
        Err(_) => {
            log_kind("the browser refused to copy");
            on_failed();
        }
    }
}

/// How long `read_clipboard` waits for window focus to return after a browser clipboard
/// permission prompt interrupted the initial `readText()` call.
const CLIPBOARD_FOCUS_WAIT: Duration = Duration::from_secs(3);

fn document_focused(document: &Document) -> bool {
    !document.hidden() && document.has_focus().unwrap_or(false)
}

fn is_not_allowed_error(err: &JsValue) -> bool {
    Reflect::get(err, &JsValue::from_str("name"))
        .ok()
        .and_then(|name| name.as_string())
        .is_some_and(|name| name == "NotAllowedError")
}

/// Queries `navigator.permissions.query({ name: "clipboard-read" })`, returning
/// `"granted"`, `"denied"`, `"prompt"`, or `None` when unsupported/rejected.
async fn clipboard_read_permission(navigator: &web_sys::Navigator) -> Option<String> {
    let permissions = Reflect::get(navigator, &JsValue::from_str("permissions"))
        .ok()
        .filter(|p| p.is_object())?;
    let query = Reflect::get(&permissions, &JsValue::from_str("query"))
        .ok()?
        .dyn_into::<Function>()
        .ok()?;
    let desc = Object::new();
    let _ = Reflect::set(
        &desc,
        &JsValue::from_str("name"),
        &JsValue::from_str("clipboard-read"),
    );
    let promise = Promise::resolve(&query.call1(&permissions, &desc).ok()?);
    let status = JsFuture::from(promise).await.ok()?;
    Reflect::get(&status, &JsValue::from_str("state"))
        .ok()?
        .as_string()
}

/// Waits until `document` is visible and focused (or `timeout` elapses), cleaning up its
/// listeners before returning.
async fn wait_for_document_focus(window: &Window, document: &Document, timeout: Duration) -> bool {
    if document_focused(document) {
        return true;
    }
    let mut resolve = None;
    let promise = Promise::new(&mut |done, _| resolve = Some(done));
    let Some(resolve) = resolve else {
        return false;
    };
    let settled = Rc::new(Cell::new(false));
    let finish = {
        let settled = settled.clone();
        let resolve = resolve.clone();
        move |ok: bool| {
            if !settled.replace(true) {
                let _ = resolve.call1(&JsValue::NULL, &JsValue::from_bool(ok));
            }
        }
    };
    let on_focus = {
        let doc = document.clone();
        let finish = finish.clone();
        Closure::<dyn FnMut(Event)>::new(move |_| {
            if document_focused(&doc) {
                finish(true);
            }
        })
    };
    let on_vis = {
        let doc = document.clone();
        let finish = finish.clone();
        Closure::<dyn FnMut(Event)>::new(move |_| {
            if document_focused(&doc) {
                finish(true);
            }
        })
    };
    let _ = window.add_event_listener_with_callback("focus", on_focus.as_ref().unchecked_ref());
    let _ = document
        .add_event_listener_with_callback("visibilitychange", on_vis.as_ref().unchecked_ref());
    if document_focused(document) {
        finish(true);
    } else {
        let deadline = Instant::now() + timeout;
        let finish_timeout = finish.clone();
        wasm_bindgen_futures::spawn_local(async move {
            sleep_until(deadline).await;
            finish_timeout(false);
        });
    }
    let result = JsFuture::from(promise)
        .await
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let _ = window.remove_event_listener_with_callback("focus", on_focus.as_ref().unchecked_ref());
    let _ = document
        .remove_event_listener_with_callback("visibilitychange", on_vis.as_ref().unchecked_ref());
    result || document_focused(document)
}

/// Reads plain text from the browser clipboard (`navigator.clipboard.readText()`) inside
/// a user tap gesture (the key bar's Paste key and the composer context menu's "Paste").
///
/// On Android Chrome, the first-time clipboard permission dialog blurs the page while
/// waiting for the user to tap Allow, and Blink can reject the initial `readText()` with
/// `NotAllowedError` ("Document is not focused") right before OS window focus finishes
/// returning. When a blur or visibility drop occurred during the call and permission is
/// not `"denied"` or `"prompt"`, wait briefly for focus to return and retry once so the
/// text lands on that first tap.
pub(crate) fn read_clipboard(
    on_text: impl FnOnce(String) + 'static,
    on_failed: impl FnOnce() + 'static,
) {
    let Some(window) = window() else {
        on_failed();
        return;
    };
    let Some(document) = window.document() else {
        on_failed();
        return;
    };
    let navigator = window.navigator();
    let clipboard = Reflect::get(&navigator, &JsValue::from_str("clipboard"))
        .ok()
        .filter(|clipboard| clipboard.is_object());
    let read = clipboard.as_ref().and_then(|clipboard| {
        Reflect::get(clipboard, &JsValue::from_str("readText"))
            .ok()?
            .dyn_into::<Function>()
            .ok()
    });
    let (Some(clipboard), Some(read)) = (clipboard, read) else {
        log_kind("no clipboard read here");
        on_failed();
        return;
    };
    let lost_focus = Rc::new(Cell::new(!document_focused(&document)));
    let on_blur = {
        let lost_focus = lost_focus.clone();
        Closure::<dyn FnMut(Event)>::new(move |_| lost_focus.set(true))
    };
    let on_vis = {
        let lost_focus = lost_focus.clone();
        let doc = document.clone();
        Closure::<dyn FnMut(Event)>::new(move |_| {
            if !document_focused(&doc) {
                lost_focus.set(true);
            }
        })
    };
    let _ = window.add_event_listener_with_callback("blur", on_blur.as_ref().unchecked_ref());
    let _ = document
        .add_event_listener_with_callback("visibilitychange", on_vis.as_ref().unchecked_ref());
    match read.call0(&clipboard) {
        Ok(promise) => {
            let promise = Promise::resolve(&promise);
            wasm_bindgen_futures::spawn_local(async move {
                let first = JsFuture::from(promise).await;
                let _ = window
                    .remove_event_listener_with_callback("blur", on_blur.as_ref().unchecked_ref());
                let _ = document.remove_event_listener_with_callback(
                    "visibilitychange",
                    on_vis.as_ref().unchecked_ref(),
                );
                match first {
                    Ok(value) => {
                        if let Some(text) = value.as_string() {
                            on_text(text);
                        } else {
                            log_kind("the browser refused to paste");
                            on_failed();
                        }
                    }
                    Err(err) => {
                        let unfocused_now = !document_focused(&document);
                        if is_not_allowed_error(&err) {
                            let perm = clipboard_read_permission(&navigator).await;
                            let should_retry = match perm.as_deref() {
                                Some("granted") => {
                                    if !document_focused(&document) {
                                        wait_for_document_focus(
                                            &window,
                                            &document,
                                            CLIPBOARD_FOCUS_WAIT,
                                        )
                                        .await
                                    } else {
                                        // Allow OS window focus to settle on the renderer thread.
                                        sleep_until(Instant::now() + Duration::from_millis(50))
                                            .await;
                                        document_focused(&document)
                                    }
                                }
                                Some("denied" | "prompt") => false,
                                _ => {
                                    (lost_focus.get() || unfocused_now)
                                        && wait_for_document_focus(
                                            &window,
                                            &document,
                                            CLIPBOARD_FOCUS_WAIT,
                                        )
                                        .await
                                }
                            };
                            if should_retry
                                && let Ok(retry_promise) = read.call0(&clipboard)
                                && let Ok(value) =
                                    JsFuture::from(Promise::resolve(&retry_promise)).await
                                && let Some(text) = value.as_string()
                            {
                                on_text(text);
                                return;
                            }
                        }
                        log_kind("the browser refused to paste");
                        on_failed();
                    }
                }
            });
        }
        Err(_) => {
            let _ = window
                .remove_event_listener_with_callback("blur", on_blur.as_ref().unchecked_ref());
            let _ = document.remove_event_listener_with_callback(
                "visibilitychange",
                on_vis.as_ref().unchecked_ref(),
            );
            log_kind("the browser refused to paste");
            on_failed();
        }
    }
}
