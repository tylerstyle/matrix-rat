//! The status line in the browser: centred on a phone, from the left beside the buttons on a
//! bigger screen. What does not fit is said shorter, then left out from the end.

use ratatui::Frame;
use ratatui::layout::Rect;

use super::buttons::{RightEnd, right_end};
use super::fit::{GAP, Piece, fit, pack, total};
use super::items::{Item, Thing, item, sync_status_label, waiting};
use super::notice::{Wrapped, draw_wrapped, wrap_pieces, wrap_waiting};
use super::row::Row;
use super::toast::{OPEN_PILL, Toast, draw_toast, has_toast_room, toast_alone, write_toast};
use super::update::{Update, update};
use crate::app::App;
use crate::matrix::SyncStatus;
use crate::text::{is_blank, truncate, width};
use crate::theme::Role;
use crate::ui::hit::HitId;

/// What the browser says after the connection, the most urgent first.
pub(super) const THINGS: [Thing; 11] = [
    Thing::Recording,
    Thing::Playback,
    Thing::Speed,
    Thing::Upload,
    Thing::Reading,
    Thing::Mentions,
    Thing::Reminder,
    Thing::DoNotDisturb,
    Thing::Note,
    Thing::Waits,
    Thing::Crash,
];

/// What stands on the line of a bigger screen.
pub(super) enum Layout {
    /// A toast alone.
    Toast(Toast),
    /// What is said of an update, alone, on these rows.
    Update(Update, Vec<String>),
    /// What does not fit on one row.
    Wrapped(Wrapped),
    /// One row; without the buttons where they gave way.
    Line(Option<RightEnd>),
}

impl Layout {
    pub(super) fn rows(&self) -> usize {
        match self {
            Self::Toast(toast) => toast.lines.len(),
            Self::Update(_, lines) => lines.len(),
            Self::Wrapped(notice) => notice.lines.len(),
            Self::Line(_) => 1,
        }
    }
}

/// What stands on a line of `line_width` columns that may have `max_rows` rows.
pub(super) fn layout(app: &App, line_width: u16, max_rows: u16) -> Layout {
    let buttons = right_end(app, line_width);
    let free = usize::from(buttons.free);
    if let Some(toast) = toast_alone(app, (0, free), line_width, max_rows) {
        return Layout::Toast(toast);
    }
    if app.toast.is_some() {
        return Layout::Line(Some(buttons));
    }
    if let Some(update) = update(app) {
        return if update.fits(free) {
            Layout::Line(Some(buttons))
        } else {
            Layout::Update(update, update.rows(line_width, max_rows))
        };
    }
    // Only for these the buttons give way, and the line grows.
    let urgent = [Thing::Note, Thing::Waits, Thing::Crash];
    if urgent.iter().all(|thing| item(app, *thing).is_none()) {
        return Layout::Line(Some(buttons));
    }
    // The first column stays blank.
    let fits = |room: usize| {
        let room = room.saturating_sub(1);
        let pieces = fit(items(app, true), room);
        (total(&pieces) <= room, pieces)
    };
    if fits(free).0 {
        return Layout::Line(Some(buttons));
    }
    let (whole, pieces) = fits(usize::from(line_width));
    if whole {
        return Layout::Line(None);
    }
    Layout::Wrapped(match waiting(app) {
        Some(notice) => wrap_waiting(notice, line_width, max_rows),
        None => wrap_pieces(&pieces, line_width, max_rows).0,
    })
}

/// All there is to say. The connection only where it is not as it should be, on a phone
/// without its mark (`marked`).
fn items(app: &App, marked: bool) -> Vec<Item> {
    let mut items = Vec::new();
    if let Some(sync) = &app.sync
        && !matches!(sync, SyncStatus::Synced)
    {
        let (mark, role, text) = sync_status_label(Some(sync));
        let segs = if marked {
            let words = if role == Role::Error {
                Role::Error
            } else {
                Role::Status
            };
            vec![(format!("{mark} "), role), (text.to_owned(), words)]
        } else {
            vec![(text.to_owned(), role)]
        };
        items.push(Item::same(segs, None));
    }
    items.extend(THINGS.iter().filter_map(|thing| item(app, *thing)));
    items
}

pub(super) fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    frame
        .buffer_mut()
        .set_style(area, app.theme.style(Role::Status));
    if app.key_bar {
        draw_phone(frame, app, Rect { height: 1, ..area });
        return;
    }
    match layout(app, area.width, area.height) {
        Layout::Toast(toast) => draw_toast(frame, app, area, toast),
        Layout::Update(update, rows) => update.draw_rows(frame, app, area, rows),
        Layout::Wrapped(notice) => draw_wrapped(frame, app, area, &notice),
        Layout::Line(buttons) => draw_row(frame, app, area, buttons),
    }
}

fn draw_row(frame: &mut Frame, app: &mut App, area: Rect, buttons: Option<RightEnd>) {
    // What is said ends before the buttons.
    let mut line = area;
    if let Some(buttons) = buttons {
        buttons.draw(frame, &app.theme, &mut app.hits, area);
        line.width = buttons.free;
    }
    let open_room = has_toast_room(app);
    let update = update(app);
    let mut row = Row::new(&app.theme, line);
    if let Some((text, _)) = &app.toast {
        write_toast(&mut row, &mut app.hits, text, open_room);
        row.draw(frame);
    } else if let Some(update) = update {
        row.gap(1);
        update.write(&mut row, &mut app.hits);
        row.draw(frame);
    } else {
        let room = usize::from(line.width).saturating_sub(1);
        let pieces = pack(fit(items(app, true), room), room);
        draw_pieces(frame, app, pieces, line, 1);
    }
}

fn draw_phone(frame: &mut Frame, app: &mut App, area: Rect) {
    let full = usize::from(area.width);
    let side_pad = match full {
        20.. => 2,
        3.. => 1,
        _ => 0,
    };
    let room = full.saturating_sub(side_pad * 2).max(1);
    // The blank columns before what is centred, and the line from there on.
    let before = |needed: usize| (full.saturating_sub(needed) / 2) as u16;
    let centred = |needed: usize| after(area, before(needed));

    if let Some((text, _)) = &app.toast {
        let open_room = has_toast_room(app) && room > width(OPEN_PILL) + 4;
        let pill = if open_room { width(OPEN_PILL) + 1 } else { 0 };
        let pad = if room >= 4 { " " } else { "" };
        let left = room.saturating_sub(pill + 2 * pad.len()).max(1);
        let words = format!("{pad}{}{pad}", on_one_row(text, left));
        app.toast_truncated = width(text) > left;
        let mut row = Row::new(&app.theme, centred(width(&words) + pill));
        let words = row.write(words, Role::Toast);
        if app.toast_truncated {
            app.hits.add(words, HitId::ToastDetails);
        }
        if open_room {
            row.gap(1);
            app.hits.add(row.write(OPEN_PILL, Role::Pill), HitId::Toast);
        }
        row.draw(frame);
        return;
    }
    if let Some(update) = update(app) {
        if let Some((words, pill)) = update.on_phone(room, full) {
            let needed = width(&words) + pill.map_or(0, width);
            let mut row = Row::new(&app.theme, centred(needed));
            row.write(words, Role::Banner);
            if let Some(pill) = pill {
                app.hits
                    .add(row.write(pill, Role::Pill), HitId::UpdateReload);
            }
            row.draw(frame);
        }
        return;
    }
    let short = items(app, false).into_iter().map(Piece::short).collect();
    let pieces = pack(short, room);
    let blank = before(total(&pieces));
    draw_pieces(frame, app, pieces, area, blank);
}

/// `text` on the `room` columns of a phone's row. That something came to nothing its user sees, and
/// wants to know why: where not all of a failure fits, its reason stays, and of what failed the
/// beginning, if there is room for more than that it could not be done. Anything else, also a failure
/// whose reason shows nothing, is cut at its end.
fn on_one_row(text: &str, room: usize) -> String {
    const COULD_NOT: &str = "Could not ";
    // (Three letters of what, and the "…".)
    const LEAST: usize = COULD_NOT.len() + 4;
    let failed = text.starts_with(COULD_NOT) && width(text) > room;
    let parts = text.split_once(": ");
    let Some((what, why)) = parts.filter(|(_, why)| failed && !is_blank(why)) else {
        return truncate(text, room);
    };
    match room.checked_sub(width(why) + 2) {
        Some(left) if left >= LEAST => format!("{}: {why}", truncate(what, left)),
        Some(_) | None => truncate(&as_a_sentence(why), room),
    }
}

fn as_a_sentence(words: &str) -> String {
    let mut letters = words.chars();
    let first = letters.next().into_iter().flat_map(char::to_uppercase);
    first.chain(letters).collect()
}

/// `line` without its first `blank` columns.
fn after(line: Rect, blank: u16) -> Rect {
    Rect {
        x: line.x + blank,
        width: line.width.saturating_sub(blank),
        ..line
    }
}

/// Draws `pieces` on `line` after `blank` columns. What is clicked is bigger than the words,
/// for a finger, as far as the line reaches.
fn draw_pieces(frame: &mut Frame, app: &mut App, pieces: Vec<Piece>, line: Rect, blank: u16) {
    let mut row = Row::new(&app.theme, after(line, blank));
    let mut spans = Vec::with_capacity(pieces.len());
    let mut hits = Vec::with_capacity(pieces.len());
    for piece in pieces {
        if !spans.is_empty() {
            row.gap(GAP);
        }
        hits.push(piece.hit);
        let (at, _) = row.piece(piece);
        spans.push((at.x, at.width));
    }
    let wider = packed_item_hit_rects(&spans, line.x, line.right());
    for (span, hit) in wider.into_iter().zip(hits) {
        if let (Some((x, width)), Some(hit)) = (span, hit) {
            app.hits.add(Rect::new(x, line.y, width, 1), hit);
        }
    }
    row.draw(frame);
}

const MIN_ACTIVITY_HIT_W: u16 = 5;

/// Computes non-overlapping, row-clamped horizontal hit spans `(x, width)` for packed
/// activity items laid out left-to-right with gaps between them.
///
/// Every item takes at least 1 cell into adjacent gaps or free space on each side and
/// grows symmetrically to at least [`MIN_ACTIVITY_HIT_W`] cells where space allows,
/// clamped to `row_left..row_right` and never crossing the midpoint of a neighbour's gap.
fn packed_item_hit_rects(
    spans: &[(u16, u16)],
    row_left: u16,
    row_right: u16,
) -> Vec<Option<(u16, u16)>> {
    let mut out = Vec::with_capacity(spans.len());
    for (idx, &(x, w)) in spans.iter().enumerate() {
        if w == 0 || x >= row_right || row_left >= row_right {
            out.push(None);
            continue;
        }
        let end = x.saturating_add(w).min(row_right);
        let vis_w = end.saturating_sub(x);
        if vis_w == 0 {
            out.push(None);
            continue;
        }
        let min_l = if idx == 0 {
            row_left
        } else {
            let (prev_x, prev_w) = spans[idx - 1];
            let prev_end = prev_x.saturating_add(prev_w).min(row_right);
            prev_end
                .saturating_add(x.saturating_sub(prev_end) / 2)
                .max(row_left)
        };
        let max_r = if idx + 1 == spans.len() {
            row_right
        } else {
            let (next_x, _) = spans[idx + 1];
            end.saturating_add(next_x.saturating_sub(end) / 2)
                .min(row_right)
        };
        let pad = MIN_ACTIVITY_HIT_W.saturating_sub(vis_w).div_ceil(2).max(1);
        let mut l = x.saturating_sub(pad).max(min_l);
        let mut r = end.saturating_add(pad).min(max_r);
        let cur_w = r.saturating_sub(l);
        if cur_w < MIN_ACTIVITY_HIT_W {
            let need = MIN_ACTIVITY_HIT_W - cur_w;
            let grow_r = need.min(max_r.saturating_sub(r));
            r += grow_r;
            let still = need - grow_r;
            let grow_l = still.min(l.saturating_sub(min_l));
            l -= grow_l;
        }
        let hit_w = r.saturating_sub(l);
        out.push((hit_w > 0).then_some((l, hit_w)));
    }
    out
}

#[cfg(test)]
mod tests;
