use super::{Piece, fit, pack, total};
use crate::theme::Role;
use crate::ui::status::items::Item;

fn item(long: &str, short: &str) -> Item {
    let segs = |text: &str| vec![(text.to_owned(), Role::Banner)];
    Item {
        long: segs(long),
        short: segs(short),
        hit: None,
    }
}

fn words(pieces: &[Piece]) -> Vec<&str> {
    pieces
        .iter()
        .map(|piece| piece.segs[0].0.as_str())
        .collect()
}

#[test]
fn items_are_said_shorter_from_the_last_on_until_all_fit() {
    let fitted = |room| {
        let items = vec![item("first long", "1st"), item("second long", "2nd")];
        fit(items, room)
    };
    for (room, said) in [
        (23, ["first long", "second long"]),
        (22, ["first long", "2nd"]),
        (15, ["first long", "2nd"]),
        (14, ["1st", "2nd"]),
        (3, ["1st", "2nd"]),
    ] {
        assert_eq!(words(&fitted(room)), said, "{room} columns");
    }
    // That it is still too much is for the caller to see.
    assert_eq!(total(&fitted(3)), 8);
}

#[test]
fn what_does_not_fit_is_left_out_but_the_first_is_cut() {
    let packed = |room| {
        pack(
            fit(vec![item("first", "first"), item("2nd", "2nd")], room),
            room,
        )
    };
    assert_eq!(words(&packed(10)), ["first", "2nd"]);
    assert_eq!(words(&packed(9)), ["first"]);
    assert_eq!(words(&packed(4)), ["fir…"]);
    for room in 1..12 {
        assert!(total(&packed(room)) <= room, "{room} columns");
    }
}
