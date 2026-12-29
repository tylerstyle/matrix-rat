//! What becomes of a request of a client: that it counts against the limit, who hears the
//! worker's answer, and what is told when none comes. Of every kind there is.

use std::sync::Arc;

use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::{Semaphore, oneshot, watch};
use tokio::time::Instant;

use super::super::Hub;
use crate::agent::proto::{Code, Page, Refusal};
use crate::agent::retry::RetryKey;
use crate::agent::serve::End;
use crate::agent::serve::handle::{HubRequest, Transfer};
use crate::agent::testing::{ANN, BOT, ROOM, ROOM_NAME, message, quick, room};
use crate::matrix::{
    AgentCmd, AgentEvent, FileToSend, Found, HeldFile, MatrixCmd, MatrixEvent, MatrixHandle,
};

/// Every way in which a connection asks something that the worker has to answer.
const ASKED: [&str; 9] = [
    "send", "reply", "upload", "edit", "read", "page", "react", "find", "fetch",
];

/// Somebody who asked, and waits.
enum Asker {
    Told(oneshot::Receiver<Result<String, Refusal>>),
    Page(oneshot::Receiver<Result<(String, Page), Refusal>>),
    Reacted(oneshot::Receiver<Result<(String, bool), Refusal>>),
    Found(oneshot::Receiver<Result<(String, Box<Found>), Refusal>>),
    Fetched(oneshot::Receiver<Result<Transfer, Refusal>>),
}

impl Asker {
    /// What the hub has told, in short; `None`: nothing yet.
    fn heard(&mut self) -> Option<Result<String, Refusal>> {
        match self {
            Self::Told(answer) => answer.try_recv().ok(),
            Self::Page(answer) => answer.try_recv().ok().map(|told| {
                told.map(|(room, page)| format!("{room} says {}", page.messages[0].event_id))
            }),
            Self::Reacted(answer) => answer
                .try_recv()
                .ok()
                .map(|told| told.map(|(room, already)| format!("{room} had it: {already}"))),
            Self::Found(answer) => answer.try_recv().ok().map(|told| {
                told.map(|(room, found)| format!("{room} holds {}", found.message.event_id))
            }),
            Self::Fetched(answer) => answer
                .try_recv()
                .ok()
                .map(|told| told.map(|file| format!("{:?}", file.bytes))),
        }
    }
}

/// A hub that knows [`ROOM`], and what it asks of the worker.
fn hub() -> (Hub, UnboundedReceiver<MatrixCmd>) {
    let (matrix, commands) = MatrixHandle::for_test();
    let (_, received) = crate::matrix::matrix_event_channel();
    let (_, closed) = watch::channel(false);
    let (mut hub, _) = Hub::new(matrix, received, quick(), closed);
    let user_id = BOT.to_owned();
    assert!(hub.on_event(MatrixEvent::LoggedIn { user_id }).is_none());
    hub.on_event(MatrixEvent::Rooms(vec![room(ROOM, ROOM_NAME)]));
    (hub, commands)
}

/// Has the hub asked for one of [`ASKED`].
fn ask(hub: &mut Hub, what: &str) -> Asker {
    let place = || Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    let (room, event_id) = (ROOM.to_owned(), "$it".to_owned());
    let (text, key) = ("[a] x".to_owned(), None);
    macro_rules! asked {
        ($asker:ident, |$reply:ident| $request:expr) => {{
            let ($reply, answer) = oneshot::channel();
            hub.on_request($request);
            Asker::$asker(answer)
        }};
    }
    match what {
        "send" => asked!(Told, |reply| HubRequest::Send {
            room,
            text,
            key,
            reply
        }),
        "reply" => asked!(Told, |reply| HubRequest::Answer {
            room,
            event_id,
            text,
            key,
            reply
        }),
        "upload" => asked!(Told, |reply| HubRequest::Upload {
            room_id: room,
            file: Box::new(FileToSend {
                name: "a.txt".into(),
                bytes: b"abc".to_vec(),
                signature: None,
                caption: None,
                reply_to: None,
                key,
                place: place(),
            }),
            mark: None,
            reply
        }),
        "edit" => asked!(Told, |reply| HubRequest::Edit {
            room,
            event_id,
            signature: "[a] ".into(),
            text,
            key,
            reply
        }),
        "read" => asked!(Page, |reply| HubRequest::Read {
            room,
            limit: 1,
            reply
        }),
        "page" => asked!(Page, |reply| HubRequest::Page {
            room,
            before: event_id,
            limit: 1,
            reply
        }),
        "react" => asked!(Reacted, |reply| HubRequest::React {
            room,
            event_id,
            key: "ok".into(),
            reply
        }),
        "find" => asked!(Found, |reply| HubRequest::Find {
            room,
            event_id,
            reply
        }),
        "fetch" => asked!(Fetched, |reply| HubRequest::Fetch {
            file: HeldFile::for_test("it"),
            place: place(),
            reply
        }),
        other => panic!("nobody asks for {other}"),
    }
}

/// What the worker answers to `what` under the number `request`: that it is done, or why not.
fn answer(what: &str, request: u64, failed: Option<&str>) -> MatrixEvent {
    macro_rules! answered {
        ($event:ident, $done:expr) => {
            AgentEvent::$event {
                request,
                result: match failed {
                    None => Ok($done),
                    Some(why) => Err(why.to_owned()),
                },
            }
        };
    }
    MatrixEvent::Agent(match what {
        "send" | "reply" | "upload" | "edit" => answered!(Sent, "$sent".to_owned()),
        "read" | "page" => answered!(Read, vec![message("$1", ANN, "one")].into()),
        "react" => answered!(Reacted, true),
        "find" => answered!(
            Found,
            Box::new(Found {
                message: message("$1", ANN, "one"),
                name: None,
                file: Ok(HeldFile::for_test("it")),
            })
        ),
        "fetch" => answered!(Fetched, vec![1, 2, 3]),
        other => panic!("nobody asks for {other}"),
    })
}

/// What whoever asked for `what` hears when it is done.
fn done(what: &str) -> String {
    match what {
        "send" | "reply" | "upload" => "$sent".to_owned(),
        // (The message keeps its id.)
        "edit" => ROOM.to_owned(),
        "read" | "page" => format!("{ROOM} says $1"),
        "react" => format!("{ROOM} had it: true"),
        "find" => format!("{ROOM} holds $1"),
        "fetch" => "[1, 2, 3]".to_owned(),
        other => panic!("nobody asks for {other}"),
    }
}

/// The numbers of what the hub has asked of the worker since the last look, and whether each
/// is one that it wants no more.
fn asked_of(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<(u64, bool)> {
    std::iter::from_fn(|| commands.try_recv().ok())
        .map(|command| match command {
            MatrixCmd::Agent(AgentCmd::GiveUp { request }) => (request, true),
            MatrixCmd::Agent(
                AgentCmd::Send { request, .. }
                | AgentCmd::Reply { request, .. }
                | AgentCmd::Upload { request, .. }
                | AgentCmd::Edit { request, .. }
                | AgentCmd::Read { request, .. }
                | AgentCmd::Page { request, .. }
                | AgentCmd::React { request, .. }
                | AgentCmd::Find { request, .. }
                | AgentCmd::Fetch { request, .. },
            ) => (request, false),
            other => panic!("no request: {}", other.describe()),
        })
        .collect()
}

/// The worker is asked for so much at once and no more, whatever it is: one too many is
/// refused in the same words, whichever it is. Somebody who has gone away counts until the hub
/// tidies up, or until it is told so if a file is on its way for them.
#[test]
fn requests_of_every_kind_count_together_against_one_limit() {
    let (mut hub, mut commands) = hub();
    let mut askers: Vec<Asker> = (0..64)
        .map(|n| ask(&mut hub, ASKED[n % ASKED.len()]))
        .collect();
    assert!(askers.iter_mut().all(|asker| asker.heard().is_none()));
    let numbers: Vec<(u64, bool)> = (1..=64).map(|n| (n, false)).collect();
    assert_eq!(asked_of(&mut commands), numbers);
    let one_too_many = |hub: &mut Hub| {
        for what in ASKED {
            let refused = ask(hub, what).heard().expect("told at once").unwrap_err();
            assert_eq!(refused.code, Code::Busy, "{what}");
            assert_eq!(
                refused.message, "too much is going on at once; try again in a moment",
                "{what}"
            );
        }
    };
    one_too_many(&mut hub);

    // The first of each kind goes away.
    askers.drain(..ASKED.len());
    one_too_many(&mut hub);
    assert!(asked_of(&mut commands).is_empty());
    // Files are given up at once when a connection says that it goes: an upload, a search for
    // a file, a file that is fetched.
    hub.on_request(HubRequest::GivenUp);
    let mut stopped = asked_of(&mut commands);
    stopped.sort_unstable();
    assert_eq!(stopped, [(3, true), (8, true), (9, true)]);
    askers.extend((0..3).map(|_| ask(&mut hub, "send")));
    one_too_many(&mut hub);
    // The others are forgotten when the hub tidies up, and the worker hears nothing of it.
    hub.tidy(Instant::now());
    askers.extend((0..6).map(|_| ask(&mut hub, "read")));
    assert!(askers.iter_mut().all(|asker| asker.heard().is_none()));
    one_too_many(&mut hub);
    let numbers: Vec<(u64, bool)> = (65..74).map(|n| (n, false)).collect();
    assert_eq!(asked_of(&mut commands), numbers);
}

/// Who asked has gone, and the worker answers all the same: nobody hears that, whatever was
/// asked for and whatever is asked for by now. What is open stays open for its own answer.
#[test]
fn an_answer_that_comes_too_late_is_heard_by_nobody() {
    for given_up in ASKED {
        let (mut hub, _commands) = hub();
        drop(ask(&mut hub, given_up));
        hub.tidy(Instant::now());
        let mut askers = ASKED.map(|what| (what, ask(&mut hub, what)));
        for what in ASKED {
            hub.on_event(answer(what, 1, None));
            hub.on_event(answer(what, 1, Some("no")));
        }
        for (what, asker) in &mut askers {
            assert_eq!(asker.heard(), None, "{what} heard of {given_up}");
        }
        for (number, (what, asker)) in (2..).zip(&mut askers) {
            // (What answers another kind of request is no answer to this one.)
            for other in ASKED.into_iter().filter(|other| {
                std::mem::discriminant(&agent_event(answer(other, 1, None)))
                    != std::mem::discriminant(&agent_event(answer(what, 1, None)))
            }) {
                hub.on_event(answer(other, number, None));
                assert_eq!(asker.heard(), None, "{what} heard of {other}");
            }
            hub.on_event(answer(what, number, None));
            assert_eq!(asker.heard(), Some(Ok(done(what))));
        }
    }
}

fn agent_event(event: MatrixEvent) -> AgentEvent {
    match event {
        MatrixEvent::Agent(event) => event,
        other => panic!("not an agent event: {other:?}"),
    }
}

/// What the worker says of a failure is told to who asked, whatever it was; and so is it when
/// its session starts anew, for all of them.
#[test]
fn whoever_waits_is_told_why_nothing_came_of_it() {
    let (mut hub, _commands) = hub();
    for (number, what) in (1..).zip(ASKED) {
        let mut asker = ask(&mut hub, what);
        hub.on_event(answer(what, number, Some("the server\nsaid no")));
        let refused = asker.heard().expect("told").unwrap_err();
        assert_eq!(refused.code, Code::Failed, "{what}");
        assert_eq!(refused.message, "the server said no", "{what}");
    }
    let asked = |hub: &mut Hub| ASKED.map(|what| (what, ask(hub, what)));
    let mut askers = asked(&mut hub);
    let user_id = BOT.to_owned();
    hub.on_event(MatrixEvent::LoggedIn { user_id });
    for (what, asker) in &mut askers {
        let refused = asker.heard().expect("told").unwrap_err();
        assert_eq!(refused.code, Code::Failed, "{what}");
        assert_eq!(
            refused.message,
            "the connection to Matrix was started again; for a send, the message may or may \
             not have been sent",
            "{what}"
        );
    }
    let mut askers = asked(&mut hub);
    assert_eq!(
        hub.on_event(MatrixEvent::WorkerCrashed),
        Some(End::WorkerGone)
    );
    for (what, asker) in &mut askers {
        let refused = asker.heard().expect("told").unwrap_err();
        assert_eq!(refused.code, Code::Stopping, "{what}");
        assert_eq!(refused.message, "the Matrix side has stopped", "{what}");
    }
}

/// No number is used a second time: not after an answer, not after a session that started anew,
/// and not if the request it was for was refused.
#[test]
fn every_request_has_a_number_that_none_had_before() {
    let (mut hub, mut commands) = hub();
    let mut numbers = Vec::new();
    for _ in 0..3 {
        let _askers = ASKED.map(|what| ask(&mut hub, what));
        // With a key that was used for another message.
        let (reply, mut asker) = oneshot::channel();
        hub.on_request(HubRequest::Send {
            room: ROOM.into(),
            text: format!("text {}", numbers.len()),
            key: Some(RetryKey::parse("key", "k").unwrap()),
            reply,
        });
        assert_eq!(asker.try_recv().is_ok(), !numbers.is_empty());
        numbers.extend(
            asked_of(&mut commands)
                .into_iter()
                .map(|(number, _)| number),
        );
        let user_id = BOT.to_owned();
        hub.on_event(MatrixEvent::LoggedIn { user_id });
    }
    assert_eq!(numbers.len(), 3 * ASKED.len() + 1);
    assert!(numbers.is_sorted_by(|one, next| one < next), "{numbers:?}");
}
