//! DOM layer for big emoji: a message of one to five emoji and nothing else.
//!
//! The grid's cells all have one size, so the engine leaves those of a big emoji blank and
//! says where it goes (`App::jumbo_placements()`); here each is one
//! `<span class="mr-jumbo">` over them, inside `#avatars`. Its text is set with
//! `textContent` only and comes from the engine's own table of emoji, never from the
//! message. It is placed like an avatar, by the custom properties `--mr-av-*`, which
//! `style.css` multiplies by `--mr-cell-w/h` (CSSOM only, no `style` attribute), and
//! clicks go through it to the grid. A frame like the last touches nothing.

use matrix_rat_engine::engine::JumboPlacement;
use wasm_bindgen::JsCast;
use web_sys::{Element, HtmlElement};

use crate::dom;

struct Slot {
    el: HtmlElement,
    /// What it shows; `None` while it is hidden.
    shown: Option<JumboPlacement>,
}

impl Slot {
    fn create(root: &Element) -> Option<Self> {
        let el: HtmlElement = dom::document()?
            .create_element("span")
            .ok()?
            .dyn_into()
            .ok()?;
        let _ = el.class_list().add_1("mr-jumbo");
        root.append_child(&el).ok()?;
        Some(Self { el, shown: None })
    }

    fn show(&mut self, next: &JumboPlacement) {
        let last = self.shown.as_ref();
        if last == Some(next) {
            return;
        }
        if last.is_none_or(|last| last.emoji != next.emoji) {
            self.el.set_text_content(Some(next.emoji));
        }
        let style = self.el.style();
        let set = |name: &str, value: u16, old: Option<u16>| {
            if old != Some(value) {
                let _ = style.set_property(name, &value.to_string());
            }
        };
        set("--mr-av-x", next.x, last.map(|last| last.x));
        set("--mr-av-y", next.y, last.map(|last| last.y));
        set("--mr-av-w", next.width, last.map(|last| last.width));
        set("--mr-av-h", next.height, last.map(|last| last.height));
        set("--mr-av-skip", next.skip, last.map(|last| last.skip));
        set(
            "--mr-av-total-h",
            next.total_rows,
            last.map(|last| last.total_rows),
        );
        if last.is_none() {
            let _ = self.el.remove_attribute("hidden");
        }
        self.shown = Some(next.clone());
    }

    /// Takes it off the page: also what it said, which was part of a message.
    fn hide(&mut self) {
        if self.shown.take().is_some() {
            let _ = self.el.set_attribute("hidden", "");
            self.el.set_text_content(None);
        }
    }
}

pub(crate) struct JumboLayer {
    root: Element,
    slots: Vec<Slot>,
}

impl JumboLayer {
    pub(crate) fn new() -> Result<Self, &'static str> {
        let root = dom::element("avatars").ok_or("the avatars element is missing")?;
        Ok(Self {
            root,
            slots: Vec::new(),
        })
    }

    /// Shows `places` and nothing else.
    pub(crate) fn sync(&mut self, places: &[JumboPlacement]) {
        while self.slots.len() < places.len() {
            let Some(slot) = Slot::create(&self.root) else {
                break;
            };
            self.slots.push(slot);
        }
        for (slot, place) in self.slots.iter_mut().zip(places) {
            slot.show(place);
        }
        for slot in self.slots.iter_mut().skip(places.len()) {
            slot.hide();
        }
    }

    /// Takes them all off the page (logout, stop).
    pub(crate) fn clear(&mut self) {
        for slot in self.slots.drain(..) {
            slot.el.remove();
        }
    }
}
