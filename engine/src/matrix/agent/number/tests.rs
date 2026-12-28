//! That a message whose answer never came goes out again with the same number (the server
//! is played by the test), and that a real one then has it once.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use matrix_sdk::Room;
use matrix_sdk::ruma::{EventId, UserId, room_id};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use super::super::tests::{agent_of, next};
use super::super::{AgentCmd, AgentEvent, FileToSend};
use super::*;
use crate::matrix::left::LeftRooms;
use crate::matrix::spaces::fake;

pub(in crate::matrix::agent) const ROOM: &str = "!room:localhost";

fn key(key: &str) -> RetryKey {
    RetryKey::parse("key", key).unwrap()
}

#[test]
fn a_key_makes_the_same_number_in_its_room_and_another_one_everywhere_else() {
    let (here, there) = (room_id!("!a:localhost"), room_id!("!b:localhost"));
    let number = of(here, Some(&key("launch-codes")));
    assert_eq!(of(here, Some(&key("launch-codes"))), number);
    assert_ne!(of(here, Some(&key("launch-code"))), number);
    assert_ne!(of(there, Some(&key("launch-codes"))), number);
    // It can stand in an address, is none of the SDK's, and says nothing of the key.
    let digest = number.as_str().strip_prefix("matrix-rat-retry-").unwrap();
    assert_eq!(digest.len(), 64);
    assert!(digest.bytes().all(|c| c.is_ascii_hexdigit()), "{number}");
    // It is the same in every version: a client may try again after an update.
    assert_eq!(
        of(here, Some(&key("1"))).as_str(),
        "matrix-rat-retry-46da363a13bb77a8e3dc97b4d7b4a546e942155399a8c4348e7d91bf90dfeac7"
    );
    // Without a key no two are the same.
    let own = of(here, None);
    assert!(!own.as_str().starts_with(OURS), "{own}");
    assert_ne!(of(here, None), own);
}

/// A homeserver as [`playing`] has it. The answer to the first message that is sent never comes.
async fn forgetful() -> fake::Server {
    let cut = AtomicBool::new(false);
    playing(move |request| {
        let sends = request.method == "PUT" && request.path.contains("/send/");
        (sends && !cut.swap(true, Ordering::SeqCst)).then_some(fake::Reply::Cut)
    })
    .await
}

/// A homeserver with one room, which is not encrypted and holds `$1` of the account's own. `first`
/// sees each request before it, and may answer in its place.
pub(in crate::matrix::agent) async fn playing(
    first: impl Fn(&fake::Request) -> Option<fake::Reply> + Send + Sync + 'static,
) -> fake::Server {
    let mut rooms = json!({ "join": {} });
    rooms["join"][ROOM] = fake::joined(false, Vec::new());
    let answer = move |request: &fake::Request| {
        if let Some(answer) = first(request) {
            return Some(answer);
        }
        let path = request.path.as_str();
        let answer = if path.ends_with("/config") && path.contains("/media/") {
            json!({ "m.upload.size": 1 << 20 })
        } else if path.contains("/media/") && path.ends_with("/upload") {
            json!({ "content_uri": "mxc://localhost/file" })
        } else if path.ends_with("/event/$1") {
            json!({
                "type": "m.room.message", "event_id": "$1", "sender": fake::ME,
                "room_id": ROOM, "origin_server_ts": 1,
                "content": { "msgtype": "m.text", "body": "[a] one" },
            })
        } else if path.contains("/relations/") || path.ends_with("/members") {
            json!({ "chunk": [] })
        } else if request.method == "PUT" && path.contains("/send/") {
            json!({ "event_id": "$sent" })
        } else if path.contains("/rooms/") {
            // The room is not encrypted, for one.
            let none = json!({ "errcode": "M_NOT_FOUND", "error": "no such thing" });
            return Some(fake::Reply::Status(404, none.to_string()));
        } else {
            return None;
        };
        Some(fake::Reply::Json(answer.to_string()))
    };
    fake::Server::answering(rooms, Box::new(answer)).await
}

/// What a client can send, as the request number `request`.
pub(in crate::matrix::agent) type Sending = fn(u64, Option<RetryKey>) -> AgentCmd;

pub(in crate::matrix::agent) const SENDINGS: [(&str, Sending); 4] = [
    ("send", |request, key| AgentCmd::Send {
        request,
        room_id: ROOM.into(),
        text: "[a] hello".into(),
        key,
    }),
    ("reply", |request, key| AgentCmd::Reply {
        request,
        room_id: ROOM.into(),
        event_id: "$1".into(),
        text: "[a] hello".into(),
        key,
    }),
    ("edit", |request, key| AgentCmd::Edit {
        request,
        room_id: ROOM.into(),
        event_id: "$1".into(),
        signature: "[a] ".into(),
        text: "[a] hello".into(),
        key,
    }),
    ("upload", |request, key| AgentCmd::Upload {
        request,
        room_id: ROOM.into(),
        file: Box::new(FileToSend {
            name: "a.txt".into(),
            bytes: b"hello".to_vec(),
            signature: Some("[a] ".into()),
            caption: None,
            reply_to: None,
            key,
            place: Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap(),
        }),
    }),
];

/// Sends the same twice, the first time in vain: the addresses that it went to.
async fn sent_twice(sending: Sending, key: Option<&RetryKey>) -> [String; 2] {
    let server = forgetful().await;
    let client = fake::impatient_client(&server, Duration::from_secs(10)).await;
    let (mut agent, mut events) = agent_of(client, &LeftRooms::default());
    let mut results = Vec::new();
    for request in [1, 2] {
        agent.handle(sending(request, key.cloned()));
        match next(&mut events).await {
            AgentEvent::Sent {
                request: answered,
                result,
            } => {
                assert_eq!(answered, request);
                results.push(result);
            }
            other => panic!("not what became of it: {other:?}"),
        }
    }
    assert!(results[0].is_err(), "{results:?}");
    assert_eq!(results[1].as_deref(), Ok("$sent"));
    if let Some(key) = key {
        for request in server.requests() {
            let told = format!("{}?{} {}", request.path, request.query, request.body);
            assert!(!told.contains(key.as_str()), "the server reads the key");
        }
    }
    let sent = server.requests().into_iter();
    let sent = sent.filter(|request| request.method == "PUT" && request.path.contains("/send/"));
    let paths: Vec<String> = sent.map(|request| request.path).collect();
    paths.try_into().expect("two messages")
}

#[tokio::test]
async fn what_comes_again_with_its_key_goes_out_with_the_same_number() {
    let key = key("launch-codes");
    let number = of(room_id!("!room:localhost"), Some(&key));
    for (what, sending) in SENDINGS {
        let [first, second] = sent_twice(sending, Some(&key)).await;
        assert_eq!(first, second, "{what}");
        assert!(first.ends_with(&format!("/{number}")), "{what}: {first}");
    }
}

#[tokio::test]
async fn what_comes_again_without_a_key_is_another_message() {
    for (what, sending) in SENDINGS {
        let [first, second] = sent_twice(sending, None).await;
        assert_ne!(first, second, "{what}");
        assert!(!first.contains(OURS) && !second.contains(OURS), "{what}");
    }
}

/// How many messages of `sender` the room holds, each edit counted.
async fn count(room: &Room, sender: &UserId) -> usize {
    let mut options = matrix_sdk::room::MessagesOptions::backward();
    options.limit = 100u32.into();
    let page = room.messages(options).await.expect("the room's messages");
    let events = page.chunk.iter().filter(|event| {
        let kind = event.raw().get_field::<String>("type").ok().flatten();
        let from = event.raw().get_field::<String>("sender").ok().flatten();
        // (One that could be decrypted has the type of what was in it.)
        matches!(kind.as_deref(), Some("m.room.message" | "m.room.encrypted"))
            && from.as_deref() == Some(sender.as_str())
    });
    events.count()
}

/// Where the file of the message `id` lies, as soon as the message can be read.
async fn address(room: &Room, id: &str) -> String {
    let id = EventId::parse(id).unwrap();
    let readable = async {
        loop {
            if let Ok(event) = room.event(&id, None).await {
                let event: Value = serde_json::from_str(event.raw().json().get()).unwrap();
                let content = &event["content"];
                let url = content["url"].as_str().or(content["file"]["url"].as_str());
                if let Some(url) = url {
                    return url.to_owned();
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(60), readable)
        .await
        .expect("the person can read it")
}

/// Two servers go about it in two ways: this runs against each of them. A person looks
/// into the room and counts.
#[tokio::test]
#[ignore = "needs a local homeserver"]
async fn a_server_has_what_came_twice_with_one_key_once() {
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::InitialStateEvent;
    use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;

    use crate::agent::client::{Conn, With, give};
    use crate::agent::serve::{Limits, Served};
    use crate::agent::take::Taken;
    use crate::matrix::verify::tests::{
        accept_invitations, first_device, new_account, plain_login, worker_paths,
    };
    use crate::matrix::{MatrixCmd, SecretStoreMode};

    let (name, password) = new_account("ratretry").await;
    let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
    let (account, mut events) = first_device(&root, &name, &password).await;
    let (person_name, person_password) = new_account("ratretryuser").await;
    let (person, person_sync) = plain_login(&person_name, &person_password).await;
    let server_name = person.user_id().unwrap().server_name().to_owned();
    let account_id = UserId::parse(format!("@{name}:{server_name}")).unwrap();
    let mut rooms = Vec::new();
    for encrypted in [true, false] {
        let mut create = CreateRoom::new();
        create.name = Some("retry key test".to_owned());
        create.invite = vec![account_id.clone()];
        if encrypted {
            let how = RoomEncryptionEventContent::with_recommended_defaults();
            create.initial_state = vec![InitialStateEvent::with_empty_state_key(how).to_raw_any()];
        }
        rooms.push(person.create_room(create).await.expect("room"));
    }
    let ids = rooms.iter().map(|room| room.room_id().to_string());
    accept_invitations(&account, &mut events, &ids.collect()).await;
    account.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    drop(account);

    let paths = worker_paths(&root, "a");
    let start = async || match Served::start(&paths, SecretStoreMode::Auto, Limits::default()).await
    {
        Ok(served) => served,
        Err(err) => panic!("serve did not start on the saved session: {err:?}"),
    };
    let socket = paths.agent_socket();
    let socket: &Path = &socket;
    let open = async || Conn::open(socket).await.unwrap();
    let hello = "[a] hello";
    let list = || Taken {
        name: "list.txt".into(),
        bytes: b"a list\nof things\n".to_vec(),
    };

    let served = start().await;
    let mut firsts = Vec::new();
    for room in &rooms {
        let id = room.room_id().as_str();
        let sent = async |text: &str, key: Option<&RetryKey>| {
            open().await.send(id, text, key).await.unwrap()
        };
        assert_eq!(count(room, &account_id).await, 0);
        // The same key in both rooms: each has its message.
        let first = sent(hello, Some(&key("text"))).await;
        assert_eq!(sent(hello, Some(&key("text"))).await, first);
        assert_eq!(count(room, &account_id).await, 1);
        // Another key, and none at all.
        assert_ne!(sent(hello, Some(&key("text-2"))).await, first);
        assert_ne!(sent(hello, None).await, sent(hello, None).await);
        assert_eq!(count(room, &account_id).await, 4);

        let answer = key("answer");
        let reply = async || {
            let mut conn = open().await;
            conn.reply(id, &first, hello, Some(&answer)).await.unwrap()
        };
        assert_eq!(reply().await, reply().await);
        assert_eq!(count(room, &account_id).await, 5);

        // (An edit is answered with the id of the room, not of an event.)
        for _ in 0..2 {
            let mut conn = open().await;
            conn.edit(id, &first, "[a] ", "[a] changed", Some(&key("edit")))
                .await
                .unwrap();
        }
        assert_eq!(count(room, &account_id).await, 6);

        let file = key("file");
        let with = With {
            signature: Some("[a] "),
            key: Some(&file),
            ..With::default()
        };
        let (_, one) = give(socket, id, with, list()).await.unwrap();
        let uploaded = address(room, &one).await;
        let (_, two) = give(socket, id, with, list()).await.unwrap();
        assert_eq!(one, two);
        // It was uploaded again, and the message names the first upload.
        assert_eq!(address(room, &one).await, uploaded);
        assert_eq!(count(room, &account_id).await, 7);

        // The second try comes while the first is still on its way.
        let both = key("both");
        let (one, two) = tokio::join!(sent(hello, Some(&both)), sent(hello, Some(&both)));
        assert_eq!(one, two, "two at once");
        assert_eq!(count(room, &account_id).await, 8);
        firsts.push(first);
    }
    assert_ne!(firsts[0], firsts[1]);
    served.stop().await;

    // `serve` was started again between the two tries. It knows nothing of the first any
    // more, so nobody notices either that a key comes with another text: that one is lost.
    let known = key("text");
    for text in [hello, "[a] something else"] {
        let served = start().await;
        for (room, first) in rooms.iter().zip(&firsts) {
            let mut conn = open().await;
            let again = conn.send(room.room_id().as_str(), text, Some(&known));
            assert_eq!(&again.await.unwrap(), first);
            assert_eq!(count(room, &account_id).await, 8);
        }
        served.stop().await;
    }

    person_sync.abort();
    for room in &rooms {
        let _ = room.leave().await;
    }
    let _ = person.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(&root);
}
