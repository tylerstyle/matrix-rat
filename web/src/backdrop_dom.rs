//! DOM layer for the browser's single-layer popup backdrop scrim (`#backdrop`).
//!
//! Instead of setting `Modifier::DIM` on thousands of `#term` cells whenever a popup or
//! Help opens/closes, the engine reports a small set of non-overlapping dimmed cell
//! rectangles (`App::backdrop_dim()`). This layer pools `<div class="mr-backdrop-rect">`
//! elements inside `#backdrop` (`opacity: 0.5`, opaque `var(--mr-bg)` fills) and places
//! them via CSSOM `style.setProperty` on `--mr-bd-x/y/w/h` custom properties multiplied
//! by `--mr-cell-w/h` in `style.css` (CSP-safe without `'unsafe-inline'`, matching
//! `avatars_dom`), performing zero DOM work on steady frames.

use matrix_rat_engine::engine::BackdropRect;
use wasm_bindgen::JsCast;
use web_sys::{Element, HtmlElement};

use crate::dom;

struct BackdropSlot {
    el: HtmlElement,
    rect: BackdropRect,
    hidden: bool,
}

impl BackdropSlot {
    fn create(root: &Element, rect: BackdropRect) -> Option<Self> {
        let doc = dom::document()?;
        let el = doc
            .create_element("div")
            .ok()?
            .dyn_into::<HtmlElement>()
            .ok()?;
        let _ = el.class_list().add_1("mr-backdrop-rect");
        let style = el.style();
        let _ = style.set_property("--mr-bd-x", &rect.x.to_string());
        let _ = style.set_property("--mr-bd-y", &rect.y.to_string());
        let _ = style.set_property("--mr-bd-w", &rect.width.to_string());
        let _ = style.set_property("--mr-bd-h", &rect.height.to_string());
        root.append_child(&el).ok()?;
        Some(Self {
            el,
            rect,
            hidden: false,
        })
    }

    fn update(&mut self, next: BackdropRect) {
        if self.rect != next {
            let style = self.el.style();
            if self.rect.x != next.x {
                let _ = style.set_property("--mr-bd-x", &next.x.to_string());
            }
            if self.rect.y != next.y {
                let _ = style.set_property("--mr-bd-y", &next.y.to_string());
            }
            if self.rect.width != next.width {
                let _ = style.set_property("--mr-bd-w", &next.width.to_string());
            }
            if self.rect.height != next.height {
                let _ = style.set_property("--mr-bd-h", &next.height.to_string());
            }
            self.rect = next;
        }
        if self.hidden {
            let _ = self.el.remove_attribute("hidden");
            self.hidden = false;
        }
    }

    fn hide(&mut self) {
        if !self.hidden {
            let _ = self.el.set_attribute("hidden", "");
            self.hidden = true;
        }
    }
}

pub(crate) struct BackdropLayer {
    root: Element,
    slots: Vec<BackdropSlot>,
    visible: bool,
    last: Vec<BackdropRect>,
}

impl BackdropLayer {
    pub(crate) fn new() -> Result<Self, &'static str> {
        let root = dom::element("backdrop").ok_or("the backdrop element is missing")?;
        let _ = root.set_attribute("hidden", "");
        Ok(Self {
            root,
            slots: Vec::new(),
            visible: false,
            last: Vec::new(),
        })
    }

    /// Mirrors `rects` into `#backdrop`. Steady frames with identical rectangles touch no
    /// DOM nodes at all.
    pub(crate) fn sync(&mut self, rects: &[BackdropRect]) {
        if self.last.as_slice() == rects {
            return;
        }
        self.last.clear();
        self.last.extend_from_slice(rects);
        if rects.is_empty() {
            if self.visible {
                let _ = self.root.set_attribute("hidden", "");
                self.visible = false;
            }
            return;
        }
        for (idx, &rect) in rects.iter().enumerate() {
            if let Some(slot) = self.slots.get_mut(idx) {
                slot.update(rect);
            } else if let Some(slot) = BackdropSlot::create(&self.root, rect) {
                self.slots.push(slot);
            }
        }
        for slot in self.slots.iter_mut().skip(rects.len()) {
            slot.hide();
        }
        if !self.visible {
            let _ = self.root.remove_attribute("hidden");
            self.visible = true;
        }
    }

    /// Hides `#backdrop` and forgets the last frame's rectangles (logout, stop).
    pub(crate) fn clear(&mut self) {
        self.last.clear();
        if self.visible {
            let _ = self.root.set_attribute("hidden", "");
            self.visible = false;
        }
    }
}
