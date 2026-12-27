//! The message input: a soft-wrapping multi-line text buffer.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use crate::text::width;

#[derive(Default, Clone)]
pub struct Composer {
    text: String,
    /// Byte offset into `text`, always on a grapheme boundary.
    cursor: usize,
    /// Non-empty selected byte range `(start, end)` (`start < end`) on grapheme boundaries.
    selection: Option<(usize, usize)>,
}

/// Hand-written: what is being typed is private.
impl std::fmt::Debug for Composer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Composer({} bytes, cursor {}, selection {:?})",
            self.text.len(),
            self.cursor,
            self.selection
        )
    }
}

/// What the composer keeps of text put into it: a tab becomes four spaces and other
/// control characters but the line break go (they have no defined width and would
/// corrupt the display). Character by character, so what it keeps of the start of a
/// text is the start of what it keeps of the whole.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        push_clean(&mut out, c);
    }
    out
}

fn push_clean(out: &mut String, c: char) {
    match c {
        '\t' => out.push_str("    "),
        '\n' => out.push('\n'),
        c if c.is_control() => {}
        c => out.push(c),
    }
}

/// What the composer keeps of `raw` from outside: its line breaks made `\n` (as a paste's
/// are), then [`clean`]. Character by character, too.
pub fn clean_raw(raw: &str) -> String {
    clean_raw_for(raw, usize::MAX)
}

/// The start of what [`clean_raw`] keeps, for a place with `room` bytes left, however long
/// `raw` is. It ends with the character that does not fit any more: an accent there takes
/// the letter before it along, which would else be cut in two.
pub fn clean_raw_for(raw: &str, room: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(room.saturating_add(4)));
    let mut chars = raw.chars().peekable();
    while out.len() <= room
        && let Some(c) = chars.next()
    {
        match c {
            // The line feed after it is the line break.
            '\r' if chars.peek() == Some(&'\n') => {}
            '\r' => out.push('\n'),
            c => push_clean(&mut out, c),
        }
    }
    out
}

/// `at` moved down to the nearest grapheme boundary of `text`, at most its end.
pub fn floor_grapheme(text: &str, at: usize) -> usize {
    if at >= text.len() {
        return text.len();
    }
    text.grapheme_indices(true)
        .take_while(|&(i, _)| i <= at)
        .last()
        .map_or(0, |(i, _)| i)
}

/// One row as displayed. `range` excludes a trailing newline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisualLine {
    pub range: Range<usize>,
    /// True when the row ends because of a newline or the end of the text,
    /// false when it was soft-wrapped.
    pub hard_end: bool,
}

impl Composer {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn selection(&self) -> Option<(usize, usize)> {
        self.selection
    }

    /// Sets the selected byte range (`start < end`, snapped down to grapheme boundaries
    /// within the text) without moving the cursor. Returns `true` iff changed.
    pub fn set_selection(&mut self, range: Option<(usize, usize)>) -> bool {
        let next = range.and_then(|(start, end)| {
            let s = floor_grapheme(&self.text, start);
            let e = floor_grapheme(&self.text, end);
            (s < e).then_some((s, e))
        });
        if self.selection == next {
            return false;
        }
        self.selection = next;
        true
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn set_text(&mut self, text: &str) {
        self.text = text.to_owned();
        self.cursor = self.text.len();
        self.selection = None;
    }

    /// Replaces the buffer with `text` and places the cursor at `cursor`, snapped to a
    /// grapheme boundary within `text`.
    pub fn set_text_with_cursor(&mut self, text: &str, cursor: usize) {
        self.text = text.to_owned();
        self.set_cursor(cursor);
    }

    /// Places the cursor at `at`, snapped down to a grapheme boundary within the text.
    pub fn set_cursor(&mut self, at: usize) {
        self.cursor = floor_grapheme(&self.text, at);
        self.selection = None;
    }

    /// Replaces `range` with `with` (sanitized like [`Self::insert`]) and moves the cursor
    /// to the end of the replacement.
    pub fn replace_range(&mut self, range: Range<usize>, with: &str) {
        let start = range.start.min(self.text.len());
        let end = range.end.min(self.text.len()).max(start);
        let clean = clean(with);
        self.text.replace_range(start..end, &clean);
        self.cursor = start + clean.len();
        self.selection = None;
    }

    pub fn take(&mut self) -> String {
        self.cursor = 0;
        self.selection = None;
        std::mem::take(&mut self.text)
    }

    /// Inserts at the cursor. Tabs become spaces and other control characters are
    /// dropped: they have no defined width and would corrupt the display.
    pub fn insert(&mut self, s: &str) {
        let clean = clean(s);
        self.text.insert_str(self.cursor, &clean);
        self.cursor += clean.len();
        self.selection = None;
    }

    pub fn backspace(&mut self) {
        let prev = self.prev_boundary();
        self.text.drain(prev..self.cursor);
        self.cursor = prev;
        self.selection = None;
    }

    pub fn delete(&mut self) {
        let next = self.next_boundary();
        self.text.drain(self.cursor..next);
        self.selection = None;
    }

    pub fn left(&mut self) {
        self.cursor = self.prev_boundary();
        self.selection = None;
    }

    pub fn right(&mut self) {
        self.cursor = self.next_boundary();
        self.selection = None;
    }

    pub fn word_left(&mut self) {
        let before = &self.text[..self.cursor];
        let trimmed = before.trim_end();
        self.cursor = trimmed
            .unicode_word_indices()
            .next_back()
            .map_or(0, |(i, _)| i);
        self.selection = None;
    }

    pub fn word_right(&mut self) {
        let after = &self.text[self.cursor..];
        self.cursor += after
            .unicode_word_indices()
            .next()
            .map_or(after.len(), |(i, w)| i + w.len());
        self.selection = None;
    }

    pub fn delete_word_left(&mut self) {
        let end = self.cursor;
        self.word_left();
        self.text.drain(self.cursor..end);
        self.selection = None;
    }

    fn prev_boundary(&self) -> usize {
        self.text[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next_boundary(&self) -> usize {
        self.text[self.cursor..]
            .graphemes(true)
            .next()
            .map_or(self.cursor, |g| self.cursor + g.len())
    }

    /// Splits the text into display rows of at most `max` columns, preferring to break
    /// after a space.
    pub fn layout(&self, max: usize) -> Vec<VisualLine> {
        let max = max.max(1);
        let mut lines = Vec::new();
        let mut offset = 0;
        for paragraph in self.text.split('\n') {
            let mut start = 0;
            let mut col = 0;
            let mut last_space_end = None;
            for (i, g) in paragraph.grapheme_indices(true) {
                let gw = width(g);
                if col + gw > max && i > start {
                    // Break after the last space on this row if there is one.
                    let brk = last_space_end.filter(|b| *b > start).unwrap_or(i);
                    lines.push(VisualLine {
                        range: offset + start..offset + brk,
                        hard_end: false,
                    });
                    start = brk;
                    col = width(&paragraph[start..i]);
                    last_space_end = None;
                    // The rest of the row plus a wide character may still not fit.
                    if col + gw > max && i > start {
                        lines.push(VisualLine {
                            range: offset + start..offset + i,
                            hard_end: false,
                        });
                        start = i;
                        col = 0;
                    }
                }
                col += gw;
                if g == " " {
                    last_space_end = Some(i + g.len());
                }
            }
            lines.push(VisualLine {
                range: offset + start..offset + paragraph.len(),
                hard_end: true,
            });
            offset += paragraph.len() + 1;
        }
        lines
    }

    /// Row and column of the cursor for a layout of the same width.
    pub fn cursor_position(&self, lines: &[VisualLine]) -> (usize, usize) {
        let row = self.cursor_row(lines);
        let col = width(&self.text[lines[row].range.start..self.cursor]);
        (row, col)
    }

    fn cursor_row(&self, lines: &[VisualLine]) -> usize {
        lines
            .iter()
            .position(|l| self.cursor < l.range.end || (self.cursor == l.range.end && l.hard_end))
            .unwrap_or(lines.len() - 1)
    }

    pub fn on_first_row(&self, max: usize) -> bool {
        self.cursor_row(&self.layout(max)) == 0
    }

    /// Moves the cursor to the given display row and column (as from a mouse click).
    pub fn place(&mut self, max: usize, row: usize, col: usize) {
        let lines = self.layout(max);
        let line = &lines[row.min(lines.len() - 1)];
        let slice = &self.text[line.range.clone()];
        let mut used = 0;
        let mut at = line.range.end;
        for (i, g) in slice.grapheme_indices(true) {
            let gw = width(g);
            if used + gw > col {
                at = line.range.start + i;
                break;
            }
            used += gw;
        }
        // The end of a soft-wrapped row is the start of the next one; stay on this row.
        if !line.hard_end && at == line.range.end && at > line.range.start {
            at = self.text[..at]
                .grapheme_indices(true)
                .next_back()
                .map_or(at, |(i, _)| i);
        }
        self.cursor = at;
        self.selection = None;
    }

    pub fn up(&mut self, max: usize) {
        self.vertical(max, -1);
    }

    pub fn down(&mut self, max: usize) {
        self.vertical(max, 1);
    }

    fn vertical(&mut self, max: usize, delta: isize) {
        self.selection = None;
        let lines = self.layout(max);
        let (row, col) = self.cursor_position(&lines);
        let target = row as isize + delta;
        if target < 0 || target >= lines.len() as isize {
            return;
        }
        self.place(max, target as usize, col);
    }

    pub fn home(&mut self, max: usize) {
        let lines = self.layout(max);
        self.cursor = lines[self.cursor_row(&lines)].range.start;
        self.selection = None;
    }

    pub fn end(&mut self, max: usize) {
        let lines = self.layout(max);
        let row = self.cursor_row(&lines);
        self.place(max, row, usize::MAX);
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(Composer {
    text,
    cursor,
    selection,
});

#[cfg(test)]
mod tests {
    use super::*;

    fn with(text: &str) -> Composer {
        let mut c = Composer::default();
        c.set_text(text);
        c
    }

    fn rows(c: &Composer, max: usize) -> Vec<&str> {
        c.layout(max)
            .into_iter()
            .map(|l| &c.text()[l.range])
            .collect()
    }

    #[test]
    fn editing_basics() {
        let mut c = Composer::default();
        c.insert("héllo");
        c.left();
        c.backspace();
        assert_eq!(c.text(), "hélo");
        c.delete();
        assert_eq!(c.text(), "hél");
        c.insert("p 👍🏽");
        c.backspace();
        assert_eq!(c.text(), "hélp ");
        assert_eq!(c.take(), "hélp ");
        assert!(c.is_empty());
    }

    #[test]
    fn layout_wraps_after_spaces_and_covers_all_text() {
        let c = with("hello brave new world\nsecond");
        assert_eq!(rows(&c, 12), ["hello brave ", "new world", "second"]);
        let lines = c.layout(12);
        assert!(!lines[0].hard_end && lines[1].hard_end && lines[2].hard_end);
        // Rows are contiguous apart from the newline.
        assert_eq!(lines[0].range.end, lines[1].range.start);
        assert_eq!(lines[1].range.end + 1, lines[2].range.start);
    }

    #[test]
    fn layout_hard_breaks_long_words() {
        let c = with("abcdefghij");
        assert_eq!(rows(&c, 4), ["abcd", "efgh", "ij"]);
        assert_eq!(rows(&with(""), 4), [""]);
        assert_eq!(rows(&with("a\n"), 4), ["a", ""]);
    }

    #[test]
    fn cursor_position_follows_wrapping() {
        let mut c = with("hello brave new world");
        let lines = c.layout(12);
        assert_eq!(c.cursor_position(&lines), (1, 9));
        c.home(12);
        assert_eq!(c.cursor_position(&c.layout(12)), (1, 0));
        c.up(12);
        assert_eq!(c.cursor_position(&c.layout(12)), (0, 0));
        assert!(c.on_first_row(12));
        c.end(12);
        // End of a soft-wrapped row stays on that row.
        assert_eq!(c.cursor_position(&c.layout(12)).0, 0);
        c.down(12);
        assert_eq!(c.cursor_position(&c.layout(12)).0, 1);
    }

    #[test]
    fn place_from_click() {
        let mut c = with("hello\nwörld");
        c.place(20, 1, 2);
        c.insert("X");
        assert_eq!(c.text(), "hello\nwöXrld");
        c.place(20, 0, 99);
        c.insert("!");
        assert_eq!(c.text(), "hello!\nwöXrld");
        c.place(20, 99, 0);
        c.insert(">");
        assert_eq!(c.text(), "hello!\n>wöXrld");
    }

    #[test]
    fn rows_never_exceed_the_width() {
        for text in [" bbb🐀", "a 日本語 b🐀🐀 cc", "🐀🐀🐀", " x 🐀"] {
            for max in 2..8 {
                let c = with(text);
                for row in rows(&c, max) {
                    assert!(width(row) <= max, "{text:?} at {max}: {row:?}");
                }
            }
        }
    }

    #[test]
    fn insert_sanitizes_control_characters() {
        let mut c = Composer::default();
        c.insert("a\tb\u{1b}[31m\r\nc\u{7}");
        assert_eq!(c.text(), "a    b[31m\nc");
    }

    #[test]
    fn word_movement() {
        let mut c = with("one two  three");
        c.word_left();
        c.insert("|");
        assert_eq!(c.text(), "one two  |three");
        c.word_left();
        c.word_left();
        c.word_right();
        c.insert("|");
        assert_eq!(c.text(), "one| two  |three");
        let mut c = with("one two");
        c.delete_word_left();
        assert_eq!(c.text(), "one ");
    }

    #[test]
    fn set_selection_snaps_grapheme_boundaries_and_preserves_cursor() {
        let mut c = with("a👍🏽b");
        assert_eq!(c.cursor(), 10);
        assert_eq!(c.selection(), None);

        // Byte 2 is inside the 8-byte ZWJ/skin-tone emoji (1..9), so it floors to 1.
        assert!(c.set_selection(Some((2, 10))));
        assert_eq!(c.selection(), Some((1, 10)));
        assert_eq!(c.cursor(), 10);

        // Idempotent update returns false.
        assert!(!c.set_selection(Some((1, 10))));

        // Empty or inverted ranges (after snapping) clear the selection.
        assert!(c.set_selection(Some((2, 5))));
        assert_eq!(c.selection(), None);
        assert!(!c.set_selection(Some((5, 5))));
        assert!(!c.set_selection(Some((9, 1))));

        // Clearing an active selection returns true.
        assert!(c.set_selection(Some((0, 1))));
        assert!(c.set_selection(None));
        assert_eq!(c.selection(), None);
    }

    #[test]
    fn selection_clears_on_every_mutation_and_cursor_move() {
        let reset = || {
            let mut c = with("one two\nthree");
            c.set_cursor(4);
            assert!(c.set_selection(Some((0, 7))));
            c
        };

        let mut c = reset();
        c.set_text("abc");
        assert_eq!(c.selection(), None);

        let mut c = reset();
        c.set_text_with_cursor("abc", 1);
        assert_eq!(c.selection(), None);

        let mut c = reset();
        c.set_cursor(2);
        assert_eq!(c.selection(), None);

        let mut c = reset();
        c.replace_range(0..3, "ONE");
        assert_eq!(c.selection(), None);

        let mut c = reset();
        let _ = c.take();
        assert_eq!(c.selection(), None);

        let mut c = reset();
        c.insert("x");
        assert_eq!(c.selection(), None);

        let mut c = reset();
        c.backspace();
        assert_eq!(c.selection(), None);

        let mut c = reset();
        c.delete();
        assert_eq!(c.selection(), None);

        let mut c = reset();
        c.left();
        assert_eq!(c.selection(), None);

        let mut c = reset();
        c.right();
        assert_eq!(c.selection(), None);

        let mut c = reset();
        c.word_left();
        assert_eq!(c.selection(), None);

        let mut c = reset();
        c.word_right();
        assert_eq!(c.selection(), None);

        let mut c = reset();
        c.delete_word_left();
        assert_eq!(c.selection(), None);

        let mut c = reset();
        c.place(20, 0, 1);
        assert_eq!(c.selection(), None);

        let mut c = reset();
        c.up(20);
        assert_eq!(c.selection(), None);

        let mut c = reset();
        c.down(20);
        assert_eq!(c.selection(), None);

        let mut c = reset();
        c.home(20);
        assert_eq!(c.selection(), None);

        let mut c = reset();
        c.end(20);
        assert_eq!(c.selection(), None);
    }

    #[test]
    fn debug_never_leaks_text() {
        let mut c = with("super-secret-draft");
        c.set_selection(Some((0, 5)));
        let dbg = format!("{c:?}");
        assert!(!dbg.contains("super"));
        assert!(!dbg.contains("secret"));
        assert!(!dbg.contains("draft"));
        assert!(dbg.contains("selection Some((0, 5))"));
    }
}
