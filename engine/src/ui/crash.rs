//! Drawing the local crash-note popup (`Modal::CrashNote`): the allowlisted 8-line
//! crash note, the honest local-only OOM-kill caveat, and pinned `[ Copy ]` / `[ Clear ]`
//! buttons below the scrollable body. Works cleanly at 80×24 and phone widths.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use super::hit::HitId;
use super::modal::{centered, popup};
use crate::app::App;
use crate::crash::{BROWSER_HINT, NOTE_HEADER, TERMINAL_HINT};
use crate::modal::CrashNotePopup;
use crate::text::{truncate, width, wrap_at_spaces};
use crate::theme::{Role, Theme};

/// Popup target width when the screen allows it.
const WIDTH: u16 = 66;
const TITLE: &str = "Last crash note";
const FOOTER: &str = "↑↓ scroll · c copy · h hide · d clear · Esc close";
const COPY: &str = " Copy ";
const HIDE: &str = " Hide ";
const CLEAR: &str = " Clear ";

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect, modal: &mut CrashNotePopup) {
    let theme = app.theme.clone();
    let browser = app.platform.is_browser();
    let room = WIDTH.min(area.width.saturating_sub(2)).saturating_sub(4) as usize;
    let lines = body_lines(&theme, modal, browser, room.max(8));
    // Content lines + blank line + button row + top/bottom borders.
    let height = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(4);
    let Some(rect) = centered(
        area,
        WIDTH,
        height.min(area.height.saturating_sub(2).max(5)),
    ) else {
        return;
    };
    let page = (rect.height.saturating_sub(4) as usize).max(1);
    modal.page = page;
    modal.scroll = modal.scroll.min(lines.len().saturating_sub(page));
    let title = if lines.len() > page {
        format!(
            "{TITLE} · {}–{} of {}",
            modal.scroll + 1,
            (modal.scroll + page).min(lines.len()),
            lines.len()
        )
    } else {
        TITLE.to_owned()
    };
    let inner = popup(frame, app, area, rect, &title, FOOTER);
    if inner.width < 10 || inner.height == 0 {
        return;
    }
    let rows = inner.height.saturating_sub(2) as usize;
    for (n, line) in lines.into_iter().skip(modal.scroll).take(rows).enumerate() {
        crate::ui::draw_line(
            frame.buffer_mut(),
            Rect::new(inner.x, inner.y + n as u16, inner.width, 1),
            &line,
        );
    }
    let buttons_row = Rect::new(inner.x, inner.bottom() - 1, inner.width, 1);
    draw_buttons(frame, app, &theme, buttons_row);
}

fn body_lines(
    theme: &Theme,
    modal: &CrashNotePopup,
    browser: bool,
    room: usize,
) -> Vec<Line<'static>> {
    let note = &modal.note;
    let mut out = Vec::new();
    out.push(Line::from(Span::styled(
        NOTE_HEADER,
        theme.style(Role::SidebarSection),
    )));
    let fields: [(&str, &str); 7] = [
        ("version: ", &note.version),
        ("build: ", &note.build),
        ("target: ", &note.target),
        ("platform: ", note.platform_str()),
        ("part: ", note.part.as_str()),
        ("where: ", &note.location),
        ("when: ", &note.when),
    ];
    for (prefix, value) in fields {
        let full = format!("{prefix}{value}");
        if width(&full) <= room {
            out.push(Line::from(vec![
                Span::styled(prefix.to_owned(), theme.style(Role::Muted)),
                Span::styled(value.to_owned(), theme.style(Role::Text)),
            ]));
        } else {
            let prefix_w = width(prefix);
            let value_room = room.saturating_sub(prefix_w).max(8);
            let indent = " ".repeat(prefix_w.min(room.saturating_sub(8)));
            for (idx, part) in wrap_at_spaces(value, value_room).into_iter().enumerate() {
                if idx == 0 {
                    out.push(Line::from(vec![
                        Span::styled(prefix.to_owned(), theme.style(Role::Muted)),
                        Span::styled(part, theme.style(Role::Text)),
                    ]));
                } else {
                    out.push(Line::from(vec![
                        Span::raw(indent.clone()),
                        Span::styled(part, theme.style(Role::Text)),
                    ]));
                }
            }
        }
    }
    out.push(Line::default());
    let hint = if browser { BROWSER_HINT } else { TERMINAL_HINT };
    for part in wrap_at_spaces(hint, room) {
        out.push(Line::from(Span::styled(part, theme.style(Role::Muted))));
    }
    out
}

fn draw_buttons(frame: &mut Frame, app: &mut App, theme: &Theme, row: Rect) {
    let copy_w = (width(COPY) as u16).min(row.width);
    let copy_rect = Rect::new(row.x, row.y, copy_w, 1);
    frame.render_widget(
        Line::from(Span::styled(
            truncate(COPY, copy_w as usize),
            theme.style(Role::Pill).add_modifier(Modifier::BOLD),
        )),
        copy_rect,
    );
    app.hits.add(copy_rect, HitId::CrashNoteCopy);

    let hide_x = row.x.saturating_add(copy_w).saturating_add(2);
    let after_copy = row.right().saturating_sub(hide_x);
    let hide_w = if after_copy > 0 {
        let w = (width(HIDE) as u16).min(after_copy);
        let hide_rect = Rect::new(hide_x, row.y, w, 1);
        frame.render_widget(
            Line::from(Span::styled(
                truncate(HIDE, w as usize),
                theme.style(Role::Pill),
            )),
            hide_rect,
        );
        app.hits.add(hide_rect, HitId::CrashNoteHide);
        w
    } else {
        0
    };

    let clear_x = hide_x.saturating_add(hide_w).saturating_add(2);
    let left = row.right().saturating_sub(clear_x);
    if left > 0 {
        let clear_w = (width(CLEAR) as u16).min(left);
        let clear_rect = Rect::new(clear_x, row.y, clear_w, 1);
        frame.render_widget(
            Line::from(Span::styled(
                truncate(CLEAR, clear_w as usize),
                theme.style(Role::Pill),
            )),
            clear_rect,
        );
        app.hits.add(clear_rect, HitId::CrashNoteClear);
    }
}
