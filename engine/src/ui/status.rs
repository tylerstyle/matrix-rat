mod browser;
mod buttons;
mod fit;
mod hints;
mod items;
mod notice;
mod row;
mod terminal;
mod toast;
mod update;

use super::hit::{Button, HitId};
use crate::action::Action;
use crate::app::App;
use crate::text::width;
use crate::theme::Role;
use buttons::{button_width, draw_button, right_buttons};
#[cfg(test)]
pub(crate) use hints::timeline_open_hint;
use hints::{Hint, hints};
pub(crate) use items::sync_status_label;
use items::{CRASH_NOTICE_SHORT, crash_notice_long, show_crash_pill, sync_label, waiting};
use notice::{FullWidthNotice, full_width_notice, render_wrapped_notice};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use terminal::{
    RESTART_PILL, WorkerStoppedLayout, render_full_row_worker_stopped, worker_stopped_layout,
};
use toast::{full_width_toast, render_full_width_toast};

const VIEW_PILL: &str = " View ";

/// How many rows the status bar needs at `(area_width, area_height)`: normally `1`, or `2`
/// on desktop/terminal when a toast or status-line notice does not fit on one full row and
/// wraps to a second row. On the phone layout (`app.key_bar`) the status line never grows,
/// keeping the composer and Send thumb target stationary (overflowing toasts truncate with
/// `…` and show the full text in a small popup when tapped).
pub fn height(app: &App, area_width: u16, area_height: u16) -> u16 {
    if app.key_bar || area_height < 5 || area_width == 0 {
        return 1;
    }
    if app.platform.is_browser() {
        return browser::layout(app, area_width, 2).rows().clamp(1, 2) as u16;
    }
    if let Some(layout) = full_width_toast(app, area_width, 2) {
        return u16::try_from(layout.lines.len()).unwrap_or(1).clamp(1, 2);
    }
    match full_width_notice(app, area_width, 2) {
        Some(FullWidthNotice::Wrapped { lines, .. }) => {
            let rows = lines.len() + usize::from(app.worker_stopped());
            u16::try_from(rows).unwrap_or(1).clamp(1, 2)
        }
        Some(FullWidthNotice::WithPrefix) | None => 1,
    }
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    if app.platform.is_browser() {
        app.toast_truncated = false;
        browser::draw(frame, app, area);
        return;
    }

    if let Some(layout) = full_width_toast(app, area.width, area.height) {
        render_full_width_toast(frame, app, area, layout);
        return;
    }
    if app.toast.is_some() {
        app.toast_truncated = false;
    }
    let theme = &app.theme;
    let status = theme.style(Role::Status);
    let key = theme.style(Role::StatusKey);

    let notice_layout = full_width_notice(app, area.width, area.height);
    if let Some(FullWidthNotice::Wrapped {
        mark,
        text_role,
        lines,
        hit,
    }) = notice_layout
    {
        let mut rows = area;
        if app.worker_stopped() {
            render_full_row_worker_stopped(frame, app, area);
            rows.y += 1;
            rows.height -= 1;
        }
        render_wrapped_notice(frame, app, rows, mark, text_role, &lines, hit);
        return;
    }

    let worker_layout = worker_stopped_layout(app, area.width);
    if matches!(worker_layout, Some(WorkerStoppedLayout::FullRow)) {
        render_full_row_worker_stopped(frame, app, area);
        return;
    }
    let notice_full_row = matches!(notice_layout, Some(FullWidthNotice::WithPrefix))
        || matches!(worker_layout, Some(WorkerStoppedLayout::WithPrefix));

    // Right side: essential clickable buttons. Palette is placed only into leftover slack
    // below so it never crowds toasts, security alerts, or context hints.
    let mut right = area.right();
    if !notice_full_row {
        let buttons = right_buttons(app);
        for (button, label, text) in buttons.iter().rev() {
            let w = button_width(label, text);
            if right < area.x + w + 20 {
                break;
            }
            right -= w;
            draw_button(
                frame,
                &app.theme,
                &mut app.hits,
                Rect::new(right, area.y, w, 1),
                (*button, label, text),
            );
        }
    }

    // Left side: connection state, then a toast, or hints for the focused pane. (An update is
    // only ever offered in the browser.)
    let (dot, dot_role, text) = sync_label(app);
    let text_style = if app.worker_stopped() {
        theme.style(Role::Error)
    } else {
        status
    };
    let mut spans = vec![
        Span::styled(format!(" {dot} "), theme.style(dot_role)),
        Span::styled(format!("{text}  "), text_style),
    ];
    if app.worker_stopped() {
        let pill_x = area.x + spans.iter().map(|s| width(&s.content) as u16).sum::<u16>();
        let pill_w = width(RESTART_PILL) as u16;
        if pill_x + pill_w <= right {
            let pill_style = theme
                .style(Role::Pill)
                .add_modifier(ratatui::style::Modifier::BOLD);
            spans.push(Span::styled(RESTART_PILL, pill_style));
            app.hits
                .add(Rect::new(pill_x, area.y, pill_w, 1), HitId::WorkerRestart);
            if pill_x + pill_w + 2 <= right {
                spans.push(Span::styled("  ", status));
            }
        }
    }
    // The microphone is open: said here too, whatever covers the composer.
    if let Some(recording) = app.recording() {
        spans.push(Span::styled(
            format!("● {}  ", crate::audio::clock(recording.elapsed)),
            theme.style(Role::Error),
        ));
    }
    if app.do_not_disturb {
        spans.push(Span::styled("do not disturb  ", theme.style(Role::Banner)));
    }
    // A reminder that came due stays here until its message was gone to.
    let due = app.reminders_due();
    if due > 0 {
        let long = if due == 1 {
            "1 reminder due".to_owned()
        } else {
            format!("{due} reminders due")
        };
        let x = area.x + spans.iter().map(|s| width(&s.content) as u16).sum::<u16>();
        // On a narrow screen the short form still says it.
        let fits = |label: &String| x + width(label) as u16 + 2 <= right;
        let label = [long, format!("{due} due")].into_iter().find(fits);
        if let Some(label) = label {
            let w = width(&label) as u16;
            spans.push(Span::styled(label, theme.style(Role::Banner)));
            spans.push(Span::styled("  ", status));
            app.hits.add(Rect::new(x, area.y, w, 1), HitId::ReminderDue);
        }
    }
    if let Some(note) = app.status_note() {
        spans.push(Span::styled(format!("{note}  "), theme.style(Role::Banner)));
    }
    super::verify::status_hint(
        waiting(app),
        theme,
        &mut app.hits,
        Rect::new(area.x, area.y, right - area.x, 1),
        &mut spans,
    );
    if app.toast.is_none() && show_crash_pill(app) {
        let start = area.x + spans.iter().map(|s| width(&s.content) as u16).sum::<u16>();
        let avail = usize::from(right.saturating_sub(start));
        let pill_w = width(VIEW_PILL);
        let palette_key = app.keymap.label_for(Action::OpenPalette).unwrap_or("");
        let hint_and_palette = usize::from(button_width(palette_key, "palette")) + 14;
        let crash_long = crash_notice_long(app);
        // Lowest priority on terminal: never displaces sync/recording/DND/reminders/buttons,
        // uses the compact label whenever the long label would crowd out pane hints/palette,
        // and disappears altogether when even the compact pill cannot fit (palette stays in).
        let label = if width(crash_long) + 1 + pill_w + 2 + hint_and_palette <= avail {
            Some(format!("{crash_long} "))
        } else if width(CRASH_NOTICE_SHORT) + 1 + pill_w <= avail {
            Some(format!("{CRASH_NOTICE_SHORT} "))
        } else {
            None
        };
        if let Some(label) = label {
            let pill_x = start + width(&label) as u16;
            spans.push(Span::styled(label, theme.style(Role::Banner)));
            spans.push(Span::styled(
                VIEW_PILL,
                theme
                    .style(Role::Pill)
                    .add_modifier(ratatui::style::Modifier::BOLD),
            ));
            app.hits.add(
                Rect::new(pill_x, area.y, pill_w as u16, 1),
                HitId::CrashNoteView,
            );
            if usize::from(pill_x) + pill_w + 2 <= usize::from(right) {
                spans.push(Span::styled("  ", status));
            }
        }
    }
    if let Some((text, _)) = &app.toast {
        spans.push(Span::styled(format!(" {text} "), theme.style(Role::Toast)));
        if let Some((room_id, _)) = &app.toast_room
            && !room_id.is_empty()
        {
            let pill_x = area.x + spans.iter().map(|s| width(&s.content) as u16).sum::<u16>() + 1;
            let pill = " Open → ";
            let pill_w = width(pill) as u16;
            if pill_x + pill_w <= right {
                spans.push(Span::raw(" "));
                let pill_style = theme
                    .style(Role::Pill)
                    .add_modifier(ratatui::style::Modifier::BOLD);
                spans.push(Span::styled(pill, pill_style));
                app.hits
                    .add(Rect::new(pill_x, area.y, pill_w, 1), HitId::Toast);
            }
        }
    } else if let Some(hint) = app.fs_busy_hint() {
        spans.push(Span::styled(format!(" {hint} "), theme.style(Role::Banner)));
    } else if !notice_full_row {
        let mut col = area.x + spans.iter().map(|s| width(&s.content) as u16).sum::<u16>();
        let mut drew_hint = false;
        for Hint {
            key: k,
            text,
            action,
        } in hints(app)
        {
            let label = format!(" {text}  ");
            let hint_width = (width(&k) + width(&label)) as u16;
            // A hint that does not fit whole is left out rather than cut off.
            if col + hint_width.saturating_sub(2) > right {
                break;
            }
            if let Some(action) = action {
                // Clickable area: the key and its label, without the trailing gap.
                let end = (col + hint_width.saturating_sub(2)).min(right);
                if end > col {
                    app.hits
                        .add(Rect::new(col, area.y, end - col, 1), HitId::Do(action));
                }
            }
            col += hint_width;
            drew_hint = true;
            spans.push(Span::styled(k, key));
            spans.push(Span::styled(label, status));
        }

        // Fit the command palette button into unused space; the button starts with a space,
        // so subtracting the trailing 2-col hint gap still leaves at least one blank column.
        let used = col.saturating_sub(if drew_hint { 2 } else { 0 });
        let palette_key = app.keymap.label_for(Action::OpenPalette).unwrap_or("");
        let palette_w = button_width(palette_key, "palette");
        if used + palette_w <= right {
            right -= palette_w;
            draw_button(
                frame,
                theme,
                &mut app.hits,
                Rect::new(right, area.y, palette_w, 1),
                (Button::Palette, palette_key, "palette"),
            );
        }
    }
    let left = Rect::new(area.x, area.y, right - area.x, 1);
    crate::ui::draw_line(frame.buffer_mut(), left, &Line::from(spans));
}
