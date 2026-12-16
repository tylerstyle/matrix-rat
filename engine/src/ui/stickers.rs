//! The sticker picker: the stickers of the image packs, by name, with a filter.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::hit::{HitId, InputTarget};
use super::modal::{centered, field, popup, row};
use crate::app::App;
use crate::modal::StickerPicker;
use crate::text::{truncate, width};
use crate::theme::Role;

pub(super) fn draw(frame: &mut Frame, app: &mut App, area: Rect, picker: &mut StickerPicker) {
    let list_rows = picker.filtered.len().clamp(3, 12) as u16;
    let Some(rect) = centered(area, 64, list_rows + 6) else {
        return;
    };
    let global_enabled = picker
        .selected_global_target()
        .map(|(_, _, enabled)| enabled);
    let footer = if global_enabled.is_some() {
        "Enter send · ↑↓ select · Tab all rooms · Esc close"
    } else {
        "Enter send · ↑↓ select · Esc close"
    };
    let inner = popup(frame, app, area, rect, "Stickers", footer);
    let theme = app.theme.clone();
    let filter_row = row(inner, 0);
    let (cursor, filter_rect) = field(
        frame,
        &theme,
        filter_row,
        "Filter",
        &mut picker.filter,
        false,
        true,
    );
    app.hits
        .add(filter_row, HitId::InputLabel(InputTarget::StickerFilter));
    app.hits
        .add(filter_rect, HitId::Input(InputTarget::StickerFilter));

    let count_line = if picker.loading && picker.all.is_empty() {
        "Loading sticker packs…".to_owned()
    } else if picker.all.is_empty() {
        "No stickers in your packs or this room's".to_owned()
    } else if picker.filter.as_str().trim().is_empty() {
        match picker.all.len() {
            1 => "1 sticker".to_owned(),
            n => format!("{n} stickers"),
        }
    } else {
        format!("{} of {} matching", picker.filtered.len(), picker.all.len())
    };
    let r1 = row(inner, 1);
    let total_w = r1.width as usize;
    let toggle = global_enabled.and_then(|enabled| {
        let long = if enabled {
            "● Used in all rooms"
        } else {
            "○ Use this pack in all rooms"
        };
        let short = if enabled {
            "● All rooms"
        } else {
            "○ All rooms"
        };
        if width(&count_line) + 2 + width(long) <= total_w {
            Some((long, enabled))
        } else if total_w >= width(short) + 2 {
            Some((short, enabled))
        } else {
            None
        }
    });
    if let Some((toggle, enabled)) = toggle {
        let toggle_w = width(toggle);
        let count_w = total_w.saturating_sub(toggle_w + 1);
        let count_shown = truncate(&count_line, count_w);
        let pad = total_w.saturating_sub(width(&count_shown) + toggle_w);
        let toggle_role = if enabled {
            Role::StatusOk
        } else {
            Role::StatusKey
        };
        crate::ui::draw_line(
            frame.buffer_mut(),
            r1,
            &Line::from(vec![
                Span::styled(count_shown, theme.style(Role::Muted)),
                Span::raw(" ".repeat(pad)),
                Span::styled(toggle, theme.style(toggle_role)),
            ]),
        );
        let toggle_rect = Rect::new(r1.right() - toggle_w as u16, r1.y, toggle_w as u16, 1);
        app.hits.add(toggle_rect, HitId::StickerPackGlobal);
    } else {
        frame.render_widget(
            Line::from(Span::styled(
                truncate(&count_line, total_w),
                theme.style(Role::Muted),
            )),
            r1,
        );
    }

    let list_y = 2u16;
    let rows = inner.height.saturating_sub(list_y) as usize;
    picker.page = rows;
    if rows > 0 {
        if picker.reveal {
            picker.reveal = false;
            if picker.selected < picker.scroll {
                picker.scroll = picker.selected;
            } else if picker.selected >= picker.scroll + rows {
                picker.scroll = picker.selected + 1 - rows;
            }
        }
        picker.scroll = picker
            .scroll
            .min(picker.filtered.len().saturating_sub(rows));
        if picker.filtered.is_empty() && !picker.all.is_empty() {
            frame.render_widget(
                Line::from(Span::styled(
                    truncate("No matching stickers.", inner.width as usize),
                    theme.style(Role::Muted),
                )),
                row(inner, list_y),
            );
        }
        for offset in 0..rows.min(picker.filtered.len().saturating_sub(picker.scroll)) {
            let index = picker.scroll + offset;
            let Some(sticker) = picker.sticker_at(index) else {
                break;
            };
            let rect = row(inner, list_y + offset as u16);
            if rect.width == 0 {
                continue;
            }
            let selected = index == picker.selected;
            let style = if selected {
                theme.style(Role::TitleFocused)
            } else {
                theme.style(Role::Text)
            };
            let marker = if selected { "› " } else { "  " };
            // The name first; the pack after it, as far as there is room.
            let room = (rect.width as usize).saturating_sub(width(marker));
            let name = truncate(&sticker.name, room);
            let left = room.saturating_sub(width(&name));
            let pack = if left >= 6 {
                truncate(&format!("  {}", sticker.pack_name), left)
            } else {
                String::new()
            };
            crate::ui::draw_line(
                frame.buffer_mut(),
                rect,
                &Line::from(vec![
                    Span::styled(marker, theme.style(Role::TitleFocused)),
                    Span::styled(name, style),
                    Span::styled(pack, theme.style(Role::Muted)),
                ]),
            );
            app.hits.add(rect, HitId::StickerRow(index));
        }
    }

    if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}
