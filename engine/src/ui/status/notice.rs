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

/// Wraps `text` into at most `max_rows` (1 or 2) lines fitting inside `inner_w`.
pub(super) fn wrap_two_lines(text: &str, inner_w: usize, max_rows: u16) -> Vec<String> {
    let max_lines = usize::from(max_rows.clamp(1, 2));
    if max_lines == 1 {
        return vec![truncate(text, inner_w)];
    }
    let wrapped = wrap(text, inner_w);
    if wrapped.len() <= 1 {
        return vec![wrapped.into_iter().next().unwrap_or_default()];
    }
    let line0 = wrapped[0].clone();
    let rest = wrapped[1..].join(" ");
    let line1 = truncate(&rest, inner_w);
    vec![line0, line1]
}

/// What waits for an answer, alone: it comes before all else there is to say, and a click on
/// any of its words opens it.
pub(super) fn wrap_waiting(notice: StatusNotice, line_width: u16, max_rows: u16) -> Wrapped {
    let text = format!("{} {}", notice.mark, notice.short);
    let lines = wrap_two_lines(&text, inner_width(usize::from(line_width)), max_rows);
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

/// Puts `items` onto at most `max_rows` rows, in their long words where nothing is cut then.
pub(super) fn wrap_items(items: Vec<Item>, line_width: u16, max_rows: u16) -> Wrapped {
    let short: Vec<Piece> = items.iter().cloned().map(Piece::short).collect();
    let long: Vec<Piece> = items.into_iter().map(Piece::long).collect();
    match wrap_pieces(&long, line_width, max_rows) {
        (wrapped, true) => wrapped,
        (_, false) => wrap_pieces(&short, line_width, max_rows).0,
    }
}

/// Puts `pieces` onto at most `max_rows` (1 or 2) rows, each whole where a row has room for
/// it, and says whether all of them are there in full. A click on one of them never counts
/// for the one beside it, nor for words that do nothing, as "offline".
pub(super) fn wrap_pieces(pieces: &[Piece], line_width: u16, max_rows: u16) -> (Wrapped, bool) {
    let room = inner_width(usize::from(line_width));
    let max_lines = usize::from(max_rows.clamp(1, 2));
    let mut lines = vec![String::new()];
    let mut hits = Vec::new();
    let mut whole = true;
    for piece in pieces {
        let text: String = piece.segs.iter().map(|(text, _)| text.as_str()).collect();
        let needed = width(&text);
        if needed == 0 {
            continue;
        }
        let column = |lines: &[String]| match lines.last().map_or(0, |line| width(line)) {
            0 => 0,
            words => words + GAP,
        };
        if column(&lines) > 0 && column(&lines) + needed > room && lines.len() < max_lines {
            lines.push(String::new());
        }
        let mut col = column(&lines);
        let left = room.saturating_sub(col);
        // Beside others, a piece is not cut down to a letter or two.
        if needed > left && col > 0 && left < 3 {
            whole = false;
            continue;
        }
        // Only one that begins a row goes on in the next.
        let rows = if col == 0 {
            max_lines + 1 - lines.len()
        } else {
            1
        };
        let parts = wrap_two_lines(&text, left, rows as u16);
        // Wrapped, it is without the blank where the rows part.
        whole &= letters(&parts.concat()) == letters(&text);
        for (at, words) in parts.into_iter().enumerate() {
            if at > 0 {
                lines.push(String::new());
                col = 0;
            }
            let line = lines.len() - 1;
            if col > 0 {
                lines[line].push_str(&" ".repeat(GAP));
            }
            if let Some(id) = piece.hit {
                hits.push(WrappedHit {
                    line,
                    col: col as u16,
                    width: width(&words) as u16,
                    id,
                });
            }
            lines[line].push_str(&words);
        }
    }
    let wrapped = Wrapped {
        mark: None,
        text_role: Role::Banner,
        lines,
        hits,
    };
    (wrapped, whole)
}

/// `text` without its blanks.
fn letters(text: &str) -> String {
    text.split_whitespace().collect()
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
