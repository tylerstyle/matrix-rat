use std::sync::Arc;

use matrix_sdk::ruma::{EventId, UserId};
use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};

use super::{Entry, NewBelow};
use crate::matrix::safety::IgnoredSet;

/// A message of bob's.
fn bob(id: &str) -> Entry {
    from("@bob:localhost", id)
}

fn from(user: &str, id: &str) -> Entry {
    let mut entry = other(id);
    entry.from = Some(UserId::parse(user).unwrap());
    entry
}

/// What never counts: a message of our own, a deleted one, a change of the room.
fn other(id: &str) -> Entry {
    Entry {
        id: Some(EventId::parse(format!("${id}:localhost")).unwrap()),
        from: None,
    }
}

/// The line of a day.
fn day() -> Entry {
    let (id, from) = (None, None);
    Entry { id, from }
}

fn list(entries: &[Entry]) -> Vector<Entry> {
    entries.iter().cloned().collect()
}

fn added(entries: &[Entry]) -> VectorDiff<Entry> {
    let values = list(entries);
    VectorDiff::Append { values }
}

/// The list as it is when one goes to an older place: two messages of bob's.
fn opened() -> NewBelow {
    NewBelow::new(list(&[day(), bob("old-1"), bob("old-2")]))
}

fn nobody() -> IgnoredSet {
    IgnoredSet::default()
}

#[test]
fn messages_of_others_count_as_they_come() {
    let mut below = opened();
    let one = VectorDiff::PushBack { value: bob("a") };
    assert_eq!(below.apply([one], &nobody()), Some(1));
    let mine = VectorDiff::PushBack { value: other("b") };
    assert_eq!(below.apply([mine], &nobody()), None);
    let more = [day(), bob("c"), other("d"), bob("e")];
    assert_eq!(below.apply([added(&more)], &nobody()), Some(3));
}

/// After a gap in the sync the SDK drops the list and builds it anew from what the server sent.
/// Whether both reach us together or one after the other is a matter of milliseconds.
#[test]
fn messages_after_a_gap_count_however_the_new_list_comes() {
    let sent = [other("mine"), bob("a"), bob("b")];
    let ways: [(&str, Vec<Vec<VectorDiff<Entry>>>); 4] = [
        ("together", vec![vec![VectorDiff::Clear, added(&sent)]]),
        ("apart", vec![vec![VectorDiff::Clear], vec![added(&sent)]]),
        (
            "one by one",
            vec![
                vec![VectorDiff::Clear, added(&sent[..2])],
                vec![added(&sent[2..])],
            ],
        ),
        (
            "as a new list",
            vec![vec![VectorDiff::Reset {
                values: list(&sent),
            }]],
        ),
    ];
    for (way, batches) in ways {
        let mut below = opened();
        let mut told = None;
        for changes in batches {
            told = below.apply(changes, &nobody()).or(told);
        }
        assert_eq!(told, Some(2), "{way}");
    }
}

/// The list can be built anew with what was there before. Only what follows it is new, also if more
/// of the older messages are in it than before.
#[test]
fn a_new_list_with_known_messages_counts_only_what_follows_them() {
    let all = [bob("older"), bob("old-1"), bob("old-2"), bob("a")];
    for apart in [false, true] {
        let mut below = opened();
        let told = if apart {
            assert_eq!(below.apply([VectorDiff::Clear], &nobody()), None);
            below.apply([added(&all)], &nobody())
        } else {
            below.apply([VectorDiff::Clear, added(&all)], &nobody())
        };
        assert_eq!(told, Some(1), "apart: {apart}");
        // Once more the same: nothing counts twice.
        let again = [VectorDiff::Clear, added(&all)];
        assert_eq!(below.apply(again, &nobody()), None, "apart: {apart}");
    }
}

#[test]
fn older_messages_never_count() {
    let mut below = opened();
    let page = VectorDiff::PushFront {
        value: bob("older"),
    };
    assert_eq!(below.apply([page], &nobody()), None);
    let (index, value) = (2, bob("late"));
    let late = VectorDiff::Insert { index, value };
    assert_eq!(below.apply([late], &nobody()), None);
    // Put in behind the last known one, it is new.
    let (index, value) = (5, bob("a"));
    let end = VectorDiff::Insert { index, value };
    assert_eq!(below.apply([end], &nobody()), Some(1));
}

/// A page of older messages comes from the newest to the oldest, each in front of the one before.
#[test]
fn older_messages_do_not_count_in_an_empty_list_either() {
    let front = |id| VectorDiff::PushFront { value: bob(id) };
    let mut never_filled = NewBelow::new(list(&[]));
    let mut emptied = opened();
    assert_eq!(emptied.apply([VectorDiff::Clear], &nobody()), None);
    for below in [&mut never_filled, &mut emptied] {
        let page = [front("older-2"), front("older-1")];
        assert_eq!(below.apply(page, &nobody()), None);
        assert_eq!(below.apply([added(&[bob("a")])], &nobody()), Some(1));
    }
}

#[test]
fn deleted_and_ignored_messages_count_no_more() {
    let mut below = opened();
    let eve = |id| from("@eve:localhost", id);
    let new = [bob("a"), eve("b"), bob("c")];
    assert_eq!(below.apply([added(&new)], &nobody()), Some(3));
    let (index, value) = (3, other("a"));
    let deleted = VectorDiff::Set { index, value };
    assert_eq!(below.apply([deleted], &nobody()), Some(2));

    let ignored: IgnoredSet = Arc::new([UserId::parse("@eve:localhost").unwrap()].into());
    assert_eq!(below.ignored_changed(&ignored), Some(1));
    assert_eq!(below.apply([added(&[eve("d")])], &ignored), None);
}
