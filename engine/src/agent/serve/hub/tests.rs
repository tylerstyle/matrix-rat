use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Semaphore, oneshot, watch};

use super::Hub;
use crate::agent::client::{Conn, With, give};
use crate::agent::proto::{Code, Msg, Refusal, Request};
use crate::agent::retry::RetryKey;
use crate::agent::serve::handle::HubRequest;
use crate::agent::serve::tests::{Raw, refusal};
use crate::agent::serve::{End, Limits, StartError};
use crate::agent::take::Taken;
use crate::agent::testing::{
    ANN, BOT, EVE, Fake, OTHER_ROOM, ROOM, ROOM_NAME, World, message, own, quick, room,
};
use crate::matrix::{
    AgentCmd, AgentEvent, FileToSend, HeldFile, MatrixEvent, MatrixHandle, RoomCategory,
};

mod requests;

#[tokio::test]
async fn without_the_rooms_a_request_is_refused_after_a_while() {
    let limits = Limits {
        ready: Duration::from_millis(100),
        ..quick()
    };
    let mut fake = Fake::start("notready", limits).await;
    let mut conn = Conn::open(&fake.socket).await.unwrap();
    assert_eq!(
        refusal(conn.send(ROOM, "hello", None).await).code,
        Code::NotReady
    );
    assert!(fake.asked_nothing());
    // Once they are there, the same connection is served.
    fake.tell(MatrixEvent::Rooms(vec![room(ROOM, ROOM_NAME)]));
    assert_eq!(conn.rooms().await.unwrap().len(), 1);
    fake.stop().await;
}

#[tokio::test]
async fn read_hands_out_the_messages_as_the_worker_tells_them() {
    let mut fake = Fake::ready("read", quick()).await;
    let mut conn = Conn::open(&fake.socket).await.unwrap();
    let messages = vec![
        message("$1", ANN, "one"),
        own("$2", "two"),
        Msg {
            kind: "undecryptable".into(),
            ..message("$3", EVE, "Unable to decrypt")
        },
        Msg {
            kind: "redacted".into(),
            ..message("$4", ANN, "Message deleted")
        },
    ];
    let (read, ()) = tokio::join!(conn.read(ROOM_NAME, 7), async {
        match fake.asked().await {
            AgentCmd::Read {
                request,
                room_id,
                limit,
            } => {
                assert_eq!((room_id.as_str(), limit), (ROOM, 7));
                fake.tell(MatrixEvent::Agent(AgentEvent::Read {
                    request,
                    result: Ok(messages.clone().into()),
                }));
            }
            other => panic!("not a read: {other:?}"),
        }
    });
    let (room_id, got) = read.unwrap();
    assert_eq!(room_id, ROOM);
    assert_eq!(got, messages);
    assert_eq!(got[1].sender, BOT);

    let (read, ()) = tokio::join!(conn.read(ROOM, 1), async {
        match fake.asked().await {
            AgentCmd::Read { request, .. } => {
                fake.tell(MatrixEvent::Agent(AgentEvent::Read {
                    request,
                    result: Err("could not open the room's messages".into()),
                }));
            }
            other => panic!("not a read: {other:?}"),
        }
    });
    assert_eq!(refusal(read).code, Code::Failed);
    // More than a read may ask for is refused before the worker hears of it.
    assert_eq!(refusal(conn.read(ROOM, 500).await).code, Code::BadRequest);
    assert_eq!(refusal(conn.read("Nowhere", 5).await).code, Code::NotFound);
    assert!(fake.asked_nothing());
    fake.stop().await;
}

/// An answer to a message, a page of older ones, an edit and a reaction: each reaches
/// the worker as it was asked for, and what the worker says comes back.
#[tokio::test]
async fn what_names_a_message_reaches_the_worker_as_it_was_asked() {
    let history = vec![
        message("$1", ANN, "one"),
        own("$2", "[builder] two"),
        message("$3", ANN, "three"),
    ];
    let world = World::start("named", history).await;
    let mut conn = Conn::open(&world.socket()).await.unwrap();

    // Cleaned like the text of a send.
    let answer = conn
        .reply(ROOM_NAME, "$1", "yes\u{1b}[1m", None)
        .await
        .unwrap();
    assert_eq!(world.replies(), [("$1".to_owned(), "yes[1m".to_owned())]);
    let (room_id, read) = conn.read(ROOM, 1).await.unwrap();
    assert_eq!(room_id, ROOM);
    assert_eq!(read[0].event_id, answer);
    assert_eq!(read[0].reply_to.as_deref(), Some("$1"));
    // Nothing went out as a plain message instead.
    assert!(world.sent().is_empty());

    let (room_id, page) = conn.page(ROOM_NAME, "$3", 1).await.unwrap();
    assert_eq!(room_id, ROOM);
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0].event_id, "$2");
    assert!(!page.start && page.next.is_none(), "{page:?}");
    let (_, page) = conn.page(ROOM, "$3", 100).await.unwrap();
    assert_eq!(page.messages.len(), 2);
    assert!(page.start && page.next.is_none(), "{page:?}");
    // One that holds no message though the room goes on says from where.
    world.quiet_before("$2", 1);
    let (_, page) = conn.page(ROOM, "$2", 100).await.unwrap();
    assert!(page.messages.is_empty() && !page.start, "{page:?}");
    let next = page.next.expect("it goes on");
    let (_, page) = conn.page(ROOM, &next, 100).await.unwrap();
    assert_eq!(page.messages.len(), 1);
    assert!(page.start, "{page:?}");

    let room_id = conn
        .edit(ROOM_NAME, "$2", "[builder] ", "[builder] 2", None)
        .await
        .unwrap();
    assert_eq!(room_id, ROOM);
    assert_eq!(
        world.edits(),
        [("$2".into(), "[builder] ".into(), "[builder] 2".into())]
    );

    // The same reaction again changes nothing, and says so.
    for already in [false, true] {
        let reacted = conn.react(ROOM_NAME, "$1", "\u{1f44d}").await.unwrap();
        assert_eq!(reacted, (ROOM.to_owned(), already));
    }
    assert_eq!(world.reactions(), [("$1".into(), "\u{1f44d}".into())]);

    // A message that is not in the room, and one of another room.
    assert_eq!(
        refusal(conn.reply(ROOM, "$none", "x", None).await).code,
        Code::Failed
    );
    assert_eq!(
        refusal(conn.page(ROOM, "$none", 5).await).code,
        Code::Failed
    );
    assert_eq!(
        refusal(conn.react(OTHER_ROOM, "$1", "ok").await).code,
        Code::Failed
    );
    assert_eq!(
        refusal(conn.edit("Nowhere", "$2", "[a] ", "[a] x", None).await).code,
        Code::NotFound
    );
    assert_eq!(world.reactions().len(), 1);
    assert!(world.odd().is_empty());
    world.stop().await;
}

/// What a client may repeat reaches the worker each time, with the key: the homeserver
/// tells whether it has it already. With another message the same key is refused, because
/// the homeserver would take that one for the first.
#[tokio::test]
async fn a_key_goes_with_its_message_and_with_no_other() {
    let history = vec![own("$1", "[a] one"), own("$2", "[a] two")];
    let world = World::start("once", history).await;
    let socket = world.socket();
    let key = |key: &str| RetryKey::parse("key", key).unwrap();
    let (k1, k2, k3, k4) = (key("k1"), key("k2"), key("k3"), key("k4"));
    let open = async || Conn::open(&socket).await.unwrap();
    let file = |bytes: &[u8]| Taken {
        name: "a.txt".into(),
        bytes: bytes.to_vec(),
    };
    let with = With {
        key: Some(&k4),
        ..With::default()
    };
    // (By name and by id it is one room.)
    for room in [ROOM_NAME, ROOM] {
        let mut conn = open().await;
        conn.send(room, "x", Some(&k1)).await.unwrap();
        conn.reply(room, "$1", "x", Some(&k2)).await.unwrap();
        conn.edit(room, "$1", "[a] ", "[a] x", Some(&k3))
            .await
            .unwrap();
        give(&socket, room, with, file(b"abc")).await.unwrap();
    }
    let keys = ["k1", "k2", "k3", "k4"].map(|key| Some(key.to_owned()));
    assert_eq!(world.keys(), [&keys[..], &keys[..]].concat());

    let mut conn = open().await;
    let mut refused = vec![
        conn.send(ROOM, "y", Some(&k1)).await.map(drop),
        conn.send(ROOM, "x", Some(&k2)).await.map(drop),
        conn.reply(ROOM, "$1", "y", Some(&k2)).await.map(drop),
        conn.reply(ROOM, "$2", "x", Some(&k2)).await.map(drop),
        conn.edit(ROOM, "$1", "[a] ", "[a] y", Some(&k3))
            .await
            .map(drop),
        conn.edit(ROOM, "$2", "[a] ", "[a] x", Some(&k3))
            .await
            .map(drop),
        conn.send(ROOM, "x", Some(&k4)).await.map(drop),
    ];
    let captioned = With {
        caption: Some("this"),
        ..with
    };
    let answering = With {
        reply_to: Some("$1"),
        ..with
    };
    for (with, bytes) in [(with, b"abd"), (captioned, b"abc"), (answering, b"abc")] {
        refused.push(give(&socket, ROOM, with, file(bytes)).await.map(drop));
    }
    let renamed = Taken {
        name: "b.txt".into(),
        bytes: b"abc".to_vec(),
    };
    refused.push(give(&socket, ROOM, with, renamed).await.map(drop));
    for (n, refused) in refused.into_iter().enumerate() {
        let refusal = refusal(refused);
        assert_eq!(refusal.code, Code::BadRequest, "{n}");
        assert!(refusal.message.contains("nothing was sent"), "{refusal:?}");
    }
    assert_eq!(world.keys().len(), 8);
    // The connection goes on, and without a key all is as ever.
    conn.send(ROOM, "x", None).await.unwrap();
    conn.send(ROOM, "x", None).await.unwrap();
    assert_eq!(world.keys()[8..], [None, None]);
    assert!(world.odd().is_empty());
    world.stop().await;
}

/// What is compared is what goes out: a character that is taken out of every text on its
/// way makes no other message, whichever of the four it is.
#[tokio::test]
async fn a_key_is_good_for_all_that_goes_out_the_same() {
    let world = World::start("once-clean", vec![own("$1", "[a] one")]).await;
    let socket = world.socket();
    let key = |key: &str| RetryKey::parse("key", key).unwrap();
    let (k1, k2, k3, k4) = (key("k1"), key("k2"), key("k3"), key("k4"));
    let mut conn = Conn::open(&socket).await.unwrap();
    for text in ["[a] x", "[a] x\u{202e}", "[a] \u{1b}x"] {
        let sent = conn.send(ROOM, text, Some(&k1)).await;
        assert!(sent.is_ok(), "send {text:?}: {sent:?}");
        let sent = conn.reply(ROOM, "$1", text, Some(&k2)).await;
        assert!(sent.is_ok(), "reply {text:?}: {sent:?}");
        let sent = conn.edit(ROOM, "$1", "[a] ", text, Some(&k3)).await;
        assert!(sent.is_ok(), "edit {text:?}: {sent:?}");
        let with = With {
            caption: Some(text),
            key: Some(&k4),
            ..With::default()
        };
        let file = Taken {
            name: "a.txt".into(),
            bytes: b"abc".to_vec(),
        };
        let sent = give(&socket, ROOM, with, file).await;
        assert!(sent.is_ok(), "upload {text:?}: {sent:?}");
    }
    assert_eq!(world.sent(), ["[a] x"; 3]);
    assert_eq!(world.keys().len(), 12);
    world.stop().await;
}

/// `serve` looks at the signature itself, whoever asks: no edit reaches the worker
/// that names less than a whole one, or whose text is not signed the same.
#[tokio::test]
async fn an_edit_that_is_not_signed_never_reaches_the_worker() {
    let world = World::start("unsigned", vec![own("$1", "[builder] one")]).await;
    let mut conn = Conn::open(&world.socket()).await.unwrap();
    for (signature, text) in [
        ("", "[builder] x"),
        ("[", "[builder] x"),
        ("[builder] ", "x"),
        ("[builder] ", "[other] x"),
        ("[builder] ", "[builder] "),
    ] {
        let refused = refusal(conn.edit(ROOM, "$1", signature, text, None).await);
        assert_eq!(refused.code, Code::BadRequest, "{signature:?} {text:?}");
    }
    for key in ["", "two words", "\u{1b}"] {
        let refused = refusal(conn.react(ROOM, "$1", key).await);
        assert_eq!(refused.code, Code::BadRequest, "{key:?}");
    }
    assert!(world.edits().is_empty() && world.reactions().is_empty());
    assert!(world.rooms_asked().is_empty());
    world.stop().await;
}

/// A session that starts again knows nothing of the requests of the one before: who
/// waits is told so at once.
#[tokio::test]
async fn a_session_that_starts_again_ends_what_was_asked_of_the_one_before() {
    let mut fake = Fake::ready("restart", quick()).await;
    let socket = fake.socket.clone();
    let ask = |request: Request| {
        let socket = socket.clone();
        tokio::spawn(async move {
            let mut raw = Raw::open(&socket).await;
            raw.say(&request.line()).await;
            raw.refused().await
        })
    };
    let (room, event_id) = (ROOM.to_owned(), "$e".to_owned());
    let asked = [
        ask(Request::Edit {
            room: room.clone(),
            event_id: event_id.clone(),
            signature: "[a] ".into(),
            text: "[a] x".into(),
            key: None,
        }),
        ask(Request::React {
            room: room.clone(),
            event_id: event_id.clone(),
            key: "ok".into(),
        }),
        ask(Request::Download { room, event_id }),
    ];
    for _ in 0..asked.len() {
        fake.asked().await;
    }
    fake.tell(MatrixEvent::LoggedIn {
        user_id: BOT.into(),
    });
    for asked in asked {
        assert_eq!(asked.await.unwrap().code, Code::Failed);
    }
    fake.stop().await;
}

/// Whatever the worker tells that is meant for a screen, `serve` does nothing about
/// it: above all it accepts no invitation and answers no verification.
#[tokio::test]
async fn what_is_meant_for_a_screen_makes_serve_ask_for_nothing() {
    use crate::matrix::{RecoveryStatus, SyncStatus};
    let mut fake = Fake::ready("screen", quick()).await;
    let mut invite = room("!invite:example.org", "Come in");
    invite.category = RoomCategory::Invite;
    for event in [
        MatrixEvent::Rooms(vec![room(ROOM, ROOM_NAME), invite]),
        MatrixEvent::Sync(SyncStatus::Offline),
        MatrixEvent::Sync(SyncStatus::Error("no route".into())),
        MatrixEvent::Sync(SyncStatus::Synced),
        MatrixEvent::Error("the session failed".into()),
        MatrixEvent::ActionFailed("something failed".into()),
        MatrixEvent::Recovery(RecoveryStatus::NeedsKey),
        MatrixEvent::Spaces(Vec::new()),
        MatrixEvent::IgnoredUsers(vec![EVE.into()]),
        MatrixEvent::UploadLimit(1),
        MatrixEvent::SuppressedNotice {
            room_id: ROOM.into(),
        },
        MatrixEvent::NoticeClicked {
            room_id: "!invite:example.org".into(),
            event: None,
        },
        MatrixEvent::Draft {
            room_id: ROOM.into(),
            thread: None,
            text: "a draft".into(),
        },
        MatrixEvent::BrowserLoginUrl("https://example.org/login".into()),
        MatrixEvent::LoginFailed("no".into()),
    ] {
        fake.tell(event);
    }
    // All of it is worked in before the next request is answered.
    let rooms = Conn::open(&fake.socket)
        .await
        .unwrap()
        .rooms()
        .await
        .unwrap();
    assert_eq!(rooms.len(), 1);
    assert!(fake.asked_nothing());
    fake.stop().await;
}

/// The net for a field added later: the hub, filled with recognisable private things,
/// says none of them in `Debug`; nor does what travels with it.
#[test]
fn the_debug_output_of_the_hub_holds_nothing_private() {
    const PRIVATE: &[&str] = &[
        "hidden-room",
        "Secret Garden",
        "#garden",
        "@alice",
        "@self-secret",
        "$launch",
        "launch codes",
        "needle",
        "example.org",
    ];
    let (matrix, _commands) = MatrixHandle::for_test();
    let (_events, received) = crate::matrix::matrix_event_channel();
    let (_closing, closed) = watch::channel(false);
    let (mut hub, _handle) = Hub::new(matrix, received, quick(), closed);
    let mut held = Vec::new();
    // A request that waits for the rooms.
    let (reply, answer) = oneshot::channel();
    hub.on_request(HubRequest::Send {
        room: "Secret Garden".into(),
        text: "the launch codes".into(),
        key: Some(RetryKey::parse("key", "needle").unwrap()),
        reply,
    });
    held.push(format!("{hub:?}"));
    assert!(
        hub.on_event(MatrixEvent::LoggedIn {
            user_id: "@self-secret:example.org".into(),
        })
        .is_none()
    );
    let mut garden = room("!hidden-room:example.org", "Secret Garden");
    garden.alias = Some("#garden:example.org".into());
    hub.on_event(MatrixEvent::Rooms(vec![garden]));
    hub.on_event(MatrixEvent::CaughtUp);
    let (reply, _reading) = oneshot::channel();
    hub.on_request(HubRequest::Read {
        room: "#garden:example.org".into(),
        limit: 5,
        reply,
    });
    let (reply, mut asked) = oneshot::channel();
    hub.on_request(HubRequest::Listen {
        room: "!hidden-room:example.org".into(),
        reply,
    });
    let (room, event_id) = ("Secret Garden", "$launch:example.org");
    let (reply, _editing) = oneshot::channel();
    hub.on_request(HubRequest::Edit {
        room: room.into(),
        event_id: event_id.into(),
        signature: "[needle] ".into(),
        text: "[needle] the launch codes".into(),
        key: Some(RetryKey::parse("key", "needle-1").unwrap()),
        reply,
    });
    let (reply, _reacting) = oneshot::channel();
    hub.on_request(HubRequest::React {
        room: room.into(),
        event_id: event_id.into(),
        key: "needle".into(),
        reply,
    });
    let (reply, _finding) = oneshot::channel();
    hub.on_request(HubRequest::Find {
        room: room.into(),
        event_id: event_id.into(),
        reply,
    });
    let (reply, _fetching) = oneshot::channel();
    let place = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    hub.on_request(HubRequest::Fetch {
        file: HeldFile::for_test("needle"),
        place,
        reply,
    });
    let (reply, _uploading) = oneshot::channel();
    let place = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    hub.on_request(HubRequest::Upload {
        room_id: "!hidden-room:example.org".into(),
        file: Box::new(FileToSend {
            name: "needle.txt".into(),
            bytes: b"the launch codes".to_vec(),
            signature: Some("[needle] ".into()),
            caption: Some("[needle] the launch codes".into()),
            reply_to: Some(event_id.into()),
            key: Some(RetryKey::parse("key", "needle-2").unwrap()),
            place,
        }),
        mark: Some(1),
        reply,
    });
    let secret = message(
        "$launch:example.org",
        "@alice:example.org",
        "the needle in the haystack",
    );
    hub.on_event(MatrixEvent::Agent(AgentEvent::Watched {
        room_id: "!hidden-room:example.org".into(),
        messages: vec![secret.clone()],
    }));
    let listener = asked.try_recv().expect("listening").expect("not refused");
    hub.on_event(MatrixEvent::Agent(AgentEvent::Watched {
        room_id: "!hidden-room:example.org".into(),
        messages: vec![
            secret,
            message("$launch2:example.org", "@alice:example.org", "launch codes"),
        ],
    }));
    held.push(format!("{hub:?}"));
    let shown = held.join("\n");
    for count in [
        "rooms: Some(1)",
        "waiting: 1",
        "sends: 1",
        "reads: 1",
        "edits: 1",
        "reactions: 1",
        "finds: 1",
        "fetches: 1",
        "uploads: 1",
        "watched: 1",
        "listeners: 1",
    ] {
        assert!(shown.contains(count), "{count} not in {shown}");
    }
    // What travels: a refusal with the Matrix side's own words, the ends, the limits.
    let shown = format!(
        "{shown}\n{:?} {:?} {:?} {:?}",
        Refusal::failed("Could not send to #garden:example.org"),
        End::NeedLogin,
        StartError::Session(End::WorkerGone),
        quick(),
    );
    for private in PRIVATE {
        assert!(!shown.contains(private), "{private} in {shown}");
    }
    assert_eq!(listener.room_id, "!hidden-room:example.org");
    drop(answer);
}
