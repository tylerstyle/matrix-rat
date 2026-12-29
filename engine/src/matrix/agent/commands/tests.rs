use super::{AgentCmd, AgentEvent};
use crate::agent::proto::{Msg, Page};
use crate::agent::retry::RetryKey;
use crate::matrix::agent::single::{Found, HeldFile};
use crate::matrix::agent::upload::FileToSend;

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
