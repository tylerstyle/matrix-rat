//! A message that is deleted while it is on its way to the server is deleted there as soon as it
//! has arrived. The send queue holds its store for that, for as long as the server takes to
//! answer, and nothing else can be written there meanwhile.

use super::*;
use crate::matrix::{LaneStep, Waiting};
use crate::time::Instant;

impl Stage {
    /// Until the server was asked for something at such a path.
    async fn asked(&self, part: &str) {
        let asked = async {
            while !self
                .server
                .requests()
                .iter()
                .any(|request| request.path.contains(part))
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let asked = tokio::time::timeout(Duration::from_secs(20), asked).await;
        asked.unwrap_or_else(|_| panic!("{part} was not asked for"));
    }
}

/// What waits for that is still in its lane: it says so, holds up no other room, and at the end of
/// the session it was not sent, which is known at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_deletion_the_server_does_not_answer_holds_up_its_room_alone_and_no_stop() {
    let mut stage = Stage::open().await;
    stage.timelines.lanes.set_limits(Limits {
        moment: Duration::from_millis(100),
        ..Limits::default()
    });
    stage.timelines.handle_in_session(says(HELD_BACK)).await;
    let item = stage.waits(None).await;
    stage.asked("/send/").await;
    stage.timelines.handle_in_session(deletes(item)).await;
    // (The deletion is kept until the message has arrived.)
    tokio::time::sleep(Duration::from_millis(300)).await;
    stage.permits.add_permits(1);
    stage.asked("/redact/").await;

    let there = MatrixCmd::Send {
        send: 9,
        room_id: THERE.to_owned(),
        message: text("in another room"),
        reply_to: None,
    };
    for command in [says(THEN), there] {
        stage.timelines.handle_in_session(command).await;
    }
    stage.timelines.settle_builds().await;
    let waits = Waiting {
        messages: vec![(None, 1)],
        first: None,
        step: LaneStep::Earlier,
    };
    let (mut first, mut elsewhere, mut told) = (false, false, false);
    let all = async {
        while !(first && elsewhere && told) {
            match stage.events.recv().await.expect("the lanes go on") {
                // (The one that is deleted.)
                MatrixEvent::TextQueued(0) => first = true,
                MatrixEvent::TextQueued(9) => elsewhere = true,
                MatrixEvent::SendsWait { waiting, .. } => {
                    told |= waiting.as_ref() == Some(&waits);
                }
                _ => {}
            }
        }
    };
    let all = tokio::time::timeout(Duration::from_secs(20), all).await;
    assert!(
        all.is_ok(),
        "the first {first}, the other room's {elsewhere}, told what waits {told}"
    );
    // The first and the other room's are with the server, and nothing more comes there.
    stage.took(2).await;

    let began = Instant::now();
    stage.timelines.stop().await;
    assert!(began.elapsed() < Duration::from_secs(1));
    let why = "The connection stopped before it was sent".to_owned();
    assert_eq!(stage.answers(1).await, [(0, Some(why))]);
    assert_eq!(stage.taken.lock().unwrap().len(), 2);
}

/// The user presses Del on a message that waits to be sent, and has just gone to an older part of
/// the room, which shows no such messages. It is taken back all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_waits_is_taken_back_from_an_older_part_of_the_room() {
    let mut stage = Stage::open().await;
    stage.sends(false).await;
    stage.timelines.handle_in_session(says("not this")).await;
    let item = stage.waits(None).await;
    stage.jumps().await;
    stage.timelines.handle_in_session(deletes(item)).await;
    stage.none_waits().await;
    stage.sends(true).await;
    stage.timelines.handle_in_session(says(THEN)).await;
    assert_eq!(stage.took(1).await[0]["body"], THEN);
}
