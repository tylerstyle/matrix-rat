use std::time::Duration;

use tokio::io::AsyncWriteExt;

use crate::agent::proto::{self, Code, Msg, Read, Request, Upload};
use crate::agent::serve::Limits;
use crate::agent::serve::tests::Raw;
use crate::agent::testing::{ANN, BOT, ROOM, ROOM_NAME, World, doubted, message, picture, quick};
use crate::matrix::MatrixEvent;

/// A connection that has asked for the file of a message, was told which message that
/// is, and has said that it wants the file.
async fn wanting(world: &World, event_id: &str) -> Raw {
    let mut raw = Raw::open(&world.socket()).await;
    raw.offered(event_id).await;
    raw.say(&proto::fetch_line()).await;
    raw
}

#[tokio::test]
async fn a_download_tells_the_message_first_and_fetches_nothing_that_is_turned_down() {
    let world = World::start("offer", vec![picture("$p", ANN), message("$t", ANN, "x")]).await;
    // Bytes that would be lines, and a name that would be a path.
    let file = b"\x89PNG\r\n\x1a\n\n{\"ok\":false}\n".to_vec();
    world.put_file("$p", "photo.png", file.clone());
    let mut raw = Raw::open(&world.socket()).await;
    let offer = raw.offered("$p").await;
    assert_eq!(offer["room"], ROOM);
    assert_eq!(offer["name"], "photo.png");
    assert_eq!(offer["message"]["event_id"], "$p");
    assert_eq!(offer["message"]["verified"], true);
    assert_eq!(offer["message"]["media"]["kind"], "image");
    assert!(offer.get("bytes").is_none());
    // The client goes away: that is all.
    drop(raw);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(world.fetched().is_empty());

    // It wants the file: its length and type, its bytes, and the connection goes on.
    let mut raw = wanting(&world, "$p").await;
    let header = raw.header().await;
    assert_eq!(header["bytes"], file.len());
    assert_eq!(header["mime"], "image/png");
    assert_eq!(raw.bytes(file.len()).await.unwrap(), file);
    assert_eq!(world.fetched(), ["$p"]);
    raw.say(r#"{"op":"rooms"}"#).await;
    assert_eq!(raw.header().await["count"], 2);
    for _ in 0..2 {
        raw.line().await;
    }

    // Nothing to be had: a message without a file, one that is not there, one of
    // another room.
    let offer = raw.offered("$t").await;
    assert_eq!(offer["message"]["event_id"], "$t");
    raw.say(&proto::fetch_line()).await;
    assert!(raw.refused().await.message.contains("no file"));
    raw.say(r#"{"op":"download","room":"Agents","event_id":"$none"}"#)
        .await;
    assert!(raw.refused().await.message.contains("no such message"));
    raw.say(r#"{"op":"download","room":"Other","event_id":"$p"}"#)
        .await;
    assert!(raw.refused().await.message.contains("no such message"));
    assert_eq!(world.fetched().len(), 1);
    world.stop().await;
}

/// Whatever a client makes of a message, `serve` itself hands over no file of one that
/// is not from a verified sender.
#[tokio::test]
async fn no_file_of_a_message_that_is_not_verified_leaves_serve() {
    let deleted = Msg {
        kind: "redacted".into(),
        ..doubted("$3", ANN, "", None, "redacted")
    };
    let locked = crate::agent::testing::locked("$4", ANN);
    let world = World::start(
        "unverified",
        vec![
            doubted("$1", ANN, "x", None, "unverified_identity"),
            doubted("$2", ANN, "x", None, "not_encrypted"),
            deleted,
            locked,
        ],
    )
    .await;
    let mut raw = Raw::open(&world.socket()).await;
    for event_id in ["$1", "$2", "$3", "$4"] {
        world.put_file(event_id, "x", vec![1, 2, 3]);
        let offer = raw.offered(event_id).await;
        assert_eq!(offer["message"]["verified"], false);
        raw.say(&proto::fetch_line()).await;
        assert!(
            raw.refused().await.message.contains("verified"),
            "{event_id}"
        );
    }
    assert!(world.fetched().is_empty());
    world.stop().await;
}

/// After the message was told, a client says that it wants the file, or nothing.
/// Anything else ends the connection, and nothing is fetched for it or no longer.
#[tokio::test]
async fn what_a_client_says_in_the_middle_of_a_download_ends_it() {
    let world = World::start("middle", vec![picture("$p", ANN)]).await;
    world.put_file("$p", "x", vec![7; 100]);
    let mut raw = Raw::open(&world.socket()).await;
    raw.offered("$p").await;
    raw.say(r#"{"op":"rooms"}"#).await;
    assert_eq!(raw.refused().await.code, Code::BadRequest);
    assert_eq!(raw.hear().await, Read::Eof);
    assert!(world.fetched().is_empty());

    // While the file is on its way: a request, and less than a line.
    world.slow_files(true);
    let request = b"{\"op\":\"send\",\"room\":\"Agents\",\"text\":\"now\"}\n";
    for (n, said) in [(1, &request[..]), (2, b"x")] {
        let mut raw = wanting(&world, "$p").await;
        world
            .until("the file is asked for", |world| world.fetched().len() == n)
            .await;
        raw.give(said).await;
        assert_eq!(raw.hear().await, Read::Eof);
        world
            .until("it is given up", |world| world.given_up() == n)
            .await;
    }
    assert!(world.sent().is_empty());
    world.stop().await;
}

/// Two files are on their way at once. The next one waits until one of them has
/// arrived, or until whoever wanted it is gone.
#[tokio::test]
async fn two_files_at_a_time_are_fetched_and_a_client_that_goes_makes_room() {
    let world = World::start("two", vec![picture("$p", ANN)]).await;
    world.put_file("$p", "x", b"the file".to_vec());
    world.slow_files(true);
    let mut clients = Vec::new();
    for _ in 0..2 {
        clients.push(wanting(&world, "$p").await);
    }
    world
        .until("two are asked for", |world| world.fetched().len() == 2)
        .await;
    let mut third = wanting(&world, "$p").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(world.fetched().len(), 2);
    // One of the two goes.
    clients.pop();
    world
        .until("the third is asked for", |world| {
            world.given_up() == 1 && world.fetched().len() == 3
        })
        .await;
    let mut fourth = wanting(&world, "$p").await;
    world.slow_files(false);
    for raw in [&mut clients[0], &mut third, &mut fourth] {
        assert_eq!(raw.header().await["bytes"], 8);
        assert_eq!(raw.bytes(8).await.unwrap(), b"the file");
    }
    // And the places are free: two more, one after the other and then at once.
    let again = || async { wanting(&world, "$p").await.header().await["bytes"].as_u64() };
    assert_eq!(again().await, Some(8));
    assert_eq!(tokio::join!(again(), again()), (Some(8), Some(8)));
    world.stop().await;
}

/// A client that asks for a large file and does not read it holds a place no longer
/// than a line may take to be written.
#[tokio::test]
async fn a_client_that_does_not_read_its_file_is_dropped() {
    let limits = Limits {
        write: Duration::from_millis(300),
        // The end of the whole download is not what comes first here.
        transfer: Duration::from_secs(60),
        ..quick()
    };
    let messages = || vec![picture("$large", ANN), picture("$small", ANN)];
    let world = World::start_with("deaf", messages(), limits).await;
    let large = vec![7u8; 8 * 1024 * 1024];
    world.put_file("$large", "x", large.clone());
    world.put_file("$small", "x", b"the file".to_vec());
    let mut deaf = Vec::new();
    for _ in 0..2 {
        deaf.push(wanting(&world, "$large").await);
    }
    world
        .until("both are asked for", |world| world.fetched().len() == 2)
        .await;
    // Both places are taken by clients that read nothing; a third gets its file. (The
    // socket holds all of it: `serve` never waits for this client, so that a machine that
    // stands still for a moment does not make it one that reads nothing.)
    let mut raw = wanting(&world, "$small").await;
    assert_eq!(raw.header().await["bytes"], 8);
    assert_eq!(raw.bytes(8).await.unwrap(), b"the file");
    // The time of each begins when its own file is there, so that one of them may still
    // have some left. What they find after it is no whole file.
    for mut raw in deaf {
        raw.hung_up().await;
        assert_eq!(raw.header().await["bytes"], large.len());
        let part = raw.bytes(large.len()).await;
        assert_eq!(part.unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
    }
    world.stop().await;

    // A client that reads gets a file of that size whole.
    let world = World::start("reads", messages()).await;
    world.put_file("$large", "x", large.clone());
    let mut raw = wanting(&world, "$large").await;
    assert_eq!(raw.header().await["bytes"], large.len());
    assert!(raw.bytes(large.len()).await.unwrap() == large);
    world.stop().await;
}

#[tokio::test]
async fn a_download_has_an_end_and_leaves_nothing_behind() {
    let limits = Limits {
        transfer: Duration::from_millis(400),
        ..quick()
    };
    let world = World::start_with("slow", vec![picture("$p", ANN)], limits).await;
    world.put_file("$p", "x", vec![7; 10]);
    world.slow_files(true);
    let mut raw = wanting(&world, "$p").await;
    assert_eq!(raw.refused().await.code, Code::Timeout);
    world
        .until("it is given up", |world| world.given_up() == 1)
        .await;
    world.stop().await;

    // `serve` stops while a file is on its way: the client does not wait for it.
    let mut world = World::start("stops", vec![picture("$p", ANN)]).await;
    world.put_file("$p", "x", vec![7; 10]);
    world.slow_files(true);
    let mut raw = wanting(&world, "$p").await;
    world
        .until("it is asked for", |world| world.fetched().len() == 1)
        .await;
    world.fake.stop().await;
    let mut last = raw.hear().await;
    if let Read::Line(line) = &last {
        assert!(matches!(proto::parse_header(line), Some(Err(_))), "{line}");
        last = raw.hear().await;
    }
    assert_eq!(last, Read::Eof);
    world.stop().await;
}

/// A file of `bytes` bytes for the room, with nothing said about it.
fn about(bytes: usize) -> Upload {
    Upload {
        room: ROOM_NAME.into(),
        name: "a.txt".into(),
        bytes,
        signature: None,
        caption: None,
        reply_to: None,
        key: None,
    }
}

#[tokio::test]
async fn a_file_is_wanted_first_and_then_taken_to_its_last_byte() {
    let world = World::start("upload", vec![message("$1", ANN, "one")]).await;
    // Bytes that would be requests.
    let file = b"{\"op\":\"send\",\"room\":\"Agents\",\"text\":\"x\"}\n\0\xff\n".to_vec();
    let mut raw = Raw::open(&world.socket()).await;
    raw.announce(Upload {
        name: "/home/ann/secret/a.txt".into(),
        signature: Some("[builder] ".into()),
        caption: Some("[builder] the\u{1b}[1m list".into()),
        reply_to: Some("$1".into()),
        ..about(file.len())
    })
    .await;
    // It comes in pieces, and nobody hears of it before it is whole.
    raw.give(&file[..7]).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(world.rooms_asked().is_empty());
    raw.give(&file[7..]).await;
    assert_eq!(raw.header().await["event_id"], "$file-1");
    // The connection goes on, and a file may be sent without a word about it.
    raw.announce(about(file.len())).await;
    raw.give(&file).await;
    assert_eq!(raw.header().await["event_id"], "$file-2");
    raw.say(r#"{"op":"read","room":"Agents","limit":1}"#).await;
    assert_eq!(raw.header().await["count"], 1);
    let sent = world.sent_files();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        (sent[0].name.as_str(), &sent[0].bytes),
        ("a.txt", &file),
        "a name and no path"
    );
    assert_eq!(sent[0].signature.as_deref(), Some("[builder] "));
    assert_eq!(sent[0].caption.as_deref(), Some("[builder] the[1m list"));
    assert_eq!(sent[0].reply_to.as_deref(), Some("$1"));
    assert_eq!(sent[1].bytes, file);
    assert_eq!((&sent[1].signature, &sent[1].caption), (&None, &None));
    // What is in a file is no request, whatever it looks like.
    assert!(world.sent().is_empty());
    assert!(world.odd().is_empty(), "{:?}", world.odd());
    world.stop().await;
}

/// Too few bytes, too many, none for too long, and some that nobody asked for yet: the
/// connection ends, and the worker never hears of the file.
#[tokio::test]
async fn a_file_that_is_not_as_it_was_stated_is_not_sent() {
    let world = World::start("stated", Vec::new()).await;
    let ended = async |mut raw: Raw, code: Code, why: &str| {
        let refused = raw.refused().await;
        assert_eq!(refused.code, code, "{}", refused.message);
        assert!(refused.message.contains(why), "{}", refused.message);
        assert!(refused.message.contains("nothing was sent"));
        assert_eq!(raw.hear().await, Read::Eof);
    };
    // 10 stated and 5 sent, and then the end.
    let mut raw = Raw::open(&world.socket()).await;
    raw.announce(about(10)).await;
    raw.give(b"12345").await;
    raw.writer.shutdown().await.unwrap();
    ended(raw, Code::BadRequest, "fewer bytes").await;
    // 10 stated and 11 sent, at once.
    let mut raw = Raw::open(&world.socket()).await;
    raw.announce(about(10)).await;
    raw.give(b"1234567890\n").await;
    ended(raw, Code::BadRequest, "more came").await;
    // 10 stated and 5 sent, and then nothing; once more than there are places. (Only here is
    // the time short: the others are to have theirs, however slow the machine is.)
    let limits = Limits {
        write: Duration::from_millis(300),
        ..quick()
    };
    let hasty = World::start_with("hasty", Vec::new(), limits).await;
    for _ in 0..3 {
        let mut raw = Raw::open(&hasty.socket()).await;
        raw.announce(about(10)).await;
        raw.give(b"12345").await;
        ended(raw, Code::Timeout, "in time").await;
    }
    assert!(hasty.rooms_asked().is_empty() && hasty.sent_files().is_empty());
    hasty.stop().await;
    // A client that does not wait to be asked: its bytes are no requests either.
    let file = br#"{"op":"send","room":"Agents","text":"x"}"#;
    let mut raw = Raw::open(&world.socket()).await;
    let request = Request::Upload(about(file.len() + 1)).line();
    let all = [request.as_bytes(), b"\n", file, b"\n"].concat();
    raw.give(&all).await;
    ended(raw, Code::BadRequest, "before the file was wanted").await;
    assert!(world.rooms_asked().is_empty(), "the worker was asked");
    assert!(world.sent().is_empty() && world.sent_files().is_empty());
    // The places are free again.
    for _ in 0..3 {
        let mut raw = Raw::open(&world.socket()).await;
        raw.announce(about(1)).await;
        raw.give(b"1").await;
        raw.header().await;
    }
    world.stop().await;
}

/// What is wrong with it is said before a byte of the file is on its way, and the
/// connection ends there: what comes after is not read as requests.
#[tokio::test]
async fn a_file_that_cannot_be_sent_is_not_wanted() {
    let world = World::start("unwanted", Vec::new()).await;
    let mut raw = Raw::open(&world.socket()).await;
    raw.say(
        &Request::Upload(Upload {
            room: "Nowhere".into(),
            ..about(3)
        })
        .line(),
    )
    .await;
    assert_eq!(raw.refused().await.code, Code::NotFound);
    assert_eq!(raw.hear().await, Read::Eof);
    let mut raw = Raw::open(&world.socket()).await;
    for wrong in [
        Upload {
            signature: Some("[builder] ".into()),
            caption: Some("unsigned".into()),
            ..about(3)
        },
        Upload {
            signature: Some("builder".into()),
            ..about(3)
        },
        about(0),
        about(proto::MAX_FILE + 1),
        Upload {
            reply_to: Some("one".into()),
            ..about(3)
        },
    ] {
        raw.say(&Request::Upload(wrong).line()).await;
        assert_eq!(raw.refused().await.code, Code::BadRequest);
    }
    // Whether the message that is answered is there, only the server can say.
    let mut raw = Raw::open(&world.socket()).await;
    raw.announce(Upload {
        reply_to: Some("$none".into()),
        ..about(3)
    })
    .await;
    raw.give(b"abc").await;
    assert!(raw.refused().await.message.contains("no such message"));
    assert!(world.sent_files().is_empty());
    world.stop().await;
}

/// Whoever sends a file waits for the answer. One that goes away, or says something,
/// stops it.
#[tokio::test]
async fn a_client_that_goes_or_speaks_while_its_file_is_sent_stops_that() {
    let world = World::start("stirs", Vec::new()).await;
    world.slow_files(true);
    for speaks in [false, true] {
        let given_up = world.given_up();
        let mut raw = Raw::open(&world.socket()).await;
        raw.announce(about(3)).await;
        raw.give(b"abc").await;
        world
            .until("the file is with the worker", |world| world.sending() == 1)
            .await;
        if speaks {
            // Less than a line is enough.
            raw.give(b"x").await;
            assert_eq!(raw.hear().await, Read::Eof);
        } else {
            drop(raw);
        }
        world
            .until("it is given up", |world| world.given_up() == given_up + 1)
            .await;
    }
    world.slow_files(false);
    assert!(world.sent_files().is_empty());
    world.stop().await;
}

/// Files in and out share the two places: with two on their way out, nobody's bytes are
/// taken and nobody's file is fetched until one of them is through.
#[tokio::test]
async fn uploads_and_downloads_share_the_two_places() {
    let world = World::start("shared", vec![picture("$p", ANN)]).await;
    world.put_file("$p", "x", b"the file".to_vec());
    world.slow_files(true);
    let mut clients = Vec::new();
    for _ in 0..2 {
        let mut raw = Raw::open(&world.socket()).await;
        raw.announce(about(3)).await;
        raw.give(b"abc").await;
        clients.push(raw);
    }
    world
        .until("two are with the worker", |world| world.sending() == 2)
        .await;
    let mut down = wanting(&world, "$p").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(world.fetched().is_empty());
    // One of the two goes, and the download has its place.
    clients.pop();
    world
        .until("the download goes on", |world| world.fetched().len() == 1)
        .await;
    let mut up = Raw::open(&world.socket()).await;
    up.say(&Request::Upload(about(3)).line()).await;
    let early = tokio::time::timeout(Duration::from_millis(200), up.lines.next(None, None)).await;
    assert!(early.is_err(), "wanted without a place: {early:?}");
    world.slow_files(false);
    assert_eq!(down.header().await["bytes"], 8);
    assert_eq!(down.bytes(8).await.unwrap(), b"the file");
    assert_eq!(up.header().await["wants"], 3);
    up.give(b"abc").await;
    up.header().await;
    clients[0].header().await;
    assert_eq!(world.sent_files().len(), 2);
    world.stop().await;
}

#[tokio::test]
async fn an_upload_has_an_end_also_when_it_waits_for_a_place() {
    let limits = Limits {
        upload: Duration::from_millis(500),
        ..quick()
    };
    let world = World::start_with("slowup", Vec::new(), limits).await;
    world.slow_files(true);
    let mut clients = Vec::new();
    for _ in 0..2 {
        let mut raw = Raw::open(&world.socket()).await;
        raw.announce(about(3)).await;
        clients.push(raw);
    }
    // Both places are taken by clients that send nothing.
    let mut third = Raw::open(&world.socket()).await;
    third.say(&Request::Upload(about(3)).line()).await;
    for raw in &mut clients {
        let refused = raw.refused().await;
        assert_eq!(refused.code, Code::Timeout);
        assert!(refused.message.contains("nothing was sent"));
    }
    // The third came a little later, and either had its place just then or gave up.
    let line = third.line().await;
    assert!(proto::parse_header(&line).is_some(), "{line}");
    drop(third);
    // One that is with the worker for too long.
    let mut raw = Raw::open(&world.socket()).await;
    raw.announce(about(3)).await;
    raw.give(b"abc").await;
    let refused = raw.refused().await;
    assert_eq!(refused.code, Code::Timeout);
    assert!(
        refused.message.contains("may or may not have been sent"),
        "{}",
        refused.message
    );
    world
        .until("it is given up", |world| world.given_up() == 1)
        .await;
    world.stop().await;
}

/// `serve` stops, or its session starts again, in the middle: the client is told
/// whether the file can be in the room.
#[tokio::test]
async fn an_upload_that_is_cut_off_says_whether_it_may_have_been_sent() {
    let sending = async |name: &str| {
        let world = World::start(name, Vec::new()).await;
        world.slow_files(true);
        let mut sending = Raw::open(&world.socket()).await;
        sending.announce(about(3)).await;
        sending.give(b"abc").await;
        world
            .until("the file is with the worker", |world| world.sending() == 1)
            .await;
        (world, sending)
    };
    let (world, mut again) = sending("cutup").await;
    world.fake.tell(MatrixEvent::LoggedIn {
        user_id: BOT.into(),
    });
    let refused = again.refused().await;
    assert_eq!(refused.code, Code::Failed);
    assert!(refused.message.contains("may or may not have been sent"));
    world.stop().await;

    let (mut world, mut sending) = sending("cutoff").await;
    let mut coming = Raw::open(&world.socket()).await;
    coming.announce(about(3)).await;
    coming.give(b"a").await;
    world.fake.stop().await;
    for (raw, told) in [
        (&mut sending, "may or may not have been sent"),
        (&mut coming, "nothing was sent"),
    ] {
        let refused = raw.refused().await;
        assert_eq!(refused.code, Code::Stopping);
        assert!(refused.message.contains(told), "{}", refused.message);
        assert_eq!(raw.hear().await, Read::Eof);
    }
    assert!(world.sent_files().is_empty());
    world.stop().await;
}
