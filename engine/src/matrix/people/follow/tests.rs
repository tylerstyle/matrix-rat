use matrix_sdk::ruma::UserId;
use matrix_sdk::ruma::events::room::member::SyncRoomMemberEvent;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::sync::{RoomUpdates, State as SyncState};

use super::{note_members, own_member, own_member_in_response};
use crate::matrix::people::own_names::OwnRoomNames;
use crate::matrix::people::shared_checks::{MembershipCheck, SharedRoomChecks};
use crate::matrix::people::tests::{in_timeline, member};
use crate::time::Instant;

/// Takes a member event of `@alice:hs`, the signed-in user, in `!r:hs`.
fn take(names: &OwnRoomNames, event: &serde_json::Value) -> bool {
    let raw = Raw::<SyncRoomMemberEvent>::from_json_string(event.to_string()).expect("raw event");
    names.apply(
        "!r:hs",
        own_member("@alice:hs", &raw).expect("an event of ours"),
    )
}

#[test]
fn own_room_names_tracks_and_clears_synced_member_events() {
    let names = OwnRoomNames::default();
    assert_eq!(names.get("!r:hs"), None);

    let join_named = serde_json::json!({
        "type": "m.room.member",
        "event_id": "$ev1",
        "sender": "@alice:hs",
        "state_key": "@alice:hs",
        "origin_server_ts": 1000,
        "content": {
            "membership": "join",
            "displayname": "Room\n\x07 Alice  "
        }
    });
    assert!(take(&names, &join_named));
    assert_eq!(names.get("!r:hs"), Some(Some("Room  Alice".to_owned())));
    // The same again (a sync sends it along with the room again): no news.
    assert!(!take(&names, &join_named));
    // A new picture is, with the same name.
    let pictured = serde_json::json!({
        "type": "m.room.member",
        "event_id": "$ev1b",
        "sender": "@alice:hs",
        "state_key": "@alice:hs",
        "origin_server_ts": 1500,
        "content": {
            "membership": "join",
            "displayname": "Room\n\x07 Alice  ",
            "avatar_url": "mxc://hs/picture"
        }
    });
    assert!(take(&names, &pictured));
    assert!(!take(&names, &pictured));

    let join_bare = serde_json::json!({
        "type": "m.room.member",
        "event_id": "$ev2",
        "sender": "@alice:hs",
        "state_key": "@alice:hs",
        "origin_server_ts": 2000,
        "content": {
            "membership": "join",
            "displayname": "   "
        }
    });
    assert!(take(&names, &join_bare));
    assert_eq!(names.get("!r:hs"), Some(None));

    let leave = serde_json::json!({
        "type": "m.room.member",
        "event_id": "$ev3",
        "sender": "@alice:hs",
        "state_key": "@alice:hs",
        "origin_server_ts": 3000,
        "content": {
            "membership": "leave"
        }
    });
    assert!(take(&names, &leave));
    assert_eq!(names.get("!r:hs"), None);
    assert!(!take(&names, &leave));
}

const ALICE: &str = "@alice:hs";

fn in_state(event: &serde_json::Value) -> Raw<matrix_sdk::ruma::events::AnySyncStateEvent> {
    Raw::from_json_string(event.to_string()).expect("raw state event")
}

/// Our name in `!r:hs` after a response with this state and timeline, starting from
/// "Before".
fn name_after(state: SyncState, timeline: &[serde_json::Value]) -> Option<Option<String>> {
    let names = OwnRoomNames::default();
    names.set("!r:hs", Some("Before".to_owned()));
    let timeline: Vec<_> = timeline.iter().map(in_timeline).collect();
    if let Some(member) = own_member_in_response(ALICE, &state, &timeline) {
        names.apply("!r:hs", member);
    }
    names.get("!r:hs")
}

/// Sliding sync's state is the room's state at the end of the timeline: an older member
/// event of ours in the timeline does not undo the name in it (with the events in the
/// order the SDK hands them to its handlers, it did, and stayed). Sync v2's state is the
/// state before the timeline: there the timeline has the last word.
#[test]
fn the_state_at_the_end_of_the_timeline_wins_and_the_state_before_it_does_not() {
    let new = Some(Some("New".to_owned()));
    let old = member(ALICE, "$old", Some("Old"));
    // Redacted: it says nothing of a name any more.
    let mut redacted = member(ALICE, "$gone", None);
    redacted["unsigned"] = serde_json::json!({
        "redacted_because": {
            "type": "m.room.redaction",
            "event_id": "$redaction",
            "sender": "@admin:hs",
            "origin_server_ts": 2000,
            "redacts": "$gone",
            "content": { "redacts": "$gone" },
        }
    });
    let state_new = || in_state(&member(ALICE, "$new", Some("New")));

    // Sliding sync: an older event, or a redacted one, after the newer state.
    assert_eq!(
        name_after(
            SyncState::After(vec![state_new()]),
            std::slice::from_ref(&old)
        ),
        new
    );
    assert_eq!(
        name_after(SyncState::After(vec![state_new()]), &[redacted]),
        new
    );
    // A server that leaves our member event out of the state: the timeline, in order.
    assert_eq!(
        name_after(
            SyncState::After(vec![]),
            &[old.clone(), member(ALICE, "$new", Some("New"))]
        ),
        new
    );
    // Sync v2: the timeline comes after its state.
    assert_eq!(
        name_after(
            SyncState::Before(vec![in_state(&old)]),
            &[member(ALICE, "$new", Some("New"))]
        ),
        new
    );
    assert_eq!(name_after(SyncState::Before(vec![state_new()]), &[]), new);
    // Other people's events say nothing of us.
    let bob = member("@bob:hs", "$bob", Some("Bob"));
    assert_eq!(
        name_after(
            SyncState::After(vec![in_state(&bob)]),
            std::slice::from_ref(&bob)
        ),
        Some(Some("Before".to_owned()))
    );
}

/// One look per room and response, after our name is noted; none for a room without
/// member events; a room left is forgotten.
#[test]
fn a_response_asks_one_look_per_room_whose_members_changed_with_our_name_noted() {
    let names = OwnRoomNames::default();
    names.set("!left:hs", Some("Gone soon".to_owned()));
    let message = serde_json::json!({
        "type": "m.room.message",
        "event_id": "$said",
        "sender": "@bob:hs",
        "origin_server_ts": 1000,
        "content": { "msgtype": "m.text", "body": "hi" },
    });
    let mut leave = member(ALICE, "$leave", None);
    leave["content"] = serde_json::json!({ "membership": "leave" });
    let mut rooms = RoomUpdates::default();
    let joined = |state, timeline: &[serde_json::Value]| matrix_sdk::sync::JoinedRoomUpdate {
        state,
        timeline: matrix_sdk::sync::Timeline {
            events: timeline.iter().map(in_timeline).collect(),
            ..Default::default()
        },
        ..Default::default()
    };
    rooms.joined.insert(
        "!named:hs".try_into().unwrap(),
        joined(
            SyncState::After(vec![in_state(&member(ALICE, "$new", Some("New")))]),
            &[
                member(ALICE, "$old", Some("Old")),
                member("@bob:hs", "$bob", Some("Bob")),
                member(ALICE, "$older", Some("Older")),
            ],
        ),
    );
    rooms.joined.insert(
        "!quiet:hs".try_into().unwrap(),
        joined(SyncState::After(vec![]), &[message]),
    );
    rooms.left.insert(
        "!left:hs".try_into().unwrap(),
        matrix_sdk::sync::LeftRoomUpdate {
            timeline: matrix_sdk::sync::Timeline {
                events: vec![in_timeline(&leave)],
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let alice = <&UserId>::try_from(ALICE).unwrap();
    let checks = SharedRoomChecks::default();

    let mut looks = Vec::new();
    let changed = note_members(&rooms, Some(alice), &names, &checks, |room| {
        looks.push((room.to_owned(), names.get(room)));
    });
    assert!(changed);
    assert_eq!(
        looks,
        [
            ("!named:hs".to_owned(), Some(Some("New".to_owned()))),
            ("!left:hs".to_owned(), None),
        ]
    );

    // The same response again: still a look for each, but no news of us.
    let mut looks = 0;
    assert!(!note_members(&rooms, Some(alice), &names, &checks, |_| {
        looks += 1
    }));
    assert_eq!(looks, 2);
}

#[test]
fn note_members_invalidates_shared_room_checks_on_member_event_limited_sync_and_leave() {
    let now = Instant::now();
    let names = OwnRoomNames::default();
    let checks = SharedRoomChecks::default();
    let member_status = || MembershipCheck::Member {
        display_name: None,
        avatar: None,
    };
    checks.record(
        "!r1:hs".to_owned(),
        "@bob:hs".to_owned(),
        member_status(),
        now,
        now,
    );
    checks.record(
        "!r1:hs".to_owned(),
        "@carol:hs".to_owned(),
        MembershipCheck::NotMember,
        now,
        now,
    );
    checks.record(
        "!r2:hs".to_owned(),
        "@bob:hs".to_owned(),
        member_status(),
        now,
        now,
    );
    checks.record(
        "!r2:hs".to_owned(),
        "@carol:hs".to_owned(),
        MembershipCheck::NotMember,
        now,
        now,
    );
    checks.record(
        "!left:hs".to_owned(),
        "@bob:hs".to_owned(),
        member_status(),
        now,
        now,
    );
    checks.record(
        "!left:hs".to_owned(),
        "@carol:hs".to_owned(),
        MembershipCheck::NotMember,
        now,
        now,
    );

    let message = serde_json::json!({
        "type": "m.room.message",
        "event_id": "$msg",
        "sender": "@carol:hs",
        "origin_server_ts": 1000,
        "content": { "msgtype": "m.text", "body": "hello" },
    });
    let mut rooms = RoomUpdates::default();
    rooms.joined.insert(
        "!r1:hs".try_into().unwrap(),
        matrix_sdk::sync::JoinedRoomUpdate {
            state: SyncState::After(vec![]),
            timeline: matrix_sdk::sync::Timeline {
                events: vec![
                    in_timeline(&member("@bob:hs", "$m1", Some("Bob"))),
                    in_timeline(&message),
                ],
                limited: false,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    rooms.joined.insert(
        "!r2:hs".try_into().unwrap(),
        matrix_sdk::sync::JoinedRoomUpdate {
            state: SyncState::After(vec![]),
            timeline: matrix_sdk::sync::Timeline {
                events: vec![in_timeline(&message)],
                limited: true,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    rooms
        .left
        .insert("!left:hs".try_into().unwrap(), Default::default());

    let alice = <&UserId>::try_from(ALICE).unwrap();
    note_members(&rooms, Some(alice), &names, &checks, |_| {});

    assert_eq!(checks.get("!r1:hs", "@bob:hs", now), None);
    assert_eq!(
        checks.get("!r1:hs", "@carol:hs", now),
        Some(MembershipCheck::NotMember)
    );
    assert_eq!(checks.get("!r2:hs", "@bob:hs", now), None);
    assert_eq!(checks.get("!r2:hs", "@carol:hs", now), None);
    assert_eq!(checks.get("!left:hs", "@bob:hs", now), None);
    assert_eq!(checks.get("!left:hs", "@carol:hs", now), None);

    // Unrelated message alone preserves cached entries.
    let mut quiet = RoomUpdates::default();
    quiet.joined.insert(
        "!r1:hs".try_into().unwrap(),
        matrix_sdk::sync::JoinedRoomUpdate {
            state: SyncState::After(vec![]),
            timeline: matrix_sdk::sync::Timeline {
                events: vec![in_timeline(&message)],
                limited: false,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    note_members(&quiet, Some(alice), &names, &checks, |_| {});
    assert_eq!(
        checks.get("!r1:hs", "@carol:hs", now),
        Some(MembershipCheck::NotMember)
    );
}
