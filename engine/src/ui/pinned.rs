//! The list of a room's pinned messages.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use super::hit::HitId;
use super::modal::{centered, draw_last_row, popup, row};
use crate::app::App;
use crate::modal::PinnedPopup;
use crate::rowguard::CHOOSE_ANOTHER;
use crate::text::{sanitize, sanitize_line, truncate, width};
use crate::theme::Role;

pub(super) fn pinned(frame: &mut Frame, app: &mut App, area: Rect, popup_state: &mut PinnedPopup) {
    let w = area.width.saturating_sub(4).clamp(24, 72);
    let h = area.height.saturating_sub(2).clamp(8, 22);
    let Some(rect) = centered(area, w, h) else {
        popup_state.guard.hidden();
        return;
    };
    popup_state.guard.drawn();
    let room = sanitize_line(&popup_state.room_name);
    let title = format!(
        " Pinned — {} ",
        truncate(&room, w.saturating_sub(14) as usize)
    );
    let choose = format!("{CHOOSE_ANOTHER} · Esc close");
    let footer = if popup_state.guard.nobody() && !popup_state.items.is_empty() {
        &choose
    } else if popup_state.can_pin {
        "Enter jump · Del/u unpin · Esc close"
    } else {
        "Enter jump · Esc close"
    };
    let inner = popup(frame, app, area, rect, &title, footer);
    let theme = &app.theme;
    if inner.width < 10 || inner.height < 2 {
        return;
    }

    if popup_state.loading {
        frame.render_widget(
            Line::from(Span::styled(
                "Loading pinned messages…",
                theme.style(Role::Muted),
            )),
            row(inner, 0),
        );
        return;
    }
    if let Some(error) = &popup_state.error
        && popup_state.items.is_empty()
    {
        frame.render_widget(
            Paragraph::new(sanitize(error))
                .style(theme.style(Role::Error))
                .wrap(Wrap { trim: true }),
            inner,
        );
        return;
    }
    if popup_state.items.is_empty() {
        frame.render_widget(
            Line::from(Span::styled("No pinned messages", theme.style(Role::Muted))),
            row(inner, 0),
        );
        return;
    }

    let rows_per_item = 2usize;
    // Below the list stands that there are more, if so.
    let bottom = inner.bottom() - u16::from(popup_state.error.is_some());
    let visible = (usize::from(bottom - inner.y) / rows_per_item).max(1);
    popup_state
        .place
        .show(visible, rows_per_item, popup_state.items.len());
    let start = popup_state.place.scroll;
    let end = (start + visible).min(popup_state.items.len());

    for (vis, index) in (start..end).enumerate() {
        let item = &popup_state.items[index];
        let y = inner.y + (vis * rows_per_item) as u16;
        let selected = popup_state.guard.highlighted(popup_state.place.selected) == Some(index);
        let row_area = Rect::new(inner.x, y, inner.width, rows_per_item as u16);
        popup_state.guard.row_at(row_area, index);

        let bg_style = if selected {
            theme.style(Role::Pill)
        } else {
            theme.style(Role::Text)
        };
        let on_row = |role| theme.on_row(selected, role);
        frame.buffer_mut().set_style(row_area, bg_style);
        app.hits.add(row_area, HitId::PinnedRow(index));

        let sender = sanitize_line(&item.sender);
        // Named on the day it is drawn: the list may have been loaded the day before.
        let day = match item.date {
            Some(date) => crate::dates::day_line(date, app.today),
            None => sanitize_line(&item.day),
        };
        let date = if !day.is_empty() && !item.time.is_empty() {
            format!("{day} {}", sanitize_line(&item.time))
        } else if !item.time.is_empty() {
            sanitize_line(&item.time)
        } else {
            day
        };
        let unpin_label = " unpin ";
        let unpin_w = if popup_state.can_pin {
            width(unpin_label) as u16
        } else {
            0
        };
        let header_w = inner.width.saturating_sub(unpin_w + 1) as usize;
        let sender_w = header_w.saturating_sub(width(&date) + 3);
        let sender_shown = crate::model::fit_name(&sender, sender_w);
        let mut head_spans = vec![Span::styled(
            sender_shown,
            on_row(Role::TitleFocused).add_modifier(Modifier::BOLD),
        )];
        if !date.is_empty() {
            head_spans.push(Span::styled(format!(" · {date}"), on_row(Role::Muted)));
        }
        crate::ui::draw_line(
            frame.buffer_mut(),
            Rect::new(inner.x, y, inner.width.saturating_sub(unpin_w), 1),
            &Line::from(head_spans),
        );

        if popup_state.can_pin && inner.width > unpin_w + 4 {
            let ux = inner.right() - unpin_w;
            let urect = Rect::new(ux, y, unpin_w, 1);
            frame.render_widget(
                Line::from(Span::styled(unpin_label, on_row(Role::Error))),
                urect,
            );
            app.hits.add(urect, HitId::PinnedUnpin(index));
        }

        if y + 1 < bottom {
            let snippet_raw = if item.redacted {
                "[message deleted]".to_owned()
            } else {
                sanitize_line(&item.snippet)
            };
            let snippet = truncate(&snippet_raw, inner.width.saturating_sub(2) as usize);
            let sstyle = if item.redacted {
                on_row(Role::Muted).add_modifier(Modifier::ITALIC)
            } else {
                on_row(Role::Text)
            };
            crate::ui::draw_line(
                frame.buffer_mut(),
                Rect::new(inner.x, y + 1, inner.width, 1),
                &Line::from(vec![Span::raw("  "), Span::styled(snippet, sstyle)]),
            );
        }
    }
    if let Some(more) = &popup_state.error {
        draw_last_row(frame, app, inner, (more, Role::Muted));
    }
}
