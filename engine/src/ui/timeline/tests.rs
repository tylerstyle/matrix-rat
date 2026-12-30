//! What the tests of the timeline's files share: messages, and looks at rows.

use super::row::{DOT, Row};
use crate::model::Message;

pub(super) const BLOB: &str = "mxc://example.org/blob";
pub(super) const PARTY: &str = "mxc://example.org/party";

/// A message by `sender`, a name, from the account `id`.
pub(super) fn by(id: &str, sender: &str, body: &str) -> Message {
    Message {
        id: body.into(),
        sender: sender.into(),
        sender_id: Some(id.into()),
        time: "12:00".into(),
        day: "Today".into(),
        body: body.into(),
        ..Message::default()
    }
}

/// The name each sender's header shows, and its colour.
pub(super) fn headers(rows: &[Row]) -> Vec<(String, Option<ratatui::style::Color>)> {
    rows.iter()
        .filter(|row| row.line.spans.first().is_some_and(|s| s.content == "● "))
        .map(|row| {
            let name = &row.line.spans[1];
            (name.content.to_string(), name.style.fg)
        })
        .collect()
}

/// Whether `row` starts with the dot of a further message of a run.
pub(super) fn dotted(row: &Row) -> bool {
    row.line
        .spans
        .first()
        .is_some_and(|span| span.content == DOT)
}

/// The rows of the message at `i`.
pub(super) fn rows_of(rows: &[Row], i: usize) -> Vec<&Row> {
    rows.iter().filter(|row| row.source == i).collect()
}

/// The text of row `y` of the buffer, columns `from..to`.
pub(super) fn row_text(buffer: &ratatui::buffer::Buffer, y: u16, from: u16, to: u16) -> String {
    (from..to)
        .map(|x| buffer.cell((x, y)).unwrap().symbol().to_owned())
        .collect()
}
