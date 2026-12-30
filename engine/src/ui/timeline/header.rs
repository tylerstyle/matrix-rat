//! The row over a message that names its sender, with the time, and the date of an earlier day.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::lay::Lay;
use super::marker::MISMATCH_MARK;
use super::row::{Free, Row};
use crate::model::{Message, MsgKind, Shield, fit_name};
use crate::text::width;
use crate::theme::Role;
use crate::ui::hit::HitId;

/// What a header starts with, in the colour of the sender.
const BULLET: &str = "● ";
/// Said at the end of the header of a notice.
const NOTICE: &str = " · notice";

/// The row that names the sender of the message at `i`. What does not fit goes in this order: the date,
/// the time, the end of the name.
pub(super) fn header_row(i: usize, message: &Message, lay: &Lay) -> Row {
    let Lay {
        max_width, theme, ..
    } = *lay;
    // The colour of the user ID, as the name may change or be someone else's too.
    let color = Style::new().fg(theme.user_color(message.sender_key()));
    let sender = message.sender_name();
    let mismatch = message.shield == Some(Shield::SenderMismatch);
    // " ⚠" sits right next to the sender's name; reserve its 2 cells so narrow
    // panes drop the timestamp and shorten the name rather than clip the warning.
    let warn_w = if mismatch { 2 } else { 0 };
    let show_notice = message.kind == MsgKind::Notice && 2 + warn_w + width(NOTICE) < max_width;
    let reserved = warn_w + if show_notice { width(NOTICE) } else { 0 };
    let room_for_stamp = max_width.checked_sub(2 + width(&sender) + 2 + reserved);
    let stamp = room_for_stamp.and_then(|room| stamp(message, room, lay));
    // A name told apart by its ID keeps the ID (see `fit_name`).
    let name = fit_name(&sender, max_width.saturating_sub(2 + reserved));
    let name_w = width(&name);
    let hit_w = (2 + name_w).min(max_width) as u16;

    let mut spans = vec![
        Span::styled(BULLET, color),
        Span::styled(name, color.add_modifier(Modifier::BOLD)),
    ];
    if mismatch {
        let beside = 2 + name_w + 2 <= max_width;
        if beside {
            spans.push(Span::raw(" "));
        }
        if beside || 2 + name_w < max_width {
            spans.push(Span::styled(MISMATCH_MARK, theme.style(Role::Error)));
        }
    }
    if let Some(stamp) = stamp {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(stamp, theme.style(Role::Timestamp)));
    }
    if show_notice {
        spans.push(Span::styled(NOTICE, theme.style(Role::ReplyQuote)));
    }
    let hits = if message.sender_id.is_some() && hit_w > 0 {
        vec![(0, hit_w, HitId::Sender(i))]
    } else {
        Vec::new()
    };
    Row {
        hits,
        // The buttons go with what the message says, not with who said it.
        free: Free::Nowhere,
        ..Row::plain(Line::from(spans), Some(i))
    }
}

/// The time, with the date of a message from an earlier day where it fits into `room` columns; the
/// date goes first where the row is narrow, then the time.
fn stamp(message: &Message, room: usize, lay: &Lay) -> Option<String> {
    let fits = |stamp: &str| width(stamp) <= room;
    let date = lay
        .dates
        .zip(message.date)
        .and_then(|(dates, date)| dates.beside_time(date));
    // A message without a time (none that the worker makes) gets its date
    // alone, and with neither no gap after the name.
    date.map(|date| match message.time.as_str() {
        "" => date,
        time => format!("{time} - {date}"),
    })
    .filter(|stamp| fits(stamp))
    .or_else(|| fits(&message.time).then(|| message.time.clone()))
    .filter(|stamp| !stamp.is_empty())
}

#[cfg(test)]
mod tests;
