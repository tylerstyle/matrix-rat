//! Adding a listener to something on the page. This is the only file that does it, so that one the
//! browser does not take is always said in the log (with the event's name, which is never private).
//!
//! [`on`] and its two kin are for listeners that stay as long as the page, [`Listener`] for one
//! that is taken off again. What the app listens to is in `crate::listen`, and for the windows over
//! the grid in `crate::emoji_dom` and `crate::video_dom`. `web/check/smoke/listeners.mjs` has the
//! list of all that are there from the start, in their order, and compares it with what the browser
//! is told.

use std::rc::Rc;

use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{AddEventListenerOptions, Event, EventTarget};

use crate::dom;

/// The browser did not take a listener; the log says so already. Whoever cannot do without it gives
/// up (`?`), the others go on.
pub(crate) struct NotAdded;

impl From<NotAdded> for &'static str {
    fn from(_: NotAdded) -> Self {
        "a listener could not be added"
    }
}

/// The browser's own call, with the options of a listener that needs some.
fn add(
    target: &EventTarget,
    kind: &'static str,
    closure: &JsValue,
    options: Option<&AddEventListenerOptions>,
) -> Result<(), NotAdded> {
    let callback = closure.unchecked_ref();
    #[expect(clippy::disallowed_methods, reason = "the one place for it")]
    let added = match options {
        None => target.add_event_listener_with_callback(kind, callback),
        Some(options) => target.add_event_listener_with_callback_and_add_event_listener_options(
            kind, callback, options,
        ),
    };
    added.map_err(|_| {
        dom::log_kind(&format!("a listener could not be added: {kind}"));
        NotAdded
    })
}

/// A handler that has `owner` and gets the event as what it is (`E`); one of another type is
/// nobody's. The listener keeps `owner`.
pub(crate) fn with<T: 'static, E: JsCast, H: Fn(&Rc<T>, &E) + 'static>(
    owner: &Rc<T>,
    handler: H,
) -> impl FnMut(Event) + use<T, E, H> {
    let owner = owner.clone();
    move |event| {
        if let Some(event) = event.dyn_ref::<E>() {
            handler(&owner, event);
        }
    }
}

/// Adds `handler` as the listener of `kind` on `target`, for the page's whole life.
pub(crate) fn on(
    target: &EventTarget,
    kind: &'static str,
    handler: impl FnMut(Event) + 'static,
) -> Result<(), NotAdded> {
    let closure = Closure::<dyn FnMut(Event)>::new(handler);
    add(target, kind, closure.as_ref(), None)?;
    closure.forget();
    Ok(())
}

/// As [`on`], for a listener that may call `preventDefault` on an event the browser
/// would otherwise take as passive (the wheel).
pub(crate) fn on_active(
    target: &EventTarget,
    kind: &'static str,
    handler: impl FnMut(Event) + 'static,
) -> Result<(), NotAdded> {
    let closure = Closure::<dyn FnMut(Event)>::new(handler);
    let options = AddEventListenerOptions::new();
    options.set_passive(false);
    add(target, kind, closure.as_ref(), Some(&options))?;
    closure.forget();
    Ok(())
}

/// As [`on`], for a listener that may set off its own event again before it returns (one that
/// moves the focus as the focus moves). The browser then calls it inside itself, which a closure
/// that may change what it holds (`FnMut`) does not allow.
pub(crate) fn on_nested(
    target: &EventTarget,
    kind: &'static str,
    handler: impl Fn(Event) + 'static,
) -> Result<(), NotAdded> {
    let closure = Closure::<dyn Fn(Event)>::new(handler);
    add(target, kind, closure.as_ref(), None)?;
    closure.forget();
    Ok(())
}

/// A listener that is there as long as this value: it is taken off when that is dropped, also on a
/// way out that nobody thought of.
pub(crate) struct Listener {
    target: EventTarget,
    kind: &'static str,
    closure: Closure<dyn FnMut(Event)>,
}

impl Listener {
    pub(crate) fn new(
        target: &EventTarget,
        kind: &'static str,
        handler: impl FnMut(Event) + 'static,
    ) -> Result<Self, NotAdded> {
        Self::with(target, kind, handler, None)
    }

    /// One for a single event: the browser takes it off itself after that.
    pub(crate) fn once(
        target: &EventTarget,
        kind: &'static str,
        handler: impl FnMut(Event) + 'static,
    ) -> Result<Self, NotAdded> {
        let options = AddEventListenerOptions::new();
        options.set_once(true);
        Self::with(target, kind, handler, Some(&options))
    }

    fn with(
        target: &EventTarget,
        kind: &'static str,
        handler: impl FnMut(Event) + 'static,
        options: Option<&AddEventListenerOptions>,
    ) -> Result<Self, NotAdded> {
        let closure = Closure::<dyn FnMut(Event)>::new(handler);
        add(target, kind, closure.as_ref(), options)?;
        Ok(Self {
            target: target.clone(),
            kind,
            closure,
        })
    }
}

impl Drop for Listener {
    /// Before the closure goes: called after that, it would throw.
    fn drop(&mut self) {
        let _ = self
            .target
            .remove_event_listener_with_callback(self.kind, self.closure.as_ref().unchecked_ref());
    }
}
