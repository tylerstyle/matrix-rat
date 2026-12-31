//! The row of a room in the info of a space: its name, whether it is a space itself, is suggested
//! or is one that we are not in, and on the selected row the buttons that open it, suggest it or
//! take it out. Where the buttons have no room beside the name, `window.rs` gives them a line of
//! their own.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::buttons::draw_pill_buttons;
use crate::app::App;
use crate::manage::Click;
use crate::matrix::SpaceChild;
use crate::text::{sanitize_line, width};
use crate::theme::{Role, Theme};
use crate::ui::modal::fit;

/// What can be done with a room of a space.
pub(super) fn child_buttons(
    child: &SpaceChild,
    joined: bool,
    can_edit: bool,
) -> Vec<(&'static str, Click)> {
    let open = if joined { " open " } else { " preview " };
    let mut buttons = vec![(open, Click::ChildOpen)];
    if can_edit {
        let suggest = if child.suggested {
            " unsuggest "
        } else {
            " suggest "
        };
        buttons.push((suggest, Click::ChildSuggest));
        buttons.push((" remove ", Click::ChildRemove));
    }
    buttons
}

/// What a room of a space is, in fewer than `room` columns. Where not all of it fits, that it is
/// suggested goes first (its button says so, too), then that it is a space: that we are not in it
/// stays longest.
fn child_tag(child: &SpaceChild, joined: bool, room: usize) -> (String, Role) {
    for (space, suggested) in [(true, true), (true, false), (false, false)] {
        let suggested = suggested && child.suggested;
        let mut words = Vec::new();
        if space && child.space {
            words.push("space");
        }
        if suggested {
            words.push("suggested");
        }
        if !joined {
            words.push("not joined");
        }
        let tag = words.join(" · ");
        if width(&tag) < room {
            let role = if suggested {
                Role::StatusKey
            } else {
                Role::Muted
            };
            return (tag, role);
        }
    }
    (String::new(), Role::Muted)
}

/// A room of a space: its name (or id, where nobody could name it), what it is,
/// and on the selected row what can be done.
#[expect(clippy::too_many_arguments)]
pub(super) fn child_row(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    child: &SpaceChild,
    can_edit: bool,
    rect: Rect,
    marker: Span<'static>,
    name_style: ratatui::style::Style,
    with_buttons: bool,
) {
    let joined = app.child_joined(child);
    let room = (rect.width as usize).saturating_sub(2);
    let mut buttons = if with_buttons {
        child_buttons(child, joined, can_edit)
    } else {
        Vec::new()
    };
    let mut buttons_width: usize = buttons.iter().map(|(label, _)| width(label) + 1).sum();
    // What does not fit beside a few letters of the name gives way: first words of the tag,
    // then the buttons.
    if buttons_width + 12 > room {
        buttons.clear();
        buttons_width = 0;
    }
    let (tag, role) = child_tag(child, joined, room.saturating_sub(buttons_width + 12));
    let tag_width = width(&tag) + usize::from(!tag.is_empty());
    let left = room.saturating_sub(tag_width + buttons_width);
    let (name, style) = if child.name.is_empty() {
        (sanitize_line(&child.room_id), theme.style(Role::Muted))
    } else {
        (sanitize_line(&child.name), name_style)
    };
    let name = fit(&name, left);
    let used = 2 + width(&name);
    let pad = (rect.width as usize).saturating_sub(used + width(&tag) + buttons_width);
    let spans = vec![
        marker,
        Span::styled(name, style),
        Span::raw(" ".repeat(pad)),
        Span::styled(tag, theme.style(role)),
    ];
    crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
    draw_pill_buttons(frame, app, theme, rect, buttons_width, &buttons);
}

#[cfg(test)]
mod tests;
