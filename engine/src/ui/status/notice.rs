//! What the status line has to say where it does not fit on one row, not even without the
//! buttons: it is wrapped onto a second one.

use ratatui::Frame;
use ratatui::layout::Rect;

use super::fit::{GAP, Piece};
use super::items::Item;
use super::row::Row;
use crate::app::App;
use crate::text::{truncate, width, wrap};
use crate::theme::Role;
use crate::ui::hit::HitId;
use crate::ui::verify::StatusNotice;

/// Exact column span of one clickable item inside a wrapped status-bar notice.
struct WrappedHit {
    line: usize,
    col: u16,
    width: u16,
    id: HitId,
}

/// A notice on one or two rows of its own.
pub(super) struct Wrapped {
    /// What the first row begins with, in a colour of its own.
    mark: Option<(&'static str, Role)>,
    text_role: Role,
    pub(super) lines: Vec<String>,
    hits: Vec<WrappedHit>,
}

/// The columns for words on a row of `full` columns: one stays blank at each end.
pub(super) fn inner_width(full: usize) -> usize {
    full.saturating_sub(usize::from(full >= 3) * 2).max(1)
}

/// Wraps `text` into at most `max_rows` (1 or 2) lines fitting inside `inner_w`, and says
/// whether all of it is there.
pub(super) fn wrap_two_lines(text: &str, inner_w: usize, max_rows: u16) -> (Vec<String>, bool) {
    if max_rows <= 1 {
        return (vec![truncate(text, inner_w)], width(text) <= inner_w);
    }
    let mut lines = wrap(text, inner_w);
    if lines.len() <= 1 {
        return (lines, true);
    }
    let rest = lines.split_off(1).join(" ");
    lines.push(truncate(&rest, inner_w));
    (lines, width(&rest) <= inner_w)
}

/// What waits for an answer, alone: it comes before all else there is to say, and a click on
/// any of its words opens it.
pub(super) fn wrap_waiting(notice: StatusNotice, line_width: u16, max_rows: u16) -> Wrapped {
    let text = format!("{} {}", notice.mark, notice.short);
    let (lines, _) = wrap_two_lines(&text, inner_width(usize::from(line_width)), max_rows);
    let hits = lines
        .iter()
        .enumerate()
        .map(|(line, words)| WrappedHit {
            line,
            col: 0,
            width: width(words) as u16,
            id: HitId::Do(notice.action),
        })
        .collect();
    Wrapped {
        mark: Some((notice.mark, notice.mark_role)),
        text_role: Role::StatusKey,
        lines,
        hits,
    }
}

/// Puts `items` onto at most `max_rows` rows, said shorter from the last on until nothing is
/// cut.
pub(super) fn wrap_items(items: Vec<Item>, line_width: u16, max_rows: u16) -> Wrapped {
    let mut pieces: Vec<Piece> = items.iter().cloned().map(Piece::long).collect();
    let (mut wrapped, mut whole) = wrap_pieces(&pieces, line_width, max_rows);
    for (at, item) in items.into_iter().enumerate().rev() {
        if whole {
            break;
        }
        pieces[at] = Piece::short(item);
        (wrapped, whole) = wrap_pieces(&pieces, line_width, max_rows);
    }
    wrapped
}

/// Puts `pieces` onto at most `max_rows` (1 or 2) rows, each whole where a row has room for
/// it, and says whether all of them are there in full.
///
/// One that is wider than a row is cut, so that the next has the second row. Only the last one
/// goes on there itself: alone, or where all of it is there then. A click on one of them never
/// counts for the one beside it, nor for words that do nothing, as "offline".
pub(super) fn wrap_pieces(pieces: &[Piece], line_width: u16, max_rows: u16) -> (Wrapped, bool) {
    let room = inner_width(usize::from(line_width));
    let max_lines = usize::from(max_rows.clamp(1, 2));
    let mut wrapped = Wrapped {
        mark: None,
        text_role: Role::Banner,
        lines: vec![String::new()],
        hits: Vec::new(),
    };
    let mut whole = true;
    let last = pieces.iter().rposition(|piece| piece.width() > 0);
    for (at, piece) in pieces.iter().enumerate() {
        let mut text: String = piece.segs.iter().map(|(text, _)| text.as_str()).collect();
        if width(&text) > room {
            // The last column of a button is not what is missing.
            text.truncate(text.trim_end().len());
        }
        let needed = width(&text);
        if needed == 0 {
            continue;
        }
        let before = wrapped.before_next();
        let mut left = room.saturating_sub(width(&before));
        if needed > left && wrapped.lines.len() < max_lines {
            if last == Some(at) && needed > room {
                let (rows, all) = wrap_two_lines(&format!("{before}{text}"), room, 2);
                if let [here, there] = rows.as_slice()
                    && let Some(here) = here.strip_prefix(before.as_str())
                    && (all || before.is_empty())
                {
                    wrapped.write(here, piece.hit);
                    wrapped.lines.push(String::new());
                    wrapped.write(there, piece.hit);
                    whole &= all;
                    continue;
                }
            }
            if !before.is_empty() {
                wrapped.lines.push(String::new());
                left = room;
            }
        }
        whole &= needed <= left;
        // Beside others, a piece is not cut down to a letter or two.
        if needed <= left || left >= 3 || wrapped.before_next().is_empty() {
            wrapped.write(&truncate(&text, left), piece.hit);
        }
    }
    (wrapped, whole)
}

impl Wrapped {
    /// The last row as far as the next words: what is on it, and a gap.
    fn before_next(&self) -> String {
        match self.lines.last() {
            Some(line) if !line.is_empty() => format!("{line}{}", " ".repeat(GAP)),
            _ => String::new(),
        }
    }

    /// Writes `words` after what is on the last row.
    fn write(&mut self, words: &str, hit: Option<HitId>) {
        let before = self.before_next();
        let line = self.lines.len() - 1;
        if let Some(id) = hit {
            self.hits.push(WrappedHit {
                line,
                col: width(&before) as u16,
                width: width(words) as u16,
                id,
            });
        }
        self.lines[line] = before + words;
    }
}

pub(super) fn draw_wrapped(frame: &mut Frame, app: &mut App, area: Rect, notice: &Wrapped) {
    let pad = u16::from(area.width >= 3);
    for (idx, (line, y)) in notice.lines.iter().zip(area.y..area.bottom()).enumerate() {
        let mut row = Row::new(&app.theme, Rect { y, ..area });
        row.gap(usize::from(pad));
        let marked = notice
            .mark
            .filter(|_| idx == 0)
            .and_then(|(mark, role)| Some((mark, role, line.strip_prefix(mark)?)));
        if let Some((mark, role, rest)) = marked {
            row.write(mark, role);
            row.write(rest, notice.text_role);
        } else {
            row.write(line.as_str(), notice.text_role);
        }
        row.draw(frame);
        for hit in notice.hits.iter().filter(|hit| hit.line == idx) {
            let at = Rect::new(area.x + pad + hit.col, y, hit.width, 1);
            app.hits.add(at.intersection(area), hit.id);
        }
    }
}

#[cfg(test)]
mod tests;
