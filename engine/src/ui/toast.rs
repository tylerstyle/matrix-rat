//! The whole of a notice that had no room in the status line.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::modal::centered;
use super::text_popup::{TextPopup, draw_in, room_for_text};
use crate::app::App;
use crate::modal::ToastPopup;
use crate::text::sanitize;
use crate::theme::Role;

pub(super) fn toast(frame: &mut Frame, app: &mut App, area: Rect, notice: &mut ToastPopup) {
    let width = 56u16.min(area.width.saturating_sub(2));
    let room = room_for_text(area, width).max(1);
    let lines = crate::text::wrap(&sanitize(&notice.text), room.into());
    // It has no buttons: a blank row under the words, where there is one.
    let height = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(3)
        .max(5);
    let Some(rect) = centered(area, width, height) else {
        return;
    };
    let footer = if lines.len() > usize::from(rect.height - 2) {
        "↑↓ scroll · Esc close"
    } else {
        "Enter · Esc close"
    };
    let style = app.theme.style(Role::Text);
    let line = |words| Line::from(Span::styled(words, style));
    let show = TextPopup {
        width,
        title: "Notice",
        footer,
        text: lines.into_iter().map(line).collect(),
        ..TextPopup::default()
    };
    draw_in(frame, app, area, rect, &mut notice.lines, show);
}
