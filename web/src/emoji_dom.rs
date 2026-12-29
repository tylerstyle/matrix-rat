//! DOM driver for the browser's static CSP-clean `#emoji-overlay` picker and floating
//! `#quick-react-pill` toolbar.
//!
//! All text uses `textContent` and all dynamic coordinates use CSSOM `style.setProperty`
//! (zero inline `style=` attributes, zero `innerHTML`). Custom emoji pictures use a
//! bounded `AvatarUrlCache<String>` of `blob:` URLs revoked on eviction, logout, session
//! end, `Shell::stop`, and `pagehide`. Nothing of an emoji pick, search query, shortcode,
//! `mxc://` URL or the message being written is logged; the message leaves the DOM when the
//! picker closes.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use js_sys::{Object, Reflect};
use matrix_rat_engine::engine::{
    App, BrowserDraftLine, BrowserEmojiEntry, BrowserQuickReact, EmojiCategory, KeyEventKind,
};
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
    self, GlyphProbe, PickerKeyAction, PickerKeyCtx, PickerKeyTarget, PickerRenderKey,
    PillRenderKey,
};
use crate::shell::{Shell, Work};

/// Maximum cached emote `blob:` object URLs inside `#emoji-overlay`.
const MAX_PICKER_EMOTE_URLS: usize = 128;

/// Maximum custom emoji slots mounted and requested in or near `#emoji-scroll`'s viewport.
const MAX_VISIBLE_EMOTE_REQUESTS: usize = 96;

/// Vertical lookahead margin (px) above and below `#emoji-scroll` for custom emoji mounting.
const EMOTE_VIEWPORT_MARGIN_PX: f64 = 220.0;

/// Offscreen strip canvas cell size for batched tofu / unsupported glyph filtering.
/// Wide enough to measure uncomposed multi-glyph ZWJ fallback sequences from rendered ink
/// bounds while issuing only one `getImageData` readback per [`PROBE_CHUNK`] glyphs.
const PROBE_CELL_W: u32 = 48;
const PROBE_CELL_H: u32 = 24;
const PROBE_CHUNK: usize = 64;
const PROBE_FONT: &str = "16px \"Apple Color Emoji\", \"Segoe UI Emoji\", \"Noto Color Emoji\", \"Twemoji Mozilla\", sans-serif";

struct TofuProbe {
    canvas: HtmlCanvasElement,
    ctx: CanvasRenderingContext2d,
    /// Whether anything drawn on the canvas can be read back.
    draws: bool,
    baseline: Option<GlyphProbe>,
    double_baseline: Option<GlyphProbe>,
    single_em_w: f64,
    /// How far the pen moves for one emoji; 0 where the browser does not say.
    single_advance: f64,
    cache: HashMap<String, bool>,
}

impl TofuProbe {
    fn new() -> Option<Self> {
        let document = dom::document()?;
        let canvas: HtmlCanvasElement = document.create_element("canvas").ok()?.dyn_into().ok()?;
        canvas.set_width(PROBE_CELL_W * PROBE_CHUNK as u32);
        canvas.set_height(PROBE_CELL_H);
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
        let init = render_probe_strip(&ctx, &["😀", "\u{10FFFD}", "\u{10FFFD}\u{10FFFD}"]);
        let draws = init
            .as_ref()
            .is_some_and(|probes| probes.iter().any(|probe| probe.ink_pixels > 0));
        let single_em_w = init
            .as_ref()
            .and_then(|v| v.first().copied())
            .filter(|p| p.ink_pixels > 0)
            .map_or(16.0, |p| f64::from(p.max_x.saturating_sub(p.min_x) + 1));
        let baseline = init.as_ref().and_then(|v| v.get(1).copied());
        let double_baseline = init.and_then(|v| v.get(2).copied());
        let single_advance = advance(&ctx, "😀");
        Some(Self {
            canvas,
            ctx,
            draws,
            baseline,
            double_baseline,
            single_em_w,
            single_advance,
            cache: HashMap::new(),
        })
    }

    fn probe_batch(&mut self, glyphs: &[&str]) {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut missing: Vec<&str> = Vec::new();
        for &glyph in glyphs {
            if emoji::is_regional_indicator_flag(glyph)
                || self.cache.contains_key(glyph)
                || !seen.insert(glyph)
            {
                continue;
            }
            missing.push(glyph);
        }
        for chunk in missing.chunks(PROBE_CHUNK) {
            let Some(probes) = render_probe_strip(&self.ctx, chunk) else {
                for &glyph in chunk {
                    self.cache.insert(glyph.to_owned(), false);
                }
                continue;
            };
            for (&glyph, sample) in chunk.iter().zip(probes) {
                let rendered_w = if sample.ink_pixels > 0 {
                    f64::from(sample.max_x.saturating_sub(sample.min_x) + 1)
                } else {
                    0.0
                };
                let hide = emoji::should_hide_glyph(
                    glyph,
                    self.draws,
                    self.baseline.as_ref(),
                    self.double_baseline.as_ref(),
                    Some(&sample),
                    self.single_em_w,
                    rendered_w,
                ) || (self.single_advance > 0.0
                    && emoji::is_one_with_a_tone(glyph)
                    && emoji::tone_stands_beside(
                        glyph,
                        self.single_advance,
                        advance(&self.ctx, glyph),
                    ));
                self.cache.insert(glyph.to_owned(), hide);
            }
        }
    }

    fn is_hidden(&self, glyph: &str) -> bool {
        if emoji::is_regional_indicator_flag(glyph) {
            return false;
        }
        self.cache.get(glyph).copied().unwrap_or(false)
    }

    fn keep_alive(&self) {
        let _ = &self.canvas;
    }
}

/// How far the pen moves for `glyph`, in pixels; 0 where the browser does not say.
fn advance(ctx: &CanvasRenderingContext2d, glyph: &str) -> f64 {
    ctx.measure_text(glyph)
        .map_or(0.0, |metrics| metrics.width())
}

fn render_probe_strip(ctx: &CanvasRenderingContext2d, glyphs: &[&str]) -> Option<Vec<GlyphProbe>> {
    if glyphs.is_empty() {
        return Some(Vec::new());
    }
    let strip_w = (glyphs.len() as u32).saturating_mul(PROBE_CELL_W);
    let cell_w = f64::from(PROBE_CELL_W);
    let cell_h = f64::from(PROBE_CELL_H);
    ctx.clear_rect(0.0, 0.0, f64::from(strip_w), cell_h);
    for (idx, glyph) in glyphs.iter().enumerate() {
        let x0 = f64::from((idx as u32).saturating_mul(PROBE_CELL_W));
        ctx.save();
        ctx.begin_path();
        ctx.rect(x0, 0.0, cell_w, cell_h);
        ctx.clip();
        let _ = ctx.fill_text(glyph, x0 + cell_w * 0.5, cell_h * 0.5);
        ctx.restore();
    }
    let data = ctx
        .get_image_data(0.0, 0.0, f64::from(strip_w), cell_h)
        .ok()?;
    let bytes = data.data();
    let mut out = Vec::with_capacity(glyphs.len());
    for idx in 0..glyphs.len() {
        let x0 = (idx as u32).saturating_mul(PROBE_CELL_W);
        out.push(emoji::probe_from_rgba_rect(
            &bytes,
            strip_w,
            x0,
            0,
            PROBE_CELL_W,
            PROBE_CELL_H,
        ));
    }
    Some(out)
}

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

struct EmoteDomSlot {
    index: usize,
    button: HtmlButtonElement,
    desired_id: Option<u64>,
    mounted_id: Option<u64>,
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

        // Prevent mousedown on buttons/tiles inside `#emoji-panel` from stealing focus
        // away from `#emoji-search` (keeps typing working after Shift+click and clicks).
        {
            let search = this.search.clone();
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                let in_search = ev
                    .target()
                    .and_then(|t| t.dyn_into::<Node>().ok())
                    .is_some_and(|n| search.contains(Some(&n)));
                if !in_search {
                    ev.prevent_default();
                }
            });
            let _ = this
                .panel
                .add_event_listener_with_callback("mousedown", cb.as_ref().unchecked_ref());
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
                if ke.is_composing() || ke.key_code() == 229 {
                    ke.stop_propagation();
                    return;
                }
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let Some(emoji) = shell.emoji() else {
                    return;
                };
                let target = match ev.target() {
                    Some(t) => {
                        if t.dyn_ref::<Node>()
                            .is_some_and(|n| emoji.search.contains(Some(n)))
                        {
                            PickerKeyTarget::Search
                        } else if let Some(el) = t.dyn_ref::<Element>() {
                            if let Ok(Some(cell_el)) = el.closest("[data-emoji-idx]")
                                && let Some(raw) = cell_el.get_attribute("data-emoji-idx")
                                && let Ok(idx) = raw.parse::<usize>()
                            {
                                PickerKeyTarget::Tile(idx)
                            } else if el.closest("button").ok().flatten().is_some() {
                                PickerKeyTarget::Button
                            } else {
                                PickerKeyTarget::Overlay
                            }
                        } else {
                            PickerKeyTarget::Overlay
                        }
                    }
                    None => PickerKeyTarget::Overlay,
                };
                let action = emoji::route_picker_key(
                    &ke.key(),
                    PickerKeyCtx {
                        ctrl: ke.ctrl_key(),
                        alt: ke.alt_key(),
                        meta: ke.meta_key(),
                        shift: ke.shift_key(),
                        target,
                        query_empty: emoji.search.value().is_empty(),
                        react_mode: emoji.last_react_mode.get(),
                        sheet_mode: emoji.last_sheet_mode.get(),
                    },
                );
                let enter = Some(if ke.repeat() {
                    KeyEventKind::Repeat
                } else {
                    KeyEventKind::Press
                });
                match action {
                    PickerKeyAction::Close => {
                        ke.prevent_default();
                        ke.stop_propagation();
                        shell.run(Work::EmojiClose);
                    }
                    PickerKeyAction::PickSelected { keep_open } => {
                        ke.prevent_default();
                        ke.stop_propagation();
                        if let (Some(index), Some(rev)) =
                            (emoji.last_selected.get(), emoji.last_rendered_rev.get())
                        {
                            shell.run(Work::EmojiPick {
                                index,
                                rev,
                                keep_open,
                                enter,
                            });
                        }
                    }
                    PickerKeyAction::PickIndex { index, keep_open } => {
                        ke.prevent_default();
                        ke.stop_propagation();
                        if let Some(rev) = emoji.last_rendered_rev.get() {
                            shell.run(Work::EmojiPick {
                                index,
                                rev,
                                keep_open,
                                enter,
                            });
                        }
                    }
                    PickerKeyAction::MoveGrid { dx, dy } => {
                        ke.prevent_default();
                        ke.stop_propagation();
                        let focused_tile = match target {
                            PickerKeyTarget::Tile(idx) => Some(idx),
                            PickerKeyTarget::Search
                            | PickerKeyTarget::Overlay
                            | PickerKeyTarget::Button => None,
                        };
                        let next = emoji.step_visible_selection_from(
                            focused_tile.or_else(|| emoji.last_selected.get()),
                            dx,
                            dy,
                        );
                        if let Some(next_idx) = next {
                            emoji.apply_selection_visual(next_idx, true);
                            if focused_tile.is_some() {
                                let next_btn = emoji.item_buttons.borrow().get(&next_idx).cloned();
                                if let Some(btn) = next_btn {
                                    let opts = FocusOptions::new();
                                    opts.set_prevent_scroll(true);
                                    if btn.focus_with_options(&opts).is_err() {
                                        let _ = btn.focus();
                                    }
                                }
                            }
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

        // Scroll-spy + viewport-driven custom emoji mounting on `#emoji-scroll`.
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let Some(emoji) = shell.emoji() else {
                    return;
                };
                let is_searching = emoji
                    .last_picker_key
                    .borrow()
                    .as_ref()
                    .is_some_and(|k| k.is_searching);
                if !is_searching {
                    let scroll_top = f64::from(emoji.scroll.scroll_top());
                    let at_bottom = f64::from(emoji.scroll.scroll_top())
                        + f64::from(emoji.scroll.client_height())
                        >= f64::from(emoji.scroll.scroll_height()) - 2.0;
                    let tops: Vec<(f64, EmojiCategory)> = emoji
                        .section_headers
                        .borrow()
                        .iter()
                        .map(|(cat, el)| (f64::from(el.offset_top()), *cat))
                        .collect();
                    if let Some(active_cat) =
                        emoji::active_scroll_spy_section(&tops, scroll_top, at_bottom)
                        && emoji.last_category.get() != Some(active_cat)
                    {
                        emoji.apply_active_tab(active_cat);
                        shell.run(Work::EmojiScrollCategory(active_cat));
                    }
                }
                let changed_visible = if !emoji.emote_slots.borrow().is_empty() {
                    shell.emoji_sync_visible_emotes()
                } else {
                    None
                };
                if let Some(indices) = changed_visible {
                    shell.run(Work::EmojiVisibleEmotes(indices));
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
                    if let Some(rev) = emoji.last_rendered_rev.get() {
                        shell.run(Work::EmojiPick {
                            index: idx,
                            rev,
                            keep_open,
                            enter: None,
                        });
                    }
                }
            });
            let _ = this
                .scroll
                .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
            cb.forget();
        }

        // Hover preview on desktop (`pointerover` / `pointerleave`) updates only the
        // footer preview, never `last_selected`.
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
                {
                    emoji.update_footer(idx);
                }
            });
            let _ = this
                .scroll
                .add_event_listener_with_callback("pointerover", cb.as_ref().unchecked_ref());
            cb.forget();
        }
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let Some(emoji) = shell.emoji() else {
                    return;
                };
                if emoji.last_sheet_mode.get() {
                    return;
                }
                if let Some(sel) = emoji.last_selected.get() {
                    emoji.update_footer(sel);
                } else {
                    emoji.footer.set_text_content(Some(""));
                }
            });
            let _ = this
                .scroll
                .add_event_listener_with_callback("pointerleave", cb.as_ref().unchecked_ref());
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

    fn ensure_tofu_batch(&self, glyphs: &[&str]) {
        let mut slot = self.tofu.borrow_mut();
        if slot.is_none() {
            *slot = Some(TofuProbe::new());
        }
        if let Some(probe) = slot.as_mut().and_then(Option::as_mut) {
            probe.keep_alive();
            probe.probe_batch(glyphs);
        }
    }

    fn is_tofu_hidden(&self, glyph: &str) -> bool {
        if emoji::is_regional_indicator_flag(glyph) {
            return false;
        }
        self.tofu
            .borrow()
            .as_ref()
            .and_then(Option::as_ref)
            .is_some_and(|probe| probe.is_hidden(glyph))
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

    fn update_emote_desired_ids(&self, updates: &[(usize, Option<u64>)]) {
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

    fn apply_resolved_selection(&self, preferred: usize) {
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

    fn capture_rebuild_focus(&self, sheet: bool) -> EmojiFocusAct {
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

    /// Writes the message as it is now into its line, if it changed. `None` empties it.
    fn show_draft(&self, line: Option<BrowserDraftLine>) {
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
    fn light_up(&self, index: usize) {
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
    fn say_picked(&self, index: usize) {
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

    fn step_visible_selection_from(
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

enum BuiltEntryPublic {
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
