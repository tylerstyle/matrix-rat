//! Writing an archive, into a file or into memory: its words, the days and names in it, its limits, and
//! that nothing is left of one that was given up.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::watch;

use super::{ban_and_member, namesakes, temp, write, write_bytes, write_to};
use crate::archive::Stamp;
use crate::collect::tests::{AT, said, written_at};
use crate::collect::{Cut, Span};
use crate::files::NewFile;
use crate::matrix::collect::{Archived, CappedVec, Progress, archive};
use crate::matrix::safety::IgnoredSet;
use crate::model::Message;
use crate::time::{Instant, Zone};

#[test]
fn an_archive_is_written_to_a_new_private_file_with_the_days_it_covers() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp("archive-write");
    let day = 86_400_000;
    let mut old = said("Ann", "too old");
    old.sent_at = Some(AT - 10 * day);
    let mut first = said("Ann", "# hello");
    first.sent_at = Some(AT - 2 * day);
    let marker = Message {
        kind: crate::model::MsgKind::ReadMarker,
        ..Message::default()
    };
    let messages = vec![old, first, marker, said("Bob", "bye")];
    let now = written_at();
    let stop = AtomicBool::new(false);
    let name = crate::archive::file_name("Plans / 2026", now.at.date());
    let (path, count) = write(
        NewFile::create(&dir, &name).unwrap(),
        || messages.clone().into_iter(),
        &[],
        Some(AT - 7 * day),
        None,
        "Plans / 2026",
        &now,
        &stop,
    )
    .unwrap();
    assert_eq!(path, dir.join("Plans-2026-2026-11-20.md"));
    assert_eq!(count, 2);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("# Plans / 2026\n\n"), "{text}");
    assert!(
        text.contains("Messages from 2026-11-18 to 2026-11-20.\n"),
        "{text}"
    );
    assert!(
        text.contains("Times are local time (UTC+00:00).\n"),
        "{text}"
    );
    assert!(text.contains("Text only:"), "{text}");
    assert!(
        text.contains("## 2026-11-18, Wednesday\n\n**14:03 Ann**\\\n\\# hello\n"),
        "{text}"
    );
    assert!(text.ends_with("**14:03 Bob**\\\nbye\n\n"), "{text}");
    assert!(!text.contains("too old"), "{text}");
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    // Again: beside the first, which stays as it is.
    let (second, _) = write(
        NewFile::create(&dir, &name).unwrap(),
        || messages.clone().into_iter(),
        &[],
        None,
        Some(Cut::Limit),
        "Plans / 2026",
        &now,
        &stop,
    )
    .unwrap();
    assert_eq!(second, dir.join("Plans-2026-2026-11-20 (1).md"));
    let all = std::fs::read_to_string(&second).unwrap();
    assert!(
        all.contains("too old") && all.contains("Not complete:"),
        "{all}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    let _ = std::fs::remove_dir_all(&dir);
}

/// An archive counts the room's members too.
#[test]
fn an_archive_tells_apart_whom_a_line_is_about_from_a_member_of_the_same_name() {
    let dir = temp("archive-member-namesake");
    let (ban, members) = ban_and_member();
    let now = written_at();
    let (path, _) = write(
        NewFile::create(&dir, "members.md").unwrap(),
        || std::iter::once(ban.clone()),
        &members,
        None,
        None,
        "Room",
        &now,
        &AtomicBool::new(false),
    )
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("bob (@bob:elsewhere.org) was banned by carol"),
        "{text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// An archive names two people of one name with their IDs, as the timeline does.
#[test]
fn an_archive_tells_apart_two_people_of_one_name() {
    let dir = temp("archive-namesakes");
    let messages = namesakes();
    let now = written_at();
    let (path, _) = write(
        NewFile::create(&dir, "namesakes.md").unwrap(),
        || messages.clone().into_iter(),
        &[],
        None,
        None,
        "Room",
        &now,
        &AtomicBool::new(false),
    )
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("**14:03 bob (@bob:example.org)**\\\nhere\n"),
        "{text}"
    );
    assert!(
        text.contains("**14:03 bob (@bob:elsewhere.org)**\\\nthere\n"),
        "{text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_forged_old_date_keeps_no_message_out_of_an_archive_of_the_last_days() {
    let dir = temp("archive-forged");
    let day = 86_400_000;
    let at = |body: &str, at: u64| {
        let mut message = said("Ann", body);
        message.sent_at = Some(at);
        message
    };
    let messages = vec![
        at("really old", AT - 20 * day),
        at("also old", AT - 19 * day),
        at("recent", AT - day),
        // Between newer ones, whatever it claims.
        at("claims to be from 1970", 1),
        at("newest", AT),
    ];
    let now = written_at();
    let stop = AtomicBool::new(false);
    let (path, count) = write(
        NewFile::create(&dir, "forged.md").unwrap(),
        || messages.clone().into_iter(),
        &[],
        Some(AT - 7 * day),
        None,
        "Plans",
        &now,
        &stop,
    )
    .unwrap();
    assert_eq!(count, 3);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("claims to be from 1970"), "{text}");
    assert!(text.contains("recent") && text.contains("newest"), "{text}");
    assert!(!text.contains("old\n"), "{text}");
    // The days it covers are the oldest and the newest in it, in whatever order.
    assert!(
        text.contains("Messages from 1970-01-01 to 2026-11-20.\n"),
        "{text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_archive_that_is_given_up_leaves_no_file() {
    let dir = temp("archive-stop");
    let now = written_at();
    let stop = AtomicBool::new(true);
    let messages = vec![said("Ann", "one")];
    assert!(
        write(
            NewFile::create(&dir, "Plans.md").unwrap(),
            || messages.clone().into_iter(),
            &[],
            None,
            None,
            "Plans",
            &now,
            &stop
        )
        .is_err()
    );
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    // Given up after the last message, before the file has its name: the same.
    assert!(
        write(
            NewFile::create(&dir, "Plans.md").unwrap(),
            std::iter::empty,
            &[],
            None,
            None,
            "Plans",
            &now,
            &stop
        )
        .is_err()
    );
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn archive_writes_markdown_into_memory_and_stops_when_given_up() {
    let now = written_at();
    let stop = AtomicBool::new(false);
    let messages = vec![said("Ann", "first line"), said("Bob", "second line")];
    let (bytes, count, cut) = write_bytes(
        10_000,
        || messages.clone().into_iter(),
        &[],
        None,
        None,
        "Plans",
        &now,
        &stop,
    )
    .unwrap();
    assert_eq!(count, 2);
    assert_eq!(cut, None);
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.contains("# Plans"), "{text}");
    assert!(
        text.contains("first line") && text.contains("second line"),
        "{text}"
    );
    assert!(!text.contains("Not complete"), "{text}");

    // Over the byte cap: the oldest go, as many of the newest as fit stay, and the
    // archive says why it is not complete.
    // They are of several days, and the server of one of the newest claims another time.
    let many: Vec<Message> = (0..20)
        .map(|i| Message {
            sent_at: Some(if i == 18 { 1 } else { AT + i / 3 * 86_400_000 }),
            ..said("Ann", &format!("entry-{i:02}: {}", "x".repeat(40)))
        })
        .collect();
    let bytes_of = |cap: usize, messages: &[Message]| {
        write_bytes(
            cap,
            || messages.iter().cloned(),
            &[],
            None,
            None,
            "Plans",
            &now,
            &stop,
        )
    };
    // The newest `n` of `messages` under the header of an archive cut by its size.
    let newest = |n: usize, messages: &[Message]| {
        write_to(
            Vec::new(),
            || messages[messages.len() - n..].iter().cloned(),
            &[],
            None,
            Some(Cut::Size),
            "Plans",
            &now,
            &stop,
        )
        .unwrap()
        .0
    };
    let (full, full_count, full_cut) = bytes_of(100_000, &many).unwrap();
    assert_eq!((full_count, full_cut), (20, None));
    // Exactly as large as the limit: whole, and not marked.
    let (exact, exact_count, exact_cut) = bytes_of(full.len(), &many).unwrap();
    assert_eq!(
        (exact.as_slice(), exact_count, exact_cut),
        (full.as_slice(), 20, None)
    );
    // Any smaller limit that has room for the newest two. (These alone name the days that
    // all of them do; with one day less to name, one that would just fit may be left out.)
    for cap in newest(2, &many).len()..full.len() {
        let (capped, capped_count, capped_cut) = bytes_of(cap, &many).unwrap();
        assert!(capped.len() <= cap, "{} over {cap}", capped.len());
        assert!(capped.capacity() <= cap, "{} over {cap}", capped.capacity());
        assert_eq!(capped_cut, Some(Cut::Size));
        assert!((2..20).contains(&capped_count), "{capped_count}");
        // The newest that fit, and no fewer: one more would not.
        assert_eq!(capped, newest(capped_count, &many));
        assert!(newest(capped_count + 1, &many).len() > cap, "{cap}");
        let text = String::from_utf8(capped).unwrap();
        assert!(
            text.contains(
                "Not complete: an archive in the browser holds at most 100 MB; \
                 these are the newest."
            ),
            "{text}"
        );
        assert!(
            text.contains("entry-19:") && !text.contains("entry-00:"),
            "{text}"
        );
    }
    // The newest message alone is more than the limit: no message is left, and the
    // archive says so.
    let mut with_huge = many.clone();
    with_huge.push(said("Bob", &"y".repeat(5_000)));
    let cap = newest(0, &with_huge).len() + 100;
    let (empty, empty_count, empty_cut) = bytes_of(cap, &with_huge).unwrap();
    assert_eq!((empty_count, empty_cut), (0, Some(Cut::Size)));
    let text = String::from_utf8(empty).unwrap();
    assert!(
        text.contains("No messages.") && text.contains("holds at most"),
        "{text}"
    );
    // Not even the header fits: refused.
    assert!(bytes_of(10, &many).is_err());

    stop.store(true, Ordering::Relaxed);
    assert!(
        write_bytes(
            10_000,
            || messages.clone().into_iter(),
            &[],
            None,
            None,
            "Plans",
            &now,
            &stop,
        )
        .is_err()
    );
}

#[test]
fn an_archive_in_memory_never_allocates_past_its_limit() {
    use std::io::Write;

    let mut overflowed = false;
    let mut out = CappedVec {
        buf: Vec::new(),
        cap: 1_000,
        overflowed: &mut overflowed,
    };
    // A `Vec` that doubled freely would end with room for 1 280 bytes.
    for _ in 0..99 {
        out.write_all(b"0123456789").unwrap();
        assert!(out.buf.capacity() <= 1_000, "{}", out.buf.capacity());
    }
    // 990 written: eleven more would be past the limit, ten are just at it.
    assert!(out.write_all(b"0123456789a").is_err());
    assert_eq!(out.buf.len(), 990);
    out.write_all(b"0123456789").unwrap();
    assert_eq!((out.buf.len(), out.buf.capacity()), (1_000, 1_000));
    assert!(out.write_all(b"!").is_err());
    drop(out);
    assert!(overflowed);
}

#[test]
fn archived_debug_hides_paths_names_and_bytes() {
    let on_disk = Archived {
        saved: crate::files::Saved::Path("/home/alice/secret/Plans.md".into()),
        messages: 5,
        cut: None,
    };
    let shown = format!("{on_disk:?}");
    assert!(
        shown.contains("Path") && shown.contains("messages: 5"),
        "{shown}"
    );
    assert!(
        !shown.contains("alice") && !shown.contains("Plans"),
        "{shown}"
    );

    let in_memory = Archived {
        saved: crate::files::Saved::Bytes {
            name: "Secret-Room-2026-11-28.md".into(),
            mime: "text/markdown".into(),
            data: b"# Secret Room\nclassified text".to_vec().into(),
        },
        messages: 2,
        cut: Some(Cut::Limit),
    };
    let shown = format!("{in_memory:?}");
    assert!(
        shown.contains("Bytes(29 bytes)") && shown.contains("messages: 2"),
        "{shown}"
    );
    for leaked in ["Secret-Room", "text/markdown", "Secret Room", "classified"] {
        assert!(!shown.contains(leaked), "{shown}");
    }
}

#[test]
fn an_empty_room_gives_an_archive_that_says_so() {
    let dir = temp("archive-empty");
    let now = written_at();
    let stop = AtomicBool::new(false);
    let (path, count) = write(
        NewFile::create(&dir, "Plans.md").unwrap(),
        std::iter::empty,
        &[],
        None,
        None,
        "Plans",
        &now,
        &stop,
    )
    .unwrap();
    assert_eq!(count, 0);
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("No messages.\n")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_folder_that_cannot_be_written_to_is_said_before_anything_is_loaded() {
    // What `archive` does first, and what it then says.
    let dir = temp("archive-no-folder");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("in-the-way"), "a file, not a folder").unwrap();
    assert!(NewFile::create(&dir.join("in-the-way"), "Plans.md").is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn write_and_write_bytes_iterate_messages_only_once() {
    use std::sync::atomic::AtomicUsize;

    let dir = temp("archive-single-pass");
    let now = written_at();
    let stop = AtomicBool::new(false);
    let messages: Vec<Message> = (0..10)
        .map(|i| said("Ann", &format!("message {i}: {}", "x".repeat(40))))
        .collect();

    // 1. `write` to file calls `messages()` once.
    let calls = AtomicUsize::new(0);
    let (_path, count) = write(
        NewFile::create(&dir, "once.md").unwrap(),
        || {
            calls.fetch_add(1, Ordering::Relaxed);
            messages.clone().into_iter()
        },
        &[],
        None,
        None,
        "Once",
        &now,
        &stop,
    )
    .unwrap();
    assert_eq!(count, 10);
    assert_eq!(calls.load(Ordering::Relaxed), 1);

    // 2. `write_bytes` (fits within cap) calls `messages()` once.
    let calls = AtomicUsize::new(0);
    let (_bytes, count, cut) = write_bytes(
        100_000,
        || {
            calls.fetch_add(1, Ordering::Relaxed);
            messages.clone().into_iter()
        },
        &[],
        None,
        None,
        "Once",
        &now,
        &stop,
    )
    .unwrap();
    assert_eq!(count, 10);
    assert_eq!(cut, None);
    assert_eq!(calls.load(Ordering::Relaxed), 1);

    // 3. `write_bytes` (overflows cap -> Cut::Size) STILL calls `messages()` only once.
    let calls = AtomicUsize::new(0);
    let (_bytes, count, cut) = write_bytes(
        650,
        || {
            calls.fetch_add(1, Ordering::Relaxed);
            messages.clone().into_iter()
        },
        &[],
        None,
        None,
        "Once",
        &now,
        &stop,
    )
    .unwrap();
    assert!(count < 10 && count > 0, "count={count}");
    assert_eq!(cut, Some(Cut::Size));
    assert_eq!(calls.load(Ordering::Relaxed), 1);

    let _ = std::fs::remove_dir_all(&dir);
}

/// Natively nobody would come back to a writer that waits: it is given up, not taken for
/// one that is through.
#[test]
fn a_writer_that_would_wait_is_an_error() {
    assert!(archive::at_once(std::future::pending::<std::io::Result<()>>()).is_err());
    assert!(archive::at_once(std::future::ready(Ok(()))).is_ok());
}

/// The whole text of an archive, word for word, and the same room cut at a size limit.
#[test]
fn an_archive_is_these_words() {
    const DAY: u64 = 86_400_000;
    /// 2026-04-12, 13:20 in UTC.
    const NOON: u64 = 1_776_000_000_000;
    let now = Stamp::new(
        Zone::UTC,
        jiff::Timestamp::from_millisecond(i64::try_from(NOON + 3 * DAY).unwrap()).unwrap(),
    );
    // Two people go by the name Alice, and a member who wrote nothing by Bob's.
    let members = [
        ("Alice".to_owned(), "@alice2:example.org".to_owned()),
        ("Bob".to_owned(), "@bob2:example.org".to_owned()),
    ];
    let by = |sender: &str, id: &str, at: u64, body: &str| Message {
        sender_id: Some(id.to_owned()),
        sent_at: Some(at),
        ..said(sender, body)
    };
    let messages = [
        by("Dora", "@dora:example.org", NOON - 10 * DAY, "too old"),
        by("Alice", "@alice1:example.org", NOON, "# one"),
        Message {
            edited: true,
            ..by("Alice", "@alice2:example.org", NOON + 60_000, "two\nlines")
        },
        Message {
            kind: crate::model::MsgKind::ReadMarker,
            ..Message::default()
        },
        Message {
            reply_to: Some(("Alice".to_owned(), "# one".to_owned())),
            reply_sender: Some("@alice1:example.org".to_owned()),
            ..by("Bob", "@bob:example.org", NOON + DAY, "three")
        },
        // Its server claims another time: it stays where the room has it.
        by("Cleo", "@cleo:example.org", 10_000, "four"),
        by("Cleo", "@cleo:example.org", NOON + DAY + 120_000, "five"),
    ];
    let since = Some(NOON - DAY);
    let stop = AtomicBool::new(false);

    let head = "\
# Fixed words

Archive of a Matrix room, written by matrix-rat on 2026-04-15 at 13:20.
Times are local time (UTC+00:00).
";
    let named = "
Text only: pictures, files, voice messages and other attachments are named, not included.
";
    let first_day = "
## 2026-04-12, Sunday

**13:20 Alice (@alice1:example.org)**\\
\\# one

**13:21 Alice (@alice2:example.org)** (edited)\\
two\\
lines

## 2026-04-13, Monday

**13:20 Bob (@bob:example.org)**\\
↪ Alice (@alice1:example.org): # one\\
three
";
    let last = "
## 1970-01-01, Thursday

**00:00 Cleo**\\
four

## 2026-04-13, Monday

**13:22 Cleo**\\
five

";
    for (cut, why) in [
        (None, ""),
        (
            Some(Cut::Limit),
            "\nNot complete: the room has more messages than one archive takes; these are \
             the newest.\n",
        ),
        (
            Some(Cut::LoadFailed),
            "\nNot complete: older messages could not be loaded when this was written.\n",
        ),
    ] {
        let days = "Messages from 1970-01-01 to 2026-04-13.\n";
        let whole = format!("{head}{days}{named}{why}{first_day}{last}");
        let dir = temp("archive-words");
        let (path, count) = write(
            NewFile::create(&dir, "Words.md").unwrap(),
            || messages.iter().cloned(),
            &members,
            since,
            cut,
            "Fixed words",
            &now,
            &stop,
        )
        .unwrap();
        let on_disk = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((on_disk.as_str(), count), (whole.as_str(), 5));

        let in_memory = |cap: usize| {
            let (bytes, count, cut) = write_bytes(
                cap,
                || messages.iter().cloned(),
                &members,
                since,
                cut,
                "Fixed words",
                &now,
                &stop,
            )
            .unwrap();
            (String::from_utf8(bytes).unwrap(), count, cut)
        };
        assert_eq!(in_memory(whole.len()), (whole.clone(), 5, cut));

        // Room for the two newest, to the byte. Nobody else is called Alice or Bob in
        // what is left, and the archive names its own reason for not being complete.
        let newest = format!(
            "{head}{days}{named}\nNot complete: an archive in the browser holds at most \
             100 MB; these are the newest.\n{last}"
        );
        assert_eq!(
            in_memory(newest.len()),
            (newest.clone(), 2, Some(Cut::Size))
        );
    }
}

/// End-to-end M3 test through `archive::archive_at`: when `/messages` fails on the
/// first page and the room's event cache is empty, `archive_at` returns an error and
/// leaves ZERO files in the target directory.
#[tokio::test]
pub(super) async fn first_page_failure_empty_cache_through_archive_at_leaves_no_file() {
    use matrix_sdk::authentication::matrix::MatrixSession;
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::{device_id, room_id, user_id};
    use matrix_sdk::{AuthSession, Client, SessionMeta, SessionTokens};
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let (status, body) = if first_line.contains("/versions") {
                    ("200 OK", r#"{"versions":["v1.11"]}"#.to_owned())
                } else if first_line.contains("/sync") {
                    (
                        "200 OK",
                        json!({
                            "next_batch": "b1",
                            "rooms": {
                                "join": {
                                    "!empty:localhost": {
                                        "state": { "events": [] },
                                        "timeline": {
                                            "events": [],
                                            "limited": false,
                                            "prev_batch": "p1"
                                        }
                                    }
                                }
                            }
                        })
                        .to_string(),
                    )
                } else if first_line.contains("/messages") {
                    (
                        "403 Forbidden",
                        r#"{"errcode":"M_FORBIDDEN","error":"forbidden"}"#.to_owned(),
                    )
                } else {
                    ("200 OK", "{}".to_owned())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    let client = Client::builder()
        .homeserver_url(format!("http://{addr}"))
        .build()
        .await
        .unwrap();
    client
        .restore_session(AuthSession::Matrix(MatrixSession {
            meta: SessionMeta {
                user_id: user_id!("@alice:localhost").to_owned(),
                device_id: device_id!("TESTDEV").to_owned(),
            },
            tokens: SessionTokens {
                access_token: "tok".to_owned(),
                refresh_token: None,
            },
        }))
        .await
        .unwrap();
    client.sync_once(SyncSettings::default()).await.unwrap();
    let room = client
        .get_room(room_id!("!empty:localhost"))
        .expect("synced empty room");

    let dir = temp("archive-m3-empty");
    let (_ignored_tx, ignored_rx) = watch::channel(IgnoredSet::default());
    let (ev_tx, _ev_rx) = crate::matrix::matrix_event_channel();
    let progress = Progress::new(&ev_tx, 1);
    let started = Instant::now();
    let err = archive::archive_at(
        &room,
        Span::Everything,
        crate::files::SaveTo::Dir(dir.clone()),
        "Empty".to_owned(),
        &ignored_rx,
        &progress,
        crate::archive::Stamp::now(),
    )
    .await
    .expect_err("empty cache after first-page failure must error through archive_at");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "first-page M3 failure test must finish in < 5 s, took {elapsed:?}"
    );
    assert!(!err.to_string().is_empty());
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        0,
        "failed archive_at must leave no file on disk"
    );
    let _ = std::fs::remove_dir_all(&dir);
    server.abort();
}
