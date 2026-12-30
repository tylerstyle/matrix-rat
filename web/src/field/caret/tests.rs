use super::{FieldSelection, byte_to_utf16, collapsed_caret, field_selection_state, utf16_to_byte};

#[test]
fn only_a_collapsed_selection_is_a_caret() {
    // Collapsed: at the start, in the middle, at the end.
    assert_eq!(collapsed_caret("aa\nbb", Some(0), Some(0)), Some(0));
    assert_eq!(collapsed_caret("aa\nbb", Some(2), Some(2)), Some(2));
    assert_eq!(collapsed_caret("aa\nbb", Some(5), Some(5)), Some(5));
    // A range (Android's long press selects a word) moves nothing.
    assert_eq!(collapsed_caret("aa\nbb", Some(0), Some(2)), None);
    assert_eq!(collapsed_caret("aa\nbb", Some(3), Some(5)), None);
    // UTF-16 units to bytes: the surrogate pair is two units and four bytes.
    assert_eq!(collapsed_caret("a🐀b", Some(3), Some(3)), Some(5));
    // Unknown bounds (a control without selection) are no caret.
    assert_eq!(collapsed_caret("aa", None, Some(1)), None);
    assert_eq!(collapsed_caret("aa", Some(1), None), None);
    assert_eq!(collapsed_caret("aa", None, None), None);
}

#[test]
fn field_selection_state_handles_ascii_emoji_collapsed_and_none() {
    assert_eq!(
        field_selection_state("hello world here", Some(6), Some(11)),
        Some(FieldSelection::Range(6, 11))
    );
    // Swapped bounds normalize cleanly.
    assert_eq!(
        field_selection_state("hello world here", Some(11), Some(6)),
        Some(FieldSelection::Range(6, 11))
    );
    // Multi-byte astral emoji: 😀 is 2 UTF-16 code units and 4 UTF-8 bytes.
    assert_eq!(
        field_selection_state("a😀b", Some(1), Some(3)),
        Some(FieldSelection::Range(1, 5))
    );
    assert_eq!(
        field_selection_state("a😀b", Some(3), Some(4)),
        Some(FieldSelection::Range(5, 6))
    );
    // Mid-surrogate bounds floor to the same grapheme -> collapsed caret.
    assert_eq!(
        field_selection_state("a😀b", Some(1), Some(2)),
        Some(FieldSelection::Caret(1))
    );
    // Collapsed carets and empty string.
    assert_eq!(
        field_selection_state("a😀b", Some(3), Some(3)),
        Some(FieldSelection::Caret(5))
    );
    assert_eq!(
        field_selection_state("", Some(0), Some(0)),
        Some(FieldSelection::Caret(0))
    );
    // Missing bounds return None.
    assert_eq!(field_selection_state("aa", None, Some(1)), None);
    assert_eq!(field_selection_state("aa", Some(1), None), None);
    assert_eq!(field_selection_state("aa", None, None), None);
}

#[test]
fn utf16_and_byte_caret_round_trip_on_grapheme_boundaries() {
    // ASCII
    assert_eq!(utf16_to_byte("hello", 0), 0);
    assert_eq!(utf16_to_byte("hello", 3), 3);
    assert_eq!(utf16_to_byte("hello", 99), 5);
    assert_eq!(byte_to_utf16("hello", 3), 3);
    assert_eq!(byte_to_utf16("hello", 99), 5);

    // Multi-byte BMP (ü = 2 UTF-8 bytes, 1 UTF-16 unit; 中 = 3 UTF-8 bytes, 1 UTF-16 unit)
    let bmp = "aü中b";
    assert_eq!(utf16_to_byte(bmp, 1), 1);
    assert_eq!(utf16_to_byte(bmp, 2), 3);
    assert_eq!(utf16_to_byte(bmp, 3), 6);
    assert_eq!(utf16_to_byte(bmp, 4), 7);
    assert_eq!(byte_to_utf16(bmp, 3), 2);
    assert_eq!(byte_to_utf16(bmp, 6), 3);
    // Mid-char byte offset floors cleanly instead of panicking.
    assert_eq!(byte_to_utf16(bmp, 2), 1);

    // Astral emoji: 😀 is 4 UTF-8 bytes and 2 UTF-16 code units (surrogate pair).
    let emoji = "a😀b";
    assert_eq!(utf16_to_byte(emoji, 1), 1);
    // Mid-surrogate offset (2) floors to start of 😀 (byte 1).
    assert_eq!(utf16_to_byte(emoji, 2), 1);
    assert_eq!(utf16_to_byte(emoji, 3), 5);
    assert_eq!(utf16_to_byte(emoji, 4), 6);
    assert_eq!(byte_to_utf16(emoji, 5), 3);

    // Combining mark: "e\u{0301}" is one grapheme (2 UTF-16 units, 3 UTF-8 bytes).
    let combined = "e\u{0301}x";
    assert_eq!(utf16_to_byte(combined, 1), 0); // floors inside grapheme
    assert_eq!(utf16_to_byte(combined, 2), 3);
    assert_eq!(byte_to_utf16(combined, 3), 2);

    // ZWJ family emoji: single grapheme cluster across multiple code points.
    let family = "x👨\u{200d}👩\u{200d}👧y";
    let family_end = family.len() - 1;
    // Mid-ZWJ UTF-16 offset floors to start of the grapheme (byte 1).
    assert_eq!(utf16_to_byte(family, 3), 1);
    assert_eq!(
        utf16_to_byte(family, byte_to_utf16(family, family_end)),
        family_end
    );
}
