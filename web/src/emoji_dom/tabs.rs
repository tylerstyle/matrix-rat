//! The row of categories in the emoji window: building it, marking the one in sight, and going to
//! one.

use matrix_rat_engine::engine::EmojiCategory;
use wasm_bindgen::JsCast;
use web_sys::HtmlButtonElement;

use super::EmojiOverlay;
use crate::dom;

impl EmojiOverlay {
    pub(super) fn rebuild_tabs(
        &self,
        categories: &[EmojiCategory],
        active: EmojiCategory,
        is_searching: bool,
    ) {
        let Some(doc) = dom::document() else {
            return;
        };
        self.tabs.set_text_content(Some(""));
        for &cat in categories {
            let Ok(btn) = doc
                .create_element("button")
                .and_then(|el| el.dyn_into::<HtmlButtonElement>().map_err(Into::into))
            else {
                continue;
            };
            let is_active = !is_searching && cat == active;
            let _ = btn.set_attribute("type", "button");
            let _ = btn.set_attribute("role", "tab");
            let _ = btn.set_attribute("aria-label", cat.label());
            let _ = btn.set_attribute("aria-selected", if is_active { "true" } else { "false" });
            if let Some(all_idx) = EmojiCategory::ALL.iter().position(|&c| c == cat) {
                let _ = btn.set_attribute("data-cat-idx", &all_idx.to_string());
            }
            let _ = btn.class_list().add_1("mr-ep-tab");
            if is_active {
                let _ = btn.class_list().add_1("active");
            }
            btn.set_text_content(Some(cat.icon()));
            let _ = self.tabs.append_child(&btn);
        }
    }

    pub(super) fn apply_active_tab(&self, category: EmojiCategory) {
        self.last_category.set(Some(category));
        let target_idx = EmojiCategory::ALL
            .iter()
            .position(|&c| c == category)
            .map(|i| i.to_string());
        let children = self.tabs.children();
        for i in 0..children.length() {
            let Some(child) = children.item(i) else {
                continue;
            };
            let active = target_idx.as_deref() == child.get_attribute("data-cat-idx").as_deref();
            let _ = child.class_list().toggle_with_force("active", active);
            let _ = child.set_attribute("aria-selected", if active { "true" } else { "false" });
        }
    }

    pub(super) fn step_category(&self, delta: i32) -> Option<EmojiCategory> {
        let key = self.last_picker_key.borrow();
        let cats = &key.as_ref()?.categories;
        if cats.is_empty() {
            return None;
        }
        let current = self.last_category.get().unwrap_or(cats[0]);
        let idx = cats.iter().position(|&c| c == current).unwrap_or(0) as isize;
        let next_idx = (idx + delta as isize).rem_euclid(cats.len() as isize) as usize;
        cats.get(next_idx).copied()
    }

    pub(super) fn jump_to_category(&self, category: EmojiCategory) {
        self.apply_active_tab(category);
        let is_searching = self
            .last_picker_key
            .borrow()
            .as_ref()
            .is_some_and(|k| k.is_searching);
        if is_searching {
            self.pending_jump_category.set(Some(category));
            return;
        }
        if let Some((_, sec_el)) = self
            .section_headers
            .borrow()
            .iter()
            .find(|(cat, _)| *cat == category)
        {
            self.pending_jump_category.set(None);
            self.scroll.set_scroll_top(sec_el.offset_top().max(0));
        } else {
            self.pending_jump_category.set(Some(category));
        }
    }
}
