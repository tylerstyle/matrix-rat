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
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    use super::*;
    use crate::images::BlurHash;
    use crate::images::testing::{decoded, kitty, remote_image};
    use crate::theme::DEFAULT_THEME;

    /// The badge of a picture that could play, for one that covers five of its six rows.
    #[test]
    fn a_badge_goes_into_a_row_that_the_picture_covers_completely() {
        let on_screen = |skip: u16, rows: u16| badge_row(Rect::new(0, 10, 9, rows), skip, 5) - 10;
        assert_eq!(on_screen(0, 6), 4);
        // Cut by the edge of the chat: below, and above.
        assert_eq!(on_screen(0, 3), 2);
        assert_eq!(on_screen(3, 3), 1);
        // None of those is on screen, or there is none at all: the last one there is.
        assert_eq!(on_screen(5, 1), 0);
        assert_eq!(badge_row(Rect::new(0, 10, 9, 2), 0, 0), 11);
        assert_eq!(badge_row(Rect::new(0, 10, 9, 0), 0, 0), 10);
    }

    /// A video's preview picture of 160x90 pixels, in cells of 10x20: it covers four rows
    /// and half of the fifth.
    #[test]
    fn a_video_preview_is_whole_beside_its_play_mark() {
        use crate::images::kitty_cells::shown_in;

        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let info = remote_image("mxc://example.org/video", Some((160, 90)));
        let mut app = App::demo();
        app.images = ImageStore::new(kitty());
        app.images.begin_frame();
        app.images.request(&info);
        app.images.on_loaded(&info.key, false, Ok(decoded(160, 90)));
        for skip in [0, 2] {
            let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
            let area = Rect::new(2, 1, 16, 5 - skip);
            terminal
                .draw(|frame| {
                    app.images.begin_frame();
                    let inline = Inline {
                        info: &info,
                        area,
                        skip,
                        size: (16, 5),
                        play_mark: true,
                        gif_loop: false,
                        covered: false,
                    };
                    draw_inline(frame, &mut app.images, &theme, inline);
                    // Something in the middle of the row above the mark's.
                    let over = Rect::new(8, area.bottom() - 3, 3, 1);
                    frame.render_widget(Clear, over);
                    verify(frame, &mut app);
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            // In the last row that the picture covers.
            let mark = area.bottom() - 2;
            assert_eq!(buffer[(4, mark)].symbol(), "▶");
            let id = shown_in(buffer, area.x, area.y).unwrap().0;
            let mut parts = 0;
            for at in area.positions() {
                if let Some(shown) = shown_in(buffer, at.x, at.y) {
                    let row = usize::from(at.y - area.y + skip);
                    assert_eq!(shown, (id, row, usize::from(at.x - area.x)), "at {at:?}");
                    parts += 1;
                }
            }
            assert_eq!(parts, usize::from(area.width * area.height) - 3 - 3);
        }
    }

    /// Draws the picture at both places, then checks the frame as `verify` does.
    /// Gives the number of cells that carry a transmission.
    fn draw_twice(
        terminal: &mut Terminal<TestBackend>,
        images: &mut ImageStore,
        info: &ImageInfo,
        at: [Rect; 2],
    ) -> usize {
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        images.begin_frame();
        terminal
            .draw(|frame| {
                for area in at {
                    let inline = Inline {
                        info,
                        area,
                        skip: 0,
                        size: (area.width, area.height),
                        play_mark: false,
                        covered: false,
                        gif_loop: false,
                    };
                    draw_inline(frame, images, &theme, inline);
                }
                let buffer = frame.buffer_mut();
                images.verify(|x, y| {
                    buffer
                        .cell((x, y))
                        .is_some_and(|cell| cell.symbol().starts_with('\x1b'))
                });
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .iter()
            .filter(|cell| cell.symbol().starts_with('\x1b'))
            .count()
    }

    #[test]
    fn a_picture_on_screen_twice_is_sent_once_and_kept() {
        // A sticker sent twice: two messages with the same picture.
        let info = remote_image("mxc://example.org/sticker", Some((160, 100)));
        let mut images = ImageStore::new(kitty());
        images.begin_frame();
        images.request(&info);
        images.on_loaded(&info.key, false, Ok(decoded(160, 100)));
        let mut terminal = Terminal::new(TestBackend::new(40, 20)).unwrap();
        let at = [Rect::new(2, 1, 16, 5), Rect::new(2, 10, 16, 5)];

        // The first copy carries the picture and the second refers to it: the terminal
        // keeps what it was sent.
        assert_eq!(draw_twice(&mut terminal, &mut images, &info, at), 1);
        assert!(images.cleanup_sequence(false).is_empty());
        // And it is not sent again.
        for _ in 0..2 {
            assert_eq!(draw_twice(&mut terminal, &mut images, &info, at), 0);
            assert!(images.cleanup_sequence(false).is_empty());
        }
    }

    /// The example of the BlurHash specification.
    const HASH: &str = "LlMF%n00%#MwS|WCWEM{R*bbWBbH";

    /// A picture whose sender gave a blurred preview.
    fn blurred(key: &str, dimensions: (u32, u32)) -> ImageInfo {
        ImageInfo {
            blurhash: BlurHash::parse(HASH),
            ..remote_image(key, Some(dimensions))
        }
    }

    /// One frame with `info` in it, over a selected row, and what is then in the window.
    fn frame_with(images: &mut ImageStore, theme: &Theme, inline: Inline) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        images.begin_frame();
        terminal
            .draw(|frame| {
                let row = Rect {
                    x: 0,
                    width: 60,
                    ..inline.area
                };
                frame
                    .buffer_mut()
                    .set_style(row, theme.style(Role::MessageSelected));
                draw_inline(frame, images, theme, inline);
            })
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn row_of(buffer: &Buffer, area: Rect, row: u16) -> String {
        (area.left()..area.right())
            .map(|x| buffer[(x, area.y + row)].symbol())
            .collect()
    }

    /// The cells of `area` that are the preview's own, wherever it is drawn: coloured
    /// upper halves, as what its hash decodes to.
    fn of_the_preview(buffer: &Buffer, area: Rect, skip: u16, size: (u16, u16)) -> usize {
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let mut wanted = Buffer::empty(buffer.area);
        ImageStore::new(crate::images::Graphics::off())
            .preview(&BlurHash::parse(HASH).unwrap(), size)
            .unwrap()
            .render(area, skip, &mut wanted, &theme);
        area.positions()
            .filter(|at| {
                let (is, wanted) = (&buffer[*at], &wanted[*at]);
                is.symbol() == "▀" && (is.fg, is.bg) == (wanted.fg, wanted.bg)
            })
            .count()
    }

    #[test]
    fn a_blurred_preview_stands_where_a_picture_will_be() {
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let info = blurred("mxc://example.org/photo", (320, 240));
        let plain = remote_image("mxc://example.org/plain", Some((320, 240)));
        let area = Rect::new(2, 1, 20, 7);
        let inline = |info, play_mark| Inline {
            info,
            area,
            skip: 0,
            size: (20, 7),
            play_mark,
            covered: false,
            gif_loop: false,
        };
        for graphics in [kitty(), crate::images::Graphics::halfblocks()] {
            let mut images = ImageStore::new(graphics);
            let buffer = frame_with(&mut images, &theme, inline(&info, false));
            // It is still asked for, once.
            assert_eq!(images.take_requests().len(), 1);
            // The name with its loading indicator in the middle, on the background of its
            // row (a selected one here), and the preview everywhere else.
            assert_eq!(row_of(&buffer, area, 3), "▀▀▀▀ ⠋ cat.png ▀▀▀▀▀");
            for x in 6..17 {
                let cell = &buffer[(x, 4)];
                assert_eq!(cell.bg, theme.style(Role::MessageSelected).bg.unwrap());
                assert_eq!(cell.fg, theme.style(Role::Muted).fg.unwrap());
            }
            assert_eq!(of_the_preview(&buffer, area, 0, (20, 7)), 20 * 7 - 11);
            // Nothing beside it.
            assert_eq!(buffer[(1, 1)].symbol(), " ");
            assert_eq!(buffer[(22, 1)].symbol(), " ");
            assert_eq!(buffer[(2, 8)].symbol(), " ");
            // A video's play mark is drawn over it.
            let buffer = frame_with(&mut images, &theme, inline(&info, true));
            assert_eq!(row_of(&buffer, area, 6), "▀ ▶ ▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀");
            // Without one, the frame.
            let buffer = frame_with(&mut images, &theme, inline(&plain, false));
            assert_eq!(row_of(&buffer, area, 0), "╭──────────────────╮");
            assert_eq!(row_of(&buffer, area, 3), "│    ⠋ cat.png     │");
        }
    }

    /// Partly scrolled out at the top, the rest of the preview is what is seen, not a
    /// smaller one; and what is too small for a frame has its name at the start.
    #[test]
    fn a_blurred_preview_is_cut_off_where_the_picture_would_be() {
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let info = blurred("mxc://example.org/photo", (320, 240));
        let mut images = ImageStore::new(kitty());
        for (skip, height, names) in [(2, 5, 1), (3, 4, 1), (4, 3, 0), (6, 1, 0), (0, 3, 0)] {
            let area = Rect::new(2, 1, 20, height);
            let inline = Inline {
                info: &info,
                area,
                skip,
                size: (20, 7),
                play_mark: false,
                covered: false,
                gif_loop: false,
            };
            let buffer = frame_with(&mut images, &theme, inline);
            let whole = usize::from(20 * height);
            assert_eq!(
                of_the_preview(&buffer, area, skip, (20, 7)),
                whole - 11 * names,
                "{skip} rows scrolled out"
            );
            let screen: String = (0..height).map(|row| row_of(&buffer, area, row)).collect();
            assert_eq!(screen.contains(" ⠋ cat.png "), names == 1);
        }
        for (size, first) in [
            ((4, 3), "⠋ c…"),
            ((20, 2), "⠋ cat.png▀▀▀▀▀▀▀▀▀▀▀"),
            ((1, 1), "…"),
        ] {
            let area = Rect::new(2, 1, size.0, size.1);
            let inline = Inline {
                info: &info,
                area,
                skip: 0,
                size,
                play_mark: false,
                covered: false,
                gif_loop: false,
            };
            let buffer = frame_with(&mut images, &theme, inline);
            assert_eq!(row_of(&buffer, area, 0), first);
            let below = Rect::new(2, 2, size.0, size.1 - 1);
            assert_eq!(
                of_the_preview(&buffer, below, 1, size),
                usize::from(size.0 * (size.1 - 1))
            );
        }
    }

    /// Gone with the first frame the picture is in, and back when the cache lets go of
    /// the picture's pixels: the preview is the message's, not the cache's.
    #[test]
    fn the_blurred_preview_comes_back_when_the_cache_drops_the_picture() {
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let info = blurred("mxc://example.org/photo", (640, 480));
        let area = Rect::new(2, 1, 20, 7);
        let mut images = ImageStore::new(kitty());
        let shown = |images: &mut ImageStore| {
            let inline = Inline {
                info: &info,
                area,
                skip: 0,
                size: (20, 7),
                play_mark: false,
                covered: false,
                gif_loop: false,
            };
            let buffer = frame_with(images, &theme, inline);
            (
                of_the_preview(&buffer, area, 0, (20, 7)),
                buffer[(2, 1)].symbol().starts_with('\x1b'),
            )
        };
        assert_eq!(shown(&mut images), (129, false));
        images.on_loaded(&info.key, false, Ok(decoded(640, 480)));
        assert_eq!(shown(&mut images), (0, true));
        images.take_requests();

        // Others, until its pixels had to go: 64 MiB hold some fifty of this size.
        for n in 0..80 {
            let other = remote_image(&format!("mxc://example.org/{n}"), Some((640, 480)));
            images.begin_frame();
            images.request(&other);
            images.on_loaded(&other.key, false, Ok(decoded(640, 480)));
        }
        images.take_requests();
        assert_eq!(shown(&mut images), (129, false));
        // It is on its way again, and there again when it arrives.
        assert_eq!(images.take_requests().len(), 1);
        images.on_loaded(&info.key, false, Ok(decoded(640, 480)));
        assert_eq!(shown(&mut images), (0, true));
    }

    /// Fewer colours: the nearest of them. None at all: the frame, since cells that differ
    /// in nothing but their colours would say nothing.
    #[test]
    fn a_blurred_preview_keeps_to_the_colours_there_are() {
        let info = blurred("mxc://example.org/photo", (320, 240));
        let area = Rect::new(2, 1, 20, 7);
        let inline = || Inline {
            info: &info,
            area,
            skip: 0,
            size: (20, 7),
            play_mark: false,
            covered: false,
            gif_loop: false,
        };
        let mut images = ImageStore::new(crate::images::Graphics::halfblocks());
        let mut theme = Theme::builtin(DEFAULT_THEME).unwrap();
        theme.downgrade_to_256();
        let buffer = frame_with(&mut images, &theme, inline());
        assert_eq!(row_of(&buffer, area, 0), "▀".repeat(20));
        for at in area.positions() {
            let cell = &buffer[at];
            assert!(!matches!(cell.fg, Color::Rgb(..)) && !matches!(cell.bg, Color::Rgb(..)));
        }
        let mut theme = Theme::builtin(DEFAULT_THEME).unwrap();
        theme.strip_colors();
        let buffer = frame_with(&mut images, &theme, inline());
        assert_eq!(row_of(&buffer, area, 0), "╭──────────────────╮");
        assert_eq!(row_of(&buffer, area, 3), "│    ⠋ cat.png     │");
    }

    /// In the browser the picture's canvas lies over the cells: they are empty while it is
    /// there, and hold the preview where something covers it.
    #[test]
    fn in_the_browser_the_blurred_preview_is_what_a_covered_picture_leaves() {
        use crate::matrix::MatrixEvent;
        use crate::platform::Platform;

        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
        let info = blurred("mxc://example.org/photo", (320, 240));
        let area = Rect::new(4, 2, 20, 6);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut shown = |app: &mut App, covered: bool, over: Option<Rect>| {
            terminal
                .draw(|frame| {
                    app.images.begin_frame();
                    app.overlay_cutouts.clear();
                    let inline = Inline {
                        info: &info,
                        area,
                        skip: 0,
                        size: (20, 6),
                        play_mark: false,
                        covered,
                        gif_loop: false,
                    };
                    draw_inline(frame, &mut app.images, &app.theme, inline);
                    if let Some(over) = over {
                        crate::ui::add_overlay_cutout(frame, app, over);
                    }
                    verify(frame, app);
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            (
                of_the_preview(buffer, area, 0, (20, 6)),
                app.picture_placements().len(),
            )
        };
        // Loading: with the name and its indicator on it.
        assert_eq!(shown(&mut app, false, None), (120 - 11, 0));
        let _ = app.images.take_requests();
        app.on_matrix(MatrixEvent::ImageBytes {
            key: info.key.clone(),
            full: false,
            bytes: vec![1, 2, 3],
            mime: "image/png",
            original: (320, 240),
            target: (320, 240),
            moves: false,
            from_full: false,
        });
        let requests = app.take_os_requests();
        let [crate::app::OsRequest::DecodeImage { id, .. }] = requests.as_slice() else {
            panic!("expected DecodeImage");
        };
        app.on_browser_image_decoded(*id, Ok((320, 240)));
        assert_eq!(shown(&mut app, false, None), (0, 1));
        // Covered flag: no canvas, the preview with the name alone.
        assert_eq!(shown(&mut app, true, None), (120 - 9, 0));
        // Partially covered by a cutout: canvas stays mounted behind `#avatars` clip-path.
        let partial = Rect::new(10, 4, 15, 5);
        assert_eq!(shown(&mut app, false, Some(partial)), (0, 1));
        // Wholly covered by a cutout: canvas drops and the preview with the name comes back.
        assert_eq!(shown(&mut app, false, Some(area)), (120 - 9, 0));
    }

    /// An app with one message, `message`, open in a window of 80 by 24.
    fn app_with(graphics: crate::images::Graphics, message: crate::model::Message) -> App {
        use crate::model::{Room, RoomKind};
        let mut app = App::demo();
        app.images = ImageStore::new(graphics);
        let mut room = Room::new("!pictures", "Pictures", RoomKind::Room);
        room.messages = vec![message];
        app.rooms = vec![room];
        app.active = 0;
        app
    }

    fn message_with(info: ImageInfo) -> crate::model::Message {
        crate::model::Message {
            id: "1".into(),
            item: Some(crate::model::ItemRef::Event("$1".into())),
            sender: "alice".into(),
            sender_id: Some("@alice:example.org".into()),
            time: "10:00".into(),
            day: "Today".into(),
            body: "🖼  cat.png".into(),
            image: Some(info),
            ..Default::default()
        }
    }

    fn window(app: &mut App) -> (String, Buffer) {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        (
            format!("{}", terminal.backend()),
            terminal.backend().buffer().clone(),
        )
    }

    /// Whatever shows no picture shows no blurred one: that would still tell something of
    /// what is in it. (Someone ignored has no messages at all, and a deleted message no
    /// picture any more: see `matrix::rooms::reuse`.)
    #[test]
    fn a_picture_that_is_not_shown_has_no_blurred_preview_either() {
        use crate::images::Graphics;
        use crate::model::{Attachment, MediaKind, MsgKind};

        let info = blurred("mxc://example.org/photo", (320, 240));
        // As it is while it loads, so that the rest says something.
        let (screen, _) = window(&mut app_with(kitty(), message_with(info.clone())));
        assert!(screen.contains("▀▀▀▀"), "{screen}");

        // Pictures are off: the line that names it.
        let mut app = app_with(Graphics::off(), message_with(info.clone()));
        let (screen, _) = window(&mut app);
        assert!(!screen.contains('▀'), "{screen}");
        assert!(screen.contains("cat.png"), "{screen}");
        assert!(app.images.take_requests().is_empty());

        // It could not be had, or was too large to fetch: the line that says so.
        for video in [false, true] {
            let mut message = message_with(info.clone());
            if video {
                message.file = Some(Attachment {
                    key: "mxc://example.org/clip".into(),
                    name: "clip.mp4".into(),
                    size: Some(4_096),
                    kind: MediaKind::Video,
                    source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
                        "mxc://example.org/clip".into(),
                    )),
                    audio: None,
                    mime: None,
                    gif_loop: false,
                });
            }
            let mut app = app_with(kitty(), message);
            let (screen, _) = window(&mut app);
            assert!(screen.contains('▀'), "{screen}");
            app.images.on_loaded(&info.key, false, Err("gone".into()));
            let (screen, _) = window(&mut app);
            assert!(!screen.contains('▀'), "{screen}");
        }

        // Deleted: only that it was.
        let mut deleted = message_with(info.clone());
        deleted.kind = MsgKind::Redacted;
        deleted.body = "Message deleted".into();
        let (screen, _) = window(&mut app_with(kitty(), deleted));
        assert!(!screen.contains('▀'), "{screen}");
        assert!(screen.contains("Message deleted"), "{screen}");
    }

    /// The whole window: a picture on its way, one a video's, and the same scrolled up so
    /// that its first rows are out of sight; then one too flat for a frame.
    #[test]
    fn blurred_previews_in_the_window_80x24() {
        use crate::model::{Attachment, MediaKind};

        let picture = message_with(blurred("mxc://example.org/photo", (320, 240)));
        let mut app = app_with(kitty(), picture);
        insta::assert_snapshot!("blurred_preview_80x24", window(&mut app).0);

        let mut video = message_with(blurred("mxc://example.org/poster", (640, 360)));
        video.file = Some(Attachment {
            key: "mxc://example.org/clip".into(),
            name: "clip.mp4".into(),
            size: Some(4_096),
            kind: MediaKind::Video,
            source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
                "mxc://example.org/clip".into(),
            )),
            audio: None,
            mime: None,
            gif_loop: false,
        });
        video.body = "🎞  clip.mp4 · 4 kB".into();
        let mut app = app_with(kitty(), video);
        insta::assert_snapshot!("blurred_preview_of_a_video_80x24", window(&mut app).0);

        // Text after it that leaves no room for all of it.
        let picture = message_with(blurred("mxc://example.org/photo", (320, 240)));
        let mut app = app_with(kitty(), picture);
        let lines: Vec<String> = (1..=14).map(|n| format!("line {n}")).collect();
        let text = crate::model::Message {
            id: "2".into(),
            item: Some(crate::model::ItemRef::Event("$2".into())),
            image: None,
            body: lines.join("\n"),
            ..app.rooms[0].messages[0].clone()
        };
        app.rooms[0].messages.push(text);
        insta::assert_snapshot!("blurred_preview_scrolled_out_80x24", window(&mut app).0);

        let flat = message_with(blurred("mxc://example.org/banner", (1600, 40)));
        let mut app = app_with(kitty(), flat);
        insta::assert_snapshot!("blurred_preview_unframed_80x24", window(&mut app).0);
    }

    #[test]
    fn browser_draw_places_room_user_composer_modal_avatars_and_hides_under_overlays() {
        use crate::action::Action;
        use crate::images::AvatarKind;
        use crate::matrix::{MatrixEvent, OwnProfile};
        use crate::model::RoomKind;
        use crate::platform::Platform;

        let mut app = App::demo();
        app.set_platform(Platform::Browser);

        const ROOM_URL: &str = "mxc://example.org/group-room";
        const USER_URL: &str = "mxc://example.org/dm-person";
        const OWN_URL: &str = "mxc://example.org/own-avatar";

        // Assign avatars to a group room, a direct chat (Person), and own profile.
        let room_idx = app
            .rooms
            .iter()
            .position(|r| !r.direct && r.kind != RoomKind::Person)
            .expect("demo has a group room");
        let dm_idx = app
            .rooms
            .iter()
            .position(|r| r.direct || r.kind == RoomKind::Person)
            .expect("demo has a direct chat");
        app.rooms[room_idx].avatar = Some(ROOM_URL.into());
        app.rooms[dm_idx].avatar = Some(USER_URL.into());
        app.own_profile = Some(OwnProfile {
            display_name: Some("Alice".into()),
            avatar: Some(OWN_URL.into()),
            ..OwnProfile::default()
        });

        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

        // First draw queues avatar downloads; initial tiles remain intact in the grid.
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert!(app.avatar_placements().is_empty());
        let queued = app.images.take_avatar_requests();
        assert!(queued.contains(&ROOM_URL.to_owned()), "{queued:?}");
        assert!(queued.contains(&USER_URL.to_owned()), "{queued:?}");
        assert!(queued.contains(&OWN_URL.to_owned()), "{queued:?}");

        // Deliver header-verified browser avatars through the normal MatrixEvent path.
        for url in [ROOM_URL, USER_URL, OWN_URL] {
            app.on_matrix(MatrixEvent::AvatarBytes {
                url: url.into(),
                bytes: vec![0x89, b'P', b'N', b'G'],
                mime: "image/png",
                original: (96, 96),
            });
        }

        // Second draw places all three avatars with the right shapes and clears their tiles.
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let placements = app.avatar_placements().to_vec();
        assert_eq!(placements.len(), 3, "{placements:?}");
        let room_p = placements
            .iter()
            .find(|p| p.kind == AvatarKind::Room)
            .expect("group room placement");
        assert_eq!((room_p.width, room_p.height), (2, 1));
        assert_eq!(
            placements
                .iter()
                .filter(|p| p.kind == AvatarKind::User)
                .count(),
            2
        );
        // Placed tile cells are cleared to spaces so rounded corners do not show the bold
        // initial underneath.
        let buf = terminal.backend().buffer();
        for p in &placements {
            for x in p.x..p.x + p.width {
                assert_eq!(buf[(x, p.y)].symbol(), " ");
            }
        }

        // Help hides every background placement.
        app.perform(Action::ToggleHelp);
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert!(app.avatar_placements().is_empty());
        app.perform(Action::ToggleHelp);
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert_eq!(app.avatar_placements().len(), 3);

        // Picture viewer hides every background placement and restores them when closed.
        app.images.open_viewer(&remote_image(
            "mxc://example.org/viewer-pic",
            Some((64, 64)),
        ));
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert!(app.avatar_placements().is_empty());
        app.images.close_viewer();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert_eq!(app.avatar_placements().len(), 3);

        // Settings modal hides every background placement.
        app.perform(Action::OpenSettings);
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert!(app.avatar_placements().is_empty());
        app.modal = None;

        // OwnProfile modal hides background placements but places its OWN user avatar.
        app.perform(Action::Setting(crate::modal::Setting::Profile));
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let modal_placements = app.avatar_placements().to_vec();
        assert_eq!(modal_placements.len(), 1, "{modal_placements:?}");
        assert_eq!(modal_placements[0].kind, AvatarKind::User);
        app.modal = None;

        // With room previews on, sidebar avatars span 4×2 cells.
        app.room_previews = true;
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let preview_room = app
            .avatar_placements()
            .iter()
            .find(|p| p.kind == AvatarKind::Room)
            .expect("room preview placement");
        assert_eq!((preview_room.width, preview_room.height), (4, 2));
        assert_eq!(preview_room.total_rows, 2);
        assert_eq!(preview_room.skip, 0);
    }

    #[test]
    fn browser_message_menu_hides_only_the_pictures_under_it() {
        use crate::action::Action;
        use crate::images::AvatarPlacement;
        use crate::input::{InputEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        use crate::matrix::MatrixEvent;
        use crate::modal::Modal;
        use crate::platform::Platform;

        // Every room in the list has a picture.
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        let urls: Vec<String> = (0..app.rooms.len())
            .map(|n| format!("mxc://example.org/room-{n}"))
            .collect();
        for (room, url) in app.rooms.iter_mut().zip(&urls) {
            room.avatar = Some(url.clone());
        }
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut draw = |app: &mut App| {
            terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
            terminal.backend().buffer().clone()
        };
        draw(&mut app);
        for url in &urls {
            app.on_matrix(MatrixEvent::AvatarBytes {
                url: url.clone(),
                bytes: vec![0x89, b'P', b'N', b'G'],
                mime: "image/png",
                original: (96, 96),
            });
        }
        draw(&mut app);
        let before = app.avatar_placements().to_vec();
        assert!(before.len() >= 4, "{before:?}");
        let cells = |p: &AvatarPlacement| Rect::new(p.x, p.y, p.width, p.height);

        // A right click (a long press on a phone) on the top room's picture: its menu
        // opens below, over the pictures of the rooms under it.
        let top = before.iter().min_by_key(|p| (p.y, p.x)).copied().unwrap();
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: top.x,
            row: top.y,
            modifiers: KeyModifiers::NONE,
        }));
        let buffer = draw(&mut app);
        let Some(Modal::Menu(menu)) = &app.modal else {
            panic!("no menu: {:?}", app.modal);
        };
        let (rect, _) = menu.place(app.screen).unwrap();
        assert!(
            before.iter().any(|p| cells(p).intersects(rect)),
            "the menu {rect:?} covers no picture: {before:?}"
        );
        // Partially covered avatars stay mounted and rely on the menu cutout; any avatar
        // 100% covered by the menu is dropped; untouched avatars stay as they were.
        let cutouts = app.overlay_cutouts();
        assert!(
            cutouts.iter().any(|c| c.contains(rect.x, rect.y)),
            "menu rect {rect:?} must be recorded in overlay_cutouts: {cutouts:?}"
        );
        let after = app.avatar_placements().to_vec();
        let mut saw_clipped = false;
        let mut saw_dropped = false;
        for p in &before {
            let fully_cut = cells(p)
                .positions()
                .all(|pos| cutouts.iter().any(|c| c.contains(pos.x, pos.y)));
            let intersects = cells(p).intersects(rect);
            let kept = after.iter().any(|q| cells(q) == cells(p) && q.id == p.id);
            if fully_cut {
                assert!(!kept, "100%-covered avatar {p:?} must be dropped");
                saw_dropped = true;
            } else {
                assert!(
                    kept,
                    "uncovered or partially covered avatar {p:?} must stay placed: {after:?}"
                );
                if intersects {
                    saw_clipped = true;
                }
            }
        }
        assert!(
            saw_clipped || saw_dropped,
            "expected menu {rect:?} to overlap at least one avatar: {before:?}"
        );
        assert_eq!(buffer[(rect.x, rect.y)].symbol(), "╭");
        assert!(!background_covered(&app));
        // In the terminal the menu keeps them all back, as every popup does: a picture
        // sent where something is drawn over it never arrives. (Only that is asked here: a
        // store that is told of it forgets the pictures of the page.)
        app.platform = Platform::Terminal;
        assert!(background_covered(&app));
        app.platform = Platform::Browser;

        // Closed, cutouts clear and every picture is back.
        app.modal = None;
        draw(&mut app);
        assert!(app.overlay_cutouts().is_empty());
        assert_eq!(app.avatar_placements().len(), before.len());

        // The emoji picker is an element of the page over the pictures: they stay, dimmed
        // with everything else and standing still. In the terminal it is drawn over them.
        app.modal = Some(Modal::Emoji(crate::modal::EmojiPicker::default()));
        assert!(!background_covered(&app));
        draw(&mut app);
        assert_eq!(app.avatar_placements().len(), before.len());
        assert!(!app.pictures_may_move());
        app.platform = Platform::Terminal;
        assert!(background_covered(&app));
        app.platform = Platform::Browser;

        // A popup that dims what lies behind it still hides them all and adds no cutouts.
        app.modal = None;
        app.perform(Action::OpenSettings);
        assert!(background_covered(&app));
        draw(&mut app);
        assert!(app.avatar_placements().is_empty());
        assert!(app.overlay_cutouts().is_empty());
    }

    #[test]
    fn browser_message_menu_hides_only_the_timeline_pictures_under_it_play_mark_and_all() {
        use matrix_sdk::ruma::events::room::MediaSource;
        use matrix_sdk::ruma::mxc_uri;

        use crate::app::OsRequest;
        use crate::images::{PictureKind, PicturePlacement};
        use crate::input::{InputEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        use crate::matrix::MatrixEvent;
        use crate::modal::Modal;
        use crate::model::{Attachment, MediaKind, Message, Room, RoomKind, SendState};
        use crate::platform::Platform;

        // A picture, a video with its thumbnail and another picture, then some talk.
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_browser_metrics(9.0, 18.0, 1.0, (900.0, 720.0));
        let pictures = [
            remote_image("mxc://example.org/menu-above", Some((216, 54))),
            remote_image("mxc://example.org/menu-thumb", Some((216, 72))),
            remote_image("mxc://example.org/menu-below", Some((216, 54))),
        ];
        let mut room = Room::new("!menu:example.org", "menu", RoomKind::Room);
        for i in 0..10 {
            room.messages.push(Message {
                id: format!("m-{i}"),
                state: SendState::Sent,
                sender: "alice".into(),
                time: "10:00".into(),
                day: "Today".into(),
                body: format!("message {i}"),
                ..Message::default()
            });
        }
        for (message, info) in room.messages[1..].iter_mut().zip(&pictures) {
            message.image = Some(info.clone());
        }
        room.messages[2].body = "🎞  clip.mp4 · 1:05 · 4 MB".to_owned();
        room.messages[2].file = Some(Attachment {
            key: "mxc://example.org/menu-video".into(),
            name: "clip.mp4".into(),
            size: Some(4_000_000),
            kind: MediaKind::Video,
            source: Box::new(MediaSource::Plain(
                mxc_uri!("mxc://example.org/menu-video").to_owned(),
            )),
            audio: None,
            mime: None,
            gif_loop: false,
        });
        app.rooms = vec![room];
        app.active = 0;

        let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
        let mut draw = |app: &mut App| {
            terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
            terminal.backend().buffer().clone()
        };
        draw(&mut app);
        let _ = app.images.take_requests();
        for info in &pictures {
            let size = info.dimensions.unwrap();
            app.on_matrix(MatrixEvent::ImageBytes {
                key: info.key.clone(),
                full: false,
                bytes: vec![1, 2, 3],
                mime: "image/png",
                original: size,
                target: size,
                moves: false,
                from_full: false,
            });
            let requests = app.take_os_requests();
            let [OsRequest::DecodeImage { id, .. }] = requests.as_slice() else {
                panic!("expected DecodeImage: {requests:?}");
            };
            app.on_browser_image_decoded(*id, Ok(size));
        }
        draw(&mut app);
        let before = app.picture_placements().to_vec();
        assert_eq!(before.len(), 3, "{before:?}");
        let mut from_the_top = before.clone();
        from_the_top.sort_by_key(|p| p.y);
        let [above, video, below]: [PicturePlacement; 3] = from_the_top.try_into().unwrap();
        assert_eq!(video.kind, PictureKind::Inline { play_mark: true });

        // A right click (a long press on a phone) on the video's top row, well inside
        // it: the menu opens below, over the rest of the video and the picture after it.
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: video.x + 8,
            row: video.y,
            modifiers: KeyModifiers::NONE,
        }));
        let buffer = draw(&mut app);
        let Some(Modal::Menu(menu)) = &app.modal else {
            panic!("no menu: {:?}", app.modal);
        };
        let (rect, _) = menu.place(app.screen).unwrap();
        let pill = menu
            .quick_react
            .as_ref()
            .and_then(|slots| {
                crate::menu::Menu::place_quick_react(
                    app.screen,
                    slots.len(),
                    menu.anchor,
                    Some(rect),
                )
            })
            .expect("Quick-React Pill fits above menu");
        assert!(video.rect().intersects(rect), "{rect:?} {video:?}");
        assert!(below.rect().intersects(rect), "{rect:?} {below:?}");
        assert!(above.rect().intersects(pill), "{pill:?} {above:?}");
        // On the browser, the floating Quick-React Pill renders as a native HTML toolbar
        // (`#quick-react-pill` at z-index: 5 above `#avatars`, needing no rectangular
        // cutout that would notch its rounded corners). The TUI context menu IS recorded
        // as a disjoint cutout; any picture with >= 1 uncovered cell stays mounted
        // (clipped by `#avatars`), while any 100%-covered picture is dropped.
        let qr = app
            .browser_quick_react()
            .expect("browser quick-react pill snapshot");
        assert!(!qr.standalone);
        assert_eq!(qr.rect, (pill.x, pill.y, pill.width, pill.height));
        assert!(menu.quick_react_shown);
        let cutouts = app.overlay_cutouts();
        assert!(!cutouts.is_empty(), "expected menu cutout: {cutouts:?}");
        for i in 0..cutouts.len() {
            let ri = Rect::new(
                cutouts[i].x,
                cutouts[i].y,
                cutouts[i].width,
                cutouts[i].height,
            );
            for c in &cutouts[i + 1..] {
                let rj = Rect::new(c.x, c.y, c.width, c.height);
                assert!(
                    ri.intersection(rj).is_empty(),
                    "cutouts must be disjoint: {ri:?} vs {rj:?}"
                );
            }
        }
        assert!(cutouts.iter().any(|c| c.contains(rect.x, rect.y)));
        assert!(!cutouts.iter().any(|c| c.contains(pill.x, pill.y)));
        let after = app.picture_placements().to_vec();
        for p in &before {
            let fully_cut = p
                .rect()
                .positions()
                .all(|pos| cutouts.iter().any(|c| c.contains(pos.x, pos.y)));
            let kept = after.iter().any(|q| q.id == p.id && q.rect() == p.rect());
            assert_eq!(
                kept, !fully_cut,
                "picture {p:?} fully_cut={fully_cut} kept={kept} cutouts={cutouts:?}"
            );
        }
        assert!(
            rect.x > video.x + 3 && after.iter().any(|q| q.id == video.id),
            "partially covered video must stay mounted: {after:?} {rect:?} {video:?}"
        );
        assert_eq!(buffer[(rect.x, rect.y)].symbol(), "╭");
        // Uncovered cells on the video's left stay cleared for the canvas overlay.
        assert_eq!(buffer[(video.x, video.y)].symbol(), " ");
        assert_eq!(
            buffer[(video.x, video.y)].underline_color,
            BROWSER_AVATAR_SENTINEL
        );

        // Closed, cutouts clear and every picture is back.
        app.modal = None;
        draw(&mut app);
        assert!(app.overlay_cutouts().is_empty());
        assert_eq!(app.picture_placements(), before.as_slice());
    }

    #[test]
    fn browser_avatar_clear_uses_effective_background_for_highlighted_reversed_and_underlined_rows()
    {
        use crate::action::Pane;
        use crate::matrix::MatrixEvent;
        use crate::platform::Platform;

        // 1. `themes/terminal.toml`: `room_active` is `{ fg = blue, bold, reversed }` (no bg)
        //    and `room_cursor` is `{ bold, underline }` (no bg).
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.theme = Theme::builtin("terminal").expect("terminal theme exists");
        app.room_previews = false;
        app.focus = Pane::Sidebar;

        let active_idx = app.active;
        let other_idx = (active_idx + 1) % app.rooms.len();
        let third_idx = (active_idx + 2) % app.rooms.len();
        let urls = [
            "mxc://example.org/term-active",
            "mxc://example.org/term-cursor",
            "mxc://example.org/term-plain",
        ];
        app.rooms[active_idx].avatar = Some(urls[0].into());
        app.rooms[other_idx].avatar = Some(urls[1].into());
        app.rooms[third_idx].avatar = Some(urls[2].into());
        // Put cursor on `other_idx` so `active_idx` is reversed, `other_idx` is underlined,
        // and `third_idx` is plain.
        app.sidebar.cursor = other_idx;

        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        for url in urls {
            app.on_matrix(MatrixEvent::AvatarBytes {
                url: url.into(),
                bytes: vec![0x89, b'P', b'N', b'G'],
                mime: "image/png",
                original: (64, 64),
            });
        }
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let placements = app.avatar_placements().to_vec();
        assert_eq!(placements.len(), 3, "{placements:?}");

        let buf = terminal.backend().buffer();
        // Identify each placed row by its neighbour cell's style.
        let mut saw_reversed_blue = false;
        let mut saw_underlined = false;
        let mut saw_plain = false;
        for p in &placements {
            let neighbour = &buf[(p.x + p.width, p.y)];
            for x in p.x..p.x + p.width {
                let cell = &buf[(x, p.y)];
                assert_eq!(cell.symbol(), " ");
                if neighbour.modifier.contains(Modifier::REVERSED) {
                    assert_eq!(
                        cell.bg,
                        Color::Blue,
                        "reversed room_active row must clear to effective bg Blue, not page Reset"
                    );
                    assert_eq!(cell.modifier, Modifier::empty());
                    saw_reversed_blue = true;
                } else if neighbour.modifier.contains(Modifier::UNDERLINED) {
                    assert_eq!(cell.bg, Color::Reset);
                    assert_eq!(cell.modifier, Modifier::empty());
                    saw_underlined = true;
                } else {
                    assert_eq!(cell.bg, Color::Reset);
                    assert_eq!(cell.modifier, Modifier::empty());
                    saw_plain = true;
                }
            }
        }
        assert!(
            saw_reversed_blue && saw_underlined && saw_plain,
            "expected reversed={saw_reversed_blue}, underlined={saw_underlined}, plain={saw_plain}"
        );

        // Also when cursor rests ON the open room (`REVERSED | UNDERLINED`): effective bg is still Blue.
        app.sidebar.cursor = active_idx;
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let buf = terminal.backend().buffer();
        let active_p = app
            .avatar_placements()
            .iter()
            .find(|p| {
                let n = &buf[(p.x + p.width, p.y)];
                n.modifier.contains(Modifier::REVERSED) && n.modifier.contains(Modifier::UNDERLINED)
            })
            .expect("reversed + underlined active room placement");
        for x in active_p.x..active_p.x + active_p.width {
            assert_eq!(buf[(x, active_p.y)].bg, Color::Blue);
            assert_eq!(buf[(x, active_p.y)].modifier, Modifier::empty());
        }

        // 2. Highlighted + underlined rows (`themes/high-contrast.toml`):
        //    `room_active` has `bg = #ffff00`, `room_cursor` has `bg = #3a3a3a, underline`.
        app.theme = Theme::builtin("high-contrast").expect("high-contrast theme exists");
        app.sidebar.cursor = other_idx;
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let buf = terminal.backend().buffer();
        let mut saw_yellow_bg = false;
        let mut saw_cursor_bg = false;
        for p in app.avatar_placements() {
            let neighbour = &buf[(p.x + p.width, p.y)];
            for x in p.x..p.x + p.width {
                let cell = &buf[(x, p.y)];
                assert_eq!(cell.symbol(), " ");
                assert_eq!(cell.modifier, Modifier::empty());
                if neighbour.bg == Color::Rgb(0xff, 0xff, 0x00) {
                    assert_eq!(cell.bg, Color::Rgb(0xff, 0xff, 0x00));
                    saw_yellow_bg = true;
                } else if neighbour.bg == Color::Rgb(0x3a, 0x3a, 0x3a) {
                    assert_eq!(cell.bg, Color::Rgb(0x3a, 0x3a, 0x3a));
                    saw_cursor_bg = true;
                }
            }
        }
        assert!(
            saw_yellow_bg && saw_cursor_bg,
            "expected highlighted yellow={saw_yellow_bg} and cursor gray={saw_cursor_bg}"
        );

        // 3. Reversed neighbour cell with `Color::Reset` fg stays `(Reset, Reset, REVERSED)`
        //    even on a theme with coloured `base_fg` (ratzilla draws it reversed directly),
        //    whereas an explicit `surface` style substitutes `base_fg` when non-Reset.
        let terminal_theme = Theme::builtin("terminal").expect("terminal theme exists");
        let dark_theme = Theme::builtin("rat-dark").expect("rat-dark theme exists");
        let dark_base_bg = dark_theme.style(Role::Text).bg.unwrap();
        let dark_base_fg = dark_theme.style(Role::Text).fg.unwrap();
        assert_ne!(dark_base_bg, Color::Reset);
        assert_ne!(dark_base_fg, Color::Reset);

        let mut rev_cell = ratatui::buffer::Cell::default();
        rev_cell.fg = Color::Reset;
        rev_cell.bg = Color::Reset;
        rev_cell.modifier = Modifier::REVERSED;
        assert_eq!(
            effective_row_style(Some(&rev_cell), None, &terminal_theme),
            (Color::Reset, Color::Reset, Modifier::REVERSED)
        );
        assert_eq!(
            effective_row_style(Some(&rev_cell), None, &dark_theme),
            (Color::Reset, Color::Reset, Modifier::REVERSED)
        );
        assert_eq!(
            effective_row_style(
                None,
                Some(Style::default().add_modifier(Modifier::REVERSED)),
                &dark_theme
            ),
            (Color::Reset, dark_base_fg, Modifier::empty())
        );

        // 4. Non-reversed cell with `bg == Color::Reset` resolves to the theme's base bg.
        let mut reset_bg_cell = ratatui::buffer::Cell::default();
        reset_bg_cell.fg = Color::White;
        reset_bg_cell.bg = Color::Reset;
        assert_eq!(
            effective_row_style(Some(&reset_bg_cell), None, &dark_theme),
            (Color::Reset, dark_base_bg, Modifier::empty())
        );
        assert_eq!(
            effective_row_style(None, Some(Style::default().fg(Color::White)), &dark_theme),
            (Color::Reset, dark_base_bg, Modifier::empty())
        );
    }

    #[test]
    fn browser_completion_popup_over_composer_pill_restores_initial_tile() {
        use crate::action::Pane;
        use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
        use crate::matrix::{MatrixEvent, OwnProfile};
        use crate::platform::Platform;

        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.focus = Pane::Composer;
        app.own_profile = Some(OwnProfile {
            display_name: Some("Alice".into()),
            avatar: Some("mxc://example.org/own-pill".into()),
            ..OwnProfile::default()
        });

        // Phone viewport (`44×20`, `< NARROW_WIDTH`, one-pane chat) so the composer's
        // own-profile pill sits on the top border near the right side while a 2-line draft's
        // 24-col room completion popup anchors above line 2 and overlaps exactly one cell
        // of the 2-cell pill.
        const W: u16 = 44;
        const H: u16 = 20;
        app.rooms[0].alias = Some("#gen:x.org".into());
        let mut terminal = Terminal::new(TestBackend::new(W, H)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        app.on_matrix(MatrixEvent::AvatarBytes {
            url: "mxc://example.org/own-pill".into(),
            bytes: vec![0x89, b'P', b'N', b'G'],
            mime: "image/png",
            original: (96, 96),
        });

        // Without completion, the composer's own-profile avatar is placed at `(pill_x+1, y)`.
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert_eq!(app.avatar_placements().len(), 1);
        let pill_av = app.avatar_placements()[0];

        // Type a 2-line draft whose line 2 triggers room completion partially overlapping
        // the 2-cell own-profile pill (1 cell covered by popup, 1 cell uncovered).
        let send_str = |app: &mut App, s: &str| {
            for ch in s.chars() {
                app.on_event(InputEvent::Key(KeyEvent::new(
                    KeyCode::Char(ch),
                    KeyModifiers::NONE,
                )));
            }
        };
        let mut partial_popup = None;
        let mut last_seen = None;
        for pad in 0..24 {
            app.composer.set_text("");
            app.complete.active = None;
            send_str(&mut app, "first line");
            app.on_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::SHIFT,
            )));
            if pad > 0 {
                for _ in 0..pad {
                    app.on_event(InputEvent::Key(KeyEvent::new(
                        KeyCode::Char('a'),
                        KeyModifiers::NONE,
                    )));
                }
                send_str(&mut app, " ");
            }
            send_str(&mut app, "#gen");
            assert!(
                app.complete.active.is_some(),
                "expected active room completion popup"
            );
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            // The own-profile pill sits on the composer's top border, one row above
            // `app.composer_view.area` (`text_area`).
            let composer_top = app.composer_view.area.y.saturating_sub(1);
            let bar = crate::ui::rooms_bar::height(&app, true, Rect::new(0, 0, W, H - 1), false, 0);
            let chat_area = Rect::new(0, bar, W, H - 1 - bar);
            let p = crate::ui::complete::area(
                &app,
                chat_area,
                Rect::new(0, 0, W, H),
                composer_top,
                None,
            );
            last_seen = p;
            if let Some(p) = p
                && p.top() <= composer_top
                && p.bottom() > composer_top
                && ((p.left() <= pill_av.x && p.right() == pill_av.x + 1)
                    || (p.left() == pill_av.x + 1 && p.right() > pill_av.x + 1))
            {
                partial_popup = Some(p);
                break;
            }
        }
        let popup_rect = partial_popup.unwrap_or_else(|| {
            panic!("no partial overlap found: pill={pill_av:?}, last_popup={last_seen:?}")
        });
        let composer_y = app.composer_view.area.y.saturating_sub(1);
        let expected_tile_x = pill_av.x;

        // The half-covered composer pill avatar stays mounted while the completion popup
        // is recorded as a cutout so CSS `clip-path` covers only the overlapped cell.
        let cutouts = app.overlay_cutouts();
        assert!(
            cutouts
                .iter()
                .any(|c| c.contains(popup_rect.x, popup_rect.y)),
            "completion popup {popup_rect:?} must be recorded in overlay_cutouts: {cutouts:?}"
        );
        assert!(
            app.avatar_placements()
                .iter()
                .any(|p| p.y == composer_y && p.x == expected_tile_x),
            "half-covered composer pill avatar must stay mounted with cutout: {:?}",
            app.avatar_placements()
        );
        let uncovered_x = if popup_rect.right() == expected_tile_x + 1 {
            expected_tile_x + 1
        } else {
            expected_tile_x
        };
        let buf = terminal.backend().buffer();
        let uncovered = &buf[(uncovered_x, composer_y)];
        assert_eq!(
            uncovered.underline_color, BROWSER_AVATAR_SENTINEL,
            "uncovered tile cell ({uncovered_x}, {composer_y}) must stay cleared for clipped avatar, got {uncovered:?}"
        );
    }

    #[test]
    fn browser_verify_drops_placement_overwritten_after_draw() {
        use crate::matrix::MatrixEvent;
        use crate::platform::Platform;

        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        let url_a = "mxc://example.org/verify-a";
        let url_b = "mxc://example.org/verify-b";
        let theme = app.theme.clone();

        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        // Queue and load both avatars.
        terminal
            .draw(|frame| {
                app.images.begin_frame();
                draw_avatar(
                    frame,
                    &mut app.images,
                    &theme,
                    url_a,
                    Avatar::user(Rect::new(2, 2, 2, 1)),
                    false,
                );
                draw_avatar(
                    frame,
                    &mut app.images,
                    &theme,
                    url_b,
                    Avatar::user(Rect::new(2, 4, 2, 1)),
                    false,
                );
            })
            .unwrap();
        for url in [url_a, url_b] {
            app.on_matrix(MatrixEvent::AvatarBytes {
                url: url.into(),
                bytes: vec![0x89, b'P', b'N', b'G'],
                mime: "image/png",
                original: (64, 64),
            });
        }

        // Draw both placements over coloured initial tiles, then simulate an unregistered
        // overlay overwriting only (3, 2) of `url_a`. `verify` must drop `url_a`, restore its
        // untouched cell (2, 2) back to the initial tile (never blank), and leave the
        // overwritten cell (3, 2) intact.
        let tile_bg = Color::Rgb(180, 60, 90);
        terminal
            .draw(|frame| {
                app.images.begin_frame();
                let area = frame.area();
                frame.buffer_mut().set_style(area, theme.style(Role::Text));
                for &(x, sym) in &[(2u16, "A"), (3u16, "B")] {
                    let c = &mut frame.buffer_mut()[(x, 2)];
                    c.set_symbol(sym);
                    c.bg = tile_bg;
                    c.modifier = Modifier::BOLD;
                }
                draw_avatar(
                    frame,
                    &mut app.images,
                    &theme,
                    url_a,
                    Avatar::user(Rect::new(2, 2, 2, 1)),
                    false,
                );
                draw_avatar(
                    frame,
                    &mut app.images,
                    &theme,
                    url_b,
                    Avatar::user(Rect::new(2, 4, 2, 1)),
                    false,
                );
                // Future overlay outside `app.modal` paints over (3, 2).
                frame.buffer_mut()[(3, 2)].set_symbol("│");
                verify(frame, &mut app);
            })
            .unwrap();

        assert_eq!(app.avatar_placements().len(), 1);
        assert_eq!(app.avatar_placements()[0].rect(), Rect::new(2, 4, 2, 1));
        let buf = terminal.backend().buffer();
        assert_eq!(buf[(2, 2)].symbol(), "A");
        assert_eq!(buf[(2, 2)].bg, tile_bg);
        assert!(buf[(2, 2)].modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(3, 2)].symbol(), "│");
    }

    #[test]
    fn browser_verify_cutout_restores_only_still_cleared_cells() {
        use crate::matrix::MatrixEvent;
        use crate::platform::Platform;

        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        let url = "mxc://example.org/occlude-partial";
        let theme = app.theme.clone();
        let tile_bg = Color::Rgb(40, 140, 180);

        let mut terminal = Terminal::new(TestBackend::new(30, 8)).unwrap();
        terminal
            .draw(|frame| {
                app.images.begin_frame();
                draw_avatar(
                    frame,
                    &mut app.images,
                    &theme,
                    url,
                    Avatar::user(Rect::new(4, 2, 2, 1)),
                    false,
                );
            })
            .unwrap();
        app.on_matrix(MatrixEvent::AvatarBytes {
            url: url.into(),
            bytes: vec![0x89, b'P', b'N', b'G'],
            mime: "image/png",
            original: (64, 64),
        });

        terminal
            .draw(|frame| {
                app.images.begin_frame();
                let area = frame.area();
                frame.buffer_mut().set_style(area, theme.style(Role::Text));
                for &(x, sym) in &[(4u16, "C"), (5u16, "D")] {
                    let c = &mut frame.buffer_mut()[(x, 2)];
                    c.set_symbol(sym);
                    c.bg = tile_bg;
                    c.modifier = Modifier::BOLD;
                }
                draw_avatar(
                    frame,
                    &mut app.images,
                    &theme,
                    url,
                    Avatar::user(Rect::new(4, 2, 2, 1)),
                    false,
                );
                // Another widget already painted (5, 2) before verify runs.
                app.overlay_cutouts.clear();
                frame.buffer_mut()[(5, 2)].set_symbol("X");
                crate::ui::add_overlay_cutout(frame, &mut app, Rect::new(4, 2, 2, 1));
                verify(frame, &mut app);
            })
            .unwrap();

        assert!(app.avatar_placements().is_empty());
        let buf = terminal.backend().buffer();
        // Untouched cleared cell (4, 2) restores its saved initial tile.
        assert_eq!(buf[(4, 2)].symbol(), "C");
        assert_eq!(buf[(4, 2)].bg, tile_bg);
        // Already-overwritten cell (5, 2) is NOT clobbered.
        assert_eq!(buf[(5, 2)].symbol(), "X");
    }

    #[test]
    fn browser_verify_does_not_restore_cells_cleared_by_reset_popup_on_terminal_theme() {
        use crate::matrix::MatrixEvent;
        use crate::platform::Platform;

        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        let theme = Theme::builtin("terminal").expect("terminal theme exists");
        assert_eq!(
            theme.style(Role::Text).bg.unwrap_or(Color::Reset),
            Color::Reset
        );
        let url = "mxc://example.org/terminal-popup";
        let tile_bg = Color::Cyan;

        let mut terminal = Terminal::new(TestBackend::new(30, 10)).unwrap();
        terminal
            .draw(|frame| {
                app.images.begin_frame();
                draw_avatar(
                    frame,
                    &mut app.images,
                    &theme,
                    url,
                    Avatar::whole(Rect::new(2, 2, 4, 2), AvatarKind::Room),
                    false,
                );
            })
            .unwrap();
        app.on_matrix(MatrixEvent::AvatarBytes {
            url: url.into(),
            bytes: vec![0x89, b'P', b'N', b'G'],
            mime: "image/png",
            original: (64, 64),
        });

        terminal
            .draw(|frame| {
                app.images.begin_frame();
                // Plain `terminal` row: Reset fg/bg, empty modifiers.
                let area = frame.area();
                frame.buffer_mut().set_style(area, Style::default());
                for y in 2..4 {
                    for x in 2..6 {
                        let c = &mut frame.buffer_mut()[(x, y)];
                        c.set_symbol(if x == 2 && y == 2 { "A" } else { " " });
                        c.bg = tile_bg;
                        c.modifier = Modifier::BOLD;
                    }
                }
                draw_avatar(
                    frame,
                    &mut app.images,
                    &theme,
                    url,
                    Avatar::whole(Rect::new(2, 2, 4, 2), AvatarKind::Room),
                    false,
                );
                // Cleared cells carry the sentinel underline_color on browser path.
                assert_eq!(
                    frame.buffer_mut()[(2, 2)].underline_color,
                    BROWSER_AVATAR_SENTINEL
                );
                // Half-cover the 4×2 avatar with a `Clear` + Reset-styled bordered popup
                // at x=4..14, y=1..5: (4, 2) gets `│`, (5, 2) gets `(" ", Reset, Reset, empty)`
                // with `underline_color == Color::Reset`.
                let popup = Rect::new(4, 1, 10, 4);
                frame.render_widget(Clear, popup);
                frame.render_widget(Block::bordered().style(Style::default()), popup);
                verify(frame, &mut app);
            })
            .unwrap();

        assert!(app.avatar_placements().is_empty());
        let buf = terminal.backend().buffer();
        // Uncovered left half (cols 2..4, rows 2..4) is restored to its initial tile.
        assert_eq!(buf[(2, 2)].symbol(), "A");
        assert_eq!(buf[(2, 2)].bg, tile_bg);
        assert!(buf[(2, 2)].modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(2, 2)].underline_color, Color::Reset);
        assert_eq!(buf[(3, 2)].bg, tile_bg);
        assert_eq!(buf[(2, 3)].bg, tile_bg);
        assert_eq!(buf[(3, 3)].bg, tile_bg);
        // Popup border (col 4) and Reset-styled interior (col 5) are NOT restored.
        assert_eq!(buf[(4, 2)].symbol(), "│");
        assert_eq!(buf[(5, 2)].symbol(), " ");
        assert_eq!(buf[(5, 2)].bg, Color::Reset);
        assert!(!buf[(5, 2)].modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(5, 3)].symbol(), " ");
        assert_eq!(buf[(5, 3)].bg, Color::Reset);
        assert!(!buf[(5, 3)].modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn browser_real_pictures_clear_cells_occlude_verify_and_fall_back() {
        use crate::images::PictureKind;
        use crate::matrix::MatrixEvent;
        use crate::platform::Platform;

        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
        let mut info = remote_image("mxc://example.org/video-thumb", Some((360, 180)));
        info.name = "clip.mp4".to_owned();

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        // 1. First draw queues the fetch; placeholder shows while loading.
        terminal
            .draw(|frame| {
                app.images.begin_frame();
                let inline = Inline {
                    info: &info,
                    area: Rect::new(4, 2, 40, 6),
                    skip: 0,
                    size: (20, 6),
                    play_mark: true,
                    covered: false,
                    gif_loop: false,
                };
                draw_inline(frame, &mut app.images, &app.theme, inline);
            })
            .unwrap();
        assert!(app.picture_placements().is_empty());
        let _ = app.images.take_requests();

        // Deliver compressed bytes -> DecodeImage -> decoded bitmap (no SampleBitmapRgba).
        app.on_matrix(MatrixEvent::ImageBytes {
            key: info.key.clone(),
            full: false,
            bytes: vec![1, 2, 3],
            mime: "image/png",
            original: (360, 180),
            target: (360, 180),
            moves: false,
            from_full: false,
        });
        let os_reqs = app.take_os_requests();
        let [crate::app::OsRequest::DecodeImage { id, .. }] = os_reqs.as_slice() else {
            panic!("expected DecodeImage");
        };
        let id = *id;
        app.on_browser_image_decoded(id, Ok((360, 180)));
        assert!(app.take_os_requests().is_empty());

        // 2. Second draw places PicturePlacement with play_mark, clears cells to sentinel
        // matching the row's selected background, and does NOT draw text " ▶ " in grid cells.
        let selected_bg = app
            .theme
            .style(Role::MessageSelected)
            .bg
            .unwrap_or(Color::Reset);
        terminal
            .draw(|frame| {
                app.images.begin_frame();
                let area = frame.area();
                frame
                    .buffer_mut()
                    .set_style(area, app.theme.style(Role::Text));
                for y in 2..8 {
                    let row = Rect::new(0, y, 80, 1);
                    frame
                        .buffer_mut()
                        .set_style(row, app.theme.style(Role::MessageSelected));
                }
                let inline = Inline {
                    info: &info,
                    area: Rect::new(4, 2, 40, 6),
                    skip: 0,
                    size: (20, 6),
                    play_mark: true,
                    covered: false,
                    gif_loop: false,
                };
                draw_inline(frame, &mut app.images, &app.theme, inline);
                verify(frame, &mut app);
            })
            .unwrap();
        assert_eq!(app.picture_placements().len(), 1);
        let p = app.picture_placements()[0];
        assert_eq!(p.id, id);
        assert_eq!((p.x, p.y, p.width, p.height), (4, 2, 20, 6));
        assert_eq!(p.kind, PictureKind::Inline { play_mark: true });
        let buf = terminal.backend().buffer();
        for y in 2..8 {
            for x in 4..24 {
                assert_eq!(buf[(x, y)].symbol(), " ");
                assert_eq!(buf[(x, y)].bg, selected_bg);
                assert_eq!(buf[(x, y)].underline_color, BROWSER_AVATAR_SENTINEL);
            }
        }

        // 3. Later draw overwriting one cell (e.g. a toast or pill) causes `verify` to drop
        // the placement and restore untouched cells to the placeholder while keeping the overlay.
        terminal
            .draw(|frame| {
                app.images.begin_frame();
                let inline = Inline {
                    info: &info,
                    area: Rect::new(4, 2, 40, 6),
                    skip: 0,
                    size: (20, 6),
                    play_mark: true,
                    covered: false,
                    gif_loop: false,
                };
                draw_inline(frame, &mut app.images, &app.theme, inline);
                frame.buffer_mut()[(20, 7)].set_symbol("↓");
                verify(frame, &mut app);
            })
            .unwrap();
        assert!(app.picture_placements().is_empty());
        let buf = terminal.backend().buffer();
        assert_eq!(buf[(4, 2)].symbol(), "╭");
        assert_eq!(buf[(20, 7)].symbol(), "↓");

        // 4. Partial cutout keeps placement mounted; full cutout drops it and restores sentinel cells.
        terminal
            .draw(|frame| {
                app.images.begin_frame();
                app.overlay_cutouts.clear();
                let inline = Inline {
                    info: &info,
                    area: Rect::new(4, 2, 40, 6),
                    skip: 0,
                    size: (20, 6),
                    play_mark: false,
                    covered: false,
                    gif_loop: false,
                };
                draw_inline(frame, &mut app.images, &app.theme, inline);
                crate::ui::add_overlay_cutout(frame, &mut app, Rect::new(10, 4, 15, 5));
                verify(frame, &mut app);
            })
            .unwrap();
        assert_eq!(app.picture_placements().len(), 1);
        terminal
            .draw(|frame| {
                app.images.begin_frame();
                app.overlay_cutouts.clear();
                let inline = Inline {
                    info: &info,
                    area: Rect::new(4, 2, 40, 6),
                    skip: 0,
                    size: (20, 6),
                    play_mark: false,
                    covered: false,
                    gif_loop: false,
                };
                draw_inline(frame, &mut app.images, &app.theme, inline);
                crate::ui::add_overlay_cutout(frame, &mut app, Rect::new(4, 2, 20, 6));
                verify(frame, &mut app);
            })
            .unwrap();
        assert!(app.picture_placements().is_empty());
        assert_eq!(terminal.backend().buffer()[(4, 2)].symbol(), "╭");

        // 5. Canvas failure triggers SampleBitmapRgba half-block fallback on demand.
        terminal
            .draw(|frame| {
                app.images.begin_frame();
                let inline = Inline {
                    info: &info,
                    area: Rect::new(4, 2, 40, 6),
                    skip: 0,
                    size: (20, 6),
                    play_mark: true,
                    covered: false,
                    gif_loop: false,
                };
                draw_inline(frame, &mut app.images, &app.theme, inline);
            })
            .unwrap();
        app.report_picture_canvas_failed(id);
        assert!(app.picture_placements().is_empty());
        terminal
            .draw(|frame| {
                app.images.begin_frame();
                let inline = Inline {
                    info: &info,
                    area: Rect::new(4, 2, 40, 6),
                    skip: 0,
                    size: (20, 6),
                    play_mark: true,
                    covered: false,
                    gif_loop: false,
                };
                draw_inline(frame, &mut app.images, &app.theme, inline);
            })
            .unwrap();
        assert!(matches!(
            app.take_os_requests().as_slice(),
            [crate::app::OsRequest::SampleBitmapRgba { id: sid, .. }] if *sid == id
        ));
    }

    /// On a phone the viewer dims the message field below the key bar. That must not stop a
    /// GIF in the viewer (the OnePlus round of 1.9: none ever played there).
    #[test]
    fn on_a_phone_a_gif_in_the_viewer_may_move_although_the_message_field_is_dimmed() {
        use crate::action::Action;
        use crate::matrix::MatrixEvent;
        use crate::platform::Platform;

        for (width, height, key_bar) in [(41, 45, true), (41, 23, true), (100, 30, false)] {
            let at = format!("{width}x{height}");
            let mut app = App::demo();
            app.set_platform(Platform::Browser);
            app.set_browser_metrics(9.0, 18.0, 2.0, (400.0, 800.0));
            app.set_key_bar(key_bar);
            app.images.set_browser_animations(true);
            let mut info = remote_image("mxc://example.org/moves", Some((360, 270)));
            info.animated = Some(true);
            app.images.open_viewer(&info);
            let _ = app.images.take_requests();
            app.on_matrix(MatrixEvent::ImageBytes {
                key: info.key.clone(),
                full: true,
                bytes: vec![1, 2, 3],
                mime: "image/gif",
                original: (360, 270),
                target: (360, 270),
                moves: true,
                from_full: true,
            });
            let requests = app.take_os_requests();
            let [
                crate::app::OsRequest::DecodeImage {
                    id,
                    anim_id: Some(anim),
                    ..
                },
            ] = requests.as_slice()
            else {
                panic!("{at}: expected one DecodeImage of a moving picture");
            };
            app.on_browser_image_decoded(*id, Ok((360, 270)));
            app.on_browser_anim_stored(*anim);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut draw = |app: &mut App| {
                terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
            };
            draw(&mut app);
            assert_eq!(app.backdrop_dim().is_empty(), !key_bar, "{at}");
            assert_eq!(app.picture_placements().len(), 1, "{at}");
            assert!(app.picture_placements()[0].plays, "{at}");
            assert!(app.pictures_may_move(), "{at}");

            // Not under something that covers the viewer, nor in a chat that is dimmed.
            app.perform(Action::OpenPalette);
            draw(&mut app);
            assert!(!app.pictures_may_move(), "{at}");
            let mut chat = App::demo();
            chat.set_platform(Platform::Browser);
            chat.set_key_bar(key_bar);
            draw(&mut chat);
            assert!(chat.pictures_may_move(), "{at}");
            chat.perform(Action::OpenSettings);
            draw(&mut chat);
            assert!(!chat.pictures_may_move(), "{at}");
        }
    }

    #[test]
    fn browser_viewer_places_picture_and_hides_when_covered_without_rgba() {
        use crate::action::Action;
        use crate::images::PictureKind;
        use crate::matrix::MatrixEvent;
        use crate::platform::Platform;

        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
        let info = remote_image("mxc://example.org/viewer-real", Some((800, 600)));
        app.images.open_viewer(&info);
        let _ = app.images.take_requests();
        app.on_matrix(MatrixEvent::ImageBytes {
            key: info.key.clone(),
            full: true,
            bytes: vec![1, 2, 3],
            mime: "image/jpeg",
            original: (800, 600),
            target: (800, 600),
            moves: false,
            from_full: false,
        });
        let os_reqs = app.take_os_requests();
        let [crate::app::OsRequest::DecodeImage { id, .. }] = os_reqs.as_slice() else {
            panic!("expected viewer DecodeImage");
        };
        let id = *id;
        app.on_browser_image_decoded(id, Ok((800, 600)));
        assert!(app.take_os_requests().is_empty());

        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert_eq!(app.picture_placements().len(), 1);
        assert_eq!(app.picture_placements()[0].id, id);
        assert_eq!(app.picture_placements()[0].kind, PictureKind::Viewer);
        assert!(app.viewer_open());

        // Help on top of viewer drops the viewer placement without requesting RGBA.
        app.perform(Action::ToggleHelp);
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert!(app.picture_placements().is_empty());
        assert!(app.take_os_requests().is_empty());
    }

    #[test]
    fn browser_timeline_corner_pill_overlapping_bottom_right_suppresses_picture_canvas() {
        use crate::matrix::MatrixEvent;
        use crate::model::{Message, Room, RoomKind, SendState};
        use crate::platform::Platform;

        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_browser_metrics(9.0, 18.0, 1.0, (900.0, 500.0));
        let info = remote_image("mxc://example.org/pill-cover", Some((450, 200)));
        let mut room = Room::new("!pill:example.org", "pill", RoomKind::Room);
        for i in 0..30 {
            let mut msg = Message {
                id: format!("m-{i}"),
                state: SendState::Sent,
                sender: "alice".into(),
                time: "10:00".into(),
                day: "Today".into(),
                body: format!("message {i}"),
                ..Message::default()
            };
            if i == 15 {
                msg.image = Some(info.clone());
            }
            room.messages.push(msg);
        }
        app.rooms = vec![room];
        app.active = 0;

        let mut terminal = Terminal::new(TestBackend::new(70, 20)).unwrap();
        // Scroll so picture message sits near bottom of timeline; corner_pills will show " ↓ newest ".
        app.timeline.scroll = 10;
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let _ = app.images.take_requests();
        app.on_matrix(MatrixEvent::ImageBytes {
            key: info.key.clone(),
            full: false,
            bytes: vec![1, 2, 3],
            mime: "image/png",
            original: (450, 200),
            target: (450, 200),
            moves: false,
            from_full: false,
        });
        let os_reqs = app.take_os_requests();
        let [crate::app::OsRequest::DecodeImage { id, .. }] = os_reqs.as_slice() else {
            panic!("expected DecodeImage");
        };
        let id = *id;
        app.on_browser_image_decoded(id, Ok((450, 200)));
        assert!(app.take_os_requests().is_empty());

        // Adjust scroll: when the picture sits above the bottom row, it places cleanly; when
        // its bottom-right corner intersects " ↓ newest ", the corner pill is recorded as an
        // overlay cutout and the picture stays mounted without requesting RGBA.
        let mut saw_placed = false;
        let mut clipped_by_pill = false;
        let mut seen = Vec::new();
        for s in 1..30 {
            app.timeline.scroll = s;
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let buf = terminal.backend().buffer();
            let text: String = (0..20)
                .map(|y| (0..70).map(|x| buf[(x, y)].symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n");
            let has_pill = text.contains("↓ newest");
            let placements = app.picture_placements().to_vec();
            let cutouts = app.overlay_cutouts().to_vec();
            if !placements.is_empty() {
                saw_placed = true;
            }
            if has_pill && (!placements.is_empty() || text.contains("cat.png")) {
                seen.push((s, placements.clone(), cutouts.clone()));
            }
            if saw_placed
                && has_pill
                && let Some(pic) = placements.first()
                && pic
                    .rect()
                    .positions()
                    .any(|pos| cutouts.iter().any(|c| c.contains(pos.x, pos.y)))
            {
                assert!(
                    pic.rect()
                        .positions()
                        .any(|pos| !cutouts.iter().any(|c| c.contains(pos.x, pos.y))),
                    "picture must only be partially covered by corner pill"
                );
                clipped_by_pill = true;
                break;
            }
        }
        assert!(saw_placed, "picture should place when clear of corner pill");
        assert!(
            clipped_by_pill,
            "picture overlapping corner pill at bottom-right must stay mounted with cutout and without RGBA; seen={seen:?}"
        );
        assert!(app.take_os_requests().is_empty());
    }

    #[test]
    fn browser_verify_drops_fully_cut_and_outside_overwritten_placements() {
        use crate::matrix::MatrixEvent;
        use crate::platform::Platform;

        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let url = "mxc://example.org/fully-cut-av";
        let tile_bg = Color::Magenta;
        let mut terminal = Terminal::new(TestBackend::new(30, 12)).unwrap();

        terminal
            .draw(|frame| {
                app.images.begin_frame();
                draw_avatar(
                    frame,
                    &mut app.images,
                    &theme,
                    url,
                    Avatar::user(Rect::new(4, 2, 2, 1)),
                    false,
                );
            })
            .unwrap();
        app.on_matrix(MatrixEvent::AvatarBytes {
            url: url.into(),
            bytes: vec![0x89, b'P', b'N', b'G'],
            mime: "image/png",
            original: (64, 64),
        });

        // 1. 100% covered by a cutout -> dropped, still-intact sentinel cells restored.
        terminal
            .draw(|frame| {
                app.images.begin_frame();
                app.overlay_cutouts.clear();
                for &(x, sym) in &[(4u16, "A"), (5u16, "B")] {
                    let c = &mut frame.buffer_mut()[(x, 2)];
                    c.set_symbol(sym);
                    c.bg = tile_bg;
                    c.modifier = Modifier::BOLD;
                }
                draw_avatar(
                    frame,
                    &mut app.images,
                    &theme,
                    url,
                    Avatar::user(Rect::new(4, 2, 2, 1)),
                    false,
                );
                crate::ui::add_overlay_cutout(frame, &mut app, Rect::new(4, 2, 2, 1));
                verify(frame, &mut app);
            })
            .unwrap();
        assert!(app.avatar_placements().is_empty());
        assert_eq!(terminal.backend().buffer()[(4, 2)].symbol(), "A");
        assert_eq!(terminal.backend().buffer()[(5, 2)].symbol(), "B");

        // 2. Partially covered by cutout, BUT an uncovered cell is overwritten -> dropped and
        // still-intact uncovered cell restored without clobbering the overwrite.
        let info = remote_image("mxc://example.org/outside-overwrite", Some((360, 120)));
        app.images.request(&info);
        let _ = app.images.take_requests();
        app.on_matrix(MatrixEvent::ImageBytes {
            key: info.key.clone(),
            full: false,
            bytes: vec![1, 2, 3],
            mime: "image/png",
            original: (360, 120),
            target: (360, 120),
            moves: false,
            from_full: false,
        });
        let [crate::app::OsRequest::DecodeImage { id, .. }] = app.take_os_requests()[..] else {
            panic!("expected DecodeImage");
        };
        app.on_browser_image_decoded(id, Ok((360, 120)));

        terminal
            .draw(|frame| {
                app.images.begin_frame();
                app.overlay_cutouts.clear();
                let inline = Inline {
                    info: &info,
                    area: Rect::new(2, 2, 12, 4),
                    skip: 0,
                    size: (12, 4),
                    play_mark: false,
                    covered: false,
                    gif_loop: false,
                };
                draw_inline(frame, &mut app.images, &theme, inline);
                // Cut out right half legitimately; overwrite cell (2, 2) outside cutout.
                crate::ui::add_overlay_cutout(frame, &mut app, Rect::new(8, 2, 6, 4));
                frame.buffer_mut()[(2, 2)].set_symbol("!");
                verify(frame, &mut app);
            })
            .unwrap();
        assert!(app.picture_placements().is_empty());
        let buf = terminal.backend().buffer();
        assert_eq!(buf[(2, 2)].symbol(), "!");
        assert_eq!(buf[(3, 2)].symbol(), "─");
    }

    #[test]
    fn kitty_dim_backdrop_preserves_placeholders_and_edge_overlays_hold_untransmitted() {
        use crate::action::Action;
        use crate::model::{Message, Room, RoomKind, SendState};
        use crate::platform::Platform;

        // 1. Already-transmitted Kitty image under a dimming popup keeps U+10EEEE and fg id.
        let mut app = App::demo();
        app.set_platform(Platform::Terminal);
        app.images = ImageStore::new(kitty());
        let info = remote_image("mxc://example.org/kitty-audit", Some((450, 160)));
        let mut room = Room::new("!kitty:example.org", "kitty", RoomKind::Room);
        for i in 0..50 {
            room.messages.push(Message {
                id: format!("k-{i}"),
                state: SendState::Sent,
                sender: "alice".into(),
                time: "10:00".into(),
                day: "Today".into(),
                body: format!("line {i}"),
                ..Message::default()
            });
        }
        room.messages[20].image = Some(info.clone());
        app.rooms = vec![room];
        app.active = 0;

        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let _ = app.images.take_requests();
        app.images
            .on_loaded(&info.key, false, Ok(decoded(450, 160)));
        // Place the picture near the top rows (clear of centered Command Palette) and check it transmits.
        let mut transmitted_at = None;
        for s in 0..40 {
            app.timeline.scroll = s;
            app.images.forget_encoded();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let buf = terminal.backend().buffer();
            if let Some(pos) = (0..10)
                .flat_map(|y| (0..120).map(move |x| (x, y)))
                .find(|&(x, y)| buf[(x, y)].symbol().starts_with('\x1b'))
            {
                transmitted_at = Some((s, pos));
                break;
            }
        }
        let (pic_scroll, _) = transmitted_at.expect("Kitty picture must transmit when uncovered");
        app.timeline.scroll = pic_scroll;
        // Now open Command Palette (dimming popup): U+10EEEE placeholders stay with intact fg RGB id
        // even on dimmed backdrop cells.
        app.perform(Action::OpenPalette);
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let buf = terminal.backend().buffer();
        let dimmed_placeholders = (0..40)
            .flat_map(|y| (0..120).map(move |x| &buf[(x, y)]))
            .filter(|c| c.symbol().contains('\u{10eeee}') && c.modifier.contains(Modifier::DIM))
            .collect::<Vec<_>>();
        assert!(
            !dimmed_placeholders.is_empty(),
            "already-transmitted Kitty placeholders must remain visible behind dimming backdrop"
        );
        for cell in dimmed_placeholders {
            assert!(
                matches!(cell.fg, Color::Rgb(..)),
                "Modifier::DIM must preserve Kitty RGB image-id fg color, got {:?}",
                cell.fg
            );
        }

        // 2. Untransmitted Kitty image touched only on its bottom-right edge by a corner pill
        // holds back transmission completely (zero APC sequences). Use a 70-col terminal so the
        // 40-col-capped image (x=27..67) overlaps " ↓ newest " (x=57..67) while its top-left stays clear.
        app.modal = None;
        let mut terminal_narrow = Terminal::new(TestBackend::new(70, 24)).unwrap();
        app.images.forget_encoded();
        let mut held_by_pill = false;
        for s in 1..45 {
            app.timeline.scroll = s;
            app.images.forget_encoded();
            terminal_narrow
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let buf = terminal_narrow.backend().buffer();
            let has_pill = (0..24)
                .map(|y| (0..70).map(|x| buf[(x, y)].symbol()).collect::<String>())
                .any(|row| row.contains("↓ newest"));
            let has_apc = buf.content().iter().any(|c| c.symbol().starts_with('\x1b'));
            let has_placeholder_frame = (0..24)
                .map(|y| (0..70).map(|x| buf[(x, y)].symbol()).collect::<String>())
                .any(|row| row.contains("cat.png"));
            if has_pill && has_placeholder_frame && !has_apc {
                held_by_pill = true;
                break;
            }
        }
        assert!(
            held_by_pill,
            "untransmitted Kitty image must be held back when overlapped by corner pill"
        );

        // 3. Untransmitted Kitty image under Menu or QuickReact is held back on terminal.
        app.timeline.scroll = pic_scroll;
        app.images.forget_encoded();
        app.rooms[0].messages[20].item = Some(crate::model::ItemRef::Event("$k20".into()));
        app.timeline.selected = Some(20);
        app.perform(Action::React);
        assert!(matches!(
            app.modal,
            Some(crate::modal::Modal::QuickReact(_))
        ));
        assert!(background_covered(&app));
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert!(
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .all(|c| !c.symbol().starts_with('\x1b')),
            "untransmitted Kitty image must not transmit while QuickReact is open on terminal"
        );
    }

    #[test]
    fn viewer_download_original_pill_renders_clicks_and_omits_for_demo() {
        use crate::action::Action;
        use crate::files::SaveTo;
        use crate::input::{InputEvent, MouseButton, MouseEvent, MouseEventKind};
        use crate::matrix::{MatrixCmd, MatrixHandle};
        use crate::model::{ImageInfo, ImageSource};
        use crate::platform::Platform;

        let click = |app: &mut App, x: u16, y: u16| {
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: x,
                row: y,
                modifiers: crate::input::KeyModifiers::NONE,
            }));
        };

        // 1. Matrix picture renders " Download original " at 36, 40, and 80 cols,
        //    never overlaps picture canvas, triggers SaveTo::Download on Browser and
        //    SaveTo::Dir on Terminal while keeping viewer_open(), and backdrop closes it.
        for platform in [Platform::Browser, Platform::Terminal] {
            for cols in [36u16, 40, 80] {
                let mut app = App::demo();
                app.set_platform(platform);
                let (handle, mut commands) = MatrixHandle::for_test();
                app.connect_for_test(handle);
                app.set_browser_metrics(9.0, 18.0, 1.0, (f64::from(cols) * 9.0, 540.0));
                let info = remote_image("mxc://example.org/dl-viewer", Some((800, 600)));
                app.images.open_viewer(&info);
                let _ = app.images.take_requests();

                let mut terminal = Terminal::new(TestBackend::new(cols, 24)).unwrap();
                terminal
                    .draw(|frame| crate::ui::draw(frame, &mut app))
                    .unwrap();
                let screen = format!("{}", terminal.backend());
                assert!(
                    screen.contains("Download original"),
                    "{platform:?} at {cols} cols:\n{screen}"
                );
                if platform.is_browser() {
                    assert!(screen.contains("Esc close"), "{screen}");
                    assert!(!screen.contains("s download"), "{screen}");
                } else if cols >= 44 {
                    assert!(screen.contains("s download"), "{screen}");
                    assert!(screen.contains("system viewer"), "{screen}");
                } else {
                    assert!(screen.contains("Esc close"), "{screen}");
                    assert!(screen.contains("s save · O open"), "{screen}");
                }

                let btn = app
                    .hits
                    .rect_of(HitId::Do(Action::Save))
                    .expect("Download original hit rect");
                click(&mut app, btn.x + 1, btn.y);
                assert!(app.viewer_open(), "clicking pill must keep viewer open");
                let sent: Vec<MatrixCmd> =
                    std::iter::from_fn(|| commands.try_recv().ok()).collect();
                let save = sent
                    .iter()
                    .find_map(|c| match c {
                        MatrixCmd::SaveFile { to, open, .. } => Some((to, *open)),
                        _ => None,
                    })
                    .expect("MatrixCmd::SaveFile sent");
                assert!(!save.1);
                match platform {
                    Platform::Browser => assert!(matches!(save.0, SaveTo::Download)),
                    Platform::Terminal => assert!(matches!(save.0, SaveTo::Dir(_))),
                }

                // Clicking backdrop outside the pill closes the viewer.
                click(&mut app, 2, 2);
                assert!(!app.viewer_open());
            }
        }

        // 2. Demo picture omits the "Download original" pill.
        let mut demo_app = App::demo();
        demo_app.set_platform(Platform::Browser);
        demo_app.images.open_viewer(&ImageInfo {
            key: crate::model::DEMO_IMAGE.into(),
            source: ImageSource::Demo,
            name: "palette.png".into(),
            caption: None,
            dimensions: Some((160, 100)),
            size: None,
            mime: None,
            sticker: false,
            blurhash: None,
            animated: None,
        });
        let mut terminal = Terminal::new(TestBackend::new(40, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut demo_app))
            .unwrap();
        let screen = format!("{}", terminal.backend());
        assert!(!screen.contains("Download original"), "{screen}");
        assert!(demo_app.hits.rect_of(HitId::Do(Action::Save)).is_none());

        // 3. Narrow inner width (< 21, >= 12) falls back to " Download ".
        let mut narrow = App::demo();
        narrow.set_platform(Platform::Browser);
        narrow
            .images
            .open_viewer(&remote_image("mxc://example.org/narrow", Some((100, 100))));
        let mut terminal = Terminal::new(TestBackend::new(20, 12)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut narrow))
            .unwrap();
        let screen = format!("{}", terminal.backend());
        assert!(screen.contains("Download"), "{screen}");
        assert!(!screen.contains("Download original"), "{screen}");
        assert!(narrow.hits.rect_of(HitId::Do(Action::Save)).is_some());
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn sliced_picture_clipped_at_both_top_and_bottom_draws_kitty_and_halfblocks() {
        let info = remote_image("mxc://example.org/tall-sliced", Some((160, 200)));
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let full_size = (16, 10);
        // Viewport shows only rows 2..6 of the 10-row picture (clipped at both top and bottom).
        let area = Rect::new(2, 1, 16, 4);

        // 1. Kitty: carries virtual placement with explicit cell dimensions (c=16, r=10),
        //    no POSIX shared-memory transmission (t=s), and stays strictly inside `area`.
        let mut kitty_store = ImageStore::new(kitty());
        kitty_store.begin_frame();
        kitty_store.request(&info);
        kitty_store.on_loaded(&info.key, false, Ok(decoded(160, 200)));
        let mut terminal = Terminal::new(TestBackend::new(30, 10)).unwrap();
        terminal
            .draw(|frame| {
                draw_inline(
                    frame,
                    &mut kitty_store,
                    &theme,
                    Inline {
                        info: &info,
                        area,
                        skip: 2,
                        size: full_size,
                        play_mark: false,
                        covered: false,
                        gif_loop: false,
                    },
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let anchor = buffer.cell((area.x, area.y)).unwrap().symbol();
        assert!(
            anchor.starts_with('\x1b'),
            "expected kitty transmit at anchor: {anchor:?}"
        );
        assert!(
            anchor.contains("c=16") && anchor.contains("r=10"),
            "expected c=16,r=10 in {anchor:?}"
        );
        assert!(
            !anchor.contains("t=s"),
            "unexpected kitty shm medium in {anchor:?}"
        );
        // Cells outside the clipped area remain untouched blanks.
        assert_eq!(buffer.cell((area.x, area.y - 1)).unwrap().symbol(), " ");
        assert_eq!(buffer.cell((area.x, area.bottom())).unwrap().symbol(), " ");

        // 2. Halfblocks: fills every cell inside `area` without overflowing above or below.
        let mut hb_store = ImageStore::new(crate::images::Graphics::halfblocks());
        hb_store.begin_frame();
        hb_store.request(&info);
        hb_store.on_loaded(&info.key, false, Ok(decoded(160, 200)));
        let mut hb_term = Terminal::new(TestBackend::new(30, 10)).unwrap();
        hb_term
            .draw(|frame| {
                draw_inline(
                    frame,
                    &mut hb_store,
                    &theme,
                    Inline {
                        info: &info,
                        area,
                        skip: 2,
                        size: full_size,
                        play_mark: false,
                        covered: false,
                        gif_loop: false,
                    },
                );
            })
            .unwrap();
        let hb_buf = hb_term.backend().buffer();
        let filled = (area.top()..area.bottom())
            .flat_map(|y| (area.left()..area.right()).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let c = hb_buf.cell((x, y)).unwrap();
                c.symbol() != " " || c.bg != Color::Reset
            })
            .count();
        assert_eq!(filled, usize::from(area.width) * usize::from(area.height));
        assert_eq!(hb_buf.cell((area.x, area.y - 1)).unwrap().symbol(), " ");
        assert_eq!(hb_buf.cell((area.x, area.bottom())).unwrap().symbol(), " ");
    }

    #[test]
    fn viewer_arrows_hits_styles_and_hints_at_desktop_and_phone_widths() {
        use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
        use crate::model::{ItemRef, Message, Room, RoomKind};
        use crate::platform::Platform;

        let pic = |id: &str, name: &str| {
            let mut info = remote_image(&format!("mxc://example.org/{id}"), Some((320, 200)));
            info.name = name.to_owned();
            Message {
                id: id.to_owned(),
                item: Some(ItemRef::Event(format!("${id}"))),
                sender: "alice".into(),
                time: "10:00".into(),
                day: "Today".into(),
                body: format!("🖼  {name}"),
                image: Some(info),
                ..Message::default()
            }
        };

        let mut app = App::demo();
        app.images = ImageStore::new(crate::images::Graphics::halfblocks());
        let mut room = Room::new("!v", "Viewer", RoomKind::Room);
        room.messages = vec![pic("1", "oldest.png"), pic("2", "newest.png")];
        app.rooms = vec![room];
        app.active = 0;
        app.timeline.selected = Some(1);
        app.perform(crate::action::Action::Open);
        assert!(app.viewer_open());

        // At newest (2/2): left `‹` is TitleFocused (older available), right `›` is Muted.
        for (width, height, platform) in [
            (80u16, 24u16, Platform::Terminal),
            (41u16, 24u16, Platform::Browser),
        ] {
            app.set_platform(platform);
            let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
            term.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
            let buf = term.backend().buffer();
            let screen = format!("{}", term.backend());
            assert!(screen.contains("2/2 · newest.png"), "{screen}");
            assert!(screen.contains("Esc close"), "{screen}");
            assert!(!screen.contains("Esc back"), "{screen}");
            assert_eq!(app.hits.at(2, height / 2), Some(HitId::ViewerStep(true)));
            assert_eq!(
                app.hits.at(width - 3, height / 2),
                Some(HitId::ViewerStep(false))
            );
            // `inner` is `y = 1..height-1`; with the Download button row at the bottom,
            // `pic_area` is `y = 1..height-2` (`height - 3` rows) so `middle = 1 + (height - 3) / 2`.
            let arrow_y = 1 + (height - 3) / 2;
            // Left arrow cell `‹` uses TitleFocused fg; right arrow cell `›` uses Muted fg.
            let left_cell = &buf[(2, arrow_y)];
            let right_cell = &buf[(width - 3, arrow_y)];
            assert_eq!(left_cell.symbol(), "‹");
            assert_eq!(right_cell.symbol(), "›");
            assert_eq!(
                left_cell.fg,
                app.theme.style(Role::TitleFocused).fg.unwrap()
            );
            assert_eq!(right_cell.fg, app.theme.style(Role::Muted).fg.unwrap());
        }

        // Step left to oldest (1/2): now `‹` is Muted and `›` is TitleFocused!
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Left,
            KeyModifiers::NONE,
        )));
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        term.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        let buf = term.backend().buffer();
        let arrow_y = 1 + (24u16 - 3) / 2;
        assert_eq!(buf[(2, arrow_y)].symbol(), "‹");
        assert_eq!(buf[(77, arrow_y)].symbol(), "›");
        assert_eq!(
            buf[(2, arrow_y)].fg,
            app.theme.style(Role::Muted).fg.unwrap()
        );
        assert_eq!(
            buf[(77, arrow_y)].fg,
            app.theme.style(Role::TitleFocused).fg.unwrap()
        );
    }
}
