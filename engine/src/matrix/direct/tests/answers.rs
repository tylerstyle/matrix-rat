//! What is said of a try that failed, and whether the next one gets its number.

use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::Room;
use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
use matrix_sdk::ruma::room_id;
use serde_json::json;
use tokio::sync::{Semaphore, watch};

use crate::matrix::direct::{DirectSend, Door, Try};
use crate::matrix::late_devices::tests::room_of;
use crate::matrix::outbox::ByHand;
use crate::matrix::spaces::fake;
use crate::matrix::{MatrixEvent, matrix_event_channel};
use crate::wakers::now;

const ROOM: &str = "!open:localhost";

/// What the played server says to a request, if it is not what it says by itself.
type Answer = fn() -> fake::Reply;

fn is_send(request: &fake::Request) -> bool {
    request.path.contains("/send/")
}

fn asks_whether_encrypted(request: &fake::Request) -> bool {
    request.path.contains("/state/m.room.encryption")
}

/// A room that is not encrypted (nobody has asked yet), at a server that answers to a message
/// with `reply`, and with `state` to the question whether the room is encrypted.
async fn stage(reply: Answer, state: Option<fake::Reply>) -> (fake::Server, Room) {
    let answer = move |request: &fake::Request| {
        if is_send(request) {
            return Some(reply());
        }
        let state = || state.clone().unwrap_or_else(|| refusal(404, "M_NOT_FOUND"));
        asks_whether_encrypted(request).then(state)
    };
    let rooms = json!({ "join": { ROOM: room_of(false, &[]) } });
    let server = fake::Server::answering(rooms, Box::new(answer)).await;
    let client = fake::impatient_client(&server, Duration::from_secs(20)).await;
    let room = client.get_room(room_id!("!open:localhost")).unwrap();
    (server, room)
}

/// How a message to `room` ends that goes through `door`, as a first or a `second` try: whether the
/// app keeps the number for the next one, and what the user is told if it failed.
async fn tried(room: &Room, door: &Door, second: bool) -> (bool, Option<String>) {
    let poll_end = || DirectSend::PollEnd {
        room_id: ROOM.to_owned(),
        poll_event_id: "$poll:localhost".to_owned(),
    };
    let first = second.then(|| "first".to_owned());
    let this_try = Try::new(poll_end(), first);
    let way = this_try.way(door);
    let number = way.number.to_string();
    assert_eq!(number == "first", second);
    let sending = room
        .send(RoomMessageEventContent::text_plain("hello"))
        .with_transaction_id(way.number.clone());
    let limit = Duration::from_millis(500);
    let sent = way.send(room, limit, "send it", "it was sent", sending);
    let (events, mut said) = matrix_event_channel();
    let ended = this_try.ended(sent.await, &events);
    match said.try_recv() {
        Ok(MatrixEvent::TryEnded { attempt, open }) => {
            assert!(attempt.send == poll_end() && attempt.number == number);
            (open, ended.err())
        }
        other => panic!("{other:?}"),
    }
}

fn refusal(status: u16, code: &str) -> fake::Reply {
    let body = json!({ "errcode": code, "error": "no" });
    fake::Reply::Status(status, body.to_string())
}

/// The number is kept unless the server has the message, or has clearly said no. The words say
/// that nothing was sent only where that is known: whether the server took a message before the
/// connection broke, or before it had trouble of its own, it does not say.
#[tokio::test]
async fn a_number_is_kept_unless_the_server_took_the_message_or_refused_it() {
    let cases: [(&str, Answer, bool, Option<&str>); 9] = [
        (
            "it went",
            || fake::Reply::Json(r#"{"event_id":"$sent"}"#.into()),
            false,
            None,
        ),
        (
            "not allowed",
            || refusal(403, "M_FORBIDDEN"),
            false,
            Some("Could not send it: not allowed (no)"),
        ),
        (
            "too large",
            || refusal(413, "M_TOO_LARGE"),
            false,
            Some("Could not send it: no"),
        ),
        (
            "too many",
            || refusal(429, "M_LIMIT_EXCEEDED"),
            true,
            Some("Could not send it: the server asks to slow down; try again in a moment"),
        ),
        (
            "too slow for the server",
            || refusal(408, "M_UNKNOWN"),
            true,
            Some("It is not known whether it was sent: no"),
        ),
        (
            "trouble of the server's",
            || refusal(502, "M_UNKNOWN"),
            true,
            Some("It is not known whether it was sent: no"),
        ),
        (
            "an answer that is none",
            || fake::Reply::Json("{}".into()),
            true,
            Some("It is not known whether it was sent: the answer of the server cannot be read"),
        ),
        (
            "the connection broke",
            || fake::Reply::Cut,
            true,
            Some("It is not known whether it was sent: the server could not be reached"),
        ),
        (
            "no answer",
            || fake::Reply::Never,
            true,
            Some("It is not known whether it was sent: the server did not answer in time"),
        ),
    ];
    for (what, reply, open, says) in cases {
        for second in [false, true] {
            let (server, room) = stage(reply, None).await;
            let ended = tried(&room, &Door::default(), second).await;
            let label = format!("{what}, second: {second}");
            assert_eq!((ended.0, ended.1.as_deref()), (open, says), "{label}");
            let asked = server.requests();
            let sends = asked.iter().filter(|request| is_send(request));
            assert_eq!(sends.count(), 1, "{label}");
        }
    }
}

/// The SDK tries again by itself, and tells only how the last of its tries failed.
#[tokio::test]
async fn where_there_is_no_server_any_more_it_is_not_known_either() {
    for second in [false, true] {
        let (server, room) = stage(|| fake::Reply::Cut, None).await;
        room.latest_encryption_state().await.unwrap();
        drop(server);
        let (open, says) = tried(&room, &Door::default(), second).await;
        let not_known = "It is not known whether it was sent: the server could not be reached";
        assert_eq!((open, says.as_deref()), (true, Some(not_known)));
    }
}

/// The door lets nothing out, and nothing is asked of the server for it either.
#[tokio::test]
async fn what_the_door_does_not_let_out_is_said_to_be_not_sent_and_keeps_its_number() {
    for second in [false, true] {
        let (server, room) = stage(|| fake::Reply::Cut, None).await;
        let session = ByHand::quick();
        session.ends();
        let door = Door::of(&session);
        let from = server.requests().len();
        let (open, says) = tried(&room, &door, second).await;
        let why = "Could not send it: the session has ended";
        assert_eq!((open, says.as_deref()), (true, Some(why)));
        assert_eq!(server.requests().len(), from, "the server was asked");
    }
}

/// Whether the room is encrypted is asked once the page goes on, and not at all if it does not.
#[tokio::test]
async fn while_the_page_is_paused_nobody_asks_whether_a_room_is_encrypted() {
    for goes_on in [true, false] {
        let sent = || fake::Reply::Json(r#"{"event_id":"$sent"}"#.into());
        let (server, room) = stage(sent, None).await;
        let from = server.requests().len();
        let session = ByHand::quick();
        session.pause();
        let door = Door::of(&session);
        let mut trying = pin!(tried(&room, &door, false));
        let waits = tokio::time::timeout(Duration::from_millis(400), trying.as_mut()).await;
        assert!(waits.is_err(), "{waits:?}");
        assert_eq!(server.requests().len(), from, "the server was asked");
        if goes_on {
            session.resume();
            assert_eq!(trying.await, (false, None));
        } else {
            tokio::time::pause();
            let (open, says) = trying.await;
            tokio::time::resume();
            let why = "Could not send it: this tab is paused";
            assert_eq!((open, says.as_deref()), (true, Some(why)));
            assert_eq!(server.requests().len(), from, "the server was asked");
        }
    }
}

/// Before the message goes out the server is asked whether the room is encrypted, and what it says
/// is written down: not once the write fence is up. That nothing was sent is known then, and it is
/// not known of a message that was on its way. The same if the fence is down again at once.
#[tokio::test]
async fn the_write_fence_ends_a_try_wherever_it_is() {
    for (sending, at_once) in [(false, false), (true, false), (false, true), (true, true)] {
        let way = Arc::new(Semaphore::new(0));
        let held = (!sending).then(|| fake::Reply::Held(way.clone(), "{}".to_owned()));
        let (server, room) = stage(|| fake::Reply::Never, held).await;
        let fence = watch::Sender::new(false);
        let door = Door::behind(&fence);
        let mut trying = pin!(tried(&room, &door, false));
        let is_there = async {
            let there = |request: &fake::Request| match sending {
                true => is_send(request),
                false => asks_whether_encrypted(request),
            };
            while !server.requests().iter().any(there) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            ended = &mut trying => panic!("{ended:?}"),
            () = is_there => {}
        }
        fence.send_replace(true);
        if at_once {
            fence.send_replace(false);
        }
        let ended = now(trying).await.expect("it is given up at once");
        let says = match sending {
            true => "It is not known whether it was sent: another tab is in use",
            false => "Could not send it: another tab is in use",
        };
        assert_eq!((ended.0, ended.1.as_deref()), (true, Some(says)));
        way.add_permits(1);
        assert_eq!(server.requests().iter().any(is_send), sending);
    }
}
