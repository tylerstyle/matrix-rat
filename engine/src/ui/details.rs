//! Drawing the message details popup: the facts, or the source.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::hit::HitId;
use super::pills::{Pill, pill_row, rows_of};
use super::text_popup::{TextPopup, room_for_text, text_popup};
use crate::app::App;
use crate::details::{DetailsPopup, DetailsView, Tone};
use crate::text::wrap;
use crate::theme::{Role, Theme};

/// The popup's width, where the screen has it.
const WIDTH: u16 = 76;
/// Room for the labels in front of the facts.
const LABEL: usize = 10;

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect, details: &mut DetailsPopup) {
    let (title, footer, flip, copy) = match details.view {
        DetailsView::Facts => (
            "Message details",
            "↑↓ scroll · v source · c copy ID · Esc close",
            " View source ",
            " Copy event ID ",
        ),
        DetailsView::Source => (
            "Message source",
            "↑↓ scroll · v details · c copy JSON · Esc back",
            " Back to details ",
            " Copy JSON ",
        ),
    };
    let theme = app.theme.clone();
    let room = room_for_text(area, WIDTH);
    let mut text = match details.view {
        DetailsView::Facts => facts(&theme, details, room.into()),
        DetailsView::Source => source(&theme, details, room.into()),
    };
    // The buttons are the end of the text and scroll with it: the facts come first.
    text.push(Line::default());
    let above = text.len();
    let buttons = above..above + usize::from(rows_of(&[flip, copy], room));
    text.resize(buttons.end, Line::default());
    let show = TextPopup {
        width: WIDTH,
        title,
        footer,
        text,
        ..TextPopup::default()
    };
    let Some((inner, _)) = text_popup(frame, app, area, &mut details.lines, show) else {
        return;
    };
    // The rows of the window that are theirs.
    let row = |line: usize| {
        let below = line.saturating_sub(details.lines.scroll);
        inner.y + below.min(inner.height.into()) as u16
    };
    let (top, end) = (row(buttons.start), row(buttons.end));
    let rows = Rect::new(inner.x, top, inner.width, end - top);
    let pills = [
        Pill::new(flip, HitId::DetailsFlip),
        Pill::new(copy, HitId::DetailsCopy),
    ];
    pill_row(frame, &mut app.hits, &theme, rows, &pills);
}

/// The facts, each value wrapped beside its label (cached per width).
fn facts(theme: &Theme, details: &mut DetailsPopup, room: usize) -> Vec<Line<'static>> {
    let value_room = room.saturating_sub(LABEL).max(8);
    details
        .wrapped_facts(value_room)
        .iter()
        .map(|(label, part, tone)| {
            Line::from(vec![
                Span::styled(format!("{label:<LABEL$}"), theme.style(Role::Muted)),
                Span::styled(part.clone(), theme.style(role(*tone))),
            ])
        })
        .collect()
}

/// The source, wrapped to the width (kept between draws: it can be long).
fn source(theme: &Theme, details: &mut DetailsPopup, room: usize) -> Vec<Line<'static>> {
    let room = room.max(8);
    if details.wrapped.as_ref().is_none_or(|(at, _)| *at != room) {
        let wrapped = details
            .source_lines()
            .into_iter()
            .flat_map(|(line, tone)| wrap(&line, room).into_iter().map(move |part| (part, tone)))
            .collect();
        details.wrapped = Some((room, wrapped));
    }
    details
        .wrapped
        .as_ref()
        .map(|(_, lines)| {
            lines
                .iter()
                .map(|(line, tone)| {
                    Line::from(Span::styled(line.clone(), theme.style(role(*tone))))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn role(tone: Tone) -> Role {
    match tone {
        Tone::Normal => Role::Text,
        Tone::Muted => Role::Muted,
        Tone::Warning => Role::Error,
    }
}

#[cfg(test)]
mod tests;
