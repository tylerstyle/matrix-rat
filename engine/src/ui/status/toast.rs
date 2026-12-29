//! A toast that is too long to stand beside the rest of the status line: it gets the whole
//! width, and a second row where there is one. The phone's toast is in `browser`.

use super::buttons::{
    monitor_buttons, monitor_right_edge, right_buttons, right_edge_after_buttons,
};
use super::terminal::prefix_width;
use crate::app::App;
use crate::text::{truncate, width, wrap};
use crate::theme::Role;
use crate::ui::hit::HitId;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

pub(super) const OPEN_PILL: &str = " Open → ";

/// Layout for a toast that does not fit alongside the status line's right-side buttons:
/// the buttons (and left status prefix) give way so the toast gets the full width,
/// wrapping to a second row if it still does not fit on one.
pub(super) struct FullWidthToast {
    pub(super) lines: Vec<String>,
    /// Row index (`0` or `1`) where the `" Open → "` pill is placed, if any.
    pill_row: Option<usize>,
    /// Whether the toast text was truncated with `…` and should open a detail popup when tapped.
    truncated: bool,
}

pub(super) fn has_toast_room(app: &App) -> bool {
    app.toast_room
        .as_ref()
        .is_some_and(|(room_id, _)| !room_id.is_empty())
}

/// Returns `Some(FullWidthToast)` when `app.toast` would be crowded or cut off alongside
/// the right-side theme/settings/help buttons, giving the toast the whole status width
/// (and up to two rows when needed).
pub(super) fn full_width_toast(
    app: &App,
    area_width: u16,
    max_rows: u16,
) -> Option<FullWidthToast> {
    let (text, _) = app.toast.as_ref()?;
    if area_width == 0 {
        return None;
    }
    let buttons = right_buttons(app);
    let right = right_edge_after_buttons(area_width, &buttons);
    let prefix = prefix_width(app, right);
    let toast_w = width(text) + 2;
    let open_room = has_toast_room(app);
    let pill_w = if open_room { width(OPEN_PILL) + 1 } else { 0 };
    if prefix + toast_w + pill_w <= usize::from(right) {
        return None;
    }

    let full = usize::from(area_width);
    wrap_full_width_toast(text, has_toast_room(app), full, max_rows)
}

fn wrap_full_width_toast(
    text: &str,
    open_room: bool,
    full: usize,
    max_rows: u16,
) -> Option<FullWidthToast> {
    if full == 0 {
        return None;
    }
    let pill_w = if open_room { width(OPEN_PILL) + 1 } else { 0 };
    let pad = usize::from(full >= 3) * 2;
    let inner_w = full.saturating_sub(pad).max(1);
    let wrapped = wrap(text, inner_w);
    let max_lines = usize::from(max_rows.clamp(1, 2));

    if max_lines == 1 {
        let pill_space = if open_room && full > pill_w + 4 {
            pill_w
        } else {
            0
        };
        let line_budget = full.saturating_sub(pad + pill_space).max(1);
        let line0 = truncate(text, line_budget);
        let truncated = width(text) > line_budget;
        let pill_row = (open_room && width(&line0) + pad + pill_w <= full).then_some(0);
        return Some(FullWidthToast {
            lines: vec![line0],
            pill_row,
            truncated,
        });
    }

    if wrapped.len() <= 1 {
        let line0 = wrapped.into_iter().next().unwrap_or_default();
        if !open_room {
            return Some(FullWidthToast {
                lines: vec![line0],
                pill_row: None,
                truncated: false,
            });
        }
        if width(&line0) + pad + pill_w <= full {
            return Some(FullWidthToast {
                lines: vec![line0],
                pill_row: Some(0),
                truncated: false,
            });
        }
        return Some(FullWidthToast {
            lines: vec![line0, String::new()],
            pill_row: Some(1),
            truncated: false,
        });
    }

    let line0 = wrapped[0].clone();
    let rest = wrapped[1..].join(" ");
    let row1_pill_space = if open_room && full > pill_w + 4 {
        pill_w
    } else {
        0
    };
    let line1_budget = full.saturating_sub(pad + row1_pill_space).max(1);
    let line1 = truncate(&rest, line1_budget);
    let truncated = width(&rest) > line1_budget;
    let pill_row = (open_room && width(&line1) + pad + pill_w <= full).then_some(1);
    Some(FullWidthToast {
        lines: vec![line0, line1],
        pill_row,
        truncated,
    })
}

pub(super) fn render_full_width_toast(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    layout: FullWidthToast,
) {
    app.toast_truncated = layout.truncated;
    let toast_style = app.theme.style(Role::Toast);
    let pad = area.width >= 3;
    for (idx, line) in layout.lines.iter().enumerate() {
        let y = area.y + idx as u16;
        if y >= area.bottom() {
            break;
        }
        let row_rect = Rect::new(area.x, y, area.width, 1);
        let mut spans = Vec::new();
        let mut used = 0u16;
        if !line.is_empty() {
            let text = if pad {
                format!(" {line} ")
            } else {
                line.clone()
            };
            used = width(&text) as u16;
            spans.push(Span::styled(text, toast_style));
            if layout.truncated && used > 0 {
                let hit_w = used.min(area.width);
                app.hits
                    .add(Rect::new(area.x, y, hit_w, 1), HitId::ToastDetails);
            }
        }
        if layout.pill_row == Some(idx) {
            let gap = u16::from(used > 0);
            let pill_x = area.x + used + gap;
            let pill_w = width(OPEN_PILL) as u16;
            if pill_x + pill_w <= area.right() {
                if gap > 0 {
                    spans.push(Span::raw(" "));
                }
                let pill_style = app
                    .theme
                    .style(Role::Pill)
                    .add_modifier(ratatui::style::Modifier::BOLD);
                spans.push(Span::styled(OPEN_PILL, pill_style));
                app.hits.add(Rect::new(pill_x, y, pill_w, 1), HitId::Toast);
            }
        }
        crate::ui::draw_line(frame.buffer_mut(), row_rect, &Line::from(spans));
    }
}

pub(super) fn monitor_full_width_toast(
    app: &App,
    area_width: u16,
    max_rows: u16,
) -> Option<FullWidthToast> {
    let (text, _) = app.toast.as_ref()?;
    if area_width == 0 {
        return None;
    }
    let buttons = monitor_buttons(app);
    let right = monitor_right_edge(area_width, &buttons);
    let open_room = has_toast_room(app);
    let pill_w = if open_room { width(OPEN_PILL) + 1 } else { 0 };
    if width(text) + 2 + pill_w <= usize::from(right) {
        return None;
    }
    wrap_full_width_toast(text, open_room, usize::from(area_width), max_rows)
}
