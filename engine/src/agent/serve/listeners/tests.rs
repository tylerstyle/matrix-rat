use std::time::Duration;

use crate::agent::client::{ClientError, Conn, Told};
use crate::agent::proto::{self, Code, Item, Msg, Read, Request};
use crate::agent::serve::Limits;
use crate::agent::serve::tests::{Raw, listening, next, refusal};
use crate::agent::testing::{
    ANN, BOT, EVE, Fake, OTHER_ROOM, OTHER_ROOM_NAME, ROOM, ROOM_NAME, message, own, quick, room,
};
use crate::matrix::{AgentCmd, AgentEvent, MatrixEvent};

/// A reaction is not encrypted, whoever it seems to come from: it is no news.
#[tokio::test]
async fn a_reaction_is_told_to_nobody_who_listens() {
    let mut fake = Fake::ready("reacted", quick()).await;
    let first = message("$1", ANN, "one");
    let mut listener = listening(&mut fake, vec![first.clone()]).await;
    let reacted = Msg {
        reactions: proto::reactions([("yes", 1)]),
        ..first
    };
    fake.watched(vec![reacted.clone()]);
    let second = message("$2", ANN, "two");
    fake.watched(vec![reacted, second.clone()]);
    assert_eq!(next(&mut listener).await.unwrap(), second);
    fake.stop().await;
}

#[tokio::test]
async fn listen_tells_what_is_new_or_changed_and_nothing_that_was_there_before() {
    let mut fake = Fake::start("listen", quick()).await;
    fake.tell(MatrixEvent::Rooms(vec![
        room(ROOM, ROOM_NAME),
        room(OTHER_ROOM, OTHER_ROOM_NAME),
    ]));
    let socket = fake.socket.clone();
    let listening =
        tokio::spawn(async move { Conn::open(&socket).await.unwrap().listen(ROOM_NAME).await });
    match fake.asked().await {
        AgentCmd::Watch { room_id } => assert_eq!(room_id, ROOM),
        other => panic!("not a watch: {other:?}"),
    }
    // What the store held, and what the first sync brings (missed while `serve` was
    // not running), is not news: nobody listens before that sync is through.
    let old = message("$old", ANN, "before");
    let missed = message("$missed", ANN, "while away");
    fake.watched(vec![old.clone()]);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!listening.is_finished());
    fake.watched(vec![old.clone(), missed.clone()]);
    fake.tell(MatrixEvent::CaughtUp);
    let mut listener = listening.await.unwrap().unwrap();
    assert_eq!(listener.room_id(), ROOM);

    // A new message is told once.
    let new = message("$new", ANN, "hello");
    let mut all = vec![old, missed, new.clone()];
    fake.watched(all.clone());
    assert_eq!(next(&mut listener).await.unwrap(), new);
    fake.watched(all.clone());
    // An edit is told again, under the same id (and nothing came in between).
    all[2] = Msg {
        body: "hello!".into(),
        edited: true,
        ..new
    };
    fake.watched(all.clone());
    assert_eq!(next(&mut listener).await.unwrap(), all[2]);
    // A message that cannot be decrypted is told as such, and again once it can.
    let locked = Msg {
        kind: "undecryptable".into(),
        ..message("$late", ANN, "Unable to decrypt")
    };
    all.push(locked.clone());
    fake.watched(all.clone());
    assert_eq!(next(&mut listener).await.unwrap(), locked);
    all[3] = message("$late", ANN, "now readable");
    fake.watched(all.clone());
    assert_eq!(next(&mut listener).await.unwrap(), all[3]);

    // A second listener is in at once (the room is watched already), and both hear.
    let mut second = Conn::open(&fake.socket)
        .await
        .unwrap()
        .listen(ROOM)
        .await
        .unwrap();
    assert!(fake.asked_nothing());
    all.push(own("$both", "to all"));
    fake.watched(all.clone());
    assert_eq!(next(&mut listener).await.unwrap().event_id, "$both");
    assert_eq!(next(&mut second).await.unwrap().event_id, "$both");
    // The timeline is emptied and filled again (as after a gap): nothing is told twice.
    fake.watched(Vec::new());
    fake.watched(all.clone());
    all.push(message("$after", EVE, "still here"));
    fake.watched(all.clone());
    assert_eq!(next(&mut listener).await.unwrap().event_id, "$after");
    assert_eq!(next(&mut second).await.unwrap().event_id, "$after");

    // Older messages are loaded meanwhile (a `read` asked for more than was there):
    // they stand before what is known, and are history, not news. What comes after
    // them at the room's end is told as ever.
    let mut longer = vec![
        message("$ancient", EVE, "long ago"),
        message("$older", ANN, "an earlier answer"),
    ];
    longer.extend(all.clone());
    fake.watched(longer.clone());
    longer.push(message("$latest", ANN, "the answer"));
    fake.watched(longer.clone());
    assert_eq!(next(&mut listener).await.unwrap().event_id, "$latest");
    assert_eq!(next(&mut second).await.unwrap().event_id, "$latest");
    // One of them changes later (decrypted at last, edited): that is told.
    longer[1] = Msg {
        body: "an earlier answer, corrected".into(),
        edited: true,
        ..longer[1].clone()
    };
    fake.watched(longer.clone());
    assert_eq!(next(&mut listener).await.unwrap().event_id, "$older");
    assert_eq!(next(&mut second).await.unwrap().event_id, "$older");

    // When the last listener has gone, the room is no longer watched. `serve` looks for that
    // now and then, for all rooms at once: with the only listener of another room gone after
    // the first one of this, it has looked once that room is let go.
    let elsewhere = Conn::open(&fake.socket).await.unwrap();
    let (elsewhere, ()) = tokio::join!(elsewhere.listen(OTHER_ROOM), async {
        assert!(matches!(fake.asked().await, AgentCmd::Watch { .. }));
        fake.tell(MatrixEvent::Agent(AgentEvent::Watched {
            room_id: OTHER_ROOM.to_owned(),
            messages: Vec::new(),
        }));
    });
    drop(listener);
    drop(elsewhere.expect("listening"));
    match fake.asked().await {
        AgentCmd::Unwatch { room_id } => assert_eq!(room_id, OTHER_ROOM),
        other => panic!("not an unwatch: {other:?}"),
    }
    assert!(fake.asked_nothing(), "one listener is still there");
    drop(second);
    match fake.asked().await {
        AgentCmd::Unwatch { room_id } => assert_eq!(room_id, ROOM),
        other => panic!("not an unwatch: {other:?}"),
    }
    fake.stop().await;
}

/// A message told again because it changed says so on its line; one that is new at
/// the room's end does not. A wait needs to know: a changed message it never read is
/// history, not the user's new word.
#[tokio::test]
async fn a_message_told_again_says_that_it_changed() {
    use serde_json::{Value, json};
    let mut fake = Fake::ready("changed", quick()).await;
    let mut raw = Raw::open(&fake.socket).await;
    raw.say(&Request::Listen { room: ROOM.into() }.line()).await;
    assert!(matches!(fake.asked().await, AgentCmd::Watch { .. }));
    let old = message("$old", ANN, "before");
    fake.watched(vec![old.clone()]);
    assert!(matches!(
        proto::parse_header(&raw.line().await),
        Some(Ok(_))
    ));
    let new = message("$new", ANN, "hello");
    fake.watched(vec![old.clone(), new.clone()]);
    let line: Value = serde_json::from_str(&raw.line().await).unwrap();
    assert_eq!(line, json!({ "message": new }));
    let edited = Msg {
        body: "hello!".into(),
        edited: true,
        ..new.clone()
    };
    fake.watched(vec![old.clone(), edited.clone()]);
    let line: Value = serde_json::from_str(&raw.line().await).unwrap();
    assert_eq!(line, json!({ "message": edited, "changed": true }));

    // The same through the client.
    let mut listener = Conn::open(&fake.socket)
        .await
        .unwrap()
        .listen(ROOM)
        .await
        .unwrap();
    let corrected = Msg {
        body: "hello, Ann".into(),
        ..edited.clone()
    };
    fake.watched(vec![old.clone(), corrected.clone()]);
    let told = tokio::time::timeout(Duration::from_secs(10), listener.next_told())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(told, Told::Changed(corrected.clone()));
    let newer = message("$newer", ANN, "again");
    fake.watched(vec![old, corrected, newer.clone()]);
    let told = tokio::time::timeout(Duration::from_secs(10), listener.next_told())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(told, Told::New(newer.clone()));
    fake.stop().await;
}

/// The worker tells a room's newest messages, and none of them was there before: more
/// may have come than that. A listener is told so, in a line of its own that a client
/// which does not know it passes over.
#[tokio::test]
async fn a_listener_is_told_when_something_may_be_missing() {
    let mut fake = Fake::ready("batch", quick()).await;
    let listening = tokio::spawn({
        let socket = fake.socket.clone();
        async move { Conn::open(&socket).await.unwrap().listen(ROOM).await }
    });
    assert!(matches!(fake.asked().await, AgentCmd::Watch { .. }));
    let first = message("$first", ANN, "hello");
    fake.watched(vec![first.clone()]);
    let mut listener = listening.await.unwrap().unwrap();
    let mut told = async || {
        tokio::time::timeout(Duration::from_secs(10), listener.next_told())
            .await
            .unwrap()
            .unwrap()
    };
    let (one, two) = (message("$one", ANN, "1"), message("$two", ANN, "2"));
    fake.watched(vec![first, one.clone()]);
    assert_eq!(told().await, Told::New(one));
    fake.watched(vec![two.clone()]);
    assert_eq!(told().await, Told::Gap);
    assert_eq!(told().await, Told::New(two.clone()));
    let three = message("$three", ANN, "3");
    fake.watched(vec![two, three.clone()]);
    assert_eq!(told().await, Told::New(three));
    // Who asks only for messages gets those.
    let last = message("$last", ANN, "4");
    fake.watched(vec![last.clone()]);
    let next = tokio::time::timeout(Duration::from_secs(10), listener.next());
    assert_eq!(next.await.unwrap().unwrap(), last);
    fake.stop().await;
}

#[tokio::test]
async fn listening_before_the_first_sync_is_through_is_refused_after_a_while() {
    let limits = Limits {
        sync: Duration::from_millis(100),
        ..quick()
    };
    let mut fake = Fake::start("nosync", limits).await;
    fake.tell(MatrixEvent::Rooms(vec![room(ROOM, ROOM_NAME)]));
    let listening = Conn::open(&fake.socket).await.unwrap().listen(ROOM).await;
    assert_eq!(refusal(listening).code, Code::NotReady);
    // The room was asked for and is let go again.
    assert!(matches!(fake.asked().await, AgentCmd::Watch { .. }));
    assert!(matches!(fake.asked().await, AgentCmd::Unwatch { .. }));
    fake.stop().await;
}

#[tokio::test]
async fn a_listener_that_does_not_read_is_dropped_and_nothing_piles_up() {
    let limits = Limits {
        backlog: 4,
        write: Duration::from_millis(300),
        ..quick()
    };
    let mut fake = Fake::ready("slow", limits).await;
    let mut raw = Raw::open(&fake.socket).await;
    raw.say(&Request::Listen { room: ROOM.into() }.line()).await;
    assert!(matches!(fake.asked().await, AgentCmd::Watch { .. }));
    fake.watched(Vec::new());
    let header = raw.line().await;
    assert!(
        matches!(proto::parse_header(&header), Some(Ok(_))),
        "{header}"
    );

    // Far more than the socket and the backlog hold, and nobody reads. (Each comes without
    // what was there before it, so that something may be missing before each.)
    let body = "x".repeat(16 * 1024);
    const FLOOD: usize = 1500;
    for n in 0..FLOOD {
        fake.watched(vec![message(&format!("$flood{n}"), ANN, &body)]);
    }
    // The listener is dropped, and with it the room.
    assert!(matches!(fake.asked().await, AgentCmd::Unwatch { .. }));
    // What was written before that is all there is; then the connection ends.
    let mut heard = 0;
    loop {
        match raw.hear().await {
            Read::Line(line) => match proto::parse_item(&line) {
                Some(Item::Message(_)) => heard += 1,
                Some(Item::Gap) => {}
                Some(Item::End(refusal)) => assert_eq!(refusal.code, Code::TooSlow),
                _ => panic!("neither a message nor the end: {} bytes", line.len()),
            },
            Read::Eof => break,
            other => panic!("{other:?}"),
        }
    }
    assert!(
        heard < FLOOD / 10,
        "{heard} messages were kept for a listener that did not read"
    );
    // Others are served as before.
    assert_eq!(
        Conn::open(&fake.socket)
            .await
            .unwrap()
            .rooms()
            .await
            .unwrap()
            .len(),
        1
    );
    fake.stop().await;
}

#[tokio::test]
async fn a_session_that_starts_again_is_watched_again_and_tells_only_what_is_new() {
    let mut fake = Fake::ready("again", quick()).await;
    let old = message("$old", ANN, "before");
    let mut listener = listening(&mut fake, vec![old.clone()]).await;
    let first = message("$first", ANN, "one");
    fake.watched(vec![old.clone(), first.clone()]);
    assert_eq!(next(&mut listener).await.unwrap(), first);

    // A send is on its way when the worker starts its session again (after an error).
    let mut conn = Conn::open(&fake.socket).await.unwrap();
    let (sent, ()) = tokio::join!(conn.send(ROOM, "hello", None), async {
        assert!(matches!(fake.asked().await, AgentCmd::Send { .. }));
        fake.tell(MatrixEvent::LoggedIn {
            user_id: BOT.into(),
        });
    });
    let refused = refusal(sent);
    assert_eq!(refused.code, Code::Failed);
    assert!(
        refused.message.contains("may or may not"),
        "{}",
        refused.message
    );
    // The room is asked for again, and what was told before is not told again.
    match fake.asked().await {
        AgentCmd::Watch { room_id } => assert_eq!(room_id, ROOM),
        other => panic!("not a watch: {other:?}"),
    }
    let second = message("$second", ANN, "two");
    fake.watched(vec![old, first, second.clone()]);
    assert_eq!(next(&mut listener).await.unwrap(), second);
    fake.stop().await;
}

/// A session that starts again before the first sync is through: what the room held
/// is noted from what the new session's watch tells first, not from what the old one
/// told, and what the new session missed meanwhile is not news either.
#[tokio::test]
async fn a_session_that_starts_again_before_the_first_sync_tells_nothing_it_missed() {
    let mut fake = Fake::start("early", quick()).await;
    fake.tell(MatrixEvent::Rooms(vec![room(ROOM, ROOM_NAME)]));
    let socket = fake.socket.clone();
    let listening =
        tokio::spawn(async move { Conn::open(&socket).await.unwrap().listen(ROOM).await });
    assert!(matches!(fake.asked().await, AgentCmd::Watch { .. }));
    let old = message("$old", ANN, "before");
    fake.watched(vec![old.clone()]);
    fake.tell(MatrixEvent::LoggedIn {
        user_id: BOT.into(),
    });
    assert!(matches!(fake.asked().await, AgentCmd::Watch { .. }));
    // The new session's first sync is through before its watch has told anything.
    fake.tell(MatrixEvent::CaughtUp);
    let missed = message("$missed", ANN, "while away");
    fake.watched(vec![old.clone(), missed.clone()]);
    let mut listener = listening.await.unwrap().unwrap();
    let new = message("$new", ANN, "hello");
    fake.watched(vec![old, missed, new.clone()]);
    assert_eq!(next(&mut listener).await.unwrap(), new);
    fake.stop().await;
}

#[tokio::test]
async fn a_watched_room_that_is_left_or_cannot_be_followed_ends_its_streams() {
    let mut fake = Fake::ready("left", quick()).await;
    // The worker cannot follow the room.
    let socket = fake.socket.clone();
    let asking = tokio::spawn(async move { Conn::open(&socket).await.unwrap().listen(ROOM).await });
    assert!(matches!(fake.asked().await, AgentCmd::Watch { .. }));
    fake.tell(MatrixEvent::Agent(AgentEvent::WatchEnded {
        room_id: ROOM.into(),
        reason: "could not open\u{7} the room's messages".into(),
    }));
    let refused = refusal(asking.await.unwrap());
    assert_eq!(refused.code, Code::Failed);
    assert_eq!(refused.message, "could not open the room's messages");

    // The account is taken out of the room while someone listens.
    let mut listener = listening(&mut fake, Vec::new()).await;
    fake.tell(MatrixEvent::Rooms(Vec::new()));
    match next(&mut listener).await {
        Err(ClientError::Refused(refusal)) => assert_eq!(refusal.code, Code::NotFound),
        other => panic!("{other:?}"),
    }
    assert!(matches!(fake.asked().await, AgentCmd::Unwatch { .. }));
    // And it cannot be listened to any more.
    let again = Conn::open(&fake.socket).await.unwrap().listen(ROOM).await;
    assert_eq!(refusal(again).code, Code::NotFound);
    fake.stop().await;
}

/// A message is told again when its sender is trusted differently: what a client
/// did not take as the user's word it may take now, and the other way round.
#[tokio::test]
async fn a_message_whose_sender_becomes_verified_is_told_again() {
    use crate::agent::testing::doubted;
    let mut fake = Fake::ready("trust", quick()).await;
    let unverified = doubted("$1", ANN, "yes", None, "unverified_identity");
    let mut listener = listening(&mut fake, Vec::new()).await;
    fake.watched(vec![unverified.clone()]);
    assert_eq!(next(&mut listener).await.unwrap(), unverified);
    let verified = message("$1", ANN, "yes");
    fake.watched(vec![verified.clone()]);
    let told = next(&mut listener).await.unwrap();
    assert_eq!(told, verified);
    assert!(told.verified && told.untrusted.is_none());
    fake.watched(vec![unverified.clone()]);
    assert_eq!(next(&mut listener).await.unwrap(), unverified);
    fake.stop().await;
}
