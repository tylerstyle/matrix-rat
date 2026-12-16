//! The gallery popup: a room's pictures, videos and files, newest first, one row
//! each, and a last row that says how far back the list goes.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::hit::HitId;
use super::modal::{centered, popup};
use crate::app::App;
use crate::dates::Dates;
use crate::gallery::{GalleryPopup, Item, Pause, Walk, fit_row};
use crate::text::{sanitize_line, truncate, width};
use crate::theme::{Role, Theme};

const WIDTH: u16 = 76;
const HEIGHT: u16 = 22;
/// What comes before a row's name: the selection mark, the kind's mark, a space.
const LEAD: usize = 5;

pub(super) fn draw(frame: &mut Frame, app: &mut App, area: Rect, list: &mut GalleryPopup) {
    let Some(rect) = centered(area, WIDTH, HEIGHT) else {
        return;
    };
    let room = truncate(
        &sanitize_line(&list.room_name),
        (rect.width as usize).saturating_sub(24),
    );
    let inner = popup(
        frame,
        app,
        area,
        rect,
        &format!("Media and files — {room}"),
        "Enter open · s save · Esc close",
    );
    let theme = app.theme.clone();
    if inner.width < 10 || inner.height == 0 {
        return;
    }
    let fit = inner.height as usize;
    list.page = fit;
    let rows = list.rows();
    if list.reveal {
        list.reveal = false;
        if list.selected < list.scroll {
            list.scroll = list.selected;
        } else if list.selected >= list.scroll + fit {
            list.scroll = list.selected + 1 - fit;
        }
    }
    list.scroll = list.scroll.min(rows.saturating_sub(fit));
    let dates = app.dates();
    for offset in 0..fit.min(rows - list.scroll) {
        let index = list.scroll + offset;
        let rect = Rect::new(inner.x, inner.y + offset as u16, inner.width, 1);
        let selected = index == list.selected;
        let hit = match list.found.get(index) {
            Some(item) => {
                entry(frame, &theme, rect, item, selected, dates);
                HitId::GalleryRow(index)
            }
            None => {
                walk_row(frame, &theme, rect, list, selected);
                HitId::GalleryMore
            }
        };
        if selected {
            frame
                .buffer_mut()
                .set_style(rect, theme.style(Role::MessageSelected));
        }
        app.hits.add(rect, hit);
    }
}

/// One entry: its marks and name on the left; size, sender and date on the right, as
/// far as they fit. The date is as on the day `dates` says it is.
fn entry(frame: &mut Frame, theme: &Theme, rect: Rect, item: &Item, selected: bool, dates: Dates) {
    let marker = if selected { "› " } else { "  " };
    let room = (rect.width as usize).saturating_sub(LEAD);
    let (name, meta) = fit_row(item, room, dates);
    let gap = room.saturating_sub(width(&name) + width(&meta));
    let line = Line::from(vec![
        Span::styled(marker, theme.style(Role::TitleFocused)),
        Span::raw(item.kind.glyph()),
        Span::raw(" "),
        Span::styled(name, theme.style(Role::Text)),
        Span::raw(" ".repeat(gap)),
        Span::styled(meta, theme.style(Role::Muted)),
    ]);
    crate::ui::draw_line(frame.buffer_mut(), rect, &line);
}

/// The last row: how far back the list goes, and whether Enter goes further.
fn walk_row(frame: &mut Frame, theme: &Theme, rect: Rect, list: &GalleryPopup, selected: bool) {
    let marker = if selected { "› " } else { "  " };
    let role = match &list.walk {
        Walk::Paused {
            why: Pause::Failed, ..
        } => Role::Error,
        Walk::Paused { .. } => Role::Link,
        Walk::Running { .. } | Walk::Start | Walk::Offline => Role::Muted,
    };
    let text = truncate(
        &list.walk_text(),
        (rect.width as usize).saturating_sub(width(marker)),
    );
    let line = Line::from(vec![
        Span::styled(marker, theme.style(Role::TitleFocused)),
        Span::styled(text, theme.style(role)),
    ]);
    crate::ui::draw_line(frame.buffer_mut(), rect, &line);
}
