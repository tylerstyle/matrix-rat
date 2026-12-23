//! DOM driver for the browser's static CSP-clean `#emoji-overlay` picker and floating
//! `#quick-react-pill` toolbar.
//!
//! All text uses `textContent` and all dynamic coordinates use CSSOM `style.setProperty`
//! (zero inline `style=` attributes, zero `innerHTML`). Custom emoji pictures use a
//! bounded `AvatarUrlCache<String>` of `blob:` URLs revoked on eviction, logout, session
//! end, `Shell::stop`, and `pagehide`. Nothing of an emoji pick, search query, shortcode,
//! or `mxc://` URL is logged.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use js_sys::{Object, Reflect};
use matrix_rat_engine::engine::{App, BrowserEmojiEntry, BrowserQuickReact, EmojiCategory};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{
    CanvasRenderingContext2d, Element, Event, EventTarget, FocusOptions, HtmlButtonElement,
    HtmlCanvasElement, HtmlElement, HtmlImageElement, HtmlInputElement, KeyboardEvent, MouseEvent,
    Node, Url,
};

use crate::audio_dom;
use crate::avatars::AvatarUrlCache;
use crate::dom;
use crate::emoji::{
    self, GlyphProbe, PickerKeyAction, PickerKeyCtx, PickerRenderKey, PillRenderKey,
};
use crate::shell::{Shell, Work};

/// Maximum cached emote `blob:` object URLs inside `#emoji-overlay`.
const MAX_PICKER_EMOTE_URLS: usize = 256;

/// Offscreen canvas probe size for the one-time lazy tofu / unsupported glyph filter.
/// Twice as wide as tall so uncomposed multi-glyph ZWJ fallback sequences can be measured
/// directly from their rendered ink bounds without adding extra `web-sys` features.
const PROBE_W: u32 = 56;
const PROBE_H: u32 = 28;
const PROBE_FONT: &str = "20px \"Apple Color Emoji\", \"Segoe UI Emoji\", \"Noto Color Emoji\", \"Twemoji Mozilla\", sans-serif";

struct TofuProbe {
    canvas: HtmlCanvasElement,
    ctx: CanvasRenderingContext2d,
    baseline: Option<GlyphProbe>,
    single_em_w: f64,
    cache: HashMap<String, bool>,
}

impl TofuProbe {
    fn new() -> Option<Self> {
        let document = dom::document()?;
        let canvas: HtmlCanvasElement = document.create_element("canvas").ok()?.dyn_into().ok()?;
        canvas.set_width(PROBE_W);
        canvas.set_height(PROBE_H);
        let opts = Object::new();
        let _ = Reflect::set(
            &opts,
            &JsValue::from_str("willReadFrequently"),
            &JsValue::TRUE,
        );
        let ctx_obj = canvas
            .get_context_with_context_options("2d", &opts)
            .ok()
            .flatten()
            .or_else(|| canvas.get_context("2d").ok().flatten())?;
        let ctx: CanvasRenderingContext2d = ctx_obj.dyn_into::<CanvasRenderingContext2d>().ok()?;
        ctx.set_font(PROBE_FONT);
        ctx.set_text_align("center");
        ctx.set_text_baseline("middle");
        let single_em_w = render_probe(&ctx, "😀")
            .filter(|p| p.ink_pixels > 0)
            .map_or(20.0, |p| f64::from(p.max_x.saturating_sub(p.min_x) + 1));
        let baseline = render_probe(&ctx, "\u{10FFFD}");
        Some(Self {
            canvas,
            ctx,
            baseline,
            single_em_w,
            cache: HashMap::new(),
        })
    }

    fn is_hidden(&mut self, glyph: &str) -> bool {
        if emoji::is_regional_indicator_flag(glyph) {
            return false;
        }
        if let Some(&cached) = self.cache.get(glyph) {
            return cached;
        }
        let sample = render_probe(&self.ctx, glyph);
        let rendered_w = sample
            .as_ref()
            .filter(|p| p.ink_pixels > 0)
            .map_or(0.0, |p| f64::from(p.max_x.saturating_sub(p.min_x) + 1));
        let hide = emoji::should_hide_glyph(
            glyph,
            self.baseline.as_ref(),
            sample.as_ref(),
            self.single_em_w,
            rendered_w,
        );
        self.cache.insert(glyph.to_owned(), hide);
        hide
    }

    fn keep_alive(&self) {
        let _ = &self.canvas;
    }
}

fn render_probe(ctx: &CanvasRenderingContext2d, glyph: &str) -> Option<GlyphProbe> {
    ctx.clear_rect(0.0, 0.0, f64::from(PROBE_W), f64::from(PROBE_H));
    ctx.fill_text(glyph, f64::from(PROBE_W) * 0.5, f64::from(PROBE_H) * 0.5)
        .ok()?;
    let data = ctx
        .get_image_data(0.0, 0.0, f64::from(PROBE_W), f64::from(PROBE_H))
        .ok()?;
    let bytes = data.data();
    Some(emoji::probe_from_rgba(&bytes, PROBE_W, PROBE_H))
}

/// Deferred focus action returned from [`EmojiOverlay::sync`] so `Shell::draw` calls
/// `.focus()` / `.blur()` only after releasing its `RefCell<App>` borrow.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EmojiFocusAct {
    None,
    FocusSearch,
    FocusOverlay,
    RestorePrev,
}

struct EmoteDomSlot {
    index: usize,
    button: HtmlButtonElement,
    emote_id: Option<u64>,
    fallback: String,
}

/// Static DOM handle for `#emoji-overlay` and `#quick-react-pill`.
pub(crate) struct EmojiOverlay {
    overlay: HtmlElement,
    panel: HtmlElement,
    search: HtmlInputElement,
    close_btn: HtmlButtonElement,
    tabs: HtmlElement,
    scroll: HtmlElement,
    footer: HtmlElement,
    pill: HtmlElement,
    backdrop_down: Cell<bool>,
    picker_open: Cell<bool>,
    pill_open: Cell<bool>,
    last_picker_key: RefCell<Option<PickerRenderKey>>,
    last_pill_key: RefCell<Option<PillRenderKey>>,
    last_emote_rev: Cell<Option<u64>>,
    last_selected: Cell<Option<usize>>,
    last_category: Cell<Option<EmojiCategory>>,
    last_query_synced: RefCell<String>,
    last_anchor_pos: Cell<Option<(i32, i32)>>,
    last_pill_pos: Cell<Option<(i32, i32)>>,
    last_pill_size: Cell<Option<(f64, f64)>>,
    pending_jump_category: Cell<Option<EmojiCategory>>,
    last_react_mode: Cell<bool>,
    last_sheet_mode: Cell<bool>,
    /// Tracks section header DOM nodes paired with their `EmojiCategory` for scroll-spy.
    section_headers: RefCell<Vec<(EmojiCategory, HtmlElement)>>,
    /// Tracks rendered result buttons by engine result index for selection/preview/arrows.
    item_buttons: RefCell<HashMap<usize, HtmlButtonElement>>,
    /// Tracks rendered custom emoji buttons so arriving `EmoteBytes` patch only `<img>` nodes.
    emote_slots: RefCell<Vec<EmoteDomSlot>>,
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
        let pill = el("quick-react-pill")?.dyn_into::<HtmlElement>().ok()?;
        Some(Self {
            overlay,
            panel,
            search,
            close_btn,
            tabs,
            scroll,
            footer,
            pill,
            backdrop_down: Cell::new(false),
            picker_open: Cell::new(false),
            pill_open: Cell::new(false),
            last_picker_key: RefCell::new(None),
            last_pill_key: RefCell::new(None),
            last_emote_rev: Cell::new(None),
            last_selected: Cell::new(None),
            last_category: Cell::new(None),
            last_query_synced: RefCell::new(String::new()),
            last_anchor_pos: Cell::new(None),
            last_pill_pos: Cell::new(None),
            last_pill_size: Cell::new(None),
            pending_jump_category: Cell::new(None),
            last_react_mode: Cell::new(false),
            last_sheet_mode: Cell::new(false),
            section_headers: RefCell::new(Vec::new()),
            item_buttons: RefCell::new(HashMap::new()),
            emote_slots: RefCell::new(Vec::new()),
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

    pub(crate) fn install(shell: &Rc<Shell>) {
        let Some(this) = shell.emoji() else {
            return;
        };

        // Backdrop press+click guard matching `#video-overlay`.
        {
            let weak = Rc::downgrade(shell);
            let overlay_val: JsValue = this.overlay.clone().into();
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                let on_backdrop = ev
                    .target()
                    .is_some_and(|target| JsValue::from(target) == overlay_val);
                if let Some(shell) = weak.upgrade()
                    && let Some(emoji) = shell.emoji()
                {
                    emoji.backdrop_down.set(on_backdrop);
                }
            });
            let _ = this
                .overlay
                .add_event_listener_with_callback("pointerdown", cb.as_ref().unchecked_ref());
            cb.forget();
        }
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
                if let Some(shell) = weak.upgrade()
                    && let Some(emoji) = shell.emoji()
                {
                    emoji.backdrop_down.set(false);
                }
            });
            let _ = this
                .overlay
                .add_event_listener_with_callback("pointercancel", cb.as_ref().unchecked_ref());
            cb.forget();
        }
        {
            let weak = Rc::downgrade(shell);
            let overlay_val: JsValue = this.overlay.clone().into();
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                if let Some(shell) = weak.upgrade()
                    && let Some(emoji) = shell.emoji()
                {
                    let pressed = emoji.backdrop_down.replace(false);
                    if pressed
                        && ev
                            .target()
                            .is_some_and(|target| JsValue::from(target) == overlay_val)
                    {
                        shell.run(Work::EmojiClose);
                    }
                }
            });
            let _ = this
                .overlay
                .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
            cb.forget();
        }

        // Prevent pointer/wheel/touch inside panel and pill from leaking to `#term`.
        for kind in ["pointerdown", "click", "wheel"] {
            let panel_cb = Closure::<dyn FnMut(Event)>::new(|ev: Event| {
                ev.stop_propagation();
            });
            let _ = this
                .panel
                .add_event_listener_with_callback(kind, panel_cb.as_ref().unchecked_ref());
            panel_cb.forget();

            let pill_cb = Closure::<dyn FnMut(Event)>::new(|ev: Event| {
                ev.stop_propagation();
            });
            let _ = this
                .pill
                .add_event_listener_with_callback(kind, pill_cb.as_ref().unchecked_ref());
            pill_cb.forget();
        }

        // Done/Close button.
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                ev.prevent_default();
                ev.stop_propagation();
                if let Some(shell) = weak.upgrade() {
                    shell.run(Work::EmojiClose);
                }
            });
            let _ = this
                .close_btn
                .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
            cb.forget();
        }

        // Live search input.
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let Some(emoji) = shell.emoji() else {
                    return;
                };
                let query = emoji.search.value();
                *emoji.last_query_synced.borrow_mut() = query.clone();
                shell.run(Work::EmojiQuery(query));
            });
            let _ = this
                .search
                .add_event_listener_with_callback("input", cb.as_ref().unchecked_ref());
            cb.forget();
        }

        // Keyboard handling inside `#emoji-overlay` (including `#emoji-search`).
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                let Some(ke) = ev.dyn_ref::<KeyboardEvent>() else {
                    return;
                };
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let Some(emoji) = shell.emoji() else {
                    return;
                };
                let in_search = ev
                    .target()
                    .and_then(|t| t.dyn_into::<Node>().ok())
                    .is_some_and(|n| emoji.search.contains(Some(&n)));
                let selected = emoji.last_selected.get().unwrap_or(0);
                let can_toggle = shell.emoji_can_toggle_pack_at(selected);
                let action = emoji::route_picker_key(
                    &ke.key(),
                    PickerKeyCtx {
                        ctrl: ke.ctrl_key(),
                        alt: ke.alt_key(),
                        meta: ke.meta_key(),
                        shift: ke.shift_key(),
                        in_search,
                        query_empty: emoji.search.value().is_empty(),
                        react_mode: emoji.last_react_mode.get(),
                        sheet_mode: emoji.last_sheet_mode.get(),
                        can_toggle_pack: can_toggle,
                    },
                );
                match action {
                    PickerKeyAction::Close => {
                        ke.prevent_default();
                        ke.stop_propagation();
                        shell.run(Work::EmojiClose);
                    }
                    PickerKeyAction::PickSelected { keep_open } => {
                        ke.prevent_default();
                        ke.stop_propagation();
                        shell.run(Work::EmojiPick {
                            index: selected,
                            keep_open,
                        });
                    }
                    PickerKeyAction::TogglePackGlobal => {
                        ke.prevent_default();
                        ke.stop_propagation();
                        shell.run(Work::EmojiTogglePackAtResult(selected));
                    }
                    PickerKeyAction::MoveGrid { dx, dy } => {
                        ke.prevent_default();
                        ke.stop_propagation();
                        let next = emoji.step_visible_selection(dx, dy);
                        if let Some(next_idx) = next {
                            emoji.apply_selection_visual(next_idx, true);
                            shell.run(Work::EmojiSelect(next_idx));
                        }
                    }
                    PickerKeyAction::StepCategory(delta) => {
                        ke.prevent_default();
                        ke.stop_propagation();
                        if let Some(next_cat) = emoji.step_category(delta) {
                            emoji.jump_to_category(next_cat);
                            shell.run(Work::EmojiCategory(next_cat));
                        }
                    }
                    PickerKeyAction::Native => {
                        ke.stop_propagation();
                    }
                }
            });
            let _ = this
                .overlay
                .add_event_listener_with_callback("keydown", cb.as_ref().unchecked_ref());
            cb.forget();
        }

        // Scroll-spy on `#emoji-scroll`.
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let Some(emoji) = shell.emoji() else {
                    return;
                };
                if emoji
                    .last_picker_key
                    .borrow()
                    .as_ref()
                    .is_some_and(|k| k.is_searching)
                {
                    return;
                }
                let scroll_top = f64::from(emoji.scroll.scroll_top());
                let tops: Vec<(f64, EmojiCategory)> = emoji
                    .section_headers
                    .borrow()
                    .iter()
                    .map(|(cat, el)| (f64::from(el.offset_top()), *cat))
                    .collect();
                if let Some(active_cat) = emoji::active_scroll_spy_section(&tops, scroll_top)
                    && emoji.last_category.get() != Some(active_cat)
                {
                    emoji.apply_active_tab(active_cat);
                    shell.run(Work::EmojiScrollCategory(active_cat));
                }
            });
            let _ = this
                .scroll
                .add_event_listener_with_callback("scroll", cb.as_ref().unchecked_ref());
            cb.forget();
        }

        // Delegated click handler on `#emoji-scroll` (handles both emoji tiles and pack toggles).
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let Some(emoji) = shell.emoji() else {
                    return;
                };
                let Some(target) = ev.target().and_then(|t| t.dyn_into::<Element>().ok()) else {
                    return;
                };
                if let Ok(Some(toggle_el)) = target.closest("[data-pack-section]")
                    && let Some(raw) = toggle_el.get_attribute("data-pack-section")
                    && let Ok(sec_idx) = raw.parse::<usize>()
                {
                    ev.prevent_default();
                    ev.stop_propagation();
                    shell.run(Work::EmojiTogglePack(sec_idx));
                    return;
                }
                if let Ok(Some(cell_el)) = target.closest("[data-emoji-idx]")
                    && let Some(raw) = cell_el.get_attribute("data-emoji-idx")
                    && let Ok(idx) = raw.parse::<usize>()
                {
                    ev.prevent_default();
                    ev.stop_propagation();
                    let shift = ev
                        .dyn_ref::<MouseEvent>()
                        .is_some_and(MouseEvent::shift_key);
                    let keep_open =
                        !emoji.last_react_mode.get() && (shift || emoji.last_sheet_mode.get());
                    shell.run(Work::EmojiPick {
                        index: idx,
                        keep_open,
                    });
                }
            });
            let _ = this
                .scroll
                .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
            cb.forget();
        }

        // Hover preview on desktop (`pointerover`).
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let Some(emoji) = shell.emoji() else {
                    return;
                };
                if emoji.last_sheet_mode.get() {
                    return;
                }
                let Some(target) = ev.target().and_then(|t| t.dyn_into::<Element>().ok()) else {
                    return;
                };
                if let Ok(Some(cell_el)) = target.closest("[data-emoji-idx]")
                    && let Some(raw) = cell_el.get_attribute("data-emoji-idx")
                    && let Ok(idx) = raw.parse::<usize>()
                    && emoji.last_selected.get() != Some(idx)
                {
                    emoji.apply_selection_visual(idx, false);
                }
            });
            let _ = this
                .scroll
                .add_event_listener_with_callback("pointerover", cb.as_ref().unchecked_ref());
            cb.forget();
        }

        // Delegated click handler on `#emoji-tabs`.
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let Some(emoji) = shell.emoji() else {
                    return;
                };
                let Some(target) = ev.target().and_then(|t| t.dyn_into::<Element>().ok()) else {
                    return;
                };
                if let Ok(Some(tab_el)) = target.closest("[data-cat-idx]")
                    && let Some(raw) = tab_el.get_attribute("data-cat-idx")
                    && let Ok(cat_idx) = raw.parse::<usize>()
                    && let Some(&cat) = EmojiCategory::ALL.get(cat_idx)
                {
                    ev.prevent_default();
                    ev.stop_propagation();
                    emoji.jump_to_category(cat);
                    shell.run(Work::EmojiCategory(cat));
                }
            });
            let _ = this
                .tabs
                .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
            cb.forget();
        }

        // Delegated click handler on `#quick-react-pill`.
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let Some(target) = ev.target().and_then(|t| t.dyn_into::<Element>().ok()) else {
                    return;
                };
                if let Ok(Some(btn)) = target.closest("[data-qr-slot]")
                    && let Some(raw) = btn.get_attribute("data-qr-slot")
                    && let Ok(idx) = raw.parse::<usize>()
                {
                    ev.prevent_default();
                    ev.stop_propagation();
                    shell.run(Work::QuickReactPick(idx));
                    return;
                }
                if target.closest("[data-qr-more]").ok().flatten().is_some() {
                    ev.prevent_default();
                    ev.stop_propagation();
                    shell.run(Work::QuickReactMore);
                }
            });
            let _ = this
                .pill
                .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
            cb.forget();
        }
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
            EmojiFocusAct::RestorePrev => self.restore_prev_focus(),
        }
    }

    fn sync_pill(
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
        let needs_rebuild =
            newly_opened || self.last_picker_key.borrow().as_ref() != Some(&next_key);
        let needs_emote_patch = !needs_rebuild && self.last_emote_rev.get() != Some(emote_rev);

        self.last_react_mode.set(react_mode);
        self.last_sheet_mode.set(sheet);

        let _ = self
            .overlay
            .class_list()
            .toggle_with_force("mr-ep-sheet", sheet);
        let _ = self
            .overlay
            .class_list()
            .toggle_with_force("mr-ep-react", react_mode);
        self.close_btn
            .set_text_content(Some(if react_mode { "Cancel" } else { "Done" }));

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
                                name,
                                shortcode,
                                is_recent,
                            } => BuiltEntryPublic::Unicode {
                                idx,
                                glyph: glyph.to_owned(),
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
                                    name,
                                    shortcode,
                                    is_recent,
                                } => BuiltEntryPublic::Unicode {
                                    idx,
                                    glyph: glyph.to_owned(),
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
                if next_id != slot.emote_id {
                    updates.push((slot.index, next_id));
                }
            }
            (None, None, Some(updates))
        } else {
            (None, None, None)
        };
        let categories_snapshot = next_key.categories.clone();

        if let (Some(secs), Some(flat)) = (built_sections, built_flat) {
            self.rebuild_tabs(&categories_snapshot, active_cat, next_key.is_searching);
            self.rebuild_grid(app, secs, flat, next_key.is_searching);
            *self.last_picker_key.borrow_mut() = Some(next_key.clone());
            self.last_emote_rev.set(Some(emote_rev));
            self.last_category.set(Some(active_cat));
            self.apply_selection_visual(selected_idx, false);
            if !next_key.is_searching
                && let Some(cat) = self.pending_jump_category.take()
            {
                self.jump_to_category(cat);
            }
        } else if let Some(updates) = patched_ids {
            self.patch_emotes(app, &updates);
            self.last_emote_rev.set(Some(emote_rev));
        } else {
            if self.last_category.get() != Some(active_cat) {
                self.apply_active_tab(active_cat);
            }
            if self.last_selected.get() != Some(selected_idx) {
                self.apply_selection_visual(selected_idx, false);
            }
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

        self.overlay.set_hidden(false);

        if newly_opened {
            if sheet {
                EmojiFocusAct::FocusOverlay
            } else {
                EmojiFocusAct::FocusSearch
            }
        } else {
            EmojiFocusAct::None
        }
    }

    fn ensure_tofu_probe<F: FnOnce(&mut TofuProbe) -> bool>(&self, f: F) -> bool {
        let mut slot = self.tofu.borrow_mut();
        if slot.is_none() {
            *slot = Some(TofuProbe::new());
        }
        match slot.as_mut().and_then(Option::as_mut) {
            Some(probe) => {
                probe.keep_alive();
                f(probe)
            }
            None => false,
        }
    }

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

    fn rebuild_tabs(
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

    fn rebuild_grid(
        &self,
        app: &App,
        sections: Vec<impl SectionLike>,
        flat_items: Vec<impl EntryLike>,
        is_searching: bool,
    ) {
        let Some(doc) = dom::document() else {
            return;
        };
        // Detach old `<img src>` before clearing children.
        for slot in self.emote_slots.borrow_mut().drain(..) {
            detach_imgs(&slot.button);
        }
        self.scroll.set_text_content(Some(""));
        self.section_headers.borrow_mut().clear();
        self.item_buttons.borrow_mut().clear();
        self.item_meta.borrow_mut().clear();
        self.visible_indices.borrow_mut().clear();

        let mut active_ids = HashSet::new();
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
                    app,
                    &grid,
                    item,
                    &mut active_ids,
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
                        app,
                        &grid,
                        item,
                        &mut active_ids,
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
        self.prune_emote_urls(app, &active_ids);
    }

    #[expect(clippy::too_many_arguments, reason = "internal DOM builder helper")]
    fn append_entry<E: EntryLike>(
        &self,
        doc: &web_sys::Document,
        app: &App,
        grid: &Element,
        item: E,
        active_ids: &mut HashSet<u64>,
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
        let _ = btn.set_attribute("data-emoji-idx", &idx.to_string());
        let _ = btn.class_list().add_1("mr-ep-cell");

        match item.as_kind() {
            EntryKind::Unicode {
                glyph,
                name,
                shortcode,
                is_recent,
            } => {
                if self.ensure_tofu_probe(|p| p.is_hidden(glyph)) {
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
                if let Some(id) = emote_id
                    && let Some(url) = self.ensure_emote_url(app, id)
                    && let Ok(img) = doc
                        .create_element("img")
                        .and_then(|el| el.dyn_into::<HtmlImageElement>().map_err(Into::into))
                {
                    let _ = img.class_list().add_1("mr-ep-emote-img");
                    let _ = img.set_attribute("alt", "");
                    let _ = img.set_attribute("draggable", "false");
                    img.set_src(&url);
                    let _ = btn.append_child(&img);
                    active_ids.insert(id);
                } else {
                    if let Ok(fb) = doc.create_element("span") {
                        let _ = fb.class_list().add_1("mr-ep-custom-fb");
                        fb.set_text_content(Some(&fallback));
                        let _ = btn.append_child(&fb);
                    }
                }
                emote_slots.push(EmoteDomSlot {
                    index: idx,
                    button: btn.clone(),
                    emote_id,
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

    fn patch_emotes(&self, app: &App, updates: &[(usize, Option<u64>)]) {
        let Some(doc) = dom::document() else {
            return;
        };
        let mut active_ids = HashSet::new();
        let mut slots = self.emote_slots.borrow_mut();
        for slot in slots.iter_mut() {
            if let Some(&(_, next_id)) = updates.iter().find(|&&(idx, _)| idx == slot.index) {
                detach_imgs(&slot.button);
                slot.button.set_text_content(Some(""));
                if let Some(id) = next_id
                    && let Some(url) = self.ensure_emote_url(app, id)
                    && let Ok(img) = doc
                        .create_element("img")
                        .and_then(|el| el.dyn_into::<HtmlImageElement>().map_err(Into::into))
                {
                    let _ = img.class_list().add_1("mr-ep-emote-img");
                    let _ = img.set_attribute("alt", "");
                    let _ = img.set_attribute("draggable", "false");
                    img.set_src(&url);
                    let _ = slot.button.append_child(&img);
                    slot.emote_id = Some(id);
                } else {
                    if let Ok(fb) = doc.create_element("span") {
                        let _ = fb.class_list().add_1("mr-ep-custom-fb");
                        fb.set_text_content(Some(&slot.fallback));
                        let _ = slot.button.append_child(&fb);
                    }
                    slot.emote_id = None;
                }
            }
            if let Some(id) = slot.emote_id {
                active_ids.insert(id);
            }
        }
        drop(slots);
        self.prune_emote_urls(app, &active_ids);
    }

    fn apply_active_tab(&self, category: EmojiCategory) {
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

    fn step_category(&self, delta: i32) -> Option<EmojiCategory> {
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

    fn jump_to_category(&self, category: EmojiCategory) {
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

    fn apply_selection_visual(&self, index: usize, scroll_into_view: bool) {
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

    fn update_footer(&self, index: usize) {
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

    fn step_visible_selection(&self, dx: isize, dy: isize) -> Option<usize> {
        let visible = self.visible_indices.borrow();
        if visible.is_empty() {
            return None;
        }
        let cols: isize = if self.last_sheet_mode.get() { 7 } else { 8 };
        let current = self.last_selected.get().unwrap_or(visible[0]);
        let pos = visible.iter().position(|&i| i == current).unwrap_or(0) as isize;
        let next_pos = (pos + dx + dy * cols).clamp(0, (visible.len() - 1) as isize) as usize;
        visible.get(next_pos).copied()
    }

    fn capture_prev_focus(&self) {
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

    fn restore_prev_focus(&self) {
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

    fn close_dom(&self, clear_prev_focus: bool) {
        self.backdrop_down.set(false);
        self.overlay.set_hidden(true);
        let _ = self
            .overlay
            .class_list()
            .remove_2("mr-ep-sheet", "mr-ep-react");
        for slot in self.emote_slots.borrow_mut().drain(..) {
            detach_imgs(&slot.button);
        }
        self.scroll.set_text_content(Some(""));
        self.tabs.set_text_content(Some(""));
        self.footer.set_text_content(Some(""));
        self.section_headers.borrow_mut().clear();
        self.item_buttons.borrow_mut().clear();
        self.item_meta.borrow_mut().clear();
        self.visible_indices.borrow_mut().clear();
        *self.last_picker_key.borrow_mut() = None;
        self.last_emote_rev.set(None);
        self.last_selected.set(None);
        self.last_category.set(None);
        self.last_anchor_pos.set(None);
        self.pending_jump_category.set(None);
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

fn detach_imgs(el: &Element) {
    while let Ok(Some(node)) = el.query_selector("img") {
        if let Ok(img) = node.dyn_into::<HtmlImageElement>() {
            let _ = img.remove_attribute("src");
            img.remove();
        } else {
            break;
        }
    }
}

// Local helper traits to keep `sync_picker`'s snapshot borrow decoupled from DOM mutation.
enum EntryKind<'a> {
    Unicode {
        glyph: &'a str,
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
                name,
                shortcode,
                is_recent,
                ..
            } => EntryKind::Unicode {
                glyph,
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

enum BuiltEntryPublic {
    Unicode {
        idx: usize,
        glyph: String,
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

struct BuiltSectionPublic {
    index: usize,
    category: EmojiCategory,
    title: String,
    global_enabled: Option<bool>,
    items: Vec<BuiltEntryPublic>,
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
