//! A window that says something, asks for something and has buttons: laid out in one place.
//!
//! Such a window is a list of [`Part`]s from the top down: its words, its fields, its buttons,
//! the news (what is being done, or why it did not work) and the blank rows between them.
//! [`draw_form`] makes the window as high as they are and draws them. Where the screen is too
//! low for that (a phone held sideways, a small terminal), [`share`] says who gets the rows
//! there are, by one rule for all windows. The first in this list has the first claim:
//!
//! 1. the field or button with the focus,
//! 2. a line of the news: an error that nobody sees is worse than a button that Tab brings
//!    into sight. A hint has this line where there is no news,
//! 3. the other fields and buttons, the buttons one column apart. Where they have no room, the
//!    buttons are cut to fit into fewer rows; where that does not do, all of them scroll to the
//!    one with the focus, and a swipe or the wheel brings the others into sight
//!    ([`crate::scroll::controls`]): what it left there has the first claim then,
//! 4. a line of words that scroll: in one line all of them can still be read,
//! 5. beside news, the button that pastes: whoever pasted something wrong pastes again,
//! 6. the rest of the news: what the window is for its title says, too, but not what went wrong,
//! 7. the first line of each group of words: what is asked, and whom or what it is about. A line
//!    in more than one look is a group of its own,
//! 8. without news, the button that pastes: there are other ways to paste,
//! 9. the rest of the words, and then that of a hint,
//! 10. the rows that buttons take to stand two columns apart,
//! 11. blank rows: none of them takes the place of something to read. Those kept free for news
//!     come late, and the one above it all comes last.
//!
//! What is cut ends with "…".
//!
//! [`super::dialog`] is the short form for a window with the usual parts in the usual order.
//! A window with a list in it, or with more to weigh up than this (the login, the recovery key
//! while it is shown), draws itself; its fields are drawn by [`super::field`] all the same. One
//! that has only a row of its own leaves its place free ([`Part::Own`]).

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::field::{FIELD_LABEL, Field, form_field};
use super::hit::{HitId, HitMap};
use super::modal::{centered, draw_paste_text, popup};
use super::pills::{Pill, close_rows_of, pill_row, rows_of};
use super::text_popup::room_for_text;
use crate::app::App;
use crate::scroll::{self, controls::Listed};
use crate::text::{is_blank, sanitize_line, truncate, wrap_at_spaces};
use crate::theme::{Role, Theme};

/// A window, from the top down.
pub(super) struct Form<'a> {
    /// Its width where the screen has it, with the frame.
    pub(super) width: u16,
    pub(super) title: &'a str,
    pub(super) footer: &'a str,
    pub(super) parts: Vec<Part<'a>>,
}

/// One thing in a window.
pub(super) enum Part<'a> {
    /// A blank row.
    Gap,
    /// What the window says, by paragraphs. An empty one is a blank row between two others.
    Words(Vec<(String, Style)>),
    /// Words that scroll where they have not the room, and how far they are: for a window whose
    /// keys and wheel do that.
    Scrolled(Vec<(String, Style)>, &'a mut usize),
    /// A line of words in more than one look. It is not broken: whoever writes it makes it fit.
    Line(Line<'a>),
    Field(Field<'a>),
    Choice(Choice<'a>),
    Switch(Switch<'a>),
    /// In one row, or in as many as they need.
    Buttons(Vec<Pill<'a>>),
    /// A row of buttons that the window draws itself, in the place that [`draw_form`] gives back.
    Own {
        focused: bool,
    },
    News(News),
    /// The button that pastes into the field with the focus.
    Paste,
}

/// Something to turn on or off.
pub(super) struct Switch<'a> {
    pub(super) label: &'a str,
    pub(super) on: bool,
    pub(super) focused: bool,
    pub(super) hit: HitId,
}

/// What is chosen, beside its label. The labels stand in one column with those of the fields.
pub(super) struct Choice<'a> {
    pub(super) label: &'a str,
    pub(super) value: Vec<Span<'a>>,
    pub(super) focused: bool,
    /// What a click on it does; `None` while it does nothing.
    pub(super) hit: Option<HitId>,
}

/// What is being done, or what became of it.
pub(super) struct News {
    /// Often what a server said. Empty while there is nothing to tell.
    pub(super) text: String,
    /// `Role::Muted` for a hint, or for what is being done: that gives way to the words.
    pub(super) role: Role,
    /// The rows that are free for it from the start, so that the window does not move when it
    /// comes.
    pub(super) kept: usize,
}

impl News {
    /// How many lines it is on `room` columns: none where nothing of it could be seen.
    pub(super) fn lines(&self, room: usize) -> usize {
        self.broken(room).len()
    }

    fn broken(&self, room: usize) -> Vec<String> {
        // Of news of which nothing can be seen a blank line would have the first claim.
        match is_blank(&self.text) {
            true => Vec::new(),
            false => wrap_at_spaces(&sanitize_line(&self.text), room.max(1)),
        }
    }
}

/// What a part asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Need {
    kind: Kind,
    /// It has the keyboard's focus.
    focused: bool,
    /// The rows with something on them.
    lines: usize,
    /// These and the blank ones.
    rows: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Gap,
    Words,
    /// Words that scroll.
    Scrolled,
    /// A field, a choice, a switch, or buttons.
    Control,
    /// What went wrong, or what became of it.
    News,
    /// What stands in the place of news while there is none.
    Hint,
    Paste,
}

/// The rows of the frame, above and below.
const FRAME: u16 = 2;

/// The rows inside the highest window that `area` has room for.
pub(super) fn most_rows(area: Rect) -> u16 {
    area.height.saturating_sub(1 + FRAME)
}

/// Draws the window in the middle of `area`, and returns where each of its parts stands: on no
/// rows, where there was no room for it. Nothing at all where the window has no room.
pub(super) fn draw_form(frame: &mut Frame, app: &mut App, area: Rect, form: Form) -> Vec<Rect> {
    let room = usize::from(room_for_text(area, form.width)).max(1);
    let written: Vec<Written> = form
        .parts
        .into_iter()
        .map(|part| Written::new(part, room))
        .collect();
    let needs: Vec<Need> = written.iter().map(Written::need).collect();
    let wanted: usize = needs.iter().map(|need| need.rows).sum();
    // Never so low that it would not be drawn at all (a lone "Asking the server…").
    let height = u16::try_from(wanted)
        .unwrap_or(u16::MAX)
        .saturating_add(FRAME)
        .max(6);
    let Some(rect) = centered(area, form.width, height) else {
        return Vec::new();
    };
    let rows = usize::from(rect.height - FRAME);
    let scrolled = app.controls.drawn(&listed(form.title, &needs, rows));
    let shares = share(&needs, rows, scrolled);
    let mut scrolls = written.iter().zip(&needs).zip(&shares);
    let scrolls = scrolls
        .any(|((part, need), rows)| matches!(part, Written::Scrolled(..)) && need.lines > *rows);
    let footer = match scrolls {
        true => format!("↑↓ scroll · {}", form.footer),
        false => form.footer.to_owned(),
    };
    let inner = popup(frame, app, area, rect, form.title, &footer);
    let theme = app.theme.clone();
    let mut y = inner.y;
    let mut places = Vec::with_capacity(written.len());
    for (part, rows) in written.into_iter().zip(shares) {
        let at = Rect::new(inner.x, y, inner.width, rows as u16);
        y += rows as u16;
        places.push(at);
        if rows > 0 {
            part.draw(frame, app, &theme, at);
        }
    }
    places
}

/// A part whose words are broken into lines.
enum Written<'a> {
    Gap,
    Words(Vec<(String, Style)>),
    /// The lines, the paragraphs they are of, and how far they are scrolled.
    Scrolled(Vec<(String, Style)>, Vec<(String, Style)>, &'a mut usize),
    Line(Line<'a>),
    Field(Field<'a>),
    Choice(Choice<'a>),
    Switch(Switch<'a>),
    /// And the rows they need, one column apart and two.
    Buttons(Vec<Pill<'a>>, usize, usize),
    /// Whether it has the focus.
    Own(bool),
    /// And the rows kept for it.
    News(Vec<String>, Role, usize),
    Paste,
}

impl<'a> Written<'a> {
    fn new(part: Part<'a>, room: usize) -> Self {
        match part {
            Part::Gap => Self::Gap,
            Part::Words(text) => Self::Words(lines_of(&text, room)),
            Part::Scrolled(text, scroll) => Self::Scrolled(lines_of(&text, room), text, scroll),
            Part::Line(line) => Self::Line(line),
            Part::Field(field) => Self::Field(field),
            Part::Choice(choice) => Self::Choice(choice),
            Part::Switch(switch) => Self::Switch(switch),
            Part::Own { focused } => Self::Own(focused),
            Part::Buttons(pills) => {
                let labels: Vec<&str> = pills.iter().map(|pill| pill.label).collect();
                let close = close_rows_of(&labels, room as u16).into();
                let rows = rows_of(&labels, room as u16).into();
                Self::Buttons(pills, close, rows)
            }
            Part::News(news) => Self::News(news.broken(room), news.role, news.kept),
            Part::Paste => Self::Paste,
        }
    }

    fn need(&self) -> Need {
        let need = |kind, lines, rows| Need {
            kind,
            focused: false,
            lines,
            rows,
        };
        let control = |lines, rows, focused| Need {
            focused,
            ..need(Kind::Control, lines, rows)
        };
        match self {
            Self::Gap => need(Kind::Gap, 0, 1),
            Self::Words(lines) => need(Kind::Words, written(lines), lines.len()),
            Self::Scrolled(lines, ..) => need(Kind::Scrolled, written(lines), lines.len()),
            Self::Line(_) => need(Kind::Words, 1, 1),
            Self::Field(field) => control(1, 1, field.has_focus()),
            Self::Choice(choice) => control(1, 1, choice.focused),
            Self::Switch(switch) => control(1, 1, switch.focused),
            Self::Own(focused) => control(1, 1, *focused),
            Self::Buttons(pills, close, rows) => {
                control(*close, *rows, pills.iter().any(|pill| pill.focused))
            }
            Self::News(lines, role, kept) => {
                let kind = if *role == Role::Muted {
                    Kind::Hint
                } else {
                    Kind::News
                };
                need(kind, lines.len(), lines.len().max(*kept))
            }
            Self::Paste => need(Kind::Paste, 1, 1),
        }
    }

    /// Draws it on the rows of `at`, which may be fewer than it needs.
    fn draw(self, frame: &mut Frame, app: &mut App, theme: &Theme, at: Rect) {
        match self {
            Self::Gap | Self::Own(_) => {}
            Self::Words(lines) => draw_lines(frame, at, lines),
            Self::Line(line) => crate::ui::draw_line(frame.buffer_mut(), at, &line),
            Self::Scrolled(lines, text, scroll) => {
                draw_scrolled(frame, theme, at, lines, &text, scroll);
            }
            Self::Field(field) => form_field(frame, &mut app.hits, theme, at, field),
            Self::Choice(choice) => draw_choice(frame, &mut app.hits, theme, at, choice),
            Self::Switch(switch) => draw_switch(frame, &mut app.hits, theme, at, &switch),
            Self::Buttons(pills, ..) => {
                pill_row(frame, &mut app.hits, theme, at, &pills);
            }
            Self::News(lines, role, _) => {
                let style = theme.style(role);
                let lines = lines.into_iter().map(|line| (line, style)).collect();
                draw_lines(frame, at, lines);
            }
            Self::Paste => draw_paste_text(frame, app, at),
        }
    }
}

/// The fields and buttons among these parts.
fn controls(needs: &[Need]) -> impl Iterator<Item = (usize, &Need)> {
    let parts = needs.iter().enumerate();
    parts.filter(|(_, need)| need.kind == Kind::Control && need.lines > 0)
}

/// What the window called `window` has of those, and how many of them get a row where it has `room`
/// rows, beside a line of the news or the hint.
fn listed<'a>(window: &'a str, needs: &[Need], room: usize) -> Listed<'a> {
    let is_told = |need: &Need| matches!(need.kind, Kind::News | Kind::Hint) && need.lines > 0;
    let rows = room.saturating_sub(needs.iter().any(is_told).into());
    let total = controls(needs).count();
    let focus = controls(needs).position(|(_, need)| need.focused);
    let at = focus.unwrap_or(0);
    Listed {
        window,
        focus,
        first: scroll::to_show(0, at..at + 1, rows.min(total), total),
        rows,
        total,
    }
}

/// The rows each part gets in a window that has `room` of them, by the rule at the head of this
/// file. `scrolled`: the field or button that the user has scrolled to, if they have.
fn share(needs: &[Need], room: usize, scrolled: Option<usize>) -> Vec<usize> {
    let mut shares = vec![0; needs.len()];
    let mut left = room;
    for (part, rows) in claims(needs, room, scrolled) {
        let more = rows.saturating_sub(shares[part]).min(left);
        shares[part] += more;
        left -= more;
    }
    shares
}

/// Which part is to have how many rows, all in all, the first claim first.
fn claims(needs: &[Need], room: usize, scrolled: Option<usize>) -> Vec<(usize, usize)> {
    let of = |kind: Kind| {
        let parts = needs.iter().enumerate();
        parts.filter(move |(_, need)| need.kind == kind)
    };
    let line = |(part, need): (usize, &Need)| (part, need.lines.min(1));
    let lines = |(part, need): (usize, &Need)| (part, need.lines);
    let rows = |(part, need): (usize, &Need)| (part, need.rows);

    let controls: Vec<_> = controls(needs).collect();
    let listed = listed("", needs, room);
    let begin = scrolled.or(listed.focus).unwrap_or(0);
    let first = scrolled.unwrap_or(listed.first);
    let news = of(Kind::News).any(|(_, need)| need.lines > 0);

    let mut claims = Vec::new();
    claims.extend(controls.get(begin).copied().map(line));
    let told = [Kind::News, Kind::Hint];
    claims.extend(told.into_iter().flat_map(of).map(line));
    let shown = controls.iter().copied().skip(first).take(listed.rows);
    claims.extend(shown.map(line));
    claims.extend(controls.iter().copied().map(lines));
    claims.extend(of(Kind::Scrolled).map(line));
    claims.extend(of(Kind::Paste).filter(|_| news).map(line));
    claims.extend(of(Kind::News).map(lines));
    claims.extend(of(Kind::Words).map(line));
    claims.extend(of(Kind::Paste).map(line));
    let words = [Kind::Words, Kind::Scrolled];
    claims.extend(words.into_iter().flat_map(of).map(lines));
    claims.extend(of(Kind::Hint).map(lines));
    claims.extend(of(Kind::Control).map(rows));
    // The blank rows: those between the parts from the top, those between paragraphs, those kept
    // for news (nothing moves when it comes), and the one above it all.
    claims.extend(of(Kind::Gap).filter(|(part, _)| *part > 0).map(rows));
    claims.extend(words.into_iter().flat_map(of).map(rows));
    claims.extend(told.into_iter().flat_map(of).map(rows));
    claims.extend(of(Kind::Gap).map(rows));
    claims
}

/// The lines of these paragraphs, on `room` columns.
fn lines_of(text: &[(String, Style)], room: usize) -> Vec<(String, Style)> {
    let mut lines = Vec::new();
    for (paragraph, style) in text {
        let broken = broken(paragraph, room).into_iter();
        lines.extend(broken.map(|line| (line, *style)));
    }
    lines
}

/// The lines of a paragraph, which end at spaces. Spaces it begins with stay: its words then
/// stand below those that follow a mark ("✓ ") in another.
fn broken(text: &str, room: usize) -> Vec<String> {
    let words = text.trim_start_matches(' ');
    let indent = text.len() - words.len();
    // As wide as spaces, but none to the wrapping, which drops those. Drawn as spaces.
    let held = format!("{}{words}", "\u{a0}".repeat(indent));
    let lines = wrap_at_spaces(&held, room).into_iter();
    lines.map(|line| line.replace('\u{a0}', " ")).collect()
}

/// How many of `lines` have something on them.
fn written<S>(lines: &[(String, S)]) -> usize {
    lines.iter().filter(|(line, _)| !line.is_empty()).count()
}

/// Those of `lines` that have one of `rows` rows of `width` columns. Where not all of them have,
/// the blank ones go first, from the end; the last line that is left says with "…" that it goes
/// on. `S` is how a line looks.
pub(super) fn fit_lines<S>(
    mut lines: Vec<(String, S)>,
    rows: usize,
    width: usize,
) -> Vec<(String, S)> {
    let mut blank = rows.saturating_sub(written(&lines));
    lines.retain(|(line, _)| {
        if !line.is_empty() {
            return true;
        }
        let kept = blank > 0;
        blank = blank.saturating_sub(1);
        kept
    });
    if lines.len() > rows {
        lines.truncate(rows);
        if let Some((last, _)) = lines.last_mut()
            && !last.ends_with('…')
        {
            *last = truncate(&format!("{last}…"), width);
        }
    }
    lines
}

fn draw_lines(frame: &mut Frame, at: Rect, lines: Vec<(String, Style)>) {
    let lines = fit_lines(lines, at.height.into(), at.width.into());
    for ((line, style), row) in lines.into_iter().zip(at.rows()) {
        let line = Line::from(Span::styled(line, style));
        crate::ui::draw_line(frame.buffer_mut(), row, &line);
    }
}

/// Draws `lines`, which are those of `text`. Where not all that is written has a row in `at`,
/// they start at line `scroll`, and marks in the last column say that there is more.
fn draw_scrolled(
    frame: &mut Frame,
    theme: &Theme,
    at: Rect,
    lines: Vec<(String, Style)>,
    text: &[(String, Style)],
    scroll: &mut usize,
) {
    let rows = usize::from(at.height);
    if written(&lines) <= rows {
        *scroll = 0;
        return draw_lines(frame, at, lines);
    }
    let beside = Rect {
        width: at.width.saturating_sub(1),
        ..at
    };
    let lines = lines_of(text, usize::from(beside.width).max(1));
    *scroll = (*scroll).min(lines.len().saturating_sub(rows));
    let (above, below) = (*scroll > 0, *scroll + rows < lines.len());
    // A single row has one place for both.
    let down = if above && rows == 1 { "↕" } else { "▼" };
    let marks = [(above, at.y, "▲"), (below, at.bottom() - 1, down)];
    let shown = lines.into_iter().skip(*scroll).take(rows).collect();
    draw_lines(frame, beside, shown);
    for (more, y, mark) in marks {
        if more {
            let mark = Line::styled(mark, theme.style(Role::Muted));
            frame.render_widget(mark, Rect::new(beside.right(), y, 1, 1));
        }
    }
}

/// `Access       ◂ Private ▸`
fn draw_choice(frame: &mut Frame, hits: &mut HitMap, theme: &Theme, at: Rect, choice: Choice) {
    let role = match choice.focused {
        true => Role::TitleFocused,
        false => Role::Muted,
    };
    let label = Span::styled(format!("{:<FIELD_LABEL$}", choice.label), theme.style(role));
    let line: Vec<Span> = std::iter::once(label).chain(choice.value).collect();
    crate::ui::draw_line(frame.buffer_mut(), at, &Line::from(line));
    if let Some(hit) = choice.hit {
        hits.add(at, hit);
    }
}

/// `[x] Do this, too`
fn draw_switch(frame: &mut Frame, hits: &mut HitMap, theme: &Theme, at: Rect, switch: &Switch) {
    let (mark, role) = match switch.on {
        true => ("[x] ", Role::StatusOk),
        false => ("[ ] ", Role::Muted),
    };
    let label = match switch.focused {
        true => Role::TitleFocused,
        false => Role::Text,
    };
    let line = Line::from(vec![
        Span::styled(mark, theme.style(role)),
        Span::styled(switch.label, theme.style(label)),
    ]);
    crate::ui::draw_line(frame.buffer_mut(), at, &line);
    hits.add(at, switch.hit);
}

#[cfg(test)]
mod tests;
