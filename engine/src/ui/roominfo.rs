//! The window "Room info", about a room or a space, and the window "New chat or room". Here they
//! are only drawn: what they hold is in `crate::manage`, and what their keys do in `app/rooms.rs`
//! and `app/rooms/`.
//!
//! | File | Holds |
//! |---|---|
//! | `roominfo/window.rs` | Room info as a whole: what stands in its list, how far that is scrolled, what is in its last rows |
//! | `roominfo/facts.rs` | how a fact about the room is laid out, and how long messages are kept, in words |
//! | `roominfo/row.rs` | a row of the list: something that can be done, or a setting and its value |
//! | `roominfo/members.rs` | the row of a member |
//! | `roominfo/knocks.rs` | the row of a request to join, with its reason |
//! | `roominfo/space_rooms.rs` | the row of a room, in the info of a space |
//! | `roominfo/buttons.rs` | the buttons of a row, and those of a page of the settings |
//! | `roominfo/bottom_line.rs` | what the last line says: a question, what became of something, a hint |
//! | `roominfo/subviews.rs` | the pages behind the lines of the room's settings |
//! | `roominfo/confirm.rs` | three of these pages, which say what something does before it is done |
//! | `roominfo/picture.rs` | the page that sets the room's picture |
//! | `roominfo/new_room.rs` | the window "New chat or room" |
//!
//! How a question stands beside its row, and the two questions about a person, are in
//! `ui/row_words.rs` and `ui/moderation.rs`: User info has them, too. In here are the two small
//! ways in for the mouse ([`new_button`], [`title_hit`]) and what several of the files need.

mod bottom_line;
mod buttons;
mod confirm;
mod facts;
mod knocks;
mod members;
mod new_room;
mod picture;
mod row;
mod space_rooms;
mod subviews;
mod window;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::hit::HitId;
use super::modal::centered;
#[cfg(any(test, feature = "fuzzing"))]
pub(super) use super::moderation::{last_admin, raise_words};
use crate::action::Action;
use crate::app::App;
use crate::manage::{Click, InfoRow};
use crate::text::width;
use crate::theme::Role;
pub use new_room::draw_new;
pub use window::draw_info;
#[cfg(any(test, feature = "fuzzing"))]
pub(super) use {bottom_line::confirm_prompt, new_room::drop_words, subviews::short_confirm};

/// The `+` at the right end of the room list's title: new chat or room.
pub fn new_button(frame: &mut Frame, app: &mut App, area: Rect) {
    // The title (" 1 Rooms ") keeps its place; the button only where both fit.
    if area.width < 16 || area.height == 0 {
        return;
    }
    let rect = Rect::new(area.right() - 4, area.y, 3, 1);
    let action = Action::NewRoom;
    frame.render_widget(
        Line::from(Span::styled(" + ", app.theme.style(Role::StatusKey))),
        rect,
    );
    app.hits.add(rect, HitId::Do(action));
}

/// Makes the room's name in the title of the messages pane open the room info: that
/// room's, whichever pane has the focus.
pub fn title_hit(hits: &mut super::hit::HitMap, area: Rect, title: &str) {
    // " 2 " before the name, one space after it, inside the corner.
    let shown = (width(title) as u16 + 4).min(area.width.saturating_sub(2));
    hits.add(
        Rect::new(area.x + 1, area.y, shown, 1),
        hit(Click::OpenInfo),
    );
}

fn hit(click: Click) -> HitId {
    HitId::Do(Action::Manage(click))
}

/// One line of the scrolling part of the room info view.
enum Entry {
    Text(Line<'static>),
    /// Index into the popup's rows.
    Row(usize, InfoRow),
    /// Wrapped continuation line of a join request's reason.
    KnockReason(Line<'static>),
    /// The buttons of the selected row above, a join request's or a room's of a space, where
    /// they do not fit beside its name: a phone has no other way to what they do.
    RowButtons(usize),
    /// The heading of the member list, with the filter.
    Members,
}

fn info_rect(app: &App, frame: &Frame, area: Rect, width: u16, min: u16, max: u16) -> Option<Rect> {
    let mut rect = centered(area, width, area.height.saturating_sub(2).clamp(min, max))?;
    if area.bottom() == frame.area().bottom() {
        let status_h = super::status::height(app, area.width, area.height);
        let max_bottom = area.bottom().saturating_sub(status_h);
        if status_h > 1 && rect.bottom() > max_bottom {
            let trimmed = max_bottom.saturating_sub(rect.y);
            if trimmed >= 5 {
                rect.height = trimmed;
            }
        }
    }
    Some(rect)
}

#[cfg(test)]
mod tests;
