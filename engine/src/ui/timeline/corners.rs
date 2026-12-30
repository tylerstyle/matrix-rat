//! The pills in the corners of the view: what is being loaded, and the way back to the newest
//! message.

use ratatui::layout::Rect;

use crate::app::App;
use crate::text::width;
use crate::ui::hit::{Button, HitId};

/// The pills in the corners of the view: what is being loaded, and the way back to the
/// newest message, with what a click on one does. Known before the pictures are drawn,
/// which must not send anything to the terminal under them.
pub(super) fn corner_pills(
    app: &App,
    content: Rect,
    scroll: usize,
) -> Vec<(Rect, &'static str, Option<HitId>)> {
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
