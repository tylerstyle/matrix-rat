use std::time::Duration;

use matrix_sdk::RoomState;
use matrix_sdk::ruma::RoomId;
use tokio::sync::mpsc::unbounded_channel;

use super::*;
use crate::matrix::left::LeftRooms;
use crate::matrix::left::testing::Server;

mod door;

pub(in crate::matrix) fn agent_of(
    client: Client,
    left: &LeftRooms,
) -> (Agent, crate::matrix::MatrixEventRx) {
    let (events, received) = crate::matrix::matrix_event_channel();
    let (_, ignored) = watch::channel(IgnoredSet::default());
    (
        Agent::new(client, events, ignored, left.clone(), Metadata::Keep),
        received,
    )
}

pub(in crate::matrix) async fn next(events: &mut crate::matrix::MatrixEventRx) -> AgentEvent {
    let event = tokio::time::timeout(Duration::from_secs(20), events.recv())
        .await
        .expect("an answer in time")
        .expect("the agent is alive");
    match event {
        MatrixEvent::Agent(event) => event,
        other => panic!("not an agent event: {other:?}"),
    }
}

#[test]
fn commands_and_events_name_no_room_no_event_and_no_reason() {
    let key = || Some(RetryKey::parse("key", "launch-codes").unwrap());
    let file = || FileToSend {
        name: "launch codes.pdf".into(),
        bytes: b"codes".to_vec(),
        signature: Some("[launcher] ".into()),
        caption: Some("[launcher] the launch codes".into()),
        reply_to: Some("$one:example.org".into()),
        key: key(),
        place: std::sync::Arc::new(tokio::sync::Semaphore::new(1))
            .try_acquire_owned()
            .unwrap(),
    };
    let commands = [
        AgentCmd::Send {
            request: 1,
            room_id: "!room:example.org".into(),
            text: "the launch codes".into(),
            key: key(),
        },
        AgentCmd::Read {
            request: 2,
            room_id: "!room:example.org".into(),
            limit: 20,
        },
        AgentCmd::Watch {
            room_id: "!room:example.org".into(),
        },
        AgentCmd::Unwatch {
            room_id: "!room:example.org".into(),
        },
        AgentCmd::Reply {
            request: 3,
            room_id: "!room:example.org".into(),
            event_id: "$one:example.org".into(),
            text: "the launch codes".into(),
            key: key(),
        },
        AgentCmd::Page {
            request: 4,
            room_id: "!room:example.org".into(),
            before: "$one:example.org".into(),
            limit: 20,
        },
        AgentCmd::Edit {
            request: 5,
            room_id: "!room:example.org".into(),
            event_id: "$one:example.org".into(),
            signature: "[launcher] ".into(),
            text: "[launcher] the launch codes".into(),
            key: key(),
        },
        AgentCmd::React {
            request: 6,
            room_id: "!room:example.org".into(),
            event_id: "$one:example.org".into(),
            key: "launch".into(),
        },
        AgentCmd::Find {
            request: 7,
            room_id: "!room:example.org".into(),
            event_id: "$one:example.org".into(),
        },
        AgentCmd::Fetch {
            request: 8,
            file: HeldFile::for_test("codes"),
        },
        AgentCmd::GiveUp { request: 8 },
        AgentCmd::Upload {
            request: 9,
            room_id: "!room:example.org".into(),
            file: Box::new(file()),
        },
    ];
    let shown: Vec<String> = commands.iter().map(|c| format!("{c:?}")).collect();
    assert_eq!(
        shown,
        [
            "Send(request 1)",
            "Read(request 2, limit 20)",
            "Watch",
            "Unwatch",
            "Reply(request 3)",
            "Page(request 4, limit 20)",
            "Edit(request 5)",
            "React(request 6)",
            "Find(request 7)",
            "Fetch(request 8)",
            "GiveUp(request 8)",
            "Upload(request 9, 5 bytes)",
        ]
    );
    assert_eq!(
        commands[1].shown(true),
        "Read(request 2, !room:example.org, limit 20)"
    );
    let message = Msg {
        event_id: "$one:example.org".into(),
        sender: "@ann:example.org".into(),
        sender_name: "Ann".into(),
        timestamp_ms: 1,
        kind: "text".into(),
        body: "the launch codes".into(),
        edited: false,
        own: false,
        truncated: false,
        hidden_characters: false,
        warning: None,
        verified: true,
        untrusted: None,
        reply_to: None,
        media: None,
        reactions: Vec::new(),
    };
    let found = Found {
        message: message.clone(),
        name: Some("launch codes.pdf".into()),
        file: Ok(HeldFile::for_test("codes")),
    };
    let shown = format!("{found:?} {:?} {:?}", HeldFile::for_test("codes"), file());
    for private in ["launch", "codes", "example.org", "Ann", "aWF6"] {
        assert!(!shown.contains(private), "{shown}");
    }
    let events = [
        AgentEvent::Sent {
            request: 1,
            result: Ok("$sent:example.org".into()),
        },
        AgentEvent::Sent {
            request: 1,
            result: Err("#garden:example.org refused".into()),
        },
        AgentEvent::Read {
            request: 2,
            result: Ok(Page {
                messages: vec![message.clone()],
                start: false,
                next: Some("$codes:example.org".into()),
            }),
        },
        AgentEvent::Read {
            request: 2,
            result: Err("#garden:example.org refused".into()),
        },
        AgentEvent::Watched {
            room_id: "!room:example.org".into(),
            messages: vec![message],
        },
        AgentEvent::WatchEnded {
            room_id: "!room:example.org".into(),
            reason: "#garden:example.org is gone".into(),
        },
        AgentEvent::Reacted {
            request: 3,
            result: Ok(true),
        },
        AgentEvent::Reacted {
            request: 3,
            result: Err("#garden:example.org refused".into()),
        },
        AgentEvent::Found {
            request: 4,
            result: Ok(Box::new(found)),
        },
        AgentEvent::Found {
            request: 4,
            result: Err("#garden:example.org refused".into()),
        },
        AgentEvent::Fetched {
            request: 5,
            result: Ok(b"the launch codes".to_vec()),
        },
        AgentEvent::Fetched {
            request: 5,
            result: Err("#garden:example.org refused".into()),
        },
    ];
    let shown: Vec<String> = events.iter().map(|e| format!("{e:?}")).collect();
    assert_eq!(
        shown,
        [
            "Sent(request 1, ok: true)",
            "Sent(request 1, ok: false)",
            "Read(request 2, 1 messages)",
            "Read(request 2, ok: false)",
            "Watched(1 messages)",
            "WatchEnded",
            "Reacted(request 3, ok: true)",
            "Reacted(request 3, ok: false)",
            "Found(request 4, ok: true)",
            "Found(request 4, ok: false)",
            "Fetched(request 5, 16 bytes)",
            "Fetched(request 5, ok: false)",
        ]
    );
    assert_eq!(
        events[5].shown(true),
        "WatchEnded(!room:example.org, #garden:example.org is gone)"
    );
    assert_eq!(
        events[0].shown(true),
        "Sent(request 1, ok: true, $sent:example.org)"
    );
}

#[test]
fn every_doubt_about_a_sender_has_its_word() {
    let words: Vec<&str> = [
        Shield::UnverifiedDevice,
        Shield::IdentityChanged,
        Shield::SenderMismatch,
        Shield::NotEncrypted,
        Shield::Unconfirmed,
    ]
    .into_iter()
    .map(warning)
    .collect();
    assert_eq!(
        words,
        [
            "unverified_device",
            "identity_changed",
            "sender_mismatch",
            "not_encrypted",
            "unconfirmed"
        ]
    );
}

/// The strict judgement, branch by branch: only an encrypted message from a
/// verified user's cross-signed device, with a key from that device, passes.
#[test]
fn only_a_verified_sender_passes_the_strict_judgement() {
    use VerificationLevel as Level;
    let unverified = VerificationState::Unverified;
    let verified = VerificationState::Verified;
    assert_eq!(strict_doubt("text", Some(&verified), false), None);
    for kind in ["notice", "emote", "image", "file", "poll", "other"] {
        assert_eq!(strict_doubt(kind, Some(&verified), false), None, "{kind}");
    }
    // Not encrypted: a room without encryption, or sent in the clear.
    assert_eq!(strict_doubt("text", None, false), Some("not_encrypted"));
    // Every way of not being verified, the one the app does not show included.
    for (level, why) in [
        (Level::UnverifiedIdentity, "unverified_identity"),
        (Level::VerificationViolation, "identity_changed"),
        (Level::UnsignedDevice, "unverified_device"),
        (
            Level::None(DeviceLinkProblem::MissingDevice),
            "unverified_device",
        ),
        (
            Level::None(DeviceLinkProblem::InsecureSource),
            "unconfirmed",
        ),
        (Level::MismatchedSender, "sender_mismatch"),
    ] {
        let state = unverified(level);
        assert_eq!(strict_doubt("text", Some(&state), false), Some(why));
        assert_eq!(strict_doubt("text", Some(&state), true), Some(why));
    }
    // A key that someone else passed on is not the sender's own word for it.
    assert_eq!(
        strict_doubt("text", Some(&verified), true),
        Some("unconfirmed")
    );
    // What could not be read and what was deleted says nothing, whoever sent it.
    for state in [None, Some(&verified)] {
        assert_eq!(
            strict_doubt("undecryptable", state, false),
            Some("undecryptable")
        );
        assert_eq!(strict_doubt("redacted", state, false), Some("redacted"));
    }
}

/// A text is sent with the app's Markdown, and a leading slash is text.
#[test]
fn a_text_is_sent_with_markdown_and_without_slash_commands() {
    let sent = |text: &str| match content_of(text).expect("a message").msgtype {
        MessageType::Text(text) => (text.body, text.formatted.map(|html| html.body)),
        other => panic!("not a text: {other:?}"),
    };
    let (body, html) = sent("**done** with /etc/hosts");
    assert_eq!(body, "**done** with /etc/hosts");
    let html = html.expect("formatted");
    assert!(html.contains("<strong>done</strong>"), "{html}");
    // Not an emote, and not refused as an unknown command.
    assert_eq!(sent("/me waves").0, "/me waves");
    assert_eq!(sent("/unknown thing").0, "/unknown thing");
    assert_eq!(sent("plain words"), ("plain words".to_owned(), None));
}

/// Only a room the account is in is sent to, read or watched: not one it was
/// invited to (nothing here accepts an invitation), not one it left, not one it
/// does not know, and nothing that is not a room id.
#[tokio::test]
async fn a_room_the_account_is_not_in_is_refused() {
    use matrix_sdk::ruma::room_id;

    let (joined, gone, invited) = (
        room_id!("!joined:localhost"),
        room_id!("!gone:localhost"),
        room_id!("!invited:localhost"),
    );
    let server = Server {
        joined: vec![joined.as_str(), gone.as_str()],
        invited: vec![invited.as_str()],
        ..Server::default()
    };
    let seen = server.seen.clone();
    let client = server.client().await;
    let left = LeftRooms::default();
    left.mark(gone);
    let (mut agent, mut events) = agent_of(client.clone(), &left);
    let before = seen.lock().unwrap().len();

    for (request, room) in [
        gone.as_str(),
        invited.as_str(),
        "!unknown:localhost",
        "Agents",
        "",
    ]
    .into_iter()
    .enumerate()
    {
        let request = request as u64;
        agent.handle(AgentCmd::Send {
            request,
            room_id: room.to_owned(),
            text: "hello".into(),
            key: None,
        });
        match next(&mut events).await {
            AgentEvent::Sent {
                request: answered,
                result: Err(_),
            } => assert_eq!(answered, request),
            other => panic!("sending to {room:?} was not refused: {other:?}"),
        }
        agent.handle(AgentCmd::Read {
            request,
            room_id: room.to_owned(),
            limit: 10,
        });
        match next(&mut events).await {
            AgentEvent::Read {
                request: answered,
                result: Err(_),
            } => assert_eq!(answered, request),
            other => panic!("reading {room:?} was not refused: {other:?}"),
        }
        agent.handle(AgentCmd::Watch {
            room_id: room.to_owned(),
        });
        match next(&mut events).await {
            AgentEvent::WatchEnded { room_id, .. } => assert_eq!(room_id, room),
            other => panic!("watching {room:?} was not refused: {other:?}"),
        }
    }
    assert!(agent.watchers.is_empty());
    // None of it reached the server: nothing was joined, sent or asked.
    let asked = seen.lock().unwrap()[before..].to_vec();
    assert!(asked.is_empty(), "{asked:?}");
    // The invitation is still an invitation.
    assert_eq!(
        client.get_room(invited).unwrap().state(),
        RoomState::Invited
    );
    agent.stop();
}

/// Watching and reading a joined room tells its messages and sends the server
/// nothing that marks the room as read (no receipt, no read marker, no typing).
#[tokio::test]
async fn watching_and_reading_a_room_sends_no_receipt() {
    use matrix_sdk::ruma::room_id;

    let room = room_id!("!joined:localhost");
    let server = Server {
        joined: vec![room.as_str()],
        ..Server::default()
    };
    let seen = server.seen.clone();
    let client = server.client().await;
    let left = LeftRooms::default();
    let (mut agent, mut events) = agent_of(client, &left);
    let before = seen.lock().unwrap().len();

    agent.handle(AgentCmd::Watch {
        room_id: room.to_string(),
    });
    match next(&mut events).await {
        AgentEvent::Watched { room_id, messages } => {
            assert_eq!(room_id, room.as_str());
            assert!(messages.len() <= WATCH_TAIL);
        }
        other => panic!("not watched: {other:?}"),
    }
    // Asked for twice, watched once.
    agent.handle(AgentCmd::Watch {
        room_id: room.to_string(),
    });
    assert_eq!(agent.watchers.len(), 1);

    agent.handle(AgentCmd::Read {
        request: 7,
        room_id: room.to_string(),
        limit: 5,
    });
    loop {
        match next(&mut events).await {
            AgentEvent::Read { request, result } => {
                assert_eq!(request, 7);
                assert!(result.expect("read").messages.len() <= 5);
                break;
            }
            // The watched room may have news meanwhile.
            AgentEvent::Watched { .. } => {}
            other => panic!("not read: {other:?}"),
        }
    }

    agent.handle(AgentCmd::Unwatch {
        room_id: room.to_string(),
    });
    assert!(agent.watchers.is_empty());
    agent.stop();

    let asked = seen.lock().unwrap()[before..].to_vec();
    for path in &asked {
        for forbidden in [
            "/receipt",
            "/read_markers",
            "/typing",
            "/join",
            "/leave",
            "/send/",
        ] {
            assert!(!path.contains(forbidden), "{forbidden} in {asked:?}");
        }
    }
}

/// The room of the tests below that run on a fake homeserver.
const SAID: &str = "!said:localhost";

/// A joined room whose messages are the texts `said` (each an event id, its sender
/// and what it says), on a fake homeserver that runs as long as it is kept.
async fn room_saying(said: &[(&str, &str, &str)]) -> (crate::matrix::spaces::fake::Server, Room) {
    let events: Vec<_> = said
        .iter()
        .zip(10u64..)
        .map(|((id, sender, body), at)| text_event(id, sender, body, at))
        .collect();
    room_holding(events).await
}

/// A text event `id` from `sender` that says `body`, sent at `at`.
fn text_event(id: &str, sender: &str, body: &str, at: u64) -> serde_json::Value {
    serde_json::json!({
        "type": "m.room.message", "event_id": id, "sender": sender,
        "origin_server_ts": at,
        "content": { "msgtype": "m.text", "body": body },
    })
}

/// A joined room whose timeline holds `events`, on a fake homeserver that runs as
/// long as it is kept.
async fn room_holding(
    events: Vec<serde_json::Value>,
) -> (crate::matrix::spaces::fake::Server, Room) {
    room_answering(events, Box::new(|_| None)).await
}

/// [`room_holding`], on a server where `answer` has the first say on every request.
async fn room_answering(
    events: Vec<serde_json::Value>,
    answer: crate::matrix::spaces::fake::Answer,
) -> (crate::matrix::spaces::fake::Server, Room) {
    use matrix_sdk::authentication::SessionTokens;
    use matrix_sdk::authentication::matrix::MatrixSession;
    use matrix_sdk::config::SyncSettings;
    use serde_json::json;

    use crate::matrix::spaces::fake;

    let create = json!({ "creator": fake::ME, "room_version": "10" });
    let room = json!({
        "state": { "events": [
            fake::state("m.room.create", "", create),
            fake::state("m.room.member", fake::ME, json!({ "membership": "join" })),
        ] },
        "timeline": { "events": events, "limited": false },
    });
    let server = fake::Server::answering(json!({ "join": { SAID: room } }), answer).await;
    let client = Client::builder()
        .homeserver_url(&server.url)
        .build()
        .await
        .unwrap();
    client
        .restore_session(matrix_sdk::AuthSession::Matrix(MatrixSession {
            meta: matrix_sdk::SessionMeta {
                user_id: fake::ME.try_into().unwrap(),
                device_id: "FAKE".into(),
            },
            tokens: SessionTokens {
                access_token: "token".into(),
                refresh_token: None,
            },
        }))
        .await
        .unwrap();
    client.sync_once(SyncSettings::default()).await.unwrap();
    let room = client.get_room(<&RoomId>::try_from(SAID).unwrap()).unwrap();
    (server, room)
}

/// The items of a timeline of a room that holds the texts `said` (each an event id
/// and what it says, all by the account itself), as the SDK shows them.
pub(in crate::matrix) async fn shown(said: &[(&str, &str)]) -> Vector<Arc<TimelineItem>> {
    let me = crate::matrix::spaces::fake::ME;
    let said: Vec<_> = said.iter().map(|(id, body)| (*id, me, *body)).collect();
    let (server, room) = room_saying(&said).await;
    let ids: Vec<&str> = said.iter().map(|(id, _, _)| *id).collect();
    shown_in(server, room, &ids).await
}

/// The items of the timeline of `room` once the events `ids` show in it.
async fn shown_in(
    _server: crate::matrix::spaces::fake::Server,
    room: Room,
    ids: &[&str],
) -> Vector<Arc<TimelineItem>> {
    let timeline = open(&room).await.unwrap();
    for _ in 0..500 {
        let items = timeline.items().await;
        let there = ids.iter().all(|id| {
            items.iter().any(|item| {
                item.as_event()
                    .and_then(|event| event.event_id())
                    .is_some_and(|event_id| event_id.as_str() == *id)
            })
        });
        if there {
            return items;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the messages did not show within five seconds");
}

/// The ids and texts of `messages`.
fn said(messages: &[Msg]) -> Vec<(&str, &str)> {
    messages
        .iter()
        .map(|message| (message.event_id.as_str(), message.body.as_str()))
        .collect()
}

#[tokio::test]
async fn a_message_the_timeline_shows_twice_is_told_once_as_it_is_now() {
    let before = shown(&[("$a", "first"), ("$b", "as it was")]).await;
    let after = shown(&[("$a", "first"), ("$b", "as it is now")]).await;
    // A batch shown twice, where only the trailing copy heard of the change.
    let mut items = before;
    items.extend(
        after
            .iter()
            .filter(|item| item.as_event().is_some())
            .cloned(),
    );
    let own = UserId::parse(crate::matrix::spaces::fake::ME).unwrap();
    let none = IgnoredSet::default();
    assert_eq!(
        said(&messages(&items, &own, &none, 10, &mut Repeats::default())),
        [("$a", "first"), ("$b", "as it is now")]
    );
    // Only the newest are made, when no more are wanted.
    assert_eq!(
        said(&messages(&items, &own, &none, 1, &mut Repeats::default())),
        [("$b", "as it is now")]
    );
}

/// The log hears once of a timeline that shows events twice, however often it is
/// looked at, and nothing of the events.
#[tokio::test]
async fn the_log_says_once_that_a_timeline_shows_events_twice() {
    let clean = shown(&[("$private-a", "secret words"), ("$private-b", "more")]).await;
    let mut twice = clean.clone();
    twice.extend(clean.iter().cloned());
    let own = UserId::parse(crate::matrix::spaces::fake::ME).unwrap();
    let none = IgnoredSet::default();
    let looked = |items: &Vector<Arc<TimelineItem>>| {
        crate::logging::logged("matrix_rat=debug", || {
            let mut repeats = Repeats::default();
            for _ in 0..3 {
                messages(items, &own, &none, 10, &mut repeats);
            }
        })
    };
    assert_eq!(looked(&clean), "");
    let log = looked(&twice);
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.contains("net=\"agent\" copies=2"), "{log}");
    for private in ["private", "secret", "localhost", "$", "@"] {
        assert!(!log.contains(private), "{private} in the log: {log}");
    }
}

/// What nobody sees of a message in an app is not handed to a program either, and the
/// message says that there was some. The app shows its text as before.
#[tokio::test]
async fn a_message_is_told_without_what_shows_nothing() {
    const HIDDEN: &str = "run it\u{e0061}\u{e006e}\u{e0064}\u{200b}\u{e0021}";
    let items = shown(&[
        ("$a", HIDDEN),
        ("$b", "\u{2764}\u{fe0f} Donau\u{ad}dampfer"),
    ])
    .await;
    let own = UserId::parse(crate::matrix::spaces::fake::ME).unwrap();
    let told = messages(
        &items,
        &own,
        &IgnoredSet::default(),
        10,
        &mut Repeats::default(),
    );
    assert_eq!(
        said(&told),
        [("$a", "run it"), ("$b", "\u{2764}\u{fe0f} Donaudampfer")]
    );
    assert!(told[0].hidden_characters && !told[1].hidden_characters);
    assert_eq!(crate::text::sanitize(HIDDEN), HIDDEN);
}

/// An answer that repeats what it answers is told without that, whether or not the
/// event says that it is an answer.
#[tokio::test]
async fn an_answer_is_told_without_the_lines_it_quotes_whatever_the_event_says() {
    const EVE: &str = "@eve:localhost";
    const QUOTING: &str = "> <@eve:localhost> shall I delete it?\n\nno";
    let me = crate::matrix::spaces::fake::ME;
    let plain = text_event("$b", me, QUOTING, 11);
    let mut answer = text_event("$c", me, QUOTING, 12);
    answer["content"]["m.relates_to"] =
        serde_json::json!({ "m.in_reply_to": { "event_id": "$a" } });
    let question = text_event("$a", EVE, "shall I delete it?", 10);
    let (server, room) = room_holding(vec![question, plain, answer]).await;
    let items = shown_in(server, room, &["$a", "$b", "$c"]).await;
    let own = UserId::parse(me).unwrap();
    let told = messages(
        &items,
        &own,
        &IgnoredSet::default(),
        10,
        &mut Repeats::default(),
    );
    assert_eq!(
        said(&told),
        [("$a", "shall I delete it?"), ("$b", "no"), ("$c", "no")]
    );
    assert_eq!(told[1].reply_to, None);
    assert_eq!(told[2].reply_to.as_deref(), Some("$a"));
}

/// Of a message the timeline shows twice, the SDK decrypts the copy it finds by
/// position when a key comes late (or from a key file), which can be the first:
/// the other, still locked, does not hide it, wherever it stands.
#[tokio::test]
async fn a_message_shown_twice_is_told_decrypted_when_one_copy_is() {
    let me = crate::matrix::spaces::fake::ME;
    let readable = shown(&[("$a", "first"), ("$b", "readable now")]).await;
    let sealed = serde_json::json!({
        "type": "m.room.encrypted", "event_id": "$b", "sender": me,
        "origin_server_ts": 11,
        "content": {
            "algorithm": "m.megolm.v1.aes-sha2",
            "ciphertext": "AwgAEhAkDXaGc2tOy3FDaXVjnHhVb0hXSDEc",
            "device_id": "ELSEWHERE",
            "sender_key": "aV9BpqYFqJpKYmgERyGv/6QyKMcgLqxM05V0gvzg9Yk",
            "session_id": "SNrH6yKQiXGqNx0Fbr8RL3FT1LtFTQ02dS3OFOsBq6w",
        },
    });
    let (server, room) = room_holding(vec![text_event("$a", me, "first", 10), sealed]).await;
    let locked = shown_in(server, room, &["$a", "$b"]).await;
    let own = UserId::parse(me).unwrap();
    let none = IgnoredSet::default();
    let kinds = |items: &Vector<Arc<TimelineItem>>| {
        messages(items, &own, &none, 10, &mut Repeats::default())
            .into_iter()
            .map(|message| (message.event_id, message.kind))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        kinds(&locked)[1],
        ("$b".to_owned(), "undecryptable".to_owned())
    );
    let events = |items: &Vector<Arc<TimelineItem>>| {
        items
            .iter()
            .filter(|item| item.as_event().is_some())
            .cloned()
            .collect::<Vec<_>>()
    };
    // Decrypted first, the trailing copy still locked; and the other way round.
    let mut first_decrypted = readable.clone();
    first_decrypted.extend(events(&locked));
    let mut last_decrypted = locked.clone();
    last_decrypted.extend(events(&readable));
    for items in [first_decrypted, last_decrypted] {
        assert_eq!(
            said(&messages(&items, &own, &none, 10, &mut Repeats::default())),
            [("$a", "first"), ("$b", "readable now")]
        );
        assert_eq!(kinds(&items)[1], ("$b".to_owned(), "text".to_owned()));
    }
}

/// A watched room is told when what its messages say changes, and not for every
/// change of its timeline.
#[tokio::test]
async fn a_watched_room_is_told_again_only_when_a_message_changed() {
    use matrix_sdk::ruma::OwnedUserId;

    const BOB: &str = "@bob:localhost";
    let (_server, room) = room_saying(&[("$a", BOB, "hello")]).await;
    let (events, mut told) = crate::matrix::matrix_event_channel();
    let (ignore, ignored) = watch::channel(IgnoredSet::default());
    let watching = tokio::spawn(watch_room(room, SAID.to_owned(), events, ignored));
    loop {
        match next(&mut told).await {
            AgentEvent::Watched { messages, .. } if !messages.is_empty() => {
                assert_eq!(said(&messages), [("$a", "hello")]);
                break;
            }
            AgentEvent::Watched { .. } => {}
            other => panic!("not watched: {other:?}"),
        }
    }
    // Someone who said nothing here is ignored: no message changes.
    let nobody: OwnedUserId = "@nobody:localhost".try_into().unwrap();
    ignore.send_replace(Arc::new([nobody.clone()].into()));
    let again = tokio::time::timeout(Duration::from_millis(500), told.recv()).await;
    assert!(again.is_err(), "told again although nothing changed");
    // The one who said something is: their message is gone.
    let bob: OwnedUserId = BOB.try_into().unwrap();
    ignore.send_replace(Arc::new([nobody, bob].into()));
    match next(&mut told).await {
        AgentEvent::Watched { messages, .. } => assert!(messages.is_empty()),
        other => panic!("not watched: {other:?}"),
    }
    watching.abort();
}

/// The last change before the changes end is told before the watch ends.
#[tokio::test]
async fn a_last_change_before_the_end_is_told() {
    let last = shown(&[("$a", "hello")]).await;
    let (_ignore, mut ignored) = watch::channel(IgnoredSet::default());
    let own = UserId::parse(crate::matrix::spaces::fake::ME).unwrap();
    let changes = futures::stream::iter([vec![VectorDiff::Reset { values: last }]]);
    let mut told = Vec::new();
    let tell = |messages| {
        told.push(messages);
        true
    };
    assert_eq!(
        follow(
            Vector::new(),
            changes,
            &own,
            &mut ignored,
            usize::MAX,
            Repeats::default(),
            tell
        )
        .await,
        Followed::Ended
    );
    let told: Vec<_> = told.iter().map(|messages| said(messages)).collect();
    assert_eq!(told, [vec![], vec![("$a", "hello")]]);
}

/// A timeline's changes keep a waker on every poll that finds nothing (eyeball's
/// `Subscriber` behind them): the turns of a watch for changes of the ignore list do
/// not reach them, and what they bring afterwards is still told.
#[tokio::test]
async fn a_watch_leaves_the_timeline_no_waker_for_turns_it_did_not_wake() {
    let last = shown(&[("$a", "hello")]).await;
    let (ignore, mut ignored) = watch::channel(IgnoredSet::default());
    let own = UserId::parse(crate::matrix::spaces::fake::ME).unwrap();
    let (giver, changes) = crate::wakers::testing::keeper();
    let mut told = Vec::new();
    let tell = |messages| {
        told.push(messages);
        true
    };
    let turns = async {
        for turn in 1..=50 {
            ignore.send_replace(IgnoredSet::default());
            // The watch takes its turn (one task: `join!` polls both).
            tokio::task::yield_now().await;
            assert!(
                giver.kept() <= 1,
                "the changes kept {} wakers after {turn} turns",
                giver.kept()
            );
        }
        giver.give(vec![VectorDiff::Reset { values: last }]);
        giver.end();
    };
    let (followed, ()) = tokio::join!(
        follow(
            Vector::new(),
            changes,
            &own,
            &mut ignored,
            usize::MAX,
            Repeats::default(),
            tell
        ),
        turns
    );
    assert_eq!(followed, Followed::Ended);
    let told: Vec<_> = told.iter().map(|messages| said(messages)).collect();
    assert_eq!(told, [vec![], vec![("$a", "hello")]]);
}

/// A timeline is kept to twice what it was opened with, and so much as can be
/// counted at most.
#[test]
fn a_timeline_is_kept_to_twice_what_it_was_opened_with() {
    assert_eq!(kept(2000, 10), 2000);
    assert_eq!(kept(2000, 1500), 3000);
    assert_eq!(kept(2000, usize::MAX), usize::MAX);
}

/// Of a timeline that holds more than a look takes in, only its newest part is
/// looked at: a look costs the same after weeks of a watch as on its first day.
#[tokio::test]
async fn only_the_newest_part_of_a_long_timeline_is_looked_at() {
    let event = |items: Vector<Arc<TimelineItem>>| {
        items
            .into_iter()
            .find(|item| item.as_event().is_some())
            .expect("an event")
    };
    let old = event(shown(&[("$old", "long ago")]).await);
    let new = event(shown(&[("$new", "now")]).await);
    let own = UserId::parse(crate::matrix::spaces::fake::ME).unwrap();
    let none = IgnoredSet::default();
    // A message, and after it the newest SCAN items (here one event shown over
    // and over, which counts once).
    let mut items = Vector::new();
    items.push_back(old.clone());
    for _ in 0..SCAN {
        items.push_back(new.clone());
    }
    assert_eq!(
        said(&messages(
            &items,
            &own,
            &none,
            WATCH_TAIL,
            &mut Repeats::default()
        )),
        [("$new", "now")]
    );
    // One item less after it, and it is among what is looked at.
    items.pop_back();
    assert_eq!(
        said(&messages(
            &items,
            &own,
            &none,
            WATCH_TAIL,
            &mut Repeats::default()
        )),
        [("$old", "long ago"), ("$new", "now")]
    );
}

/// A watched timeline that has grown beyond what a watch keeps is let go of: what
/// it held then is told, and what else came is not taken in (the new timeline
/// has it).
#[tokio::test]
async fn a_timeline_that_has_grown_beyond_what_a_watch_keeps_is_let_go_of() {
    let item = shown(&[("$a", "hello")])
        .await
        .into_iter()
        .find(|item| item.as_event().is_some())
        .expect("an event");
    let (_ignore, mut ignored) = watch::channel(IgnoredSet::default());
    let own = UserId::parse(crate::matrix::spaces::fake::ME).unwrap();
    // Ten thousand changes are there at once, each an item more.
    let taken = std::cell::Cell::new(0usize);
    let changes = futures::stream::iter((0..10_000).map(|_| {
        vec![VectorDiff::PushBack {
            value: item.clone(),
        }]
    }))
    .inspect(|_| taken.set(taken.get() + 1));
    let mut told = Vec::new();
    let tell = |messages| {
        told.push(messages);
        true
    };
    let followed = follow(
        Vector::new(),
        changes,
        &own,
        &mut ignored,
        50,
        Repeats::default(),
        tell,
    )
    .await;
    assert_eq!(followed, Followed::Grown);
    assert_eq!(taken.get(), 51, "taken in beyond what is kept");
    let told: Vec<_> = told.iter().map(|messages| said(messages)).collect();
    assert_eq!(told, [vec![], vec![("$a", "hello")]]);
}

/// A watched room whose timeline grew beyond what the watch keeps is followed in a
/// new timeline, and what comes after that is told as before.
#[tokio::test]
async fn a_watched_room_whose_timeline_grew_is_followed_in_a_new_one() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use matrix_sdk::config::SyncSettings;

    use crate::matrix::spaces::fake::{Answer, Reply, Request};

    const BOB: &str = "@bob:localhost";
    // Each sync after the first brings twenty more messages of Bob's.
    let syncs = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&syncs);
    let answer: Answer = Box::new(move |request: &Request| {
        if !request.path.ends_with("/sync") || !request.query.contains("since=") {
            return None;
        }
        let at = counted.fetch_add(1, Ordering::SeqCst) as u64;
        let events: Vec<_> = (0..20u64)
            .map(|n| text_event(&format!("$m{at}-{n}"), BOB, "more", 100 + at * 20 + n))
            .collect();
        let sync = serde_json::json!({
            "next_batch": format!("s{}", at + 2),
            "rooms": { "join": { SAID: { "timeline": { "events": events, "limited": false } } } },
        });
        Some(Reply::Json(sync.to_string()))
    });
    let (_server, room) = room_answering(vec![text_event("$a", BOB, "hello", 10)], answer).await;
    let (events, mut told) = crate::matrix::matrix_event_channel();
    let (_ignore, ignored) = watch::channel(IgnoredSet::default());
    let opened = Arc::new(AtomicUsize::new(0));
    let opening = {
        let opened = Arc::clone(&opened);
        move || {
            opened.fetch_add(1, Ordering::SeqCst);
        }
    };
    // It keeps less than one sync brings.
    let keep = Keep {
        items: 2,
        pause: Duration::from_millis(50),
    };
    let watching = tokio::spawn(watch_room_keeping(
        room.clone(),
        SAID.to_owned(),
        events,
        ignored,
        keep,
        opening,
    ));
    /// The next list of messages told that ends with `event_id`.
    async fn until_told(told: &mut crate::matrix::MatrixEventRx, event_id: &str) -> Vec<Msg> {
        loop {
            match next(told).await {
                AgentEvent::Watched { messages, .. }
                    if messages
                        .last()
                        .is_some_and(|last| last.event_id == event_id) =>
                {
                    return messages;
                }
                AgentEvent::Watched { .. } => {}
                other => panic!("not watched: {other:?}"),
            }
        }
    }
    until_told(&mut told, "$a").await;
    assert_eq!(opened.load(Ordering::SeqCst), 1);
    room.client()
        .sync_once(SyncSettings::default())
        .await
        .unwrap();
    until_told(&mut told, "$m0-19").await;
    for _ in 0..500 {
        if opened.load(Ordering::SeqCst) >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(opened.load(Ordering::SeqCst) >= 2, "never opened anew");
    room.client()
        .sync_once(SyncSettings::default())
        .await
        .unwrap();
    let messages = until_told(&mut told, "$m1-19").await;
    assert!(messages.iter().any(|message| message.event_id == "$m1-0"));
    assert!(!watching.is_finished());
    watching.abort();
}

// ----- against a real homeserver ----------------------------------------------------

/// The whole channel against a real homeserver, in an encrypted room, with two
/// accounts: the test account (the one `serve` runs as) and a second one (the
/// person who is asked and answers). The account logs in and accepts the room's
/// invitation with the worker, as with the app; then `serve` runs on the saved
/// session, and `rooms`, `listen`, `read` and `send` go over its socket.
///
/// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=alicepass cargo test -- --ignored`
/// (the second account: `MATRIX_RAT_TEST_USER2` and `MATRIX_RAT_TEST_PASSWORD2`,
/// by default bob and bobpass).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn serve_sends_reads_and_listens_in_an_encrypted_room_and_leaves_it_unread() {
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::InitialStateEvent;
    use matrix_sdk::ruma::events::receipt::{ReceiptThread, ReceiptType};
    use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
    use matrix_sdk::ruma::events::room::member::MembershipState;
    use matrix_sdk::ruma::events::room::message::{
        OriginalSyncRoomMessageEvent, RoomMessageEventContent,
    };
    use matrix_sdk::ruma::{OwnedUserId, UserId};

    use crate::agent::client::{ClientError, Conn};
    use crate::agent::proto::Code;
    use crate::agent::serve::{Limits, Served};
    use crate::matrix::{MatrixCmd, RoomCategory, SecretStoreMode, WorkerOptions, spawn_with};

    let var = |name: &str| std::env::var(name).ok();
    let homeserver =
        var("MATRIX_RAT_TEST_HOMESERVER").unwrap_or_else(|| "http://127.0.0.1:6167".into());
    let username = var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let other_name = var("MATRIX_RAT_TEST_USER2").unwrap_or_else(|| "bob".into());
    let other_password = var("MATRIX_RAT_TEST_PASSWORD2").unwrap_or_else(|| "bobpass".into());
    let stamp = std::process::id();
    let within = |seconds: u64| Duration::from_secs(seconds);

    // The person: a plain SDK client that syncs all the time (it hands out the
    // room's keys and takes in what the account sends).
    let person = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .expect("client");
    person
        .matrix_auth()
        .login_username(&other_name, &other_password)
        .initial_device_display_name("matrix-rat agent test")
        .send()
        .await
        .expect("login of the second user");
    person
        .sync_once(SyncSettings::default())
        .await
        .expect("sync");
    let person_id: OwnedUserId = person.user_id().expect("logged in").to_owned();
    // What the person receives, decrypted: the event's id, its text and its HTML.
    let (received, mut inbox) = unbounded_channel::<(String, String, Option<String>)>();
    person.add_event_handler(move |event: OriginalSyncRoomMessageEvent| {
        let received = received.clone();
        async move {
            if let MessageType::Text(text) = &event.content.msgtype {
                let _ = received.send((
                    event.event_id.to_string(),
                    text.body.clone(),
                    text.formatted.as_ref().map(|html| html.body.clone()),
                ));
            }
        }
    });
    let person_sync = tokio::spawn({
        let person = person.clone();
        async move { person.sync(SyncSettings::default()).await }
    });

    // A profile of its own, in a folder short enough for a socket's address.
    let root = std::env::temp_dir().join(format!("mr-agent-e2e-{stamp}"));
    let _ = std::fs::remove_dir_all(&root);
    let paths = crate::paths::Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();

    // Once, with the worker as the app drives it: log in, and accept the
    // invitation to the person's encrypted room. (`serve` does neither.)
    let name = format!("agent test {stamp}");
    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: homeserver.clone(),
        username,
        password: password.into(),
    });
    let logged_in = async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                MatrixEvent::LoggedIn { user_id } => return user_id,
                _ => {}
            }
        }
    };
    let own_id = tokio::time::timeout(within(30), logged_in)
        .await
        .expect("login in time");
    let own_user = UserId::parse(&own_id).expect("a user id");
    let encrypted = || {
        let mut create = CreateRoom::new();
        create.invite = vec![own_user.clone()];
        create.initial_state = vec![
            InitialStateEvent::with_empty_state_key(
                RoomEncryptionEventContent::with_recommended_defaults(),
            )
            .to_raw_any(),
        ];
        create
    };
    let mut create = encrypted();
    create.name = Some(name.clone());
    let person_room = person.create_room(create).await.expect("room");
    let room_id = person_room.room_id().to_string();
    let joined = async {
        let mut asked = false;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) => match rooms.iter().find(|room| room.id == room_id) {
                    Some(room) if room.category == RoomCategory::Invite => {
                        if !asked {
                            asked = true;
                            handle.send(MatrixCmd::Join {
                                room_id: room_id.clone(),
                            });
                        }
                    }
                    Some(_) => return,
                    None => {}
                },
                _ => {}
            }
        }
    };
    tokio::time::timeout(within(60), joined)
        .await
        .expect("the invitation arrives and is accepted");
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    drop(handle);

    // A second invitation, which nobody accepts: `serve` must leave it alone.
    let mut create = encrypted();
    create.name = Some(format!("agent test invitation {stamp}"));
    let invitation = person.create_room(create).await.expect("room");

    // `serve`, on the saved session.
    let served = match Served::start(&paths, SecretStoreMode::File, Limits::default()).await {
        Ok(served) => served,
        Err(err) => panic!("serve did not start on the saved session: {err:?}"),
    };
    let socket = paths.agent_socket();
    assert!(socket.exists());

    // The room is listed, under its name, as encrypted.
    let listed = async {
        loop {
            let rooms = Conn::open(&socket)
                .await
                .expect("connect")
                .rooms()
                .await
                .expect("rooms");
            if let Some(room) = rooms.into_iter().find(|room| room.id == room_id) {
                return room;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };
    let room = tokio::time::timeout(within(60), listed)
        .await
        .expect("the joined room is listed");
    assert_eq!(room.name, name);
    assert!(room.encrypted);

    // A listener, by the room's name. It is in once the first sync is through.
    let mut listener = Conn::open(&socket)
        .await
        .expect("connect")
        .listen(&name)
        .await
        .expect("listen");
    assert_eq!(listener.room_id(), room_id);

    // The person's client knows the agent's device, or it sends no key to it: it asked
    // for the account's devices at the invitation, perhaps before the new device had
    // uploaded its keys, and Continuwuity's /v3/sync tells it of an account that joins
    // only if the two share another encrypted room. (`/v5` tells it: the app syncs so.)
    let known = async {
        while person
            .encryption()
            .get_user_devices(&own_user)
            .await
            .expect("the devices")
            .devices()
            .next()
            .is_none()
        {
            person
                .encryption()
                .request_user_identity(&own_user)
                .await
                .expect("the person asks for the agent's devices");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    tokio::time::timeout(within(30), known)
        .await
        .expect("the person knows the agent's device");

    // The person asks.
    let question = format!("what is the answer, {stamp}?");
    let asked = person_room
        .send(RoomMessageEventContent::text_plain(&question))
        .await
        .expect("the person's message");
    let asked_id = asked.response.event_id.to_string();

    // The listener hears it, decrypted (after, perhaps, a line that says it
    // could not be decrypted yet).
    let heard = async {
        loop {
            let message = listener.next().await.expect("the stream goes on");
            if message.event_id == asked_id && message.kind == "text" {
                return message;
            }
        }
    };
    let heard = tokio::time::timeout(within(60), heard)
        .await
        .expect("the person's message is heard");
    assert_eq!(heard.body, question);
    assert_eq!(heard.sender, person_id.as_str());
    assert!(!heard.own && !heard.edited);
    // The account never verified the person: not their word in the strict
    // sense, and the message says why.
    assert!(!heard.verified && heard.untrusted.is_some());

    // `read` has it too, by the room's id.
    let mut conn = Conn::open(&socket).await.expect("connect");
    let (read_room, messages) = conn.read(&room_id, 50).await.expect("read");
    assert_eq!(read_room, room_id);
    let found = messages
        .iter()
        .find(|message| message.event_id == asked_id)
        .expect("the person's message is read");
    assert_eq!(found.body, question);
    assert_eq!(found.kind, "text");

    // Having listened and read, the room is still unread for the account: its
    // own view counts the message as unread, and stays so...
    let unread = async {
        while !served.unread(&room_id).await {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    tokio::time::timeout(within(30), unread)
        .await
        .expect("the room counts as unread for the account");
    tokio::time::sleep(within(4)).await;
    let (_, again) = conn.read(&room_id, 50).await.expect("read");
    assert!(again.iter().any(|message| message.event_id == asked_id));
    assert!(
        served.unread(&room_id).await,
        "reading through serve marked the room as read"
    );
    // ...and the person sees no read receipt of the account on the message.
    let receipt = person_room
        .load_user_receipt(ReceiptType::Read, &ReceiptThread::Unthreaded, &own_user)
        .await
        .expect("receipts");
    assert!(
        receipt.is_none_or(|(event_id, _)| event_id.as_str() != asked_id),
        "reading through serve sent a read receipt"
    );

    // The account answers through the socket, with Markdown.
    while inbox.try_recv().is_ok() {}
    let answer = format!("**42**, says `{stamp}`");
    let sent_id = conn.send(&room_id, &answer, None).await.expect("send");
    assert!(sent_id.starts_with('$'), "{sent_id}");
    // The person reads it: decrypted, formatted, under the id `send` told.
    let arrived = async {
        loop {
            let (event_id, body, html) = inbox.recv().await.expect("the person syncs");
            if event_id == sent_id {
                return (body, html);
            }
        }
    };
    let (body, html) = tokio::time::timeout(within(60), arrived)
        .await
        .expect("the answer arrives");
    assert_eq!(body, answer);
    let html = html.expect("the answer is formatted");
    assert!(html.contains("<strong>42</strong>"), "{html}");

    // The listener hears the account's own message too, marked as its own.
    let own_heard = async {
        loop {
            let message = listener.next().await.expect("the stream goes on");
            if message.event_id == sent_id {
                return message;
            }
        }
    };
    let own_heard = tokio::time::timeout(within(60), own_heard)
        .await
        .expect("the account's own message is heard");
    assert!(own_heard.own);
    assert_eq!(own_heard.body, answer);
    assert_eq!(own_heard.sender, own_id);

    // A room the account is not in cannot be reached: not the one it was only
    // invited to, and not one it has nothing to do with.
    let elsewhere = person
        .create_room(CreateRoom::new())
        .await
        .expect("another room");
    for unreachable in [invitation.room_id().as_str(), elsewhere.room_id().as_str()] {
        match conn.send(unreachable, "hello", None).await {
            Err(ClientError::Refused(refusal)) => assert_eq!(refusal.code, Code::NotFound),
            other => panic!("a room the account is not in was not refused: {other:?}"),
        }
    }
    // The invitation is still an invitation: `serve` accepted nothing.
    let rooms = Conn::open(&socket)
        .await
        .expect("connect")
        .rooms()
        .await
        .expect("rooms");
    assert!(
        rooms
            .iter()
            .all(|room| room.id != invitation.room_id().as_str())
    );
    let membership = invitation
        .get_member_no_sync(&own_user)
        .await
        .expect("members")
        .map(|member| member.membership().clone());
    assert_eq!(membership, Some(MembershipState::Invite));

    // Stopping removes the socket; a client then says that nothing runs.
    drop(listener);
    served.stop().await;
    assert!(!socket.exists(), "the socket is removed on the way out");
    assert!(matches!(
        Conn::open(&socket).await,
        Err(ClientError::NotRunning)
    ));

    person_sync.abort();
    for room in [person_room, invitation, elsewhere] {
        let _ = room.leave().await;
    }
    let _ = person.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
}

/// A panic inside an agent room watcher emits `AgentEvent::WatchEnded`
/// instead of silently starving `listen` / `mcp wait_for_message` forever.
#[tokio::test]
async fn panicking_agent_watch_emits_watch_ended() {
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let handle = spawn_guarded_watch("!watch:example.org".to_owned(), tx, async {
        panic!("synthetic watch_room panic");
    });
    let _ = handle.await;
    match rx.recv().await {
        Some(MatrixEvent::Agent(AgentEvent::WatchEnded { room_id, reason })) => {
            assert_eq!(room_id, "!watch:example.org");
            assert!(reason.contains("unexpectedly"), "{reason}");
        }
        other => panic!("expected AgentEvent::WatchEnded, got {other:?}"),
    }
}
