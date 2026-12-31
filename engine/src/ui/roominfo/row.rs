//! One row of the list in Room info ([`info_row`]): something that can be done, with how it is now,
//! or a setting and its value. Each row registers what a click on it does. The rows of a member, of
//! a request to join and of a room of a space are drawn in files of their own.

use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use super::hit;
use super::knocks::knock_row;
use super::members::member_row;
use super::space_rooms::child_row;
use super::subviews::allowed_spaces;
use crate::app::App;
use crate::manage::{Click, InfoPopup, InfoRow, RoomSetting, address_entries, notify_label};
use crate::matrix::RoomJoinRule;
use crate::text::{sanitize_line, truncate, width};
use crate::theme::{Role, Theme};
use crate::ui::hit::{HitId, InputTarget};

const ACTION_LABEL: usize = 18;

/// Draws one selectable row and registers what clicking it does. Returns where the
/// text cursor belongs if the row is being typed into.
#[expect(clippy::too_many_arguments)]
pub(super) fn info_row(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    info: &mut InfoPopup,
    rect: Rect,
    index: usize,
    row: InfoRow,
    selected: bool,
    busy: bool,
) -> Option<Position> {
    let marker = Span::styled(
        if selected { "› " } else { "  " },
        theme.style(Role::TitleFocused),
    );
    let label_style = if selected {
        theme.style(Role::TitleFocused)
    } else {
        theme.style(Role::Text)
    };
    let finish = |frame: &mut Frame, spans: Vec<Span<'static>>| {
        crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
    };

    if let Some(req) = info.knock_request(row) {
        app.hits.add(rect, hit(Click::Select(index)));
        knock_row(
            frame,
            app,
            theme,
            req,
            rect,
            marker,
            label_style,
            selected && !busy,
        );
        return None;
    }

    if let Some(child) = info.child(row) {
        app.hits.add(rect, hit(Click::Select(index)));
        let can_edit = info.can_edit_children();
        child_row(
            frame,
            app,
            theme,
            child,
            can_edit,
            rect,
            marker,
            label_style,
            selected && !busy,
        );
        return None;
    }

    if let Some(pack) = info.image_pack(row) {
        app.hits.add(rect, hit(Click::Row(index)));
        let clean_name = sanitize_line(&pack.name);
        let (status, role) = if pack.is_enabled_globally {
            ("● all rooms", Role::StatusOk)
        } else if info.space {
            ("○ this space", Role::Muted)
        } else {
            ("○ this room", Role::Muted)
        };
        let room = (rect.width as usize).saturating_sub(2);
        let status_w = width(status);
        let name_space = room.saturating_sub(status_w + 1);
        let name = truncate(&clean_name, name_space);
        let pad = room.saturating_sub(width(&name) + status_w);
        finish(
            frame,
            vec![
                marker,
                Span::styled(name, label_style),
                Span::raw(" ".repeat(pad)),
                Span::styled(truncate(status, room), theme.style(role)),
            ],
        );
        return None;
    }

    if let Some(member) = info.member(row) {
        app.hits.add(rect, hit(Click::Select(index)));
        member_row(
            frame,
            app,
            theme,
            member,
            rect,
            marker,
            label_style,
            selected && !busy,
        );
        return None;
    }

    // Name or topic while it is typed: the whole row is the input.
    if let Some((typed_in, text)) = info.on_top.field_mut()
        && typed_in == row
    {
        let label = row.edit_label();
        let value_x = rect.x + 2 + ACTION_LABEL as u16;
        let space = (rect.width as usize).saturating_sub(2 + ACTION_LABEL + 1);
        let view = text.view(space, false);
        let x = (value_x + view.cursor_col as u16).min(rect.right().saturating_sub(1));
        let rest = "_".repeat(space.saturating_sub(width(&view.text)));
        finish(
            frame,
            vec![
                marker,
                Span::styled(format!("{label:<ACTION_LABEL$}"), label_style),
                Span::raw(view.text),
                Span::styled(rest, theme.style(Role::Border)),
            ],
        );
        app.hits.add(
            Rect::new(rect.x, rect.y, value_x.saturating_sub(rect.x), 1),
            HitId::InputLabel(InputTarget::InfoEdit(row)),
        );
        app.hits.add(
            Rect::new(value_x, rect.y, rect.right().saturating_sub(value_x), 1),
            HitId::Input(InputTarget::InfoEdit(row)),
        );
        return Some(Position::new(x, rect.y));
    }

    if row == InfoRow::SettingsToggle {
        let arrow = if info.settings_open { "▾" } else { "▸" };
        let style = if selected {
            theme.style(Role::TitleFocused).add_modifier(Modifier::BOLD)
        } else {
            theme.style(Role::SidebarSection)
        };
        let label = format!("{arrow} Room settings");
        let space = (rect.width as usize).saturating_sub(2);
        finish(
            frame,
            vec![marker, Span::styled(truncate(&label, space), style)],
        );
        app.hits.add(rect, hit(Click::Row(index)));
        return None;
    }

    if row == InfoRow::Notify {
        let level = info.details.as_ref().and_then(|d| d.notify);
        let text = level.map_or("", notify_label);
        let (shown_label, shown_text) =
            notify_row_parts(rect.width as usize, "Notifications", text);
        let arrow = theme.style(Role::StatusKey);
        let left_x = rect.x + 2 + width(&shown_label) as u16;
        let right_x = left_x + 2 + width(&shown_text) as u16;
        app.hits.add(rect, hit(Click::Row(index)));
        if right_x + 2 <= rect.right() {
            let (left_hit, right_hit) = if app.key_bar {
                // On phones, widen `◂` across the blank gap left of it (keeping
                // `Click::Row` for the label) and `▸` to the border: over the popup's
                // one column of padding too, which was a dead cell (OnePlus round).
                let label_end = rect.x + 2 + width(shown_label.trim_end()) as u16;
                let left_hit_x = label_end.min(left_x);
                (
                    Rect::new(
                        left_hit_x,
                        rect.y,
                        (left_x + 2).saturating_sub(left_hit_x),
                        1,
                    ),
                    Rect::new(
                        right_x,
                        rect.y,
                        (rect.right() + 1).saturating_sub(right_x),
                        1,
                    ),
                )
            } else {
                (
                    Rect::new(left_x, rect.y, 2, 1),
                    Rect::new(right_x, rect.y, 2, 1),
                )
            };
            app.hits.add(left_hit, hit(Click::Step(index, -1)));
            app.hits.add(right_hit, hit(Click::Step(index, 1)));
        }
        finish(
            frame,
            vec![
                marker,
                Span::styled(shown_label, label_style),
                Span::styled("◂ ", arrow),
                Span::styled(shown_text, theme.style(Role::Text)),
                Span::styled(" ▸", arrow),
            ],
        );
        return None;
    }

    let (label, label_style) = match row {
        InfoRow::Favourite => ("Favourite", label_style),
        InfoRow::LowPriority => ("Low priority", label_style),
        InfoRow::Notify => ("Notifications", label_style),
        InfoRow::Pinned => ("Pinned messages", label_style),
        InfoRow::Gallery => ("Media and files", label_style),
        InfoRow::Name => ("Rename…", label_style),
        InfoRow::Topic => ("Change topic…", label_style),
        InfoRow::Invite => ("Invite someone…", label_style),
        InfoRow::OwnName => ("Name in room…", label_style),
        InfoRow::AddToSpace => ("Add to a space…", label_style),
        InfoRow::RemoveFromSpace => ("Remove from space", label_style),
        InfoRow::AddChild => ("Add a room…", label_style),
        InfoRow::Leave => (info.leave_label(), theme.style(Role::Error)),
        InfoRow::Setting(setting) => (
            match setting {
                RoomSetting::JoinRule => "  Who can join",
                RoomSetting::GuestAccess => "  Guest access",
                RoomSetting::Directory => "  Room directory",
                RoomSetting::History => "  History",
                RoomSetting::Encryption => "  Encryption",
                RoomSetting::Picture => "  Room picture",
                RoomSetting::Addresses => "  Addresses",
                RoomSetting::Direct => "  Direct chat",
                RoomSetting::Permissions => "  Permissions",
                RoomSetting::Upgrade => "  Upgrade room…",
            },
            label_style,
        ),
        InfoRow::SettingsToggle
        | InfoRow::KnockRequest(_)
        | InfoRow::ImagePack(_)
        | InfoRow::Member(_)
        | InfoRow::Child(_) => ("", label_style),
    };
    let mut spans = vec![
        marker,
        Span::styled(format!("{label:<ACTION_LABEL$}"), label_style),
    ];
    app.hits.add(rect, hit(Click::Row(index)));
    let space = (rect.width as usize).saturating_sub(2 + ACTION_LABEL);
    match row {
        InfoRow::RemoveFromSpace => {
            if let Some(in_space) = &info.in_space {
                // A space we may not change says so on the row, as "Add a room…" does.
                let (tag, role) = if in_space.can_edit {
                    ("", Role::Text)
                } else {
                    (" (read-only)", Role::Muted)
                };
                let name = truncate(&in_space.name, space.saturating_sub(width(tag)));
                spans.push(Span::styled(name, theme.style(role)));
                spans.push(Span::styled(truncate(tag, space), theme.style(Role::Muted)));
            }
        }
        InfoRow::AddChild if !info.can_edit_children() => {
            spans.push(Span::styled(
                truncate("(read-only)", space),
                theme.style(Role::Muted),
            ));
        }
        InfoRow::OwnName => {
            let name = info
                .details
                .as_ref()
                .and_then(|d| d.own_display_name.as_deref())
                .map(sanitize_line)
                .filter(|s| !s.is_empty());
            match name {
                Some(name) => spans.push(Span::styled(
                    truncate(&name, space),
                    theme.style(Role::Text),
                )),
                None => spans.push(Span::styled(
                    truncate("default", space),
                    theme.style(Role::Muted),
                )),
            }
        }
        InfoRow::Setting(setting) => {
            if let Some(details) = &info.details {
                let editable = info.setting_editable(setting);
                let (value, role) = match setting {
                    RoomSetting::JoinRule => {
                        let mut base = details
                            .join_rule
                            .map_or("unknown", |r| r.label())
                            .to_owned();
                        let mut tail = String::new();
                        if details.join_rule.is_some_and(RoomJoinRule::through_spaces)
                            && let Some((spaces, more)) = allowed_spaces(&details.allow)
                        {
                            base = format!("{base} · {spaces}");
                            tail = more;
                        }
                        if !editable {
                            tail.push_str(" (read-only)");
                        }
                        // The names give way, not how many more there are, nor that it
                        // can't be changed.
                        let base = truncate(&base, space.saturating_sub(width(&tail)));
                        let role = if editable { Role::Text } else { Role::Muted };
                        (format!("{base}{tail}"), role)
                    }
                    RoomSetting::GuestAccess => {
                        let base = match info.guests.value() {
                            None => "checking…",
                            Some(Err(_)) => "could not be read",
                            Some(Ok(access)) => access.label(),
                        };
                        if !editable {
                            (format!("{base} (read-only)"), Role::Muted)
                        } else if info.guests.known().is_some() {
                            (base.to_owned(), Role::Text)
                        } else {
                            (base.to_owned(), Role::Muted)
                        }
                    }
                    RoomSetting::Directory => match info.listed.value() {
                        None => ("checking…".to_owned(), Role::Muted),
                        Some(Err(_)) => ("could not be read".to_owned(), Role::Muted),
                        Some(Ok(true)) => ("● listed".to_owned(), Role::StatusOk),
                        Some(Ok(false)) => ("○ not listed".to_owned(), Role::Muted),
                    },
                    RoomSetting::History => {
                        let base = details.history_visibility.map_or("unknown", |h| h.label());
                        if editable {
                            (base.to_owned(), Role::Text)
                        } else {
                            (format!("{base} (read-only)"), Role::Muted)
                        }
                    }
                    RoomSetting::Encryption => match details.encrypted {
                        Some(true) => ("on · cannot be turned off".to_owned(), Role::StatusOk),
                        Some(false) if editable => ("off · turn on…".to_owned(), Role::Text),
                        Some(false) => ("off (read-only)".to_owned(), Role::Muted),
                        None => ("unknown (read-only)".to_owned(), Role::Muted),
                    },
                    RoomSetting::Picture => {
                        let base = if details.avatar_url.is_some() {
                            "set"
                        } else {
                            "none"
                        };
                        if editable {
                            let role = if details.avatar_url.is_some() {
                                Role::Text
                            } else {
                                Role::Muted
                            };
                            (format!("{base}…"), role)
                        } else {
                            (format!("{base} (read-only)"), Role::Muted)
                        }
                    }
                    RoomSetting::Addresses => {
                        let entries = address_entries(details);
                        let base = if let Some(main) = &details.canonical_alias {
                            let extra = entries.len().saturating_sub(1);
                            if extra > 0 {
                                format!("{main} (+{extra})")
                            } else {
                                main.clone()
                            }
                        } else if !entries.is_empty() {
                            format!("{} unpublished", entries.len())
                        } else {
                            "none".to_owned()
                        };
                        if !editable {
                            (format!("{base} (read-only)"), Role::Muted)
                        } else if entries.is_empty() {
                            (base, Role::Muted)
                        } else {
                            (base, Role::Text)
                        }
                    }
                    RoomSetting::Direct => {
                        if details.direct {
                            ("● yes".to_owned(), Role::StatusOk)
                        } else {
                            ("○ no".to_owned(), Role::Muted)
                        }
                    }
                    RoomSetting::Permissions => {
                        if editable {
                            ("edit…".to_owned(), Role::Text)
                        } else {
                            ("view (read-only)".to_owned(), Role::Muted)
                        }
                    }
                    RoomSetting::Upgrade => {
                        let version = details.version.as_deref().map_or_else(
                            || "version unknown".to_owned(),
                            |v| format!("version {v}"),
                        );
                        if details.tombstoned {
                            (format!("{version} · replaced"), Role::Muted)
                        } else if details.permissions_pending {
                            (format!("{version} (loading…)"), Role::Muted)
                        } else if editable {
                            (format!("{version} · upgrade…"), Role::Text)
                        } else if info.bridged && details.settings_power.can_upgrade {
                            (format!("{version} (bridged)"), Role::Muted)
                        } else {
                            (format!("{version} (read-only)"), Role::Muted)
                        }
                    }
                };
                spans.push(Span::styled(truncate(&value, space), theme.style(role)));
            }
        }
        InfoRow::Favourite | InfoRow::LowPriority => {
            let on = info.details.as_ref().map_or(
                if row == InfoRow::LowPriority {
                    info.kind == crate::model::RoomKind::LowPriority
                } else {
                    info.kind == crate::model::RoomKind::Favourite
                },
                |d| {
                    if row == InfoRow::LowPriority {
                        d.low_priority
                    } else {
                        d.favourite
                    }
                },
            );
            let (text, role) = if on {
                ("● on", Role::StatusOk)
            } else {
                ("○ off", Role::Muted)
            };
            spans.push(Span::styled(text, theme.style(role)));
        }
        InfoRow::Notify
        | InfoRow::Pinned
        | InfoRow::Gallery
        | InfoRow::Name
        | InfoRow::Topic
        | InfoRow::Invite
        | InfoRow::AddToSpace
        | InfoRow::Leave
        | InfoRow::KnockRequest(_)
        | InfoRow::AddChild
        | InfoRow::Child(_)
        | InfoRow::ImagePack(_)
        | InfoRow::SettingsToggle
        | InfoRow::Member(_) => {}
    }
    finish(frame, spans);
    None
}

/// Computes the padded label and displayed value text for `InfoRow::Notify` so both
/// `◂` and `▸` stay visible (and clickable) at narrow phone widths while preserving the
/// standard `ACTION_LABEL` column alignment on wide screens.
fn notify_row_parts(rect_width: usize, label: &str, text: &str) -> (String, String) {
    let row_avail = rect_width.saturating_sub(2);
    let label_w = width(label);
    let min_label_col = label_w + 1;
    let longest_val_w =
        4 + width(notify_label(crate::matrix::NotifyLevel::Mentions)).max(width(text));
    if min_label_col + longest_val_w <= row_avail {
        // Align across all three levels (`All messages`, `Mentions only`, `Muted`) so `◂`
        // does not jump horizontally when stepping through options.
        let label_col = row_avail
            .saturating_sub(longest_val_w)
            .clamp(min_label_col, ACTION_LABEL);
        return (format!("{label:<label_col$}"), text.to_owned());
    }
    let val_w = 4 + width(text);
    if min_label_col + val_w <= row_avail {
        return (format!("{label:<min_label_col$}"), text.to_owned());
    }
    if row_avail >= min_label_col + 5 {
        let budget = row_avail - min_label_col - 4;
        return (format!("{label:<min_label_col$}"), truncate(text, budget));
    }
    let value_budget = row_avail.saturating_sub(4).min(width(text));
    let label_budget = row_avail.saturating_sub(4 + value_budget);
    let trimmed = if label_budget >= 2 {
        format!("{} ", truncate(label, label_budget - 1))
    } else {
        truncate(label, label_budget)
    };
    let final_val_budget = row_avail.saturating_sub(width(&trimmed) + 4);
    (trimmed, truncate(text, final_val_budget))
}

#[cfg(test)]
mod tests;
