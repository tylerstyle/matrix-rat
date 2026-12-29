//! What the status line has to say when it does not fit beside the buttons: first they give
//! way, then it is wrapped onto a second row.

use super::buttons::{
    monitor_buttons, monitor_right_edge, right_buttons, right_edge_after_buttons,
};
use super::items::{ActivityItem, browser_monitor_items, segs_width, show_crash_pill, what_waits};
use super::terminal::{prefix_always_said, prefix_before_verify};
use crate::app::{App, UpdateBanner};
use crate::text::{truncate, width, wrap};
use crate::theme::Role;
use crate::ui::hit::HitId;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

/// Exact column span of one clickable item inside a wrapped status-bar notice.
pub(super) struct WrappedHit {
    line: usize,
    col: u16,
    width: u16,
    id: HitId,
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
        item_hits: Vec<WrappedHit>,
    },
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
    if app.toast.is_some() || app.banner() != UpdateBanner::None || area_width == 0 {
        return None;
    }
    let buttons = right_buttons(app);
    let right = right_edge_after_buttons(area_width, &buttons);
    let full = usize::from(area_width);
    let inner_w = full.saturating_sub(usize::from(full >= 3) * 2).max(1);
    let rows = max_rows.saturating_sub(u16::from(app.worker_stopped()));

    if let Some(notice) = what_waits(app) {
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
            item_hits: Vec::new(),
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
        item_hits: Vec::new(),
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_wrapped_notice(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    mark: Option<(&'static str, Role)>,
    text_role: Role,
    lines: &[String],
    hit: Option<HitId>,
    item_hits: &[WrappedHit],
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
        for item in item_hits.iter().filter(|h| h.line == idx) {
            let item_x = start_x.saturating_add(item.col);
            let item_w = item.width.min(area.right().saturating_sub(item_x));
            if item_w > 0 {
                app.hits.add(Rect::new(item_x, y, item_w, 1), item.id);
            }
        }
    }
}

/// Wraps browser activity items onto up to `max_rows` (at most 2) lines while recording
/// the exact column span of each clickable item (N5), so non-clickable items like
/// `"offline"` or `"DND"` never inherit a sibling item's click hit.
fn wrap_items_two_lines(
    items: &[ActivityItem],
    inner_w: usize,
    max_rows: u16,
) -> (Vec<String>, Vec<WrappedHit>) {
    let max_lines = usize::from(max_rows.clamp(1, 2));
    let mut lines: Vec<String> = vec![String::new()];
    let mut hits: Vec<WrappedHit> = Vec::new();

    for item in items {
        let text: String = item.short.iter().map(|(s, _)| s.as_str()).collect();
        let text_w = width(&text);
        if text_w == 0 {
            continue;
        }
        let mut line_idx = lines.len() - 1;
        let cur_w = width(&lines[line_idx]);
        let gap = if cur_w == 0 { 0 } else { 2 };

        if cur_w + gap + text_w <= inner_w {
            if gap > 0 {
                lines[line_idx].push_str("  ");
            }
            let col = (cur_w + gap) as u16;
            lines[line_idx].push_str(&text);
            if let Some(id) = item.hit {
                hits.push(WrappedHit {
                    line: line_idx,
                    col,
                    width: text_w as u16,
                    id,
                });
            }
            continue;
        }

        if cur_w > 0 && lines.len() < max_lines {
            lines.push(String::new());
            line_idx = lines.len() - 1;
            let fitted = if text_w <= inner_w {
                text
            } else {
                truncate(&text, inner_w)
            };
            let fitted_w = width(&fitted);
            lines[line_idx].push_str(&fitted);
            if let Some(id) = item.hit
                && fitted_w > 0
            {
                hits.push(WrappedHit {
                    line: line_idx,
                    col: 0,
                    width: fitted_w as u16,
                    id,
                });
            }
            continue;
        }

        // Last available line: place truncated if it starts the line or enough room remains.
        if cur_w == 0 {
            let fitted = truncate(&text, inner_w);
            let fitted_w = width(&fitted);
            lines[line_idx].push_str(&fitted);
            if let Some(id) = item.hit
                && fitted_w > 0
            {
                hits.push(WrappedHit {
                    line: line_idx,
                    col: 0,
                    width: fitted_w as u16,
                    id,
                });
            }
        } else if cur_w + 2 < inner_w {
            let avail = inner_w - (cur_w + 2);
            if avail >= 3 {
                lines[line_idx].push_str("  ");
                let col = (cur_w + 2) as u16;
                let fitted = truncate(&text, avail);
                let fitted_w = width(&fitted);
                lines[line_idx].push_str(&fitted);
                if let Some(id) = item.hit
                    && fitted_w > 0
                {
                    hits.push(WrappedHit {
                        line: line_idx,
                        col,
                        width: fitted_w as u16,
                        id,
                    });
                }
            }
        }
    }

    (lines, hits)
}

pub(super) fn monitor_notice_layout(
    app: &App,
    area_width: u16,
    max_rows: u16,
) -> Option<FullWidthNotice> {
    if app.toast.is_some() || app.banner() != UpdateBanner::None || area_width == 0 {
        return None;
    }
    let has_notice =
        app.status_note().is_some() || show_crash_pill(app) || what_waits(app).is_some();
    if !has_notice {
        return None;
    }
    let buttons = monitor_buttons(app);
    let right = monitor_right_edge(area_width, &buttons);
    let avail_right = usize::from(right).saturating_sub(1);
    let items = browser_monitor_items(app);
    let short_total: usize = items.iter().map(|it| segs_width(&it.short)).sum::<usize>()
        + items.len().saturating_sub(1) * 2;
    if short_total <= avail_right {
        return None;
    }
    let full = usize::from(area_width);
    let avail_full = full.saturating_sub(1);
    if short_total <= avail_full {
        return Some(FullWidthNotice::WithPrefix);
    }
    let inner_w = full.saturating_sub(usize::from(full >= 3) * 2).max(1);
    if let Some(notice) = what_waits(app) {
        let full_text = format!("{} {}", notice.mark, notice.short);
        return Some(FullWidthNotice::Wrapped {
            mark: Some((notice.mark, notice.mark_role)),
            text_role: Role::StatusKey,
            lines: wrap_two_lines(&full_text, inner_w, max_rows),
            hit: Some(HitId::Do(notice.action)),
            item_hits: Vec::new(),
        });
    }
    let (lines, item_hits) = wrap_items_two_lines(&items, inner_w, max_rows);
    Some(FullWidthNotice::Wrapped {
        mark: None,
        text_role: Role::Banner,
        lines,
        hit: None,
        item_hits,
    })
}
