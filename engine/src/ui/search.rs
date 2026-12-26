//! The find bar: a small box at the top right of the screen that leaves the messages
//! visible, since they are what the search moves through.

use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear};

use super::hit::{HitId, InputTarget};
use super::modal::{popup_footer, register_popup_escape};
use crate::app::App;
use crate::app::search::SearchBar;
use crate::text::{truncate, width};
use crate::theme::Role;

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect, bar: &mut SearchBar) {
    let box_width = 46.min(area.width.saturating_sub(2));
    if box_width < 16 || area.height < 5 {
        return;
    }
    let rect = Rect::new(area.right() - box_width - 1, area.y + 1, box_width, 3);
    let footer = "Enter older · ↓ newer · Esc";
    let (footer_text, esc_span) = popup_footer(footer, box_width.saturating_sub(2) as usize);
    // Clicking anywhere else closes it; the messages stay undimmed.
    super::undim_backdrop(app, rect);
    app.hits.add(area, HitId::Backdrop);
    app.hits.add(rect, HitId::Overlay);
    register_popup_escape(app, rect, &footer_text, esc_span);
    let theme = &app.theme;
    super::menu::clear_left_wide_glyph(frame, area, rect);
    frame.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme.style(Role::OverlayBorder))
        .style(theme.style(Role::Text))
        .title(Line::from(Span::styled(
            " Find ",
            theme.style(Role::TitleFocused),
        )))
        .title_bottom(
            Line::from(Span::styled(footer_text, theme.style(Role::Muted))).right_aligned(),
        );
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let status = match (bar.note, bar.total) {
        (Some(note), _) => note.to_owned(),
        (None, 0) if bar.query.trim().is_empty() => String::new(),
        (None, 0) => "no match".to_owned(),
        (None, total) => format!("{}/{total}", bar.position),
    };
    let room = inner.width.saturating_sub(3) as usize;
    let status = truncate(&status, room.saturating_sub(8));
    let text_room = room.saturating_sub(width(&status) + 1);
    let view = bar.query.view(text_room, false);
    let shown_w = width(&view.text);
    let gap = room.saturating_sub(shown_w + width(&status));
    let line = Line::from(vec![
        Span::styled(" ⌕ ", theme.style(Role::StatusKey)),
        Span::raw(view.text),
        Span::raw(" ".repeat(gap)),
        Span::styled(status, theme.style(Role::Muted)),
    ]);
    crate::ui::draw_line(frame.buffer_mut(), inner, &line);
    frame.set_cursor_position(Position::new(
        (inner.x + 3 + view.cursor_col as u16).min(inner.right().saturating_sub(1)),
        inner.y,
    ));
    app.hits.add(
        Rect::new(inner.x, inner.y, 3.min(inner.width), 1),
        HitId::InputLabel(InputTarget::SearchQuery),
    );
    app.hits.add(
        Rect::new(
            inner.x + 3,
            inner.y,
            (text_room + 1).min(room + 1) as u16,
            1,
        ),
        HitId::Input(InputTarget::SearchQuery),
    );
}
