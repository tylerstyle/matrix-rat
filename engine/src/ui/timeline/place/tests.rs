use std::ops::Range;

use ratatui::text::Line;

use super::{Anchor, place_view};
use crate::app::TimelineState;
use crate::model::{Message, MsgKind};
use crate::ui::timeline::row::Row;

/// A room as it is laid out.
struct Laid {
    messages: Vec<Message>,
    rows: Vec<Row>,
}

/// Lays out messages: the id of each, and how many rows it takes. Over each stands one row more that
/// is of the message, but does not select it (as a day line is, or a gap).
fn laid(of: &[(&str, usize)]) -> Laid {
    let mut rows = Vec::new();
    for (i, (_, height)) in of.iter().enumerate() {
        rows.push(Row {
            source: i,
            ..Row::plain(Line::default(), None)
        });
        rows.extend((0..*height).map(|_| Row::plain(Line::default(), Some(i))));
    }
    let messages = of
        .iter()
        .map(|(id, _)| Message {
            id: (*id).to_owned(),
            kind: if *id == "new" {
                MsgKind::ReadMarker
            } else {
                MsgKind::Text
            },
            ..Message::default()
        })
        .collect();
    Laid { messages, rows }
}

impl Laid {
    /// Places the view, `height` rows high, and gives the rows it shows.
    fn place(&self, view: &mut TimelineState, height: usize, covered: usize) -> Range<usize> {
        let top = place_view(view, &self.rows, &self.messages, height, covered);
        assert_eq!(top + view.scroll, self.rows.len().saturating_sub(height));
        top..(top + height).min(self.rows.len())
    }

    fn index(&self, id: &str) -> usize {
        self.messages.iter().position(|m| m.id == id).unwrap()
    }
}

/// A view that is to show the message `id`.
fn showing(room: &Laid, id: &str) -> TimelineState {
    TimelineState {
        selected: Some(room.index(id)),
        reveal_selected: true,
        ..TimelineState::default()
    }
}

/// What the drawing does when a room was laid out again: the row that was at the bottom of the view is
/// there again. Gives which message it is of, and how many rows of that come after it.
fn held(before: &Laid, after: &Laid, view: &mut TimelineState, height: usize) -> (String, usize) {
    let shown = before.place(view, height, 0);
    let anchor = Anchor::at(shown.end - 1, &before.rows, &before.messages, view.scroll).unwrap();
    if let Some(scroll) = anchor.hold(&after.rows, &after.messages, view.scroll) {
        view.scroll = scroll;
    }
    let shown = after.place(view, height, 0);
    let bottom = after.rows[shown.end - 1].source;
    let below = after.rows[shown.end..]
        .iter()
        .take_while(|row| row.source == bottom)
        .count();
    (after.messages[bottom].id.clone(), below)
}

#[test]
fn a_view_at_the_end_shows_the_newest_message_whatever_comes_and_however_high_it_is() {
    let mut view = TimelineState::default();
    let room = laid(&[("a", 3), ("b", 3), ("c", 3)]);
    assert_eq!(room.place(&mut view, 5, 0), 7..12);
    // One message more, a lower window (a phone's keyboard), a higher one, one with room for all.
    let more = laid(&[("a", 3), ("b", 3), ("c", 3), ("d", 2)]);
    assert_eq!(more.place(&mut view, 5, 0), 10..15);
    assert_eq!(more.place(&mut view, 2, 0), 13..15);
    assert_eq!(more.place(&mut view, 9, 0), 6..15);
    assert!(view.view_full && !view.at_top);
    assert_eq!(more.place(&mut view, 20, 0), 0..15);
    assert!(!view.view_full && view.at_top);
    assert_eq!(view.scroll, 0);
}

#[test]
fn a_window_that_gets_lower_keeps_the_selected_message_in_view() {
    // The rows of `b` are 4 and 5.
    let room = laid(&[("a", 2), ("b", 2), ("c", 2), ("d", 2), ("e", 2)]);
    let mut view = showing(&room, "b");
    assert_eq!(room.place(&mut view, 9, 0), 4..13);
    // The drawing notes that it was in view.
    view.selected_in_view = true;
    view.scroll = 4;
    assert_eq!(room.place(&mut view, 9, 0), 2..11);
    assert_eq!(room.place(&mut view, 3, 0), 4..7);
    // Only once: scrolled away from it afterwards, the view stays away.
    view.scroll = 0;
    assert_eq!(room.place(&mut view, 3, 0), 12..15);
}

#[test]
fn another_height_does_not_pull_the_view_to_a_selected_message_out_of_sight() {
    let room = laid(&[("a", 2), ("b", 2), ("c", 2), ("d", 2), ("e", 2)]);
    let mut view = TimelineState {
        selected: Some(0),
        page: 9,
        ..TimelineState::default()
    };
    assert_eq!(room.place(&mut view, 3, 0), 12..15);
    // Nor does the first frame, which has no height before it.
    let mut view = TimelineState {
        selected: Some(0),
        selected_in_view: true,
        ..TimelineState::default()
    };
    assert_eq!(room.place(&mut view, 3, 0), 12..15);
}

#[test]
fn a_window_that_gets_higher_shows_nothing_over_the_oldest_message() {
    let room = laid(&[("a", 4), ("b", 4)]);
    let mut view = TimelineState {
        scroll: 7,
        page: 3,
        ..TimelineState::default()
    };
    assert_eq!(room.place(&mut view, 3, 0), 0..3);
    assert_eq!(room.place(&mut view, 8, 0), 0..8);
    assert_eq!(view.scroll, 2);
}

#[test]
fn a_message_to_be_shown_comes_into_view_by_the_shortest_way() {
    let room = laid(&[("a", 2), ("b", 2), ("c", 2), ("d", 2), ("e", 2), ("f", 2)]);
    // Over the view: its first row is the first one in view.
    let mut view = showing(&room, "b");
    assert_eq!(room.place(&mut view, 6, 0), 4..10);
    // In view already: nothing moves.
    view.selected = Some(room.index("c"));
    view.reveal_selected = true;
    assert_eq!(room.place(&mut view, 6, 0), 4..10);
    // Under the view: its last row is the last one in view.
    view.selected = Some(room.index("e"));
    view.reveal_selected = true;
    assert_eq!(room.place(&mut view, 6, 0), 9..15);
    // Asked for once.
    assert!(!view.reveal_selected);
}

#[test]
fn a_message_that_is_higher_than_the_view_is_shown_from_its_first_row() {
    // The rows of `b` are 4 to 33.
    let room = laid(&[("a", 2), ("b", 30), ("c", 2), ("d", 2)]);
    // From under it, and from over it.
    let mut view = showing(&room, "b");
    assert_eq!(room.place(&mut view, 6, 0), 4..10);
    view.scroll = room.rows.len();
    view.reveal_selected = true;
    assert_eq!(room.place(&mut view, 6, 0), 4..10);
}

#[test]
fn a_message_that_was_found_is_shown_under_the_find_bar() {
    let room = laid(&[("a", 2), ("b", 2), ("c", 2), ("d", 2), ("e", 2), ("f", 2)]);
    // Row 7 is the first one of `c`, and four rows of the view lie under the bar.
    let mut view = showing(&room, "c");
    assert_eq!(room.place(&mut view, 8, 4), 3..11);
    // At the oldest message there is nothing more to scroll to.
    let mut view = showing(&room, "a");
    assert_eq!(room.place(&mut view, 8, 4), 0..8);
    // A window that is lower than the bar still shows a row of the message.
    let mut view = showing(&room, "c");
    assert_eq!(room.place(&mut view, 3, 4), 5..8);
}

#[test]
fn a_selected_message_that_takes_no_rows_or_is_gone_moves_nothing() {
    let room = laid(&[("a", 2), ("b", 0), ("c", 2), ("d", 2)]);
    for selected in [1, 17] {
        let mut view = TimelineState {
            selected: Some(selected),
            reveal_selected: true,
            scroll: 2,
            ..TimelineState::default()
        };
        assert_eq!(room.place(&mut view, 3, 0), 5..8);
    }
}

#[test]
fn the_new_line_goes_to_the_top_only_where_what_follows_does_not_fit() {
    // The line is row 12.
    let unread = |after: usize| laid(&[("a", 5), ("b", 5), ("new", 0), ("c", after)]);
    let opened = || TimelineState {
        reveal_unread: true,
        ..TimelineState::default()
    };
    let room = unread(20);
    let mut view = opened();
    assert_eq!(room.place(&mut view, 8, 0), 12..20);
    assert!(!view.reveal_unread);
    // With a message to be shown too, that one is in view.
    let mut view = TimelineState {
        selected: Some(room.index("a")),
        reveal_selected: true,
        ..opened()
    };
    assert_eq!(room.place(&mut view, 8, 0), 1..9);
    // What is new fits: the newest message is at the bottom.
    let mut view = opened();
    assert_eq!(unread(3).place(&mut view, 8, 0), 9..17);
    assert_eq!(view.scroll, 0);
    // There is no such line.
    let mut view = opened();
    let room = laid(&[("a", 5), ("b", 5)]);
    assert_eq!(room.place(&mut view, 8, 0), 4..12);
}

#[test]
fn older_messages_are_wanted_at_the_top_and_newer_ones_only_at_the_end_of_a_slice() {
    let room = laid(&[("a", 5), ("b", 5)]);
    let at = |scroll: usize, detached: bool, reached_end: bool| {
        let mut view = TimelineState {
            scroll,
            detached,
            reached_end,
            ..TimelineState::default()
        };
        room.place(&mut view, 4, 0);
        assert_eq!(view.want_older, view.at_top);
        (view.want_older, view.want_newer)
    };
    assert_eq!(at(0, false, false), (false, false));
    assert_eq!(at(7, false, false), (false, false));
    assert_eq!(at(8, false, false), (true, false));
    assert_eq!(at(100, false, false), (true, false));
    assert_eq!(at(0, true, false), (false, true));
    assert_eq!(at(1, true, false), (false, false));
    assert_eq!(at(0, true, true), (false, false));
}

#[test]
fn a_view_that_is_scrolled_up_stays_at_its_message_while_others_change() {
    let before = [("a", 4), ("b", 4), ("c", 4), ("d", 4), ("e", 4)];
    let room = laid(&before);
    // Rows 5 to 11 are in view: the last one is the first of `c`'s own, and three more come after it.
    let changed = |after: &[(&str, usize)]| {
        let mut view = TimelineState {
            scroll: 13,
            ..TimelineState::default()
        };
        held(&room, &laid(after), &mut view, 7)
    };
    let stays = ("c".to_owned(), 3);
    assert_eq!(changed(&before), stays);
    // Older messages come on top.
    let mut older = vec![("x", 9), ("y", 1)];
    older.extend(before);
    assert_eq!(changed(&older), stays);
    // New ones come at the end.
    let mut newer = before.to_vec();
    newer.extend([("f", 6), ("g", 1)]);
    assert_eq!(changed(&newer), stays);
    // One over the view gets higher (its picture came), then one under it; both get lower; both go.
    let of = |b, d| [("a", 4), ("b", b), ("c", 4), ("d", d), ("e", 4)];
    assert_eq!(changed(&of(17, 4)), stays);
    assert_eq!(changed(&of(4, 17)), stays);
    assert_eq!(changed(&of(1, 1)), stays);
    assert_eq!(changed(&[("a", 4), ("c", 4), ("e", 4)]), stays);
    // It gets higher itself: as many of its rows as before come after the last one in view.
    let of = |c| [("a", 4), ("b", 4), ("c", c), ("d", 4), ("e", 4)];
    assert_eq!(changed(&of(10)), stays);
    // It has fewer rows now than were under the view: the view ends with its first one.
    assert_eq!(changed(&of(1)), ("c".to_owned(), 1));
}

#[test]
fn what_the_user_scrolled_since_the_last_frame_counts() {
    let room = laid(&[("a", 4), ("b", 4), ("c", 4), ("d", 4)]);
    let after = laid(&[("a", 4), ("b", 4), ("c", 4), ("d", 4), ("e", 4)]);
    let hold = |from: usize, to: usize| {
        let bottom = room.rows.len() - 1 - from;
        let anchor = Anchor::at(bottom, &room.rows, &room.messages, from).unwrap();
        anchor.hold(&after.rows, &after.messages, to)
    };
    assert_eq!(hold(6, 6), Some(11));
    assert_eq!(hold(6, 9), Some(14));
    assert_eq!(hold(6, 1), Some(6));
    assert_eq!(hold(12, 0), Some(5));
}

#[test]
fn a_view_whose_message_is_gone_or_has_no_id_is_not_held() {
    let room = laid(&[("a", 4), ("", 4), ("c", 4)]);
    let at = |bottom| Anchor::at(bottom, &room.rows, &room.messages, 1);
    assert!(at(7).is_none());
    assert!(at(99).is_none());
    let anchor = at(12).unwrap();
    let hold = |after: Laid| anchor.hold(&after.rows, &after.messages, 1);
    assert_eq!(hold(laid(&[("a", 4), ("d", 4)])), None);
    // Nor by a message that is there and takes no rows.
    let mut hidden = laid(&[("a", 4), ("c", 0)]);
    hidden.rows.retain(|row| row.source == 0);
    assert_eq!(hold(hidden), None);
}

/// Every view of a few rooms, at every height: it is full where it can be, and the message that is to be
/// shown is in it, as much of it as fits.
#[test]
fn in_every_small_window_the_view_is_among_the_rows_and_shows_the_message_asked_for() {
    let rooms = [
        laid(&[("a", 1)]),
        laid(&[("a", 1), ("b", 6), ("c", 0), ("d", 1)]),
        laid(&[("a", 2), ("new", 0), ("b", 1), ("c", 9), ("d", 3)]),
    ];
    let mut tried = 0;
    for room in &rooms {
        let all = room.rows.len();
        for n in 0..(all + 2) * (all + 2) * room.messages.len() * 32 {
            let (n, selected) = (n / room.messages.len(), n % room.messages.len());
            let (n, asked) = (n / 32, n % 32);
            let (scroll, height) = (n / (all + 2), n % (all + 2) + 1);
            let mut view = TimelineState {
                scroll,
                page: if asked & 1 > 0 { height + 1 } else { 0 },
                selected: Some(selected),
                selected_in_view: asked & 2 > 0,
                reveal_selected: asked & 4 > 0,
                reveal_unread: asked & 8 > 0,
                ..TimelineState::default()
            };
            // The find bar is open in half of them.
            let covered = if asked & 16 > 0 { 4 } else { 0 };
            let shown = room.place(&mut view, height, covered);
            assert_eq!(shown.len(), height.min(all));
            let own = |n: &usize| room.rows[*n].msg == Some(selected);
            if asked & 4 > 0
                && let Some(first) = (0..all).find(own)
            {
                assert!(shown.contains(&first), "row {first} is not in {shown:?}");
                // It ends in view, or begins as far up as it can.
                let whole = shown.clone().filter(own).count() == (0..all).filter(own).count();
                assert!(
                    whole || shown.start + covered >= first,
                    "{first} in {shown:?}"
                );
            }
            tried += 1;
        }
    }
    assert!(tried > 40_000, "{tried}");
}
