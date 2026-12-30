//! In the browser a picture lies over the page's text, and has round corners or parts that show
//! what is under it: the cells there are cleared in the colour of their row. Whatever is drawn
//! over them later in the frame counts; where the picture goes after all, the cells come back
//! as they were.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use crate::images::{BrowserAvatarGuard, SavedAvatarCell};
use crate::theme::{Role, Theme};

/// Resolves the effective background of a surrounding row/bar cell so cleared browser
/// avatar cells match every row style — including `REVERSED` rows without an explicit
/// `bg` (such as `themes/terminal.toml`'s `room_active`) and `Color::Reset` cells.
fn effective_row_style(
    neighbour: Option<&ratatui::buffer::Cell>,
    surface: Option<Style>,
    theme: &Theme,
) -> (Color, Color, Modifier) {
    let base_bg = theme.style(Role::Text).bg.unwrap_or(Color::Reset);
    let base_fg = theme.style(Role::Text).fg.unwrap_or(Color::Reset);
    let (fg, bg, reversed, from_surface) = if let Some(style) = surface {
        (
            style.fg.unwrap_or(Color::Reset),
            style.bg.unwrap_or(Color::Reset),
            style.add_modifier.contains(Modifier::REVERSED),
            true,
        )
    } else if let Some(cell) = neighbour {
        (
            cell.fg,
            cell.bg,
            cell.modifier.contains(Modifier::REVERSED),
            false,
        )
    } else {
        return (Color::Reset, base_bg, Modifier::empty());
    };
    if reversed {
        if fg != Color::Reset {
            (Color::Reset, fg, Modifier::empty())
        } else if from_surface && base_fg != Color::Reset {
            (Color::Reset, base_fg, Modifier::empty())
        } else {
            // A sampled neighbour cell with `REVERSED` and `fg == Color::Reset` (or a
            // reversed surface on `terminal` / `NO_COLOR`) is rendered by ratzilla with
            // `(Reset, Reset, REVERSED)`: preserve that exact style so cleared cells match.
            (Color::Reset, Color::Reset, Modifier::REVERSED)
        }
    } else {
        let resolved = if bg == Color::Reset { base_bg } else { bg };
        (Color::Reset, resolved, Modifier::empty())
    }
}

/// Sentinel `underline_color` stamped on cells cleared for browser picture avatars.
///
/// Ratzilla's DOM backend never reads `underline_color`, the app never sets it, and
/// ratatui's `Clear` / `Cell::reset()` resets it to `Color::Reset`. Requiring this
/// sentinel in [`is_cleared_avatar_cell`] distinguishes a cleared avatar cell on
/// `terminal`/`NO_COLOR` (`" "`, `Reset`, `Reset`, empty modifiers) from a `Clear`ed
/// popup interior so `verify` never restores tile letters inside an overlapping popup.
pub(super) const BROWSER_AVATAR_SENTINEL: Color = Color::Rgb(1, 2, 3);

pub(super) fn is_cleared_avatar_cell(
    buffer: &ratatui::buffer::Buffer,
    x: u16,
    y: u16,
    fg: Color,
    bg: Color,
    modifier: Modifier,
) -> bool {
    buffer.cell((x, y)).is_some_and(|cell| {
        cell.symbol() == " "
            && cell.fg == fg
            && cell.bg == bg
            && cell.modifier == modifier
            && cell.underline_color == BROWSER_AVATAR_SENTINEL
    })
}

/// Clears the cells beneath a placed browser avatar or picture so the row's, bar's, or
/// modal's real effective background shows cleanly around rounded corners and behind
/// transparent sticker/avatar pixels without leaving text or half-blocks visible.
/// Returns the saved pre-clear cells and expected cleared cells for occlusion restore
/// and end-of-frame verification.
pub(super) fn clear_browser_cells(
    frame: &mut Frame,
    theme: &Theme,
    area: Rect,
    prefer_left: bool,
    surface: Option<Style>,
) -> BrowserAvatarGuard {
    let frame_area = frame.area();
    let buffer = frame.buffer_mut();
    let capacity = usize::from(area.width) * usize::from(area.height);
    let mut guard = BrowserAvatarGuard {
        cells: Vec::with_capacity(capacity),
    };
    for y in area.top()..area.bottom() {
        let neighbour = if prefer_left {
            if area.left() > frame_area.left() {
                buffer.cell((area.left() - 1, y))
            } else if area.right() < frame_area.right() {
                buffer.cell((area.right(), y))
            } else {
                None
            }
        } else if area.right() < frame_area.right() {
            buffer.cell((area.right(), y))
        } else if area.left() > frame_area.left() {
            buffer.cell((area.left() - 1, y))
        } else {
            None
        };
        let (fg, bg, modifier) = effective_row_style(neighbour, surface, theme);
        for x in area.left()..area.right() {
            if let Some(cell) = buffer.cell_mut((x, y)) {
                let saved = cell.clone();
                cell.set_symbol(" ");
                cell.fg = fg;
                cell.bg = bg;
                cell.modifier = modifier;
                cell.underline_color = BROWSER_AVATAR_SENTINEL;
                guard.cells.push(SavedAvatarCell {
                    x,
                    y,
                    saved,
                    expected_fg: fg,
                    expected_bg: bg,
                    expected_modifier: modifier,
                });
            }
        }
    }
    guard
}

pub(super) fn restore_cleared_cells(
    buffer: &mut ratatui::buffer::Buffer,
    restored: Vec<SavedAvatarCell>,
) {
    for entry in restored {
        if is_cleared_avatar_cell(
            buffer,
            entry.x,
            entry.y,
            entry.expected_fg,
            entry.expected_bg,
            entry.expected_modifier,
        ) && let Some(cell) = buffer.cell_mut((entry.x, entry.y))
        {
            *cell = entry.saved;
        }
    }
}

#[cfg(test)]
mod tests;
