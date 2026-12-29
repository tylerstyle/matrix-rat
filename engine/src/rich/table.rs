//! Tables: what one is made of, how much of it is kept, and how its rows and cells are collected
//! while the [`Builder`] reads the HTML. What is more than the limits is left out and counted.
//!
//! How wide the columns get, which only the width of the screen decides, is in `table_layout.rs`.

use super::builder::{Builder, collapse_ws, push_counted_segment};
use super::tags::attribute;
use super::{Format, RichLine, Segment};

/// Hostile-input bounds for HTML tables.
pub const MAX_TABLE_COLS: usize = 32;

pub const MAX_TABLE_ROWS: usize = 200;

pub const MAX_TABLE_CELL_BYTES: usize = 4096;

pub const MAX_TABLE_CELL_LINES: usize = 32;

/// Cap on total table rows across all tables in a single message.
pub const MAX_MESSAGE_TABLE_ROWS: usize = 400;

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

/// A parsed HTML `<table>`, laid out at [`super::wrap()`] time for the width at hand.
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

pub(super) fn parse_cell_align(attributes: &str) -> CellAlign {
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

/// Parses a bounded HTML `colspan` attribute (`1..=MAX_TABLE_COLS`). Invalid, zero,
/// or missing values default to `1`. (`rowspan` is intentionally not laid out in
/// terminal tables; cells with `rowspan` render safely in their own row.)
pub(super) fn parse_colspan(attributes: &str) -> usize {
    attribute(attributes, "colspan")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n >= 1)
        .map_or(1, |n| n.min(MAX_TABLE_COLS))
}

pub(super) struct CellBuilder {
    lines: Vec<Vec<Segment>>,
    header: bool,
    align: CellAlign,
    /// Number of empty filler cells appended after this cell for `colspan > 1`.
    pad_empty: usize,
    bytes: usize,
    truncated: bool,
    pub(super) pre: bool,
    pub(super) format_depth: usize,
}

impl CellBuilder {
    pub(super) fn new(
        header: bool,
        align: CellAlign,
        pad_empty: usize,
        format_depth: usize,
    ) -> Self {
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

    pub(super) fn current_line_is_empty(&self) -> bool {
        self.lines.last().is_none_or(Vec::is_empty)
    }

    fn current_line_ends_with_space(&self) -> bool {
        self.lines
            .last()
            .and_then(|line| line.last())
            .is_some_and(|s| s.text.ends_with(' '))
    }

    pub(super) fn push_piece(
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

    pub(super) fn push_text(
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

    pub(super) fn hard_break(
        &mut self,
        segments: &mut usize,
        max_segments: usize,
        exceeded: &mut bool,
    ) {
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

    pub(super) fn block_break(
        &mut self,
        segments: &mut usize,
        max_segments: usize,
        exceeded: &mut bool,
    ) {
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

pub(super) struct TableBuilder {
    pub(super) prefix: String,
    pub(super) hanging: String,
    pub(super) table: Table,
    /// Depth of nested `<table>` tags inside the outer table's cells.
    pub(super) nested_depth: usize,
    pub(super) in_thead: bool,
    pub(super) row: Option<TableRow>,
    pub(super) row_dropped: bool,
    pub(super) row_cols: usize,
    pub(super) cell: Option<CellBuilder>,
    pub(super) cell_dropped: bool,
    pub(super) format_depth: usize,
}

impl Builder {
    /// True while parsing table content that will be dropped (row/column/cell cap or
    /// stray markup inside `<tr>` outside any cell), so dropped content never inflates
    /// `rich.links` or `rich.emotes`.
    pub(super) fn dropping_table_content(&self) -> bool {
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

    pub(super) fn finish_table_cell(&mut self) {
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

    pub(super) fn finish_table_row(&mut self) {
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

    pub(super) fn start_table_row(&mut self) {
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

    pub(super) fn finish_table(&mut self) {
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
}

#[cfg(test)]
mod tests;
