//! Big emoji: a message of one to five emoji and nothing else is drawn in two or three
//! rows instead of one.
//!
//! Three things can draw one:
//! - a terminal with kitty's text sizing protocol (`OSC 66`): it draws the emoji itself,
//!   over a block of cells (`shell::terminal::termquery` asks for it at start);
//! - the browser's page: a `<span>` over the grid (see [`JumboPlacement`]);
//! - kitty's graphics, for custom emoji, which are pictures anyway.
//!
//! Where none does, the message is laid out and drawn as ever.
//!
//! The timeline lays out a block of blank cells ([`Block`]) and, when it draws, marks
//! them ([`Jumbo::put`]). What is drawn later in the frame (popups, menus, the
//! timeline's pills) goes over the marks like over anything else. At the very end
//! [`settle`] looks at what is left of them: a block that is all there gets its big
//! emoji; one that is cut by the timeline's edge or partly covered gets them at normal
//! size, in one of its rows. So nothing has to know in advance what covers what. The
//! browser's page can show a part of one: it cuts them at the edge, and around a menu or
//! a pill (`App::overlay_cutouts`) as it does with photos, so there they stay big.
//!
//! In a terminal a big emoji is one thing over all of its cells: writing to any cell of
//! its first row removes all of it, and what is written to one of its lower rows lands
//! beside it. ratatui sends what changed row by row, from the top. So the block's first
//! cell carries the sequence (as wide as the block), and the others are never sent
//! ([`CellDiffOption::Skip`]). When the block goes or moves, all of its cells differ from
//! what comes: the first row is written before the others, which removes it, or the
//! block is drawn over the old one, which removes that too. Nothing else has to
//! remember what stands where, and a cleared screen (a resize, `Ctrl-Z`) is no
//! different from an empty one.

// The emoji are someone else's text: only what the `emojis` crate knows is drawn, and
// nothing is cut inside a letter.
#![cfg_attr(not(test), warn(clippy::indexing_slicing, clippy::string_slice))]

use std::num::NonZeroU16;
use std::sync::Arc;

use ratatui::Frame;
use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::Rect;
use ratatui::style::Style;
use unicode_segmentation::UnicodeSegmentation;

use crate::app::App;
use crate::images::EMOTE_CELLS;
use crate::model::{Message, MsgKind};
use crate::rich::{Format, Rich};
use crate::text::width;

/// The most emoji a message may have to be drawn big.
const MAX_EMOJI: usize = 5;
/// Up to this many are drawn in three rows, more in two.
const LARGEST_UP_TO: usize = 2;
/// The most text of a message that is looked at: five of the longest emoji (35 bytes)
/// and spaces between them fit.
const MAX_BYTES: usize = 256;
/// What the cells of a block hold until the frame is finished. Nothing else can put it
/// there: text with control characters is cleaned, and ratatui leaves them out.
const MARK: &str = "\u{1}";

/// What can be drawn big here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub(crate) struct Support {
    /// The setting "Big emoji".
    on: bool,
    /// Unicode emoji: the terminal draws text larger, or this is the browser. (Custom
    /// emoji need their picture, wherever that is drawn.)
    text: bool,
}

impl Support {
    pub(crate) fn of(app: &App) -> Self {
        Self {
            on: app.big_emoji,
            text: app.platform.is_browser() || app.found.text_sizing == Some(true),
        }
    }

    #[cfg(test)]
    pub(crate) fn all() -> Self {
        Self {
            on: true,
            text: true,
        }
    }

    /// Custom emoji only, as in a terminal with pictures that draws no larger text.
    #[cfg(test)]
    pub(crate) fn pictures_only() -> Self {
        Self {
            on: true,
            text: false,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
enum Emoji {
    /// As the `emojis` crate writes it, not as the sender did: with the U+FE0F that
    /// makes it an emoji where it was left out.
    Unicode(&'static str),
    /// A custom emoji, by the address of its picture.
    Custom(String),
}

/// The emoji of a message that is drawn big, and how big.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Block {
    emoji: Vec<Emoji>,
    /// How many rows it takes; each emoji takes twice as many columns.
    scale: u16,
}

/// Hand-written: which emoji they are is what the message says.
impl std::fmt::Debug for Block {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Block")
            .field("emoji", &self.emoji.len())
            .field("scale", &self.scale)
            .finish()
    }
}

impl Block {
    /// The block of `message` (whose text is `rich`, with the custom emoji that are
    /// shown as pictures marked), if it is drawn big in `room` columns.
    pub(crate) fn of(
        message: &Message,
        rich: &Rich,
        support: Support,
        room: usize,
    ) -> Option<Self> {
        if !support.on
            || message.kind != MsgKind::Text
            || message.image.is_some()
            || message.file.is_some()
            || message.poll.is_some()
        {
            return None;
        }
        let emoji = only_emoji(rich)?;
        if !support.text && emoji.iter().any(|emoji| matches!(emoji, Emoji::Unicode(_))) {
            return None;
        }
        let largest = if emoji.len() <= LARGEST_UP_TO { 3 } else { 2 };
        // One step smaller where there is little room, then as ever.
        let scale = (2..=largest)
            .rev()
            .find(|scale| emoji.len() * 2 * usize::from(*scale) <= room)?;
        Some(Self { emoji, scale })
    }

    pub(crate) fn rows(&self) -> u16 {
        self.scale
    }

    pub(crate) fn cols(&self) -> u16 {
        // Five at most, of six columns at most.
        self.emoji.len() as u16 * self.scale * 2
    }
}

/// The emoji of a text that is nothing else: one to [`MAX_EMOJI`] of them on one line,
/// with or without spaces, with no formatting, link or spoiler. An emoji is one character
/// as the reader sees it (a flag, a keycap, one with a skin tone, a family) that the
/// `emojis` crate knows; one written to be shown as text (U+FE0E) is none. A custom emoji
/// counts where its picture is shown.
fn only_emoji(rich: &Rich) -> Option<Vec<Emoji>> {
    let [line] = rich.lines.as_slice() else {
        return None;
    };
    if !line.prefix.is_empty()
        || !line.hanging.is_empty()
        || line.preformatted
        || line.block.is_some()
        || line.table.is_some()
        || !rich.links.is_empty()
    {
        return None;
    }
    let mut found = Vec::new();
    let mut bytes = 0;
    for segment in &line.segments {
        if let Some(custom) = segment.format.emote {
            let plain = Format {
                emote: Some(custom),
                ..Format::default()
            };
            let custom = rich.emotes.get(custom)?;
            if segment.format != plain || !custom.picture {
                return None;
            }
            found.push(Emoji::Custom(custom.url.clone()));
        } else {
            bytes += segment.text.len();
            if segment.format != Format::default() || bytes > MAX_BYTES {
                return None;
            }
            for character in segment.text.graphemes(true) {
                if character.chars().all(char::is_whitespace) {
                    continue;
                }
                if character.contains('\u{fe0e}') {
                    return None;
                }
                found.push(Emoji::Unicode(emojis::get(character)?.as_str()));
                if found.len() > MAX_EMOJI {
                    return None;
                }
            }
        }
        if found.len() > MAX_EMOJI {
            return None;
        }
    }
    (!found.is_empty()).then_some(found)
}

/// One big emoji for the browser's page to draw over the grid, whose cells there are
/// blank. Empty in the terminal.
#[derive(Clone, PartialEq, Eq)]
pub struct JumboPlacement {
    pub emoji: &'static str,
    /// The first visible cell.
    pub x: u16,
    pub y: u16,
    /// The visible size in cells.
    pub width: u16,
    pub height: u16,
    /// Rows scrolled out above it, and rows of the whole emoji.
    pub skip: u16,
    pub total_rows: u16,
}

/// Hand-written: which emoji it is is what a message says.
impl std::fmt::Debug for JumboPlacement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JumboPlacement")
            .field("x", &self.x)
            .field("y", &self.y)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("skip", &self.skip)
            .field("total_rows", &self.total_rows)
            .finish_non_exhaustive()
    }
}

/// A block in the frame being drawn.
struct Pending {
    /// Its visible rows.
    area: Rect,
    /// Rows scrolled out above them.
    skip: u16,
    block: Arc<Block>,
}

/// The big emoji of the frame being drawn, and of the last one.
#[derive(Default)]
pub(crate) struct Jumbo {
    pending: Vec<Pending>,
    /// Where the terminal has big emoji since the last frame.
    standing: Vec<Rect>,
    placements: Vec<JumboPlacement>,
}

impl Jumbo {
    /// Keeps the cells of `area` for `block`, of which `skip` rows are scrolled out above
    /// it, until [`settle`].
    pub(super) fn put(&mut self, buffer: &mut Buffer, area: Rect, skip: u16, block: &Arc<Block>) {
        let area = area.intersection(buffer.area);
        for at in area.positions() {
            if let Some(cell) = buffer.cell_mut(at) {
                cell.set_symbol(MARK);
            }
        }
        self.pending.push(Pending {
            area,
            skip,
            block: Arc::clone(block),
        });
    }

    pub(crate) fn placements(&self) -> &[JumboPlacement] {
        &self.placements
    }
}

/// Runs last in a frame but for the check of the pictures: draws the emoji of each block
/// the timeline kept cells for, big where all of them are still there, else at normal
/// size (see the module's text).
pub(super) fn settle(frame: &mut Frame, app: &mut App) {
    let pending = std::mem::take(&mut app.jumbo.pending);
    let stood = std::mem::take(&mut app.jumbo.standing);
    app.jumbo.placements.clear();
    for Pending { area, skip, block } in pending {
        if area.is_empty() {
            continue;
        }
        let whole = skip == 0 && area.height == block.rows() && area.width == block.cols();
        let untouched = area
            .positions()
            .all(|at| is_marked(frame.buffer_mut(), at.x, at.y));
        if app.platform.is_browser() && (untouched || only_cut_out(frame, app, area)) {
            // The page cuts them at the timeline's edges and around menus by itself.
            place(frame, app, area, skip, &block);
        } else if whole && untouched {
            draw_big(frame, app, area, &block);
            if !stood.contains(&area) {
                refresh_beside(frame.buffer_mut(), area);
            }
            app.jumbo.standing.push(area);
        } else {
            draw_small(frame, app, area, &block);
        }
        // What nothing was drawn over (a picture that is not made yet, the rest of the
        // rows) is blank.
        for at in area.positions() {
            if is_marked(frame.buffer_mut(), at.x, at.y)
                && let Some(cell) = frame.buffer_mut().cell_mut(at)
            {
                cell.set_symbol(" ");
            }
        }
    }
}

fn is_marked(buffer: &Buffer, x: u16, y: u16) -> bool {
    buffer
        .cell((x, y))
        .is_some_and(|cell| cell.symbol() == MARK)
}

/// Whether everything that was drawn over `area` is something the page cuts out of the
/// layer the big emoji are in (a menu, a pill).
fn only_cut_out(frame: &mut Frame, app: &App, area: Rect) -> bool {
    area.positions().all(|at| {
        is_marked(frame.buffer_mut(), at.x, at.y)
            || app
                .overlay_cutouts
                .iter()
                .any(|cut| cut.contains(at.x, at.y))
    })
}

/// For the browser: Unicode big emoji go to `#avatars` via `JumboPlacement`, custom ones
/// as clipped `AvatarKind::Emote` tiles. What was drawn over them stays in the cells; one
/// that is under it completely is left out.
fn place(frame: &mut Frame, app: &mut App, area: Rect, skip: u16, block: &Block) {
    let cols = block.scale * 2;
    for (emoji, x) in block.emoji.iter().zip((area.x..).step_by(cols.into())) {
        let width = cols.min(area.right().saturating_sub(x));
        let cells = Rect::new(x, area.y, width, area.height);
        let buffer = frame.buffer_mut();
        let Some(free) = cells
            .positions()
            .find(|at| is_marked(buffer, at.x, at.y))
            .and_then(|at| buffer.cell(at))
            .map(|cell| cell.style())
        else {
            continue;
        };
        match emoji {
            Emoji::Unicode(emoji) => app.jumbo.placements.push(JumboPlacement {
                emoji,
                x,
                y: area.y,
                width,
                height: area.height,
                skip,
                total_rows: block.scale,
            }),
            Emoji::Custom(url) => {
                let over: Vec<_> = cells
                    .positions()
                    .filter(|at| !is_marked(buffer, at.x, at.y))
                    .filter_map(|at| Some((at, buffer.cell(at)?.clone())))
                    .collect();
                super::image::draw_emote_clipped(
                    frame,
                    &mut app.images,
                    &app.theme,
                    url,
                    cells,
                    skip,
                    block.scale,
                    // The cell beside it can be the menu's.
                    (!over.is_empty()).then_some(free),
                    false,
                );
                for (at, was) in over {
                    if let Some(cell) = frame.buffer_mut().cell_mut(at) {
                        *cell = was;
                    }
                }
            }
        }
    }
}

fn draw_big(frame: &mut Frame, app: &mut App, area: Rect, block: &Block) {
    let cols = block.scale * 2;
    for (emoji, x) in block.emoji.iter().zip((area.x..).step_by(cols.into())) {
        let rect = Rect::new(x, area.y, cols, block.scale);
        match emoji {
            Emoji::Unicode(text) => write_large(frame.buffer_mut(), rect, text),
            Emoji::Custom(url) => {
                super::image::draw_emote(frame, &mut app.images, &app.theme, url, rect, false);
            }
        }
    }
}

/// Puts one emoji into `area` (twice as wide as it is high) as kitty's text sizing
/// protocol has it: at `s` times the size, two cells of that size wide.
fn write_large(buffer: &mut Buffer, area: Rect, emoji: &str) {
    for at in area.positions() {
        if let Some(cell) = buffer.cell_mut(at) {
            cell.set_symbol(" ").set_diff_option(CellDiffOption::Skip);
        }
    }
    if let Some(cell) = buffer.cell_mut((area.x, area.y))
        && let Some(cols) = NonZeroU16::new(area.width)
    {
        cell.set_symbol(&format!("\x1b]66;s={}:w=2;{emoji}\x07", area.height))
            .set_diff_option(CellDiffOption::ForcedWidth(cols));
    }
}

/// Has the column to the right of a block that was not there before written again. A wide
/// character that stood half under it is gone from the screen with its other half, whose
/// cell then is blank but can keep the colour behind it, and ratatui takes that cell for
/// what it was.
fn refresh_beside(buffer: &mut Buffer, area: Rect) {
    for y in area.top()..area.bottom() {
        if let Some(cell) = buffer.cell_mut((area.right(), y))
            && cell.diff_option == CellDiffOption::None
        {
            cell.set_diff_option(CellDiffOption::AlwaysUpdate);
        }
    }
}

/// The emoji at normal size, in the row of the block that has the most room for them (the
/// first of several): each where its cells are not covered.
fn draw_small(frame: &mut Frame, app: &mut App, area: Rect, block: &Block) {
    let cols = |emoji: &Emoji| match emoji {
        Emoji::Unicode(text) => width(text) as u16,
        Emoji::Custom(_) => EMOTE_CELLS.0,
    };
    let taken: u16 = block.emoji.iter().map(cols).sum();
    let end = area.right().min(area.x.saturating_add(taken));
    let Some(y) = (area.top()..area.bottom()).min_by_key(|y| {
        (area.x..end)
            .filter(|x| !is_marked(frame.buffer_mut(), *x, *y))
            .count()
    }) else {
        return;
    };
    let mut x = area.x;
    for emoji in &block.emoji {
        let rect = Rect::new(x, y, cols(emoji), 1);
        x = rect.right();
        if x > area.right() || !(rect.x..rect.right()).all(|x| is_marked(frame.buffer_mut(), x, y))
        {
            continue;
        }
        match emoji {
            Emoji::Unicode(text) => {
                frame.buffer_mut().set_string(rect.x, y, text, Style::new());
            }
            Emoji::Custom(url) => {
                super::image::draw_emote(frame, &mut app.images, &app.theme, url, rect, false);
            }
        }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(Jumbo {
    pending,
    standing,
    placements,
});

#[cfg(test)]
mod tests;
