//! One row of the timeline: what it says, whose message it is of, what a click on it does, and
//! what is painted over it later.

use std::sync::Arc;

use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::text::line_width;
use crate::theme::{Role, Theme};
use crate::ui::hit::HitId;
use crate::ui::jumbo;

/// One screen row of the timeline.
#[derive(Clone)]
#[cfg_attr(any(test, feature = "fuzzing"), derive(PartialEq))]
pub struct Row {
    pub(super) line: Line<'static>,
    /// The message that can be selected through this row; `None` for dividers,
    /// spacing and system lines.
    pub(super) msg: Option<usize>,
    /// The message this row was produced for, selectable or not. (For the rows of a message
    /// that cannot be selected it is set once they are all laid out.)
    pub(super) source: usize,
    /// Clickable column ranges inside the row.
    pub(super) hits: Vec<(u16, u16, HitId)>,
    /// Set if the row is kept free for a picture.
    pub(super) image: Option<ImageRow>,
    /// Set if the row is kept free for big emoji.
    pub(super) big: Option<BigRow>,
    /// Cells of the row that custom emoji pictures are painted over.
    pub(super) emotes: Vec<EmoteSpot>,
    /// What of a voice or audio message the row shows, which looks different while
    /// the message loads or plays (see `ui::audio`).
    pub(super) audio: Option<AudioPart>,
    /// Where the buttons of its message may be painted on the row (see `notes`).
    pub(super) free: Free,
}

/// Where on a row the buttons of its message may be painted. Said by what lays the
/// row out, not guessed from what it shows: blanks in a row are no sign of anything.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Free {
    /// After what the row says, to its end.
    #[default]
    End,
    /// Between what the row says (`text` columns) and what is aligned to its right
    /// end from column `at` on: a code block's "copy", a read marker (see `receipts`).
    Before { text: u16, at: u16 },
    /// Nowhere: the row that names the sender.
    Nowhere,
}

/// A row of a voice or audio message that changes while it loads or plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AudioPart {
    /// Of its first line (`▶ 🎤 note.ogg · 0:12 · 2 kB`), else of its waveform's.
    pub(super) head: bool,
    /// The first row of that line (a long one takes more).
    pub(super) first: bool,
    /// Which row of that line, and how many rows it took.
    pub(super) nth: u16,
    pub(super) of: u16,
    /// Columns at the row's end that a read marker takes (see `receipts`): it stays.
    pub(super) marker: u16,
    /// The row starts with the dot of a further message of a run ([`DOT`]): it stays.
    pub(super) dot: bool,
}

/// Hand-written: the line is what the message says, and who sent it.
impl std::fmt::Debug for Row {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Row")
            .field("width", &line_width(&self.line))
            .field("msg", &self.msg)
            .field("source", &self.source)
            .field("hits", &self.hits)
            .field("image", &self.image)
            .field("big", &self.big)
            .field("emotes", &self.emotes.len())
            .field("audio", &self.audio)
            .field("free", &self.free)
            .finish_non_exhaustive()
    }
}

/// The two cells of a row that a custom emoji's picture goes over.
#[derive(Clone)]
#[cfg_attr(any(test, feature = "fuzzing"), derive(PartialEq))]
pub(super) struct EmoteSpot {
    /// Column of the first cell, from the row's left edge.
    pub(super) col: u16,
    /// The picture's `mxc://` address.
    pub(super) url: String,
}

/// Hand-written: the address stays out of logs.
impl std::fmt::Debug for EmoteSpot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmoteSpot")
            .field("col", &self.col)
            .finish_non_exhaustive()
    }
}

/// One row of the space a picture takes.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(any(test, feature = "fuzzing"), derive(PartialEq))]
pub(super) struct ImageRow {
    /// Which row of the picture, from its top.
    pub(super) row: u16,
    /// Size of the whole picture in cells.
    pub(super) cols: u16,
    pub(super) rows: u16,
}

/// One row of the space the emoji of a message drawn big take (see [`crate::ui::jumbo`]).
#[derive(Debug, Clone)]
#[cfg_attr(any(test, feature = "fuzzing"), derive(PartialEq))]
pub(super) struct BigRow {
    /// Which row of the block, from its top.
    pub(super) row: u16,
    pub(super) block: Arc<jumbo::Block>,
}

impl Row {
    pub(super) fn plain(line: Line<'static>, msg: Option<usize>) -> Self {
        Self {
            line,
            msg,
            source: msg.unwrap_or(0),
            hits: Vec::new(),
            image: None,
            big: None,
            emotes: Vec::new(),
            audio: None,
            free: Free::End,
        }
    }

    /// Makes the row one of the message at `to`: the row's message is at another place
    /// among the room's now (see `memo`).
    pub(super) fn renumber(&mut self, to: usize) {
        if self.msg.is_some() {
            self.msg = Some(to);
        }
        self.source = to;
        for hit in &mut self.hits {
            hit.2 = hit.2.on_message(to);
        }
    }
}

pub(super) const INDENT: &str = "  ";

/// What the first line of a further message of a run of one sender's messages starts
/// with in place of [`INDENT`]: a dot under the header's `●`, so that messages in a row
/// are told apart without a row more. The dot says it, colour only mutes it: it is
/// there without colours (`NO_COLOR`) too. As wide as the indent, so nothing moves.
pub(super) const DOT: &str = "· ";

/// Puts the dot ([`DOT`]) in place of the indent `line` starts with, in the colour of
/// a header's time. A line that does not start with the plain indent is left as it is.
/// Whether it did.
pub(super) fn put_dot(line: &mut Line<'static>, theme: &Theme) -> bool {
    match line.spans.first_mut() {
        Some(first) if first.content == INDENT && first.style == Style::new() => {
            // Foreground only, so the row's selection background shows through.
            let muted = Style {
                fg: theme.style(Role::Timestamp).fg,
                ..Style::new()
            };
            *first = Span::styled(DOT, muted);
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests;
