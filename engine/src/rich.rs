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
mod tests;
