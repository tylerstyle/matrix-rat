//! What the status line has to say where it does not fit on one row, not even without the
//! buttons: it is wrapped onto a second one.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::buttons::{right_buttons, right_edge_after_buttons};
use super::fit::{GAP, Piece};
use super::items::waiting;
use super::row::Row;
use super::terminal::{prefix_always_said, prefix_before_verify};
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
        whole &= !parts.last().is_some_and(|part| part.ends_with('…'));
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

/// Layout for a status-line notice (verification/encryption alert, recording, DND, due
/// reminder) that would be cut off by the right-side buttons.
pub(super) enum FullWidthNotice {
    /// Right-side buttons give way so the left status prefix and notice fit uncut on one row.
    WithPrefix,
    /// Prefix also gives way so the notice gets the full status width and wraps up to two rows;
    /// below the row of a stopped connection, it gets one.
    Wrapped {
        mark: Option<(&'static str, Role)>,
        text_role: Role,
        lines: Vec<String>,
        hit: Option<HitId>,
    },
}

/// Returns `Some(FullWidthNotice)` when a status-line notice (verification/encryption
/// hint, recording, DND, due reminder, or browser page note) would be cut off by the
/// right-side buttons, following the same rule as [`full_width_toast`]: buttons give way
/// first, then the sync prefix too with wrapping up to two rows if it still does not fit
/// on one. A stopped connection and its Restart do not give way: they keep the first row,
/// and what does not fit beside them gets the one below it, if there is one.
pub(super) fn full_width_notice(
    app: &App,
    area_width: u16,
    max_rows: u16,
) -> Option<FullWidthNotice> {
    if app.toast.is_some() || area_width == 0 {
        return None;
    }
    let buttons = right_buttons(app);
    let right = right_edge_after_buttons(area_width, &buttons);
    let full = usize::from(area_width);
    let inner_w = full.saturating_sub(usize::from(full >= 3) * 2).max(1);
    let rows = max_rows.saturating_sub(u16::from(app.worker_stopped()));

    if let Some(notice) = waiting(app) {
        let needed_with_buttons = prefix_before_verify(app, right) + notice.short_width();
        if needed_with_buttons <= usize::from(right) {
            return None;
        }
        let needed_full = prefix_before_verify(app, area_width) + notice.short_width();
        if needed_full <= full || rows == 0 {
            return Some(FullWidthNotice::WithPrefix);
        }
        let full_text = format!("{} {}", notice.mark, notice.short);
        let lines = wrap_two_lines(&full_text, inner_w, rows);
        return Some(FullWidthNotice::Wrapped {
            mark: Some((notice.mark, notice.mark_role)),
            text_role: Role::StatusKey,
            lines,
            hit: Some(HitId::Do(notice.action)),
        });
    }

    let due = app.reminders_due();
    let has_other =
        app.recording().is_some() || app.do_not_disturb || due > 0 || app.status_note().is_some();
    if !has_other {
        return None;
    }
    let mut min_cols = prefix_always_said(app);
    if due > 0 {
        min_cols += width(&format!("{due} due")) + 2;
    }
    if let Some(note) = app.status_note() {
        min_cols += width(note) + 2;
    }
    // The gap after the last of them may go, but a reminder is only drawn with its own.
    let gap = if due > 0 && app.status_note().is_none() {
        0
    } else {
        2
    };
    let min_end = min_cols.saturating_sub(gap);
    if min_end <= usize::from(right) {
        return None;
    }
    if min_end <= full || rows == 0 {
        return Some(FullWidthNotice::WithPrefix);
    }
    let mut parts = Vec::new();
    if let Some(recording) = app.recording() {
        parts.push(format!("● {}", crate::audio::clock(recording.elapsed)));
    }
    if app.do_not_disturb {
        parts.push("do not disturb".to_owned());
    }
    if due > 0 {
        parts.push(if due == 1 {
            "1 reminder due".to_owned()
        } else {
            format!("{due} reminders due")
        });
    }
    if let Some(note) = app.status_note() {
        parts.push(note.to_owned());
    }
    let lines = wrap_two_lines(&parts.join("  "), inner_w, rows);
    Some(FullWidthNotice::Wrapped {
        mark: None,
        text_role: Role::Banner,
        lines,
        hit: (due > 0).then_some(HitId::ReminderDue),
    })
}

pub(super) fn render_wrapped_notice(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    mark: Option<(&'static str, Role)>,
    text_role: Role,
    lines: &[String],
    hit: Option<HitId>,
) {
    let theme = &app.theme;
    let status = theme.style(Role::Status);
    let pad = area.width >= 3;
    let text_style = theme.style(text_role);
    for (idx, line) in lines.iter().enumerate() {
        let y = area.y + idx as u16;
        if y >= area.bottom() {
            break;
        }
        let row_rect = Rect::new(area.x, y, area.width, 1);
        let mut spans = Vec::new();
        let start_x = if pad {
            spans.push(Span::styled(" ", status));
            area.x + 1
        } else {
            area.x
        };
        let line_w = width(line) as u16;
        if idx == 0
            && let Some((mark_str, mark_role)) = mark
            && let Some(rest) = line.strip_prefix(mark_str)
        {
            spans.push(Span::styled(mark_str.to_owned(), theme.style(mark_role)));
            if !rest.is_empty() {
                spans.push(Span::styled(rest.to_owned(), text_style));
            }
        } else if !line.is_empty() {
            spans.push(Span::styled(line.clone(), text_style));
        }
        crate::ui::draw_line(frame.buffer_mut(), row_rect, &Line::from(spans));
        if let Some(hit_id) = hit
            && line_w > 0
        {
            let hit_w = line_w.min(area.right().saturating_sub(start_x));
            if hit_w > 0 {
                app.hits.add(Rect::new(start_x, y, hit_w, 1), hit_id);
            }
        }
    }
}
