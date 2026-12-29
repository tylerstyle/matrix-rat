use super::{Toast, wrap_toast};

const TOASTS: [&str; 6] = [
    "Sent",
    "Copied",
    "Copied ",
    "Saved to your downloads   ",
    "Alice: are you coming to the meeting this afternoon, or not?",
    "Alice: are you coming to the meeting this afternoon, or not?  ",
];

/// Every toast at every width, with a room to open and without one.
fn each(mut check: impl FnMut(&str, bool, usize, Toast)) {
    for text in TOASTS {
        for open_room in [false, true] {
            for full in 1..=80 {
                let toast = wrap_toast(text, open_room, full, 2).unwrap();
                check(text, open_room, full, toast);
            }
        }
    }
}

/// The line is first asked how many rows it needs, and is then drawn on so many.
#[test]
fn a_toast_is_drawn_as_it_was_measured() {
    each(|text, open_room, full, measured| {
        let rows = measured.lines.len() as u16;
        let drawn = wrap_toast(text, open_room, full, rows).unwrap();
        let what = |toast: Toast| (toast.lines, toast.pill_row, toast.truncated);
        assert_eq!(
            what(drawn),
            what(measured),
            "{text:?} at {full}, a room: {open_room}"
        );
    });
}

#[test]
fn a_toast_has_no_row_with_nothing_on_it() {
    each(|text, open_room, full, toast| {
        for (row, line) in toast.lines.iter().enumerate() {
            let pill = toast.pill_row == Some(row) && full >= 8;
            assert!(
                pill || !line.is_empty(),
                "{text:?} at {full}, a room: {open_room}: {:?}",
                toast.lines
            );
        }
    });
}

#[test]
fn a_toast_that_only_ends_in_blanks_is_not_cut() {
    for full in 8..=20 {
        for rows in [1, 2] {
            let toast = wrap_toast("Copied ", false, full, rows).unwrap();
            assert_eq!(toast.lines, ["Copied"], "{full} columns, {rows} rows");
            assert!(!toast.truncated);
        }
    }
}
