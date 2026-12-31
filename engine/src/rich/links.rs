//! A link whose text names one address and which leads to another: the text says
//! `https://bank.example`, a click opens something else. Such a link gets the place it really leads
//! to in muted text behind it. So does a web address that hides its host behind a name before an
//! `@`, whatever the text says.
//!
//! This runs at the end of taking a message apart, over its lines and tables
//! ([`annotate_mismatched`]). The text and the target of a link are read apart, and then compared.
//!
//! | File | Holds |
//! |---|---|
//! | `links/target.rs` | where a link leads, whether that is what its text says, and the note |
//! | `links/claimed.rs` | the addresses that the text of a link names |
//! | `links/address.rs` | a host or a mail address that is written without a scheme |
//! | `links/tld.rs` | the endings by which a bare host is told from a file name or the end of a sentence |
//!
//! In here: which pieces of a message belong to a link, and where the note goes. In a table's cell
//! the text makes room for it, and where there is none to make, the link is no link any more.

mod address;
mod claimed;
mod target;
mod tld;

use super::{Format, MAX_TABLE_CELL_BYTES, Rich, Segment};
use claimed::extract_claimed;
use target::LinkTarget;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum LinkPos {
    Line {
        line: usize,
        seg: usize,
    },
    TableCell {
        table: usize,
        row: usize,
        cell: usize,
        line: usize,
        seg: usize,
    },
}

impl LinkPos {
    fn same_line(self, other: Self) -> bool {
        match (self, other) {
            (Self::Line { line: a, .. }, Self::Line { line: b, .. }) => a == b,
            (
                Self::TableCell {
                    table: t1,
                    row: r1,
                    cell: c1,
                    line: l1,
                    ..
                },
                Self::TableCell {
                    table: t2,
                    row: r2,
                    cell: c2,
                    line: l2,
                    ..
                },
            ) => (t1, r1, c1, l1) == (t2, r2, c2, l2),
            _ => false,
        }
    }
}

struct LinkLine {
    /// Combined visible text of this link on this line.
    text: String,
    /// True if any segment of this link on this line sits inside a spoiler.
    spoiler: bool,
    /// Position of the last segment belonging to this link on this line.
    last: LinkPos,
}

#[derive(Default)]
struct LinkUse {
    /// Lines touched by this link, in document order.
    lines: Vec<LinkLine>,
}

/// Appends the real destination in muted text after any link whose visible text names a
/// different address or host, or whose HTTP(S) `href` carries embedded userinfo.
pub(super) fn annotate_mismatched(
    rich: &mut Rich,
    segments: &mut usize,
    max_segments: usize,
    exceeded: &mut bool,
) {
    if rich.links.is_empty() || *exceeded {
        return;
    }
    let mut uses: Vec<LinkUse> = (0..rich.links.len()).map(|_| LinkUse::default()).collect();
    for (line_idx, line) in rich.lines.iter().enumerate() {
        collect_line_uses(&line.segments, &mut uses, |seg| LinkPos::Line {
            line: line_idx,
            seg,
        });
    }
    for (table_idx, table) in rich.tables.iter().enumerate() {
        for (row_idx, row) in table.rows.iter().enumerate() {
            for (cell_idx, cell) in row.cells.iter().enumerate() {
                for (line_idx, line) in cell.lines.iter().enumerate() {
                    collect_line_uses(line, &mut uses, |seg| LinkPos::TableCell {
                        table: table_idx,
                        row: row_idx,
                        cell: cell_idx,
                        line: line_idx,
                        seg,
                    });
                }
            }
        }
    }

    let mut insertions: Vec<(LinkPos, usize, String, bool)> = Vec::new();
    for (link_idx, (href, usage)) in rich.links.iter().zip(uses.iter()).enumerate() {
        if usage.lines.is_empty() {
            continue;
        }
        let target = LinkTarget::parse(href);
        let chosen = usage.lines.iter().find_map(|entry| {
            let claimed = extract_claimed(&entry.text);
            let mismatch = claimed.into_iter().find(|item| !target.matches(item))?;
            Some((entry, target.mismatch_label(Some(&mismatch))))
        });
        let chosen = chosen.or_else(|| {
            target.always_annotate().then(|| {
                let first = usage
                    .lines
                    .iter()
                    .find(|entry| !entry.text.trim().is_empty())
                    .unwrap_or(&usage.lines[0]);
                (first, target.mismatch_label(None))
            })
        });
        if let Some((entry, label)) = chosen {
            insertions.push((entry.last, link_idx, label, entry.spoiler));
        }
    }

    if insertions.is_empty() {
        return;
    }
    // Insert from highest segment index downward so earlier indices on the same line stay valid.
    insertions.sort_by_key(|item| std::cmp::Reverse(item.0));

    for (pos, link_idx, label, spoiler) in insertions {
        let format = Format {
            muted: true,
            spoiler,
            ..Format::default()
        };
        match pos {
            LinkPos::Line { line, seg } => {
                if *segments >= max_segments {
                    *exceeded = true;
                    return;
                }
                let line_segs = &mut rich.lines[line].segments;
                let note = format_note(&line_segs[seg].text, &label);
                line_segs.insert(seg + 1, Segment { text: note, format });
                *segments += 1;
            }
            LinkPos::TableCell {
                table,
                row,
                cell,
                line,
                seg,
            } => {
                let cell = &mut rich.tables[table].rows[row].cells[cell];
                let cell_bytes: usize = cell
                    .lines
                    .iter()
                    .flatten()
                    .map(|segment| segment.text.len())
                    .sum();
                let note = format_note(&cell.lines[line][seg].text, &label);
                if cell_bytes + note.len() <= MAX_TABLE_CELL_BYTES {
                    if *segments >= max_segments {
                        *exceeded = true;
                        return;
                    }
                    cell.lines[line].insert(seg + 1, Segment { text: note, format });
                    *segments += 1;
                } else {
                    let ellipsis = "…";
                    let next_is_ellipsis = cell.lines[line]
                        .get(seg + 1)
                        .is_some_and(|segment| segment.text == ellipsis);
                    let plain_note = format!(" ({label})");
                    let extra = if next_is_ellipsis { 0 } else { ellipsis.len() };
                    let need = (cell_bytes + plain_note.len() + extra)
                        .saturating_sub(MAX_TABLE_CELL_BYTES);
                    let seg_len = cell.lines[line][seg].text.len();
                    if seg_len > need {
                        if *segments >= max_segments {
                            *exceeded = true;
                            return;
                        }
                        let keep = cell.lines[line][seg]
                            .text
                            .floor_char_boundary(seg_len - need);
                        cell.lines[line][seg].text.truncate(keep);
                        if next_is_ellipsis {
                            cell.lines[line].insert(
                                seg + 2,
                                Segment {
                                    text: plain_note,
                                    format,
                                },
                            );
                        } else {
                            cell.lines[line][seg].text.push_str(ellipsis);
                            cell.lines[line].insert(
                                seg + 1,
                                Segment {
                                    text: plain_note,
                                    format,
                                },
                            );
                        }
                        *segments += 1;
                    } else {
                        // Cell is packed with earlier text so no room remains for the note:
                        // disarm the mismatched link instead of exceeding the cell byte cap.
                        for cell_line in &mut cell.lines {
                            for segment in cell_line {
                                if segment.format.link == Some(link_idx) {
                                    segment.format.link = None;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn collect_line_uses(line: &[Segment], uses: &mut [LinkUse], make_pos: impl Fn(usize) -> LinkPos) {
    let mut prev_link: Option<usize> = None;
    for (seg_idx, segment) in line.iter().enumerate() {
        if let Some(link_idx) = segment.format.link
            && let Some(usage) = uses.get_mut(link_idx)
        {
            let pos = make_pos(seg_idx);
            if let Some(current) = usage
                .lines
                .last_mut()
                .filter(|entry| entry.last.same_line(pos))
            {
                if !current.text.is_empty() && prev_link != Some(link_idx) {
                    current.text.push(' ');
                }
                current.text.push_str(&segment.text);
                current.spoiler |= segment.format.spoiler;
                current.last = pos;
            } else {
                usage.lines.push(LinkLine {
                    text: segment.text.clone(),
                    spoiler: segment.format.spoiler,
                    last: pos,
                });
            }
        }
        prev_link = segment.format.link;
    }
}

fn format_note(preceding: &str, label: &str) -> String {
    if preceding.ends_with(' ') {
        format!("({label}) ")
    } else {
        format!(" ({label})")
    }
}

#[cfg(test)]
mod tests;
