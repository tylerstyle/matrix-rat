//! What goes to the server with a file, and what does not (the server is played by the
//! test).

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::Semaphore;

use super::*;
use crate::matrix::spaces::fake;

const ROOM: &str = "!room:localhost";
const ANN: &str = "@ann:localhost";

/// A homeserver with one room, which holds `$1` of Ann's. It takes files of up to
/// `limit` bytes as `taken` says.
async fn server(
    encrypted: bool,
    limit: u64,
    taken: impl Fn() -> fake::Reply + Send + Sync + 'static,
) -> fake::Server {
    let mut state = vec![fake::state(
        "m.room.member",
        ANN,
        json!({ "membership": "join" }),
    )];
    if encrypted {
        let how = json!({ "algorithm": "m.megolm.v1.aes-sha2" });
        state.push(fake::state("m.room.encryption", "", how));
    }
    let mut rooms = json!({ "join": {} });
    rooms["join"][ROOM] = fake::joined(false, state);
    let answer = move |request: &fake::Request| {
        let path = request.path.as_str();
        let json_of = |value: Value| Some(fake::Reply::Json(value.to_string()));
        if path.ends_with("/config") && path.contains("/media/") {
            return json_of(json!({ "m.upload.size": limit }));
        }
        if is_upload(request) {
            return Some(taken());
        }
        if path.ends_with("/event/$1") {
            return json_of(json!({
                "type": "m.room.message", "event_id": "$1", "sender": ANN, "room_id": ROOM,
                "origin_server_ts": 1,
                "content": { "msgtype": "m.text", "body": "which one?" },
            }));
        }
        if path.ends_with("/members") {
            return json_of(json!({ "chunk": [] }));
        }
        if path.contains("/rooms/") && !(request.method == "PUT" && path.contains("/send/")) {
            let body = json!({ "errcode": "M_NOT_FOUND", "error": "no such thing" });
            return Some(fake::Reply::Status(404, body.to_string()));
        }
        path.contains("/rooms/")
            .then(|| json_of(json!({ "event_id": "$sent" })))?
    };
    fake::Server::answering(rooms, Box::new(answer)).await
}

fn stored() -> fake::Reply {
    fake::Reply::Json(json!({ "content_uri": "mxc://localhost/file" }).to_string())
}

fn is_upload(request: &fake::Request) -> bool {
    // (Keys are uploaded too.)
    request.method == "POST"
        && request.path.contains("/media/")
        && request.path.ends_with("/upload")
}

async fn room_of(server: &fake::Server) -> Room {
    let client = fake::client(server).await;
    client
        .get_room(matrix_sdk::ruma::room_id!("!room:localhost"))
        .expect("the room is known")
}

/// The files that the server was given, as text.
fn uploads(server: &fake::Server) -> Vec<String> {
    let requests = server.requests().into_iter();
    requests
        .filter(is_upload)
        .map(|request| request.body)
        .collect()
}

/// What was sent to the room, by its kind.
fn sent(server: &fake::Server, kind: &str) -> Vec<Value> {
    let part = format!("/rooms/{ROOM}/send/{kind}/");
    server
        .requests()
        .into_iter()
        .filter(|request| request.method == "PUT" && request.path.contains(&part))
        .map(|request| serde_json::from_str(&request.body).unwrap())
        .collect()
}

fn file(name: &str, bytes: &[u8]) -> (FileToSend, Arc<Semaphore>) {
    let places = Arc::new(Semaphore::new(1));
    let file = FileToSend {
        name: name.to_owned(),
        bytes: bytes.to_vec(),
        signature: None,
        caption: None,
        reply_to: None,
        place: places.clone().try_acquire_owned().unwrap(),
    };
    (file, places)
}

fn why(result: Result<String>) -> String {
    match result {
        Ok(_) => panic!("it was sent"),
        Err(err) => format!("{err:#}"),
    }
}

/// What a file is, its bytes say. A picture gets its size, a small version and a
/// blurred preview, as one that the app sends.
#[tokio::test]
async fn a_picture_is_sent_as_the_app_sends_one_whatever_it_is_called() {
    let server = server(false, 1 << 24, stored).await;
    let room = room_of(&server).await;
    let (mut picture, places) = file("notes.txt", &crate::upload::tests::png(1200, 700));
    picture.signature = Some("[builder] ".into());
    picture.reply_to = Some("$1".into());
    assert_eq!(send(&room, picture).await.unwrap(), "$sent");
    assert_eq!(places.available_permits(), 1);
    assert_eq!(
        uploads(&server).len(),
        2,
        "the picture and its small version"
    );
    let sent = sent(&server, "m.room.message");
    assert_eq!(sent.len(), 1);
    let content = &sent[0];
    assert_eq!(content["msgtype"], "m.image");
    // Without a caption people see who sent it, and what it is called.
    assert_eq!(content["body"], "[builder] notes.txt");
    assert_eq!(content["filename"], "notes.txt");
    assert!(content.get("formatted_body").is_none(), "{content}");
    let info = &content["info"];
    assert_eq!(
        (&info["mimetype"], &info["w"], &info["h"]),
        (&json!("image/png"), &json!(1200), &json!(700))
    );
    assert!(info["thumbnail_url"].is_string(), "{info}");
    assert!(info["xyz.amorgan.blurhash"].is_string(), "{info}");
    assert_eq!(
        content["m.relates_to"],
        json!({ "m.in_reply_to": { "event_id": "$1" } })
    );
    assert_eq!(content["m.mentions"]["user_ids"], json!([ANN]));
}

#[tokio::test]
async fn a_text_that_is_called_a_picture_is_sent_as_a_file() {
    let server = server(false, 1 << 24, stored).await;
    let room = room_of(&server).await;
    let (mut text, _places) = file("chart.png", b"no picture at all");
    text.signature = Some("[builder] ".into());
    text.caption = Some("[builder] the **list**".into());
    send(&room, text).await.unwrap();
    // Nobody signs, and nothing is said with it.
    let (text, _places) = file("a.html", b"<script>alert(1)</script>");
    send(&room, text).await.unwrap();
    assert_eq!(
        uploads(&server),
        ["no picture at all", "<script>alert(1)</script>"]
    );
    let sent = sent(&server, "m.room.message");
    assert_eq!(sent[0]["msgtype"], "m.file");
    assert_eq!(sent[0]["info"]["mimetype"], "text/plain");
    assert_eq!(sent[0]["body"], "[builder] the **list**");
    assert_eq!(
        sent[0]["formatted_body"],
        "[builder] the <strong>list</strong>"
    );
    assert_eq!(sent[0]["filename"], "chart.png");
    assert_eq!(
        (&sent[1]["msgtype"], &sent[1]["body"]),
        (&json!("m.file"), &json!("a.html"))
    );
    assert_eq!(sent[1]["info"]["mimetype"], "text/plain");
}

/// What is wrong is found before the server gets anything of the file, where that can
/// be known.
#[tokio::test]
async fn a_file_that_cannot_be_sent_is_not_uploaded() {
    let server = self::server(false, 10, stored).await;
    let room = room_of(&server).await;
    let (mut lost, _places) = file("a.txt", b"short");
    lost.reply_to = Some("$2".into());
    let told = why(send(&room, lost).await);
    assert!(told.contains("no such message"), "{told}");
    let (large, places) = file("a.txt", b"longer than ten bytes");
    let told = why(send(&room, large).await);
    assert!(told.contains("a.txt is too large"), "{told}");
    assert_eq!(places.available_permits(), 1);
    assert!(uploads(&server).is_empty());

    // The server turns it down after all.
    let full = || {
        let body = json!({ "errcode": "M_FORBIDDEN", "error": "no space for you" });
        fake::Reply::Status(403, body.to_string())
    };
    let server = self::server(false, 100, full).await;
    let room = room_of(&server).await;
    let (small, _places) = file("a.txt", b"short");
    let told = why(send(&room, small).await);
    assert!(told.starts_with("could not send the file"), "{told}");
    assert!(sent(&server, "m.room.message").is_empty());
}

/// Given up while it is on its way to the server, a file is in no message of the room,
/// and its place is free.
#[tokio::test]
async fn a_file_that_is_given_up_leaves_nothing_in_the_room() {
    let server = server(false, 100, || fake::Reply::Never).await;
    let room = room_of(&server).await;
    let (small, places) = file("a.txt", b"short");
    let sending = tokio::spawn(async move { send(&room, small).await });
    let begun = async {
        while uploads(&server).is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), begun)
        .await
        .expect("it is uploaded");
    assert_eq!(places.available_permits(), 0);
    sending.abort();
    assert!(sending.await.unwrap_err().is_cancelled());
    assert_eq!(places.available_permits(), 1);
    assert!(sent(&server, "m.room.message").is_empty());
}

/// In an encrypted room the server gets neither the file nor what is said with it.
#[tokio::test]
async fn in_an_encrypted_room_the_server_sees_nothing_of_a_file() {
    let server = server(true, 1 << 20, stored).await;
    let room = room_of(&server).await;
    let secret = "the needle in the haystack";
    let (mut text, _places) = file("needle.txt", secret.as_bytes());
    text.caption = Some("a needle".into());
    send(&room, text).await.unwrap();
    assert_eq!(uploads(&server).len(), 1);
    assert_eq!(sent(&server, "m.room.encrypted").len(), 1);
    assert!(sent(&server, "m.room.message").is_empty());
    for request in server.requests() {
        assert!(!request.body.contains("needle"), "{}", request.path);
        assert!(!request.query.contains("needle"), "{}", request.path);
    }
}
