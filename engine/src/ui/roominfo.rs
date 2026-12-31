//! Drawing the room popups: "New chat or room" (join, direct chat, create, invite) and
//! "Room info" with its member list. Also the two small ways in for the mouse.

mod confirm;
mod moderation;
mod new_room;
mod picture;
mod subviews;

use super::form::News;
use super::hit::{HitId, InputTarget};
use super::modal::{centered, draw_last_row, popup, popup_told, row};
use super::pills::{Pill, pill_row};
use crate::action::Action;
use crate::app::App;
use crate::app::question::About;
use crate::manage::{
    Ask, Click, Confirm, InfoPopup, InfoRow, RoomSetting, address_entries, enter_or_tap,
    notify_label,
};
use crate::matrix::{RoomJoinRule, RoomKnockRequest, RoomMember, RoomRetention, SpaceChild};
use crate::rowguard::CHOOSE_ANOTHER;
use crate::scroll::{self, Drawn, Stay};
use crate::text::{sanitize_line, truncate, width, wrap, wrap_at_spaces};
use crate::theme::{Role, Theme};
pub(super) use moderation::{
    BAN_PROMPT_ROWS, RoleQuestion, RoleRows, at_stake, draw_ban_prompt, draw_role_chooser,
    title_naming, title_room,
};
pub use new_room::draw_new;
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use subviews::{allowed_spaces, draw_setting_subview, tight_pills_width};

#[cfg(any(test, feature = "fuzzing"))]
pub(super) use {
    moderation::{last_admin, raise_words},
    new_room::drop_words,
    subviews::short_confirm,
};

const USER_SEARCH_MAX_ROWS: usize = 5;
/// Under the people found, where the server has more of them. With its indent it fits
/// the window on a phone of 36 columns.
const MORE_PEOPLE: &str = "More people match: type more";
/// The width of `[x] `, under whose label the line about the switch starts.
const SHARE_INDENT: usize = 4;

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

/// `text` cut or padded to exactly `columns` on screen.
pub(super) fn fit(text: &str, columns: usize) -> String {
    let mut out = truncate(text, columns);
    let used = width(&out);
    out.extend(std::iter::repeat_n(' ', columns.saturating_sub(used)));
    out
}

fn hit(click: Click) -> HitId {
    HitId::Do(Action::Manage(click))
}

// ----- room info ---------------------------------------------------------------------

const FACT_LABEL: usize = 12;
const ACTION_LABEL: usize = 18;
/// Lines of topic shown before it is cut.
const TOPIC_LINES: usize = 6;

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

/// What the window says about the selected row, a hint or a question, and how much of the
/// list stands beside it.
pub(super) struct Words {
    pub(super) lines: Vec<String>,
    /// The row of the window the first line is on.
    pub(super) top: u16,
    /// Rows of the list, from the top of the window, those under the words included.
    pub(super) listed: usize,
    /// The sign that the list goes on, at the end of the last row.
    pub(super) more: &'static str,
}

impl Words {
    pub(super) fn rows(&self) -> std::ops::Range<u16> {
        self.top..self.top + self.lines.len() as u16
    }
}

/// The most rows a hint or a question takes.
const MOST_HINT_ROWS: usize = 4;

/// The sign that the list goes on below what is shown of it.
const MORE: &str = " ↓ more";

/// The sign that a list of `total` lines goes on after the first `listed_to`.
pub(super) fn more_after(listed_to: usize, total: usize) -> &'static str {
    if listed_to < total { MORE } else { "" }
}

/// Where the row that asks stands, and the question `prompt` beside it, in a window of
/// `height` rows of `room` columns. The row stays where it was (`stay`), or else is brought
/// into view. Of the list: the line that row is, the line it goes from now, all its lines.
/// `None` where what has to be read whole of it, the keys at least, cannot be.
pub(super) fn ask(
    prompt: &str,
    room: usize,
    height: u16,
    stay: Option<Stay>,
    (line, scroll, total): (usize, usize, usize),
) -> Option<(Stay, Words)> {
    let question = Ask::of(prompt.to_owned());
    let list = (line, scroll, total);
    ask_span(&question, MOST_HINT_ROWS, room, height, stay, list, 1)
}

/// Like [`ask`], keeping `span` consecutive list lines (e.g. a join request row together
/// with its wrapped reason and button sub-row) clear of the question, which has `most` rows.
pub(super) fn ask_span(
    question: &Ask,
    most: usize,
    room: usize,
    height: u16,
    stay: Option<Stay>,
    (line, scroll, total): (usize, usize, usize),
    span: u16,
) -> Option<(Stay, Words)> {
    let prompt = question.words.as_str();
    let rows_of = |lines: usize| lines.min(most).min(usize::from(height) - 1);
    if height < 2 {
        return None;
    }
    let span = span.max(1);
    let stay = stay.unwrap_or_else(|| {
        let lines = wrap_hint_with_more(prompt, room, MORE, most).len();
        let rows = usize::from(height) - rows_of(lines);
        let first = scroll::to_show(scroll, line..line + usize::from(span), rows, total);
        Stay {
            row: (line - first) as u16,
            first,
            blank: 0,
        }
    });
    let goes_on = |listed: u16| {
        let lines = usize::from(listed.saturating_sub(stay.blank));
        more_after(stay.first + lines, total)
    };
    let pressed = || stay.row..stay.row.saturating_add(span).min(height);
    // On the last rows, where the last one has `sign` at its end; or right above the row, and
    // the sign has the last row to itself. `None` with a sign where the list ends.
    let place = |sign: &'static str| {
        let lines = wrap_hint_with_more(prompt, room, sign, most).len();
        let rows = scroll::question_rows(height, pressed(), lines);
        if rows.end == height {
            let more = if sign.is_empty() {
                ""
            } else {
                goes_on(rows.start)
            };
            return (more == sign).then(|| Words {
                lines: wrap_hint_with_more(prompt, room, sign, rows.len()),
                top: rows.start,
                listed: usize::from(rows.start),
                more,
            });
        }
        let mut lines = wrap_hint_with_more(prompt, room, "", most);
        if lines.len() > usize::from(stay.row) {
            lines = wrap_hint_with_more(prompt, room, "", usize::from(stay.row));
        }
        let listed = (height - 1).max(stay.row.saturating_add(span).min(height));
        Some(Words {
            top: stay.row - lines.len() as u16,
            lines,
            listed: usize::from(listed),
            more: if listed < height { goes_on(listed) } else { "" },
        })
    };
    [MORE, ""]
        .into_iter()
        .filter_map(place)
        .find(|words| words.lines.join(" ").starts_with(&question.whole))
        .map(|words| (stay, words))
}

/// Draws [`Words`] in the window `inner`.
pub(super) fn draw_words(frame: &mut Frame, theme: &Theme, inner: Rect, words: &Words, role: Role) {
    // The sign has the end of the last line, whatever else stands there.
    let more_w = width(words.more);
    let room = inner.width as usize;
    for (line, y) in words.lines.iter().zip(words.top..) {
        let space = if y + 1 == inner.height {
            room.saturating_sub(more_w)
        } else {
            room
        };
        crate::ui::draw_line(
            frame.buffer_mut(),
            row(inner, y),
            &Line::from(Span::styled(fit(line, space), theme.style(role))),
        );
    }
    if more_w > 0 && inner.height > 0 {
        let last = row(inner, inner.height - 1);
        let w = (more_w as u16).min(last.width);
        frame.render_widget(
            Line::from(Span::styled(words.more, theme.style(Role::Muted))),
            Rect::new(last.right() - w, last.y, w, 1),
        );
    }
}

fn fact(theme: &Theme, label: &str, value: String, role: Role, room: usize) -> Entry {
    Entry::Text(Line::from(vec![
        Span::styled(format!("{label:<FACT_LABEL$}"), theme.style(Role::Muted)),
        Span::styled(
            truncate(&value, room.saturating_sub(FACT_LABEL)),
            theme.style(role),
        ),
    ]))
}

fn wrapped_fact(theme: &Theme, label: &str, value: &str, role: Role, room: usize) -> Vec<Entry> {
    let value_w = room.saturating_sub(FACT_LABEL).max(1);
    let indent = " ".repeat(FACT_LABEL);
    wrap_at_spaces(value, value_w)
        .into_iter()
        .enumerate()
        .map(|(i, part)| {
            let prefix = if i == 0 {
                Span::styled(format!("{label:<FACT_LABEL$}"), theme.style(Role::Muted))
            } else {
                Span::raw(indent.clone())
            };
            Entry::Text(Line::from(vec![
                prefix,
                Span::styled(part, theme.style(role)),
            ]))
        })
        .collect()
}

fn retention_unit(n: u64, singular: &str, plural: &str) -> String {
    if n == 1 {
        format!("1 {singular}")
    } else {
        format!("{n} {plural}")
    }
}

pub(crate) fn format_retention_duration(d: std::time::Duration) -> String {
    const MINUTE: u64 = 60;
    const HOUR: u64 = 60 * MINUTE;
    const DAY: u64 = 24 * HOUR;
    const YEAR: u64 = 365 * DAY;

    let secs = d.as_secs();
    if secs == 0 {
        return "0 seconds".to_owned();
    }
    if secs >= YEAR && secs.is_multiple_of(YEAR) {
        return retention_unit(secs / YEAR, "year", "years");
    }
    let days = secs / DAY;
    let hours = (secs % DAY) / HOUR;
    let minutes = (secs % HOUR) / MINUTE;
    let seconds = secs % MINUTE;

    let mut parts = Vec::with_capacity(2);
    for (value, singular, plural) in [
        (days, "day", "days"),
        (hours, "hour", "hours"),
        (minutes, "minute", "minutes"),
        (seconds, "second", "seconds"),
    ] {
        if value > 0 {
            parts.push(retention_unit(value, singular, plural));
            if parts.len() == 2 {
                break;
            }
        }
    }
    parts.join(" ")
}

pub(crate) fn format_retention(retention: RoomRetention) -> Option<String> {
    match (retention.min_lifetime, retention.max_lifetime) {
        (None, None) => None,
        (Some(min), None) => Some(format!(
            "Messages kept for at least {}",
            format_retention_duration(min)
        )),
        (None, Some(max)) => Some(format!(
            "Messages kept for up to {}",
            format_retention_duration(max)
        )),
        (Some(min), Some(max)) if min == max => Some(format!(
            "Messages kept for {}",
            format_retention_duration(max)
        )),
        (Some(min), Some(max)) => Some(format!(
            "Messages kept for {} to {}",
            format_retention_duration(min),
            format_retention_duration(max)
        )),
    }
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

fn bounded_knock_reason(raw: Option<&str>) -> Option<String> {
    raw.map(|r| truncate(sanitize_line(r).trim(), crate::model::Deletion::REASON_MAX))
        .filter(|r| !r.is_empty())
}

pub fn draw_info(frame: &mut Frame, app: &mut App, area: Rect, info: &mut InfoPopup) {
    let Some(rect) = info_rect(app, frame, area, 74, 5, 40) else {
        info.guard.hidden();
        info.address_guard.hidden();
        return;
    };
    let rows = info.rows();
    // Under one of the settings nobody sees the rows.
    let seen = info.on_top.page().is_none();
    if seen {
        info.guard.drawn();
    } else {
        info.guard.hidden();
    }
    info.selected = info.selected.min(rows.len().saturating_sub(1));
    let highlighted = info.guard.highlighted(info.selected);
    let current = highlighted.and_then(|at| rows.get(at)).copied();
    let choose = format!("{CHOOSE_ANOTHER} · Esc close");
    let footer = if info.on_top.field().is_some() {
        "Enter save · Esc cancel"
    } else if highlighted.is_none() && !info.opening() {
        &choose
    } else if matches!(current, Some(InfoRow::Member(_))) {
        "Enter info · type to filter · Esc close"
    } else if matches!(current, Some(InfoRow::KnockRequest(_))) {
        if app.key_bar {
            "Tap accept, decline or ban · Esc close"
        } else {
            "Enter accept · Del decline · Alt-B ban · Esc close"
        }
    } else if matches!(current, Some(InfoRow::Child(_))) && info.can_edit_children() {
        if app.key_bar {
            // (No Del key there: the button `remove` stands with the room.)
            "Enter open · Esc close"
        } else {
            "Enter open · Del remove · Esc close"
        }
    } else {
        "↑↓ select · Enter · Esc close"
    };
    let title = if info.space {
        "Space info"
    } else {
        "Room info"
    };
    // What became of it has the last rows. In the lowest window it stands in the title, so that no
    // row moves below a finger. Only a title that names somebody stays, for they are at stake, and
    // while something is asked nothing older is told.
    let told = status_text(info, None, current, None, app.key_bar);
    let told = Some(told).filter(|(_, role)| info.busy.is_some() || *role != Role::Muted);
    let told = told.filter(|_| app.question().is_none());
    let has_room = rect.height >= 6;
    let stake = at_stake(app, info.on_top.reason());
    let has_status = has_room || (told.is_some() && stake.is_some());
    let inner = match (stake, told) {
        (Some(user_id), _) => {
            let title = title_naming(title, info.name_of(&user_id), &user_id, title_room(rect));
            popup(frame, app, area, rect, &title, footer)
        }
        (None, Some((text, role))) if !has_room => {
            popup_told(frame, app, area, rect, (&text, role), footer)
        }
        (None, _) => popup(frame, app, area, rect, title, footer),
    };
    let theme = app.theme.clone();
    if inner.width < 8 || inner.height == 0 {
        return;
    }
    let room = inner.width as usize;

    // Servers accept nearly anything as a room id; the screen does not.
    let room_id = crate::text::sanitize_line(&info.room_id);
    // What scrolls: the room's description, what can be done, the members.
    let mut entries: Vec<Entry> = Vec::new();
    let name_style = theme.style(Role::TitleFocused).add_modifier(Modifier::BOLD);
    entries.push(Entry::Text(Line::from(Span::styled(
        truncate(&crate::text::sanitize_line(&info.name), room),
        name_style,
    ))));
    match &info.details {
        Some(details) => {
            if !details.topic.is_empty() {
                let mut topic = wrap(&crate::text::sanitize(&details.topic), room);
                if topic.len() > TOPIC_LINES {
                    topic.truncate(TOPIC_LINES);
                    if let Some(last) = topic.last_mut() {
                        // One sign that there is more, also where the line was full.
                        let cut = truncate(last, room.saturating_sub(1));
                        *last = format!("{}…", cut.trim_end_matches('…'));
                    }
                }
                entries.extend(topic.into_iter().map(|line| Entry::Text(Line::from(line))));
            }
            entries.push(Entry::Text(Line::default()));
            if !info.pending() {
                let (alias, role) = match &details.alias {
                    Some(alias) => (alias.clone(), Role::Text),
                    None => ("none".to_owned(), Role::Muted),
                };
                entries.push(fact(&theme, "Address", alias, role, room));
            }
            let id_label = if info.space { "Space ID" } else { "Room ID" };
            entries.push(fact(&theme, id_label, room_id.clone(), Role::Text, room));
            if !info.pending() && !info.space {
                let (text, role) = match details.encrypted {
                    Some(true) => ("on", Role::StatusOk),
                    Some(false) => ("off · messages here are not encrypted", Role::Text),
                    None => ("unknown", Role::Muted),
                };
                entries.push(fact(&theme, "Encryption", text.to_owned(), role, room));
                if let Some(bridges) = app
                    .rooms
                    .iter()
                    .find(|r| r.id == info.room_id)
                    .map(|r| &r.bridges)
                    .filter(|b| !b.is_empty())
                {
                    entries.extend(wrapped_fact(
                        &theme,
                        "Bridge",
                        &format!("via {}", bridges.join(", ")),
                        Role::Text,
                        room,
                    ));
                }
            }
            let members = match (details.joined, details.invited) {
                (joined, 0) => format!("{joined}"),
                (joined, invited) => format!("{joined} · {invited} invited"),
            };
            entries.push(fact(&theme, "Members", members, Role::Text, room));
            if !details.in_spaces.is_empty() {
                entries.extend(wrapped_fact(
                    &theme,
                    "In spaces",
                    &details.in_spaces.join(", "),
                    Role::Text,
                    room,
                ));
            }
            if let Some(text) = details.retention.and_then(format_retention) {
                entries.extend(wrapped_fact(&theme, "Retention", &text, Role::Text, room));
            }
        }
        None => {
            entries.push(Entry::Text(Line::default()));
            let id_label = if info.space { "Space ID" } else { "Room ID" };
            entries.push(fact(&theme, id_label, room_id.clone(), Role::Text, room));
            if info.not_loaded.is_none() {
                entries.push(Entry::Text(Line::from(Span::styled(
                    "Loading…",
                    theme.style(Role::Muted),
                ))));
            }
        }
    }
    entries.push(Entry::Text(Line::default()));
    let mut knock_heading_done = false;
    let mut image_packs_heading_done = false;
    let mut heading_done = false;
    let mut banned_heading_done = false;
    for (index, row) in rows.iter().enumerate() {
        if matches!(row, InfoRow::KnockRequest(_)) && !knock_heading_done {
            knock_heading_done = true;
            let count = info
                .details
                .as_ref()
                .map_or(0, |details| details.knock_requests.len());
            entries.push(Entry::Text(Line::default()));
            entries.push(Entry::Text(Line::from(Span::styled(
                format!("Join requests ({count})"),
                theme.style(Role::SidebarSection),
            ))));
            for line in info
                .accepting_shares()
                .map_or_else(Vec::new, |text| wrap(text, room))
            {
                let line = Line::from(Span::styled(line, theme.style(Role::Muted)));
                entries.push(Entry::Text(line));
            }
        }
        if matches!(row, InfoRow::AddChild) {
            let (count, more) = info
                .details
                .as_ref()
                .and_then(|details| details.space.as_ref())
                .map_or((0, false), |space| (space.children.len(), space.more));
            let heading = if more {
                format!("Rooms (the first {count})")
            } else {
                format!("Rooms ({count})")
            };
            entries.push(Entry::Text(Line::default()));
            entries.push(Entry::Text(Line::from(Span::styled(
                heading,
                theme.style(Role::SidebarSection),
            ))));
        }
        if matches!(row, InfoRow::ImagePack(_)) && !image_packs_heading_done {
            image_packs_heading_done = true;
            entries.push(Entry::Text(Line::default()));
            entries.push(Entry::Text(Line::from(Span::styled(
                "Image packs",
                theme.style(Role::SidebarSection),
            ))));
        }
        if matches!(row, InfoRow::SettingsToggle) {
            entries.push(Entry::Text(Line::default()));
        }
        if matches!(row, InfoRow::Member(_)) {
            if !heading_done {
                heading_done = true;
                entries.push(Entry::Text(Line::default()));
                entries.push(Entry::Members);
            }
            if info.member(*row).is_some_and(|m| m.banned) && !banned_heading_done {
                banned_heading_done = true;
                entries.push(Entry::Text(Line::default()));
                entries.push(Entry::Text(Line::from(Span::styled(
                    "Banned",
                    theme.style(Role::SidebarSection),
                ))));
            }
        }
        entries.push(Entry::Row(index, *row));
        if let Some(req) = info.knock_request(*row) {
            let row_room = room.saturating_sub(2);
            let buttons = if Some(index) == highlighted && info.busy.is_none() {
                knock_buttons(req, false)
            } else {
                Vec::new()
            };
            let buttons_w = buttons_width(&buttons);
            let inline_buttons = !buttons.is_empty() && buttons_w + 12 <= row_room;
            let inline_buttons_w = if inline_buttons { buttons_w } else { 0 };
            if let Some(reason) = bounded_knock_reason(req.reason.as_deref()) {
                let clean_id = sanitize_line(&req.user_id);
                let fits_inline =
                    knock_id_and_reason(&clean_id, Some(&reason), row_room, inline_buttons_w).2;
                if !fits_inline {
                    let lines = if Some(index) == highlighted {
                        wrap(&reason, row_room.max(1))
                    } else {
                        wrap_hint_with_more(&reason, row_room.max(1), "", 2)
                    };
                    for line in lines {
                        entries.push(Entry::KnockReason(Line::from(vec![
                            Span::raw("  "),
                            Span::styled(line, theme.style(Role::Text)),
                        ])));
                    }
                }
            }
            if !buttons.is_empty() && !inline_buttons {
                entries.push(Entry::RowButtons(index));
            }
        }
        if let Some(child) = info.child(*row)
            && Some(index) == highlighted
            && info.busy.is_none()
        {
            let buttons = child_buttons(child, app.child_joined(child), info.can_edit_children());
            if buttons_width(&buttons) + 12 > room.saturating_sub(2) {
                entries.push(Entry::RowButtons(index));
            }
        }
    }
    if !heading_done
        && info
            .details
            .as_ref()
            .is_some_and(|d| !d.members.is_empty() || d.members_loading)
    {
        entries.push(Entry::Text(Line::default()));
        entries.push(Entry::Members);
        if !info.looks_for().is_empty() {
            entries.push(Entry::Text(Line::from(Span::styled(
                "  no member matches",
                theme.style(Role::Muted),
            ))));
        }
    }

    // Bottom rows are kept for the selected row's hint (wrapped when narrow) and "↓ more";
    // inline moderation prompts sit just above them. They have what the keys act on, so
    // in a low window the list gives way to them, down to one row.
    let height = inner.height as usize;
    let most = height.saturating_sub(usize::from(has_status) + 1);
    let prompt_rows: usize = if let Some(chooser) = info.on_top.roles() {
        RoleRows::new(chooser, room, most, None).all()
    } else if info.on_top.reason().is_some() {
        BAN_PROMPT_ROWS.min(most)
    } else {
        0
    };
    // What the list of roles asks has rows of its own, and the list behind it gives way to them.
    let role_question = RoleQuestion::open(app, room);
    let role_rows = |hint_rows: usize| {
        let most = height.saturating_sub(hint_rows + 1);
        let rows = |it| RoleRows::new(it, room, most, role_question.as_ref());
        info.on_top.roles().map(rows)
    };
    // What has to be in view: the selected row, or, while a filter is typed that
    // nobody matches, the line it is typed on. A row chosen since is shown.
    let typing_blind = info.typing_blind();
    let selected_line = entries.iter().position(|entry| match entry {
        Entry::Members => typing_blind,
        Entry::Row(index, _) => !typing_blind && *index == info.selected,
        Entry::Text(_) | Entry::KnockReason(_) | Entry::RowButtons(_) => false,
    });
    let selected_end = selected_line.map_or(0, |start| {
        let mut end = start;
        if !typing_blind {
            while matches!(
                entries.get(end + 1),
                Some(Entry::KnockReason(_) | Entry::RowButtons(_))
            ) {
                end += 1;
            }
        }
        end
    });
    // The row that asks stays where it was. A question is only open while it can be read:
    // where it cannot, the second press must not count.
    let ways = match app.question() {
        Some(About::Row(Confirm::Leave)) if seen => {
            let lost = [app.question_loses(), app.question_loses_in_short()];
            info.ways_to_ask_to_leave(lost, app.key_bar)
        }
        Some(About::Row(question)) if seen => {
            let prompt = confirm_prompt(info, question, app.key_bar);
            vec![Ask::of(sanitize_line(&prompt))]
        }
        _ => Vec::new(),
    };
    let last_way = ways.len().saturating_sub(1);
    let asked = ways.into_iter().enumerate().find_map(|(n, way)| {
        // Where nothing shorter is left to say it covers more of the list, if it has to.
        let most = match n == last_way {
            true => MOST_HINT_ROWS.max(wrap_words(&way.whole, room).len() + 1),
            false => MOST_HINT_ROWS,
        };
        let line = selected_line.unwrap_or(info.scroll);
        let span = selected_line.map_or(1, |start| (selected_end - start + 1) as u16);
        let stay = Drawn::stay(info.drawn, inner, Some(line));
        let list = (line, info.scroll, entries.len());
        let placed = ask_span(&way, most, room, inner.height, stay, list, span)?;
        Some((placed, way.words))
    });
    let (asked, prompt) = asked.unzip();
    let asks = asked.is_some();
    if asks {
        app.question_is_shown();
    }
    let blank = asked.as_ref().map_or(0, |(stay, _)| stay.blank);
    let joined = info.selected_child().map(|child| app.child_joined(child));
    let (hint_text, hint_role) = status_text(info, prompt.as_deref(), current, joined, app.key_bar);
    let max_status_rows = if has_status {
        height
            .saturating_sub(prompt_rows + 2)
            .clamp(1, MOST_HINT_ROWS)
    } else {
        0
    };
    let more_after = |listed_to: usize| more_after(listed_to, entries.len());
    let mut hint_rows = 0;
    let words = if let Some((stay, words)) = asked {
        info.scroll = stay.first;
        info.page = height.saturating_sub(words.lines.len()).max(1);
        words
    } else {
        // An open list of roles stays where it is, wherever the list behind it goes on: its
        // hint has the rows that it needs with the sign at its end.
        let sign_after = |listed_to| match info.on_top.roles() {
            Some(_) => MORE,
            None => more_after(listed_to),
        };
        let prompt_rows = |status_rows| role_rows(status_rows).map_or(prompt_rows, RoleRows::all);
        let mut status_rows = if has_status {
            let guess_page = info
                .page
                .max(1)
                .min(height.saturating_sub(1 + prompt_rows(1)).max(1));
            let guess_more = sign_after(info.scroll + guess_page);
            wrap_hint_with_more(&hint_text, room, guess_more, max_status_rows)
                .len()
                .max(1)
        } else {
            0
        };
        let page_beside = |status_rows| {
            height
                .saturating_sub(status_rows + prompt_rows(status_rows))
                .max(1)
        };
        let initial_page = page_beside(status_rows);
        // Decide once before the hint-height loop whether to scroll the selected row into view,
        // so changing `status_rows` between passes cannot flip reveal on/off or leave `info.scroll`
        // stale when the loop finishes its iterations.
        // Another height or width brings it back only where it was in sight.
        let seen = info.line.is_none_or(|(first, last)| {
            (first..=last)
                .any(|line| scroll::was_in_sight(line, info.scroll, info.page, entries.len()))
        });
        let turned = info.drawn.is_some_and(|drawn| drawn.inner != inner);
        let reveal = info.reveal || ((info.page != initial_page || turned) && seen);
        let compute_scroll = |base_scroll: usize, cur_page: usize| -> usize {
            let mut scroll = base_scroll;
            if reveal && let Some(line) = selected_line {
                if info.selected == 0 && line < cur_page && !typing_blind {
                    // The first row: show the description above it as well.
                    scroll = 0;
                } else if line < scroll + 1 {
                    // With the line above it, which may be the members' heading, where there
                    // is a row for it.
                    scroll = line.saturating_sub(usize::from(cur_page > 1));
                } else if selected_end >= scroll + cur_page {
                    scroll = (selected_end + 1).saturating_sub(cur_page).min(line);
                }
            }
            scroll.min(entries.len().saturating_sub(cur_page))
        };

        let mut last_scroll = info.scroll;
        for _ in 0..3 {
            let cur_page = page_beside(status_rows);
            let scroll = compute_scroll(info.scroll, cur_page);
            last_scroll = scroll;
            if !has_status {
                break;
            }
            let pass_more = sign_after(scroll + cur_page);
            let next_rows = wrap_hint_with_more(&hint_text, room, pass_more, max_status_rows)
                .len()
                .max(1);
            if next_rows == status_rows {
                break;
            }
            status_rows = next_rows;
        }
        // Rebuild `page` from the final `status_rows` and always commit the final scroll so
        // the hint can never overlap the last row even when the loop runs all three passes.
        let page = page_beside(status_rows);
        let final_scroll = compute_scroll(last_scroll, page);
        let more = more_after(final_scroll + page);
        let lines = if has_status {
            wrap_hint_with_more(&hint_text, room, more, status_rows)
        } else {
            Vec::new()
        };
        info.scroll = final_scroll;
        info.page = page;
        hint_rows = status_rows;
        let beside = status_rows + prompt_rows(status_rows);
        Words {
            top: inner.height.saturating_sub(lines.len() as u16),
            lines,
            listed: page.min(height.saturating_sub(beside)),
            more: if has_status { more } else { "" },
        }
    };
    let role_rows = role_rows(hint_rows);
    info.reveal = false;
    info.line = selected_line.map(|line| (line, selected_end));
    let mut drawn = Drawn {
        inner,
        first: info.scroll,
        blank,
        rows: words.listed,
        asked: None,
    };
    if asks {
        drawn.asked = selected_line.and_then(|line| drawn.row_of(line));
    }
    info.drawn = Some(drawn);

    let busy = info.busy.is_some();
    let mut cursor = None;
    let listed = words.listed.saturating_sub(usize::from(blank));
    for (entry, y) in entries.iter().skip(info.scroll).take(listed).zip(blank..) {
        if words.rows().contains(&y) {
            continue;
        }
        let rect = Rect::new(inner.x, inner.y + y, inner.width, 1);
        if let Entry::Row(index, _) | Entry::RowButtons(index) = entry
            && seen
        {
            info.guard.row_at(rect, *index);
        }
        match entry {
            Entry::Text(line) | Entry::KnockReason(line) => {
                crate::ui::draw_line(frame.buffer_mut(), rect, line);
            }
            Entry::RowButtons(index) => {
                let Some(row) = rows.get(*index).copied() else {
                    continue;
                };
                let (full, short) = if let Some(req) = info.knock_request(row) {
                    (knock_buttons(req, false), knock_buttons(req, true))
                } else if let Some(child) = info.child(row) {
                    let joined = app.child_joined(child);
                    let buttons = child_buttons(child, joined, info.can_edit_children());
                    (buttons.clone(), buttons)
                } else {
                    continue;
                };
                // Under the name, or from the edge where that takes the room they need.
                let under = Rect::new(rect.x + 2, rect.y, rect.width.saturating_sub(2), 1);
                let (buttons, pill_rect) = if tight_pills_width(&full) <= under.width.into() {
                    (full, under)
                } else if tight_pills_width(&full) <= rect.width.into() {
                    (full, rect)
                } else {
                    (short, rect)
                };
                draw_pill_buttons(
                    frame,
                    app,
                    &theme,
                    pill_rect,
                    pill_rect.width as usize,
                    &buttons,
                );
            }
            Entry::Members => {
                let mut spans = vec![
                    Span::styled("Members", theme.style(Role::SidebarSection)),
                    Span::styled("  ⌕ ", theme.style(Role::StatusKey)),
                ];
                let note = match &info.details {
                    Some(details) if details.members_loading => "  loading…".to_owned(),
                    Some(details) if details.members_partial => {
                        format!("  only the {} known here", details.members.len())
                    }
                    Some(details) if details.members_error.is_some() => {
                        "  may be out of date".to_owned()
                    }
                    _ => String::new(),
                };
                let max_cols = room.saturating_sub(12);
                let hit_w = if info.filter.is_empty() {
                    spans.push(Span::styled(
                        "type to filter…",
                        theme.style(Role::Placeholder),
                    ));
                    rect.width.saturating_sub(11)
                } else {
                    let view = info.filter.view(max_cols, false);
                    let shown_w = width(&view.text);
                    // (What is open on top has the keys, and the cursor.)
                    if !info.on_top.is_open() {
                        let x = (rect.x + 11 + view.cursor_col as u16)
                            .min(rect.right().saturating_sub(1));
                        cursor = Some(Position::new(x, rect.y));
                    }
                    spans.push(Span::raw(view.text));
                    if note.is_empty() {
                        (max_cols + 1).min(rect.width.saturating_sub(11) as usize) as u16
                    } else {
                        (shown_w + 1).min(rect.width.saturating_sub(11) as usize) as u16
                    }
                };
                spans.push(Span::styled(note, theme.style(Role::Muted)));
                crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
                if !busy && info.on_top.leaves_the_rows() {
                    app.hits.add(
                        Rect::new(rect.x, rect.y, 11.min(rect.width), 1),
                        HitId::InputLabel(InputTarget::InfoFilter),
                    );
                    app.hits.add(
                        Rect::new(rect.x + 11, rect.y, hit_w, 1),
                        HitId::Input(InputTarget::InfoFilter),
                    );
                }
            }
            Entry::Row(index, row) => {
                let selected = Some(*index) == highlighted;
                let at = info_row(frame, app, &theme, info, rect, *index, *row, selected, busy);
                cursor = at.or(cursor);
            }
        }
    }

    // They stand above the hint, however many rows that took.
    let prompt_area = Rect {
        height: inner.height - words.lines.len() as u16,
        ..inner
    };
    if let Some(prompt) = info.on_top.reason_mut() {
        let at = draw_ban_prompt(
            frame,
            app,
            &theme,
            prompt_area,
            prompt_rows,
            prompt,
            InputTarget::BanReason,
            hit(Click::Submit),
        );
        cursor = at.or(cursor);
    } else if let Some(rows) = role_rows
        && let Some(chooser) = info.on_top.roles_mut()
    {
        let area = Rect {
            height: inner.height - hint_rows as u16,
            ..inner
        };
        let option = |idx| hit(Click::RoleOption(idx));
        draw_role_chooser(frame, app, &theme, area, rows, chooser, option);
    }

    draw_words(frame, &theme, inner, &words, hint_role);
    if info.on_top.page().is_some() {
        draw_setting_subview(frame, app, area, info);
    } else if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

/// [`wrap_at_spaces`] for a hint, where a newline or a tab ends a word as a space does and
/// starts no line of its own.
fn wrap_words(text: &str, max: usize) -> Vec<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    wrap_at_spaces(&words.join(" "), max)
}

/// Wraps a Room Info hint across up to `max_rows` rows of `room` columns while keeping
/// `more` (`" ↓ more"` or `""`) right-aligned in its own slot on the final row. Where there is
/// no row for it, there is no line of it.
fn wrap_hint_with_more(text: &str, room: usize, more: &str, max_rows: usize) -> Vec<String> {
    if max_rows == 0 {
        return Vec::new();
    }
    let more_w = width(more);
    let last_space = room.saturating_sub(more_w);
    if text.is_empty() || max_rows <= 1 || room == 0 {
        return vec![truncate(text, last_space)];
    }
    let mut lines = wrap_words(text, room);
    if lines.is_empty() {
        return vec![String::new()];
    }
    if more_w > 0
        && let Some(last) = lines.last()
        && width(last) > last_space
        && last_space > 0
        && lines.len() < max_rows
    {
        let tail = lines.pop().unwrap_or_default();
        lines.extend(wrap_words(&tail, last_space));
    }
    if lines.len() > max_rows {
        let keep = max_rows.saturating_sub(1);
        let overflow = lines[keep..].join(" ");
        lines.truncate(keep);
        lines.push(truncate(&overflow, last_space));
    } else if more_w > 0
        && let Some(last) = lines.last_mut()
        && width(last) > last_space
    {
        *last = truncate(last, last_space);
    }
    lines
}

/// What `question` says. The keys come first, up to the `·`: a narrow window may cut the
/// explanation, never them (see `confirm_keys`). (Before leaving, the window says what is lost, too:
/// [`InfoPopup::ways_to_ask_to_leave`].)
pub(super) fn confirm_prompt(info: &InfoPopup, question: &Confirm, touch: bool) -> String {
    let name = |user_id: &String| info.label(user_id);
    let key = if touch { "Tap" } else { "Del" };
    let enter = enter_or_tap(touch);
    let click = if touch { "Tap" } else { "Click" };
    match question {
        Confirm::Leave => info.leave_confirm(None, touch),
        Confirm::Remove(user_id) => format!(
            "{key} again to remove, Esc to keep · {} will be out of the room",
            name(user_id)
        ),
        Confirm::DeclineKnock(user_id) => format!(
            "{key} again to decline, Esc to keep · {} will not be invited",
            name(user_id)
        ),
        Confirm::Unban(user_id) => format!(
            "{key} again to unban, Esc to keep · {} will be allowed back",
            name(user_id)
        ),
        Confirm::Ignore(user_id) => format!(
            "Confirm ignore, Esc to stay · {}'s messages and invites will be hidden",
            name(user_id)
        ),
        Confirm::Unignore(user_id) => format!(
            "Confirm unignore, Esc to stay · {}'s messages will show again",
            name(user_id)
        ),
        // (Its button alone answers it: Enter on the row opens user info.)
        Confirm::NewChat(user_id) => format!(
            "{click} again to start one, Esc to stay · no chat with {} yet; they get an invitation",
            name(user_id)
        ),
        Confirm::RemoveFromSpace(_) => format!(
            "{enter} again to remove, Esc to keep · {} will no longer list this room",
            info.in_space
                .as_ref()
                .map_or("the space", |space| space.name.as_str())
        ),
        Confirm::RemoveChild(room_id) => format!(
            "{key} again to remove, Esc to keep · {} will no longer be in this space",
            info.children()
                .iter()
                .find(|child| child.room_id == *room_id && !child.name.is_empty())
                .map_or("the room", |child| child.name.as_str())
        ),
    }
}

/// The bottom line: what is being asked (`question`), what is under way, what went wrong, or
/// what the selected row is for. `joined`: whether we are in the selected room of a space.
fn status_text(
    info: &InfoPopup,
    question: Option<&str>,
    current: Option<InfoRow>,
    joined: Option<bool>,
    touch: bool,
) -> (String, Role) {
    // First, always: a question that can be answered must be the thing on screen.
    if let Some(question) = question {
        return (crate::text::sanitize_line(question), Role::Error);
    }
    if let Some(busy) = info.busy {
        return (busy.to_owned(), Role::Muted);
    }
    if let Some(error) = &info.error {
        return (crate::text::sanitize_line(error), Role::Error);
    }
    if let Some(notice) = &info.notice {
        return (crate::text::sanitize_line(notice), Role::StatusOk);
    }
    let members_error = info.details.as_ref().and_then(|d| d.members_error.as_ref());
    if let (Some(error), Some(InfoRow::Member(_))) = (members_error, current) {
        return (crate::text::sanitize_line(error), Role::Error);
    }
    if info.on_top.field().is_some() {
        return ("Enter to save, Esc to cancel".to_owned(), Role::Muted);
    }
    if info.on_top.reason().is_some() {
        return ("Enter to ban, Esc to cancel".to_owned(), Role::Muted);
    }
    if info.on_top.roles().is_some() {
        return (
            "↑↓ choose · Enter apply · Esc cancel".to_owned(),
            Role::Muted,
        );
    }
    if info.guard.nobody() {
        // (Nothing has gone where nothing was there yet, or nobody is found.)
        let gone = !info.opening() && !info.typing_blind();
        let words = if gone { "That entry is gone." } else { "" };
        return (words.to_owned(), Role::Muted);
    }
    let text = match current {
        Some(InfoRow::Favourite) => "Favourites are listed first in the room list.",
        Some(InfoRow::LowPriority) => "Low priority rooms are listed last in the room list.",
        Some(InfoRow::Notify) => "←→ choose which messages here notify you.",
        Some(InfoRow::Name | InfoRow::Topic) => "Enter to edit.",
        Some(InfoRow::Pinned) => "View and jump to pinned messages.",
        Some(InfoRow::Gallery) => "The pictures, videos and files sent here, newest first.",
        Some(InfoRow::Invite) => "Invite someone by user ID.",
        Some(InfoRow::OwnName) => "Set a display name just for this room (clear for default).",
        Some(InfoRow::AddToSpace) => "Pick one of your spaces to put this room into.",
        Some(InfoRow::RemoveFromSpace) => {
            return match &info.in_space {
                Some(space) if space.can_edit => (
                    format!("Takes this room out of {}; nobody leaves it.", space.name),
                    Role::Muted,
                ),
                Some(space) => (
                    format!(
                        "Read-only: you are not allowed to change the rooms of {}.",
                        space.name
                    ),
                    Role::Muted,
                ),
                None => (String::new(), Role::Muted),
            };
        }
        Some(InfoRow::AddChild) => {
            if info.can_edit_children() {
                "Pick one of your rooms to put into this space."
            } else {
                "Read-only: you are not allowed to add rooms to this space."
            }
        }
        Some(row @ InfoRow::Child(_)) => match info.child(row) {
            Some(child) => {
                return (
                    child_hint(child, joined.unwrap_or(false), info.can_edit_children()),
                    Role::Muted,
                );
            }
            None => "",
        },
        Some(row @ InfoRow::ImagePack(_)) => match info.image_pack(row) {
            Some(pack) if pack.is_enabled_globally => "Used in all rooms — Enter to use only here.",
            Some(_) => "Use this pack in all rooms — Enter to turn on.",
            None => "",
        },
        Some(InfoRow::Leave) if info.pending() => "",
        Some(InfoRow::Leave) => "Leaving also removes the room and its history from this device.",
        Some(InfoRow::SettingsToggle) => {
            if info.settings_open {
                "Enter or ← to collapse room settings."
            } else {
                "Enter or → to expand room settings."
            }
        }
        Some(InfoRow::Setting(setting)) => {
            let editable = info.setting_editable(setting);
            match setting {
                RoomSetting::JoinRule => {
                    if let Some(why) = info.join_rule_locked() {
                        why
                    } else if editable {
                        "Enter to choose who can join, also through a space."
                    } else {
                        "Read-only: you do not have permission to change who can join."
                    }
                }
                RoomSetting::GuestAccess => match info.guests.value() {
                    Some(Err(why)) => return (why.clone(), Role::Muted),
                    Some(Ok(_)) | None if editable => {
                        "Enter to choose whether guests, who have no account of their own, may join."
                    }
                    Some(Ok(_)) | None => {
                        "Read-only: you do not have permission to change guest access."
                    }
                },
                RoomSetting::Directory => match info.listed.value() {
                    None => "Asking the server whether it lists this in its public directory…",
                    Some(Err(why)) => {
                        return (format!("{why} · Enter to ask again"), Role::Muted);
                    }
                    Some(Ok(true)) => {
                        "Enter or Space to take this off your homeserver's public directory."
                    }
                    Some(Ok(false)) if info.listing_doubtful() => {
                        "Enter to list this in the public directory. The server may refuse: most ask for a moderator."
                    }
                    Some(Ok(false)) => "Enter to list this in your homeserver's public directory.",
                },
                RoomSetting::History => {
                    if editable {
                        "Enter to choose who can read future message history."
                    } else {
                        "Read-only: you do not have permission to change history visibility."
                    }
                }
                RoomSetting::Encryption => {
                    if info.details.as_ref().and_then(|d| d.encrypted) == Some(true) {
                        "End-to-end encryption is on and cannot be turned off."
                    } else if editable {
                        "Enter to turn encryption on permanently (requires typing ENCRYPT)."
                    } else {
                        "Read-only: you do not have permission to enable encryption."
                    }
                }
                RoomSetting::Picture => {
                    if editable {
                        "Enter to set or remove the room picture."
                    } else {
                        "Read-only: you do not have permission to change the room picture."
                    }
                }
                RoomSetting::Addresses => {
                    if editable {
                        "Enter to manage main, alternate, and local room addresses."
                    } else {
                        "Enter to view addresses (read-only: you cannot edit room addresses)."
                    }
                }
                RoomSetting::Direct => {
                    "Enter or Space to mark or unmark this room as a direct chat."
                }
                RoomSetting::Permissions => {
                    if editable {
                        "Enter to change who can send, invite, kick, ban, redact, and edit."
                    } else {
                        "Enter to view who can send, invite, kick, ban, redact, and edit."
                    }
                }
                RoomSetting::Upgrade => match info.upgrade_refused() {
                    None if editable => {
                        "Enter to move this room to a new room of the server's current version."
                    }
                    None => "",
                    Some(crate::manage::NO_UPGRADE_RIGHTS) => {
                        "Read-only: you do not have permission to upgrade this room."
                    }
                    Some(why) => why,
                },
            }
        }
        Some(row @ InfoRow::KnockRequest(_)) => match info.knock_request(row) {
            Some(req) => return (knock_hint(req, touch), Role::Muted),
            None => "",
        },
        Some(row @ InfoRow::Member(_)) => match info.member(row) {
            Some(member) if member.own => {
                if member.role_editable {
                    "Alt-R: change your role"
                } else {
                    "This is you."
                }
            }
            Some(member) if member.banned => {
                if member.unbannable {
                    "Del: unban · Alt-I: ignore/unignore"
                } else {
                    "Alt-I: ignore/unignore"
                }
            }
            Some(member) => {
                return (member_hint(member), Role::Muted);
            }
            None => "",
        },
        None => "",
    };
    (text.to_owned(), Role::Muted)
}

fn child_hint(child: &SpaceChild, joined: bool, can_edit: bool) -> String {
    let mut parts = vec![if joined {
        "Enter: open"
    } else {
        "Enter: preview and join"
    }];
    if can_edit {
        parts.push(if child.suggested {
            "Space: not suggested"
        } else {
            "Space: suggested"
        });
        parts.push("Del: remove from the space");
    }
    parts.join(" · ")
}

fn member_hint(member: &RoomMember) -> String {
    let mut parts = vec!["Enter: user info"];
    if member.role_editable {
        parts.push("Alt-R: role");
    }
    if member.bannable {
        parts.push("Alt-B: ban");
    }
    parts.push("Alt-I: ignore/unignore");
    if member.removable {
        parts.push("Del: remove");
    }
    parts.join(" · ")
}

fn knock_hint(req: &RoomKnockRequest, touch: bool) -> String {
    let mut parts = Vec::new();
    if touch {
        if req.acceptable {
            parts.push("accept");
        }
        if req.declinable {
            parts.push("decline");
        }
        if req.bannable {
            parts.push("ban");
        }
        return if parts.is_empty() {
            String::new()
        } else {
            format!("Tap {}", parts.join(" / "))
        };
    }
    if req.acceptable {
        parts.push("Enter: accept");
    }
    if req.declinable {
        parts.push("Del: decline");
    }
    if req.bannable {
        parts.push("Alt-B: decline & ban");
    }
    parts.join(" · ")
}

/// Draws one selectable row and registers what clicking it does. Returns where the
/// text cursor belongs if the row is being typed into.
#[expect(clippy::too_many_arguments)]
fn info_row(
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

/// What can be done with a room of a space.
fn child_buttons(child: &SpaceChild, joined: bool, can_edit: bool) -> Vec<(&'static str, Click)> {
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
fn child_row(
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

#[expect(clippy::too_many_arguments)]
fn member_row(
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

fn knock_buttons(req: &RoomKnockRequest, short: bool) -> Vec<(&'static str, Click)> {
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

fn buttons_width(buttons: &[(&str, Click)]) -> usize {
    buttons.iter().map(|(label, _)| width(label) + 1).sum()
}

fn knock_id_and_reason(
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
fn knock_row(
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

/// The buttons of a row of a list, at the end of the last `buttons_width` columns of `rect`,
/// one column apart.
fn draw_pill_buttons(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    rect: Rect,
    buttons_width: usize,
    buttons: &[(&str, Click)],
) {
    let left = (rect.width).saturating_sub(buttons_width as u16);
    let close = tight_pills_width(buttons) as u16;
    let area = Rect {
        x: rect.x + left,
        width: close.min(rect.width - left),
        ..rect
    };
    let pills: Vec<Pill> = buttons
        .iter()
        .map(|&(label, click)| Pill::new(label, hit(click)))
        .collect();
    pill_row(frame, &mut app.hits, theme, area, &pills);
}

/// The buttons of a setting's page, each with the number of its place in the order of Tab.
fn draw_slot_buttons(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    rect: Rect,
    focus: usize,
    busy: bool,
    buttons: &[(usize, &str)],
) {
    let pills = slot_pills(focus, busy, buttons);
    pill_row(frame, &mut app.hits, theme, rect, &pills);
}

fn slot_pills<'a>(focus: usize, busy: bool, buttons: &[(usize, &'a str)]) -> Vec<Pill<'a>> {
    let pill = |&(slot, label): &(usize, &'a str)| {
        let pill = Pill::with_focus(label, hit(Click::SettingSlot(slot)), focus == slot);
        Pill {
            hit: pill.hit.filter(|_| !busy),
            ..pill
        }
    };
    buttons.iter().map(pill).collect()
}

fn draw_subview_status(
    frame: &mut Frame,
    app: &App,
    inner: Rect,
    busy: Option<&str>,
    error: Option<&str>,
    notice: Option<&str>,
    default_hint: &str,
) {
    let (text, role) = subview_status(busy, error, notice, default_hint);
    draw_last_row(frame, app, inner, (&text, role));
}

/// What the last line of a setting's page says: what is being done, what became of it, or how the
/// page is used.
fn subview_status(
    busy: Option<&str>,
    error: Option<&str>,
    notice: Option<&str>,
    default_hint: &str,
) -> (String, Role) {
    if let Some(busy) = busy {
        (busy.to_owned(), Role::Muted)
    } else if let Some(err) = error {
        (sanitize_line(err), Role::Error)
    } else if let Some(ok) = notice {
        (sanitize_line(ok), Role::StatusOk)
    } else {
        (default_hint.to_owned(), Role::Muted)
    }
}

/// The same for a page that is laid out as a form; `error` is that of the page. What became of
/// another setting (the notice of `info`) is only told where the page gives it as its `notice`.
fn subview_news(
    info: &InfoPopup,
    error: Option<&str>,
    notice: Option<&str>,
    default_hint: &str,
) -> News {
    let error = error.or(info.error.as_deref());
    let (text, role) = subview_status(info.busy, error, notice, default_hint);
    News {
        text,
        role,
        kept: 1,
    }
}

#[cfg(test)]
mod tests;
