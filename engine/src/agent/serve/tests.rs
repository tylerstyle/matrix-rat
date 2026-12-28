//! `serve` with the test in the worker's place: a pair of channels instead of the SDK,
//! and a real socket in a folder of the test's own.

use std::path::Path;
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::io::{AsyncWriteExt, Interest};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use super::*;
use crate::agent::client::{ClientError, Conn, Listener, Told, With, give};
use crate::agent::proto::Item;
use crate::agent::take::Taken;
use crate::agent::testing::{
    ANN, BOT, Dir, EVE, Fake, OTHER_ROOM, OTHER_ROOM_NAME, ROOM, ROOM_NAME, World, doubted,
    message, own, picture, quick, room,
};

/// The refusal a request ended with.
fn refusal<T>(result: Result<T, ClientError>) -> Refusal {
    match result {
        Err(ClientError::Refused(refusal)) => refusal,
        Err(other) => panic!("not a refusal: {other:?}"),
        Ok(_) => panic!("not refused"),
    }
}

async fn next(listener: &mut Listener) -> Result<Msg, ClientError> {
    tokio::time::timeout(Duration::from_secs(10), listener.next())
        .await
        .expect("the stream says something in time")
}

/// A listener on the room, with `there` as what the room held before it listened.
async fn listening(fake: &mut Fake, there: Vec<Msg>) -> Listener {
    let socket = fake.socket.clone();
    let (listener, ()) = tokio::join!(
        async move { Conn::open(&socket).await.unwrap().listen(ROOM).await },
        async {
            match fake.asked().await {
                AgentCmd::Watch { room_id } => assert_eq!(room_id, ROOM),
                other => panic!("not a watch: {other:?}"),
            }
            fake.watched(there);
        }
    );
    listener.expect("listening")
}

/// A connection that speaks the protocol by hand.
struct Raw {
    lines: LineReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
}

impl Raw {
    async fn open(socket: &Path) -> Self {
        let (reader, writer) = UnixStream::connect(socket).await.unwrap().into_split();
        Self {
            lines: LineReader::new(reader, proto::MAX_REPLY_LINE),
            writer,
        }
    }

    async fn say(&mut self, line: &str) {
        self.writer
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn hear(&mut self) -> Read {
        tokio::time::timeout(Duration::from_secs(10), self.lines.next(None, None))
            .await
            .expect("an answer in time")
            .unwrap_or(Read::Eof)
    }

    async fn line(&mut self) -> String {
        match self.hear().await {
            Read::Line(line) => line,
            other => panic!("not a line: {other:?}"),
        }
    }

    /// Waits until `serve` has closed the connection. Nothing is read for it: whoever reads
    /// makes room for `serve` to go on writing.
    async fn hung_up(&self) {
        let closed = async {
            let ready = async || self.writer.ready(Interest::WRITABLE).await.unwrap();
            while !ready().await.is_write_closed() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), closed)
            .await
            .expect("the connection is closed in time");
    }

    /// The next so many bytes, which are no line.
    async fn bytes(&mut self, count: usize) -> std::io::Result<Vec<u8>> {
        self.lines.bytes(count, Duration::from_secs(10)).await
    }

    /// Asks for the file of a message and hears which message that is.
    async fn offered(&mut self, event_id: &str) -> Map<String, Value> {
        let request = Request::Download {
            room: ROOM.into(),
            event_id: event_id.into(),
        };
        self.say(&request.line()).await;
        self.header().await
    }

    /// Says that it has a file, and hears that its bytes are wanted.
    async fn announce(&mut self, about: Upload) {
        let count = about.bytes;
        self.say(&Request::Upload(about).line()).await;
        let header = self.header().await;
        assert_eq!(
            (&header["room"], &header["wants"]),
            (&ROOM.into(), &count.into())
        );
    }

    /// The next bytes, which are no line.
    async fn give(&mut self, bytes: &[u8]) {
        self.writer.write_all(bytes).await.unwrap();
    }

    /// The next line, which has to say that all is well.
    async fn header(&mut self) -> Map<String, Value> {
        let line = self.line().await;
        match proto::parse_header(&line) {
            Some(Ok(header)) => header,
            _ => panic!("refused: {line}"),
        }
    }

    /// The refusal the next line holds.
    async fn refused(&mut self) -> Refusal {
        let line = self.line().await;
        match proto::parse_header(&line) {
            Some(Err(refusal)) => refusal,
            _ => panic!("not a refusal: {line}"),
        }
    }
}

#[tokio::test]
async fn rooms_lists_what_the_account_has_joined_and_nothing_it_was_invited_to() {
    let mut fake = Fake::start("rooms", quick()).await;
    // Asked before the worker has told the rooms: the answer waits for them.
    let socket = fake.socket.clone();
    let early = tokio::spawn(async move { Conn::open(&socket).await.unwrap().rooms().await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!early.is_finished());

    let mut direct = room("!ann:example.org", "Ann");
    direct.direct = true;
    direct.encrypted = false;
    direct.category = RoomCategory::Person;
    let mut invite = room("!invite:example.org", "Come in");
    invite.category = RoomCategory::Invite;
    let mut knock = room("!knock:example.org", "Let me in");
    knock.category = RoomCategory::Knock;
    let nasty = room("!nasty:example.org", "bad\u{1b}[31m\nname");
    fake.tell(MatrixEvent::Rooms(vec![
        room(ROOM, ROOM_NAME),
        direct,
        invite,
        knock,
        nasty,
    ]));
    let rooms = early.await.unwrap().unwrap();
    let listed: Vec<(&str, &str, bool, bool)> = rooms
        .iter()
        .map(|room| {
            (
                room.id.as_str(),
                room.name.as_str(),
                room.encrypted,
                room.direct,
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            (ROOM, ROOM_NAME, true, false),
            ("!ann:example.org", "Ann", false, true),
            ("!nasty:example.org", "bad[31m name", true, false),
        ]
    );
    // The invitation stays an invitation: nothing was asked of the worker at all.
    assert!(fake.asked_nothing());
    fake.stop().await;
}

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
async fn send_finds_the_room_and_tells_what_became_of_the_message() {
    let mut fake = Fake::start("send", quick()).await;
    let mut addressed = room("!addr:example.org", "Lobby");
    addressed.alias = Some("#lobby:example.org".into());
    let mut invite = room("!invite:example.org", "Party");
    invite.category = RoomCategory::Invite;
    // A room whose address is what another room is called: that name stands in for no
    // address, and neither does one that nobody has.
    let mut hall = room("!hall:example.org", "Hall");
    hall.alias = Some("#hall:example.org".into());
    // Rooms whose ids cannot be handed out as they are: too long, or not clean.
    let long_id = format!("!{}:example.org", "x".repeat(300));
    fake.tell(MatrixEvent::Rooms(vec![
        room(ROOM, ROOM_NAME),
        addressed,
        room("!twin1:example.org", "Twins"),
        room("!twin2:example.org", "Twins"),
        invite,
        hall,
        room("!nothall:example.org", "#hall:example.org"),
        room("!noaddr:example.org", "#ops:example.org"),
        // As rooms are called that come from elsewhere: a name.
        room("!general:example.org", "#general"),
        // Named after the id of another room, to be taken for it.
        room("!copycat:example.org", ROOM),
        room(&long_id, "Long"),
        room("!bad\u{1b}[31m:example.org", "Unclean"),
    ]));
    let mut conn = Conn::open(&fake.socket).await.unwrap();
    // Listed are the rooms that can be named: an id is never cut or cleaned.
    let listed = conn.rooms().await.unwrap();
    assert_eq!(listed.len(), 9);
    assert!(
        listed
            .iter()
            .all(|room| room.id.len() < 40 && !room.id.contains('…'))
    );

    // By name, by id, by address; spaces around a name do not matter.
    for (asked, expected) in [
        (ROOM_NAME, ROOM),
        (ROOM, ROOM),
        ("#lobby:example.org", "!addr:example.org"),
        ("Lobby", "!addr:example.org"),
        ("  Agents ", ROOM),
        ("#hall:example.org", "!hall:example.org"),
        ("#general", "!general:example.org"),
    ] {
        let text = "**done** with /etc/hosts";
        let (sent, ()) = tokio::join!(conn.send(asked, text, None), async {
            match fake.asked().await {
                AgentCmd::Send {
                    request,
                    room_id,
                    text: sent,
                    key: None,
                } => {
                    assert_eq!(room_id, expected, "{asked}");
                    // As it was given: the worker makes the message of it.
                    assert_eq!(sent, text);
                    fake.tell(MatrixEvent::Agent(AgentEvent::Sent {
                        request,
                        result: Ok(format!("$sent-in-{expected}")),
                    }));
                }
                other => panic!("not a send: {other:?}"),
            }
        });
        assert_eq!(sent.unwrap(), format!("$sent-in-{expected}"));
    }

    // A text that starts with a slash stays what it is (the worker sends it as text,
    // not as one of the app's commands); control characters do not travel.
    for (text, expected) in [
        ("/me waves", "/me waves"),
        ("/unknown thing", "/unknown thing"),
        ("a\u{1b}[2Jb\tc\nd\u{202e}", "a[2Jb\tc\nd"),
    ] {
        let (sent, ()) = tokio::join!(conn.send(ROOM, text, None), async {
            match fake.asked().await {
                AgentCmd::Send {
                    request,
                    text: sent,
                    ..
                } => {
                    assert_eq!(sent, expected);
                    fake.tell(MatrixEvent::Agent(AgentEvent::Sent {
                        request,
                        result: Ok("$e".into()),
                    }));
                }
                other => panic!("not a send: {other:?}"),
            }
        });
        sent.unwrap();
    }

    // What names no room of the account, or more than one, never reaches the worker.
    for (asked, code) in [
        ("Nowhere", Code::NotFound),
        ("!nowhere:example.org", Code::NotFound),
        ("#nolobby:example.org", Code::NotFound),
        // An invitation is not a room of the account.
        ("Party", Code::NotFound),
        ("!invite:example.org", Code::NotFound),
        ("agents", Code::NotFound),
        ("Twins", Code::Ambiguous),
        // An address that no room has, though one is called that.
        ("#ops:example.org", Code::NotFound),
        // A room whose id cannot be handed out cannot be reached, by name or by id.
        ("Long", Code::NotFound),
        (long_id.as_str(), Code::NotFound),
        ("Unclean", Code::NotFound),
    ] {
        let refused = refusal(conn.send(asked, "hello", None).await);
        assert_eq!(refused.code, code, "{asked}");
        // The refusal names no room: not the twins, not their ids.
        assert!(!refused.message.contains("twin"), "{}", refused.message);
        assert!(!refused.message.contains('!'), "{}", refused.message);
    }
    assert_eq!(
        refusal(conn.send(ROOM, "  \n ", None).await).code,
        Code::BadRequest
    );
    assert!(fake.asked_nothing());

    // A failure of the Matrix side is told, cleaned.
    let (sent, ()) = tokio::join!(conn.send(ROOM, "hello", None), async {
        match fake.asked().await {
            AgentCmd::Send { request, .. } => {
                fake.tell(MatrixEvent::Agent(AgentEvent::Sent {
                    request,
                    result: Err("M_FORBIDDEN: \u{1b}not allowed\nhere".into()),
                }));
            }
            other => panic!("not a send: {other:?}"),
        }
    });
    let refused = refusal(sent);
    assert_eq!(refused.code, Code::Failed);
    assert_eq!(refused.message, "M_FORBIDDEN: not allowed here");
    // An event id that cannot be handed out as it is, is not handed out changed.
    for bad in ["$with\nbreak".to_owned(), format!("${}", "e".repeat(300))] {
        let (sent, ()) = tokio::join!(conn.send(ROOM, "hello", None), async {
            match fake.asked().await {
                AgentCmd::Send { request, .. } => {
                    fake.tell(MatrixEvent::Agent(AgentEvent::Sent {
                        request,
                        result: Ok(bad.clone()),
                    }));
                }
                other => panic!("not a send: {other:?}"),
            }
        });
        let refused = refusal(sent);
        assert_eq!(refused.code, Code::Failed);
        assert!(refused.message.contains("was sent"), "{}", refused.message);
    }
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

/// A connection that has asked for the file of a message, was told which message that
/// is, and has said that it wants the file.
async fn wanting(world: &World, event_id: &str) -> Raw {
    let mut raw = Raw::open(&world.socket()).await;
    raw.offered(event_id).await;
    raw.say(&proto::fetch_line()).await;
    raw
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

#[tokio::test]
async fn a_download_tells_the_message_first_and_fetches_nothing_that_is_turned_down() {
    let world = World::start("offer", vec![picture("$p", ANN), message("$t", ANN, "x")]).await;
    // Bytes that would be lines, and a name that would be a path.
    let file = b"\x89PNG\r\n\x1a\n\n{\"ok\":false}\n".to_vec();
    world.put_file("$p", "photo.png", file.clone());
    let mut raw = Raw::open(&world.socket()).await;
    let offer = raw.offered("$p").await;
    assert_eq!(offer["room"], ROOM);
    assert_eq!(offer["name"], "photo.png");
    assert_eq!(offer["message"]["event_id"], "$p");
    assert_eq!(offer["message"]["verified"], true);
    assert_eq!(offer["message"]["media"]["kind"], "image");
    assert!(offer.get("bytes").is_none());
    // The client goes away: that is all.
    drop(raw);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(world.fetched().is_empty());

    // It wants the file: its length and type, its bytes, and the connection goes on.
    let mut raw = wanting(&world, "$p").await;
    let header = raw.header().await;
    assert_eq!(header["bytes"], file.len());
    assert_eq!(header["mime"], "image/png");
    assert_eq!(raw.bytes(file.len()).await.unwrap(), file);
    assert_eq!(world.fetched(), ["$p"]);
    raw.say(r#"{"op":"rooms"}"#).await;
    assert_eq!(raw.header().await["count"], 2);
    for _ in 0..2 {
        raw.line().await;
    }

    // Nothing to be had: a message without a file, one that is not there, one of
    // another room.
    let offer = raw.offered("$t").await;
    assert_eq!(offer["message"]["event_id"], "$t");
    raw.say(&proto::fetch_line()).await;
    assert!(raw.refused().await.message.contains("no file"));
    raw.say(r#"{"op":"download","room":"Agents","event_id":"$none"}"#)
        .await;
    assert!(raw.refused().await.message.contains("no such message"));
    raw.say(r#"{"op":"download","room":"Other","event_id":"$p"}"#)
        .await;
    assert!(raw.refused().await.message.contains("no such message"));
    assert_eq!(world.fetched().len(), 1);
    world.stop().await;
}

/// Whatever a client makes of a message, `serve` itself hands over no file of one that
/// is not from a verified sender.
#[tokio::test]
async fn no_file_of_a_message_that_is_not_verified_leaves_serve() {
    let deleted = Msg {
        kind: "redacted".into(),
        ..doubted("$3", ANN, "", None, "redacted")
    };
    let locked = crate::agent::testing::locked("$4", ANN);
    let world = World::start(
        "unverified",
        vec![
            doubted("$1", ANN, "x", None, "unverified_identity"),
            doubted("$2", ANN, "x", None, "not_encrypted"),
            deleted,
            locked,
        ],
    )
    .await;
    let mut raw = Raw::open(&world.socket()).await;
    for event_id in ["$1", "$2", "$3", "$4"] {
        world.put_file(event_id, "x", vec![1, 2, 3]);
        let offer = raw.offered(event_id).await;
        assert_eq!(offer["message"]["verified"], false);
        raw.say(&proto::fetch_line()).await;
        assert!(
            raw.refused().await.message.contains("verified"),
            "{event_id}"
        );
    }
    assert!(world.fetched().is_empty());
    world.stop().await;
}

/// After the message was told, a client says that it wants the file, or nothing.
/// Anything else ends the connection, and nothing is fetched for it or no longer.
#[tokio::test]
async fn what_a_client_says_in_the_middle_of_a_download_ends_it() {
    let world = World::start("middle", vec![picture("$p", ANN)]).await;
    world.put_file("$p", "x", vec![7; 100]);
    let mut raw = Raw::open(&world.socket()).await;
    raw.offered("$p").await;
    raw.say(r#"{"op":"rooms"}"#).await;
    assert_eq!(raw.refused().await.code, Code::BadRequest);
    assert_eq!(raw.hear().await, Read::Eof);
    assert!(world.fetched().is_empty());

    // While the file is on its way: a request, and less than a line.
    world.slow_files(true);
    let request = b"{\"op\":\"send\",\"room\":\"Agents\",\"text\":\"now\"}\n";
    for (n, said) in [(1, &request[..]), (2, b"x")] {
        let mut raw = wanting(&world, "$p").await;
        world
            .until("the file is asked for", |world| world.fetched().len() == n)
            .await;
        raw.give(said).await;
        assert_eq!(raw.hear().await, Read::Eof);
        world
            .until("it is given up", |world| world.given_up() == n)
            .await;
    }
    assert!(world.sent().is_empty());
    world.stop().await;
}

/// Two files are on their way at once. The next one waits until one of them has
/// arrived, or until whoever wanted it is gone.
#[tokio::test]
async fn two_files_at_a_time_are_fetched_and_a_client_that_goes_makes_room() {
    let world = World::start("two", vec![picture("$p", ANN)]).await;
    world.put_file("$p", "x", b"the file".to_vec());
    world.slow_files(true);
    let mut clients = Vec::new();
    for _ in 0..2 {
        clients.push(wanting(&world, "$p").await);
    }
    world
        .until("two are asked for", |world| world.fetched().len() == 2)
        .await;
    let mut third = wanting(&world, "$p").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(world.fetched().len(), 2);
    // One of the two goes.
    clients.pop();
    world
        .until("the third is asked for", |world| {
            world.given_up() == 1 && world.fetched().len() == 3
        })
        .await;
    let mut fourth = wanting(&world, "$p").await;
    world.slow_files(false);
    for raw in [&mut clients[0], &mut third, &mut fourth] {
        assert_eq!(raw.header().await["bytes"], 8);
        assert_eq!(raw.bytes(8).await.unwrap(), b"the file");
    }
    // And the places are free: two more, one after the other and then at once.
    let again = || async { wanting(&world, "$p").await.header().await["bytes"].as_u64() };
    assert_eq!(again().await, Some(8));
    assert_eq!(tokio::join!(again(), again()), (Some(8), Some(8)));
    world.stop().await;
}

/// A client that asks for a large file and does not read it holds a place no longer
/// than a line may take to be written.
#[tokio::test]
async fn a_client_that_does_not_read_its_file_is_dropped() {
    let limits = Limits {
        write: Duration::from_millis(300),
        // The end of the whole download is not what comes first here.
        transfer: Duration::from_secs(60),
        ..quick()
    };
    let messages = || vec![picture("$large", ANN), picture("$small", ANN)];
    let world = World::start_with("deaf", messages(), limits).await;
    let large = vec![7u8; 8 * 1024 * 1024];
    world.put_file("$large", "x", large.clone());
    world.put_file("$small", "x", b"the file".to_vec());
    let mut deaf = Vec::new();
    for _ in 0..2 {
        deaf.push(wanting(&world, "$large").await);
    }
    world
        .until("both are asked for", |world| world.fetched().len() == 2)
        .await;
    // Both places are taken by clients that read nothing; a third gets its file. (The
    // socket holds all of it: `serve` never waits for this client, so that a machine that
    // stands still for a moment does not make it one that reads nothing.)
    let mut raw = wanting(&world, "$small").await;
    assert_eq!(raw.header().await["bytes"], 8);
    assert_eq!(raw.bytes(8).await.unwrap(), b"the file");
    // The time of each begins when its own file is there, so that one of them may still
    // have some left. What they find after it is no whole file.
    for mut raw in deaf {
        raw.hung_up().await;
        assert_eq!(raw.header().await["bytes"], large.len());
        let part = raw.bytes(large.len()).await;
        assert_eq!(part.unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
    }
    world.stop().await;

    // A client that reads gets a file of that size whole.
    let world = World::start("reads", messages()).await;
    world.put_file("$large", "x", large.clone());
    let mut raw = wanting(&world, "$large").await;
    assert_eq!(raw.header().await["bytes"], large.len());
    assert!(raw.bytes(large.len()).await.unwrap() == large);
    world.stop().await;
}

#[tokio::test]
async fn a_download_has_an_end_and_leaves_nothing_behind() {
    let limits = Limits {
        transfer: Duration::from_millis(400),
        ..quick()
    };
    let world = World::start_with("slow", vec![picture("$p", ANN)], limits).await;
    world.put_file("$p", "x", vec![7; 10]);
    world.slow_files(true);
    let mut raw = wanting(&world, "$p").await;
    assert_eq!(raw.refused().await.code, Code::Timeout);
    world
        .until("it is given up", |world| world.given_up() == 1)
        .await;
    world.stop().await;

    // `serve` stops while a file is on its way: the client does not wait for it.
    let mut world = World::start("stops", vec![picture("$p", ANN)]).await;
    world.put_file("$p", "x", vec![7; 10]);
    world.slow_files(true);
    let mut raw = wanting(&world, "$p").await;
    world
        .until("it is asked for", |world| world.fetched().len() == 1)
        .await;
    world.fake.stop().await;
    let mut last = raw.hear().await;
    if let Read::Line(line) = &last {
        assert!(matches!(proto::parse_header(line), Some(Err(_))), "{line}");
        last = raw.hear().await;
    }
    assert_eq!(last, Read::Eof);
    world.stop().await;
}

/// A file of `bytes` bytes for the room, with nothing said about it.
fn about(bytes: usize) -> Upload {
    Upload {
        room: ROOM_NAME.into(),
        name: "a.txt".into(),
        bytes,
        signature: None,
        caption: None,
        reply_to: None,
        key: None,
    }
}

#[tokio::test]
async fn a_file_is_wanted_first_and_then_taken_to_its_last_byte() {
    let world = World::start("upload", vec![message("$1", ANN, "one")]).await;
    // Bytes that would be requests.
    let file = b"{\"op\":\"send\",\"room\":\"Agents\",\"text\":\"x\"}\n\0\xff\n".to_vec();
    let mut raw = Raw::open(&world.socket()).await;
    raw.announce(Upload {
        name: "/home/ann/secret/a.txt".into(),
        signature: Some("[builder] ".into()),
        caption: Some("[builder] the\u{1b}[1m list".into()),
        reply_to: Some("$1".into()),
        ..about(file.len())
    })
    .await;
    // It comes in pieces, and nobody hears of it before it is whole.
    raw.give(&file[..7]).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(world.rooms_asked().is_empty());
    raw.give(&file[7..]).await;
    assert_eq!(raw.header().await["event_id"], "$file-1");
    // The connection goes on, and a file may be sent without a word about it.
    raw.announce(about(file.len())).await;
    raw.give(&file).await;
    assert_eq!(raw.header().await["event_id"], "$file-2");
    raw.say(r#"{"op":"read","room":"Agents","limit":1}"#).await;
    assert_eq!(raw.header().await["count"], 1);
    let sent = world.sent_files();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        (sent[0].name.as_str(), &sent[0].bytes),
        ("a.txt", &file),
        "a name and no path"
    );
    assert_eq!(sent[0].signature.as_deref(), Some("[builder] "));
    assert_eq!(sent[0].caption.as_deref(), Some("[builder] the[1m list"));
    assert_eq!(sent[0].reply_to.as_deref(), Some("$1"));
    assert_eq!(sent[1].bytes, file);
    assert_eq!((&sent[1].signature, &sent[1].caption), (&None, &None));
    // What is in a file is no request, whatever it looks like.
    assert!(world.sent().is_empty());
    assert!(world.odd().is_empty(), "{:?}", world.odd());
    world.stop().await;
}

/// Too few bytes, too many, none for too long, and some that nobody asked for yet: the
/// connection ends, and the worker never hears of the file.
#[tokio::test]
async fn a_file_that_is_not_as_it_was_stated_is_not_sent() {
    let world = World::start("stated", Vec::new()).await;
    let ended = async |mut raw: Raw, code: Code, why: &str| {
        let refused = raw.refused().await;
        assert_eq!(refused.code, code, "{}", refused.message);
        assert!(refused.message.contains(why), "{}", refused.message);
        assert!(refused.message.contains("nothing was sent"));
        assert_eq!(raw.hear().await, Read::Eof);
    };
    // 10 stated and 5 sent, and then the end.
    let mut raw = Raw::open(&world.socket()).await;
    raw.announce(about(10)).await;
    raw.give(b"12345").await;
    raw.writer.shutdown().await.unwrap();
    ended(raw, Code::BadRequest, "fewer bytes").await;
    // 10 stated and 11 sent, at once.
    let mut raw = Raw::open(&world.socket()).await;
    raw.announce(about(10)).await;
    raw.give(b"1234567890\n").await;
    ended(raw, Code::BadRequest, "more came").await;
    // 10 stated and 5 sent, and then nothing; once more than there are places. (Only here is
    // the time short: the others are to have theirs, however slow the machine is.)
    let limits = Limits {
        write: Duration::from_millis(300),
        ..quick()
    };
    let hasty = World::start_with("hasty", Vec::new(), limits).await;
    for _ in 0..3 {
        let mut raw = Raw::open(&hasty.socket()).await;
        raw.announce(about(10)).await;
        raw.give(b"12345").await;
        ended(raw, Code::Timeout, "in time").await;
    }
    assert!(hasty.rooms_asked().is_empty() && hasty.sent_files().is_empty());
    hasty.stop().await;
    // A client that does not wait to be asked: its bytes are no requests either.
    let file = br#"{"op":"send","room":"Agents","text":"x"}"#;
    let mut raw = Raw::open(&world.socket()).await;
    let request = Request::Upload(about(file.len() + 1)).line();
    let all = [request.as_bytes(), b"\n", file, b"\n"].concat();
    raw.give(&all).await;
    ended(raw, Code::BadRequest, "before the file was wanted").await;
    assert!(world.rooms_asked().is_empty(), "the worker was asked");
    assert!(world.sent().is_empty() && world.sent_files().is_empty());
    // The places are free again.
    for _ in 0..3 {
        let mut raw = Raw::open(&world.socket()).await;
        raw.announce(about(1)).await;
        raw.give(b"1").await;
        raw.header().await;
    }
    world.stop().await;
}

/// What is wrong with it is said before a byte of the file is on its way, and the
/// connection ends there: what comes after is not read as requests.
#[tokio::test]
async fn a_file_that_cannot_be_sent_is_not_wanted() {
    let world = World::start("unwanted", Vec::new()).await;
    let mut raw = Raw::open(&world.socket()).await;
    raw.say(
        &Request::Upload(Upload {
            room: "Nowhere".into(),
            ..about(3)
        })
        .line(),
    )
    .await;
    assert_eq!(raw.refused().await.code, Code::NotFound);
    assert_eq!(raw.hear().await, Read::Eof);
    let mut raw = Raw::open(&world.socket()).await;
    for wrong in [
        Upload {
            signature: Some("[builder] ".into()),
            caption: Some("unsigned".into()),
            ..about(3)
        },
        Upload {
            signature: Some("builder".into()),
            ..about(3)
        },
        about(0),
        about(proto::MAX_FILE + 1),
        Upload {
            reply_to: Some("one".into()),
            ..about(3)
        },
    ] {
        raw.say(&Request::Upload(wrong).line()).await;
        assert_eq!(raw.refused().await.code, Code::BadRequest);
    }
    // Whether the message that is answered is there, only the server can say.
    let mut raw = Raw::open(&world.socket()).await;
    raw.announce(Upload {
        reply_to: Some("$none".into()),
        ..about(3)
    })
    .await;
    raw.give(b"abc").await;
    assert!(raw.refused().await.message.contains("no such message"));
    assert!(world.sent_files().is_empty());
    world.stop().await;
}

/// Whoever sends a file waits for the answer. One that goes away, or says something,
/// stops it.
#[tokio::test]
async fn a_client_that_goes_or_speaks_while_its_file_is_sent_stops_that() {
    let world = World::start("stirs", Vec::new()).await;
    world.slow_files(true);
    for speaks in [false, true] {
        let given_up = world.given_up();
        let mut raw = Raw::open(&world.socket()).await;
        raw.announce(about(3)).await;
        raw.give(b"abc").await;
        world
            .until("the file is with the worker", |world| world.sending() == 1)
            .await;
        if speaks {
            // Less than a line is enough.
            raw.give(b"x").await;
            assert_eq!(raw.hear().await, Read::Eof);
        } else {
            drop(raw);
        }
        world
            .until("it is given up", |world| world.given_up() == given_up + 1)
            .await;
    }
    world.slow_files(false);
    assert!(world.sent_files().is_empty());
    world.stop().await;
}

/// Files in and out share the two places: with two on their way out, nobody's bytes are
/// taken and nobody's file is fetched until one of them is through.
#[tokio::test]
async fn uploads_and_downloads_share_the_two_places() {
    let world = World::start("shared", vec![picture("$p", ANN)]).await;
    world.put_file("$p", "x", b"the file".to_vec());
    world.slow_files(true);
    let mut clients = Vec::new();
    for _ in 0..2 {
        let mut raw = Raw::open(&world.socket()).await;
        raw.announce(about(3)).await;
        raw.give(b"abc").await;
        clients.push(raw);
    }
    world
        .until("two are with the worker", |world| world.sending() == 2)
        .await;
    let mut down = wanting(&world, "$p").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(world.fetched().is_empty());
    // One of the two goes, and the download has its place.
    clients.pop();
    world
        .until("the download goes on", |world| world.fetched().len() == 1)
        .await;
    let mut up = Raw::open(&world.socket()).await;
    up.say(&Request::Upload(about(3)).line()).await;
    let early = tokio::time::timeout(Duration::from_millis(200), up.lines.next(None, None)).await;
    assert!(early.is_err(), "wanted without a place: {early:?}");
    world.slow_files(false);
    assert_eq!(down.header().await["bytes"], 8);
    assert_eq!(down.bytes(8).await.unwrap(), b"the file");
    assert_eq!(up.header().await["wants"], 3);
    up.give(b"abc").await;
    up.header().await;
    clients[0].header().await;
    assert_eq!(world.sent_files().len(), 2);
    world.stop().await;
}

#[tokio::test]
async fn an_upload_has_an_end_also_when_it_waits_for_a_place() {
    let limits = Limits {
        upload: Duration::from_millis(500),
        ..quick()
    };
    let world = World::start_with("slowup", Vec::new(), limits).await;
    world.slow_files(true);
    let mut clients = Vec::new();
    for _ in 0..2 {
        let mut raw = Raw::open(&world.socket()).await;
        raw.announce(about(3)).await;
        clients.push(raw);
    }
    // Both places are taken by clients that send nothing.
    let mut third = Raw::open(&world.socket()).await;
    third.say(&Request::Upload(about(3)).line()).await;
    for raw in &mut clients {
        let refused = raw.refused().await;
        assert_eq!(refused.code, Code::Timeout);
        assert!(refused.message.contains("nothing was sent"));
    }
    // The third came a little later, and either had its place just then or gave up.
    let line = third.line().await;
    assert!(proto::parse_header(&line).is_some(), "{line}");
    drop(third);
    // One that is with the worker for too long.
    let mut raw = Raw::open(&world.socket()).await;
    raw.announce(about(3)).await;
    raw.give(b"abc").await;
    let refused = raw.refused().await;
    assert_eq!(refused.code, Code::Timeout);
    assert!(
        refused.message.contains("may or may not have been sent"),
        "{}",
        refused.message
    );
    world
        .until("it is given up", |world| world.given_up() == 1)
        .await;
    world.stop().await;
}

/// `serve` stops, or its session starts again, in the middle: the client is told
/// whether the file can be in the room.
#[tokio::test]
async fn an_upload_that_is_cut_off_says_whether_it_may_have_been_sent() {
    let sending = async |name: &str| {
        let world = World::start(name, Vec::new()).await;
        world.slow_files(true);
        let mut sending = Raw::open(&world.socket()).await;
        sending.announce(about(3)).await;
        sending.give(b"abc").await;
        world
            .until("the file is with the worker", |world| world.sending() == 1)
            .await;
        (world, sending)
    };
    let (world, mut again) = sending("cutup").await;
    world.fake.tell(MatrixEvent::LoggedIn {
        user_id: BOT.into(),
    });
    let refused = again.refused().await;
    assert_eq!(refused.code, Code::Failed);
    assert!(refused.message.contains("may or may not have been sent"));
    world.stop().await;

    let (mut world, mut sending) = sending("cutoff").await;
    let mut coming = Raw::open(&world.socket()).await;
    coming.announce(about(3)).await;
    coming.give(b"a").await;
    world.fake.stop().await;
    for (raw, told) in [
        (&mut sending, "may or may not have been sent"),
        (&mut coming, "nothing was sent"),
    ] {
        let refused = raw.refused().await;
        assert_eq!(refused.code, Code::Stopping);
        assert!(refused.message.contains(told), "{}", refused.message);
        assert_eq!(raw.hear().await, Read::Eof);
    }
    assert!(world.sent_files().is_empty());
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

/// A reaction is not encrypted, whoever it seems to come from: it is no news.
#[tokio::test]
async fn a_reaction_is_told_to_nobody_who_listens() {
    let mut fake = Fake::ready("reacted", quick()).await;
    let first = message("$1", ANN, "one");
    let mut listener = listening(&mut fake, vec![first.clone()]).await;
    let reacted = Msg {
        reactions: proto::reactions([("yes", 1)]),
        ..first
    };
    fake.watched(vec![reacted.clone()]);
    let second = message("$2", ANN, "two");
    fake.watched(vec![reacted, second.clone()]);
    assert_eq!(next(&mut listener).await.unwrap(), second);
    fake.stop().await;
}

#[tokio::test]
async fn listen_tells_what_is_new_or_changed_and_nothing_that_was_there_before() {
    let mut fake = Fake::start("listen", quick()).await;
    fake.tell(MatrixEvent::Rooms(vec![
        room(ROOM, ROOM_NAME),
        room(OTHER_ROOM, OTHER_ROOM_NAME),
    ]));
    let socket = fake.socket.clone();
    let listening =
        tokio::spawn(async move { Conn::open(&socket).await.unwrap().listen(ROOM_NAME).await });
    match fake.asked().await {
        AgentCmd::Watch { room_id } => assert_eq!(room_id, ROOM),
        other => panic!("not a watch: {other:?}"),
    }
    // What the store held, and what the first sync brings (missed while `serve` was
    // not running), is not news: nobody listens before that sync is through.
    let old = message("$old", ANN, "before");
    let missed = message("$missed", ANN, "while away");
    fake.watched(vec![old.clone()]);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!listening.is_finished());
    fake.watched(vec![old.clone(), missed.clone()]);
    fake.tell(MatrixEvent::CaughtUp);
    let mut listener = listening.await.unwrap().unwrap();
    assert_eq!(listener.room_id(), ROOM);

    // A new message is told once.
    let new = message("$new", ANN, "hello");
    let mut all = vec![old, missed, new.clone()];
    fake.watched(all.clone());
    assert_eq!(next(&mut listener).await.unwrap(), new);
    fake.watched(all.clone());
    // An edit is told again, under the same id (and nothing came in between).
    all[2] = Msg {
        body: "hello!".into(),
        edited: true,
        ..new
    };
    fake.watched(all.clone());
    assert_eq!(next(&mut listener).await.unwrap(), all[2]);
    // A message that cannot be decrypted is told as such, and again once it can.
    let locked = Msg {
        kind: "undecryptable".into(),
        ..message("$late", ANN, "Unable to decrypt")
    };
    all.push(locked.clone());
    fake.watched(all.clone());
    assert_eq!(next(&mut listener).await.unwrap(), locked);
    all[3] = message("$late", ANN, "now readable");
    fake.watched(all.clone());
    assert_eq!(next(&mut listener).await.unwrap(), all[3]);

    // A second listener is in at once (the room is watched already), and both hear.
    let mut second = Conn::open(&fake.socket)
        .await
        .unwrap()
        .listen(ROOM)
        .await
        .unwrap();
    assert!(fake.asked_nothing());
    all.push(own("$both", "to all"));
    fake.watched(all.clone());
    assert_eq!(next(&mut listener).await.unwrap().event_id, "$both");
    assert_eq!(next(&mut second).await.unwrap().event_id, "$both");
    // The timeline is emptied and filled again (as after a gap): nothing is told twice.
    fake.watched(Vec::new());
    fake.watched(all.clone());
    all.push(message("$after", EVE, "still here"));
    fake.watched(all.clone());
    assert_eq!(next(&mut listener).await.unwrap().event_id, "$after");
    assert_eq!(next(&mut second).await.unwrap().event_id, "$after");

    // Older messages are loaded meanwhile (a `read` asked for more than was there):
    // they stand before what is known, and are history, not news. What comes after
    // them at the room's end is told as ever.
    let mut longer = vec![
        message("$ancient", EVE, "long ago"),
        message("$older", ANN, "an earlier answer"),
    ];
    longer.extend(all.clone());
    fake.watched(longer.clone());
    longer.push(message("$latest", ANN, "the answer"));
    fake.watched(longer.clone());
    assert_eq!(next(&mut listener).await.unwrap().event_id, "$latest");
    assert_eq!(next(&mut second).await.unwrap().event_id, "$latest");
    // One of them changes later (decrypted at last, edited): that is told.
    longer[1] = Msg {
        body: "an earlier answer, corrected".into(),
        edited: true,
        ..longer[1].clone()
    };
    fake.watched(longer.clone());
    assert_eq!(next(&mut listener).await.unwrap().event_id, "$older");
    assert_eq!(next(&mut second).await.unwrap().event_id, "$older");

    // When the last listener has gone, the room is no longer watched. `serve` looks for that
    // now and then, for all rooms at once: with the only listener of another room gone after
    // the first one of this, it has looked once that room is let go.
    let elsewhere = Conn::open(&fake.socket).await.unwrap();
    let (elsewhere, ()) = tokio::join!(elsewhere.listen(OTHER_ROOM), async {
        assert!(matches!(fake.asked().await, AgentCmd::Watch { .. }));
        fake.tell(MatrixEvent::Agent(AgentEvent::Watched {
            room_id: OTHER_ROOM.to_owned(),
            messages: Vec::new(),
        }));
    });
    drop(listener);
    drop(elsewhere.expect("listening"));
    match fake.asked().await {
        AgentCmd::Unwatch { room_id } => assert_eq!(room_id, OTHER_ROOM),
        other => panic!("not an unwatch: {other:?}"),
    }
    assert!(fake.asked_nothing(), "one listener is still there");
    drop(second);
    match fake.asked().await {
        AgentCmd::Unwatch { room_id } => assert_eq!(room_id, ROOM),
        other => panic!("not an unwatch: {other:?}"),
    }
    fake.stop().await;
}

/// A message told again because it changed says so on its line; one that is new at
/// the room's end does not. A wait needs to know: a changed message it never read is
/// history, not the user's new word.
#[tokio::test]
async fn a_message_told_again_says_that_it_changed() {
    use serde_json::{Value, json};
    let mut fake = Fake::ready("changed", quick()).await;
    let mut raw = Raw::open(&fake.socket).await;
    raw.say(&Request::Listen { room: ROOM.into() }.line()).await;
    assert!(matches!(fake.asked().await, AgentCmd::Watch { .. }));
    let old = message("$old", ANN, "before");
    fake.watched(vec![old.clone()]);
    assert!(matches!(
        proto::parse_header(&raw.line().await),
        Some(Ok(_))
    ));
    let new = message("$new", ANN, "hello");
    fake.watched(vec![old.clone(), new.clone()]);
    let line: Value = serde_json::from_str(&raw.line().await).unwrap();
    assert_eq!(line, json!({ "message": new }));
    let edited = Msg {
        body: "hello!".into(),
        edited: true,
        ..new.clone()
    };
    fake.watched(vec![old.clone(), edited.clone()]);
    let line: Value = serde_json::from_str(&raw.line().await).unwrap();
    assert_eq!(line, json!({ "message": edited, "changed": true }));

    // The same through the client.
    let mut listener = Conn::open(&fake.socket)
        .await
        .unwrap()
        .listen(ROOM)
        .await
        .unwrap();
    let corrected = Msg {
        body: "hello, Ann".into(),
        ..edited.clone()
    };
    fake.watched(vec![old.clone(), corrected.clone()]);
    let told = tokio::time::timeout(Duration::from_secs(10), listener.next_told())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(told, Told::Changed(corrected.clone()));
    let newer = message("$newer", ANN, "again");
    fake.watched(vec![old, corrected, newer.clone()]);
    let told = tokio::time::timeout(Duration::from_secs(10), listener.next_told())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(told, Told::New(newer.clone()));
    fake.stop().await;
}

/// The worker tells a room's newest messages, and none of them was there before: more
/// may have come than that. A listener is told so, in a line of its own that a client
/// which does not know it passes over.
#[tokio::test]
async fn a_listener_is_told_when_something_may_be_missing() {
    let mut fake = Fake::ready("batch", quick()).await;
    let listening = tokio::spawn({
        let socket = fake.socket.clone();
        async move { Conn::open(&socket).await.unwrap().listen(ROOM).await }
    });
    assert!(matches!(fake.asked().await, AgentCmd::Watch { .. }));
    let first = message("$first", ANN, "hello");
    fake.watched(vec![first.clone()]);
    let mut listener = listening.await.unwrap().unwrap();
    let mut told = async || {
        tokio::time::timeout(Duration::from_secs(10), listener.next_told())
            .await
            .unwrap()
            .unwrap()
    };
    let (one, two) = (message("$one", ANN, "1"), message("$two", ANN, "2"));
    fake.watched(vec![first, one.clone()]);
    assert_eq!(told().await, Told::New(one));
    fake.watched(vec![two.clone()]);
    assert_eq!(told().await, Told::Gap);
    assert_eq!(told().await, Told::New(two.clone()));
    let three = message("$three", ANN, "3");
    fake.watched(vec![two, three.clone()]);
    assert_eq!(told().await, Told::New(three));
    // Who asks only for messages gets those.
    let last = message("$last", ANN, "4");
    fake.watched(vec![last.clone()]);
    let next = tokio::time::timeout(Duration::from_secs(10), listener.next());
    assert_eq!(next.await.unwrap().unwrap(), last);
    fake.stop().await;
}

#[tokio::test]
async fn listening_before_the_first_sync_is_through_is_refused_after_a_while() {
    let limits = Limits {
        sync: Duration::from_millis(100),
        ..quick()
    };
    let mut fake = Fake::start("nosync", limits).await;
    fake.tell(MatrixEvent::Rooms(vec![room(ROOM, ROOM_NAME)]));
    let listening = Conn::open(&fake.socket).await.unwrap().listen(ROOM).await;
    assert_eq!(refusal(listening).code, Code::NotReady);
    // The room was asked for and is let go again.
    assert!(matches!(fake.asked().await, AgentCmd::Watch { .. }));
    assert!(matches!(fake.asked().await, AgentCmd::Unwatch { .. }));
    fake.stop().await;
}

#[tokio::test]
async fn a_listener_that_does_not_read_is_dropped_and_nothing_piles_up() {
    let limits = Limits {
        backlog: 4,
        write: Duration::from_millis(300),
        ..quick()
    };
    let mut fake = Fake::ready("slow", limits).await;
    let mut raw = Raw::open(&fake.socket).await;
    raw.say(&Request::Listen { room: ROOM.into() }.line()).await;
    assert!(matches!(fake.asked().await, AgentCmd::Watch { .. }));
    fake.watched(Vec::new());
    let header = raw.line().await;
    assert!(
        matches!(proto::parse_header(&header), Some(Ok(_))),
        "{header}"
    );

    // Far more than the socket and the backlog hold, and nobody reads. (Each comes without
    // what was there before it, so that something may be missing before each.)
    let body = "x".repeat(16 * 1024);
    const FLOOD: usize = 1500;
    for n in 0..FLOOD {
        fake.watched(vec![message(&format!("$flood{n}"), ANN, &body)]);
    }
    // The listener is dropped, and with it the room.
    assert!(matches!(fake.asked().await, AgentCmd::Unwatch { .. }));
    // What was written before that is all there is; then the connection ends.
    let mut heard = 0;
    loop {
        match raw.hear().await {
            Read::Line(line) => match proto::parse_item(&line) {
                Some(Item::Message(_)) => heard += 1,
                Some(Item::Gap) => {}
                Some(Item::End(refusal)) => assert_eq!(refusal.code, Code::TooSlow),
                _ => panic!("neither a message nor the end: {} bytes", line.len()),
            },
            Read::Eof => break,
            other => panic!("{other:?}"),
        }
    }
    assert!(
        heard < FLOOD / 10,
        "{heard} messages were kept for a listener that did not read"
    );
    // Others are served as before.
    assert_eq!(
        Conn::open(&fake.socket)
            .await
            .unwrap()
            .rooms()
            .await
            .unwrap()
            .len(),
        1
    );
    fake.stop().await;
}

#[tokio::test]
async fn one_connection_too_many_is_told_so_and_a_free_place_is_used_again() {
    let limits = Limits {
        connections: 2,
        ..quick()
    };
    let mut fake = Fake::ready("many", limits).await;
    let mut first = Conn::open(&fake.socket).await.unwrap();
    first.rooms().await.unwrap();
    let mut second = Conn::open(&fake.socket).await.unwrap();
    second.rooms().await.unwrap();
    for _ in 0..3 {
        let third = Conn::open(&fake.socket).await.unwrap().rooms().await;
        assert_eq!(refusal(third).code, Code::Busy);
    }
    // Those who are in go on.
    first.rooms().await.unwrap();
    second.rooms().await.unwrap();
    drop(second);
    // A place is free once `serve` has seen the other one go.
    let again = async {
        loop {
            match Conn::open(&fake.socket).await.unwrap().rooms().await {
                Ok(rooms) => return rooms,
                Err(ClientError::Refused(refusal)) if refusal.code == Code::Busy => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(other) => panic!("{other:?}"),
            }
        }
    };
    let rooms = tokio::time::timeout(Duration::from_secs(5), again)
        .await
        .expect("a free place is used again");
    assert_eq!(rooms.len(), 1);
    assert!(fake.asked_nothing());
    fake.stop().await;
}

#[tokio::test]
async fn what_is_not_a_request_is_answered_with_an_error_and_never_reaches_the_worker() {
    let mut fake = Fake::ready("junk", quick()).await;
    let mut raw = Raw::open(&fake.socket).await;
    for line in [
        "hello",
        "[1,2]",
        "{}",
        r#"{"op":"join","room":"!x:example.org"}"#,
        r#"{"op":"leave","room":"Agents"}"#,
        r#"{"op":"create","name":"mine"}"#,
        r#"{"op":"invite","room":"Agents","user":"@eve:example.org"}"#,
        r#"{"op":"accept","room":"!invite:example.org"}"#,
        r#"{"op":"redact","room":"Agents","event_id":"$1"}"#,
        r#"{"op":"shutdown"}"#,
        r#"{"op":"send","room":"Agents"}"#,
        r#"{"op":"read","room":"Agents","limit":1000}"#,
    ] {
        raw.say(line).await;
        assert_eq!(raw.refused().await.code, Code::BadRequest, "{line}");
    }
    // Not UTF-8: said, and the connection goes on.
    raw.writer.write_all(b"\xff\xfe{\n").await.unwrap();
    assert_eq!(raw.refused().await.code, Code::BadRequest);
    // An empty line is no request at all.
    raw.say("").await;
    raw.say(&Request::Rooms.line()).await;
    let header = proto::parse_header(&raw.line().await).unwrap().unwrap();
    assert_eq!(header["count"], 1);
    match proto::parse_item(&raw.line().await) {
        Some(Item::Room(room)) => assert_eq!(room.id, ROOM),
        _ => panic!("not a room"),
    }
    assert!(fake.asked_nothing());
    fake.stop().await;
}

#[tokio::test]
async fn a_line_that_is_too_long_is_refused_and_the_connection_closed() {
    let mut fake = Fake::ready("long", quick()).await;
    let Raw {
        mut lines,
        mut writer,
    } = Raw::open(&fake.socket).await;
    // Never a line end: `serve` must not wait for one, nor keep what comes.
    let writing = tokio::spawn(async move {
        let chunk = [b'x'; 8192];
        for _ in 0..64 {
            if writer.write_all(&chunk).await.is_err() {
                break;
            }
        }
        writer
    });
    let line = tokio::time::timeout(Duration::from_secs(10), lines.next(None, None))
        .await
        .expect("an answer in time")
        .unwrap();
    let Read::Line(line) = line else {
        panic!("not a line: {line:?}");
    };
    match proto::parse_header(&line) {
        Some(Err(refusal)) => assert_eq!(refusal.code, Code::TooLong),
        _ => panic!("not a refusal: {line}"),
    }
    let end = tokio::time::timeout(Duration::from_secs(10), lines.next(None, None))
        .await
        .expect("the connection ends in time");
    assert!(matches!(end, Ok(Read::Eof) | Err(_)), "{end:?}");
    drop(writing.await);
    // A request of exactly the largest size is still read (and refused for what it
    // says, not for its length).
    let mut raw = Raw::open(&fake.socket).await;
    let frame = r#"{"op":"nothing","pad":""}"#.len();
    let padded = format!(
        r#"{{"op":"nothing","pad":"{}"}}"#,
        "p".repeat(proto::MAX_REQUEST_LINE - frame)
    );
    assert_eq!(padded.len(), proto::MAX_REQUEST_LINE);
    raw.say(&padded).await;
    assert_eq!(raw.refused().await.code, Code::BadRequest);
    assert!(fake.asked_nothing());
    fake.stop().await;
}

#[tokio::test]
async fn a_line_that_is_not_finished_and_a_silent_connection_are_closed() {
    let limits = Limits {
        line: Duration::from_millis(500),
        idle: Duration::from_millis(600),
        ..quick()
    };
    let mut fake = Fake::ready("half", limits).await;
    // Half a request, and then nothing.
    let mut raw = Raw::open(&fake.socket).await;
    raw.writer.write_all(br#"{"op":"roo"#).await.unwrap();
    let began = std::time::Instant::now();
    assert_eq!(raw.refused().await.code, Code::Timeout);
    assert_eq!(raw.hear().await, Read::Eof);
    assert!(began.elapsed() < Duration::from_secs(5));
    // Nothing at all: closed without a word.
    let mut raw = Raw::open(&fake.socket).await;
    let began = std::time::Instant::now();
    assert_eq!(raw.hear().await, Read::Eof);
    assert!(began.elapsed() >= Duration::from_millis(500));
    // A stream is not closed for being silent, but ends when the listener speaks.
    let mut raw = Raw::open(&fake.socket).await;
    raw.say(&Request::Listen { room: ROOM.into() }.line()).await;
    assert!(matches!(fake.asked().await, AgentCmd::Watch { .. }));
    fake.watched(Vec::new());
    assert!(matches!(
        proto::parse_header(&raw.line().await),
        Some(Ok(_))
    ));
    tokio::time::sleep(Duration::from_millis(1200)).await;
    fake.watched(vec![message("$1", ANN, "still listening")]);
    assert!(matches!(
        proto::parse_item(&raw.line().await),
        Some(Item::Message(_))
    ));
    raw.say(&Request::Rooms.line()).await;
    assert_eq!(raw.hear().await, Read::Eof);
    fake.stop().await;
}

#[tokio::test]
async fn without_a_session_serve_does_not_start_and_tries_no_login() {
    for (name, event) in [
        ("nologin", Some(MatrixEvent::NeedLogin { reason: None })),
        (
            "damaged",
            Some(MatrixEvent::NeedLogin {
                reason: Some("The saved session file is damaged".into()),
            }),
        ),
        (
            "locked",
            Some(MatrixEvent::Blocked {
                hold: crate::matrix::Hold::Keyring,
                reason: "System keyring is locked.".into(),
            }),
        ),
        (
            "unusable",
            Some(MatrixEvent::Blocked {
                hold: crate::matrix::Hold::Unusable,
                reason: "The saved session file is damaged".into(),
            }),
        ),
        (
            "reauth",
            Some(MatrixEvent::NeedReauth {
                target: crate::matrix::ReauthTarget {
                    homeserver: "https://example.org".into(),
                    user_id: BOT.into(),
                    device_id: "DEVICE".into(),
                    kind: crate::matrix::ReauthKind::Password,
                    client_id: None,
                },
                reason: "expired".into(),
            }),
        ),
        ("gone", None),
    ] {
        let dir = Dir::new(name);
        let socket = dir.path().join("run").join("t.sock");
        let (matrix, mut commands) = MatrixHandle::for_test();
        let (events, received) = crate::matrix::matrix_event_channel();
        let expected = match event {
            Some(MatrixEvent::Blocked { hold, reason }) => {
                events.send(MatrixEvent::Blocked { hold, reason }).unwrap();
                End::Held(hold)
            }
            Some(event) => {
                events.send(event).unwrap();
                End::NeedLogin
            }
            None => End::WorkerGone,
        };
        drop(events);
        let outcome = Served::begin(matrix, received, &socket, quick()).await;
        match outcome {
            Err(StartError::Session(end)) => assert_eq!(end, expected, "{name}"),
            Err(other) => panic!("{name}: {other:?}"),
            Ok(_) => panic!("{name}: serve started without a session"),
        }
        // The worker is told to stop, and nothing else: no login is ever tried.
        assert!(
            matches!(commands.try_recv(), Ok(MatrixCmd::Shutdown)),
            "{name}"
        );
        assert!(commands.try_recv().is_err(), "{name}");
        // No socket was made, nor its folder.
        assert!(!socket.parent().unwrap().exists(), "{name}");
    }
    let told = End::NeedLogin.message("bot");
    assert!(told.contains("matrix-rat --profile bot"), "{told}");
    assert!(told.contains("matrix-rat --profile bot serve"), "{told}");
}

#[tokio::test]
async fn a_socket_that_cannot_be_made_stops_the_worker() {
    let dir = Dir::new("nosock");
    // A file where the socket's folder should be.
    std::fs::write(dir.path().join("run"), "in the way").unwrap();
    let socket = dir.path().join("run").join("t.sock");
    let (matrix, mut commands) = MatrixHandle::for_test();
    let (events, received) = crate::matrix::matrix_event_channel();
    events
        .send(MatrixEvent::LoggedIn {
            user_id: BOT.into(),
        })
        .unwrap();
    let outcome = Served::begin(matrix, received, &socket, quick()).await;
    assert!(matches!(outcome, Err(StartError::Socket(_))));
    assert!(matches!(commands.try_recv(), Ok(MatrixCmd::Shutdown)));
}

#[tokio::test]
async fn when_the_session_ends_everyone_is_told_and_stopping_removes_the_socket() {
    let mut fake = Fake::ready("ends", quick()).await;
    let mut listener = listening(&mut fake, Vec::new()).await;
    let mut conn = Conn::open(&fake.socket).await.unwrap();
    let (sent, ()) = tokio::join!(conn.send(ROOM, "hello", None), async {
        assert!(matches!(fake.asked().await, AgentCmd::Send { .. }));
        // The server no longer takes the session.
        fake.tell(MatrixEvent::NeedLogin {
            reason: Some("Your session has expired".into()),
        });
    });
    assert_eq!(refusal(sent).code, Code::Stopping);
    // The listener is told that this is the end, in so many words.
    match next(&mut listener).await {
        Err(ClientError::Refused(refusal)) => assert_eq!(refusal.code, Code::Stopping),
        other => panic!("{other:?}"),
    }
    let mut served = fake.served.take().unwrap();
    let end = tokio::time::timeout(Duration::from_secs(5), served.ended())
        .await
        .expect("serve notices the end of the session");
    assert_eq!(end, End::NeedLogin);
    // Asked again, it says the same.
    assert_eq!(served.ended().await, End::NeedLogin);
    assert!(fake.socket.exists());
    served.stop().await;
    assert!(
        !fake.socket.exists(),
        "the socket is removed on the way out"
    );
    assert!(matches!(
        Conn::open(&fake.socket).await,
        Err(ClientError::NotRunning)
    ));
    // The worker is told to stop, as the app tells it on quitting; it was never
    // asked to log in again.
    let mut last = None;
    while let Ok(command) = fake.commands.try_recv() {
        assert!(
            matches!(command, MatrixCmd::Agent(_) | MatrixCmd::Shutdown),
            "{}",
            command.describe()
        );
        last = Some(command);
    }
    assert!(matches!(last, Some(MatrixCmd::Shutdown)));
}

#[tokio::test]
async fn stopping_closes_the_connections_and_removes_the_socket() {
    let mut fake = Fake::ready("stop", quick()).await;
    let mut conn = Conn::open(&fake.socket).await.unwrap();
    conn.rooms().await.unwrap();
    let socket = fake.socket.clone();
    assert!(socket.exists());
    fake.stop().await;
    assert!(!socket.exists());
    assert!(conn.rooms().await.is_err());
    assert!(matches!(
        Conn::open(&socket).await,
        Err(ClientError::NotRunning)
    ));
    assert!(matches!(fake.commands.try_recv(), Ok(MatrixCmd::Shutdown)));
    assert!(fake.commands.try_recv().is_err());
}

#[tokio::test]
async fn a_session_that_starts_again_is_watched_again_and_tells_only_what_is_new() {
    let mut fake = Fake::ready("again", quick()).await;
    let old = message("$old", ANN, "before");
    let mut listener = listening(&mut fake, vec![old.clone()]).await;
    let first = message("$first", ANN, "one");
    fake.watched(vec![old.clone(), first.clone()]);
    assert_eq!(next(&mut listener).await.unwrap(), first);

    // A send is on its way when the worker starts its session again (after an error).
    let mut conn = Conn::open(&fake.socket).await.unwrap();
    let (sent, ()) = tokio::join!(conn.send(ROOM, "hello", None), async {
        assert!(matches!(fake.asked().await, AgentCmd::Send { .. }));
        fake.tell(MatrixEvent::LoggedIn {
            user_id: BOT.into(),
        });
    });
    let refused = refusal(sent);
    assert_eq!(refused.code, Code::Failed);
    assert!(
        refused.message.contains("may or may not"),
        "{}",
        refused.message
    );
    // The room is asked for again, and what was told before is not told again.
    match fake.asked().await {
        AgentCmd::Watch { room_id } => assert_eq!(room_id, ROOM),
        other => panic!("not a watch: {other:?}"),
    }
    let second = message("$second", ANN, "two");
    fake.watched(vec![old, first, second.clone()]);
    assert_eq!(next(&mut listener).await.unwrap(), second);
    fake.stop().await;
}

/// A session that starts again before the first sync is through: what the room held
/// is noted from what the new session's watch tells first, not from what the old one
/// told, and what the new session missed meanwhile is not news either.
#[tokio::test]
async fn a_session_that_starts_again_before_the_first_sync_tells_nothing_it_missed() {
    let mut fake = Fake::start("early", quick()).await;
    fake.tell(MatrixEvent::Rooms(vec![room(ROOM, ROOM_NAME)]));
    let socket = fake.socket.clone();
    let listening =
        tokio::spawn(async move { Conn::open(&socket).await.unwrap().listen(ROOM).await });
    assert!(matches!(fake.asked().await, AgentCmd::Watch { .. }));
    let old = message("$old", ANN, "before");
    fake.watched(vec![old.clone()]);
    fake.tell(MatrixEvent::LoggedIn {
        user_id: BOT.into(),
    });
    assert!(matches!(fake.asked().await, AgentCmd::Watch { .. }));
    // The new session's first sync is through before its watch has told anything.
    fake.tell(MatrixEvent::CaughtUp);
    let missed = message("$missed", ANN, "while away");
    fake.watched(vec![old.clone(), missed.clone()]);
    let mut listener = listening.await.unwrap().unwrap();
    let new = message("$new", ANN, "hello");
    fake.watched(vec![old, missed, new.clone()]);
    assert_eq!(next(&mut listener).await.unwrap(), new);
    fake.stop().await;
}

#[tokio::test]
async fn a_watched_room_that_is_left_or_cannot_be_followed_ends_its_streams() {
    let mut fake = Fake::ready("left", quick()).await;
    // The worker cannot follow the room.
    let socket = fake.socket.clone();
    let asking = tokio::spawn(async move { Conn::open(&socket).await.unwrap().listen(ROOM).await });
    assert!(matches!(fake.asked().await, AgentCmd::Watch { .. }));
    fake.tell(MatrixEvent::Agent(AgentEvent::WatchEnded {
        room_id: ROOM.into(),
        reason: "could not open\u{7} the room's messages".into(),
    }));
    let refused = refusal(asking.await.unwrap());
    assert_eq!(refused.code, Code::Failed);
    assert_eq!(refused.message, "could not open the room's messages");

    // The account is taken out of the room while someone listens.
    let mut listener = listening(&mut fake, Vec::new()).await;
    fake.tell(MatrixEvent::Rooms(Vec::new()));
    match next(&mut listener).await {
        Err(ClientError::Refused(refusal)) => assert_eq!(refusal.code, Code::NotFound),
        other => panic!("{other:?}"),
    }
    assert!(matches!(fake.asked().await, AgentCmd::Unwatch { .. }));
    // And it cannot be listened to any more.
    let again = Conn::open(&fake.socket).await.unwrap().listen(ROOM).await;
    assert_eq!(refusal(again).code, Code::NotFound);
    fake.stop().await;
}

/// Stopping (a signal) is told to everyone who is connected before the connections
/// are closed: nobody is left with a connection that just ends.
#[tokio::test]
async fn stopping_tells_those_who_wait_and_those_who_listen() {
    let mut fake = Fake::ready("told", quick()).await;
    let mut listener = listening(&mut fake, Vec::new()).await;
    let mut asking = Conn::open(&fake.socket).await.unwrap();
    let mut idle = Conn::open(&fake.socket).await.unwrap();
    idle.rooms().await.unwrap();
    let socket = fake.socket.clone();
    let began = std::time::Instant::now();
    let (sent, ()) = tokio::join!(asking.send(ROOM, "hello", None), async {
        // The worker has the send and never answers it; then `serve` is stopped.
        assert!(matches!(fake.asked().await, AgentCmd::Send { .. }));
        fake.stop().await;
    });
    assert_eq!(refusal(sent).code, Code::Stopping);
    match next(&mut listener).await {
        Err(ClientError::Refused(refusal)) => assert_eq!(refusal.code, Code::Stopping),
        other => panic!("{other:?}"),
    }
    // Nobody was waited for longer than it took to tell them.
    assert!(
        began.elapsed() < Duration::from_secs(2),
        "{:?}",
        began.elapsed()
    );
    // A connection on which nothing was being asked is closed without a word.
    assert!(idle.rooms().await.is_err());
    assert!(!socket.exists());
    assert!(matches!(
        Conn::open(&socket).await,
        Err(ClientError::NotRunning)
    ));
}

/// A `Served` that is dropped without being stopped leaves nothing running behind a
/// socket whose file is gone.
#[tokio::test]
async fn a_serve_that_is_dropped_leaves_nothing_running() {
    let mut fake = Fake::ready("dropped", quick()).await;
    let mut conn = Conn::open(&fake.socket).await.unwrap();
    conn.rooms().await.unwrap();
    let mut listener = listening(&mut fake, Vec::new()).await;
    drop(fake.served.take());
    assert!(!fake.socket.exists());
    // The connections are cut off...
    assert!(conn.rooms().await.is_err());
    assert!(next(&mut listener).await.is_err());
    // ...and the hub is gone: with it the last handle to the worker, which is how a
    // worker learns that it has to end.
    let gone = async {
        while let Some(command) = fake.commands.recv().await {
            assert!(
                matches!(command, MatrixCmd::Agent(_)),
                "{}",
                command.describe()
            );
        }
    };
    tokio::time::timeout(Duration::from_secs(5), gone)
        .await
        .expect("the hub lets go of the worker");
}

/// A message is told again when its sender is trusted differently: what a client
/// did not take as the user's word it may take now, and the other way round.
#[tokio::test]
async fn a_message_whose_sender_becomes_verified_is_told_again() {
    use crate::agent::testing::doubted;
    let mut fake = Fake::ready("trust", quick()).await;
    let unverified = doubted("$1", ANN, "yes", None, "unverified_identity");
    let mut listener = listening(&mut fake, Vec::new()).await;
    fake.watched(vec![unverified.clone()]);
    assert_eq!(next(&mut listener).await.unwrap(), unverified);
    let verified = message("$1", ANN, "yes");
    fake.watched(vec![verified.clone()]);
    let told = next(&mut listener).await.unwrap();
    assert_eq!(told, verified);
    assert!(told.verified && told.untrusted.is_none());
    fake.watched(vec![unverified.clone()]);
    assert_eq!(next(&mut listener).await.unwrap(), unverified);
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

#[test]
fn only_a_missing_login_ends_as_one() {
    let need = End::NeedLogin.into_error("bot");
    assert!(need.is::<NeedLogin>());
    assert_eq!(need.to_string(), End::NeedLogin.message("bot"));
    assert_eq!(exit_code(&need), Some(78));
    let gone = End::WorkerGone.into_error("bot");
    assert!(!gone.is::<NeedLogin>());
    assert_eq!(gone.to_string(), End::WorkerGone.message("bot"));
    assert_eq!(exit_code(&gone), None);
}

/// A session that could not be opened just now (a keyring still locked after boot, a
/// store that could not be read) is no missing login: `serve` ends with 75, which a
/// service that restarts on failure starts again, and says what is in the way (C8-6).
/// One that cannot be used as it is, or a newer matrix-rat's, still needs a person: 78.
#[test]
fn a_session_held_back_for_now_ends_as_a_temporary_failure_that_names_its_cause() {
    use crate::matrix::Hold;
    let locked = End::Held(Hold::Keyring).into_error("bot");
    assert_eq!(exit_code(&locked), Some(EXIT_TEMPORARY));
    assert_eq!(EXIT_TEMPORARY, 75);
    let told = locked.to_string();
    assert!(told.contains("keyring"), "{told}");
    // Also when it holds no entry: a keyring not unlocked yet can look empty.
    assert!(told.contains("holds no entry for the session"), "{told}");
    assert!(told.contains("matrix-rat --profile bot serve"), "{told}");
    let unread = End::Held(Hold::Unreadable).into_error("bot");
    assert_eq!(exit_code(&unread), Some(75));
    assert!(unread.to_string().contains("could not be read"));
    for hold in [Hold::Unusable, Hold::Newer] {
        let held = End::Held(hold).into_error("bot");
        assert_eq!(exit_code(&held), Some(EXIT_NEED_LOGIN), "{hold:?}");
        assert!(held.to_string().contains(hold.cause()), "{hold:?}");
    }
    assert!(
        End::Held(Hold::Newer)
            .message("bot")
            .contains("newer matrix-rat")
    );
    // Their Debug names no profile.
    let not_now = NotNow(End::Held(Hold::Keyring).message("secret-profile"));
    assert_eq!(format!("{not_now:?}"), "NotNow");
    let need = NeedLogin(End::NeedLogin.message("secret-profile"));
    assert_eq!(format!("{need:?}"), "NeedLogin");
}

/// Terminal N1: connection tasks spawned via `connections.spawn` inside `accept` execute
/// inside `crash::scope_survivable_task` so a survived connection panic never latches the
/// process's fatal crash note.
#[tokio::test]
async fn accepted_connections_run_inside_survivable_task_scope() {
    assert!(!crate::crash::is_survivable_task_for_test());
    let mut fake = Fake::start("serve-survivable", quick()).await;
    fake.tell(MatrixEvent::Rooms(vec![room(ROOM, ROOM_NAME)]));
    let _ = Conn::open(&fake.socket)
        .await
        .unwrap()
        .rooms()
        .await
        .unwrap();
    assert!(
        fake.served.as_ref().unwrap().saw_survivable(),
        "serve connections.spawn must wrap connection tasks in crash::scope_survivable_task"
    );
    fake.stop().await;
}

/// When the worker crashes (`MatrixEvent::WorkerCrashed`) or its event channel ends
/// unexpectedly (`None`), `serve` notifies active listeners and pending requests with
/// `Code::Stopping` (never `Code::TooSlow`) and returns `End::WorkerGone` (`A7-6`, `A4-1`).
#[tokio::test]
async fn worker_crashed_and_eof_refuse_listeners_and_requests_with_stopping() {
    for send_crash_event in [true, false] {
        let (matrix, _commands) = MatrixHandle::for_test();
        let (events_tx, events_rx) = crate::matrix::matrix_event_channel();
        let (_closing, closed) = watch::channel(false);
        let (mut hub, handle) = Hub::new(matrix, events_rx, quick(), closed);

        events_tx
            .send(MatrixEvent::LoggedIn {
                user_id: "@bot:example.org".into(),
            })
            .unwrap();
        events_tx
            .send(MatrixEvent::Rooms(vec![room(ROOM, ROOM_NAME)]))
            .unwrap();
        events_tx.send(MatrixEvent::CaughtUp).unwrap();

        let hub_task = tokio::spawn(async move {
            hub.logged_in().await.unwrap();
            hub.run().await
        });

        // Start a listener and wait for its baseline so it is live when the worker dies.
        let listen_fut = tokio::spawn({
            let handle = handle.clone();
            async move { handle.listen(ROOM.to_owned()).await }
        });
        // Feed baseline watch snapshot so `listen` completes.
        tokio::time::sleep(Duration::from_millis(20)).await;
        events_tx
            .send(MatrixEvent::Agent(AgentEvent::Watched {
                room_id: ROOM.into(),
                messages: Vec::new(),
            }))
            .unwrap();
        let mut listener = listen_fut.await.unwrap().expect("listener started");

        // Also put an in-flight read request on the hub.
        let read_fut = tokio::spawn({
            let handle = handle.clone();
            async move { handle.read(ROOM.to_owned(), 5).await }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;

        if send_crash_event {
            events_tx.send(MatrixEvent::WorkerCrashed).unwrap();
        }
        drop(events_tx);

        let end = hub_task.await.unwrap();
        assert_eq!(end, Some(End::WorkerGone));

        let read_res = read_fut.await.unwrap();
        let err = read_res.expect_err("in-flight read must fail with Stopping");
        assert_eq!(err.code, Code::Stopping);

        let heard = listener.news.recv().await;
        match heard {
            Some(News::End(refusal)) => assert_eq!(refusal.code, Code::Stopping),
            Some(News::Message(_)) => panic!("expected News::End(Code::Stopping), got Message"),
            Some(News::Changed(_)) => panic!("expected News::End(Code::Stopping), got Changed"),
            Some(News::Gap) => panic!("expected News::End(Code::Stopping), got Gap"),
            None => panic!("expected News::End(Code::Stopping), got channel close"),
        }
    }
}
