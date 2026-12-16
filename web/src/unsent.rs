//! What is being written in the composer, kept in the page's memory for the stopped
//! page (C3-6): a draft is stored only after a pause in typing, so a page that stops (a
//! panic, another tab taking over) may hold text the store has not got. The stopped page
//! never shows that text: a "Copy unsent draft" button puts it on the clipboard. It is
//! never stored and never logged.

use std::cell::RefCell;

use js_sys::{Function, Reflect};
use wasm_bindgen::{JsCast, JsValue};
use web_sys::HtmlElement;

use crate::dom;

thread_local! {
    static WRITTEN: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Keeps `text`, the composer's, as what is being written; copied only when it changed.
pub(crate) fn mirror(text: &str) {
    WRITTEN.with(|written| {
        if let Ok(mut written) = written.try_borrow_mut()
            && written.as_str() != text
        {
            written.clear();
            written.push_str(text);
        }
    });
}

/// On the stopped page: the button that copies what was being written, if there is
/// anything. Its click runs the browser's own `clipboard.writeText` with the text bound
/// to it, and no code of the module: after a panic the module runs no more.
pub(crate) fn offer() {
    let Some(button) = button() else {
        return;
    };
    let text = WRITTEN
        .with(|written| written.try_borrow().ok().map(|written| written.clone()))
        .unwrap_or_default();
    match (!text.trim().is_empty())
        .then(|| bound_copy(&text))
        .flatten()
    {
        Some(copy) => {
            button.set_onclick(Some(&copy));
            let _ = button.remove_attribute("hidden");
        }
        None => hide(),
    }
}

/// The button goes, with its copy of the text (any overlay but the stopped page's).
pub(crate) fn hide() {
    if let Some(button) = button() {
        button.set_onclick(None);
        let _ = button.set_attribute("hidden", "");
    }
}

fn button() -> Option<HtmlElement> {
    dom::element("overlay-draft")?
        .dyn_into::<HtmlElement>()
        .ok()
}

/// `navigator.clipboard.writeText` with `text` bound as its argument. None where the
/// page has no clipboard (plain http).
fn bound_copy(text: &str) -> Option<Function> {
    let navigator = dom::window()?.navigator();
    let clipboard = Reflect::get(&navigator, &JsValue::from_str("clipboard"))
        .ok()
        .filter(JsValue::is_object)?;
    let write = Reflect::get(&clipboard, &JsValue::from_str("writeText"))
        .ok()?
        .dyn_into::<Function>()
        .ok()?;
    let bound = write.bind1(&clipboard, &JsValue::from_str(text));
    Some(bound.unchecked_into::<Function>())
}
