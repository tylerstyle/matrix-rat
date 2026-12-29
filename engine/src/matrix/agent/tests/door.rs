//! What a client sends asks at the door for what goes out past the send queue
//! ([`crate::matrix::direct`]).

use std::time::Duration;

use tokio::sync::watch;

use super::super::number::tests::{ROOM, SENDINGS, Sending, playing};
use super::super::sending::answer;
use super::super::{AgentCmd, AgentEvent};
use super::{agent_of, next};
use crate::matrix::direct::{Door, GivenUp};
use crate::matrix::left::LeftRooms;
use crate::matrix::outbox::ByHand;
use crate::matrix::spaces::fake;

const REACT: (&str, Sending) = ("react", |request, _| AgentCmd::React {
    request,
    room_id: ROOM.into(),
    event_id: "$1".into(),
    key: "ok".into(),
});

/// Why the next thing that a client asked for did not go out.
async fn refused(events: &mut crate::matrix::MatrixEventRx) -> String {
    match next(events).await {
        AgentEvent::Sent { result, .. } => result.expect_err("nothing is sent"),
        AgentEvent::Reacted { result, .. } => result.map(|_| ()).expect_err("nothing is sent"),
        other => panic!("not what became of it: {other:?}"),
    }
}

/// Whether something of what is sent is in `request`.
fn sends(request: &fake::Request) -> bool {
    let path = request.path.as_str();
    path.contains("/send/") || path.contains("/media/") && path.ends_with("/upload")
}

/// The door is asked last: what is fetched before something can be sent takes its time, and the
/// write fence may go up meanwhile.
#[tokio::test]
async fn nothing_is_sent_once_the_fence_went_up_while_it_was_made_ready() {
    for (what, sending) in SENDINGS.into_iter().chain([REACT]) {
        // (Nothing is fetched for a plain message.)
        let fence = watch::Sender::new(what == "send");
        let goes_up = fence.clone();
        let server = playing(move |request| {
            if request.path.ends_with("/event/$1") || request.path.ends_with("/config") {
                goes_up.send_replace(true);
            }
            None
        })
        .await;
        let client = fake::impatient_client(&server, Duration::from_secs(10)).await;
        let (agent, mut events) = agent_of(client, &LeftRooms::default());
        let mut agent = agent.with_door(Door::behind(&fence));
        agent.handle(sending(1, None));
        let why = refused(&mut events).await;
        assert_eq!(why, "nothing was sent: another tab is in use", "{what}");
        assert!(!server.requests().iter().any(sends), "{what}");
    }
}

/// A message waits for the end of a pause. A reaction, which has nothing to wait for besides, does
/// not.
#[tokio::test]
async fn a_message_waits_for_the_end_of_a_pause() {
    let server = playing(|_| None).await;
    let client = fake::impatient_client(&server, Duration::from_secs(10)).await;
    let session = ByHand::quick();
    session.pause();
    let (agent, mut events) = agent_of(client, &LeftRooms::default());
    let mut agent = agent.with_door(Door::of(&session));
    let (_, react) = REACT;
    agent.handle(react(1, None));
    let why = refused(&mut events).await;
    assert_eq!(why, "nothing was sent: this tab is paused");

    let (_, send) = SENDINGS[0];
    agent.handle(send(2, None));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!server.requests().iter().any(sends));
    session.resume();
    match next(&mut events).await {
        AgentEvent::Sent { request: 2, result } => assert_eq!(result.as_deref(), Ok("$sent")),
        other => panic!("not what became of it: {other:?}"),
    }
}

#[test]
fn a_client_is_told_that_something_may_have_been_sent() {
    let unsure = "the message may or may not have been sent";
    let told = |given_up| answer::<()>(Err(given_up), unsure).unwrap_err().to_string();
    assert_eq!(told(GivenUp::TimedOut), format!("timed out; {unsure}"));
    assert_eq!(
        told(GivenUp::Fenced),
        format!("another tab is in use; {unsure}")
    );
}
