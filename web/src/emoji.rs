//! Pure geometry, tofu-glyph classification, key routing, and dirty-diff helpers for the
//! browser's native HTML `#emoji-overlay` picker and floating `#quick-react-pill`
//! toolbar (unit-tested natively in `cargo test --workspace`; DOM wiring lives in
//! `emoji_dom`).

use matrix_rat_engine::engine::{EmojiCategory, SkinTone};

/// Breakpoint below which the browser emoji picker uses phone bottom-sheet layout even
/// with a fine pointer (narrow desktop window / split-screen).
pub const SHEET_MAX_VIEWPORT_WIDTH: f64 = 600.0;

/// Minimum pixel margin kept between floating overlays and viewport edges.
pub const POPOVER_MARGIN: f64 = 8.0;
pub const PILL_MARGIN: f64 = 6.0;

/// True when the browser picker should present as a phone bottom sheet rather than an
/// anchored desktop popover.
pub fn use_sheet_layout(coarse_pointer: bool, viewport_w: f64) -> bool {
    coarse_pointer
        || (viewport_w.is_finite() && viewport_w > 0.0 && viewport_w < SHEET_MAX_VIEWPORT_WIDTH)
}

/// Expected column count for the responsive phone bottom-sheet grid
/// (`repeat(auto-fill, minmax(46px, 1fr))` with `5px` gap).
pub fn sheet_grid_columns(grid_width_px: f64) -> usize {
    if !grid_width_px.is_finite() || grid_width_px <= 0.0 {
        return 7;
    }
    ((grid_width_px + 5.0) / (46.0 + 5.0)).floor().max(1.0) as usize
}

/// Clamps the desktop `#emoji-overlay` popover inside the viewport near its composer
/// anchor (Compose mode) or target message anchor (React mode).
pub fn clamp_popover_pos(
    anchor_cells: (u16, u16, u16, u16),
    react_mode: bool,
    cell: (f32, f32),
    viewport: (f64, f64),
    panel: (f64, f64),
) -> (f64, f64) {
    let cw = f64::from(cell.0.max(1.0));
    let ch = f64::from(cell.1.max(1.0));
    let (vw, vh) = (viewport.0.max(panel.0), viewport.1.max(panel.1));
    let (ax, ay, aw, ah) = anchor_cells;
    let raw = if aw == 0 && ah == 0 {
        (vw - panel.0 - POPOVER_MARGIN, vh - panel.1 - 44.0)
    } else if react_mode {
        let left = f64::from(ax) * cw + 12.0;
        let top = f64::from(ay) * ch - panel.1 * 0.25;
        (left, top)
    } else {
        let right = f64::from(ax.saturating_add(aw)) * cw + 4.0 * cw;
        let bottom = f64::from(ay) * ch - 6.0;
        (right - panel.0, bottom - panel.1)
    };
    let max_left = (vw - panel.0 - POPOVER_MARGIN).max(POPOVER_MARGIN);
    let max_top = (vh - panel.1 - POPOVER_MARGIN).max(POPOVER_MARGIN);
    (
        raw.0.clamp(POPOVER_MARGIN, max_left),
        raw.1.clamp(POPOVER_MARGIN, max_top),
    )
}

/// Clamps the floating `#quick-react-pill` inside the viewport over the engine-computed
/// `Menu::place_quick_react` cell band.
pub fn clamp_pill_pos(
    rect_cells: (u16, u16, u16, u16),
    cell: (f32, f32),
    viewport: (f64, f64),
    pill_size: (f64, f64),
) -> (f64, f64) {
    let cw = f64::from(cell.0.max(1.0));
    let ch = f64::from(cell.1.max(1.0));
    let (vw, vh) = (viewport.0.max(pill_size.0), viewport.1.max(pill_size.1));
    let (x, y, _w, h) = rect_cells;
    let band_h = f64::from(h.max(1)) * ch;
    let raw_left = f64::from(x) * cw;
    let raw_top = f64::from(y) * ch + (band_h - pill_size.1) * 0.5;
    let max_left = (vw - pill_size.0 - PILL_MARGIN).max(PILL_MARGIN);
    let max_top = (vh - pill_size.1 - PILL_MARGIN).max(PILL_MARGIN);
    (
        raw_left.clamp(PILL_MARGIN, max_left),
        raw_top.clamp(PILL_MARGIN, max_top),
    )
}

/// Compact 2-letter fallback shown on custom emoji tiles while loading or after failure.
pub fn custom_fallback_label(shortcode: &str) -> String {
    let chars: String = shortcode
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(2)
        .collect();
    if chars.is_empty() {
        "::".to_owned()
    } else {
        chars
    }
}

/// What a screen reader says of an emoji that went into the message, the `times`th time in a
/// row.
pub fn picked_words(name: &str, times: u32) -> String {
    if times > 1 {
        format!("{name} added, {times} times")
    } else {
        format!("{name} added")
    }
}

/// Pixel signature of a glyph rendered on a tiny offscreen `<canvas>`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct GlyphProbe {
    pub width: u32,
    pub height: u32,
    pub ink_pixels: usize,
    pub hash: u64,
    pub min_x: u32,
    pub max_x: u32,
    pub min_y: u32,
    pub max_y: u32,
}

/// Summarizes a sub-rectangle `(x0, y0, rect_w, rect_h)` inside a strip RGBA buffer of
/// width `stride_w` (alpha > 16 counts as ink) for tofu baseline comparison.
pub fn probe_from_rgba_rect(
    rgba: &[u8],
    stride_w: u32,
    x0: u32,
    y0: u32,
    rect_w: u32,
    rect_h: u32,
) -> GlyphProbe {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = FNV_OFFSET;
    let mut ink_pixels = 0usize;
    let mut min_x = u32::MAX;
    let mut max_x = 0u32;
    let mut min_y = u32::MAX;
    let mut max_y = 0u32;
    let row_bytes = (stride_w as usize).saturating_mul(4);
    for y in 0..rect_h {
        let row_start = (y0.saturating_add(y) as usize).saturating_mul(row_bytes);
        for x in 0..rect_w {
            let idx = row_start.saturating_add((x0.saturating_add(x) as usize).saturating_mul(4));
            let Some(px) = rgba.get(idx..idx + 4) else {
                break;
            };
            for &b in px {
                hash ^= u64::from(b);
                hash = hash.wrapping_mul(FNV_PRIME);
            }
            if px[3] > 16 {
                ink_pixels += 1;
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }
    if ink_pixels == 0 {
        min_x = 0;
        min_y = 0;
    }
    GlyphProbe {
        width: rect_w,
        height: rect_h,
        ink_pixels,
        hash,
        min_x,
        max_x,
        min_y,
        max_y,
    }
}

/// Summarizes an RGBA buffer (alpha > 16 counts as ink) for tofu baseline comparison.
pub fn probe_from_rgba(rgba: &[u8], width: u32, height: u32) -> GlyphProbe {
    probe_from_rgba_rect(rgba, width, 0, 0, width, height)
}

/// Ensures the browser's selected index always refers to a rendered (non-tofu-hidden)
/// tile, falling back to the first visible tile or `None` when no tile is visible.
pub fn resolve_visible_selection(visible: &[usize], preferred: usize) -> Option<usize> {
    if visible.contains(&preferred) {
        Some(preferred)
    } else {
        visible.first().copied()
    }
}

/// True when `glyph` is a pair of Unicode regional-indicator symbols (country flag).
/// Platforms like Windows Chrome draw two-letter codes (`US`, `DE`) instead of color
/// flag glyphs; those must never be hidden by the tofu filter.
pub fn is_regional_indicator_flag(glyph: &str) -> bool {
    let mut chars = glyph.chars();
    let (Some(a), Some(b), None) = (chars.next(), chars.next(), chars.next()) else {
        return false;
    };
    ('\u{1F1E6}'..='\u{1F1FF}').contains(&a) && ('\u{1F1E6}'..='\u{1F1FF}').contains(&b)
}

/// True when `glyph` contains a Unicode Fitzpatrick skin-tone modifier (U+1F3FB..=U+1F3FF).
pub fn has_skin_tone_modifier(glyph: &str) -> bool {
    glyph
        .chars()
        .any(|c| ('\u{1F3FB}'..='\u{1F3FF}').contains(&c))
}

/// True for a single emoji with a skin tone, not for a sequence of several.
pub fn is_one_with_a_tone(glyph: &str) -> bool {
    has_skin_tone_modifier(glyph) && !glyph.contains('\u{200D}')
}

/// True when an emoji with a skin tone is drawn as two pictures beside each other, the emoji and
/// a patch of the colour, told by how far the pen moves for it and for a single emoji.
///
/// What is seen of the two can be narrower than two emoji: where the emoji font does not know a
/// new emoji, another font of the system draws it with its patch, smaller and in one colour.
/// Sequences of several emoji ([`should_hide_glyph`] looks at those)
/// are left out here, since some fonts draw a family wider than one emoji.
pub fn tone_stands_beside(glyph: &str, single_advance: f64, advance: f64) -> bool {
    is_one_with_a_tone(glyph)
        && single_advance.is_finite()
        && single_advance > 0.0
        && advance.is_finite()
        && advance > single_advance * 1.5
}

/// Decides whether a Unicode emoji should be hidden from the browser picker.
///
/// One that draws nothing is hidden wherever the canvas draws at all (`canvas_draws`). One that
/// looks like the `.notdef` box is hidden where that box has ink; there are fonts that draw
/// nothing for it. Without a probe everything stays, and regional-indicator flags always do.
pub fn should_hide_glyph(
    glyph: &str,
    canvas_draws: bool,
    tofu_baseline: Option<&GlyphProbe>,
    double_tofu_baseline: Option<&GlyphProbe>,
    probe: Option<&GlyphProbe>,
    single_em_w: f64,
    rendered_w: f64,
) -> bool {
    if is_regional_indicator_flag(glyph) {
        return false;
    }
    let Some(sample) = probe else {
        return false;
    };
    if sample.ink_pixels == 0 {
        return canvas_draws;
    }
    let Some(tofu) = tofu_baseline.filter(|tofu| tofu.ink_pixels > 0) else {
        return false;
    };
    if sample == tofu {
        return true;
    }
    if double_tofu_baseline.is_some_and(|dt| dt.ink_pixels > 0 && sample == dt) {
        return true;
    }
    if (glyph.contains('\u{200D}') || has_skin_tone_modifier(glyph))
        && single_em_w.is_finite()
        && single_em_w > 0.0
        && rendered_w.is_finite()
        && rendered_w > single_em_w * 1.75
    {
        return true;
    }
    false
}

/// Dirty-diff snapshot for the `#emoji-overlay` grid body so steady frames do zero DOM
/// work.
#[derive(Clone, PartialEq, Eq)]
pub struct PickerRenderKey {
    pub rev: u64,
    pub is_searching: bool,
    pub react_mode: bool,
    pub sheet: bool,
    pub skin_tone: SkinTone,
    pub categories: Vec<EmojiCategory>,
}

/// Dirty-diff snapshot for the floating `#quick-react-pill` toolbar.
#[derive(Clone, PartialEq, Eq)]
pub struct PillRenderKey {
    pub slots: Vec<&'static str>,
    pub selected: Option<usize>,
    pub standalone: bool,
    pub rect_cells: (u16, u16, u16, u16),
    pub viewport_i: (i32, i32),
    pub cell_i: (i32, i32),
}

/// Event target classification for `keydown` inside `#emoji-overlay`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerKeyTarget {
    Search,
    Overlay,
    Tile(usize),
    Button,
}

/// Keyboard routing decision for `#emoji-overlay` and `#emoji-search`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerKeyAction {
    Close,
    PickSelected { keep_open: bool },
    PickIndex { index: usize, keep_open: bool },
    MoveGrid { dx: isize, dy: isize },
    StepCategory(i32),
    Native,
}

/// Context for [`route_picker_key`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PickerKeyCtx {
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
    pub shift: bool,
    pub target: PickerKeyTarget,
    pub query_empty: bool,
    pub react_mode: bool,
    pub sheet_mode: bool,
}

/// Routes a `keydown` event originating inside `#emoji-overlay`.
pub fn route_picker_key(key: &str, ctx: PickerKeyCtx) -> PickerKeyAction {
    if ctx.alt && !ctx.ctrl && !ctx.meta {
        match key {
            "ArrowLeft" => return PickerKeyAction::StepCategory(-1),
            "ArrowRight" => return PickerKeyAction::StepCategory(1),
            _ => {}
        }
    }
    if ctx.ctrl || ctx.alt || ctx.meta {
        return PickerKeyAction::Native;
    }
    let keep_open = !ctx.react_mode && (ctx.shift || ctx.sheet_mode);
    match key {
        "Escape" => PickerKeyAction::Close,
        "Enter" => match ctx.target {
            PickerKeyTarget::Button => PickerKeyAction::Native,
            PickerKeyTarget::Tile(index) => PickerKeyAction::PickIndex { index, keep_open },
            PickerKeyTarget::Search | PickerKeyTarget::Overlay => {
                PickerKeyAction::PickSelected { keep_open }
            }
        },
        "ArrowUp" => PickerKeyAction::MoveGrid { dx: 0, dy: -1 },
        "ArrowDown" => PickerKeyAction::MoveGrid { dx: 0, dy: 1 },
        "ArrowLeft" if ctx.target != PickerKeyTarget::Search || ctx.query_empty => {
            PickerKeyAction::MoveGrid { dx: -1, dy: 0 }
        }
        "ArrowRight" if ctx.target != PickerKeyTarget::Search || ctx.query_empty => {
            PickerKeyAction::MoveGrid { dx: 1, dy: 0 }
        }
        _ => PickerKeyAction::Native,
    }
}

/// Resolves the active section index for scroll-spy given `(section_top, section_category)`
/// pairs, the container's current `scroll_top`, and whether the container is scrolled to
/// the bottom (so a short trailing section like Flags stays active after a tab jump).
pub fn active_scroll_spy_section(
    tops: &[(f64, EmojiCategory)],
    scroll_top: f64,
    at_bottom: bool,
) -> Option<EmojiCategory> {
    if at_bottom && let Some(&(_, last_cat)) = tops.last() {
        return Some(last_cat);
    }
    let threshold = scroll_top + 28.0;
    let mut best = tops.first().map(|&(_, cat)| cat);
    for &(top, cat) in tops {
        if top <= threshold {
            best = Some(cat);
        } else {
            break;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_rgba(w: u32, h: u32, pixel: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            out.extend_from_slice(&pixel);
        }
        out
    }

    #[test]
    fn sheet_layout_triggers_on_coarse_or_narrow() {
        assert!(use_sheet_layout(true, 1280.0));
        assert!(use_sheet_layout(false, 390.0));
        assert!(use_sheet_layout(false, 599.9));
        assert!(!use_sheet_layout(false, 600.0));
        assert!(!use_sheet_layout(false, 1280.0));
    }

    #[test]
    fn popover_and_pill_positions_clamp_inside_viewport() {
        let (left, top) = clamp_popover_pos(
            (120, 22, 40, 2),
            false,
            (9.0, 18.0),
            (800.0, 600.0),
            (396.0, 430.0),
        );
        assert!((POPOVER_MARGIN..=800.0 - 396.0 - POPOVER_MARGIN).contains(&left));
        assert!((POPOVER_MARGIN..=600.0 - 430.0 - POPOVER_MARGIN).contains(&top));

        let (rleft, rtop) = clamp_popover_pos(
            (0, 0, 1, 1),
            true,
            (9.0, 18.0),
            (800.0, 600.0),
            (396.0, 430.0),
        );
        assert_eq!(rleft, 12.0);
        assert_eq!(rtop, POPOVER_MARGIN);

        let (pleft, ptop) =
            clamp_pill_pos((120, 0, 28, 3), (9.0, 18.0), (400.0, 300.0), (260.0, 44.0));
        assert_eq!(pleft, 400.0 - 260.0 - PILL_MARGIN);
        assert_eq!(ptop, PILL_MARGIN);
    }

    #[test]
    fn sheet_grid_columns_scales_from_portrait_to_landscape() {
        // Portrait phones (375..=412 px viewport minus 20 px scroll padding = 355..=392 px).
        assert_eq!(sheet_grid_columns(355.0), 7);
        assert_eq!(sheet_grid_columns(370.0), 7);
        assert_eq!(sheet_grid_columns(392.0), 7);
        // Landscape phones.
        assert_eq!(sheet_grid_columns(780.0), 15);
        assert_eq!(sheet_grid_columns(895.0), 17);
        // Degenerate inputs fall back to 7.
        assert_eq!(sheet_grid_columns(0.0), 7);
        assert_eq!(sheet_grid_columns(-10.0), 7);
        assert_eq!(sheet_grid_columns(f64::NAN), 7);
        assert_eq!(sheet_grid_columns(f64::INFINITY), 7);
    }

    #[test]
    fn a_skin_tone_drawn_beside_its_emoji_is_noticed_by_the_way_of_the_pen() {
        // Measured in Chromium at 16 pixels: Noto Color Emoji moves the pen by 20 pixels for an
        // emoji, with a skin tone or without. Unifont, which stands in for an emoji that Noto does
        // not know, moves it by 16 for the emoji and by 16 for the patch.
        let single = 20.0;
        let toned = "\u{1FAF9}\u{1F3FB}";
        assert!(tone_stands_beside(toned, single, 32.0));
        assert!(tone_stands_beside(toned, single, single * 2.0));
        assert!(!tone_stands_beside("👍🏻", single, single));
        // Without a skin tone, or as part of a longer sequence, the width says nothing here.
        assert!(!tone_stands_beside("\u{1FAF9}", single, single * 2.0));
        assert!(!tone_stands_beside("👩🏻\u{200D}🚀", single, single * 2.0));
        // A browser that does not tell a width leaves the emoji where it is.
        for unknown in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(!tone_stands_beside(toned, unknown, single * 2.0));
        }
        assert!(!tone_stands_beside(toned, single, f64::NAN));
        assert!(!tone_stands_beside(toned, single, f64::INFINITY));
    }

    #[test]
    fn tofu_filter_hides_notdef_keeps_ink_preserves_flags_and_fails_open() {
        let mut tofu_buf = solid_rgba(16, 16, [0, 0, 0, 0]);
        // Draw a small box outline for `.notdef` tofu baseline.
        for y in 2..14u32 {
            for x in 4..12u32 {
                if x == 4 || x == 11 || y == 2 || y == 13 {
                    let i = ((y * 16 + x) * 4) as usize;
                    tofu_buf[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
                }
            }
        }
        let mut double_tofu_buf = solid_rgba(16, 16, [0, 0, 0, 0]);
        for x_off in [1u32, 9u32] {
            for y in 2..14u32 {
                for x in x_off..x_off + 6 {
                    if x == x_off || x == x_off + 5 || y == 2 || y == 13 {
                        let i = ((y * 16 + x) * 4) as usize;
                        double_tofu_buf[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
                    }
                }
            }
        }
        let tofu = probe_from_rgba(&tofu_buf, 16, 16);
        let double_tofu = probe_from_rgba(&double_tofu_buf, 16, 16);
        let identical = probe_from_rgba(&tofu_buf, 16, 16);
        let double_identical = probe_from_rgba(&double_tofu_buf, 16, 16);
        let blank = probe_from_rgba(&solid_rgba(16, 16, [0, 0, 0, 0]), 16, 16);
        let distinct = probe_from_rgba(&solid_rgba(16, 16, [255, 200, 0, 255]), 16, 16);

        // Tofu match and blank glyph are hidden.
        assert!(should_hide_glyph(
            "\u{1FAEB}",
            true,
            Some(&tofu),
            Some(&double_tofu),
            Some(&identical),
            20.0,
            20.0
        ));
        assert!(should_hide_glyph(
            "\u{1FAEB}",
            true,
            Some(&tofu),
            Some(&double_tofu),
            Some(&blank),
            20.0,
            20.0
        ));

        // Double `.notdef` box pair (`[X][X]`) is hidden even when narrower than 1.75 em.
        assert!(should_hide_glyph(
            "\u{1FAF9}\u{1F3FB}",
            true,
            Some(&tofu),
            Some(&double_tofu),
            Some(&double_identical),
            20.0,
            23.0
        ));

        // Distinct colored glyph stays visible.
        assert!(!should_hide_glyph(
            "😀",
            true,
            Some(&tofu),
            Some(&double_tofu),
            Some(&distinct),
            20.0,
            22.0
        ));

        // Uncomposed wide ZWJ sequence (> 1.75x em width) is hidden; normal ZWJ stays.
        let zwj = "👨\u{200D}🚀";
        assert!(should_hide_glyph(
            zwj,
            true,
            Some(&tofu),
            Some(&double_tofu),
            Some(&distinct),
            20.0,
            40.0
        ));
        assert!(!should_hide_glyph(
            zwj,
            true,
            Some(&tofu),
            Some(&double_tofu),
            Some(&distinct),
            20.0,
            24.0
        ));

        // Uncomposed wide skin-tone fallback (`[base][swatch]`) is hidden; normal toned emoji stays.
        let toned = "\u{1FAF9}\u{1F3FB}";
        assert!(has_skin_tone_modifier(toned));
        assert!(!has_skin_tone_modifier("😀"));
        assert!(should_hide_glyph(
            toned,
            true,
            Some(&tofu),
            Some(&double_tofu),
            Some(&distinct),
            20.0,
            40.0
        ));
        assert!(!should_hide_glyph(
            "👍🏻",
            true,
            Some(&tofu),
            Some(&double_tofu),
            Some(&distinct),
            20.0,
            22.0
        ));

        // Regional-indicator flags are ALWAYS preserved even if probe matches tofu or blank.
        assert!(is_regional_indicator_flag("🇺🇸"));
        assert!(is_regional_indicator_flag("🇩🇪"));
        assert!(!is_regional_indicator_flag("😀"));
        assert!(!should_hide_glyph(
            "🇺🇸",
            true,
            Some(&tofu),
            Some(&double_tofu),
            Some(&identical),
            20.0,
            20.0
        ));
        assert!(!should_hide_glyph(
            "🇩🇪",
            true,
            Some(&tofu),
            Some(&double_tofu),
            Some(&blank),
            20.0,
            20.0
        ));

        // Fail-open when canvas baseline or sample is unavailable or blank.
        assert!(!should_hide_glyph(
            "\u{1FAEB}",
            true,
            None,
            Some(&double_tofu),
            Some(&identical),
            20.0,
            20.0
        ));
        assert!(!should_hide_glyph(
            "\u{1FAEB}",
            true,
            Some(&tofu),
            Some(&double_tofu),
            None,
            20.0,
            20.0
        ));
        assert!(!should_hide_glyph(
            "\u{1FAEB}",
            true,
            Some(&blank),
            Some(&double_tofu),
            Some(&double_identical),
            20.0,
            20.0
        ));
    }

    #[test]
    fn a_glyph_that_draws_nothing_is_hidden_also_where_the_missing_glyph_draws_nothing() {
        let nothing = probe_from_rgba(&solid_rgba(16, 16, [0, 0, 0, 0]), 16, 16);
        let smiley = probe_from_rgba(&solid_rgba(16, 16, [255, 200, 0, 255]), 16, 16);
        let hidden = |glyph: &str, canvas_draws: bool, reference: Option<&GlyphProbe>, probe| {
            should_hide_glyph(glyph, canvas_draws, reference, reference, probe, 20.0, 20.0)
        };
        for reference in [Some(&nothing), None] {
            assert!(hidden("\u{1FAEB}", true, reference, Some(&nothing)));
            assert!(!hidden("😀", true, reference, Some(&smiley)));
            // A sequence with nothing to compare it to stays, however wide it is.
            assert!(!should_hide_glyph(
                "👨\u{200D}🚀",
                true,
                reference,
                reference,
                Some(&smiley),
                20.0,
                40.0
            ));
            assert!(!hidden("🇩🇪", true, reference, Some(&nothing)));
            assert!(!hidden("\u{1FAEB}", true, reference, None));
            // A canvas that gives nothing at all, as a browser may that guards against
            // fingerprinting, hides nothing.
            assert!(!hidden("😀", false, reference, Some(&nothing)));
        }
    }

    #[test]
    fn probe_from_rgba_rect_slices_strip_cells_accurately() {
        // 3 cells of 4×2 inside a 12×2 strip: cell 0 empty, cell 1 pixel at (1, 0),
        // cell 2 pixels at (0..3, 1).
        let stride_w = 12u32;
        let height = 2u32;
        let mut strip = solid_rgba(stride_w, height, [0, 0, 0, 0]);
        let set_px = |buf: &mut [u8], x: u32, y: u32, px: [u8; 4]| {
            let idx = ((y * stride_w + x) * 4) as usize;
            buf[idx..idx + 4].copy_from_slice(&px);
        };
        set_px(&mut strip, 4 + 1, 0, [255, 100, 0, 255]);
        set_px(&mut strip, 8, 1, [0, 200, 255, 255]);
        set_px(&mut strip, 8 + 2, 1, [0, 200, 255, 255]);

        let c0 = probe_from_rgba_rect(&strip, stride_w, 0, 0, 4, 2);
        let c1 = probe_from_rgba_rect(&strip, stride_w, 4, 0, 4, 2);
        let c2 = probe_from_rgba_rect(&strip, stride_w, 8, 0, 4, 2);

        assert_eq!(c0.ink_pixels, 0);
        assert_eq!((c0.min_x, c0.max_x, c0.min_y, c0.max_y), (0, 0, 0, 0));
        assert_eq!(c1.ink_pixels, 1);
        assert_eq!((c1.min_x, c1.max_x, c1.min_y, c1.max_y), (1, 1, 0, 0));
        assert_eq!(c2.ink_pixels, 2);
        assert_eq!((c2.min_x, c2.max_x, c2.min_y, c2.max_y), (0, 2, 1, 1));
        assert_ne!(c1.hash, c2.hash);
    }

    #[test]
    fn resolve_visible_selection_never_picks_hidden_index() {
        assert_eq!(resolve_visible_selection(&[2, 5, 9], 5), Some(5));
        assert_eq!(resolve_visible_selection(&[2, 5, 9], 0), Some(2));
        assert_eq!(resolve_visible_selection(&[], 0), None);
    }

    #[test]
    fn route_picker_key_handles_targets_modes_and_shift_multi_insert() {
        let base = PickerKeyCtx {
            ctrl: false,
            alt: false,
            meta: false,
            shift: false,
            target: PickerKeyTarget::Overlay,
            query_empty: true,
            react_mode: false,
            sheet_mode: false,
        };
        assert_eq!(
            route_picker_key(
                "Escape",
                PickerKeyCtx {
                    target: PickerKeyTarget::Search,
                    query_empty: false,
                    ..base
                }
            ),
            PickerKeyAction::Close
        );
        assert_eq!(
            route_picker_key(
                "Enter",
                PickerKeyCtx {
                    target: PickerKeyTarget::Search,
                    query_empty: false,
                    ..base
                }
            ),
            PickerKeyAction::PickSelected { keep_open: false }
        );
        assert_eq!(
            route_picker_key(
                "Enter",
                PickerKeyCtx {
                    shift: true,
                    target: PickerKeyTarget::Search,
                    query_empty: false,
                    ..base
                }
            ),
            PickerKeyAction::PickSelected { keep_open: true }
        );
        assert_eq!(
            route_picker_key(
                "Enter",
                PickerKeyCtx {
                    sheet_mode: true,
                    ..base
                }
            ),
            PickerKeyAction::PickSelected { keep_open: true }
        );
        assert_eq!(
            route_picker_key(
                "Enter",
                PickerKeyCtx {
                    shift: true,
                    react_mode: true,
                    sheet_mode: true,
                    ..base
                }
            ),
            PickerKeyAction::PickSelected { keep_open: false }
        );
        // Focused buttons (Done/Cancel, tabs, pack toggle) keep native Enter/Space.
        for key in ["Enter", " "] {
            assert_eq!(
                route_picker_key(
                    key,
                    PickerKeyCtx {
                        target: PickerKeyTarget::Button,
                        react_mode: true,
                        ..base
                    }
                ),
                PickerKeyAction::Native
            );
        }
        // Focused tile picks THAT tile index (and preserves Shift+Enter multi-insert).
        assert_eq!(
            route_picker_key(
                "Enter",
                PickerKeyCtx {
                    target: PickerKeyTarget::Tile(42),
                    shift: true,
                    ..base
                }
            ),
            PickerKeyAction::PickIndex {
                index: 42,
                keep_open: true
            }
        );
        assert_eq!(
            route_picker_key(
                "Enter",
                PickerKeyCtx {
                    target: PickerKeyTarget::Tile(42),
                    react_mode: true,
                    shift: true,
                    ..base
                }
            ),
            PickerKeyAction::PickIndex {
                index: 42,
                keep_open: false
            }
        );
        // Tab / Shift+Tab stay normal browser focus navigation everywhere.
        for shift in [false, true] {
            for target in [
                PickerKeyTarget::Search,
                PickerKeyTarget::Overlay,
                PickerKeyTarget::Tile(7),
                PickerKeyTarget::Button,
            ] {
                assert_eq!(
                    route_picker_key(
                        "Tab",
                        PickerKeyCtx {
                            shift,
                            target,
                            ..base
                        }
                    ),
                    PickerKeyAction::Native
                );
            }
        }
        assert_eq!(
            route_picker_key(
                "ArrowLeft",
                PickerKeyCtx {
                    target: PickerKeyTarget::Search,
                    query_empty: false,
                    ..base
                }
            ),
            PickerKeyAction::Native
        );
        assert_eq!(
            route_picker_key(
                "ArrowLeft",
                PickerKeyCtx {
                    target: PickerKeyTarget::Search,
                    query_empty: true,
                    ..base
                }
            ),
            PickerKeyAction::MoveGrid { dx: -1, dy: 0 }
        );
        assert_eq!(
            route_picker_key(
                "ArrowLeft",
                PickerKeyCtx {
                    alt: true,
                    target: PickerKeyTarget::Search,
                    query_empty: false,
                    ..base
                }
            ),
            PickerKeyAction::StepCategory(-1)
        );
        assert_eq!(
            route_picker_key("ArrowRight", PickerKeyCtx { alt: true, ..base }),
            PickerKeyAction::StepCategory(1)
        );
        assert_eq!(
            route_picker_key(
                "ArrowLeft",
                PickerKeyCtx {
                    alt: true,
                    ctrl: true,
                    ..base
                }
            ),
            PickerKeyAction::Native
        );
    }

    #[test]
    fn scroll_spy_tracks_active_section() {
        let tops = [
            (0.0, EmojiCategory::Recent),
            (120.0, EmojiCategory::SmileysAndEmotion),
            (460.0, EmojiCategory::AnimalsAndNature),
        ];
        assert_eq!(
            active_scroll_spy_section(&tops, 0.0, false),
            Some(EmojiCategory::Recent)
        );
        assert_eq!(
            active_scroll_spy_section(&tops, 95.0, false),
            Some(EmojiCategory::SmileysAndEmotion)
        );
        assert_eq!(
            active_scroll_spy_section(&tops, 440.0, false),
            Some(EmojiCategory::AnimalsAndNature)
        );
        // Short trailing section clamped at bottom still selects the last section.
        assert_eq!(
            active_scroll_spy_section(&tops, 95.0, true),
            Some(EmojiCategory::AnimalsAndNature)
        );
        assert_eq!(active_scroll_spy_section(&[], 0.0, false), None);
    }

    #[test]
    fn custom_fallback_label_uses_two_alnum_chars() {
        assert_eq!(custom_fallback_label("partyblob"), "pa");
        assert_eq!(custom_fallback_label(":hi:"), "hi");
        assert_eq!(custom_fallback_label("_!"), "::");
    }

    #[test]
    fn an_emoji_added_twice_is_said_with_other_words_the_second_time() {
        assert_eq!(picked_words("grinning face", 1), "grinning face added");
        assert_eq!(
            picked_words("grinning face", 2),
            "grinning face added, 2 times"
        );
    }
}
