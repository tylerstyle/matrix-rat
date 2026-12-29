//! What the terminal's status line begins with, measured, and the row of a connection that has
//! stopped, with its Restart button.

use super::buttons::{right_buttons, right_edge_after_buttons};
use super::items::{WORKER_STOPPED, sync_label, what_waits};
use crate::app::{App, UpdateBanner};
use crate::text::{truncate, width};
use crate::theme::Role;
use crate::ui::hit::HitId;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

pub(super) const RESTART_PILL: &str = " Restart ";

const WORKER_STOPPED_SHORT: &str = "stopped";

pub(super) enum WorkerStoppedLayout {
    WithPrefix,
    FullRow,
}

/// Estimates how many columns the left status prefix (connection dot/text, recording,
/// DND, due reminders, verification notice) uses before a toast.
pub(super) fn prefix_width(app: &App, right: u16) -> usize {
    let cols = prefix_before_verify(app, right);
    let mut verify_spans = vec![Span::raw(" ".repeat(cols))];
    let mut scratch_hits = crate::ui::hit::HitMap::default();
    crate::ui::verify::status_hint(
        what_waits(app),
        &app.theme,
        &mut scratch_hits,
        Rect::new(0, 0, right, 1),
        &mut verify_spans,
    );
    verify_spans.iter().map(|s| width(&s.content)).sum()
}

/// Width of what the status line begins with and never leaves out, each with the gap after
/// it: `sync` (with Restart, where the connection has stopped), `recording` and `DND`.
pub(super) fn prefix_always_said(app: &App) -> usize {
    let (_, _, text) = sync_label(app);
    let mut cols = 3 + width(text) + 2;
    if app.worker_stopped() {
        cols += width(RESTART_PILL) + 2;
    }
    if let Some(recording) = app.recording() {
        cols += width(&format!("● {}  ", crate::audio::clock(recording.elapsed)));
    }
    if app.do_not_disturb {
        cols += width("do not disturb  ");
    }
    cols
}

/// Width of the left prefix before the verification notice ([`prefix_always_said`], then
/// `reminders due`) when constrained to `limit` columns.
pub(super) fn prefix_before_verify(app: &App, limit: u16) -> usize {
    let mut cols = prefix_always_said(app);
    let due = app.reminders_due();
    if due > 0 {
        let long = if due == 1 {
            "1 reminder due".to_owned()
        } else {
            format!("{due} reminders due")
        };
        let short = format!("{due} due");
        if let Some(label) = [long, short]
            .into_iter()
            .find(|l| cols + width(l) + 2 <= usize::from(limit))
        {
            cols += width(&label) + 2;
        }
    }
    if app.banner() == UpdateBanner::None
        && let Some(note) = app.status_note()
    {
        cols += width(note) + 2;
    }
    cols
}

pub(super) fn worker_stopped_layout(app: &App, area_width: u16) -> Option<WorkerStoppedLayout> {
    if !app.worker_stopped()
        || app.toast.is_some()
        || app.banner() != UpdateBanner::None
        || area_width == 0
    {
        return None;
    }
    let buttons = right_buttons(app);
    let right = right_edge_after_buttons(area_width, &buttons);
    let needed = 3 + width(WORKER_STOPPED) + 2 + width(RESTART_PILL);
    if needed <= usize::from(right) {
        return None;
    }
    if needed <= usize::from(area_width) {
        return Some(WorkerStoppedLayout::WithPrefix);
    }
    Some(WorkerStoppedLayout::FullRow)
}

pub(super) fn render_full_row_worker_stopped(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = &app.theme;
    let error = theme.style(Role::Error);
    let full = usize::from(area.width);
    let pill_w = width(RESTART_PILL);
    let row_rect = Rect::new(area.x, area.y, area.width, 1);
    let label = if 3 + width(WORKER_STOPPED) + 2 + pill_w <= full {
        format!(" ✕ {WORKER_STOPPED}  ")
    } else if 3 + width(WORKER_STOPPED_SHORT) + 2 + pill_w <= full {
        format!(" ✕ {WORKER_STOPPED_SHORT}  ")
    } else if 3 + width(WORKER_STOPPED_SHORT) + 1 + pill_w <= full {
        format!(" ✕ {WORKER_STOPPED_SHORT} ")
    } else if full > pill_w + 4 {
        format!(" ✕ {} ", truncate(WORKER_STOPPED_SHORT, full - pill_w - 4))
    } else {
        String::new()
    };
    let mut spans = Vec::new();
    let used = width(&label) as u16;
    if !label.is_empty() {
        spans.push(Span::styled(label, error));
    }
    let pill_x = area.x + used;
    let pill_w_u16 = pill_w as u16;
    if pill_x + pill_w_u16 <= area.right() {
        let pill_style = theme
            .style(Role::Pill)
            .add_modifier(ratatui::style::Modifier::BOLD);
        spans.push(Span::styled(RESTART_PILL, pill_style));
        app.hits.add(
            Rect::new(pill_x, area.y, pill_w_u16, 1),
            HitId::WorkerRestart,
        );
    } else if spans.is_empty() {
        spans.push(Span::styled(truncate("✕", full), error));
    }
    crate::ui::draw_line(frame.buffer_mut(), row_rect, &Line::from(spans));
}

#[cfg(test)]
mod tests;
