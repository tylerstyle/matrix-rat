//! The same for what has no text: stickers, polls and votes; and for all kinds together.

use matrix_sdk::ruma::RoomId;

use super::*;
use crate::matrix::waited::Which;
use crate::picture_metadata::Metadata;
use crate::upload::tests::bytes;

fn sticker() -> MatrixCmd {
    MatrixCmd::SendSticker {
        room_id: ROOM.to_owned(),
        name: "a rat".to_owned(),
        url: "mxc://localhost/rat".to_owned(),
        dimensions: Some((64, 64)),
        size: Some(100),
        mime: Some("image/png".to_owned()),
    }
}

fn poll() -> MatrixCmd {
    MatrixCmd::SendPoll {
        room_id: ROOM.to_owned(),
        question: "Where?".to_owned(),
        answers: vec!["here".to_owned(), "there".to_owned()],
        disclosed: true,
        max_selections: 1,
    }
}

fn vote() -> MatrixCmd {
    MatrixCmd::VotePoll {
        room_id: ROOM.to_owned(),
        poll_event_id: "$poll:localhost".to_owned(),
        answers: vec!["here".to_owned()],
    }
}

/// What the server took, in a few words.
fn kind(sent: &Value) -> &str {
    if let Some(changed) = sent.get("m.new_content") {
        return changed["body"].as_str().unwrap();
    }
    if sent.get("org.matrix.msc3381.poll.response").is_some() {
        return "a vote";
    }
    if sent.get("org.matrix.msc3381.poll.start").is_some() {
        return "a poll";
    }
    sent["body"].as_str().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sticker_a_poll_and_a_vote_go_out_before_the_text_written_after_them() {
    let mut stage = Stage::open().await;
    let mut all = Vec::new();
    for (name, command) in [
        ("sticker", sticker as fn() -> MatrixCmd),
        ("poll", poll),
        ("vote", vote),
    ] {
        let mut overtaken = 0;
        for _ in 0..ROUNDS {
            stage.timelines.lanes.hold_next(HELD);
            overtaken += usize::from(stage.overtaken(command()).await);
        }
        all.push((name, overtaken));
    }
    let said = format!("overtaken, out of {ROUNDS}: {all:?}");
    assert!(all.iter().all(|(_, overtaken)| *overtaken == 0), "{said}");
}

/// Everything waits for the room then, each kind in its own way before.
#[tokio::test(flavor = "multi_thread")]
async fn whatever_is_written_while_the_room_opens_goes_out_in_the_order_it_was_written_in() {
    let mut stage = Stage::new().await;
    let file = MatrixCmd::SendFiles {
        metadata: Metadata::Keep,
        send: 0,
        room_id: ROOM.to_owned(),
        files: vec![bytes("notes.txt", "text/plain", b"notes").into()],
        caption: None,
        reply_to: None,
        noted: Vec::new(),
    };
    let edit = changes(ItemRef::Event(CAME.0.to_owned()));
    let written = [
        opens(),
        says("first"),
        edit,
        sticker(),
        file,
        poll(),
        vote(),
        says("last"),
    ];
    for command in written {
        stage.timelines.handle_in_session(command).await;
    }
    stage.timelines.settle_builds().await;
    let taken = stage.took(7).await;
    let kinds: Vec<&str> = taken.iter().map(kind).collect();
    let order = [
        "first",
        "better",
        "a rat",
        "notes.txt",
        "a poll",
        "a vote",
        "last",
    ];
    assert_eq!(kinds, order);
}

/// What was not sent as the session stopped says so: nothing on the screen would show it.
#[tokio::test(flavor = "multi_thread")]
async fn a_sticker_a_poll_and_a_vote_that_were_not_sent_at_the_end_say_so() {
    let mut stage = Stage::open().await;
    // The first holds up the others.
    stage.timelines.lanes.hold_next(Duration::from_secs(30));
    for command in [says("first"), sticker(), poll(), vote()] {
        stage.timelines.handle_in_session(command).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    stage.timelines.stop().await;
    let mut said = Vec::new();
    while let Ok(event) = stage.events.try_recv() {
        if let MatrixEvent::NotSent(why) = event {
            said.push(why);
        }
    }
    said.sort();
    let why = "the connection stopped before it was sent";
    let all = [
        "Could not send sticker",
        "Could not start poll",
        "Could not vote",
    ];
    assert_eq!(said, all.map(|what| format!("{what}: {why}")));
    assert!(stage.taken.lock().unwrap().is_empty());
}

/// What goes out without a turn in the lane of its room is not sent yet either: a reaction and a
/// deletion before the send queue has them, and the end of a poll, which goes to the server past
/// it once the votes before it are out. (On one thread: nothing goes on before the test waits.)
#[tokio::test]
async fn a_reaction_a_deletion_and_the_end_of_a_poll_are_known_to_wait() {
    let came = || ItemRef::Event(CAME.0.to_owned());
    let reaction = MatrixCmd::ToggleReaction {
        room_id: ROOM.to_owned(),
        item: came(),
        key: "\u{1f400}".to_owned(),
        shortcode: None,
    };
    let end = MatrixCmd::EndPoll {
        room_id: ROOM.to_owned(),
        poll_event_id: "$poll:localhost".to_owned(),
        number: None,
    };
    for (what, command) in [
        ("a reaction", reaction),
        ("a deletion", deletes(came())),
        ("the end of a poll", end),
    ] {
        let mut stage = Stage::open().await;
        assert!(!stage.timelines.alone_waits(&Which::All), "{what}");
        stage.timelines.handle_in_session(command).await;
        assert!(stage.timelines.alone_waits(&Which::All), "{what}");
        let only = |room: &str| Which::These(vec![RoomId::parse(room).unwrap()]);
        assert!(stage.timelines.alone_waits(&only(ROOM)), "{what}");
        assert!(!stage.timelines.alone_waits(&only(THERE)), "{what}");
        let out = async {
            while stage.timelines.alone_waits(&Which::All) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let out = tokio::time::timeout(Duration::from_secs(20), out).await;
        assert!(out.is_ok(), "{what} is said to wait for good");
    }
}

/// The question before a logout says that something is not sent yet, and the app knows only of what
/// it keeps the text or the files of.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_app_does_not_know_of_is_known_to_wait_until_it_is_queued() {
    for alone in [sticker(), poll(), vote()] {
        let mut stage = Stage::open().await;
        assert!(!stage.timelines.alone_waits(&Which::All));
        stage.timelines.lanes.hold_next(HELD);
        stage.timelines.handle_in_session(says("first")).await;
        assert!(
            !stage.timelines.alone_waits(&Which::All),
            "the app has its text"
        );
        stage.timelines.handle_in_session(alone).await;
        assert!(stage.timelines.alone_waits(&Which::All));
        let only = |room: &str| Which::These(vec![RoomId::parse(room).unwrap()]);
        assert!(stage.timelines.alone_waits(&only(ROOM)));
        assert!(!stage.timelines.alone_waits(&only("!elsewhere:localhost")));
        stage.timelines.lanes.empty().await;
        assert!(!stage.timelines.alone_waits(&Which::All));
    }
}
