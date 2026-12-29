//! Which element has the keyboard while the emoji window is open, after it was built anew, and once
//! it is closed.

use wasm_bindgen::JsCast;
use web_sys::{HtmlElement, Node};

use super::EmojiOverlay;
use super::listeners::number_at;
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
                dom::focus_no_scroll(&self.overlay);
            }
            EmojiFocusAct::FocusSearch => {
                dom::focus_no_scroll(&self.search);
            }
            EmojiFocusAct::FocusPackToggle(sec_idx) => {
                self.focus_numbered(&self.scroll, "data-pack-section", sec_idx);
            }
            EmojiFocusAct::FocusTab(cat_idx) => {
                self.focus_numbered(&self.tabs, "data-cat-idx", cat_idx);
            }
            EmojiFocusAct::RestorePrev => self.overlay.restore_prev_focus(),
        }
    }

    /// The button in `within` whose attribute `name` has this number, or what has the focus
    /// otherwise if there is none any more.
    fn focus_numbered(&self, within: &HtmlElement, name: &str, number: usize) {
        let focused = within
            .query_selector(&format!("[{name}=\"{number}\"]"))
            .ok()
            .flatten()
            .and_then(|el| el.dyn_into::<HtmlElement>().ok())
            .is_some_and(|button| dom::focus_no_scroll(&button));
        if !focused {
            self.apply_focus(usual_focus(self.last_sheet_mode.get()));
        }
    }

    pub(super) fn capture_rebuild_focus(&self, sheet: bool) -> EmojiFocusAct {
        let Some(active) = dom::document().and_then(|d| d.active_element()) else {
            return EmojiFocusAct::None;
        };
        let node: &Node = active.as_ref();
        if self.scroll.contains(Some(node)) {
            number_at(&active, "data-pack-section")
                .map_or_else(|| usual_focus(sheet), EmojiFocusAct::FocusPackToggle)
        } else if self.tabs.contains(Some(node)) {
            number_at(&active, "data-cat-idx")
                .map_or_else(|| usual_focus(sheet), EmojiFocusAct::FocusTab)
        } else {
            EmojiFocusAct::None
        }
    }
}

/// Where the keyboard goes if nothing else asks for it: into the search, but not on the phone's
/// sheet, where that would bring up the keyboard of the phone.
fn usual_focus(sheet: bool) -> EmojiFocusAct {
    if sheet {
        EmojiFocusAct::FocusOverlay
    } else {
        EmojiFocusAct::FocusSearch
    }
}
