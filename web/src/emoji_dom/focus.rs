//! Which element has the keyboard while the emoji window is open, after it was built anew, and once
//! it is closed.

use wasm_bindgen::JsCast;
use web_sys::{FocusOptions, HtmlElement, Node};

use super::EmojiOverlay;
use crate::dom;

/// Deferred focus action returned from [`EmojiOverlay::sync`] so `Shell::draw` calls
/// `.focus()` / `.blur()` only after releasing its `RefCell<App>` borrow.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EmojiFocusAct {
    None,
    FocusSearch,
    FocusOverlay,
    FocusPackToggle(usize),
    FocusTab(usize),
    RestorePrev,
}

impl EmojiOverlay {
    pub(crate) fn apply_focus(&self, act: EmojiFocusAct) {
        match act {
            EmojiFocusAct::None => {}
            EmojiFocusAct::FocusOverlay => {
                let opts = FocusOptions::new();
                opts.set_prevent_scroll(true);
                if self.overlay.focus_with_options(&opts).is_err() {
                    let _ = self.overlay.focus();
                }
            }
            EmojiFocusAct::FocusSearch => {
                let opts = FocusOptions::new();
                opts.set_prevent_scroll(true);
                if self.search.focus_with_options(&opts).is_err() {
                    let _ = self.search.focus();
                }
            }
            EmojiFocusAct::FocusPackToggle(sec_idx) => {
                let selector = format!("[data-pack-section=\"{sec_idx}\"]");
                let restored = self
                    .scroll
                    .query_selector(&selector)
                    .ok()
                    .flatten()
                    .and_then(|el| el.dyn_into::<HtmlElement>().ok())
                    .is_some_and(|btn| {
                        let opts = FocusOptions::new();
                        opts.set_prevent_scroll(true);
                        btn.focus_with_options(&opts).is_ok() || btn.focus().is_ok()
                    });
                if !restored {
                    self.apply_focus(if self.last_sheet_mode.get() {
                        EmojiFocusAct::FocusOverlay
                    } else {
                        EmojiFocusAct::FocusSearch
                    });
                }
            }
            EmojiFocusAct::FocusTab(cat_idx) => {
                let selector = format!("[data-cat-idx=\"{cat_idx}\"]");
                let restored = self
                    .tabs
                    .query_selector(&selector)
                    .ok()
                    .flatten()
                    .and_then(|el| el.dyn_into::<HtmlElement>().ok())
                    .is_some_and(|btn| {
                        let opts = FocusOptions::new();
                        opts.set_prevent_scroll(true);
                        btn.focus_with_options(&opts).is_ok() || btn.focus().is_ok()
                    });
                if !restored {
                    self.apply_focus(if self.last_sheet_mode.get() {
                        EmojiFocusAct::FocusOverlay
                    } else {
                        EmojiFocusAct::FocusSearch
                    });
                }
            }
            EmojiFocusAct::RestorePrev => self.restore_prev_focus(),
        }
    }

    pub(super) fn capture_rebuild_focus(&self, sheet: bool) -> EmojiFocusAct {
        let Some(active) = dom::document().and_then(|d| d.active_element()) else {
            return EmojiFocusAct::None;
        };
        let node: &Node = active.as_ref();
        if self.scroll.contains(Some(node)) {
            if let Ok(Some(toggle_el)) = active.closest("[data-pack-section]")
                && let Some(raw) = toggle_el.get_attribute("data-pack-section")
                && let Ok(sec_idx) = raw.parse::<usize>()
            {
                return EmojiFocusAct::FocusPackToggle(sec_idx);
            }
            return if sheet {
                EmojiFocusAct::FocusOverlay
            } else {
                EmojiFocusAct::FocusSearch
            };
        }
        if self.tabs.contains(Some(node)) {
            if let Ok(Some(tab_el)) = active.closest("[data-cat-idx]")
                && let Some(raw) = tab_el.get_attribute("data-cat-idx")
                && let Ok(cat_idx) = raw.parse::<usize>()
            {
                return EmojiFocusAct::FocusTab(cat_idx);
            }
            return if sheet {
                EmojiFocusAct::FocusOverlay
            } else {
                EmojiFocusAct::FocusSearch
            };
        }
        EmojiFocusAct::None
    }

    pub(super) fn capture_prev_focus(&self) {
        let mut slot = self.prev_focus.borrow_mut();
        if slot.is_some() {
            return;
        }
        let Some(active) = dom::document().and_then(|d| d.active_element()) else {
            return;
        };
        if self.overlay.contains(Some(active.as_ref())) {
            return;
        }
        if let Ok(html) = active.dyn_into::<HtmlElement>() {
            *slot = Some(html);
        }
    }

    pub(super) fn restore_prev_focus(&self) {
        let prev = self.prev_focus.borrow_mut().take();
        if let Some(active) = dom::document().and_then(|d| d.active_element())
            && self.overlay.contains(Some(active.as_ref()))
            && let Ok(html) = active.dyn_into::<HtmlElement>()
        {
            let _ = html.blur();
        }
        let Some(el) = prev else {
            return;
        };
        if !el.is_connected() || el.hidden() {
            return;
        }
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
}
