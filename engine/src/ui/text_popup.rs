//! The window of a text that only scrolls: the message details, the doctor's report, a crash
//! note, a summary, a notice.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;

use super::modal::{centered, popup};
use super::pills::{Pill, pill_row, rows_of};
use crate::app::App;
use crate::scroll;

/// What such a window shows.
#[derive(Default)]
pub(super) struct TextPopup<'a> {
    /// Its width where the screen has it, with the frame.
    pub(super) width: u16,
    pub(super) title: &'a str,
    pub(super) footer: &'a str,
    /// Stays in sight above the text.
    pub(super) head: Vec<Line<'static>>,
    pub(super) text: Vec<Line<'static>>,
    /// Stay in sight under the text, after a blank row.
    pub(super) pills: Vec<Pill<'a>>,
}

/// The columns for the words of a window of at most `width` columns.
pub(super) fn room_for_text(area: Rect, width: u16) -> u16 {
    // Inside the border and its padding.
    width.min(area.width.saturating_sub(2)).saturating_sub(4)
}

/// Draws the window in the middle of `area`: as high as what it shows, as far as the screen
/// allows; the rest scrolls. Returns its inside, and the columns that are left beside the last
/// button. `None` where there is no room for it.
pub(super) fn text_popup(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    lines: &mut scroll::Text,
    show: TextPopup,
) -> Option<(Rect, Rect)> {
    let height = u16::try_from(show.head.len() + show.text.len())
        .unwrap_or(u16::MAX)
        .saturating_add(show.under(room_for_text(area, show.width)) + 2);
    let most = area.height.saturating_sub(2).max(5);
    let rect = centered(area, show.width, height.min(most))?;
    draw_in(frame, app, area, rect, lines, show)
}

/// Draws the window of `rect`, which has its frame around it.
pub(super) fn draw_in(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    rect: Rect,
    lines: &mut scroll::Text,
    show: TextPopup,
) -> Option<(Rect, Rect)> {
    let inside = rect.height.saturating_sub(2);
    // The buttons keep a row, then the text, then what stays above it.
    let least = u16::from(!show.pills.is_empty());
    let line = usize::from(!show.text.is_empty());
    let above = u16::try_from(show.head.len() + line).unwrap_or(u16::MAX);
    let under = show
        .under(rect.width.saturating_sub(4))
        .min(inside.saturating_sub(above).max(least));
    let rows = usize::from(inside.saturating_sub(under));
    let head = show.head.len().min(rows.saturating_sub(line));
    let page = (rows - head).max(1);
    let title = lines.drawn(page, show.text.len(), show.title);
    let inner = popup(frame, app, area, rect, &title, show.footer);
    if inner.width < 10 || inner.height == 0 {
        return None;
    }
    let text = show.text.iter().skip(lines.scroll).take(page);
    for (line, y) in show
        .head
        .iter()
        .take(head)
        .chain(text)
        .zip(inner.y..inner.bottom().saturating_sub(under))
    {
        let row = Rect::new(inner.x, y, inner.width, 1);
        crate::ui::draw_line(frame.buffer_mut(), row, line);
    }
    // The first row under the text stays blank, if there is more than one.
    let buttons = under.saturating_sub(1).max(least);
    let row = Rect::new(inner.x, inner.bottom() - buttons, inner.width, buttons);
    let theme = app.theme.clone();
    let rest = pill_row(frame, &mut app.hits, &theme, row, &show.pills);
    Some((inner, rest))
}

impl TextPopup<'_> {
    /// The rows under the text in a window of `room` columns: a blank one and the buttons.
    fn under(&self, room: u16) -> u16 {
        let labels: Vec<&str> = self.pills.iter().map(|pill| pill.label).collect();
        match rows_of(&labels, room) {
            0 => 0,
            rows => rows + 1,
        }
    }
}

#[cfg(test)]
mod tests;
