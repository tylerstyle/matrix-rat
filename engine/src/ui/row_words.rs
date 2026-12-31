//! What a window with a list says about the selected row: a hint, or the question that has to be
//! answered by pressing again. Room info and User info have such a list.
//!
//! A hint stands on the last rows. A question must not cover the row it asks about, as that is what
//! is pressed again: it stands on the last rows, or right above its row ([`ask`]). Where neither
//! place has room for all that has to be read, there is no question. At the end of the last row is
//! a sign where the list goes on below.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::modal::{fit, row};
use crate::manage::Ask;
use crate::scroll::{self, Stay};
use crate::text::{truncate, width, wrap_at_spaces};
use crate::theme::{Role, Theme};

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
pub(super) const MOST_HINT_ROWS: usize = 4;

/// The sign that the list goes on below what is shown of it.
pub(super) const MORE: &str = " ↓ more";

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

/// [`wrap_at_spaces`] for a hint, where a newline or a tab ends a word as a space does and
/// starts no line of its own.
pub(super) fn wrap_words(text: &str, max: usize) -> Vec<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    wrap_at_spaces(&words.join(" "), max)
}

/// Wraps a hint or a question across up to `max_rows` rows of `room` columns while keeping
/// `more` (`" ↓ more"` or `""`) right-aligned in its own slot on the final row. Where there is
/// no row for it, there is no line of it.
pub(super) fn wrap_hint_with_more(
    text: &str,
    room: usize,
    more: &str,
    max_rows: usize,
) -> Vec<String> {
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

#[cfg(test)]
mod tests;
