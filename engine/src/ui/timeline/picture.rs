//! Rows that are kept free for what is painted over them later in the frame: a picture, big emoji.

use std::collections::BTreeSet;
use std::sync::Arc;

use ratatui::text::{Line, Span};

use super::lay::Lay;
use super::marker::{marker_lines, marker_width, push_marker};
use super::row::{BigRow, INDENT, Row};
use crate::images::ImageStore;
use crate::model::{Message, MsgKind};
use crate::theme::Role;
use crate::ui::jumbo;

/// The rows of a message drawn big: blank, as wide as the emoji of `block`, which are
/// drawn over them at the end of the frame (see [`jumbo`]). What is shown after a
/// message's text goes beside the last one, or on rows of its own.
pub(super) fn big_rows(
    i: usize,
    block: jumbo::Block,
    parts: Vec<(String, Role)>,
    lay: &Lay,
) -> Vec<Row> {
    let Lay {
        max_width,
        body_width,
        theme,
        ..
    } = *lay;
    let block = Arc::new(block);
    let cols = usize::from(block.cols());
    let mut rows: Vec<Row> = (0..block.rows())
        .map(|row| Row {
            big: Some(BigRow {
                row,
                block: Arc::clone(&block),
            }),
            ..Row::plain(
                Line::from(vec![Span::raw(INDENT), Span::raw(" ".repeat(cols))]),
                Some(i),
            )
        })
        .collect();
    if parts.is_empty() {
        return rows;
    }
    if INDENT.len() + cols + 1 + marker_width(&parts) <= max_width
        && let Some(last) = rows.last_mut()
    {
        push_marker(&mut last.line.spans, parts, |role| theme.style(role));
    } else {
        for line in marker_lines(parts, body_width, |role| theme.style(role)) {
            rows.push(Row::plain(line, Some(i)));
        }
    }
    rows
}

/// Whether the custom emoji in the text of `message` may be shown as pictures: the
/// terminal can draw them, and the message is an ordinary one from someone who is not
/// ignored (a deleted one, or one that could not be decrypted, shows nothing of them).
pub(super) fn emote_pictures(
    message: &Message,
    images: &ImageStore,
    ignored: &BTreeSet<String>,
) -> bool {
    images.emote_pictures()
        && matches!(
            message.kind,
            MsgKind::Text | MsgKind::Emote | MsgKind::Notice
        )
        && !message
            .sender_id
            .as_deref()
            .is_some_and(|id| ignored.contains(id))
}

#[cfg(test)]
mod tests;
