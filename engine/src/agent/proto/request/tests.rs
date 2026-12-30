use serde_json::Value;

use super::{Request, UNKNOWN_OP, Upload, fetch_line, is_fetch};
use crate::agent::proto::tests::message;
use crate::agent::proto::{
    Code, MAX_FILE, MAX_REQUEST_LINE, MAX_ROOM, MAX_TEXT, READ_DEFAULT, message_line,
};
use crate::agent::retry::RetryKey;

#[test]
fn requests_survive_the_trip_over_a_line() {
    for request in [
        Request::Rooms,
        Request::Send {
            room: "!room:example.org".into(),
            text: "two\nlines with \"quotes\" and ü".into(),
            key: None,
        },
        Request::Read {
            room: "Agents".into(),
            limit: 100,
        },
        Request::Listen {
            room: "#agents:example.org".into(),
        },
        Request::Reply {
            room: "Agents".into(),
            event_id: "$one:example.org".into(),
            text: "yes\n\"quoted\"".into(),
            key: None,
        },
        Request::Page {
            room: "Agents".into(),
            before: "$one:example.org".into(),
            limit: 7,
        },
        Request::Edit {
            room: "Agents".into(),
            event_id: "$one".into(),
            signature: "[builder 2] ".into(),
            text: "[builder 2] done".into(),
            key: None,
        },
        Request::React {
            room: "Agents".into(),
            event_id: "$one".into(),
            key: "\u{1f44d}".into(),
        },
        Request::Download {
            room: "Agents".into(),
            event_id: "$one".into(),
        },
        Request::Upload(Upload {
            room: "Agents".into(),
            name: "a \"chart\".png".into(),
            bytes: MAX_FILE,
            signature: Some("[builder 2] ".into()),
            caption: Some("[builder 2] two\nlines".into()),
            reply_to: Some("$one".into()),
            key: None,
        }),
        Request::Upload(Upload {
            room: "Agents".into(),
            name: "notes.txt".into(),
            bytes: 1,
            signature: None,
            caption: None,
            reply_to: None,
            key: None,
        }),
    ] {
        let line = request.line();
        assert!(!line.contains('\n'), "{line}");
        assert!(line.len() <= MAX_REQUEST_LINE);
        assert_eq!(Request::parse(&line), Ok(request));
    }
    // Without a limit a read asks for the usual number; parts that are not known
    // are ignored.
    assert_eq!(
        Request::parse(r#"{"op":"read","room":"R","colour":"blue"}"#),
        Ok(Request::Read {
            room: "R".into(),
            limit: READ_DEFAULT
        })
    );
}

/// What may be repeated has a name of its own, so that no older `serve` sends it as
/// something that may not; the old names know no key, today as before.
#[test]
fn what_may_be_asked_for_again_has_a_name_of_its_own_and_a_key() {
    let key = |request: &Request| match request {
        Request::Send { key, .. } | Request::Reply { key, .. } | Request::Edit { key, .. } => {
            key.clone()
        }
        Request::Upload(upload) => upload.key.clone(),
        other => panic!("nothing is sent: {other:?}"),
    };
    let known = RetryKey::parse("key", "k-1").unwrap();
    for (op, parts) in [
        ("send", r#""room":"R","text":"hello""#),
        ("reply", r#""room":"R","event_id":"$e","text":"hello""#),
        (
            "edit",
            r#""room":"R","event_id":"$e","signature":"[a] ","text":"[a] hello""#,
        ),
        (
            "upload",
            r#""room":"R","name":"a.txt","bytes":5,"caption":"this","reply_to":"$e""#,
        ),
    ] {
        let plain = Request::parse(&format!(r#"{{"op":"{op}",{parts}}}"#)).unwrap();
        assert!(!plain.has_key(), "{op}");
        // A key in an old name is a part that is not known, whatever it holds.
        for value in [r#""k-1""#, r#""a b""#, "7"] {
            let line = format!(r#"{{"op":"{op}",{parts},"key":{value}}}"#);
            assert_eq!(Request::parse(&line).as_ref(), Ok(&plain), "{line}");
        }
        let line = format!(r#"{{"op":"{op}_once",{parts},"key":"k-1"}}"#);
        let once = Request::parse(&line).unwrap();
        assert!(once.has_key(), "{op}");
        assert_eq!(key(&once), Some(known.clone()), "{op}");
        // Said again it is the same request; without its key it is the old one.
        let said: Value = serde_json::from_str(&once.line()).unwrap();
        let expected = serde_json::from_str::<Value>(&line).unwrap();
        assert_eq!(said, expected);
        let mut said: Value = serde_json::from_str(&plain.line()).unwrap();
        said["op"] = format!("{op}_once").into();
        said["key"] = "k-1".into();
        assert_eq!(said, expected);

        // The new name has to have a key, and one that can be one.
        for part in [
            "",
            r#","key":null"#,
            r#","key":7"#,
            r#","key":"""#,
            r#","key":"a/b""#,
            r#","retry_key":"k-1""#,
        ] {
            let line = format!(r#"{{"op":"{op}_once",{parts}{part}}}"#);
            let refusal = Request::parse(&line).expect_err(&line);
            assert_eq!(refusal.code, Code::BadRequest, "{line}");
            assert!(refusal.message.contains("\"key\""), "{line}: {refusal:?}");
        }
    }
    // Nothing else has such a name.
    for op in [
        "react_once",
        "rooms_once",
        "once",
        "_once",
        "send_once_once",
    ] {
        let line = format!(r#"{{"op":"{op}","room":"R","event_id":"$e","text":"x","key":"ok"}}"#);
        let refusal = Request::parse(&line).expect_err(op);
        assert!(refusal.message.starts_with(UNKNOWN_OP), "{refusal:?}");
    }
}

#[test]
fn what_is_not_a_request_is_refused_with_a_reason() {
    let long_room = "r".repeat(MAX_ROOM + 1);
    let long_text = "t".repeat(MAX_TEXT + 1);
    for line in [
        "",
        "hello",
        "[]",
        "42",
        "{}",
        r#"{"op":7}"#,
        r#"{"op":"join","room":"R"}"#,
        r#"{"op":"leave","room":"R"}"#,
        r#"{"op":"create"}"#,
        r#"{"op":"send","room":"R"}"#,
        r#"{"op":"send","text":"hello"}"#,
        r#"{"op":"send","room":"R","text":7}"#,
        r#"{"op":"send","room":"R","text":"   "}"#,
        r#"{"op":"send","room":"","text":"hello"}"#,
        r#"{"op":"send","room":["R"],"text":"hello"}"#,
        r#"{"op":"read"}"#,
        r#"{"op":"read","room":"R","limit":0}"#,
        r#"{"op":"read","room":"R","limit":101}"#,
        r#"{"op":"read","room":"R","limit":-1}"#,
        r#"{"op":"read","room":"R","limit":"many"}"#,
        r#"{"op":"read","room":"R","limit":1.5}"#,
        r#"{"op":"listen"}"#,
        r#"{"op":"reply","room":"R","text":"hello"}"#,
        r#"{"op":"reply","room":"R","event_id":"$e","text":" "}"#,
        r#"{"op":"reply","room":"R","event_id":"!r:example.org","text":"hello"}"#,
        r#"{"op":"reply","event_id":"$e","text":"hello"}"#,
        r#"{"op":"page","room":"R"}"#,
        r#"{"op":"page","room":"R","before":"$e","limit":101}"#,
        r#"{"op":"page","room":"R","before":"$e x"}"#,
        r#"{"op":"edit","room":"R","event_id":"$e","text":"[a] hello"}"#,
        r#"{"op":"edit","room":"R","event_id":"$e","signature":"[a] ","text":"hello"}"#,
        r#"{"op":"react","room":"R","event_id":"$e"}"#,
        r#"{"op":"react","room":"R","event_id":"$e","key":"two words"}"#,
        r#"{"op":"download","room":"R"}"#,
        r#"{"op":"download","room":"R","event_id":"$"}"#,
        r#"{"op":"download","room":"R","event_id":7}"#,
        r#"{"op":"download","event_id":"$e"}"#,
        r#"{"op":"upload","room":"R","name":"a.txt"}"#,
        r#"{"op":"upload","room":"R","bytes":5}"#,
        r#"{"op":"upload","name":"a.txt","bytes":5}"#,
        r#"{"op":"upload","room":"R","name":7,"bytes":5}"#,
        r#"{"op":"upload","room":"R","name":"a.txt","bytes":0}"#,
        r#"{"op":"upload","room":"R","name":"a.txt","bytes":-5}"#,
        r#"{"op":"upload","room":"R","name":"a.txt","bytes":5.5}"#,
        r#"{"op":"upload","room":"R","name":"a.txt","bytes":"5"}"#,
        r#"{"op":"upload","room":"R","name":"a.txt","bytes":26214401}"#,
        r#"{"op":"upload","room":"R","name":"a.txt","bytes":99999999999999999999}"#,
        r#"{"op":"upload","room":"R","name":"a.txt","bytes":5,"caption":" "}"#,
        r#"{"op":"upload","room":"R","name":"a.txt","bytes":5,"caption":["x"]}"#,
        r#"{"op":"upload","room":"R","name":"a.txt","bytes":5,"signature":"a"}"#,
        r#"{"op":"upload","room":"R","name":"a.txt","bytes":5,"signature":"[a] ","caption":"x"}"#,
        r#"{"op":"upload","room":"R","name":"a.txt","bytes":5,"signature":"[a] ","caption":"[a] "}"#,
        r#"{"op":"upload","room":"R","name":"a.txt","bytes":5,"signature":"[a] ","caption":"[b] x"}"#,
        r#"{"op":"upload","room":"R","name":"a.txt","bytes":5,"reply_to":"e"}"#,
        &format!(r#"{{"op":"upload","room":"R","name":"{long_text}","bytes":5}}"#),
        &format!(r#"{{"op":"upload","room":"R","name":"a","bytes":5,"caption":"{long_text}"}}"#),
        // Said only when it is asked for: no request of its own.
        r#"{"op":"fetch"}"#,
        &format!(r#"{{"op":"listen","room":"{long_room}"}}"#),
        &format!(r#"{{"op":"send","room":"R","text":"{long_text}"}}"#),
    ] {
        let refusal = Request::parse(line).expect_err(line);
        assert_eq!(refusal.code, Code::BadRequest, "{line}");
        assert!(!refusal.message.is_empty());
    }
    // A text of exactly the largest size is fine.
    let text = "t".repeat(MAX_TEXT);
    assert!(Request::parse(&format!(r#"{{"op":"send","room":"R","text":"{text}"}}"#)).is_ok());
    // Deep nesting is refused by the JSON reader, not followed.
    let deep = format!("{}{}", "[".repeat(5000), "]".repeat(5000));
    assert!(Request::parse(&deep).is_err());
}

/// What a client before 1.9 says, letter by letter as it said it, means what it
/// meant; and the answers to it are what they were.
#[test]
fn an_old_client_is_understood_and_answered_as_ever() {
    for (line, request) in [
        (r#"{"op":"rooms"}"#, Request::Rooms),
        (
            r#"{"op":"send","room":"R","text":"hello"}"#,
            Request::Send {
                room: "R".into(),
                text: "hello".into(),
                key: None,
            },
        ),
        (
            r#"{"limit":5,"op":"read","room":"R"}"#,
            Request::Read {
                room: "R".into(),
                limit: 5,
            },
        ),
        (
            r#"{"op":"listen","room":"R"}"#,
            Request::Listen { room: "R".into() },
        ),
    ] {
        assert_eq!(Request::parse(line).as_ref(), Ok(&request));
        // The same is said to an old `serve`. (Whatever the order of its parts.)
        let said: Value = serde_json::from_str(&request.line()).unwrap();
        assert_eq!(said, serde_json::from_str::<Value>(line).unwrap());
    }
    // A plain message has no part that was not there before.
    assert_eq!(
        message_line(&message()),
        r#"{"message":{"body":"line one\nline \"two\" \\ ü","edited":false,"event_id":"$one:example.org","kind":"text","own":false,"sender":"@ann:example.org","sender_name":"Ann","timestamp_ms":1700000000000,"verified":true}}"#
    );
    // How an `op` is refused that is not known is what a client goes by.
    for line in [r#"{"op":"join","room":"R"}"#, r#"{"op":"downlaod"}"#] {
        let refusal = Request::parse(line).unwrap_err();
        assert!(refusal.message.starts_with(UNKNOWN_OP), "{refusal:?}");
    }
    assert!(is_fetch(&fetch_line()));
    for line in ["", "fetch", "{}", r#"{"op":"Fetch"}"#, r#"["fetch"]"#] {
        assert!(!is_fetch(line), "{line}");
    }
}

/// Whatever a client calls its file: what is kept is a name, and none that hides,
/// leads anywhere or does something to a terminal.
#[test]
fn a_file_that_is_sent_has_a_name_and_no_path() {
    for (said, kept) in [
        ("chart.png", "chart.png"),
        ("/home/ann/private/chart.png", "chart.png"),
        ("..\\\\..\\\\chart.png", "chart.png"),
        ("../..", "attachment"),
        (".env", "env"),
        ("a\\u001b[31m\\nb.txt", "a[31m b.txt"),
        ("\\u202egnp.exe", "gnp.exe"),
        ("", "attachment"),
        ("\\u200b", "attachment"),
    ] {
        let line = format!(r#"{{"op":"upload","room":"R","name":"{said}","bytes":5}}"#);
        let Ok(Request::Upload(upload)) = Request::parse(&line) else {
            panic!("{line}");
        };
        assert_eq!(upload.name, kept, "{line}");
    }
}
