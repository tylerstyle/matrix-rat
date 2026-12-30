//! The rows that are in view are drawn, each with what a click on it does.
//!
//! Two things are decided only here, not when the rows are laid out: what the rows of a voice message say
//! while it loads or plays, and on which row of a message its buttons have room.

use std::ops::RangeInclusive;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use super::notes;
use super::place::Anchor;
use super::row::{INDENT, Row};
use super::sound::sound_row;
use crate::app::{App, TimelineState};
use crate::model::Message;
use crate::text::{line_width, width};
use crate::theme::Role;
use crate::ui::draw_line;
use crate::ui::hit::{HitId, HitMap};

/// Which rows of the room are in view, and where on the screen.
pub(super) struct InView<'a> {
    /// All rows of the room.
    rows: &'a [Row],
    /// Where the rows go.
    pub(super) area: Rect,
    /// The first row in view, and the one after the last.
    top: usize,
    end: usize,
    /// How many rows stay empty at the top: a short conversation sits at the bottom, next to the
    /// composer.
    pad: u16,
}

impl<'a> InView<'a> {
    pub(super) fn new(rows: &'a [Row], area: Rect, top: usize) -> Self {
        let height = usize::from(area.height);
        Self {
            rows,
            area,
            top,
            end: (top + height).min(rows.len()),
            pad: height.saturating_sub(rows.len()) as u16,
        }
    }

    /// Row `n`'s place on the screen.
    fn place(&self, n: usize) -> Rect {
        Rect {
            y: self.area.y + self.pad + (n - self.top) as u16,
            height: 1,
            ..self.area
        }
    }

    /// The rows in view, each with its place on the screen.
    pub(super) fn rows(&self) -> impl Iterator<Item = (Rect, &'a Row)> {
        (self.top..self.end).map(|n| (self.place(n), &self.rows[n]))
    }

    /// What is painted over rows that are kept free for it. `part`: what a row holds of such a thing, if
    /// it does. For each thing in view: what its first row in view holds, the message it is of, and
    /// where its rows in view are, without the indent.
    pub(super) fn painted<T>(
        &self,
        part: impl Fn(&'a Row) -> Option<T>,
    ) -> impl Iterator<Item = (T, usize, Rect)> {
        let indent = INDENT.len() as u16;
        let mut next = self.top;
        std::iter::from_fn(move || {
            loop {
                let (first, row) = (next, self.rows[..self.end].get(next)?);
                next += 1;
                let Some(held) = part(row) else {
                    continue;
                };
                let more = self.rows[next..self.end].iter();
                next += more
                    .take_while(|other| other.source == row.source && part(other).is_some())
                    .count();
                let rect = Rect {
                    x: self.area.x + indent,
                    width: self.area.width.saturating_sub(indent),
                    height: (next - first) as u16,
                    ..self.place(first)
                };
                return Some((held, row.source, rect));
            }
        })
    }

    /// The messages that have a row in view.
    pub(super) fn messages(&self) -> Option<RangeInclusive<usize>> {
        let shown = self.rows.get(self.top..self.end)?;
        Some(shown.first()?.source..=shown.last()?.source)
    }

    /// The rows in view and those within a page of it.
    pub(super) fn near(&self) -> &'a [Row] {
        let height = usize::from(self.area.height);
        let end = (self.top + 2 * height).min(self.rows.len());
        &self.rows[self.top.saturating_sub(height)..end]
    }

    /// How many positions the view can be scrolled to, and which of them it is at.
    pub(super) fn position(&self) -> (usize, usize) {
        let height = usize::from(self.area.height);
        (self.rows.len().saturating_sub(height) + 1, self.top)
    }

    /// What is at the bottom of a scrolled or detached view, to stay there (see [`Anchor`]).
    pub(super) fn anchor(&self, view: &TimelineState, messages: &[Message]) -> Option<Anchor> {
        if view.scroll == 0 && !view.detached {
            return None;
        }
        Anchor::at(self.end.checked_sub(1)?, self.rows, messages, view.scroll)
    }
}

/// A row as it is drawn in this frame.
struct Drawn<'a> {
    row: &'a Row,
    rect: Rect,
    /// Its message is selected.
    lit: bool,
    /// How many of its columns are before the read marker at its end, if it has one.
    before_marker: u16,
    /// What it says instead of its own words, and the columns of the speed of playback in that: a row of
    /// the sound that loads or plays.
    sounding: Option<(Line<'static>, Option<(u16, u16)>)>,
}

/// Draws the rows in view of the room at `open`, and notes whether the selected message is among them.
pub(super) fn draw_rows(frame: &mut Frame, app: &mut App, open: usize, seen: &InView) {
    let selected = app.timeline.selected;
    // The sound that loads or plays, where it is in this room: rows of its message look
    // different meanwhile, without being laid out again.
    let sound = app.audio_in(&app.rooms[open]);
    let speed = app.audio_bar_speed();
    // The message whose buttons are still to be put on a row with room for them.
    let mut waiting: Option<(usize, notes::Buttons)> = None;
    let mut selected_in_view = false;
    for (rect, row) in seen.rows() {
        let lit = row.msg.is_some() && row.msg == selected;
        if let Some(msg) = row.msg {
            if lit {
                selected_in_view = true;
                let style = app.theme.style(Role::MessageSelected);
                frame.buffer_mut().set_style(rect, style);
            }
            app.hits.add(rect, HitId::Message(msg));
        }
        // A read marker at the end of the row stays where it is, and its gap with it.
        let kept = row.audio.map_or(0, |part| part.marker).min(rect.width);
        let before_marker = rect.width - kept;
        let sounding = row
            .audio
            .zip(sound)
            .filter(|(_, (at, _))| *at == row.source)
            .and_then(|(part, (at, view))| {
                let message = app.rooms[open].messages.get(at)?;
                let gap = if kept > 0 { 2 } else { 0 };
                let widths = (
                    usize::from(before_marker).saturating_sub(gap),
                    usize::from(rect.width),
                );
                let images = &mut app.images;
                sound_row(part, view, speed, message, widths, &app.theme, images)
            });
        let drawn = Drawn {
            row,
            rect,
            lit,
            before_marker,
            sounding,
        };
        drawn.draw(frame);
        drawn.add_hits(&mut app.hits);
        drawn.draw_buttons(frame, app, open, &mut waiting);
        drawn.add_hits_of_sound(&mut app.hits);
    }
    app.timeline.selected_in_view = selected_in_view;
}

impl Drawn<'_> {
    fn draw(&self, frame: &mut Frame) {
        let (buffer, rect) = (frame.buffer_mut(), self.rect);
        draw_line(buffer, rect, &self.row.line);
        let Some((line, _)) = &self.sounding else {
            return;
        };
        // What the row said is gone from under the sound, with its underlines
        // (a link in a file name); the row's colours stay.
        let over = Rect {
            width: self.before_marker,
            ..rect
        };
        for x in over.x..over.right() {
            if let Some(cell) = buffer.cell_mut((x, over.y)) {
                cell.set_symbol(" ");
                cell.modifier.remove(Modifier::UNDERLINED);
            }
        }
        // Over all of what the row said, and no further than its marker.
        let pad = usize::from(over.width).saturating_sub(line_width(line));
        let mut line = line.clone();
        line.spans.push(Span::raw(" ".repeat(pad)));
        draw_line(buffer, over, &line);
    }

    /// The columns from `start` to `end` of the row, as far as it has them.
    fn columns(&self, start: u16, end: u16) -> Rect {
        let start = start.min(self.rect.width);
        let end = end.clamp(start, self.rect.width);
        Rect {
            x: self.rect.x + start,
            width: end - start,
            ..self.rect
        }
    }

    /// The clicks on links, reactions and the like, as they were laid out.
    fn add_hits(&self, hits: &mut HitMap) {
        for (start, end, id) in &self.row.hits {
            // Under a sound only the marker's part of the row is still what was laid
            // out: a click elsewhere must not reach what is no longer shown.
            if self.sounding.is_none() || *start >= self.before_marker {
                hits.add(self.columns(*start, *end), *id);
            }
        }
    }

    /// The buttons that transcribe and translate, at the free end of the first row
    /// of their message that has room for them (see `notes`). `waiting`: the message of the row before,
    /// and its buttons if they have no place yet.
    fn draw_buttons(
        &self,
        frame: &mut Frame,
        app: &mut App,
        open: usize,
        waiting: &mut Option<(usize, notes::Buttons)>,
    ) {
        let (row, rect, lit) = (self.row, self.rect, self.lit);
        let Some(msg) = row.msg else {
            return;
        };
        if waiting.as_ref().is_none_or(|(of, _)| *of != msg) {
            let message = app.rooms[open].messages.get(msg);
            let buttons = message.map(|message| notes::buttons(app, message, lit));
            *waiting = Some((msg, buttons.unwrap_or_default()));
        }
        if row.image.is_some() || self.sounding.is_some() {
            return;
        }
        // What the row says, and where what is aligned to its end begins.
        let (taken, end) = notes::free_part(row, usize::from(rect.width));
        if let Some((_, buttons)) = waiting
            && let Some(placed) = notes::place(buttons, taken, end)
        {
            for (col, label, kind) in placed {
                let spot = Rect::new(rect.x + col, rect.y, width(&label) as u16, 1);
                let style = notes::button_style(&app.theme, lit);
                frame.render_widget(Line::from(Span::styled(label, style)), spot);
                app.hits.add(spot, HitId::NoteButton(msg, kind));
            }
            buttons.clear();
        }
    }

    /// All of the row that took the first line's place stops the sound; the speed pill
    /// sits on top of it so clicking the speed cycles playback speed instead.
    fn add_hits_of_sound(&self, hits: &mut HitMap) {
        if let (Some(part), Some((line, speed))) = (self.row.audio, &self.sounding)
            && part.head
            && part.first
        {
            let said = self.columns(INDENT.len() as u16, line_width(line) as u16);
            hits.add(said, HitId::PlayMedia(self.row.source));
            if let Some((start, end)) = *speed {
                hits.add(self.columns(start, end), HitId::AudioSpeed);
            }
        }
    }
}

#[cfg(test)]
mod tests;
