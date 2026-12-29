use std::time::Duration;

use crate::agent::client::Conn;
use crate::agent::proto::Code;
use crate::agent::serve::tests::refusal;
use crate::agent::testing::{Fake, ROOM, ROOM_NAME, quick, room};
use crate::matrix::{AgentCmd, AgentEvent, MatrixEvent, RoomCategory};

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
