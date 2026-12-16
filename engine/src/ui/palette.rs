//! Drawing the command palette popup.

use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};

use super::hit::{HitId, InputTarget};
use super::modal::{centered, popup, row};
use crate::app::App;
use crate::palette::{Category, Palette, Pick};
use crate::text::{truncate, width};
use crate::theme::Role;

const WIDTH: u16 = 68;
const HEIGHT: u16 = 18;
const CATEGORY_WIDTH: usize = 9;

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect, palette: &mut Palette) {
    let Some(rect) = centered(area, WIDTH, HEIGHT) else {
        return;
    };
    let (title, footer, placeholder) = match &palette.pick {
        Some(pick) => pick.texts(),
        None => (
            "Command palette",
            "↑↓ move · Enter run · Esc close",
            "type a command, room, or theme…",
        ),
    };
    let inner = popup(frame, app, area, rect, title, footer);
    let theme = &app.theme;
    if inner.width == 0 || inner.height < 2 {
        return;
    }

    // Search row.
    let search = row(inner, 0);
    let max_query = (search.width as usize).saturating_sub(2);
    let view = palette.query.view(max_query.saturating_sub(1), false);
    let search_line = if palette.query.is_empty() {
        Line::from(vec![
            Span::styled("⌕ ", theme.style(Role::StatusKey)),
            Span::styled(
                truncate(placeholder, max_query),
                theme.style(Role::Placeholder),
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled("⌕ ", theme.style(Role::StatusKey)),
            Span::raw(view.text),
        ])
    };
    crate::ui::draw_line(frame.buffer_mut(), search, &search_line);
    frame.set_cursor_position(Position::new(
        (search.x + 2 + view.cursor_col as u16).min(search.right().saturating_sub(1)),
        search.y,
    ));
    app.hits.add(
        Rect::new(search.x, search.y, 2.min(search.width), 1),
        HitId::InputLabel(InputTarget::PaletteQuery),
    );
    app.hits.add(
        Rect::new(search.x + 2, search.y, search.width.saturating_sub(2), 1),
        HitId::Input(InputTarget::PaletteQuery),
    );

    // Optional separator rule + match count when there is room.
    let list_y = if inner.height >= 4 {
        let rule_rect = row(inner, 1);
        let count = format!(" {}/{}", palette.filtered.len(), palette.entries.len());
        let count_w = width(&count);
        if let Some(pick) = &palette.pick
            && rule_rect.width as usize >= count_w + 12
        {
            let (prefix, about) = pick.about();
            let avail = rule_rect.width as usize - count_w - width(prefix) - 1;
            let preview = truncate(&about, avail);
            let pad = rule_rect
                .width
                .saturating_sub((width(prefix) + width(&preview) + count_w) as u16)
                as usize;
            crate::ui::draw_line(
                frame.buffer_mut(),
                rule_rect,
                &Line::from(vec![
                    Span::styled(prefix, theme.style(Role::Muted)),
                    Span::styled(preview, theme.style(Role::Text)),
                    Span::raw(" ".repeat(pad)),
                    Span::styled(count, theme.style(Role::Muted)),
                ]),
            );
        } else if rule_rect.width as usize >= count_w + 6 {
            let line_w = rule_rect.width as usize - count_w;
            crate::ui::draw_line(
                frame.buffer_mut(),
                rule_rect,
                &Line::from(vec![
                    Span::styled("─".repeat(line_w), theme.style(Role::Border)),
                    Span::styled(count, theme.style(Role::Muted)),
                ]),
            );
        } else {
            frame.render_widget(
                Line::from(Span::styled(
                    "─".repeat(rule_rect.width as usize),
                    theme.style(Role::Border),
                )),
                rule_rect,
            );
        }
        2
    } else {
        1
    };

    let list_height = inner.height.saturating_sub(list_y) as usize;
    if list_height == 0 {
        return;
    }
    palette.rows = list_height;

    if !palette.filtered.is_empty() {
        palette.selected = palette.selected.min(palette.filtered.len() - 1);
        if palette.reveal {
            palette.reveal = false;
            if palette.selected < palette.scroll {
                palette.scroll = palette.selected;
            } else if palette.selected >= palette.scroll + list_height {
                palette.scroll = palette.selected + 1 - list_height;
            }
        }
        palette.scroll = palette
            .scroll
            .min(palette.filtered.len().saturating_sub(list_height));
    } else {
        palette.selected = 0;
        palette.scroll = 0;
    }

    if palette.filtered.is_empty() {
        let nothing = palette
            .pick
            .as_ref()
            .map_or("no matching commands", Pick::nothing);
        frame.render_widget(
            Line::from(Span::styled(
                format!("  {nothing}"),
                theme.style(Role::Muted),
            )),
            row(inner, list_y),
        );
        return;
    }

    for (vis, &entry_idx) in palette
        .filtered
        .iter()
        .enumerate()
        .skip(palette.scroll)
        .take(list_height)
    {
        let rect = row(inner, list_y + (vis - palette.scroll) as u16);
        let entry = &palette.entries[entry_idx];
        let selected = vis == palette.selected;

        let marker = if selected { "› " } else { "  " };
        let marker_role = if entry.enabled {
            Role::TitleFocused
        } else {
            Role::Muted
        };
        let cat_width = if rect.width as usize >= 36 {
            CATEGORY_WIDTH
        } else {
            0
        };
        let fixed_left = 2 + cat_width;
        let avail = (rect.width as usize).saturating_sub(fixed_left);

        let hint_text = entry.hint.as_deref().unwrap_or("");
        let hint_cap = avail / 2;
        let shown_hint = if !hint_text.is_empty() && avail >= 12 {
            let h = truncate(hint_text, hint_cap);
            if width(&h) + 4 <= avail {
                h
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        let hint_w = width(&shown_hint);
        let title_cap = if hint_w > 0 {
            avail.saturating_sub(hint_w + 2)
        } else {
            avail
        };
        let shown_title = truncate(&entry.title, title_cap);
        let gap = if hint_w > 0 {
            avail.saturating_sub(width(&shown_title) + hint_w)
        } else {
            0
        };

        let title_role = if !entry.enabled {
            Role::Muted
        } else if selected {
            Role::TitleFocused
        } else {
            Role::Text
        };
        let hint_role = if !entry.enabled {
            Role::Muted
        } else if entry.category == Category::Action {
            Role::StatusKey
        } else if entry.category == Category::Space {
            if hint_text.contains('@') {
                Role::MentionBadge
            } else if hint_text.contains("unread") {
                Role::UnreadBadge
            } else {
                Role::Muted
            }
        } else {
            Role::Muted
        };

        let mut spans = vec![Span::styled(marker, theme.style(marker_role))];
        if cat_width > 0 {
            let cat_role = if entry.enabled {
                Role::SidebarSection
            } else {
                Role::Muted
            };
            spans.push(Span::styled(
                format!("{:<cat_width$}", entry.category.label()),
                theme.style(cat_role),
            ));
        }
        spans.push(Span::styled(shown_title, theme.style(title_role)));
        if hint_w > 0 {
            spans.push(Span::raw(" ".repeat(gap)));
            spans.push(Span::styled(shown_hint, theme.style(hint_role)));
        }

        crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
        if selected {
            let bg = if entry.enabled {
                Role::MessageSelected
            } else {
                Role::RoomCursor
            };
            frame.buffer_mut().set_style(rect, theme.style(bg));
        }
        app.hits.add(rect, HitId::Palette(vis));
    }
}
