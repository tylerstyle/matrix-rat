//! What is being written in the composer, kept in the page's memory for the stopped
//! page (C3-6): a draft is stored only after a pause in typing, so a page that stops (a
//! panic, another tab taking over) may hold text the store has not got. The stopped page
//! does not show that text: a "Copy unsent draft" button puts it on the clipboard, and
//! says "Copied"; only where the browser refuses the copy is it shown, selected, for the
//! user to copy by hand. It is never stored and never logged.
//!
//! The button's click is the page's own script (`tools/post_build.py`), not this module's:
//! after a panic the module runs no more. The module leaves the text on the button as a
//! property (`__mrDraft`), never as an attribute, where that script finds it.

use std::cell::RefCell;

use js_sys::Reflect;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{HtmlElement, HtmlTextAreaElement};

use crate::dom;

/// The property of the button that holds the text for the page's script.
const DRAFT: &str = "__mrDraft";
/// What the button says until it is used.
const LABEL: &str = "Copy unsent draft";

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
/// anything.
pub(crate) fn offer() {
    let Some(button) = button() else {
        return;
    };
    let text = WRITTEN
        .with(|written| written.try_borrow().ok().map(|written| written.clone()))
        .unwrap_or_default();
    if text.trim().is_empty() {
        hide();
        return;
    }
    hide_fallback();
    button.set_text_content(Some(LABEL));
    if Reflect::set(
        &button,
        &JsValue::from_str(DRAFT),
        &JsValue::from_str(&text),
    )
    .is_ok()
    {
        let _ = button.remove_attribute("hidden");
    }
}

/// The button goes, with its copy of the text, and the text shown where a copy was
/// refused (any overlay but the stopped page's).
pub(crate) fn hide() {
    if let Some(button) = button() {
        let target: &js_sys::Object = button.as_ref();
        let _ = Reflect::delete_property(target, &JsValue::from_str(DRAFT));
        button.set_text_content(Some(LABEL));
        let _ = button.set_attribute("hidden", "");
    }
    hide_fallback();
}

/// What a refused copy showed: the words, and the text, emptied.
fn hide_fallback() {
    if let Some(status) = dom::element("overlay-draft-status") {
        status.set_text_content(None);
        let _ = status.set_attribute("hidden", "");
    }
    if let Some(field) = dom::element("overlay-draft-text")
        .and_then(|field| field.dyn_into::<HtmlTextAreaElement>().ok())
    {
        field.set_value("");
        let _ = field.set_attribute("hidden", "");
    }
}

fn button() -> Option<HtmlElement> {
    dom::element("overlay-draft")?
        .dyn_into::<HtmlElement>()
        .ok()
}
