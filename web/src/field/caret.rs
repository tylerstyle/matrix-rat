//! Where the caret is. The browser counts in UTF-16 units, the app in bytes of UTF-8 and only between
//! whole characters as they are seen.

use matrix_rat_engine::engine::floor_grapheme;

/// Converts a DOM UTF-16 code-unit offset (`selectionStart`) into a UTF-8 byte offset in
/// `text`, floored to a grapheme cluster boundary.
pub fn utf16_to_byte(text: &str, utf16_offset: u32) -> usize {
    if utf16_offset == 0 || text.is_empty() {
        return 0;
    }
    let mut units: u32 = 0;
    let mut raw_byte = text.len();
    for (idx, ch) in text.char_indices() {
        let next = units.saturating_add(ch.len_utf16() as u32);
        if next > utf16_offset {
            // Offset fell in the middle of a surrogate pair: floor to this char's start.
            raw_byte = idx;
            break;
        }
        units = next;
        if units == utf16_offset {
            raw_byte = idx + ch.len_utf8();
            break;
        }
    }
    floor_grapheme(text, raw_byte)
}

/// Converts an engine UTF-8 byte offset in `text` into a DOM UTF-16 code-unit offset
/// suitable for `setSelectionRange`.
pub fn byte_to_utf16(text: &str, byte_offset: usize) -> u32 {
    let mut end = byte_offset.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut units: usize = 0;
    for ch in text[..end].chars() {
        units = units.saturating_add(ch.len_utf16());
    }
    u32::try_from(units).unwrap_or(u32::MAX)
}

/// The caret a DOM selection `(start, end)` (UTF-16 code units) stands for, as a
/// grapheme-aligned UTF-8 byte offset, only while the selection is collapsed. A range
/// (Android's long press selects a word) gives `None`: the engine's caret stays where it
/// was, for the next insert at it, instead of jumping to the range's start.
pub fn collapsed_caret(text: &str, start: Option<u32>, end: Option<u32>) -> Option<usize> {
    let (start, end) = (start?, end?);
    (start == end).then(|| utf16_to_byte(text, start))
}

/// Selection state read from a native HTML text control (`selectionStart`/`selectionEnd`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldSelection {
    Caret(usize),
    Range(usize, usize),
}

/// Converts DOM UTF-16 `(start, end)` selection bounds on `value` into a
/// grapheme-aligned [`FieldSelection`].
pub fn field_selection_state(
    value: &str,
    start: Option<u32>,
    end: Option<u32>,
) -> Option<FieldSelection> {
    let (s, e) = (start?, end?);
    let (lo, hi) = if s <= e { (s, e) } else { (e, s) };
    let a = utf16_to_byte(value, lo);
    let b = utf16_to_byte(value, hi);
    if a == b {
        Some(FieldSelection::Caret(a))
    } else {
        Some(FieldSelection::Range(a, b))
    }
}

/// The caret (UTF-16) the value sync puts into a control with `setSelectionRange`, or
/// `None` to leave its selection alone. `current` is the control's value before the sync
/// and `selection` its selection then (`(None, None)` when not read); `text` and
/// `cursor` are the app's. The app's caret goes after a new value, and over a collapsed
/// caret elsewhere in the same text (a click into the drawn composer), never over a
/// range the user selected, and never unless `may_set_caret`
/// ([`super::FieldFocusPlan::may_set_caret`]).
pub fn caret_for_value_sync(
    may_set_caret: bool,
    current: &str,
    selection: (Option<u32>, Option<u32>),
    text: &str,
    cursor: usize,
) -> Option<u32> {
    if !may_set_caret {
        return None;
    }
    if current != text {
        return Some(byte_to_utf16(text, cursor));
    }
    match selection {
        (Some(start), Some(end)) if start == end && utf16_to_byte(current, start) != cursor => {
            Some(byte_to_utf16(text, cursor))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;
