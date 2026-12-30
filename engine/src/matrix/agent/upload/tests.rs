//! What goes to the server with a file, and what does not (the server is played by the
//! test), and one test against a real homeserver.

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::Semaphore;

use super::*;
use crate::matrix::spaces::fake;

/// Through a door that is open.
async fn send(room: &Room, file: FileToSend, metadata: Metadata) -> Result<String> {
    super::send(&Door::default(), room, file, metadata).await
}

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
        key: None,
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
    assert_eq!(send(&room, picture, Metadata::Keep).await.unwrap(), "$sent");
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
    send(&room, text, Metadata::Keep).await.unwrap();
    // Nobody signs, and nothing is said with it.
    let (text, _places) = file("a.html", b"<script>alert(1)</script>");
    send(&room, text, Metadata::Keep).await.unwrap();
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
    let told = why(send(&room, lost, Metadata::Keep).await);
    assert!(told.contains("no such message"), "{told}");
    let (large, places) = file("a.txt", b"longer than ten bytes");
    let told = why(send(&room, large, Metadata::Keep).await);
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
    let told = why(send(&room, small, Metadata::Keep).await);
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
    let sending = tokio::spawn(async move { send(&room, small, Metadata::Keep).await });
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
    send(&room, text, Metadata::Keep).await.unwrap();
    assert_eq!(uploads(&server).len(), 1);
    assert_eq!(sent(&server, "m.room.encrypted").len(), 1);
    assert!(sent(&server, "m.room.message").is_empty());
    for request in server.requests() {
        assert!(!request.body.contains("needle"), "{}", request.path);
        assert!(!request.query.contains("needle"), "{}", request.path);
    }
}

/// With the setting on an agent's picture goes without its metadata, and what the event
/// says of it is of what went; with it off it goes as it is.
#[tokio::test]
async fn a_picture_of_an_agent_goes_without_its_metadata() {
    use crate::picture_metadata::tests::{full, tells};

    let photo = full(image::ImageFormat::Jpeg, 6);
    let clean = crate::picture_metadata::clean("a", None, photo.clone()).unwrap();
    for (metadata, expected) in [(Metadata::Remove, &clean), (Metadata::Keep, &photo)] {
        let server = server(false, 1 << 24, stored).await;
        let room = room_of(&server).await;
        let (picture, _places) = file("notes.txt", &photo);
        send(&room, picture, metadata).await.unwrap();
        let taken = uploads(&server);
        // (The fake server keeps what it is given as text.)
        assert_eq!(taken, [String::from_utf8_lossy(expected)]);
        assert_eq!(tells(taken[0].as_bytes()), metadata == Metadata::Keep);
        let sent = sent(&server, "m.room.message");
        assert_eq!(sent[0]["msgtype"], "m.image");
        assert_eq!(sent[0]["info"]["mimetype"], "image/jpeg");
        assert_eq!(sent[0]["info"]["size"], expected.len());
    }
}

/// One that cannot be cleaned does not go, not as a plain file either: nothing is
/// uploaded, and the agent hears what it can send, not how the user turns the setting off.
#[tokio::test]
async fn a_picture_of_an_agent_that_cannot_be_cleaned_is_not_uploaded() {
    let server = server(false, 1 << 24, stored).await;
    let room = room_of(&server).await;
    for (name, _, bytes) in crate::upload::tests::uncleanable() {
        // What a file is given as an agent cannot say: its bytes and its name do.
        if name == "by its type" {
            continue;
        }
        let (picture, places) = file(name, &bytes);
        let told = why(send(&room, picture, Metadata::Remove).await);
        assert_eq!(
            told,
            format!(
                "{name} was not sent: the user has pictures sent only without their metadata, \
                 and it could not be removed from this one. A JPEG, PNG, WebP, GIF or BMP \
                 picture that is not damaged can be sent"
            )
        );
        assert_eq!(places.available_permits(), 1);
    }
    let (picture, _places) = file(&"x".repeat(500), &crate::picture_metadata::tests::heic());
    let told = why(send(&room, picture, Metadata::Remove).await);
    // It is cut there.
    assert!(told.chars().count() <= 300, "{told}");
    assert!(uploads(&server).is_empty());
    assert!(sent(&server, "m.room.message").is_empty());
}

// ----- against a real homeserver -----------------------------------------------------------

/// An agent sends a picture and a text file to an encrypted room, and the person whom
/// its account has verified reads and downloads them: the same bytes. A file outside
/// the agent's folder is not sent.
///
/// `cargo test matrix::agent -- --ignored --test-threads=1`; makes its own accounts (see
/// `testing::new_account`).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_verified_user_reads_the_files_that_an_agent_sends() {
    use matrix_sdk::media::{MediaFormat, MediaRequestParameters};
    use matrix_sdk::ruma::UserId;
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::InitialStateEvent;
    use matrix_sdk::ruma::events::room::MediaSource;
    use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    use crate::agent::client::send_folders_arg;
    use crate::agent::mcp::{Config, Server};
    use crate::agent::proto::Trust;
    use crate::agent::serve::{Limits, Served};
    use crate::matrix::testing::{
        accept_invitations, first_device, new_account, plain_login, worker_paths,
    };
    use crate::matrix::verify::on_a_server::verify_each_other;
    use crate::matrix::{MatrixCmd, SecretStoreMode};

    // The account that `serve` runs as, and the person, who verify each other.
    let (name, password) = new_account("ratsender").await;
    let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
    let (account, mut events) = first_device(&root, &name, &password).await;
    let (person_name, person_password) = new_account("ratsenderuser").await;
    let (person, person_sync) = plain_login(&person_name, &person_password).await;
    let person_id = person.user_id().unwrap().to_owned();
    let account_id = UserId::parse(format!("@{name}:{}", person_id.server_name())).unwrap();
    verify_each_other(&account, &mut events, &account_id, &person).await;

    let mut create = CreateRoom::new();
    create.name = Some("agent files test".to_owned());
    create.invite = vec![account_id.clone()];
    create.initial_state = vec![
        InitialStateEvent::with_empty_state_key(
            RoomEncryptionEventContent::with_recommended_defaults(),
        )
        .to_raw_any(),
    ];
    let room = person.create_room(create).await.expect("room");
    let room_id = room.room_id().to_string();
    accept_invitations(&account, &mut events, &[room_id.clone()].into()).await;
    account.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    drop(account);

    let paths = worker_paths(&root, "a");
    let served = match Served::start(&paths, SecretStoreMode::Auto, Limits::default()).await {
        Ok(served) => served,
        Err(err) => panic!("serve did not start on the saved session: {err:?}"),
    };
    let folder = root.join("out");
    std::fs::create_dir(&folder).unwrap();
    let picture = crate::upload::tests::png(1200, 700);
    let text = "a list\nof things, ü\n".as_bytes().to_vec();
    std::fs::write(folder.join("chart.png"), &picture).unwrap();
    std::fs::write(folder.join("list.txt"), &text).unwrap();
    std::fs::write(root.join("private.txt"), b"private").unwrap();
    let server = Arc::new(Server::new(Config {
        socket: paths.agent_socket(),
        profile: "a".into(),
        room: room_id.clone(),
        name: "builder".into(),
        from: vec![person_id.to_string()],
        trust: Trust::Verified,
        media: None,
        send: send_folders_arg(std::slice::from_ref(&folder)).unwrap(),
    }));
    let (mut input, server_input) = tokio::io::duplex(64 * 1024);
    let (server_output, output) = tokio::io::duplex(1024 * 1024);
    let mut output = BufReader::new(output).lines();
    let running = tokio::spawn(server.run(server_input, server_output));
    let mut send = async |arguments: Value| -> std::result::Result<String, String> {
        let request = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "send_media", "arguments": arguments },
        });
        let line = format!("{request}\n");
        input.write_all(line.as_bytes()).await.unwrap();
        let answer = tokio::time::timeout(Duration::from_secs(150), output.next_line())
            .await
            .expect("an answer in time")
            .unwrap()
            .expect("the server goes on");
        let answer: Value = serde_json::from_str(&answer).unwrap();
        let result = &answer["result"];
        let text = result["content"][0]["text"].as_str().unwrap().to_owned();
        if result["isError"] == json!(true) {
            return Err(text);
        }
        let payload: Value = serde_json::from_str(&text).unwrap();
        Ok(payload["event_id"].as_str().unwrap().to_owned())
    };

    // What the person sees of an event of the room, once it can be read.
    let seen = async |id: &str| -> Value {
        let id = matrix_sdk::ruma::EventId::parse(id).unwrap();
        let readable = async {
            loop {
                if let Ok(event) = room.event(&id, None).await
                    && event.encryption_info().is_some()
                {
                    let event: Value = serde_json::from_str(event.raw().json().get()).unwrap();
                    return event["content"].clone();
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(60), readable)
            .await
            .expect("the person can read it")
    };
    let downloaded = async |content: &Value| -> Vec<u8> {
        assert!(content.get("url").is_none(), "not encrypted: {content}");
        let file = serde_json::from_value(content["file"].clone()).expect("an encrypted file");
        let request = MediaRequestParameters {
            source: MediaSource::Encrypted(Box::new(file)),
            format: MediaFormat::File,
        };
        let media = person.media();
        media.get_media_content(&request, false).await.unwrap()
    };

    let id = send(json!({ "path": "chart.png" })).await.unwrap();
    let content = seen(&id).await;
    assert_eq!(content["msgtype"], "m.image");
    assert_eq!(content["body"], "[builder] chart.png");
    assert_eq!(
        (&content["info"]["w"], &content["info"]["h"]),
        (&json!(1200), &json!(700))
    );
    assert!(content["info"]["thumbnail_file"].is_object(), "{content}");
    assert_eq!(downloaded(&content).await, picture);

    let arguments = json!({ "path": folder.canonicalize().unwrap().join("list.txt"),
                            "caption": "the **list**", "reply_to": id });
    let content = seen(&send(arguments).await.unwrap()).await;
    assert_eq!(content["msgtype"], "m.file");
    assert_eq!(content["filename"], "list.txt");
    assert_eq!(content["body"], "[builder] the **list**");
    assert_eq!(downloaded(&content).await, text);

    for path in ["../private.txt", "none.txt"] {
        let refused = send(json!({ "path": path })).await;
        assert!(refused.is_err(), "{refused:?}");
    }

    drop(input);
    let _ = tokio::time::timeout(Duration::from_secs(10), running).await;
    served.stop().await;
    person_sync.abort();
    let _ = room.leave().await;
    let _ = person.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
}
