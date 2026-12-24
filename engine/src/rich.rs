//! Formatted message text: parses the HTML subset Matrix messages use into styled
//! lines, and wraps them to a width.
//!
//! This is a display parser, not a browser: unknown tags are ignored (their text is
//! kept), and nothing from the input is ever interpreted beyond styling.

// Text here comes from others: it is cut with `get`, `split_once` and the like, which
// cannot panic inside a letter, not sliced; a slice that is sure to fit says why.
#![cfg_attr(not(test), warn(clippy::string_slice))]

use std::borrow::Cow;

use unicode_segmentation::UnicodeSegmentation;

mod links;

use crate::text::{cap_marks, is_blank, sanitize, sanitize_line, truncate, unsafe_char, width};

/// Stands in for a custom emoji whose name is not known.
pub const EMOTICON_PLACEHOLDER: &str = ":?:";

/// What a custom emoji whose picture is shown takes in a wrapped row: two cells, the
/// width of an ordinary emoji, which the picture is painted over when the row is drawn.
pub const EMOTE_BOX: &str = "  ";

/// A custom emoji as text: its `:shortcode:` from the `alt` or `title` the sender gave,
/// cleaned like all message text and kept short.
/// Whether an `<img>` is a custom emoji. The mark for it (`data-mx-emoticon`) does not
/// survive the SDK's cleaning of received HTML, so a name of the form `:shortcode:` in
/// `alt` or `title` counts as well: that is how every client writes them.
pub(crate) fn is_emoticon(attributes: &str) -> bool {
    attribute(attributes, "data-mx-emoticon").is_some()
        || ["alt", "title"].into_iter().any(|attr| {
            attribute(attributes, attr).is_some_and(|raw| {
                let name = decode_entities(raw);
                let name = name.trim();
                name.strip_prefix(':')
                    .and_then(|name| name.strip_suffix(':'))
                    .is_some_and(|inner| {
                        !inner.is_empty()
                            && !inner.contains(|c: char| c == ':' || c.is_whitespace())
                    })
            })
        })
}

fn emoticon_label(attributes: &str) -> String {
    let name = ["alt", "title"].into_iter().find_map(|attr| {
        let raw = decode_entities(attribute(attributes, attr)?);
        let name = sanitize_line(&raw);
        let name: String = name
            .trim()
            .trim_matches(':')
            .trim()
            .chars()
            .take(64)
            .collect();
        (!is_blank(&name)).then(|| truncate(&name, 32))
    });
    match name {
        Some(name) => format!(":{name}:"),
        None => EMOTICON_PLACEHOLDER.to_owned(),
    }
}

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

/// Hostile-input bounds for HTML tables.
pub const MAX_TABLE_COLS: usize = 32;
pub const MAX_TABLE_ROWS: usize = 200;
pub const MAX_TABLE_CELL_BYTES: usize = 4096;
pub const MAX_TABLE_CELL_LINES: usize = 32;
/// Cap on total table rows across all tables in a single message.
pub const MAX_MESSAGE_TABLE_ROWS: usize = 400;
/// Minimum content width per text column before falling back to `"Header: value"` blocks.
/// Columns whose natural content is narrower keep their natural width.
const MIN_TABLE_COL_WIDTH: usize = 6;

/// Alignment of a table cell (`align="…"`, or `style="text-align: …"`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CellAlign {
    #[default]
    Left,
    Center,
    Right,
}

/// One cell of a table (`<td>` or `<th>`): logical lines of styled segments, whether it
/// is a header cell, and its alignment.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct TableCell {
    pub lines: Vec<Vec<Segment>>,
    pub header: bool,
    pub align: CellAlign,
}

/// Hand-written: cell text belongs to the message and stays out of logs.
impl std::fmt::Debug for TableCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TableCell")
            .field("lines", &self.lines.len())
            .field("header", &self.header)
            .field("align", &self.align)
            .finish_non_exhaustive()
    }
}

/// One row of a table (`<tr>`).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct TableRow {
    pub cells: Vec<TableCell>,
    /// True if this row appeared inside `<thead>` or every cell is a `<th>`.
    pub header: bool,
}

/// Hand-written: row contents stay out of logs.
impl std::fmt::Debug for TableRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TableRow")
            .field("cells", &self.cells.len())
            .field("header", &self.header)
            .finish_non_exhaustive()
    }
}

/// A parsed HTML `<table>`, laid out at [`wrap`] time for the width at hand.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Table {
    pub rows: Vec<TableRow>,
    /// Rows dropped because of [`MAX_TABLE_ROWS`] or [`MAX_MESSAGE_TABLE_ROWS`].
    pub dropped_rows: usize,
    /// Maximum extra cells dropped from any row because of [`MAX_TABLE_COLS`].
    pub dropped_cols: usize,
}

/// Hand-written: table contents stay out of logs.
impl std::fmt::Debug for Table {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Table")
            .field("rows", &self.rows.len())
            .field("dropped_rows", &self.dropped_rows)
            .field("dropped_cols", &self.dropped_cols)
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
    /// Plain text: one line per line, no styling, but web and `matrix:` addresses
    /// become links.
    pub fn plain(text: &str) -> Rich {
        let text = sanitize(text);
        let mut rich = Rich::default();
        for line in text.split('\n') {
            let mut segments = Vec::new();
            let mut rest = line;
            while let Some((start, scheme_len)) = find_plain_link(rest)
                && let Some((before, tail)) = rest.split_at_checked(start)
            {
                let word = tail.split(char::is_whitespace).next().unwrap_or(tail);
                // Punctuation that ends the sentence is not part of the address.
                let url = word.trim_end_matches(LINK_TRAILERS);
                if url.len() <= scheme_len {
                    // Just the scheme: not a link.
                    let Some((text, after)) = rest.split_at_checked(start + word.len().max(1))
                    else {
                        break;
                    };
                    segments.push(Segment {
                        text: text.to_owned(),
                        format: Format::default(),
                    });
                    rest = after;
                    continue;
                }
                if !before.is_empty() {
                    segments.push(Segment {
                        text: before.to_owned(),
                        format: Format::default(),
                    });
                }
                segments.push(Segment {
                    text: url.to_owned(),
                    format: Format {
                        link: Some(rich.links.len()),
                        ..Format::default()
                    },
                });
                rich.links.push(url.to_owned());
                // The address is where `tail` starts, so its end is a character's.
                rest = tail.get(url.len()..).unwrap_or_default();
            }
            if !rest.is_empty() || segments.is_empty() {
                segments.push(Segment {
                    text: rest.to_owned(),
                    format: Format::default(),
                });
            }
            rich.lines.push(RichLine {
                segments,
                ..RichLine::default()
            });
        }
        rich
    }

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

/// What ends a sentence after an address in plain text, and so is not part of it.
const LINK_TRAILERS: [char; 9] = ['.', ',', ';', ':', '!', '?', ')', '\'', '"'];

/// The longest `geo:` address taken. Real ones (coordinates and a few parameters) are far
/// shorter; a longer one is refused before it is read, so a plain body of `geo:;geo:;…`
/// costs one pass over its text, not a pass per `geo:` in it.
const GEO_MAX: usize = 256;

/// Checks an RFC 5870 `geo:` URI so only safe, syntactically valid coordinates
/// with no whitespace, control characters, or shell-special markup become links.
pub fn safe_geo_uri(s: &str) -> bool {
    if s.len() > GEO_MAX {
        return false;
    }
    let Some(rest) = s.strip_prefix("geo:") else {
        return false;
    };
    if rest.is_empty()
        || rest.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"' | '\'' | '\\' | '`')
        })
    {
        return false;
    }
    let mut parts = rest.split(';');
    let Some(coords) = parts.next() else {
        return false;
    };
    let mut nums = coords.split(',');
    let (Some(lat_s), Some(lon_s)) = (nums.next(), nums.next()) else {
        return false;
    };
    let alt_s = nums.next();
    if nums.next().is_some() {
        return false;
    }
    let valid_coord_str = |v: &str| {
        !v.is_empty()
            && v.bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'-' | b'+' | b'.'))
    };
    if !valid_coord_str(lat_s) || !valid_coord_str(lon_s) {
        return false;
    }
    let (Ok(lat), Ok(lon)) = (lat_s.parse::<f64>(), lon_s.parse::<f64>()) else {
        return false;
    };
    if !lat.is_finite() || !(-90.0..=90.0).contains(&lat) {
        return false;
    }
    if !lon.is_finite() || !(-180.0..=180.0).contains(&lon) {
        return false;
    }
    if let Some(alt_s) = alt_s {
        if !valid_coord_str(alt_s) {
            return false;
        }
        let Ok(alt) = alt_s.parse::<f64>() else {
            return false;
        };
        if !alt.is_finite() {
            return false;
        }
    }
    for param in parts {
        let Some((name, value)) = param.split_once('=') else {
            return false;
        };
        if name.is_empty()
            || value.is_empty()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'~' | b'%'))
        {
            return false;
        }
    }
    true
}

/// Where the first address in `rest` starts, and the length of its scheme, in one pass
/// forward: a body with many addresses, or many `geo:` that are none, is not read again
/// from its start for each of them. `matrix:` and `geo:` start only at the start of a
/// word; web addresses anywhere.
fn find_plain_link(rest: &str) -> Option<(usize, usize)> {
    // The word (up to whitespace) the last `geo:` was in: where it ends, and where the
    // punctuation at its end starts. Every `geo:` in one word ends there.
    let mut word: Option<(usize, usize)> = None;
    for (pos, byte) in rest.bytes().enumerate() {
        if !matches!(byte, b'h' | b'm' | b'g') {
            continue;
        }
        // An ASCII byte always starts a character: `pos` is a boundary.
        let Some(tail) = rest.get(pos..) else {
            continue;
        };
        if let Some(scheme) = ["https://", "http://"]
            .into_iter()
            .find(|scheme| tail.starts_with(scheme))
        {
            return Some((pos, scheme.len()));
        }
        let starts_word = rest
            .get(..pos)
            .and_then(|head| head.chars().next_back())
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_' || c == ':'));
        if !starts_word {
            continue;
        }
        if tail.starts_with("matrix:") {
            return Some((pos, "matrix:".len()));
        }
        if !tail.starts_with("geo:") {
            continue;
        }
        let trimmed = match word {
            Some((end, trimmed)) if pos < end => trimmed,
            _ => {
                let end = pos + tail.find(char::is_whitespace).unwrap_or(tail.len());
                let trimmed = rest
                    .get(..end)
                    .map_or(end, |text| text.trim_end_matches(LINK_TRAILERS).len());
                word = Some((end, trimmed));
                trimmed
            }
        };
        // `safe_geo_uri` refuses a long one at once, by its length.
        if rest.get(pos..trimmed).is_some_and(safe_geo_uri) {
            return Some((pos, "geo:".len()));
        }
    }
    None
}

#[derive(PartialEq)]
enum Token<'a> {
    Open(String, &'a str),
    Close(String),
    Text(&'a str),
}

/// Hand-written: tags, attributes and text are the message's.
impl std::fmt::Debug for Token<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Open(..) => f.write_str("Open"),
            Self::Close(_) => f.write_str("Close"),
            Self::Text(text) => write!(f, "Text({} bytes)", text.len()),
        }
    }
}

fn tokenize(html: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    let mut rest = html;
    while !rest.is_empty() {
        let Some((text, after)) = rest.split_once('<') else {
            tokens.push(Token::Text(rest));
            break;
        };
        // A `<` that does not start a tag is text.
        let is_tag = after.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!');
        let Some((inside, behind)) = after.split_once('>').filter(|_| is_tag) else {
            // The text with its `<`, which is one byte.
            tokens.push(Token::Text(rest.get(..=text.len()).unwrap_or(rest)));
            rest = after;
            continue;
        };
        if !text.is_empty() {
            tokens.push(Token::Text(text));
        }
        rest = behind;
        if inside.starts_with('!') {
            continue;
        }
        if let Some(name) = inside.strip_prefix('/') {
            tokens.push(Token::Close(name.trim().to_ascii_lowercase()));
            continue;
        }
        let inside = inside.trim_end_matches('/');
        let (name, attributes) = inside
            .find(char::is_whitespace)
            .and_then(|at| inside.split_at_checked(at))
            .unwrap_or((inside, ""));
        tokens.push(Token::Open(name.to_ascii_lowercase(), attributes));
    }
    tokens
}

/// The value of `name` in a tag's attribute text; `Some("")` for a bare attribute.
pub(crate) fn attribute<'a>(attributes: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = attributes;
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            return None;
        }
        let key_end = rest
            .find(|c: char| c == '=' || c.is_whitespace())
            .unwrap_or(rest.len());
        let (key, after_key) = rest.split_at_checked(key_end)?;
        rest = after_key.trim_start();
        let value = if let Some(after) = rest.strip_prefix('=') {
            let after = after.trim_start();
            // Up to the closing quote, or to the next space; the loop's `trim_start` takes
            // what is left of the spaces.
            let (value, behind) = match after.chars().next() {
                Some(quote @ ('"' | '\'')) => {
                    let body = after.strip_prefix(quote).unwrap_or(after);
                    body.split_once(quote).unwrap_or((body, ""))
                }
                _ => after.split_once(char::is_whitespace).unwrap_or((after, "")),
            };
            rest = behind;
            value
        } else {
            ""
        };
        if key.eq_ignore_ascii_case(name) {
            return Some(value);
        }
    }
}

pub fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('&') {
        out.push_str(before);
        // `after` starts behind the `&`; a name is at most nine bytes before its `;`.
        let end = after.find(';').filter(|e| *e < 10);
        let decoded = end.and_then(|end| {
            let name = after.get(..end)?;
            let ch = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => ' ',
                _ => {
                    let code = match name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => name.strip_prefix('#')?.parse().ok()?,
                    };
                    char::from_u32(code).filter(|c| !c.is_control())?
                }
            };
            Some((ch, end))
        });
        match decoded {
            Some((ch, end)) => {
                out.push(ch);
                rest = after.get(end + 1..).unwrap_or_default();
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn parse_color(value: &str) -> Option<(u8, u8, u8)> {
    let hex = value.trim().strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let part = |i: usize| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok();
    Some((part(0)?, part(2)?, part(4)?))
}

/// The highest number an ordered list starts at: `<ol start>` is the sender's, and one
/// item past `u32::MAX` would overflow.
const LIST_START_MAX: u32 = 1_000_000_000;

#[derive(Debug)]
enum ListKind {
    Bullet,
    Numbered(u32),
}

/// What was just closed outside tables and code, with nothing but white space read since:
/// whether a `<p>` (or a `<blockquote>`) now is one the sender parted from what came before
/// with a blank line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Ended {
    #[default]
    Nothing,
    /// A paragraph, or a list that ended with one. Markdown goes on with a paragraph (also
    /// one in a list item or a quote) on the next line unless the sender typed a blank
    /// line, so a paragraph after one of them was parted by one.
    Block,
    /// A quote that ended with a paragraph: like [`Ended::Block`], and like
    /// [`Ended::QuoteOnly`].
    Quote,
    /// A quote that ended with anything else (code, a heading, a rule, a table, nothing): a
    /// paragraph after it comes either way, but a quote right after it was parted from it,
    /// as after any quote. Without a blank line typed between them, the `>` lines of the
    /// second would have gone on with the first.
    QuoteOnly,
    /// An item of a loose list (it ended with one of those), and then perhaps the next
    /// item's `<li>`: that item's first paragraph is parted from it.
    Item,
}

fn parse_cell_align(attributes: &str) -> CellAlign {
    let parse_kw = |val: &str| match val.trim().to_ascii_lowercase().as_str() {
        "center" => Some(CellAlign::Center),
        "right" => Some(CellAlign::Right),
        "left" => Some(CellAlign::Left),
        _ => None,
    };
    if let Some(align) = attribute(attributes, "align").and_then(parse_kw) {
        return align;
    }
    if let Some(style) = attribute(attributes, "style") {
        for decl in style.split(';') {
            if let Some((prop, val)) = decl.split_once(':')
                && prop.trim().eq_ignore_ascii_case("text-align")
                && let Some(align) = parse_kw(val)
            {
                return align;
            }
        }
    }
    CellAlign::Left
}

/// Collapses runs of whitespace to single spaces, dropping leading whitespace when at
/// the start of a line or right after an existing trailing space.
fn collapse_ws(text: &str, at_line_start: bool, ends_with_space: bool) -> String {
    let mut collapsed = String::with_capacity(text.len());
    let mut pending_space = false;
    for c in text.chars() {
        if c.is_whitespace() {
            pending_space = true;
        } else {
            if pending_space {
                collapsed.push(' ');
                pending_space = false;
            }
            collapsed.push(c);
        }
    }
    if pending_space {
        collapsed.push(' ');
    }
    if at_line_start || ends_with_space {
        collapsed.trim_start().to_owned()
    } else {
        collapsed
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

fn push_counted_segment(
    segments: &mut Vec<Segment>,
    text: &str,
    format: &Format,
    count: &mut usize,
    max: usize,
    exceeded: &mut bool,
) {
    if text.is_empty() || *exceeded {
        return;
    }
    let before = segments.len();
    push_segment(segments, text, format);
    if segments.len() > before {
        if *count >= max {
            segments.pop();
            *exceeded = true;
            return;
        }
        *count += 1;
    }
}

/// Parses a bounded HTML `colspan` attribute (`1..=MAX_TABLE_COLS`). Invalid, zero,
/// or missing values default to `1`. (`rowspan` is intentionally not laid out in
/// terminal tables; cells with `rowspan` render safely in their own row.)
fn parse_colspan(attributes: &str) -> usize {
    attribute(attributes, "colspan")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n >= 1)
        .map_or(1, |n| n.min(MAX_TABLE_COLS))
}

struct CellBuilder {
    lines: Vec<Vec<Segment>>,
    header: bool,
    align: CellAlign,
    /// Number of empty filler cells appended after this cell for `colspan > 1`.
    pad_empty: usize,
    bytes: usize,
    truncated: bool,
    pre: bool,
    format_depth: usize,
}

impl CellBuilder {
    fn new(header: bool, align: CellAlign, pad_empty: usize, format_depth: usize) -> Self {
        Self {
            lines: Vec::new(),
            header,
            align,
            pad_empty,
            bytes: 0,
            truncated: false,
            pre: false,
            format_depth,
        }
    }

    fn current_line_is_empty(&self) -> bool {
        self.lines.last().is_none_or(Vec::is_empty)
    }

    fn current_line_ends_with_space(&self) -> bool {
        self.lines
            .last()
            .and_then(|line| line.last())
            .is_some_and(|s| s.text.ends_with(' '))
    }

    fn push_piece(
        &mut self,
        text: &str,
        format: &Format,
        segments: &mut usize,
        max_segments: usize,
        exceeded: &mut bool,
    ) {
        if text.is_empty() || self.truncated || *exceeded {
            return;
        }
        if self.lines.is_empty() {
            self.lines.push(Vec::new());
        }
        let remaining = MAX_TABLE_CELL_BYTES.saturating_sub(self.bytes);
        let (piece, hit_limit) = if text.len() <= remaining {
            (text, false)
        } else {
            let cut = text.floor_char_boundary(remaining);
            (text.get(..cut).unwrap_or_default(), true)
        };
        if let Some(line) = self.lines.last_mut() {
            if !piece.is_empty() {
                self.bytes += piece.len();
                push_counted_segment(line, piece, format, segments, max_segments, exceeded);
            }
            if hit_limit {
                self.truncated = true;
                push_counted_segment(
                    line,
                    "…",
                    &Format::default(),
                    segments,
                    max_segments,
                    exceeded,
                );
            }
        }
    }

    fn push_text(
        &mut self,
        text: &str,
        format: &Format,
        segments: &mut usize,
        max_segments: usize,
        exceeded: &mut bool,
    ) {
        if self.truncated || *exceeded {
            return;
        }
        if self.pre {
            let mut lines = text.split('\n');
            if let Some(first) = lines.next() {
                self.push_piece(first, format, segments, max_segments, exceeded);
            }
            for line in lines {
                self.hard_break(segments, max_segments, exceeded);
                self.push_piece(line, format, segments, max_segments, exceeded);
            }
            return;
        }
        let collapsed = collapse_ws(
            text,
            self.current_line_is_empty(),
            self.current_line_ends_with_space(),
        );
        self.push_piece(&collapsed, format, segments, max_segments, exceeded);
    }

    fn trim_current_line(&mut self) {
        if let Some(line) = self.lines.last_mut() {
            if !self.pre
                && let Some(last) = line.last_mut()
            {
                last.text.truncate(last.text.trim_end().len());
            }
            line.retain(|s| !s.text.is_empty());
        }
    }

    fn hard_break(&mut self, segments: &mut usize, max_segments: usize, exceeded: &mut bool) {
        if self.truncated || *exceeded {
            return;
        }
        if self.lines.is_empty() {
            self.lines.push(Vec::new());
        }
        self.trim_current_line();
        if self.lines.len() >= MAX_TABLE_CELL_LINES {
            self.truncated = true;
            if let Some(line) = self.lines.last_mut() {
                push_counted_segment(
                    line,
                    "…",
                    &Format::default(),
                    segments,
                    max_segments,
                    exceeded,
                );
            }
            return;
        }
        self.lines.push(Vec::new());
    }

    fn block_break(&mut self, segments: &mut usize, max_segments: usize, exceeded: &mut bool) {
        let has_content = self
            .lines
            .last()
            .is_some_and(|line| line.iter().any(|s| !s.text.trim().is_empty()));
        if has_content {
            self.hard_break(segments, max_segments, exceeded);
        }
    }

    fn finish(mut self) -> TableCell {
        for line in &mut self.lines {
            if let Some(last) = line.last_mut() {
                last.text.truncate(last.text.trim_end().len());
            }
            line.retain(|s| !s.text.is_empty());
        }
        while self.lines.last().is_some_and(Vec::is_empty) {
            self.lines.pop();
        }
        TableCell {
            lines: self.lines,
            header: self.header,
            align: self.align,
        }
    }
}

struct TableBuilder {
    prefix: String,
    hanging: String,
    table: Table,
    /// Depth of nested `<table>` tags inside the outer table's cells.
    nested_depth: usize,
    in_thead: bool,
    row: Option<TableRow>,
    row_dropped: bool,
    row_cols: usize,
    cell: Option<CellBuilder>,
    cell_dropped: bool,
    format_depth: usize,
}

struct Builder {
    rich: Rich,
    current: RichLine,
    /// Whether `current` has been started (it may still be empty).
    open: bool,
    formats: Vec<(String, Format)>,
    quotes: usize,
    lists: Vec<ListKind>,
    /// A list marker waiting for the item's first line.
    marker: Option<String>,
    pre: bool,
    /// The block being read while `pre` is set, as an index into `rich.code_blocks`.
    block: Option<usize>,
    /// Depth inside `<mx-reply>`, whose content repeats the quoted message.
    skip: usize,
    /// Active HTML `<table>` being parsed, if any.
    table: Option<TableBuilder>,
    /// Total table rows kept so far across all tables in this message.
    table_rows_total: usize,
    /// What was just closed, for a `<p>` (or a `<blockquote>`) that comes next.
    ended: Ended,
    /// How many lines there were when the open paragraph began, to tell whether it
    /// showed anything.
    paragraph_from: Option<usize>,
    /// A paragraph was parted from what came before: it gets a blank line above it once
    /// it shows something (see `put_gap`). Any other block before that (a list, a quote,
    /// code, a table) cancels it.
    gap: bool,
    /// A quote was parted from the quote before it: it gets a blank line above it once it
    /// shows something, whatever block that is, with this prefix: the one outside the two
    /// quotes, so without their bars. Dropped when a quote closes before that.
    quote_gap: Option<String>,
    /// The last block read ended with text a next line could have gone on with (a
    /// paragraph, or the text of a tight list item), not with code, a heading, a rule, a
    /// table or nothing: only then does a list or quote that closes here mean the sender
    /// typed a blank line after it.
    lazy_end: bool,
    limits: RichLimits,
    segments: usize,
    exceeded: bool,
}

/// A line that shows nothing: no text and no table.
fn shows_nothing(line: &RichLine) -> bool {
    line.table.is_none() && line.segments.iter().all(|s| is_blank(&s.text))
}

impl Builder {
    fn push_format(&mut self, name: &str, format: Format) {
        if self.formats.len() >= self.limits.max_format_depth {
            self.exceeded = true;
            return;
        }
        self.formats.push((name.to_owned(), format));
    }

    fn push_line(&mut self, line: RichLine) {
        if self.rich.lines.len() >= self.limits.max_lines {
            self.exceeded = true;
            return;
        }
        self.rich.lines.push(line);
    }

    fn format(&self) -> Format {
        self.formats
            .last()
            .map(|(_, f)| f.clone())
            .unwrap_or_default()
    }

    fn indent(&self) -> String {
        // Deep nesting is capped so the text always keeps room on the row.
        const MAX_DEPTH: usize = 4;
        format!(
            "{}{}",
            "┃ ".repeat(self.quotes.min(MAX_DEPTH)),
            "  ".repeat(self.lists.len().saturating_sub(1).min(MAX_DEPTH))
        )
    }

    fn take_prefix_and_hanging(&mut self) -> (String, String) {
        let indent = self.indent();
        match self.marker.take() {
            Some(marker) => (
                format!("{indent}{marker}"),
                format!("{indent}{}", " ".repeat(width(&marker))),
            ),
            None if !self.lists.is_empty() => {
                // Further paragraphs of a list item line up under its text.
                let pad = format!("{indent}  ");
                (pad.clone(), pad)
            }
            None => (indent.clone(), indent),
        }
    }

    fn start_line(&mut self) {
        if self.open {
            return;
        }
        let (prefix, hanging) = self.take_prefix_and_hanging();
        self.current = RichLine {
            prefix,
            hanging,
            segments: Vec::new(),
            preformatted: self.pre,
            block: self.block,
            table: None,
        };
        self.open = true;
    }

    /// Puts in the blank line the sender typed before a block (see `gap` and `quote_gap`)
    /// once the block has something to show: the first piece of text that shows
    /// something, or a table. So none is left at the bottom of a message. None at the top
    /// either, and none after a row that shows nothing (a line break's, or one of
    /// invisible text: the sender's own empty line is the blank line then), so there are
    /// never two in a row. The row being built is not among the lines yet, so the blank
    /// line goes above it. It keeps the quote bars of its level; a list marker waits for
    /// the text.
    fn put_gap(&mut self) {
        let paragraph = std::mem::take(&mut self.gap);
        let prefix = match self.quote_gap.take() {
            Some(prefix) => prefix,
            None if paragraph => self.indent(),
            None => return,
        };
        if self.rich.lines.last().is_some_and(|l| !shows_nothing(l)) {
            self.push_line(RichLine {
                prefix: prefix.clone(),
                hanging: prefix,
                ..RichLine::default()
            });
        }
    }

    fn end_line(&mut self) {
        if !self.open {
            return;
        }
        self.open = false;
        let mut line = std::mem::take(&mut self.current);
        if !line.preformatted
            && let Some(last) = line.segments.last_mut()
        {
            last.text.truncate(last.text.trim_end().len());
        }
        line.segments.retain(|s| !s.text.is_empty());
        self.push_line(line);
    }

    /// Ends the current line if it has content; block elements start on a fresh line.
    /// A blank line waiting for a paragraph's text is not wanted before a block.
    fn block_break(&mut self) {
        self.gap = false;
        if self.open
            && self
                .current
                .segments
                .iter()
                .any(|s| !s.text.trim().is_empty())
        {
            self.end_line();
        } else {
            self.open = false;
        }
    }

    /// True while parsing table content that will be dropped (row/column/cell cap or
    /// stray markup inside `<tr>` outside any cell), so dropped content never inflates
    /// `rich.links` or `rich.emotes`.
    fn dropping_table_content(&self) -> bool {
        let Some(tb) = &self.table else {
            return false;
        };
        if tb.row_dropped || tb.cell_dropped {
            return true;
        }
        if let Some(cell) = &tb.cell {
            return cell.truncated;
        }
        // Inside a row or after rows started, outside any cell.
        tb.row.is_some() || !tb.table.rows.is_empty()
    }

    fn finish_table_cell(&mut self) {
        let Some(tb) = &mut self.table else {
            return;
        };
        // Always reset formats to right above the `<table>` entry, even for dropped cells,
        // dropped rows, stray markup inside `<tr>`, or unclosed tags inside `<caption>`.
        let table_floor = tb.format_depth + 1;
        self.formats.truncate(table_floor);
        tb.nested_depth = 0;
        tb.cell_dropped = false;
        if let Some(cell) = tb.cell.take() {
            let is_header = cell.header;
            let pad_empty = cell.pad_empty;
            if let Some(row) = &mut tb.row {
                row.cells.push(cell.finish());
                for _ in 0..pad_empty {
                    row.cells.push(TableCell {
                        lines: Vec::new(),
                        header: is_header,
                        align: CellAlign::default(),
                    });
                }
            }
        }
    }

    fn finish_table_row(&mut self) {
        self.finish_table_cell();
        let Some(tb) = &mut self.table else {
            return;
        };
        tb.row_dropped = false;
        tb.row_cols = 0;
        if let Some(mut row) = tb.row.take()
            && !row.cells.is_empty()
        {
            if !row.header && row.cells.iter().all(|c| c.header) {
                row.header = true;
            }
            tb.table.rows.push(row);
            self.table_rows_total += 1;
        }
    }

    fn start_table_row(&mut self) {
        self.finish_table_row();
        self.block_break();
        let Some(tb) = &mut self.table else {
            return;
        };
        tb.row_cols = 0;
        tb.cell_dropped = false;
        if tb.table.rows.len() >= MAX_TABLE_ROWS || self.table_rows_total >= MAX_MESSAGE_TABLE_ROWS
        {
            tb.row_dropped = true;
            tb.table.dropped_rows += 1;
        } else {
            tb.row_dropped = false;
            tb.row = Some(TableRow {
                cells: Vec::new(),
                header: tb.in_thead,
            });
        }
    }

    fn finish_table(&mut self) {
        if self.table.is_none() {
            return;
        }
        self.finish_table_row();
        self.block_break();
        if let Some(tb) = self.table.take() {
            self.formats.truncate(tb.format_depth);
            self.lazy_end = false;
            if !tb.table.rows.is_empty() {
                self.put_gap();
                let idx = self.rich.tables.len();
                self.rich.tables.push(tb.table);
                self.push_line(RichLine {
                    prefix: tb.prefix,
                    hanging: tb.hanging,
                    segments: Vec::new(),
                    preformatted: false,
                    block: None,
                    table: Some(idx),
                });
            }
        }
    }

    fn push_text(&mut self, text: &str) {
        // Text between two blocks makes them no longer next to each other; the white
        // space between tags does not.
        if !text.trim().is_empty() {
            self.ended = Ended::Nothing;
        }
        let mut format = self.format();
        if let Some(tb) = &mut self.table {
            if let Some(cell) = &mut tb.cell {
                cell.push_text(
                    text,
                    &format,
                    &mut self.segments,
                    self.limits.max_segments,
                    &mut self.exceeded,
                );
                return;
            }
            // Non-whitespace text outside any cell after a row ends an unclosed table so
            // trailing text is rendered after the table rather than silently dropped.
            if tb.nested_depth == 0
                && !tb.cell_dropped
                && !tb.row_dropped
                && tb.row.is_none()
                && !tb.table.rows.is_empty()
                && !text.trim().is_empty()
            {
                self.finish_table();
                format = self.format();
            } else if tb.row_dropped
                || tb.cell_dropped
                || tb.row.is_some()
                || !tb.table.rows.is_empty()
                || text.trim().is_empty()
            {
                // Ignore formatting whitespace between structural table tags, and drop
                // content inside dropped rows/cells or between cells.
                return;
            }
            // Non-whitespace text before the first row (e.g. `<caption>`) renders above.
        }
        // Set after a table this text may have ended: a next line could go on with it.
        if !text.trim().is_empty() {
            self.lazy_end = true;
        }
        if self.pre {
            let mut lines = text.split('\n');
            if let Some(first) = lines.next() {
                self.push_piece(first, &format);
            }
            for line in lines {
                self.start_line();
                self.end_line();
                self.push_piece(line, &format);
            }
            return;
        }
        let at_line_start = !self.open || self.current.segments.is_empty();
        let ends_with_space = self
            .current
            .segments
            .last()
            .is_some_and(|s| s.text.ends_with(' '));
        let collapsed = collapse_ws(text, at_line_start, ends_with_space);
        self.push_piece(&collapsed, &format);
    }

    fn push_piece(&mut self, text: &str, format: &Format) {
        if text.is_empty() {
            return;
        }
        if let Some(tb) = &mut self.table {
            if let Some(cell) = &mut tb.cell {
                cell.push_piece(
                    text,
                    format,
                    &mut self.segments,
                    self.limits.max_segments,
                    &mut self.exceeded,
                );
                return;
            }
            if tb.row_dropped || tb.cell_dropped || tb.row.is_some() || !tb.table.rows.is_empty() {
                return;
            }
        }
        // A waiting blank line goes in before the first text that shows something. Rows of
        // line breaks or of invisible text before that are the sender's own empty lines,
        // and put_gap adds none after them.
        if (self.gap || self.quote_gap.is_some()) && !is_blank(text) {
            self.put_gap();
        }
        self.start_line();
        push_counted_segment(
            &mut self.current.segments,
            text,
            format,
            &mut self.segments,
            self.limits.max_segments,
            &mut self.exceeded,
        );
    }

    fn open_tag(&mut self, name: &str, attributes: &str) {
        // Only what comes right after a closing tag is next to what it closed.
        let ended = std::mem::take(&mut self.ended);
        // A block element that cannot appear outside a table cell closes an unclosed
        // `<table>` once rows have started, so following content is preserved.
        if matches!(
            name,
            "p" | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "ul"
                | "ol"
                | "blockquote"
                | "pre"
                | "hr"
        ) && self.table.as_ref().is_some_and(|tb| {
            tb.nested_depth == 0
                && tb.cell.is_none()
                && !tb.cell_dropped
                && (!tb.table.rows.is_empty() || tb.row.is_some() || tb.row_dropped)
        }) {
            self.finish_table();
        }
        let mut format = self.format();
        match name {
            "mx-reply" => {
                self.skip += 1;
                return;
            }
            "table" => {
                if let Some(tb) = &mut self.table {
                    tb.nested_depth += 1;
                    self.push_format(name, format);
                    return;
                }
                self.block_break();
                let (prefix, hanging) = self.take_prefix_and_hanging();
                let format_depth = self.formats.len();
                self.table = Some(TableBuilder {
                    prefix,
                    hanging,
                    table: Table::default(),
                    nested_depth: 0,
                    in_thead: false,
                    row: None,
                    row_dropped: false,
                    row_cols: 0,
                    cell: None,
                    cell_dropped: false,
                    format_depth,
                });
                self.push_format(name, format);
                return;
            }
            "thead" => {
                if let Some(tb) = &mut self.table
                    && tb.nested_depth == 0
                {
                    tb.in_thead = true;
                }
            }
            "tbody" | "tfoot" => {
                if let Some(tb) = &mut self.table
                    && tb.nested_depth == 0
                {
                    tb.in_thead = false;
                }
            }
            "tr" => {
                if let Some(tb) = &mut self.table {
                    if tb.nested_depth == 0 {
                        self.start_table_row();
                        // Closing an unclosed previous cell may have popped its formats.
                        format = self.format();
                    } else if let Some(cell) = &mut tb.cell {
                        cell.block_break(
                            &mut self.segments,
                            self.limits.max_segments,
                            &mut self.exceeded,
                        );
                    }
                    self.push_format(name, format);
                    return;
                }
                self.block_break();
            }
            "td" | "th" => {
                if self.table.is_some() {
                    let nested = self.table.as_ref().is_some_and(|tb| tb.nested_depth > 0);
                    if nested {
                        if let Some(tb) = &mut self.table
                            && let Some(cell) = &mut tb.cell
                            && !cell.current_line_is_empty()
                        {
                            cell.push_piece(
                                " │ ",
                                &Format::default(),
                                &mut self.segments,
                                self.limits.max_segments,
                                &mut self.exceeded,
                            );
                        }
                        if name == "th" {
                            format.bold = true;
                        }
                        self.push_format(name, format);
                        return;
                    }
                    self.finish_table_cell();
                    let need_row = self
                        .table
                        .as_ref()
                        .is_some_and(|tb| tb.row.is_none() && !tb.row_dropped);
                    if need_row {
                        self.start_table_row();
                    }
                    // Re-read format after closing the previous cell so unclosed tags
                    // inside it (or stray markup inside `<tr>`/`<caption>`) never bleed.
                    format = self.format();
                    let format_depth = self.formats.len();
                    let span = parse_colspan(attributes);
                    if let Some(tb) = &mut self.table {
                        if tb.row_dropped || tb.row_cols >= MAX_TABLE_COLS {
                            tb.row_cols = tb.row_cols.saturating_add(span);
                            tb.cell_dropped = true;
                            if !tb.row_dropped {
                                tb.table.dropped_cols =
                                    tb.table.dropped_cols.max(tb.row_cols - MAX_TABLE_COLS);
                            }
                        } else {
                            let extra_room = MAX_TABLE_COLS - (tb.row_cols + 1);
                            let pad_empty = (span - 1).min(extra_room);
                            tb.row_cols = tb.row_cols.saturating_add(span);
                            if tb.row_cols > MAX_TABLE_COLS {
                                tb.table.dropped_cols =
                                    tb.table.dropped_cols.max(tb.row_cols - MAX_TABLE_COLS);
                            }
                            tb.cell_dropped = false;
                            let is_header = name == "th" || tb.in_thead;
                            let align = parse_cell_align(attributes);
                            tb.cell =
                                Some(CellBuilder::new(is_header, align, pad_empty, format_depth));
                            if is_header {
                                format.bold = true;
                            }
                        }
                    }
                    self.push_format(name, format);
                    return;
                }
                // Bare `<td>`/`<th>` outside any `<table>`: keep flat separator fallback.
                if self.open && !self.current.segments.is_empty() {
                    self.push_piece(" │ ", &Format::default());
                }
                if name == "th" {
                    format.bold = true;
                }
            }
            "br" => {
                if let Some(tb) = &mut self.table {
                    if let Some(cell) = &mut tb.cell {
                        cell.hard_break(
                            &mut self.segments,
                            self.limits.max_segments,
                            &mut self.exceeded,
                        );
                    }
                    return;
                }
                if let Some(block) = self.block {
                    self.rich.code_blocks[block].text.push('\n');
                }
                self.start_line();
                self.end_line();
                return;
            }
            "hr" => {
                if let Some(tb) = &mut self.table {
                    if let Some(cell) = &mut tb.cell {
                        cell.block_break(
                            &mut self.segments,
                            self.limits.max_segments,
                            &mut self.exceeded,
                        );
                        cell.push_piece(
                            "───",
                            &Format::default(),
                            &mut self.segments,
                            self.limits.max_segments,
                            &mut self.exceeded,
                        );
                        cell.block_break(
                            &mut self.segments,
                            self.limits.max_segments,
                            &mut self.exceeded,
                        );
                    }
                    return;
                }
                self.block_break();
                self.push_piece("───", &Format::default());
                self.end_line();
                self.lazy_end = false;
                return;
            }
            // A void element: nothing to close, so no format to keep. Only custom emoji
            // are shown: by their name, and by their picture where it can be drawn.
            "img" => {
                if is_emoticon(attributes) && !self.dropping_table_content() {
                    let in_pre = self.pre
                        || self
                            .table
                            .as_ref()
                            .and_then(|tb| tb.cell.as_ref())
                            .is_some_and(|cell| cell.pre);
                    let url = attribute(attributes, "src")
                        .map(|src| decode_entities(src).trim().to_owned())
                        .filter(|src| crate::matrix::is_valid_mxc(src));
                    // In code, inline or a block, it stays its name: what is written
                    // there is shown as written.
                    if let Some(url) = url.filter(|_| !in_pre && !format.code) {
                        if self.rich.emotes.len() >= self.limits.max_emotes {
                            self.exceeded = true;
                            return;
                        }
                        format.emote = Some(self.rich.emotes.len());
                        self.rich.emotes.push(Emote {
                            url,
                            picture: false,
                        });
                    }
                    self.push_piece(&emoticon_label(attributes), &format);
                    self.lazy_end = true;
                }
                return;
            }
            "p" | "div" => {
                if let Some(tb) = &mut self.table {
                    // Cells stay compact: a Markdown table cannot hold paragraphs, so
                    // no blank line a sender typed is lost there.
                    if let Some(cell) = &mut tb.cell {
                        cell.block_break(
                            &mut self.segments,
                            self.limits.max_segments,
                            &mut self.exceeded,
                        );
                    }
                } else {
                    self.block_break();
                    if name == "p" {
                        self.gap = matches!(ended, Ended::Block | Ended::Quote | Ended::Item);
                        self.paragraph_from = Some(self.rich.lines.len());
                    }
                }
            }
            "blockquote" => {
                if let Some(tb) = &mut self.table {
                    if let Some(cell) = &mut tb.cell {
                        cell.block_break(
                            &mut self.segments,
                            self.limits.max_segments,
                            &mut self.exceeded,
                        );
                    }
                } else {
                    self.block_break();
                    self.lazy_end = false;
                    // A quote right after another one: the blank line between them is
                    // outside both.
                    if matches!(ended, Ended::Quote | Ended::QuoteOnly) {
                        self.quote_gap = Some(self.indent());
                    }
                    self.quotes += 1;
                }
            }
            "ul" => {
                if let Some(tb) = &mut self.table {
                    if let Some(cell) = &mut tb.cell {
                        cell.block_break(
                            &mut self.segments,
                            self.limits.max_segments,
                            &mut self.exceeded,
                        );
                    }
                } else {
                    self.block_break();
                    self.lazy_end = false;
                    self.lists.push(ListKind::Bullet);
                }
            }
            "ol" => {
                if let Some(tb) = &mut self.table {
                    if let Some(cell) = &mut tb.cell {
                        cell.block_break(
                            &mut self.segments,
                            self.limits.max_segments,
                            &mut self.exceeded,
                        );
                    }
                } else {
                    self.block_break();
                    self.lazy_end = false;
                    // The sender's number, kept below where counting on could overflow.
                    let start = attribute(attributes, "start")
                        .and_then(|s| s.parse::<u32>().ok())
                        .unwrap_or(1)
                        .min(LIST_START_MAX);
                    self.lists.push(ListKind::Numbered(start));
                }
            }
            "li" => {
                if let Some(tb) = &mut self.table {
                    if let Some(cell) = &mut tb.cell {
                        cell.block_break(
                            &mut self.segments,
                            self.limits.max_segments,
                            &mut self.exceeded,
                        );
                        cell.push_piece(
                            "• ",
                            &Format::default(),
                            &mut self.segments,
                            self.limits.max_segments,
                            &mut self.exceeded,
                        );
                    }
                } else {
                    self.block_break();
                    self.lazy_end = false;
                    self.marker = Some(match self.lists.last_mut() {
                        Some(ListKind::Numbered(n)) => {
                            let marker = format!("{n}. ");
                            *n = n.saturating_add(1);
                            marker
                        }
                        _ => "• ".to_owned(),
                    });
                    // The next item of a loose list: its paragraph will say so.
                    if ended == Ended::Item {
                        self.ended = Ended::Item;
                    }
                }
            }
            "pre" => {
                if let Some(tb) = &mut self.table {
                    format.code = true;
                    if let Some(cell) = &mut tb.cell {
                        cell.block_break(
                            &mut self.segments,
                            self.limits.max_segments,
                            &mut self.exceeded,
                        );
                        cell.pre = true;
                    }
                } else {
                    self.block_break();
                    if self.rich.code_blocks.len() >= self.limits.max_lines {
                        self.exceeded = true;
                        return;
                    }
                    self.pre = true;
                    format.code = true;
                    self.block = Some(self.rich.code_blocks.len());
                    self.rich.code_blocks.push(CodeBlock::default());
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                if let Some(tb) = &mut self.table {
                    if let Some(cell) = &mut tb.cell {
                        cell.block_break(
                            &mut self.segments,
                            self.limits.max_segments,
                            &mut self.exceeded,
                        );
                    }
                } else {
                    self.block_break();
                }
                format.bold = true;
            }
            "b" | "strong" => format.bold = true,
            "i" | "em" => format.italic = true,
            "u" | "ins" => format.underline = true,
            "s" | "del" | "strike" => format.strike = true,
            "code" | "tt" => {
                format.code = true;
                if let Some(block) = self.block
                    && let Some(lang) = attribute(attributes, "class").and_then(language)
                {
                    self.rich.code_blocks[block].lang.get_or_insert(lang);
                }
            }
            "a" => {
                if !self.dropping_table_content()
                    && let Some(href) = attribute(attributes, "href")
                {
                    let href = sanitize(&decode_entities(href)).trim().to_owned();
                    // Only addresses that are safe to hand to the system opener.
                    let safe = (["https://", "http://", "mailto:", "matrix:"]
                        .iter()
                        .any(|scheme| href.starts_with(scheme))
                        && !href.contains(char::is_whitespace))
                        || safe_geo_uri(&href);
                    if safe {
                        if self.rich.links.len() >= self.limits.max_links {
                            self.exceeded = true;
                            return;
                        }
                        format.link = Some(self.rich.links.len());
                        self.rich.links.push(href);
                    }
                }
            }
            "span" | "font" => {
                if attribute(attributes, "data-mx-spoiler").is_some() {
                    format.spoiler = true;
                }
                let color = attribute(attributes, "data-mx-color")
                    .or_else(|| attribute(attributes, "color"));
                if let Some(color) = color.and_then(parse_color) {
                    format.color = Some(color);
                }
            }
            _ => {}
        }
        self.push_format(name, format);
    }

    fn pop_format_above(&mut self, floor: usize, name: &str) {
        if let Some(at) = self.formats[floor..]
            .iter()
            .rposition(|(open, _)| open == name)
        {
            self.formats.truncate(floor + at);
        }
    }

    fn close_tag(&mut self, name: &str) {
        let ended = std::mem::take(&mut self.ended);
        if name == "mx-reply" {
            self.skip = self.skip.saturating_sub(1);
            return;
        }
        if self.table.is_some() {
            let floor = self.table.as_ref().map_or(0, |tb| {
                tb.cell
                    .as_ref()
                    .map_or(tb.format_depth + 1, |c| c.format_depth)
            });
            match name {
                "table" => {
                    let nested = self.table.as_ref().is_some_and(|tb| tb.nested_depth > 0);
                    if nested {
                        if let Some(tb) = &mut self.table {
                            tb.nested_depth -= 1;
                        }
                        self.pop_format_above(floor, name);
                    } else {
                        self.finish_table();
                    }
                    return;
                }
                "thead" => {
                    if let Some(tb) = &mut self.table
                        && tb.nested_depth == 0
                    {
                        tb.in_thead = false;
                    }
                    let tbl_floor = self.table.as_ref().map_or(0, |tb| tb.format_depth + 1);
                    self.pop_format_above(tbl_floor, name);
                    return;
                }
                "tr" => {
                    let nested = self.table.as_ref().is_some_and(|tb| tb.nested_depth > 0);
                    if nested {
                        let inner_table = self.table.as_ref().and_then(|tb| {
                            let start = tb.format_depth + 1;
                            self.formats
                                .get(start..)?
                                .iter()
                                .rposition(|(open, _)| open == "table")
                                .map(|at| start + at)
                        });
                        let has_inner_tr = inner_table.is_some_and(|at| {
                            self.formats
                                .get(at + 1..)
                                .is_some_and(|s| s.iter().any(|(open, _)| open == "tr"))
                        });
                        if let Some(at) = inner_table.filter(|_| has_inner_tr) {
                            if let Some(tb) = &mut self.table
                                && let Some(cell) = &mut tb.cell
                            {
                                cell.block_break(
                                    &mut self.segments,
                                    self.limits.max_segments,
                                    &mut self.exceeded,
                                );
                            }
                            self.pop_format_above(at + 1, name);
                        } else {
                            // Unclosed nested `<table>`: this `</tr>` closes the outer row.
                            self.finish_table_row();
                        }
                    } else {
                        self.finish_table_row();
                    }
                    return;
                }
                "td" | "th" => {
                    let nested = self.table.as_ref().is_some_and(|tb| tb.nested_depth > 0);
                    if nested {
                        let inner_table = self.table.as_ref().and_then(|tb| {
                            let start = tb.format_depth + 1;
                            self.formats
                                .get(start..)?
                                .iter()
                                .rposition(|(open, _)| open == "table")
                                .map(|at| start + at)
                        });
                        let has_inner_cell = inner_table.is_some_and(|at| {
                            self.formats.get(at + 1..).is_some_and(|s| {
                                s.iter().any(|(open, _)| open == "td" || open == "th")
                            })
                        });
                        if let Some(at) = inner_table.filter(|_| has_inner_cell) {
                            self.pop_format_above(at + 1, name);
                        } else {
                            // Unclosed nested `<table>`: this `</td>`/`</th>` closes the outer cell.
                            self.finish_table_cell();
                        }
                    } else {
                        self.finish_table_cell();
                    }
                    return;
                }
                "pre" => {
                    if let Some(tb) = &mut self.table
                        && let Some(cell) = &mut tb.cell
                    {
                        cell.pre = false;
                        cell.block_break(
                            &mut self.segments,
                            self.limits.max_segments,
                            &mut self.exceeded,
                        );
                    }
                    self.pop_format_above(floor, name);
                    return;
                }
                "p" | "div" | "li" | "blockquote" | "ul" | "ol" | "h1" | "h2" | "h3" | "h4"
                | "h5" | "h6" => {
                    if let Some(tb) = &mut self.table
                        && let Some(cell) = &mut tb.cell
                    {
                        cell.block_break(
                            &mut self.segments,
                            self.limits.max_segments,
                            &mut self.exceeded,
                        );
                    }
                    self.pop_format_above(floor, name);
                    return;
                }
                _ => {
                    self.pop_format_above(floor, name);
                    return;
                }
            }
        }
        // Tolerate unbalanced markup: close up to the matching open tag, if any.
        if let Some(at) = self.formats.iter().rposition(|(open, _)| open == name) {
            self.formats.truncate(at);
        }
        match name {
            "p" => {
                // An empty paragraph does not part the ones around it: a blank line
                // waiting for it waits on for the next.
                let waiting = self.gap;
                self.block_break();
                let shown = self
                    .paragraph_from
                    .take()
                    .is_some_and(|from| self.rich.lines.len() > from);
                if !self.pre && (shown || waiting) {
                    self.ended = Ended::Block;
                }
                if shown {
                    self.lazy_end = true;
                }
            }
            "li" => {
                self.block_break();
                // An item that ended with a paragraph, a list or a quote: if the next one
                // starts with a paragraph the list is loose, and its items are parted.
                if !self.pre && matches!(ended, Ended::Block | Ended::Quote) {
                    self.ended = Ended::Item;
                }
            }
            "div" | "tr" => self.block_break(),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.block_break();
                self.lazy_end = false;
            }
            "blockquote" => {
                self.block_break();
                // A blank line waiting for this quote's first row has no quote to go before.
                self.quote_gap = None;
                // Only a paragraph at its end would have taken the next line in; a next
                // quote's `>` lines would have gone on with it whatever it ended with.
                if !self.pre && self.quotes > 0 {
                    self.ended = if self.lazy_end {
                        Ended::Quote
                    } else {
                        Ended::QuoteOnly
                    };
                }
                self.quotes = self.quotes.saturating_sub(1);
            }
            "ul" | "ol" => {
                self.block_break();
                let closed = self.lists.pop().is_some();
                // Only a paragraph (or an item's text) at its end would have taken the
                // next line in.
                if closed && !self.pre && self.lazy_end {
                    self.ended = Ended::Block;
                }
                self.marker = None;
            }
            "pre" => {
                self.lazy_end = false;
                // A code block usually ends with a newline that is not a line of code.
                if self.open && self.current.segments.is_empty() {
                    self.open = false;
                } else {
                    self.end_line();
                }
                self.pre = false;
                // Whatever the sender's last newline was, it ends the block, it is
                // not a line of it.
                if let Some(block) = self.block.take() {
                    let text = &mut self.rich.code_blocks[block].text;
                    if text.ends_with('\n') {
                        text.pop();
                    }
                }
            }
            _ => {}
        }
    }
}

/// The language tag of a `class="language-rust"` attribute: short, and only characters
/// a language name has, so it is safe to show.
fn language(class: &str) -> Option<String> {
    let tag = class
        .split_whitespace()
        .find_map(|c| c.strip_prefix("language-"))?;
    let tag: String = tag.chars().take(24).collect();
    (!tag.is_empty()
        && tag
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '+' | '-' | '#' | '.' | '_')))
    .then_some(tag)
}

/// Parses a Matrix `formatted_body` with [`RichLimits::DEFAULT`].
pub fn from_html(html: &str) -> Rich {
    from_html_checked(html, RichLimits::DEFAULT).unwrap_or_else(|| Rich {
        lines: vec![RichLine::default()],
        ..Rich::default()
    })
}

/// Parses a Matrix `formatted_body`, returning `None` if any bound in `limits` is exceeded.
pub fn from_html_checked(html: &str, limits: RichLimits) -> Option<Rich> {
    if html.len() > limits.max_input_bytes {
        return None;
    }
    let mut builder = Builder {
        rich: Rich::default(),
        current: RichLine::default(),
        open: false,
        formats: Vec::new(),
        quotes: 0,
        lists: Vec::new(),
        marker: None,
        pre: false,
        block: None,
        skip: 0,
        table: None,
        table_rows_total: 0,
        ended: Ended::Nothing,
        paragraph_from: None,
        gap: false,
        quote_gap: None,
        lazy_end: false,
        limits,
        segments: 0,
        exceeded: false,
    };
    for token in tokenize(html) {
        match token {
            Token::Open(name, attributes) => {
                if builder.skip > 0 && name != "mx-reply" {
                    continue;
                }
                builder.open_tag(&name, attributes);
            }
            Token::Close(name) => {
                if builder.skip > 0 && name != "mx-reply" {
                    continue;
                }
                builder.close_tag(&name);
            }
            Token::Text(text) => {
                if builder.skip == 0 {
                    let decoded = decode_entities(text);
                    // What is copied keeps its tabs (the display turns them into
                    // spaces); control characters and direction overrides are as
                    // dangerous in a paste as on screen, and go.
                    if let Some(block) = builder.block {
                        builder.rich.code_blocks[block].text.extend(
                            decoded
                                .chars()
                                .filter(|c| matches!(c, '\n' | '\t') || !unsafe_char(*c)),
                        );
                    }
                    builder.push_text(&sanitize(&decoded));
                }
            }
        }
        if builder.exceeded {
            return None;
        }
    }
    builder.finish_table();
    builder.end_line();
    if builder.exceeded {
        return None;
    }
    links::annotate_mismatched(
        &mut builder.rich,
        &mut builder.segments,
        limits.max_segments,
        &mut builder.exceeded,
    );
    if builder.exceeded {
        return None;
    }
    if builder.rich.lines.is_empty() {
        builder.rich.lines.push(RichLine::default());
    }
    Some(builder.rich)
}

/// One display row: its prefix and styled pieces.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct WrappedRow {
    pub prefix: String,
    pub segments: Vec<Segment>,
    /// The code block this row belongs to, if any.
    pub block: Option<usize>,
    /// Which of the text's lines it is a row of.
    pub line: usize,
}

/// Hand-written: the prefix is the message's (its pieces show their text in tests
/// only, where `Segment` is derived).
impl std::fmt::Debug for WrappedRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WrappedRow")
            .field("prefix_bytes", &self.prefix.len())
            .field("segments", &self.segments)
            .field("block", &self.block)
            .field("line", &self.line)
            .finish()
    }
}

/// Word-wraps `segments` so the first output line fits in `first_room` columns and any
/// continuation lines fit in `cont_room` columns. Always returns at least one line.
fn wrap_segments(
    segments: &[Segment],
    emotes: &[Emote],
    first_room: usize,
    cont_room: usize,
) -> Vec<Vec<Segment>> {
    let first_room = first_room.max(1);
    let cont_room = cont_room.max(1);
    let mut out: Vec<Vec<Segment>> = Vec::new();
    let mut current: Vec<Segment> = Vec::new();
    let mut used = 0usize;

    let finish_row = |current: &mut Vec<Segment>, out: &mut Vec<Vec<Segment>>, used: &mut usize| {
        let mut finished = std::mem::take(current);
        // A space that fitted before the wrap point is not shown at the row's end
        // (the cells of an emoji's picture are not space).
        if let Some(last) = finished.last_mut()
            && last.emote_box().is_none()
        {
            last.text.truncate(last.text.trim_end().len());
        }
        finished.retain(|s| !s.text.is_empty());
        out.push(finished);
        *used = 0;
    };

    // Group word-bound pieces across segments so closing punctuation stays attached
    // to the preceding word (including across inline formatting like `<b>now</b>.`).
    enum Atom<'a> {
        Whitespace(&'a str, &'a Format, usize),
        Word {
            parts: Vec<(&'a str, &'a Format, bool)>,
            width: usize,
        },
    }
    let emote_width = width(EMOTE_BOX);
    let emote_fits = first_room.min(cont_room) >= emote_width;
    let mut atoms: Vec<Atom<'_>> = Vec::new();
    for segment in segments {
        // A custom emoji's picture: two cells that are never split. Where not even
        // they fit, the emoji keeps its name.
        if segment
            .format
            .emote
            .and_then(|e| emotes.get(e))
            .is_some_and(|emote| emote.picture)
            && emote_fits
        {
            atoms.push(Atom::Word {
                parts: vec![(EMOTE_BOX, &segment.format, true)],
                width: emote_width,
            });
            continue;
        }
        for word in segment.text.split_word_bounds() {
            let ww = width(word);
            if word.trim().is_empty() {
                atoms.push(Atom::Whitespace(word, &segment.format, ww));
            } else if crate::text::is_closing_punct(word)
                && let Some(Atom::Word { parts, width }) = atoms.last_mut()
            {
                parts.push((word, &segment.format, false));
                *width += ww;
            } else {
                atoms.push(Atom::Word {
                    parts: vec![(word, &segment.format, false)],
                    width: ww,
                });
            }
        }
    }

    for atom in atoms {
        let cur_room = if out.is_empty() {
            first_room
        } else {
            cont_room
        };
        match atom {
            Atom::Whitespace(ws, format, ww) => {
                if used + ww <= cur_room {
                    push_segment(&mut current, ws, format);
                    used += ww;
                } else {
                    // Whitespace at a wrap point is dropped.
                    finish_row(&mut current, &mut out, &mut used);
                }
            }
            Atom::Word { parts, width: ww } => {
                if used + ww <= cur_room {
                    for (text, format, _) in parts {
                        push_segment(&mut current, text, format);
                    }
                    used += ww;
                } else if ww <= cont_room && (used > 0 || !out.is_empty()) {
                    finish_row(&mut current, &mut out, &mut used);
                    for (text, format, _) in parts {
                        push_segment(&mut current, text, format);
                    }
                    used = ww;
                } else {
                    // Grouped token wider than the row: fall back to its individual parts
                    // (so a fitting word moves whole to a fresh row instead of splitting
                    // on the current row; only a bare overlong word splits by grapheme).
                    for (text, format, is_emote) in parts {
                        let part_room = if out.is_empty() {
                            first_room
                        } else {
                            cont_room
                        };
                        let pw = if is_emote { emote_width } else { width(text) };
                        if used + pw <= part_room {
                            push_segment(&mut current, text, format);
                            used += pw;
                        } else if pw <= cont_room && used > 0 {
                            finish_row(&mut current, &mut out, &mut used);
                            push_segment(&mut current, text, format);
                            used = pw;
                        } else if is_emote {
                            if used > 0 {
                                finish_row(&mut current, &mut out, &mut used);
                            }
                            push_segment(&mut current, text, format);
                            used += emote_width;
                        } else {
                            for g in text.graphemes(true) {
                                let g_room = if out.is_empty() {
                                    first_room
                                } else {
                                    cont_room
                                };
                                let gw = width(g);
                                if used + gw > g_room && used > 0 {
                                    finish_row(&mut current, &mut out, &mut used);
                                }
                                push_segment(&mut current, g, format);
                                used += gw;
                            }
                        }
                    }
                }
            }
        }
    }
    out.push(current);
    out
}

fn segments_display_width(segments: &[Segment]) -> usize {
    segments.iter().map(|s| width(&s.text)).sum()
}

/// Natural (unwrapped) width and widest indivisible grapheme of `segments`, accounting for
/// custom emoji pictures (`EMOTE_BOX`, 2 cells).
fn segments_metrics(segments: &[Segment], emotes: &[Emote]) -> (usize, usize) {
    let emote_w = width(EMOTE_BOX);
    let mut total = 0usize;
    let mut max_g = 0usize;
    for seg in segments {
        if seg
            .format
            .emote
            .and_then(|e| emotes.get(e))
            .is_some_and(|e| e.picture)
        {
            total += emote_w;
            max_g = max_g.max(emote_w);
        } else {
            total += width(&seg.text);
            for g in seg.text.graphemes(true) {
                max_g = max_g.max(width(g));
            }
        }
    }
    (total, max_g)
}

fn cell_is_empty(cell: &TableCell) -> bool {
    cell.lines.iter().all(Vec::is_empty)
}

fn wrap_cell_lines(cell: &TableCell, emotes: &[Emote], col_w: usize) -> Vec<Vec<Segment>> {
    if cell.lines.is_empty() {
        return vec![Vec::new()];
    }
    let mut out = Vec::new();
    for line in &cell.lines {
        if line.is_empty() {
            out.push(Vec::new());
        } else {
            out.extend(wrap_segments(line, emotes, col_w, col_w));
        }
    }
    if out.is_empty() {
        out.push(Vec::new());
    }
    out
}

fn table_border_row(
    prefix: String,
    line_index: usize,
    widths: &[usize],
    left: char,
    mid: char,
    right: char,
) -> WrappedRow {
    let mut text = String::new();
    text.push(left);
    for (idx, &w) in widths.iter().enumerate() {
        if idx > 0 {
            text.push(mid);
        }
        for _ in 0..w + 2 {
            text.push('─');
        }
    }
    text.push(right);
    WrappedRow {
        prefix,
        segments: vec![Segment {
            text,
            format: Format {
                muted: true,
                ..Format::default()
            },
        }],
        block: None,
        line: line_index,
    }
}

fn truncation_note(dropped_rows: usize, dropped_cols: usize) -> Option<String> {
    let rows_part = (dropped_rows > 0).then(|| {
        format!(
            "{dropped_rows} more {}",
            if dropped_rows == 1 { "row" } else { "rows" }
        )
    });
    let cols_part = (dropped_cols > 0).then(|| {
        format!(
            "{dropped_cols} more {}",
            if dropped_cols == 1 {
                "column"
            } else {
                "columns"
            }
        )
    });
    match (rows_part, cols_part) {
        (Some(r), Some(c)) => Some(format!("… ({r}, {c} omitted)")),
        (Some(r), None) => Some(format!("… ({r} omitted)")),
        (None, Some(c)) => Some(format!("… ({c} omitted)")),
        (None, None) => None,
    }
}

fn flatten_header(cell: &TableCell) -> Vec<Segment> {
    let mut out = Vec::new();
    for (i, line) in cell.lines.iter().enumerate() {
        if line.is_empty() {
            continue;
        }
        if !out.is_empty() && i > 0 {
            push_segment(
                &mut out,
                " ",
                &Format {
                    bold: true,
                    ..Format::default()
                },
            );
        }
        for seg in line {
            let mut fmt = seg.format.clone();
            fmt.bold = true;
            push_segment(&mut out, &seg.text, &fmt);
        }
    }
    out
}

fn wrap_table_into(
    rows: &mut Vec<WrappedRow>,
    line_index: usize,
    line: &RichLine,
    table: &Table,
    emotes: &[Emote],
    room: usize,
    prefix_used: bool,
) {
    let num_cols = table.rows.iter().map(|r| r.cells.len()).max().unwrap_or(0);
    if table.rows.is_empty() || num_cols == 0 {
        return;
    }

    let mut used_first_prefix = prefix_used;
    let mut take_prefix = || -> String {
        if used_first_prefix {
            line.hanging.clone()
        } else {
            used_first_prefix = true;
            line.prefix.clone()
        }
    };

    let mut nat = vec![1usize; num_cols];
    let mut max_g = vec![1usize; num_cols];
    for row in &table.rows {
        for (col, cell) in row.cells.iter().enumerate() {
            for cline in &cell.lines {
                let (w, g) = segments_metrics(cline, emotes);
                nat[col] = nat[col].max(w);
                max_g[col] = max_g[col].max(g);
            }
        }
    }
    let min_widths: Vec<usize> = nat
        .iter()
        .zip(&max_g)
        .map(|(&n, &g)| n.min(MIN_TABLE_COL_WIDTH).max(g))
        .collect();
    let overhead = 3 * num_cols + 1;
    let min_total = overhead + min_widths.iter().sum::<usize>();

    let border_fmt = Format {
        muted: true,
        ..Format::default()
    };

    if room >= min_total {
        // Box-drawing grid mode: shrink widest columns first until everything fits.
        let avail = room - overhead;
        let mut widths = nat;
        let mut sum: usize = widths.iter().sum();
        while sum > avail {
            let mut widest = None;
            for (j, &w) in widths.iter().enumerate() {
                if w > min_widths[j] && widest.is_none_or(|(_, best)| w > best) {
                    widest = Some((j, w));
                }
            }
            let Some((j, _)) = widest else {
                break;
            };
            widths[j] -= 1;
            sum -= 1;
        }

        let empty_cell = TableCell::default();
        let wrapped_rows: Vec<Vec<Vec<Vec<Segment>>>> = table
            .rows
            .iter()
            .map(|row| {
                (0..num_cols)
                    .map(|col| {
                        let cell = row.cells.get(col).unwrap_or(&empty_cell);
                        wrap_cell_lines(cell, emotes, widths[col])
                    })
                    .collect()
            })
            .collect();
        let any_multiline_body = table
            .rows
            .iter()
            .zip(&wrapped_rows)
            .any(|(row, cells)| !row.header && cells.iter().any(|lines| lines.len() > 1));

        rows.push(table_border_row(
            take_prefix(),
            line_index,
            &widths,
            '┌',
            '┬',
            '┐',
        ));
        for (r_idx, (row, cells)) in table.rows.iter().zip(&wrapped_rows).enumerate() {
            let height = cells.iter().map(Vec::len).max().unwrap_or(1);
            for sub in 0..height {
                let mut segments = Vec::new();
                push_segment(&mut segments, "│", &border_fmt);
                for col in 0..num_cols {
                    let segs = cells[col].get(sub).map(Vec::as_slice).unwrap_or(&[]);
                    let seg_w = segments_display_width(segs);
                    let pad = widths[col].saturating_sub(seg_w);
                    let align = row
                        .cells
                        .get(col)
                        .map_or(CellAlign::Left, |cell| cell.align);
                    let (left_pad, right_pad) = match align {
                        CellAlign::Left => (1, 1 + pad),
                        CellAlign::Right => (1 + pad, 1),
                        CellAlign::Center => (1 + pad / 2, 1 + pad - pad / 2),
                    };
                    push_segment(&mut segments, &" ".repeat(left_pad), &Format::default());
                    for seg in segs {
                        push_segment(&mut segments, &seg.text, &seg.format);
                    }
                    push_segment(&mut segments, &" ".repeat(right_pad), &Format::default());
                    push_segment(&mut segments, "│", &border_fmt);
                }
                rows.push(WrappedRow {
                    prefix: take_prefix(),
                    segments,
                    block: None,
                    line: line_index,
                });
            }
            if r_idx + 1 < table.rows.len() {
                let next_is_body = !table.rows[r_idx + 1].header;
                let need_sep = (row.header && next_is_body) || (!row.header && any_multiline_body);
                if need_sep {
                    rows.push(table_border_row(
                        take_prefix(),
                        line_index,
                        &widths,
                        '├',
                        '┼',
                        '┤',
                    ));
                }
            }
        }
        rows.push(table_border_row(
            take_prefix(),
            line_index,
            &widths,
            '└',
            '┴',
            '┘',
        ));
    } else {
        // Narrow fallback: each row as a block of "Header: value" lines.
        let (headers, data_rows): (&[TableCell], &[TableRow]) =
            if table.rows.len() > 1 && table.rows[0].header {
                (&table.rows[0].cells, &table.rows[1..])
            } else {
                (&[], &table.rows)
            };
        let indent_cont = room >= 8;
        let cont_room = if indent_cont { room - 2 } else { room };
        let cont_prefix = if indent_cont {
            format!("{}  ", line.hanging)
        } else {
            line.hanging.clone()
        };

        let mut emitted_block = false;
        for row in data_rows {
            let cols = row.cells.len().max(headers.len());
            let mut block_rows = Vec::new();
            for col in 0..cols {
                let hdr = headers.get(col).filter(|c| !cell_is_empty(c));
                let cell = row.cells.get(col).filter(|c| !cell_is_empty(c));
                match (hdr, cell) {
                    (None, None) => {}
                    (Some(hdr), None) => {
                        let mut segs = flatten_header(hdr);
                        push_segment(
                            &mut segs,
                            ":",
                            &Format {
                                bold: true,
                                ..Format::default()
                            },
                        );
                        for (j, wline) in wrap_segments(&segs, emotes, room, cont_room)
                            .into_iter()
                            .enumerate()
                        {
                            block_rows.push((j > 0, wline));
                        }
                    }
                    (None, Some(cell)) => {
                        for cline in &cell.lines {
                            if cline.is_empty() {
                                continue;
                            }
                            for (j, wline) in wrap_segments(cline, emotes, room, cont_room)
                                .into_iter()
                                .enumerate()
                            {
                                block_rows.push((j > 0, wline));
                            }
                        }
                    }
                    (Some(hdr), Some(cell)) => {
                        let mut non_empty = cell.lines.iter().filter(|l| !l.is_empty());
                        let mut first_segs = flatten_header(hdr);
                        push_segment(
                            &mut first_segs,
                            ":",
                            &Format {
                                bold: true,
                                ..Format::default()
                            },
                        );
                        push_segment(&mut first_segs, " ", &Format::default());
                        if let Some(first_line) = non_empty.next() {
                            for seg in first_line {
                                push_segment(&mut first_segs, &seg.text, &seg.format);
                            }
                        }
                        for (j, wline) in wrap_segments(&first_segs, emotes, room, cont_room)
                            .into_iter()
                            .enumerate()
                        {
                            block_rows.push((j > 0, wline));
                        }
                        for extra_line in non_empty {
                            for wline in wrap_segments(extra_line, emotes, cont_room, cont_room) {
                                block_rows.push((true, wline));
                            }
                        }
                    }
                }
            }
            if block_rows.is_empty() {
                continue;
            }
            if emitted_block {
                rows.push(WrappedRow {
                    prefix: take_prefix(),
                    segments: vec![Segment {
                        text: "─".repeat(room.min(3)),
                        format: border_fmt.clone(),
                    }],
                    block: None,
                    line: line_index,
                });
            }
            emitted_block = true;
            for (is_cont, segments) in block_rows {
                let prefix = if is_cont {
                    cont_prefix.clone()
                } else {
                    take_prefix()
                };
                rows.push(WrappedRow {
                    prefix,
                    segments,
                    block: None,
                    line: line_index,
                });
            }
        }
    }

    if let Some(note) = truncation_note(table.dropped_rows, table.dropped_cols) {
        let seg = [Segment {
            text: note,
            format: border_fmt,
        }];
        for wline in wrap_segments(&seg, emotes, room, room) {
            rows.push(WrappedRow {
                prefix: take_prefix(),
                segments: wline,
                block: None,
                line: line_index,
            });
        }
    }
}

/// Wraps to `max` columns, breaking at word boundaries and keeping each line's prefix.
pub fn wrap(rich: &Rich, max: usize) -> Vec<WrappedRow> {
    let max = max.max(1);
    let mut rows = Vec::new();
    for (index, line) in rich.lines.iter().enumerate() {
        let room = max.saturating_sub(width(&line.prefix)).max(1);
        if let Some(table_idx) = line.table {
            let has_intro = !line.segments.is_empty();
            if has_intro {
                for (j, segments) in wrap_segments(&line.segments, &rich.emotes, room, room)
                    .into_iter()
                    .enumerate()
                {
                    rows.push(WrappedRow {
                        prefix: if j == 0 {
                            line.prefix.clone()
                        } else {
                            line.hanging.clone()
                        },
                        segments,
                        block: line.block,
                        line: index,
                    });
                }
            }
            if let Some(table) = rich.tables.get(table_idx) {
                wrap_table_into(&mut rows, index, line, table, &rich.emotes, room, has_intro);
            }
            continue;
        }

        if line.preformatted {
            let mut row = WrappedRow {
                prefix: line.prefix.clone(),
                segments: Vec::new(),
                block: line.block,
                line: index,
            };
            let mut used = 0;
            for segment in &line.segments {
                // Code is cut at the edge rather than re-flowed.
                for g in segment.text.graphemes(true) {
                    let gw = width(g);
                    if used + gw > room && used > 0 {
                        let finished = std::mem::replace(
                            &mut row,
                            WrappedRow {
                                prefix: line.hanging.clone(),
                                segments: Vec::new(),
                                block: line.block,
                                line: index,
                            },
                        );
                        rows.push(finished);
                        used = 0;
                    }
                    push_segment(&mut row.segments, g, &segment.format);
                    used += gw;
                }
            }
            rows.push(row);
            continue;
        }

        for (j, segments) in wrap_segments(&line.segments, &rich.emotes, room, room)
            .into_iter()
            .enumerate()
        {
            rows.push(WrappedRow {
                prefix: if j == 0 {
                    line.prefix.clone()
                } else {
                    line.hanging.clone()
                },
                segments,
                block: line.block,
                line: index,
            });
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(rich: &Rich) -> Vec<String> {
        rich.lines
            .iter()
            .map(|l| {
                format!(
                    "{}{}",
                    l.prefix,
                    l.segments
                        .iter()
                        .map(|s| s.text.as_str())
                        .collect::<String>()
                )
            })
            .collect()
    }

    fn rows(html: &str, max: usize) -> Vec<String> {
        wrap(&from_html(html), max)
            .iter()
            .map(|r| {
                format!(
                    "{}{}",
                    r.prefix,
                    r.segments
                        .iter()
                        .map(|s| s.text.as_str())
                        .collect::<String>()
                )
            })
            .collect()
    }

    #[test]
    fn inline_formatting() {
        let rich = from_html(
            "plain <strong>bold <em>both</em></strong> <del>gone</del> <code>x&lt;y</code>",
        );
        assert_eq!(texts(&rich), ["plain bold both gone x<y"]);
        let s = &rich.lines[0].segments;
        assert!(!s[0].format.bold);
        assert!(s[1].format.bold && !s[1].format.italic);
        assert!(s[2].format.bold && s[2].format.italic);
        assert!(s.iter().any(|x| x.format.strike && x.text == "gone"));
        assert!(s.last().unwrap().format.code);
    }

    #[test]
    fn blocks_breaks_and_whitespace() {
        // Two paragraphs are parted by a blank line, as a line break is not.
        assert_eq!(
            texts(&from_html("<p>one</p>\n<p>two<br>three</p>")),
            ["one", "", "two", "three"]
        );
        assert_eq!(texts(&from_html("a  \n  b")), ["a b"]);
        assert_eq!(texts(&from_html("a<br/><br/>b")), ["a", "", "b"]);
        assert_eq!(texts(&from_html("")), [""]);
        assert_eq!(texts(&from_html("<h1>Title</h1>text")), ["Title", "text"]);
    }

    #[test]
    fn quotes_and_lists() {
        assert_eq!(
            texts(&from_html(
                "<blockquote><p>quoted</p><blockquote>deep</blockquote></blockquote>after"
            )),
            ["┃ quoted", "┃ ┃ deep", "after"]
        );
        assert_eq!(
            texts(&from_html(
                "<ul><li>a</li><li>b<ul><li>nested</li></ul></li></ul><ol start=\"3\"><li>x</li><li>y</li></ol>"
            )),
            ["• a", "• b", "  • nested", "3. x", "4. y"]
        );
    }

    /// A message typed with a blank line between its paragraphs (and Markdown in one of
    /// them, so it was sent with HTML) was shown with the blank lines gone: `<p>` ended a
    /// line but parted nothing. Every formatted message of more than one paragraph lost
    /// them; one without formatting is sent as plain text and kept them.
    #[test]
    fn a_blank_line_typed_between_paragraphs_is_shown() {
        let rich = from_html(
            "<p>Verstehe.<br />\nDas verstehe ich wirklich.</p>\n<p>Heute fühlte sich \
             <em>anders</em> an. Irgendwie. Ich kann nicht sagen warum oder wie. Aber es ist \
             dennoch so gewesen.</p>\n<p>DANKE!!!!!</p>",
        );
        assert_eq!(
            texts(&rich),
            [
                "Verstehe.",
                "Das verstehe ich wirklich.",
                "",
                "Heute fühlte sich anders an. Irgendwie. Ich kann nicht sagen warum oder wie. \
                 Aber es ist dennoch so gewesen.",
                "",
                "DANKE!!!!!",
            ]
        );
        let emphasised: Vec<&str> = rich.lines[3]
            .segments
            .iter()
            .filter(|s| s.format.italic)
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(emphasised, ["anders"]);
        // The blank lines are rows of their own when wrapped, too.
        assert_eq!(
            rows("<p>one two</p><p>three</p>", 5),
            ["one", "two", "", "three"]
        );
    }

    /// The blank line between two quoted paragraphs keeps the quote's bars; the one after
    /// a quote is at the level outside it.
    #[test]
    fn quoted_paragraphs_keep_the_quote_bar_on_the_blank_line_between_them() {
        let html = "<blockquote>\n<p>a</p>\n<p>b</p>\n</blockquote>\n<p>after</p>";
        assert_eq!(texts(&from_html(html)), ["┃ a", "┃ ", "┃ b", "", "after"]);
        assert_eq!(rows(html, 10), ["┃ a", "┃ ", "┃ b", "", "after"]);
        assert_eq!(
            texts(&from_html(
                "<blockquote><blockquote><p>a</p><p>b</p></blockquote></blockquote>"
            )),
            ["┃ ┃ a", "┃ ┃ ", "┃ ┃ b"]
        );
    }

    /// Markdown goes on with a list item or a quote on the next line (`- a` then `after`
    /// is one item), so a paragraph after a list or a quote is where a blank line was typed.
    #[test]
    fn a_paragraph_after_a_list_or_a_quote_is_parted_from_it() {
        assert_eq!(
            texts(&from_html("<ul>\n<li>a</li>\n</ul>\n<p>after</p>")),
            ["• a", "", "after"]
        );
        assert_eq!(
            texts(&from_html("<ol><li>a</li><li>b</li></ol><p>after</p>")),
            ["1. a", "2. b", "", "after"]
        );
        assert_eq!(
            texts(&from_html(
                "<blockquote>\n<p>q</p>\n</blockquote>\n<p>after</p>"
            )),
            ["┃ q", "", "after"]
        );
        // Only the quote that closed: the blank line is at the level around it.
        assert_eq!(
            texts(&from_html(
                "<blockquote><blockquote><p>q</p></blockquote><p>after</p></blockquote>"
            )),
            ["┃ ┃ q", "┃ ", "┃ after"]
        );
        assert_eq!(
            texts(&from_html(
                "<blockquote><blockquote><p>q</p></blockquote></blockquote><p>after</p>"
            )),
            ["┃ ┃ q", "", "after"]
        );
        // A list inside an item, then more of that item.
        assert_eq!(
            texts(&from_html(
                "<ul><li><p>a</p><ul><li>b</li></ul><p>c</p></li></ul>"
            )),
            ["• a", "  • b", "", "  c"]
        );
        // A closing tag with nothing open is not a list or a quote that ended.
        assert_eq!(
            texts(&from_html("<p>a</p>x</ul></blockquote><p>b</p>")),
            ["a", "x", "b"]
        );
        assert_eq!(texts(&from_html("<p>a</p>x</ul><p>b</p>")), ["a", "x", "b"]);
        assert_eq!(texts(&from_html("<p>a</p>x</ol><p>b</p>")), ["a", "x", "b"]);
    }

    /// Only a paragraph (or an item's text) takes the next line in, so only after a list
    /// or a quote that ended with one does a paragraph mean a typed blank line. After one
    /// that ended with code, a heading, a rule, a table or nothing it comes either way.
    #[test]
    fn a_list_or_a_quote_ending_with_code_a_heading_a_rule_a_table_or_nothing_is_not_parted() {
        assert_eq!(
            texts(&from_html(
                "<blockquote>\n<pre><code>x\n</code></pre>\n</blockquote>\n<p>after</p>"
            )),
            ["┃ x", "after"]
        );
        assert_eq!(
            texts(&from_html(
                "<ul>\n<li>\n<h1>T</h1>\n</li>\n</ul>\n<p>after</p>"
            )),
            ["• T", "after"]
        );
        assert_eq!(
            texts(&from_html("<blockquote><p>a</p><hr></blockquote><p>b</p>")),
            ["┃ a", "┃ ───", "b"]
        );
        let table = from_html("<ul><li><table><tr><td>x</td></tr></table></li></ul><p>b</p>");
        assert_eq!(table.lines.len(), 2);
        assert_eq!(table.lines[0].table, Some(0));
        let table = from_html(
            "<blockquote><p>a</p><table><tr><td>x</td></tr></table></blockquote><p>b</p>",
        );
        assert_eq!(table.lines.len(), 3);
        assert_eq!(table.lines[1].table, Some(0));
        assert_eq!(
            texts(&from_html(
                "<p>a</p>\n<blockquote>\n</blockquote>\n<p>b</p>"
            )),
            ["a", "b"]
        );
        assert_eq!(
            texts(&from_html("<p>a</p><ul><li></li></ul><p>b</p>")),
            ["a", "b"]
        );
        assert_eq!(texts(&from_html("<p>a</p><ul></ul><p>b</p>")), ["a", "b"]);
        assert_eq!(texts(&from_html("<p>a</p><ol></ol><p>b</p>")), ["a", "b"]);
        assert_eq!(
            texts(&from_html("<ul><li>a</li><li></li></ul><p>b</p>")),
            ["• a", "b"]
        );
        // What counts is the last block: a paragraph after code, or the text of an item
        // inside a quote, still takes the next line in.
        assert_eq!(
            texts(&from_html(
                "<ul><li><pre><code>x\n</code></pre><p>y</p></li></ul><p>b</p>"
            )),
            ["• x", "  y", "", "b"]
        );
        assert_eq!(
            texts(&from_html(
                "<blockquote><ul><li>a</li></ul></blockquote><p>b</p>"
            )),
            ["┃ • a", "", "b"]
        );
        // A custom emoji is such text.
        assert_eq!(
            texts(&from_html(
                "<ul><li><img data-mx-emoticon src=\"mxc://example.org/blob\" alt=\":x:\"></li>\
                 </ul><p>b</p>"
            )),
            ["• :x:", "", "b"]
        );
        // Text that ends a table left open is such text too.
        assert_eq!(
            texts(&from_html(
                "<blockquote><table><tr><td>x</td></tr>y</blockquote><p>b</p>"
            ))[1..],
            ["┃ y", "", "b"]
        );
    }

    /// `> a`, a blank line, `> b`: without the blank line it would be one quote. The blank
    /// line between them is outside both, so it has no bar of theirs.
    #[test]
    fn two_quotes_in_a_row_are_parted_by_a_blank_line_without_their_bars() {
        assert_eq!(
            texts(&from_html(
                "<blockquote>\n<p>a</p>\n</blockquote>\n<blockquote>\n<p>b</p>\n</blockquote>"
            )),
            ["┃ a", "", "┃ b"]
        );
        assert_eq!(
            texts(&from_html(
                "<blockquote><blockquote><p>a</p></blockquote>\
                 <blockquote><p>b</p></blockquote></blockquote>"
            )),
            ["┃ ┃ a", "┃ ", "┃ ┃ b"]
        );
        // Whatever the second quote starts with.
        assert_eq!(
            texts(&from_html(
                "<blockquote><p>a</p></blockquote><blockquote><ul><li>b</li></ul></blockquote>"
            )),
            ["┃ a", "", "┃ • b"]
        );
        assert_eq!(
            texts(&from_html(
                "<blockquote><p>a</p></blockquote>\
                 <blockquote><pre><code>x\n</code></pre></blockquote>"
            )),
            ["┃ a", "", "┃ x"]
        );
        let table = from_html(
            "<blockquote><p>a</p></blockquote>\
             <blockquote><table><tr><td>x</td></tr></table></blockquote>",
        );
        assert_eq!(texts(&table)[..2], ["┃ a", ""]);
        assert_eq!(table.lines[2].table, Some(0));
        // Whatever the first quote ended with: the second quote's `>` lines would have
        // gone on with it. A paragraph after such a quote is not parted (it comes either
        // way), a quote is.
        assert_eq!(
            texts(&from_html(
                "<blockquote><pre><code>x\n</code></pre></blockquote>\
                 <blockquote><p>b</p></blockquote>"
            )),
            ["┃ x", "", "┃ b"]
        );
        assert_eq!(
            texts(&from_html(
                "<blockquote><h1>T</h1></blockquote><blockquote><p>b</p></blockquote>"
            )),
            ["┃ T", "", "┃ b"]
        );
        assert_eq!(
            texts(&from_html(
                "<blockquote><hr></blockquote><blockquote><p>b</p></blockquote>"
            )),
            ["┃ ───", "", "┃ b"]
        );
        assert_eq!(
            texts(&from_html(
                "<p>z</p><blockquote></blockquote><blockquote><p>b</p></blockquote>"
            )),
            ["z", "", "┃ b"]
        );
        assert_eq!(
            texts(&from_html(
                "<blockquote><blockquote><pre><code>x\n</code></pre></blockquote>\
                 <blockquote><p>b</p></blockquote></blockquote>"
            )),
            ["┃ ┃ x", "┃ ", "┃ ┃ b"]
        );
        assert_eq!(
            texts(&from_html(
                "<blockquote><pre><code>x\n</code></pre></blockquote><p>b</p>"
            )),
            ["┃ x", "b"]
        );
        // Text between the quotes parts them already, and a line break first in the second
        // quote is the sender's own blank line.
        assert_eq!(
            texts(&from_html(
                "<blockquote><p>a</p></blockquote>x<blockquote><p>b</p></blockquote>"
            )),
            ["┃ a", "x", "┃ b"]
        );
        assert_eq!(
            texts(&from_html(
                "<blockquote><p>a</p></blockquote><blockquote><p><br>b</p></blockquote>"
            )),
            ["┃ a", "┃ ", "┃ b"]
        );
        // An empty quote takes the blank line waiting for it away with it, so none is left
        // to fall outside it with the bars of a quote that has ended.
        assert_eq!(
            texts(&from_html(
                "<blockquote><blockquote><p>a</p></blockquote><blockquote></blockquote>\
                 </blockquote><p>b</p>"
            )),
            ["┃ ┃ a", "b"]
        );
    }

    /// A loose list (`- a`, a blank line, `- b`) has its items' text in paragraphs: its
    /// items are parted, and so are the paragraphs of one item. A tight list is as it was.
    #[test]
    fn the_items_and_paragraphs_of_a_loose_list_are_parted() {
        assert_eq!(
            texts(&from_html(
                "<ul>\n<li>\n<p>a</p>\n</li>\n<li>\n<p>b</p>\n</li>\n</ul>"
            )),
            ["• a", "", "• b"]
        );
        assert_eq!(
            texts(&from_html(
                "<ul>\n<li>\n<p>a</p>\n<p>b</p>\n</li>\n<li>\n<p>c</p>\n</li>\n</ul>"
            )),
            ["• a", "", "  b", "", "• c"]
        );
        assert_eq!(
            texts(&from_html(
                "<ol start=\"2\"><li><p>a</p><p>b</p></li><li><p>c</p></li></ol>"
            )),
            ["2. a", "", "  b", "", "3. c"]
        );
        // The blank line takes the nesting indent, never the marker.
        assert_eq!(
            texts(&from_html(
                "<ul><li>x<ul><li><p>a</p></li><li><p>b</p></li></ul></li></ul>"
            )),
            ["• x", "  • a", "  ", "  • b"]
        );
        // Tight lists, nested too, are as they were.
        assert_eq!(
            texts(&from_html(
                "<ul><li>a</li><li>b<ul><li>c</li></ul></li><li>d</li></ul>"
            )),
            ["• a", "• b", "  • c", "• d"]
        );
    }

    #[test]
    fn a_loose_list_in_a_quote_keeps_the_bars_on_its_blank_lines() {
        assert_eq!(
            texts(&from_html(
                "<blockquote><ul><li><p>a</p></li><li><p>b</p></li></ul></blockquote>"
            )),
            ["┃ • a", "┃ ", "┃ • b"]
        );
        // `> - a`, `>`, `>   - b`, `>`, `>   - c`
        assert_eq!(
            texts(&from_html(
                "<blockquote>\n<ul>\n<li>\n<p>a</p>\n<ul>\n<li>\n<p>b</p>\n</li>\n<li>\n\
                 <p>c</p>\n</li>\n</ul>\n</li>\n</ul>\n</blockquote>"
            )),
            ["┃ • a", "┃   • b", "┃   ", "┃   • c"]
        );
    }

    /// Where the same HTML comes with or without a typed blank line, none is shown: a
    /// list, a quote, a heading or code can follow a paragraph straight away, anything can
    /// follow a heading or code; and text between two paragraphs makes them not next to
    /// each other.
    #[test]
    fn after_a_heading_or_code_and_before_a_list_quote_heading_or_code_no_blank_line() {
        assert_eq!(
            texts(&from_html(
                "<p>a</p>\n<ul>\n<li>x</li>\n</ul>\n<p>b</p>\n<p>c</p>\n<h2>T</h2>\n<p>d</p>\n\
                 <blockquote>q</blockquote>\n<p>e</p>\n<pre><code>f\n</code></pre>\n<p>g</p>\n\
                 <h3>U</h3>\n<ul><li>h</li></ul>"
            )),
            [
                "a", "• x", "", "b", "", "c", "T", "d", "┃ q", "", "e", "f", "g", "U", "• h"
            ]
        );
        let table = from_html("<p>a</p><table><tr><td>x</td></tr></table><p>b</p>");
        assert_eq!(table.lines.len(), 3);
        assert_eq!(table.lines[1].table, Some(0));
        assert_eq!(texts(&from_html("<p>a</p>x<p>b</p>")), ["a", "x", "b"]);
        assert_eq!(texts(&from_html("<p>a</p><br><p>b</p>")), ["a", "", "b"]);
        // `<div>` is as it was.
        assert_eq!(
            texts(&from_html("<p>a</p><div>b</div><div>c</div><p>d</p>")),
            ["a", "b", "c", "d"]
        );
        // A block opened inside the next paragraph (not valid HTML) takes the gap away.
        assert_eq!(
            texts(&from_html("<p>a</p><p><ul><li>x</li></ul></p>")),
            ["a", "• x"]
        );
    }

    /// Empty paragraphs (none from Markdown, but any sender may write them) neither stack
    /// blank lines nor add one at either end: a message is at most one row taller for
    /// each paragraph that follows one with text.
    #[test]
    fn empty_paragraphs_never_stack_blank_lines_nor_add_them_at_the_ends() {
        assert_eq!(
            texts(&from_html(
                "<p></p><p> </p><p>a</p><p></p><p><b> </b></p><p></p><p>b</p><p></p><p>\n</p>"
            )),
            ["a", "", "b"]
        );
        assert_eq!(texts(&from_html("<p>a</p>\n")), ["a"]);
        assert_eq!(texts(&from_html("<p></p><p></p>")), [""]);
        // A line break's blank line is not doubled.
        assert_eq!(
            texts(&from_html("<p>a<br><br></p><p>b</p>")),
            ["a", "", "b"]
        );
        // A paragraph that starts with a line break or with invisible text (what some
        // composers send for an empty line, or a blank Braille cell) has the sender's own
        // empty line: that is the blank line, in the middle and at the end, as before.
        assert_eq!(
            texts(&from_html("<p>a</p><p><br></p><p>b</p>")),
            ["a", "", "b"]
        );
        assert_eq!(texts(&from_html("<p>a</p><p><br></p>")), ["a", ""]);
        assert_eq!(texts(&from_html("<p>a</p><p><br>b</p>")), ["a", "", "b"]);
        assert_eq!(
            texts(&from_html("<p>a</p><p>&#8203;</p><p>b</p>")),
            ["a", "\u{200b}", "b"]
        );
        assert_eq!(
            texts(&from_html("<p>a</p><p>\u{2800}</p><p>b</p>")),
            ["a", "\u{2800}", "b"]
        );
        assert_eq!(
            texts(&from_html("<p>a</p><p>\u{2800}</p>")),
            ["a", "\u{2800}"]
        );
        assert_eq!(
            texts(&from_html(
                "<blockquote><p>a</p><p><br></p><p>b</p></blockquote>"
            )),
            ["┃ a", "┃ ", "┃ b"]
        );
        // Invisible text first on a row that goes on with text: the blank line goes above
        // that row.
        assert_eq!(
            texts(&from_html("<p>a</p><p><b>&#8203;</b>b</p>")),
            ["a", "", "\u{200b}b"]
        );
        let many = from_html(&"<p>a</p><p></p>\n".repeat(1000));
        assert_eq!(many.lines.len(), 1999);
        assert!(
            many.lines
                .windows(2)
                .all(|pair| !(shows_nothing(&pair[0]) && shows_nothing(&pair[1])))
        );
        for html in [
            "<p>a</p><p><br></p>",
            "<p>a</p><p>&#8203;</p>",
            "<blockquote><p>a</p></blockquote><blockquote><p><br></p></blockquote>",
        ] {
            let many = from_html(&html.repeat(1000));
            assert_eq!(many.lines.len(), 2000, "{html}");
            assert!(
                many.lines
                    .windows(2)
                    .all(|pair| !(shows_nothing(&pair[0]) && shows_nothing(&pair[1]))),
                "{html}"
            );
        }
        assert_eq!(
            from_html(&format!(
                "{}<p>a</p>{}",
                "<p></p>".repeat(1000),
                "<p> </p>".repeat(1000)
            ))
            .lines
            .len(),
            1
        );
    }

    #[test]
    fn paragraphs_in_a_table_cell_stay_compact_and_a_reply_fallback_adds_no_blank_line() {
        let cell = from_html("<table><tr><td><p>a</p><p>b</p></td></tr></table>");
        let lines: Vec<String> = cell.tables[0].rows[0].cells[0]
            .lines
            .iter()
            .map(|line| line.iter().map(|s| s.text.as_str()).collect())
            .collect();
        assert_eq!(lines, ["a", "b"]);
        // The quoted message is not read: none of its paragraphs or its quote is one the
        // next paragraph is parted from, at the top or after text before it.
        assert_eq!(
            texts(&from_html(
                "<mx-reply><blockquote><p>q</p><p>r</p></blockquote></mx-reply><p>a</p><p>b</p>"
            )),
            ["a", "", "b"]
        );
        assert_eq!(
            texts(&from_html(
                "<p>x</p><mx-reply><blockquote><p>q</p></blockquote></mx-reply><p>a</p><p>b</p>"
            )),
            ["x", "a", "", "b"]
        );
        assert_eq!(
            texts(&from_html(
                "<blockquote><p>x</p></blockquote><mx-reply><blockquote><p>q</p></blockquote>\
                 </mx-reply><blockquote><p>a</p></blockquote>"
            )),
            ["┃ x", "┃ a"]
        );
    }

    /// The sender's `start` was counted on from as it was: one item past `u32::MAX`
    /// overflowed (a panic in debug builds and under the fuzzer, "0." in release).
    #[test]
    fn an_ordered_list_starting_at_the_largest_number_counts_on_without_overflow() {
        assert_eq!(
            texts(&from_html(
                "<ol start=\"4294967295\"><li>a</li><li>b</li></ol>"
            )),
            ["1000000000. a", "1000000001. b"]
        );
        assert_eq!(
            texts(&from_html("<ol start=\"99999999999\"><li>a</li></ol>")),
            ["1. a"]
        );
    }

    #[test]
    fn code_blocks_keep_their_layout() {
        let rich = from_html(
            "<pre><code class=\"language-rust\">fn main() {\n    let x = 1;\n}\n</code></pre>",
        );
        assert_eq!(texts(&rich), ["fn main() {", "    let x = 1;", "}"]);
        assert!(rich.lines.iter().all(|l| l.preformatted));
        assert!(rich.lines[1].segments[0].format.code);
    }

    #[test]
    fn code_blocks_are_kept_raw_for_copying() {
        let rich = from_html(
            "<p>before</p><pre><code class=\"language-rust\">fn main() {\n    let x = 1;\n\n}\n</code></pre>\
             <p>between</p><pre>plain &lt;b&gt;\n\tkept</pre><pre><code class=\"language-x y\"></code></pre>",
        );
        assert_eq!(rich.code_blocks.len(), 3);
        // Indentation and the empty line stay; one trailing newline goes.
        assert_eq!(rich.code_blocks[0].text, "fn main() {\n    let x = 1;\n\n}");
        assert_eq!(rich.code_blocks[0].lang.as_deref(), Some("rust"));
        // A tab stays a tab in what is copied, though it is shown as spaces.
        assert_eq!(rich.code_blocks[1].text, "plain <b>\n\tkept");
        assert_eq!(rich.code_blocks[1].lang, None);
        assert!(rich.code_blocks[2].text.is_empty());
        // Every row of a block says which it is; the text around says nothing.
        let blocks: Vec<Option<usize>> = rich.lines.iter().map(|l| l.block).collect();
        assert_eq!(
            blocks,
            [
                None,
                Some(0),
                Some(0),
                Some(0),
                Some(0),
                None,
                Some(1),
                Some(1)
            ]
        );
        // Wrapping keeps it, also for rows cut at the edge.
        assert_eq!(
            wrap(&rich, 6)
                .iter()
                .filter(|row| row.block == Some(0))
                .count(),
            // "fn mai" "n() {" "    le" "t x = " "1;" "" "}"
            7
        );
    }

    #[test]
    fn code_language_tags_are_checked_and_trailing_newlines_kept_once() {
        for (class, expected) in [
            ("language-c++", Some("c++")),
            ("foo language-py bar", Some("py")),
            ("language-", None),
            ("language-a b", Some("a")),
            ("language-x\u{202e}y", None),
            ("hljs", None),
        ] {
            assert_eq!(language(class).as_deref(), expected, "{class}");
        }
        // Only the one newline that ends the block is not content.
        let rich = from_html("<pre><code>a\n\n</code></pre>");
        assert_eq!(rich.code_blocks[0].text, "a\n");
    }

    #[test]
    fn links_spoilers_and_colours() {
        let rich = from_html(
            "<a href=\"https://example.org/?a=1&amp;b=2\">site</a> <a href=\"javascript:alert(1)\">bad</a> \
             <span data-mx-spoiler>secret</span> <span data-mx-color=\"#ff0000\">red</span>",
        );
        assert_eq!(rich.links, ["https://example.org/?a=1&b=2"]);
        let s = &rich.lines[0].segments;
        assert_eq!(s[0].format.link, Some(0));
        // An unsafe address is shown as text but is not a link.
        assert!(
            s.iter()
                .any(|x| x.text.contains("bad") && x.format.link.is_none())
        );
        assert!(s.iter().any(|x| x.text == "secret" && x.format.spoiler));
        assert!(
            s.iter()
                .any(|x| x.text == "red" && x.format.color == Some((255, 0, 0)))
        );
    }

    #[test]
    fn reply_fallback_is_dropped() {
        let html = "<mx-reply><blockquote><a href=\"https://matrix.to/#/!r/$e\">In reply to</a> <b>x</b><br>old</blockquote></mx-reply>new text";
        let rich = from_html(html);
        assert_eq!(texts(&rich), ["new text"]);
        assert!(rich.links.is_empty());
    }

    #[test]
    fn malformed_input_never_panics_and_keeps_text() {
        for html in [
            "a < b and c > d",
            "<b>unclosed",
            "</b>stray close",
            "<",
            "<<<>>>",
            "<a href=>x</a>",
            "<span data-mx-color=\"#zzzzzz\">x</span>",
            "&unknown; &#xZZ; &#99999999; &amp",
            "<p><ul><li>a</p></ul></li>",
            "<pre>",
            "tab\there",
        ] {
            let rich = from_html(html);
            let _ = wrap(&rich, 5);
            let _ = wrap(&rich, 1);
        }
        assert_eq!(texts(&from_html("a < b and c > d")), ["a < b and c > d"]);
        assert_eq!(texts(&from_html("<b>unclosed")), ["unclosed"]);
        assert_eq!(
            decode_entities("&unknown; &amp; &#65;&#x42;"),
            "&unknown; & AB"
        );
    }

    #[test]
    fn wrapping_keeps_prefixes_and_widths() {
        assert_eq!(
            rows("<blockquote>one two three four</blockquote>", 11),
            ["┃ one two", "┃ three", "┃ four"]
        );
        assert_eq!(
            rows("<ol><li>alpha beta gamma</li></ol>", 10),
            ["1. alpha", "   beta", "   gamma"]
        );
        assert_eq!(rows("<pre>abcdefgh</pre>", 4), ["abcd", "efgh"]);
        for max in 1..20 {
            for row in wrap(
                &from_html(
                    "<blockquote>日本語 <b>bold</b> wörds 🐀 and <code>code</code></blockquote>",
                ),
                max,
            ) {
                let total =
                    width(&row.prefix) + row.segments.iter().map(|s| width(&s.text)).sum::<usize>();
                assert!(total <= max.max(4), "{max}: {:?} {row:?}", row.prefix);
            }
        }
    }

    #[test]
    fn control_characters_never_reach_the_screen() {
        for rich in [
            from_html("<b>a\u{1b}[2Jb</b>&#27;&#x1b;c\u{9b}d\u{202e}e<pre>x\ty\u{1b}[0m\rz</pre>"),
            from_html(
                "<table><tr><th>h\u{1b}[31m1</th></tr><tr><td>v\u{202e}1\u{7}</td></tr></table>",
            ),
            Rich::plain("a\u{1b}[2Jb\u{7}\tc\u{202e}d"),
        ] {
            for segment in rich.all_segments() {
                assert!(
                    !segment
                        .text
                        .contains(|c: char| c.is_control() || c == '\u{202e}'),
                    "{segment:?}"
                );
            }
        }
    }

    /// Each piece of text between tags is made safe on its own, and pieces of one format
    /// are joined: a `<span>` around every sixteen marks put 3,200 on one letter, in a
    /// paragraph, a code block and a table cell alike (found in review).
    #[test]
    fn marks_split_by_tags_are_capped_where_the_pieces_join() {
        let marks = format!("<span>{}</span>", "\u{0301}".repeat(16)).repeat(200);
        let capped = format!("a{}", "\u{0301}".repeat(crate::text::MAX_JOINED));
        for html in [
            format!("a{marks}"),
            format!("<p>x a{marks} b</p>"),
            format!("<pre>a{marks}</pre>"),
            format!("<table><tr><td>a{marks}</td></tr></table>"),
            format!("<table><tr><td><b>x</b> a{marks}</td></tr></table>"),
        ] {
            let rich = from_html(&html);
            let mut letters = 0;
            for segment in rich.all_segments() {
                for grapheme in segment.text.graphemes(true) {
                    assert!(
                        grapheme.chars().count() <= crate::text::MAX_JOINED + 1,
                        "{html:.40}: {} marks",
                        grapheme.chars().count()
                    );
                    letters += usize::from(grapheme == capped);
                }
            }
            assert_eq!(letters, 1, "{html:.40}");
        }
    }

    #[test]
    fn plain_text_passes_through() {
        let rich = Rich::plain("a <b> &amp;\nsecond");
        assert_eq!(texts(&rich), ["a <b> &amp;", "second"]);
        assert!(rich.links.is_empty());
    }

    #[test]
    fn plain_text_addresses_become_links() {
        let rich = Rich::plain(
            "see https://example.org/a?b=1, or (http://x.test). https:// alone\nhttps://last.example",
        );
        assert_eq!(
            rich.links,
            [
                "https://example.org/a?b=1",
                "http://x.test",
                "https://last.example"
            ]
        );
        assert_eq!(
            texts(&rich),
            [
                "see https://example.org/a?b=1, or (http://x.test). https:// alone",
                "https://last.example"
            ]
        );
        let linked: Vec<&str> = rich.lines[0]
            .segments
            .iter()
            .filter(|s| s.format.link.is_some())
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(linked, ["https://example.org/a?b=1", "http://x.test"]);

        let matrix = Rich::plain(
            "foo_matrix:skip (matrix:u/bob:example.org?action=chat). matrix: alone\nsee matrix:r/rust:matrix.org!",
        );
        assert_eq!(
            matrix.links,
            [
                "matrix:u/bob:example.org?action=chat",
                "matrix:r/rust:matrix.org"
            ]
        );
    }

    #[test]
    fn tables_and_deep_nesting() {
        assert_eq!(
            rows(
                "<table><tr><th>a</th><th>b</th></tr><tr><td>1</td><td>2</td></tr></table>",
                40,
            ),
            [
                "┌───┬───┐",
                "│ a │ b │",
                "├───┼───┤",
                "│ 1 │ 2 │",
                "└───┴───┘",
            ]
        );
        let deep = format!(
            "{}x{}",
            "<blockquote>".repeat(100),
            "</blockquote>".repeat(100)
        );
        for row in wrap(&from_html(&deep), 20) {
            assert!(width(&row.prefix) <= 8, "{:?}", row.prefix);
        }
        let rich = from_html(
            "<a href=\" https://ok.example \">x</a><a href=\"https://bad example\">y</a>",
        );
        assert_eq!(rich.links, ["https://ok.example"]);
    }

    #[test]
    fn geo_uris_are_validated_and_linked() {
        assert!(safe_geo_uri("geo:51.5074,-0.1278"));
        assert!(safe_geo_uri("geo:-33.8688,151.2093,12.5;crs=wgs84;u=35"));
        assert!(!safe_geo_uri("geo:95.0,0.0"));
        assert!(!safe_geo_uri("geo:0.0,185.0"));
        assert!(!safe_geo_uri("geo:51.5,-0.1;u=evil<script>"));
        assert!(!safe_geo_uri("geo:bad"));

        let plain = Rich::plain(
            "Meet at geo:51.5074,-0.1278;u=35. Skip geo:bad and still link https://example.org",
        );
        assert_eq!(
            plain.links,
            ["geo:51.5074,-0.1278;u=35", "https://example.org"]
        );

        let html =
            from_html("<a href=\"geo:48.8566,2.3522\">Paris</a> <a href=\"geo:999,0\">Nowhere</a>");
        assert_eq!(html.links, ["geo:48.8566,2.3522"]);
    }

    /// Each `geo:` of a word was read to the word's end (and checked from there), and
    /// each link found read the rest of the line again for every scheme: a body of 1 MB
    /// took minutes, room after room, and froze the browser's tab.
    /// (The limits leave room for other builds on the machine.)
    #[test]
    fn plain_bodies_full_of_addresses_or_geo_are_read_in_one_pass() {
        let started = crate::time::Instant::now();
        let geo = Rich::plain(&"geo:;".repeat(200_000));
        assert!(geo.links.is_empty());
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "{:?}",
            started.elapsed()
        );

        let started = crate::time::Instant::now();
        let web = Rich::plain(&"http://a ".repeat(100_000));
        assert_eq!(web.links.len(), 100_000);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "{:?}",
            started.elapsed()
        );

        // After a long word of candidates, a real one is still found.
        let after = format!("{} geo:1,2", "geo:;".repeat(1000));
        assert_eq!(Rich::plain(&after).links, ["geo:1,2"]);
        // The end of a sentence is cut off once for all candidates of a word.
        let trailing = format!("geo:1,2{}", ";".repeat(10_000));
        assert_eq!(Rich::plain(&trailing).links, ["geo:1,2"]);
        // Longer than any real one: no link, in plain text, in HTML, or as a location.
        let long = format!("geo:1,2;x={}", "a".repeat(GEO_MAX));
        assert!(!safe_geo_uri(&long));
        assert!(Rich::plain(&long).links.is_empty());
    }

    #[test]
    fn custom_emoji_show_as_their_shortcodes_and_other_pictures_as_nothing() {
        let rich = from_html(
            "hi <img data-mx-emoticon src=\"mxc://example.org/blob\" alt=\":blobcat:\" \
             title=\":blobcat:\" height=\"32\" /> and <b><img data-mx-emoticon \
             src=\"mxc://example.org/b\" title=\"party\"></b> <img src=\"mxc://example.org/pic\" \
             alt=\"a photo\">done",
        );
        assert_eq!(texts(&rich), ["hi :blobcat: and :party: done"]);
        assert!(
            rich.lines[0]
                .segments
                .iter()
                .any(|s| s.text == ":party:" && s.format.bold)
        );
        // The address itself is never shown.
        assert!(!texts(&rich)[0].contains("mxc"));
    }

    #[test]
    fn a_custom_emoji_is_known_by_its_name_when_its_mark_was_cleaned_away() {
        // What the SDK leaves of one: no `data-mx-emoticon`.
        let rich = from_html(
            "hello <img src=\"mxc://e.org/x\" alt=\":ratwave:\" title=\":ratwave:\" height=\"32\"> there",
        );
        let text: String = rich.lines[0]
            .segments
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(text, "hello :ratwave: there");
        // An ordinary picture in a message is still not shown.
        for html in [
            "a <img src=\"mxc://e.org/x\" alt=\"a photo\"> b",
            "a <img src=\"mxc://e.org/x\" alt=\"::\"> b",
            "a <img src=\"mxc://e.org/x\" alt=\":two words:\"> b",
            "a <img src=\"mxc://e.org/x\"> b",
        ] {
            let rich = from_html(html);
            let text: String = rich.lines[0]
                .segments
                .iter()
                .map(|s| s.text.as_str())
                .collect();
            assert_eq!(text, "a b", "{html}");
        }
    }

    #[test]
    fn custom_emoji_keep_their_address_for_the_picture_but_never_show_it() {
        let rich = from_html(
            "a <img data-mx-emoticon src=\"mxc://example.org/blob\" alt=\":blob:\"> b \
             <img src=\"https://example.org/x.png\" alt=\":web:\"> \
             <img src=\"mxc://example.org/a&quot;b\" alt=\":quote:\"> \
             <code><img data-mx-emoticon src=\"mxc://example.org/inline\" alt=\":inline:\"></code> \
             <tt><img data-mx-emoticon src=\"mxc://example.org/tt\" alt=\":tt:\"></tt> \
             <pre><img src=\"mxc://example.org/code\" alt=\":code:\"></pre>",
        );
        // Only a plain `mxc://` address outside code counts; the others are names.
        assert_eq!(rich.emotes.len(), 1);
        assert_eq!(rich.emotes[0].url, "mxc://example.org/blob");
        assert!(!rich.emotes[0].picture);
        assert_eq!(
            texts(&rich),
            ["a :blob: b :web: :quote: :inline: :tt:", ":code:"]
        );
        let emotes: Vec<(&str, Option<usize>)> = rich
            .lines
            .iter()
            .flat_map(|line| &line.segments)
            .filter(|s| s.format.emote.is_some())
            .map(|s| (s.text.as_str(), s.format.emote))
            .collect();
        assert_eq!(emotes, [(":blob:", Some(0))]);
        let debug = format!("{rich:?}");
        assert!(!debug.contains("mxc"), "{debug}");
    }

    #[test]
    fn a_custom_emoji_picture_takes_two_cells_and_its_name_until_then() {
        let html =
            "hi <img data-mx-emoticon src=\"mxc://example.org/blob\" alt=\":blobcat:\"> there";
        let mut rich = from_html(html);
        let shown = |rich: &Rich, max: usize| -> Vec<String> {
            wrap(rich, max)
                .iter()
                .map(|r| r.segments.iter().map(|s| s.text.as_str()).collect())
                .collect()
        };
        // Not there yet: its name, as before.
        assert_eq!(shown(&rich, 40), ["hi :blobcat: there"]);
        assert!(
            wrap(&rich, 40)[0]
                .segments
                .iter()
                .all(|s| s.emote_box().is_none())
        );

        rich.emotes[0].picture = true;
        let rows = wrap(&rich, 40);
        assert_eq!(shown(&rich, 40), [format!("hi {EMOTE_BOX} there")]);
        let boxes: Vec<usize> = rows[0]
            .segments
            .iter()
            .filter_map(Segment::emote_box)
            .collect();
        assert_eq!(boxes, [0]);
        // The two cells are never split, and are not taken for space at a row's end.
        assert_eq!(
            shown(&rich, 5),
            [format!("hi {EMOTE_BOX}"), "there".to_owned()]
        );
        let narrow = wrap(&rich, 4);
        assert_eq!(shown(&rich, 4)[0], "hi");
        assert_eq!(narrow[1].segments[0].emote_box(), Some(0));
        for max in 1..20 {
            for row in wrap(&rich, max) {
                let total: usize = row.segments.iter().map(|s| width(&s.text)).sum();
                assert!(total <= max, "{max}: {row:?}");
            }
        }
        // Where not even two cells fit, the name is shown, cut like any word.
        assert!(shown(&rich, 1).concat().contains("blobcat"));
    }

    #[test]
    fn a_hostile_custom_emoji_name_is_cleaned_and_kept_short() {
        let rich = from_html(&format!(
            "<img data-mx-emoticon src=\"mxc://e.org/x\" alt=\"\u{1b}[31m{}\nevil\">",
            "a".repeat(500)
        ));
        let text = texts(&rich).concat();
        assert!(!text.contains('\u{1b}'), "{text:?}");
        assert!(!text.contains('\n'));
        assert!(
            text.starts_with(":[31maaa") && text.ends_with("…:"),
            "{text}"
        );
        assert!(width(&text) <= 34, "{text}");

        for html in [
            "<img data-mx-emoticon src=\"mxc://e.org/x\">",
            "<img data-mx-emoticon alt=\"::\" title=\"\u{200b}\">",
            "<img data-mx-emoticon alt=\"   \">",
        ] {
            assert_eq!(texts(&from_html(html)), [EMOTICON_PLACEHOLDER], "{html}");
        }
    }

    #[test]
    fn br_inside_pre_adds_newline_to_copied_code_block() {
        let rich = from_html("<pre><code>first<br>second<br/>third</code></pre>");
        assert_eq!(texts(&rich), ["first", "second", "third"]);
        assert_eq!(rich.code_blocks.len(), 1);
        assert_eq!(rich.code_blocks[0].text, "first\nsecond\nthird");

        // A trailing <br> before </pre> ends the block like a trailing '\n'.
        let trailing = from_html("<pre><code>alpha<br>beta<br></code></pre>");
        assert_eq!(trailing.code_blocks[0].text, "alpha\nbeta");
    }

    #[test]
    fn wrap_never_orphans_closing_punctuation_even_across_inline_formatting() {
        assert_eq!(
            rows("No, it is native in the homeserver now.", 38),
            ["No, it is native in the homeserver", "now."]
        );
        assert_eq!(
            rows(
                "Back-pagination also survives restarts, which is a big deal",
                38
            ),
            [
                "Back-pagination also survives",
                "restarts, which is a big deal",
            ]
        );
        // Inline formatting boundary right before closing punctuation (`<b>now</b>.`).
        assert_eq!(
            rows(
                "No, it is native in the homeserver <strong>now</strong>.",
                38
            ),
            ["No, it is native in the homeserver", "now."]
        );
    }

    #[test]
    fn wrap_overlong_grouped_word_plus_punct_falls_back_to_parts() {
        // Word fits exact row width (11) but word + `.` is 12 > 11.
        assert_eq!(
            rows("see abcdefghijk. x", 11),
            ["see", "abcdefghijk", ". x"]
        );
        assert_eq!(
            rows("see <strong>abcdefghijk</strong>. x", 11),
            ["see", "abcdefghijk", ". x"]
        );
        assert_eq!(rows("abcdefghijk. x", 11), ["abcdefghijk", ". x"]);
        assert_eq!(rows("abcdefghij?! x", 11), ["abcdefghij?", "! x"]);
        assert_eq!(
            rows("see abcdefghij?! x", 11),
            ["see", "abcdefghij?", "! x"]
        );
        // Bare overlong word (12 > 11): unchanged grapheme-split behaviour.
        assert_eq!(rows("see abcdefghijkl", 11), ["see abcdefg", "hijkl"]);
        assert_eq!(rows("abcdefghijkl", 11), ["abcdefghijk", "l"]);
    }

    #[test]
    fn table_wide_aligned_with_column_alignment_and_inline_formats() {
        let html = "<table>\
            <thead><tr>\
                <th align=\"left\">Name</th>\
                <th style=\"text-align: center\">Status</th>\
                <th align=\"right\">Count</th>\
            </tr></thead>\
            <tbody>\
                <tr><td><strong>Alice</strong></td><td style=\"text-align: center\"><code>ok</code></td><td align=\"right\">42</td></tr>\
                <tr><td><a href=\"https://example.org\">Bob</a></td><td style=\"text-align: center\"><em>wait</em></td><td align=\"right\">7</td></tr>\
            </tbody>\
        </table>";
        let rich = from_html(html);
        assert_eq!(rich.tables.len(), 1);
        assert_eq!(rich.links, ["https://example.org"]);
        assert_eq!(
            rows(html, 60),
            [
                "┌───────┬────────┬───────┐",
                "│ Name  │ Status │ Count │",
                "├───────┼────────┼───────┤",
                "│ Alice │   ok   │    42 │",
                "│ Bob   │  wait  │     7 │",
                "└───────┴────────┴───────┘",
            ]
        );
        // Inline styles and muted border chrome survive wrapping.
        let wrapped = wrap(&rich, 60);
        assert!(wrapped[0].segments.iter().all(|s| s.format.muted));
        assert!(
            wrapped[1]
                .segments
                .iter()
                .any(|s| s.text == "Name" && s.format.bold)
        );
        assert!(
            wrapped[3]
                .segments
                .iter()
                .any(|s| s.text == "Alice" && s.format.bold)
        );
        assert!(
            wrapped[3]
                .segments
                .iter()
                .any(|s| s.text == "ok" && s.format.code)
        );
        assert!(
            wrapped[4]
                .segments
                .iter()
                .any(|s| s.text == "Bob" && s.format.link == Some(0))
        );
        assert!(
            wrapped[4]
                .segments
                .iter()
                .any(|s| s.text == "wait" && s.format.italic)
        );
    }

    #[test]
    fn table_wraps_long_cells_and_separates_multiline_body_rows() {
        let html = "<table>\
            <tr><th>ID</th><th>Notes</th></tr>\
            <tr><td>1</td><td>A longer note that wraps neatly inside its column</td></tr>\
            <tr><td>2</td><td>Short</td></tr>\
        </table>";
        let out = rows(html, 28);
        assert_eq!(
            out,
            [
                "┌────┬─────────────────────┐",
                "│ ID │ Notes               │",
                "├────┼─────────────────────┤",
                "│ 1  │ A longer note that  │",
                "│    │ wraps neatly inside │",
                "│    │ its column          │",
                "├────┼─────────────────────┤",
                "│ 2  │ Short               │",
                "└────┴─────────────────────┘",
            ]
        );
        assert!(out.iter().all(|r| width(r) == 28));
    }

    #[test]
    fn table_falls_back_to_header_value_blocks_when_narrow() {
        let html = "<table>\
            <thead><tr><th>Server</th><th>Version</th><th>Memory</th><th>Notes</th></tr></thead>\
            <tbody>\
                <tr><td>Continuwuity</td><td>26.11</td><td>512 MB</td><td>Handles small rooms cleanly</td></tr>\
                <tr><td>Tuwunel</td><td>2.1.0</td><td>640 MB</td><td>Live homeserver</td></tr>\
            </tbody>\
        </table>";
        // Four wide columns need 13 + 24 = 37 cols; at 34 cols it flips to blocks.
        let out = rows(html, 34);
        assert_eq!(
            out,
            [
                "Server: Continuwuity",
                "Version: 26.11",
                "Memory: 512 MB",
                "Notes: Handles small rooms cleanly",
                "───",
                "Server: Tuwunel",
                "Version: 2.1.0",
                "Memory: 640 MB",
                "Notes: Live homeserver",
            ]
        );
        // Narrower still: wrapped values indent cleanly under their label.
        let tighter = rows(html, 24);
        assert!(tighter.iter().all(|r| width(r) <= 24), "{tighter:#?}");
        assert!(
            tighter.iter().any(|r| r.starts_with("  ")),
            "expected hanging indent on wrapped value: {tighter:#?}"
        );
    }

    #[test]
    fn table_ragged_rows_empty_cells_and_headerless_tables() {
        let ragged = "<table>\
            <tr><th>A</th><th>B</th><th>C</th></tr>\
            <tr><td>1</td></tr>\
            <tr><td>2</td><td></td><td>three</td><td>extra</td></tr>\
        </table>";
        assert_eq!(
            rows(ragged, 40),
            [
                "┌───┬───┬───────┬───────┐",
                "│ A │ B │ C     │       │",
                "├───┼───┼───────┼───────┤",
                "│ 1 │   │       │       │",
                "│ 2 │   │ three │ extra │",
                "└───┴───┴───────┴───────┘",
            ]
        );
        // Narrow fallback on ragged + empty cells: empty values show "B:", extra col without header shows bare value.
        let ragged_wide = "<table>\
            <tr><th>Alpha</th><th>Beta</th><th>Gamma</th></tr>\
            <tr><td>first value</td></tr>\
            <tr><td>second</td><td></td><td>third value</td><td>fourth value</td></tr>\
        </table>";
        assert_eq!(
            rows(ragged_wide, 20),
            [
                "Alpha: first value",
                "Beta:",
                "Gamma:",
                "───",
                "Alpha: second",
                "Beta:",
                "Gamma: third value",
                "fourth value",
            ]
        );
        // Headerless table (all `<td>`): no header divider in grid, bare values in narrow fallback.
        let headerless = "<table>\
            <tr><td>alpha beta</td><td>gamma delta</td><td>epsilon zeta</td></tr>\
            <tr><td>one two</td><td>three four</td><td>five six</td></tr>\
        </table>";
        assert!(
            !rows(headerless, 60).iter().any(|r| r.starts_with('├')),
            "headerless 1-line table should have no divider"
        );
        assert_eq!(
            rows(headerless, 18),
            [
                "alpha beta",
                "gamma delta",
                "epsilon zeta",
                "───",
                "one two",
                "three four",
                "five six",
            ]
        );
    }

    #[test]
    fn table_wide_cjk_emoji_and_custom_emote_widths_stay_aligned() {
        let html = "<table>\
            <tr><th>言語</th><th>状態</th><th>絵文字</th></tr>\
            <tr><td>日本語</td><td>確認済</td><td>🦀</td></tr>\
            <tr><td>Rust</td><td>OK</td><td><img data-mx-emoticon src=\"mxc://example.org/blob\" alt=\":blobcat:\"></td></tr>\
        </table>";
        let mut rich = from_html(html);
        // Before custom emote picture loads: `:blobcat:` (width 9).
        let text_rows = rows(html, 50);
        let expected_w = width(&text_rows[0]);
        assert!(
            text_rows.iter().all(|r| width(r) == expected_w),
            "borders misaligned before picture:\n{}",
            text_rows.join("\n")
        );
        // After custom emote picture loads: 2-cell EMOTE_BOX keeps every row aligned.
        rich.emotes[0].picture = true;
        let pic_rows = wrap(&rich, 50);
        let pic_w: usize = pic_rows[0].segments.iter().map(|s| width(&s.text)).sum();
        for r in &pic_rows {
            let rw: usize = r.segments.iter().map(|s| width(&s.text)).sum();
            assert_eq!(rw, pic_w, "borders misaligned with picture: {r:?}");
        }
        assert!(
            pic_rows
                .iter()
                .flat_map(|r| &r.segments)
                .any(|s| s.emote_box() == Some(0))
        );
        // Sweep widths 1..60: never panics and never exceeds max (except single wide char at max=1).
        for max in 1..60 {
            for row in wrap(&rich, max) {
                let total =
                    width(&row.prefix) + row.segments.iter().map(|s| width(&s.text)).sum::<usize>();
                assert!(total <= max.max(2), "max={max}: {row:?}");
            }
        }
    }

    #[test]
    fn table_hostile_huge_bounds_and_malformed_html() {
        // Too many columns + links inside dropped columns must not leak into `rich.links`.
        let many_cols = format!(
            "<table><tr>{}</tr><tr>{}</tr></table>",
            (0..50)
                .map(|i| format!("<th>H{i}</th>"))
                .collect::<String>(),
            (0..50)
                .map(|i| format!("<td><a href=\"https://example.org/{i}\">v{i}</a></td>"))
                .collect::<String>(),
        );
        let rich_cols = from_html(&many_cols);
        assert_eq!(rich_cols.tables[0].rows[0].cells.len(), MAX_TABLE_COLS);
        assert_eq!(rich_cols.tables[0].dropped_cols, 50 - MAX_TABLE_COLS);
        assert_eq!(rich_cols.links.len(), MAX_TABLE_COLS);
        let rendered_cols = wrap(&rich_cols, 60)
            .iter()
            .map(|r| {
                r.segments
                    .iter()
                    .map(|s| s.text.as_str())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();
        assert!(
            rendered_cols
                .last()
                .is_some_and(|line| line.contains("18 more columns omitted")),
            "{rendered_cols:?}"
        );

        // Too many rows + emotes in dropped rows must not leak into `rich.emotes`.
        let many_rows = format!(
            "<table><tr><th>K</th></tr>{}</table>",
            (0..MAX_TABLE_ROWS + 25)
                .map(|i| format!(
                    "<tr><td>r{i} <img data-mx-emoticon src=\"mxc://e.org/{i}\" alt=\":e{i}:\"></td></tr>"
                ))
                .collect::<String>(),
        );
        let rich_rows = from_html(&many_rows);
        assert_eq!(rich_rows.tables[0].rows.len(), MAX_TABLE_ROWS);
        assert_eq!(rich_rows.tables[0].dropped_rows, 26);
        assert_eq!(rich_rows.emotes.len(), MAX_TABLE_ROWS - 1);

        // Oversized cell text (UTF-8 multi-byte boundary) and too many `<br>` lines.
        let huge_cell = format!(
            "<table><tr><td>{}</td><td>{}</td></tr></table>",
            "日".repeat(MAX_TABLE_CELL_BYTES),
            "x<br>".repeat(MAX_TABLE_CELL_LINES + 20),
        );
        let rich_cell = from_html(&huge_cell);
        let cell0_bytes: usize = rich_cell.tables[0].rows[0].cells[0]
            .lines
            .iter()
            .flatten()
            .map(|s| s.text.len())
            .sum();
        assert!(cell0_bytes <= MAX_TABLE_CELL_BYTES + "…".len());
        assert!(
            rich_cell.tables[0].rows[0].cells[0].lines[0]
                .last()
                .is_some_and(|s| s.text.ends_with('…'))
        );
        assert_eq!(
            rich_cell.tables[0].rows[0].cells[1].lines.len(),
            MAX_TABLE_CELL_LINES
        );

        // Total rows capped across multiple tables in one message.
        let table_200 = format!(
            "<table>{}</table>",
            "<tr><td>x</td></tr>".repeat(MAX_TABLE_ROWS)
        );
        let multi = format!("{table_200}{table_200}{table_200}");
        let rich_multi = from_html(&multi);
        let kept_total: usize = rich_multi.tables.iter().map(|t| t.rows.len()).sum();
        assert_eq!(kept_total, MAX_MESSAGE_TABLE_ROWS);

        // Malformed / unclosed / nested / quoted tables never panic and don't bleed styles.
        let tricky = "<blockquote><table><caption>Title</caption>\
            <tr><td><b>unclosed</p><td>plain<br>line2\
            <tr><td><table><tr><td>nested1</td><td>nested2</td></tr></table></td></tr>\
        </table></blockquote>";
        let rich_tricky = from_html(tricky);
        let out = wrap(&rich_tricky, 40);
        assert!(out.iter().all(|r| r.prefix == "┃ "));
        // Unclosed `<b>` in cell 0 must not bleed into cell 1 ("plain") or row 1.
        let plain_seg = rich_tricky.tables[0].rows[0].cells[1].lines[0]
            .iter()
            .find(|s| s.text.contains("plain"))
            .unwrap();
        assert!(!plain_seg.format.bold);
        let row1_seg = rich_tricky.tables[0].rows[1].cells[0].lines[0]
            .iter()
            .find(|s| s.text.contains("nested1"))
            .unwrap();
        assert!(!row1_seg.format.bold);

        // Empty table produces a harmless empty message without panicking.
        assert_eq!(texts(&from_html("<table></table>")), [""]);
    }

    #[test]
    fn table_debug_output_never_leaks_cell_text() {
        let rich = from_html(
            "<table><tr><th>SecretHeader</th></tr><tr><td>TopSecretValue</td></tr></table>",
        );
        let table_dbg = format!("{:?}", rich.tables[0]);
        assert!(!table_dbg.contains("SecretHeader"), "{table_dbg}");
        assert!(!table_dbg.contains("TopSecretValue"), "{table_dbg}");
        assert!(table_dbg.contains("rows: 2"), "{table_dbg}");
    }

    #[test]
    fn table_dropped_cells_stray_markup_and_caption_do_not_leak_formats() {
        // Unclosed spoiler and bold in column 33 must not leak into the next row.
        let mut row0 = String::from("<tr>");
        for i in 0..MAX_TABLE_COLS {
            row0.push_str(&format!("<td>c{i}</td>"));
        }
        row0.push_str("<td><span data-mx-spoiler><b><font color=\"#ff0000\">dropped</td></tr>");
        let html = format!("<table>{row0}<tr><td>plain</td></tr></table>");
        let rich = from_html(&html);
        let seg = &rich.tables[0].rows[1].cells[0].lines[0][0];
        assert_eq!(seg.text, "plain");
        assert!(
            !seg.format.spoiler && !seg.format.bold && seg.format.color.is_none(),
            "{:?}",
            seg.format
        );

        // Unclosed spoiler and bold in a dropped row must not leak into a later table.
        let mut rows = String::new();
        for i in 0..MAX_TABLE_ROWS {
            rows.push_str(&format!("<tr><td>r{i}</td></tr>"));
        }
        rows.push_str("<tr><td><span data-mx-spoiler><b>dropped row</td></tr>");
        let after_dropped_row =
            format!("<table>{rows}</table><table><tr><td>after</td></tr></table>");
        let rich_after = from_html(&after_dropped_row);
        let seg_after = &rich_after.tables[1].rows[0].cells[0].lines[0][0];
        assert_eq!(seg_after.text, "after");
        assert!(!seg_after.format.spoiler && !seg_after.format.bold);

        // Stray markup inside `<tr>` before `<td>` must not leak into kept cells.
        let stray =
            from_html("<table><tr><b><span data-mx-spoiler><td>x</td><td>y</td></tr></table>");
        for cell in &stray.tables[0].rows[0].cells {
            let seg = &cell.lines[0][0];
            assert!(!seg.format.bold && !seg.format.spoiler, "{:?}", seg.format);
        }

        // Unclosed `<b>` inside `<caption>` must not bold cells.
        let cap = from_html("<table><caption><b>Caption</caption><tr><td>plain</td></tr></table>");
        let cap_seg = &cap.tables[0].rows[0].cells[0].lines[0][0];
        assert_eq!(cap_seg.text, "plain");
        assert!(!cap_seg.format.bold);
    }

    fn wrapped_texts(rich: &Rich, max: usize) -> Vec<String> {
        wrap(rich, max)
            .into_iter()
            .map(|r| {
                let mut s = r.prefix;
                for seg in r.segments {
                    s.push_str(&seg.text);
                }
                s
            })
            .collect()
    }

    #[test]
    fn unclosed_outer_and_nested_tables_preserve_following_text() {
        // Non-whitespace text after an unclosed outer `<table>`.
        let r1 = from_html("<table><tr><td>a</td></tr> Thanks!");
        let t1 = wrapped_texts(&r1, 40);
        assert!(t1.iter().any(|l| l.contains('a')), "{t1:?}");
        assert!(t1.last().is_some_and(|l| l.contains("Thanks!")), "{t1:?}");

        // Block element after an unclosed outer `<table>` (even without `</tr>`).
        let r2 = from_html("<table><tr><td>a</td><p>After paragraph</p>");
        let t2 = wrapped_texts(&r2, 40);
        assert!(t2.iter().any(|l| l.contains('a')), "{t2:?}");
        assert!(
            t2.last().is_some_and(|l| l.contains("After paragraph")),
            "{t2:?}"
        );

        // Unclosed nested `<table>` inside a cell: outer `</td>`, `</tr>`, `</table>` and
        // trailing text still recover cleanly.
        let r3 = from_html(
            "<table><tr><td><table><tr><td>x</td></tr></td><td>y</td></tr></table> After",
        );
        let t3 = wrapped_texts(&r3, 40);
        assert!(
            t3.iter().any(|l| l.contains('x') && l.contains('y')),
            "{t3:?}"
        );
        assert!(t3.last().is_some_and(|l| l.contains("After")), "{t3:?}");
    }

    #[test]
    fn table_colspan_aligns_following_cells_and_rowspan_is_safe() {
        let html = "<table>\
            <tr><th>Service</th><th>Memory</th><th>Version</th></tr>\
            <tr><td colspan=\"2\">wide</td><td>26.11</td></tr>\
        </table>";
        let rich = from_html(html);
        assert_eq!(rich.tables[0].rows[1].cells.len(), 3);
        assert!(rich.tables[0].rows[1].cells[1].lines.is_empty());
        // Narrow fallback pairs "26.11" with "Version", not "Memory".
        let narrow = wrapped_texts(&rich, 20);
        assert!(narrow.iter().any(|l| l == "Version: 26.11"), "{narrow:?}");
        assert!(
            !narrow.iter().any(|l| l.contains("Memory: 26.11")),
            "{narrow:?}"
        );

        // Huge colspan is bounded to MAX_TABLE_COLS; huge rowspan does not panic or blow up.
        let hostile = from_html(
            "<table><tr><td colspan=\"999999\" rowspan=\"999999\">hi</td><td>extra</td></tr></table>",
        );
        assert_eq!(hostile.tables[0].rows[0].cells.len(), MAX_TABLE_COLS);
        assert!(hostile.tables[0].dropped_cols >= 1);
        let _ = wrapped_texts(&hostile, 40);
    }

    #[test]
    fn table_width_sweep_sanitization_alignment_two_tables_and_exact_byte_boundary() {
        let unquoted_inputs = [
            "<table><tr><th>Name</th><th align=\"right\">Count</th><th align=\"center\">Tag</th></tr>\
             <tr><td>alpha</td><td align=\"right\">12</td><td align=\"center\">ok</td></tr>\
             <tr><td>日本語</td><td align=\"right\">🚀</td><td align=\"center\">中</td></tr></table>",
            "<table><tr><th>H1</th><th>H2</th></tr><tr><td></td><td>only-second</td></tr>\
             <tr><td>ragged-one</td></tr></table>",
            "<table><tr><td colspan=\"2\">spanning</td><td>tail</td></tr></table>",
            "<table><tr><th>Only header</th></tr></table>",
        ];
        // Widths 2..=80: every rendered row of every unquoted table fits within max_width.
        for html in unquoted_inputs {
            let rich = from_html(html);
            for max_w in 2..=80 {
                for row in wrap(&rich, max_w) {
                    let row_w = width(&row.prefix)
                        + row.segments.iter().map(|s| width(&s.text)).sum::<usize>();
                    assert!(
                        row_w <= max_w,
                        "overflow at width {max_w}: row_w={row_w} prefix={:?} segs={:?}",
                        row.prefix,
                        row.segments.iter().map(|s| &s.text).collect::<Vec<_>>()
                    );
                }
            }
            // Width 1 never panics; like plain wrapping, a single 2-cell grapheme may occupy 2 cells.
            for row in wrap(&rich, 1) {
                let row_w =
                    width(&row.prefix) + row.segments.iter().map(|s| width(&s.text)).sum::<usize>();
                assert!(row_w <= 2, "width 1 overflow: {row_w}");
            }
        }
        // Quoted table (`┃ ` prefix of width 2): fits within max_w once room >= 2 (max_w >= 4),
        // and never panics at widths 1..=3.
        let quoted = from_html(
            "<blockquote><table><tr><th>Q</th><th>Val</th></tr>\
             <tr><td>a</td><td>long words wrapping inside cell</td></tr></table></blockquote>",
        );
        for max_w in 4..=80 {
            for row in wrap(&quoted, max_w) {
                let row_w =
                    width(&row.prefix) + row.segments.iter().map(|s| width(&s.text)).sum::<usize>();
                assert!(row_w <= max_w, "quoted overflow at {max_w}: {row_w}");
            }
        }
        for max_w in 1..=3 {
            let _ = wrap(&quoted, max_w);
        }

        // Control, bidi, and tab payloads inside cells are sanitised.
        let hostile =
            from_html("<table><tr><td>esc\u{1b}[31m\u{7}bidi\u{202e}a\tb</td></tr></table>");
        let cell_text: String = hostile.tables[0].rows[0].cells[0].lines[0]
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert!(!cell_text.contains('\u{1b}'), "{cell_text:?}");
        assert!(!cell_text.contains('\u{7}'), "{cell_text:?}");
        assert!(!cell_text.contains('\u{202e}'), "{cell_text:?}");
        assert!(!cell_text.contains('\t'), "{cell_text:?}");

        // Right and center alignment with wide characters pad by display width.
        let wide_align = from_html(
            "<table>\
             <tr><th>12345678</th><th>12345678</th></tr>\
             <tr><td align=\"right\">日本</td><td align=\"center\">日本</td></tr>\
             </table>",
        );
        let aligned_rows = wrapped_texts(&wide_align, 40);
        let data_line = aligned_rows
            .iter()
            .find(|l| l.contains("日本"))
            .expect("data row");
        // "日本" has display width 4 inside an 8-cell column: right => 4 leading spaces,
        // center => 2 leading + 2 trailing spaces.
        assert!(
            data_line.contains("│     日本 │   日本   │"),
            "{data_line:?}"
        );

        // Two tables with text before, between, and after keep their exact order.
        let two = from_html(
            "<p>Before</p><table><tr><td>T1</td></tr></table>\
             <p>Between</p><table><tr><td>T2</td></tr></table><p>After</p>",
        );
        let lines = wrapped_texts(&two, 40);
        let pos_before = lines.iter().position(|l| l == "Before").unwrap();
        let pos_t1 = lines.iter().position(|l| l.contains("T1")).unwrap();
        let pos_between = lines.iter().position(|l| l == "Between").unwrap();
        let pos_t2 = lines.iter().position(|l| l.contains("T2")).unwrap();
        let pos_after = lines.iter().position(|l| l == "After").unwrap();
        assert!(
            pos_before < pos_t1
                && pos_t1 < pos_between
                && pos_between < pos_t2
                && pos_t2 < pos_after,
            "{lines:?}"
        );

        // Exact 4096-byte cell has no ellipsis; 4097-byte cell is cut with "…".
        let exact = format!(
            "<table><tr><td>{}</td><td>{}</td></tr></table>",
            "a".repeat(MAX_TABLE_CELL_BYTES),
            "b".repeat(MAX_TABLE_CELL_BYTES + 1),
        );
        let rich_exact = from_html(&exact);
        let c0: String = rich_exact.tables[0].rows[0].cells[0].lines[0]
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        let c1: String = rich_exact.tables[0].rows[0].cells[1].lines[0]
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(c0.len(), MAX_TABLE_CELL_BYTES);
        assert!(!c0.ends_with('…'));
        assert!(c1.ends_with('…'));
        assert_eq!(c1.len(), MAX_TABLE_CELL_BYTES + "…".len());
    }

    #[test]
    fn rich_limits_fall_back_to_plain_body() {
        let base = RichLimits {
            max_input_bytes: 256,
            max_segments: 32,
            max_links: 8,
            max_emotes: 8,
            max_format_depth: 16,
            max_lines: 16,
        };
        let fallback = "plain fallback";

        // Empty HTML falls back to plain body in Rich::of_with_limits.
        assert_eq!(
            texts(&Rich::of_with_limits(Some(""), fallback, base)),
            [fallback]
        );
        assert_eq!(texts(&Rich::of(Some(""), fallback)), [fallback]);

        // Input bytes limit.
        let input_cap = RichLimits {
            max_input_bytes: 12,
            ..base
        };
        assert_eq!(
            texts(&Rich::of_with_limits(
                Some("<p>hello world</p>"),
                fallback,
                input_cap
            )),
            [fallback]
        );

        // Segments limit (including table cell segments).
        let seg_cap = RichLimits {
            max_segments: 3,
            ..base
        };
        assert_eq!(
            from_html_checked("<b>a</b><i>b</i><u>c</u><s>d</s>", seg_cap),
            None
        );
        assert_eq!(
            texts(&Rich::of_with_limits(
                Some("<b>a</b><i>b</i><u>c</u><s>d</s>"),
                fallback,
                seg_cap
            )),
            [fallback]
        );
        assert_eq!(
            from_html_checked(
                "<table><tr><td>a</td><td>b</td><td>c</td><td>d</td></tr></table>",
                seg_cap
            ),
            None
        );

        // Links limit.
        let link_cap = RichLimits {
            max_links: 2,
            ..base
        };
        let links_html = r#"<a href="https://example.org/1">1</a> <a href="https://example.org/2">2</a> <a href="https://example.org/3">3</a>"#;
        assert_eq!(from_html_checked(links_html, link_cap), None);
        assert_eq!(
            texts(&Rich::of_with_limits(Some(links_html), fallback, link_cap)),
            [fallback]
        );

        // Emotes limit.
        let emote_cap = RichLimits {
            max_emotes: 1,
            ..base
        };
        let emotes_html = r#"<img data-mx-emoticon src="mxc://example.org/a" alt=":a:"><img data-mx-emoticon src="mxc://example.org/b" alt=":b:">"#;
        assert_eq!(from_html_checked(emotes_html, emote_cap), None);
        assert_eq!(
            texts(&Rich::of_with_limits(
                Some(emotes_html),
                fallback,
                emote_cap
            )),
            [fallback]
        );

        // Format depth limit.
        let depth_cap = RichLimits {
            max_format_depth: 3,
            ..base
        };
        assert_eq!(
            from_html_checked("<b><i><u><s>x</s></u></i></b>", depth_cap),
            None
        );
        assert_eq!(
            texts(&Rich::of_with_limits(
                Some("<b><i><u><s>x</s></u></i></b>"),
                fallback,
                depth_cap
            )),
            [fallback]
        );

        // Lines limit.
        let line_cap = RichLimits {
            max_lines: 2,
            ..base
        };
        assert_eq!(from_html_checked("a<br>b<br>c", line_cap), None);
        assert_eq!(
            texts(&Rich::of_with_limits(
                Some("a<br>b<br>c"),
                fallback,
                line_cap
            )),
            [fallback]
        );

        // Within limits parses formatted text normally.
        let ok = Rich::of_with_limits(Some("<p><b>hi</b></p>"), fallback, base);
        assert_eq!(texts(&ok), ["hi"]);
        assert!(ok.lines[0].segments[0].format.bold);
    }
}
