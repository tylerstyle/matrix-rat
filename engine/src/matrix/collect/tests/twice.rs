//! Events that the SDK's timeline holds twice: each counts once, and the copy that can be read is
//! kept.

use matrix_sdk_ui::eyeball_im::Vector;

use crate::matrix::collect::{Items, each_once, without_repeats};

#[test]
fn an_event_that_reached_the_timeline_twice_counts_once() {
    // A block of two, again right after itself.
    let items: Vector<(Option<u32>, &str)> = [
        (None, "date"),
        (Some(470), "a"),
        (Some(471), "b"),
        (Some(472), "c"),
        (Some(471), "b again"),
        (Some(472), "c again"),
        (None, "marker"),
        (None, "echo"),
        (Some(473), "d"),
    ]
    .into_iter()
    .collect();
    let kept: Vec<&str> =
        without_repeats(items, |item| item.0, |_| false, |item| item.1 == "marker")
            .into_iter()
            .map(|item| item.1)
            .collect();
    assert_eq!(
        kept,
        ["date", "a", "b again", "c again", "marker", "echo", "d"]
    );
}

/// The log hears of a timeline that held events twice, and nothing of the events.
#[tokio::test]
async fn the_log_says_that_a_collection_held_events_twice() {
    let said = [("$private-a", "secret words"), ("$private-b", "more")];
    let clean = crate::matrix::agent::tests::shown(&said).await;
    let mut twice = clean.clone();
    twice.extend(
        clean
            .iter()
            .filter(|item| item.as_event().is_some())
            .cloned(),
    );
    let of = |items: Items| {
        let mut kept = 0;
        let log = crate::logging::logged("matrix_rat=debug", || kept = each_once(items).len());
        (kept, log)
    };
    assert_eq!(of(clean.clone()), (clean.len(), String::new()));
    let (kept, log) = of(twice);
    assert_eq!(kept, clean.len());
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.contains("net=\"collection\" copies=2"), "{log}");
    for private in ["private", "secret", "localhost", "$", "@"] {
        assert!(!log.contains(private), "{private} in the log: {log}");
    }
}

/// The shape the server test met while a flood came in: three messages again
/// after forty newer ones. They belong where they came first; the summary of the
/// newest seven must not hold them.
#[test]
fn a_block_replayed_after_newer_events_stays_where_it_came_first() {
    let first = (470..=517).map(|n| (Some(n), "first"));
    let again = (473..=475).map(|n| (Some(n), "again"));
    let items: Vector<(Option<u32>, &str)> = first
        .clone()
        .take(514 - 470)
        .chain(again)
        .chain(first.skip(514 - 470))
        .collect();
    let kept = without_repeats(items, |item| item.0, |_| false, |_| false);
    let order: Vec<u32> = kept.iter().filter_map(|item| item.0).collect();
    assert_eq!(order, (470..=517).collect::<Vec<_>>());
    // The content is the later copy's, which the SDK's later updates reach.
    let again: Vec<u32> = kept
        .iter()
        .filter(|item| item.1 == "again")
        .filter_map(|item| item.0)
        .collect();
    assert_eq!(again, [473, 474, 475]);
}

#[test]
fn of_an_event_twice_the_first_place_is_kept_and_the_read_marker_goes_with_it() {
    // The SDK puts the read marker after the copy that its later updates reach
    // (its search for the marker's place starts at the back): read up to b, and
    // c is not read. The later copies also carry edits and decryptions.
    let items: Vector<(Option<u32>, &str)> = [
        (Some(1), "a"),
        (Some(2), "b"),
        (Some(3), "c"),
        (Some(2), "b'"),
        (None, "read marker"),
        (Some(3), "c'"),
        (Some(4), "d"),
    ]
    .into_iter()
    .collect();
    let kept: Vec<&str> = without_repeats(
        items,
        |item| item.0,
        |_| false,
        |item| item.1 == "read marker",
    )
    .into_iter()
    .map(|item| item.1)
    .collect();
    assert_eq!(kept, ["a", "b'", "read marker", "c'", "d"]);
    // Read up to b, which came again after newer ones: c and d stay unread.
    let items: Vector<(Option<u32>, &str)> = [
        (Some(1), "a"),
        (Some(2), "b"),
        (Some(3), "c"),
        (Some(4), "d"),
        (Some(2), "b'"),
        (None, "read marker"),
        (Some(5), "e"),
    ]
    .into_iter()
    .collect();
    let kept: Vec<&str> = without_repeats(
        items,
        |item| item.0,
        |_| false,
        |item| item.1 == "read marker",
    )
    .into_iter()
    .map(|item| item.1)
    .collect();
    assert_eq!(kept, ["a", "b'", "read marker", "c", "d", "e"]);
}

/// Keys that came in later (from a key file) decrypted the earlier copy of an event
/// held twice: the first place is kept, with the decrypted content.
#[test]
fn of_an_event_twice_a_decrypted_copy_is_not_given_up_for_a_locked_one() {
    let items: Vector<(Option<u32>, &str, bool)> = [
        (Some(1), "a readable", false),
        (Some(2), "b locked", true),
        (Some(3), "c", false),
        (Some(1), "a locked", true),
        (None, "read marker", false),
        (Some(2), "b readable", false),
    ]
    .into_iter()
    .collect();
    let kept: Vec<&str> = without_repeats(
        items,
        |item| item.0,
        |item| item.2,
        |item| item.1 == "read marker",
    )
    .into_iter()
    .map(|item| item.1)
    .collect();
    assert_eq!(kept, ["a readable", "read marker", "b readable", "c"]);
    // The read marker after a first copy stays where it is.
    let items: Vector<(Option<u32>, &str, bool)> = [
        (Some(1), "a readable", false),
        (Some(2), "b", false),
        (None, "read marker", false),
        (Some(1), "a locked", true),
        (Some(3), "c", false),
    ]
    .into_iter()
    .collect();
    let kept: Vec<&str> = without_repeats(
        items,
        |item| item.0,
        |item| item.2,
        |item| item.1 == "read marker",
    )
    .into_iter()
    .map(|item| item.1)
    .collect();
    assert_eq!(kept, ["a readable", "b", "read marker", "c"]);
}

/// An event three times: the first place, the newest readable content, and the read
/// marker that follows the third copy goes after the first.
#[test]
fn of_an_event_three_times_the_first_place_and_the_newest_readable_copy_are_kept() {
    let items: Vector<(Option<u32>, &str, bool)> = [
        (Some(1), "a", false),
        (Some(2), "b", false),
        (Some(1), "a locked", true),
        (Some(3), "c", false),
        (Some(1), "a edited", false),
        (None, "read marker", false),
        (Some(4), "d", false),
    ]
    .into_iter()
    .collect();
    let kept: Vec<&str> = without_repeats(
        items,
        |item| item.0,
        |item| item.2,
        |item| item.1 == "read marker",
    )
    .into_iter()
    .map(|item| item.1)
    .collect();
    assert_eq!(kept, ["a edited", "read marker", "b", "c", "d"]);
    // Locked, then readable, then locked again: the readable copy stays.
    let items: Vector<(Option<u32>, &str, bool)> = [
        (Some(1), "a locked", true),
        (Some(2), "b", false),
        (Some(1), "a readable", false),
        (Some(1), "a locked again", true),
        (Some(3), "c", false),
    ]
    .into_iter()
    .collect();
    let kept: Vec<&str> = without_repeats(items, |item| item.0, |item| item.2, |_| false)
        .into_iter()
        .map(|item| item.1)
        .collect();
    assert_eq!(kept, ["a readable", "b", "c"]);
}
