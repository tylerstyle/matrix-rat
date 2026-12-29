//! How a request begins and ends, whatever its kind.

use std::future::pending;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Semaphore;

use super::super::{AgentCmd, AgentEvent, FileToSend, HeldFile, MAX_TASKS};
use super::{agent_of, next};
use crate::matrix::left::LeftRooms;
use crate::matrix::left::testing::Server;

const ROOM: &str = "!joined:localhost";

/// One request of every kind that is answered, in `room_id`; numbered from 1.
fn one_of_each(room_id: &str) -> [AgentCmd; 9] {
    let room_id = room_id.to_owned();
    let event_id = "$it".to_owned();
    let text = "[a] x".to_owned();
    [
        AgentCmd::Send {
            request: 1,
            room_id: room_id.clone(),
            text: text.clone(),
            key: None,
        },
        AgentCmd::Read {
            request: 2,
            room_id: room_id.clone(),
            limit: 1,
        },
        AgentCmd::Reply {
            request: 3,
            room_id: room_id.clone(),
            event_id: event_id.clone(),
            text: text.clone(),
            key: None,
        },
        AgentCmd::Page {
            request: 4,
            room_id: room_id.clone(),
            before: event_id.clone(),
            limit: 1,
        },
        AgentCmd::Edit {
            request: 5,
            room_id: room_id.clone(),
            event_id: event_id.clone(),
            signature: "[a] ".into(),
            text,
            key: None,
        },
        AgentCmd::React {
            request: 6,
            room_id: room_id.clone(),
            event_id: event_id.clone(),
            key: "ok".into(),
        },
        AgentCmd::Find {
            request: 7,
            room_id: room_id.clone(),
            event_id,
        },
        AgentCmd::Upload {
            request: 8,
            room_id,
            file: Box::new(FileToSend {
                name: "a.txt".into(),
                bytes: b"abc".to_vec(),
                signature: None,
                caption: None,
                reply_to: None,
                key: None,
                place: Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap(),
            }),
        },
        AgentCmd::Fetch {
            request: 9,
            file: HeldFile::for_test("it"),
        },
    ]
}

/// Which kind of answer it is, for which request, and why nothing came of that.
fn failure(event: AgentEvent) -> (&'static str, u64, String) {
    let (kind, request, failed) = match event {
        AgentEvent::Sent { request, result } => ("sent", request, result.err()),
        AgentEvent::Read { request, result } => ("read", request, result.err()),
        AgentEvent::Reacted { request, result } => ("reacted", request, result.err()),
        AgentEvent::Found { request, result } => ("found", request, result.err()),
        AgentEvent::Fetched { request, result } => ("fetched", request, result.err()),
        other => panic!("no answer to a request: {other:?}"),
    };
    (kind, request, failed.expect("a failure"))
}

/// What could not begin is told at once, in the same words for all, and first of all that too
/// much is going on.
#[tokio::test]
async fn a_request_that_cannot_begin_is_told_why() {
    let client = Server::default().client().await;
    let (mut agent, mut events) = agent_of(client, &LeftRooms::default());
    const KINDS: [&str; 9] = [
        "sent", "read", "sent", "read", "sent", "reacted", "found", "sent", "fetched",
    ];
    for _ in 0..MAX_TASKS {
        agent.tasks.spawn(pending::<()>());
    }
    for ((command, kind), number) in one_of_each("!unknown:localhost")
        .into_iter()
        .zip(KINDS)
        .zip(1..)
    {
        agent.handle(command);
        let told = failure(next(&mut events).await);
        assert_eq!(told, (kind, number, "too many requests at once".to_owned()));
    }
    assert_eq!(agent.tasks.len(), MAX_TASKS);
    assert!(agent.files.is_empty());

    agent.tasks.shutdown().await;
    let mut why = None;
    // (A file that is fetched was found before, so no room is asked for.)
    for ((command, kind), number) in one_of_each("!unknown:localhost")
        .into_iter()
        .zip(KINDS)
        .zip(1..)
        .take(8)
    {
        agent.handle(command);
        let told = failure(next(&mut events).await);
        let why = why.get_or_insert(told.2.clone());
        assert_eq!(told, (kind, number, why.clone()));
    }
    assert!(agent.tasks.is_empty());
}

/// Whoever asked hears of a panic at once, and not only that no answer came in time.
#[tokio::test]
async fn a_request_that_panics_is_answered_all_the_same() {
    let client = Server::default().client().await;
    let (mut agent, mut events) = agent_of(client, &LeftRooms::default());
    let work = async { panic!("synthetic panic of a request") };
    let begun = agent.run::<String>(5, "send", Ok(work), super::super::sent);
    assert!(begun.is_some());
    let told = tokio::time::timeout(Duration::from_secs(5), next(&mut events)).await;
    assert_eq!(
        failure(told.expect("an answer")),
        (
            "sent",
            5,
            "the request stopped unexpectedly; for a send, the message may or may not have been \
             sent"
                .to_owned()
        )
    );
}

/// Looking for a file, sending and fetching one can be stopped, and then nothing is told of it:
/// whoever asked has gone. With all else, what the client gives up goes on.
#[tokio::test]
async fn only_what_has_to_do_with_a_file_can_be_stopped() {
    let server = Server {
        joined: vec![ROOM],
        ..Server::default()
    };
    let client = server.client().await;
    let (mut agent, mut events) = agent_of(client, &LeftRooms::default());
    for command in one_of_each(ROOM) {
        agent.handle(command);
    }
    assert_eq!(agent.tasks.len(), 9);
    for request in 1..=9 {
        agent.handle(AgentCmd::GiveUp { request });
    }
    assert!(agent.files.is_empty());
    let mut stopped = 0;
    while stopped < 3 {
        let ended = tokio::time::timeout(Duration::from_secs(20), agent.tasks.join_next())
            .await
            .expect("they stop at once")
            .expect("a task");
        stopped += usize::from(ended.is_err_and(|err| err.is_cancelled()));
    }
    // The others may have been answered by now.
    while let Ok(event) = events.try_recv() {
        let shown = format!("{event:?}");
        assert!(
            (7..=9).all(|given_up| !shown.contains(&format!("request {given_up}"))),
            "{shown}"
        );
    }
    agent.stop();
}
