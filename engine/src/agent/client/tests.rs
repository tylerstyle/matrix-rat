//! What the tests of the client share: a program on a socket that says what it is told to
//! ([`scripted`]), for a `serve` of another version or one that means no good. The `serve` of the
//! other tests is that of `agent/testing.rs`.
//!
//! The tests here are about what can go wrong: a `serve` that is too old, and what the user is
//! told.

use std::path::PathBuf;

use super::*;
use crate::agent::take::Taken;

pub(super) fn accounts(users: &[&str]) -> Vec<String> {
    users.iter().map(|user| (*user).to_owned()).collect()
}

/// A program on a socket that says `answers`, one for each line it is told, and
/// then goes: for a `serve` of another version, or one that means no good.
pub(super) fn scripted(
    dir: &crate::agent::testing::Dir,
    answers: Vec<Vec<u8>>,
) -> (PathBuf, tokio::task::JoinHandle<Vec<String>>) {
    use tokio::io::AsyncWriteExt;
    let socket = dir.path().join("s.sock");
    let _ = std::fs::remove_file(&socket);
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut lines = LineReader::new(reader, proto::MAX_REQUEST_LINE);
        let mut told = Vec::new();
        for answer in answers {
            match lines.next(None, None).await {
                Ok(Read::Line(line)) => told.push(line),
                _ => break,
            }
            // The client may have gone by now: that is what it is tested for.
            let _ = writer.write_all(&answer).await;
        }
        told
    });
    (socket, task)
}

/// A `serve` from before 1.9 refuses what it does not know, and the user is told
/// what to do about it. (It would have sent a plain message, or told the newest
/// messages, had the new parts come with the old requests.)
#[tokio::test]
async fn an_older_serve_is_said_to_be_too_old() {
    use crate::agent::testing::{ANN, Dir, ROOM};
    let dir = Dir::new("old");
    let folder = folder_arg("--dir", dir.path()).unwrap();
    // Letter by letter what 1.8 answers.
    let old = || {
        let answer = concat!(
            r#"{"ok":false,"error":"bad_request","message":"unknown \"op\": use rooms, "#,
            r#"send, read or listen"}"#,
            "\n"
        );
        scripted(&dir, vec![answer.as_bytes().to_vec()])
    };
    let mut failed = Vec::new();
    let (socket, serve) = old();
    let mut conn = Conn::open(&socket).await.unwrap();
    failed.push(conn.reply(ROOM, "$e", "x", None).await.map(drop));
    let told = serve.await.unwrap();
    assert!(!told[0].contains("\"op\":\"send\""), "{told:?}");
    let (socket, _serve) = old();
    let mut conn = Conn::open(&socket).await.unwrap();
    failed.push(conn.page(ROOM, "$e", 5).await.map(drop));
    let (socket, _serve) = old();
    let mut conn = Conn::open(&socket).await.unwrap();
    failed.push(conn.edit(ROOM, "$e", "[a] ", "[a] x", None).await.map(drop));
    let (socket, _serve) = old();
    let mut conn = Conn::open(&socket).await.unwrap();
    failed.push(conn.react(ROOM, "$e", "ok").await.map(drop));
    let (socket, _serve) = old();
    let users = accounts(&[ANN]);
    failed.push(fetch(&socket, ROOM, "$e", &users, &folder).await.map(drop));
    // It gets no byte of a file that is to be sent.
    let (socket, serve) = old();
    let file = Taken {
        name: "a.txt".into(),
        bytes: b"abc\n".to_vec(),
    };
    failed.push(give(&socket, ROOM, With::default(), file).await.map(drop));
    assert_eq!(serve.await.unwrap().len(), 1);
    for failed in failed {
        let failed = failed.unwrap_err();
        assert!(matches!(failed, ClientError::Outdated), "{failed:?}");
        assert_eq!(failed.exit_code(), exit::REFUSED);
        let told = failed.message("bot");
        assert!(
            told.contains("Restart serve with version 1.9 or newer"),
            "{told}"
        );
        assert!(!told.contains("bad_request"), "{told}");
    }
    // With a retry key even a plain text is more than it knows: it would have sent it
    // twice. Whoever has a `serve` of 1.9 is told that this is not enough.
    let key = RetryKey::parse("key", "k").unwrap();
    let mut failed = Vec::new();
    let (socket, serve) = old();
    let mut conn = Conn::open(&socket).await.unwrap();
    failed.push(conn.send(ROOM, "x", Some(&key)).await.map(drop));
    let told = serve.await.unwrap();
    assert!(told[0].contains("\"op\":\"send_once\""), "{told:?}");
    let (socket, _serve) = old();
    let mut conn = Conn::open(&socket).await.unwrap();
    failed.push(conn.reply(ROOM, "$e", "x", Some(&key)).await.map(drop));
    let (socket, _serve) = old();
    let mut conn = Conn::open(&socket).await.unwrap();
    let edit = conn.edit(ROOM, "$e", "[a] ", "[a] x", Some(&key)).await;
    failed.push(edit.map(drop));
    let (socket, serve) = old();
    let file = Taken {
        name: "a.txt".into(),
        bytes: b"abc\n".to_vec(),
    };
    let with = With {
        key: Some(&key),
        ..With::default()
    };
    failed.push(give(&socket, ROOM, with, file).await.map(drop));
    assert_eq!(serve.await.unwrap().len(), 1);
    for failed in failed {
        let failed = failed.unwrap_err();
        assert!(matches!(failed, ClientError::NoRetryKeys), "{failed:?}");
        assert_eq!(failed.exit_code(), exit::REFUSED);
        let told = failed.message("bot");
        assert!(
            told.contains("too old for a retry key; nothing was sent")
                && told.contains("restart serve with version 1.9.5 or newer"),
            "{told}"
        );
    }
    // Any other refusal of a request stays what it is.
    let refusal = Refusal::bad("\"key\" must be one emoji").line();
    let (socket, _serve) = scripted(&dir, vec![format!("{refusal}\n").into_bytes()]);
    let mut conn = Conn::open(&socket).await.unwrap();
    assert!(matches!(
        conn.react(ROOM, "$e", "ok").await,
        Err(ClientError::Refused(_))
    ));
}

#[test]
fn every_failure_has_its_exit_code_and_says_what_to_do() {
    let not_running = ClientError::NotRunning;
    assert_eq!(not_running.exit_code(), 3);
    let told = not_running.message("bot");
    assert!(told.contains("matrix-rat --profile bot serve"), "{told}");
    let refused = ClientError::Refused(Refusal::new(proto::Code::Ambiguous, "ambiguous: x"));
    assert_eq!(refused.exit_code(), 4);
    assert!(refused.message("bot").contains("ambiguous"));
    assert_eq!(ClientError::Protocol("odd").exit_code(), 1);
    assert_eq!(ClientError::Unsure.exit_code(), 1);
    assert_eq!(
        ClientError::Io(std::io::ErrorKind::BrokenPipe.into()).exit_code(),
        1
    );
    assert_eq!((exit::OK, exit::USAGE), (0, 2));
}
