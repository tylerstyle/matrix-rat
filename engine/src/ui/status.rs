//! The status line at the bottom of the screen: how it goes with the connection, what else
//! there is to know, a toast, what the keys do, and a few buttons.
//!
//! What there is to say is one list of items (`items`); how much of it fits is worked out in
//! one place (`fit`), and [`height`] and [`draw`] both ask the same layout. The terminal's line
//! (`terminal`) says what the keys do, the browser's (`browser`) what goes on in the page.

mod browser;
mod buttons;
mod fit;
mod hints;
mod items;
mod notice;
mod row;
mod terminal;
mod toast;
mod update;

#[cfg(test)]
pub(crate) use hints::timeline_open_hint;
pub(crate) use items::sync_status_label;
pub(crate) use toast::notice_fits;

use ratatui::Frame;
use ratatui::layout::Rect;

use crate::app::App;

/// The window is very low with fewer rows than this: the status line takes only one of them.
const LOW: u16 = 5;

/// How many rows the status line needs on a screen of `area_width` by `area_height`: `1`, or
/// `2` where what it has to say does not fit on one. On the phone layout (`app.key_bar`) it
/// never grows, so that the composer and Send stay where the thumb expects them, nor in a very
/// low window.
pub fn height(app: &App, area_width: u16, area_height: u16) -> u16 {
    if app.key_bar || area_height < LOW || area_width == 0 {
        return 1;
    }
    let rows = if app.platform.is_browser() {
        browser::layout(app, area_width, 2).rows()
    } else {
        terminal::layout(app, area_width, 2).rows()
    };
    rows.clamp(1, 2) as u16
}

/// Draws the status line on `area`, the rows that [`height`] gave it.
pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    if area.is_empty() {
        return;
    }
    app.toast_truncated = false;
    if app.platform.is_browser() {
        browser::draw(frame, app, area);
    } else {
        terminal::draw(frame, app, area);
    }
}

/// What stands on `area`, the rows of the status line, so far in this frame.
pub(super) fn written(frame: &mut Frame, area: Rect) -> String {
    let there = frame.buffer_mut();
    let cells = area.positions().filter_map(|at| there.cell(at));
    cells.map(|cell| cell.symbol()).collect()
}

#[cfg(test)]
mod tests;
