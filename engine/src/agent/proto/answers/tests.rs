use serde_json::Value;

use super::{
    Item, changed_line, count_line, gap_line, listening_line, message_line, parse_header,
    parse_item, read_line, room_line, sent_line,
};
use crate::agent::proto::tests::message;
use crate::agent::proto::{Code, MediaHint, Msg, Page, Refusal, RoomInfo, Trust, reactions};

#[test]
fn messages_rooms_and_refusals_survive_the_trip() {
    let sent = message();
    let line = message_line(&sent);
    assert!(!line.contains('\n'), "{line}");
    match parse_item(&line) {
        Some(Item::Message(got)) => assert_eq!(*got, sent),
        _ => panic!("not a message: {line}"),
    }
    // The fields that are only there when they say something.
    assert!(!line.contains("truncated") && !line.contains("warning"));
    assert!(line.contains("\"verified\":true") && !line.contains("untrusted"));
    let doubted = Msg {
        truncated: true,
        warning: Some("sender_mismatch".into()),
        verified: false,
        untrusted: Some("sender_mismatch".into()),
        ..message()
    };
    let line = message_line(&doubted);
    match parse_item(&line) {
        Some(Item::Message(got)) => assert_eq!(*got, doubted),
        _ => panic!("not a message: {line}"),
    }
    let full = Msg {
        reply_to: Some("$zero:example.org".into()),
        media: Some(MediaHint {
            kind: "image".into(),
            bytes: Some(7),
            mime: None,
        }),
        reactions: reactions([("ok", 2)]),
        ..message()
    };
    let line = message_line(&full);
    match parse_item(&line) {
        Some(Item::Message(got)) => assert_eq!(*got, full),
        _ => panic!("not a message: {line}"),
    }
    // A message told again because it changed says so; a client that does not
    // know that reads the message as ever.
    let line = changed_line(&sent);
    assert!(!line.contains('\n'), "{line}");
    match parse_item(&line) {
        Some(Item::Changed(got)) => assert_eq!(*got, sent),
        _ => panic!("not a changed message: {line}"),
    }
    let Ok(Value::Object(mut object)) = serde_json::from_str::<Value>(&line) else {
        panic!("not an object: {line}");
    };
    let got: Msg = serde_json::from_value(object.remove("message").unwrap()).unwrap();
    assert_eq!(got, sent);
    // Only `true` says so.
    for line in [
        r#"{"message":{"event_id":"$e","sender":"@a:b","sender_name":"a","timestamp_ms":1,"kind":"text","body":"x","edited":false,"own":false},"changed":false}"#,
        r#"{"message":{"event_id":"$e","sender":"@a:b","sender_name":"a","timestamp_ms":1,"kind":"text","body":"x","edited":false,"own":false},"changed":"yes"}"#,
    ] {
        assert!(matches!(parse_item(line), Some(Item::Message(_))), "{line}");
    }
    assert!(matches!(parse_item(&gap_line()), Some(Item::Gap)));
    for line in [r#"{"gap":false}"#, r#"{"gap":1}"#, "{}"] {
        assert!(parse_item(line).is_none(), "{line}");
    }
    // A message of a `serve` that does not judge yet is not verified.
    let old = r#"{"message":{"event_id":"$e","sender":"@a:b","sender_name":"a","timestamp_ms":1,"kind":"text","body":"x","edited":false,"own":false}}"#;
    match parse_item(old) {
        Some(Item::Message(got)) => {
            assert!(!got.verified);
            assert_eq!(got.doubt(Trust::Verified), Some("unverified"));
        }
        _ => panic!("not a message"),
    }

    let room = RoomInfo {
        id: "!room:example.org".into(),
        name: "Agents".into(),
        encrypted: true,
        direct: false,
    };
    match parse_item(&room_line(&room)) {
        Some(Item::Room(got)) => assert_eq!(got, room),
        _ => panic!("not a room"),
    }

    for code in Code::ALL {
        let refusal = Refusal::new(code, "why not");
        assert_eq!(parse_header(&refusal.line()), Some(Err(refusal.clone())));
        match parse_item(&refusal.line()) {
            Some(Item::End(got)) => assert_eq!(got, refusal),
            _ => panic!("not an end"),
        }
    }
    // A code from a newer `serve` is still a refusal.
    let unknown = r#"{"ok":false,"error":"brand_new","message":"x"}"#;
    assert_eq!(
        parse_header(unknown),
        Some(Err(Refusal::new(Code::Failed, "x")))
    );

    let header = parse_header(&sent_line("$e:example.org")).unwrap().unwrap();
    assert_eq!(header["event_id"], "$e:example.org");
    let page = |messages: usize| Page::from(vec![message(); messages]);
    let header = parse_header(&read_line("!r:example.org", &page(3)))
        .unwrap()
        .unwrap();
    assert_eq!(
        (header["room"].as_str(), header["count"].as_u64()),
        (Some("!r:example.org"), Some(3))
    );
    // How far back it goes is only said where it is known.
    assert!(header.get("start").is_none() && header.get("next").is_none());
    let empty = |start: bool, next: Option<&str>| {
        let page = Page {
            messages: Vec::new(),
            start,
            next: next.map(str::to_owned),
        };
        parse_header(&read_line("!r:example.org", &page))
            .unwrap()
            .unwrap()
    };
    assert_eq!(empty(true, None)["start"], true);
    assert_eq!(empty(false, Some("$e"))["next"], "$e");
    assert_eq!(parse_header(&count_line(2)).unwrap().unwrap()["count"], 2);
    assert_eq!(
        parse_header(&listening_line("!r:example.org"))
            .unwrap()
            .unwrap()["room"],
        "!r:example.org"
    );
    for junk in ["", "x", "[]", "{}", r#"{"ok":"yes"}"#, r#"{"message":7}"#] {
        assert!(parse_header(junk).is_none(), "{junk}");
        assert!(parse_item(junk).is_none(), "{junk}");
    }
}
