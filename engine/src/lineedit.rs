//! Single-line grapheme-aware text editing with horizontal scrolling and click placement.

use std::ops::Deref;

use unicode_segmentation::UnicodeSegmentation;

use zeroize::{Zeroize, Zeroizing};

use crate::input::{KeyCode, KeyModifiers};
use crate::text::{sanitize_line, unsafe_char, width};

/// Result of applying a key, paste, or pointer action to a [`LineEdit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditOutcome {
    /// Key was not handled or had no effect (e.g. Left at column 0).
    Ignored,
    /// Only the cursor moved; the underlying text did not change.
    Moved,
    /// The text changed.
    Changed,
}

impl EditOutcome {
    pub fn changed(self) -> bool {
        matches!(self, Self::Changed)
    }
}

/// Which editing shortcuts are active in a particular popup or widget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditKeys {
    /// Plain `Left` / `Right` move the cursor (disabled where they navigate a grid or list).
    pub arrows: bool,
    /// Plain `Home` / `End` move to the ends of the input (disabled where they scroll a list).
    pub home_end: bool,
    /// Plain `Delete` deletes forward (disabled where it deletes a list selection).
    pub delete: bool,
    /// `Ctrl-K` kills from cursor to end of line.
    pub kill_to_end: bool,
}

impl EditKeys {
    pub const FULL: Self = Self {
        arrows: true,
        home_end: true,
        delete: true,
        kill_to_end: true,
    };
}

/// Visible slice of a [`LineEdit`] fitted inside a viewport width.
#[derive(Clone, PartialEq, Eq)]
pub struct LineView {
    pub text: String,
    /// Terminal column of the cursor relative to the start of `text`, in `0..=max_cols`.
    pub cursor_col: usize,
}

/// Hand-written: the text is what was typed.
impl std::fmt::Debug for LineView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LineView")
            .field("bytes", &self.text.len())
            .field("cursor_col", &self.cursor_col)
            .finish()
    }
}

/// State of a single-line text input: UTF-8 text, grapheme-boundary cursor, optional
/// byte cap, optional secret redaction in `Debug`, and horizontal scroll memory.
///
/// # Secret fields
///
/// A field made with [`LineEdit::secret`] holds a password, a passphrase or a recovery
/// key, and looks after the memory it is typed into:
///
/// - the text lives in one buffer that is wiped when the field is dropped; when the
///   text outgrows the buffer it moves to a larger one and the old one is wiped
///   first, and what a key erases (backspace, delete, clearing) is wiped at once;
/// - typing and pasting put the characters straight into that buffer, without the
///   temporary copies the ordinary path makes, and change nothing but control
///   characters, which are left out: spaces stay as they are, also at the ends;
/// - [`LineEdit::take_secret`] hands the text out in a `Zeroizing` string, which is
///   how it travels to the worker.
///
/// What this cannot reach, and so does not promise: what is drawn (a secret that is
/// shown in the clear, as the recovery key is while it is typed, is copied for the
/// screen like any text; a masked one is drawn as dots); the terminal's own copy of what
/// was typed or pasted, and the buffers crossterm reads it into (the `String` of a
/// paste event that reaches the app is wiped by the app, crossterm's parsing buffer
/// is not); the copy `ruma`'s `Password` makes to put a password into a request, and
/// the request body built from it; whatever the SDK copies for its own work (it
/// wipes the passphrase of a key file itself); and memory the operating system has
/// swapped out or written to a core dump.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct LineEdit {
    text: String,
    /// Byte offset of the cursor; always on a grapheme cluster boundary.
    cursor: usize,
    max_bytes: Option<usize>,
    secret: bool,
    /// It holds a message ([`Self::message`]).
    message: bool,
    /// First display column shown in the last rendered viewport (in cells).
    scroll_col: usize,
    /// Whether the last rendered viewport began with a leading `…` overflow marker.
    leading_ellipsis: bool,
}

/// Bytes a secret field has room for from the start.
const SECRET_ROOM: usize = 256;

/// How a line break is drawn in the one line of a message ([`LineEdit::message`]).
const BREAK: &str = "↵";

/// What was typed into a secret field (a password, a passphrase, a recovery key) is
/// wiped from memory when the field goes away, and so is a message, which goes there
/// unsent. What `take_string` handed out is the taker's to look after.
impl Drop for LineEdit {
    fn drop(&mut self) {
        if self.secret || self.message {
            self.text.zeroize();
        }
    }
}

/// Never prints what was typed: a search, an address or a reason is private too. A
/// secret does not even show its length.
impl std::fmt::Debug for LineEdit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.secret {
            f.write_str("LineEdit(\"<redacted>\")")
        } else {
            write!(f, "LineEdit({} bytes)", self.text.len())
        }
    }
}

impl Deref for LineEdit {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

impl From<&str> for LineEdit {
    fn from(value: &str) -> Self {
        Self::with_text(value)
    }
}

impl From<String> for LineEdit {
    fn from(value: String) -> Self {
        Self::with_text(value)
    }
}

impl PartialEq<str> for LineEdit {
    fn eq(&self, other: &str) -> bool {
        self.text == other
    }
}

impl PartialEq<&str> for LineEdit {
    fn eq(&self, other: &&str) -> bool {
        self.text == *other
    }
}

impl PartialEq<String> for LineEdit {
    fn eq(&self, other: &String) -> bool {
        self.text == *other
    }
}

impl LineEdit {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn secret() -> Self {
        let mut field = Self::default();
        field.secret = true;
        // Room for what is usually typed, so that growing the text does not leave
        // copies of its beginning behind in memory that was given back.
        field.text.reserve(SECRET_ROOM);
        field
    }

    /// One line to write a message in: it keeps what the message box keeps
    /// ([`crate::composer::clean`]), line breaks too, which are drawn as `↵`.
    pub fn message() -> Self {
        let mut field = Self::default();
        field.message = true;
        field
    }

    /// Whether this field holds a message, with its line breaks.
    pub fn is_message(&self) -> bool {
        self.message
    }

    pub fn with_max_bytes(mut self, max: usize) -> Self {
        self.max_bytes = Some(max);
        self.clip_to_limit();
        self
    }

    pub fn with_text(text: impl Into<String>) -> Self {
        let text = text.into();
        let cursor = text.len();
        Self {
            text,
            cursor,
            max_bytes: None,
            secret: false,
            message: false,
            scroll_col: 0,
            leading_ellipsis: false,
        }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Replaces the text (preserving limit and secret settings) and places the cursor at the end.
    pub fn set(&mut self, text: impl Into<String>) {
        if self.secret {
            // Into the buffer that is there (wiped first), which keeps its room.
            let new = Zeroizing::new(text.into());
            self.text.zeroize();
            self.make_room(new.len());
            self.text.push_str(&new);
        } else {
            self.text = text.into();
        }
        self.clip_to_limit();
        self.cursor = self.text.len();
        self.scroll_col = 0;
        self.leading_ellipsis = false;
    }

    /// Takes the edited string out, clearing the buffer while preserving limit and secret flags.
    pub fn take_string(&mut self) -> String {
        self.cursor = 0;
        self.scroll_col = 0;
        self.leading_ellipsis = false;
        let taken = std::mem::take(&mut self.text);
        if self.secret {
            // For what is typed next (a second try at a password).
            self.text.reserve(SECRET_ROOM);
        }
        taken
    }

    /// Takes a secret out for sending. Wiped when the taker drops it.
    pub fn take_secret(&mut self) -> Zeroizing<String> {
        Zeroizing::new(self.take_string())
    }

    /// Whether this field holds a secret.
    pub fn is_secret(&self) -> bool {
        self.secret
    }

    /// What the field keeps of `raw` that is typed, pasted or put into it, as far as `room`
    /// bytes can matter (see [`crate::composer::clean_raw_for`]). Character by character, so
    /// what it keeps of the start of a text is the start of what it keeps of the whole. (Not
    /// for a secret.)
    fn clean(&self, raw: &str, room: usize) -> String {
        if self.message {
            crate::composer::clean_raw_for(raw, room)
        } else {
            sanitize_line(raw)
        }
    }

    /// The columns `g`, one character of the text, is drawn with.
    fn cols(&self, g: &str, masked: bool) -> usize {
        if masked || (self.message && g == "\n") {
            1
        } else {
            width(g)
        }
    }

    /// A part of the text, as it is drawn.
    fn drawn(&self, part: &str) -> String {
        if self.message {
            crate::text::sanitize(part).replace('\n', BREAK)
        } else {
            part.to_owned()
        }
    }

    /// Makes sure `more` bytes fit into a secret's buffer without the allocator moving
    /// it (which would leave the old copy behind): if they do not, the text moves to
    /// a new, larger buffer here and the old one is wiped.
    fn make_room(&mut self, more: usize) {
        let needed = self.text.len() + more;
        if needed <= self.text.capacity() {
            return;
        }
        let mut larger = String::with_capacity(needed.max(self.text.capacity() * 2) + SECRET_ROOM);
        larger.push_str(&self.text);
        self.text.zeroize();
        self.text = larger;
    }

    /// Wipes the part of a secret's buffer that holds no text any more: what was
    /// just erased from it.
    fn wipe_erased(&mut self) {
        if !self.secret {
            return;
        }
        // The buffer itself, not a copy: neither conversion allocates.
        let mut bytes = std::mem::take(&mut self.text).into_bytes();
        bytes.spare_capacity_mut().zeroize();
        self.text = String::from_utf8(bytes).unwrap_or_default();
    }

    /// The secret way to insert: character by character into the buffer, leaving out
    /// control characters and nothing else. No copy of `raw` is made.
    fn insert_secret(&mut self, raw: &str) -> EditOutcome {
        self.make_room(raw.len());
        let mut at = self.cursor;
        for c in raw.chars().filter(|c| !unsafe_char(*c)) {
            if self
                .max_bytes
                .is_some_and(|limit| self.text.len() + c.len_utf8() > limit)
            {
                break;
            }
            self.text.insert(at, c);
            at += c.len_utf8();
        }
        if at == self.cursor {
            return EditOutcome::Ignored;
        }
        self.cursor = self.snap_cursor(at);
        EditOutcome::Changed
    }

    /// Byte offset of the cursor, on a grapheme boundary.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Replaces the whole text with `raw` and puts the cursor at `cursor`, a byte offset
    /// into `raw`: what a shell's own text field holds after it was edited there
    /// (`InputEvent::Edit`). The text is made one line the way typing it is (a line
    /// break becomes a space, control characters go; in a secret field control
    /// characters go and nothing else changes, without copies, see the type's
    /// documentation; a message keeps its line breaks) and cut at the byte cap; the cursor
    /// goes along to a grapheme boundary. Whatever `cursor` is (past the end, inside a
    /// character), nothing panics.
    pub fn set_text(&mut self, raw: &str, cursor: usize) -> EditOutcome {
        let mut cursor = cursor.min(raw.len());
        while !raw.is_char_boundary(cursor) {
            cursor -= 1;
        }
        // The text as it is (also one this field was given that typing would not
        // leave so, a tab say): only the cursor can have moved.
        if raw == self.text {
            return self.move_to(cursor);
        }
        if self.secret {
            return self.set_secret_text(raw, cursor);
        }
        let limit = self.max_bytes.unwrap_or(usize::MAX);
        let mut text = self.clean(raw, limit);
        text.truncate(fitting(&text, limit));
        let at = self.clean(&raw[..cursor], limit).len().min(text.len());
        let changed = text != self.text;
        if changed {
            self.text = text;
        }
        let at = self.snap_cursor(at);
        let moved = at != self.cursor;
        self.cursor = at;
        match (changed, moved) {
            (true, _) => EditOutcome::Changed,
            (false, true) => EditOutcome::Moved,
            (false, false) => EditOutcome::Ignored,
        }
    }

    /// [`Self::set_text`] for a secret: `raw` without its control characters, up to the
    /// byte cap (as typing it would leave it), compared with the text and written into
    /// the field's own buffer character by character, so that no copy of it is made.
    fn set_secret_text(&mut self, raw: &str, cursor: usize) -> EditOutcome {
        let limit = self.max_bytes;
        let kept = || {
            raw.chars()
                .filter(|c| !unsafe_char(*c))
                .scan(0usize, move |len, c| {
                    *len += c.len_utf8();
                    limit.is_none_or(|limit| *len <= limit).then_some(c)
                })
        };
        let changed = !kept().eq(self.text.chars());
        if changed {
            // Wiped, and the buffer (with its room) kept for what comes.
            self.text.zeroize();
            self.cursor = 0;
            self.insert_secret(raw);
        }
        let at: usize = raw[..cursor]
            .chars()
            .filter(|c| !unsafe_char(*c))
            .map(char::len_utf8)
            .sum();
        let at = self.snap_cursor(at.min(self.text.len()));
        let moved = at != self.cursor;
        self.cursor = at;
        match (changed, moved) {
            (true, _) => EditOutcome::Changed,
            (false, true) => EditOutcome::Moved,
            (false, false) => EditOutcome::Ignored,
        }
    }

    /// The cursor to `at` (a character boundary), rounded to a grapheme boundary.
    fn move_to(&mut self, at: usize) -> EditOutcome {
        let at = self.snap_cursor(at);
        if at == self.cursor {
            return EditOutcome::Ignored;
        }
        self.cursor = at;
        EditOutcome::Moved
    }

    fn clip_to_limit(&mut self) {
        let Some(limit) = self.max_bytes else {
            return;
        };
        if self.text.len() <= limit {
            return;
        }
        let end = fitting(&self.text, limit);
        self.text.truncate(end);
        self.wipe_erased();
        self.cursor = self.snap_cursor(self.cursor.min(end));
    }

    fn snap_cursor(&self, raw: usize) -> usize {
        let raw = raw.min(self.text.len());
        self.text
            .grapheme_indices(true)
            .map(|(i, _)| i)
            .find(|&i| i >= raw)
            .unwrap_or(self.text.len())
    }

    fn prev_boundary(&self, at: usize) -> usize {
        self.text[..at]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next_boundary(&self, at: usize) -> usize {
        self.text[at..]
            .graphemes(true)
            .next()
            .map_or(at, |g| at + g.len())
    }

    fn word_left_boundary(&self, at: usize) -> usize {
        self.text[..at]
            .trim_end()
            .unicode_word_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn word_right_boundary(&self, at: usize) -> usize {
        self.text[at..]
            .unicode_word_indices()
            .next()
            .map_or(self.text.len(), |(i, w)| at + i + w.len())
    }

    /// Inserts sanitized one-line text (in a message, with its line breaks) at the cursor,
    /// keeping grapheme clusters whole and stopping before any configured byte cap.
    pub fn insert(&mut self, raw: &str) -> EditOutcome {
        if self.secret {
            return self.insert_secret(raw);
        }
        let limit = self.max_bytes.unwrap_or(usize::MAX);
        let room = limit.saturating_sub(self.text.len());
        let clean = self.clean(raw, room);
        let slice = &clean[..fitting(&clean, room)];
        if slice.is_empty() {
            return EditOutcome::Ignored;
        }
        let next = self.cursor + slice.len();
        self.text.insert_str(self.cursor, slice);
        self.cursor = self.snap_cursor(next);
        EditOutcome::Changed
    }

    /// Pastes the first line of `raw`, sanitized to one line. (Into a secret field:
    /// as it is, see the type's documentation. Into a message: all of it.)
    pub fn paste(&mut self, raw: &str) -> EditOutcome {
        if self.message {
            return self.insert(raw);
        }
        let first = raw.split(['\n', '\r']).next().unwrap_or("");
        self.insert(first)
    }

    pub fn clear(&mut self) -> EditOutcome {
        if self.text.is_empty() {
            return EditOutcome::Ignored;
        }
        self.text.clear();
        self.wipe_erased();
        self.cursor = 0;
        self.scroll_col = 0;
        self.leading_ellipsis = false;
        EditOutcome::Changed
    }

    pub fn backspace(&mut self) -> EditOutcome {
        if self.cursor == 0 {
            return EditOutcome::Ignored;
        }
        let prev = self.prev_boundary(self.cursor);
        self.text.drain(prev..self.cursor);
        self.wipe_erased();
        self.cursor = self.snap_cursor(prev);
        EditOutcome::Changed
    }

    pub fn delete(&mut self) -> EditOutcome {
        if self.cursor >= self.text.len() {
            return EditOutcome::Ignored;
        }
        let next = self.next_boundary(self.cursor);
        self.text.drain(self.cursor..next);
        self.wipe_erased();
        self.cursor = self.snap_cursor(self.cursor);
        EditOutcome::Changed
    }

    pub fn delete_word_left(&mut self) -> EditOutcome {
        if self.cursor == 0 {
            return EditOutcome::Ignored;
        }
        let to = self.word_left_boundary(self.cursor);
        if to == self.cursor {
            return EditOutcome::Ignored;
        }
        self.text.drain(to..self.cursor);
        self.wipe_erased();
        self.cursor = self.snap_cursor(to);
        EditOutcome::Changed
    }

    pub fn kill_to_end(&mut self) -> EditOutcome {
        if self.cursor >= self.text.len() {
            return EditOutcome::Ignored;
        }
        self.text.truncate(self.cursor);
        self.wipe_erased();
        EditOutcome::Changed
    }

    pub fn left(&mut self) -> EditOutcome {
        if self.cursor == 0 {
            return EditOutcome::Ignored;
        }
        self.cursor = self.prev_boundary(self.cursor);
        EditOutcome::Moved
    }

    pub fn right(&mut self) -> EditOutcome {
        if self.cursor >= self.text.len() {
            return EditOutcome::Ignored;
        }
        self.cursor = self.next_boundary(self.cursor);
        EditOutcome::Moved
    }

    pub fn word_left(&mut self) -> EditOutcome {
        let next = self.word_left_boundary(self.cursor);
        if next == self.cursor {
            return EditOutcome::Ignored;
        }
        self.cursor = next;
        EditOutcome::Moved
    }

    pub fn word_right(&mut self) -> EditOutcome {
        let next = self.word_right_boundary(self.cursor);
        if next == self.cursor {
            return EditOutcome::Ignored;
        }
        self.cursor = next;
        EditOutcome::Moved
    }

    pub fn home(&mut self) -> EditOutcome {
        if self.cursor == 0 {
            return EditOutcome::Ignored;
        }
        self.cursor = 0;
        EditOutcome::Moved
    }

    pub fn end(&mut self) -> EditOutcome {
        if self.cursor >= self.text.len() {
            return EditOutcome::Ignored;
        }
        self.cursor = self.text.len();
        EditOutcome::Moved
    }

    /// [`Self::place`] for a click that may have no column: `None` (a click on the field's
    /// label) leaves the cursor where it was.
    pub fn place_at(&mut self, rel_col: Option<usize>, masked: bool) -> EditOutcome {
        rel_col.map_or(EditOutcome::Ignored, |col| self.place(col, masked))
    }

    /// Places the cursor at `rel_col` columns from the start of the last rendered
    /// viewport, snapping to a grapheme cluster boundary.
    pub fn place(&mut self, rel_col: usize, masked: bool) -> EditOutcome {
        let target = self.scroll_col + rel_col.saturating_sub(usize::from(self.leading_ellipsis));
        let mut used = 0;
        let mut at = self.text.len();
        for (i, g) in self.text.grapheme_indices(true) {
            let gw = self.cols(g, masked);
            if used + gw > target {
                at = i;
                break;
            }
            used += gw;
        }
        if at == self.cursor {
            EditOutcome::Ignored
        } else {
            self.cursor = at;
            EditOutcome::Moved
        }
    }

    /// Handles standard line-editing keys filtered by `keys`.
    pub fn handle_key(&mut self, code: KeyCode, mods: KeyModifiers, keys: EditKeys) -> EditOutcome {
        let ctrl = mods.contains(KeyModifiers::CONTROL);
        let alt = mods.contains(KeyModifiers::ALT);
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            KeyCode::Char('b') if alt && !ctrl => self.word_left(),
            KeyCode::Char('f') if alt && !ctrl => self.word_right(),
            KeyCode::Char('w') if ctrl && !alt => self.delete_word_left(),
            KeyCode::Char('a') if ctrl && !alt => self.home(),
            KeyCode::Char('e') if ctrl && !alt => self.end(),
            KeyCode::Char('u') if ctrl && !alt => self.clear(),
            KeyCode::Char('k') if ctrl && !alt && keys.kill_to_end => self.kill_to_end(),
            KeyCode::Char(c) if !ctrl && !alt => self.insert(c.encode_utf8(&mut [0; 4])),
            KeyCode::Backspace if ctrl || alt => self.delete_word_left(),
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete if !ctrl && !alt && keys.delete => self.delete(),
            KeyCode::Left if ctrl && !alt => self.word_left(),
            KeyCode::Right if ctrl && !alt => self.word_right(),
            KeyCode::Left if !ctrl && !alt && keys.arrows => self.left(),
            KeyCode::Right if !ctrl && !alt && keys.arrows => self.right(),
            KeyCode::Home if !ctrl && !alt && keys.home_end => self.home(),
            KeyCode::End if !ctrl && !alt && keys.home_end => self.end(),
            _ => EditOutcome::Ignored,
        }
    }

    /// Computes the horizontal viewport of at most `max_cols` display columns that keeps
    /// the cursor visible, updating internal scroll state for subsequent draws and clicks.
    ///
    /// When the text overflows `max_cols`, a `…` marker is placed on each side that has
    /// hidden text (provided the viewport is wide enough to show the cursor's grapheme
    /// alongside it). When `masked` is `true`, each grapheme cluster is rendered as one
    /// `•` column.
    pub fn view(&mut self, max_cols: usize, masked: bool) -> LineView {
        struct GraphemeSpan {
            byte_start: usize,
            col_start: usize,
            cols: usize,
        }

        let mut spans: Vec<GraphemeSpan> = Vec::new();
        let mut col = 0;
        let mut cursor_idx = None;
        for (byte_start, g) in self.text.grapheme_indices(true) {
            let gw = self.cols(g, masked);
            if byte_start == self.cursor {
                cursor_idx = Some(spans.len());
            }
            spans.push(GraphemeSpan {
                byte_start,
                col_start: col,
                cols: gw,
            });
            col += gw;
        }
        let total_cols = col;
        let cursor_idx = cursor_idx.unwrap_or(spans.len());
        let col_of = |idx: usize| spans.get(idx).map_or(total_cols, |g| g.col_start);
        let cursor_col = col_of(cursor_idx);
        let next_gw = spans.get(cursor_idx).map_or(0, |g| g.cols);

        if max_cols == 0 {
            self.scroll_col = cursor_col;
            self.leading_ellipsis = false;
            return LineView {
                text: String::new(),
                cursor_col: 0,
            };
        }

        if total_cols <= max_cols {
            self.scroll_col = 0;
            self.leading_ellipsis = false;
            let visible = if masked {
                "•".repeat(spans.len())
            } else {
                self.drawn(&self.text)
            };
            return LineView {
                text: visible,
                cursor_col: cursor_col.min(max_cols),
            };
        }

        // Ultra-narrow fallback: if the viewport cannot fit a leading `…` plus the
        // grapheme under the cursor, show the text without ellipsis markers so the caret
        // grapheme is never dropped.
        if max_cols < 2 || (cursor_idx > 0 && next_gw + 1 > max_cols) {
            let max_scroll = spans
                .iter()
                .find(|g| total_cols - g.col_start <= max_cols)
                .map_or(total_cols, |g| g.col_start);
            let mut scroll = self.scroll_col.min(max_scroll);
            scroll = spans
                .iter()
                .rfind(|g| g.col_start <= scroll)
                .map_or(0, |g| g.col_start);
            if cursor_col < scroll {
                scroll = cursor_col;
            }
            let target_right = if cursor_idx < spans.len() && next_gw > 0 && next_gw <= max_cols {
                cursor_col + next_gw
            } else {
                cursor_col
            };
            if target_right > scroll + max_cols {
                let need = target_right - max_cols;
                scroll = spans
                    .iter()
                    .find(|g| g.col_start >= need)
                    .map_or(cursor_col, |g| g.col_start)
                    .min(cursor_col);
            }
            self.scroll_col = scroll;
            self.leading_ellipsis = false;

            let start_idx = spans.partition_point(|g| g.col_start < scroll);
            let mut end_idx = start_idx;
            let mut used = 0;
            while end_idx < spans.len() {
                let gw = spans[end_idx].cols;
                if used + gw > max_cols {
                    break;
                }
                used += gw;
                end_idx += 1;
            }
            let visible = if masked {
                "•".repeat(end_idx - start_idx)
            } else if start_idx == end_idx {
                String::new()
            } else {
                let byte_start = spans[start_idx].byte_start;
                let byte_end = spans.get(end_idx).map_or(self.text.len(), |g| g.byte_start);
                self.drawn(&self.text[byte_start..byte_end])
            };
            return LineView {
                text: visible,
                cursor_col: cursor_col.saturating_sub(scroll).min(max_cols),
            };
        }

        // Smallest start index whose tail fits with its leading `…` (no right ellipsis).
        let max_start_idx = (1..=spans.len())
            .find(|&i| total_cols - col_of(i) < max_cols)
            .unwrap_or(spans.len());

        let window_from = |start_idx: usize| -> (bool, usize, bool) {
            let has_left = start_idx > 0;
            let left_w = usize::from(has_left);
            let start_col = col_of(start_idx);
            if left_w + (total_cols - start_col) <= max_cols {
                return (has_left, spans.len(), false);
            }
            let min_need = spans.get(start_idx).map_or(1, |g| g.cols.max(1));
            let has_right = max_cols > left_w + min_need;
            let budget = max_cols.saturating_sub(left_w + usize::from(has_right));
            let mut end_idx = start_idx;
            let mut used = 0;
            while end_idx < spans.len() {
                let gw = spans[end_idx].cols;
                if used + gw > budget {
                    break;
                }
                used += gw;
                end_idx += 1;
            }
            (has_left, end_idx, has_right)
        };

        // Start from the previous scroll column (snapped to a grapheme boundary), pulled
        // left if deletions shrank the tail.
        let mut start_idx = spans
            .iter()
            .rposition(|g| g.col_start <= self.scroll_col)
            .unwrap_or(0)
            .min(max_start_idx);

        if cursor_idx < start_idx {
            start_idx = cursor_idx;
        }

        if cursor_idx == spans.len() {
            // Caret at end: show the tail with no trailing ellipsis.
            start_idx = max_start_idx;
        } else {
            let (_, end_idx, _) = window_from(start_idx);
            if cursor_idx >= end_idx {
                let cursor_end_col = cursor_col + next_gw;
                let has_right_both = max_cols >= 2 + next_gw.max(1);
                let budget_both = max_cols - 1 - usize::from(has_right_both);
                let need = cursor_end_col.saturating_sub(budget_both);
                let cand = 1 + spans[1..=cursor_idx].partition_point(|g| g.col_start < need);
                start_idx = cand.min(max_start_idx).min(cursor_idx);
            }
        }

        let (has_left, end_idx, has_right) = window_from(start_idx);
        let scroll = col_of(start_idx);
        self.scroll_col = scroll;
        self.leading_ellipsis = has_left;

        let mut visible = String::new();
        if has_left {
            visible.push('…');
        }
        if masked {
            visible.extend(std::iter::repeat_n('•', end_idx - start_idx));
        } else if start_idx < end_idx {
            let byte_start = spans[start_idx].byte_start;
            let byte_end = spans.get(end_idx).map_or(self.text.len(), |g| g.byte_start);
            visible.push_str(&self.drawn(&self.text[byte_start..byte_end]));
        }
        if has_right {
            visible.push('…');
        }

        let cursor_col = (usize::from(has_left) + cursor_col.saturating_sub(scroll)).min(max_cols);
        LineView {
            text: visible,
            cursor_col,
        }
    }
}

/// How many bytes of `text` fit into `limit`, whole grapheme clusters only.
fn fitting(text: &str, limit: usize) -> usize {
    if text.len() <= limit {
        return text.len();
    }
    let mut end = 0;
    for (i, g) in text.grapheme_indices(true) {
        if i + g.len() > limit {
            break;
        }
        end = i + g.len();
    }
    end
}

#[cfg(test)]
mod tests {
    /// The whole buffer of a secret field, text and spare room. Only for a field
    /// whose buffer was written all through before (`set` wipes all of it, which
    /// does that): spare room is otherwise not to be read.
    fn buffer(field: &mut super::LineEdit) -> Vec<u8> {
        let capacity = field.text.capacity();
        let mut bytes = std::mem::take(&mut field.text).into_bytes();
        let mut all = bytes.clone();
        // SAFETY: every byte of the buffer was written by `set` (see above).
        all.extend(
            bytes
                .spare_capacity_mut()
                .iter()
                .map(|byte| unsafe { byte.assume_init() }),
        );
        assert_eq!(all.len(), capacity);
        field.text = String::from_utf8(bytes).unwrap();
        all
    }

    /// A field for a message keeps what the message box would, and shows it in one line.
    #[test]
    fn a_message_keeps_its_line_breaks_and_shows_them_in_one_line() {
        use crate::input::{KeyCode, KeyModifiers};
        let mut field = super::LineEdit::message();
        field.paste("one\r\ntwo\rthree\u{7}");
        assert_eq!(&*field, "one\ntwo\nthree");
        field.insert("\n");
        let view = field.view(40, false);
        assert_eq!(view.text, "one↵two↵three↵");
        assert_eq!(view.cursor_col, 14);
        // Steps, deletes and clicks go by what is drawn.
        field.handle_key(
            KeyCode::Backspace,
            KeyModifiers::NONE,
            super::EditKeys::FULL,
        );
        assert_eq!(&*field, "one\ntwo\nthree");
        field.place(4, false);
        assert_eq!(field.cursor(), 4);
        field.insert("-");
        assert_eq!(&*field, "one\n-two\nthree");
        // Scrolled sideways, what is shown is no wider than the field, caret and all.
        field.home();
        for step in 0..=field.len() {
            assert_eq!(field.cursor(), step);
            let view = field.view(6, false);
            let shown = &view.text;
            assert!(crate::text::width(shown) <= 6, "{step}: {shown:?}");
            assert!(view.cursor_col <= 6, "{step}: {shown:?}");
            assert!(!shown.contains('\n'), "{step}: {shown:?}");
            field.right();
        }
        // As a shell's own field holds it: the same text is no change.
        let text = field.to_string();
        assert!(!field.set_text(&text, text.len()).changed());
        assert_eq!(field.cursor(), text.len());
        assert!(field.set_text("a\nb", 2).changed());
        assert_eq!((&*field, field.cursor()), ("a\nb", 2));
        // Any other field makes one line of it.
        let mut line = super::LineEdit::new();
        line.set_text("a\nb", 3);
        assert_eq!(&*line, "a b");
        // Nothing of it in `Debug`.
        assert_eq!(
            (&*field, format!("{field:?}")),
            ("a\nb", "LineEdit(3 bytes)".into())
        );
    }

    /// The bound of a message counts in bytes, and what is pasted ends with the last whole
    /// character that fits, whether the text or only its last character is too long.
    #[test]
    fn a_message_is_cut_between_characters_where_its_room_ends() {
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
        for (room, raw, kept) in [
            (3, "a\nbc", "a\nb"),
            (3, "a\r\nbc", "a\nb"),
            // Two bytes each, four, three and an accent, and one in several parts.
            (5, "\u{e4}\u{f6}\u{fc}", "\u{e4}\u{f6}"),
            (6, "\u{e4}\u{f6}\u{fc}", "\u{e4}\u{f6}\u{fc}"),
            (7, "\u{1f400}\u{1f400}", "\u{1f400}"),
            (2, "ae\u{301}", "a"),
            (3, "ae\u{301}", "a"),
            (4, "ae\u{301}", "ae\u{301}"),
            (family.len(), &format!("a{family}"), "a"),
            (
                family.len() + 1,
                &format!("a{family}b"),
                &format!("a{family}"),
            ),
            // What is not kept takes no room.
            (2, "\u{7}\u{7}\u{7}ab", "ab"),
        ] {
            let mut pasted = super::LineEdit::message().with_max_bytes(room);
            pasted.paste(raw);
            assert_eq!(&*pasted, kept, "{room} {raw:?}");
            let mut held = super::LineEdit::message().with_max_bytes(room);
            held.set_text(raw, raw.len());
            assert_eq!(
                (&*held, held.cursor()),
                (kept, kept.len()),
                "{room} {raw:?}"
            );
            // And after what is there already.
            let mut after = super::LineEdit::message().with_max_bytes(room + 2);
            after.paste("xy");
            after.paste(raw);
            assert_eq!(&*after, format!("xy{kept}"), "{room} {raw:?}");
        }
    }

    /// A text far too long is not worked through to its end.
    #[test]
    fn what_a_message_has_no_room_for_is_not_read() {
        let raw = "\u{fc}\t".repeat(1_000_000);
        let kept = crate::composer::clean_raw_for(&raw, 9);
        assert_eq!(kept, "\u{fc}    \u{fc}    ");
        assert!(kept.capacity() < 64, "{}", kept.capacity());
        // Without a bound, all of it, as in the message box.
        assert_eq!(
            crate::composer::clean_raw("a\r\r\nb\r\n\rc\td\r"),
            "a\n\nb\n\nc    d\n"
        );
    }

    #[test]
    fn a_secret_is_pasted_as_it_is_and_typed_without_copies() {
        use crate::input::{KeyCode, KeyModifiers};
        let mut field = super::LineEdit::secret();
        // Spaces at the ends are part of a passphrase; only the first line counts,
        // and control characters are left out.
        field.paste("  correct horse\tbattery \u{1b}[31m staple  \r\nsecond line");
        assert_eq!(field.as_str(), "  correct horsebattery [31m staple  ");
        // An ordinary field keeps its ways (tabs become spaces, here).
        let mut plain = super::LineEdit::new();
        plain.paste("a\tb\nc");
        assert_eq!(plain.as_str(), "a    b");

        // What is erased is gone from the buffer at once, not only when the field goes.
        let mut field = super::LineEdit::secret();
        field.insert("hunter2");
        // Fill the spare room with something known first, so that it can be read.
        let room = field.text.capacity();
        field.set("x".repeat(room));
        field.set("hunter2-and-more");
        let keys = super::EditKeys::FULL;
        field.handle_key(KeyCode::Backspace, KeyModifiers::NONE, keys);
        assert_eq!(field.as_str(), "hunter2-and-mor");
        assert!(buffer(&mut field)[15..].iter().all(|b| *b == 0));
        field.handle_key(KeyCode::Home, KeyModifiers::NONE, keys);
        field.handle_key(KeyCode::Delete, KeyModifiers::NONE, keys);
        assert_eq!(field.as_str(), "unter2-and-mor");
        assert!(buffer(&mut field)[14..].iter().all(|b| *b == 0));
        field.handle_key(KeyCode::End, KeyModifiers::NONE, keys);
        field.handle_key(KeyCode::Char('w'), KeyModifiers::CONTROL, keys);
        assert_eq!(field.as_str(), "unter2-and-");
        assert!(buffer(&mut field)[11..].iter().all(|b| *b == 0));
        field.handle_key(KeyCode::Home, KeyModifiers::NONE, keys);
        field.handle_key(KeyCode::Right, KeyModifiers::NONE, keys);
        field.handle_key(KeyCode::Char('k'), KeyModifiers::CONTROL, keys);
        assert_eq!(field.as_str(), "u");
        assert!(buffer(&mut field)[1..].iter().all(|b| *b == 0));
        field.set("again");
        field.handle_key(KeyCode::Char('u'), KeyModifiers::CONTROL, keys);
        assert!(field.is_empty());
        assert!(buffer(&mut field).iter().all(|b| *b == 0));
        // Emptied by `set`, the room is still there.
        field.set("");
        assert!(field.text.capacity() >= super::SECRET_ROOM);

        // Longer than the room: moved by us (the old buffer wiped), still whole.
        let mut field = super::LineEdit::secret();
        let long = "p".repeat(super::SECRET_ROOM - 1);
        field.insert(&long);
        let before = field.text.capacity();
        field.insert("assphrase");
        assert!(field.text.capacity() > before);
        assert_eq!(field.as_str(), format!("{long}assphrase"));
        // A byte cap holds for secrets too.
        let mut capped = super::LineEdit::secret().with_max_bytes(4);
        capped.paste("abcdef");
        assert_eq!(capped.as_str(), "abcd");
        // Handed out wrapped.
        let taken: zeroize::Zeroizing<String> = field.take_secret();
        assert!(taken.ends_with("assphrase") && field.is_empty());
    }

    #[test]
    fn secret_fields_have_room_from_the_start_and_after_being_emptied() {
        let mut field = super::LineEdit::secret();
        assert!(field.text.capacity() >= super::SECRET_ROOM);
        field.insert("hunter2");
        let at = field.text.as_ptr();
        field.insert(" and a good deal more than that");
        // Typing on did not move the text (and leave a copy behind).
        assert_eq!(field.text.as_ptr(), at);
        assert_eq!(
            field.take_string(),
            "hunter2 and a good deal more than that"
        );
        assert!(field.is_empty() && field.text.capacity() >= super::SECRET_ROOM);
        assert!(!format!("{field:?}").contains("hunter2"));
        // An ordinary field is left alone.
        assert_eq!(super::LineEdit::new().text.capacity(), 0);
    }

    /// What a shell's own text field holds replaces the text, made one line as typing
    /// it would be; the cursor from outside is clamped, never trusted.
    #[test]
    fn set_text_replaces_the_text_and_clamps_the_cursor() {
        use super::{EditOutcome, LineEdit};
        let mut field = LineEdit::new();
        assert_eq!(field.set_text("héllo", 3), EditOutcome::Changed);
        assert_eq!((field.as_str(), field.cursor()), ("héllo", 3));
        // The same again changes nothing; only the cursor is a move.
        assert_eq!(field.set_text("héllo", 3), EditOutcome::Ignored);
        assert_eq!(field.set_text("héllo", 0), EditOutcome::Moved);
        assert_eq!(field.cursor(), 0);
        // Past the end: at the end. Inside a character (the second byte of é): before it.
        assert_eq!(field.set_text("héllo", 99), EditOutcome::Moved);
        assert_eq!(field.cursor(), "héllo".len());
        field.set_text("héllo", 2);
        assert_eq!(field.cursor(), 1);
        // Inside a grapheme cluster (the combining accent of e + ◌́): after the cluster.
        field.set_text("ae\u{301}b", 3);
        assert_eq!(field.cursor(), 4);
        // One line: a line break becomes a space, control characters go, a tab is four
        // spaces; the cursor stays after what it was after.
        field.set_text("a\r\nb\u{1b}c", 3);
        assert_eq!((field.as_str(), field.cursor()), ("a bc", 2));
        field.set_text("a\tb", 2);
        assert_eq!((field.as_str(), field.cursor()), ("a    b", 5));
        // What the field holds already stays as it is, also if typing would not leave
        // it so: only the cursor moves.
        let mut given = LineEdit::with_text("a\tb");
        assert_eq!(given.set_text("a\tb", 1), EditOutcome::Moved);
        assert_eq!((given.as_str(), given.cursor()), ("a\tb", 1));
        // The byte cap holds, at a grapheme, and the cursor stays inside.
        let mut capped = LineEdit::new().with_max_bytes(4);
        assert_eq!(capped.set_text("abcdé", 6), EditOutcome::Changed);
        assert_eq!((capped.as_str(), capped.cursor()), ("abcd", 4));
        // Empty.
        assert_eq!(capped.set_text("", 0), EditOutcome::Changed);
        assert!(capped.is_empty() && capped.cursor() == 0);
        assert_eq!(capped.set_text("", 5), EditOutcome::Ignored);
    }

    #[test]
    fn a_secret_is_set_in_its_own_buffer_and_what_it_replaces_is_wiped() {
        use super::{EditOutcome, LineEdit};
        let mut field = LineEdit::secret();
        assert_eq!(field.set_text("hunter2", 7), EditOutcome::Changed);
        let at = field.text.as_ptr();
        assert_eq!(field.set_text("hunter2", 7), EditOutcome::Ignored);
        assert_eq!(field.set_text("hunter2", 1), EditOutcome::Moved);
        // Spaces stay, also at the ends; control characters go (and the cursor with them).
        assert_eq!(field.set_text(" pass\u{1b}word ", 7), EditOutcome::Changed);
        assert_eq!((field.as_str(), field.cursor()), (" password ", 6));
        // In the same buffer: nothing was copied to another place.
        assert_eq!(field.text.as_ptr(), at);
        // What it replaced is wiped at once (the buffer is filled first, to be read).
        let room = field.text.capacity();
        field.set("x".repeat(room));
        assert_eq!(field.set_text("ab", 9), EditOutcome::Changed);
        assert_eq!((field.as_str(), field.cursor()), ("ab", 2));
        assert!(buffer(&mut field)[2..].iter().all(|b| *b == 0));
        // The byte cap, as typing stops at it.
        let mut capped = LineEdit::secret().with_max_bytes(4);
        assert_eq!(capped.set_text("abcdef", 6), EditOutcome::Changed);
        assert_eq!((capped.as_str(), capped.cursor()), ("abcd", 4));
        assert_eq!(capped.set_text("abcdxy", 6), EditOutcome::Ignored);
        assert!(!format!("{capped:?}").contains("abcd"));
    }

    use super::*;

    fn key(code: KeyCode) -> (KeyCode, KeyModifiers) {
        (code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> (KeyCode, KeyModifiers) {
        (KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn alt(c: char) -> (KeyCode, KeyModifiers) {
        (KeyCode::Char(c), KeyModifiers::ALT)
    }

    #[test]
    fn insert_move_delete_and_words_on_graphemes() {
        let mut e = LineEdit::new();
        assert_eq!(e.insert("cafe\u{0301} 👍🏽 test"), EditOutcome::Changed);
        assert_eq!(e.as_str(), "cafe\u{0301} 👍🏽 test");

        // Left walks across whole grapheme clusters without splitting combining marks or skin tone.
        for _ in 0..7 {
            assert_eq!(e.left(), EditOutcome::Moved);
        }
        // Cursor is before " 👍🏽 test", right after "cafe\u{0301}"; Backspace deletes whole 'e\u{0301}'.
        assert_eq!(e.backspace(), EditOutcome::Changed);
        assert_eq!(e.as_str(), "caf 👍🏽 test");
        assert_eq!(e.insert("e\u{0301}"), EditOutcome::Changed);
        assert_eq!(e.as_str(), "cafe\u{0301} 👍🏽 test");

        // Deleting whole skin-tone emoji with a single Delete/Backspace.
        assert_eq!(e.right(), EditOutcome::Moved); // after space, before 👍🏽
        assert_eq!(e.delete(), EditOutcome::Changed); // removes whole 👍🏽
        assert_eq!(e.as_str(), "cafe\u{0301}  test");

        // Word jumps, word delete, kill to end, clear.
        assert_eq!(e.word_right(), EditOutcome::Moved); // end of "test"
        assert_eq!(e.delete_word_left(), EditOutcome::Changed);
        assert_eq!(e.as_str(), "cafe\u{0301}  ");
        assert_eq!(e.word_left(), EditOutcome::Moved);
        assert_eq!(e.cursor(), 0);
        assert_eq!(e.word_right(), EditOutcome::Moved);
        assert_eq!(e.insert("!"), EditOutcome::Changed);
        assert_eq!(e.as_str(), "cafe\u{0301}!  ");

        assert_eq!(e.home(), EditOutcome::Moved);
        assert_eq!(e.left(), EditOutcome::Ignored);
        assert_eq!(e.end(), EditOutcome::Moved);
        assert_eq!(e.right(), EditOutcome::Ignored);

        assert_eq!(e.word_left(), EditOutcome::Moved); // before 'c' -> wait: "cafe\u{0301}!  " -> word_right from 0 lands after e\u{0301}
        assert_eq!(e.word_right(), EditOutcome::Moved); // right before '!'
        assert_eq!(e.kill_to_end(), EditOutcome::Changed);
        assert_eq!(e.as_str(), "cafe\u{0301}");
        assert_eq!(e.clear(), EditOutcome::Changed);
        assert_eq!(e.as_str(), "");
        assert_eq!(e.clear(), EditOutcome::Ignored);
    }

    #[test]
    fn combining_mark_inserted_at_zero_before_combining_keeps_valid_boundary() {
        let mut e = LineEdit::with_text("\u{0301}");
        assert_eq!(e.home(), EditOutcome::Moved);
        assert_eq!(e.insert("e"), EditOutcome::Changed);
        assert_eq!(e.as_str(), "e\u{0301}");
        assert!(
            e.as_str()
                .grapheme_indices(true)
                .any(|(i, _)| i == e.cursor())
                || e.cursor() == e.len()
        );
    }

    #[test]
    fn key_dispatch_and_policy_flags() {
        let mut e = LineEdit::new();
        for c in "one two three".chars() {
            assert_eq!(
                e.handle_key(KeyCode::Char(c), KeyModifiers::NONE, EditKeys::FULL),
                EditOutcome::Changed
            );
        }
        assert_eq!(
            e.handle_key(alt('b').0, alt('b').1, EditKeys::FULL),
            EditOutcome::Moved
        );
        assert_eq!(
            e.handle_key(ctrl('k').0, ctrl('k').1, EditKeys::FULL),
            EditOutcome::Changed
        );
        assert_eq!(e.as_str(), "one two ");
        assert_eq!(
            e.handle_key(ctrl('w').0, ctrl('w').1, EditKeys::FULL),
            EditOutcome::Changed
        );
        assert_eq!(e.as_str(), "one ");
        assert_eq!(
            e.handle_key(ctrl('a').0, ctrl('a').1, EditKeys::FULL),
            EditOutcome::Moved
        );
        assert_eq!(
            e.handle_key(
                key(KeyCode::Delete).0,
                key(KeyCode::Delete).1,
                EditKeys::FULL
            ),
            EditOutcome::Changed
        );
        assert_eq!(e.as_str(), "ne ");
        assert_eq!(
            e.handle_key(ctrl('e').0, ctrl('e').1, EditKeys::FULL),
            EditOutcome::Moved
        );
        assert_eq!(
            e.handle_key(KeyCode::Backspace, KeyModifiers::ALT, EditKeys::FULL),
            EditOutcome::Changed
        );
        assert_eq!(e.as_str(), "");
        e.set("ne");

        let restricted = EditKeys {
            arrows: false,
            home_end: false,
            delete: false,
            kill_to_end: false,
        };
        assert_eq!(
            e.handle_key(KeyCode::Left, KeyModifiers::NONE, restricted),
            EditOutcome::Ignored
        );
        assert_eq!(
            e.handle_key(KeyCode::Home, KeyModifiers::NONE, restricted),
            EditOutcome::Ignored
        );
        assert_eq!(
            e.handle_key(KeyCode::Delete, KeyModifiers::NONE, restricted),
            EditOutcome::Ignored
        );
        assert_eq!(
            e.handle_key(ctrl('k').0, ctrl('k').1, restricted),
            EditOutcome::Ignored
        );
        // Ctrl-A/E and Ctrl-Left/Right still work even when plain arrows/Home/End are reserved.
        assert_eq!(
            e.handle_key(ctrl('a').0, ctrl('a').1, restricted),
            EditOutcome::Moved
        );
        assert_eq!(e.as_str(), "ne");
    }

    #[test]
    fn sanitize_and_byte_limit_preserve_whole_graphemes() {
        let mut e = LineEdit::new().with_max_bytes(8);
        assert_eq!(
            e.paste("ab\u{1b}[31m\u{202e}👍🏽zz\nsecond"),
            EditOutcome::Changed
        );
        // Wait: "ab[31m" is 6 bytes, "👍🏽" is 8 bytes (exceeds remaining 2 bytes) -> dropped whole.
        assert_eq!(e.as_str(), "ab[31m");

        let mut e2 = LineEdit::new().with_max_bytes(10);
        // "👍🏽" is 8 bytes; adding 'x' + "😀"(4 bytes) leaves 'x' and drops whole "😀".
        e2.insert("👍🏽x😀");
        assert_eq!(e2.as_str(), "👍🏽x");
    }

    #[test]
    fn horizontal_scroll_wide_chars_and_click_placement() {
        let mut e = LineEdit::with_text("aあいうb");
        // Widths: a(1), あ(2), い(2), う(2), b(1) = 8 cols. Viewport = 4 cols.
        // Caret at end: leading `…` (1) + "うb" (3) = 4 cols, cursor at col 4.
        let v = e.view(4, false);
        assert_eq!(v.text, "…うb");
        assert_eq!(v.cursor_col, 4);

        // Move left onto 'b' (col 7), 'う' (col 5), 'い' (col 3), 'あ' (col 1), 'a' (col 0).
        e.left(); // on 'b' (col 7)
        let v = e.view(4, false);
        assert_eq!((v.text.as_str(), v.cursor_col), ("…うb", 3));
        e.left(); // on 'う' (col 5)
        let v = e.view(4, false);
        assert_eq!((v.text.as_str(), v.cursor_col), ("…うb", 1));
        e.left(); // on 'い' (col 3) -> "…い…" (1 + 2 + 1 = 4 cols)
        let v = e.view(4, false);
        assert_eq!((v.text.as_str(), v.cursor_col), ("…い…", 1));
        e.left(); // on 'あ' (col 1) -> "…あ…" (1 + 2 + 1 = 4 cols)
        let v = e.view(4, false);
        assert_eq!((v.text.as_str(), v.cursor_col), ("…あ…", 1));
        e.left(); // on 'a' (col 0) -> "aあ…" (1 + 2 + 1 = 4 cols)
        let v = e.view(4, false);
        assert_eq!((v.text.as_str(), v.cursor_col), ("aあ…", 0));

        // Click on the trailing `…` (rel_col 3 of "aあ…" at scroll_col=0 => col 3, before 'い').
        assert_eq!(e.place(3, false), EditOutcome::Moved);
        e.insert("X");
        assert_eq!(e.as_str(), "aあXいうb");

        // Zero-width viewport never panics.
        let v0 = e.view(0, false);
        assert_eq!((v0.text.as_str(), v0.cursor_col), ("", 0));
    }

    #[test]
    fn horizontal_scroll_ellipsis_start_middle_end_wide_and_emoji() {
        // 40-char ASCII address in a 21-col viewport (matches the 41-col login form).
        let addr = "https://local-homeserver.example.org:443";
        assert_eq!(addr.len(), 40);
        let mut e = LineEdit::with_text(addr);

        // Caret at end: leading `…` + last 20 chars, no trailing `…`.
        let v = e.view(21, false);
        assert_eq!(v.text, "…rver.example.org:443");
        assert_eq!(v.text, format!("…{}", &addr[20..]));
        assert_eq!(crate::text::width(&v.text), 21);
        assert_eq!(v.cursor_col, 21);

        // Caret at start: first 20 chars + trailing `…`, no leading `…`.
        e.home();
        let v = e.view(21, false);
        assert_eq!(v.text, format!("{}…", &addr[..20]));
        assert_eq!(crate::text::width(&v.text), 21);
        assert_eq!(v.cursor_col, 0);

        // Caret in the middle (byte 20): both leading and trailing `…`.
        for _ in 0..20 {
            e.right();
        }
        let v = e.view(21, false);
        assert!(v.text.starts_with('…') && v.text.ends_with('…'));
        assert_eq!(crate::text::width(&v.text), 21);
        assert_eq!(v.text, format!("…{}…", &addr[2..21]));
        assert_eq!(v.cursor_col, 19);

        // Clicking inside a leading-ellipsis view maps past the `…` column.
        // rel_col 1 is byte 2 ('t'), rel_col 3 is byte 4 ('s').
        assert_eq!(e.place(3, false), EditOutcome::Moved);
        assert_eq!(e.cursor(), 4);

        // Multi-codepoint emoji and CJK wide graphemes keep the full grapheme visible.
        let mut emoji = LineEdit::with_text("a👍🏽b👨‍👩‍👧‍👦cあd");
        // Widths: a(1), 👍🏽(2), b(1), 👨‍👩‍👧‍👦(2), c(1), あ(2), d(1) = 10 cols.
        // Viewport = 5 cols:
        // At end (col 10): max_start_idx at 'c' (col 6, tail 4 -> 1+4=5) -> "…cあd"
        let v = emoji.view(5, false);
        assert_eq!(v.text, "…cあd");
        assert_eq!(v.cursor_col, 5);
        assert!(crate::text::width(&v.text) <= 5);

        // Caret at start (col 0): budget 4 -> "a👍🏽b…" (1+2+1+1 = 5 cols).
        emoji.home();
        let v = emoji.view(5, false);
        assert_eq!(v.text, "a👍🏽b…");
        assert_eq!(v.cursor_col, 0);

        // Move right onto 👨‍👩‍👧‍👦 (idx 3, col 4, width 2): must keep the whole ZWJ emoji visible
        // between `…` markers ("…b👨‍👩‍👧‍👦…", widths 1+1+2+1 = 5 cols, cursor_col = 2).
        emoji.right(); // 👍🏽
        emoji.right(); // b
        emoji.right(); // 👨‍👩‍👧‍👦
        let v = emoji.view(5, false);
        assert_eq!(v.text, "…b👨‍👩‍👧‍👦…");
        assert_eq!(v.cursor_col, 2);
        assert_eq!(crate::text::width(&v.text), 5);

        // Ultra-narrow viewports (1, 2, 3 cols) never drop the wide grapheme under the caret.
        let v3 = emoji.view(3, false);
        assert_eq!(v3.text, "…👨‍👩‍👧‍👦");
        assert_eq!(v3.cursor_col, 1);
        let v2 = emoji.view(2, false);
        assert_eq!(v2.text, "👨‍👩‍👧‍👦");
        assert_eq!(v2.cursor_col, 0);
        let v1 = emoji.view(1, false);
        assert!(crate::text::width(&v1.text) <= 1);
    }

    #[test]
    fn masked_view_and_secret_debug() {
        let mut s = LineEdit::secret();
        s.insert("paß👍🏽w"); // 5 graphemes, >5 UTF-8 bytes
        assert_eq!(format!("{s:?}"), "LineEdit(\"<redacted>\")");
        assert!(!format!("{s:?}").contains("pa"));
        assert!(!format!("{s:?}").contains('5'));
        // What is typed into an ordinary field is private too.
        let plain = LineEdit::with_text("#secret:example.org");
        assert_eq!(format!("{plain:?}"), "LineEdit(19 bytes)");

        // 5 graphemes in a 3-col viewport: leading `…` + 2 bullets ("👍🏽", 'w').
        let v = s.view(3, true);
        assert_eq!(v.text, "…••");
        assert_eq!(v.cursor_col, 3);

        s.left();
        s.left(); // on "👍🏽" (grapheme index 3)
        let v = s.view(3, true);
        assert_eq!(v.text, "…••");
        assert_eq!(v.cursor_col, 1);

        // Click on the 0th bullet after leading `…` (rel_col = 1, scroll_col = 3) -> before "👍🏽" -> no move.
        // Click on the 2nd bullet (rel_col = 2, col 4) -> before 'w' -> moves.
        assert_eq!(s.place(1, true), EditOutcome::Ignored);
        assert_eq!(s.place(2, true), EditOutcome::Moved);
        s.insert("!");
        assert_eq!(s.as_str(), "paß👍🏽!w");
    }
}
