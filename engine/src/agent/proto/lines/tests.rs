use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{LineReader, Read, write_bytes, write_line};
use crate::agent::proto::{file_line, parse_header};

/// A file is read as far as it was announced and no further; half of one is none.
#[tokio::test]
async fn the_bytes_of_a_file_are_read_to_the_last_and_no_further() {
    let whole = Some(Duration::from_secs(5));
    let stall = Duration::from_secs(5);
    let (mut client, server) = tokio::io::duplex(100);
    let mut lines = LineReader::new(server, 1024);
    // Bytes that look like lines, some of them in the same read as the line before.
    let file: Vec<u8> = (0..5000u32)
        .map(|n| if n % 7 == 0 { b'\n' } else { n as u8 })
        .collect();
    let sent = file.clone();
    let writer = tokio::spawn(async move {
        let mut all = file_line(sent.len(), "image/png").into_bytes();
        all.push(b'\n');
        all.extend(&sent);
        all.extend(b"after\n");
        client.write_all(&all).await.unwrap();
        client
    });
    let Read::Line(line) = lines.next(whole, whole).await.unwrap() else {
        panic!("no line");
    };
    let header = parse_header(&line).unwrap().unwrap();
    assert_eq!(
        (&header["bytes"], &header["mime"]),
        (&json!(5000), &json!("image/png"))
    );
    assert!(lines.bytes(5000, stall).await.unwrap() == file);
    assert_eq!(
        lines.next(whole, whole).await.unwrap(),
        Read::Line("after".into())
    );
    // One that stops coming, and one that ends before its end.
    let mut client = writer.await.unwrap();
    client.write_all(b"half").await.unwrap();
    let stalled = lines.bytes(10, Duration::from_millis(50)).await;
    assert_eq!(stalled.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    client.write_all(b"half").await.unwrap();
    drop(client);
    let ended = lines.bytes(10, stall).await;
    assert_eq!(ended.unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
    // No bytes at all are a file too.
    assert!(lines.bytes(0, stall).await.unwrap().is_empty());

    // A peer that does not take them is not waited for.
    let (mut writer, _reader) = tokio::io::duplex(16);
    let wrote = write_bytes(&mut writer, &file, Duration::from_millis(50)).await;
    assert_eq!(wrote.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
}

/// One who has nothing to say and says something all the same is noticed, line or
/// not, and what it said is not lost.
#[tokio::test]
async fn a_peer_that_stirs_is_noticed_at_the_first_byte() {
    let (mut client, server) = tokio::io::duplex(100);
    let mut lines = LineReader::new(server, 1024);
    assert!(!lines.has_stirred().await);
    let waited = tokio::time::timeout(Duration::from_millis(50), lines.stirs()).await;
    assert!(waited.is_err(), "nothing came");
    client.write_all(b"x").await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), lines.stirs())
        .await
        .expect("a byte came");
    assert!(lines.has_stirred().await && lines.held() == 1);
    client.write_all(b"yz").await.unwrap();
    let bytes = lines.bytes(3, Duration::from_secs(5)).await.unwrap();
    assert_eq!(bytes, b"xyz");
    assert!(!lines.has_stirred().await);
    drop(client);
    assert!(lines.has_stirred().await, "gone");
}

#[tokio::test]
async fn lines_are_split_and_a_long_one_is_refused_without_being_kept() {
    let (mut client, server) = tokio::io::duplex(64);
    let mut lines = LineReader::new(server, 32);
    let writer = tokio::spawn(async move {
        client.write_all(b"one\r\ntwo\n\nthr").await.unwrap();
        client.write_all(b"ee\n\xff\xfe\n").await.unwrap();
        // Longer than allowed, and never ended.
        let _ = client.write_all(&[b'x'; 100_000]).await;
    });
    let whole = Some(Duration::from_secs(5));
    for expected in ["one", "two", "", "three"] {
        assert_eq!(
            lines.next(whole, whole).await.unwrap(),
            Read::Line(expected.to_owned())
        );
    }
    assert_eq!(lines.next(whole, whole).await.unwrap(), Read::Invalid);
    assert_eq!(lines.next(whole, whole).await.unwrap(), Read::TooLong);
    // No more than the largest line and one read was ever held.
    assert!(lines.held() <= 32 + 4096, "{}", lines.held());
    writer.abort();
}

#[tokio::test]
async fn a_line_that_is_not_finished_and_a_silent_peer_are_told_apart() {
    let (mut client, server) = tokio::io::duplex(64);
    let mut lines = LineReader::new(server, 1024);
    let short = Some(Duration::from_millis(40));
    // Nothing at all: idle.
    assert_eq!(lines.next(short, short).await.unwrap(), Read::Idle);
    // Half a line, then silence: stalled, however the bytes trickle in.
    client.write_all(b"{\"op\":").await.unwrap();
    let trickle = tokio::spawn(async move {
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            if client.write_all(b" ").await.is_err() {
                break;
            }
        }
        client
    });
    assert_eq!(
        lines
            .next(
                Some(Duration::from_secs(30)),
                Some(Duration::from_millis(80))
            )
            .await
            .unwrap(),
        Read::Stalled
    );
    assert!(!trickle.is_finished(), "the trickle kept the line alive");
    // The other side closing ends it.
    drop(trickle.await.unwrap());
    assert_eq!(lines.next(None, None).await.unwrap(), Read::Eof);
}

#[tokio::test]
async fn a_write_to_a_peer_that_does_not_read_gives_up() {
    let (mut writer, _reader) = tokio::io::duplex(16);
    let line = "x".repeat(1000);
    let began = crate::time::Instant::now();
    let outcome = write_line(&mut writer, &line, Duration::from_millis(50)).await;
    assert_eq!(outcome.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    assert!(began.elapsed() < Duration::from_secs(2));
    // A short line to a reader that reads arrives whole, with its end.
    let (mut writer, mut reader) = tokio::io::duplex(64);
    write_line(&mut writer, "hello", Duration::from_secs(1))
        .await
        .unwrap();
    let mut got = [0u8; 6];
    reader.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"hello\n");
}
