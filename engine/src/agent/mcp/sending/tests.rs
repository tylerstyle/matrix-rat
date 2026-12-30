use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::agent::mcp::tests::{Session, begin_wait, ids};
use crate::agent::proto::{self, LineReader, Msg, Read, Trust};
use crate::agent::testing::{ANN, Dir, OTHER_ROOM, OTHER_ROOM_NAME, ROOM, World, message, own};

/// The tool that sends files is there when the user has named folders for them, with or
/// without a user whose word counts, and says where they are and what sending means.
#[tokio::test]
async fn files_can_be_sent_only_with_a_folder_to_send_from() {
    let world = World::start("mcp-senddir", Vec::new()).await;
    let (one, two) = (Dir::new("mcp-out-one"), Dir::new("mcp-out-two"));
    std::fs::write(one.path().join("a.txt"), b"a").unwrap();
    let (one, two) = (one.path().to_owned(), two.path().to_owned());
    let folders = [one.clone(), two.clone()];
    let user = [ANN];
    let cases: [(&[&str], &[std::path::PathBuf]); 4] =
        [(&user, &folders), (&[], &folders), (&user, &[]), (&[], &[])];
    for (users, send) in cases {
        let mut session =
            Session::start_files(world.socket(), users, Trust::Verified, None, None, send);
        let answer = session.request("tools/list", json!({})).await;
        let tools = answer["result"]["tools"].as_array().unwrap();
        let named = |name: &str| tools.iter().find(|tool| tool["name"] == name);
        assert_eq!(named("send_media").is_some(), !send.is_empty());
        let waiting = named("wait_for_message").unwrap()["description"]
            .as_str()
            .unwrap();
        assert_eq!(waiting.contains("send_media"), !send.is_empty());
        if let Some(tool) = named("send_media") {
            let schema = &tool["inputSchema"];
            assert_eq!(schema["required"], json!(["path"]));
            assert_eq!(schema["additionalProperties"], json!(false));
            let known = schema["properties"].as_object().unwrap();
            assert_eq!(
                known.keys().collect::<Vec<_>>(),
                ["caption", "path", "reply_to", "retry_key"]
            );
            let text = tool["description"].as_str().unwrap();
            for folder in [&one, &two] {
                let folder = folder.canonicalize().unwrap();
                assert!(text.contains(folder.to_str().unwrap()), "{text}");
            }
            for said in [
                "Everyone in the room can see it and keep it",
                "cannot be taken back",
                "never send secrets",
                "look at what is in the file first",
                "One file per call",
                "25 MiB",
                "begins with a dot",
                "the place too",
                "unless the user has the metadata of pictures removed",
                "\"[builder] …\"",
            ] {
                assert!(text.contains(said), "{said} not in {text}");
            }
            if users.is_empty() {
                assert!(!answer.to_string().contains("from_user"), "{answer}");
            }
        } else {
            let told = session
                .refused("send_media", json!({ "path": "a.txt" }))
                .await;
            assert!(told.contains("--send-dir"), "{told}");
        }
        session.end().await;
    }
    assert!(world.rooms_asked().is_empty());
    world.stop().await;
}

/// What an agent sends is signed, with a caption and without, goes to the one room, and
/// is what lies in its folder at that name.
#[tokio::test]
async fn send_media_signs_what_it_sends_and_reaches_nothing_but_its_folder() {
    let base = Dir::new("mcp-send");
    let folder = base.path().join("out");
    std::fs::create_dir_all(folder.join("in")).unwrap();
    std::fs::create_dir(folder.join(".git")).unwrap();
    std::fs::write(folder.join("a.txt"), b"some text").unwrap();
    std::fs::write(folder.join("in/b.txt"), b"more text").unwrap();
    std::fs::write(folder.join(".git/config"), b"secret").unwrap();
    std::fs::write(base.path().join("secret.txt"), b"secret").unwrap();
    std::os::unix::fs::symlink(base.path().join("secret.txt"), folder.join("way.txt")).unwrap();
    let real = folder.canonicalize().unwrap();
    let world = World::start("mcp-sendto", vec![message("$1", ANN, "which?")]).await;
    let mut session = Session::start_files(
        world.socket(),
        &[ANN],
        Trust::Verified,
        None,
        None,
        std::slice::from_ref(&folder),
    );
    let sent = session.ok("send_media", json!({ "path": "a.txt" })).await;
    assert_eq!(sent, json!({ "sent": true, "event_id": "$file-1" }));
    let whole = real.join("in/b.txt");
    for caption in [json!(null), json!(" \u{200b}")] {
        let arguments = json!({ "path": whole, "caption": caption });
        session.ok("send_media", arguments).await;
    }
    let arguments = json!({ "path": "in/b.txt", "caption": "the **list**", "reply_to": "$1" });
    session.ok("send_media", arguments).await;
    let files = world.sent_files();
    assert_eq!(files.len(), 4);
    for file in &files {
        assert_eq!(file.signature.as_deref(), Some("[builder] "));
    }
    assert_eq!(
        (files[0].name.as_str(), &*files[0].bytes),
        ("a.txt", &b"some text"[..])
    );
    assert_eq!(
        (files[1].name.as_str(), &*files[1].bytes),
        ("b.txt", &b"more text"[..])
    );
    assert!(files[..3].iter().all(|file| file.caption.is_none()));
    assert_eq!(files[3].caption.as_deref(), Some("[builder] the **list**"));
    assert_eq!(files[3].reply_to.as_deref(), Some("$1"));

    for (path, why) in [
        ("../secret.txt", "\"..\""),
        ("in/../a.txt", "\"..\""),
        ("way.txt", "link"),
        (".git/config", "dot"),
        ("none.txt", "no such file"),
        ("in", "not a plain file"),
        ("", "not a path"),
        ("/etc/passwd", "not in a folder"),
        (
            base.path().join("secret.txt").to_str().unwrap(),
            "not in a folder",
        ),
    ] {
        let told = session.refused("send_media", json!({ "path": path })).await;
        assert!(told.contains(why), "{path}: {told}");
        assert!(!told.contains(real.to_str().unwrap()), "{told}");
    }
    let long = "x".repeat(proto::MAX_TEXT);
    for arguments in [
        json!({}),
        json!({ "path": 7 }),
        json!({ "path": ["a.txt", "in/b.txt"] }),
        json!({ "path": "a.txt", "caption": 7 }),
        json!({ "path": "a.txt", "caption": long }),
        json!({ "path": "a.txt", "reply_to": "one" }),
        json!({ "path": "a.txt", "room": OTHER_ROOM }),
        json!({ "path": "a.txt", "name": "b.txt" }),
        json!({ "path": "a.txt", "reply_to": "$none" }),
    ] {
        session.refused("send_media", arguments).await;
    }
    assert_eq!(world.sent_files().len(), 4);
    assert_eq!(world.rooms_asked(), [ROOM]);
    assert!(world.sent().is_empty());
    assert!(world.odd().is_empty(), "{:?}", world.odd());
    session.end().await;
    world.stop().await;
}

/// A file can be the question: what was in the room before it is no answer, and what
/// comes after it is.
#[tokio::test]
async fn an_answer_to_a_file_that_was_sent_is_what_a_wait_finds() {
    for before in [vec![message("$1", ANN, "before")], Vec::new()] {
        let world = World::start("mcp-ask", before).await;
        let folder = Dir::new("mcp-ask-out");
        std::fs::write(folder.path().join("a.txt"), b"which?").unwrap();
        let mut session = Session::start_files(
            world.socket(),
            &[ANN],
            Trust::Verified,
            None,
            None,
            &[folder.path().to_owned()],
        );
        session.ok("send_media", json!({ "path": "a.txt" })).await;
        world.post(message("$2", ANN, "that one"));
        let found = session
            .ok("wait_for_message", json!({ "timeout_seconds": 5 }))
            .await;
        assert_eq!(ids(&found), ["$2"]);
        session.end().await;
        world.stop().await;
    }
}

/// A call that is cancelled stops what is on its way.
#[tokio::test]
async fn a_file_whose_call_is_cancelled_is_not_sent() {
    let world = World::start("mcp-up-cut", Vec::new()).await;
    world.slow_files(true);
    let folder = Dir::new("mcp-up-cut-out");
    std::fs::write(folder.path().join("a.txt"), b"a").unwrap();
    let mut session = Session::start_files(
        world.socket(),
        &[ANN],
        Trust::Verified,
        None,
        None,
        &[folder.path().to_owned()],
    );
    let id = session
        .begin("send_media", json!({ "path": "a.txt" }))
        .await;
    world
        .until("the file is with the worker", |world| world.sending() == 1)
        .await;
    session
        .say(json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": id }
        }))
        .await;
    world
        .until("it is given up", |world| world.given_up() == 1)
        .await;
    world.slow_files(false);
    assert!(world.sent_files().is_empty());
    session.end().await;
    world.stop().await;
}

#[tokio::test]
async fn a_message_can_answer_another_one_of_the_room() {
    let world = World::start("mcp-reply", vec![message("$1", ANN, "which one?")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    let sent = session
        .ok(
            "send_message",
            json!({ "text": "the second", "reply_to": "$1" }),
        )
        .await;
    assert_eq!(sent, json!({ "sent": true, "event_id": "$reply-1" }));
    // Signed like every message, and not sent as a plain one as well.
    assert_eq!(
        world.replies(),
        [("$1".to_owned(), "[builder] the second".to_owned())]
    );
    assert!(world.sent().is_empty());
    let read = session.ok("read_messages", json!({})).await;
    assert_eq!(read["messages"][1]["reply_to"], "$1");
    assert!(read["messages"][0].get("reply_to").is_none());

    // It answers what is there, or it is not sent at all.
    let told = session
        .refused("send_message", json!({ "text": "x", "reply_to": "$none" }))
        .await;
    assert!(told.contains("no such message"), "{told}");
    for wrong in [json!(7), json!(""), json!("1"), json!(ROOM), json!(["$1"])] {
        let told = session
            .refused("send_message", json!({ "text": "x", "reply_to": wrong }))
            .await;
        assert!(told.contains("reply_to"), "{told}");
    }
    assert_eq!(world.replies().len(), 1);
    assert!(world.sent().is_empty());

    // The answer to it is news as ever.
    let waiting = begin_wait(&mut session, &world, json!({ "timeout_seconds": 20 })).await;
    world.post(Msg {
        reply_to: Some("$reply-1".into()),
        ..message("$2", ANN, "good")
    });
    let (failed, woken) = session.result(waiting).await;
    assert!(!failed, "{woken}");
    assert_eq!(ids(&woken), ["$2"]);
    assert_eq!(woken["messages"][0]["reply_to"], "$reply-1");
    session.end().await;
    world.stop().await;
}

#[tokio::test]
async fn edit_message_changes_what_this_agent_signed_and_nothing_else() {
    let history = vec![
        message("$ann", ANN, "[builder] not yours"),
        own("$other", "[other] mine"),
        own("$longer", "[builder 2] mine"),
        own("$plain", "sent by hand"),
    ];
    let world = World::start("mcp-edit", history).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    let sent = session.ok("send_message", json!({ "text": "50 %" })).await;
    let event_id = sent["event_id"].as_str().unwrap();
    let edited = session
        .ok(
            "edit_message",
            json!({ "event_id": event_id, "text": "done" }),
        )
        .await;
    assert_eq!(edited, json!({ "edited": true, "event_id": event_id }));
    assert_eq!(
        world.edits(),
        [(
            event_id.to_owned(),
            "[builder] ".to_owned(),
            "[builder] done".to_owned()
        )]
    );
    // All agents write from one account: its own name is not enough.
    for event_id in ["$ann", "$other", "$longer", "$plain", "$none"] {
        session
            .refused("edit_message", json!({ "event_id": event_id, "text": "x" }))
            .await;
    }
    for arguments in [
        json!({ "text": "x" }),
        json!({ "event_id": event_id }),
        json!({ "event_id": event_id, "text": " \n" }),
        json!({ "event_id": event_id, "text": "x".repeat(proto::MAX_TEXT) }),
        json!({ "event_id": event_id, "text": "x", "signature": "[other] " }),
        json!({ "event_id": event_id, "text": "x", "room": OTHER_ROOM }),
    ] {
        session.refused("edit_message", arguments).await;
    }
    assert_eq!(world.edits().len(), 1);
    // What the agent changed itself is no news to it.
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing["status"], "nothing new");
    assert_eq!(world.rooms_asked(), [ROOM]);
    session.end().await;
    world.stop().await;
}

#[tokio::test]
async fn react_adds_a_reaction_once_and_never_takes_it_away() {
    let world = World::start("mcp-react", vec![message("$1", ANN, "ready?")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    for already in [false, true, true] {
        let reacted = session
            .ok("react", json!({ "event_id": "$1", "key": "\u{1f44d}" }))
            .await;
        assert_eq!(reacted, json!({ "reacted": true, "already": already }));
    }
    assert_eq!(world.reactions(), [("$1".into(), "\u{1f44d}".into())]);
    for arguments in [
        json!({ "event_id": "$1" }),
        json!({ "key": "ok" }),
        json!({ "event_id": "$1", "key": "" }),
        json!({ "event_id": "$1", "key": "see https://example.org" }),
        json!({ "event_id": "$1", "key": "x".repeat(100) }),
        json!({ "event_id": "$1", "key": ["ok"] }),
        json!({ "event_id": "$1", "key": "ok", "remove": true }),
        json!({ "event_id": "$none", "key": "ok" }),
    ] {
        session.refused("react", arguments).await;
    }
    assert_eq!(world.reactions().len(), 1);
    session.end().await;
    world.stop().await;
}

/// `serve` had all of a file and went before it said what became of it. With a key the
/// agent can just send it again; without one it has to look first.
#[tokio::test]
async fn an_agent_that_gave_a_key_is_told_to_send_the_file_again() {
    let dir = Dir::new("mcp-unsure");
    let files = Dir::new("mcp-unsure-files");
    std::fs::write(files.path().join("a.txt"), b"abc").unwrap();
    let socket = dir.path().join("s.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let gone = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut lines = LineReader::new(reader, proto::MAX_REQUEST_LINE);
            while let Ok(Read::Line(line)) = lines.next(None, None).await {
                if !line.contains(r#""op":"upload"#) {
                    let read = format!(r#"{{"ok":true,"room":"{ROOM}","count":0}}"#);
                    let _ = writer.write_all(format!("{read}\n").as_bytes()).await;
                    continue;
                }
                let wants = format!("{}\n", proto::wants_line(ROOM, 3));
                writer.write_all(wants.as_bytes()).await.unwrap();
                let bytes = lines.bytes(3, Duration::from_secs(10)).await;
                assert_eq!(bytes.unwrap(), b"abc");
                break;
            }
        }
    });
    let mut session = Session::start_files(
        socket,
        &[ANN],
        Trust::Verified,
        None,
        None,
        &[files.path().to_owned()],
    );
    let arguments = json!({ "path": "a.txt", "retry_key": "k" });
    let told = session.refused("send_media", arguments).await;
    assert!(
        told.contains("call again with the same retry_key"),
        "{told}"
    );
    assert!(!told.contains("look into the room"), "{told}");
    let told = session
        .refused("send_media", json!({ "path": "a.txt" }))
        .await;
    assert!(told.contains("look into the room"), "{told}");
    session.end().await;
    gone.abort();
}

/// The key that an agent chose goes along with what it sends, each time.
#[tokio::test]
async fn an_agent_can_send_again_with_the_key_of_the_first_try() {
    let files = Dir::new("mcp-key-files");
    std::fs::write(files.path().join("a.txt"), b"a").unwrap();
    let world = World::start("mcp-key", vec![own("$1", "[builder] one")]).await;
    let mut session = Session::start_files(
        world.socket(),
        &[ANN],
        Trust::Verified,
        None,
        None,
        &[files.path().to_owned()],
    );
    let calls = [
        ("send_message", json!({ "text": "x" })),
        ("send_message", json!({ "text": "x", "reply_to": "$1" })),
        ("edit_message", json!({ "event_id": "$1", "text": "x" })),
        ("send_media", json!({ "path": "a.txt" })),
    ];
    for (n, (tool, arguments)) in calls.iter().enumerate() {
        let with = |key: Value| {
            let mut arguments = arguments.clone();
            arguments["retry_key"] = key;
            arguments
        };
        let before = world.keys().len();
        for _ in 0..2 {
            session.ok(tool, with(json!(format!("k-{n}")))).await;
        }
        session.ok(tool, with(Value::Null)).await;
        let key = Some(format!("k-{n}"));
        assert_eq!(world.keys()[before..], [key.clone(), key, None], "{tool}");

        for bad in ["", "a b", "a/b", &"k".repeat(129)] {
            let told = session.refused(tool, with(json!(bad))).await;
            assert_eq!(
                told, "\"retry_key\" must be 1 to 128 characters of A-Z a-z 0-9 . _ ~ -",
                "{tool}"
            );
        }
        let told = session.refused(tool, with(json!(7))).await;
        assert!(told.contains("\"retry_key\" must be a string"), "{told}");
        // The key of the call before was for something else.
        if n > 0 {
            let used = json!(format!("k-{}", n - 1));
            let told = session.refused(tool, with(used)).await;
            assert!(told.contains("used for another message"), "{told}");
        }
        assert_eq!(world.keys().len(), before + 3, "{tool}");
    }
    // No other tool sends anything that would be there twice.
    let arguments = json!({ "event_id": "$1", "key": "ok", "retry_key": "k" });
    let told = session.refused("react", arguments).await;
    assert!(told.contains("unknown argument \"retry_key\""), "{told}");
    session.end().await;
    world.stop().await;
}

#[tokio::test]
async fn send_message_signs_the_text_and_refuses_what_is_not_its_own() {
    let world = World::start("mcp-send", vec![message("$1", ANN, "earlier")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));

    let sent = session
        .ok("send_message", json!({ "text": "shall I **merge**?" }))
        .await;
    assert_eq!(sent, json!({ "sent": true, "event_id": "$sent-1" }));
    assert_eq!(world.sent(), ["[builder] shall I **merge**?"]);

    // Mistakes in the arguments are for the model to mend.
    for arguments in [
        json!({}),
        json!({ "text": 7 }),
        json!({ "text": "" }),
        json!({ "text": "  \n " }),
        json!({ "text": "x".repeat(proto::MAX_TEXT) }),
    ] {
        let told = session.refused("send_message", arguments.clone()).await;
        assert!(told.contains("text"), "{arguments}: {told}");
    }
    // No argument chooses the room, however it is called.
    for extra in ["room", "room_id", "roomId", "to", "channel", "name", "from"] {
        let mut arguments = json!({ "text": "to another room" });
        arguments[extra] = OTHER_ROOM.into();
        let told = session.refused("send_message", arguments).await;
        assert!(
            told.contains(&format!("unknown argument \"{extra}\"")),
            "{told}"
        );
        assert!(told.contains("cannot be chosen"), "{told}");
    }
    assert_eq!(world.sent().len(), 1);

    // A tool that is not there, and a call that is not one: errors of the protocol.
    for params in [
        json!({ "name": "join_room", "arguments": { "room": OTHER_ROOM } }),
        json!({ "name": "send", "arguments": { "text": "x" } }),
        json!({ "arguments": { "text": "x" } }),
        json!({ "name": "send_message", "arguments": "text" }),
        json!({ "name": "send_message", "arguments": ["text"] }),
    ] {
        let id = session.ask("tools/call", params.clone()).await;
        let (answer, _) = session.answer(id).await;
        assert_eq!(answer["error"]["code"], -32602, "{params}: {answer}");
    }
    assert_eq!(world.sent().len(), 1);

    // What goes with the call but is not an argument changes nothing either.
    let id = session
        .ask(
            "tools/call",
            json!({
                "name": "send_message",
                "arguments": { "text": "second" },
                "room": OTHER_ROOM_NAME,
                "_meta": { "room": OTHER_ROOM }
            }),
        )
        .await;
    assert!(!session.result(id).await.0);
    assert_eq!(world.sent()[1], "[builder] second");

    // Everything went to the one room, and nothing else was asked of the worker.
    assert_eq!(world.rooms_asked(), [ROOM]);
    assert!(world.odd().is_empty(), "{:?}", world.odd());
    session.end().await;
    world.stop().await;
}
