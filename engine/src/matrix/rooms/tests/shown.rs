//! What an open room says of its messages, besides their words: what became of a request to verify,
//! who deleted one and why, how far a thread was read, and nothing of people who are ignored.

use std::time::Duration;

use super::{
    fake_client_with_cache, live_timelines_of, message_of, opened_with, said, timeline_where,
};

/// A request to verify says so in our words, and what became of it: where it is over
/// already, and as soon as it is over where it was open.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_to_verify_says_what_became_of_it() {
    use crate::matrix::MatrixCmd;
    use crate::matrix::spaces::fake;
    use matrix_sdk::config::SyncSettings;
    use serde_json::json;

    const ROOM: &str = "!chat:localhost";
    let bob = "@bob:localhost";
    let event = |kind: &str, id: &str, sender: &str, content: serde_json::Value| {
        json!({
            "type": kind, "room_id": ROOM, "event_id": id, "sender": sender,
            "origin_server_ts": 1_000, "content": content,
        })
    };
    let request = |id: &str, sender: &str, to: &str| {
        let content = json!({
            "msgtype": "m.key.verification.request", "from_device": "THEIRS", "to": to,
            "body": "your client does not support in-chat key verification",
            "methods": ["m.sas.v1"],
        });
        event("m.room.message", id, sender, content)
    };
    let step = |kind: &str, id: &str, sender: &str, of: &str, code: Option<&str>| {
        let mut content = json!({
            "m.relates_to": { "rel_type": "m.reference", "event_id": of },
        });
        if let Some(code) = code {
            content["code"] = code.into();
            content["reason"] = "".into();
        }
        let kind = format!("m.key.verification.{kind}");
        event(&kind, id, sender, content)
    };
    let mut chat = fake::joined(false, vec![]);
    chat["timeline"]["events"] = json!([
        request("$first:localhost", bob, fake::ME),
        step("done", "$1:localhost", bob, "$first:localhost", None),
        step("done", "$2:localhost", fake::ME, "$first:localhost", None),
        request("$second:localhost", fake::ME, bob),
    ]);
    let mut later = fake::joined(false, vec![]);
    later["timeline"]["events"] = json!([step(
        "cancel",
        "$3:localhost",
        bob,
        "$second:localhost",
        Some("m.mismatched_sas")
    )]);
    let later = json!({ "next_batch": "s2", "rooms": { "join": { ROOM: later } } }).to_string();
    let server = fake::Server::answering(
        json!({ "join": { ROOM: chat } }),
        Box::new(move |request| {
            (request.path.ends_with("/sync") && request.query.contains("since=s1"))
                .then(|| fake::Reply::Json(later.clone()))
        }),
    )
    .await;
    let client = fake_client_with_cache(&server.url).await;
    let (events, mut received) = crate::matrix::matrix_event_channel();
    let (_ignored, ignored) =
        tokio::sync::watch::channel(crate::matrix::rooms::IgnoredSet::default());
    let (_refresh, refresh) = tokio::sync::watch::channel(0u64);
    let mut timelines = crate::matrix::rooms::Timelines::new(
        client.clone(),
        events,
        ignored,
        refresh,
        crate::matrix::people::OwnRoomNames::default(),
        crate::matrix::left::LeftRooms::default(),
    );
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    let bodies = |messages: &[crate::model::Message]| -> Vec<String> {
        messages
            .iter()
            .filter(|message| message.event_id().is_some())
            .map(|message| message.body.clone())
            .collect()
    };
    let shown = |first: &str, second: &str| {
        let wanted = [first.to_owned(), second.to_owned()];
        move |messages: &[crate::model::Message]| bodies(messages) == wanted
    };
    let completed = "Asked to verify · completed";
    let open = shown(completed, "Asked to verify");
    timeline_where(&mut received, ROOM, 1, open).await;
    let settings = SyncSettings::default().token("s1");
    client.sync_once(settings).await.unwrap();
    let over = shown(completed, "Asked to verify · ⚠ the emoji did not match");
    timeline_where(&mut received, ROOM, 1, over).await;
    drop(server);
}

/// What ends requests in other rooms, however much of it, does not touch the open room,
/// and what ends its own is not lost among it.
#[tokio::test(flavor = "multi_thread")]
async fn what_ends_a_request_is_heard_in_its_own_room_and_among_much_else() {
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use matrix_sdk::config::SyncSettings;
    use serde_json::{Value, json};

    const ROOM: &str = "!chat:localhost";
    let (bob, eve) = ("@bob:localhost", "@eve:localhost");
    let event = |room: &str, kind: &str, id: String, sender: &str, content: Value| {
        json!({
            "type": kind, "room_id": room, "event_id": id, "sender": sender,
            "origin_server_ts": 1_000, "content": content,
        })
    };
    let step = |room: &str, kind: &str, id: String, sender: &str| {
        let content = json!({
            "code": "m.mismatched_sas", "reason": "",
            "m.relates_to": { "rel_type": "m.reference", "event_id": "$asked:localhost" },
        });
        let kind = format!("m.key.verification.{kind}");
        event(room, &kind, id, sender, content)
    };
    let with = |events: Vec<Value>| {
        let mut chat = fake::joined(false, vec![]);
        chat["timeline"]["events"] = events.into();
        chat
    };
    let asked = json!({
        "msgtype": "m.key.verification.request", "from_device": "THEIRS", "to": fake::ME,
        "body": "", "methods": ["m.sas.v1"],
    });
    let asked = event(
        ROOM,
        "m.room.message",
        "$asked:localhost".into(),
        bob,
        asked,
    );
    let elsewhere = |batch: u32| {
        let rooms = (0..60).map(|n| {
            let room = format!("!other{n}:localhost");
            let end = step(&room, "cancel", format!("$end{batch}.{n}:localhost"), bob);
            (room, with(vec![end]))
        });
        rooms.collect::<serde_json::Map<_, _>>()
    };
    // First the other rooms alone, then all of them with the open one.
    let others = elsewhere(1);
    let mut all = elsewhere(2);
    let mut said = vec![step(ROOM, "cancel", "$over:localhost".into(), bob)];
    said.extend((0..300).map(|n| step(ROOM, "done", format!("$eve{n}:localhost"), eve)));
    all.insert(ROOM.to_owned(), with(said));
    let answer = |next: &str, rooms: serde_json::Map<String, Value>| {
        json!({ "next_batch": next, "rooms": { "join": rooms } }).to_string()
    };
    let (others, all) = (answer("s2", others), answer("s3", all));
    let server = fake::Server::answering(
        json!({ "join": { ROOM: with(vec![asked]) } }),
        Box::new(move |request| {
            let since =
                |token: &str| request.path.ends_with("/sync") && request.query.contains(token);
            if since("since=s1") {
                Some(fake::Reply::Json(others.clone()))
            } else {
                since("since=s2").then(|| fake::Reply::Json(all.clone()))
            }
        }),
    )
    .await;
    let client = fake_client_with_cache(&server.url).await;
    let left = crate::matrix::left::LeftRooms::default();
    let (mut timelines, mut events, _watches) = live_timelines_of(client.clone(), &left);
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    let says = |words: &'static str| {
        move |messages: &[crate::model::Message]| {
            message_of(messages, "$asked:localhost").is_some_and(|m| m.body == words)
        }
    };
    timeline_where(&mut events, ROOM, 1, says("Asked to verify")).await;
    // What opening the room brings settles.
    let quiet = Duration::from_millis(1500);
    while let Ok(Some(_)) = tokio::time::timeout(quiet, events.recv()).await {}

    let sync = |since: &str| client.sync_once(SyncSettings::default().token(since));
    sync("s1").await.unwrap();
    while let Ok(event) = tokio::time::timeout(quiet, events.recv()).await {
        let event = event.expect("the worker stopped");
        assert!(
            !matches!(event, MatrixEvent::Timeline { .. }),
            "the open room was sent again for the others"
        );
    }
    sync("s2").await.unwrap();
    let warned = says("Asked to verify · ⚠ the emoji did not match");
    timeline_where(&mut events, ROOM, 1, warned).await;
    drop(server);
}

/// The timeline is there before the store has said what became of its requests, however
/// many there are, and says it as soon as that is known.
#[tokio::test(flavor = "multi_thread")]
async fn a_room_with_many_requests_to_verify_does_not_wait_for_the_store() {
    use crate::matrix::MatrixCmd;
    use crate::matrix::asked::SLOW;
    use crate::matrix::spaces::fake;
    use serde_json::json;

    let bob = "@bob:localhost";
    let event = |kind: &str, id: String, sender: &str, content: serde_json::Value| {
        json!({
            "type": kind, "room_id": SLOW, "event_id": id, "sender": sender,
            "origin_server_ts": 1_000, "content": content,
        })
    };
    let mut said = Vec::new();
    for n in 0..8 {
        let id = format!("$asked{n}:localhost");
        let content = json!({
            "msgtype": "m.key.verification.request", "from_device": "THEIRS",
            "to": fake::ME, "body": "", "methods": ["m.sas.v1"],
        });
        said.push(event("m.room.message", id.clone(), bob, content));
        let content = json!({
            "code": "m.mismatched_sas", "reason": "",
            "m.relates_to": { "rel_type": "m.reference", "event_id": id },
        });
        let id = format!("$over{n}:localhost");
        said.push(event("m.key.verification.cancel", id, bob, content));
    }
    let mut chat = fake::joined(false, vec![]);
    chat["timeline"]["events"] = said.into();
    let (_server, _client, mut timelines, mut events, _watches) =
        opened_with(json!({ SLOW: chat })).await;
    let opened = std::time::Instant::now();
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: SLOW.to_owned(),
            generation: 1,
        })
        .await;
    let saying = |messages: &[crate::model::Message], words: &str| {
        let said = messages.iter().filter(|message| message.body == words);
        said.count()
    };
    let there = |messages: &[crate::model::Message]| {
        messages.iter().filter(|m| m.event_id().is_some()).count() == 8
    };
    let first = timeline_where(&mut events, SLOW, 1, there).await;
    let waited = opened.elapsed();
    assert_eq!(saying(&first, "Asked to verify"), 8);
    // The store takes half a second for each of them.
    assert!(waited < Duration::from_secs(2), "{waited:?}");
    let warned = "Asked to verify · ⚠ the emoji did not match";
    let all = |messages: &[crate::model::Message]| saying(messages, warned) == 8;
    timeline_where(&mut events, SLOW, 1, all).await;
}

/// The newest reply of a thread that an ignored user wrote is not previewed under
/// the thread's first message, and does not make the thread unread (the number of
/// replies still counts it: the summary is the server's).
#[tokio::test(flavor = "multi_thread")]
async fn an_ignored_users_reply_neither_shows_nor_marks_a_thread_unread() {
    use crate::matrix::MatrixCmd;
    use crate::matrix::spaces::fake;

    let room = "!threads:localhost";
    let (bob, mallory) = ("@bob:localhost", "@mallory:localhost");
    let mut joined = fake::joined(false, vec![]);
    joined["timeline"]["events"] = serde_json::json!([
        said(room, "$root1:localhost", bob, "first thread", None),
        said(room, "$root2:localhost", bob, "second thread", None),
        said(
            room,
            "$r1:localhost",
            bob,
            "bob answers",
            Some("$root1:localhost")
        ),
        said(
            room,
            "$r2:localhost",
            mallory,
            "mallory answers",
            Some("$root2:localhost")
        ),
    ]);
    let (server, _client, mut timelines, mut events, (ignored_tx, _own)) =
        opened_with(serde_json::json!({ room: joined })).await;
    ignored_tx.send_replace(std::sync::Arc::new(
        [matrix_sdk::ruma::OwnedUserId::try_from(mallory).unwrap()].into(),
    ));
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room.to_owned(),
            generation: 1,
        })
        .await;
    // Once the other thread's newest reply is known, this one's is too.
    let messages = timeline_where(&mut events, room, 1, |messages| {
        let thread = |id| message_of(messages, id).and_then(|m| m.thread.as_ref());
        thread("$root1:localhost").is_some_and(|t| t.latest.is_some())
            && thread("$root2:localhost").is_some()
    })
    .await;
    let first = message_of(&messages, "$root1:localhost").unwrap();
    let first = first.thread.as_ref().unwrap();
    assert!(first.unread, "nothing of the first thread was read");
    let second = message_of(&messages, "$root2:localhost").unwrap();
    let second = second.thread.as_ref().unwrap();
    assert_eq!(second.replies, 1);
    assert_eq!(second.latest, None, "no preview of what mallory wrote");
    assert!(!second.unread, "mallory's reply does not make it unread");
    drop(server);
}

/// A stand-in server's room `room_id` with a thread at each of `roots`, each with
/// one reply by bob (`$reply<n>`), and `receipts` (an `m.receipt` content) if any;
/// and the room's timeline once each thread's newest reply is known.
async fn with_threads(
    room_id: &str,
    roots: &[&str],
    receipts: Option<serde_json::Value>,
) -> (
    crate::matrix::spaces::fake::Server,
    matrix_sdk::Room,
    matrix_sdk_ui::eyeball_im::Vector<std::sync::Arc<matrix_sdk_ui::timeline::TimelineItem>>,
) {
    use crate::matrix::spaces::fake;
    use matrix_sdk_ui::timeline::TimelineDetails;

    let bob = "@bob:localhost";
    let mut events = Vec::new();
    for (n, root) in roots.iter().enumerate() {
        events.push(said(room_id, root, bob, "a thread", None));
        let reply = format!("$reply{n}:localhost");
        events.push(said(room_id, &reply, bob, "an answer", Some(root)));
    }
    let mut joined = fake::joined(false, vec![]);
    joined["timeline"]["events"] = serde_json::Value::Array(events);
    if let Some(content) = receipts {
        joined["ephemeral"] =
            serde_json::json!({ "events": [{ "type": "m.receipt", "content": content }] });
    }
    let (server, client, _timelines, _events, _watches) =
        opened_with(serde_json::json!({ room_id: joined })).await;
    let room = client
        .get_room(<&matrix_sdk::ruma::RoomId>::try_from(room_id).unwrap())
        .unwrap();
    let timeline =
        crate::matrix::rooms::room_timeline(&crate::matrix::direct::Door::default(), &room)
            .await
            .unwrap();
    // Each thread's newest reply known.
    let items = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let items = timeline.items().await;
            let known = items
                .iter()
                .filter_map(|item| item.as_event()?.content().thread_summary())
                .filter(|summary| matches!(summary.latest_event, TimelineDetails::Ready(_)))
                .count();
            if known == roots.len() {
                return items;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the threads' newest replies are known");
    (server, room, items)
}

/// The receipts of the user's loaded from the store in the room `room_id` so far.
fn receipt_loads(room_id: &str) -> usize {
    crate::matrix::rooms::threads::RECEIPT_LOADS
        .lock()
        .unwrap()
        .get(room_id)
        .copied()
        .unwrap_or(0)
}

/// Which threads have unread replies is looked at on every change of the room's
/// timeline. The user's receipts for the whole room (as clients without threads send
/// them) are the same for every thread: loaded once per look, besides each thread's.
#[tokio::test(flavor = "multi_thread")]
async fn the_room_wide_receipts_are_loaded_once_for_all_threads() {
    let room_id = "!counted:localhost";
    let roots = ["$t1:localhost", "$t2:localhost", "$t3:localhost"];
    let (server, room, items) = with_threads(room_id, &roots, None).await;
    let before = receipt_loads(room_id);
    let unread = crate::matrix::rooms::threads::unread(
        &room,
        &items,
        &Default::default(),
        &Default::default(),
        &mut Default::default(),
    )
    .await;
    assert_eq!(unread.len(), roots.len(), "no thread was read");
    // Read and private receipts: of each thread, and once of the whole room.
    assert_eq!(receipt_loads(room_id) - before, 2 * roots.len() + 2);
    drop(server);
}

/// A thread found read stays read until a newer reply comes: the next look at the
/// timeline (as on its next change) loads no receipt for it. One not read is looked
/// at again, since it may be read elsewhere meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_thread_found_read_is_not_looked_up_again() {
    use crate::matrix::spaces::fake::ME;

    let room_id = "!remembered:localhost";
    let roots = ["$t1:localhost", "$t2:localhost", "$t3:localhost"];
    // The first two threads read up to their reply, in each thread; not the third.
    let receipts = serde_json::json!({
        "$reply0:localhost": { "m.read": { ME: { "ts": 2_000, "thread_id": roots[0] } } },
        "$reply1:localhost": { "m.read": { ME: { "ts": 2_000, "thread_id": roots[1] } } },
    });
    let (server, room, items) = with_threads(room_id, &roots, Some(receipts)).await;
    let mut known = crate::matrix::rooms::threads::ReadThreads::default();
    let look = async |known: &mut crate::matrix::rooms::threads::ReadThreads| {
        let before = receipt_loads(room_id);
        let unread = crate::matrix::rooms::threads::unread(
            &room,
            &items,
            &Default::default(),
            &Default::default(),
            known,
        )
        .await;
        assert_eq!(
            unread,
            std::collections::HashSet::from([roots[2].to_owned()])
        );
        receipt_loads(room_id) - before
    };
    // The read ones: their thread's read receipt each. The third: both of its
    // thread's and both of the whole room's.
    assert_eq!(look(&mut known).await, 2 + 2 + 2);
    // Again: only the third.
    assert_eq!(look(&mut known).await, 2 + 2);
    // Without what the last look found, all of it again.
    assert_eq!(
        look(&mut crate::matrix::rooms::threads::ReadThreads::default()).await,
        2 + 2 + 2
    );
    drop(server);
}

/// Who has read a message: not someone ignored.
#[tokio::test(flavor = "multi_thread")]
async fn an_ignored_users_read_receipt_is_not_shown() {
    use crate::matrix::MatrixCmd;
    use crate::matrix::spaces::fake;

    let room = "!receipts:localhost";
    let (bob, carol, mallory) = ("@bob:localhost", "@carol:localhost", "@mallory:localhost");
    let mut joined = fake::joined(false, vec![]);
    joined["timeline"]["events"] =
        serde_json::json!([said(room, "$read:localhost", bob, "read by some", None)]);
    joined["ephemeral"] = serde_json::json!({ "events": [{
        "type": "m.receipt",
        "content": { "$read:localhost": { "m.read": {
            carol: { "ts": 2_000 },
            mallory: { "ts": 2_000 },
        } } },
    }] });
    let (server, _client, mut timelines, mut events, (ignored_tx, _own)) =
        opened_with(serde_json::json!({ room: joined })).await;
    ignored_tx.send_replace(std::sync::Arc::new(
        [matrix_sdk::ruma::OwnedUserId::try_from(mallory).unwrap()].into(),
    ));
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room.to_owned(),
            generation: 1,
        })
        .await;
    let messages = timeline_where(&mut events, room, 1, |messages| {
        message_of(messages, "$read:localhost").is_some_and(|m| m.read_by.total > 0)
    })
    .await;
    let read_by = &message_of(&messages, "$read:localhost").unwrap().read_by;
    let names: Vec<&str> = read_by.readers.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["carol"]);
    assert_eq!(read_by.total, 1);
    drop(server);
}

/// A deleted message says who deleted it and why: what the stored copy of the event
/// says in `unsigned.redacted_because`. The reason is made safe for one line and
/// bounded, a blank one is none; a moderator is named from the member list, though no
/// receipt changed; a deletion of ours on its way is ours. The body stays "Message
/// deleted".
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_message_says_who_deleted_it_and_why() {
    use crate::matrix::MatrixCmd;
    use crate::matrix::spaces::fake;
    use crate::model::{DeletedBy, Deletion, ItemRef, MsgKind};
    use serde_json::json;

    let room = "!deleted:localhost";
    let (bob, carol) = ("@bob:localhost", "@carol:localhost");
    let deleted = |id: &str, sender: &str, by: Option<&str>, reason: Option<&str>| {
        let mut because = json!({
            "type": "m.room.redaction", "room_id": room, "event_id": format!("{id}-r"),
            "origin_server_ts": 2_000, "redacts": id, "content": {},
        });
        if let Some(by) = by {
            because["sender"] = by.into();
        }
        if let Some(reason) = reason {
            because["content"]["reason"] = reason.into();
        }
        json!({
            "type": "m.room.message", "room_id": room, "event_id": id, "sender": sender,
            "origin_server_ts": 1_000, "content": {},
            "unsigned": { "redacted_because": because },
        })
    };
    let long = "x".repeat(2_000);
    let mut carol_joined = fake::state(
        "m.room.member",
        carol,
        json!({ "membership": "join", "displayname": "Carol M." }),
    );
    carol_joined["sender"] = carol.into();
    // A member without a display name goes by the first part of the ID.
    let dave = "@dave:localhost";
    let mut dave_joined = fake::state("m.room.member", dave, json!({ "membership": "join" }));
    dave_joined["sender"] = dave.into();
    let mut joined = fake::joined(false, vec![carol_joined, dave_joined]);
    joined["timeline"]["events"] = json!([
        deleted(
            "$escape:localhost",
            bob,
            Some(bob),
            Some("\u{1b}[31mred\nline")
        ),
        deleted("$long:localhost", bob, Some(bob), Some(&long)),
        deleted("$blank:localhost", bob, Some(bob), Some(" \u{200b}\n\t ")),
        deleted("$carol:localhost", bob, Some(carol), Some("spam  link")),
        deleted("$dave:localhost", bob, Some(dave), None),
        deleted("$us:localhost", bob, Some(fake::ME), None),
        deleted("$own:localhost", fake::ME, Some(fake::ME), Some("typo")),
        deleted("$unknown:localhost", bob, None, Some("no sender")),
        said(room, "$pending:localhost", bob, "to be deleted", None),
    ]);
    // Our deletion goes out and is never answered: it stays on its way.
    let server = fake::Server::answering(
        json!({ "join": { room: joined } }),
        Box::new(|request| {
            request
                .path
                .contains("/redact/")
                .then_some(fake::Reply::Never)
        }),
    )
    .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &crate::matrix::left::LeftRooms::default());
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room.to_owned(),
            generation: 1,
        })
        .await;
    let deletion = |messages: &[crate::model::Message], id: &str| {
        let message = message_of(messages, id).unwrap_or_else(|| panic!("no {id}"));
        assert_eq!(message.kind, MsgKind::Redacted, "{id}");
        assert_eq!(message.body, "Message deleted", "{id}");
        message
            .deleted
            .clone()
            .unwrap_or_else(|| panic!("{id} not deleted"))
    };
    let named = |messages: &[crate::model::Message], id: &str, wanted: &str| {
        message_of(messages, id).is_some_and(|message| {
            matches!(&message.deleted, Some(Deletion { by: DeletedBy::Other { name, .. }, .. })
                if name == wanted)
        })
    };
    let messages = timeline_where(&mut events, room, 1, |messages| {
        named(messages, "$carol:localhost", "Carol M.")
            && named(messages, "$dave:localhost", "dave")
    })
    .await;

    // No escape character, no line break: the rest of the sequence is plain text.
    let escape = deletion(&messages, "$escape:localhost");
    let reason = escape.reason.as_deref().unwrap();
    assert!(
        !reason.contains('\u{1b}') && !reason.contains('\n'),
        "{reason:?}"
    );
    assert_eq!(reason, "[31mred line");
    assert_eq!(escape.by, DeletedBy::Sender);
    let long = deletion(&messages, "$long:localhost").reason.unwrap();
    assert_eq!(crate::text::width(&long), Deletion::REASON_MAX);
    assert!(long.starts_with("xxx") && long.ends_with('…'));
    assert_eq!(deletion(&messages, "$blank:localhost").reason, None);
    assert_eq!(
        deletion(&messages, "$carol:localhost"),
        Deletion {
            reason: Some("spam link".into()),
            by: DeletedBy::Other {
                user_id: carol.into(),
                name: "Carol M.".into()
            },
        }
    );
    let us = deletion(&messages, "$us:localhost");
    assert_eq!((us.reason, us.by), (None, DeletedBy::Us));
    // Our own message, deleted by us: by its sender.
    assert_eq!(deletion(&messages, "$own:localhost").by, DeletedBy::Sender);
    // Where the server does not say who: as by the sender.
    let unknown = deletion(&messages, "$unknown:localhost");
    assert_eq!(unknown.reason.as_deref(), Some("no sender"));
    assert_eq!(unknown.by, DeletedBy::Sender);

    // Our deletion of bob's message, on its way.
    timelines
        .handle(MatrixCmd::Redact {
            room_id: room.to_owned(),
            item: ItemRef::Event("$pending:localhost".into()),
            reason: Some("off topic".into()),
        })
        .await;
    let messages = timeline_where(&mut events, room, 1, |messages| {
        message_of(messages, "$pending:localhost")
            .is_some_and(|message| message.kind == MsgKind::Redacted)
    })
    .await;
    assert_eq!(
        deletion(&messages, "$pending:localhost"),
        Deletion {
            reason: Some("off topic".into()),
            by: DeletedBy::Us,
        }
    );
    drop(server);
}
