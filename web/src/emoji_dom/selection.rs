//! The emoji that is selected, and what the window says of it: its name in the footer, its tile
//! lighting up when it is picked, the message as it grows on a phone. And which one the arrow keys
//! go to.

use matrix_rat_engine::engine::BrowserDraftLine;

use super::EmojiOverlay;
use crate::{dom, emoji};

impl EmojiOverlay {
    pub(super) fn apply_resolved_selection(&self, preferred: usize) {
        let resolved = emoji::resolve_visible_selection(&self.visible_indices.borrow(), preferred);
        match resolved {
            Some(idx) => self.apply_selection_visual(idx, false),
            None => {
                if let Some(prev_idx) = self.last_selected.replace(None)
                    && let Some(btn) = self.item_buttons.borrow().get(&prev_idx)
                {
                    let _ = btn.class_list().remove_1("selected");
                }
                self.footer.set_text_content(Some(""));
            }
        }
    }

    pub(super) fn apply_selection_visual(&self, index: usize, scroll_into_view: bool) {
        let prev = self.last_selected.replace(Some(index));
        let buttons = self.item_buttons.borrow();
        if let Some(prev_idx) = prev
            && prev_idx != index
            && let Some(btn) = buttons.get(&prev_idx)
        {
            let _ = btn.class_list().remove_1("selected");
        }
        if let Some(btn) = buttons.get(&index) {
            let _ = btn.class_list().add_1("selected");
            if scroll_into_view {
                btn.scroll_into_view();
            }
        }
        drop(buttons);
        self.update_footer(index);
    }

    /// Writes the message as it is now into its line, if it changed. `None` empties it.
    pub(super) fn show_draft(&self, line: Option<BrowserDraftLine>) {
        let mut shown = self.last_draft.borrow_mut();
        if *shown == line {
            return;
        }
        let (before, after) = line
            .as_ref()
            .map_or(("", ""), |line| (line.before.as_str(), line.after.as_str()));
        self.draft_before.set_text_content(Some(before));
        self.draft_after.set_text_content(Some(after));
        let empty = line.as_ref().is_some_and(BrowserDraftLine::is_empty);
        let _ = self
            .draft
            .class_list()
            .toggle_with_force("mr-ep-draft-empty", empty);
        *shown = line;
    }

    /// Lets the tile of an emoji that went into the message light up. The two classes do the
    /// same: the animation starts anew when the other one comes, without a layout in between.
    pub(super) fn light_up(&self, index: usize) {
        let buttons = self.item_buttons.borrow();
        let Some(classes) = buttons.get(&index).map(|btn| btn.class_list()) else {
            return;
        };
        let (on, off) = if classes.contains("mr-ep-picked-a") {
            ("mr-ep-picked-b", "mr-ep-picked-a")
        } else {
            ("mr-ep-picked-a", "mr-ep-picked-b")
        };
        let _ = classes.remove_1(off);
        let _ = classes.add_1(on);
    }

    /// Says which emoji went into the message, by its name. Said twice with the same words, a
    /// screen reader would keep quiet the second time: it is counted then.
    pub(super) fn say_picked(&self, index: usize) {
        let meta = self.item_meta.borrow();
        let Some((_, name, _, _)) = meta.get(&index) else {
            return;
        };
        let mut last = self.last_said.borrow_mut();
        let times = match last.as_ref() {
            Some((said, times)) if said == name => times.saturating_add(1),
            _ => 1,
        };
        self.said
            .set_text_content(Some(&emoji::picked_words(name, times)));
        *last = Some((name.clone(), times));
    }

    pub(super) fn update_footer(&self, index: usize) {
        let meta = self.item_meta.borrow();
        let Some((glyph, name, extra, is_recent)) = meta.get(&index) else {
            self.footer.set_text_content(Some(""));
            return;
        };
        let Some(doc) = dom::document() else {
            return;
        };
        self.footer.set_text_content(Some(""));
        if let Ok(g) = doc.create_element("span") {
            let _ = g.class_list().add_1("mr-ep-foot-glyph");
            g.set_text_content(Some(glyph));
            let _ = self.footer.append_child(&g);
        }
        if let Ok(n) = doc.create_element("span") {
            let _ = n.class_list().add_1("mr-ep-foot-name");
            n.set_text_content(Some(name));
            let _ = self.footer.append_child(&n);
        }
        let mut tail = extra.clone();
        if *is_recent {
            if !tail.is_empty() {
                tail.push_str(" · ");
            }
            tail.push_str("recent");
        }
        if !tail.is_empty()
            && let Ok(c) = doc.create_element("span")
        {
            let _ = c.class_list().add_1("mr-ep-foot-code");
            c.set_text_content(Some(&tail));
            let _ = self.footer.append_child(&c);
        }
    }

    pub(super) fn step_visible_selection_from(
        &self,
        start: Option<usize>,
        dx: isize,
        dy: isize,
    ) -> Option<usize> {
        let visible = self.visible_indices.borrow();
        if visible.is_empty() {
            return None;
        }
        let cols: isize = if self.last_sheet_mode.get() {
            let grid_w = self
                .scroll
                .query_selector(".mr-ep-grid")
                .ok()
                .flatten()
                .map(|g| f64::from(g.client_width()))
                .unwrap_or(0.0);
            emoji::sheet_grid_columns(grid_w) as isize
        } else {
            8
        };
        let current = start.unwrap_or(visible[0]);
        let pos = visible.iter().position(|&i| i == current).unwrap_or(0) as isize;
        let next_pos = (pos + dx + dy * cols).clamp(0, (visible.len() - 1) as isize) as usize;
        visible.get(next_pos).copied()
    }
}
