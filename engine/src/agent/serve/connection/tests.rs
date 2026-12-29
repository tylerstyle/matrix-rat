use std::time::Duration;

use tokio::io::AsyncWriteExt;

use crate::agent::proto::{self, Code, Item, Read, Request};
use crate::agent::serve::Limits;
use crate::agent::serve::tests::Raw;
use crate::agent::testing::{ANN, Fake, ROOM, message, quick};
use crate::matrix::AgentCmd;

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
