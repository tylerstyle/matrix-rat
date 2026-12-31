//! The two questions about a person in a room that are asked in a window's last rows: why they are
//! banned ([`draw_ban_prompt`]), and which role they get ([`draw_role_chooser`]). Room info and User
//! info both ask them. What is typed and chosen is kept in `manage/moderation.rs`.
//!
//! While something is about to happen to somebody that is not simply taken back ([`at_stake`]), the
//! title of the window names them ([`title_naming`]).

use super::modal::fit;
use super::row_words::wrap_words;
use crate::app::App;
use crate::app::question::About;
use crate::manage::{BanPrompt, Confirm, RoleChooser};
use crate::scroll;
use crate::text::{sanitize_line, truncate, width};
use crate::theme::{Role, Theme};
use crate::ui::hit::{HitId, InputTarget};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

/// Rows of [`draw_ban_prompt`]: a line, a heading, the field.
pub(in crate::ui) const BAN_PROMPT_ROWS: usize = 3;

/// Inline ban-reason prompt drawn on the last `rows` rows of `area` in Room Info and User
/// Info. In a low window the line above it goes first, then its heading: the field has the
/// focus.
#[expect(clippy::too_many_arguments)]
pub(in crate::ui) fn draw_ban_prompt(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    area: Rect,
    rows: usize,
    prompt: &mut BanPrompt,
    reason_target: InputTarget,
    submit_hit: HitId,
) -> Option<Position> {
    let rows = (rows as u16).min(area.height);
    if rows == 0 {
        return None;
    }
    if rows >= 3 {
        prompt_rule(frame, theme, area, rows);
    }
    let input_y = area.bottom() - 1;
    if rows >= 2 {
        let at = Rect::new(area.x, input_y - 1, area.width, 1);
        let head = format!("Ban {} — Reason (optional):", sanitize_line(&prompt.name));
        frame.render_widget(
            Line::from(Span::styled(
                fit(&head, area.width as usize),
                theme.style(Role::Error).add_modifier(Modifier::BOLD),
            )),
            at,
        );
        // The heading and the "› " mark are the field's label.
        app.hits.add(at, HitId::InputLabel(reason_target));
    }
    let btn = " [Ban] ";
    let btn_w = width(btn) as u16;
    let field_w = area.width.saturating_sub(btn_w + 1);
    let max_cols = field_w.saturating_sub(2) as usize;
    let view = prompt.reason.view(max_cols, false);
    let field_text = if prompt.reason.is_empty() {
        Line::from(vec![
            Span::styled("› ", theme.style(Role::TitleFocused)),
            Span::styled("(optional)", theme.style(Role::Placeholder)),
        ])
    } else {
        Line::from(vec![
            Span::styled("› ", theme.style(Role::TitleFocused)),
            Span::styled(view.text, theme.style(Role::Text)),
        ])
    };
    crate::ui::draw_line(
        frame.buffer_mut(),
        Rect::new(area.x, input_y, field_w, 1),
        &field_text,
    );
    app.hits.add(
        Rect::new(area.x, input_y, 2.min(field_w), 1),
        HitId::InputLabel(reason_target),
    );
    app.hits.add(
        Rect::new(area.x + 2, input_y, field_w.saturating_sub(2), 1),
        HitId::Input(reason_target),
    );
    let cursor = Position::new(
        (area.x + 2 + view.cursor_col as u16).min(area.x + field_w.saturating_sub(1)),
        input_y,
    );
    let btn_rect = Rect::new(area.x + field_w + 1, input_y, btn_w, 1);
    let bstyle = theme.style(Role::Error).add_modifier(Modifier::BOLD);
    frame.render_widget(Line::from(Span::styled(btn, bstyle)), btn_rect);
    app.hits.add(btn_rect, submit_hit);
    Some(cursor)
}

/// The line between the list and a prompt on the last `rows` rows of `area`.
fn prompt_rule(frame: &mut Frame, theme: &Theme, area: Rect, rows: u16) {
    frame.render_widget(
        Line::from(Span::styled(
            "─".repeat(area.width as usize),
            theme.style(Role::Border),
        )),
        Rect::new(area.x, area.bottom() - rows, area.width, 1),
    );
}

/// The lines of the options of [`draw_role_chooser`] at `room` columns, each with the index
/// of its option: wrapped, so that choices never truncate on narrow screens.
fn role_lines(chooser: &RoleChooser, room: usize) -> Vec<(usize, String)> {
    let mut lines = Vec::new();
    for (index, &(level, label)) in chooser.options.iter().enumerate() {
        let prefix = if index == chooser.selected {
            "▸ "
        } else {
            "  "
        };
        let current_mark = if level == chooser.current_level {
            " (current)"
        } else {
            ""
        };
        let body = format!("{label} ({level}){current_mark}");
        lines.extend(
            crate::ui::wrap_choice(prefix, &body, room)
                .into_iter()
                .map(|(prefix, part)| (index, format!("{prefix}{part}"))),
        );
    }
    lines
}

/// The rows of [`draw_role_chooser`], from the last one up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) struct RoleRows {
    /// Lines of the options.
    options: usize,
    /// Lines of what is asked.
    asked: usize,
    heading: bool,
    /// The line above them all.
    rule: bool,
}

impl RoleRows {
    /// The rows at `room` columns, `most` at most, which leaves one for the list behind them. In
    /// a low window the line above them goes first; then the options scroll, and the heading goes
    /// where the chosen one needs its row. `question` moves no option: whoever presses again finds
    /// each where it was. Its words stand above them, all of them, if need be in the row of the
    /// list, too; where there is no room for that, it is not there.
    pub(in crate::ui) fn new(
        chooser: &RoleChooser,
        room: usize,
        most: usize,
        question: Option<&RoleQuestion>,
    ) -> Self {
        let lines = role_lines(chooser, room);
        let chosen = lines.iter().filter(|it| it.0 == chooser.selected).count();
        let all = 2 + lines.len();
        let rows = most.min(all);
        let rule = rows == all;
        let heading = rule || rows > chosen;
        let options = rows - usize::from(rule) - usize::from(heading);
        let quiet = Self {
            options,
            asked: 0,
            heading,
            rule,
        };
        let Some(question) = question else {
            return quiet;
        };
        let asked = question.lines.len();
        let with_the_list = most + usize::from(!question.is_heading);
        if options < chosen || options + asked > with_the_list {
            return quiet;
        }
        let left = most.saturating_sub(options + asked);
        let heading = left > 0 && !question.is_heading;
        Self {
            options,
            asked,
            heading,
            rule: left > usize::from(heading),
        }
    }

    pub(in crate::ui) fn all(self) -> usize {
        self.options + self.asked + usize::from(self.heading) + usize::from(self.rule)
    }
}

/// Whom the window is about to do something to that nobody simply takes back: they get a role,
/// are removed, are not let in, or are to be banned.
pub(in crate::ui) fn at_stake(app: &App, ban: Option<&BanPrompt>) -> Option<String> {
    match app.question() {
        Some(
            About::Raise { user_id, .. }
            | About::Row(Confirm::Remove(user_id) | Confirm::DeclineKnock(user_id)),
        ) => Some(user_id.clone()),
        _ => ban.map(|it| it.user_id.clone()),
    }
}

/// The columns that the title has in the frame of a window.
pub(in crate::ui) fn title_room(rect: Rect) -> usize {
    // (The corners, and a space on either side.)
    usize::from(rect.width).saturating_sub(4)
}

/// The title of the window `what` while something is at stake for somebody: whom it is about
/// can be read there however few rows the window has. Two people can go by one name, so the
/// beginning of the ID stands beside it, but in the narrowest windows.
pub(in crate::ui) fn title_naming(what: &str, name: &str, user_id: &str, room: usize) -> String {
    /// So much of a name and of an ID is left at least.
    const START: usize = 12;
    let (name, id) = (sanitize_line(name), sanitize_line(user_id));
    if crate::text::is_blank(&name) || name == id {
        let whole = format!("{what} · {id}");
        return if width(&whole) <= room {
            whole
        } else {
            truncate(&id, room)
        };
    }
    let id_start = width(&id).min(START);
    // (Three for the space and the brackets around the ID.)
    let name_start = width(&name).min(START);
    let left = room.checked_sub(id_start + 3);
    let Some(for_name) = left.filter(|left| *left >= name_start) else {
        return truncate(&name, room);
    };
    let name = truncate(&name, for_name);
    let whole = format!("{what} · {name}");
    let front = if width(&whole) <= for_name {
        whole
    } else {
        name
    };
    let id = truncate(&id, room - width(&front) - 3);
    format!("{front} ({id})")
}

/// What is asked in the list of roles before the chosen one is given.
pub(in crate::ui) struct RoleQuestion {
    lines: Vec<String>,
    /// It takes the place of the heading.
    is_heading: bool,
}

impl RoleQuestion {
    /// The question that is open, at `room` columns. `None` where its keys have no room.
    pub(in crate::ui) fn open(app: &App, room: usize) -> Option<Self> {
        match app.question() {
            Some(About::LastAdmin { .. }) => {
                // (The end of the line may be cut.)
                let keys = last_admin(app.key_bar);
                let line = fit(&format!("{keys} to demote yourself."), room);
                line.starts_with(keys).then(|| Self {
                    lines: vec![line],
                    is_heading: true,
                })
            }
            Some(About::Raise {
                level, for_good, ..
            }) => {
                let words = raise_words(*level, *for_good, app.key_bar);
                Some(Self {
                    lines: wrap_words(&words, room),
                    is_heading: false,
                })
            }
            _ => None,
        }
    }
}

/// What is asked before somebody else gets a role that makes them an admin, or that we cannot
/// take back; it says so only where that is so.
pub(in crate::ui) fn raise_words(level: i64, for_good: bool, touch: bool) -> String {
    let again = if touch { "Tap" } else { "Press Enter" };
    let what = match level {
        100.. => "make them an admin",
        50 => "make them a moderator",
        _ => "give them this role",
    };
    let for_good = if for_good {
        " You cannot take this back."
    } else {
        ""
    };
    format!("{again} again to {what}.{for_good}")
}

/// What is asked before the last admin gives it up; the end of the line may be cut.
pub(in crate::ui) fn last_admin(touch: bool) -> &'static str {
    if touch {
        "Last admin! Tap again"
    } else {
        "Last admin! Press Enter again"
    }
}

/// Inline role picker drawn on the last rows of `area` in Room Info and User Info, with what is
/// asked above the options. Without the rows for it it is not asked: whoever answers has read
/// it, and sees what they choose.
pub(in crate::ui) fn draw_role_chooser(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    area: Rect,
    rows: RoleRows,
    chooser: &mut RoleChooser,
    option_hit: impl Fn(usize) -> HitId,
) {
    let room = area.width as usize;
    let lines = role_lines(chooser, room);
    let shown = rows.options;
    let chosen = lines
        .iter()
        .filter(|(index, _)| *index == chooser.selected)
        .count();
    if rows.rule {
        prompt_rule(frame, theme, area, rows.all() as u16);
    }
    let mut above = Vec::new();
    if rows.heading {
        let head = format!("Change role for {}", sanitize_line(&chooser.name));
        above.push((fit(&head, room), Role::TitleFocused));
    }
    if rows.asked > 0
        && let Some(question) = RoleQuestion::open(app, room)
    {
        app.question_is_shown();
        above.extend(question.lines.into_iter().map(|line| (line, Role::Error)));
    }
    let top = area.bottom() - shown as u16;
    for ((words, role), y) in above.iter().rev().zip((area.y..top).rev()) {
        let style = theme.style(*role).add_modifier(Modifier::BOLD);
        frame.render_widget(
            Line::from(Span::styled(words.as_str(), style)),
            Rect::new(area.x, y, area.width, 1),
        );
    }
    let first = lines
        .iter()
        .position(|(index, _)| *index == chooser.selected)
        .unwrap_or(0);
    chooser.scroll = scroll::to_show(chooser.scroll, first..first + chosen, shown, lines.len());
    let lines = lines.into_iter().skip(chooser.scroll).take(shown);
    for ((index, line), y) in lines.zip(top..) {
        let style = if index == chooser.selected {
            theme.style(Role::Pill)
        } else {
            theme.style(Role::Text)
        };
        let r = Rect::new(area.x, y, area.width, 1);
        frame.buffer_mut().set_style(r, style);
        frame.render_widget(Line::from(Span::styled(line, style)), r);
        app.hits.add(r, option_hit(index));
    }
}

#[cfg(test)]
mod tests;
