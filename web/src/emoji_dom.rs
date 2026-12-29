//! DOM driver for the browser's static CSP-clean `#emoji-overlay` picker and floating
//! `#quick-react-pill` toolbar.
//!
//! All text uses `textContent` and all dynamic coordinates use CSSOM `style.setProperty`
//! (zero inline `style=` attributes, zero `innerHTML`). Custom emoji pictures use a
//! bounded `AvatarUrlCache<String>` of `blob:` URLs revoked on eviction, logout, session
//! end, `Shell::stop`, and `pagehide`. Nothing of an emoji pick, search query, shortcode,
//! `mxc://` URL or the message being written is logged; the message leaves the DOM when the
//! picker closes.

mod focus;
mod listeners;
mod pictures;
mod pill;
mod selection;
mod tabs;
mod tiles;
mod undrawable;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use matrix_rat_engine::engine::{App, BrowserDraftLine, BrowserEmojiEntry, EmojiCategory};
use pictures::{EmoteDomSlot, detach_imgs};
use tiles::{BuiltEntryPublic, BuiltSectionPublic};
use undrawable::TofuProbe;
use wasm_bindgen::JsCast;
use web_sys::{EventTarget, HtmlButtonElement, HtmlElement, HtmlInputElement, Node, Url};

use crate::avatars::AvatarUrlCache;
use crate::dom;
use crate::emoji::{self, PickerRenderKey, PillRenderKey};

pub(crate) use focus::EmojiFocusAct;

/// Maximum cached emote `blob:` object URLs inside `#emoji-overlay`.
const MAX_PICKER_EMOTE_URLS: usize = 128;

/// Static DOM handle for `#emoji-overlay` and `#quick-react-pill`.
pub(crate) struct EmojiOverlay {
    overlay: HtmlElement,
    panel: HtmlElement,
    search: HtmlInputElement,
    close_btn: HtmlButtonElement,
    tabs: HtmlElement,
    scroll: HtmlElement,
    footer: HtmlElement,
    /// The line with the message as it grows, on the phone sheet (it covers the message box).
    draft: HtmlElement,
    draft_before: HtmlElement,
    draft_after: HtmlElement,
    /// Tells a screen reader which emoji went into the message.
    said: HtmlElement,
    pill: HtmlElement,
    backdrop_down: Cell<bool>,
    picker_open: Cell<bool>,
    pill_open: Cell<bool>,
    last_picker_key: RefCell<Option<PickerRenderKey>>,
    last_pill_key: RefCell<Option<PillRenderKey>>,
    last_rendered_rev: Cell<Option<u64>>,
    last_emote_rev: Cell<Option<u64>>,
    last_selected: Cell<Option<usize>>,
    last_picks: Cell<u64>,
    /// The name of the emoji in `said`, and how many times in a row it was picked.
    last_said: RefCell<Option<(String, u32)>>,
    last_draft: RefCell<Option<BrowserDraftLine>>,
    last_category: Cell<Option<EmojiCategory>>,
    last_query_synced: RefCell<String>,
    last_anchor_pos: Cell<Option<(i32, i32)>>,
    last_pill_pos: Cell<Option<(i32, i32)>>,
    last_pill_size: Cell<Option<(f64, f64)>>,
    pending_jump_category: Cell<Option<EmojiCategory>>,
    last_react_mode: Cell<bool>,
    last_sheet_mode: Cell<bool>,
    /// Last canonical custom emoji result indices reported as near/in viewport.
    last_visible_emotes: RefCell<Vec<usize>>,
    /// Tracks section header DOM nodes paired with their `EmojiCategory` for scroll-spy.
    section_headers: RefCell<Vec<(EmojiCategory, HtmlElement)>>,
    /// Tracks rendered result buttons by engine result index for selection/preview/arrows.
    item_buttons: RefCell<HashMap<usize, HtmlButtonElement>>,
    /// Tracks rendered custom emoji buttons so arriving `EmoteBytes` patch only `<img>` nodes.
    emote_slots: RefCell<Vec<EmoteDomSlot>>,
    /// Indices into `emote_slots` that currently have a mounted `<img>` element, so scroll
    /// updates detach off-screen slots in O(mounted) without walking all slots.
    mounted_slot_indices: RefCell<Vec<usize>>,
    /// Cached metadata for footer preview updates without re-reading the full grid.
    item_meta: RefCell<HashMap<usize, (String, String, String, bool)>>,
    /// Visible ordered result indices after lazy tofu filtering (for arrow-key stepping).
    visible_indices: RefCell<Vec<usize>>,
    /// Bounded cache of custom emoji `blob:` URLs inside `#emoji-overlay`.
    emote_urls: RefCell<AvatarUrlCache<String>>,
    /// Lazy one-time tofu filter probe (`Outer None` = not yet attempted).
    tofu: RefCell<Option<Option<TofuProbe>>>,
    /// Element focused before `#emoji-overlay` opened, restored cleanly on close (never
    /// popping the phone soft keyboard).
    prev_focus: RefCell<Option<HtmlElement>>,
}

impl EmojiOverlay {
    pub(crate) fn new() -> Option<Self> {
        let document = dom::document()?;
        let el = |id: &str| document.get_element_by_id(id);
        let overlay = el("emoji-overlay")?.dyn_into::<HtmlElement>().ok()?;
        let panel = el("emoji-panel")?.dyn_into::<HtmlElement>().ok()?;
        let search = el("emoji-search")?.dyn_into::<HtmlInputElement>().ok()?;
        let close_btn = el("emoji-close")?.dyn_into::<HtmlButtonElement>().ok()?;
        let tabs = el("emoji-tabs")?.dyn_into::<HtmlElement>().ok()?;
        let scroll = el("emoji-scroll")?.dyn_into::<HtmlElement>().ok()?;
        let footer = el("emoji-footer")?.dyn_into::<HtmlElement>().ok()?;
        let draft = el("emoji-draft")?.dyn_into::<HtmlElement>().ok()?;
        let draft_before = el("emoji-draft-before")?.dyn_into::<HtmlElement>().ok()?;
        let draft_after = el("emoji-draft-after")?.dyn_into::<HtmlElement>().ok()?;
        let said = el("emoji-said")?.dyn_into::<HtmlElement>().ok()?;
        let pill = el("quick-react-pill")?.dyn_into::<HtmlElement>().ok()?;
        Some(Self {
            overlay,
            panel,
            search,
            close_btn,
            tabs,
            scroll,
            footer,
            draft,
            draft_before,
            draft_after,
            said,
            pill,
            backdrop_down: Cell::new(false),
            picker_open: Cell::new(false),
            pill_open: Cell::new(false),
            last_picker_key: RefCell::new(None),
            last_pill_key: RefCell::new(None),
            last_rendered_rev: Cell::new(None),
            last_emote_rev: Cell::new(None),
            last_selected: Cell::new(None),
            last_picks: Cell::new(0),
            last_said: RefCell::new(None),
            last_draft: RefCell::new(None),
            last_category: Cell::new(None),
            last_query_synced: RefCell::new(String::new()),
            last_anchor_pos: Cell::new(None),
            last_pill_pos: Cell::new(None),
            last_pill_size: Cell::new(None),
            pending_jump_category: Cell::new(None),
            last_react_mode: Cell::new(false),
            last_sheet_mode: Cell::new(false),
            last_visible_emotes: RefCell::new(Vec::new()),
            section_headers: RefCell::new(Vec::new()),
            item_buttons: RefCell::new(HashMap::new()),
            emote_slots: RefCell::new(Vec::new()),
            mounted_slot_indices: RefCell::new(Vec::new()),
            item_meta: RefCell::new(HashMap::new()),
            visible_indices: RefCell::new(Vec::new()),
            emote_urls: RefCell::new(AvatarUrlCache::new(MAX_PICKER_EMOTE_URLS)),
            tofu: RefCell::new(None),
            prev_focus: RefCell::new(None),
        })
    }

    pub(crate) fn is_picker_open(&self) -> bool {
        self.picker_open.get()
    }

    pub(crate) fn is_overlay_target(&self, target: &EventTarget) -> bool {
        target
            .dyn_ref::<Node>()
            .is_some_and(|node| self.overlay.contains(Some(node)) || self.pill.contains(Some(node)))
    }

    pub(crate) fn sync(
        &self,
        app: &mut App,
        cell_size: (f32, f32),
        viewport_px: (f64, f64),
        coarse: bool,
    ) -> EmojiFocusAct {
        self.sync_pill(app.browser_quick_react(), cell_size, viewport_px);
        self.sync_picker(app, cell_size, viewport_px, coarse)
    }

    fn sync_picker(
        &self,
        app: &mut App,
        cell_size: (f32, f32),
        viewport_px: (f64, f64),
        coarse: bool,
    ) -> EmojiFocusAct {
        let Some(state) = app.browser_emoji_state() else {
            if self.picker_open.replace(false) {
                self.close_dom(false);
                return EmojiFocusAct::RestorePrev;
            }
            return EmojiFocusAct::None;
        };

        let sheet = emoji::use_sheet_layout(coarse, viewport_px.0);
        let newly_opened = !self.picker_open.replace(true);
        if newly_opened {
            self.capture_prev_focus();
            self.backdrop_down.set(false);
        }

        let next_key = PickerRenderKey {
            rev: state.rev,
            is_searching: state.is_searching,
            react_mode: state.react_mode,
            sheet,
            skin_tone: state.skin_tone,
            categories: state.categories.to_vec(),
        };
        let emote_rev = state.emote_rev;
        let query_str = state.query.to_owned();
        let active_cat = state.category;
        let selected_idx = state.selected;
        let anchor_rect = state.anchor_rect;
        let react_mode = state.react_mode;
        let picks = state.picks;
        // Beside the popover of a computer the message box itself is in sight.
        let draft = if sheet { state.draft() } else { None };
        let needs_rebuild =
            newly_opened || self.last_picker_key.borrow().as_ref() != Some(&next_key);
        let needs_emote_patch = !needs_rebuild && self.last_emote_rev.get() != Some(emote_rev);

        let prev_react = self.last_react_mode.replace(react_mode);
        let prev_sheet = self.last_sheet_mode.replace(sheet);

        if newly_opened || prev_sheet != sheet {
            let _ = self
                .overlay
                .class_list()
                .toggle_with_force("mr-ep-sheet", sheet);
        }
        if newly_opened || prev_react != react_mode {
            let _ = self
                .overlay
                .class_list()
                .toggle_with_force("mr-ep-react", react_mode);
            self.close_btn
                .set_text_content(Some(if react_mode { "Cancel" } else { "Done" }));
        }

        if *self.last_query_synced.borrow() != query_str && self.search.value() != query_str {
            self.search.set_value(&query_str);
            *self.last_query_synced.borrow_mut() = query_str;
        }

        let (built_sections, built_flat, patched_ids) = if needs_rebuild {
            let mut secs = Vec::new();
            let mut flat = Vec::new();
            if state.is_searching {
                for idx in 0..state.item_len() {
                    if let Some(entry) = state.item_at(idx) {
                        flat.push(match entry {
                            BrowserEmojiEntry::Unicode {
                                glyph,
                                base_glyph,
                                name,
                                shortcode,
                                is_recent,
                            } => BuiltEntryPublic::Unicode {
                                idx,
                                glyph: glyph.to_owned(),
                                base_glyph: base_glyph.to_owned(),
                                name: name.to_owned(),
                                shortcode: shortcode.map(str::to_owned),
                                is_recent,
                            },
                            BrowserEmojiEntry::Custom {
                                shortcode,
                                pack_name,
                                emote_id,
                                is_recent,
                            } => BuiltEntryPublic::Custom {
                                idx,
                                shortcode: shortcode.to_owned(),
                                pack_name: pack_name.to_owned(),
                                emote_id,
                                is_recent,
                            },
                        });
                    }
                }
            } else {
                for sec in state.sections() {
                    let mut items = Vec::with_capacity(sec.range.len());
                    for idx in sec.range {
                        if let Some(entry) = state.item_at(idx) {
                            items.push(match entry {
                                BrowserEmojiEntry::Unicode {
                                    glyph,
                                    base_glyph,
                                    name,
                                    shortcode,
                                    is_recent,
                                } => BuiltEntryPublic::Unicode {
                                    idx,
                                    glyph: glyph.to_owned(),
                                    base_glyph: base_glyph.to_owned(),
                                    name: name.to_owned(),
                                    shortcode: shortcode.map(str::to_owned),
                                    is_recent,
                                },
                                BrowserEmojiEntry::Custom {
                                    shortcode,
                                    pack_name,
                                    emote_id,
                                    is_recent,
                                } => BuiltEntryPublic::Custom {
                                    idx,
                                    shortcode: shortcode.to_owned(),
                                    pack_name: pack_name.to_owned(),
                                    emote_id,
                                    is_recent,
                                },
                            });
                        }
                    }
                    secs.push(BuiltSectionPublic {
                        index: sec.index,
                        category: sec.category,
                        title: sec.title,
                        global_enabled: sec.global_enabled,
                        items,
                    });
                }
            }
            (Some(secs), Some(flat), None)
        } else if needs_emote_patch {
            let mut updates = Vec::new();
            for slot in self.emote_slots.borrow().iter() {
                let next_id = match state.item_at(slot.index) {
                    Some(BrowserEmojiEntry::Custom { emote_id, .. }) => emote_id,
                    Some(BrowserEmojiEntry::Unicode { .. }) | None => None,
                };
                if next_id != slot.desired_id {
                    updates.push((slot.index, next_id));
                }
            }
            (None, None, Some(updates))
        } else {
            (None, None, None)
        };
        let categories_snapshot = next_key.categories.clone();

        let mut focus_act = if newly_opened {
            if sheet {
                EmojiFocusAct::FocusOverlay
            } else {
                EmojiFocusAct::FocusSearch
            }
        } else {
            EmojiFocusAct::None
        };
        let mut sync_visible = false;
        let mut jumped_to_category = false;

        if let (Some(secs), Some(flat)) = (built_sections, built_flat) {
            if !newly_opened {
                focus_act = self.capture_rebuild_focus(sheet);
            }
            self.rebuild_tabs(&categories_snapshot, active_cat, next_key.is_searching);
            self.rebuild_grid(secs, flat, next_key.is_searching);
            *self.last_picker_key.borrow_mut() = Some(next_key.clone());
            self.last_rendered_rev.set(Some(next_key.rev));
            self.last_emote_rev.set(Some(emote_rev));
            self.last_category.set(Some(active_cat));
            self.apply_resolved_selection(selected_idx);
            if !next_key.is_searching
                && let Some(cat) = self.pending_jump_category.take()
            {
                self.jump_to_category(cat);
                jumped_to_category = true;
            }
            sync_visible = true;
        } else if let Some(updates) = patched_ids {
            self.update_emote_desired_ids(&updates);
            self.last_emote_rev.set(Some(emote_rev));
            sync_visible = true;
        } else {
            if self.last_category.get() != Some(active_cat) {
                self.apply_active_tab(active_cat);
            }
            let resolved =
                emoji::resolve_visible_selection(&self.visible_indices.borrow(), selected_idx);
            if self.last_selected.get() != resolved {
                self.apply_resolved_selection(selected_idx);
            }
        }

        self.show_draft(draft);
        // Every pick that leaves the window open is answered in the frame that shows it. A
        // window that has just opened counts from nothing.
        if picks > self.last_picks.replace(picks)
            && let Some(index) = self.last_selected.get()
        {
            self.light_up(index);
            self.say_picked(index);
        }

        // Position desktop popover (clamped inside viewport); sheet sits at CSS bottom.
        if sheet {
            self.last_anchor_pos.set(None);
        } else {
            let panel_w = 396.0_f64.min((viewport_px.0 - 16.0).max(240.0));
            let panel_h = 430.0_f64.min((viewport_px.1 - 16.0).max(220.0));
            let (left, top) = emoji::clamp_popover_pos(
                anchor_rect,
                react_mode,
                cell_size,
                viewport_px,
                (panel_w, panel_h),
            );
            let pos_i = (left.round() as i32, top.round() as i32);
            if self.last_anchor_pos.replace(Some(pos_i)) != Some(pos_i) {
                let style = self.panel.style();
                let _ = style.set_property("--mr-ep-left", &format!("{:.1}px", left));
                let _ = style.set_property("--mr-ep-top", &format!("{:.1}px", top));
            }
        }

        if newly_opened || self.overlay.hidden() {
            self.overlay.set_hidden(false);
        }
        if newly_opened && !jumped_to_category {
            self.scroll.set_scroll_top(0);
        }

        if sync_visible && let Some(indices) = self.sync_visible_emotes(app, true) {
            app.set_browser_visible_emotes(indices);
        }

        focus_act
    }

    fn close_dom(&self, clear_prev_focus: bool) {
        self.backdrop_down.set(false);
        self.scroll.set_scroll_top(0);
        self.overlay.set_hidden(true);
        let _ = self
            .overlay
            .class_list()
            .remove_2("mr-ep-sheet", "mr-ep-react");
        for slot in self.emote_slots.borrow_mut().drain(..) {
            detach_imgs(&slot.button);
        }
        self.mounted_slot_indices.borrow_mut().clear();
        self.scroll.set_text_content(Some(""));
        self.tabs.set_text_content(Some(""));
        self.footer.set_text_content(Some(""));
        self.show_draft(None);
        self.said.set_text_content(Some(""));
        *self.last_said.borrow_mut() = None;
        self.last_picks.set(0);
        self.section_headers.borrow_mut().clear();
        self.item_buttons.borrow_mut().clear();
        self.item_meta.borrow_mut().clear();
        self.visible_indices.borrow_mut().clear();
        *self.last_picker_key.borrow_mut() = None;
        self.last_rendered_rev.set(None);
        self.last_emote_rev.set(None);
        self.last_selected.set(None);
        self.last_category.set(None);
        self.last_anchor_pos.set(None);
        self.pending_jump_category.set(None);
        self.last_visible_emotes.borrow_mut().clear();
        self.search.set_value("");
        self.last_query_synced.borrow_mut().clear();
        if clear_prev_focus {
            self.prev_focus.borrow_mut().take();
            if let Some(active) = dom::document().and_then(|d| d.active_element())
                && self.overlay.contains(Some(active.as_ref()))
                && let Ok(html) = active.dyn_into::<HtmlElement>()
            {
                let _ = html.blur();
            }
        }
    }

    /// Clears both overlays and revokes every cached emote `blob:` URL (called on logout,
    /// need-login, need-reauth, `Shell::stop`, and `pagehide`).
    pub(crate) fn clear(&self) {
        self.picker_open.set(false);
        self.pill_open.set(false);
        self.pill.set_hidden(true);
        self.pill.set_text_content(Some(""));
        *self.last_pill_key.borrow_mut() = None;
        self.last_pill_pos.set(None);
        self.last_pill_size.set(None);
        self.close_dom(true);
        self.emote_urls.borrow_mut().clear(|url| {
            let _ = Url::revoke_object_url(&url);
        });
    }
}
