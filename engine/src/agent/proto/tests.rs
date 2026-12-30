use super::clean::reactions;
use super::lines::Read;
use super::message::{MediaHint, Msg, Page, RoomInfo};
use super::refusal::Refusal;
use super::request::{Request, Upload};
use crate::agent::retry::RetryKey;

pub(super) fn message() -> Msg {
    Msg {
        event_id: "$one:example.org".into(),
        sender: "@ann:example.org".into(),
        sender_name: "Ann".into(),
        timestamp_ms: 1_700_000_000_000,
        kind: "text".into(),
        body: "line one\nline \"two\" \\ ü".into(),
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
    }
}

/// `text` in the tags that Unicode has for ASCII, which no screen shows.
pub(super) fn tagged(text: &str) -> String {
    text.bytes()
        .filter_map(|c| char::from_u32(0xe0000 + u32::from(c)))
        .collect()
}

#[test]
fn debug_output_names_no_room_no_text_and_no_reason() {
    let key = |key: &str| Some(RetryKey::parse("key", key).unwrap());
    let shown = format!(
        "{:?} {:?} {:?} {:?} {:?} {:?} {:?}",
        message(),
        Page {
            messages: vec![message()],
            start: false,
            next: Some("$secret:example.org".into()),
        },
        RoomInfo {
            id: "!room:example.org".into(),
            name: "Secret Garden".into(),
            encrypted: true,
            direct: false,
        },
        Refusal::failed("Could not send to #garden:example.org"),
        Request::Send {
            room: "Secret Garden".into(),
            text: "the launch codes".into(),
            key: key("launch-1"),
        },
        Request::Listen {
            room: "!room:example.org".into(),
        },
        Read::Line(r#"{"op":"listen","room":"Secret Garden"}"#.into()),
    );
    let (room, event_id) = ("Secret Garden".to_owned(), "$one".to_owned());
    let shown = format!(
        "{shown} {:?} {:?} {:?} {:?} {:?} {:?} {:?}",
        Request::Upload(Upload {
            room: room.clone(),
            name: "launch codes.pdf".into(),
            bytes: 7,
            signature: Some("[Ann] ".into()),
            caption: Some("[Ann] the launch codes".into()),
            reply_to: Some(event_id.clone()),
            key: key("launch-2"),
        }),
        Msg {
            reply_to: Some("$one".into()),
            media: Some(MediaHint {
                kind: "image".into(),
                bytes: Some(7),
                mime: Some("launch/codes".into()),
            }),
            reactions: reactions([("launch", 1)]),
            ..message()
        },
        Request::Reply {
            room: room.clone(),
            event_id: event_id.clone(),
            text: "the launch codes".into(),
            key: key("launch-3"),
        },
        Request::Page {
            room: room.clone(),
            before: event_id.clone(),
            limit: 5,
        },
        Request::Edit {
            room: room.clone(),
            event_id: event_id.clone(),
            signature: "[Ann] ".into(),
            text: "[Ann] the launch codes".into(),
            key: key("launch-4"),
        },
        Request::React {
            room: room.clone(),
            event_id: event_id.clone(),
            key: "launch".into(),
        },
        Request::Download { room, event_id },
    );
    for private in ["example.org", "Ann", "line one", "Garden", "launch", "$one"] {
        assert!(!shown.contains(private), "{private} in {shown}");
    }
}
