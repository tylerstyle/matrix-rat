//! What the windows that the page lays over the grid have in common (the emoji window and the
//! video player): a click beside the window closes it, and the keyboard goes back to where it was
//! before the window came.

use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::Rc;

use wasm_bindgen::{JsCast, JsValue};
use web_sys::{Document, Event, HtmlElement};

use crate::dom;
use crate::listener::on;

/// The element that covers the whole grid, with the window in its middle.
pub(crate) struct OverGrid {
    element: HtmlElement,
    /// True while a pointer press started directly on the element, beside the window, so a drag
    /// that began inside the window and ended beside it cannot close it.
    pressed_beside: Rc<Cell<bool>>,
    /// What had the focus before the window opened.
    prev_focus: RefCell<Option<HtmlElement>>,
}

impl Deref for OverGrid {
    type Target = HtmlElement;

    fn deref(&self) -> &HtmlElement {
        &self.element
    }
}

impl OverGrid {
    pub(crate) fn by_id(document: &Document, id: &str) -> Option<Self> {
        let element = document.get_element_by_id(id)?.dyn_into().ok()?;
        Some(Self {
            element,
            pressed_beside: Rc::default(),
            prev_focus: RefCell::new(None),
        })
    }

    /// Calls `close` for a click beside the window: one whose press was there too.
    pub(crate) fn on_click_beside(&self, close: impl Fn() + 'static) {
        let beside = {
            let element: JsValue = self.element.clone().into();
            move |event: &Event| {
                event
                    .target()
                    .is_some_and(|target| JsValue::from(target) == element)
            }
        };
        let _ = on(&self.element, "pointerdown", {
            let pressed = self.pressed_beside.clone();
            let beside = beside.clone();
            move |event| pressed.set(beside(&event))
        });
        let _ = on(&self.element, "pointercancel", {
            let pressed = self.pressed_beside.clone();
            move |_| pressed.set(false)
        });
        let _ = on(&self.element, "click", {
            let pressed = self.pressed_beside.clone();
            move |event| {
                if pressed.replace(false) && beside(&event) {
                    close();
                }
            }
        });
    }

    /// A press from before the window opened or closed has no click any more.
    pub(crate) fn forget_press(&self) {
        self.pressed_beside.set(false);
    }

    /// Keeps what has the focus now, unless something is kept already or it is in the window.
    pub(crate) fn capture_prev_focus(&self) {
        let mut slot = self.prev_focus.borrow_mut();
        if slot.is_some() {
            return;
        }
        let Some(active) = dom::document().and_then(|doc| doc.active_element()) else {
            return;
        };
        if self.contains(Some(active.as_ref())) {
            return;
        }
        if let Ok(html) = active.dyn_into::<HtmlElement>() {
            *slot = Some(html);
        }
    }

    pub(crate) fn blur_if_focused_inside(&self) {
        if let Some(active) = dom::document().and_then(|doc| doc.active_element())
            && self.contains(Some(active.as_ref()))
            && let Ok(html) = active.dyn_into::<HtmlElement>()
        {
            let _ = html.blur();
        }
    }

    pub(crate) fn restore_prev_focus(&self) {
        let prev = self.prev_focus.borrow_mut().take();
        self.blur_if_focused_inside();
        let Some(el) = prev else {
            return;
        };
        if !el.is_connected() || el.hidden() {
            return;
        }
        // Never pop the soft keyboard on phones/tablets just because a window closed.
        if dom::coarse_pointer()
            && matches!(
                el.id().as_str(),
                "field-text" | "field-line" | "field-secret"
            )
        {
            return;
        }
        let _ = el.focus();
    }

    /// Takes the focus out of the window without giving it back to anything.
    pub(crate) fn drop_focus(&self) {
        self.prev_focus.take();
        self.blur_if_focused_inside();
    }
}
