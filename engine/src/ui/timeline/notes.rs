//! Transcripts and translations under messages (see `crate::notes`), and the buttons
//! that ask for them.
//!
//! A note is rows of its own after everything else of its message: a quiet bar, a
//! small label, and the text wrapped like a message's. The text is a program's output:
//! it was made safe and bounded when it became a note, and is drawn as plain text.
//!
//! The buttons are not laid out with the rows: they are painted into the free end of a
//! row of their message when it is drawn, so changing what is selected updates them
//! without the rows being laid out again.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::row::{Free, INDENT, Row};
use crate::app::App;
use crate::model::Message;
use crate::notes::{Note, NoteKind, NoteState, Notes};
use crate::text::{line_width, truncate, width, wrap};
use crate::theme::{Role, Theme};

/// In front of every row of a note.
const BAR: &str = "┊ ";
/// Columns kept free between what a row says and its buttons.
const GAP: usize = 2;

/// Adds the notes of `room`'s messages under them (see [`add_under`]).
#[cfg(test)]
pub(super) fn add(
    rows: Vec<Row>,
    room: &crate::model::Room,
    notes: &Notes,
    current: &dyn Fn(&Message, NoteKind, &Note) -> bool,
    max_width: usize,
    theme: &Theme,
) -> Vec<Row> {
    let mut out = Vec::with_capacity(rows.len());
    let mut rows = rows.into_iter().peekable();
    while let Some(row) = rows.next() {
        let source = row.source;
        let start = out.len();
        out.push(row);
        while let Some(next) = rows.next_if(|next| next.source == source) {
            out.push(next);
        }
        if let Some(message) = room.messages.get(source) {
            add_under(&mut out, start, message, notes, current, max_width, theme);
        }
    }
    out
}

/// Adds the notes of `message` under its rows, which are those of `rows` from `start`
/// on. A hidden note takes no row, nor does one that `current` says is not of its
/// message as it is now (the message was edited or deleted since); and a message whose
/// last row does not select it (a line of its own) gets none.
pub(super) fn add_under(
    rows: &mut Vec<Row>,
    start: usize,
    message: &Message,
    notes: &Notes,
    current: &dyn Fn(&Message, NoteKind, &Note) -> bool,
    max_width: usize,
    theme: &Theme,
) {
    if notes.is_empty() {
        return;
    }
    let Some(last) = rows[start..].last().filter(|row| row.msg.is_some()) else {
        return;
    };
    let source = last.source;
    let Some(event) = message.event_id() else {
        return;
    };
    let body_width = max_width.saturating_sub(INDENT.len()).max(1);
    for (kind, note) in notes.of(event) {
        if !note.hidden && current(message, kind, note) {
            rows.extend(note_rows(kind, note, source, body_width, theme));
        }
    }
}

/// The rows of one note under the message `msg`.
fn note_rows(
    kind: NoteKind,
    note: &Note,
    msg: usize,
    body_width: usize,
    theme: &Theme,
) -> Vec<Row> {
    let room = body_width.saturating_sub(width(BAR)).max(1);
    let quiet = theme.style(Role::Muted);
    // Foreground only, so the row's selection background shows through.
    let fg = |role: Role| Style {
        fg: theme.style(role).fg,
        ..Style::new()
    };
    let row = |spans: Vec<Span<'static>>| {
        let mut line = vec![Span::raw(INDENT), Span::styled(BAR, quiet)];
        line.extend(spans);
        Row::plain(Line::from(line), Some(msg))
    };
    let label = format!("{}: ", kind.label());
    let (text, style) = match &note.state {
        NoteState::Running => {
            return vec![row(vec![Span::styled(
                truncate(kind.running(), room),
                quiet.add_modifier(Modifier::ITALIC),
            )])];
        }
        NoteState::Done(text) => (text.as_str(), fg(Role::ReplyQuote)),
        NoteState::Failed(why) => (why.as_str(), fg(Role::Error)),
    };
    wrap(&format!("{label}{text}"), room)
        .into_iter()
        .enumerate()
        .map(|(n, line)| match line.strip_prefix(&label) {
            Some(rest) if n == 0 => row(vec![
                Span::styled(label.clone(), quiet),
                Span::styled(rest.to_owned(), style),
            ]),
            _ => row(vec![Span::styled(line, style)]),
        })
        .collect()
}

/// A button to paint on a message's row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct NoteButton {
    pub kind: NoteKind,
    label: &'static str,
}

/// The buttons of a message: those that are always there, and those only there while
/// the message is selected.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Buttons {
    /// At the right end, whether selected or not.
    fixed: Vec<NoteButton>,
    /// To the left of those, so that none of them moves when these come and go.
    lit: Vec<NoteButton>,
}

impl Buttons {
    pub fn clear(&mut self) {
        self.fixed.clear();
        self.lit.clear();
    }
}

/// The buttons of `message`. The one that transcribes shows on every voice or audio
/// message it can be used on; the one that translates only while the message is `lit`
/// (selected), or every text would carry one. Neither shows where its program is not
/// set up.
pub(super) fn buttons(app: &App, message: &Message, lit: bool) -> Buttons {
    let button = |kind: NoteKind| {
        let offer = app.note_offer(message, kind);
        offer.possible().then(|| NoteButton {
            kind,
            label: offer.word(kind),
        })
    };
    let mut buttons = Buttons::default();
    if message.is_sound() {
        buttons.fixed.extend(button(NoteKind::Transcript));
    }
    if lit {
        buttons.lit.extend(button(NoteKind::Translation));
    }
    buttons
}

/// Where on a row its buttons go, as the row says (see [`Free`]): after what the row
/// says, and before what is aligned to its right end if anything is (a code block's
/// "copy", a read marker). The columns the text takes, and the column the buttons must
/// end before; none fit on the row that names the sender.
pub(super) fn free_part(row: &Row, row_width: usize) -> (usize, usize) {
    match row.free {
        Free::End => (line_width(&row.line), row_width),
        Free::Before { text, at } => (
            usize::from(text),
            usize::from(at).saturating_sub(GAP).min(row_width),
        ),
        Free::Nowhere => (row_width, row_width),
    }
}

/// Where `buttons` go on a row whose text takes `taken` columns and where they must
/// end before column `end`: the column each starts at and its text. The fixed ones
/// are right-aligned by themselves, so they are in the same place whether the others
/// show or not; the others go to their left if there is room, and are left out if
/// not. `None`: the row has no room for the fixed ones (or, without any, for the
/// others): the next row of the message is tried.
pub(super) fn place(
    buttons: &Buttons,
    taken: usize,
    end: usize,
) -> Option<Vec<(u16, String, NoteKind)>> {
    let label = |button: &NoteButton| format!(" {} ", button.label);
    // One blank between two buttons.
    let span = |group: &[NoteButton]| {
        group
            .iter()
            .map(|b| width(&label(b)) + 1)
            .sum::<usize>()
            .saturating_sub(1)
    };
    let (anchored, optional): (&[NoteButton], &[NoteButton]) = if buttons.fixed.is_empty() {
        (&buttons.lit, &[])
    } else {
        (&buttons.fixed, &buttons.lit)
    };
    let needed = span(anchored);
    if anchored.is_empty() || taken + GAP + needed > end {
        return None;
    }
    let mut placed = Vec::new();
    let first = end - needed;
    let extra = span(optional);
    if !optional.is_empty() && taken + GAP + extra < first {
        let mut col = first - 1 - extra;
        for button in optional {
            let text = label(button);
            let text_width = width(&text);
            placed.push((col as u16, text, button.kind));
            col += text_width + 1;
        }
    }
    let mut col = first;
    for button in anchored {
        let text = label(button);
        let text_width = width(&text);
        placed.push((col as u16, text, button.kind));
        col += text_width + 1;
    }
    Some(placed)
}

/// The look of a button: quiet until its message is selected.
pub(super) fn button_style(theme: &Theme, lit: bool) -> Style {
    if lit {
        theme.style(Role::Pill)
    } else {
        theme.style(Role::Muted)
    }
}

#[cfg(test)]
mod tests;
