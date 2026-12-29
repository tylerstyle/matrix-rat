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
use crate::model::{ItemRef, Message, SendState};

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

/// What a message says, a picture its name alone.
fn words(message: &Message) -> &str {
    message.body.trim_start_matches(['🖼', ' '])
}

/// What waits in the room, from top to bottom.
fn waiting(messages: &[Message]) -> Vec<&str> {
    let ours = |message: &&Message| matches!(message.item, Some(ItemRef::Transaction(_)));
    let ours = messages.iter().filter(ours);
    ours.map(words).collect()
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

/// A photo that goes out keeps its place above the text behind it. (The moment in which it is sent,
/// but still among what waits, is too short to be caught here for certain.)
#[tokio::test(flavor = "multi_thread")]
async fn a_photo_that_has_gone_out_stays_above_the_text_behind_it() {
    let mut joined = fake::joined(false, vec![]);
    joined["timeline"]["events"] = json!([said(
        ROOM,
        "$bobs:localhost",
        "@bob:localhost",
        "hello",
        None
    )]);
    let answer = |request: &fake::Request| {
        let path = request.path.as_str();
        if path.contains("/state/m.room.encryption") {
            let body = json!({ "errcode": "M_NOT_FOUND", "error": "not found" });
            return Some(fake::Reply::Status(404, body.to_string()));
        }
        if fake::asks_for_the_limit(request) {
            return Some(fake::Reply::Json(fake::UPLOADS.to_owned()));
        }
        if path.ends_with("/upload") {
            let body = json!({ "content_uri": "mxc://localhost/photo" });
            return Some(fake::Reply::Json(body.to_string()));
        }
        if !path.contains("/send/") {
            return None;
        }
        // The photo is taken; the text behind it gets no answer.
        if !request.body.contains("one.png") {
            return Some(fake::Reply::Never);
        }
        let body = json!({ "event_id": "$photo:localhost" });
        Some(fake::Reply::Json(body.to_string()))
    };
    let server =
        fake::Server::answering(json!({ "join": { ROOM: joined } }), Box::new(answer)).await;
    let client = fake_client_with_cache(&server.url).await;
    let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
    let queue = room.send_queue();
    queue.set_enabled(false);
    attach(&queue, "one.png").await;
    write(&queue, "after one").await;

    let left = LeftRooms::default();
    let (mut timelines, mut events, _watches) = live_timelines_of(client.clone(), &left);
    let open = MatrixCmd::OpenRoom {
        room_id: ROOM.to_owned(),
        generation: 1,
    };
    timelines.handle(open).await;
    let shown = timeline_where(&mut events, ROOM, 1, |shown| waiting(shown).len() == 2).await;
    assert_eq!(waiting(&shown), ["one.png", "after one"]);

    queue.set_enabled(true);
    let gone = |message: &Message| message.own && message.state == SendState::Sent;
    let shown = timeline_where(&mut events, ROOM, 1, |shown| shown.iter().any(gone)).await;
    let all: Vec<&str> = shown.iter().map(words).collect();
    assert_eq!(all, ["hello", "one.png", "after one"]);
}
