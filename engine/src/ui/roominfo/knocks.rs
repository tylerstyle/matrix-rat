//! The row of a request to join: who asks, why, and on the selected row the buttons that accept,
//! decline or ban. The reason is written by whoever asks, and is cut to a length
//! ([`bounded_knock_reason`]). Where it or the buttons have no room in the row, `window.rs` gives
//! them lines of their own below it.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::buttons::{buttons_width, draw_pill_buttons};
use crate::app::App;
use crate::manage::Click;
use crate::matrix::RoomKnockRequest;
use crate::text::{sanitize_line, truncate, width};
use crate::theme::{Role, Theme};
use crate::ui::modal::fit;

pub(super) fn bounded_knock_reason(raw: Option<&str>) -> Option<String> {
    raw.map(|r| truncate(sanitize_line(r).trim(), crate::model::Deletion::REASON_MAX))
        .filter(|r| !r.is_empty())
}

pub(super) fn knock_buttons(req: &RoomKnockRequest, short: bool) -> Vec<(&'static str, Click)> {
    let mut buttons = Vec::new();
    if req.acceptable {
        buttons.push((
            if short { "accept" } else { " accept " },
            Click::KnockAccept,
        ));
    }
    if req.declinable {
        buttons.push((
            if short { "decline" } else { " decline " },
            Click::KnockDecline,
        ));
    }
    if req.bannable {
        buttons.push((if short { "ban" } else { " ban " }, Click::KnockBan));
    }
    buttons
}

pub(super) fn knock_id_and_reason(
    clean_id: &str,
    clean_reason: Option<&str>,
    room: usize,
    buttons_w: usize,
) -> (String, String, bool) {
    let left = room.saturating_sub(buttons_w);
    let name_width = (room * 2 / 5).clamp(8, 22).min(left);
    let rest_w = left.saturating_sub(name_width);
    if let Some(reason) = clean_reason.filter(|r| !r.is_empty())
        && rest_w > 12
    {
        let id_cap = (width(clean_id) + 2).min(rest_w / 2).max(8);
        let id_str = format!("{} ", fit(clean_id, id_cap.saturating_sub(1)));
        let r_space = rest_w.saturating_sub(width(&id_str));
        let inline = format!("· {reason}");
        if r_space >= width(&inline) {
            return (id_str, inline, true);
        }
    }
    (
        fit(clean_id, rest_w.saturating_sub(1)),
        String::new(),
        false,
    )
}

#[expect(clippy::too_many_arguments)]
pub(super) fn knock_row(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    req: &RoomKnockRequest,
    rect: Rect,
    marker: Span<'static>,
    name_style: ratatui::style::Style,
    with_buttons: bool,
) {
    let room = (rect.width as usize).saturating_sub(2);
    let mut buttons = if with_buttons {
        knock_buttons(req, false)
    } else {
        Vec::new()
    };
    let mut buttons_w = buttons_width(&buttons);
    if buttons_w + 12 > room {
        buttons.clear();
        buttons_w = 0;
    }
    let left = room.saturating_sub(buttons_w);
    let name_width = (room * 2 / 5).clamp(8, 22).min(left);
    let clean_name = sanitize_line(&req.name);
    let clean_id = sanitize_line(&req.user_id);
    let name = format!("{} ", fit(&clean_name, name_width.saturating_sub(1)));
    let clean_reason = bounded_knock_reason(req.reason.as_deref());
    let (id_part, reason_part, _) =
        knock_id_and_reason(&clean_id, clean_reason.as_deref(), room, buttons_w);
    let used = 2 + width(&name) + width(&id_part) + width(&reason_part);
    let mut spans = vec![
        marker,
        Span::styled(name, name_style),
        Span::styled(id_part, theme.style(Role::Muted)),
    ];
    if !reason_part.is_empty() {
        spans.push(Span::styled(reason_part, theme.style(Role::Text)));
    }
    let pad = (rect.width as usize).saturating_sub(used + buttons_w);
    if pad > 0 {
        spans.push(Span::raw(" ".repeat(pad)));
    }
    crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
    draw_pill_buttons(frame, app, theme, rect, buttons_w, &buttons);
}

#[cfg(test)]
mod tests;
