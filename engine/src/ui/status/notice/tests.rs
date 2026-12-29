use super::{Wrapped, wrap_items, wrap_pieces};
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
    assert_eq!(wrapped.lines, ["DND  1 due", "session not saved"]);
    assert_eq!(clicked(&wrapped), ["1 due"]);
}

#[test]
fn the_short_words_are_for_where_the_long_ones_would_be_cut() {
    // 49 columns, and a blank one at each end.
    let long = "do not disturb  1 reminder due  session not saved";
    assert_eq!(wrap_items(items(), 51, 1).lines, [long]);
    let short = "DND  1 due  session not saved";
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
