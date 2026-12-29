//! Formatted text broken into the rows of a given width: at the words, with the bars of a quote and
//! the indent of a list on every row, and code cut at the edge instead. This is done again for each
//! width; what comes out is what `ui/` draws.
//!
//! A table in the text is laid out by `table_layout.rs`.

use unicode_segmentation::UnicodeSegmentation;

use super::table_layout::wrap_table_into;
use super::{EMOTE_BOX, Emote, Format, Rich, Segment, push_segment};
use crate::text::width;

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
pub(super) fn wrap_segments(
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

pub(super) fn segments_display_width(segments: &[Segment]) -> usize {
    segments.iter().map(|s| width(&s.text)).sum()
}

/// Natural (unwrapped) width and widest indivisible grapheme of `segments`, accounting for
/// custom emoji pictures (`EMOTE_BOX`, 2 cells).
pub(super) fn segments_metrics(segments: &[Segment], emotes: &[Emote]) -> (usize, usize) {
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
