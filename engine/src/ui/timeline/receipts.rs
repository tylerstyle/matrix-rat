//! Read markers: who has read up to a message, said quietly at the right end of the
//! message's last row.
//!
//! They sit in the free space of a row that is there anyway, so a receipt that moves
//! from one message to the next (which they do all the time) changes no row count
//! and nothing on screen jumps. Where there is little room the marker shrinks
//! (fewer initials, then just the tick), and on a row that is full to the last
//! columns the end of the text gives way to it. No row is ever added.
//!
//! What a row has at its right end already, a code block's "copy", stays there and
//! whole: the marker goes before it, as if the row ended there. Only where not even
//! the smallest marker fits before it does it give way to the marker. Nothing that
//! can be clicked lies under a marker.

use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::row::{Free, INDENT, Row};
use crate::images::EMOTE_CELLS;
use crate::model::{ReadBy, fit_name};
use crate::text::{line_width, width};
use crate::theme::{Role, Theme};
use crate::ui::sidebar::initial;

/// Columns kept free between a message's text and its marker.
const GAP: usize = 2;
/// Narrowest view in which the end of a full row gives way to a marker.
const CUT_MIN: usize = 12;
/// Initials shown at most; the rest is counted.
const TILES: usize = 3;
/// Longest name spelled out, in columns.
const NAME: usize = 16;

/// Adds the read markers of `room`'s messages to their rows.
///
/// No row is ever added: how many rows a message takes does not depend on who has
/// read it, so nothing moves when receipts do. Where the last row is full to the
/// last columns, its end gives way to the smallest marker ("… ✓") for as long as
/// a receipt sits there.
#[cfg(test)]
pub(super) fn add(
    mut rows: Vec<Row>,
    room: &crate::model::Room,
    max_width: usize,
    theme: &Theme,
) -> Vec<Row> {
    let direct = room.kind == crate::model::RoomKind::Person;
    for at in 0..rows.len() {
        let source = rows[at].source;
        if rows.get(at + 1).is_some_and(|next| next.source == source) {
            continue;
        }
        if let Some(message) = room.messages.get(source) {
            mark(&mut rows[at], &message.read_by, direct, max_width, theme);
        }
    }
    rows
}

/// Adds the read marker of a message (those who read up to it: `read_by`) to `row`,
/// its last row. `direct`: in a chat with one person.
pub(super) fn mark(row: &mut Row, read_by: &ReadBy, direct: bool, max_width: usize, theme: &Theme) {
    if read_by.is_empty() {
        return;
    }
    // What the row says, and where the marker has to end: before what is aligned to
    // the row's end, if anything is, and the gap to it.
    let (text, end) = match row.free {
        Free::Before { text, at } => (usize::from(text), usize::from(at).saturating_sub(GAP)),
        Free::End | Free::Nowhere => (line_width(&row.line), max_width),
    };
    // A picture is painted over its rows: its width counts as taken.
    let taken = match row.image {
        Some(image) => text.max(INDENT.len() + image.cols as usize),
        None => text,
    };
    let free = end.saturating_sub(taken + GAP);
    let fits = marker(read_by, direct, theme, free);
    let cuts = row.image.is_none() && row.big.is_none() && end >= CUT_MIN;
    if fits.is_none()
        && !cuts
        && let Free::Before { at, .. } = row.free
    {
        // Too narrow for a marker before what is aligned to the row's end: that
        // ("copy", which the menu has too) gives way, and the marker goes on the row
        // as on any other.
        take_aligned(row);
        row.hits.retain(|(from, ..)| *from < at);
        row.free = Free::End;
        return mark(row, read_by, direct, max_width, theme);
    }
    let (said, at) = if let Some(spans) = fits {
        let marker_width: usize = spans.iter().map(|span| width(&span.content)).sum();
        let aligned = take_aligned(row);
        let at = end - marker_width;
        row.line.spans.push(Span::raw(" ".repeat(at - text)));
        row.line.spans.extend(spans);
        put_back(row, end, aligned);
        // A voice or audio message that plays keeps it (see `draw`).
        if let Some(part) = &mut row.audio {
            part.marker = marker_width as u16;
        }
        (text, at)
    } else if cuts {
        // "… ✓" over the end of the text. (Nothing can be written over a
        // picture or a big emoji; who read that is in the menu.)
        let aligned = take_aligned(row);
        let at = end - 3;
        // A picture of two cells that the marker would split is not drawn, and its
        // cells go too: no half of a box is left before the "…".
        let from = row
            .emotes
            .iter()
            .map(|spot| usize::from(spot.col))
            .find(|col| *col < at && col + usize::from(EMOTE_CELLS.0) > at)
            .unwrap_or(at);
        cut(&mut row.line, from);
        let said = line_width(&row.line);
        // An emoji's picture cut into is not drawn over the marker, and what could be
        // clicked there (a link, the thread line) ends before it.
        row.emotes
            .retain(|spot| usize::from(spot.col) + usize::from(EMOTE_CELLS.0) <= said);
        row.hits.retain_mut(|(from, to, _)| {
            // (What is aligned after the marker keeps its own.)
            if usize::from(*from) < end {
                *to = (*to).min(said as u16);
            }
            from < to
        });
        let muted = Style {
            fg: theme.style(Role::Muted).fg,
            ..Style::new()
        };
        let pad = at - said;
        row.line
            .spans
            .push(Span::styled(format!("…{} ✓", " ".repeat(pad)), muted));
        put_back(row, end, aligned);
        // Of that, a voice or audio message that plays keeps the tick: what was cut
        // is not shown meanwhile.
        if let Some(part) = &mut row.audio {
            part.marker = 2;
        }
        // The marker begins at the "…".
        (said, said)
    } else {
        return;
    };
    // The buttons of the message stay clear of the marker (see `notes`).
    if row.free != Free::Nowhere {
        row.free = Free::Before {
            text: said as u16,
            at: at as u16,
        };
    }
}

/// Takes what is aligned to the right end of `row` (a code block's "copy") off it,
/// with the blanks before it: the row then holds what it says, and the spans taken off
/// are given back with the column they start at.
fn take_aligned(row: &mut Row) -> Option<(usize, Vec<Span<'static>>)> {
    let Free::Before { text, at } = row.free else {
        return None;
    };
    let aligned = split_off(&mut row.line, usize::from(at));
    split_off(&mut row.line, usize::from(text));
    Some((usize::from(at), aligned))
}

/// Puts what [`take_aligned`] took back where it was, after the marker that ends at
/// column `end`.
fn put_back(row: &mut Row, end: usize, aligned: Option<(usize, Vec<Span<'static>>)>) {
    if let Some((at, spans)) = aligned {
        row.line.spans.push(Span::raw(" ".repeat(at - end)));
        row.line.spans.extend(spans);
    }
}

/// Takes the spans of `line` from column `column` on off it; the column is where one
/// of them starts.
fn split_off(line: &mut Line<'static>, column: usize) -> Vec<Span<'static>> {
    let mut start = 0;
    let at = line
        .spans
        .iter()
        .position(|span| {
            let here = start;
            start += width(&span.content);
            here >= column
        })
        .unwrap_or(line.spans.len());
    line.spans.split_off(at)
}

/// Shortens `line` to at most `columns` columns, cutting between characters.
fn cut(line: &mut Line<'static>, columns: usize) {
    use unicode_segmentation::UnicodeSegmentation;
    let mut left = columns;
    let mut keep = 0;
    for span in &mut line.spans {
        let span_width = width(&span.content);
        if span_width <= left {
            left -= span_width;
            keep += 1;
            continue;
        }
        let mut text = String::new();
        for grapheme in span.content.graphemes(true) {
            if width(grapheme) > left {
                break;
            }
            left -= width(grapheme);
            text.push_str(grapheme);
        }
        span.content = text.into();
        keep += 1;
        break;
    }
    line.spans.truncate(keep);
}

/// The marker in the widest form that fits into `room` columns, if any does.
///
/// With one other person: "✓ read". In a room: "✓ " and the readers' initials in
/// their colours (the same tiles' letters as in the room list), "+N" for those not
/// shown; a single reader is named where there is room.
fn marker(
    read_by: &ReadBy,
    direct: bool,
    theme: &Theme,
    room: usize,
) -> Option<Vec<Span<'static>>> {
    if read_by.is_empty() {
        return None;
    }
    let muted = Style {
        fg: theme.style(Role::Muted).fg,
        ..Style::new()
    };
    let tick = || Span::styled("✓", muted);
    let mut forms: Vec<Vec<Span<'static>>> = Vec::new();
    if direct && read_by.total == 1 {
        forms.push(vec![Span::styled("✓ read", muted)]);
    } else {
        if read_by.total == 1
            && let Some(reader) = read_by.readers.first()
        {
            // With the user ID where someone else goes by the same name, which is kept
            // whole (only the name is held to `NAME`); in the colour of the ID, as the
            // reader's tile is.
            let shown = reader.shown_name();
            let id_width = width(&shown).saturating_sub(width(&reader.name));
            let name = fit_name(&shown, NAME + id_width);
            forms.push(vec![
                Span::styled("✓ ", muted),
                Span::styled(name, Style::new().fg(theme.user_color(reader.key()))),
            ]);
        }
        for shown in (1..=TILES.min(read_by.readers.len())).rev() {
            let mut spans = vec![tick()];
            for reader in &read_by.readers[..shown] {
                spans.push(Span::raw(" "));
                let tile = initial(&reader.name);
                spans.push(Span::styled(
                    tile.trim_end().to_owned(),
                    Style::new().fg(theme.user_color(reader.key())),
                ));
            }
            let more = read_by.total as usize - shown;
            if more > 0 {
                spans.push(Span::styled(format!(" +{more}"), muted));
            }
            forms.push(spans);
        }
        forms.push(vec![Span::styled(format!("✓ {}", read_by.total), muted)]);
    }
    forms.push(vec![tick()]);
    forms
        .into_iter()
        .find(|spans| spans.iter().map(|span| width(&span.content)).sum::<usize>() <= room)
}

#[cfg(test)]
mod tests;
