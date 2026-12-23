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

/// Summarizes an RGBA buffer (alpha > 16 counts as ink) for tofu baseline comparison.
pub fn probe_from_rgba(rgba: &[u8], width: u32, height: u32) -> GlyphProbe {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = FNV_OFFSET;
    let mut ink_pixels = 0usize;
    let mut min_x = u32::MAX;
    let mut max_x = 0u32;
    let mut min_y = u32::MAX;
    let mut max_y = 0u32;
    let row_bytes = (width as usize).saturating_mul(4);
    for y in 0..height {
        let row_start = (y as usize).saturating_mul(row_bytes);
        for x in 0..width {
            let idx = row_start.saturating_add((x as usize).saturating_mul(4));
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
        width,
        height,
        ink_pixels,
        hash,
        min_x,
        max_x,
        min_y,
        max_y,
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

/// Decides whether a Unicode emoji should be hidden from the browser picker.
///
/// Fails open whenever probing is unavailable or the `.notdef` baseline is blank, and
/// always preserves regional-indicator flags.
pub fn should_hide_glyph(
    glyph: &str,
    tofu_baseline: Option<&GlyphProbe>,
    probe: Option<&GlyphProbe>,
    single_em_w: f64,
    rendered_w: f64,
) -> bool {
    if is_regional_indicator_flag(glyph) {
        return false;
    }
    let (Some(tofu), Some(sample)) = (tofu_baseline, probe) else {
        return false;
    };
    if tofu.ink_pixels == 0 {
        return false;
    }
    if sample.ink_pixels == 0 {
        return true;
    }
    if sample == tofu {
        return true;
    }
    if glyph.contains('\u{200D}')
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

/// Keyboard routing decision for `#emoji-overlay` and `#emoji-search`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerKeyAction {
    Close,
    PickSelected { keep_open: bool },
    MoveGrid { dx: isize, dy: isize },
    StepCategory(i32),
    TogglePackGlobal,
    Native,
}

/// Context for [`route_picker_key`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PickerKeyCtx {
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
    pub shift: bool,
    pub in_search: bool,
    pub query_empty: bool,
    pub react_mode: bool,
    pub sheet_mode: bool,
    pub can_toggle_pack: bool,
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
    match key {
        "Escape" => PickerKeyAction::Close,
        "Enter" => PickerKeyAction::PickSelected {
            keep_open: !ctx.react_mode && (ctx.shift || ctx.sheet_mode),
        },
        "Tab" if ctx.can_toggle_pack => PickerKeyAction::TogglePackGlobal,
        "ArrowUp" => PickerKeyAction::MoveGrid { dx: 0, dy: -1 },
        "ArrowDown" => PickerKeyAction::MoveGrid { dx: 0, dy: 1 },
        "ArrowLeft" if !ctx.in_search || ctx.query_empty => {
            PickerKeyAction::MoveGrid { dx: -1, dy: 0 }
        }
        "ArrowRight" if !ctx.in_search || ctx.query_empty => {
            PickerKeyAction::MoveGrid { dx: 1, dy: 0 }
        }
        _ => PickerKeyAction::Native,
    }
}

/// Resolves the active section index for scroll-spy given `(section_top, section_category)`
/// pairs and the container's current `scroll_top`.
pub fn active_scroll_spy_section(
    tops: &[(f64, EmojiCategory)],
    scroll_top: f64,
) -> Option<EmojiCategory> {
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
        let tofu = probe_from_rgba(&tofu_buf, 16, 16);
        let identical = probe_from_rgba(&tofu_buf, 16, 16);
        let blank = probe_from_rgba(&solid_rgba(16, 16, [0, 0, 0, 0]), 16, 16);
        let distinct = probe_from_rgba(&solid_rgba(16, 16, [255, 200, 0, 255]), 16, 16);

        // Tofu match and blank glyph are hidden.
        assert!(should_hide_glyph(
            "\u{1FAEB}",
            Some(&tofu),
            Some(&identical),
            20.0,
            20.0
        ));
        assert!(should_hide_glyph(
            "\u{1FAEB}",
            Some(&tofu),
            Some(&blank),
            20.0,
            20.0
        ));

        // Distinct colored glyph stays visible.
        assert!(!should_hide_glyph(
            "😀",
            Some(&tofu),
            Some(&distinct),
            20.0,
            22.0
        ));

        // Uncomposed wide ZWJ sequence (> 1.75x em width) is hidden; normal ZWJ stays.
        let zwj = "👨\u{200D}🚀";
        assert!(should_hide_glyph(
            zwj,
            Some(&tofu),
            Some(&distinct),
            20.0,
            40.0
        ));
        assert!(!should_hide_glyph(
            zwj,
            Some(&tofu),
            Some(&distinct),
            20.0,
            24.0
        ));

        // Regional-indicator flags are ALWAYS preserved even if probe matches tofu or blank.
        assert!(is_regional_indicator_flag("🇺🇸"));
        assert!(is_regional_indicator_flag("🇩🇪"));
        assert!(!is_regional_indicator_flag("😀"));
        assert!(!should_hide_glyph(
            "🇺🇸",
            Some(&tofu),
            Some(&identical),
            20.0,
            20.0
        ));
        assert!(!should_hide_glyph(
            "🇩🇪",
            Some(&tofu),
            Some(&blank),
            20.0,
            20.0
        ));

        // Fail-open when canvas baseline or sample is unavailable or blank.
        assert!(!should_hide_glyph(
            "\u{1FAEB}",
            None,
            Some(&identical),
            20.0,
            20.0
        ));
        assert!(!should_hide_glyph(
            "\u{1FAEB}",
            Some(&tofu),
            None,
            20.0,
            20.0
        ));
        assert!(!should_hide_glyph(
            "\u{1FAEB}",
            Some(&blank),
            Some(&blank),
            20.0,
            20.0
        ));
    }

    #[test]
    fn route_picker_key_handles_modes_and_shift_multi_insert() {
        let base = PickerKeyCtx {
            ctrl: false,
            alt: false,
            meta: false,
            shift: false,
            in_search: false,
            query_empty: true,
            react_mode: false,
            sheet_mode: false,
            can_toggle_pack: false,
        };
        assert_eq!(
            route_picker_key(
                "Escape",
                PickerKeyCtx {
                    in_search: true,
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
                    in_search: true,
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
                    in_search: true,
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
        assert_eq!(
            route_picker_key(
                "Tab",
                PickerKeyCtx {
                    can_toggle_pack: true,
                    ..base
                }
            ),
            PickerKeyAction::TogglePackGlobal
        );
        assert_eq!(
            route_picker_key(
                "ArrowLeft",
                PickerKeyCtx {
                    in_search: true,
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
                    in_search: true,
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
                    in_search: true,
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
            active_scroll_spy_section(&tops, 0.0),
            Some(EmojiCategory::Recent)
        );
        assert_eq!(
            active_scroll_spy_section(&tops, 95.0),
            Some(EmojiCategory::SmileysAndEmotion)
        );
        assert_eq!(
            active_scroll_spy_section(&tops, 440.0),
            Some(EmojiCategory::AnimalsAndNature)
        );
        assert_eq!(active_scroll_spy_section(&[], 0.0), None);
    }

    #[test]
    fn custom_fallback_label_uses_two_alnum_chars() {
        assert_eq!(custom_fallback_label("partyblob"), "pa");
        assert_eq!(custom_fallback_label(":hi:"), "hi");
        assert_eq!(custom_fallback_label("_!"), "::");
    }
}
