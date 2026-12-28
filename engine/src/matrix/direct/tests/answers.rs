//! What is said of a try that failed, and whether the next one gets its number.

use std::time::Duration;

use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
use matrix_sdk::ruma::room_id;
use serde_json::json;

use crate::matrix::direct::tries::Reached;
use crate::matrix::direct::{DirectSend, Door, NotSent, Try};
use crate::matrix::late_devices::tests::room_of;
use crate::matrix::spaces::fake;
use crate::matrix::{MatrixEvent, matrix_event_channel};

const ROOM: &str = "!open:localhost";

fn poll_end() -> DirectSend {
    DirectSend::PollEnd {
        room_id: ROOM.to_owned(),
        poll_event_id: "$poll:localhost".to_owned(),
    }
}

/// How a message to a room that is not encrypted ends at a server that answers it with `reply`.
async fn sent_to(reply: fn() -> fake::Reply) -> Result<(), NotSent> {
    let answer = move |request: &fake::Request| {
        if request.path.contains("/send/") {
            return Some(reply());
        }
        // The room is not encrypted: sending asks before it sends.
        let none = json!({ "errcode": "M_NOT_FOUND", "error": "not found" });
        let asks = request.path.contains("/state/m.room.encryption");
        asks.then(|| fake::Reply::Status(404, none.to_string()))
    };
    let rooms = json!({ "join": { ROOM: room_of(false, &[]) } });
    let server = fake::Server::answering(rooms, Box::new(answer)).await;
    let client = fake::impatient_client(&server, Duration::from_secs(20)).await;
    let room = client.get_room(room_id!("!open:localhost")).unwrap();
    let way = Try::new(poll_end(), Some("the-number".to_owned())).way(&Door::default());
    let sending = room
        .send(RoomMessageEventContent::text_plain("hello"))
        .with_transaction_id(way.number.clone());
    let limit = Duration::from_millis(500);
    let ended = way
        .send(&room, limit, "send it", "it was sent", sending)
        .await;
    let asked = server.requests();
    let sends = asked.iter().filter(|r| r.path.contains("/send/"));
    assert!(sends.clone().count() == 1 && sends.clone().all(|r| r.path.ends_with("/the-number")));
    ended
}

/// What the played server says to the message.
type Answer = fn() -> fake::Reply;

/// It is open unless the server said no. Whether it took a message before the connection broke,
/// or before it had trouble of its own, it does not say.
#[tokio::test]
async fn a_try_that_failed_is_open_unless_the_server_said_no() {
    assert!(
        sent_to(|| fake::Reply::Json(r#"{"event_id":"$sent"}"#.into()))
            .await
            .is_ok()
    );
    let cases: [(Answer, &str, Reached); 4] = [
        (
            || refusal(403, "M_FORBIDDEN"),
            "Could not send it: not allowed (no)",
            Reached::Refused,
        ),
        (
            || refusal(502, "M_UNKNOWN"),
            "It is not known whether it was sent: no",
            Reached::Perhaps,
        ),
        (
            || fake::Reply::Cut,
            "It is not known whether it was sent: the server could not be reached",
            Reached::Perhaps,
        ),
        (
            || fake::Reply::Never,
            "It is not known whether it was sent: the server did not answer in time",
            Reached::Perhaps,
        ),
    ];
    for (reply, says, reached) in cases {
        let not_sent = sent_to(reply).await.unwrap_err();
        assert_eq!((not_sent.text.as_str(), not_sent.reached), (says, reached));
    }
}

fn refusal(status: u16, code: &str) -> fake::Reply {
    let body = json!({ "errcode": code, "error": "no" });
    fake::Reply::Status(status, body.to_string())
}

/// What the door does not let out is not at the server. But if it was a second try, the first may
/// be there still, and the third needs its number.
#[test]
fn a_number_is_kept_as_long_as_one_of_its_tries_is_open() {
    for (second, reached, kept) in [
        (false, Reached::Never, false),
        (false, Reached::Refused, false),
        (false, Reached::Perhaps, true),
        (true, Reached::Never, true),
        (true, Reached::Refused, false),
        (true, Reached::Perhaps, true),
    ] {
        let (events, mut said) = matrix_event_channel();
        let this_try = Try::new(poll_end(), second.then(|| "first".to_owned()));
        let number = this_try.way(&Door::default()).number.to_string();
        assert_eq!(number == "first", second);
        let not_sent = NotSent {
            text: "Could not send it".to_owned(),
            reached,
        };
        assert_eq!(this_try.failed(not_sent, &events), "Could not send it");
        let told = match said.try_recv() {
            Ok(MatrixEvent::MayBeThere(attempt)) => {
                assert!(attempt.send == poll_end());
                Some(attempt.number)
            }
            Ok(other) => panic!("{other:?}"),
            Err(_) => None,
        };
        assert_eq!(
            told,
            kept.then_some(number),
            "second: {second}, {reached:?}"
        );
    }
}
