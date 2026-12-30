//! From HTML to a [`Rich`]: [`from_html_checked`] goes through the tags and texts once, and the
//! [`Builder`] keeps what is open just then (formats, quotes, lists, a block of code, a table) and
//! what it has made so far. What each tag does is in `Builder::open_tag` and `Builder::close_tag`,
//! where a blank line belongs between two blocks in [`Ended`].
//!
//! The rows and cells of a table are in `table.rs`, taking the HTML apart in `tags.rs`.

use super::plain::safe_geo_uri;
use super::table::{
    CellBuilder, MAX_TABLE_COLS, Table, TableBuilder, parse_cell_align, parse_colspan,
};
use super::tags::{
    Token, attribute, decode_entities, emoticon_label, is_emoticon, language, parse_color, tokenize,
};
use super::{CodeBlock, Emote, Format, Rich, RichLimits, RichLine, Segment, links, push_segment};
use crate::text::{is_blank, sanitize, unsafe_char, width};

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

/// Collapses runs of whitespace to single spaces, dropping leading whitespace when at
/// the start of a line or right after an existing trailing space.
pub(super) fn collapse_ws(text: &str, at_line_start: bool, ends_with_space: bool) -> String {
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

pub(super) fn push_counted_segment(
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

pub(super) struct Builder {
    pub(super) rich: Rich,
    current: RichLine,
    /// Whether `current` has been started (it may still be empty).
    open: bool,
    pub(super) formats: Vec<(String, Format)>,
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
    pub(super) table: Option<TableBuilder>,
    /// Total table rows kept so far across all tables in this message.
    pub(super) table_rows_total: usize,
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
    pub(super) lazy_end: bool,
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

    pub(super) fn push_line(&mut self, line: RichLine) {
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
    pub(super) fn put_gap(&mut self) {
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
    pub(super) fn block_break(&mut self) {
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

#[cfg(test)]
mod tests;
