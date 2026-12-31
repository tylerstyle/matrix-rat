//! The row of a member in Room info: the name, the ID, and at the right end the role and whether
//! they are invited, banned or ignored. On the selected row there are buttons for what can be done
//! with them. Where these and the words at the end do not both fit beside the name, only the
//! buttons are shown; where they do not fit either, the words again, if there is room.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::buttons::draw_pill_buttons;
use crate::app::App;
use crate::manage::Click;
use crate::matrix::RoomMember;
use crate::text::width;
use crate::theme::{Role, Theme};
use crate::ui::modal::fit;

#[expect(clippy::too_many_arguments)]
pub(super) fn member_row(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    member: &RoomMember,
    rect: Rect,
    marker: Span<'static>,
    name_style: ratatui::style::Style,
    with_buttons: bool,
) {
    let ignored = app.is_user_ignored(&member.user_id);
    let room = (rect.width as usize).saturating_sub(2);
    // Right end: the role, "invited" or "ignored"; on the selected row what can be done.
    let mut tag = crate::manage::member_role_display(member.role, member.power_level).into_owned();
    if member.invited {
        tag = if tag.is_empty() {
            "invited".to_owned()
        } else {
            format!("{tag} · invited")
        };
    }
    if member.banned {
        tag = if tag.is_empty() {
            "banned".to_owned()
        } else {
            format!("{tag} · banned")
        };
    }
    if ignored {
        tag = if tag.is_empty() {
            "ignored".to_owned()
        } else {
            format!("{tag} · ignored")
        };
    }
    let mut buttons: Vec<(&str, Click)> = Vec::new();
    if with_buttons && !member.own {
        if !member.banned {
            buttons.push((" chat ", Click::MemberChat));
        }
        if member.role_editable {
            buttons.push((" role ", Click::MemberRole));
        }
        buttons.push((
            if ignored { " unignore " } else { " ignore " },
            Click::MemberIgnore,
        ));
        if member.bannable {
            buttons.push((" ban ", Click::MemberBan));
        }
        if member.removable {
            buttons.push((" remove ", Click::MemberRemove));
        }
        if member.unbannable {
            buttons.push((" unban ", Click::MemberUnban));
        }
    }
    if with_buttons && member.own && member.role_editable {
        buttons.push((" role ", Click::MemberRole));
    }
    let buttons_width: usize = buttons.iter().map(|(label, _)| width(label) + 1).sum();
    let mut buttons_width = buttons_width;
    let tag_width = width(&tag) + usize::from(!tag.is_empty());
    // What does not fit gives way: first the tag next to the buttons, then the buttons.
    if buttons_width + tag_width + 12 > room {
        if buttons_width > 0 && buttons_width + 12 <= room {
            tag.clear();
        } else {
            buttons.clear();
            buttons_width = 0;
            // Without buttons the tag may still be too much for a narrow row.
            if tag_width + 12 > room {
                tag.clear();
            }
        }
    }
    let tag_width = width(&tag) + usize::from(!tag.is_empty());
    let left = room.saturating_sub(tag_width + buttons_width);
    // The same on every row, whatever stands at its right end.
    let name_width = (room * 2 / 5).clamp(8, 26).min(left);
    let mut name = member.name.clone();
    if member.own {
        name.push_str(" (you)");
    }
    // Cut and padded by what they take on screen: names may hold wide characters.
    let name = format!("{} ", fit(&name, name_width.saturating_sub(1)));
    let id_width = left.saturating_sub(name_width);
    let id = fit(&member.user_id, id_width.saturating_sub(1));
    let used = 2 + width(&name) + width(&id);
    let mut spans = vec![
        marker,
        Span::styled(name, name_style),
        Span::styled(id, theme.style(Role::Muted)),
    ];
    let role = if ignored {
        Role::Error
    } else if member.role > crate::matrix::MemberRole::User {
        Role::StatusKey
    } else {
        Role::Muted
    };
    let pad = (rect.width as usize).saturating_sub(used + width(&tag) + buttons_width);
    spans.push(Span::raw(" ".repeat(pad)));
    spans.push(Span::styled(tag, theme.style(role)));
    crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
    draw_pill_buttons(frame, app, theme, rect, buttons_width, &buttons);
}
