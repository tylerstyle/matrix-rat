//! Formatted message text: parses the HTML subset Matrix messages use into styled
//! lines, and wraps them to a width.
//!
//! This is a display parser, not a browser: unknown tags are ignored (their text is
//! kept), and nothing from the input is ever interpreted beyond styling.
//!
//! In here is what the others share: a message as styled lines ([`Rich`]) and its parts, and
//! how much of one is read at most ([`RichLimits`]).
//!
//! | File | Holds |
//! |---|---|
//! | `tags.rs` | HTML taken apart into tags, their attributes and text |
//! | `builder.rs` | what each tag does: the way from HTML to a [`Rich`] |
//! | `table.rs` | tables: their rows and cells, and how many are kept |
//! | `plain.rs` | a message without HTML, with its addresses made links |
//! | `links.rs` | links whose text names another place than they lead to |
//! | `wrap.rs` | styled lines broken into rows of a given width |
//! | `table_layout.rs` | the same for tables: how wide each column gets |
//!
//! The way back, from what the user types to HTML, is in `format.rs`; the colours come from the
//! theme when `ui/` draws.

// Text here comes from others: it is cut with `get`, `split_once` and the like, which
// cannot panic inside a letter, not sliced; a slice that is sure to fit says why.
#![cfg_attr(not(test), warn(clippy::string_slice))]

use std::borrow::Cow;

use unicode_segmentation::UnicodeSegmentation;

mod builder;
mod links;
mod plain;
mod table;
mod table_layout;
mod tags;
mod wrap;

use crate::text::cap_marks;

pub use builder::{from_html, from_html_checked};
pub use plain::safe_geo_uri;
#[cfg(any(test, feature = "fuzzing"))]
pub use table::{MAX_MESSAGE_TABLE_ROWS, MAX_TABLE_CELL_LINES, MAX_TABLE_COLS, MAX_TABLE_ROWS};
pub use table::{MAX_TABLE_CELL_BYTES, Table};
pub use tags::decode_entities;
pub(crate) use tags::{attribute, is_emoticon};
#[cfg(any(test, feature = "fuzzing"))]
pub use wrap::WrappedRow;
pub use wrap::wrap;

/// Stands in for a custom emoji whose name is not known.
pub const EMOTICON_PLACEHOLDER: &str = ":?:";

/// What a custom emoji whose picture is shown takes in a wrapped row: two cells, the
/// width of an ordinary emoji, which the picture is painted over when the row is drawn.
pub const EMOTE_BOX: &str = "  ";

/// How a piece of text should look. Resolved to colours by the theme at draw time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Format {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub underline: bool,
    pub code: bool,
    pub spoiler: bool,
    /// Index into [`Rich::links`].
    pub link: Option<usize>,
    /// `data-mx-color`, as `#rrggbb`.
    pub color: Option<(u8, u8, u8)>,
    /// What this piece of a code block is, once [`crate::highlight`] looked at it.
    pub syntax: Option<crate::highlight::Syntax>,
    /// Index into [`Rich::emotes`]: this piece is a custom emoji, its text its name.
    pub emote: Option<usize>,
    /// Structural chrome (table borders, truncation notes) drawn in `Role::Muted`.
    pub muted: bool,
}

// Tests compare it with `assert_eq!`: there it shows everything, for a failure to be read.
#[cfg_attr(test, derive(Debug))]
#[derive(Clone, PartialEq, Eq)]
pub struct Segment {
    pub text: String,
    pub format: Format,
}

/// Outside tests: the text is the message's, only its length is shown.
#[cfg(not(test))]
impl std::fmt::Debug for Segment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Segment")
            .field("bytes", &self.text.len())
            .field("format", &self.format)
            .finish()
    }
}

impl Segment {
    /// The custom emoji whose picture goes over this piece of a wrapped row, if it is
    /// one (see [`Emote::picture`]).
    pub fn emote_box(&self) -> Option<usize> {
        self.format.emote.filter(|_| self.text == EMOTE_BOX)
    }
}

/// A custom emoji in a message.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Emote {
    /// Its picture: a checked `mxc://` address.
    pub url: String,
    /// Whether [`wrap`] keeps two cells for its picture instead of showing its name.
    /// Decided by whoever lays the message out: the picture has to be there to draw.
    pub picture: bool,
}

/// Hand-written: the address stays out of logs.
impl std::fmt::Debug for Emote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Emote")
            .field("picture", &self.picture)
            .finish_non_exhaustive()
    }
}

// Tests compare it with `assert_eq!`: there it shows everything, for a failure to be read.
#[cfg_attr(test, derive(Debug))]
#[derive(Clone, Default, PartialEq, Eq)]
pub struct RichLine {
    /// Quote bars and list markers; repeated (as spaces for markers) on wrapped rows.
    pub prefix: String,
    /// The prefix for continuation rows.
    pub hanging: String,
    pub segments: Vec<Segment>,
    /// Code blocks keep their spacing and are cut, not re-flowed.
    pub preformatted: bool,
    /// Index into [`Rich::code_blocks`] for the lines of a code block.
    pub block: Option<usize>,
    /// Index into [`Rich::tables`] when this line holds a table laid out at wrap time.
    pub table: Option<usize>,
}

/// Outside tests: the prefix (quote bars, list numbers) and the text are the message's.
#[cfg(not(test))]
impl std::fmt::Debug for RichLine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RichLine")
            .field("prefix_bytes", &self.prefix.len())
            .field("segments", &self.segments)
            .field("preformatted", &self.preformatted)
            .field("block", &self.block)
            .field("table", &self.table)
            .finish_non_exhaustive()
    }
}

/// A `<pre>` block's content as the sender wrote it, for copying.
// Tests compare it with `assert_eq!`: there it shows everything, for a failure to be read.
#[cfg_attr(test, derive(Debug))]
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CodeBlock {
    /// The language from `class="language-…"`, if the sender gave one.
    pub lang: Option<String>,
    /// The raw content: original indentation and line breaks, without fence lines,
    /// and without the one newline that ends a block. Sanitised like all message text.
    pub text: String,
}

/// Outside tests: the code and its language are the message's.
#[cfg(not(test))]
impl std::fmt::Debug for CodeBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodeBlock")
            .field("lang", &self.lang.is_some())
            .field("bytes", &self.text.len())
            .finish()
    }
}

// Tests compare it with `assert_eq!`: there it shows everything, for a failure to be read.
#[cfg_attr(test, derive(Debug))]
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Rich {
    pub lines: Vec<RichLine>,
    pub links: Vec<String>,
    /// Every code block, in order, including empty ones (lines refer to them by index).
    pub code_blocks: Vec<CodeBlock>,
    /// Every custom emoji with a picture that could be shown, in order (pieces refer to
    /// them by index). One in a code block is only its name.
    pub emotes: Vec<Emote>,
    /// Every HTML table, in order (placeholder lines refer to them by index).
    pub tables: Vec<Table>,
}

/// Outside tests: the links are the message's; its parts show only their shape.
#[cfg(not(test))]
impl std::fmt::Debug for Rich {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rich")
            .field("lines", &self.lines)
            .field("links", &self.links.len())
            .field("code_blocks", &self.code_blocks)
            .field("emotes", &self.emotes)
            .field("tables", &self.tables)
            .finish()
    }
}

/// Bounds applied when parsing formatted message HTML into [`Rich`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RichLimits {
    pub max_input_bytes: usize,
    pub max_segments: usize,
    pub max_links: usize,
    pub max_emotes: usize,
    pub max_format_depth: usize,
    pub max_lines: usize,
}

impl RichLimits {
    pub const DEFAULT: Self = Self {
        max_input_bytes: 128 * 1024,
        max_segments: 8_192,
        max_links: 512,
        max_emotes: 512,
        max_format_depth: 128,
        max_lines: 4_096,
    };
}

impl Default for RichLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl Rich {
    /// A message's text as it should be shown: its formatted version if it has one and
    /// fits within [`RichLimits::DEFAULT`], otherwise its plain `body`.
    pub fn of(html: Option<&str>, body: &str) -> Rich {
        Self::of_with_limits(html, body, RichLimits::DEFAULT)
    }

    /// Like [`Self::of`], falling back to [`Self::plain`] when `html` is empty or
    /// exceeds `limits`.
    pub fn of_with_limits(html: Option<&str>, body: &str, limits: RichLimits) -> Rich {
        match html.filter(|html| !html.is_empty()) {
            Some(html) => from_html_checked(html, limits).unwrap_or_else(|| Rich::plain(body)),
            None => Rich::plain(body),
        }
    }

    /// Every styled segment in the message, including inside table cells.
    pub fn all_segments(&self) -> impl Iterator<Item = &Segment> {
        self.lines
            .iter()
            .flat_map(|line| line.segments.iter())
            .chain(self.tables.iter().flat_map(|table| {
                table.rows.iter().flat_map(|row| {
                    row.cells
                        .iter()
                        .flat_map(|cell| cell.lines.iter().flat_map(|line| line.iter()))
                })
            }))
    }
}

fn push_segment(segments: &mut Vec<Segment>, text: &str, format: &Format) {
    if text.is_empty() {
        return;
    }
    match segments.last_mut() {
        Some(last) if last.format == *format => {
            // Each piece was made safe on its own; joined, the marks at the start of
            // this one stack on the last character of the one before (a `<span>`
            // around every sixteen marks rebuilt thousands on one letter). Only that
            // last character can change, so only it is capped again with this piece.
            let joint = last
                .text
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(at, _)| at);
            last.text.push_str(text);
            let capped = last
                .text
                .get(joint..)
                .and_then(|joined| match cap_marks(joined) {
                    Cow::Owned(capped) => Some(capped),
                    Cow::Borrowed(_) => None,
                });
            if let Some(capped) = capped {
                last.text.truncate(joint);
                last.text.push_str(&capped);
            }
        }
        _ => segments.push(Segment {
            text: text.to_owned(),
            format: format.clone(),
        }),
    }
}

#[cfg(test)]
mod tests;
