//! Buttons in a row: words on the colour of a button, each clicked where it stands.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::hit::{HitId, HitMap};
use crate::text::{truncate, width};
use crate::theme::{Role, Theme};

/// A button of a row.
pub(super) struct Pill<'a> {
    pub(super) label: &'a str,
    pub(super) role: Role,
    /// Whether Enter presses it.
    pub(super) focused: bool,
    /// What a click does; `None` while it does nothing.
    pub(super) hit: Option<HitId>,
}

impl<'a> Pill<'a> {
    pub(super) fn new(label: &'a str, hit: HitId) -> Self {
        Self {
            label,
            role: Role::Pill,
            focused: false,
            hit: Some(hit),
        }
    }

    /// One of several that the keys go through: the one that Enter presses stands out.
    pub(super) fn with_focus(label: &'a str, hit: HitId, focused: bool) -> Self {
        let role = if focused { Role::Pill } else { Role::StatusKey };
        let pill = Self::new(label, hit);
        Self {
            role,
            focused,
            ..pill
        }
    }

    /// Whether what it does is not possible now: a click on it tells why.
    pub(super) fn greyed(self, greyed: bool) -> Self {
        let role = if greyed { Role::Muted } else { self.role };
        Self { role, ..self }
    }
}

/// How many rows buttons with these labels take in `room` columns, each in full.
pub(super) fn rows_of(labels: &[&str], room: u16) -> u16 {
    let places = button_rows(labels, room.into());
    places.last().map_or(0, |(row, _)| row + 1)
}

/// How many rows they take where they stand close, one column apart.
pub(super) fn close_rows_of(labels: &[&str], room: u16) -> u16 {
    let widths = labels.iter().map(|label| (width(label) as u16).min(room));
    let widths: Vec<u16> = widths.collect();
    let places = flow(&widths, 1, Rect::new(0, 0, room, u16::MAX));
    places.last().map_or(0, |last| last.y + 1)
}

/// Of these ways to write the same buttons, the longest words first, the first one that has them
/// beside each other in `room` columns, as far apart as [`pill_row`] has them where it can; else
/// the last one. Each button comes with its place in the order of Tab.
pub(super) fn in_one_row<'a>(
    ways: impl IntoIterator<Item = Vec<(usize, &'a str)>>,
    room: u16,
) -> Vec<(usize, &'a str)> {
    let mut buttons = Vec::new();
    for way in ways {
        buttons = way;
        let labels: Vec<&str> = buttons.iter().map(|(_, label)| *label).collect();
        if rows_of(&labels, room) <= 1 {
            break;
        }
    }
    buttons
}

/// Draws `pills` from the left on the rows of `area`, and returns the columns that are left
/// beside the last of them.
///
/// Every button has a place, also where it is tight: they stand two columns apart, on as many
/// rows as they need; if there are fewer, one column apart, and then the widest are cut.
pub(super) fn pill_row(
    frame: &mut Frame,
    hits: &mut HitMap,
    theme: &Theme,
    area: Rect,
    pills: &[Pill],
) -> Rect {
    let widths: Vec<u16> = pills.iter().map(|pill| width(pill.label) as u16).collect();
    let mut rest = area;
    for (pill, at) in pills.iter().zip(places(&widths, area)) {
        frame.render_widget(
            Line::from(Span::styled(
                cut(pill.label, at.width.into()),
                theme.style(pill.role),
            )),
            at,
        );
        if let Some(hit) = pill.hit {
            hits.add(at, hit);
        }
        let x = at.right().saturating_add(GAP).min(area.right());
        rest = Rect::new(x, at.y, area.right() - x, 1);
    }
    rest
}

/// The words of a button in `room` columns. The blanks around them go before a letter does.
fn cut(label: &str, room: usize) -> String {
    let ways = [label, label.trim_end(), label.trim()];
    let whole = ways.into_iter().find(|way| width(way) <= room);
    whole.map_or_else(|| truncate(label.trim(), room), str::to_owned)
}

/// The columns between two buttons, where there is room.
const GAP: u16 = 2;

/// Where buttons of these widths stand in `area`. All of them, unless there is not even a
/// column for each.
fn places(widths: &[u16], area: Rect) -> Vec<Rect> {
    let at_most = |most: u16| -> Vec<u16> {
        let most = most.min(area.width);
        widths.iter().map(|width| (*width).min(most)).collect()
    };
    let whole = flow(&at_most(area.width), GAP, area);
    if fits(&whole, area) {
        return whole;
    }
    let widest = widths.iter().copied().max().unwrap_or(0).min(area.width);
    let mut cut = (1..=widest)
        .rev()
        .map(at_most)
        .find(|cut| fits(&flow(cut, 1, area), area))
        .unwrap_or_else(|| at_most(1));
    // What is still free makes a shorter one whole again.
    let mut shortest_first: Vec<usize> = (0..widths.len()).collect();
    shortest_first.sort_by_key(|at| widths[*at]);
    for at in shortest_first {
        let was = std::mem::replace(&mut cut[at], widths[at].min(area.width));
        if !fits(&flow(&cut, 1, area), area) {
            cut[at] = was;
        }
    }
    let mut placed = flow(&cut, 1, area);
    placed.retain(|at| at.y < area.bottom());
    placed
}

/// Whether buttons in these places are all inside `area`.
fn fits(placed: &[Rect], area: Rect) -> bool {
    placed.last().is_none_or(|last| last.y < area.bottom())
}

/// Buttons of these widths one after the other, on the next row where one has no room.
fn flow(widths: &[u16], gap: u16, area: Rect) -> Vec<Rect> {
    let mut placed = Vec::with_capacity(widths.len());
    let (mut x, mut y) = (area.x, area.y);
    for width in widths.iter().copied() {
        if x > area.x && x.saturating_add(width) > area.right() {
            x = area.x;
            y = y.saturating_add(1);
        }
        placed.push(Rect::new(x, y, width, 1));
        x = x.saturating_add(width).saturating_add(gap);
    }
    placed
}

/// Lays buttons out left to right, on as many rows as they need in `width` columns:
/// for each, its row and its column.
pub(super) fn button_rows(labels: &[&str], width: usize) -> Vec<(u16, u16)> {
    let mut at = Vec::with_capacity(labels.len());
    let (mut row, mut x) = (0u16, 0usize);
    for label in labels {
        let w = crate::text::width(label);
        if x > 0 && x + w > width {
            row += 1;
            x = 0;
        }
        at.push((row, x as u16));
        x += w + 2;
    }
    at
}

#[cfg(test)]
pub(super) mod tests;
