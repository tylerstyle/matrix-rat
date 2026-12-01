//! Phone key bar drawn in the grid (` ☰   Esc Tab Ctrl Alt  ←  ↑  ↓  →  Paste`).
//!
//! Shown only when `App::key_bar_visible()` is true (coarse-pointer browsers or
//! `mr.keybar=always`). Always sits in a 3-row band (54 px) with 1-row inert margins
//! above and below whenever the chat fits it (popups included, so the composer keeps its
//! full box and border), degrading gracefully on short screens before falling back above
//! the status line on views without a composer (room list, login, no chat, or tiny
//! landscape screens).
//!
//! Order left to right (3.2 b): `☰` on the far left away from the bottom-right Send
//! block, `Esc Tab Ctrl Alt` at their letter widths, the four rectangular `← ↑ ↓ →` arrow
//! tiles, and `Paste`/`Pst` anchored flush right above Send (dimmed and inert when no
//! text target is focused while keeping its reserved width so keys never shift
//! horizontally on focus changes). There is no Submit key on the phone bar: the composer
//! uses its dedicated `6×3` Send block, one-line/secret fields submit on soft-keyboard
//! Enter, and dialogs keep their own buttons.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::hit::HitId;
use crate::app::App;
use crate::keybar::{BarKey, LatchState};
use crate::text::width;
use crate::theme::{Role, Theme};

/// Compact 1-cell menu glyph used when the 2-cell `☰` must shrink (step 8 of the narrow
/// cascade); natively 1 cell wide in the bundled DejaVu Sans Mono font (`U+2261`).
pub const COMPACT_PALETTE_GLYPH: &str = "≡";
/// Padded 4-cell palette tile used at `>= 41` columns (`" ☰ "` = 4×3 = 36×54 px).
const WIDE_PALETTE_LABEL: &str = " ☰ ";

/// One placed key on the key-bar row.
#[derive(Debug, Clone)]
struct PlacedKey {
    key: BarKey,
    text: String,
    x: u16,
    w: u16,
    style: Style,
    interactive: bool,
}

/// Dimmed style for the inert `Paste` key when no text target is focused: matches the
/// other key-bar chips' surface background where present, avoids `fg == bg` in every
/// theme (including `terminal`, 256-colour, and `NO_COLOR`), and carries `Modifier::DIM`.
pub(super) fn disabled_paste_style(theme: &Theme) -> Style {
    let base = theme.style(Role::Reaction);
    if let Some(bg) = base.bg.filter(|&c| c != Color::Reset) {
        let fg = theme
            .style(Role::Muted)
            .fg
            .filter(|&c| c != bg && c != Color::Reset)
            .or_else(|| theme.style(Role::Text).fg.filter(|&c| c != bg))
            .unwrap_or(Color::Reset);
        Style::new().fg(fg).bg(bg).add_modifier(Modifier::DIM)
    } else if base.add_modifier.contains(Modifier::REVERSED) {
        Style::new().add_modifier(Modifier::REVERSED | Modifier::DIM)
    } else {
        let text_bg = theme.style(Role::Text).bg;
        let fg = theme
            .style(Role::Muted)
            .fg
            .filter(|&c| Some(c) != text_bg)
            .unwrap_or(Color::Reset);
        Style::new().fg(fg).add_modifier(Modifier::DIM)
    }
}

fn key_style(
    theme: &Theme,
    key: BarKey,
    latch: crate::keybar::ModifierLatch,
    paste_enabled: bool,
) -> Style {
    match key {
        BarKey::Ctrl => modifier_style(theme, latch.ctrl),
        BarKey::Alt => modifier_style(theme, latch.alt),
        BarKey::Paste if !paste_enabled => disabled_paste_style(theme),
        BarKey::Paste
        | BarKey::Esc
        | BarKey::Tab
        | BarKey::Left
        | BarKey::Up
        | BarKey::Down
        | BarKey::Right
        | BarKey::Palette => theme.style(Role::Reaction),
    }
}

pub(super) fn modifier_style(theme: &Theme, state: LatchState) -> Style {
    match state {
        LatchState::Off => theme.style(Role::Reaction),
        // Latched: armed for one key — bold accent text on the elevated chip surface
        // (distinct from plain Off, without inversion or underline).
        LatchState::Latched => theme.style(Role::ReactionOwn),
        // Locked: held across keys — solid inverted accent block with underline so it is
        // unmistakably different from Latched in every theme, 256-colour, and NO_COLOR.
        LatchState::Locked => theme
            .style(Role::StatusKey)
            .add_modifier(Modifier::REVERSED | Modifier::UNDERLINED),
    }
}

fn arrow_text(key: BarKey, arrow_w: usize) -> String {
    let sym = key.fixed_label();
    if arrow_w >= 3 {
        let left_pad = (arrow_w - 1) / 2;
        let right_pad = arrow_w - 1 - left_pad;
        format!("{}{sym}{}", " ".repeat(left_pad), " ".repeat(right_pad))
    } else if arrow_w == 2 {
        format!(" {sym}")
    } else {
        sym.to_owned()
    }
}

/// Computes horizontal placement for all visible keys inside `area` (`width` columns).
///
/// The layout and shrink cascade always assume `Paste` is present so keys never shift
/// horizontally when a text target gains or loses focus (`paste_enabled` affects only
/// `Paste`'s style and interactivity).
///
/// Full layout width (54 columns):
/// - `" ☰ "` (4) + 2-col gap + `Esc Tab Ctrl Alt` (16) + 2-col gap + 4×5-col arrows with
///   1-col gaps (23) + 2-col gap + `Paste` (5) = **54 columns**.
///
/// When `area.width` is narrower, shrinks strictly in this order and stops as soon as it
/// fits:
/// 1. `alt_gap = 1`, `paste_gap = 1` (52 cols)
/// 2. `arrow_w = 4` (48 cols)
/// 3. `pal_gap = 1` (47 cols)
/// 4. `Paste` -> `Pst` (5 -> 3 cols; 45 cols)
/// 5. `arrow_w = 3` (41 cols)
/// 6. `" ☰ "` (4 cols) -> `"☰"` (2 cols; 39 cols)
/// 7. `arrow_w = 2` (35 cols)
/// 8. `"☰"` (2 cols) -> `"≡"` (1 col; 34 cols)
/// 9. `arrow_w = 1` (`← ↑ ↓ →`, 30..=33 cols; restores `"☰"` if `>= 31` cols, else `"≡"`). All 10 keys stay.
/// 10. Drop `Tab` (26..=29 cols; `"☰"` if `>= 27` cols, else `"≡"`). Covers OnePlus 23-24 px (26-27 cols).
/// 11. Drop `Ctrl` (21..=25 cols; `"☰"` if `>= 22` cols, else `"≡"`).
/// 12. Drop `Alt` (17..=20 cols; `"☰"` if `>= 18` cols, else `"≡"`).
/// 13. Drop `Pst` (`< 17` cols; `"☰"` if `>= 14` cols, else `"≡"`).
///
/// `Paste`/`Pst` sits flush at the right edge when present.
fn layout_keys(
    area: Rect,
    paste_enabled: bool,
    theme: &Theme,
    latch: crate::keybar::ModifierLatch,
) -> Vec<PlacedKey> {
    let avail = usize::from(area.width);
    if avail == 0 {
        return Vec::new();
    }

    let mut pal_label: &'static str = WIDE_PALETTE_LABEL; // " ☰ " (width 4)
    let mut pal_gap: usize = 2;
    let mut alt_gap: usize = 2;
    let mut arrow_w: usize = 5;
    let mut paste_label: Option<&'static str> = Some("Paste");
    let mut paste_gap: usize = 2;
    let mut show_tab = true;
    let mut show_ctrl = true;
    let mut show_alt = true;

    let core_width = |tab: bool, ctrl: bool, alt: bool| -> usize {
        // Esc (3) + optional 1-col gap + label for each modifier kept.
        3 + usize::from(tab) * 4 + usize::from(ctrl) * 5 + usize::from(alt) * 4
    };

    let needed = |pal_lbl: &str,
                  pal_g: usize,
                  alt_g: usize,
                  a_w: usize,
                  p_lbl: Option<&str>,
                  p_g: usize,
                  tab: bool,
                  ctrl: bool,
                  alt: bool|
     -> usize {
        let arrows_part = 4 * a_w + 3;
        let p_part = p_lbl.map_or(0, |l| p_g + width(l));
        width(pal_lbl) + pal_g + core_width(tab, ctrl, alt) + alt_g + arrows_part + p_part
    };

    // Step 1: alt_gap = 1, paste_gap = 1 (52 cols)
    if needed(
        pal_label,
        pal_gap,
        alt_gap,
        arrow_w,
        paste_label,
        paste_gap,
        show_tab,
        show_ctrl,
        show_alt,
    ) > avail
    {
        alt_gap = 1;
        paste_gap = 1;
    }
    // Step 2: arrow_w = 4 (48 cols)
    if needed(
        pal_label,
        pal_gap,
        alt_gap,
        arrow_w,
        paste_label,
        paste_gap,
        show_tab,
        show_ctrl,
        show_alt,
    ) > avail
    {
        arrow_w = 4;
    }
    // Step 3: pal_gap = 1 (47 cols)
    if needed(
        pal_label,
        pal_gap,
        alt_gap,
        arrow_w,
        paste_label,
        paste_gap,
        show_tab,
        show_ctrl,
        show_alt,
    ) > avail
    {
        pal_gap = 1;
    }
    // Step 4: Paste -> Pst (45 cols)
    if needed(
        pal_label,
        pal_gap,
        alt_gap,
        arrow_w,
        paste_label,
        paste_gap,
        show_tab,
        show_ctrl,
        show_alt,
    ) > avail
    {
        paste_label = Some("Pst");
    }
    // Step 5: arrow_w = 3 (41 cols)
    if needed(
        pal_label,
        pal_gap,
        alt_gap,
        arrow_w,
        paste_label,
        paste_gap,
        show_tab,
        show_ctrl,
        show_alt,
    ) > avail
    {
        arrow_w = 3;
    }
    // Step 6: " ☰ " (4) -> "☰" (2) (39 cols)
    if needed(
        pal_label,
        pal_gap,
        alt_gap,
        arrow_w,
        paste_label,
        paste_gap,
        show_tab,
        show_ctrl,
        show_alt,
    ) > avail
    {
        pal_label = BarKey::Palette.fixed_label();
    }
    // Step 7: arrow_w = 2 (35 cols)
    if needed(
        pal_label,
        pal_gap,
        alt_gap,
        arrow_w,
        paste_label,
        paste_gap,
        show_tab,
        show_ctrl,
        show_alt,
    ) > avail
    {
        arrow_w = 2;
    }
    // Step 8: "☰" (2) -> "≡" (1) (34 cols)
    if needed(
        pal_label,
        pal_gap,
        alt_gap,
        arrow_w,
        paste_label,
        paste_gap,
        show_tab,
        show_ctrl,
        show_alt,
    ) > avail
    {
        pal_label = COMPACT_PALETTE_GLYPH;
    }
    // Steps 9..=13 (< 34 cols): shrink arrows to 1 cell first, then drop Tab, Ctrl, Alt,
    // and finally Pst, preferring 2-col "☰" whenever it fits without dropping another key.
    let pick_pal =
        |a_w: usize, p_lbl: Option<&str>, p_g: usize, tab: bool, ctrl: bool, alt: bool| {
            let wide_pal = BarKey::Palette.fixed_label();
            if needed(wide_pal, pal_gap, alt_gap, a_w, p_lbl, p_g, tab, ctrl, alt) <= avail {
                wide_pal
            } else {
                COMPACT_PALETTE_GLYPH
            }
        };
    if needed(
        pal_label,
        pal_gap,
        alt_gap,
        arrow_w,
        paste_label,
        paste_gap,
        show_tab,
        show_ctrl,
        show_alt,
    ) > avail
    {
        arrow_w = 1;
        pal_label = pick_pal(
            arrow_w,
            paste_label,
            paste_gap,
            show_tab,
            show_ctrl,
            show_alt,
        );
    }
    if needed(
        pal_label,
        pal_gap,
        alt_gap,
        arrow_w,
        paste_label,
        paste_gap,
        show_tab,
        show_ctrl,
        show_alt,
    ) > avail
    {
        show_tab = false;
        pal_label = pick_pal(
            arrow_w,
            paste_label,
            paste_gap,
            show_tab,
            show_ctrl,
            show_alt,
        );
    }
    if needed(
        pal_label,
        pal_gap,
        alt_gap,
        arrow_w,
        paste_label,
        paste_gap,
        show_tab,
        show_ctrl,
        show_alt,
    ) > avail
    {
        show_ctrl = false;
        pal_label = pick_pal(
            arrow_w,
            paste_label,
            paste_gap,
            show_tab,
            show_ctrl,
            show_alt,
        );
    }
    if needed(
        pal_label,
        pal_gap,
        alt_gap,
        arrow_w,
        paste_label,
        paste_gap,
        show_tab,
        show_ctrl,
        show_alt,
    ) > avail
    {
        show_alt = false;
        pal_label = pick_pal(
            arrow_w,
            paste_label,
            paste_gap,
            show_tab,
            show_ctrl,
            show_alt,
        );
    }
    if needed(
        pal_label,
        pal_gap,
        alt_gap,
        arrow_w,
        paste_label,
        paste_gap,
        show_tab,
        show_ctrl,
        show_alt,
    ) > avail
    {
        paste_label = None;
        paste_gap = 0;
        pal_label = pick_pal(
            arrow_w,
            paste_label,
            paste_gap,
            show_tab,
            show_ctrl,
            show_alt,
        );
    }

    let paste_w = paste_label.map_or(0, width);
    let paste_reserve = if paste_w > 0 && paste_w + paste_gap < avail {
        paste_w + paste_gap
    } else {
        0
    };
    let left_limit = avail.saturating_sub(paste_reserve);

    let mut entries: Vec<(BarKey, String, usize)> = Vec::with_capacity(9);
    entries.push((BarKey::Palette, pal_label.to_owned(), 0));
    entries.push((BarKey::Esc, BarKey::Esc.fixed_label().to_owned(), pal_gap));
    if show_tab {
        entries.push((BarKey::Tab, BarKey::Tab.fixed_label().to_owned(), 1));
    }
    if show_ctrl {
        entries.push((BarKey::Ctrl, BarKey::Ctrl.fixed_label().to_owned(), 1));
    }
    if show_alt {
        entries.push((BarKey::Alt, BarKey::Alt.fixed_label().to_owned(), 1));
    }
    entries.push((BarKey::Left, arrow_text(BarKey::Left, arrow_w), alt_gap));
    for arrow in [BarKey::Up, BarKey::Down, BarKey::Right] {
        entries.push((arrow, arrow_text(arrow, arrow_w), 1));
    }

    let mut placed: Vec<PlacedKey> = Vec::with_capacity(entries.len() + 1);
    let mut x = 0usize;
    for (idx, (key, text, gap_before)) in entries.into_iter().enumerate() {
        let gap = if idx == 0 { 0 } else { gap_before };
        let w = width(&text);
        if x + gap + w > left_limit {
            break;
        }
        x += gap;
        placed.push(PlacedKey {
            key,
            text,
            x: area.x + x as u16,
            w: w as u16,
            style: key_style(theme, key, latch, paste_enabled),
            interactive: true,
        });
        x += w;
    }

    // Anchor Paste/Pst flush right whenever room allows.
    if let Some(lbl) = paste_label
        && paste_w <= avail
        && (x == 0 || x + paste_gap.max(1) + paste_w <= avail)
    {
        let paste_x = area.right().saturating_sub(paste_w as u16);
        placed.push(PlacedKey {
            key: BarKey::Paste,
            text: lbl.to_owned(),
            x: paste_x,
            w: paste_w as u16,
            style: key_style(theme, BarKey::Paste, latch, paste_enabled),
            interactive: paste_enabled,
        });
    }

    placed
}

/// Computes non-overlapping hit rectangles for interactive `placed` keys across `area`
/// (spanning `area.height`, i.e. all 3 tile rows or 1 row on compact screens).
///
/// Adjacent gaps of 1 or 2 cells are split between their neighbours (`prev_right +
/// gap.div_ceil(2)`) using the full `placed` layout so `→`'s right hit edge never shifts
/// when `Paste` is dimmed and inert (its omitted cells stay `HitId::Overlay`). Wider
/// empty spans (such as between `→` and flush-right `Paste` on wide viewports) give each
/// side at most 1 cell of overhang and leave the middle empty space as `HitId::Overlay`.
fn hit_rects(area: Rect, placed: &[PlacedKey]) -> Vec<(Rect, BarKey)> {
    let mut out = Vec::with_capacity(placed.len());
    for (idx, item) in placed.iter().enumerate() {
        if !item.interactive {
            continue;
        }
        let left = if idx == 0 {
            item.x
        } else {
            let prev = &placed[idx - 1];
            let prev_right = prev.x + prev.w;
            let gap = item.x.saturating_sub(prev_right);
            if gap == 0 {
                item.x
            } else if gap <= 2 {
                prev_right + gap.div_ceil(2)
            } else {
                item.x.saturating_sub(1)
            }
        };
        let right = if idx + 1 == placed.len() {
            (item.x + item.w).min(area.right())
        } else {
            let next = &placed[idx + 1];
            let item_right = item.x + item.w;
            let gap = next.x.saturating_sub(item_right);
            if gap == 0 {
                next.x
            } else if gap <= 2 {
                item_right + gap.div_ceil(2)
            } else {
                item_right + 1
            }
        };
        if right > left {
            out.push((Rect::new(left, area.y, right - left, area.height), item.key));
        }
    }
    out
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let row_bg = app.theme.style(Role::Text);
    // Clear any cells or DIM modifiers left from an overlay or dimmed backdrop on these rows.
    frame.render_widget(ratatui::widgets::Clear, area);
    frame.buffer_mut().set_style(area, row_bg);
    let blank_area = " ".repeat(usize::from(area.width));
    for y in area.y..area.bottom() {
        frame.render_widget(
            Line::from(Span::styled(blank_area.as_str(), row_bg)),
            Rect::new(area.x, y, area.width, 1),
        );
    }
    app.hits.add(area, HitId::Overlay);

    let paste = app.text_paste_available();
    let placed = layout_keys(area, paste, &app.theme, app.key_bar_latch);

    // Render each key tile across `area.height` (normally 3 rows, or 1 on tiny screens),
    // with blank top/bottom padding rows and the label vertically centred on the middle row.
    let mid_row = area.y + area.height / 2;
    for item in &placed {
        let tile_blank = " ".repeat(usize::from(item.w));
        for y in area.y..area.bottom() {
            let text = if y == mid_row {
                item.text.as_str()
            } else {
                tile_blank.as_str()
            };
            let row_rect = Rect::new(item.x, y, item.w, 1);
            frame.render_widget(Line::from(Span::styled(text, item.style)), row_rect);
        }
    }

    for (rect, key) in hit_rects(area, &placed) {
        app.hits.add(rect, HitId::KeyBar(key));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keybar::ModifierLatch;

    fn by_key(placed: &[PlacedKey], key: BarKey) -> &PlacedKey {
        placed
            .iter()
            .find(|p| p.key == key)
            .unwrap_or_else(|| panic!("missing {key:?} in {placed:?}"))
    }

    #[test]
    fn shrink_cascade_thresholds_and_order_with_and_without_paste() {
        let theme = Theme::builtin("rat-dark").unwrap();
        let latch = ModifierLatch::default();

        let gap_between = |placed: &[PlacedKey], a: BarKey, b: BarKey| -> u16 {
            let ka = by_key(placed, a);
            let kb = by_key(placed, b);
            kb.x - (ka.x + ka.w)
        };

        // >= 54 cols: full Option (b) layout (" ☰ "=4, pal_gap=2, CORE=16, alt_gap=2,
        // arrows=5, paste_gap>=2, Paste=5 flush right).
        for w in [60u16, 54] {
            let p = layout_keys(Rect::new(0, 0, w, 3), true, &theme, latch);
            assert_eq!(p.len(), 10);
            assert_eq!(p[0].key, BarKey::Palette);
            assert_eq!(p.last().unwrap().key, BarKey::Paste);
            assert_eq!(by_key(&p, BarKey::Palette).text, " ☰ ");
            assert_eq!(by_key(&p, BarKey::Palette).w, 4);
            assert_eq!(gap_between(&p, BarKey::Palette, BarKey::Esc), 2);
            assert_eq!(gap_between(&p, BarKey::Alt, BarKey::Left), 2);
            assert_eq!(by_key(&p, BarKey::Left).text, "  ←  ");
            assert_eq!(by_key(&p, BarKey::Left).w, 5);
            assert_eq!(by_key(&p, BarKey::Paste).text, "Paste");
            assert_eq!(by_key(&p, BarKey::Paste).x, w - 5);
            assert_eq!(
                gap_between(&p, BarKey::Right, BarKey::Paste),
                if w == 60 { 8 } else { 2 }
            );
        }

        // 53..=52 cols: Step 1 (alt_gap = 1, paste_gap = 1 -> min 52 cols).
        let p52 = layout_keys(Rect::new(0, 0, 52, 3), true, &theme, latch);
        assert_eq!(p52.len(), 10);
        assert_eq!(gap_between(&p52, BarKey::Palette, BarKey::Esc), 2);
        assert_eq!(gap_between(&p52, BarKey::Alt, BarKey::Left), 1);
        assert_eq!(by_key(&p52, BarKey::Left).w, 5);
        assert_eq!(gap_between(&p52, BarKey::Right, BarKey::Paste), 1);
        assert_eq!(by_key(&p52, BarKey::Paste).text, "Paste");

        // 51..=48 cols: Step 2 (arrow_w = 4 -> min 48 cols); pal_gap=2, Paste=5 intact.
        let p48 = layout_keys(Rect::new(0, 0, 48, 3), true, &theme, latch);
        assert_eq!(p48.len(), 10);
        assert_eq!(gap_between(&p48, BarKey::Palette, BarKey::Esc), 2);
        assert_eq!(by_key(&p48, BarKey::Left).text, " ←  ");
        assert_eq!(by_key(&p48, BarKey::Left).w, 4);
        assert_eq!(by_key(&p48, BarKey::Paste).text, "Paste");

        // 47 cols: Step 3 (pal_gap = 1 -> 47 cols); arrow_w=4, Paste=5 intact.
        let p47 = layout_keys(Rect::new(0, 0, 47, 3), true, &theme, latch);
        assert_eq!(p47.len(), 10);
        assert_eq!(gap_between(&p47, BarKey::Palette, BarKey::Esc), 1);
        assert_eq!(by_key(&p47, BarKey::Left).w, 4);
        assert_eq!(by_key(&p47, BarKey::Paste).text, "Paste");

        // 46..=45 cols: Step 4 (Paste -> Pst -> min 45 cols); arrow_w=4 intact.
        let p45 = layout_keys(Rect::new(0, 0, 45, 3), true, &theme, latch);
        assert_eq!(p45.len(), 10);
        assert_eq!(by_key(&p45, BarKey::Left).w, 4);
        assert_eq!(by_key(&p45, BarKey::Paste).text, "Pst");
        assert_eq!(by_key(&p45, BarKey::Paste).x, 42);

        // 44..=41 cols: Step 5 (arrow_w = 3 -> min 41 cols); " ☰ " (4) and Pst (3) intact.
        let p41 = layout_keys(Rect::new(0, 0, 41, 3), true, &theme, latch);
        assert_eq!(p41.len(), 10);
        assert_eq!(by_key(&p41, BarKey::Palette).text, " ☰ ");
        assert_eq!(by_key(&p41, BarKey::Palette).w, 4);
        assert_eq!(gap_between(&p41, BarKey::Palette, BarKey::Esc), 1);
        assert_eq!(by_key(&p41, BarKey::Left).text, " ← ");
        assert_eq!(by_key(&p41, BarKey::Left).w, 3);
        assert_eq!(gap_between(&p41, BarKey::Right, BarKey::Paste), 1);
        assert_eq!(by_key(&p41, BarKey::Paste).text, "Pst");
        assert_eq!(by_key(&p41, BarKey::Paste).x, 38);

        // 40..=39 cols: Step 6 (" ☰ " -> "☰" 2 cols -> min 39 cols); arrow_w=3 intact.
        let p39 = layout_keys(Rect::new(0, 0, 39, 3), true, &theme, latch);
        assert_eq!(p39.len(), 10);
        assert_eq!(by_key(&p39, BarKey::Palette).text, "☰");
        assert_eq!(by_key(&p39, BarKey::Palette).w, 2);
        assert_eq!(by_key(&p39, BarKey::Left).w, 3);
        assert_eq!(by_key(&p39, BarKey::Paste).text, "Pst");

        // 38..=35 cols: Step 7 (arrow_w = 2 -> min 35 cols); "☰" (2) and Pst (3) intact.
        for w in [38u16, 36, 35] {
            let p = layout_keys(Rect::new(0, 0, w, 3), true, &theme, latch);
            assert_eq!(p.len(), 10, "all 10 keys must fit at {w} cols");
            assert_eq!(by_key(&p, BarKey::Palette).text, "☰");
            assert_eq!(by_key(&p, BarKey::Palette).w, 2);
            for a in [BarKey::Left, BarKey::Up, BarKey::Down, BarKey::Right] {
                assert_eq!(by_key(&p, a).w, 2, "{a:?} at {w} cols");
                assert_eq!(by_key(&p, a).text, format!(" {}", a.fixed_label()));
            }
            let arrows = [BarKey::Left, BarKey::Up, BarKey::Down, BarKey::Right];
            for pair in arrows.windows(2) {
                let a = by_key(&p, pair[0]);
                let b = by_key(&p, pair[1]);
                assert_eq!(b.x - (a.x + a.w), 1, "gap between {pair:?} at {w} cols");
            }
            assert_eq!(by_key(&p, BarKey::Paste).text, "Pst");
            assert_eq!(by_key(&p, BarKey::Paste).x, w - 3);
        }

        // 34 cols: Step 8 ("☰" -> "≡" 1 col -> 34 cols).
        let p34 = layout_keys(Rect::new(0, 0, 34, 3), true, &theme, latch);
        assert_eq!(p34.len(), 10);
        assert_eq!(by_key(&p34, BarKey::Palette).text, COMPACT_PALETTE_GLYPH);
        assert_eq!(by_key(&p34, BarKey::Palette).w, 1);
        assert_eq!(by_key(&p34, BarKey::Left).w, 2);
        assert_eq!(by_key(&p34, BarKey::Paste).text, "Pst");

        // 33..=30 cols: Step 9 shrinks arrows to 1 cell ("←", "↑", "↓", "→") and keeps all
        // 10 keys (including Pst), using "☰" at 33..=31 cols and "≡" at 30 cols.
        for w in [33u16, 32, 31, 30] {
            for paste_enabled in [true, false] {
                let p = layout_keys(Rect::new(0, 0, w, 3), paste_enabled, &theme, latch);
                assert_eq!(p.len(), 10, "all 10 keys must fit at {w} cols");
                assert_eq!(by_key(&p, BarKey::Palette).x, 0);
                assert_eq!(
                    by_key(&p, BarKey::Palette).text,
                    if w >= 31 {
                        "☰"
                    } else {
                        COMPACT_PALETTE_GLYPH
                    }
                );
                assert_eq!(by_key(&p, BarKey::Paste).text, "Pst");
                assert_eq!(by_key(&p, BarKey::Paste).x, w - 3);
                for a in [BarKey::Left, BarKey::Up, BarKey::Down, BarKey::Right] {
                    assert_eq!(by_key(&p, a).w, 1, "{a:?} at {w} cols");
                    assert_eq!(by_key(&p, a).text, a.fixed_label());
                }
            }
        }

        // 29..=26 cols (OnePlus 384px at 23px [27 cols] and 24px [26 cols]): Step 10 drops Tab
        // first while keeping ☰/≡, Esc, Ctrl, Alt, all 4 arrows, and Pst.
        for w in [29u16, 27, 26] {
            let p = layout_keys(Rect::new(0, 0, w, 3), true, &theme, latch);
            let keys: Vec<BarKey> = p.iter().map(|k| k.key).collect();
            assert_eq!(
                keys,
                vec![
                    BarKey::Palette,
                    BarKey::Esc,
                    BarKey::Ctrl,
                    BarKey::Alt,
                    BarKey::Left,
                    BarKey::Up,
                    BarKey::Down,
                    BarKey::Right,
                    BarKey::Paste,
                ],
                "unexpected keys at {w} cols"
            );
            assert_eq!(
                by_key(&p, BarKey::Palette).text,
                if w >= 27 {
                    "☰"
                } else {
                    COMPACT_PALETTE_GLYPH
                }
            );
            assert_eq!(by_key(&p, BarKey::Paste).text, "Pst");
            assert_eq!(by_key(&p, BarKey::Paste).x, w - 3);
            let rects = hit_rects(Rect::new(0, 0, w, 3), &p);
            assert_eq!(rects.len(), 9);
            for pair in rects.windows(2) {
                assert!(pair[0].0.right() <= pair[1].0.x, "overlap at {w}");
            }
        }

        // 25..=21 cols (360px at 24px [24 cols]): Step 11 drops Ctrl next.
        for w in [25u16, 24, 22, 21] {
            let p = layout_keys(Rect::new(0, 0, w, 3), true, &theme, latch);
            let keys: Vec<BarKey> = p.iter().map(|k| k.key).collect();
            assert_eq!(
                keys,
                vec![
                    BarKey::Palette,
                    BarKey::Esc,
                    BarKey::Alt,
                    BarKey::Left,
                    BarKey::Up,
                    BarKey::Down,
                    BarKey::Right,
                    BarKey::Paste,
                ],
                "unexpected keys at {w} cols"
            );
            assert_eq!(
                by_key(&p, BarKey::Palette).text,
                if w >= 22 {
                    "☰"
                } else {
                    COMPACT_PALETTE_GLYPH
                }
            );
            assert_eq!(by_key(&p, BarKey::Paste).text, "Pst");
        }

        // 20..=17 cols: Step 12 drops Alt next.
        for w in [20u16, 18, 17] {
            let p = layout_keys(Rect::new(0, 0, w, 3), true, &theme, latch);
            let keys: Vec<BarKey> = p.iter().map(|k| k.key).collect();
            assert_eq!(
                keys,
                vec![
                    BarKey::Palette,
                    BarKey::Esc,
                    BarKey::Left,
                    BarKey::Up,
                    BarKey::Down,
                    BarKey::Right,
                    BarKey::Paste,
                ],
                "unexpected keys at {w} cols"
            );
            assert_eq!(
                by_key(&p, BarKey::Palette).text,
                if w >= 18 {
                    "☰"
                } else {
                    COMPACT_PALETTE_GLYPH
                }
            );
            assert_eq!(by_key(&p, BarKey::Paste).text, "Pst");
        }

        // 16..=13 cols: Step 13 drops Pst last, keeping ☰/≡, Esc, and all 4 arrows.
        for w in [16u16, 14, 13] {
            let p = layout_keys(Rect::new(0, 0, w, 3), true, &theme, latch);
            let keys: Vec<BarKey> = p.iter().map(|k| k.key).collect();
            assert_eq!(
                keys,
                vec![
                    BarKey::Palette,
                    BarKey::Esc,
                    BarKey::Left,
                    BarKey::Up,
                    BarKey::Down,
                    BarKey::Right,
                ],
                "unexpected keys at {w} cols"
            );
            assert_eq!(
                by_key(&p, BarKey::Palette).text,
                if w >= 14 {
                    "☰"
                } else {
                    COMPACT_PALETTE_GLYPH
                }
            );
            let rects = hit_rects(Rect::new(0, 0, w, 3), &p);
            assert_eq!(rects.len(), 6);
            for pair in rects.windows(2) {
                assert!(pair[0].0.right() <= pair[1].0.x, "overlap at {w}");
            }
        }
    }

    #[test]
    fn key_positions_and_non_paste_hits_are_identical_with_and_without_text_target() {
        let theme = Theme::builtin("rat-dark").unwrap();
        let latch = ModifierLatch::default();

        for w in 13u16..=62 {
            let area = Rect::new(0, 5, w, 3);
            let with_text = layout_keys(area, true, &theme, latch);
            let without_text = layout_keys(area, false, &theme, latch);
            assert_eq!(with_text.len(), without_text.len(), "key count at {w} cols");
            for (a, b) in with_text.iter().zip(without_text.iter()) {
                assert_eq!(a.key, b.key, "key order at {w} cols");
                assert_eq!(a.text, b.text, "label for {:?} at {w} cols", a.key);
                assert_eq!(a.x, b.x, "x for {:?} at {w} cols", a.key);
                assert_eq!(a.w, b.w, "w for {:?} at {w} cols", a.key);
                if a.key == BarKey::Paste {
                    assert!(a.interactive);
                    assert!(!b.interactive);
                    assert!(
                        b.style.add_modifier.contains(Modifier::DIM),
                        "disabled Paste must be dimmed at {w} cols"
                    );
                } else {
                    assert_eq!(a.style, b.style, "style for {:?} at {w} cols", a.key);
                    assert!(a.interactive && b.interactive);
                }
            }

            // Every non-Paste hit rect is byte-identical in both states, spans all 3 rows,
            // and disabled Paste emits no hit rect (leaving its cells as inert HitId::Overlay).
            let hits_with = hit_rects(area, &with_text);
            let hits_without = hit_rects(area, &without_text);
            assert!(
                hits_without.iter().all(|(_, k)| *k != BarKey::Paste),
                "disabled Paste must be inert at {w} cols"
            );
            let non_paste_with: Vec<_> = hits_with
                .into_iter()
                .filter(|(_, k)| *k != BarKey::Paste)
                .collect();
            assert_eq!(
                non_paste_with, hits_without,
                "non-Paste hit rects shifted at {w} cols"
            );
        }
    }

    #[test]
    fn hit_rects_split_gaps_across_full_height_without_dead_zones_or_overlap() {
        let theme = Theme::builtin("rat-dark").unwrap();
        let latch = ModifierLatch::default();

        for width in [60u16, 54, 48, 41, 36] {
            let area = Rect::new(0, 5, width, 3);
            let placed = layout_keys(area, true, &theme, latch);
            let rects = hit_rects(area, &placed);
            assert_eq!(rects.len(), 10);

            for (r, k) in &rects {
                assert_eq!(r.y, 5, "{k:?} y at {width}");
                assert_eq!(r.height, 3, "{k:?} height at {width}");
            }

            // No overlap between any pair of hit rects.
            for pair in rects.windows(2) {
                assert!(
                    pair[0].0.right() <= pair[1].0.x,
                    "overlap at {width}: {:?} vs {:?}",
                    pair[0],
                    pair[1]
                );
            }
            // No dead zone across Palette -> Esc -> Tab -> Ctrl -> Alt -> Left -> Up -> Down -> Right.
            let right_idx = rects.iter().position(|(_, k)| *k == BarKey::Right).unwrap();
            for pair in rects[..=right_idx].windows(2) {
                assert_eq!(
                    pair[0].0.right(),
                    pair[1].0.x,
                    "dead zone at {width} between {:?} and {:?}",
                    pair[0].1,
                    pair[1].1
                );
            }
            // At 60 cols (8-col gap between → and flush-right Paste), middle remains Overlay.
            if width == 60 {
                let right_hit = rects.iter().find(|(_, k)| *k == BarKey::Right).unwrap().0;
                let paste_hit = rects.iter().find(|(_, k)| *k == BarKey::Paste).unwrap().0;
                assert_eq!(right_hit.right(), by_key(&placed, BarKey::Right).x + 5 + 1);
                assert_eq!(paste_hit.x, by_key(&placed, BarKey::Paste).x - 1);
                assert!(paste_hit.x - right_hit.right() >= 5);
            }
            // Every arrow's hit rect covers its full chip plus gap share.
            for a in [BarKey::Left, BarKey::Up, BarKey::Down, BarKey::Right] {
                let chip = by_key(&placed, a);
                let hit = rects.iter().find(|(_, k)| *k == a).unwrap().0;
                assert!(hit.x <= chip.x && hit.right() >= chip.x + chip.w);
                assert!(
                    hit.width > chip.w,
                    "arrow {a:?} at {width} should include gap share"
                );
            }
        }
    }

    #[test]
    fn draw_paints_three_row_solid_tiles_with_centered_labels_and_blank_gaps() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        app.theme = Theme::builtin("rat-dark").unwrap();
        let tile_bg = app.theme.style(Role::Reaction).bg.unwrap();
        let page_bg = app.theme.style(Role::Text).bg.unwrap();

        let area = Rect::new(0, 2, 41, 3);
        let mut term = Terminal::new(TestBackend::new(41, 6)).unwrap();
        term.draw(|frame| draw(frame, &mut app, area)).unwrap();
        let buf = term.backend().buffer();

        // " ☰ " at x=0..4, gap at x=4, "Esc" at x=5..8, ..., "Pst" at x=38..41.
        for y in 2..5 {
            for x in 0..4u16 {
                // Cell (2, 3) is the trailing continuation cell of 2-col "☰" at (1, 3).
                if !(y == 3 && x == 2) {
                    assert_eq!(buf[(x, y)].bg, tile_bg, "palette tile bg at ({x},{y})");
                }
                if y != 3 {
                    assert_eq!(buf[(x, y)].symbol(), " ", "palette padding at ({x},{y})");
                }
            }
            assert_eq!(buf[(4, y)].bg, page_bg, "gap bg at (4,{y})");
            assert_eq!(buf[(4, y)].symbol(), " ");
            for x in 38..41u16 {
                assert_eq!(buf[(x, y)].bg, tile_bg, "Pst tile bg at ({x},{y})");
            }
            // Hit targets cover all 3 rows of each tile.
            assert_eq!(app.hits.at(1, y), Some(HitId::KeyBar(BarKey::Palette)));
            assert_eq!(app.hits.at(6, y), Some(HitId::KeyBar(BarKey::Esc)));
            assert_eq!(app.hits.at(39, y), Some(HitId::KeyBar(BarKey::Paste)));
        }
        assert_eq!(buf[(1, 3)].symbol(), "☰");
        assert_eq!(buf[(5, 3)].symbol(), "E");
        assert_eq!(buf[(23, 3)].symbol(), "←");
        assert_eq!(buf[(38, 3)].symbol(), "P");
    }

    #[test]
    fn modifier_states_are_distinct_across_every_theme_256_and_no_color() {
        let mut themes: Vec<(String, Theme)> = Vec::new();
        for name in Theme::builtin_names() {
            let base = Theme::builtin(&name).unwrap();
            let mut c256 = base.clone();
            c256.downgrade_to_256();
            let mut no_color = base.clone();
            no_color.strip_colors();
            themes.push((name.clone(), base));
            themes.push((format!("{name} (256)"), c256));
            themes.push((format!("{name} (NO_COLOR)"), no_color));
        }
        for (label, theme) in &themes {
            let off = modifier_style(theme, LatchState::Off);
            let latched = modifier_style(theme, LatchState::Latched);
            let locked = modifier_style(theme, LatchState::Locked);
            assert_ne!(off, latched, "{label}: Off and Latched must differ");
            assert_ne!(latched, locked, "{label}: Latched and Locked must differ");
            assert_ne!(off, locked, "{label}: Off and Locked must differ");
            assert!(
                !latched.add_modifier.contains(Modifier::UNDERLINED),
                "{label}: Latched must not be underlined"
            );
            assert!(
                locked
                    .add_modifier
                    .contains(Modifier::REVERSED | Modifier::UNDERLINED),
                "{label}: Locked must be inverted and underlined"
            );
        }
    }
}
