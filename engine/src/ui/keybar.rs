//! Phone key bar drawn in the grid (`[Paste]  Esc Tab Ctrl Alt  ←   ↑   ↓   →  ☰`).
//!
//! Shown only when `App::key_bar_visible()` is true (coarse-pointer browsers or
//! `mr.keybar=always`). Always sits directly above the composer box whenever the chat
//! fits it (popups included, so the composer keeps its full box and border), or directly
//! above the status line on views without a composer (room list, login, no chat, or tiny
//! landscape screens).
//!
//! Order left to right: `Paste` (far left away from the right-hand Send block; dimmed
//! and inert when no text target is focused so the remaining keys never shift horizontally
//! on focus changes), a 2-cell safety gap before `Esc Tab Ctrl Alt`, the four arrow keys
//! (each 3 cells wide with 1 blank cell between neighbours), and `☰` anchored at the right
//! edge. There is no Submit key on the phone bar: the composer uses its dedicated Send
//! block, one-line/secret fields submit on soft-keyboard Enter, and dialogs keep their own
//! buttons.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::hit::HitId;
use crate::app::App;
use crate::keybar::{BarKey, LatchState};
use crate::text::width;
use crate::theme::{Role, Theme};

/// Compact 1-cell menu glyph used when the 2-cell `☰` must shrink (step 2 of the narrow
/// cascade); natively 1 cell wide in the bundled DejaVu Sans Mono font (`U+2261`).
pub const COMPACT_PALETTE_GLYPH: &str = "≡";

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
        format!(" {sym} ")
    } else {
        // 2-cell minimum arrow chip (`" ←"`, `" ↑"`, `" ↓"`, `" →"`), never smaller.
        format!(" {sym}")
    }
}

/// Computes horizontal placement for all visible keys inside `area` (`width` columns).
///
/// The layout and shrink cascade always assume `Paste` is present so keys never shift
/// horizontally when a text target gains or loses focus (`paste_enabled` affects only
/// `Paste`'s style and interactivity).
///
/// Full layout width:
/// - `Paste` (5) + 2-cell gap + `Esc Tab Ctrl Alt` (16) + 1-cell gap + 4×3-cell arrows
///   with 1-cell gaps (15) + 1-cell gap + `☰` (2) = **42 columns**.
///
/// When `area.width` is narrower, shrinks strictly in this order and stops as soon as it
/// fits:
/// 1. `Paste` -> `Pst` (5 -> 3 cells; kicks in at `<= 41` cols -> 40 cols).
/// 2. `☰` (2 cells) -> `≡` (1 cell; kicks in at `<= 39` cols -> 39 cols).
/// 3. `Paste`–`Esc` gap 2 -> 1 cell (kicks in at `<= 38` cols -> 38 cols).
/// 4. Arrow chips 3 -> 2 cells, keeping 1 blank cell between neighbouring arrows (kicks
///    in at `<= 37` cols -> 34 cols).
/// 5. Drop `Paste` completely in both enabled and disabled states (long-press paste
///    remains; kicks in at `<= 33` cols -> 30 cols) so all four arrows and `≡` stay
///    visible whenever the bar without `Paste` fits.
///
/// Arrow chips never shrink below 2 cells. `☰`/`≡` sits flush at the right edge when room
/// allows.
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

    // Core `Esc Tab Ctrl Alt` = 3 + 1 + 3 + 1 + 4 + 1 + 3 = 16 columns.
    const CORE_WIDTH: usize = 16;

    let mut paste_label: Option<&'static str> = Some("Paste");
    let mut paste_esc_gap: usize = 2;
    let mut palette_label: &'static str = BarKey::Palette.fixed_label(); // "☰" (width 2)
    let mut arrow_w: usize = 3;

    let needed = |p_lbl: Option<&str>, p_gap: usize, a_w: usize, pal_lbl: &str| -> usize {
        let p_part = p_lbl.map_or(0, |l| width(l) + p_gap);
        let arrows_part = 4 * a_w + 3;
        p_part + CORE_WIDTH + 1 + arrows_part + 1 + width(pal_lbl)
    };

    // Step 1: Paste -> Pst
    if needed(paste_label, paste_esc_gap, arrow_w, palette_label) > avail {
        paste_label = Some("Pst");
    }
    // Step 2: ☰ (2 cells) -> ≡ (1 cell)
    if needed(paste_label, paste_esc_gap, arrow_w, palette_label) > avail {
        palette_label = COMPACT_PALETTE_GLYPH;
    }
    // Step 3: Paste–Esc gap 2 -> 1
    if needed(paste_label, paste_esc_gap, arrow_w, palette_label) > avail {
        paste_esc_gap = 1;
    }
    // Step 4: Arrow keys 3 -> 2 cells (still 1 blank cell between them; never < 2)
    if needed(paste_label, paste_esc_gap, arrow_w, palette_label) > avail {
        arrow_w = 2;
    }
    // Step 5: Drop Paste before any arrow (both enabled & disabled states).
    if needed(paste_label, paste_esc_gap, arrow_w, palette_label) > avail {
        paste_label = None;
        paste_esc_gap = 0;
    }

    let palette_w = width(palette_label);
    let palette_reserve = if palette_w + 1 < avail {
        palette_w + 1
    } else {
        0
    };
    let left_limit = avail.saturating_sub(palette_reserve);

    let mut entries: Vec<(BarKey, String, usize)> = Vec::with_capacity(9);
    if let Some(lbl) = paste_label {
        entries.push((BarKey::Paste, lbl.to_owned(), 0));
    }
    entries.push((
        BarKey::Esc,
        BarKey::Esc.fixed_label().to_owned(),
        paste_esc_gap,
    ));
    entries.push((BarKey::Tab, BarKey::Tab.fixed_label().to_owned(), 1));
    entries.push((BarKey::Ctrl, BarKey::Ctrl.fixed_label().to_owned(), 1));
    entries.push((BarKey::Alt, BarKey::Alt.fixed_label().to_owned(), 1));
    for arrow in [BarKey::Left, BarKey::Up, BarKey::Down, BarKey::Right] {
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
            interactive: key != BarKey::Paste || paste_enabled,
        });
        x += w;
    }

    // Place ☰ / ≡ flush right whenever it fits with at least a 1-cell gap after the last
    // left-flowed key (or alone on a degenerate width).
    if palette_w <= avail && (x == 0 || x + 1 + palette_w <= avail) {
        let pal_x = area.right().saturating_sub(palette_w as u16);
        placed.push(PlacedKey {
            key: BarKey::Palette,
            text: palette_label.to_owned(),
            x: pal_x,
            w: palette_w as u16,
            style: key_style(theme, BarKey::Palette, latch, paste_enabled),
            interactive: true,
        });
    }

    placed
}

/// Computes non-overlapping hit rectangles for interactive `placed` keys on row `area.y`.
///
/// Adjacent gaps of 1 or 2 cells are split between their neighbours (`prev_right +
/// gap.div_ceil(2)`) using the full `placed` layout so `Esc`'s hit edge never shifts when
/// `Paste` is dimmed and inert (its omitted cells stay `HitId::Overlay`). Wider empty
/// spans (such as between `→` and flush-right `☰` on wide viewports) give each side at
/// most 1 cell of overhang and leave the middle empty space as `HitId::Overlay`.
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
            out.push((Rect::new(left, area.y, right - left, 1), item.key));
        }
    }
    out
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let row_bg = app.theme.style(Role::Text);
    // Clear any cells or DIM modifiers left from an overlay or dimmed backdrop on this row.
    frame.render_widget(ratatui::widgets::Clear, area);
    frame.buffer_mut().set_style(area, row_bg);
    frame.render_widget(
        Line::from(Span::styled(" ".repeat(usize::from(area.width)), row_bg)),
        area,
    );
    app.hits.add(area, HitId::Overlay);

    let paste = app.text_paste_available();
    let placed = layout_keys(area, paste, &app.theme, app.key_bar_latch);

    // Render each key chip.
    for item in &placed {
        frame.render_widget(
            Line::from(Span::styled(item.text.as_str(), item.style)),
            Rect::new(item.x, area.y, item.w, 1),
        );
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

        // >= 42 cols with Paste: full layout (Paste=5, Paste-Esc gap=2, arrows=3, ☰=2).
        let p42 = layout_keys(Rect::new(0, 0, 42, 1), true, &theme, latch);
        assert_eq!(p42.len(), 10);
        assert_eq!(by_key(&p42, BarKey::Paste).text, "Paste");
        assert_eq!(
            by_key(&p42, BarKey::Esc).x
                - (by_key(&p42, BarKey::Paste).x + by_key(&p42, BarKey::Paste).w),
            2
        );
        assert_eq!(by_key(&p42, BarKey::Left).w, 3);
        assert_eq!(by_key(&p42, BarKey::Palette).text, "☰");
        assert_eq!(by_key(&p42, BarKey::Palette).w, 2);

        // 41 cols with Paste: Step 1 (Paste -> Pst); gap=2, arrows=3, ☰=2 intact.
        let p41 = layout_keys(Rect::new(0, 0, 41, 1), true, &theme, latch);
        assert_eq!(p41.len(), 10);
        assert_eq!(by_key(&p41, BarKey::Paste).text, "Pst");
        assert_eq!(by_key(&p41, BarKey::Esc).x - 3, 2);
        assert_eq!(by_key(&p41, BarKey::Left).w, 3);
        assert_eq!(by_key(&p41, BarKey::Palette).text, "☰");

        // 39 cols with Paste: Step 2 (☰ -> ≡ 1 cell); gap=2, arrows=3 intact.
        let p39 = layout_keys(Rect::new(0, 0, 39, 1), true, &theme, latch);
        assert_eq!(p39.len(), 10);
        assert_eq!(by_key(&p39, BarKey::Paste).text, "Pst");
        assert_eq!(by_key(&p39, BarKey::Esc).x - 3, 2);
        assert_eq!(by_key(&p39, BarKey::Left).w, 3);
        assert_eq!(by_key(&p39, BarKey::Palette).text, COMPACT_PALETTE_GLYPH);
        assert_eq!(by_key(&p39, BarKey::Palette).w, 1);

        // 38 cols with Paste: Step 3 (Paste-Esc gap -> 1); arrows=3 intact.
        let p38 = layout_keys(Rect::new(0, 0, 38, 1), true, &theme, latch);
        assert_eq!(p38.len(), 10);
        assert_eq!(by_key(&p38, BarKey::Esc).x - 3, 1);
        assert_eq!(by_key(&p38, BarKey::Left).w, 3);
        assert_eq!(by_key(&p38, BarKey::Palette).w, 1);

        // 37..=34 cols: Step 4 (arrows -> 2 cells, still 1 blank cell between them; Pst stays).
        for w in [37u16, 36, 34] {
            let p = layout_keys(Rect::new(0, 0, w, 1), true, &theme, latch);
            assert_eq!(p.len(), 10, "all 10 keys must fit at {w} cols");
            for a in [BarKey::Left, BarKey::Up, BarKey::Down, BarKey::Right] {
                assert_eq!(by_key(&p, a).w, 2, "{a:?} at {w} cols");
            }
            let arrows = [BarKey::Left, BarKey::Up, BarKey::Down, BarKey::Right];
            for pair in arrows.windows(2) {
                let a = by_key(&p, pair[0]);
                let b = by_key(&p, pair[1]);
                assert_eq!(b.x - (a.x + a.w), 1, "gap between {pair:?} at {w} cols");
            }
        }

        // 33..=30 cols: Step 5 drops Paste in BOTH enabled & disabled states BEFORE any
        // arrow; all four 2-cell arrows and `≡` stay intact.
        for w in [33u16, 32, 31, 30] {
            for paste_enabled in [true, false] {
                let p = layout_keys(Rect::new(0, 0, w, 1), paste_enabled, &theme, latch);
                assert_eq!(
                    p.len(),
                    9,
                    "all 9 non-Paste keys must fit at {w} cols (paste={paste_enabled})"
                );
                assert!(p.iter().all(|k| k.key != BarKey::Paste));
                assert_eq!(by_key(&p, BarKey::Esc).x, 0);
                for a in [BarKey::Left, BarKey::Up, BarKey::Down, BarKey::Right] {
                    assert_eq!(by_key(&p, a).w, 2, "{a:?} at {w} cols");
                }
                assert_eq!(by_key(&p, BarKey::Palette).text, COMPACT_PALETTE_GLYPH);
            }
        }

        // 29 & 28 cols: Paste stays dropped and palette still anchors flush right without
        // overlapping left-flowed keys.
        for w in [29u16, 28] {
            let p = layout_keys(Rect::new(0, 0, w, 1), true, &theme, latch);
            assert!(p.iter().all(|k| k.key != BarKey::Paste));
            assert_eq!(by_key(&p, BarKey::Palette).text, COMPACT_PALETTE_GLYPH);
            assert_eq!(by_key(&p, BarKey::Palette).x, w - 1);
            for pair in p.windows(2) {
                assert!(
                    pair[0].x + pair[0].w < pair[1].x,
                    "overlap at {w}: {:?} vs {:?}",
                    pair[0],
                    pair[1]
                );
            }
        }
    }

    #[test]
    fn key_positions_and_non_paste_hits_are_identical_with_and_without_text_target() {
        let theme = Theme::builtin("rat-dark").unwrap();
        let latch = ModifierLatch::default();

        for w in 28u16..=60 {
            let area = Rect::new(0, 5, w, 1);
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

            // Every non-Paste hit rect is byte-identical in both states, and disabled
            // Paste emits no hit rect (leaving its cells as inert HitId::Overlay).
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
    fn hit_rects_split_gaps_without_dead_zones_or_overlap() {
        let theme = Theme::builtin("rat-dark").unwrap();
        let latch = ModifierLatch::default();

        for width in [42u16, 41, 36] {
            let area = Rect::new(0, 5, width, 1);
            let placed = layout_keys(area, true, &theme, latch);
            let rects = hit_rects(area, &placed);
            assert_eq!(rects.len(), 10);

            // No overlap between any pair of hit rects.
            for pair in rects.windows(2) {
                assert!(
                    pair[0].0.right() <= pair[1].0.x,
                    "overlap at {width}: {:?} vs {:?}",
                    pair[0],
                    pair[1]
                );
            }
            // No dead zone across Paste -> Esc -> ... -> Right (and -> Palette at 41/42).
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
            // At 42 & 41 cols (2-cell Paste-Esc gap), Paste gets 1 cell to its right and
            // Esc gets 1 cell to its left.
            if width >= 41 {
                let p_chip = by_key(&placed, BarKey::Paste);
                let e_chip = by_key(&placed, BarKey::Esc);
                let p_hit = rects.iter().find(|(_, k)| *k == BarKey::Paste).unwrap().0;
                let e_hit = rects.iter().find(|(_, k)| *k == BarKey::Esc).unwrap().0;
                assert_eq!(p_hit.right(), p_chip.x + p_chip.w + 1);
                assert_eq!(e_hit.x, e_chip.x - 1);
                assert_eq!(p_hit.right(), e_hit.x);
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
