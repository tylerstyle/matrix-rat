//! Emoji that are pictures, from a room's own pack: only those in or near sight are in the page and
//! fetched, the others show two letters. Their addresses (`blob:`) are kept in a bounded list and
//! let go of.

use std::collections::HashSet;

use matrix_rat_engine::engine::App;
use wasm_bindgen::JsCast;
use web_sys::{Element, HtmlButtonElement, HtmlElement, HtmlImageElement, Node, Url};

use super::EmojiOverlay;
use crate::{audio_dom, dom};

/// Maximum custom emoji slots mounted and requested in or near `#emoji-scroll`'s viewport.
const MAX_VISIBLE_EMOTE_REQUESTS: usize = 96;

/// Vertical lookahead margin (px) above and below `#emoji-scroll` for custom emoji mounting.
const EMOTE_VIEWPORT_MARGIN_PX: f64 = 220.0;

pub(super) struct EmoteDomSlot {
    pub(super) index: usize,
    pub(super) button: HtmlButtonElement,
    pub(super) desired_id: Option<u64>,
    pub(super) mounted_id: Option<u64>,
    pub(super) fallback: String,
}

impl EmojiOverlay {
    fn ensure_emote_url(&self, app: &App, id: u64) -> Option<String> {
        let mut cache = self.emote_urls.borrow_mut();
        if let Some(url) = cache.get_touch(id) {
            return Some(url.clone());
        }
        let (bytes, mime) = app.avatar_bytes(id)?;
        let blob = audio_dom::blob_from_bytes(bytes, mime)?;
        let url = Url::create_object_url_with_blob(&blob).ok()?;
        let stored = cache.insert(id, url, |old| {
            let _ = Url::revoke_object_url(&old);
        });
        Some(stored.clone())
    }

    fn prune_emote_urls(&self, app: &App, active_ids: &HashSet<u64>) {
        let mut cache = self.emote_urls.borrow_mut();
        cache.prune(
            active_ids,
            |id| app.has_avatar(id),
            |old| {
                let _ = Url::revoke_object_url(&old);
            },
        );
        cache.evict_inactive(active_ids, |old| {
            let _ = Url::revoke_object_url(&old);
        });
    }

    pub(super) fn update_emote_desired_ids(&self, updates: &[(usize, Option<u64>)]) {
        let mut slots = self.emote_slots.borrow_mut();
        for slot in slots.iter_mut() {
            if let Some(&(_, next_id)) = updates.iter().find(|&&(idx, _)| idx == slot.index) {
                slot.desired_id = next_id;
            }
        }
    }

    /// Mounts `<img>` only on custom emoji slots within `#emoji-scroll`'s visible band
    /// (±[`EMOTE_VIEWPORT_MARGIN_PX`], capped at [`MAX_VISIBLE_EMOTE_REQUESTS`]), reverts
    /// off-screen slots to their 2-letter fallback, revokes off-screen `blob:` URLs, and
    /// returns `Some(indices)` when the canonical visible index list changed or when
    /// `after_rebuild` is `true` (so the engine always receives a report after `refilter()`
    /// clears `browser_visible_emotes`).
    pub(crate) fn sync_visible_emotes(&self, app: &App, after_rebuild: bool) -> Option<Vec<usize>> {
        let doc = dom::document()?;
        let mut slots = self.emote_slots.borrow_mut();
        if slots.is_empty() {
            drop(slots);
            self.mounted_slot_indices.borrow_mut().clear();
            if after_rebuild {
                self.prune_emote_urls(app, &HashSet::new());
                self.last_visible_emotes.borrow_mut().clear();
                return Some(Vec::new());
            }
            let mut prev = self.last_visible_emotes.borrow_mut();
            if !prev.is_empty() {
                prev.clear();
                return Some(Vec::new());
            }
            return None;
        }
        let scroll_top = f64::from(self.scroll.scroll_top());
        let client_h = f64::from(self.scroll.client_height());
        let min_y = scroll_top - EMOTE_VIEWPORT_MARGIN_PX;
        let max_y = scroll_top + client_h + EMOTE_VIEWPORT_MARGIN_PX;

        let mut candidates: Vec<(usize, bool, f64)> = Vec::new();
        if client_h > 0.0 {
            // `emote_slots` are in ascending DOM order, so jump straight to the first
            // slot whose bottom reaches `min_y` and stop once `top` passes `max_y`.
            let first = slots.partition_point(|slot| {
                offset_top_in(&slot.button, &self.scroll) + f64::from(slot.button.offset_height())
                    < min_y
            });
            for (offset, slot) in slots[first..].iter().enumerate() {
                let top = offset_top_in(&slot.button, &self.scroll);
                if top > max_y {
                    break;
                }
                let h = f64::from(slot.button.offset_height());
                let bottom = top + h;
                if bottom >= min_y {
                    let on_screen = bottom >= scroll_top && top <= scroll_top + client_h;
                    let center = scroll_top + client_h * 0.5;
                    let dist = ((top + bottom) * 0.5 - center).abs();
                    candidates.push((first + offset, on_screen, dist));
                }
            }
        }
        // Prioritize strictly on-screen slots first, then nearest lookahead slots up to the cap.
        candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.total_cmp(&b.2)));
        let mut selected_list: Vec<usize> = candidates
            .into_iter()
            .take(MAX_VISIBLE_EMOTE_REQUESTS)
            .map(|(slot_idx, _, _)| slot_idx)
            .collect();
        selected_list.sort_unstable();
        let selected_set: HashSet<usize> = selected_list.iter().copied().collect();

        let mut visible_indices = Vec::with_capacity(selected_list.len());
        let mut active_ids = HashSet::new();
        let mut next_mounted = Vec::with_capacity(selected_list.len());
        let mut dom_changed = false;

        // Detach any previously-mounted slot that scrolled out of view.
        for slot_idx in self.mounted_slot_indices.borrow_mut().drain(..) {
            if !selected_set.contains(&slot_idx)
                && let Some(slot) = slots.get_mut(slot_idx)
                && slot.mounted_id.is_some()
            {
                detach_imgs(&slot.button);
                slot.button.set_text_content(Some(""));
                mount_fallback(&doc, &slot.button, &slot.fallback);
                slot.mounted_id = None;
                dom_changed = true;
            }
        }

        // Mount or refresh selected slots in ascending DOM order.
        for slot_idx in selected_list {
            let Some(slot) = slots.get_mut(slot_idx) else {
                continue;
            };
            visible_indices.push(slot.index);
            match slot.desired_id {
                Some(id) => {
                    if slot.mounted_id != Some(id) {
                        detach_imgs(&slot.button);
                        slot.button.set_text_content(Some(""));
                        if let Some(url) = self.ensure_emote_url(app, id)
                            && let Ok(img) = doc.create_element("img").and_then(|el| {
                                el.dyn_into::<HtmlImageElement>().map_err(Into::into)
                            })
                        {
                            let _ = img.class_list().add_1("mr-ep-emote-img");
                            let _ = img.set_attribute("alt", "");
                            let _ = img.set_attribute("draggable", "false");
                            img.set_src(&url);
                            let _ = slot.button.append_child(&img);
                            slot.mounted_id = Some(id);
                        } else {
                            mount_fallback(&doc, &slot.button, &slot.fallback);
                            slot.mounted_id = None;
                        }
                        dom_changed = true;
                    }
                    if let Some(id) = slot.mounted_id {
                        active_ids.insert(id);
                        next_mounted.push(slot_idx);
                    }
                }
                None => {
                    if slot.mounted_id.is_some() {
                        detach_imgs(&slot.button);
                        slot.button.set_text_content(Some(""));
                        mount_fallback(&doc, &slot.button, &slot.fallback);
                        slot.mounted_id = None;
                        dom_changed = true;
                    }
                }
            }
        }
        *self.mounted_slot_indices.borrow_mut() = next_mounted;
        drop(slots);
        if dom_changed || after_rebuild {
            self.prune_emote_urls(app, &active_ids);
        }
        visible_indices.sort_unstable();
        visible_indices.dedup();
        let mut prev = self.last_visible_emotes.borrow_mut();
        if after_rebuild || *prev != visible_indices {
            *prev = visible_indices.clone();
            Some(visible_indices)
        } else {
            None
        }
    }
}

pub(super) fn detach_imgs(el: &Element) {
    while let Ok(Some(node)) = el.query_selector("img") {
        if let Ok(img) = node.dyn_into::<HtmlImageElement>() {
            let _ = img.remove_attribute("src");
            img.remove();
        } else {
            break;
        }
    }
}

fn mount_fallback(doc: &web_sys::Document, btn: &Element, fallback: &str) {
    if let Ok(fb) = doc.create_element("span") {
        let _ = fb.class_list().add_1("mr-ep-custom-fb");
        fb.set_text_content(Some(fallback));
        let _ = btn.append_child(&fb);
    }
}

fn offset_top_in(el: &HtmlElement, ancestor: &HtmlElement) -> f64 {
    let mut top = 0.0_f64;
    let mut cur: Option<HtmlElement> = Some(el.clone());
    let stop: &Node = ancestor.as_ref();
    while let Some(node) = cur {
        let node_ref: &Node = node.as_ref();
        if node_ref == stop {
            break;
        }
        top += f64::from(node.offset_top());
        cur = node
            .offset_parent()
            .and_then(|p| p.dyn_into::<HtmlElement>().ok());
    }
    top
}
