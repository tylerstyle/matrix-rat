//! The small pictures: of a room or a person, over the cells of its coloured tile, and custom
//! emoji.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use super::cleared::clear_browser_cells;
use super::render;
use crate::images::{AvatarKind, EMOTE_CELLS, ImageStore};
use crate::theme::{Role, Theme};

/// The part of a room's or a person's picture that is on screen.
#[derive(Clone, Copy)]
pub struct Avatar {
    /// Where the visible rows go.
    pub area: Rect,
    /// Rows of the picture scrolled out above `area`.
    pub skip: u16,
    /// Size of the whole picture in cells: it is made for that size.
    pub size: (u16, u16),
    /// User (circular) vs room/space (rounded square) in the browser overlay.
    pub kind: AvatarKind,
    /// Explicit surface style whose effective background is exposed around rounded
    /// corners in the browser when the adjacent cell is not the surrounding surface
    /// (e.g. an unread badge in the rooms bar). `None` samples the gap cell next to `area`.
    pub surface: Option<Style>,
}

impl Avatar {
    /// All of the picture, in `area`.
    pub fn whole(area: Rect, kind: AvatarKind) -> Self {
        Self {
            area,
            skip: 0,
            size: (area.width, area.height),
            kind,
            surface: None,
        }
    }

    /// A whole user picture, in `area`.
    pub fn user(area: Rect) -> Self {
        Self::whole(area, AvatarKind::User)
    }

    /// Overrides the surrounding surface style whose effective background is exposed
    /// around rounded browser avatars.
    pub fn with_surface(mut self, surface: Style) -> Self {
        self.surface = Some(surface);
        self
    }
}

/// Draws a room's or a person's picture over the cells of its coloured tile, once
/// there is one. Until then, and wherever pictures cannot be drawn, the tile stays.
pub fn draw_avatar(
    frame: &mut Frame,
    images: &mut ImageStore,
    theme: &Theme,
    url: &str,
    avatar: Avatar,
    covered: bool,
) {
    let Avatar {
        area,
        skip,
        size,
        kind,
        surface,
    } = avatar;
    if images.browser_avatars() {
        if images.place_avatar(url, area, skip, size.1, kind, covered) {
            let guard = clear_browser_cells(frame, theme, area, false, surface);
            images.set_last_avatar_guard(guard);
        }
        return;
    }
    let Some(encoded) = images.avatar(url, size, covered) else {
        return;
    };
    let (pending, kitty_id) = (!encoded.shown, encoded.kitty_id);
    // The tile's colour stays behind a picture with transparent parts; its bold
    // letter goes.
    frame
        .buffer_mut()
        .set_style(area, Style::new().remove_modifier(Modifier::all()));
    render(frame, theme, encoded, area, skip);
    images.drew(area, skip, kitty_id);
    // Two rooms can share a picture. Only the first one drawn carries the data; the
    // others just refer to it and must not be mistaken for a failed transmission.
    let carries_data = frame
        .buffer_mut()
        .cell((area.x, area.y))
        .is_some_and(|cell| cell.symbol().starts_with('\x1b'));
    if pending && carries_data {
        images.sent_avatar(url, size, area.x, area.y);
    }
}

/// Draws a custom emoji's picture over the cells kept for it (two in a line of text,
/// more for one drawn big), once it is there. Until then, and wherever pictures cannot be
/// drawn, the cells stay as they are.
pub fn draw_emote(
    frame: &mut Frame,
    images: &mut ImageStore,
    theme: &Theme,
    url: &str,
    area: Rect,
    covered: bool,
) {
    if images.browser_emotes() {
        draw_emote_clipped(
            frame,
            images,
            theme,
            url,
            area,
            0,
            area.height,
            None,
            covered,
        );
        return;
    }
    // Where its data was painted over in the last frame, a copy does not carry it
    // again: another one does (see `ImageStore::verify`).
    let covered = covered || images.emote_painted_over(area.x, area.y);
    // One in a line of text is always made for its two cells: where only one of them is
    // free it is cut, not squeezed.
    let cells = if area.height > EMOTE_CELLS.1 {
        (area.width, area.height)
    } else {
        EMOTE_CELLS
    };
    let Some(encoded) = images.emote(url, cells, covered) else {
        return;
    };
    let (pending, kitty_id) = (!encoded.shown, encoded.kitty_id);
    // The background (a selected message, a reaction chip) stays behind the
    // picture's transparent parts; underlines and the like of the text around do not
    // belong on it.
    frame
        .buffer_mut()
        .set_style(area, Style::new().remove_modifier(Modifier::all()));
    render(frame, theme, encoded, area, 0);
    images.drew(area, 0, kitty_id);
    // The same emoji is often on screen many times: only the first one drawn carries
    // the data, as with room pictures. The others are drawn after it, or not at all
    // while it is not shown (see `ImageStore::emote`).
    let carries_data = frame
        .buffer_mut()
        .cell((area.x, area.y))
        .is_some_and(|cell| cell.symbol().starts_with('\x1b'));
    if pending && carries_data {
        images.sent_emote(url, cells, area.x, area.y);
    }
}

/// Places a browser custom emoji tile with vertical scroll clipping (`skip` and
/// `total_rows`), clearing the cells underneath so transparent pixels expose the row
/// background cleanly: that of `surface`, or of the cell beside it.
#[expect(clippy::too_many_arguments, reason = "internal frame drawing helper")]
pub(in crate::ui) fn draw_emote_clipped(
    frame: &mut Frame,
    images: &mut ImageStore,
    theme: &Theme,
    url: &str,
    area: Rect,
    skip: u16,
    total_rows: u16,
    surface: Option<Style>,
    covered: bool,
) {
    if images.place_emote_clipped(url, area, skip, total_rows, covered) {
        let guard = clear_browser_cells(frame, theme, area, true, surface);
        images.set_last_avatar_guard(guard);
    }
}

/// Colored 2-cell avatar tile style shared across sidebar, profile popups, and composer.
pub fn avatar_tile_style(theme: &Theme, color_key: &str) -> Style {
    Style::new()
        .fg(theme.style(Role::UnreadBadge).fg.unwrap_or_default())
        .bg(theme.user_color(color_key))
        .add_modifier(Modifier::BOLD)
}

/// Renders a 2-cell colored avatar tile span with the user's or room's initial.
pub fn avatar_tile(theme: &Theme, color_key: &str, name: &str) -> Span<'static> {
    Span::styled(
        crate::ui::sidebar::initial(name),
        avatar_tile_style(theme, color_key),
    )
}
