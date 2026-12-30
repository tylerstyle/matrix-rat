//! The rows of one message, from the day line above it to the thread below it.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::flow::Before;
use super::header::header_row;
use super::lay::{Lay, Layout};
use super::marker::{marker, marker_lines, push_marker};
use super::picture::picture_rows;
use super::poll::push_poll_rows;
use super::reactions::reaction_rows;
use super::row::{INDENT, Row, put_dot};
use super::text::text_rows;
use crate::action::Action;
use crate::model::{Message, MsgKind, ThreadSummary};
use crate::text::{truncate, width, wrap};
use crate::theme::{Role, Theme};
use crate::ui::hit::HitId;

/// Lays out the message at `i` of its room: adds its rows to `out`, and the links and
/// custom emoji it wants fetched. `before`: what it takes from the messages before it.
/// Whether the colouring of its code was cut short for lack of time: laid out again, it
/// may get more colours (see [`crate::highlight::colour`]).
pub(super) fn message_rows(
    i: usize,
    message: &Message,
    before: Before,
    lay: &Lay,
    out: &mut Layout,
) -> bool {
    let start = out.rows.len();
    let mut cut_short = false;
    match message.kind {
        MsgKind::ReadMarker => {
            let line = divider(" new ", Role::BorderFocused, lay);
            out.rows.push(Row::plain(line, None));
        }
        MsgKind::System => system_rows(message, lay, &mut out.rows),
        MsgKind::Text
        | MsgKind::Emote
        | MsgKind::Notice
        | MsgKind::Redacted
        | MsgKind::Undecryptable => cut_short = written_rows(i, message, before, lay, out),
    }
    for row in &mut out.rows[start..] {
        row.source = i;
    }
    cut_short
}

/// The rows of a message that somebody wrote, from top to bottom. Gives what [`message_rows`] does.
fn written_rows(i: usize, message: &Message, before: Before, lay: &Lay, out: &mut Layout) -> bool {
    if before.day {
        out.rows.push(Row::plain(day_line(message, lay), None));
    } else if before.gap {
        out.rows.push(Row::plain(Line::default(), None));
    }
    if before.header {
        out.rows.push(header_row(i, message, lay));
    }
    // The message's own first line, whatever it shows: the quote it replies to, a
    // picture's top row, the text, a poll's question.
    let first_line = out.rows.len();
    if let Some((sender, quoted)) = &message.reply_to {
        out.rows.push(quote_row(i, message, sender, quoted, lay));
    }
    let repeated_shield = before.repeated_shield;
    let mut cut_short = false;
    if message.kind == MsgKind::Redacted {
        out.rows
            .extend(deleted_rows(i, message, repeated_shield, lay));
    } else if let Some(poll) = &message.poll {
        push_poll_rows(&mut out.rows, i, message, poll, repeated_shield, lay);
    } else {
        let text = picture_rows(i, message, lay, &mut out.rows);
        cut_short = text_rows(i, message, text, repeated_shield, lay, out);
    }
    reaction_rows(i, message, lay, out);
    if let Some(thread) = &message.thread {
        out.rows
            .push(thread_row(thread, i, lay.body_width, lay.theme));
    }
    // A further message of a run: the dot, on its first line only (the rows a long
    // line is wrapped onto keep the indent).
    if before.further
        && let Some(row) = out.rows.get_mut(first_line)
        && put_dot(&mut row.line, lay.theme)
        && let Some(part) = &mut row.audio
    {
        // A voice message that plays is drawn over: the dot stays (see `sound_row`).
        part.dot = true;
    }
    cut_short
}

/// A line across the pane with `label` in its middle.
fn divider(label: &str, role: Role, lay: &Lay) -> Line<'static> {
    let fill = lay.max_width.saturating_sub(width(label));
    let left = fill / 2;
    Line::from(Span::styled(
        format!("{}{label}{}", "─".repeat(left), "─".repeat(fill - left)),
        lay.theme.style(role),
    ))
}

/// The line over the first message of a day.
fn day_line(message: &Message, lay: &Lay) -> Line<'static> {
    // Made here, as it is today: the worker's label may be of the day before.
    let day = match lay.dates.zip(message.date) {
        Some((dates, date)) => dates.day_line(date),
        None => message.day.clone(),
    };
    let label = truncate(&format!(" {day} "), lay.max_width);
    divider(&label, Role::DateDivider, lay)
}

/// What happened in the room: someone joined, its name changed.
fn system_rows(message: &Message, lay: &Lay, rows: &mut Vec<Row>) {
    let line = |text: String, role: Role| {
        Line::from(vec![
            Span::raw(INDENT),
            Span::styled(text, lay.theme.style(role)),
        ])
    };
    for text in wrap(&format!("· {}", message.body), lay.body_width) {
        rows.push(Row::plain(line(text, Role::Muted), None));
    }
    // The room continues an older one: the way back, at the top of it. Only
    // where the room's lineage names that room too: it knows the room's own
    // id, and a creation naming its own room leads nowhere.
    if message.continues && lay.way_back {
        let link = truncate("↖ Go to the old room", lay.body_width);
        let start = width(INDENT) as u16;
        let cols = width(&link) as u16;
        rows.push(Row {
            hits: vec![(start, start + cols, HitId::Do(Action::GoToOldRoom))],
            ..Row::plain(line(link, Role::Link), None)
        });
    }
}

/// The message that this one replies to, in one row; a click leads there.
fn quote_row(i: usize, message: &Message, sender: &str, quoted: &str, lay: &Lay) -> Row {
    let quoted = quoted.replace('\n', " ");
    let quote = if sender.is_empty() {
        format!("┃ {quoted}")
    } else {
        format!("┃ {sender}: {quoted}")
    };
    let shown = truncate(&quote, lay.body_width);
    let start = INDENT.len() as u16;
    let hits = if message.reply_event.is_some() {
        vec![(start, start + width(&shown) as u16, HitId::ReplyQuote(i))]
    } else {
        Vec::new()
    };
    Row {
        hits,
        ..Row::plain(
            Line::from(vec![
                Span::raw(INDENT),
                Span::styled(shown, lay.theme.style(Role::ReplyQuote)),
            ]),
            Some(i),
        )
    }
}

/// Columns the line of a deleted message keeps beside its marker at least (as wide as
/// "Message deleted"); with fewer the marker goes on a row of its own.
const DELETED_KEEPS: usize = 15;

/// The rows of a deleted message: who deleted it and why, in one row cut to the width,
/// with its marker after it. The reason and the name are someone else's text: drawn as
/// one plain span, never as Markdown, with no links and no colours of code. A long
/// reason is cut to leave room for the marker; where too little would be left of the
/// line, the marker gets a row of its own.
fn deleted_rows(i: usize, message: &Message, repeated_shield: bool, lay: &Lay) -> Vec<Row> {
    let Lay {
        body_width, theme, ..
    } = *lay;
    let line = message.deleted_line();
    // What goes after the line, each part in its own role, joined by spaces.
    let parts = marker(message, repeated_shield);
    let after = parts.iter().map(|(part, _)| width(part) + 1).sum::<usize>();
    let room = body_width.saturating_sub(after);
    // Both fit: the marker, and as much of the line as it keeps (an empty line keeps
    // nothing, and its marker may still be wider than the body).
    let beside = after == 0 || body_width >= after + DELETED_KEEPS.min(width(&line));
    let mut spans = vec![
        Span::raw(INDENT),
        Span::styled(
            truncate(&line, if beside { room } else { body_width }),
            theme.style(Role::ReplyQuote),
        ),
    ];
    let mut rows = Vec::new();
    if beside {
        push_marker(&mut spans, parts, |role| theme.style(role));
        rows.push(Row::plain(Line::from(spans), Some(i)));
    } else {
        rows.push(Row::plain(Line::from(spans), Some(i)));
        for line in marker_lines(parts, body_width, |role| theme.style(role)) {
            rows.push(Row::plain(line, Some(i)));
        }
    }
    rows
}

/// The line under a message that started a thread: how many replies, and who said
/// what last. Clicking it opens the thread.
fn thread_row(thread: &ThreadSummary, msg: usize, body_width: usize, theme: &Theme) -> Row {
    let count = match thread.replies {
        1 => "💬 1 reply".to_owned(),
        n => format!("💬 {n} replies"),
    };
    let count = truncate(&count, body_width);
    let mut link = Style {
        fg: theme.style(Role::Link).fg,
        ..Style::new()
    };
    let mut used = width(&count);
    let mut spans = vec![Span::raw(INDENT)];
    if thread.unread {
        link = link.add_modifier(Modifier::BOLD);
    }
    spans.push(Span::styled(count, link));
    let mut more = |text: String, style: Style| {
        let text = truncate(&text, body_width - used);
        // Not worth a lone "…".
        if width(&text) > 1 {
            used += width(&text);
            spans.push(Span::styled(text, style));
        }
    };
    if thread.unread {
        more(" · new".to_owned(), link);
    }
    if let Some((sender, text)) = &thread.latest {
        let text = text.replace('\n', " ");
        more(
            format!(" · {sender}: {text}"),
            theme.style(Role::ReplyQuote),
        );
    }
    let start = INDENT.len() as u16;
    Row {
        hits: vec![(start, start + used as u16, HitId::Thread(msg))],
        ..Row::plain(Line::from(spans), Some(msg))
    }
}

#[cfg(test)]
mod tests;
