//! Drawing the context menu and the floating Quick-React Pill. Nothing is dimmed, and
//! what lies around them stays as it is, pictures included (in the browser).

use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear};

use super::hit::HitId;
use crate::app::App;
use crate::menu::{Anchor, Menu};
use crate::text::{truncate, width};
use crate::theme::Role;

/// Blanks any 2-column wide glyph immediately to the left of `rect.x` so ratatui never
/// skips the popup's rounded left border cell.
pub(super) fn clear_left_wide_glyph(frame: &mut Frame, area: Rect, rect: Rect) {
    if rect.x <= area.x {
        return;
    }
    let left_x = rect.x - 1;
    let buf = frame.buffer_mut();
    for y in rect.y..rect.bottom() {
        if let Some(cell) = buf.cell_mut(Position::new(left_x, y))
            && width(cell.symbol()) > 1
        {
            cell.set_symbol(" ");
        }
    }
}

/// Draws the bordered floating Quick-React Pill (`╭──────────────────────────╮`
/// `│ 👍 ❤️ 😂 🎉 😮 😢 🔥 │ + │` `╰──────────────────────────╯`).
/// Shared by both the above-menu pill and standalone `Modal::QuickReact`.
/// Returns `true` when space permitted drawing the pill.
pub(super) fn draw_quick_react_pill(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    slots: &[&'static emojis::Emoji],
    selected: Option<usize>,
    anchor: Anchor,
    menu_rect: Option<Rect>,
) -> bool {
    let Some(rect) = Menu::place_quick_react(area, slots.len(), anchor, menu_rect) else {
        return false;
    };
    if app.platform.is_browser() {
        app.browser_quick_react = Some(crate::app::BrowserQuickReact {
            rect: (rect.x, rect.y, rect.width, rect.height),
            slots: slots.iter().map(|e| e.as_str()).collect(),
            selected,
            standalone: menu_rect.is_none(),
        });
        return true;
    }
    super::add_overlay_cutout(frame, app, rect);
    super::undim_backdrop(app, rect);
    clear_left_wide_glyph(frame, area, rect);
    let theme = &app.theme;
    frame.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme.style(Role::OverlayBorder))
        .style(theme.style(Role::Text));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    // Clicks on the border or padding do not fall through to the timeline underneath.
    app.hits.add(rect, HitId::Overlay);
    if inner.height == 0 || inner.width == 0 {
        return false;
    }

    let mut x = inner.x.saturating_add(1);
    for (idx, emoji) in slots.iter().enumerate() {
        let cell = Rect::new(x, inner.y, 3.min(inner.right().saturating_sub(x)), 1);
        if cell.width == 0 {
            break;
        }
        let glyph = emoji.as_str();
        crate::ui::draw_line(frame.buffer_mut(), cell, &Line::from(glyph));
        // After drawing: rendering a wide VS16 glyph resets the style of its second column.
        if selected == Some(idx) {
            frame.buffer_mut().set_style(
                cell,
                theme
                    .style(Role::MessageSelected)
                    .add_modifier(Modifier::BOLD),
            );
        }
        app.hits.add(cell, HitId::QuickReact(idx));
        x = x.saturating_add(3);
    }
    if x < inner.right() {
        let sep = Rect::new(x, inner.y, 1, 1);
        frame.render_widget(Line::from(Span::styled("│", theme.style(Role::Muted))), sep);
        let more_left = x.saturating_add(1);
        let plus_x = x.saturating_add(2);
        if plus_x < inner.right() {
            let plus = Rect::new(plus_x, inner.y, 1, 1);
            let style = if selected == Some(slots.len()) {
                theme
                    .style(Role::MessageSelected)
                    .add_modifier(Modifier::BOLD)
            } else {
                theme.style(Role::TitleFocused)
            };
            frame.render_widget(Line::from(Span::styled("+", style)), plus);
        }
        if more_left < inner.right() {
            let more = Rect::new(
                more_left,
                inner.y,
                inner.right().saturating_sub(more_left),
                1,
            );
            app.hits.add(more, HitId::QuickReactMore);
        }
    }
    true
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect, menu: &mut Menu) {
    let Some((rect, first)) = menu.place(area) else {
        menu.quick_react_shown = false;
        return;
    };
    menu.first = first;
    // In the browser, `#avatars` clips around the box instead of dropping partially covered
    // pictures; in the terminal `background_covered` already holds untransmitted images back.
    super::add_overlay_cutout(frame, app, rect);
    super::undim_backdrop(app, rect);
    clear_left_wide_glyph(frame, area, rect);
    let theme = app.theme.clone();
    frame.render_widget(Clear, rect);
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme.style(Role::OverlayBorder))
        .style(theme.style(Role::Text));
    let title = truncate(&menu.title, (rect.width as usize).saturating_sub(4));
    if !title.is_empty() {
        block = block.title(Line::from(Span::styled(
            format!(" {title} "),
            theme.style(Role::TitleFocused),
        )));
    }
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    // Clicks on the border are not clicks on what is underneath.
    app.hits.add(rect, HitId::Overlay);

    let room = (inner.width as usize).saturating_sub(2);
    let shown = menu.items.iter().enumerate().skip(first);
    for (n, (index, item)) in shown.take(inner.height as usize).enumerate() {
        let row = Rect::new(inner.x, inner.y + n as u16, inner.width, 1);
        let selected = index == menu.selected;
        if selected {
            frame
                .buffer_mut()
                .set_style(row, theme.style(Role::MessageSelected));
        }
        // (Where there is no room for the question it is not asked: it could not be answered.)
        let question = item
            .confirm
            .filter(|words| selected && app.question().is_some() && width(words) <= room);
        if question.is_some() {
            app.question_is_shown();
        }
        let shown = question.unwrap_or(&item.label);
        // The key gives way to the label where both do not fit.
        let hint = if question.is_some() {
            ""
        } else if width(shown) + 2 + width(&item.hint) <= room {
            item.hint.as_str()
        } else {
            ""
        };
        let label = truncate(shown, room.saturating_sub(width(hint)));
        let gap = room.saturating_sub(width(&label) + width(hint));
        let label_role = match (item.run.is_some(), selected) {
            _ if question.is_some() => Role::Error,
            (true, true) => Role::TitleFocused,
            _ => Role::Text,
        };
        let line = Line::from(vec![
            Span::raw(" "),
            Span::styled(
                label,
                ratatui::style::Style {
                    fg: theme.style(label_role).fg,
                    ..ratatui::style::Style::new()
                },
            ),
            Span::raw(" ".repeat(gap)),
            Span::styled(
                hint.to_owned(),
                ratatui::style::Style {
                    fg: theme.style(Role::Muted).fg,
                    ..ratatui::style::Style::new()
                },
            ),
        ]);
        crate::ui::draw_line(frame.buffer_mut(), row, &line);
        app.hits.add(row, HitId::Menu(index));
    }

    // Float the bordered Quick-React Pill directly above the context menu when vertical
    // space permits; otherwise omit it and fall back to `"React…"` inside the menu.
    menu.quick_react_shown = if let Some(slots) = &menu.quick_react {
        draw_quick_react_pill(frame, app, area, slots, None, menu.anchor, Some(rect))
    } else {
        false
    };
}
