//! What an agent sends does not go through the lanes, but straight to the server.

use super::*;
use crate::agent::retry::RetryKey;
use crate::matrix::agent::tests::{agent_of, next};
use crate::matrix::left::LeftRooms;
use crate::matrix::{AgentCmd, AgentEvent};

/// Something of the user's holds up the room, and the agent repeats its message with the same key
/// before it has heard of the first. Both go out at once, with one number, by which the server
/// takes them for one message.
#[tokio::test(flavor = "multi_thread")]
async fn what_an_agent_repeats_has_one_number_also_while_its_room_waits() {
    let mut stage = Stage::open().await;
    stage.timelines.lanes.set_limits(Limits {
        original: Duration::from_secs(60),
        ..Limits::default()
    });
    let waits = answers(1, NEVER, "an answer");
    stage.timelines.handle_in_session(waits).await;
    let client = stage.timelines.client.clone();
    let (mut agent, mut told) = agent_of(client, &LeftRooms::default());
    for request in [1, 2] {
        agent.handle(AgentCmd::Send {
            request,
            room_id: ROOM.to_owned(),
            text: "[a] hello".to_owned(),
            key: Some(RetryKey::parse("key", "launch-codes").unwrap()),
        });
    }
    for _ in 0..2 {
        match next(&mut told).await {
            AgentEvent::Sent { result, .. } => assert!(result.is_ok(), "{result:?}"),
            other => panic!("not what became of it: {other:?}"),
        }
    }
    let sent = stage.server.requests().into_iter();
    let sent = sent.filter(|request| request.method == "PUT" && request.path.contains("/send/"));
    let sent: Vec<_> = sent.map(|request| (request.path, request.body)).collect();
    let [first, second] = &sent[..] else {
        panic!("{} messages went out", sent.len());
    };
    assert_eq!(first, second);
    assert!(first.1.contains("[a] hello"), "{sent:?}");
}
