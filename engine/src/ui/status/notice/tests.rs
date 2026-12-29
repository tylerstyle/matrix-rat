use super::{Wrapped, wrap_items, wrap_pieces, wrap_two_lines};
use crate::theme::Role;
use crate::ui::hit::HitId;
use crate::ui::status::fit::Piece;
use crate::ui::status::items::Item;

const REMINDER: HitId = HitId::ReminderDue;

fn item(long: &str, short: &str, hit: Option<HitId>) -> Item {
    let segs = |text: &str| vec![(text.to_owned(), Role::Banner)];
    Item {
        long: segs(long),
        short: segs(short),
        hit,
    }
}

fn items() -> Vec<Item> {
    vec![
        item("do not disturb", "DND", None),
        item("1 reminder due", "1 due", Some(REMINDER)),
        item("session not saved", "session not saved", None),
    ]
}

/// The rows, and what is clicked on them.
fn clicked(wrapped: &Wrapped) -> Vec<String> {
    let words = |hit: &super::WrappedHit| -> String {
        let line = wrapped.lines[hit.line].chars();
        line.skip(hit.col.into()).take(hit.width.into()).collect()
    };
    wrapped.hits.iter().map(words).collect()
}

#[test]
fn an_item_that_does_not_fit_begins_the_second_row() {
    let wrapped = wrap_items(items(), 40, 2);
    assert_eq!(
        wrapped.lines,
        ["do not disturb  1 reminder due", "session not saved"]
    );
    assert_eq!(clicked(&wrapped), ["1 reminder due"]);
    // On the second row it is still its own words that are clicked.
    let wrapped = wrap_items(items(), 36, 2);
    assert_eq!(
        wrapped.lines,
        ["do not disturb  1 reminder due", "session not saved"]
    );
    let wrapped = wrap_items(items(), 30, 2);
    assert_eq!(
        wrapped.lines,
        ["do not disturb  1 due", "session not saved"]
    );
    assert_eq!(clicked(&wrapped), ["1 due"]);
}

#[test]
fn the_short_words_are_for_where_the_long_ones_would_be_cut() {
    // 49 columns, and a blank one at each end.
    let long = "do not disturb  1 reminder due  session not saved";
    assert_eq!(wrap_items(items(), 51, 1).lines, [long]);
    let short = "do not disturb  1 due  session not saved";
    assert_eq!(wrap_items(items(), 50, 1).lines, [short]);
}

#[test]
fn an_item_wider_than_the_line_goes_on_in_the_next_row() {
    let long = [item("fetching missed messages", "", Some(REMINDER))].map(Piece::long);
    let (wrapped, whole) = wrap_pieces(&long, 20, 2);
    assert_eq!(wrapped.lines, ["fetching missed", "messages"]);
    assert_eq!(clicked(&wrapped), ["fetching missed", "messages"]);
    assert!(whole);
    let (wrapped, whole) = wrap_pieces(&long, 20, 1);
    assert_eq!(wrapped.lines, ["fetching missed m…"]);
    assert!(!whole);
}

/// What comes after it, as a note or the button of a crash, would have no room at all.
#[test]
fn an_item_wider_than_the_line_leaves_the_second_row_to_the_next_one() {
    let offline = || item("○ offline", "○ offline", None);
    let unsaved = item("session not saved", "session not saved", None);
    let (wrapped, whole) = wrap_pieces(&[offline(), unsaved].map(Piece::short), 10, 2);
    assert_eq!(wrapped.lines, ["○ offli…", "session…"]);
    assert!(!whole);

    let crashed = item("", "Crashed  View ", Some(HitId::CrashNoteView));
    let (wrapped, _) = wrap_pieces(&[offline(), crashed].map(Piece::short), 10, 2);
    assert_eq!(wrapped.lines, ["○ offli…", "Crashed…"]);
    assert_eq!(clicked(&wrapped), ["Crashed…"]);

    // An item without words takes no row.
    let nothing = item("", "", None);
    let (wrapped, _) = wrap_pieces(&[offline(), nothing].map(Piece::short), 9, 2);
    assert_eq!(wrapped.lines, ["○", "offline"]);
}

/// Rather than cut on the second row, it begins on the first one, beside what is there.
#[test]
fn the_last_item_goes_on_in_the_second_row_where_it_is_whole_then() {
    let note = || {
        item(
            "session not saved: trying again",
            "session not saved: trying again",
            None,
        )
    };
    let due = || item("1 reminder due", "1 due", Some(REMINDER));
    let wrapped = wrap_items(vec![due(), note()], 25, 2);
    assert_eq!(
        wrapped.lines,
        ["1 reminder due  session", "not saved: trying again"]
    );
    assert_eq!(clicked(&wrapped), ["1 reminder due"]);
    // Where even so it is not whole, it has the second row to itself.
    let wrapped = wrap_items(vec![due(), note()], 20, 2);
    assert_eq!(wrapped.lines, ["1 due", "session not saved…"]);

    let quiet = item("do not disturb", "do not disturb", Some(REMINDER));
    let wrapped = wrap_items(vec![item("● 0:07", "● 0:07", None), quiet], 13, 2);
    assert_eq!(wrapped.lines, ["● 0:07  do", "not disturb"]);
    assert_eq!(clicked(&wrapped), ["do", "not disturb"]);
}

#[test]
fn items_are_said_shorter_from_the_last_one_on() {
    let all = || items().into_iter().take(2).collect::<Vec<_>>();
    assert_eq!(wrap_items(all(), 25, 1).lines, ["do not disturb  1 due"]);
    assert_eq!(wrap_items(all(), 13, 1).lines, ["DND  1 due"]);
    // Two rows have room for more.
    assert_eq!(
        wrap_items(all(), 16, 2).lines,
        ["do not disturb", "1 reminder due"]
    );
}

/// The blank at the end of a button has no row of its own.
#[test]
fn a_button_that_only_lacks_its_last_column_is_not_cut() {
    let crashed = [item("", "Crashed  View ", Some(HitId::CrashNoteView))];
    let (wrapped, whole) = wrap_pieces(&crashed.map(Piece::short), 15, 2);
    assert_eq!(wrapped.lines, ["Crashed  View"]);
    assert!(whole);
}

/// Cut or not, it is the same letters where only the blank before "…" goes.
#[test]
fn a_text_says_whether_it_was_cut() {
    for (room, rows, lines, whole) in [
        (3, 1, vec!["▶ …"], true),
        (2, 1, vec!["▶…"], false),
        (2, 2, vec!["▶", "…"], true),
    ] {
        let (said, all) = wrap_two_lines("▶ …", room, rows);
        assert_eq!(
            (said, all),
            (lines.iter().map(|line| (*line).to_owned()).collect(), whole)
        );
    }
    let (_, whole) = wrap_two_lines("one two three", 5, 2);
    assert!(!whole);
    let playing = [item("▶ voice loading…", "▶ …", Some(HitId::StatusPlayback))];
    let (wrapped, whole) = wrap_pieces(&playing.map(Piece::short), 4, 1);
    assert_eq!(wrapped.lines, ["▶…"]);
    assert!(!whole);
}
