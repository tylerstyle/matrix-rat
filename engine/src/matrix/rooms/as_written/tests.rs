//! What waits in a room when it is opened, on a stand-in server that is sent nothing.

use std::time::Duration;

use matrix_sdk::attachment::AttachmentConfig;
use matrix_sdk::ruma::RoomId;
use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
use matrix_sdk::send_queue::RoomSendQueue;
use serde_json::json;

use crate::matrix::MatrixCmd;
use crate::matrix::left::LeftRooms;
use crate::matrix::rooms::tests::{
    fake_client_with_cache, live_timelines_of, said, timeline_where,
};
use crate::matrix::spaces::fake;
use crate::model::{ItemRef, Message};

const ROOM: &str = "!written:localhost";

/// Time enough for the next message to be a later one.
async fn a_moment() {
    tokio::time::sleep(Duration::from_millis(5)).await;
}

async fn write(queue: &RoomSendQueue, words: &str) {
    a_moment().await;
    let message = RoomMessageEventContent::text_plain(words);
    queue.send(message.into()).await.unwrap();
}

async fn attach(queue: &RoomSendQueue, name: &str) {
    a_moment().await;
    let (file, config) = (b"a picture".to_vec(), AttachmentConfig::new());
    let queued = queue.send_attachment(name, mime::IMAGE_PNG, file, config);
    queued.await.unwrap();
}

/// What waits in the room, from top to bottom.
fn waiting(messages: &[Message]) -> Vec<&str> {
    let ours = |message: &&Message| matches!(message.item, Some(ItemRef::Transaction(_)));
    let ours = messages.iter().filter(ours);
    ours.map(|message| message.body.as_str()).collect()
}

/// Texts and files that wait in a room that is opened stand in the order they were written in, and
/// what is written then comes last.
#[tokio::test(flavor = "multi_thread")]
async fn what_waits_in_a_room_stands_in_the_order_it_was_written_in() {
    let mut joined = fake::joined(false, vec![]);
    joined["timeline"]["events"] = json!([said(
        ROOM,
        "$bobs:localhost",
        "@bob:localhost",
        "hello",
        None
    )]);
    let server = fake::Server::start(json!({ "join": { ROOM: joined } })).await;
    let client = fake_client_with_cache(&server.url).await;
    let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
    let queue = room.send_queue();
    queue.set_enabled(false);

    write(&queue, "before").await;
    attach(&queue, "one.png").await;
    write(&queue, "after one").await;
    attach(&queue, "two.png").await;
    write(&queue, "after two").await;

    let left = LeftRooms::default();
    let (mut timelines, mut events, _watches) = live_timelines_of(client.clone(), &left);
    let open = MatrixCmd::OpenRoom {
        room_id: ROOM.to_owned(),
        generation: 1,
    };
    timelines.handle(open).await;
    let shown = timeline_where(&mut events, ROOM, 1, |shown| waiting(shown).len() == 5).await;
    let written = ["before", "one.png", "after one", "two.png", "after two"];
    assert_eq!(waiting(&shown), written);
    assert_eq!(shown[0].body, "hello", "what others wrote stays above");

    write(&queue, "now").await;
    let shown = timeline_where(&mut events, ROOM, 1, |shown| waiting(shown).len() == 6).await;
    assert_eq!(waiting(&shown)[..5], written);
    assert_eq!(waiting(&shown)[5], "now");
}
