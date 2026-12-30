//! A picture between the messages: the picture itself, its badge (a video, a GIF that does not
//! move), and what stands there until it has come: its blurred preview, or a frame with its
//! name.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::cleared::clear_browser_cells;
use super::render;
use crate::images::{ImageStore, MotionBadge};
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

#[cfg(test)]
mod tests;
