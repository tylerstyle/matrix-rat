//! Which element has the keyboard while a video is open: Tab stays among its controls, and once it
//! is closed the focus goes back to where it was.

use wasm_bindgen::JsCast;
use web_sys::HtmlElement;

use super::VideoOut;
use crate::{dom, video};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FocusStage {
    Loading,
    Player,
    Failed { can_download: bool },
}

impl VideoOut {
    /// Records the direction of a native `Tab` / `Shift+Tab` press so `reclaim_focus`
    /// picks the right boundary control if browser traversal leaves `#video-overlay`.
    pub(crate) fn note_tab_direction(&self, shift: bool) {
        self.last_shift_tab.set(shift);
    }

    /// Pulls escaped focus back into `#video-overlay`'s first (or last, after
    /// `Shift+Tab`) visible interactive control.
    pub(super) fn reclaim_focus(&self) {
        if self.reclaiming_focus.replace(true) {
            return;
        }
        let mut nodes: Vec<&HtmlElement> = Vec::with_capacity(3);
        if !self.close_btn.hidden() {
            nodes.push(self.close_btn.unchecked_ref());
        }
        if !self.player.class_list().contains("mr-video-hidden") {
            nodes.push(self.player.unchecked_ref());
        }
        if !self.download_btn.hidden() {
            nodes.push(self.download_btn.unchecked_ref());
        }
        let shift = self.last_shift_tab.replace(false);
        if let Some(index) = video::reclaim_focus_index(nodes.len(), shift) {
            let _ = nodes[index].focus();
        }
        self.reclaiming_focus.set(false);
    }

    pub(super) fn capture_prev_focus(&self) {
        let mut slot = self.prev_focus.borrow_mut();
        if slot.is_some() {
            return;
        }
        let Some(active) = dom::document().and_then(|doc| doc.active_element()) else {
            return;
        };
        if self.overlay.contains(Some(active.as_ref())) {
            return;
        }
        if let Ok(html) = active.dyn_into::<HtmlElement>() {
            *slot = Some(html);
        }
    }

    pub(super) fn blur_if_focused_inside(&self) {
        if let Some(active) = dom::document().and_then(|doc| doc.active_element())
            && self.overlay.contains(Some(active.as_ref()))
            && let Ok(html) = active.dyn_into::<HtmlElement>()
        {
            let _ = html.blur();
        }
    }

    pub(super) fn restore_prev_focus(&self) {
        let prev = self.prev_focus.borrow_mut().take();
        self.blur_if_focused_inside();
        let Some(el) = prev else {
            return;
        };
        if !el.is_connected() || el.hidden() {
            return;
        }
        // Never pop the soft keyboard on phones/tablets just because a video closed.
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

    pub(super) fn focus_for_stage(&self, stage: FocusStage) {
        match stage {
            FocusStage::Loading
            | FocusStage::Failed {
                can_download: false,
            } => {
                let _ = self.close_btn.focus();
            }
            FocusStage::Player => {
                let _ = self.player.focus();
            }
            FocusStage::Failed { can_download: true } => {
                let _ = self.download_btn.focus();
            }
        }
    }
}
