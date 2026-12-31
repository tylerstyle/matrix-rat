//! How a hint is wrapped; and that a question can be read beside its row, or is withdrawn where it
//! has no room, in windows of 8 to 48 columns and 2 to 8 rows.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::manage::confirm_keys;

/// A newline or a tab in a hint ends a word as a space does, and no blank line and no
/// orphan comes of it.
#[test]
fn a_hint_is_wrapped_at_its_words_whatever_stands_between_them() {
    assert_eq!(
        wrap_words("one\ttwo\nthree  four", 9),
        ["one two", "three", "four"]
    );
    assert_eq!(
        wrap_words("\n one\ttwo\r\n\nthree four\n", 40),
        ["one two three four"]
    );
    // What is wider than a line by itself is split, and what follows goes on its last.
    assert_eq!(
        wrap_words("ab abcdefghij\nc", 4),
        ["ab", "abcd", "efgh", "ij c"]
    );
    assert_eq!(wrap_words("", 9), [""]);
    assert_eq!(wrap_words("\t\n ", 9), [""]);
}

/// A question that is open can be read, on the last rows or right above its own row,
/// which is in sight to be pressed again. It is withdrawn only where neither place has
/// the rows for it.
#[test]
fn a_question_can_be_read_beside_its_row_at_every_size() {
    const WIDEST: u16 = 48;
    const HIGHEST: u16 = 8;
    let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
    let backend = TestBackend::new(WIDEST, HIGHEST);
    let mut terminal = Terminal::new(backend).unwrap();
    for prompt in [
        "Click again to start one, Esc to stay · no chat with Bob yet; they get an invitation",
        "Del again to remove, Esc to keep · Bob will be out of the room",
        "Confirm unignore, Esc to stay · Bob's messages will show again",
        "Enter again to leave, Esc to stay",
    ] {
        let keys = confirm_keys(prompt);
        for (room, height) in (8..=WIDEST).flat_map(|w| (2..=HIGHEST).map(move |h| (w, h))) {
            let rows = 0..height;
            for (row, blank) in rows.flat_map(|row| [(row, 0), (row, row.min(1))]) {
                // What the list has below the row, from nothing to more than fits.
                for below in [0, 1, 2, 3, 9] {
                    let stay = Stay {
                        row,
                        first: if blank > 0 { 0 } else { 3 },
                        blank,
                    };
                    let line = stay.first + usize::from(row - blank);
                    let total = line + 1 + below;
                    let at = format!("{room}x{height}, {stay:?} of {total}, {prompt}");
                    let list = (line, stay.first, total);
                    let Some((stayed, words)) = ask(prompt, room.into(), height, Some(stay), list)
                    else {
                        let needed = wrap_words(keys, room.into()).len();
                        let side = usize::from(row.max(height - row - 1));
                        assert!(needed + 1 > side.min(MOST_HINT_ROWS), "withdrawn: {at}");
                        continue;
                    };
                    assert_eq!(stayed, stay, "{at}");
                    assert!(usize::from(row) < words.listed, "{at}");
                    let on = words.rows();
                    assert!(on.end == height || on.end == row, "a gap: {on:?}, {at}");
                    assert!(!on.contains(&row), "covered: {on:?}, {at}");
                    // Above its row, the sign stands wherever the list goes on.
                    if on.end == row && words.listed < usize::from(height) {
                        let shown = stay.first + words.listed - usize::from(blank);
                        assert_eq!(words.more, more_after(shown, total), "{at}");
                    }
                    let inner = Rect::new(0, 0, room, height);
                    let drawn = terminal
                        .draw(|frame| draw_words(frame, &theme, inner, &words, Role::Error))
                        .unwrap();
                    let text: Vec<String> = on
                        .map(|y| (0..room).map(|x| drawn.buffer[(x, y)].symbol()).collect())
                        .collect();
                    let text = text.join(" ");
                    let text: Vec<&str> = text.split_whitespace().collect();
                    let read = text.join(" ");
                    assert!(read.starts_with(keys), "{read:?}, {at}");
                }
            }
        }
    }
}
