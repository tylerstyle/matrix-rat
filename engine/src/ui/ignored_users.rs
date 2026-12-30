//! The list of the users that are ignored, with a line to filter it.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::field::{Field, form_field};
use super::hit::{HitId, InputTarget};
use super::modal::{centered, popup, row};
use crate::app::App;
use crate::modal::IgnoredUsersPopup;
use crate::rowguard::CHOOSE_ANOTHER;
use crate::text::{sanitize_line, truncate, width};
use crate::theme::Role;

pub(super) fn ignored_users(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    popup_state: &mut IgnoredUsersPopup,
) {
    let list_rows = popup_state.filtered.len().clamp(3, 12) as u16;
    let Some(rect) = centered(area, 64, list_rows + 6) else {
        popup_state.guard.hidden();
        return;
    };
    popup_state.guard.drawn();
    let highlighted = popup_state.guard.highlighted(popup_state.place.selected);
    let footer = if highlighted.is_none() && !popup_state.filtered.is_empty() {
        format!("{CHOOSE_ANOTHER} · Esc close")
    } else {
        "Enter / Del unignore · ↑↓ select · Esc close".to_owned()
    };
    let inner = popup(frame, app, area, rect, "Ignored users", &footer);
    let theme = app.theme.clone();
    let filter = Field::new(
        "Filter",
        &mut popup_state.filter,
        InputTarget::IgnoredFilter,
    );
    let filter = filter.focused(true);
    form_field(frame, &mut app.hits, &theme, row(inner, 0), filter);

    let count_line = if popup_state.all.is_empty() {
        "No ignored users".to_owned()
    } else if popup_state.filter.as_str().trim().is_empty() {
        match popup_state.all.len() {
            1 => "1 ignored user".to_owned(),
            n => format!("{n} ignored users"),
        }
    } else {
        format!(
            "{} of {} matching",
            popup_state.filtered.len(),
            popup_state.all.len()
        )
    };
    frame.render_widget(
        Line::from(Span::styled(
            truncate(&count_line, inner.width as usize),
            theme.style(Role::Muted),
        )),
        row(inner, 1),
    );

    let list_y = 2u16;
    let rows = inner.height.saturating_sub(list_y) as usize;
    popup_state.place.show(rows, 1, popup_state.filtered.len());
    if rows == 0 {
        return;
    }

    if popup_state.filtered.is_empty() {
        let empty = if popup_state.all.is_empty() {
            "Use the message menu or Room info to ignore someone."
        } else {
            "No matching users."
        };
        frame.render_widget(
            Line::from(Span::styled(
                truncate(empty, inner.width as usize),
                theme.style(Role::Muted),
            )),
            row(inner, list_y),
        );
    } else {
        let button_label = " unignore ";
        let button_w = width(button_label) as u16;
        for (offset, &all_idx) in popup_state
            .filtered
            .iter()
            .skip(popup_state.place.scroll)
            .take(rows)
            .enumerate()
        {
            let index = popup_state.place.scroll + offset;
            let rect = row(inner, list_y + offset as u16);
            if rect.width == 0 {
                continue;
            }
            popup_state.guard.row_at(rect, index);
            let selected = Some(index) == highlighted;
            let marker = if selected { "› " } else { "  " };
            let user = popup_state
                .all
                .get(all_idx)
                .map(|s| sanitize_line(s))
                .unwrap_or_default();
            let text_style = if selected {
                theme.style(Role::TitleFocused)
            } else {
                theme.style(Role::Text)
            };
            let show_button = selected;
            let label_max = (rect.width as usize).saturating_sub(
                2 + if show_button {
                    button_w as usize + 1
                } else {
                    0
                },
            );
            let spans = vec![
                Span::styled(marker, theme.style(Role::TitleFocused)),
                Span::styled(truncate(&user, label_max), text_style),
            ];
            crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
            app.hits.add(rect, HitId::IgnoredRow(index));

            if show_button && rect.width > button_w + 4 {
                let btn_rect = Rect::new(rect.right() - button_w, rect.y, button_w, 1);
                frame.render_widget(
                    Line::from(Span::styled(button_label, theme.style(Role::Pill))),
                    btn_rect,
                );
                app.hits.add(btn_rect, HitId::IgnoredUnignore(index));
            }
        }
    }
}
