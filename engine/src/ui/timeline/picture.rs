//! Rows that are kept free for a picture, for big emoji or for custom ones, and what is painted over them
//! later in the frame.

use std::collections::BTreeSet;
use std::sync::Arc;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::lay::Lay;
use super::marker::{marker_lines, marker_width, push_marker};
use super::row::{BigRow, INDENT, ImageRow, Row};
use super::view::InView;
use crate::app::App;
use crate::images::{EMOTE_CELLS, ImageStore, Slot};
use crate::model::{Message, MsgKind, SendState};
use crate::text::{truncate, width, wrap};
use crate::theme::Role;
use crate::ui::hit::HitId;
use crate::ui::{image, jumbo};

/// The rows of a message's picture, if it has one: they are kept free here, and painted over when
/// drawn. Gives what is to be said under them: its caption, and without pictures the text, which
/// names the file. `None`: nothing.
pub(super) fn picture_rows<'m>(
    i: usize,
    message: &'m Message,
    lay: &Lay,
    rows: &mut Vec<Row>,
) -> Option<&'m str> {
    let Some(image) = &message.image else {
        return Some(&message.body);
    };
    let slot = lay.images.slot(image, lay.body_width);
    let start = INDENT.len() as u16;
    match &slot {
        Slot::Cells(cols, count) => {
            rows.extend((0..*count).map(|row| Row {
                hits: vec![(start, start + cols, HitId::Image(i))],
                image: Some(ImageRow {
                    row,
                    cols: *cols,
                    rows: *count,
                }),
                ..Row::plain(Line::from(Span::raw(INDENT)), Some(i))
            }));
        }
        Slot::Failed(reason) if message.file.is_none() => {
            rows.extend(
                missing(&image.name, reason, lay.body_width)
                    .into_iter()
                    .map(|text| {
                        let end = start + width(&text) as u16;
                        Row {
                            // Clicking tries again, through the viewer.
                            hits: vec![(start, end, HitId::Image(i))],
                            ..Row::plain(
                                Line::from(vec![
                                    Span::raw(INDENT),
                                    Span::styled(text, lay.theme.style(Role::Muted)),
                                ]),
                                Some(i),
                            )
                        }
                    }),
            );
        }
        Slot::Failed(_) | Slot::Off => {}
    }
    if slot == Slot::Off || message.file.is_some() {
        return Some(&message.body);
    }
    image
        .caption
        .as_deref()
        .filter(|caption| !caption.is_empty())
}

/// What stands for the picture `name`, which is not shown for this `reason`: in one line, `max`
/// columns wide, where the end of a long name gives way to it. The reason is always there whole: where
/// it leaves less than [`NAME_AT_LEAST`] of the name, it has lines of its own below it.
fn missing(name: &str, reason: &str, max: usize) -> Vec<String> {
    const SIGN: &str = "🖼  ";
    let rest = format!(" — {reason}");
    if let Some(left) = max.checked_sub(width(SIGN) + width(&rest))
        && left >= NAME_AT_LEAST.min(width(name))
    {
        return vec![format!("{SIGN}{}{rest}", truncate(name, left))];
    }
    let mut lines = vec![truncate(&format!("{SIGN}{name}"), max)];
    lines.extend(wrap(reason, max));
    lines
}

/// So much of a long name is worth showing beside the reason.
const NAME_AT_LEAST: usize = 8;

/// The rows of a message drawn big: blank, as wide as the emoji of `block`, which are
/// drawn over them at the end of the frame (see [`jumbo`]). What is shown after a
/// message's text goes beside the last one, or on rows of its own.
pub(super) fn big_rows(
    i: usize,
    block: jumbo::Block,
    parts: Vec<(String, Role)>,
    lay: &Lay,
) -> Vec<Row> {
    let Lay {
        max_width,
        body_width,
        theme,
        ..
    } = *lay;
    let block = Arc::new(block);
    let cols = usize::from(block.cols());
    let mut rows: Vec<Row> = (0..block.rows())
        .map(|row| Row {
            big: Some(BigRow {
                row,
                block: Arc::clone(&block),
            }),
            ..Row::plain(
                Line::from(vec![Span::raw(INDENT), Span::raw(" ".repeat(cols))]),
                Some(i),
            )
        })
        .collect();
    if parts.is_empty() {
        return rows;
    }
    if INDENT.len() + cols + 1 + marker_width(&parts) <= max_width
        && let Some(last) = rows.last_mut()
    {
        push_marker(&mut last.line.spans, parts, |role| theme.style(role));
    } else {
        for line in marker_lines(parts, body_width, |role| theme.style(role)) {
            rows.push(Row::plain(line, Some(i)));
        }
    }
    rows
}

/// Whether the custom emoji in the text of `message` may be shown as pictures: the
/// terminal can draw them, and the message is an ordinary one from someone who is not
/// ignored (a deleted one, or one that could not be decrypted, shows nothing of them).
pub(super) fn emote_pictures(
    message: &Message,
    images: &ImageStore,
    ignored: &BTreeSet<String>,
) -> bool {
    images.emote_pictures()
        && matches!(
            message.kind,
            MsgKind::Text | MsgKind::Emote | MsgKind::Notice
        )
        && !message
            .sender_id
            .as_deref()
            .is_some_and(|id| ignored.contains(id))
}

/// What is drawn over the messages later in the frame. Nothing new is sent to the terminal
/// where something is drawn over it: such a transmission never arrives, and the other
/// copies of that picture on screen would stay empty (see `ImageStore::verify`). A picture
/// already sent shows around them.
pub(super) struct Over {
    /// A popup is open: it lies over all of them.
    all: bool,
    /// The pills in the corners, the completion popup.
    parts: Vec<Rect>,
}

impl Over {
    pub(super) fn new(all: bool, parts: impl Iterator<Item = Rect>) -> Self {
        Self {
            all,
            parts: parts.collect(),
        }
    }

    /// Whether any of `area` is covered: an untransmitted Kitty image (or emote) must not lose
    /// its data under a corner pill or completion list even if its top-left cell is uncovered.
    fn covers(&self, area: Rect) -> bool {
        self.all || self.parts.iter().any(|part| part.intersects(area))
    }
}

/// Paints the pictures over the rows kept free for them; what is scrolled out of the view is
/// left out.
pub(super) fn draw_pictures(
    frame: &mut Frame,
    app: &mut App,
    open: usize,
    seen: &InView,
    over: &Over,
) {
    let browser = app.platform().is_browser();
    for (slot, source, area) in seen.painted(|row| row.image) {
        let Some(message) = app.rooms[open].messages.get(source) else {
            continue;
        };
        let Some(info) = &message.image else {
            continue;
        };
        let sent = message.state != SendState::Failed;
        let gif_loop = message.is_gif_loop() && sent;
        let picture = Rect {
            width: area.width.min(slot.cols),
            ..area
        };
        let inline = image::Inline {
            info,
            area,
            skip: slot.row,
            size: (slot.cols, slot.rows),
            play_mark: message.is_playable() && sent && !gif_loop,
            gif_loop,
            // In the browser, `#avatars` clips around `overlay_cutouts` instead of dropping
            // partially covered inline pictures.
            covered: if browser {
                over.all
            } else {
                over.covers(picture)
            },
        };
        image::draw_inline(frame, &mut app.images, &app.theme, inline);
    }
}

/// Keeps the cells of big emoji: they are drawn at the end of the frame, when it is known what
/// lies over them (see [`jumbo`]).
pub(super) fn keep_big_emoji(frame: &mut Frame, app: &mut App, seen: &InView) {
    for (big, _, area) in seen.painted(|row| row.big.as_ref()) {
        let rect = Rect {
            width: big.block.cols().min(area.width),
            ..area
        };
        app.jumbo.put(frame.buffer_mut(), rect, big.row, &big.block);
    }
}

/// Paints the pictures of custom emoji, over the two cells kept for each. Until one can be drawn
/// (it is held back where it could be painted over, see `ImageStore::inline`) the cells stay
/// empty. The same emoji is often on screen more than once: its data travels with the first copy
/// that nothing is drawn over.
pub(super) fn draw_emotes(frame: &mut Frame, app: &mut App, seen: &InView, over: &Over) {
    let (columns, lines) = EMOTE_CELLS;
    for (line, row) in seen.rows() {
        for spot in &row.emotes {
            let rect = Rect::new(line.x + spot.col, line.y, columns, lines);
            if rect.right() <= line.right() {
                let covered = over.covers(rect);
                image::draw_emote(frame, &mut app.images, &app.theme, &spot.url, rect, covered);
            }
        }
    }
}

#[cfg(test)]
mod tests;
