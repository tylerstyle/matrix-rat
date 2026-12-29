//! The emoji themselves, one button each, under the title of their section or in one block for a
//! search. The pictures of emoji that are pictures come later, in `pictures.rs`.

use std::collections::HashMap;

use matrix_rat_engine::engine::EmojiCategory;
use wasm_bindgen::JsCast;
use web_sys::{Element, HtmlButtonElement, HtmlElement};

use super::EmojiOverlay;
use super::pictures::{EmoteDomSlot, detach_imgs};
use crate::{dom, emoji};

impl EmojiOverlay {
    pub(super) fn rebuild_grid(
        &self,
        sections: Vec<BuiltSectionPublic>,
        flat_items: Vec<BuiltEntryPublic>,
        is_searching: bool,
    ) {
        let Some(doc) = dom::document() else {
            return;
        };
        // Pre-probe all uncached Unicode glyphs in strip batches before building DOM buttons.
        {
            let mut glyphs: Vec<&str> = Vec::new();
            if is_searching {
                for item in &flat_items {
                    if let BuiltEntryPublic::Unicode {
                        glyph, base_glyph, ..
                    } = item
                    {
                        glyphs.push(glyph.as_str());
                        if base_glyph != glyph {
                            glyphs.push(base_glyph.as_str());
                        }
                    }
                }
            } else {
                for sec in &sections {
                    for item in &sec.items {
                        if let BuiltEntryPublic::Unicode {
                            glyph, base_glyph, ..
                        } = item
                        {
                            glyphs.push(glyph.as_str());
                            if base_glyph != glyph {
                                glyphs.push(base_glyph.as_str());
                            }
                        }
                    }
                }
            }
            if !glyphs.is_empty() {
                self.ensure_tofu_batch(&glyphs);
            }
        }
        // Detach old `<img src>` before clearing children.
        for slot in self.emote_slots.borrow_mut().drain(..) {
            detach_imgs(&slot.button);
        }
        self.mounted_slot_indices.borrow_mut().clear();
        self.last_visible_emotes.borrow_mut().clear();
        self.scroll.set_text_content(Some(""));
        self.section_headers.borrow_mut().clear();
        self.item_buttons.borrow_mut().clear();
        self.item_meta.borrow_mut().clear();
        self.visible_indices.borrow_mut().clear();

        let mut next_emote_slots = Vec::new();
        let mut visible = Vec::new();
        let mut buttons = HashMap::new();
        let mut meta = HashMap::new();
        let mut headers = Vec::new();

        if is_searching {
            let Ok(grid) = doc.create_element("div") else {
                return;
            };
            let _ = grid.class_list().add_1("mr-ep-grid");
            let mut count = 0usize;
            for item in flat_items {
                if self.append_entry(
                    &doc,
                    &grid,
                    item,
                    &mut next_emote_slots,
                    &mut visible,
                    &mut buttons,
                    &mut meta,
                ) {
                    count += 1;
                }
            }
            if count == 0 {
                if let Ok(empty) = doc.create_element("p") {
                    let _ = empty.class_list().add_1("mr-ep-empty");
                    empty.set_text_content(Some("No emoji found"));
                    let _ = self.scroll.append_child(&empty);
                }
            } else {
                let _ = self.scroll.append_child(&grid);
            }
            self.scroll.set_scroll_top(0);
        } else {
            for sec in sections {
                let Ok(sec_el) = doc
                    .create_element("section")
                    .and_then(|el| el.dyn_into::<HtmlElement>().map_err(Into::into))
                else {
                    continue;
                };
                let _ = sec_el.class_list().add_1("mr-ep-section");
                let Ok(head_el) = doc
                    .create_element("div")
                    .and_then(|el| el.dyn_into::<HtmlElement>().map_err(Into::into))
                else {
                    continue;
                };
                let _ = head_el.class_list().add_1("mr-ep-sec-head");
                if let Ok(title_el) = doc.create_element("span") {
                    title_el.set_text_content(Some(sec.title()));
                    let _ = head_el.append_child(&title_el);
                }
                if let Some(enabled) = sec.global_enabled()
                    && let Ok(toggle) = doc
                        .create_element("button")
                        .and_then(|el| el.dyn_into::<HtmlButtonElement>().map_err(Into::into))
                {
                    let _ = toggle.set_attribute("type", "button");
                    let _ = toggle.set_attribute("data-pack-section", &sec.index().to_string());
                    let _ = toggle.class_list().add_1("mr-ep-pack-toggle");
                    if enabled {
                        let _ = toggle.class_list().add_1("on");
                    }
                    let _ = toggle
                        .set_attribute("aria-pressed", if enabled { "true" } else { "false" });
                    if let Ok(dot) = doc.create_element("span") {
                        let _ = dot.class_list().add_1("mr-ep-pack-dot");
                        let _ = toggle.append_child(&dot);
                    }
                    if let Ok(lbl) = doc.create_element("span") {
                        lbl.set_text_content(Some("all rooms"));
                        let _ = toggle.append_child(&lbl);
                    }
                    let _ = head_el.append_child(&toggle);
                }
                let sec_cat = sec.category();
                let Ok(grid) = doc.create_element("div") else {
                    continue;
                };
                let _ = grid.class_list().add_1("mr-ep-grid");
                let mut kept = 0usize;
                for item in sec.into_items() {
                    if self.append_entry(
                        &doc,
                        &grid,
                        item,
                        &mut next_emote_slots,
                        &mut visible,
                        &mut buttons,
                        &mut meta,
                    ) {
                        kept += 1;
                    }
                }
                if kept > 0 {
                    let _ = sec_el.append_child(&head_el);
                    let _ = sec_el.append_child(&grid);
                    let _ = self.scroll.append_child(&sec_el);
                    headers.push((sec_cat, sec_el));
                }
            }
        }

        *self.section_headers.borrow_mut() = headers;
        *self.item_buttons.borrow_mut() = buttons;
        *self.emote_slots.borrow_mut() = next_emote_slots;
        *self.item_meta.borrow_mut() = meta;
        *self.visible_indices.borrow_mut() = visible;
    }

    #[expect(clippy::too_many_arguments, reason = "internal DOM builder helper")]
    fn append_entry<E: EntryLike>(
        &self,
        doc: &web_sys::Document,
        grid: &Element,
        item: E,
        emote_slots: &mut Vec<EmoteDomSlot>,
        visible: &mut Vec<usize>,
        buttons: &mut HashMap<usize, HtmlButtonElement>,
        meta: &mut HashMap<usize, (String, String, String, bool)>,
    ) -> bool {
        let Ok(btn) = doc
            .create_element("button")
            .and_then(|el| el.dyn_into::<HtmlButtonElement>().map_err(Into::into))
        else {
            return false;
        };
        let idx = item.idx();
        let _ = btn.set_attribute("type", "button");
        let _ = btn.set_attribute("tabindex", "-1");
        let _ = btn.set_attribute("data-emoji-idx", &idx.to_string());
        let _ = btn.class_list().add_1("mr-ep-cell");

        match item.as_kind() {
            EntryKind::Unicode {
                glyph,
                base_glyph,
                name,
                shortcode,
                is_recent,
            } => {
                if self.is_tofu_hidden(glyph)
                    || (base_glyph != glyph && self.is_tofu_hidden(base_glyph))
                {
                    return false;
                }
                let _ = btn.set_attribute("aria-label", name);
                btn.set_text_content(Some(glyph));
                let code_str = shortcode.map(|c| format!(":{c}:")).unwrap_or_default();
                meta.insert(
                    idx,
                    (glyph.to_owned(), name.to_owned(), code_str, is_recent),
                );
            }
            EntryKind::Custom {
                shortcode,
                pack_name,
                emote_id,
                is_recent,
            } => {
                let _ = btn.set_attribute("aria-label", shortcode);
                let _ = btn.class_list().add_1("mr-ep-cell-custom");
                let fallback = emoji::custom_fallback_label(shortcode);
                // Always start with the lightweight 2-letter fallback; `sync_visible_emotes`
                // mounts `<img>` only for slots in or near `#emoji-scroll`'s viewport.
                if let Ok(fb) = doc.create_element("span") {
                    let _ = fb.class_list().add_1("mr-ep-custom-fb");
                    fb.set_text_content(Some(&fallback));
                    let _ = btn.append_child(&fb);
                }
                emote_slots.push(EmoteDomSlot {
                    index: idx,
                    button: btn.clone(),
                    desired_id: emote_id,
                    mounted_id: None,
                    fallback,
                });
                meta.insert(
                    idx,
                    (
                        format!(":{shortcode}:"),
                        format!(":{shortcode}:"),
                        pack_name.to_owned(),
                        is_recent,
                    ),
                );
            }
        }
        let _ = grid.append_child(&btn);
        visible.push(idx);
        buttons.insert(idx, btn);
        true
    }
}

// Local helper traits to keep `sync_picker`'s snapshot borrow decoupled from DOM mutation.
enum EntryKind<'a> {
    Unicode {
        glyph: &'a str,
        base_glyph: &'a str,
        name: &'a str,
        shortcode: Option<&'a str>,
        is_recent: bool,
    },
    Custom {
        shortcode: &'a str,
        pack_name: &'a str,
        emote_id: Option<u64>,
        is_recent: bool,
    },
}

trait EntryLike {
    fn idx(&self) -> usize;
    fn as_kind(&self) -> EntryKind<'_>;
}

trait SectionLike {
    type Item: EntryLike;
    fn index(&self) -> usize;
    fn category(&self) -> EmojiCategory;
    fn title(&self) -> &str;
    fn global_enabled(&self) -> Option<bool>;
    fn into_items(self) -> Vec<Self::Item>;
}

// Concrete snapshot impls live inside `sync_picker`; expose helper types here instead.
impl EntryLike for BuiltEntryPublic {
    fn idx(&self) -> usize {
        match self {
            Self::Unicode { idx, .. } | Self::Custom { idx, .. } => *idx,
        }
    }
    fn as_kind(&self) -> EntryKind<'_> {
        match self {
            Self::Unicode {
                glyph,
                base_glyph,
                name,
                shortcode,
                is_recent,
                ..
            } => EntryKind::Unicode {
                glyph,
                base_glyph,
                name,
                shortcode: shortcode.as_deref(),
                is_recent: *is_recent,
            },
            Self::Custom {
                shortcode,
                pack_name,
                emote_id,
                is_recent,
                ..
            } => EntryKind::Custom {
                shortcode,
                pack_name,
                emote_id: *emote_id,
                is_recent: *is_recent,
            },
        }
    }
}

pub(super) enum BuiltEntryPublic {
    Unicode {
        idx: usize,
        glyph: String,
        base_glyph: String,
        name: String,
        shortcode: Option<String>,
        is_recent: bool,
    },
    Custom {
        idx: usize,
        shortcode: String,
        pack_name: String,
        emote_id: Option<u64>,
        is_recent: bool,
    },
}

pub(super) struct BuiltSectionPublic {
    pub(super) index: usize,
    pub(super) category: EmojiCategory,
    pub(super) title: String,
    pub(super) global_enabled: Option<bool>,
    pub(super) items: Vec<BuiltEntryPublic>,
}

impl SectionLike for BuiltSectionPublic {
    type Item = BuiltEntryPublic;
    fn index(&self) -> usize {
        self.index
    }
    fn category(&self) -> EmojiCategory {
        self.category
    }
    fn title(&self) -> &str {
        &self.title
    }
    fn global_enabled(&self) -> Option<bool> {
        self.global_enabled
    }
    fn into_items(self) -> Vec<BuiltEntryPublic> {
        self.items
    }
}
