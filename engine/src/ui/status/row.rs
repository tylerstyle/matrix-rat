//! A row of the status line while it is written, from left to right. Whatever is clicked gets
//! the very columns that its words were given.

use std::borrow::Cow;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use super::fit::Piece;
use crate::text::{truncate, width};
use crate::theme::{Role, Theme};

pub(super) struct Row<'a> {
    theme: &'a Theme,
    /// The row. What is written past its end is not seen, nor clicked.
    area: Rect,
    /// The column after what is written.
    end: u16,
    spans: Vec<Span<'a>>,
}

impl<'a> Row<'a> {
    /// The first row of `area`.
    pub(super) fn new(theme: &'a Theme, area: Rect) -> Self {
        Self {
            theme,
            area: Rect { height: 1, ..area },
            end: area.x,
            spans: Vec::new(),
        }
    }

    pub(super) fn end(&self) -> u16 {
        self.end
    }

    /// Writes `text`, and says where it stands.
    pub(super) fn write(&mut self, text: impl Into<Cow<'a, str>>, role: Role) -> Rect {
        let text = text.into();
        let mut style = self.theme.style(role);
        if role == Role::Pill {
            style = style.add_modifier(Modifier::BOLD);
        }
        let start = self.end;
        self.end = start.saturating_add(width(&text) as u16);
        self.spans.push(Span::styled(text, style));
        self.seen_from(start)
    }

    /// Writes all of `piece`, and says where it stands, and where the pill in it, if any.
    pub(super) fn piece(&mut self, piece: Piece) -> (Rect, Option<Rect>) {
        let start = self.end;
        let mut pill = None;
        for (text, role) in piece.segs {
            let at = self.write(text, role);
            if role == Role::Pill {
                pill = Some(at);
            }
        }
        (self.seen_from(start), pill)
    }

    pub(super) fn gap(&mut self, columns: usize) {
        self.write(" ".repeat(columns), Role::Status);
    }

    /// What is seen of the row from the column `start` to its end.
    fn seen_from(&self, start: u16) -> Rect {
        let (start, end) = (
            start.min(self.area.right()),
            self.end.min(self.area.right()),
        );
        Rect::new(start, self.area.y, end - start, 1)
    }

    pub(super) fn draw(self, frame: &mut Frame) {
        crate::ui::draw_line(frame.buffer_mut(), self.area, &Line::from(self.spans));
    }
}

/// The words before `pill` where the two have a row of `room` columns to themselves: `long`,
/// else `short`, else the beginning of it, all after `lead`; no words where only the pill fits,
/// and `None` where not even that does.
pub(super) fn beside_pill(
    lead: &str,
    (long, short): (&str, &str),
    pill: &str,
    room: usize,
) -> Option<String> {
    let left = room.checked_sub(width(pill))?;
    for (words, gap) in [(long, "  "), (short, "  "), (short, " ")] {
        let words = format!("{lead}{words}{gap}");
        if width(&words) <= left {
            return Some(words);
        }
    }
    let cut = left.saturating_sub(width(lead) + 1);
    Some(if cut > 0 {
        format!("{lead}{} ", truncate(short, cut))
    } else {
        String::new()
    })
}

#[cfg(test)]
mod tests;
