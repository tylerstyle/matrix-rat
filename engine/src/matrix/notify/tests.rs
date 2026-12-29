use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

use super::*;
use crate::matrix::left::testing::Server;
use crate::matrix::{MatrixCmd, spawn};
use crate::paths::Paths;

/// An event of the cache as the SDK keeps it: `rules` says whether notification
/// rules were applied to it on arrival.
fn cached(id: &str, sender: &str, content: serde_json::Value, rules: bool) -> TimelineEvent {
    cached_with(id, sender, content, serde_json::json!({}), rules)
}

fn cached_with(
    id: &str,
    sender: &str,
    content: serde_json::Value,
    unsigned: serde_json::Value,
    rules: bool,
) -> TimelineEvent {
    let json = serde_json::json!({
        "type": "m.room.message",
        "event_id": id,
        "sender": sender,
        "origin_server_ts": 1_000,
        "content": content,
        "unsigned": unsigned,
    });
    let mut event = TimelineEvent::from_plaintext(
        matrix_sdk::ruma::serde::Raw::from_json_string(json.to_string()).unwrap(),
    );
    if rules {
        event.set_push_actions(vec![Action::Notify]);
    }
    event
}

fn ids(unread: Unread<'_>) -> Vec<String> {
    unread
        .without_rules
        .into_iter()
        .map(|event| event.event_id().unwrap().to_string())
        .collect()
}

/// A panic while the watch's lock was held used to poison it for good: the next
/// notification panicked, and dropping the watch while that panic unwound aborted
/// the whole program.
#[test]
fn a_watch_whose_lock_was_poisoned_still_arms_and_lets_go_of_the_channel() {
    let (events, _answers) = crate::matrix::matrix_event_channel();
    let state = std::sync::Arc::new(std::sync::Mutex::new(WatchState {
        events: Some(events),
        ..WatchState::default()
    }));
    let watch = Watch(state.clone());
    crate::locks::poison(&state);
    watch.arm();
    assert!(lock_or_recover(&state).armed.is_some());
    drop(watch);
    assert!(lock_or_recover(&state).events.is_none());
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

/// Fetches that end together are all taken in, whichever `finished` reports: one
/// in a room with unread messages asks for the counts again (from `finished` or
/// from the next `ensure`), and each room fetched has its counts looked at; a fetch
/// that failed adds nothing.
#[tokio::test]
async fn fetches_that_end_together_are_all_taken_in() {
    use matrix_sdk_ui::room_list_service::RoomListItem;

    let quiet = matrix_sdk::ruma::room_id!("!quiet:localhost").to_owned();
    let unread = matrix_sdk::ruma::room_id!("!unread:localhost").to_owned();
    let failed = matrix_sdk::ruma::room_id!("!failed:localhost").to_owned();
    let mut own = OwnMembers::default();
    for (room, answer) in [
        (&quiet, Some(false)),
        (&unread, Some(true)),
        (&failed, None),
    ] {
        let task = own.fetching.start(room.clone());
        own.fetches.spawn(async move { (task, answer) });
    }
    for _ in 0..3 {
        tokio::task::yield_now().await;
    }
    let first = own.finished().await;
    let client = Server {
        joined: vec!["!quiet:localhost", "!unread:localhost"],
        ..Server::default()
    }
    .client()
    .await;
    let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
    let rest = own.ensure(&rooms, &LeftRooms::default());
    assert!(first || rest);
    assert!(own.fetches.is_empty() && own.fetching.rooms.is_empty());
    assert_eq!(own.late.len(), 2);
    assert!(own.late.contains_key(&quiet) && own.late.contains_key(&unread));
}

#[tokio::test]
async fn a_message_in_a_room_left_here_is_not_announced() {
    use matrix_sdk::ruma::push::Action;
    use matrix_sdk::ruma::room_id;
    use matrix_sdk::ruma::serde::Raw;

    let room_id = room_id!("!gone:localhost");
    let client = Server {
        joined: vec![room_id.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let room = client.get_room(room_id).unwrap();
    let sent = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let message = serde_json::json!({
        "type": "m.room.message",
        "event_id": "$fresh:localhost",
        "sender": crate::matrix::left::testing::BOB,
        "origin_server_ts": sent,
        "content": { "msgtype": "m.text", "body": "still there?" }
    });
    let notification = || Notification {
        actions: vec![Action::Notify],
        event: RawAnySyncOrStrippedTimelineEvent::Sync(
            Raw::from_json_string(message.to_string()).unwrap(),
        ),
    };
    let (_, ignored) = watch::channel(IgnoredSet::default());
    let left = LeftRooms::default();
    let outcome = notice(notification(), &room, &client, &ignored, &left).await;
    assert!(matches!(outcome, NoticeOutcome::Show(notice) if notice.body == "still there?"));
    left.mark(room_id);
    let outcome = notice(notification(), &room, &client, &ignored, &left).await;
    assert!(matches!(outcome, NoticeOutcome::Ignore));
}

#[test]
fn at_or_before_receipt_in_stream_orders_by_stream_not_clock() {
    use matrix_sdk::ruma::event_id;

    let bob = crate::matrix::left::testing::BOB;
    let text = |body: &str| serde_json::json!({ "msgtype": "m.text", "body": body });
    let events = [
        cached("$e1:localhost", bob, text("one"), true),
        cached("$e2:localhost", bob, text("two"), true),
        cached("$e3:localhost", bob, text("three"), true),
        cached("$e4:localhost", bob, text("four"), true),
    ];
    let e1 = event_id!("$e1:localhost");
    let e2 = event_id!("$e2:localhost");
    let e3 = event_id!("$e3:localhost");
    let e4 = event_id!("$e4:localhost");
    let missing = event_id!("$missing:localhost");

    // At or before `$e2` in stream order: `$e1` and `$e2` are read, `$e3` and `$e4` are not.
    assert!(at_or_before_receipt_in_stream(
        &events,
        e1,
        &[e2.to_owned()]
    ));
    assert!(at_or_before_receipt_in_stream(
        &events,
        e2,
        &[e2.to_owned()]
    ));
    assert!(!at_or_before_receipt_in_stream(
        &events,
        e3,
        &[e2.to_owned()]
    ));
    assert!(!at_or_before_receipt_in_stream(
        &events,
        e4,
        &[e2.to_owned()]
    ));
    // Multiple receipts: the newest in stream order governs (`$e3` covers `$e2`).
    assert!(at_or_before_receipt_in_stream(
        &events,
        e2,
        &[e1.to_owned(), e3.to_owned()]
    ));
    assert!(!at_or_before_receipt_in_stream(
        &events,
        e4,
        &[e1.to_owned(), e3.to_owned()]
    ));
    // Unknown receipt or unknown event in cache: never suppresses.
    assert!(!at_or_before_receipt_in_stream(
        &events,
        e1,
        &[missing.to_owned()]
    ));
    assert!(!at_or_before_receipt_in_stream(
        &events,
        missing,
        &[e4.to_owned()]
    ));
}

fn timeline_message_json(
    event_id: &str,
    sent_ms: u64,
    body: &str,
    thread_root: Option<&str>,
) -> serde_json::Value {
    let mut content = serde_json::json!({ "msgtype": "m.text", "body": body });
    if let Some(root) = thread_root {
        content["m.relates_to"] = serde_json::json!({
            "rel_type": "m.thread",
            "event_id": root,
        });
    }
    serde_json::json!({
        "type": "m.room.message",
        "event_id": event_id,
        "sender": crate::matrix::left::testing::BOB,
        "origin_server_ts": sent_ms,
        "content": content,
    })
}

fn notification_for(message: &serde_json::Value) -> Notification {
    Notification {
        actions: vec![Action::Notify],
        event: RawAnySyncOrStrippedTimelineEvent::Sync(
            Raw::from_json_string(message.to_string()).unwrap(),
        ),
    }
}

async fn fake_room_with_stream(
    room_id: &str,
    timeline_events: Vec<serde_json::Value>,
    receipt_content: Option<serde_json::Value>,
) -> (super::super::spaces::fake::Server, Client, Room) {
    use super::super::spaces::fake;

    let bob_member = fake::state(
        "m.room.member",
        crate::matrix::left::testing::BOB,
        serde_json::json!({ "membership": "join", "displayname": "Bob" }),
    );
    let mut joined = fake::joined(false, vec![bob_member]);
    joined["timeline"]["events"] = serde_json::Value::Array(timeline_events);
    if let Some(content) = receipt_content {
        joined["ephemeral"] = serde_json::json!({
            "events": [{ "type": "m.receipt", "content": content }]
        });
    }
    let server = fake::Server::start(serde_json::json!({
        "join": { room_id: joined }
    }))
    .await;
    let client = fake::client(&server).await;
    let room = client
        .get_room(<&matrix_sdk::ruma::RoomId>::try_from(room_id).unwrap())
        .unwrap();
    (server, client, room)
}

#[tokio::test]
async fn notice_ignores_read_events_but_announces_late_arriving_messages() {
    use super::super::spaces::fake::ME;

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    // Simulate a room read at `read_ts`, followed in the stream by a late-arriving
    // bridged/federated message whose `origin_server_ts` is 20 s *earlier* than `read_ts`.
    let read_ts = now_ms.saturating_sub(10_000);
    let older_ts = read_ts.saturating_sub(5_000);
    let bridged_ts = read_ts.saturating_sub(20_000);
    let newer_ts = now_ms.saturating_sub(2_000);
    let (_, ignored) = watch::channel(IgnoredSet::default());
    let left = LeftRooms::default();

    // 1. No receipt stored: behaves as today (fresh message is announced).
    let no_receipt_ev = timeline_message_json("$m1:localhost", read_ts, "no receipt", None);
    let (server, client, room) =
        fake_room_with_stream("!none:localhost", vec![no_receipt_ev.clone()], None).await;
    let reqs_before = server.requests().len();
    let outcome = notice(
        notification_for(&no_receipt_ev),
        &room,
        &client,
        &ignored,
        &left,
    )
    .await;
    assert!(matches!(outcome, NoticeOutcome::Show(n) if n.body == "no receipt"));
    assert_eq!(
        server.requests().len(),
        reqs_before,
        "store/cache reads only"
    );

    // 2. Exact match on our own receipt suppresses even with an empty timeline cache
    // and no `ts`, while someone else's receipt never suppresses our notice.
    let exact_ev = timeline_message_json("$exact:localhost", newer_ts, "exact match", None);
    let bobs_ev = timeline_message_json("$bobs_only:localhost", newer_ts, "bob read it", None);
    let (server, client, room) = fake_room_with_stream(
        "!exact:localhost",
        vec![],
        Some(serde_json::json!({
            "$exact:localhost": {
                "m.read": { ME: {} }
            },
            "$bobs_only:localhost": {
                "m.read": { crate::matrix::left::testing::BOB: { "ts": now_ms } }
            }
        })),
    )
    .await;
    let reqs_before = server.requests().len();
    assert!(matches!(
        notice(notification_for(&exact_ev), &room, &client, &ignored, &left).await,
        NoticeOutcome::Ignore
    ));
    assert!(matches!(
        notice(notification_for(&bobs_ev), &room, &client, &ignored, &left).await,
        NoticeOutcome::Show(n) if n.body == "bob read it"
    ));
    assert_eq!(
        server.requests().len(),
        reqs_before,
        "store/cache reads only"
    );

    // 3. Public `main` receipt in stream order:
    //    [$older, $seen (receipt ts = read_ts), $late_bridged (ts < read_ts!), $newer]
    //    Replayed read events before/at `$seen` are ignored; the late-arriving
    //    bridged message after `$seen` in the stream is still announced despite its
    //    earlier `origin_server_ts`.
    let older_ev = timeline_message_json("$older:localhost", older_ts, "replayed old", None);
    let seen_ev = timeline_message_json("$seen:localhost", read_ts, "replayed read", None);
    let late_ev = timeline_message_json(
        "$late_bridged:localhost",
        bridged_ts,
        "late bridged signal msg",
        None,
    );
    let newer_ev = timeline_message_json("$newer:localhost", newer_ts, "fresh", None);
    let (server, client, room) = fake_room_with_stream(
        "!main-public:localhost",
        vec![
            older_ev.clone(),
            seen_ev.clone(),
            late_ev.clone(),
            newer_ev.clone(),
        ],
        Some(serde_json::json!({
            "$seen:localhost": {
                "m.read": { ME: { "ts": read_ts, "thread_id": "main" } }
            }
        })),
    )
    .await;
    let reqs_before = server.requests().len();
    assert!(matches!(
        notice(notification_for(&older_ev), &room, &client, &ignored, &left).await,
        NoticeOutcome::Ignore
    ));
    assert!(matches!(
        notice(notification_for(&seen_ev), &room, &client, &ignored, &left).await,
        NoticeOutcome::Ignore
    ));
    assert!(matches!(
        notice(notification_for(&late_ev), &room, &client, &ignored, &left).await,
        NoticeOutcome::Show(n) if n.body == "late bridged signal msg"
    ));
    assert!(matches!(
        notice(notification_for(&newer_ev), &room, &client, &ignored, &left).await,
        NoticeOutcome::Show(n) if n.body == "fresh"
    ));
    assert_eq!(
        server.requests().len(),
        reqs_before,
        "store/cache reads only"
    );

    // 4. Private (`m.read.private`) receipt follows the same stream-order rule.
    let (server, client, room) = fake_room_with_stream(
        "!main-private:localhost",
        vec![older_ev.clone(), seen_ev.clone(), late_ev.clone()],
        Some(serde_json::json!({
            "$seen:localhost": {
                "m.read.private": { ME: { "ts": read_ts, "thread_id": "main" } }
            }
        })),
    )
    .await;
    let reqs_before = server.requests().len();
    assert!(matches!(
        notice(notification_for(&older_ev), &room, &client, &ignored, &left).await,
        NoticeOutcome::Ignore
    ));
    assert!(matches!(
        notice(notification_for(&seen_ev), &room, &client, &ignored, &left).await,
        NoticeOutcome::Ignore
    ));
    assert!(matches!(
        notice(notification_for(&late_ev), &room, &client, &ignored, &left).await,
        NoticeOutcome::Show(n) if n.body == "late bridged signal msg"
    ));
    assert_eq!(
        server.requests().len(),
        reqs_before,
        "store/cache reads only"
    );
}

/// With a join the last messages from before it come too, fresh ones among them: no news.
/// What is written after it is, and so is what came before we changed our name.
#[tokio::test]
async fn what_was_written_before_we_joined_is_not_announced() {
    use super::super::spaces::fake::ME;

    let message = |id: &str| timeline_message_json(id, now_ms(), id, None);
    let joins = |before: Option<&str>| {
        let join = serde_json::json!({ "membership": "join" });
        let mut event = super::super::spaces::fake::state("m.room.member", ME, join);
        event["sender"] = serde_json::json!(ME);
        event["origin_server_ts"] = serde_json::json!(now_ms());
        if let Some(before) = before {
            let before = serde_json::json!({ "membership": before });
            event["unsigned"] = serde_json::json!({ "prev_content": before });
        }
        event
    };
    let (_, ignored) = watch::channel(IgnoredSet::default());
    let left = LeftRooms::default();
    for (name, before, first_told) in [
        ("open to all", None, 2),
        ("invited", Some("invite"), 2),
        ("again", Some("leave"), 2),
        ("a new name", Some("join"), 0),
    ] {
        let messages = ["$1", "$2", "$3"].map(message);
        let [first, second, third] = messages.clone();
        let stream = vec![first, second, joins(before), third];
        let (server, client, room) = fake_room_with_stream("!lively:localhost", stream, None).await;
        let requests = server.requests().len();
        let mut told = Vec::new();
        for message in &messages {
            let notification = notification_for(message);
            let outcome = notice(notification, &room, &client, &ignored, &left).await;
            if let NoticeOutcome::Show(notice) = outcome {
                told.push(notice.body);
            }
        }
        assert_eq!(told, ["$1", "$2", "$3"][first_told..], "{name}");
        let asked = server.requests().len() - requests;
        assert_eq!(asked, 0, "store/cache reads only");
    }
}

#[tokio::test]
async fn notice_respects_thread_receipts_without_letting_main_hide_threads() {
    use super::super::spaces::fake::ME;

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let read_ts = now_ms.saturating_sub(10_000);
    let earlier = read_ts.saturating_sub(5_000);
    let bridged_ts = read_ts.saturating_sub(20_000);
    let (_, ignored) = watch::channel(IgnoredSet::default());
    let left = LeftRooms::default();

    // 1. A `main` receipt suppresses an earlier main-timeline event in the stream,
    //    but does NOT suppress an unread thread reply even if that reply sits earlier
    //    in the room's stream.
    let main_old = timeline_message_json("$main_old:localhost", earlier, "old main", None);
    let reply_unread = timeline_message_json(
        "$reply:localhost",
        earlier,
        "unread thread",
        Some("$root:localhost"),
    );
    let main_seen = timeline_message_json("$main_seen:localhost", read_ts, "read main", None);
    let (server, client, room) = fake_room_with_stream(
        "!main-vs-thread:localhost",
        vec![main_old.clone(), reply_unread.clone(), main_seen],
        Some(serde_json::json!({
            "$main_seen:localhost": {
                "m.read": { ME: { "ts": read_ts, "thread_id": "main" } }
            }
        })),
    )
    .await;
    let reqs_before = server.requests().len();
    assert!(matches!(
        notice(notification_for(&main_old), &room, &client, &ignored, &left).await,
        NoticeOutcome::Ignore
    ));
    assert!(matches!(
        notice(notification_for(&reply_unread), &room, &client, &ignored, &left).await,
        NoticeOutcome::Show(n)
            if n.body == "unread thread" && n.thread.as_deref() == Some("$root:localhost")
    ));
    assert_eq!(
        server.requests().len(),
        reqs_before,
        "store/cache reads only"
    );

    // 2. Public & private thread receipts suppress earlier/exact replies in their
    //    thread, announce late-arriving replies after the receipt (even with earlier
    //    `origin_server_ts`), and never hide another thread or the main timeline.
    let main_msg = timeline_message_json("$main_msg:localhost", earlier, "main still unread", None);
    let t1_old = timeline_message_json(
        "$t1_old:localhost",
        earlier,
        "old t1",
        Some("$root1:localhost"),
    );
    let t3_old = timeline_message_json(
        "$t3_old:localhost",
        earlier,
        "other thread",
        Some("$root3:localhost"),
    );
    let t1_seen = timeline_message_json(
        "$t1_seen:localhost",
        read_ts,
        "seen t1",
        Some("$root1:localhost"),
    );
    let t2_seen = timeline_message_json(
        "$t2_seen:localhost",
        read_ts,
        "exact t2",
        Some("$root2:localhost"),
    );
    let t1_late = timeline_message_json(
        "$t1_late:localhost",
        bridged_ts,
        "late t1",
        Some("$root1:localhost"),
    );
    let (server, client, room) = fake_room_with_stream(
        "!threaded:localhost",
        vec![
            main_msg.clone(),
            t1_old.clone(),
            t3_old.clone(),
            t1_seen,
            t2_seen.clone(),
            t1_late.clone(),
        ],
        Some(serde_json::json!({
            "$t1_seen:localhost": {
                "m.read": { ME: { "ts": read_ts, "thread_id": "$root1:localhost" } }
            },
            "$t2_seen:localhost": {
                "m.read.private": { ME: { "ts": read_ts, "thread_id": "$root2:localhost" } }
            }
        })),
    )
    .await;
    let reqs_before = server.requests().len();
    assert!(matches!(
        notice(notification_for(&t1_old), &room, &client, &ignored, &left).await,
        NoticeOutcome::Ignore
    ));
    assert!(matches!(
        notice(notification_for(&t2_seen), &room, &client, &ignored, &left).await,
        NoticeOutcome::Ignore
    ));
    assert!(matches!(
        notice(notification_for(&t1_late), &room, &client, &ignored, &left).await,
        NoticeOutcome::Show(n) if n.body == "late t1"
    ));
    assert!(matches!(
        notice(notification_for(&t3_old), &room, &client, &ignored, &left).await,
        NoticeOutcome::Show(n) if n.body == "other thread"
    ));
    assert!(matches!(
        notice(notification_for(&main_msg), &room, &client, &ignored, &left).await,
        NoticeOutcome::Show(n) if n.body == "main still unread"
    ));
    assert_eq!(
        server.requests().len(),
        reqs_before,
        "store/cache reads only"
    );

    // 3. An unthreaded receipt covers earlier main and thread events in the stream,
    //    while still announcing a late-arriving event after it with an earlier clock.
    let main_before = timeline_message_json("$main_b:localhost", earlier, "main", None);
    let reply_before = timeline_message_json(
        "$reply_b:localhost",
        earlier,
        "thread",
        Some("$root:localhost"),
    );
    let wide_seen = timeline_message_json("$wide:localhost", read_ts, "wide", None);
    let reply_late = timeline_message_json(
        "$reply_late:localhost",
        bridged_ts,
        "late thread",
        Some("$root:localhost"),
    );
    let (server, client, room) = fake_room_with_stream(
        "!room-wide:localhost",
        vec![
            main_before.clone(),
            reply_before.clone(),
            wide_seen,
            reply_late.clone(),
        ],
        Some(serde_json::json!({
            "$wide:localhost": {
                "m.read.private": { ME: { "ts": read_ts } }
            }
        })),
    )
    .await;
    let reqs_before = server.requests().len();
    assert!(matches!(
        notice(
            notification_for(&main_before),
            &room,
            &client,
            &ignored,
            &left
        )
        .await,
        NoticeOutcome::Ignore
    ));
    assert!(matches!(
        notice(
            notification_for(&reply_before),
            &room,
            &client,
            &ignored,
            &left
        )
        .await,
        NoticeOutcome::Ignore
    ));
    assert!(matches!(
        notice(notification_for(&reply_late), &room, &client, &ignored, &left).await,
        NoticeOutcome::Show(n) if n.body == "late thread"
    ));
    assert_eq!(
        server.requests().len(),
        reqs_before,
        "store/cache reads only"
    );
}

/// A client in the room `!late:localhost`, whose server leaves our own membership out
/// until it is asked for the members. Each sync brings the next of `answers`, the room as
/// the sync has it; `muted` if the account's rules keep the room quiet.
async fn late_room(
    answers: Vec<serde_json::Value>,
    muted: bool,
) -> (super::super::spaces::fake::Server, Client, Room) {
    use super::super::spaces::fake;
    use serde_json::json;

    const ROOM: &str = "!late:localhost";
    let member = |who: &str| {
        let mut event = fake::state("m.room.member", who, json!({ "membership": "join" }));
        event["room_id"] = json!(ROOM);
        event
    };
    let bob = crate::matrix::left::testing::BOB;
    let members = json!({ "chunk": [member(bob), member(fake::ME)] }).to_string();
    let quiet = json!({ "global": { "override": [{
        "rule_id": ROOM,
        "default": false,
        "enabled": true,
        "conditions": [{ "kind": "event_match", "key": "room_id", "pattern": ROOM }],
        "actions": [],
    }] } });
    let syncs = std::sync::atomic::AtomicUsize::new(0);
    let server = fake::Server::answering(
        json!({}),
        Box::new(move |request| {
            if request.path.ends_with("/members") {
                return Some(fake::Reply::Json(members.clone()));
            }
            if !request.path.ends_with("/sync") {
                return None;
            }
            let at = syncs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut answer = json!({ "next_batch": format!("s{}", at + 1) });
            if let Some(room) = answers.get(at) {
                answer["rooms"] = json!({ "join": { ROOM: room } });
            }
            if muted && at == 0 {
                answer["account_data"] =
                    json!({ "events": [{ "type": "m.push_rules", "content": quiet }] });
            }
            Some(fake::Reply::Json(answer.to_string()))
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let room = client.rooms().pop().expect("the room");
    let own = room.get_member_no_sync(room.own_user_id()).await.unwrap();
    assert!(own.is_none(), "our membership is not known yet");
    (server, client, room)
}

/// Someone who announces for `client`, where `@eve:localhost` is ignored, and what is
/// said.
fn announcer(client: &Client) -> (Announcer, crate::matrix::MatrixEventRx) {
    let (events, said) = crate::matrix::matrix_event_channel();
    let eve = matrix_sdk::ruma::user_id!("@eve:localhost").to_owned();
    let (_, ignored) = watch::channel(IgnoredSet::new([eve].into()));
    let announcer = Announcer {
        client: client.clone(),
        events,
        ignored,
        left: LeftRooms::default(),
        read_here: ReadHere::default(),
        told: Told::default(),
    };
    (announcer, said)
}

/// What was said so far: the text, or that it was kept quiet.
fn told(said: &mut crate::matrix::MatrixEventRx) -> Vec<String> {
    std::iter::from_fn(|| said.try_recv().ok())
        .map(|event| match event {
            MatrixEvent::LateNotice(notice) => {
                let thread = notice.thread.map(|root| format!(", in {root}"));
                let loud = if notice.highlight { ", loud" } else { "" };
                format!("{}{loud}{}", notice.body, thread.unwrap_or_default())
            }
            MatrixEvent::SuppressedNotice { .. } => "suppressed".to_owned(),
            other => panic!("{other:?}"),
        })
        .collect()
}

fn now_ms() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    u64::try_from(now.as_millis()).unwrap()
}

/// What came without rules is announced as any other message is: not what is old, was
/// read (on another device, or as we wrote after it), is redacted, or an edit; not what
/// an ignored person says; a thread by itself. Oldest first, and only once.
#[tokio::test]
async fn what_came_without_rules_is_announced_by_the_same_rules_as_the_rest() {
    use super::super::spaces::fake::ME;
    use serde_json::json;

    let now = now_ms();
    let said = |id: &str, body: &str| timeline_message_json(id, now, body, None);
    let reply = |id: &str, body: &str, root: &str| timeline_message_json(id, now, body, Some(root));
    let mut ours = reply("$ours", "ours", "$root1");
    ours["sender"] = json!(ME);
    let mut redacted = said("$redacted", "gone");
    redacted["unsigned"] = json!({ "redacted_because": { "type": "m.room.redaction" } });
    let mut edit = said("$edit", "* two");
    edit["content"]["m.relates_to"] = json!({ "rel_type": "m.replace", "event_id": "$plain" });
    edit["content"]["m.new_content"] = json!({ "msgtype": "m.text", "body": "two" });
    let mut ignored = said("$ignored", "from someone ignored");
    ignored["sender"] = json!("@eve:localhost");
    let mut mention = said("$mention", "look here");
    mention["content"]["m.mentions"] = json!({ "user_ids": [ME] });
    let answer = json!({
        "timeline": { "events": [
            timeline_message_json("$old", now - 180_000, "three minutes ago", None),
            said("$read", "read elsewhere"),
            reply("$answered", "answered", "$root1"),
            ours,
            reply("$other", "in another thread", "$root2"),
            said("$plain", "one"),
            redacted,
            edit,
            ignored,
            mention,
        ] },
        "ephemeral": { "events": [{
            "type": "m.receipt",
            "content": { "$read": { "m.read": { ME: { "ts": now, "thread_id": "main" } } } },
        }] },
    });
    for muted in [false, true] {
        let (_server, client, room) = late_room(vec![answer.clone()], muted).await;
        let (announcer, mut events) = announcer(&client);
        let (cache, _drops) = crate::matrix::cache::room(&room).await.unwrap();
        let messages = cache.events().await.unwrap();
        assert_eq!(messages.len(), 10);
        // While our membership is not known nothing can be said, and nothing is lost.
        let mut seen = HashSet::new();
        announcer.look_at(&room, &messages, &mut seen).await;
        assert_eq!(told(&mut events), [""; 0]);

        room.sync_members().await.unwrap();
        announcer.look_at(&room, &messages, &mut seen).await;
        let wanted: &[&str] = if muted {
            &[]
        } else {
            &[
                "in another thread, in $root2",
                "one",
                "suppressed",
                "look here, loud",
            ]
        };
        assert_eq!(told(&mut events), wanted, "muted: {muted}");
        announcer.look_at(&room, &messages, &mut seen).await;
        assert_eq!(told(&mut events), [""; 0], "again");
    }
}

/// Whoever wrote in a room after a message has read it, with whatever kind of event.
#[test]
fn nothing_from_before_our_own_newest_message_is_late_news() {
    let event = |id: &str, sender: &str, rules: bool| {
        let mut json = timeline_message_json(id, now_ms(), "text", None);
        json["sender"] = serde_json::json!(sender);
        let mut event =
            TimelineEvent::from_plaintext(Raw::from_json_string(json.to_string()).unwrap());
        if rules {
            event.set_push_actions(vec![Action::Notify]);
        }
        event
    };
    let (me, bob) = ("@alice:localhost", "@bob:localhost");
    let own = <&UserId>::try_from(me).unwrap();
    let ids = |events: &[TimelineEvent]| -> Vec<String> {
        late_news(events, own)
            .into_iter()
            .map(|event| event.event_id().unwrap().to_string())
            .collect()
    };
    let events = [
        event("$1", bob, false),
        event("$2", me, false),
        event("$3", bob, false),
        // Announced when it came.
        event("$4", bob, true),
        event("$5", bob, false),
    ];
    assert_eq!(ids(&events), ["$3", "$5"]);
    assert_eq!(ids(&events[..2]), [""; 0]);
}

/// An answer that the SDK took in before it had the members, and whose messages it gives
/// to the room's cache only afterwards: they are announced as well, once. What came with
/// rules is left to the SDK.
#[tokio::test]
async fn a_message_still_on_its_way_when_the_members_come_is_announced_too() {
    use serde_json::json;

    let now = now_ms();
    let answer = |events: serde_json::Value| json!({ "timeline": { "events": events } });
    let answers = vec![
        answer(json!([])),
        answer(json!([timeline_message_json(
            "$1",
            now,
            "on its way",
            None
        )])),
        answer(json!([timeline_message_json(
            "$2",
            now,
            "with rules",
            None
        )])),
        answer(json!([timeline_message_json(
            "$3",
            now,
            "with rules too",
            None
        )])),
    ];
    let (_server, client, room) = late_room(answers, false).await;
    let (announcer, mut events) = announcer(&client);
    let (members_came, rooms) = mpsc::unbounded_channel();
    members_came.send(room.room_id().to_owned()).unwrap();
    let changes = crate::matrix::cache::changes(&client).unwrap();
    let work = tokio::spawn(announcer.run(rooms, changes));
    client.sync_once(SyncSettings::default()).await.unwrap();
    room.sync_members().await.unwrap();
    client.sync_once(SyncSettings::default()).await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(5), events.recv()).await;
    assert!(
        matches!(first, Ok(Some(MatrixEvent::LateNotice(notice))) if notice.body == "on its way")
    );
    client.sync_once(SyncSettings::default()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(told(&mut events), [""; 0]);
    work.abort();
}

/// The list of who is ignored comes in the same answer, and the tracker has not taken it in.
#[tokio::test]
async fn a_message_that_comes_with_the_word_that_its_sender_is_ignored_is_kept_quiet() {
    use super::super::spaces::fake;
    use serde_json::json;

    let bob = crate::matrix::left::testing::BOB;
    for ignores in [false, true] {
        let mut message = timeline_message_json("$1", now_ms(), "hello", None);
        message["content"]["m.mentions"] = json!({ "user_ids": [fake::ME] });
        let mut room = fake::joined(false, vec![]);
        room["timeline"]["events"] = json!([message]);
        let mut news = json!({
            "next_batch": "s2",
            "rooms": { "join": { "!r:localhost": room } },
        });
        if ignores {
            let content = json!({ "ignored_users": { bob: {} } });
            news["account_data"] =
                json!({ "events": [{ "type": "m.ignored_user_list", "content": content }] });
        }
        let news = news.to_string();
        let syncs = std::sync::atomic::AtomicUsize::new(0);
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| {
                let second = request.path.ends_with("/sync")
                    && syncs.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1;
                second.then(|| fake::Reply::Json(news.clone()))
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let (events, mut said) = crate::matrix::matrix_event_channel();
        let (_nobody, ignored) = watch::channel(IgnoredSet::default());
        let _watch = watch(&client, events, ignored, LeftRooms::default()).await;
        client.sync_once(SyncSettings::default()).await.unwrap();
        match said.try_recv() {
            Ok(MatrixEvent::Notice(notice)) if !ignores => assert_eq!(notice.body, "hello"),
            Ok(MatrixEvent::SuppressedNotice { .. }) if ignores => {}
            other => panic!("ignores: {ignores}, {other:?}"),
        }
        assert!(said.try_recv().is_err());
    }
}

/// Whoever was ignored before is so from the start, without the server saying it again.
#[tokio::test]
async fn who_is_ignored_is_known_from_the_store_after_a_restart() {
    use super::super::spaces::fake;
    use serde_json::json;

    let bob = crate::matrix::left::testing::BOB;
    let content = json!({ "ignored_users": { bob: {} } });
    let first = json!({
        "next_batch": "s1",
        "account_data": { "events": [{ "type": "m.ignored_user_list", "content": content }] },
    });
    let first = std::sync::Mutex::new(Some(first.to_string()));
    let server = fake::Server::answering(
        json!({}),
        Box::new(move |request| {
            let sync = request.path.ends_with("/sync");
            let first = sync.then(|| first.lock().unwrap().take()).flatten();
            first.map(fake::Reply::Json)
        }),
    )
    .await;
    let stores = std::env::temp_dir().join(format!("matrix-rat-ignored-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&stores);
    let (_nobody, ignored) = watch::channel(IgnoredSet::default());
    for start in ["first", "second"] {
        let client = fake::client_with_databases(&server, &stores).await;
        let bob = UserId::parse(bob).unwrap();
        assert!(is_ignored(&client, &ignored, &bob), "{start} start");
    }
    let _ = std::fs::remove_dir_all(&stores);
}

/// Who has the members first is told, and then the worker's own fetch ends: the room is
/// named twice, its message is announced once.
#[tokio::test]
async fn a_room_named_twice_has_its_message_announced_once() {
    use serde_json::json;

    let late = timeline_message_json("$1", now_ms(), "early", None);
    let mut ignored = timeline_message_json("$2", now_ms(), "from someone ignored", None);
    ignored["sender"] = json!("@eve:localhost");
    let answers = vec![json!({ "timeline": { "events": [late, ignored] } })];
    let (_server, client, room) = late_room(answers, false).await;
    room.sync_members().await.unwrap();
    let (announcer, mut events) = announcer(&client);
    let (members_came, rooms) = mpsc::unbounded_channel();
    let changes = crate::matrix::cache::changes(&client).unwrap();
    let work = tokio::spawn(announcer.run(rooms, changes));
    for _ in 0..2 {
        members_came.send(room.room_id().to_owned()).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(told(&mut events), ["early", "suppressed"]);
    work.abort();
}

/// A message the SDK applied no rules to is one that came before our membership was known;
/// one that it cannot read never has any, and what is no message or our own is no news.
#[test]
fn only_a_message_of_somebody_else_that_can_be_read_came_without_rules() {
    use serde_json::json;

    let own = matrix_sdk::ruma::user_id!("@alice:localhost");
    let text = json!({ "msgtype": "m.text", "body": "hi" });
    let came = |sender: &str, content: &serde_json::Value, rules: bool| {
        super::came_without_rules(&cached("$1", sender, content.clone(), rules), own)
    };
    assert!(came("@bob:localhost", &text, false));
    assert!(!came("@bob:localhost", &text, true));
    assert!(!came("@alice:localhost", &text, false));
    assert!(!came("@bob:localhost", &json!({ "msgtype": 1 }), false));
    let joined = json!({
        "type": "m.room.member",
        "state_key": "@bob:localhost",
        "event_id": "$2",
        "sender": "@bob:localhost",
        "origin_server_ts": 1,
        "content": { "membership": "join" },
    });
    let joined = Raw::from_json_string(joined.to_string()).unwrap();
    assert!(!super::came_without_rules(
        &TimelineEvent::from_plaintext(joined),
        own
    ));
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

/// What was told is told once, whoever tells it, and no more is remembered than may be.
#[test]
fn a_message_is_told_for_the_first_time_once() {
    let id = |id: &str| EventId::parse(id).unwrap();
    let told = Told::default();
    let elsewhere = told.clone();
    assert!(told.first(&id("$1")));
    assert!(!elsewhere.first(&id("$1")));
    assert!(elsewhere.first(&id("$2")));
    for n in 0..2 * Told::MOST {
        told.first(&id(&format!("$more{n}")));
    }
    assert!(lock_or_recover(&told.0).len() <= Told::MOST);
    // The oldest went, one for each that came.
    for n in Told::MOST..2 * Told::MOST {
        assert!(!told.first(&id(&format!("$more{n}"))), "{n}");
    }
    assert!(told.first(&id("$1")));
}

/// What was read here covers what came before it, in its own thread only.
#[test]
fn what_was_read_here_covers_what_came_before_it() {
    let text = serde_json::json!({ "msgtype": "m.text", "body": "hi" });
    let events: Vec<_> = ["$1", "$2", "$3"]
        .iter()
        .map(|id| cached(id, "@bob:localhost", text.clone(), false))
        .collect();
    let room = RoomId::parse("!r:localhost").unwrap();
    let id = |id: &str| EventId::parse(id).unwrap();
    let here = ReadHere::default();
    let covers = |root: Option<&str>, of: &str| here.covers(&events, &room, root, &id(of));
    assert!(!covers(None, "$1"));
    here.read(&room, None, id("$2"));
    assert!(covers(None, "$1") && covers(None, "$2") && !covers(None, "$3"));
    assert!(!covers(Some("$1"), "$2"));
    here.read(&room, Some("$1"), id("$3"));
    assert!(covers(Some("$1"), "$2"));
    assert!(!covers(None, "$3"));
    for n in 0..2 * ReadHere::MOST {
        here.read(&room, Some(&format!("${n}")), id("$3"));
    }
    assert!(lock_or_recover(&here.0).len() <= ReadHere::MOST);
    for n in ReadHere::MOST..2 * ReadHere::MOST {
        assert!(covers(Some(&format!("${n}")), "$3"), "{n}");
    }
    assert!(!covers(None, "$1"));
}

/// So much changed at once that nobody can say in which rooms: the rooms that are waited
/// for are looked at all the same.
#[tokio::test]
async fn a_message_still_on_its_way_is_announced_when_too_much_changed_at_once() {
    use serde_json::json;

    let late = timeline_message_json("$1", now_ms(), "on its way", None);
    let answers = vec![
        json!({ "timeline": { "events": [] } }),
        json!({ "timeline": { "events": [late] } }),
    ];
    let (_server, client, room) = late_room(answers, false).await;
    let (announcer, mut events) = announcer(&client);
    let (members_came, rooms) = mpsc::unbounded_channel();
    members_came.send(room.room_id().to_owned()).unwrap();
    // Room for one change.
    let (tell, changes) = broadcast::channel(1);
    let work = tokio::spawn(announcer.run(rooms, changes));
    client.sync_once(SyncSettings::default()).await.unwrap();
    room.sync_members().await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(told(&mut events), [""; 0]);
    for other in ["!a:localhost", "!b:localhost"] {
        let room_id = RoomId::parse(other).unwrap();
        tell.send(RoomEventCacheGenericUpdate { room_id }).unwrap();
    }
    let first = tokio::time::timeout(Duration::from_secs(5), events.recv()).await;
    assert!(
        matches!(first, Ok(Some(MatrixEvent::LateNotice(notice))) if notice.body == "on its way")
    );
    work.abort();
}

/// The real worker at a server that leaves our own membership out and takes its time with
/// the member list: a message that comes meanwhile is announced once the list is there,
/// and only once. What is old is not, and what comes later is announced as ever.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_came_before_our_membership_was_known_is_announced_afterwards() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use serde_json::json;

    use super::super::spaces::fake;
    use crate::matrix::{SecretStoreMode, WorkerOptions, spawn_with};

    const ROOM: &str = "!r:localhost";
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let members = Arc::new(tokio::sync::Semaphore::new(0));
    let more = Arc::new(AtomicBool::new(false));
    let sync = fake::syncing({
        let (members, more) = (members.clone(), more.clone());
        move |answer| match answer {
            0 => Some(json!({ ROOM: {
                "name": "Room",
                "initial": true,
                "bump_stamp": 1,
                "required_state": [
                    fake::state("m.room.create", "", json!({ "creator": fake::ME })),
                    fake::state(
                        "m.room.member",
                        crate::matrix::left::testing::BOB,
                        json!({ "membership": "join", "displayname": "Bob" }),
                    ),
                ],
                "timeline": [
                    timeline_message_json("$old", now_ms - 600_000, "ten minutes ago", None),
                ],
            } })),
            1 => Some(json!({ ROOM: {
                "bump_stamp": 2,
                "timeline": [timeline_message_json("$early", now_ms, "early", None)],
            } })),
            // Asked for what follows the early one: that was taken in, without rules.
            2 => {
                members.add_permits(1);
                more.load(Ordering::SeqCst).then(|| {
                    json!({ ROOM: {
                        "bump_stamp": 3,
                        "timeline": [timeline_message_json("$later", now_ms, "later", None)],
                    } })
                })
            }
            _ => None,
        }
    });
    let listed = |who: &str| {
        let mut event = fake::state(
            "m.room.member",
            who,
            json!({ "membership": "join", "displayname": "Bob" }),
        );
        event["room_id"] = json!(ROOM);
        event
    };
    let list = json!({ "chunk": [
        listed(crate::matrix::left::testing::BOB),
        listed(fake::ME),
    ] })
    .to_string();
    let server = fake::Server::answering(
        json!({}),
        Box::new(move |request| {
            if request.path.ends_with("/members") {
                return Some(fake::Reply::Held(members.clone(), list.clone()));
            }
            sync(request)
        }),
    )
    .await;

    let root = std::env::temp_dir().join(format!("matrix-rat-late-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "late".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) = spawn_with(paths, WorkerOptions::agent(SecretStoreMode::File));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    let mut said = Vec::new();
    for _ in 0..2 {
        let next = async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Notice(notice) => return notice.body,
                    MatrixEvent::LateNotice(notice) => {
                        return format!("{}, late", notice.body);
                    }
                    _ => {}
                }
            }
        };
        if let Ok(body) = tokio::time::timeout(Duration::from_secs(10), next).await {
            said.push(body);
        }
        more.store(true, Ordering::SeqCst);
    }
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(said, ["early, late", "later"]);
}

#[tokio::test]
async fn no_members_are_fetched_for_a_room_left_here() {
    use matrix_sdk::ruma::room_id;
    use matrix_sdk_ui::room_list_service::RoomListItem;

    let room = room_id!("!quiet:localhost");
    let client = Server {
        without_members: vec![room.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
    let left = LeftRooms::default();
    left.mark(room);
    let mut own = OwnMembers::default();
    own.ensure(&rooms, &left);
    assert!(own.tried.is_empty());
    assert!(own.checks.is_empty());
    assert!(own.fetches.is_empty());
    // The same room, not left: its local check runs off the loop without recounting,
    // then `ensure` promotes the missing room into a fetch.
    assert!(!own.ensure(&rooms, &LeftRooms::default()));
    assert!(own.checking.rooms.contains_key(room));
    assert!(own.tried.is_empty());
    assert!(!own.finished().await);
    assert!(own.missing.contains(room));
    assert!(!own.ensure(&rooms, &LeftRooms::default()));
    assert!(own.tried.contains(room));
    assert_eq!(own.fetches.len(), 1);
}

#[tokio::test]
async fn known_own_member_marks_fine_without_recount_or_counting_against_most() {
    use matrix_sdk::ruma::room_id;
    use matrix_sdk_ui::room_list_service::RoomListItem;

    let room = room_id!("!known:localhost");
    let client = Server {
        joined: vec![room.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
    let left = LeftRooms::default();
    let mut own = OwnMembers::default();
    // `ensure` is non-blocking: the local store check runs in `checks`, not inline.
    assert!(!own.ensure(&rooms, &left));
    assert!(own.checking.rooms.contains_key(room));
    assert!(own.fine.is_empty());
    assert!(own.tried.is_empty());
    // A "known" outcome moves the room to `fine` without triggering a recount or
    // counting against `MOST`.
    assert!(!own.finished().await);
    assert!(own.fine.contains(room));
    assert!(own.tried.is_empty());
    assert!(own.missing.is_empty());
    assert!(own.late.is_empty());
    assert!(own.checking.rooms.is_empty());
    assert!(!own.ensure(&rooms, &left));
    assert!(own.checks.is_empty());
    assert!(own.fetches.is_empty());
}

/// What is remembered of a room where we are not any more: nothing.
fn assert_nothing_is_remembered(own: &OwnMembers) {
    let rooms = [&own.unruled, &own.fine, &own.tried, &own.missing];
    assert_eq!(rooms.map(HashSet::len), [0; 4]);
    let running = [
        &own.awaited,
        &own.checking,
        &own.fetching,
        &own.late_counting,
    ];
    assert_eq!(running.map(|of| of.rooms.len()), [0; 4]);
    assert!(own.failed_checks.is_empty() && own.panic_counts.is_empty());
    assert!(own.late.is_empty() && own.late_cached.is_empty() && own.late_stamp.is_empty());
}

#[tokio::test]
async fn nothing_is_remembered_of_a_room_once_we_are_out_of_it() {
    use matrix_sdk::ruma::room_id;
    use matrix_sdk_ui::room_list_service::RoomListItem;

    let id = || room_id!("!known:localhost").to_owned();
    let client = Server {
        joined: vec!["!known:localhost"],
        ..Server::default()
    }
    .client()
    .await;
    let running = || Running {
        rooms: HashMap::from([(id(), 1)]),
        started: 1,
    };
    let everything = || OwnMembers {
        unruled: HashSet::from([id()]),
        awaited: running(),
        fetching: running(),
        late_counting: running(),
        fine: HashSet::from([id()]),
        tried: HashSet::from([id()]),
        checking: running(),
        missing: HashSet::from([id()]),
        failed_checks: HashMap::from([(id(), Instant::now())]),
        panic_counts: HashMap::from([(id(), 1)]),
        late: HashMap::from([(id(), HashMap::new())]),
        late_cached: HashMap::from([(id(), LateCounts::default())]),
        late_stamp: HashMap::from([(id(), (1, (1, 1), None))]),
        client: Some(client.clone()),
        ..OwnMembers::default()
    };
    let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
    // Left here, though it looks joined still.
    let left = LeftRooms::default();
    left.mark(&id());
    let mut own = everything();
    own.ensure(&rooms, &left);
    assert_nothing_is_remembered(&own);
    // Left wherever; and then it goes from the list, too.
    client.rooms().pop().unwrap().leave().await.unwrap();
    for rooms in [rooms, Default::default()] {
        let mut own = everything();
        own.ensure(&rooms, &LeftRooms::default());
        assert_nothing_is_remembered(&own);
    }
}

/// What a task that runs for a room can answer.
#[derive(Clone, Copy, Debug)]
enum Answer {
    /// Whether the member list came.
    List(bool),
    /// The members are fetched, and whether there are unread messages.
    Fetch(bool),
    /// Whether our membership is known; nothing, as it panicked.
    Check(Option<bool>),
    /// The late messages are counted, or all of them are done with.
    Count { done: bool },
}

impl Answer {
    fn start(self, own: &mut OwnMembers, room_id: OwnedRoomId) -> Task {
        let running = match self {
            Self::List(_) => &mut own.awaited,
            Self::Fetch(_) => &mut own.fetching,
            Self::Check(_) => &mut own.checking,
            Self::Count { .. } => &mut own.late_counting,
        };
        running.start(room_id)
    }

    fn comes(self, own: &mut OwnMembers, task: Task) {
        match self {
            Self::List(came) => own.took_list::<()>(Ok((task, came))),
            Self::Fetch(unread) => {
                own.took_fetch::<()>(Some(Ok((task, Some(unread)))));
            }
            Self::Check(known) => own.took_check::<()>(Some(Ok((task, known)))),
            Self::Count { done } => {
                let outcome = LateCountOutcome {
                    counts: LateCounts {
                        late: (1, 1),
                        beside: (0, 0),
                    },
                    known: HashMap::new(),
                    done,
                };
                own.took_late::<()>(Some(Ok((task, Some(outcome)))));
            }
        }
    }
}

/// A room is left and joined again while a task runs for it, and then that one answers.
/// Another of its kind may run for the room by then, whose answer still counts.
#[test]
fn an_answer_from_before_we_left_a_room_changes_nothing_once_we_joined_it_again() {
    let id = || matrix_sdk::ruma::room_id!("!r:localhost").to_owned();
    let remembered = |own: &OwnMembers| {
        (
            (own.unruled.clone(), own.fine.clone(), own.missing.clone()),
            (own.panic_counts.clone(), own.failed_checks.clone()),
            (own.late.clone(), own.late_stamp.clone()),
            own.late_cached.get(&id()).map(|counts| counts.late),
        )
    };
    let answers = [
        Answer::List(true),
        Answer::List(false),
        Answer::Fetch(true),
        Answer::Check(Some(true)),
        Answer::Check(Some(false)),
        Answer::Check(None),
        Answer::Count { done: false },
        Answer::Count { done: true },
    ];
    let mut wrong = Vec::new();
    for answer in answers {
        for another in [false, true] {
            let mut own = OwnMembers::default();
            let old = answer.start(&mut own, id());
            own.forget_left(&Default::default(), &LeftRooms::default());
            assert_nothing_is_remembered(&own);
            own.unruled.insert(id());
            own.late.insert(id(), HashMap::new());
            own.late_stamp.insert(id(), (1, (0, 0), None));
            let new = another.then(|| answer.start(&mut own, id()));
            let before = remembered(&own);
            answer.comes(&mut own, old);
            if remembered(&own) != before {
                wrong.push(format!("{answer:?} was taken, another: {another}"));
            }
            if let Some(new) = new {
                answer.comes(&mut own, new);
                if remembered(&own) == before {
                    wrong.push(format!("{answer:?} of the new one was not taken"));
                }
            }
        }
    }
    assert_eq!(wrong, [""; 0]);
}

/// Nor is a room waited for that nobody can answer for.
#[tokio::test]
async fn a_named_room_is_given_up_when_nobody_can_answer_for_it() {
    use matrix_sdk::ruma::room_id;
    use matrix_sdk_ui::room_list_service::RoomListItem;

    let (new, gone) = (room_id!("!new:localhost"), room_id!("!gone:localhost"));
    let client = Server {
        without_members: vec![new.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let left = LeftRooms::default();
    let mut own = OwnMembers {
        client: Some(client.clone()),
        ..OwnMembers::default()
    };
    own.is_unruled(new.to_owned());
    own.is_unruled(gone.to_owned());
    // The room list does not have the new one yet.
    own.ensure(&Default::default(), &left);
    assert_eq!(own.unruled, HashSet::from([new.to_owned()]));
    let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
    own.ensure(&rooms, &left);
    let number = own.awaited.rooms[new];
    let room_id = new.to_owned();
    own.took_list::<()>(Ok((Task { room_id, number }, false)));
    assert!(own.awaited.rooms.is_empty() && own.unruled.is_empty() && own.fine.is_empty());

    for n in 0..2 * OwnMembers::MOST {
        own.is_unruled(RoomId::parse(format!("!r{n}:localhost")).unwrap());
    }
    assert_eq!(own.unruled.len(), OwnMembers::MOST);
}

/// The members of a room will not come once we are out of it.
#[tokio::test]
async fn nobody_waits_for_the_members_of_a_room_that_we_left() {
    let client = Server {
        without_members: vec!["!new:localhost"],
        ..Server::default()
    }
    .client()
    .await;
    let room = client.rooms().pop().unwrap();
    let mut wait = std::pin::pin!(members_came(room.clone()));
    let short = Duration::from_millis(100);
    assert!(tokio::time::timeout(short, wait.as_mut()).await.is_err());
    room.leave().await.unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(5), wait).await;
    assert_eq!(ended, Ok(false));
}

#[tokio::test]
async fn once_nobody_names_rooms_nobody_is_asked_for_them() {
    let id = matrix_sdk::ruma::room_id!("!r:localhost").to_owned();
    let (name, named) = mpsc::unbounded_channel();
    let mut own = OwnMembers {
        named: Some(named),
        ..OwnMembers::default()
    };
    name.send(id.clone()).unwrap();
    assert!(!own.finished().await);
    assert!(own.unruled.contains(&id));
    drop(name);
    let short = Duration::from_millis(100);
    let ended = tokio::time::timeout(short, own.finished()).await;
    assert!(ended.is_ok() && own.named.is_none());
    let idle = tokio::time::timeout(short, own.finished()).await;
    assert!(idle.is_err());
}

#[tokio::test]
async fn own_member_checks_are_bounded_and_stale_missing_rooms_are_pruned() {
    use matrix_sdk::ruma::room_id;
    use matrix_sdk_ui::room_list_service::RoomListItem;

    let ids = [
        "!r0:localhost",
        "!r1:localhost",
        "!r2:localhost",
        "!r3:localhost",
        "!r4:localhost",
        "!r5:localhost",
    ];
    let client = Server {
        joined: ids.to_vec(),
        ..Server::default()
    }
    .client()
    .await;
    let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
    let left = LeftRooms::default();
    let mut own = OwnMembers::default();
    // A stale room in `missing` that is no longer in `rooms` must be pruned rather
    // than blocking subsequent checks.
    own.missing
        .insert(room_id!("!vanished:localhost").to_owned());
    assert!(!own.ensure(&rooms, &left));
    assert!(own.missing.is_empty());
    assert_eq!(own.checks.len(), OwnMembers::CHECKS_AT_ONCE);
    assert_eq!(own.checking.rooms.len(), OwnMembers::CHECKS_AT_ONCE);
    while !own.checks.is_empty() {
        assert!(!own.finished().await);
        assert!(!own.ensure(&rooms, &left));
    }
    assert_eq!(own.fine.len(), ids.len());
    assert!(own.tried.is_empty());
    assert!(own.fetches.is_empty());
}

/// A fetch of a room's members that the server never answers gives its slot back
/// after its budget (one of two: the browser never gave up, and both held for good
/// kept every other room's check waiting).
#[tokio::test]
async fn a_member_fetch_the_server_never_answers_gives_its_slot_back() {
    use crate::matrix::spaces::fake;
    let server = fake::Server::answering(
        serde_json::json!({ "join": { "!r:localhost": fake::joined(false, vec![]) } }),
        Box::new(|request| {
            request
                .path
                .ends_with("/members")
                .then_some(fake::Reply::Never)
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let room = client.rooms().pop().expect("the room");
    let fetched = tokio::time::timeout(
        Duration::from_secs(5),
        OwnMembers::fetch(room, Door::default(), Duration::from_millis(300)),
    )
    .await;
    assert_eq!(fetched, Ok(None), "the slot was held on");
    assert!(
        server
            .requests()
            .iter()
            .any(|request| request.path.ends_with("/members"))
    );
}

/// A4-3: A panicking local membership check for `!a:example` enters cooldown instead
/// of immediately respawning forever on the next `ensure` call.
#[tokio::test]
async fn panicked_own_member_check_backs_off_and_does_not_respawn() {
    use matrix_sdk::ruma::room_id;
    use matrix_sdk_ui::room_list_service::RoomListItem;

    let room = room_id!("!a:example");
    let client = Server {
        joined: vec![room.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
    let left = LeftRooms::default();
    let mut own = OwnMembers::default();

    // 1. Panic inside `spawn_check` is caught and records a cooldown.
    own.spawn_check(room.to_owned(), async {
        panic!("synthetic own-member check panic");
    });
    assert_eq!(own.checks.len(), 1);
    assert!(!own.finished().await);
    assert!(own.checking.rooms.is_empty());
    assert!(own.failed_checks.contains_key(room));
    assert!(!own.ensure(&rooms, &left));
    assert!(
        own.checks.is_empty(),
        "panicked own-member check must not respawn during cooldown"
    );
    assert!(own.fetches.is_empty());

    // 2. Belt-and-suspenders: even an uncaught panic directly in `checks` backs off
    // the room once `checks` empties rather than respawning forever.
    own.failed_checks.clear();
    own.checking.start(room.to_owned());
    own.checks.spawn(async {
        panic!("uncaught raw check panic");
    });
    assert!(!own.finished().await);
    assert!(!own.ensure(&rooms, &left));
    assert!(
        own.checks.is_empty(),
        "uncaught own-member check panic must not respawn in a tight loop"
    );
    assert!(own.failed_checks.contains_key(room));
    assert!(!own.tried.contains(room));

    // 3. Permanent-panic cap: after `MAX_CHECK_PANICS` (3) panics for the same room,
    // it moves to `tried` permanently so it does not keep panicking every 5 minutes.
    own.failed_checks.clear();
    own.spawn_check(room.to_owned(), async {
        panic!("third own-member check panic");
    });
    assert!(!own.finished().await);
    assert!(
        own.tried.contains(room),
        "permanently panicking room must move to tried after MAX_CHECK_PANICS"
    );
    assert!(!own.failed_checks.contains_key(room));
    assert!(!own.ensure(&rooms, &left));
    assert!(own.checks.is_empty());
}

/// A message from someone else in a joined room produces one notice with the
/// sender's name and the text; our own messages produce none.
/// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_message_from_someone_else_is_announced() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
        .with_test_writer()
        .try_init();
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

    let root = std::env::temp_dir().join(format!("matrix-rat-notify-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) = spawn(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver: homeserver.clone(),
        username,
        password: password.into(),
    });
    // Wait until the room list is there, so the sync is running.
    let synced = async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                // The list arrives in batches; wait for a room we have joined.
                // (The test server collects private rooms of other tests, which
                // Bob cannot join: wait for the room both are in.)
                MatrixEvent::Rooms(rooms)
                    if rooms
                        .iter()
                        .any(|room| !room.is_pending() && room.name == "Test Lounge") =>
                {
                    return rooms;
                }
                _ => {}
            }
        }
    };
    let listed = tokio::time::timeout(Duration::from_secs(60), synced)
        .await
        .expect("timed out waiting for rooms");
    let shared_counts: std::collections::HashMap<String, u64> = listed
        .iter()
        .map(|room| (room.id.clone(), room.notifications))
        .collect();
    // Not the invitations: nothing arrives in a room we have not joined.
    let shared: Vec<String> = listed
        .into_iter()
        .filter(|room| !room.is_pending())
        .filter(|room| room.name == "Test Lounge")
        .map(|room| room.id)
        .collect();

    // Bob writes into a room both are in.
    let bob = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    bob.matrix_auth()
        .login_username("bob", "bobpass")
        .initial_device_display_name("matrix-rat notify test")
        .send()
        .await
        .unwrap();
    bob.sync_once(SyncSettings::default()).await.unwrap();
    // A room both are in: Bob joins (or is already in) the first one that lets him.
    let mut room = None;
    for id in &shared {
        let id = <&matrix_sdk::ruma::RoomId>::try_from(id.as_str()).unwrap();
        if let Ok(joined) = bob.join_room_by_id(id).await {
            room = Some(joined);
            break;
        }
    }
    let room = room.expect("bob can join a room of the test user");
    // Give the worker a moment to learn its own membership where the server did
    // not send it.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let text = format!("ping {}", std::process::id());
    room.send(RoomMessageEventContent::text_plain(&text))
        .await
        .unwrap();

    // Either the SDK announces the message itself (it can when it knows our own
    // membership of the room), or the server's notification count for the room
    // goes up, which the UI turns into a notification.
    let before = shared_counts
        .get(room.room_id().as_str())
        .copied()
        .unwrap_or(0);
    let wait = async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Notice(notice) if notice.body == text => {
                    assert_eq!(notice.room_id, room.room_id().as_str());
                    assert!(!format!("{notice:?}").contains("ping"));
                    return "detailed";
                }
                MatrixEvent::Rooms(rooms) => {
                    let now = rooms
                        .iter()
                        .find(|listed| listed.id == room.room_id().as_str())
                        .map_or(0, |listed| listed.notifications);
                    if now > before {
                        return "count";
                    }
                }
                _ => {}
            }
        }
    };
    let how = tokio::time::timeout(Duration::from_secs(30), wait)
        .await
        .expect("timed out waiting for any sign of the new message");
    eprintln!("announced by: {how}");
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = bob.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
}
