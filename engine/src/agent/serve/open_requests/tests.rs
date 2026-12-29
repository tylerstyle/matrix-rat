use std::sync::Arc;

use tokio::sync::{Semaphore, oneshot};

use super::*;
use crate::agent::proto::Page;

const ROOM: &str = "!hidden-room:example.org";

fn sent(request: u64, id: &str) -> AgentEvent {
    AgentEvent::Sent {
        request,
        result: Ok(id.to_owned()),
    }
}

/// Keeps `open` under a number of its own.
fn begin(requests: &mut OpenRequests, open: Open) -> u64 {
    let number = requests.number().expect("not too many");
    requests.insert(number, open);
    number
}

#[test]
fn whoever_is_refused_for_the_limit_takes_no_number() {
    let mut requests = OpenRequests::default();
    let mut waiting = Vec::new();
    for expected in 1..=MAX_OPEN as u64 {
        let (reply, answer) = oneshot::channel();
        assert_eq!(begin(&mut requests, Open::Text(reply)), expected);
        waiting.push(answer);
    }
    for _ in 0..3 {
        assert_eq!(requests.number().unwrap_err().code, Code::Busy);
    }
    requests.answered(7, sent(7, "$it"));
    assert_eq!(waiting[6].try_recv(), Ok(Ok("$it".to_owned())));
    let (reply, _answer) = oneshot::channel();
    let next = begin(&mut requests, Open::Text(reply));
    assert_eq!(next, MAX_OPEN as u64 + 1);
    assert!(requests.number().is_err());
}

/// A number that is given and not used, as for a message whose retry key was refused, is not
/// given again, and takes no part of the limit.
#[test]
fn a_number_is_given_once_also_when_nothing_was_asked_under_it() {
    let mut requests = OpenRequests::default();
    for expected in 1..=2 * MAX_OPEN as u64 {
        assert_eq!(requests.number(), Ok(expected));
    }
    requests.refuse_all(&Refusal::stopping());
    assert_eq!(requests.number(), Ok(2 * MAX_OPEN as u64 + 1));
}

/// The message is in the room, so whoever sent it is told that, and not that it failed.
#[test]
fn a_message_with_an_id_that_cannot_be_handed_out_is_said_to_be_sent() {
    for open in [Open::Text, Open::Upload] {
        let mut requests = OpenRequests::default();
        let (reply, mut answer) = oneshot::channel();
        let number = begin(&mut requests, open(reply));
        requests.answered(number, sent(number, "$two\nlines"));
        let refused = answer.try_recv().expect("told").unwrap_err();
        assert_eq!(refused.code, Code::Failed);
        assert_eq!(
            refused.message,
            "the message was sent, but the server named it with an id that cannot be handed out"
        );
    }
    // The id of an edit is not looked at: the message keeps its own.
    let mut requests = OpenRequests::default();
    let (reply, mut answer) = oneshot::channel();
    let room_id = ROOM.to_owned();
    let number = begin(&mut requests, Open::Edit { room_id, reply });
    requests.answered(number, sent(number, "$two\nlines"));
    assert_eq!(answer.try_recv(), Ok(Ok(ROOM.to_owned())));
}

/// The place goes with the bytes to whoever asked, and is free as soon as they are written; and
/// it is free when nobody waits for them any more, or nothing comes of it.
#[test]
fn the_place_of_a_file_is_taken_only_for_as_long_as_somebody_wants_it() {
    let places = Arc::new(Semaphore::new(1));
    let mut requests = OpenRequests::default();
    let fetch = |requests: &mut OpenRequests| {
        let (reply, answer) = oneshot::channel();
        let place = places.clone().try_acquire_owned().expect("a free place");
        (begin(requests, Open::Fetch { reply, place }), answer)
    };
    let (number, mut answer) = fetch(&mut requests);
    // An answer of another kind takes nothing away.
    requests.answered(number, sent(number, "$it"));
    assert_eq!(places.available_permits(), 0);
    let result = Ok(vec![1, 2]);
    let request = number;
    requests.answered(number, AgentEvent::Fetched { request, result });
    let transfer = answer.try_recv().expect("told").expect("the file");
    assert_eq!(transfer.bytes, [1, 2]);
    assert_eq!(places.available_permits(), 0);
    drop(transfer);

    let (number, answer) = fetch(&mut requests);
    assert!(requests.give_up().is_empty(), "somebody waits");
    drop(answer);
    requests.forget_gone();
    assert_eq!(places.available_permits(), 0, "the worker is still at it");
    assert_eq!(requests.give_up(), [number]);
    assert_eq!(places.available_permits(), 1);

    let (_, mut answer) = fetch(&mut requests);
    requests.refuse_all(&Refusal::stopping());
    assert_eq!(answer.try_recv().unwrap().err(), Some(Refusal::stopping()));
    assert_eq!(places.available_permits(), 1);
}

/// The worker is told to stop with files alone. What becomes of a message is not to be left
/// open half-way, so it goes on, and is only forgotten here.
#[test]
fn a_message_is_never_stopped_half_way() {
    let mut requests = OpenRequests::default();
    let room_id = || ROOM.to_owned();
    begin(&mut requests, Open::Text(oneshot::channel().0));
    let reply = oneshot::channel().0;
    begin(
        &mut requests,
        Open::Edit {
            room_id: room_id(),
            reply,
        },
    );
    let reply = oneshot::channel().0;
    begin(
        &mut requests,
        Open::React {
            room_id: room_id(),
            reply,
        },
    );
    let reply = oneshot::channel().0;
    begin(
        &mut requests,
        Open::Read {
            room_id: room_id(),
            reply,
        },
    );
    let upload = begin(&mut requests, Open::Upload(oneshot::channel().0));
    let reply = oneshot::channel().0;
    let find = begin(
        &mut requests,
        Open::Find {
            room_id: room_id(),
            reply,
        },
    );
    let mut stopped = requests.give_up();
    stopped.sort_unstable();
    assert_eq!(stopped, [upload, find]);
    assert_eq!(requests.open.len(), 4);
    requests.forget_gone();
    assert!(requests.open.is_empty());
    assert!(requests.give_up().is_empty());
}

#[test]
fn the_debug_output_of_open_requests_is_counts_and_nothing_else() {
    let mut requests = OpenRequests::default();
    assert_eq!(format!("{requests:?}"), "{}");
    let (reply, _reading) = oneshot::channel::<Result<(String, Page), Refusal>>();
    let room_id = ROOM.to_owned();
    begin(&mut requests, Open::Read { room_id, reply });
    let (reply, _sending) = oneshot::channel();
    begin(&mut requests, Open::Text(reply));
    let (reply, _sending) = oneshot::channel();
    begin(&mut requests, Open::Text(reply));
    assert_eq!(format!("{requests:?}"), "{reads: 1, sends: 2}");
}
