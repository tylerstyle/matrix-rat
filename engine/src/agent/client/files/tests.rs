//! Files fetched and given: whose are taken, what is left when a download does not end well, and
//! that nobody is told of a file that it was not sent when it may have been.

use super::*;
use crate::agent::client::tests::{accounts, scripted};
use crate::agent::client::{download, exit, file_arg, folder_arg, send_file};
use crate::agent::proto::{Msg, Refusal};

/// The names in a folder.
fn files_in(folder: &Path) -> Vec<String> {
    std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect()
}

#[tokio::test]
async fn a_download_puts_the_users_file_into_the_folder_and_says_what_it_is() {
    use crate::agent::testing::{ANN, Dir, ROOM_NAME, World, picture};
    use std::os::unix::fs::PermissionsExt;
    let world = World::start("dl", vec![picture("$p", ANN), picture("$q", ANN)]).await;
    let mut png = Vec::new();
    image::DynamicImage::new_rgb8(4, 3)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    // The name is the sender's, and no file is called by it, nor by its ending.
    world.put_file("$p", "../../.bashrc", png.clone());
    world.put_file("$q", "photo.png", b"#!/bin/sh\nrm -rf ~\n".to_vec());
    let dir = Dir::new("dl-files");
    let folder = folder_arg("--dir", dir.path()).unwrap();
    let ann = accounts(&["@else:example.org", ANN]);

    let mut out = Vec::new();
    download(&world.socket(), ROOM_NAME, "$p", &ann, &folder, &mut out)
        .await
        .unwrap();
    let said: Value = serde_json::from_slice(&out).unwrap();
    let path = PathBuf::from(said["saved_path"].as_str().unwrap());
    assert_eq!(path.parent().unwrap(), dir.path().canonicalize().unwrap());
    assert_eq!(path.extension().unwrap(), "png");
    assert!(std::fs::read(&path).unwrap() == png);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(
        (
            &said["mime"],
            &said["bytes"],
            &said["width"],
            &said["height"]
        ),
        (&"image/png".into(), &png.len().into(), &4.into(), &3.into())
    );
    // (`safe_name` leaves no path in it, and no dot in front.)
    assert_eq!(said["name"], "bashrc");

    let mut out = Vec::new();
    download(&world.socket(), ROOM_NAME, "$q", &ann, &folder, &mut out)
        .await
        .unwrap();
    let said: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(said["mime"], "text/plain");
    assert!(said["saved_path"].as_str().unwrap().ends_with(".txt"));
    assert_eq!(said["name"], "photo.png");
    assert!(said.get("width").is_none());

    // The same file twice at once: two files, each whole.
    let socket = world.socket();
    let once = || fetch(&socket, ROOM_NAME, "$p", &ann, &folder);
    let (one, two) = tokio::join!(once(), once());
    let (one, two) = (one.unwrap().1, two.unwrap().1);
    assert_ne!(one.saved_path, two.saved_path);
    for saved in [&one, &two] {
        assert!(std::fs::read(&saved.saved_path).unwrap() == png);
    }
    assert_eq!(files_in(dir.path()).len(), 4);
    let shown = format!("{one:?} {folder:?}");
    let at = dir.path().to_str().unwrap();
    assert!(!shown.contains("bashrc") && !shown.contains(at), "{shown}");
    world.stop().await;
}

/// Only the word of the user brings a file: strictly, whoever else is in the room,
/// and without a byte of it being fetched.
#[tokio::test]
async fn no_file_is_fetched_of_a_message_that_is_not_surely_the_users() {
    use crate::agent::testing::{
        ANN, ANN_TOO, BOT, Dir, EVE, ROOM, World, doubted, locked, own, picture,
    };
    let deleted = Msg {
        kind: "redacted".into(),
        ..doubted("$5", ANN, "", None, "redacted")
    };
    let world = World::start(
        "dl-not",
        vec![
            picture("$1", EVE),
            own("$2", "[other] a file"),
            doubted("$3", ANN, "x", None, "unverified_identity"),
            doubted("$4", ANN, "x", None, "not_encrypted"),
            deleted,
            locked("$6", ANN),
            picture("$7", ANN_TOO),
        ],
    )
    .await;
    let dir = Dir::new("dl-not-files");
    let folder = folder_arg("--dir", dir.path()).unwrap();
    // The bot's own account named by mistake: its messages stay its own.
    let users = accounts(&[ANN, BOT]);
    for (event_id, why) in [
        ("$1", "not the user's"),
        ("$2", "not the user's"),
        ("$3", "unverified_identity"),
        ("$4", "not_encrypted"),
        ("$5", "redacted"),
        ("$6", "undecryptable"),
        ("$7", "not the user's"),
    ] {
        world.put_file(event_id, "x", vec![1]);
        let refused = fetch(&world.socket(), ROOM, event_id, &users, &folder)
            .await
            .unwrap_err();
        assert!(matches!(refused, ClientError::TurnedDown(_)), "{refused:?}");
        assert_eq!(refused.exit_code(), exit::REFUSED);
        let told = refused.message("bot");
        assert!(told.contains(why), "{event_id}: {told}");
    }
    assert!(world.fetched().is_empty());
    assert!(files_in(dir.path()).is_empty());
    world.stop().await;
}

/// Whatever ends a download before its end, nothing of the file stays.
#[tokio::test]
async fn a_download_that_does_not_end_well_leaves_nothing() {
    use crate::agent::testing::{ANN, Dir, ROOM, World, picture};
    let users = accounts(&[ANN]);
    let world = World::start("dl-cut", vec![picture("$p", ANN)]).await;
    world.put_file("$p", "x", vec![7; 1000]);
    world.slow_files(true);
    let dir = Dir::new("dl-cut-files");
    let folder = folder_arg("--dir", dir.path()).unwrap();

    // Whoever wanted it goes away: `serve` stops fetching.
    let socket = world.socket();
    let waiting = tokio::spawn({
        let (users, folder) = (users.clone(), folder.clone());
        async move { fetch(&socket, ROOM, "$p", &users, &folder).await }
    });
    world
        .until("it is asked for", |world| world.fetched().len() == 1)
        .await;
    waiting.abort();
    world
        .until("it is given up", |world| world.given_up() == 1)
        .await;

    // The folder is taken away while the file is on its way.
    let socket = world.socket();
    let waiting = tokio::spawn({
        let (users, folder) = (users.clone(), folder.clone());
        async move { fetch(&socket, ROOM, "$p", &users, &folder).await }
    });
    world
        .until("it is asked for", |world| world.fetched().len() == 2)
        .await;
    assert!(files_in(dir.path()).is_empty());
    std::fs::remove_dir(dir.path()).unwrap();
    world.slow_files(false);
    let gone = waiting.await.unwrap().unwrap_err();
    assert!(
        matches!(gone, ClientError::NotKept(NotKept::Gone)),
        "{gone:?}"
    );
    assert_eq!(gone.exit_code(), exit::FAILED);
    assert!(
        !gone.message("bot").contains('/'),
        "{}",
        gone.message("bot")
    );
    assert!(!dir.path().exists());
    world.stop().await;

    // The call is cancelled while the file is being saved.
    let dir = Dir::new("dl-cut-save");
    let folder = folder_arg("--dir", dir.path()).unwrap();
    let saving = save(folder, "$p".into(), None, vec![7; 20 * 1024 * 1024]);
    let _ = tokio::time::timeout(Duration::ZERO, saving).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        files_in(dir.path()).is_empty(),
        "{:?}",
        files_in(dir.path())
    );
}

/// What `serve` says is checked like anything else that comes from outside.
#[tokio::test]
async fn a_serve_that_says_one_thing_and_does_another_gives_no_file() {
    use crate::agent::testing::{ANN, Dir, ROOM, picture};
    let dir = Dir::new("dl-odd");
    let files = Dir::new("dl-odd-files");
    let folder = folder_arg("--dir", files.path()).unwrap();
    let users = accounts(&[ANN]);
    let line = |line: String| format!("{line}\n").into_bytes();
    let offer = |event_id: &str| {
        line(proto::found_line(
            ROOM,
            &picture(event_id, ANN),
            Some("../x"),
        ))
    };
    let cases: Vec<(&str, Vec<Vec<u8>>)> = vec![
        // Another message than the one that was asked for: it was judged for
        // nothing.
        ("another message", vec![offer("$other")]),
        ("no message", vec![line(proto::sent_line("$p"))]),
        (
            "too long",
            vec![
                offer("$p"),
                line(proto::file_line(proto::MAX_FILE + 1, "image/png")),
            ],
        ),
        (
            "gone in the middle",
            vec![
                offer("$p"),
                [line(proto::file_line(100, "image/png")), vec![7; 50]].concat(),
            ],
        ),
        ("gone before", vec![offer("$p")]),
        ("no length", vec![offer("$p"), line(proto::fetch_line())]),
    ];
    for (what, answers) in cases {
        let (socket, serve) = scripted(&dir, answers);
        let failed = fetch(&socket, ROOM, "$p", &users, &folder)
            .await
            .expect_err(what);
        assert_eq!(failed.exit_code(), exit::FAILED, "{what}: {failed:?}");
        serve.abort();
        assert!(files_in(files.path()).is_empty(), "{what}");
    }
    // One that sends on after the end it announced: the file ends there.
    let much = [
        line(proto::file_line(3, "application/x-shellscript")),
        b"abc".to_vec(),
        vec![7; 4 * 1024 * 1024],
    ];
    let (socket, _serve) = scripted(&dir, vec![offer("$p"), much.concat()]);
    let (_, saved) = fetch(&socket, ROOM, "$p", &users, &folder).await.unwrap();
    assert_eq!((saved.bytes, saved.mime), (3, "text/plain"));
    assert_eq!(std::fs::read(&saved.saved_path).unwrap(), b"abc");
}

#[tokio::test]
async fn a_file_is_sent_as_it_is_and_the_id_of_its_event_printed() {
    use crate::agent::testing::{ANN, Dir, ROOM, ROOM_NAME, World, message};
    let world = World::start("up", vec![message("$1", ANN, "which?")]).await;
    let dir = Dir::new("up-files");
    let path = dir.path().join("a b.txt");
    // More than a socket holds, so that it takes several turns.
    let bytes: Vec<u8> = (0..3_000_000u32).map(|n| (n % 251) as u8).collect();
    std::fs::write(&path, &bytes).unwrap();
    let mut out = Vec::new();
    let file = file_arg(&path).unwrap();
    send_file(&world.socket(), ROOM_NAME, With::default(), file, &mut out)
        .await
        .unwrap();
    assert_eq!(out, b"{\"event_id\":\"$file-1\"}\n");
    let key = RetryKey::parse("key", "launch-codes").unwrap();
    let with = With {
        signature: Some("[builder] "),
        caption: Some("[builder] this"),
        reply_to: Some("$1"),
        key: Some(&key),
    };
    let sent = give(&world.socket(), ROOM, with, file_arg(&path).unwrap()).await;
    assert_eq!(sent.unwrap(), (ROOM.to_owned(), "$file-2".to_owned()));
    let files = world.sent_files();
    assert_eq!(files.len(), 2);
    assert!(files.iter().all(|file| file.bytes == bytes));
    assert_eq!(files[0].name, "a b.txt");
    assert_eq!((&files[0].signature, &files[0].caption), (&None, &None));
    assert_eq!(files[1].caption.as_deref(), Some("[builder] this"));
    assert_eq!(files[1].reply_to.as_deref(), Some("$1"));
    assert_eq!(
        format!("{with:?} {:?}", With::default()),
        "With { signature: true, caption: true, reply_to: true, key: true } \
         With { signature: false, caption: false, reply_to: false, key: false }"
    );
    world.stop().await;
}

/// The caller is told whether the file can be in the room: sent twice, everyone
/// sees it twice.
#[tokio::test]
async fn a_serve_that_goes_while_it_is_given_a_file_leaves_no_doubt_where_there_is_none() {
    use crate::agent::testing::{Dir, ROOM};
    let dir = Dir::new("up-odd");
    let small = || Taken {
        name: "a.txt".into(),
        bytes: b"abc\n".to_vec(),
    };
    // More than the socket holds, so that the end is noticed while it is written.
    let large = || Taken {
        name: "a.txt".into(),
        bytes: [b"\n".to_vec(), vec![b'x'; 8 * 1024 * 1024]].concat(),
    };
    let wants = |file: &Taken| {
        let line = proto::wants_line(ROOM, file.bytes.len());
        format!("{line}\n").into_bytes()
    };
    let give = async |answers: Vec<Vec<u8>>, file: Taken| {
        let (socket, serve) = scripted(&dir, answers);
        let failed = give(&socket, ROOM, With::default(), file).await;
        let failed = failed.expect_err("it is not sent");
        serve.abort();
        (failed.exit_code(), failed.message("bot"))
    };

    // It had all of it, and says nothing, or nothing that can be read.
    for last in [&b""[..], b"{}\n", b"{\"ok\":true}\n"] {
        let file = small();
        let (code, told) = give(vec![wants(&file), last.to_vec()], file).await;
        assert_eq!(code, exit::FAILED);
        assert!(told.contains("look into the room"), "{told}");
    }
    // It had all of it, and says what was wrong.
    let refusal = format!("{}\n", Refusal::failed("no room for it").line()).into_bytes();
    let file = small();
    let (code, told) = give(vec![wants(&file), refusal.clone()], file).await;
    assert_eq!(code, exit::REFUSED);
    assert!(told.contains("no room for it"), "{told}");
    // It goes before it has all of it, and may say why.
    let file = large();
    let (code, told) = give(vec![wants(&file), Vec::new()], file).await;
    assert_eq!(code, exit::FAILED);
    assert!(told.contains("nothing was sent"), "{told}");
    let file = large();
    let (code, told) = give(vec![wants(&file), refusal], file).await;
    assert_eq!(code, exit::REFUSED);
    assert!(told.contains("no room for it"), "{told}");
    // It wants something else than it was told of: it gets nothing.
    for odd in [
        proto::wants_line(ROOM, 5),
        proto::sent_line("$1"),
        r#"{"ok":true,"room":"!r","wants":"4"}"#.to_owned(),
    ] {
        let (socket, serve) = scripted(&dir, vec![format!("{odd}\n").into_bytes(), vec![]]);
        let failed = super::give(&socket, ROOM, With::default(), small()).await;
        assert!(
            matches!(failed, Err(ClientError::Protocol(_))),
            "{odd}: {failed:?}"
        );
        assert_eq!(serve.await.unwrap().len(), 1, "{odd}");
    }
}
