//! A table laid out for a given width: how wide each column gets, its lines and borders. Where there
//! is no room for columns it becomes a list, each value behind the name of its column.

use super::table::{CellAlign, Table, TableCell, TableRow};
use super::wrap::{WrappedRow, segments_display_width, segments_metrics, wrap_segments};
use super::{Emote, Format, RichLine, Segment, push_segment};

/// Minimum content width per text column before falling back to `"Header: value"` blocks.
/// Columns whose natural content is narrower keep their natural width.
const MIN_TABLE_COL_WIDTH: usize = 6;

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

pub(super) fn wrap_table_into(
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

#[cfg(test)]
mod tests;
