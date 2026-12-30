//! A toast in the status line: beside the buttons where it fits, else over the whole width,
//! and on a second row where there is one. The phone's toast is in `browser`.

use ratatui::Frame;
use ratatui::layout::Rect;

use super::row::Row;
use crate::app::App;
use crate::text::{truncate, width, wrap};
use crate::theme::Role;
use crate::ui::hit::{HitId, HitMap};

pub(super) const OPEN_PILL: &str = " Open → ";

/// A toast that has the whole width to itself.
pub(super) struct Toast {
    pub(super) lines: Vec<String>,
    /// Row index (`0` or `1`) where the `" Open → "` pill is placed, if any.
    pill_row: Option<usize>,
    /// Whether the toast text was truncated with `…` and should open a detail popup when tapped.
    truncated: bool,
}

/// Whether the toast tells of a room that can be opened.
pub(super) fn has_toast_room(app: &App) -> bool {
    app.toast_room
        .as_ref()
        .is_some_and(|(room_id, _)| !room_id.is_empty())
}

/// The toast on rows of its own, where it does not fit between the columns `start` and `free`:
/// what stands before it and the buttons after it give way.
pub(super) fn toast_alone(
    app: &App,
    (start, free): (usize, usize),
    line_width: u16,
    max_rows: u16,
) -> Option<Toast> {
    let (text, _) = app.toast.as_ref()?;
    let open_room = has_toast_room(app);
    if start + width(text) + 2 + pill_width(open_room) <= free {
        return None;
    }
    wrap_toast(text, open_room, usize::from(line_width), max_rows)
}

/// Whether the terminal's status line shows all of `text` on a `screen` of this size, where the
/// notice has the whole width, and a second row unless the window is very low ([`super::height`]).
/// Nothing is cut before the first frame, when no size is known.
pub(crate) fn notice_fits(screen: Rect, text: &str) -> bool {
    let rows = if screen.height < super::LOW { 1 } else { 2 };
    let toast = wrap_toast(text, false, usize::from(screen.width), rows);
    toast.is_none_or(|toast| !toast.truncated)
}

/// The pill with the column before it.
fn pill_width(open_room: bool) -> usize {
    if open_room { width(OPEN_PILL) + 1 } else { 0 }
}

fn wrap_toast(text: &str, open_room: bool, full: usize, max_rows: u16) -> Option<Toast> {
    if full == 0 {
        return None;
    }
    let pill_w = pill_width(open_room);
    let pad = usize::from(full >= 3) * 2;
    let inner_w = full.saturating_sub(pad).max(1);
    // Blanks at its end would be a row of their own, or an "…" with nothing behind it.
    let text = text.trim_end();
    let wrapped = wrap(text, inner_w);
    let max_lines = usize::from(max_rows.clamp(1, 2));
    if max_lines == 2 && wrapped.len() <= 1 {
        let line = wrapped.into_iter().next().unwrap_or_default();
        // The pill gets the second row where it does not fit on the first.
        let pill_row = if !open_room {
            None
        } else if width(&line) + pad + pill_w <= full {
            Some(0)
        } else {
            (width(OPEN_PILL) <= full).then_some(1)
        };
        let mut lines = vec![line];
        if pill_row == Some(1) {
            lines.push(String::new());
        }
        return Some(Toast {
            pill_row,
            lines,
            truncated: false,
        });
    }
    // The last row holds what is left of the text, cut, and the pill.
    let (mut lines, rest) = if max_lines == 1 {
        (Vec::new(), text.to_owned())
    } else {
        (vec![wrapped[0].clone()], wrapped[1..].join(" "))
    };
    let pill_space = if full > pill_w + 4 { pill_w } else { 0 };
    let room = full.saturating_sub(pad + pill_space).max(1);
    let last = truncate(&rest, room);
    let truncated = width(&rest) > room;
    let pill_row = (open_room && width(&last) + pad + pill_w <= full).then_some(lines.len());
    lines.push(last);
    Some(Toast {
        lines,
        pill_row,
        truncated,
    })
}

/// Writes a toast that fits beside the rest.
pub(super) fn write_toast<'a>(row: &mut Row<'a>, hits: &mut HitMap, text: &str, open_room: bool) {
    row.write(format!(" {text} "), Role::Toast);
    if open_room {
        row.gap(1);
        hits.add(row.write(OPEN_PILL, Role::Pill), HitId::Toast);
    }
}

pub(super) fn draw_toast(frame: &mut Frame, app: &mut App, area: Rect, toast: Toast) {
    app.toast_truncated = toast.truncated;
    let pad = if area.width >= 3 { " " } else { "" };
    for (idx, (line, y)) in toast
        .lines
        .into_iter()
        .zip(area.y..area.bottom())
        .enumerate()
    {
        let mut row = Row::new(&app.theme, Rect { y, ..area });
        if !line.is_empty() {
            let at = row.write(format!("{pad}{line}{pad}"), Role::Toast);
            if toast.truncated {
                app.hits.add(at, HitId::ToastDetails);
            }
        }
        if toast.pill_row == Some(idx) {
            if row.end() > area.x {
                row.gap(1);
            }
            if row.end() + width(OPEN_PILL) as u16 <= area.right() {
                app.hits.add(row.write(OPEN_PILL, Role::Pill), HitId::Toast);
            }
        }
        row.draw(frame);
    }
}

#[cfg(test)]
mod tests;
