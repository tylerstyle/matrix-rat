use matrix_sdk::deserialized_responses::RawAnySyncOrStrippedTimelineEvent;
use matrix_sdk::sync::Notification;
use tokio::sync::watch;

use super::{NoticeOutcome, at_or_before_receipt_in_stream, notice};
use crate::matrix::left::LeftRooms;
use crate::matrix::left::testing::Server;
use crate::matrix::notify::tests::{
    cached, fake_room_with_stream, notification_for, now_ms, timeline_message_json,
};
use crate::matrix::safety::IgnoredSet;
use crate::time::{SystemTime, UNIX_EPOCH};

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
    assert!(matches!(outcome, NoticeOutcome::Unplaced(notice) if notice.body == "still there?"));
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

#[tokio::test]
async fn notice_ignores_read_events_but_announces_late_arriving_messages() {
    use crate::matrix::spaces::fake::ME;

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
    // and no `ts`, while someone else's receipt never suppresses our notice. (Whether that
    // one is news the cache cannot say, without the message.)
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
        NoticeOutcome::Unplaced(n) if n.body == "bob read it"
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
    use crate::matrix::spaces::fake::ME;

    let message = |id: &str| timeline_message_json(id, now_ms(), id, None);
    let joins = |before: Option<&str>| {
        let join = serde_json::json!({ "membership": "join" });
        let mut event = crate::matrix::spaces::fake::state("m.room.member", ME, join);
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
    use crate::matrix::spaces::fake::ME;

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
