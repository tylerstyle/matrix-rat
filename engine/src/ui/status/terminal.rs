//! The terminal's status line: the connection, whatever else there is to say, then a toast or
//! what the keys do, and the buttons at the right end.
//!
//! [`layout`] decides what stands where. The height of the line and its drawing both come from
//! it, so that nothing is measured in one way and drawn in another.

use ratatui::Frame;
use ratatui::layout::Rect;

use super::buttons::{RightEnd, palette, palette_in_the_rest, right_end};
use super::fit::{GAP, Piece, fit, segs_width, total};
use super::hints::{Hint, hints};
use super::items::{Item, Thing, item, sync_status_label, waiting};
use super::notice::{Wrapped, draw_wrapped, wrap_items, wrap_waiting};
use super::row::{Row, beside_pill};
use super::toast::{Toast, draw_toast, has_toast_room, toast_alone, write_toast};
use crate::app::App;
use crate::text::{truncate, width};
use crate::theme::Role;
use crate::ui::hit::{HitId, HitMap};

const RESTART_PILL: &str = " Restart ";
const WORKER_STOPPED: &str = "connection stopped";
const WORKER_STOPPED_SHORT: &str = "stopped";
/// The words of the palette's button.
const PALETTE: &str = "palette";

/// What the terminal says after the connection, in this order; a crash only where it takes
/// nothing else its room. What plays, what is sent and who mentions the user is not said here:
/// the hints, the messages and the room list do.
pub(super) const THINGS: [Thing; 5] = [
    Thing::Recording,
    Thing::DoNotDisturb,
    Thing::Reminder,
    Thing::Note,
    Thing::Waits,
];

/// Only a line with more columns than this has room to spare around the time of a recording. In
/// others a click there does nothing: it may have been meant for what stands beside it.
const NARROW: u16 = 80;

/// The columns for one hint after what waits for an answer.
const ONE_HINT: usize = 20;

pub(super) enum Layout {
    /// A toast alone.
    Toast(Toast),
    /// The connection has stopped: Restart keeps a row to itself, and what does not fit beside
    /// it gets the one below, if there is one.
    Stopped(Option<Wrapped>),
    /// What does not fit on one row, without the connection.
    Wrapped(Wrapped),
    /// One row that begins with these.
    Line {
        left: Vec<Piece>,
        /// `None`: they gave way, and so did the hints.
        buttons: Option<RightEnd>,
    },
}

impl Layout {
    pub(super) fn rows(&self) -> usize {
        match self {
            Self::Toast(toast) => toast.lines.len(),
            Self::Stopped(notice) => 1 + notice.as_ref().map_or(0, |notice| notice.lines.len()),
            Self::Wrapped(notice) => notice.lines.len(),
            Self::Line { .. } => 1,
        }
    }
}

/// What stands on a line of `line_width` columns that may have `max_rows` rows: first the
/// buttons give way, then the connection too, where it has not stopped, and the rest is
/// wrapped.
pub(super) fn layout(app: &App, line_width: u16, max_rows: u16) -> Layout {
    let buttons = right_end(app, line_width);
    let free = usize::from(buttons.free);
    let (left, whole) = beginning(app, line_width, free, false);
    // A toast stands beside all there is to say, or alone.
    let start = if whole { total(&left) + GAP } else { free };
    if let Some(toast) = toast_alone(app, (start, free), line_width, max_rows) {
        return Layout::Toast(toast);
    }
    let things = things(app, line_width);
    let stopped = app.worker_stopped();
    if whole || (things.is_empty() && !stopped) {
        let buttons = Some(buttons);
        return Layout::Line { left, buttons };
    }
    let full = usize::from(line_width);
    let below = max_rows.saturating_sub(u16::from(stopped));
    let restart_fits = total(&fit(connection(app), full)) <= full;
    let tight = below == 0 && restart_fits;
    let (left, whole) = beginning(app, line_width, full, tight);
    if whole || tight {
        let buttons = None;
        return Layout::Line { left, buttons };
    }
    let notice = (below > 0 && !things.is_empty()).then(|| match waiting(app) {
        Some(notice) => wrap_waiting(notice, line_width, below),
        None => wrap_items(
            things.into_iter().map(|(_, item)| item).collect(),
            line_width,
            below,
        ),
    });
    match notice {
        Some(notice) if !stopped => Layout::Wrapped(notice),
        notice => Layout::Stopped(notice),
    }
}

/// What there is to say but for the connection, on a line of `line_width` columns.
fn things(app: &App, line_width: u16) -> Vec<(Thing, Item)> {
    let said = |thing| {
        let mut item = item(app, thing)?;
        if thing == Thing::Recording && line_width <= NARROW {
            item.hit = None;
        }
        Some((thing, item))
    };
    THINGS.into_iter().filter_map(said).collect()
}

/// The connection, which is always said, with Restart where it has stopped.
fn connection(app: &App) -> Vec<Item> {
    let (mark, mark_role, text, role) = if app.worker_restarting() {
        ("◌", Role::Banner, "restarting…", Role::Status)
    } else if app.worker_stopped() {
        ("✕", Role::Error, WORKER_STOPPED, Role::Error)
    } else {
        let (mark, mark_role, text) = sync_status_label(app.sync.as_ref());
        (mark, mark_role, text, Role::Status)
    };
    let said = |text: &str| vec![(format!(" {mark} "), mark_role), (text.to_owned(), role)];
    let mut items = vec![Item::same(said(text), None)];
    if app.worker_stopped() {
        items[0].short = said(WORKER_STOPPED_SHORT);
        let restart = vec![(RESTART_PILL.to_owned(), Role::Pill)];
        items.push(Item::same(restart, Some(HitId::WorkerRestart)));
    }
    items
}

/// What a line of `line_width` columns begins with, and whether all of it fits into `room` of
/// them. The connection and "do not disturb" are said shorter only where it is `tight`: there
/// is no second row, and what stands behind them would be cut off.
fn beginning(app: &App, line_width: u16, mut room: usize, tight: bool) -> (Vec<Piece>, bool) {
    let things = things(app, line_width);
    let last = things.last().map(|(thing, _)| *thing);
    let long = |item: Item| {
        if tight {
            item
        } else {
            Item::same(item.long, item.hit)
        }
    };
    let mut items: Vec<Item> = connection(app).into_iter().map(long).collect();
    items.extend(things.into_iter().map(|(thing, item)| {
        if thing == Thing::DoNotDisturb {
            long(item)
        } else {
            item
        }
    }));
    // What waits is said in full only where a hint has room after it.
    let in_full = items
        .last_mut()
        .filter(|_| last == Some(Thing::Waits))
        .map(|item| std::mem::replace(&mut item.long, item.short.clone()));
    if last == Some(Thing::Reminder) {
        // Not without its gap.
        room = room.saturating_sub(GAP);
    }
    let mut pieces = fit(items, room);
    let used = total(&pieces);
    if let (Some(long), Some(last)) = (in_full, pieces.last_mut())
        && used - last.width() + segs_width(&long) + ONE_HINT <= room
    {
        last.segs = long;
    }
    (pieces, used <= room)
}

/// The note of a crash, the least urgent: in long words only where a hint and the palette still
/// have room after it, and not at all where the short ones do not fit.
fn crash(app: &App, room: usize) -> Option<Piece> {
    let Item { long, short, hit } = item(app, Thing::Crash)?;
    let rest = GAP + usize::from(palette(app, PALETTE).width()) + 14;
    let segs = if segs_width(&long) + rest <= room {
        long
    } else {
        short
    };
    (segs_width(&segs) <= room).then_some(Piece { segs, hit })
}

pub(super) fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    match layout(app, area.width, area.height) {
        Layout::Toast(toast) => draw_toast(frame, app, area, toast),
        Layout::Stopped(notice) => {
            draw_stopped(frame, app, area);
            if let Some(notice) = notice {
                let below = Rect {
                    y: area.y + 1,
                    height: area.height - 1,
                    ..area
                };
                draw_wrapped(frame, app, below, &notice);
            }
        }
        Layout::Wrapped(notice) => draw_wrapped(frame, app, area, &notice),
        Layout::Line { left, buttons } => draw_row(frame, app, area, left, buttons),
    }
}

fn draw_row(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    left: Vec<Piece>,
    buttons: Option<RightEnd>,
) {
    let theme = &app.theme;
    // What is written ends before the buttons.
    let mut line = area;
    if let Some(buttons) = &buttons {
        buttons.draw(frame, theme, &mut app.hits, area);
        line.width = buttons.free;
    }
    let mut row = Row::new(theme, line);
    for piece in left {
        write_piece(&mut row, &mut app.hits, piece);
    }
    if let Some((text, _)) = &app.toast {
        let open_room = has_toast_room(app);
        write_toast(&mut row, &mut app.hits, text, open_room);
        row.draw(frame);
        return;
    }
    if let Some(piece) = crash(app, usize::from(line.right().saturating_sub(row.end()))) {
        write_piece(&mut row, &mut app.hits, piece);
    }
    if let Some(busy) = app.fs_busy_hint() {
        row.write(format!(" {busy} "), Role::Banner);
        row.draw(frame);
        return;
    }
    if buttons.is_none() {
        row.draw(frame);
        return;
    }
    let mut used = row.end();
    for Hint { key, text, action } in hints(app) {
        // A hint that does not fit whole is left out rather than cut off.
        if usize::from(row.end()) + width(&key) + 1 + width(text) > usize::from(line.right()) {
            break;
        }
        let key = row.write(key, Role::StatusKey);
        let text = row.write(format!(" {text}"), Role::Status);
        if let Some(action) = action {
            app.hits.add(key.union(text), HitId::Do(action));
        }
        used = row.end();
        row.gap(GAP);
    }
    row.draw(frame);
    let rest = (used, line.right());
    let palette = palette(app, PALETTE);
    palette_in_the_rest(frame, theme, &mut app.hits, &palette, rest, area.y);
}

/// Writes `piece` and the gap after it. Where it has a pill, that is what is clicked.
fn write_piece(row: &mut Row, hits: &mut HitMap, piece: Piece) {
    let hit = piece.hit;
    let (all, pill) = row.piece(piece);
    if let Some(hit) = hit {
        hits.add(pill.unwrap_or(all), hit);
    }
    row.gap(GAP);
}

/// The first row for a connection that has stopped, and for Restart.
fn draw_stopped(frame: &mut Frame, app: &mut App, area: Rect) {
    let full = usize::from(area.width);
    let words = (WORKER_STOPPED, WORKER_STOPPED_SHORT);
    let mut row = Row::new(&app.theme, area);
    if let Some(words) = beside_pill(" ✕ ", words, RESTART_PILL, full) {
        row.write(words, Role::Error);
        app.hits
            .add(row.write(RESTART_PILL, Role::Pill), HitId::WorkerRestart);
    } else {
        row.write(truncate("✕", full), Role::Error);
    }
    row.draw(frame);
}

#[cfg(test)]
mod tests;
