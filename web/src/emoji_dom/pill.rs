//! The pill of quick reactions over a message: a few emoji and one button for the whole window.

use matrix_rat_engine::engine::BrowserQuickReact;
use wasm_bindgen::JsCast;
use web_sys::HtmlButtonElement;

use super::EmojiOverlay;
use crate::dom;
use crate::emoji::{self, PillRenderKey};

impl EmojiOverlay {
    pub(super) fn sync_pill(
        &self,
        pill_state: Option<&BrowserQuickReact>,
        cell_size: (f32, f32),
        viewport_px: (f64, f64),
    ) {
        let Some(state) = pill_state else {
            if self.pill_open.replace(false) {
                self.pill.set_hidden(true);
                self.pill.set_text_content(Some(""));
                *self.last_pill_key.borrow_mut() = None;
                self.last_pill_pos.set(None);
                self.last_pill_size.set(None);
            }
            return;
        };
        let next_key = PillRenderKey {
            slots: state.slots.clone(),
            selected: state.selected,
            standalone: state.standalone,
            rect_cells: state.rect,
            viewport_i: (viewport_px.0.round() as i32, viewport_px.1.round() as i32),
            cell_i: (
                (cell_size.0 * 10.0).round() as i32,
                (cell_size.1 * 10.0).round() as i32,
            ),
        };
        if self.pill_open.get() && self.last_pill_key.borrow().as_ref() == Some(&next_key) {
            return;
        }
        let needs_rebuild = !self.pill_open.get()
            || self
                .last_pill_key
                .borrow()
                .as_ref()
                .is_none_or(|prev| prev.slots != next_key.slots);
        if needs_rebuild && let Some(doc) = dom::document() {
            self.pill.set_text_content(Some(""));
            for (idx, glyph) in state.slots.iter().enumerate() {
                if let Ok(btn) = doc
                    .create_element("button")
                    .and_then(|el| el.dyn_into::<HtmlButtonElement>().map_err(Into::into))
                {
                    let _ = btn.set_attribute("type", "button");
                    let _ = btn.set_attribute("data-qr-slot", &idx.to_string());
                    let _ = btn.set_attribute("aria-label", glyph);
                    let _ = btn.class_list().add_1("mr-qr-slot");
                    btn.set_text_content(Some(glyph));
                    let _ = self.pill.append_child(&btn);
                }
            }
            if let Ok(div) = doc.create_element("span") {
                let _ = div.class_list().add_1("mr-qr-div");
                let _ = div.set_attribute("aria-hidden", "true");
                let _ = self.pill.append_child(&div);
            }
            if let Ok(more) = doc
                .create_element("button")
                .and_then(|el| el.dyn_into::<HtmlButtonElement>().map_err(Into::into))
            {
                let _ = more.set_attribute("type", "button");
                let _ = more.set_attribute("data-qr-more", "1");
                let _ = more.set_attribute("aria-label", "More emoji");
                let _ = more.class_list().add_1("mr-qr-more");
                more.set_text_content(Some("+"));
                let _ = self.pill.append_child(&more);
            }
        }
        // Highlight selected slot/more button.
        let children = self.pill.children();
        for i in 0..children.length() {
            let Some(child) = children.item(i) else {
                continue;
            };
            if let Some(raw) = child.get_attribute("data-qr-slot")
                && let Ok(idx) = raw.parse::<usize>()
            {
                let _ = child
                    .class_list()
                    .toggle_with_force("selected", state.selected == Some(idx));
            } else if child.get_attribute("data-qr-more").is_some() {
                let _ = child
                    .class_list()
                    .toggle_with_force("selected", state.selected == Some(state.slots.len()));
            }
        }
        self.pill.set_hidden(false);
        let pill_size = if needs_rebuild || self.last_pill_size.get().is_none() {
            let pill_rect = self.pill.get_bounding_client_rect();
            let measured = (
                if pill_rect.width() > 0.0 {
                    pill_rect.width()
                } else {
                    f64::from(state.slots.len() as u16) * 38.0 + 48.0
                },
                if pill_rect.height() > 0.0 {
                    pill_rect.height()
                } else {
                    44.0
                },
            );
            self.last_pill_size.set(Some(measured));
            measured
        } else {
            self.last_pill_size
                .get()
                .unwrap_or((f64::from(state.slots.len() as u16) * 38.0 + 48.0, 44.0))
        };
        let (left, top) = emoji::clamp_pill_pos(state.rect, cell_size, viewport_px, pill_size);
        let pos_i = (left.round() as i32, top.round() as i32);
        if self.last_pill_pos.replace(Some(pos_i)) != Some(pos_i) {
            let style = self.pill.style();
            let _ = style.set_property("--mr-qr-left", &format!("{:.1}px", left));
            let _ = style.set_property("--mr-qr-top", &format!("{:.1}px", top));
        }
        self.pill_open.set(true);
        *self.last_pill_key.borrow_mut() = Some(next_key);
    }
}
