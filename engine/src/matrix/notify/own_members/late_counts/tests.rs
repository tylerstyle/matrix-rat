use std::collections::HashMap;
use std::time::Duration;

use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::push::Action;

use super::{Unread, unread_without_rules};
use crate::matrix::direct::Door;
use crate::matrix::notify::own_members::{LateCounts, OwnMembers};
use crate::matrix::notify::tests::{cached, cached_with};

fn ids(unread: Unread<'_>) -> Vec<String> {
    unread
        .without_rules
        .into_iter()
        .map(|event| event.event_id().unwrap().to_string())
        .collect()
}

/// Of what the SDK counts as unread (after the receipt, or after our newest
/// message), the messages without notification rules are picked, newest first;
/// those with rules, in threads, or redacted are not, as the SDK counts them.
#[test]
fn unread_without_rules_picks_what_the_sdk_counted_without_rules() {
    let me = matrix_sdk::ruma::user_id!("@alice:localhost");
    let bob = "@bob:localhost";
    let text = |body: &str| serde_json::json!({ "msgtype": "m.text", "body": body });
    let in_thread = serde_json::json!({
        "msgtype": "m.text",
        "body": "in a thread",
        "m.relates_to": { "rel_type": "m.thread", "event_id": "$2" }
    });
    let events = [
        cached("$1", me.as_str(), text("mine"), true),
        cached("$2", bob, text("no rules"), false),
        cached("$3", bob, text("rules"), true),
        cached("$4", bob, text("no rules either"), false),
        cached("$5", bob, in_thread.clone(), false),
        cached_with(
            "$6",
            bob,
            serde_json::json!({}),
            serde_json::json!({ "redacted_because": { "type": "m.room.redaction" } }),
            false,
        ),
    ];
    // No receipt: our own message counts as one.
    assert_eq!(ids(unread_without_rules(&events, None, me)), ["$4", "$2"]);
    // The newest message outside the thread is the redacted one, without rules.
    assert!(!unread_without_rules(&events, None, me).newest_has_rules);
    // A receipt further on.
    let three = matrix_sdk::ruma::event_id!("$3");
    assert_eq!(ids(unread_without_rules(&events, Some(three), me)), ["$4"]);
    // A receipt on a message in a thread says nothing about the room (the SDK
    // leaves those out).
    let five = matrix_sdk::ruma::event_id!("$5");
    assert_eq!(
        ids(unread_without_rules(&events, Some(five), me)),
        ["$4", "$2"]
    );
    // Nor does our own message in a thread.
    let events = [
        cached("$7", bob, text("no rules"), false),
        cached("$8", me.as_str(), in_thread, true),
    ];
    assert_eq!(ids(unread_without_rules(&events, None, me)), ["$7"]);
    assert!(unread_without_rules(&[], None, me).without_rules.is_empty());
    assert!(!unread_without_rules(&[], None, me).newest_has_rules);
    // As the SDK tells them: a null `redacted_because` is no redaction, and an
    // `m.thread` relation without its root is no thread.
    let events = [
        cached("$9", bob, text("rules"), true),
        cached_with(
            "$10",
            bob,
            text("not redacted"),
            serde_json::json!({ "redacted_because": null }),
            false,
        ),
        cached(
            "$11",
            bob,
            serde_json::json!({
                "msgtype": "m.text",
                "body": "no root",
                "m.relates_to": { "rel_type": "m.thread" }
            }),
            false,
        ),
    ];
    assert_eq!(ids(unread_without_rules(&events, None, me)), ["$11", "$10"]);
    // Everything after the receipt came with rules, the newest too: nothing is
    // left, and nothing can come (the room's counts need no more looking at).
    let nine = matrix_sdk::ruma::event_id!("$9");
    let events = [
        cached("$9", bob, text("read"), false),
        cached("$12", bob, text("rules"), true),
    ];
    let unread = unread_without_rules(&events, Some(nine), me);
    assert!(unread.without_rules.is_empty() && unread.newest_has_rules);
}

/// The SDK reloads a room's messages from its store as soon as nobody looks at the
/// room, as after fetching back to what was read last. Those without notification
/// rules come back with empty ones and are picked all the same; and while the newest
/// is such a one, the room is not done with.
#[test]
fn messages_without_rules_are_still_picked_once_reloaded_from_the_store() {
    let me = matrix_sdk::ruma::user_id!("@alice:localhost");
    let bob = "@bob:localhost";
    let text = |body: &str| serde_json::json!({ "msgtype": "m.text", "body": body });
    let events = [
        cached("$1", bob, text("read"), true),
        cached("$2", bob, text("no rules"), false),
        cached("$3", bob, text("rules"), true),
        cached("$4", bob, text("no rules either"), false),
    ]
    .map(|event| {
        // As the store keeps it.
        let kept = serde_json::to_string(&event).unwrap();
        serde_json::from_str::<TimelineEvent>(&kept).unwrap()
    });
    assert!(
        events[1].push_actions().is_some_and(<[Action]>::is_empty),
        "the store tells the two apart now: `rules_matched` can as well"
    );
    let one = matrix_sdk::ruma::event_id!("$1");
    let unread = unread_without_rules(&events, Some(one), me);
    assert!(!unread.newest_has_rules);
    assert_eq!(ids(unread), ["$4", "$2"]);
    // Read, and still the newest: what follows it may come without rules as well.
    let four = matrix_sdk::ruma::event_id!("$4");
    let unread = unread_without_rules(&events, Some(four), me);
    assert!(unread.without_rules.is_empty() && !unread.newest_has_rules);
}

/// A server that does not send our membership, and a member list that comes only after
/// the SDK has fetched back to what was read last and unloaded that part again: the
/// mention in it is counted all the same, and every message.
#[tokio::test]
async fn a_mention_the_sdk_has_unloaded_is_counted_once_the_members_are_known() {
    use crate::matrix::spaces::fake;
    use serde_json::json;

    const ROOM: &str = "!r:localhost";
    let said = |id: &str, body: &str, mentions: serde_json::Value| {
        json!({
            "type": "m.room.message",
            "event_id": id,
            "sender": "@bob:localhost",
            "origin_server_ts": 1_000,
            "content": { "msgtype": "m.text", "body": body, "m.mentions": mentions },
        })
    };
    let member = |who: &str| fake::state("m.room.member", who, json!({ "membership": "join" }));
    let rooms = json!({ "join": { ROOM: {
        "state": { "events": [member("@bob:localhost")] },
        "timeline": {
            "limited": true,
            "prev_batch": "before",
            "events": [
                said("$later1", "one", json!({})),
                said("$later2", "two", json!({})),
                said("$later3", "three", json!({})),
            ],
        },
        "ephemeral": { "events": [{
            "type": "m.receipt",
            "content": { "$read": { "m.read": { fake::ME: { "ts": 1 } } } },
        }] },
    } } });
    let older = json!({ "start": "before", "chunk": [
        said("$mention", "look here", json!({ "user_ids": [fake::ME] })),
        said("$read", "read", json!({})),
    ] })
    .to_string();
    // Asked for, the server says of each which room it is in.
    let listed = |who: &str| {
        let mut event = member(who);
        event["room_id"] = json!(ROOM);
        event
    };
    let members = json!({ "chunk": [listed("@bob:localhost"), listed(fake::ME)] }).to_string();
    let server = fake::Server::answering(
        rooms,
        Box::new(move |request| {
            if request.path.ends_with("/messages") {
                Some(fake::Reply::Json(older.clone()))
            } else if request.path.ends_with("/members") {
                Some(fake::Reply::Json(members.clone()))
            } else {
                None
            }
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let room = client.rooms().pop().expect("the room");
    let unread = async |wanted: u64| {
        let there = async {
            while room.num_unread_messages() != wanted {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        if tokio::time::timeout(Duration::from_secs(10), there)
            .await
            .is_err()
        {
            panic!("{} unread, wanted {wanted}", room.num_unread_messages());
        }
    };
    unread(3).await;
    // As the SDK's own queue fetches back, for a receipt it does not know the message of.
    let (cache, _drops) = crate::matrix::cache::room(&room).await.unwrap();
    let (_, looking) = cache.subscribe().await.unwrap();
    cache.pagination().run_backwards_once(30).await.unwrap();
    unread(4).await;
    assert_eq!(cache.events().await.unwrap().len(), 5);
    drop(looking);
    let unloaded = async {
        while cache.events().await.unwrap().len() != 3 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), unloaded)
        .await
        .expect("the SDK keeps the older messages loaded now: is any of this needed?");
    assert_eq!(
        room.num_unread_mentions(),
        0,
        "the SDK counts it by itself now"
    );

    let fetched = OwnMembers::fetch(room.clone(), Door::default(), Duration::from_secs(10)).await;
    assert_eq!(fetched, Some(true));
    let own = room.get_member_no_sync(room.own_user_id()).await.unwrap();
    assert!(own.is_some(), "our membership is known now");
    let late = OwnMembers::compute_late_counts(room.clone(), HashMap::new()).await;
    assert_eq!(late.counts.late, (4, 1), "(messages, mentions)");
    assert_eq!(late.known.len(), 4, "only what is unread is kept");
    // Asked again, nothing is worked out anew.
    let again = OwnMembers::compute_late_counts(room.clone(), late.known).await;
    assert_eq!(again.counts.late, (4, 1));
}

/// What the SDK counts more by itself than when the late ones were counted may be one of
/// them: it is not added a second time.
#[test]
fn late_counts_make_way_for_what_the_sdk_counts_after_all() {
    let counts = LateCounts {
        late: (2, 1),
        beside: (3, 0),
    };
    assert_eq!(counts.to_add((3, 0)), (2, 1));
    assert_eq!(counts.to_add((4, 1)), (1, 0));
    assert_eq!(counts.to_add((9, 9)), (0, 0));
    // Something was read: the late ones are counted anew at once.
    assert_eq!(counts.to_add((0, 0)), (2, 1));
}
