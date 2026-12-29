use super::{ROOMS_SETTLE, RoomsDue};

/// A sync brings several changes of the room list at once: they are summarized once
/// together, [`ROOMS_SETTLE`] after the first, which later ones do not put off. The
/// first rooms after a start are listed at once.
#[test]
fn changes_of_the_room_list_close_together_are_summarized_once() {
    let ms = std::time::Duration::from_millis;
    let start = crate::time::Instant::now();
    let mut due = RoomsDue::default();
    // Before the first rooms, a change waits as any does; its summary, of no rooms
    // yet, is not the first list.
    due.soon(start);
    assert_eq!(due.at, Some(start + ROOMS_SETTLE));
    due.made();
    assert_eq!(due.at, None);
    due.soon(start + ms(40));
    // The first rooms: at once, also with a change waiting, and nothing waits after it.
    assert!(due.rooms_came(start + ms(45)));
    due.made();
    assert_eq!(due.at, None);
    // Then rooms, a count, someone ignored: one summary for them all.
    assert!(!due.rooms_came(start + ms(100)));
    due.soon(start + ms(110));
    assert!(!due.rooms_came(start + ms(125)));
    assert_eq!(due.at, Some(start + ms(100) + ROOMS_SETTLE));
    due.made();
    assert_eq!(due.at, None);
    // The next change waits anew.
    due.soon(start + ms(200));
    assert_eq!(due.at, Some(start + ms(200) + ROOMS_SETTLE));
}
