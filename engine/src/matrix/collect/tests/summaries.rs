//! What is unread, and the last messages asked for (`/catchup N`): which ones are taken, how many,
//! and with which names.

use super::{ban_and_member, line, namesakes};
use crate::collect::tests::said;
use crate::collect::{self, Cut};
use crate::matrix::collect::{Slot, last_text, unread_text};
use crate::model::Message;
use crate::time::Zone;

fn with_id(id: &str, sender: &str, body: &str) -> Slot {
    Slot {
        id: Some(id.to_owned()),
        line: false,
        message: Some(said(sender, body)),
    }
}

/// An event the app shows nothing of (of someone ignored, say).
fn hidden(id: &str) -> Slot {
    Slot {
        id: Some(id.to_owned()),
        line: false,
        message: None,
    }
}

#[test]
fn unread_is_what_comes_from_the_apps_new_line_on() {
    let slots = [
        with_id("$1", "Ann", "old"),
        with_id("$2", "Bob", "new one"),
        line(),
        with_id("$3", "Ann", "new two"),
    ];
    // The app's own line wins over the SDK's and over the read marker.
    let unread = unread_text(&slots, &[], Some("$2"), &["$3"], 50, &Zone::UTC);
    assert_eq!(
        unread.text,
        "[2026-11-20 14:03] Bob: new one\n[2026-11-20 14:03] Ann: new two\n"
    );
    assert_eq!(
        (unread.messages, unread.cut, unread.known),
        (2, false, true)
    );
}

#[test]
fn without_it_the_last_sign_of_reading_decides() {
    let slots = [
        with_id("$1", "Ann", "old"),
        line(),
        with_id("$2", "Bob", "new one"),
        with_id("$3", "Ann", "new two"),
    ];
    let unread = unread_text(&slots, &[], None, &["$1"], 50, &Zone::UTC);
    assert_eq!(unread.messages, 2);
    assert!(unread.known);
    assert!(unread.text.starts_with("[2026-11-20 14:03] Bob: new one\n"));
    // An event the app named but that is not there: the same.
    assert_eq!(
        unread_text(&slots, &[], Some("$9"), &[], 50, &Zone::UTC),
        unread
    );

    // No line (the SDK shows none): after the message the marker is at.
    let slots = [
        with_id("$1", "Ann", "old"),
        with_id("$2", "Bob", "read"),
        with_id("$3", "Ann", "new"),
    ];
    let unread = unread_text(&slots, &[], None, &["$2"], 50, &Zone::UTC);
    assert_eq!(unread.text, "[2026-11-20 14:03] Ann: new\n");
    assert!(unread.known && !unread.cut);
    // A read receipt further on than the read marker: what was read is read.
    assert_eq!(
        unread_text(&slots, &[], None, &["$1", "$2"], 50, &Zone::UTC),
        unread
    );
    assert_eq!(
        unread_text(&slots, &[], None, &["$2", "$1"], 50, &Zone::UTC),
        unread
    );
    // The marker at the newest message: nothing is unread, and that is known.
    let unread = unread_text(&slots, &[], None, &["$3"], 50, &Zone::UTC);
    assert_eq!(
        (unread.text.as_str(), unread.messages, unread.known),
        ("", 0, true)
    );
}

#[test]
fn a_marked_event_that_is_not_shown_still_marks_its_place() {
    let slots = [
        with_id("$1", "Ann", "old"),
        hidden("$2"),
        with_id("$3", "Bob", "new"),
    ];
    for unread in [
        unread_text(&slots, &[], None, &["$2"], 50, &Zone::UTC),
        unread_text(&slots, &[], Some("$2"), &[], 50, &Zone::UTC),
    ] {
        assert_eq!(unread.text, "[2026-11-20 14:03] Bob: new\n");
        assert!(unread.known);
    }
}

#[test]
fn where_reading_stopped_is_not_found_only_the_newest_are_taken_and_it_says_so() {
    let slots = [
        with_id("$1", "Ann", "one"),
        with_id("$2", "Bob", "two"),
        with_id("$3", "Ann", "three"),
    ];
    // The marker is at an event that is not among what is loaded.
    let unread = unread_text(&slots, &[], None, &["$0"], 2, &Zone::UTC);
    assert!(!unread.known);
    assert_eq!(unread.messages, 2);
    assert!(unread.text.starts_with("[2026-11-20 14:03] Bob: two\n"));
    // Nothing says how far the account has read: the same.
    assert!(!unread_text(&slots, &[], None, &[], 50, &Zone::UTC).known);
    assert_eq!(
        unread_text(&slots, &[], None, &[], 50, &Zone::UTC).messages,
        3
    );
}

#[test]
fn more_unread_than_a_summary_takes_is_cut_to_the_newest() {
    let mut slots = vec![with_id("$read", "Ann", "read")];
    slots.extend(
        (0..collect::SUMMARY_MESSAGES + 5)
            .map(|n| with_id(&format!("${n}"), "Bob", &format!("m{n}"))),
    );
    let unread = unread_text(&slots, &[], None, &["$read"], 50, &Zone::UTC);
    assert_eq!(unread.messages, collect::SUMMARY_MESSAGES);
    assert!(unread.cut && unread.known);
    assert!(unread.text.starts_with("[2026-11-20 14:03] Bob: m5\n"));
}

/// `/catchup N`: the newest N messages, oldest first, whatever was read; the
/// "new" line and events the app shows nothing of are no messages.
#[test]
fn the_last_messages_are_the_newest_read_or_not() {
    let slots = [
        with_id("$1", "Ann", "one"),
        with_id("$2", "Bob", "two"),
        line(),
        with_id("$3", "Ann", "three"),
        hidden("$4"),
        with_id("$5", "Bob", "four"),
    ];
    let last = last_text(&slots, &[], 3, None, &Zone::UTC);
    assert_eq!(
        last.text,
        "[2026-11-20 14:03] Bob: two\n[2026-11-20 14:03] Ann: three\n\
         [2026-11-20 14:03] Bob: four\n"
    );
    assert_eq!(
        (last.messages, last.cut, last.known, last.stopped),
        (3, false, false, None)
    );
    assert_eq!(last_text(&slots, &[], 1, None, &Zone::UTC).messages, 1);
    assert!(
        last_text(&slots, &[], 1, None, &Zone::UTC)
            .text
            .ends_with("Bob: four\n")
    );
}

/// Fewer messages than asked for: all there are, and why loading ended is told.
#[test]
fn of_fewer_messages_than_asked_for_all_are_taken() {
    let slots = [with_id("$1", "Ann", "one"), with_id("$2", "Bob", "two")];
    let last = last_text(&slots, &[], 50, None, &Zone::UTC);
    assert_eq!(last.messages, 2);
    assert!(!last.cut && last.stopped.is_none());
    assert!(last.text.starts_with("[2026-11-20 14:03] Ann: one\n"));
    let last = last_text(&slots, &[], 50, Some(Cut::LoadFailed), &Zone::UTC);
    assert_eq!((last.messages, last.stopped), (2, Some(Cut::LoadFailed)));
    // A room without any message.
    let last = last_text(&[line(), hidden("$1")], &[], 50, None, &Zone::UTC);
    assert_eq!(
        (last.text.as_str(), last.messages, last.cut),
        ("", 0, false)
    );
}

/// The last N hold more text than a summary takes: the newest that fit, cut from
/// the oldest, and it says so.
#[test]
fn the_last_messages_are_cut_from_the_oldest_where_their_text_is_too_long() {
    let slots: Vec<Slot> = (0..12)
        .map(|n| with_id(&format!("${n}"), "Ann", &format!("{n}{}", "x".repeat(4999))))
        .collect();
    let last = last_text(&slots, &[], 10, None, &Zone::UTC);
    // 10 asked for (2 to 11), of which the newest 4 fit.
    assert_eq!(last.messages, 4);
    assert!(last.cut);
    assert!(last.text.chars().count() <= collect::SUMMARY_CHARS + 1);
    assert!(
        last.text.starts_with("[2026-11-20 14:03] Ann: 8x"),
        "{}",
        &last.text[..40]
    );
    assert!(last.text.lines().last().unwrap().contains("Ann: 11x"));
    // All of them fit: not cut.
    let slots: Vec<Slot> = (0..collect::SUMMARY_MESSAGES + 5)
        .map(|n| with_id(&format!("${n}"), "Bob", &format!("m{n}")))
        .collect();
    let last = last_text(&slots, &[], collect::SUMMARY_MESSAGES, None, &Zone::UTC);
    assert_eq!(last.messages, collect::SUMMARY_MESSAGES);
    assert!(!last.cut);
    assert!(last.text.starts_with("[2026-11-20 14:03] Bob: m5\n"));
}

/// What is unread names two people of one name with their IDs, as the timeline
/// does: among all that is loaded, not only what is unread.
#[test]
fn unread_tells_apart_two_people_of_one_name() {
    let [here, there] = namesakes();
    let slot = |id: &str, message: Message| Slot {
        id: Some(id.to_owned()),
        line: false,
        message: Some(message),
    };
    let slots = [slot("$1", here), slot("$2", there)];
    let unread = unread_text(&slots, &[], None, &["$1"], 50, &Zone::UTC);
    assert_eq!(
        unread.text,
        "[2026-11-20 14:03] bob (@bob:elsewhere.org): there\n"
    );
    // The same of the last messages: the namesake beyond the last one counts.
    assert_eq!(
        last_text(&slots, &[], 1, None, &Zone::UTC).text,
        unread.text
    );
}

/// What is unread counts the room's members too, as the timeline does: whom a
/// line is about is named with the ID where a member goes by the same name.
#[test]
fn unread_tells_apart_whom_a_line_is_about_from_a_member_of_the_same_name() {
    let (ban, members) = ban_and_member();
    let slots = [Slot {
        id: Some("$ban".into()),
        line: false,
        message: Some(ban),
    }];
    let unread = unread_text(&slots, &members, None, &[], 50, &Zone::UTC);
    assert!(
        unread
            .text
            .contains("] (bob (@bob:elsewhere.org) was banned by carol)\n"),
        "{}",
        unread.text
    );
    assert_eq!(
        last_text(&slots, &members, 5, None, &Zone::UTC).text,
        unread.text
    );
}
