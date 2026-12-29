//! Drawing pictures: between the messages, small ones (room pictures, custom emoji),
//! and in the full-window viewer.

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear};
#[cfg(not(target_family = "wasm"))]
use ratatui_image::sliced::{SignedPosition, SlicedImage, SlicedProtocol};

use super::hit::HitId;
use crate::app::{App, ViewerNav};
use crate::images::{
    AvatarKind, BrowserAvatarGuard, EMOTE_CELLS, Encoded, ImageStore, MotionBadge, SavedAvatarCell,
    ViewerContent, fit_cells, human_size,
};
use crate::model::ImageInfo;
use crate::text::{truncate, width};
use crate::theme::{Role, Theme};

/// The part of a message's picture that is on screen.
pub struct Inline<'a> {
    pub info: &'a ImageInfo,
    /// Where the visible rows go.
    pub area: Rect,
    /// Rows of the picture scrolled out above `area`.
    pub skip: u16,
    /// Size of the whole picture in cells.
    pub size: (u16, u16),
    /// Whether this thumbnail represents a playable video (draws a play badge).
    pub play_mark: bool,
    /// Whether this thumbnail represents a bridged looping GIF video (`fi.mau.gif == true`;
    /// draws `" GIF "` instead of `" ▶ "`).
    pub gif_loop: bool,
    /// A popup is open on top of the timeline.
    pub covered: bool,
}

pub fn draw_inline(frame: &mut Frame, images: &mut ImageStore, theme: &Theme, inline: Inline) {
    if inline.area.width == 0 || inline.area.height == 0 {
        return;
    }
    let inline = Inline {
        area: Rect {
            width: inline.area.width.min(inline.size.0),
            ..inline.area
        },
        ..inline
    };
    let Inline {
        info,
        area,
        skip,
        size,
        play_mark,
        gif_loop,
        covered,
    } = inline;
    images.request(info);
    if images.place_inline_picture(&info.key, area, skip, size.1, play_mark, covered) {
        // Render fallback placeholder first (a video's with its play or GIF mark) so
        // occlusion/verify restoration brings back the framed label (or the blurred
        // preview) instead of blank cells, then clear to the row background sentinel.
        placeholder(frame, images, theme, &inline, None);
        if gif_loop {
            draw_gif_loop_mark(frame, theme, area, area.bottom().saturating_sub(1));
        } else if play_mark {
            draw_play_mark(frame, theme, area, area.bottom().saturating_sub(1));
        }
        let guard = clear_browser_cells(frame, theme, area, true, None);
        images.set_last_picture_guard(guard);
        if gif_loop {
            images.set_last_picture_gif_badge();
        } else {
            images.set_last_picture_plays(info, false);
        }
        return;
    }
    if covered && images.is_inline_picture_bitmap_ready(&info.key) {
        placeholder(frame, images, theme, &inline, None);
        if gif_loop {
            draw_gif_loop_mark(frame, theme, area, area.bottom().saturating_sub(1));
        } else if play_mark {
            draw_play_mark(frame, theme, area, area.bottom().saturating_sub(1));
        }
        return;
    }
    images.place_first_frame(&info.key, false, size, covered);
    let mut badge = None;
    match images.inline(&info.key, size, covered) {
        Some(encoded) => {
            let (pending, kitty_id) = (!encoded.shown, encoded.kitty_id);
            render(frame, theme, encoded, area, skip);
            images.drew(area, skip, kitty_id);
            // The same picture can be on screen twice (a sticker sent twice). Only the
            // first copy drawn carries the data; the other refers to it and must not
            // be mistaken for a failed transmission, which would delete it.
            let carries_data = frame
                .buffer_mut()
                .cell((area.x, area.y))
                .is_some_and(|cell| cell.symbol().starts_with('\x1b'));
            if pending && carries_data {
                images.sent_inline(&info.key, area.x, area.y);
            }
            // A video's preview picture is no picture that plays by itself.
            if !play_mark && !gif_loop {
                badge = images.motion_drawn(info, false, size, covered);
            }
        }
        None => {
            let spinner = images.is_loading(&info.key).then(|| images.spinner());
            placeholder(frame, images, theme, &inline, spinner);
        }
    }
    let covered = images.rows_covered(&info.key, size).unwrap_or(size.1);
    let row = badge_row(area, skip, covered);
    if gif_loop {
        draw_gif_loop_mark(frame, theme, area, row);
    } else if play_mark {
        draw_play_mark(frame, theme, area, row);
    }
    let text = match badge {
        Some(MotionBadge::Still) => " GIF ".to_owned(),
        Some(MotionBadge::Coming) => format!(" {} GIF ", images.spinner()),
        None => return,
    };
    draw_motion_badge(frame, theme, area, row, &text);
}

/// The row for a picture's badge: the last one in `area` that the picture covers
/// completely, so that the badge does not hang over its lower edge; the last one of all if
/// there is none. `covered`: how many rows it covers, with the `skip` ones scrolled out.
fn badge_row(area: Rect, skip: u16, covered: u16) -> u16 {
    let covered = covered.saturating_sub(skip).min(area.height);
    let rows = if covered == 0 { area.height } else { covered };
    area.y + rows.saturating_sub(1)
}

/// What a picture that can move and does not has in its corner, where there is room beside
/// it: the last cells of `row`. Its first cell, which may carry the picture's data, stays
/// free as with the play mark.
fn draw_motion_badge(frame: &mut Frame, theme: &Theme, area: Rect, row: u16, text: &str) {
    let wide = u16::try_from(width(text)).unwrap_or(u16::MAX);
    if area.height >= 2 && area.width > wide {
        frame.buffer_mut().set_stringn(
            area.right() - wide,
            row,
            text,
            usize::from(wide),
            theme.style(Role::UnreadBadge),
        );
    }
}

/// The " ▶ " badge of a video's thumbnail in `area`, where it is at least 6 by 2 cells.
/// The top-left cell `(area.x, area.y)` stays untouched because Kitty anchors image
/// placement data there; the badge goes to the left end of `row`, one further down.
fn draw_play_mark(frame: &mut Frame, theme: &Theme, area: Rect, row: u16) {
    if area.height >= 2 && area.width >= 6 {
        frame
            .buffer_mut()
            .set_stringn(area.x + 1, row, " ▶ ", 3, theme.style(Role::UnreadBadge));
    }
}

/// The " GIF " badge of a bridged silent looping video (`fi.mau.gif == true`) thumbnail
/// in `area`, in place of " ▶ " where it is at least 6 by 2 cells.
fn draw_gif_loop_mark(frame: &mut Frame, theme: &Theme, area: Rect, row: u16) {
    if area.height >= 2 && area.width >= 6 {
        frame
            .buffer_mut()
            .set_stringn(area.x + 1, row, " GIF ", 5, theme.style(Role::UnreadBadge));
    }
}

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

/// Resolves the effective background of a surrounding row/bar cell so cleared browser
/// avatar cells match every row style — including `REVERSED` rows without an explicit
/// `bg` (such as `themes/terminal.toml`'s `room_active`) and `Color::Reset` cells.
fn effective_row_style(
    neighbour: Option<&ratatui::buffer::Cell>,
    surface: Option<Style>,
    theme: &Theme,
) -> (Color, Color, Modifier) {
    let base_bg = theme.style(Role::Text).bg.unwrap_or(Color::Reset);
    let base_fg = theme.style(Role::Text).fg.unwrap_or(Color::Reset);
    let (fg, bg, reversed, from_surface) = if let Some(style) = surface {
        (
            style.fg.unwrap_or(Color::Reset),
            style.bg.unwrap_or(Color::Reset),
            style.add_modifier.contains(Modifier::REVERSED),
            true,
        )
    } else if let Some(cell) = neighbour {
        (
            cell.fg,
            cell.bg,
            cell.modifier.contains(Modifier::REVERSED),
            false,
        )
    } else {
        return (Color::Reset, base_bg, Modifier::empty());
    };
    if reversed {
        if fg != Color::Reset {
            (Color::Reset, fg, Modifier::empty())
        } else if from_surface && base_fg != Color::Reset {
            (Color::Reset, base_fg, Modifier::empty())
        } else {
            // A sampled neighbour cell with `REVERSED` and `fg == Color::Reset` (or a
            // reversed surface on `terminal` / `NO_COLOR`) is rendered by ratzilla with
            // `(Reset, Reset, REVERSED)`: preserve that exact style so cleared cells match.
            (Color::Reset, Color::Reset, Modifier::REVERSED)
        }
    } else {
        let resolved = if bg == Color::Reset { base_bg } else { bg };
        (Color::Reset, resolved, Modifier::empty())
    }
}

/// Sentinel `underline_color` stamped on cells cleared for browser picture avatars.
///
/// Ratzilla's DOM backend never reads `underline_color`, the app never sets it, and
/// ratatui's `Clear` / `Cell::reset()` resets it to `Color::Reset`. Requiring this
/// sentinel in [`is_cleared_avatar_cell`] distinguishes a cleared avatar cell on
/// `terminal`/`NO_COLOR` (`" "`, `Reset`, `Reset`, empty modifiers) from a `Clear`ed
/// popup interior so `verify` never restores tile letters inside an overlapping popup.
const BROWSER_AVATAR_SENTINEL: Color = Color::Rgb(1, 2, 3);

fn is_cleared_avatar_cell(
    buffer: &ratatui::buffer::Buffer,
    x: u16,
    y: u16,
    fg: Color,
    bg: Color,
    modifier: Modifier,
) -> bool {
    buffer.cell((x, y)).is_some_and(|cell| {
        cell.symbol() == " "
            && cell.fg == fg
            && cell.bg == bg
            && cell.modifier == modifier
            && cell.underline_color == BROWSER_AVATAR_SENTINEL
    })
}

/// Clears the cells beneath a placed browser avatar or picture so the row's, bar's, or
/// modal's real effective background shows cleanly around rounded corners and behind
/// transparent sticker/avatar pixels without leaving text or half-blocks visible.
/// Returns the saved pre-clear cells and expected cleared cells for occlusion restore
/// and end-of-frame verification.
fn clear_browser_cells(
    frame: &mut Frame,
    theme: &Theme,
    area: Rect,
    prefer_left: bool,
    surface: Option<Style>,
) -> BrowserAvatarGuard {
    let frame_area = frame.area();
    let buffer = frame.buffer_mut();
    let capacity = usize::from(area.width) * usize::from(area.height);
    let mut guard = BrowserAvatarGuard {
        cells: Vec::with_capacity(capacity),
    };
    for y in area.top()..area.bottom() {
        let neighbour = if prefer_left {
            if area.left() > frame_area.left() {
                buffer.cell((area.left() - 1, y))
            } else if area.right() < frame_area.right() {
                buffer.cell((area.right(), y))
            } else {
                None
            }
        } else if area.right() < frame_area.right() {
            buffer.cell((area.right(), y))
        } else if area.left() > frame_area.left() {
            buffer.cell((area.left() - 1, y))
        } else {
            None
        };
        let (fg, bg, modifier) = effective_row_style(neighbour, surface, theme);
        for x in area.left()..area.right() {
            if let Some(cell) = buffer.cell_mut((x, y)) {
                let saved = cell.clone();
                cell.set_symbol(" ");
                cell.fg = fg;
                cell.bg = bg;
                cell.modifier = modifier;
                cell.underline_color = BROWSER_AVATAR_SENTINEL;
                guard.cells.push(SavedAvatarCell {
                    x,
                    y,
                    saved,
                    expected_fg: fg,
                    expected_bg: bg,
                    expected_modifier: modifier,
                });
            }
        }
    }
    guard
}

fn restore_cleared_cells(buffer: &mut ratatui::buffer::Buffer, restored: Vec<SavedAvatarCell>) {
    for entry in restored {
        if is_cleared_avatar_cell(
            buffer,
            entry.x,
            entry.y,
            entry.expected_fg,
            entry.expected_bg,
            entry.expected_modifier,
        ) && let Some(cell) = buffer.cell_mut((entry.x, entry.y))
        {
            *cell = entry.saved;
        }
    }
}

/// Whether the open popup hides every picture behind it. The message menu and standalone
/// Quick-React Pill do not in the browser: they dim nothing and punch CSS `clip-path`
/// cutouts out of `#avatars` (`add_overlay_cutout`, as for the completion popup and
/// timeline corner pills). Nor does the emoji picker there: it is an element of the page
/// above the pictures and their dimming, and draws nothing into the grid. In the terminal a
/// picture sent where something is drawn over it never arrives, so there they, like every
/// popup, keep untransmitted images back.
fn modal_hides_pictures(app: &App) -> bool {
    use crate::modal::Modal;

    match &app.modal {
        Some(Modal::Menu(_) | Modal::QuickReact(_) | Modal::Emoji(_)) => {
            !app.platform().is_browser()
        }
        Some(_) => true,
        None => false,
    }
}

/// Whether the pictures of the room list, the timeline and the composer are held back
/// this frame: a popup that hides them (see `modal_hides_pictures`), the help, the
/// picture viewer or a video played over the chat (in the browser).
pub fn background_covered(app: &App) -> bool {
    modal_hides_pictures(app) || app.help_open || app.images.viewer_open() || app.video_open()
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
pub(super) fn draw_emote_clipped(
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
        super::sidebar::initial(name),
        avatar_tile_style(theme, color_key),
    )
}

/// Puts an encoded picture into the frame, leaving out the first `skip` rows and
/// whatever does not fit into `area`.
#[cfg(not(target_family = "wasm"))]
fn render(frame: &mut Frame, theme: &Theme, encoded: &Encoded, area: Rect, skip: u16) {
    let position = SignedPosition {
        x: 0,
        y: -(skip.min(i16::MAX as u16) as i16),
    };
    frame.render_widget(SlicedImage::new(&encoded.protocol, position), area);
    if matches!(encoded.protocol, SlicedProtocol::Halfblocks(_)) && !theme.is_truecolor() {
        // Half blocks are 24-bit colours; bring them down where the terminal has fewer.
        let buffer = frame.buffer_mut();
        let downgrade = |color: Color| {
            if let Color::Rgb(r, g, b) = color {
                theme.color(r, g, b)
            } else {
                color
            }
        };
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                if let Some(cell) = buffer.cell_mut((x, y)) {
                    cell.fg = downgrade(cell.fg);
                    cell.bg = downgrade(cell.bg);
                }
            }
        }
    }
}

/// Puts an encoded half-block picture into the frame in the browser, leaving out the
/// first `skip` rows and clipping to `area`.
#[cfg(target_family = "wasm")]
fn render(frame: &mut Frame, theme: &Theme, encoded: &Encoded, area: Rect, skip: u16) {
    match &encoded.protocol {
        crate::images::SlicedProtocol::Halfblocks(grid) => {
            grid.render(area, skip, frame.buffer_mut(), theme);
        }
    }
}

/// What stands where a picture will be: its blurred preview, where its sender made one
/// and there are colours to draw it in, else a frame the size of the picture. Its name is
/// in the middle of either.
fn placeholder(
    frame: &mut Frame,
    images: &mut ImageStore,
    theme: &Theme,
    inline: &Inline,
    spinner: Option<&str>,
) {
    let &Inline {
        info,
        area,
        skip,
        size,
        ..
    } = inline;
    let style = theme.style(Role::Muted);
    let (cols, rows) = (usize::from(area.width), size.1);
    let label = match spinner {
        Some(spinner) => format!("{spinner} {}", info.name),
        None => info.name.clone(),
    };
    let framed = cols >= 6 && rows >= 3;
    let label_row = if framed { rows / 2 } else { 0 };
    let hash = info.blurhash.as_ref().filter(|_| theme.has_colors());
    if let Some(preview) = hash.and_then(|hash| images.preview(hash, size)) {
        let label = if framed {
            format!(" {} ", truncate(&label, cols - 4))
        } else {
            truncate(&label, cols)
        };
        let wide = u16::try_from(width(&label)).map_or(area.width, |wide| wide.min(area.width));
        let left = if framed { (area.width - wide) / 2 } else { 0 };
        // Nothing where its row is scrolled out.
        let plate = match label_row.checked_sub(skip) {
            Some(row) => Rect::new(area.x + left, area.y.saturating_add(row), wide, 1),
            None => Rect::ZERO,
        }
        .intersection(area);
        // The name is written on the background its row has, not on the preview: that is
        // the one its colour can be read on.
        let buffer = frame.buffer_mut();
        let under: Vec<_> = plate
            .positions()
            .map(|at| buffer.cell(at).cloned())
            .collect();
        preview.render(area, skip, buffer, theme);
        for (at, under) in plate.positions().zip(under) {
            if let (Some(cell), Some(under)) = (buffer.cell_mut(at), under) {
                *cell = under;
            }
        }
        frame.render_widget(Line::from(Span::styled(label, style)), plate);
        return;
    }
    for n in 0..area.height {
        let row = skip + n;
        let text = if !framed {
            if row == label_row {
                truncate(&label, cols)
            } else {
                String::new()
            }
        } else if row == 0 {
            format!("╭{}╮", "─".repeat(cols - 2))
        } else if row + 1 == rows {
            format!("╰{}╯", "─".repeat(cols - 2))
        } else if row == label_row {
            let label = truncate(&label, cols - 4);
            let fill = cols - 4 - width(&label);
            format!(
                "│ {}{label}{} │",
                " ".repeat(fill / 2),
                " ".repeat(fill - fill / 2)
            )
        } else {
            format!("│{}│", " ".repeat(cols - 2))
        };
        frame.render_widget(
            Line::from(Span::styled(text, style)),
            Rect::new(area.x, area.y + n, area.width, 1),
        );
    }
}

/// The viewer: one picture as large as the window allows. Any click closes it.
pub fn draw_viewer(frame: &mut Frame, app: &mut App, area: Rect) {
    let Some(viewer) = &app.images.viewer else {
        return;
    };
    let theme = &app.theme;
    let nav = app.viewer_nav();
    // From the gallery, the entry's own name and size: a video's, not its still
    // picture's; from the timeline, the picture's exact name, size and attachment.
    let (name, size, can_download) = if let Some(item) = app.gallery_viewed() {
        (item.name.clone(), item.size, item.attachment().is_some())
    } else if let Some(tv) = app.timeline_viewed() {
        (tv.name.clone(), tv.size, tv.attachment.is_some())
    } else {
        (
            viewer.info.name.clone(),
            viewer.info.size,
            viewer.info.attachment().is_some(),
        )
    };
    let mut title = match nav {
        Some(nav) => format!("{}/{} · {name}", nav.at, nav.of),
        None => name.clone(),
    };
    if let Some((w, h)) = viewer.original {
        title.push_str(&format!(" · {w}×{h}"));
    }
    if let Some(size) = size {
        title.push_str(&format!(" · {}", human_size(size)));
    }
    let title = truncate(&title, usize::from(area.width.saturating_sub(6)));
    // The way to the system's viewer is named: in here a picture may be only blocks.
    let open_key = app
        .keymap
        .label_in(
            crate::keymap::Context::Timeline,
            crate::action::Action::OpenExternal,
        )
        .filter(|_| crate::action::Action::OpenExternal.available_on(app.platform));
    let save_key = (!app.platform.is_browser() && can_download)
        .then(|| {
            app.keymap.label_in(
                crate::keymap::Context::Timeline,
                crate::action::Action::Save,
            )
        })
        .flatten();
    let full_hint = match (save_key, open_key) {
        (Some(save), Some(open)) => format!(" {save} download · {open} system viewer · Esc close "),
        (Some(save), None) => format!(" {save} download · Esc close "),
        (None, Some(open)) => format!(" {open} system viewer · Esc close "),
        (None, None) => " Esc close ".to_owned(),
    };
    let max_hint = usize::from(area.width.saturating_sub(2));
    // A notice (toast, or ongoing older-picture pagination) gets up to half the bottom
    // line: the hint gives way.
    let notice_text = app
        .toast
        .as_ref()
        .map(|(text, _)| text.as_str())
        .or_else(|| {
            app.viewer_loading_older()
                .then_some("Looking for older pictures…")
        });
    let max_hint = match notice_text {
        Some(text) => {
            let notice = width(&crate::text::sanitize_line(text)) + 2;
            max_hint.saturating_sub(notice.min(usize::from(area.width) / 2) + 6)
        }
        None => max_hint,
    };
    let hint = if let Some(nav) = nav {
        viewer_nav_hint(nav, save_key, open_key, max_hint)
    } else if crate::text::width(&full_hint) <= max_hint {
        full_hint
    } else if let (Some(save), Some(open)) = (save_key, open_key) {
        let short = format!(" {save} save · {open} open · Esc close ");
        if crate::text::width(&short) <= max_hint {
            short
        } else {
            " Esc close ".to_owned()
        }
    } else {
        " Esc close ".to_owned()
    };
    let hint_width = crate::text::width(&hint);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme.style(Role::OverlayBorder))
        .style(theme.style(Role::Text))
        .title(Line::from(Span::styled(
            format!(" {title} "),
            theme.style(Role::TitleFocused),
        )))
        .title_bottom(Line::from(Span::styled(hint, theme.style(Role::Muted))).right_aligned());
    // The viewer covers the status line, where a notice would be: a question before a
    // large download, how saving went, or an ongoing look for older pictures is said here.
    let block = match notice_text {
        Some(text) => {
            let room = usize::from(area.width).saturating_sub(hint_width + 8);
            let notice = truncate(&crate::text::sanitize_line(text), room);
            if notice.is_empty() {
                block
            } else {
                block.title_bottom(
                    Line::from(Span::styled(
                        format!(" {notice} "),
                        theme.style(Role::Toast),
                    ))
                    .left_aligned(),
                )
            }
        }
        None => block,
    };
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    app.hits.add(area, HitId::Backdrop);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let play = nav.is_some_and(|nav| nav.video);
    let show_buttons = (can_download || play) && inner.height >= 3 && inner.width >= 12;
    let mut pic_area = if show_buttons {
        Rect::new(inner.x, inner.y, inner.width, inner.height - 1)
    } else {
        inner
    };
    if show_buttons {
        viewer_buttons(frame, app, inner, can_download, play);
    }
    if let Some(nav) = nav
        && pic_area.width >= 4 * SIDE
    {
        pic_area = viewer_sides(frame, app, pic_area, nav);
    }

    let covered = app.modal.is_some() || app.help_open;
    let font = app.images.graphics.font;
    let size = app
        .images
        .viewer_pixels()
        .map(|pixels| fit_cells(pixels, font, (pic_area.width, pic_area.height)))
        .unwrap_or((1, 1));
    let rect = Rect::new(
        pic_area.x + (pic_area.width - size.0.min(pic_area.width)) / 2,
        pic_area.y + (pic_area.height - size.1.min(pic_area.height)) / 2,
        size.0.min(pic_area.width),
        size.1.min(pic_area.height),
    );
    if app.images.place_viewer_picture(rect, covered) {
        let guard = clear_browser_cells(
            frame,
            &app.theme,
            rect,
            false,
            Some(app.theme.style(Role::Text)),
        );
        app.images.set_last_picture_guard(guard);
        if let Some(info) = app.images.viewer_info().cloned() {
            app.images.set_last_picture_plays(&info, true);
        }
        return;
    }
    if covered && app.images.is_viewer_bitmap_ready() {
        return;
    }
    let theme = &app.theme;
    let mut sent = None;
    let mut kitty_id = None;
    let mut drawn = false;
    let info = app.images.viewer_info().cloned();
    if let Some(info) = &info {
        app.images.place_first_frame(&info.key, true, size, covered);
    }
    let message = match app.images.viewer_content(size, covered) {
        ViewerContent::Ready(encoded) => {
            render(frame, theme, encoded, rect, 0);
            kitty_id = encoded.kitty_id;
            if !encoded.shown {
                sent = Some((rect.x, rect.y));
            }
            drawn = true;
            None
        }
        ViewerContent::Loading => Some((format!("Loading {name}…"), true, Role::Muted)),
        ViewerContent::Preparing => Some(("Preparing the picture…".to_owned(), true, Role::Muted)),
        ViewerContent::Failed(reason) => Some((format!("{name}: {reason}"), false, Role::Error)),
    };
    app.images.drew(rect, 0, kitty_id);
    if let Some((x, y)) = sent {
        app.images.sent_viewer(x, y);
    }
    // Not a video's preview picture, stepped to in the gallery.
    if let Some(info) = info.filter(|_| drawn && !play) {
        app.images.motion_drawn(&info, true, size, covered);
    }
    if let Some((text, busy, role)) = message {
        let text = if busy {
            format!("{} {text}", app.images.spinner())
        } else {
            text
        };
        let text = truncate(&text, usize::from(pic_area.width));
        let line =
            Line::from(Span::styled(text, app.theme.style(role))).alignment(Alignment::Center);
        crate::ui::draw_line(
            frame.buffer_mut(),
            Rect::new(
                pic_area.x,
                pic_area.y + pic_area.height / 2,
                pic_area.width,
                1,
            ),
            &line,
        );
    }
}

/// Columns of each side of the viewer when stepping is available: what is clicked (or
/// tapped) to step to the older (`‹`) or newer (`›`) picture or video.
const SIDE: u16 = 3;

/// The viewer's hint when stepping is active: the arrows, Play for a gallery video, then
/// as much of saving as fits `max` columns; Esc returns to the gallery list (`Esc back`)
/// or straight to the chat (`Esc close`).
fn viewer_nav_hint(
    nav: ViewerNav,
    save_key: Option<&str>,
    open_key: Option<&str>,
    max: usize,
) -> String {
    let start = if nav.video {
        "← → · Enter play"
    } else {
        "← →"
    };
    let esc = if nav.from_gallery {
        "Esc back"
    } else {
        "Esc close"
    };
    // A video's Play is the system's viewer (the desktop's player) where there is
    // one: it is not named twice.
    let open_key = open_key.filter(|_| !nav.video);
    let long = [
        save_key.map(|key| format!("{key} download")),
        open_key.map(|key| format!("{key} system viewer")),
    ];
    let short = [
        save_key.map(|key| format!("{key} save")),
        open_key.map(|key| format!("{key} open")),
    ];
    let joined = |middle: &[Option<String>]| {
        let parts: Vec<&str> = std::iter::once(start)
            .chain(middle.iter().flatten().map(String::as_str))
            .chain(std::iter::once(esc))
            .collect();
        format!(" {} ", parts.join(" · "))
    };
    [
        joined(&long),
        joined(&short),
        joined(&[]),
        format!(" {esc} "),
    ]
    .into_iter()
    .find(|hint| width(hint) <= max)
    .unwrap_or_default()
}

/// The buttons on the viewer's last row, side by side: Play (a video of the
/// gallery) and Download. Where both do not fit, Download gets shorter, then Play
/// goes: Enter still plays, and Download works everywhere.
fn viewer_buttons(frame: &mut Frame, app: &mut App, inner: Rect, download: bool, play: bool) {
    const GAP: usize = 2;
    let room = usize::from(inner.width);
    let mut buttons: Vec<(&str, HitId)> = Vec::new();
    if play {
        buttons.push((" ▶ Play ", HitId::ViewerPlay));
    }
    if download {
        let label = if inner.width < 21 {
            " Download "
        } else {
            " Download original "
        };
        buttons.push((label, HitId::Do(crate::action::Action::Save)));
    }
    let total = |buttons: &[(&str, HitId)]| {
        buttons.iter().map(|(label, _)| width(label)).sum::<usize>()
            + GAP * buttons.len().saturating_sub(1)
    };
    if total(&buttons) > room
        && let Some(last) = buttons.last_mut()
        && download
    {
        last.0 = " Download ";
    }
    if total(&buttons) > room && buttons.len() > 1 {
        buttons.remove(0);
    }
    let mut x = inner.x + (room.saturating_sub(total(&buttons)) / 2) as u16;
    for (label, hit) in buttons {
        let w = width(label) as u16;
        let rect = Rect::new(x, inner.bottom() - 1, w.min(inner.right() - x), 1);
        frame.render_widget(
            Line::from(Span::styled(label, app.theme.style(Role::Pill))),
            rect,
        );
        app.hits.add(rect, hit);
        x = x.saturating_add(w + GAP as u16);
    }
}

/// The viewer's sides when stepping is active: a click or a tap on the left (`‹`) shows
/// the older picture (or video in the gallery), on the right (`›`) the newer one; a side
/// with nothing more that way is dimmed. Gives what is left for the picture.
fn viewer_sides(frame: &mut Frame, app: &mut App, area: Rect, nav: ViewerNav) -> Rect {
    let middle = area.y + area.height / 2;
    for (x, older, mark, there) in [
        (area.x, true, "‹", nav.older),
        (area.right() - SIDE, false, "›", nav.newer),
    ] {
        let role = if there {
            Role::TitleFocused
        } else {
            Role::Muted
        };
        frame.render_widget(
            Line::from(Span::styled(mark, app.theme.style(role))).alignment(Alignment::Center),
            Rect::new(x, middle, SIDE, 1),
        );
        app.hits.add(
            Rect::new(x, area.y, SIDE, area.height),
            HitId::ViewerStep(older),
        );
    }
    Rect::new(area.x + SIDE, area.y, area.width - 2 * SIDE, area.height)
}

/// Runs last in a frame: checks which picture transmissions and cleared browser avatar /
/// picture cells survived whatever was drawn after them, and has the rest of a kitty
/// picture go on beside it.
pub fn verify(frame: &mut Frame, app: &mut App) {
    let cutouts = &app.overlay_cutouts;
    let is_cutout = |x: u16, y: u16| cutouts.iter().any(|c| c.contains(x, y));
    let buffer = frame.buffer_mut();
    app.images.verify(|x, y| {
        buffer
            .cell((x, y))
            .is_some_and(|cell| cell.symbol().starts_with('\x1b'))
    });
    app.images.name_parts(buffer);
    let restored_avatars = app.images.verify_browser_avatars(
        |x, y, fg, bg, modifier| is_cleared_avatar_cell(buffer, x, y, fg, bg, modifier),
        is_cutout,
    );
    restore_cleared_cells(buffer, restored_avatars);
    let restored_pictures = app.images.verify_browser_pictures(
        |x, y, fg, bg, modifier| is_cleared_avatar_cell(buffer, x, y, fg, bg, modifier),
        is_cutout,
    );
    restore_cleared_cells(buffer, restored_pictures);
}

#[cfg(test)]
mod tests;
