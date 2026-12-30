//! What lies over the messages at the edges of the view: pills in its corners (what is being loaded, the
//! way back to the newest message) and the scrollbar.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Scrollbar, ScrollbarOrientation, ScrollbarState};

use super::view::InView;
use crate::app::App;
use crate::text::width;
use crate::theme::{Role, Theme};
use crate::ui::hit::{Button, HitId, HitMap};

/// A pill in a corner: where, what it says, and what a click on it does.
pub(super) type CornerPill = (Rect, &'static str, Option<HitId>);

/// The pills in the corners of the view: what is being loaded, and the way back to the
/// newest message, with what a click on one does. Known before the pictures are drawn,
/// which must not send anything to the terminal under them.
pub(super) fn corner_pills(app: &App, content: Rect, scroll: usize) -> Vec<CornerPill> {
    let mut pills = Vec::new();
    if app.timeline.loading_older && content.width > 24 {
        let label = " loading older messages… ";
        let rect = Rect::new(content.x + 1, content.y, width(label) as u16, 1);
        pills.push((rect, label, None));
    } else if app.timeline.older_failed.is_some()
        && !app.timeline.reached_start
        && app.timeline.at_top
    {
        // Scrolling up asks again (`older_armed`), as do the sync coming back and a pause.
        // Only over the oldest message: scrolled down, it would float over newer ones.
        let label = if content.width > 52 {
            " older messages could not be loaded · scroll up "
        } else {
            " could not load older "
        };
        let label_width = width(label) as u16;
        if content.width > label_width + 1 {
            let rect = Rect::new(content.x + 1, content.y, label_width, 1);
            pills.push((rect, label, None));
        }
    }
    if app.timeline.loading_newer && content.width > 26 && (scroll == 0 || content.width > 38) {
        let label = " loading newer messages… ";
        let rect = Rect::new(content.x + 1, content.bottom() - 1, width(label) as u16, 1);
        pills.push((rect, label, None));
    }
    if scroll > 0 {
        let label = " ↓ newest ";
        let label_width = width(label) as u16;
        if content.width > label_width + 1 {
            let rect = Rect::new(
                content.right() - label_width - 1,
                content.bottom() - 1,
                label_width,
                1,
            );
            pills.push((rect, label, Some(HitId::Button(Button::JumpToNewest))));
        }
    }
    pills
}

/// Draws the pills, over the pictures too.
pub(super) fn draw_pills(
    frame: &mut Frame,
    hits: &mut HitMap,
    theme: &Theme,
    pills: Vec<CornerPill>,
) {
    for (rect, label, hit) in pills {
        let label = Span::styled(label, theme.style(Role::Pill));
        frame.render_widget(Line::from(label), rect);
        if let Some(hit) = hit {
            hits.add(rect, hit);
        }
    }
}

/// Draws the scrollbar into the last column of `area`, if there is more than fits.
pub(super) fn draw_scrollbar(frame: &mut Frame, theme: &Theme, area: Rect, seen: &InView) {
    let (positions, at) = seen.position();
    if positions < 2 {
        return;
    }
    let mut state = ScrollbarState::new(positions).position(at);
    let bar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
        .begin_symbol(None)
        .end_symbol(None)
        .track_symbol(Some("│"))
        .thumb_symbol("┃")
        .track_style(theme.style(Role::Scrollbar))
        .thumb_style(theme.style(Role::ScrollbarThumb));
    frame.render_stateful_widget(bar, area, &mut state);
}
